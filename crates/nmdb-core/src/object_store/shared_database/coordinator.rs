//! `object-store/impl/realm_coordinator.cpp`: a [`Coordinator`] has what all databases of a file share, which are the
//! database, the settings, the schema and the notifiers.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) mod notify;

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock, Weak};

use super::*;
use crate::db::open::db_close;
use crate::db::{db_get_version_of_latest_snapshot, p_bytes, CommitListener, DbRef, OpenSettings};
use crate::file::file_remove;
use crate::object_store::collection_notifier::lock;
use crate::object_store::external_commit_helper::{normalize_dir, ExternalCommitHelper};
use crate::object_store::scheduler::make_frozen;
use crate::terminate::terminate;
use crate::throw::format;
use crate::transaction::commit;
use notify::Notifiers;

const COORDINATOR_CPP: &str = cpp_file!("/object-store/impl/realm_coordinator.cpp");

// ---------------------------------------------------------------------------
// Coordinator
// ---------------------------------------------------------------------------

/// `Coordinator`
///
/// The threads of all databases of the file use it, and the thread that waits for new versions uses [`Shared`].
pub(crate) struct Coordinator {
    shared: Arc<Shared>,
    /// Tells all processes, this one too, that there is a new version. There is none if there are no notifications.
    helper: OnceLock<Arc<ExternalCommitHelper>>,
    schema_cache: Mutex<SchemaCache>,
}

/// What the thread that waits for new versions uses.
#[derive(Default)]
struct Shared {
    notifiers: Notifiers,
    state: Mutex<State>,
    /// `None` until the first database is opened.
    db: SharedCell<Option<DbRef>>,
}

// SAFETY: other threads only use what they can. A database of another thread is only used through its weak pointer, whose
// counts are atomic, and its thread drops it. `Scheduler` and `DB` are for all threads. The functions in the settings can
// be called on all threads, and what notifiers have for the thread of their database is only used there.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

#[derive(Default)]
struct State {
    databases: Vec<RegisteredDatabase>,
    /// Those of the first database.
    config: DatabaseConfig,
}

/// `WeakDatabaseNotifier`: a database that is open.
struct RegisteredDatabase {
    database: WeakDatabaseRef,
    /// Whether others that open the file on the same thread can get this database.
    cache: bool,
    scheduler: Option<Arc<dyn Scheduler>>,
}

impl RegisteredDatabase {
    fn new(database: &DatabaseRef, cache: bool) -> Self {
        RegisteredDatabase { database: database.downgrade(), cache, scheduler: database.scheduler.get() }
    }

    /// `is_cached_for_scheduler(scheduler)`
    fn is_cached_for(&self, scheduler: &dyn Scheduler) -> bool {
        self.cache && self.scheduler.as_ref().is_some_and(|own| own.is_same_as(scheduler)) // Throws
    }

    /// `notify()`: has the database look for the new version, on its thread.
    fn notify(&self) {
        if let Some(scheduler) = &self.scheduler {
            let database = self.database.clone();
            scheduler.invoke(Box::new(move || {
                if let Some(database) = database.upgrade() {
                    database.notify() // Throws
                }
            })); // Throws
        }
    }
}

#[derive(Default)]
struct SchemaCache {
    schema: Option<Schema>,
    version: Option<u64>,
    /// The first and the last transaction that is known to have this schema.
    transaction_versions: (u64, u64),
}

/// What the databases of a file know about its schema.
pub(super) struct CachedSchema {
    pub(super) schema: Schema,
    pub(super) version: u64,
    /// The last transaction that is known to have this schema.
    pub(super) transaction_version: u64,
}

/// `s_coordinators_per_path`
static COORDINATORS: Mutex<BTreeMap<Vec<u8>, Weak<Coordinator>>> = Mutex::new(BTreeMap::new());

fn mismatched_config(fmt: &core::ffi::CStr, config: &DatabaseConfig) -> Error {
    Error::new(Class::LogicError, code::MismatchedConfig, format(fmt, &[p_bytes(&config.path)]))
}

/// An error if no database can have these settings.
fn check_config(config: &DatabaseConfig) -> Result<(), Error> {
    let refuse_if = |is_wrong: bool, message: &[u8]| match is_wrong {
        true => Err(Error::new(Class::InvalidArgument, code::IllegalCombination, message)),
        false => Ok(()),
    };
    let mode = config.schema_mode;
    let has_migration = config.migration_function.is_some();
    let has_initialization = config.initialization_function.is_some();
    let key = config.encryption_key()?;
    let is_additive = matches!(mode, MODE_ADDITIVE_DISCOVERED | MODE_ADDITIVE_EXPLICIT);
    refuse_if(is_additive && has_migration, text!("Databases opened in Additive-only schema mode do not use a migration function").as_bytes())?;
    let is_immutable = mode == MODE_IMMUTABLE;
    refuse_if(is_immutable && has_migration, text!("Databases opened in immutable mode do not use a migration function").as_bytes())?;
    let is_read_only = mode == MODE_READ_ONLY;
    refuse_if(is_read_only && has_migration, text!("Databases opened in read-only mode do not use a migration function").as_bytes())?;
    refuse_if(is_immutable && has_initialization, text!("Databases opened in immutable mode do not use an initialization function").as_bytes())?;
    refuse_if(is_read_only && has_initialization, text!("Databases opened in read-only mode do not use an initialization function").as_bytes())?;
    let lacks_version = config.schema.is_some() && config.schema_version == NOT_VERSIONED;
    refuse_if(lacks_version, b"A schema version must be specified when the schema is specified")?;
    refuse_if(config.in_memory && key.is_some(), text!("Encryption is not supported for in-memory databases").as_bytes())
}

/// The database that was found for these settings, unless nothing has read its schema yet. An error if its schema is another
/// one.
fn check_cached_database(database: &Option<DatabaseRef>, config: &DatabaseConfig) -> Result<Option<DatabaseRef>, Error> {
    let Some(database) = database.as_ref().filter(|database| database.schema_version() != NOT_VERSIONED) else { return Ok(None) };
    if config.schema.as_ref().is_some_and(|schema| *schema != *database.schema()) {
        let fmt = c_text!("Database at path '%1' already opened on current thread with different schema.");
        return Err(mismatched_config(fmt, config));
    }
    Ok(Some(database.clone()))
}

impl Coordinator {
    /// `get_coordinator(path)`: the coordinator of this file.
    pub(crate) fn for_path(path: &[u8]) -> Arc<Self> {
        let mut coordinators = lock(&COORDINATORS);
        if let Some(coordinator) = coordinators.get(path).and_then(Weak::upgrade) {
            return coordinator;
        }
        let coordinator = Arc::new(Coordinator {
            shared: Arc::default(),
            helper: OnceLock::new(),
            schema_cache: Mutex::default(),
        });
        coordinators.insert(path.into(), Arc::downgrade(&coordinator));
        coordinator
    }

    /// The database. A database of this coordinator must be open.
    pub(super) fn db(&self) -> DbRef {
        self.shared.db()
    }

    // --- Databases ---

    /// `set_config(config)`: takes the settings of the first database. Those of the others must fit.
    fn set_config(&self, state: &mut State, config: &DatabaseConfig) -> Result<(), Error> {
        check_config(config)?;
        if state.databases.iter().all(|registered| registered.database.is_expired()) {
            state.config = DatabaseConfig { scheduler: None, ..config.clone() };
            return Ok(());
        }
        let first = &mut state.config;
        let refuse_if = |is_different: bool, format| match is_different {
            true => Err(mismatched_config(format, config)),
            false => Ok(()),
        };
        let (mode, first_mode) = (config.schema_mode, first.schema_mode);
        refuse_if(
            (mode == MODE_IMMUTABLE) != (first_mode == MODE_IMMUTABLE),
            c_text!("Database at path '%1' already opened with different read permissions."),
        )?;
        refuse_if(
            first.in_memory != config.in_memory,
            c_text!("Database at path '%1' already opened with different inMemory settings."),
        )?;
        refuse_if(
            first.encryption_key != config.encryption_key,
            c_text!("Database at path '%1' already opened with a different encryption key."),
        )?;
        refuse_if(mode != first_mode, c_text!("Database at path '%1' already opened with a different schema mode."))?;
        let version = lock(&self.schema_cache).version;
        refuse_if(
            config.schema.is_some() && version.is_some_and(|version| version != config.schema_version),
            c_text!("Database at path '%1' already opened with different schema version."),
        )?;
        first.cache = config.cache;
        Ok(())
    }

    /// `do_get_cached_database(config, scheduler)`: an open database that these settings can share. The caller must use
    /// [`check_cached_database`], and must unlock the state before it drops the result.
    fn find_cached_database(state: &State, config: &DatabaseConfig, scheduler: Option<&dyn Scheduler>) -> Option<DatabaseRef> {
        let scheduler = scheduler.filter(|_| config.cache)?;
        let mut cached = state.databases.iter().filter(|registered| registered.is_cached_for(scheduler)); // Throws
        cached.find_map(|registered| registered.database.upgrade())
    }

    /// `get_cached_database(config, scheduler)`
    pub(super) fn cached_database(&self, config: &DatabaseConfig, scheduler: &Arc<dyn Scheduler>) -> Result<Option<DatabaseRef>, Error> {
        let found = Self::find_cached_database(&lock(&self.shared.state), config, Some(&**scheduler)); // Throws
        check_cached_database(&found, config)
    }

    /// `get_database(config, version)`: opens a database. With a version, it is frozen.
    pub(crate) fn get_database(self: &Arc<Self>, mut config: DatabaseConfig, version: Option<VersionId>) -> Result<DatabaseRef, Error> {
        let scheduler = config.scheduler.get_or_insert_with(|| version.map_or_else(make_default, |it| make_frozen(it.version)));
        let scheduler = scheduler.clone();
        // These are dropped after the state is unlocked, because the destructor of a database locks it.
        let (cached, database);
        let mut state = lock(&self.shared.state);
        self.set_config(&mut state, &config)?;
        cached = Self::find_cached_database(&state, &config, Some(&*scheduler)); // Throws
        if let Some(cached) = check_cached_database(&cached, &config)? {
            return Ok(cached);
        }

        self.open_db(&state.config)?;
        let mut schema = config.schema.take();
        let migration = config.migration_function.take();
        let initialization = config.initialization_function.take();
        let (cache, schema_version) = (config.cache, config.schema_version);
        database = Database::make_shared(config, version, self.clone()); // Throws
        state.databases.push(RegisteredDatabase::new(&database, cache));
        if cache && version.is_some() {
            // Other threads can get this database when the state is unlocked, so its schema must be complete by then.
            if let Some(schema) = schema.take() {
                database.update_schema(schema, 0, None, None, false)?;
            }
        }
        drop(state);

        if let Some(schema) = schema {
            database.update_schema(schema, schema_version, migration.as_ref(), initialization.as_ref(), false)?;
        }
        if version.is_some() {
            database.transaction(); // Throws
        }
        Ok(database.clone())
    }

    /// `freeze_database(source_database)`: a database that always has the version that `source` has now.
    pub(super) fn freeze_database(self: &Arc<Self>, source: &Database) -> Result<DatabaseRef, Error> {
        // These are dropped after the state is unlocked, because the destructor of a database locks it.
        let (cached, database);
        let mut state = lock(&self.shared.state);
        let version = source.read_transaction_version(); // Throws
        let scheduler = make_frozen(version.version);
        let config = source.config.get();
        cached = Self::find_cached_database(&state, &config, Some(&*scheduler));
        if let Some(cached) = check_cached_database(&cached, &config)? {
            return Ok(cached);
        }
        let cache = config.cache;
        database = Database::make_shared(DatabaseConfig { scheduler: Some(scheduler), ..config }, Some(version), self.clone()); // Throws
        database.copy_schema_from(source);
        state.databases.push(RegisteredDatabase::new(&database, cache));
        drop(state);
        Ok(database.clone())
    }

    /// `bind_to_context(database)`: the scheduler of the database has changed.
    pub(super) fn bind_to_context(&self, database: &Database) {
        let mut state = lock(&self.shared.state);
        let Some(registered) = state.databases.iter_mut().find(|registered| registered.database.is_for(database)) else {
            terminate(c_text!("Invalid database passed to bind_to_context()"), COORDINATOR_CPP, 412)
        };
        registered.scheduler = database.scheduler.get();
    }

    /// `unregister_database(database)`
    pub(super) fn unregister_database(&self, database: &Database) {
        let mut state = lock(&self.shared.state);
        // Normally the thread that waits for new versions does this
        if !state.config.automatic_change_notifications {
            self.shared.notifiers.clean_up_dead_notifiers();
        }
        state.databases.retain(|registered| !registered.database.is_expired() && !registered.database.is_for(database));
    }

    // --- The database ---

    /// `open_db()`: opens the database, if it is not open yet. The caller must have locked the state.
    fn open_db(&self, config: &DatabaseConfig) -> Result<(), Error> {
        if self.shared.db.with(Option::is_some) {
            return Ok(());
        }
        if config.force_sync_history {
            terminate(c_text!("Database was not built with sync enabled"), COORDINATOR_CPP, 467);
        }
        let resets_file = matches!(config.schema_mode, MODE_SOFT_RESET | MODE_HARD_RESET);
        let fallback_path = &config.fifo_files_fallback_path;
        let temp_dir = (!fallback_path.is_empty()).then(|| normalize_dir(fallback_path));
        let settings = OpenSettings {
            path: &config.path,
            encryption_key: config.encryption_key()?,
            in_memory: config.in_memory,
            is_immutable: config.schema_mode == MODE_IMMUTABLE,
            allow_file_format_upgrade: !config.disable_format_upgrade && !resets_file,
            temp_dir: temp_dir.as_deref(),
        };
        let db = DbRef::open(&settings).or_else(|error| {
            let is_format = matches!(error.class(), Class::UnsupportedFileFormatVersion | Class::FileFormatUpgradeRequired);
            if !resets_file || !is_format {
                return Err(error);
            }
            file_remove(&config.path)?;
            DbRef::open(&settings)
        })?;
        self.shared.db.set(Some(db.clone()));

        if let Some(should_compact) = &config.should_compact_on_launch_function {
            let (mut free_space, mut used_space) = (0, 0);
            // getting stats requires committing a write transaction beforehand.
            if let Some(transaction) = db.try_start_write() {
                commit(&transaction)?;
                (free_space, used_space) = db.space();
            }
            if free_space > 0 && should_compact(free_space + used_space, used_space) {
                db.compact()?;
            }
        }

        if config.schema_mode != MODE_IMMUTABLE && config.automatic_change_notifications {
            // The helper stays when the file is deleted and made again.
            if self.helper.get().is_none() {
                let shared = self.shared.clone();
                let on_change = Arc::new(move || shared.on_change());
                let helper = ExternalCommitHelper::new(&config.path, fallback_path, on_change)?;
                // The state is locked, so no other thread sets it.
                _ = self.helper.set(Arc::new(helper));
            }
            let listener: Option<Weak<dyn CommitListener>> = self.helper.get().map(|helper| Arc::downgrade(helper) as _);
            listener.into_iter().for_each(|listener| db.add_commit_listener(listener));
        }
        Ok(())
    }

    /// `delete_and_reopen()`: deletes the file, and makes a new one.
    pub(super) fn delete_and_reopen(&self) -> Result<(), Error> {
        let state = lock(&self.shared.state);
        // If this fails, because other databases still read, the database stays.
        // SAFETY: only databases use the database, and the one that calls this has ended its transaction.
        unsafe { db_close(&self.db(), false) }?;
        self.shared.db.take();
        file_remove(&state.config.path)?;
        self.open_db(&state.config)
    }

    /// `begin_read(version, frozen_transaction)`
    pub(super) fn begin_read(&self, version: VersionId, is_frozen: bool) -> TransactionRef {
        if is_frozen {
            self.db().start_frozen(version) // Throws
        } else {
            self.db().start_read(version) // Throws
        }
    }

    /// `can_advance(database)`: true if there is a newer version.
    pub(crate) fn can_advance(&self, database: &Database) -> bool {
        database.schema_transaction_version.get() != db_get_version_of_latest_snapshot(&self.db())
    }

    /// `wake_up_notifier_worker()`: has the notifiers run on their thread, because there is a new one.
    pub(crate) fn wake_up_notifier_worker(&self) {
        if let Some(helper) = self.helper.get() {
            helper.notify_others() // Throws
        }
    }

    // --- The schema ---

    /// `get_cached_schema(schema, schema_version, transaction)`
    pub(super) fn cached_schema(&self) -> Option<CachedSchema> {
        let cache = lock(&self.schema_cache);
        cache.schema.as_ref().map(|schema| CachedSchema {
            schema: schema.clone(),
            version: cache.version.unwrap_or(NOT_VERSIONED),
            transaction_version: cache.transaction_versions.1,
        })
    }

    /// `cache_schema(new_schema, new_schema_version, transaction_version)`
    pub(super) fn cache_schema(&self, new_schema: &Schema, new_version: u64, transaction_version: u64) {
        let mut cache = lock(&self.schema_cache);
        if transaction_version < cache.transaction_versions.1 || new_schema.is_empty() || new_version == NOT_VERSIONED {
            return;
        }
        *cache = SchemaCache {
            schema: Some(new_schema.clone()),
            version: Some(new_version),
            transaction_versions: (transaction_version, transaction_version),
        };
    }

    /// `clear_schema_cache_and_set_schema_version(new_schema_version)`
    pub(super) fn clear_schema_cache(&self, new_version: u64) {
        let mut cache = lock(&self.schema_cache);
        cache.schema = None;
        cache.version = Some(new_version).filter(|version| *version != NOT_VERSIONED);
    }

    /// `advance_schema_cache(previous, next)`: the schema has not changed between these transactions.
    pub(super) fn advance_schema_cache(&self, previous: u64, next: u64) {
        let mut cache = lock(&self.schema_cache);
        let (first, last) = cache.transaction_versions;
        if cache.schema.is_some() && next >= first {
            cache.transaction_versions = (previous.min(first), next.max(last));
        }
    }
}

impl Drop for Coordinator {
    fn drop(&mut self) {
        lock(&COORDINATORS).retain(|_, coordinator| coordinator.strong_count() != 0);
        noexcept(|| {
            // After this, no other thread uses what the coordinator has.
            if let Some(helper) = self.helper.take() {
                if let Some(db) = self.shared.db.get() {
                    let listener: Weak<dyn CommitListener> = Arc::downgrade(&helper) as _;
                    db.remove_commit_listener(&listener);
                }
            }
            // The user can still have references to the notifiers. They must not have the database any more.
            self.shared.notifiers.release_data();
        });
    }
}

impl Shared {
    fn db(&self) -> DbRef {
        self.db.get().expect("a database of the file is open")
    }
}
