//! Port of `object-store/impl/collection_notifier.cpp`: finds out what changed in an object, a collection or the
//! results of a query, and gives that to callbacks.
//!
//! A [`Notifier`] is used on two threads. The coordinator runs it on its worker thread. There it reads its own
//! transaction, which only the [`Worker`] has. The thread of the `Realm` adds and removes callbacks, and calls them.
//!
//! In C++ this is a class, from which those for the kinds of source are derived. Here they implement [`Source`].

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use core::ops::Deref;
use core::sync::atomic::{AtomicBool, Ordering};
use std::fmt::Write;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::change_info::TransactionChangeInfo;
use super::collection_change_builder::{CollectionChangeBuilder, CollectionChangeSet};
use super::deep_change_checker::{find_related_tables, Changes, DeepChangeChecker, KeyPathArray, RelatedTable};
use super::index_set::IndexSet;
use super::object_changeset::ObjectChangeSet;
use super::results_notifier::Delivery;
use super::shared_realm::coordinator::wake_up_notifier_worker;
use super::shared_realm::{read_transaction_version, transaction, transaction_ref, verify_thread, VersionId, R_COORD};
use crate::db::txn::TransactionRef;
use crate::logger::{Logger, CAT_NOTIFICATION};
use crate::query::inline::rd;
use crate::shared_ptr::SharedPtr;
use crate::table::Table;
use crate::transaction::Transaction;
use crate::types::Printable;

/// `mutex.lock()`. A callback can leave with a C++ exception, which does not make the data wrong.
pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------
// The realm and the logger
// ---------------------------------------------------------------------------

/// A `std::shared_ptr<Realm>` that is not null.
#[derive(Clone)]
pub(crate) struct RealmRef(SharedPtr);

impl RealmRef {
    /// # Safety
    /// `realm` must have a `Realm`, that is not closed.
    pub(crate) unsafe fn new(realm: SharedPtr) -> Self {
        RealmRef(realm)
    }

    fn verify_thread(&self) {
        // SAFETY: the pointer has a realm.
        unsafe { verify_thread(self.0.get()) } // Throws
    }

    /// The transaction, if the realm is not closed.
    fn transaction(&self) -> Option<TransactionRef> {
        let mut result = SharedPtr::null();
        // SAFETY: the pointer has a realm. Its transaction is null or a `Transaction`.
        unsafe {
            transaction_ref(&mut result.0, self.0.get());
            (!result.get().is_null()).then(|| TransactionRef::new(result))
        }
    }

    /// `read_transaction_version()`, if there is a read transaction.
    pub(super) fn read_version(&self) -> Option<VersionId> {
        // SAFETY: the pointer has a realm.
        unsafe { (!transaction(self.0.get()).is_null()).then(|| read_transaction_version(self.0.get())) } // Throws
    }

    /// `Realm::Internal::get_coordinator(realm).wake_up_notifier_worker()`
    fn wake_up_notifier_worker(&self) {
        // SAFETY: a realm that is not closed has a coordinator.
        unsafe { wake_up_notifier_worker(rd(self.0.get(), R_COORD)) } // Throws
    }
}

const DEBUG: i32 = 2;
const TRACE: i32 = 1;

/// The logger of the database, if it logs messages about notifications.
pub(super) struct NotificationLogger(SharedPtr);

impl NotificationLogger {
    fn new(transaction: &Transaction) -> Option<Self> {
        let logger = transaction.db().shared_logger();
        // We only have logging at debug and trace levels
        transaction
            .db()
            .logger()
            .is_some_and(|logger| logger.would_log(CAT_NOTIFICATION.get(), DEBUG))
            .then_some(NotificationLogger(logger))
    }

    fn log(&self, level: i32, format: &CStr, args: &[Printable]) {
        self.log_format(CAT_NOTIFICATION.get(), level, format, args) // Throws
    }

    /// Whether messages without a category are logged at the debug level.
    pub(super) fn is_debugging(&self) -> bool {
        self.would_log(self.category(), DEBUG)
    }
}

impl Deref for NotificationLogger {
    type Target = Logger;
    fn deref(&self) -> &Logger {
        // SAFETY: the pointer has a logger.
        unsafe { &*self.0.get().cast() }
    }
}

fn microseconds(time: Duration) -> Printable<'static> {
    Printable::int(time.as_micros() as i64)
}

fn log_changes(logger: &NotificationLogger, changes: &CollectionChangeSet, description: &[u8], elapsed: Duration) {
    let args = [Printable::bytes(description), microseconds(elapsed)];
    logger.log(DEBUG, c"Delivering notifications for %1 after %2 us", &args); // Throws
    if !logger.would_log(logger.category(), TRACE) {
        return;
    }
    let log_indices = |change: &str, indices: &IndexSet| {
        if indices.is_empty() {
            return;
        }
        let mut text = String::new();
        for range in indices.ranges() {
            let separator = if text.is_empty() { "" } else { "," };
            let last = range.end - 1;
            let result = if last > range.start {
                write!(text, "{separator}[{},{last}]", range.start)
            } else {
                write!(text, "{separator}{last}")
            };
            result.expect("a string can be written");
        }
        let count = Printable::uint(indices.len() as u64);
        let [change, text] = [change, &text].map(|text| Printable::bytes(text.as_bytes()));
        logger.log(TRACE, c"   %1 %2: %3", &[count, change, text]); // Throws
    };
    if changes.is_empty() {
        logger.log(TRACE, c"   No changes", &[]);
    } else if changes.collection_root_was_deleted {
        logger.log(TRACE, c"   collection deleted", &[]);
    } else if changes.collection_was_cleared {
        logger.log(TRACE, c"   collection cleared", &[]);
    } else {
        log_indices("deletions", &changes.deletions);
        log_indices("insertions", &changes.insertions);
        log_indices("modifications", &changes.modifications);
    }
}

// ---------------------------------------------------------------------------
// Sources
// ---------------------------------------------------------------------------

/// `add_required_change_info(info)`: what a source needs to know.
#[derive(Default)]
pub(super) struct Required<'a> {
    /// The result of `add_collection`.
    pub(super) slot: Option<usize>,
    /// The table with the objects of the source, if it matters which objects can be reached from there.
    pub(super) root_table: Option<&'a Table>,
    /// Whether the changes of these objects are needed.
    pub(super) needs_objects: bool,
}

/// What a notifier watches, as it is in the transaction of the worker.
pub(super) trait Source {
    /// `reattach()`: from now on this uses another transaction, that has the same version.
    fn reattach(&mut self, _transaction: &Transaction) {}

    /// Adds a collection to `info`, before the transaction advances. `state` is that of the notifier.
    fn require<'a>(&'a self, transaction: &'a Transaction, info: &mut TransactionChangeInfo, state: State)
        -> Required<'a>;

    /// `run()`: finds out what changed.
    fn run(&mut self, transaction: &Transaction, run: Run<'_>);

    /// `do_prepare_handover(transaction)`: gives results to the thread of the `Realm`.
    fn prepare_handover(&mut self, _transaction: &Transaction, _delivery: &Delivery) {}
}

/// The source of a notifier that is not in use any more.
struct Released;

impl Source for Released {
    fn require<'a>(&'a self, _: &'a Transaction, _: &mut TransactionChangeInfo, _: State) -> Required<'a> {
        Required::default()
    }
    fn run(&mut self, _: &Transaction, _: Run<'_>) {}
}

#[derive(Clone, Copy)]
pub(super) struct State {
    /// Whether the results of a run were given to the other thread.
    pub(super) has_run: bool,
    pub(super) has_callbacks: bool,
    pub(super) is_alive: bool,
}

/// What a source uses while it runs.
pub(super) struct Run<'a> {
    pub(super) state: State,
    pub(super) changes: &'a mut CollectionChangeBuilder,
    pub(super) objects: ObjectChanges<'a>,
    pub(super) delivery: &'a Delivery,
    has_reported_deletion: &'a mut bool,
    notifier: &'a Notifier,
}

impl<'a> Run<'a> {
    /// `report_collection_root_is_deleted()`: only the first time.
    pub(super) fn report_deletion(&mut self) {
        if !core::mem::replace(self.has_reported_deletion, true) {
            self.changes.collection_root_was_deleted = true;
        }
    }

    /// Logs how long this takes until the result is dropped.
    pub(super) fn log_duration(&self, name: &'static CStr) -> RunLogger<'a> {
        RunLogger { notifier: self.notifier, name, start: Instant::now() }
    }

    /// Whether the realm is still in use.
    pub(super) fn has_realm(&self) -> bool {
        lock(&self.notifier.realm).is_some()
    }
}

/// `NotifierRunLogger`
pub(super) struct RunLogger<'a> {
    notifier: &'a Notifier,
    name: &'static CStr,
    start: Instant,
}

impl Drop for RunLogger<'_> {
    fn drop(&mut self) {
        if let Some(logger) = &self.notifier.logger {
            let [name, description] = [self.name.to_bytes(), &self.notifier.description].map(Printable::bytes);
            logger.log(DEBUG, c"%1 %2 ran in %3 us", &[name, description, microseconds(self.start.elapsed())]);
        }
    }
}

// ---------------------------------------------------------------------------
// Changes in objects that can be reached by links
// ---------------------------------------------------------------------------

/// What the callbacks want to know. This is a summary for the worker.
#[derive(Default)]
struct Filters {
    related_tables: Vec<RelatedTable>,
    /// The key paths of all callbacks.
    key_paths: KeyPathArray,
    all_callbacks_filtered: bool,
    any_callbacks_filtered: bool,
}

/// The changes in the objects of all tables.
pub(super) struct ObjectChanges<'a> {
    pub(super) info: Option<&'a TransactionChangeInfo>,
    filters: &'a mut Filters,
    callbacks: &'a Mutex<Callbacks>,
}

/// `get_modification_checker(...)`: whether an object, or one behind its links, was changed.
pub(super) enum ObjectChecker<'a> {
    Unchanged,
    /// The table has no links.
    OneTable(&'a ObjectChangeSet),
    KeyPaths(Changes<'a>),
    Links(DeepChangeChecker<'a>),
    KeyPathsAndLinks(Changes<'a>, DeepChangeChecker<'a>),
}

impl ObjectChecker<'_> {
    pub(super) fn is_changed(&mut self, obj: i64) -> bool {
        match self {
            ObjectChecker::Unchanged => false,
            ObjectChecker::OneTable(changes) => changes.is_modified(obj, &[]),
            ObjectChecker::KeyPaths(changes) => changes.has_changed_columns(obj),
            ObjectChecker::Links(links) => links.is_changed(obj),
            ObjectChecker::KeyPathsAndLinks(changes, links) => changes.has_changed_columns(obj) || links.is_changed(obj),
        }
    }
}

impl Filters {
    /// `update_related_tables(table)`, with the callbacks as they are now.
    fn update(&mut self, root: &Table, callbacks: &mut Callbacks) {
        self.all_callbacks_filtered = true;
        self.any_callbacks_filtered = false;
        self.key_paths.clear();
        for callback in &callbacks.list {
            match &callback.key_paths {
                None => self.all_callbacks_filtered = false,
                Some(key_paths) => {
                    self.any_callbacks_filtered = true;
                    self.key_paths.extend_from_slice(key_paths);
                }
            }
        }
        self.related_tables = find_related_tables(root, &self.key_paths); // Throws
        callbacks.did_modify = false;
    }
}

impl ObjectChanges<'_> {
    /// `any_related_table_was_modified(info)`. An insertion counts too, because a backlink can lead to it.
    pub(super) fn has_any(&self) -> bool {
        self.filters.related_tables.iter().any(|related| {
            let changes = self.info.and_then(|info| info.table(related.table));
            changes.is_some_and(ObjectChangeSet::has_modifications_or_insertions)
        })
    }

    fn of<'b>(&'b self, info: &'b TransactionChangeInfo, root_table: &'b Table) -> Changes<'b> {
        let Filters { related_tables, key_paths, .. } = &*self.filters;
        Changes { info, root_table, related_tables, key_paths }
    }

    /// `get_modification_checker(info, root_table)`
    pub(super) fn checker<'b>(&'b mut self, root_table: &'b Table) -> ObjectChecker<'b> {
        let Some(info) = self.info else { return ObjectChecker::Unchanged };
        // If new links were added to existing tables we need to recalculate our related tables info. This'll also
        // happen for schema changes that don't matter, but making this check more precise than "any schema change at
        // all happened" would mostly just be a source of potential bugs.
        if info.schema_changed {
            self.filters.update(root_table, &mut lock(self.callbacks)); // Throws
        }
        if !self.has_any() {
            return ObjectChecker::Unchanged;
        }
        let changes = self.of(info, root_table);
        let Filters { all_callbacks_filtered, any_callbacks_filtered, .. } = *self.filters;
        let links = || DeepChangeChecker::new(changes, all_callbacks_filtered);
        match (all_callbacks_filtered, any_callbacks_filtered, changes.related_tables) {
            (false, _, [related]) => match info.table(related.table) {
                Some(changes) => ObjectChecker::OneTable(changes),
                None => ObjectChecker::Unchanged,
            },
            (true, ..) => ObjectChecker::KeyPaths(changes),
            (false, true, _) => ObjectChecker::KeyPathsAndLinks(changes, links()),
            (false, false, _) => ObjectChecker::Links(links()),
        }
    }

    /// Whether any callback has key paths, and whether all of them do.
    pub(super) fn are_callbacks_filtered(&self) -> (bool, bool) {
        (self.filters.any_callbacks_filtered, self.filters.all_callbacks_filtered)
    }

    /// `get_object_modification_checker(info, root_table)(obj)`: the columns through which a key path leads to a change.
    pub(super) fn changed_columns(&self, root_table: &Table, obj: i64) -> Vec<i64> {
        self.info.map_or(Vec::new(), |info| self.of(info, root_table).changed_columns(obj)) // Throws
    }
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

/// `CollectionChangeCallback`. It can be called again while it runs.
pub(crate) type Callback = Arc<dyn Fn(&CollectionChangeSet) + Send + Sync>;

/// `NotificationCallback`
struct RegisteredCallback {
    function: Callback,
    /// The changes that the worker found since the last delivery.
    accumulated_changes: CollectionChangeBuilder,
    /// Those that the thread of the `Realm` has taken from there.
    changes_to_deliver: CollectionChangeBuilder,
    /// Without key paths each change counts. With an empty array, the changes in objects do not.
    key_paths: Option<KeyPathArray>,
    token: u64,
    /// The first call is made even if nothing changed.
    initial_delivered: bool,
}

/// `size_t(-1)`: no callback is being called.
const NONE: usize = usize::MAX;

struct Callbacks {
    list: Vec<RegisteredCallback>,
    /// The one that is being called.
    index: usize,
    /// How many of those are left that were there when their changes were prepared. The later ones are not called.
    count: usize,
    next_token: u64,
    /// Whether the worker must summarize the key paths again.
    did_modify: bool,
    /// When the changes were found.
    run_time: Instant,
}

impl Callbacks {
    /// `all_have_filters(callbacks)`, which is true if none of them has key paths.
    fn has_no_key_paths(&self) -> bool {
        self.list.iter().all(|callback| callback.key_paths.is_none())
    }
}

/// The token of a callback. Without it, the callback is not called any more.
///
/// `NotificationToken`
pub(crate) struct NotificationToken {
    notifier: Arc<Notifier>,
    token: u64,
}

impl Drop for NotificationToken {
    fn drop(&mut self) {
        self.notifier.remove_callback(self.token);
    }
}

// ---------------------------------------------------------------------------
// Notifier
// ---------------------------------------------------------------------------

/// What only the worker uses.
struct Worker {
    source: Box<dyn Source>,
    /// It is dropped after the source, which uses it.
    transaction: Option<TransactionRef>,
    /// The changes of the last run.
    changes: CollectionChangeBuilder,
    filters: Filters,
    has_reported_deletion: bool,
}

/// `CollectionNotifier`
pub(crate) struct Notifier {
    /// Until the owner of the notifier is gone.
    realm: Mutex<Option<RealmRef>>,
    is_alive: AtomicBool,
    has_run: AtomicBool,
    has_callbacks: AtomicBool,
    callbacks: Mutex<Callbacks>,
    worker: Mutex<Worker>,
    delivery: Delivery,
    logger: Option<NotificationLogger>,
    /// The source, for messages. It is empty if there is no logger.
    description: Vec<u8>,
}

// SAFETY: what is not safe to use on any thread is
// - the realm, whose reference count is atomic, and which is used on its own thread, or while its version is read,
// - the transactions and accessors of `worker` and `delivery`, which are used by one thread at a time because of the
//   mutexes. Nothing else has them, except for the transaction of the coordinator, which its worker uses as well,
// - the logger, which must be usable on all threads.
unsafe impl Send for Notifier {}
// SAFETY: as above.
unsafe impl Sync for Notifier {}

/// A new source, for [`Notifier::new`].
pub(super) struct NewSource {
    pub(super) source: Box<dyn Source>,
    pub(super) delivery: Delivery,
}

impl Notifier {
    /// `describe` makes the text that is in messages about the source. `message` is one about the creation.
    pub(super) fn new(
        realm: &RealmRef,
        create: impl FnOnce(&Transaction) -> NewSource,
        describe: impl FnOnce(&NotificationLogger) -> Option<Vec<u8>>,
        message: &CStr,
    ) -> Arc<Notifier> {
        let transaction = realm.transaction().expect("the realm is open");
        let logger = NotificationLogger::new(&transaction);
        let description = logger.as_ref().and_then(describe); // Throws
        if let (Some(logger), Some(description)) = (&logger, &description) {
            logger.log(DEBUG, message, &[Printable::bytes(description)]); // Throws
        }
        let NewSource { source, delivery } = create(&transaction); // Throws
        Arc::new(Notifier {
            realm: Mutex::new(Some(realm.clone())),
            is_alive: AtomicBool::new(true),
            has_run: AtomicBool::new(false),
            has_callbacks: AtomicBool::new(false),
            callbacks: Mutex::new(Callbacks {
                list: Vec::new(),
                index: NONE,
                count: NONE,
                next_token: 0,
                did_modify: true,
                run_time: Instant::now(),
            }),
            worker: Mutex::new(Worker {
                source,
                transaction: Some(transaction),
                changes: CollectionChangeBuilder::default(),
                filters: Filters::default(),
                has_reported_deletion: false,
            }),
            delivery,
            logger,
            description: description.unwrap_or_default(),
        })
    }

    pub(crate) fn has_callbacks(&self) -> bool {
        self.has_callbacks.load(Ordering::SeqCst)
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.is_alive.load(Ordering::Acquire)
    }

    pub(crate) fn has_run(&self) -> bool {
        self.has_run.load(Ordering::SeqCst)
    }

    fn state(&self) -> State {
        State { has_run: self.has_run(), has_callbacks: self.has_callbacks(), is_alive: self.is_alive() }
    }

    /// `add_callback(callback, key_paths)`
    pub(crate) fn add_callback(self: &Arc<Self>, function: Callback, key_paths: Option<KeyPathArray>) -> NotificationToken {
        let realm = lock(&self.realm).clone().expect("the notifier is in use");
        realm.verify_thread(); // Throws
        let mut callbacks = lock(&self.callbacks);
        // If we're adding a callback with a keypath filter or if previously all callbacks had filters but this one
        // doesn't we will need to recalculate the related tables on the background thread.
        if key_paths.is_none() || callbacks.has_no_key_paths() {
            callbacks.did_modify = true;
        }
        let token = callbacks.next_token;
        callbacks.next_token += 1;
        callbacks.list.push(RegisteredCallback {
            function,
            accumulated_changes: CollectionChangeBuilder::default(),
            changes_to_deliver: CollectionChangeBuilder::default(),
            key_paths,
            token,
            initial_delivered: false,
        });
        if callbacks.index == NONE {
            // Don't need to wake up if we're already sending notifications
            realm.wake_up_notifier_worker(); // Throws
            self.has_callbacks.store(true, Ordering::SeqCst);
        }
        drop(callbacks);
        NotificationToken { notifier: self.clone(), token }
    }

    fn remove_callback(&self, token: u64) {
        let mut callbacks = lock(&self.callbacks);
        let Some(index) = callbacks.list.iter().position(|callback| callback.token == token) else { return };
        if callbacks.index != NONE && callbacks.index >= index {
            callbacks.index = callbacks.index.wrapping_sub(1);
        }
        callbacks.count = callbacks.count.wrapping_sub(1);
        let old = callbacks.list.remove(index);
        // If we're removing a callback with a keypath filter or the last callback without a keypath filter we will
        // need to recalcuate the related tables on next run.
        if old.key_paths.is_none() || callbacks.has_no_key_paths() {
            callbacks.did_modify = true;
        }
        self.has_callbacks.store(!callbacks.list.is_empty(), Ordering::SeqCst);
        // The callback is dropped without the lock, because that can call code of the user.
        drop(callbacks);
        drop(old);
    }

    /// `unregister()`: the owner of the notifier is gone. The coordinator removes the notifier later.
    fn unregister(&self) {
        // The realm is dropped without the lock.
        let realm = lock(&self.realm).take();
        self.is_alive.store(false, Ordering::Release);
        drop(realm);
    }

    // --- for the coordinator, which has its mutex locked, except in `run` and `after_advance` ---

    pub(crate) fn is_for_realm(&self, realm: *const u8) -> bool {
        lock(&self.realm).as_ref().is_some_and(|this| this.0.get().cast_const() == realm)
    }

    pub(crate) fn version(&self) -> VersionId {
        lock(&self.worker).transaction.as_ref().map_or(VersionId::LATEST, |transaction| transaction.version_id())
    }

    /// `release_data()`: drops what only the worker can use.
    pub(crate) fn release_data(&self) {
        let mut worker = lock(&self.worker);
        worker.source = Box::new(Released);
        self.delivery.clear();
        worker.transaction = None;
    }

    /// `set_initial_transaction(other_notifiers)`: the notifier stops to use the transaction of the realm.
    pub(crate) fn set_initial_transaction(&self, others: &[Arc<Notifier>]) {
        let version = self.version();
        let same_version = others.iter().find(|other| other.version() == version);
        let transaction = same_version.and_then(|other| lock(&other.worker).transaction.clone());
        let transaction = transaction.unwrap_or_else(|| {
            lock(&self.worker).transaction.as_ref().expect("the notifier is in use").duplicate() // Throws
        });
        self.attach_to(transaction);
    }

    /// `attach_to(transaction)`
    pub(crate) fn attach_to(&self, transaction: TransactionRef) {
        let worker = &mut *lock(&self.worker);
        // The old transaction is needed until the end.
        let old = worker.transaction.replace(transaction);
        if let Some(transaction) = &worker.transaction {
            worker.source.reattach(transaction); // Throws
        }
        drop(old);
    }

    /// `add_required_change_info(info)`: the result is for [`run`](Self::run).
    pub(crate) fn add_required_change_info(&self, info: &mut TransactionChangeInfo) -> Option<usize> {
        let Worker { source, transaction, filters, .. } = &mut *lock(&self.worker);
        let transaction = transaction.as_ref()?;
        let Required { slot, root_table, needs_objects } = source.require(transaction, info, self.state()); // Throws
        if let Some(root) = root_table {
            // When adding or removing a callback, the related tables can change due to the way we calculate related
            // tables when key path filters are set, hence we need to recalculate every time the callbacks are changed.
            let mut callbacks = lock(&self.callbacks);
            if callbacks.did_modify {
                filters.update(root, &mut callbacks); // Throws
            }
        }
        if needs_objects {
            filters.related_tables.iter().for_each(|related| info.add_table(related.table));
        }
        slot
    }

    /// `run()`. Without `info` the transaction did not advance.
    pub(crate) fn run(&self, info: Option<&mut TransactionChangeInfo>, slot: Option<usize>) {
        let Worker { source, transaction, changes, filters, has_reported_deletion } = &mut *lock(&self.worker);
        let Some(transaction) = transaction else { return };
        let info = info.map(|info| {
            if let Some(slot) = slot {
                *changes = info.take_changes(slot);
            }
            &*info
        });
        let run = Run {
            state: self.state(),
            changes,
            objects: ObjectChanges { info, filters, callbacks: &self.callbacks },
            delivery: &self.delivery,
            has_reported_deletion,
            notifier: self,
        };
        source.run(transaction, run); // Throws
    }

    /// `prepare_handover()`: gives the changes of the last run to the callbacks.
    pub(crate) fn prepare_handover(&self) {
        let Worker { source, transaction, changes, .. } = &mut *lock(&self.worker);
        if let Some(transaction) = transaction {
            source.prepare_handover(transaction, &self.delivery); // Throws
        }
        let changes = core::mem::take(changes);
        let mut callbacks = lock(&self.callbacks);
        // Only copy the changeset if there's more callbacks that need it
        if let Some((last, others)) = callbacks.list.split_last_mut() {
            others.iter_mut().for_each(|callback| callback.accumulated_changes.merge(changes.clone()));
            last.accumulated_changes.merge(changes);
        }
        self.has_run.store(true, Ordering::SeqCst);
        callbacks.run_time = Instant::now();
    }

    /// `package_for_delivery()`: false if there is nothing to deliver.
    pub(crate) fn package_for_delivery(&self) -> bool {
        // The realm must not change while this uses it.
        if !self.delivery.prepare_to_deliver(lock(&self.realm).as_ref(), self.is_alive()) {
            return false; // Throws
        }
        let mut callbacks = lock(&self.callbacks);
        for callback in &mut callbacks.list {
            // `changes_to_deliver` will normally be empty here. If it's non-empty then that means this was called
            // multiple times without the notification actually being delivered, which can happen if the Realm was
            // refreshed from within a notification callback.
            callback.changes_to_deliver.merge(core::mem::take(&mut callback.accumulated_changes));
        }
        callbacks.count = callbacks.list.len();
        true
    }

    /// `after_advance()`: calls the callbacks.
    pub(crate) fn after_advance(&self) {
        let now = Instant::now();
        let mut callbacks = lock(&self.callbacks);
        callbacks.index = 0;
        while callbacks.index < callbacks.count {
            let index = callbacks.index;
            let Some(callback) = callbacks.list.get_mut(index) else { break };
            if !callback.initial_delivered || !callback.changes_to_deliver.is_empty() {
                callback.initial_delivered = true;
                let changes = core::mem::take(&mut callback.changes_to_deliver).finalize();
                // The callback can remove itself.
                let function = callback.function.clone();
                let elapsed = now.saturating_duration_since(callbacks.run_time);
                drop(callbacks);
                if let Some(logger) = &self.logger {
                    log_changes(logger, &changes, &self.description, elapsed); // Throws
                }
                function(&changes); // Throws
                drop(function);
                callbacks = lock(&self.callbacks);
            }
            callbacks.index = callbacks.index.wrapping_add(1);
        }
        callbacks.index = NONE;
    }

    // --- for `Results` ---

    /// The results that the worker found, for the transaction of the realm.
    pub(super) fn delivery(&self) -> (&Delivery, Option<TransactionRef>) {
        (&self.delivery, lock(&self.realm).as_ref().and_then(RealmRef::transaction))
    }
}

impl Drop for Notifier {
    fn drop(&mut self) {
        self.unregister();
        if let Some(logger) = &self.logger {
            logger.log(DEBUG, c"Notifier %1 gone", &[Printable::bytes(&self.description)]);
        }
    }
}

/// `CollectionNotifier::Handle`: the pointer that the owner of a notifier has. If there is none, all bytes are 0.
#[repr(transparent)]
pub(crate) struct NotifierHandle(Arc<Notifier>);

impl NotifierHandle {
    pub(crate) fn new(notifier: Arc<Notifier>) -> Self {
        NotifierHandle(notifier)
    }

    pub(crate) fn notifier(&self) -> &Arc<Notifier> {
        &self.0
    }
}

impl Drop for NotifierHandle {
    fn drop(&mut self) {
        self.0.unregister();
    }
}
