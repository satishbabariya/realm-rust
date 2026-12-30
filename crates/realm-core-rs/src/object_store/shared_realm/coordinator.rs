//! `object-store/impl/realm_coordinator.cpp`: a [`RealmCoordinator`] has what all realms of a file share, which are the
//! database, the settings, the schema and the notifiers.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) mod notify;

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock, Weak};

use super::*;
use crate::catch::{catch, catchable};
use crate::cxx::with_string;
use crate::db::open::db_close;
use crate::db::{db_get_version_of_latest_snapshot, p_bytes, CommitListener, DbRef, OpenSettings};
use crate::file::file_remove;
use crate::object_store::collection_notifier::lock;
use crate::object_store::external_commit_helper::{normalize_dir, ExternalCommitHelper};
use crate::object_store::scheduler::make_frozen;
use crate::terminate::terminate_at;
use crate::transaction::commit;
use notify::Notifiers;

const REALM_COORDINATOR_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/impl/realm_coordinator.cpp\0");

catchable! {
    /// `realm::FileFormatUpgradeRequired`
    struct FileFormatUpgradeRequired: Exception => realm_rs_catch_upgrade_required, "_ZTIN5realm25FileFormatUpgradeRequiredE"
}
catchable! {
    /// `realm::UnsupportedFileFormatVersion`
    struct UnsupportedFileFormatVersion: Exception => realm_rs_catch_unsupported_format, "_ZTIN5realm28UnsupportedFileFormatVersionE"
}

// ---------------------------------------------------------------------------
// The start of the process
// ---------------------------------------------------------------------------

type InitFn = extern "C" fn();

/// Allocates what the parser never frees before anything else is allocated, as C++ does: what the process has allocated
/// so far shows in the unused bytes of files.
#[used]
#[link_section = ".init_array"]
static EARLY_INIT: InitFn = early_init;

extern "C" fn early_init() {
    // SAFETY: this is called once, before other code of this crate.
    unsafe { crate::parser::driver::init_statics() }
}

// ---------------------------------------------------------------------------
// RealmCoordinator
// ---------------------------------------------------------------------------

/// `RealmCoordinator`
///
/// The threads of all realms of the file use it, and the thread that waits for new versions uses [`Shared`].
pub(crate) struct RealmCoordinator {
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
    /// `None` until the first realm is opened.
    db: SharedCell<Option<DbRef>>,
}

// SAFETY: other threads only use what they can. A realm of another thread is only used through its weak pointer, whose
// counts are atomic, and its thread drops it. `Scheduler` and `DB` are for all threads. The functions in the settings can
// be called on all threads, and what notifiers have for the thread of their realm is only used there.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

#[derive(Default)]
struct State {
    realms: Vec<RegisteredRealm>,
    /// Those of the first realm.
    config: RealmConfig,
}

/// `WeakRealmNotifier`: a realm that is open.
struct RegisteredRealm {
    realm: WeakRealmRef,
    /// Whether others that open the file on the same thread can get this realm.
    cache: bool,
    scheduler: Option<Arc<dyn Scheduler>>,
}

impl RegisteredRealm {
    fn new(realm: &RealmRef, cache: bool) -> Self {
        RegisteredRealm { realm: realm.downgrade(), cache, scheduler: realm.scheduler.get() }
    }

    /// `is_cached_for_scheduler(scheduler)`
    fn is_cached_for(&self, scheduler: &dyn Scheduler) -> bool {
        self.cache && self.scheduler.as_ref().is_some_and(|own| own.is_same_as(scheduler)) // Throws
    }

    /// `notify()`: has the realm look for the new version, on its thread.
    fn notify(&self) {
        if let Some(scheduler) = &self.scheduler {
            let realm = self.realm.clone();
            scheduler.invoke(Box::new(move || {
                if let Some(realm) = realm.upgrade() {
                    realm.notify() // Throws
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

/// What the realms of a file know about its schema.
pub(super) struct CachedSchema {
    pub(super) schema: Schema,
    pub(super) version: u64,
    /// The last transaction that is known to have this schema.
    pub(super) transaction_version: u64,
}

/// `s_coordinators_per_path`
static COORDINATORS: Mutex<BTreeMap<Vec<u8>, Weak<RealmCoordinator>>> = Mutex::new(BTreeMap::new());

fn throw_mismatched_config(format: &core::ffi::CStr, config: &RealmConfig) -> ! {
    throw_format(Class::LogicError, code::MismatchedConfig, format, &[p_bytes(&config.path)])
}

/// Throws if no realm can have these settings.
fn check_config(config: &RealmConfig) {
    let refuse_if = |is_wrong: bool, message: &[u8]| {
        if is_wrong {
            throw(Class::InvalidArgument, code::IllegalCombination, message)
        }
    };
    let mode = config.schema_mode;
    let has_migration = config.migration_function.is_some();
    let has_initialization = config.initialization_function.is_some();
    let key = config.encryption_key(); // Throws
    let is_additive = matches!(mode, MODE_ADDITIVE_DISCOVERED | MODE_ADDITIVE_EXPLICIT);
    refuse_if(is_additive && has_migration, b"Realms opened in Additive-only schema mode do not use a migration function");
    let is_immutable = mode == MODE_IMMUTABLE;
    refuse_if(is_immutable && has_migration, b"Realms opened in immutable mode do not use a migration function");
    let is_read_only = mode == MODE_READ_ONLY;
    refuse_if(is_read_only && has_migration, b"Realms opened in read-only mode do not use a migration function");
    refuse_if(is_immutable && has_initialization, b"Realms opened in immutable mode do not use an initialization function");
    refuse_if(is_read_only && has_initialization, b"Realms opened in read-only mode do not use an initialization function");
    let lacks_version = config.schema.is_some() && config.schema_version == NOT_VERSIONED;
    refuse_if(lacks_version, b"A schema version must be specified when the schema is specified");
    refuse_if(config.in_memory && key.is_some(), b"Encryption is not supported for in-memory realms");
}

/// The realm that was found for these settings, unless nothing has read its schema yet. Throws if its schema is another
/// one.
fn check_cached_realm(realm: &Option<RealmRef>, config: &RealmConfig) -> Option<RealmRef> {
    let realm = realm.as_ref().filter(|realm| realm.schema_version() != NOT_VERSIONED)?;
    if config.schema.as_ref().is_some_and(|schema| *schema != *realm.schema()) {
        throw_mismatched_config(
            c"Realm at path '%1' already opened on current thread with different schema.",
            config,
        );
    }
    Some(realm.clone())
}

impl RealmCoordinator {
    /// `get_coordinator(path)`: the coordinator of this file.
    pub(crate) fn for_path(path: &[u8]) -> Arc<Self> {
        let mut coordinators = lock(&COORDINATORS);
        if let Some(coordinator) = coordinators.get(path).and_then(Weak::upgrade) {
            return coordinator;
        }
        let coordinator = Arc::new(RealmCoordinator {
            shared: Arc::default(),
            helper: OnceLock::new(),
            schema_cache: Mutex::default(),
        });
        coordinators.insert(path.into(), Arc::downgrade(&coordinator));
        coordinator
    }

    /// The database. A realm of this coordinator must be open.
    pub(super) fn db(&self) -> DbRef {
        self.shared.db()
    }

    // --- Realms ---

    /// `set_config(config)`: takes the settings of the first realm. Those of the others must fit.
    fn set_config(&self, state: &mut State, config: &RealmConfig) {
        check_config(config); // Throws
        if state.realms.iter().all(|registered| registered.realm.is_expired()) {
            state.config = RealmConfig { scheduler: None, ..config.clone() };
            return;
        }
        let first = &mut state.config;
        let refuse_if = |is_different: bool, format| {
            if is_different {
                throw_mismatched_config(format, config)
            }
        };
        let (mode, first_mode) = (config.schema_mode, first.schema_mode);
        refuse_if(
            (mode == MODE_IMMUTABLE) != (first_mode == MODE_IMMUTABLE),
            c"Realm at path '%1' already opened with different read permissions.",
        );
        refuse_if(
            first.in_memory != config.in_memory,
            c"Realm at path '%1' already opened with different inMemory settings.",
        );
        refuse_if(
            first.encryption_key != config.encryption_key,
            c"Realm at path '%1' already opened with a different encryption key.",
        );
        refuse_if(mode != first_mode, c"Realm at path '%1' already opened with a different schema mode.");
        let version = lock(&self.schema_cache).version;
        refuse_if(
            config.schema.is_some() && version.is_some_and(|version| version != config.schema_version),
            c"Realm at path '%1' already opened with different schema version.",
        );
        first.cache = config.cache;
    }

    /// `do_get_cached_realm(config, scheduler)`: an open realm that these settings can share. The caller must use
    /// [`check_cached_realm`], and must unlock the state before it drops the result.
    fn find_cached_realm(state: &State, config: &RealmConfig, scheduler: Option<&dyn Scheduler>) -> Option<RealmRef> {
        let scheduler = scheduler.filter(|_| config.cache)?;
        let mut cached = state.realms.iter().filter(|registered| registered.is_cached_for(scheduler)); // Throws
        cached.find_map(|registered| registered.realm.upgrade())
    }

    /// `get_cached_realm(config, scheduler)`
    pub(super) fn cached_realm(&self, config: &RealmConfig, scheduler: &Arc<dyn Scheduler>) -> Option<RealmRef> {
        let found = Self::find_cached_realm(&lock(&self.shared.state), config, Some(&**scheduler)); // Throws
        check_cached_realm(&found, config) // Throws
    }

    /// `get_realm(config, version)`: opens a realm. With a version, it is frozen.
    pub(crate) fn get_realm(self: &Arc<Self>, mut config: RealmConfig, version: Option<VersionId>) -> RealmRef {
        let scheduler = config.scheduler.get_or_insert_with(|| version.map_or_else(make_default, |it| make_frozen(it.version)));
        let scheduler = scheduler.clone();
        // These are dropped after the state is unlocked, because the destructor of a realm locks it.
        let (cached, realm);
        let mut state = lock(&self.shared.state);
        self.set_config(&mut state, &config); // Throws
        cached = Self::find_cached_realm(&state, &config, Some(&*scheduler)); // Throws
        if let Some(cached) = check_cached_realm(&cached, &config) {
            return cached; // Throws
        }

        self.open_db(&state.config); // Throws
        let mut schema = config.schema.take();
        let migration = config.migration_function.take();
        let initialization = config.initialization_function.take();
        let (cache, schema_version) = (config.cache, config.schema_version);
        realm = Realm::make_shared(config, version, self.clone()); // Throws
        state.realms.push(RegisteredRealm::new(&realm, cache));
        if cache && version.is_some() {
            // Other threads can get this realm when the state is unlocked, so its schema must be complete by then.
            if let Some(schema) = schema.take() {
                realm.update_schema(schema, 0, None, None, false); // Throws
            }
        }
        drop(state);

        if let Some(schema) = schema {
            realm.update_schema(schema, schema_version, migration.as_ref(), initialization.as_ref(), false); // Throws
        }
        if version.is_some() {
            realm.transaction(); // Throws
        }
        realm.clone()
    }

    /// `freeze_realm(source_realm)`: a realm that always has the version that `source` has now.
    pub(super) fn freeze_realm(self: &Arc<Self>, source: &Realm) -> RealmRef {
        // These are dropped after the state is unlocked, because the destructor of a realm locks it.
        let (cached, realm);
        let mut state = lock(&self.shared.state);
        let version = source.read_transaction_version(); // Throws
        let scheduler = make_frozen(version.version);
        let config = source.config.get();
        cached = Self::find_cached_realm(&state, &config, Some(&*scheduler));
        if let Some(cached) = check_cached_realm(&cached, &config) {
            return cached; // Throws
        }
        let cache = config.cache;
        realm = Realm::make_shared(RealmConfig { scheduler: Some(scheduler), ..config }, Some(version), self.clone()); // Throws
        realm.copy_schema_from(source);
        state.realms.push(RegisteredRealm::new(&realm, cache));
        drop(state);
        realm.clone()
    }

    /// `bind_to_context(realm)`: the scheduler of the realm has changed.
    pub(super) fn bind_to_context(&self, realm: &Realm) {
        let mut state = lock(&self.shared.state);
        let Some(registered) = state.realms.iter_mut().find(|registered| registered.realm.is_for(realm)) else {
            terminate_at(c"Invalid Realm passed to bind_to_context()", REALM_COORDINATOR_CPP, 412)
        };
        registered.scheduler = realm.scheduler.get();
    }

    /// `unregister_realm(realm)`
    pub(super) fn unregister_realm(&self, realm: &Realm) {
        let mut state = lock(&self.shared.state);
        // Normally the thread that waits for new versions does this
        if !state.config.automatic_change_notifications {
            self.shared.notifiers.clean_up_dead_notifiers();
        }
        state.realms.retain(|registered| !registered.realm.is_expired() && !registered.realm.is_for(realm));
    }

    // --- The database ---

    /// `open_db()`: opens the database, if it is not open yet. The caller must have locked the state.
    fn open_db(&self, config: &RealmConfig) {
        if self.shared.db.with(Option::is_some) {
            return;
        }
        if config.force_sync_history {
            terminate_at(c"Realm was not built with sync enabled", REALM_COORDINATOR_CPP, 467);
        }
        let resets_file = matches!(config.schema_mode, MODE_SOFT_RESET | MODE_HARD_RESET);
        let fallback_path = &config.fifo_files_fallback_path;
        let temp_dir = (!fallback_path.is_empty()).then(|| normalize_dir(fallback_path));
        let settings = OpenSettings {
            path: &config.path,
            encryption_key: config.encryption_key(),
            in_memory: config.in_memory,
            is_immutable: config.schema_mode == MODE_IMMUTABLE,
            allow_file_format_upgrade: !config.disable_format_upgrade && !resets_file,
            temp_dir: temp_dir.as_deref(),
        };
        let mut db = None;
        let mut open = || {
            catch::<UnsupportedFileFormatVersion>(
                || db = Some(DbRef::open(&settings)), // Throws
                |exception| {
                    if !resets_file {
                        exception.rethrow() // Throws
                    }
                },
            );
        };
        catch::<FileFormatUpgradeRequired>(&mut open, |exception| {
            if !resets_file {
                exception.rethrow() // Throws
            }
        });
        let db = db.unwrap_or_else(|| {
            with_string(&config.path, |path| file_remove(path)); // Throws
            DbRef::open(&settings) // Throws
        });
        self.shared.db.set(Some(db.clone()));

        if let Some(should_compact) = &config.should_compact_on_launch_function {
            let (mut free_space, mut used_space) = (0, 0);
            // getting stats requires committing a write transaction beforehand.
            if let Some(transaction) = db.try_start_write() {
                commit(&transaction); // Throws
                (free_space, used_space) = db.space();
            }
            if free_space > 0 && should_compact(free_space + used_space, used_space) {
                db.compact(); // Throws
            }
        }

        if config.schema_mode != MODE_IMMUTABLE && config.automatic_change_notifications {
            // The helper stays when the file is deleted and made again.
            let listener: Weak<dyn CommitListener> = Arc::downgrade(self.helper.get_or_init(|| {
                let shared = self.shared.clone();
                let on_change = Arc::new(move || shared.on_change());
                Arc::new(ExternalCommitHelper::new(&config.path, fallback_path, on_change)) // Throws
            })) as _;
            db.add_commit_listener(listener);
        }
    }

    /// `delete_and_reopen()`: deletes the file, and makes a new one.
    pub(super) fn delete_and_reopen(&self) {
        let state = lock(&self.shared.state);
        // If this throws, because other realms still read, the database stays.
        // SAFETY: only realms use the database, and the one that calls this has ended its transaction.
        unsafe { db_close(&self.db(), 0) }; // Throws
        self.shared.db.take();
        with_string(&state.config.path, |path| file_remove(path)); // Throws
        self.open_db(&state.config); // Throws
    }

    /// `begin_read(version, frozen_transaction)`
    pub(super) fn begin_read(&self, version: VersionId, is_frozen: bool) -> TransactionRef {
        if is_frozen {
            self.db().start_frozen(version) // Throws
        } else {
            self.db().start_read(version) // Throws
        }
    }

    /// `can_advance(realm)`: true if there is a newer version.
    pub(super) fn can_advance(&self, realm: &Realm) -> bool {
        realm.schema_transaction_version.get() != db_get_version_of_latest_snapshot(&self.db())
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

impl Drop for RealmCoordinator {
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
        self.db.get().expect("a realm of the file is open")
    }
}
