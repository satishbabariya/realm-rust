//! `object-store/shared_realm.cpp`: a [`Database`] is a file as one thread sees it, in the version of its transaction.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) mod config;
pub(crate) mod coordinator;
mod key_path;
mod schema;
mod writes;

pub(crate) use config::{InitializationFunction, MigrationFunction, DatabaseConfig};
pub(crate) use key_path::create_key_path_array;
pub(crate) use writes::{delete_files, invalid_encryption_key};

use core::cell::{Cell, OnceCell, RefCell};
use core::ops::Deref;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Weak};

use crate::error::{noexcept, Error, OrThrow};
use crate::db::{db_get_number_of_versions, p_uint};
pub(crate) use crate::db::{TransactionRef, VersionId};
use crate::error_codes::code;
use crate::object_store::binding_context::BindingContext;
use crate::object_store::scheduler::{make_default, Scheduler};
use crate::object_store::schema::{Schema, SubsetMode};
use crate::shared_cell::SharedCell;
use crate::throw::{throw, throw_format, Class};
use crate::transaction::{get_commit_size, prepare_for_close, Stage};
use coordinator::Coordinator;
use writes::AsyncQueues;

/// `SchemaMode`
const MODE_AUTOMATIC: u8 = 0;
const MODE_IMMUTABLE: u8 = 1;
const MODE_READ_ONLY: u8 = 2;
const MODE_SOFT_RESET: u8 = 3;
const MODE_HARD_RESET: u8 = 4;
const MODE_ADDITIVE_DISCOVERED: u8 = 5;
const MODE_ADDITIVE_EXPLICIT: u8 = 6;
const MODE_MANUAL: u8 = 7;

/// `ObjectStore::NotVersioned`
const NOT_VERSIONED: u64 = u64::MAX;

// ---------------------------------------------------------------------------
// References to a database
// ---------------------------------------------------------------------------

/// `SharedDatabase`
#[derive(Clone)]
pub(crate) struct DatabaseRef(Arc<Database>);

impl DatabaseRef {
    pub(crate) fn downgrade(&self) -> WeakDatabaseRef {
        WeakDatabaseRef(Arc::downgrade(&self.0))
    }
}

impl Deref for DatabaseRef {
    type Target = Database;
    fn deref(&self) -> &Database {
        &self.0
    }
}

/// A weak reference to a [`Database`].
#[derive(Clone)]
pub(crate) struct WeakDatabaseRef(Weak<Database>);

impl WeakDatabaseRef {
    pub(crate) fn upgrade(&self) -> Option<DatabaseRef> {
        self.0.upgrade().map(DatabaseRef)
    }

    fn is_expired(&self) -> bool {
        self.0.strong_count() == 0
    }

    /// True if this is a pointer to `database`, even if that is being dropped.
    fn is_for(&self, database: &Database) -> bool {
        core::ptr::eq(self.0.as_ptr(), database)
    }
}

// ---------------------------------------------------------------------------
// Database
// ---------------------------------------------------------------------------

/// An optional value in a [`SharedCell`], with a flag that says without the lock whether there is one. The checks that
/// every access of an object makes only read the flag.
struct OptionCell<T> {
    cell: SharedCell<Option<T>>,
    is_some: AtomicBool,
}

impl<T> Default for OptionCell<T> {
    fn default() -> Self {
        OptionCell { cell: SharedCell::new(None), is_some: AtomicBool::new(false) }
    }
}

impl<T: Clone> OptionCell<T> {
    fn get(&self) -> Option<T> {
        self.cell.get()
    }

    /// Calls `read`, which must not use the cell.
    fn with<R>(&self, read: impl FnOnce(&Option<T>) -> R) -> R {
        self.cell.with(read)
    }

    /// Replaces the value. The old one is dropped when the cell has the new one: its destructor can use the cell.
    fn set(&self, value: Option<T>) {
        let is_some = value.is_some();
        let old = self.cell.replace(value);
        self.is_some.store(is_some, Ordering::Release);
        drop(old);
    }

    fn is_some(&self) -> bool {
        self.is_some.load(Ordering::Acquire)
    }
}

/// `realm::Realm`
///
/// Only its own thread uses it. Databases that are frozen are an exception: all threads can read them at the same time, which
/// is why what they read is in [`SharedCell`]s.
///
/// The user can drop the last reference to a database in a callback, so what calls the user has a reference of its own. The
/// fields are in the order in which C++ drops them.
pub(crate) struct Database {
    binding_context: RefCell<Option<Rc<BindingContext>>>,
    queues: AsyncQueues,
    /// The schema in the file, if it has changed, until the coordinator knows it.
    new_schema: RefCell<Option<Schema>>,
    schema: SharedCell<Arc<Schema>>,
    transaction: OptionCell<TransactionRef>,
    scheduler: SharedCell<Option<Arc<dyn Scheduler>>>,
    config: SharedCell<DatabaseConfig>,
    /// `config.schema_mode` and `config.automatic_change_notifications`, which the checks of each read use: these
    /// need no lock.
    mode: AtomicU8,
    automatic_notifications: AtomicBool,
    /// `None` when the database is closed.
    coordinator: OptionCell<Arc<Coordinator>>,
    this: OnceCell<WeakDatabaseRef>,

    frozen_version: Option<VersionId>,
    auto_refresh: Cell<bool>,
    schema_version: Cell<u64>,
    /// The last version that is known to have this schema.
    schema_transaction_version: Cell<u64>,
    /// Whether the schema is that of the file, and not one that the user has set.
    dynamic_schema: Cell<bool>,
    /// How many functions are running that send notifications.
    sending_notifications: Cell<usize>,
}

/// `class CountGuard`: counts how many of them there are.
struct CountGuard<'a>(&'a Cell<usize>);

impl<'a> CountGuard<'a> {
    fn new(count: &'a Cell<usize>) -> Self {
        count.set(count.get() + 1);
        CountGuard(count)
    }
}

impl Drop for CountGuard<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

#[cold]
fn throw_wrong_transaction_state(message: &[u8]) -> ! {
    throw(Class::WrongTransactionState, code::WrongTransactionState, message)
}

impl Database {
    /// `make_shared_database(config, version, coordinator)`
    fn make_shared(config: DatabaseConfig, version: Option<VersionId>, coordinator: Arc<Coordinator>) -> DatabaseRef {
        #[allow(clippy::arc_with_non_send_sync)] // Only frozen databases are for more than one thread.
        let database = DatabaseRef(Arc::new(Database::new(config, version, coordinator))); // Throws
        let _ = database.this.set(database.downgrade());
        database
    }

    /// `Database(config, version, coordinator)`
    fn new(config: DatabaseConfig, frozen_version: Option<VersionId>, coordinator: Arc<Coordinator>) -> Database {
        let database = Database {
            binding_context: RefCell::default(),
            queues: AsyncQueues::default(),
            new_schema: RefCell::default(),
            schema: SharedCell::default(),
            transaction: OptionCell::default(),
            scheduler: SharedCell::new(config.scheduler.clone()),
            mode: AtomicU8::new(config.schema_mode),
            automatic_notifications: AtomicBool::new(config.automatic_change_notifications),
            config: SharedCell::new(config),
            coordinator: OptionCell::default(),
            this: OnceCell::new(),
            frozen_version,
            auto_refresh: Cell::new(frozen_version.is_none()),
            schema_version: Cell::new(NOT_VERSIONED),
            schema_transaction_version: Cell::new(u64::MAX),
            dynamic_schema: Cell::new(true),
            sending_notifications: Cell::new(0),
        };
        if frozen_version.is_none() {
            if let Some(cached) = coordinator.cached_schema() {
                database.schema.set(Arc::new(cached.schema));
                database.schema_version.set(cached.version);
                database.schema_transaction_version.set(cached.transaction_version);
            } else {
                database.transaction.set(Some(coordinator.begin_read(VersionId::LATEST, false))); // Throws
                database.read_schema_from_group_if_needed().or_throw();
                let transaction_version = database.schema_transaction_version.get();
                coordinator.cache_schema(&database.schema(), database.schema_version(), transaction_version);
                database.transaction.set(None);
            }
        }
        database.coordinator.set(Some(coordinator));
        database
    }

    /// `shared_from_this()`
    fn to_ref(&self) -> DatabaseRef {
        self.this.get().and_then(WeakDatabaseRef::upgrade).expect("the database is in use")
    }

    /// `get_shared_database(config)`
    pub(crate) fn open(config: DatabaseConfig) -> Result<DatabaseRef, Error> {
        Coordinator::for_path(&config.path).get_database(config, None)
    }

    /// `get_shared_database(ThreadSafeReference, scheduler)`: a database that another thread gave to this one.
    pub(crate) fn bind_to_thread(database: DatabaseRef, scheduler: Option<Arc<dyn Scheduler>>) -> Result<DatabaseRef, Error> {
        let scheduler = scheduler.unwrap_or_else(make_default);
        let config = database.config.get();
        let coordinator = Coordinator::for_path(&config.path);
        if let Some(cached) = coordinator.cached_database(&config, &scheduler)? {
            return Ok(cached);
        }
        database.scheduler.set(Some(scheduler));
        coordinator.bind_to_context(&database);
        Ok(database)
    }

    // --- The settings ---

    fn mode(&self) -> u8 {
        self.mode.load(Ordering::Relaxed)
    }

    fn subset_mode(&self) -> SubsetMode {
        self.config.with(|config| config.schema_subset_mode)
    }

    fn is_immutable(&self) -> bool {
        self.mode() == MODE_IMMUTABLE
    }

    pub(crate) fn is_frozen(&self) -> bool {
        self.frozen_version.is_some()
    }

    pub(crate) fn schema(&self) -> Arc<Schema> {
        self.schema.get()
    }

    pub(crate) fn schema_version(&self) -> u64 {
        self.schema_version.get()
    }

    /// The callbacks of the database, if it ever had any.
    pub(crate) fn binding_context(&self) -> Option<Rc<BindingContext>> {
        self.binding_context.borrow().clone()
    }

    /// The callbacks of the database, to add one.
    pub(crate) fn binding_context_or_new(&self) -> Rc<BindingContext> {
        self.binding_context.borrow_mut().get_or_insert_default().clone()
    }

    /// The coordinator. The database must be open.
    pub(crate) fn coordinator(&self) -> Arc<Coordinator> {
        self.coordinator.get().expect("the database is open")
    }

    // --- The transaction ---

    /// `transaction()`, which begins to read if there is none. Throws if the database is closed.
    pub(crate) fn transaction(&self) -> TransactionRef {
        self.verify_open(); // Throws
        if let Some(transaction) = self.current_transaction() {
            return transaction;
        }
        self.begin_read(self.frozen_version.unwrap_or(VersionId::LATEST)); // Throws
        self.current_transaction().expect("there is a transaction now")
    }

    /// `transaction_ref()`: the transaction, if there is one.
    pub(crate) fn current_transaction(&self) -> Option<TransactionRef> {
        self.transaction.get()
    }

    /// `is_in_read_transaction()`
    pub(crate) fn has_transaction(&self) -> bool {
        self.transaction.is_some()
    }

    /// `duplicate()`: another transaction with the version of this database, which must have one.
    pub(crate) fn duplicate_transaction(&self) -> TransactionRef {
        let version = self.read_transaction_version(); // Throws
        self.coordinator().begin_read(version, self.is_frozen()) // Throws
    }

    /// `begin_read(version)`
    pub(crate) fn begin_read(&self, version: VersionId) {
        let transaction = self.coordinator().begin_read(version, self.is_frozen()); // Throws
        self.transaction.set(Some(transaction.clone()));
        self.add_schema_change_handler(&transaction);
        drop(transaction);
        self.read_schema_from_group_if_needed().or_throw();
    }

    fn stage(&self) -> Option<Stage> {
        self.transaction.with(|transaction| transaction.as_ref().map(|transaction| transaction.stage()))
    }

    pub(crate) fn is_in_transaction(&self) -> bool {
        !self.is_immutable() && self.stage() == Some(Stage::Writing)
    }

    pub(crate) fn is_in_async_transaction(&self) -> bool {
        !self.is_immutable() && self.current_transaction().is_some_and(|transaction| transaction.is_async())
    }

    // --- Checks ---

    /// `is_closed()`
    pub(crate) fn is_closed(&self) -> bool {
        !self.has_transaction() && !self.coordinator.is_some()
    }

    pub(crate) fn verify_thread(&self) {
        let is_on_thread = |scheduler: &Option<Arc<dyn Scheduler>>| scheduler.as_ref().is_none_or(|it| it.is_on_thread());
        if !self.scheduler.with(is_on_thread) {
            throw(Class::LogicError, code::WrongThread, text!("Database accessed from incorrect thread.").as_bytes());
        }
    }

    pub(crate) fn verify_open(&self) {
        if self.is_closed() {
            throw(Class::LogicError, code::ClosedDatabase, text!("Cannot access a database that has been closed.").as_bytes());
        }
    }

    /// `verify_notifications_available(true)`: fails if a notifier cannot find changes for this database.
    pub(crate) fn check_notifications_available(&self) -> Result<(), Error> {
        let message: &[u8] = if self.is_frozen() {
            b"Notifications are not available on frozen collections since they do not change."
        } else if self.is_immutable() {
            text!("Cannot create asynchronous query for immutable databases").as_bytes()
        } else if self.current_transaction().is_some_and(|transaction| get_commit_size(&transaction) > 0) {
            b"Cannot create asynchronous query after making changes in a write transaction."
        } else {
            return Ok(());
        };
        Err(crate::db::wrong_transaction_state(message))
    }

    /// `verify_notifications_available(false)`: whether to have a notifier that nobody has asked for.
    pub(crate) fn are_notifications_available(&self) -> bool {
        // Don't create implicit notifiers inside write transactions even if we could as it wouldn't actually be used
        !self.is_frozen() && !self.is_immutable() && !self.is_in_transaction()
    }

    pub(crate) fn can_deliver_notifications(&self) -> bool {
        let is_automatic = !self.is_immutable() && self.automatic_notifications.load(Ordering::Relaxed);
        // `can_invoke` can call the user, so it runs without the lock.
        is_automatic && self.scheduler.get().is_some_and(|scheduler| scheduler.can_invoke())
    }

    fn check_can_create_write_transaction(&self) {
        self.verify_thread(); // Throws
        self.verify_open(); // Throws
        if matches!(self.mode(), MODE_IMMUTABLE | MODE_READ_ONLY) {
            throw_wrong_transaction_state(text!("Can't perform transactions on read-only databases.").as_bytes());
        }
        if self.is_frozen() {
            throw_wrong_transaction_state(text!("Can't perform transactions on a frozen database").as_bytes());
        }
        let max = self.config.with(|config| config.max_number_of_active_versions);
        let number = self.get_number_of_versions(); // Throws
        if number > max {
            let format = c_text!("Number of active versions (%1) in the database exceeded the limit of %2");
            throw_format(Class::WrongTransactionState, code::WrongTransactionState, format, &[p_uint(number), p_uint(max)]);
        }
    }

    // --- Versions ---

    /// `read_transaction_version()`. The database must have a transaction, or be closed.
    pub(crate) fn read_transaction_version(&self) -> VersionId {
        self.verify_thread(); // Throws
        self.verify_open(); // Throws
        self.current_transaction().expect("the database has a transaction").version_id()
    }

    /// `current_transaction_version()`: the version that the database reads, if there is one.
    pub(crate) fn current_transaction_version(&self) -> Option<VersionId> {
        self.current_transaction().map(|transaction| transaction.version_id()).or(self.frozen_version)
    }

    pub(crate) fn get_number_of_versions(&self) -> u64 {
        self.verify_open(); // Throws
        db_get_number_of_versions(&self.coordinator().db()) // Throws
    }

    /// `latest_snapshot_version()`: the version that the last commit made, if this has a transaction.
    pub(crate) fn latest_snapshot_version(&self) -> Option<u64> {
        self.current_transaction().map(|transaction| transaction.version_of_latest_snapshot())
    }

    // --- Freezing, compaction and closing ---

    pub(crate) fn freeze(&self) -> Result<DatabaseRef, Error> {
        self.transaction(); // Throws. Freezing requires a read transaction
        self.coordinator().freeze_database(self)
    }

    /// `compact()`: false if other databases prevent it.
    pub(crate) fn compact(&self) -> Result<bool, Error> {
        self.verify_thread(); // Throws
        self.verify_open(); // Throws
        if matches!(self.mode(), MODE_IMMUTABLE | MODE_READ_ONLY) {
            return Err(crate::db::wrong_transaction_state(text!("Can't compact a read-only database").as_bytes()));
        }
        if self.is_in_transaction() {
            return Err(crate::db::wrong_transaction_state(text!("Can't compact a database within a write transaction").as_bytes()));
        }
        self.transaction.set(None);
        self.coordinator().db().compact()
    }

    pub(crate) fn close(&self) {
        if self.is_closed() {
            return;
        }
        if let Some(coordinator) = self.coordinator.get() {
            coordinator.unregister_database(self);
        }
        self.do_invalidate(); // Throws
        // The destructors of the callbacks call the user, so the database must not have them any more then.
        let context = self.binding_context.take();
        drop(context);
        self.coordinator.set(None);
        self.scheduler.set(None);
        let config = DatabaseConfig::default();
        self.mode.store(config.schema_mode, Ordering::Relaxed);
        self.automatic_notifications.store(config.automatic_change_notifications, Ordering::Relaxed);
        self.config.set(config);
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        noexcept(|| {
            if let Some(transaction) = self.current_transaction() {
                // Wait for potential syncing to finish
                prepare_for_close(&transaction);
                drop(transaction);
                self.call_completion_callbacks();
            }
            if let Some(coordinator) = self.coordinator.get() {
                coordinator.unregister_database(self);
            }
        });
    }
}
