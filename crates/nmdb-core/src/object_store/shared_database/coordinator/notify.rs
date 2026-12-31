//! The part of `Coordinator` that has the notifiers of all databases of a file: it runs them on its worker thread, and
//! advances the databases to the version for which they have results.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use std::sync::{Arc, Mutex};

use super::{Coordinator, Shared};
use crate::db::txn::TransactionRef;
use crate::db::{db_get_version_of_latest_snapshot, VersionId};
use crate::error::Error;
use crate::object_store::change_info::TransactionChangeInfo;
use crate::object_store::collection_notifier::{lock, Notifier};
use crate::object_store::shared_database::Database;
use crate::object_store::transact_log_handler::{self as transact_log, NotifierPackage};
use crate::transaction::commit_and_continue_as_read;

type NotifierVec = Vec<Arc<Notifier>>;

/// The members of a `Coordinator` for notifiers.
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
    /// The version that the last commit of a database with notifiers made. The changes are found for it alone, so that what
    /// that database gets does not have changes of others.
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

    /// `notifiers_for_database(database)`
    fn of_database(&self, database: &Database) -> NotifierVec {
        let all = self.new.iter().chain(&self.notifiers);
        all.filter(|notifier| notifier.is_for_database(database)).cloned().collect()
    }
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

/// The transaction of a database that has one.
fn transaction_of(database: &Database) -> TransactionRef {
    database.current_transaction().expect("the database has a transaction")
}

impl Shared {
    /// `on_change()`: there is a new version, or a new notifier.
    pub(super) fn on_change(&self) {
        {
            let _running = lock(&self.notifiers.running);
            // An error is for the thread of the database, which gets it when it goes to the new version. C++ ends the process here.
            let _ = self.run_async_notifiers(); // Throws
        }
        lock(&self.state).databases.iter().for_each(|registered| registered.notify());
        // Throws
    }

    /// `run_async_notifiers()`, with the other mutex locked.
    fn run_async_notifiers(&self) -> Result<(), Error> {
        let db = self.db();
        let mut state = lock(&self.notifiers.state);
        state.clean_up_dead_notifiers();
        if state.notifiers.is_empty() && state.new.is_empty() {
            return Ok(());
        }
        let transaction = state.transaction.get_or_insert_with(|| db.start_read(VersionId::LATEST)).clone(); // Throws

        // We need to pin the version that the notifiers advance to, because more commits can be made meanwhile.
        let newest = db.start_read(VersionId::LATEST); // Throws
        let version = newest.version_id();
        let skip_version = state.skip_version.take();

        // Without changes only the new notifiers have to run.
        let is_unchanged = version.version == transaction.version();
        if is_unchanged && state.new.is_empty() {
            return Ok(());
        }
        let notifiers = if is_unchanged { Vec::new() } else { state.notifiers.clone() };
        let new_notifiers = core::mem::take(&mut state.new);
        state.notifiers.extend_from_slice(&new_notifiers);
        drop(state);

        let result = self.advance_notifiers(&transaction, &newest, &notifiers, &new_notifiers, skip_version);
        if result.is_err() {
            // The new notifiers have to run for the first time still.
            let mut state = lock(&self.notifiers.state);
            state.notifiers.retain(|notifier| !new_notifiers.iter().any(|new| Arc::ptr_eq(new, notifier)));
            state.new.splice(0..0, new_notifiers);
        }
        result
    }

    /// The part of `run_async_notifiers()` without the lock of the state. Fails if another process has changed the schema in a way that
    /// is not supported. The transaction still has a version before that then.
    fn advance_notifiers(
        &self,
        transaction: &TransactionRef,
        newest: &TransactionRef,
        notifiers: &NotifierVec,
        new_notifiers: &NotifierVec,
        skip_version: Option<TransactionRef>,
    ) -> Result<(), Error> {
        let version = newest.version_id();
        // Advance all of the new notifiers to the most recent version, if any
        let mut new_notifier_changes: Vec<_> = new_notifiers
            .iter()
            .map(|notifier| {
                let old_version = notifier.version().version;
                (old_version != version.version)
                    .then(|| {
                        let mut info = TransactionChangeInfo::default();
                        let slot = notifier.add_required_change_info(&mut info); // Throws
                        transact_log::parse(newest, &mut info, old_version, version.version)?; // Throws
                        Ok((info, slot))
                    })
                    .transpose()
            })
            .collect::<Result<_, Error>>()?;

        let require = |info: &mut TransactionChangeInfo| -> Vec<_> {
            notifiers.iter().map(|notifier| notifier.add_required_change_info(info)).collect() // Throws
        };
        // If there's a version that has to be skipped, find the changes until then separately.
        if let Some(skip) = skip_version.filter(|skip| skip.version() != version.version) {
            let mut info = TransactionChangeInfo::default();
            let slots = require(&mut info); // Throws
            transact_log::advance_observed(transaction, &mut info, skip.version_id())?; // Throws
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
        transact_log::advance_observed(transaction, &mut info, version)?; // Throws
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
        new_notifiers.iter().chain(notifiers).for_each(|notifier| notifier.prepare_handover()); // Throws
        state.clean_up_dead_notifiers();
        if !state.notifiers.is_empty() {
            state.handover = Some(self.db().start_read(version)); // Throws
        }
        Ok(())
    }

    /// `package_notifiers(notifiers, target_version)`: waits until the notifiers have results for this version, and
    /// removes those that have nothing to deliver. The result has the version of the others.
    fn package_notifiers(
        &self,
        notifiers: &mut NotifierVec,
        target_version: u64,
    ) -> Result<Option<TransactionRef>, Error> {
        let is_ready = |notifiers: &NotifierVec| {
            let state = lock(&self.notifiers.state);
            let is_up_to_date = state.handover.as_ref().is_some_and(|handover| handover.version() >= target_version);
            notifiers.iter().all(|notifier| !notifier.has_callbacks() || (notifier.has_run() && is_up_to_date))
        };
        if !is_ready(notifiers) {
            let _running = lock(&self.notifiers.running);
            // The worker thread may have run them while this waited.
            if !is_ready(notifiers) {
                self.run_async_notifiers()?; // Throws
            }
        }

        let state = lock(&self.notifiers.state);
        // If the notifiers were not run, there is nothing to deliver: they have no callbacks.
        let Some(handover) = state.handover.as_ref().filter(|handover| handover.version() >= target_version) else {
            notifiers.clear();
            return Ok(None);
        };
        notifiers.retain(|notifier| notifier.has_run() && notifier.package_for_delivery()); // Throws
        Ok((!notifiers.is_empty()).then(|| handover.clone()))
    }
}

impl Coordinator {
    /// `register_notifier(notifier)`, for a database of this coordinator.
    pub(crate) fn register_notifier(&self, notifier: Arc<Notifier>) {
        let mut state = lock(&self.shared.notifiers.state);
        notifier.set_initial_transaction(&state.new); // Throws
        state.new.push(notifier);
    }

    /// Waits until the worker thread does not run notifiers, and gives up what those that are not used any more still hold. Without
    /// this, their transactions can last a moment longer than their owner.
    pub(crate) fn settle_notifiers(&self) {
        let _running = lock(&self.shared.notifiers.running);
        self.shared.notifiers.clean_up_dead_notifiers();
    }

    /// `advance_to_ready(database)`: advances the database to the version for which its notifiers have results, and calls them.
    /// Does nothing if they have none.
    pub(crate) fn advance_to_ready(&self, database: &Database) -> Result<(), Error> {
        let transaction = transaction_of(database);
        let current_version = transaction.version();
        let mut notifiers = Vec::new();
        let state = lock(&self.shared.notifiers.state);
        // If there are any new notifiers for this Database then by definition they haven't run yet and aren't ready
        if state.new.iter().any(|notifier| notifier.is_for_database(database)) {
            return Ok(());
        }
        for notifier in state.notifiers.iter().filter(|notifier| notifier.is_for_database(database)) {
            // If the notifier hasn't run it isn't ready and we should do nothing
            if !notifier.has_run() {
                return Ok(());
            }
            // `package_for_delivery()` returning false indicates that the notifier has been unregistered but not yet
            // cleaned up, so it effectively doesn't exist
            if notifier.package_for_delivery() {
                notifiers.push(notifier.clone()); // Throws
            }
        }
        let handover = state.handover.clone();
        drop(state);

        // If we have no notifiers for this Database, just advance to latest
        if notifiers.is_empty() {
            return transact_log::advance(&transaction, database.binding_context(), NotifierPackage::default());
        }
        // If we have notifiers but no transaction, then they've never run before. If the notifiers are for a version
        // before the one of this Database, we have to wait for them.
        let Some(handover) = handover.filter(|handover| handover.version() >= current_version) else { return Ok(()) };
        if handover.version() == current_version {
            notifiers.iter().for_each(|notifier| notifier.after_advance()); // Throws
            return Ok(());
        }
        // We have notifiers for a newer version, so advance to that
        let package = NotifierPackage { notifiers, pin: Some(handover), package: None };
        transact_log::advance(&transaction, database.binding_context(), package)
    }

    /// `advance_to_latest(database)`: advances the database to the latest version, and calls its notifiers. True if the version
    /// changed.
    pub(crate) fn advance_to_latest(&self, database: &Database) -> Result<bool, Error> {
        let transaction = transaction_of(database);
        let mut notifiers = lock(&self.shared.notifiers.state).of_database(database);
        let pin = self.shared.package_notifiers(&mut notifiers, db_get_version_of_latest_snapshot(&self.db()))?; // Throws
        let old_version = transaction.version();
        transact_log::advance(
            &transaction,
            database.binding_context(),
            NotifierPackage { notifiers, pin, package: None },
        )?;
        Ok(!database.is_closed() && old_version != transaction.version())
    }

    /// `promote_to_write(database)`: starts to write at the latest version, and calls the notifiers.
    pub(crate) fn promote_to_write(&self, database: &Database) -> Result<(), Error> {
        let notifiers = lock(&self.shared.notifiers.state).of_database(database);
        let package = |notifiers: &mut NotifierVec, version| self.shared.package_notifiers(notifiers, version);
        let package = NotifierPackage { notifiers, pin: None, package: Some(&package) };
        transact_log::begin(&transaction_of(database), database.binding_context(), package)
    }

    /// `process_available_async(database)`: calls the notifiers that have results for the version of the database.
    pub(crate) fn process_available_async(&self, database: &Database) {
        let current_version = database.current_transaction_version().map(|version| version.version);
        let state = lock(&self.shared.notifiers.state);
        let Some(handover) = &state.handover else { return };
        if current_version.is_some_and(|version| version != handover.version()) {
            return;
        }
        let of_database = state.notifiers.iter().filter(|notifier| notifier.is_for_database(database));
        let notifiers: NotifierVec =
            of_database.filter(|notifier| notifier.has_run() && notifier.package_for_delivery()).cloned().collect(); // Throws
        drop(state);
        // No version to advance to, so just deliver the notifications.
        if !notifiers.is_empty() {
            notifiers.iter().for_each(|notifier| notifier.after_advance()); // Throws
        }
    }

    /// `commit_write(database, commit_to_disk)`: commits the write transaction of the database.
    pub(crate) fn commit_write(&self, database: &Database, commit_to_disk: bool) -> Result<(), Error> {
        let transaction = transaction_of(database);
        {
            // Need to acquire this lock before committing or another process could perform a write and notify us before
            // we get the chance to set the skip version
            let mut state = lock(&self.shared.notifiers.state);
            commit_and_continue_as_read(&transaction, commit_to_disk)?;

            // Don't need to check `new` because those don't skip versions
            let mut of_database = state.notifiers.iter().filter(|notifier| notifier.is_for_database(database));
            if of_database.any(|notifier| notifier.has_callbacks()) {
                state.skip_version = Some(transaction.duplicate()); // Throws
            }
        }
        if let Some(context) = database.binding_context() {
            context.did_change(database.current_transaction_version().map(|version| version.version));
            // Throws
        }
        Ok(())
    }
}
