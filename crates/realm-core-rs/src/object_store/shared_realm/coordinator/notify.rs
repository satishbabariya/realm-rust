//! The part of `RealmCoordinator` that has the notifiers of all realms of a file: it runs them on its worker thread, and
//! advances the realms to the version for which they have results.

use std::sync::{Arc, Mutex};

use super::{
    current_transaction_version, database, is_closed, shared_from_this, transaction_ref, vlen, wrn_notify, Db,
    Guard, OptVersionId, VersionId, CO_NOTIFIERS, CO_REALM_MUTEX, CO_WRN, R_BINDING, WRN_SIZE,
};
use crate::db::db_get_version_of_latest_snapshot;
use crate::db::txn::TransactionRef;
use crate::object_store::change_info::TransactionChangeInfo;
use crate::object_store::collection_notifier::{lock, Notifier};
use crate::object_store::transact_log_handler::{self as transact_log, BindingContext, NotifierPackage};
use crate::query::inline::rd;
use crate::shared_ptr::SharedPtr;
use crate::transaction::commit_and_continue_as_read;

type NotifierVec = Vec<Arc<Notifier>>;

/// The members of a `RealmCoordinator` for notifiers.
#[derive(Default)]
pub(super) struct Notifiers {
    /// `m_running_notifiers_mutex`: locked while the notifiers run. It is always locked before the other mutex.
    running: Mutex<()>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Those that have not run yet. Each has a transaction of its own.
    new: NotifierVec,
    /// The others, which use `transaction`.
    notifiers: NotifierVec,
    /// The version that the last commit of a realm with notifiers made. The changes are found for it alone, so that what
    /// that realm gets does not have changes of others.
    skip_version: Option<TransactionRef>,
    transaction: Option<TransactionRef>,
    /// Keeps the version for which the notifiers have results.
    handover: Option<TransactionRef>,
}

/// Removes the notifiers that are not used any more. The result is true if there were any.
fn remove_dead(notifiers: &mut NotifierVec) -> bool {
    let old_len = notifiers.len();
    let mut i = 0;
    while i < notifiers.len() {
        if notifiers[i].is_alive() {
            i += 1;
        } else {
            // Ensure the notifier is destroyed here even if there's lingering refs to the async notifier elsewhere
            notifiers[i].release_data();
            notifiers.swap_remove(i);
        }
    }
    notifiers.len() != old_len
}

impl State {
    /// `clean_up_dead_notifiers()`
    fn clean_up_dead_notifiers(&mut self) {
        if remove_dead(&mut self.notifiers) && self.notifiers.is_empty() {
            (self.transaction, self.handover, self.skip_version) = (None, None, None);
        }
        remove_dead(&mut self.new);
    }

    /// `notifiers_for_realm(realm)`
    fn of_realm(&self, realm: Realm<'_>) -> NotifierVec {
        let all = self.new.iter().chain(&self.notifiers);
        all.filter(|notifier| notifier.is_for_realm(realm.0)).cloned().collect()
    }
}

/// A `Realm` with a transaction.
#[derive(Clone, Copy)]
struct Realm<'a>(*mut u8, core::marker::PhantomData<&'a ()>);

impl<'a> Realm<'a> {
    /// # Safety
    /// `realm` must be a `Realm` during `'a`.
    unsafe fn new(realm: *mut u8) -> Self {
        Realm(realm, core::marker::PhantomData)
    }

    fn transaction(self) -> TransactionRef {
        let mut transaction = SharedPtr::null();
        // SAFETY: this is a realm. If it has a transaction, that is one.
        unsafe {
            transaction_ref(&mut transaction.0, self.0);
            assert!(!transaction.get().is_null(), "the realm has a transaction");
            TransactionRef::new(transaction)
        }
    }

    /// The version that this reads, if there is one.
    fn version(self) -> Option<u64> {
        let mut version = OptVersionId { version: 0, index: 0, engaged: 0 };
        // SAFETY: this is a realm.
        unsafe { current_transaction_version(&mut version, self.0) };
        (version.engaged as u8 != 0).then_some(version.version)
    }

    fn is_closed(self) -> bool {
        // SAFETY: this is a realm.
        unsafe { is_closed(self.0) }
    }

    fn context(self) -> Option<BindingContext> {
        // SAFETY: this is a realm, which has null or a context.
        unsafe { BindingContext::from_ptr(rd(self.0, R_BINDING)) }
    }

    /// Calls the notifiers when the realm is at their version already.
    fn deliver(self, notifiers: &[Arc<Notifier>]) {
        // Each call back to the user can close the realm.
        if let Some(context) = self.context() {
            context.will_send_notifications(); // Throws
        }
        if self.is_closed() {
            return;
        }
        notifiers.iter().for_each(|notifier| notifier.after_advance()); // Throws
        if self.is_closed() {
            return;
        }
        if let Some(context) = self.context() {
            context.did_send_notifications(); // Throws
        }
    }
}

/// A `RealmCoordinator` with a database.
struct Coordinator<'a> {
    notifiers: &'a Notifiers,
    db: &'a Db,
}

impl Coordinator<'_> {
    /// # Safety
    /// `this` must be a `RealmCoordinator` with a database, during the lifetime of the result.
    unsafe fn new(this: *mut u8) -> Self {
        // SAFETY: same contract.
        unsafe { Coordinator { notifiers: notifiers_of(this), db: database(this) } }
    }

    /// `run_async_notifiers()`, with the other mutex locked.
    fn run_async_notifiers(&self) {
        let mut state = lock(&self.notifiers.state);
        state.clean_up_dead_notifiers();
        if state.notifiers.is_empty() && state.new.is_empty() {
            return;
        }
        let transaction = state.transaction.get_or_insert_with(|| self.db.start_read(VersionId::LATEST)).clone(); // Throws

        // We need to pin the version that the notifiers advance to, because more commits can be made meanwhile.
        let newest = self.db.start_read(VersionId::LATEST); // Throws
        let version = newest.version_id();
        let skip_version = state.skip_version.take();

        // Without changes only the new notifiers have to run.
        let is_unchanged = version.version == transaction.version();
        if is_unchanged && state.new.is_empty() {
            return;
        }
        let notifiers = if is_unchanged { Vec::new() } else { state.notifiers.clone() };
        let new_notifiers = core::mem::take(&mut state.new);
        state.notifiers.extend_from_slice(&new_notifiers);
        drop(state);

        // Advance all of the new notifiers to the most recent version, if any
        let mut new_notifier_changes: Vec<_> = new_notifiers
            .iter()
            .map(|notifier| {
                let old_version = notifier.version().version;
                (old_version != version.version).then(|| {
                    let mut info = TransactionChangeInfo::default();
                    let slot = notifier.add_required_change_info(&mut info); // Throws
                    // SAFETY: the notifier and `newest` have these versions.
                    unsafe { transact_log::parse(&newest, &mut info, old_version, version.version) }; // Throws
                    (info, slot)
                })
            })
            .collect();

        let require = |info: &mut TransactionChangeInfo| -> Vec<_> {
            notifiers.iter().map(|notifier| notifier.add_required_change_info(info)).collect() // Throws
        };
        // If there's a version that has to be skipped, find the changes until then separately.
        if let Some(skip) = skip_version.filter(|skip| skip.version() != version.version) {
            let mut info = TransactionChangeInfo::default();
            let slots = require(&mut info); // Throws
            transact_log::advance_observed(&transaction, &mut info, skip.version_id()); // Throws
            for (notifier, slot) in notifiers.iter().zip(slots) {
                notifier.run(Some(&mut info), slot); // Throws
            }
            let _state = lock(&self.notifiers.state);
            notifiers.iter().for_each(|notifier| notifier.prepare_handover()); // Throws
        }

        // Advance the non-new notifiers to the same version as we advanced the new ones to (or the latest if there were
        // no new ones)
        let mut info = TransactionChangeInfo::default();
        let slots = require(&mut info); // Throws
        transact_log::advance_observed(&transaction, &mut info, version); // Throws
        info.copy_changes_to_duplicates();

        // Attach the new notifiers to the main transaction, and run all of them.
        for (notifier, changes) in new_notifiers.iter().zip(&mut new_notifier_changes) {
            notifier.attach_to(transaction.clone()); // Throws
            match changes {
                Some((info, slot)) => notifier.run(Some(info), *slot), // Throws
                None => notifier.run(None, None),                      // Throws
            }
        }
        for (notifier, slot) in notifiers.iter().zip(slots) {
            notifier.run(Some(&mut info), slot); // Throws
        }

        // Reacquire the lock while updating the fields that are actually read on other threads
        let mut state = lock(&self.notifiers.state);
        new_notifiers.iter().chain(&notifiers).for_each(|notifier| notifier.prepare_handover()); // Throws
        state.clean_up_dead_notifiers();
        if !state.notifiers.is_empty() {
            state.handover = Some(self.db.start_read(version)); // Throws
        }
    }

    /// `package_notifiers(notifiers, target_version)`: waits until the notifiers have results for this version, and
    /// removes those that have nothing to deliver. The result has the version of the others.
    fn package_notifiers(&self, notifiers: &mut NotifierVec, target_version: u64) -> Option<TransactionRef> {
        let is_ready = |notifiers: &NotifierVec| {
            let state = lock(&self.notifiers.state);
            let is_up_to_date = state.handover.as_ref().is_some_and(|handover| handover.version() >= target_version);
            notifiers.iter().all(|notifier| !notifier.has_callbacks() || (notifier.has_run() && is_up_to_date))
        };
        if !is_ready(notifiers) {
            let _running = lock(&self.notifiers.running);
            // The worker thread may have run them while this waited.
            if !is_ready(notifiers) {
                self.run_async_notifiers(); // Throws
            }
        }

        let state = lock(&self.notifiers.state);
        // If the notifiers were not run, there is nothing to deliver: they have no callbacks.
        let Some(handover) = state.handover.as_ref().filter(|handover| handover.version() >= target_version) else {
            notifiers.clear();
            return None;
        };
        notifiers.retain(|notifier| notifier.has_run() && notifier.package_for_delivery()); // Throws
        (!notifiers.is_empty()).then(|| handover.clone())
    }

    /// `advance_to_ready(realm)`
    fn advance_to_ready(&self, realm: Realm<'_>) {
        let transaction = realm.transaction();
        let current_version = transaction.version();
        let mut notifiers = Vec::new();
        let state = lock(&self.notifiers.state);
        // If there are any new notifiers for this Realm then by definition they haven't run yet and aren't ready
        if state.new.iter().any(|notifier| notifier.is_for_realm(realm.0)) {
            return;
        }
        for notifier in state.notifiers.iter().filter(|notifier| notifier.is_for_realm(realm.0)) {
            // If the notifier hasn't run it isn't ready and we should do nothing
            if !notifier.has_run() {
                return;
            }
            // `package_for_delivery()` returning false indicates that the notifier has been unregistered but not yet
            // cleaned up, so it effectively doesn't exist
            if notifier.package_for_delivery() {
                notifiers.push(notifier.clone()); // Throws
            }
        }
        let handover = state.handover.clone();
        drop(state);

        // If we have no notifiers for this Realm, just advance to latest
        if notifiers.is_empty() {
            transact_log::advance(&transaction, realm.context(), NotifierPackage::default()); // Throws
            return;
        }
        // If we have notifiers but no transaction, then they've never run before. If the notifiers are for a version
        // before the one of this Realm, we have to wait for them.
        let Some(handover) = handover.filter(|handover| handover.version() >= current_version) else { return };
        if handover.version() == current_version {
            realm.deliver(&notifiers); // Throws
            return;
        }
        // We have notifiers for a newer version, so advance to that
        let package = NotifierPackage { notifiers, pin: Some(handover), package: None };
        transact_log::advance(&transaction, realm.context(), package); // Throws
    }

    /// `advance_to_latest(realm)`: true if the version changed.
    fn advance_to_latest(&self, realm: Realm<'_>) -> bool {
        let transaction = realm.transaction();
        let mut notifiers = lock(&self.notifiers.state).of_realm(realm);
        let pin = self.package_notifiers(&mut notifiers, db_get_version_of_latest_snapshot(self.db)); // Throws
        let old_version = transaction.version();
        transact_log::advance(&transaction, realm.context(), NotifierPackage { notifiers, pin, package: None }); // Throws
        !realm.is_closed() && old_version != transaction.version()
    }

    /// `promote_to_write(realm)`
    fn promote_to_write(&self, realm: Realm<'_>) {
        let notifiers = lock(&self.notifiers.state).of_realm(realm);
        let package = |notifiers: &mut NotifierVec, version| self.package_notifiers(notifiers, version);
        let package = NotifierPackage { notifiers, pin: None, package: Some(&package) };
        transact_log::begin(&realm.transaction(), realm.context(), package); // Throws
    }

    /// `process_available_async(realm)`
    fn process_available_async(&self, realm: Realm<'_>) {
        let current_version = realm.version();
        let state = lock(&self.notifiers.state);
        let Some(handover) = &state.handover else { return };
        if current_version.is_some_and(|version| version != handover.version()) {
            return;
        }
        let of_realm = state.notifiers.iter().filter(|notifier| notifier.is_for_realm(realm.0));
        let notifiers: NotifierVec =
            of_realm.filter(|notifier| notifier.has_run() && notifier.package_for_delivery()).cloned().collect(); // Throws
        drop(state);
        // No version to advance to, so just deliver the notifications.
        if !notifiers.is_empty() {
            realm.deliver(&notifiers); // Throws
        }
    }

    /// `commit_write(realm, commit_to_disk)`
    fn commit_write(&self, realm: Realm<'_>, commit_to_disk: bool) {
        let transaction = realm.transaction();
        {
            // Need to acquire this lock before committing or another process could perform a write and notify us before
            // we get the chance to set the skip version
            let mut state = lock(&self.notifiers.state);
            commit_and_continue_as_read(&transaction, commit_to_disk.into()); // Throws

            // Don't need to check `new` because those don't skip versions
            let mut of_realm = state.notifiers.iter().filter(|notifier| notifier.is_for_realm(realm.0));
            if of_realm.any(|notifier| notifier.has_callbacks()) {
                state.skip_version = Some(transaction.duplicate()); // Throws
            }
        }
        if let Some(context) = realm.context() {
            context.did_change(true); // Throws
        }
    }
}

// ---------------------------------------------------------------------------
// For other modules
// ---------------------------------------------------------------------------

/// # Safety
/// `this` must be a `RealmCoordinator` during `'a`.
pub(super) unsafe fn notifiers_of<'a>(this: *const u8) -> &'a Notifiers {
    // SAFETY: same contract.
    unsafe { &*this.add(CO_NOTIFIERS).cast() }
}

/// `register_notifier(notifier)`
///
/// # Safety
/// `this` must be the `RealmCoordinator` of the realm of the notifier.
pub(crate) unsafe fn register_notifier(this: *mut u8, notifier: Arc<Notifier>) {
    // SAFETY: same contract.
    let mut state = lock(&unsafe { notifiers_of(this) }.state);
    notifier.set_initial_transaction(&state.new); // Throws
    state.new.push(notifier); // Throws
}

impl Notifiers {
    /// The notifiers can be used elsewhere still, but do nothing from here on.
    pub(super) fn release_data(&self) {
        let state = lock(&self.state);
        state.new.iter().chain(&state.notifiers).for_each(|notifier| notifier.release_data());
    }

    pub(super) fn clean_up_dead_notifiers(&self) {
        lock(&self.state).clean_up_dead_notifiers();
    }
}

/// `on_change()`: there is a new version, or a new notifier.
///
/// # Safety
/// `this` must be a `RealmCoordinator` with a database.
pub(crate) unsafe fn on_change(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        let coordinator = Coordinator::new(this);
        {
            let _running = lock(&coordinator.notifiers.running);
            coordinator.run_async_notifiers(); // Throws
        }
        let _lock = Guard::new(this.add(CO_REALM_MUTEX));
        let realms = this.add(CO_WRN);
        for i in 0..vlen(realms, WRN_SIZE) {
            wrn_notify(rd::<*mut u8>(realms, 0).add(i * WRN_SIZE)); // Throws
        }
    }
}

macro_rules! for_realm {
    ($($(#[$doc:meta])* fn $name:ident($($arg:ident: $type:ty)?) $(-> $result:ty)?;)*) => {$(
        $(#[$doc])*
        ///
        /// # Safety
        /// `this` must be a `RealmCoordinator` with a database, and `realm` a `Realm` of it.
        pub(crate) unsafe fn $name(this: *mut u8, realm: *mut u8 $(, $arg: $type)?) $(-> $result)? {
            // SAFETY: same contract. The coordinator is not dropped before the end, even if the realm is closed.
            unsafe {
                let _this = shared_from_this(this);
                Coordinator::new(this).$name(Realm::new(realm) $(, $arg)?) // Throws
            }
        }
    )*};
}

for_realm! {
    /// Commits the write transaction of the realm.
    fn commit_write(commit_to_disk: bool);
    /// Advances the realm to the version for which its notifiers have results, and calls them. Does nothing if they have
    /// none.
    fn advance_to_ready();
    /// Advances the realm to the latest version, and calls its notifiers. True if the version changed.
    fn advance_to_latest() -> bool;
    /// Starts to write at the latest version, and calls the notifiers.
    fn promote_to_write();
    /// Calls the notifiers that have results for the version of the realm.
    fn process_available_async();
}
