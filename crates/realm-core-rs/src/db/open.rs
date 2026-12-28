//! `DB::open` (all four), `close`, `~DB`, `compact`, `write_copy`, `create_new_history`,
//! `upgrade_file_format` and `needs_file_format_upgrade`.

use core::ptr::null;

use super::options::{durability, DbOptions};
use super::txn::{db_release_all_read_locks, TransactionRef};
use super::*;
use crate::abi::array::ArrayCell;
use crate::abi::vtable::{name_bytes, si_class_type_info};
use crate::alloc_slab::handle::{Config, SlabAlloc};
use crate::backup_restore::{
    backup_realm_if_needed, cleanup_backups, ctor_c1 as backup_handler_c1, is_accepted_file_format,
    must_restore_from_backup, restore_from_backup, BackupHandler,
};
use crate::catch::{catch, catchable, Caught};
use crate::cxx::{operator_new_array, try_catch_all, with_object_mut, with_string};
use crate::disable_sync_to_disk::get_disable_sync_to_disk;
use crate::exceptions::{
    self, exception_code, invalid_database_construct, throw_file_format_upgrade_required, throw_incompatible_histories,
    throw_incompatible_lock_file, throw_unsupported_file_format_version,
};
use crate::file::{file_move, file_remove, file_sync, get_size, prealloc, resize, rw_unlock, try_make_dir};
use crate::group::handle::Group;
use crate::group::{
    default_table_writer_write_history, default_table_writer_write_names, default_table_writer_write_tables,
    get_free_space_size, get_history_size, get_target_file_format_version_for_session, get_version_and_history_info,
    read_only_version_check, validate_top_array, write_file,
};
use crate::interprocess_condvar::SharedCondVar;
use crate::mutex::RobustMutex;
use crate::replication::history_type_name;
use crate::transaction::replicate::replicate;
use crate::transaction::{close_read_with_lock, commit, upgrade_file_format};
use crate::utilities::millisleep;

catchable! {
    /// `realm::SlabAlloc::Retry`.
    struct Retry => realm_rs_db_catch_retry, "_ZTIN5realm9SlabAlloc5RetryE"
}
catchable! {
    /// `realm::InvalidDatabase`.
    struct InvalidDatabase: Exception => realm_rs_db_catch_invalid_database, "_ZTIN5realm15InvalidDatabaseE"
}
catchable! {
    /// `realm::FileAccessError`.
    struct FileAccessError: Exception => realm_rs_db_catch_file_access, "_ZTIN5realm15FileAccessErrorE"
}

/// The version of the file format that a session with this history needs.
fn target_file_format_version(current: i32, history_type: i32) -> i32 {
    // SAFETY: the function only looks at the numbers.
    unsafe { get_target_file_format_version_for_session(current, history_type) }
}

/// The size of the header of a file, which is all that an empty database has.
const EMPTY_FILE_SIZE: usize = L::SlabAlloc_Header_SIZE;

/// `Replication::HistoryType`
mod history {
    pub(super) const NONE: i32 = 0;
    pub(super) const IN_REALM: i32 = 2;
    pub(super) const SYNC_CLIENT: i32 = 3;
    pub(super) const SYNC_SERVER: i32 = 4;
}

// ---------------------------------------------------------------------------
// SharedInfo destruction (`std::unique_ptr<SharedInfo>`)
// ---------------------------------------------------------------------------

/// `std::unique_ptr<DB::SharedInfo>::~unique_ptr()`
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZNSt10unique_ptrIN5realm2DB10SharedInfoESt14default_deleteIS2_EED2Ev"]
pub unsafe extern "C" fn shared_info_unique_ptr_d2(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { this.cast::<Option<CxxBox<SharedInfo>>>().drop_in_place() }
}
/// # Safety
/// As for [`shared_info_unique_ptr_d2`].
#[export_name = "_ZNSt10unique_ptrIN5realm2DB10SharedInfoESt14default_deleteIS2_EED1Ev"]
pub unsafe extern "C" fn shared_info_unique_ptr_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { shared_info_unique_ptr_d2(this) }
}

// ---------------------------------------------------------------------------
// Random delays
// ---------------------------------------------------------------------------

unsafe extern "C" {
    safe fn getpid() -> i32;
}

/// `std::default_random_engine` (`minstd_rand0`)
struct MinStdRand0(u64);

impl MinStdRand0 {
    const MODULUS: u64 = 0x7fff_ffff;

    fn new() -> Self {
        MinStdRand0(1)
    }
    fn next(&mut self) -> u64 {
        self.0 = (self.0 * 16807) % Self::MODULUS;
        self.0
    }
    fn seed(&mut self, seed: u32) {
        self.0 = (u64::from(seed) % Self::MODULUS).max(1);
    }
}

/// `std::random_device r; r()`
fn random_device_value() -> u32 {
    extern "C-unwind" {
        #[link_name = "_ZNSt13random_device7_M_initERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
        fn random_device_init(this: *mut u8, token: *const u8);
        #[link_name = "_ZNSt13random_device9_M_getvalEv"]
        fn random_device_getval(this: *mut u8) -> u32;
        #[link_name = "_ZNSt13random_device7_M_finiEv"]
        fn random_device_fini(this: *mut u8);
    }
    type Storage = MaybeUninit<[u64; 5000 / 8]>;
    // SAFETY: this constructs the device, which has the size of the storage.
    unsafe {
        with_object_mut(
            |this: *mut Storage| {
                with_string(b"default", |token| random_device_init(this.cast(), (&raw const *token).cast())) // Throws
            },
            |this| random_device_fini(this.cast()),
            |device| random_device_getval((&raw mut *device).cast()), // Throws
        )
    }
}

// ---------------------------------------------------------------------------
// Exceptions
// ---------------------------------------------------------------------------

/// `throw IncompatibleLockFile(path, util::format(fmt, args...))`
#[cold]
fn throw_lock_file(path: &StdString, fmt: &CStr, args: &[Printable]) -> ! {
    let mut message = LocalString::format(fmt, args);
    throw_incompatible_lock_file(path, message.string())
}

/// `throw IncompatibleHistories(util::format(fmt, args...), path)`
#[cold]
fn throw_histories(path: &StdString, fmt: &CStr, args: &[Printable]) -> ! {
    let mut message = LocalString::format(fmt, args);
    throw_incompatible_histories(message.string(), path)
}

/// `throw InvalidDatabase(e.what(), path);` in the handler of `e`.
#[cold]
fn throw_invalid_database(what: &CStr, path: &StdString) -> ! {
    let pending = PendingException::new(L::InvalidDatabase_SIZE); // Throws
    // SAFETY: this constructs the exception. The type info and the destructor are those of the class.
    unsafe {
        with_string(what.to_bytes(), |message| {
            invalid_database_construct(pending.ptr(), message.as_bytes(), path) // Throws
        });
        pending.throw(exceptions::InvalidDatabase::TI.as_ptr().cast(), exceptions::InvalidDatabase::d1)
    }
}

// ---------------------------------------------------------------------------
// DB::open(path, options)
// ---------------------------------------------------------------------------

/// What happened when `open` tried to start or join a session.
enum Attempt {
    Done,
    /// Another process changed something, or this one did: start again.
    Retry,
}

/// The state of [`db_open`].
struct Opening<'a> {
    db: &'a Db,
    path: &'a StdString,
    options: &'a DbOptions,
    lockfile_path: &'a StdString,
    /// The directory for named pipes.
    coordination_dir: &'a StdString,
    lockfile_prefix: &'a StdString,
    /// What the replication of this process expects.
    history_type: i32,
    history_schema_version: i32,
    /// How often a lock file that does not fit may still change.
    retries_left: i32,
    /// From here on: what is in the file.
    top_ref: usize,
    file_format_version: i32,
    target_file_format_version: i32,
    /// -1 if this did not read it.
    stored_history_schema_version: i32,
}

/// `void DB::open(const std::string& path, const DBOptions& options)`
///
/// # Safety
/// Nothing else may use the database yet, and it must not be open. The encryption key in the options must
/// be null or have 64 bytes.
#[export_name = "_ZN5realm2DB4openERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_open(this: &Db, path: &StdString, options: &DbOptions) {
    // SAFETY: same contract.
    unsafe {
        this.db_path.get_mut().copy_assign(path); // Throws
        this.init_logger(options); // Throws
        if let Some(replication) = this.replication() {
            replication.set_logger(this.logger.get().get().cast());
        }
        this.log(LEVEL_DETAIL, c"Open file: %1", &[Printable::bytes(path.as_bytes())]); // Throws
        if options.is_immutable {
            return this.open_immutable(path, options); // Throws
        }
    }

    CoreFile::Lock.with_path(path, |lockfile_path| {
        CoreFile::Management.with_path(path, |coordination_dir| {
            let mut lockfile_prefix = LocalString::concat(coordination_dir.as_bytes(), b"/access_control"); // Throws
            this.alloc.set_read_only(false);
            let replication = this.replication();
            let mut opening = Opening {
                db: this,
                path,
                options,
                lockfile_path,
                coordination_dir,
                lockfile_prefix: lockfile_prefix.string(),
                history_type: replication.map_or(0, |replication| replication.history_type()),
                history_schema_version: replication.map_or(0, |replication| replication.history_schema_version()),
                retries_left: Opening::MAX_RETRIES,
                top_ref: 0,
                file_format_version: 0,
                target_file_format_version: 0,
                stored_history_schema_version: -1,
            };
            // SAFETY: same contract.
            unsafe { opening.open_session() }; // Throws
            opening.log(); // Throws
            // SAFETY: if something throws, nothing uses the database any more.
            let close = OnDrop::new(|| unsafe { db_close(this, 0) });
            opening.upgrade(); // Throws
            close.cancel();
            this.alloc.set_read_only(true);
        })
    })
}

impl Db {
    /// Sets the logger from the options, if they have one.
    ///
    /// # Safety
    /// Nothing else may use the logger.
    unsafe fn init_logger(&self, options: &DbOptions) {
        if !options.logger.get().is_null() {
            // SAFETY: same contract.
            unsafe { self.set_logger_part(&options.logger) } // Throws
        }
    }

    /// Opens a file that nothing changes.
    ///
    /// # Safety
    /// As for [`db_open`].
    unsafe fn open_immutable(&self, path: &StdString, options: &DbOptions) {
        let mut config =
            Config { read_only: true, no_create: true, encryption_key: options.encryption_key, ..Config::DEFAULT };
        // SAFETY: same contract.
        unsafe {
            let top_ref = self.alloc.attach_file(path, &mut config, null_mut()); // Throws
            let detach = OnDrop::new(|| self.alloc.detach());
            read_only_version_check(self.alloc.as_ptr(), top_ref, (&raw const *path).cast()); // Throws
            self.set_fake_read_lock(top_ref, self.alloc.baseline()); // Throws
            detach.cancel();
        }
    }

    /// `m_fake_read_lock_if_immutable = ReadLockInfo::make_fake(top_ref, file_size)`
    ///
    /// # Safety
    /// Nothing else may use the lock.
    unsafe fn set_fake_read_lock(&self, top_ref: usize, file_size: usize) {
        let (top_ref, file_size) = (top_ref as u64, file_size as u64);
        let lock = ReadLockInfo { version: 1, reader_idx: 0, top_ref, file_size, lock_type: LockType::Live };
        let lock = CxxBox::new(lock); // Throws
        // SAFETY: same contract.
        drop(unsafe { self.fake_read_lock_if_immutable.replace(Some(lock)) });
    }

    /// The size of the file with this top array.
    ///
    /// # Safety
    /// `top_ref` must be 0 or the top ref of the attached file.
    unsafe fn file_size_at(&self, top_ref: usize) -> usize {
        if top_ref == 0 {
            return EMPTY_FILE_SIZE;
        }
        // SAFETY: same contract.
        unsafe { self.alloc.with_top_array(top_ref, Group::logical_file_size_in) }
    }
}

/// `set_shared_part(part, lockfile_prefix, name, temp_dir)`: C++ makes the strings also on systems that
/// need no named pipes.
///
/// # Safety
/// `part` must be initialized until the condition variable is closed.
unsafe fn set_condvar_part(
    condvar: &InterprocessCondVar,
    part: &SharedCondVar,
    lockfile_prefix: &[u8],
    name: &[u8],
    temp_dir: &StdString,
) {
    with_string(temp_dir.as_bytes(), |_| {
        with_string(name, |_| {
            // SAFETY: same contract.
            with_string(lockfile_prefix, |_| unsafe { condvar.set_shared_part(part) })
        })
    }) // Throws
}

impl Db {
    /// Sets the shared parts of the two condition variables.
    ///
    /// # Safety
    /// `info` must exist until they are closed.
    unsafe fn set_condvar_parts(&self, info: &SharedInfo, lockfile_prefix: &[u8], temp_dir: &StdString) {
        // SAFETY: same contract.
        unsafe {
            let (new_commit, pick_writer) = (&info.new_commit_available, &info.pick_next_writer);
            set_condvar_part(&self.new_commit_available, new_commit, lockfile_prefix, b"new_commit", temp_dir); // Throws
            set_condvar_part(&self.pick_next_writer, pick_writer, lockfile_prefix, b"pick_writer", temp_dir);
            // Throws
        }
    }
}

impl Opening<'_> {
    const MAX_RETRIES: i32 = 10;

    /// Tries until there is a session.
    ///
    /// # Safety
    /// As for [`db_open`].
    unsafe fn open_session(&mut self) {
        let mut random = MinStdRand0::new();
        loop {
            let used = Self::MAX_RETRIES - self.retries_left;
            if used > 0 {
                if used == 1 {
                    random.seed(random_device_value()); // Throws
                }
                millisleep(random.next() % (used as u64 * 10));
            }
            // SAFETY: same contract.
            if let Attempt::Done = unsafe { self.try_open() } {
                return; // Throws
            }
        }
    }

    /// Opens the lock file and joins the session of the other processes, or starts one.
    ///
    /// # Safety
    /// As for [`db_open`].
    unsafe fn try_open(&mut self) -> Attempt {
        let db = self.db;
        // SAFETY: same contract: only this function uses the file and its map.
        let file = unsafe {
            let file = db.file.get_mut();
            file.open(self.lockfile_path.as_bytes(), L::File_access_ReadWrite, L::File_create_Auto, 0); // Throws
            db.file.get()
        };
        let close = OnDrop::new(|| file.close());
        // SAFETY: as above. When the map goes away, there is no reference to its memory.
        let map = |size| unsafe { db.file_map.get_mut().map(file, L::File_access_ReadWrite, size, 0) }; // Throws
        // SAFETY: as above.
        let unmap = || unsafe { db.file_map.get_mut().unmap() };
        let shared_info = || db.file_map.get().addr().cast::<SharedInfo>();

        // Throws
        if rw_lock(file, 1, 1) {
            // No other process has the file open, so what is in it is old.
            let _unlock = OnDrop::new(|| rw_unlock(file));
            resize(file, 0); // Throws
            prealloc(file, size_of::<SharedInfo>() as i64); // Throws
            map(size_of::<SharedInfo>()); // Throws
            let _unmap = OnDrop::new(unmap);
            let history_type = self.history_type as i8;
            let schema_version = self.history_schema_version as u16;
            // SAFETY: the map has room for the object, and no other process uses it.
            unsafe {
                SharedInfo::construct(shared_info(), self.options.durability, history_type, schema_version); // Throws
                (*shared_info()).init_complete.swap(1, Ordering::SeqCst);
            }
        }

        // The shared lock tells other processes that the file is in use.
        rw_lock(file, 0, 0); // Throws
        let unlock = OnDrop::new(|| rw_unlock(file));
        try_make_dir(self.coordination_dir); // Throws

        let size = match usize::try_from(get_size(file)) {
            Ok(0) | Err(_) => return Attempt::Retry,
            Ok(size) => size.min(size_of::<SharedInfo>()),
        };
        map(size); // Throws
        let unmap = OnDrop::new(unmap);
        // SAFETY: the map has at least one page, and other processes change only what are cells here.
        let info = unsafe { &*shared_info() };
        // Throws
        if info.init_complete.load(Ordering::SeqCst) == 0 || !self.lock_file_fits(info, size) {
            return Attempt::Retry;
        }
        // SAFETY: the mutexes are initialized. `close` or the guards are the last to use them.
        unsafe {
            db.writemutex.set_shared_part(&info.writemutex);
            db.controlmutex.set_shared_part(&info.controlmutex);
            db.versionlist_mutex.set_shared_part(&info.versionlist_mutex);
        }
        if !info.controlmutex.is_valid() {
            throw_lock_file(
                self.path,
                c"Control mutex is invalid. This suggests that incompatible pthread libraries are in use.",
                &[],
            );
        }

        {
            let _lock = db.controlmutex.lock(); // Throws
            // SAFETY: the version manager goes away before the file and the mutex.
            let mut version_manager = Some(unsafe { VersionManagerBox::for_file(file, &db.versionlist_mutex) });
            // SAFETY: same contract.
            if let Attempt::Retry = unsafe { self.attach(info, &mut version_manager) } {
                return Attempt::Retry; // Throws
            }
            unmap.cancel();
            close.cancel();
        }
        unlock.cancel();
        Attempt::Done
    }

    /// Checks that this program can use the lock file, of which `size` bytes are in memory. If not, it may be
    /// that another process creates it, so this only throws after some retries.
    fn lock_file_fits(&mut self, info: &SharedInfo, size: usize) -> bool {
        let (mutex_size, condvar_size) = (size_of::<RobustMutex>(), size_of::<SharedCondVar>());
        let (fmt, found, expected) = if size < size_of::<SharedInfo>() {
            let fmt = c"Architecture mismatch: SharedInfo size is %1 but should be %2.";
            (fmt, size, size_of::<SharedInfo>())
        } else if info.shared_info_version != SHARED_INFO_VERSION {
            let fmt = c"Version mismatch: SharedInfo version is %1 but should be %2.";
            (fmt, info.shared_info_version.into(), SHARED_INFO_VERSION.into())
        } else if usize::from(info.size_of_mutex) != mutex_size {
            let fmt = c"Architecture mismatch: Mutex size is %1 but should be %2.";
            (fmt, info.size_of_mutex.into(), mutex_size)
        } else if usize::from(info.size_of_condvar) != condvar_size {
            let fmt = c"Architecture mismatch: Condition variable size is %1 but should be %2.";
            (fmt, info.size_of_condvar.into(), condvar_size)
        } else {
            return true;
        };
        if self.retries_left != 0 {
            self.retries_left -= 1;
            return false;
        }
        throw_lock_file(self.path, fmt, &[Printable::uint(found as u64), Printable::uint(expected as u64)])
    }

    /// Attaches the database file, and starts or joins the session. Takes the version manager if that is done.
    ///
    /// # Safety
    /// As for [`db_open`]. The control mutex must be locked, and `info` must be the one in the mapped lock
    /// file.
    unsafe fn attach(&mut self, info: &SharedInfo, version_manager: &mut Option<VersionManagerBox>) -> Attempt {
        let (db, options) = (self.db, self.options);
        let versions = version_manager.as_ref().expect("the caller made it");
        let is_first = info.num_participants.get() == 0;
        let mut config = Config {
            encryption_key: options.encryption_key,
            is_shared: true,
            read_only: false,
            no_create: !is_first || options.no_create,
            skip_validate: !is_first,
            session_initiator: is_first,
            clear_file: is_first && options.durability == durability::MEM_ONLY,
            clear_file_on_error: options.clear_on_invalid_file,
            disable_sync: matches!(options.durability, durability::MEM_ONLY | durability::UNSAFE),
        };
        // SAFETY: same contract. The observer goes away with the allocator or later.
        unsafe {
            let observer = EncryptionMarkerObserver::new(versions); // Throws
            drop(db.marker_observer.replace(Some(observer)));
            let attach = || self.top_ref = db.alloc.attach_file(self.path, &mut config, db.write_observer()); // Throws
            if catch::<Retry>(attach, |_| ()) {
                return Attempt::Retry;
            }
        }
        self.file_format_version = db.alloc.committed_file_format_version();
        self.target_file_format_version = target_file_format_version(self.file_format_version, self.history_type);

        let construct_backup = |this| {
            let (accepted, to_be_deleted) = (&options.accepted_versions, &options.to_be_deleted);
            // SAFETY: this constructs the handler.
            unsafe { backup_handler_c1(this, self.path, accepted, to_be_deleted) }; // Throws
        };
        let attach = |backup: &mut BackupHandler| {
            // Throws
            if must_restore_from_backup(backup, self.file_format_version) {
                // SAFETY: nothing uses the file yet.
                unsafe { db.alloc.detach() };
                restore_from_backup(backup); // Throws
                return Attempt::Retry;
            }
            cleanup_backups(backup); // Throws

            // SAFETY: nothing uses the file if this does not succeed.
            let detach = OnDrop::new(|| unsafe { db.alloc.detach() });
            self.validate(); // Throws
            if options.backup_at_file_format_change {
                backup_realm_if_needed(backup, self.file_format_version, self.target_file_format_version); // Throws
            }
            let is_accepted = match self.file_format_version {
                0 => self.top_ref == 0,
                version => is_accepted_file_format(backup, version),
            };
            if !is_accepted {
                throw_unsupported_file_format_version(self.file_format_version);
            }

            if is_first {
                // SAFETY: same contract, and there is no other process.
                if let Attempt::Retry = unsafe { self.begin_session(info, versions, &config) } {
                    return Attempt::Retry; // Throws
                }
            } else {
                self.join_session(info); // Throws
            }

            // SAFETY: `close` closes the condition variables before it unmaps the lock file.
            unsafe { db.set_condvar_parts(info, self.lockfile_prefix.as_bytes(), &options.temp_dir) }; // Throws
            info.num_participants.set(info.num_participants.get().wrapping_add(1));
            db.info.set(info);
            detach.cancel();
            Attempt::Done
        };
        // SAFETY: the first function constructs the handler.
        let attempt = unsafe { with_object_mut(construct_backup, BackupHandler::destroy, attach) }; // Throws
        if let Attempt::Done = attempt {
            // SAFETY: nothing uses the old one, which is null.
            drop(unsafe { db.version_manager.replace(version_manager.take()) });
        }
        attempt
    }

    /// Checks the top array. Throws `InvalidDatabase`.
    fn validate(&self) {
        if self.top_ref == 0 {
            return;
        }
        let alloc = &self.db.alloc;
        // SAFETY: the file is attached, and this is its top ref.
        let validate = || unsafe {
            alloc.with_top_array(self.top_ref, |top| {
                validate_top_array(top.as_ptr().0.cast(), alloc.as_ptr(), 0, 0, 0, 0) // Throws
            }) // Throws
        };
        catch::<InvalidDatabase>(validate, |e: &Caught<InvalidDatabase>| {
            // SAFETY: the exception has its path at this offset.
            let path = unsafe { &*e.as_ptr().add(L::FileAccessError_m_path).cast::<StdString>() };
            if path.as_bytes().is_empty() {
                throw_invalid_database(e.what(), self.path);
            }
            e.rethrow();
        });
    }

    /// Checks that the file fits to the history of this process, and prepares the file and `info` for a new
    /// session.
    ///
    /// # Safety
    /// The file must be attached, and no other process may use it. `info` and `versions` must be of the
    /// mapped lock file.
    unsafe fn begin_session(&mut self, info: &SharedInfo, versions: &VersionManagerBox, config: &Config) -> Attempt {
        let (alloc, top_ref) = (&self.db.alloc, self.top_ref);
        let mut version = 0;
        let mut stored_history_type = 0;
        // SAFETY: this is the top ref of the attached file.
        unsafe {
            alloc.with_top_array(top_ref, |top| {
                get_version_and_history_info(
                    top.as_ptr().0.cast(),
                    &mut version,
                    &mut stored_history_type,
                    &mut self.stored_history_schema_version,
                )
            })
        };
        self.check_history(stored_history_type); // Throws

        // SAFETY: same contract.
        unsafe {
            alloc.convert_from_streaming_form(top_ref); // Throws
            let mut size_changed = false;
            let align = || size_changed = alloc.align_filesize_for_mmap(top_ref, config); // Throws
            if catch::<Retry>(align, |_| ()) || size_changed {
                return Attempt::Retry;
            }
        }
        if !self.options.encryption_key.is_null() {
            info.session_initiator_pid.set(getpid() as u64);
        }
        info.file_format_version.set(self.target_file_format_version as u8);
        info.number_of_versions.swap(1, Ordering::SeqCst);
        info.latest_version_number.set(version);
        alloc.init_mapping_management(version);
        // SAFETY: this is the top ref of the attached file.
        let file_size = unsafe { self.db.file_size_at(top_ref) };
        versions.init_versioning(top_ref as u64, file_size as u64, version); // Throws
        Attempt::Done
    }

    /// Throws if the file has another kind of history than this process, or needs an upgrade that is not
    /// allowed.
    fn check_history(&self, stored_type: i32) {
        let has_data = self.top_ref != 0;
        let mismatch = match self.history_type {
            history::NONE if stored_type != history::NONE => {
                Some(c"Realm file at path '%1' has history type '%2', but is being opened with replication disabled.")
            }
            history::IN_REALM if !matches!(stored_type, history::NONE | history::IN_REALM) => {
                Some(c"Realm file at path '%1' has history type '%2', but is being opened in local history mode.")
            }
            history::SYNC_CLIENT if stored_type != history::SYNC_CLIENT && has_data => Some(
                c"Realm file at path '%1' has history type '%2', but is being opened in synchronized history mode.",
            ),
            history::SYNC_SERVER if stored_type != history::SYNC_SERVER && has_data => {
                Some(c"Realm file at path '%1' has history type '%2', but is being opened in server history mode.")
            }
            _ => None,
        };
        if let Some(fmt) = mismatch {
            // SAFETY: the name is a static string.
            let name = unsafe { CStr::from_ptr(history_type_name(stored_type).cast()) };
            throw_histories(self.path, fmt, &[
                Printable::bytes(self.path.as_bytes()),
                Printable::bytes(name.to_bytes()),
            ]);
        }

        let (stored, current) = (self.stored_history_schema_version, self.history_schema_version);
        let versions = [Printable::int(stored.into()), Printable::int(current.into())];
        if stored > current {
            throw_histories(self.path, c"Unexpected future history schema version %1, current schema %2", &versions);
        }
        let needs_history_upgrade = stored < current && has_data;
        if needs_history_upgrade {
            // Without replication, the current version is 0.
            let replication = self.db.replication().expect("there is a history");
            if !replication.is_upgradable_history_schema(stored) {
                throw_histories(self.path, c"Nonupgradable history schema %1, current schema %2", &versions);
            }
        }
        let needs_format_upgrade = self.file_format_version < self.target_file_format_version && has_data;
        if !self.options.allow_file_format_upgrade && (needs_history_upgrade || needs_format_upgrade) {
            throw_file_format_upgrade_required(self.db.db_path.get());
        }
    }

    /// Checks that this process uses the file as the ones that have it open. Throws if not.
    fn join_session(&self, info: &SharedInfo) {
        if info.durability != self.options.durability {
            throw_runtime_error(code::IncompatibleSession, b"Durability not consistent");
        }
        if i32::from(info.history_type) != self.history_type {
            throw_runtime_error(code::IncompatibleSession, b"History type not consistent");
        }
        if i32::from(info.history_schema_version) != self.history_schema_version {
            throw_runtime_error(code::IncompatibleSession, b"History schema version not consistent");
        }
        let version = i32::from(info.file_format_version.get());
        if version != self.target_file_format_version {
            throw_lock_file(self.path, c"Version mismatch: File format version is %1 but should be %2.", &[
                Printable::int(version.into()),
                Printable::int(self.target_file_format_version.into()),
            ]);
        }
        self.db.alloc.init_mapping_management(info.latest_version_number.get());
    }

    /// Logs what was opened.
    fn log(&self) {
        let db = self.db;
        let Some(logger) = db.logger() else { return };
        let log = |fmt, value| db.log(LEVEL_DEBUG, fmt, &[value]); // Throws
        let size = |size: usize| Printable::uint(size as u64);
        log(c"   Number of participants: %1", Printable::uint(db.info().num_participants.get().into()));
        let durability: &[u8] = match self.options.durability {
            durability::FULL => b"Full",
            durability::MEM_ONLY => b"MemOnly",
            durability::UNSAFE => b"Unsafe",
            _ => b"",
        };
        log(c"   Durability: %1", Printable::bytes(durability));
        let has_key: &[u8] = if self.options.encryption_key.is_null() { b"no" } else { b"yes" };
        log(c"   EncryptionKey: %1", Printable::bytes(has_key));
        if !logger.would_log(logger.category(), LEVEL_DEBUG) {
            return;
        }
        if self.top_ref == 0 {
            return db.log(LEVEL_DEBUG, c"   Empty file", &[]); // Throws
        }
        let log_sizes = |top: &ArrayCell| {
            let file_size = Group::logical_file_size_in(top);
            // SAFETY: the array is the top array of a group.
            let (history_size, free_space_size) = unsafe {
                let top = top.as_ptr().0.cast();
                (get_history_size(top), get_free_space_size(top))
            };
            log(c"   File size: %1", size(file_size));
            log(c"   User data size: %1", size(file_size.wrapping_sub(free_space_size + history_size)));
            log(c"   Free space size: %1", size(free_space_size));
            log(c"   History size: %1", size(history_size));
        };
        // SAFETY: this is the top ref of the attached file.
        unsafe { db.alloc.with_top_array(self.top_ref, log_sizes) } // Throws
    }

    /// Upgrades the file format and the history schema.
    fn upgrade(&mut self) {
        let db = self.db;
        if self.stored_history_schema_version == -1 {
            let transaction = db.start_read(VersionId::LATEST); // Throws
            self.stored_history_schema_version = transaction.group().history_schema_version();
        }
        if self.file_format_version == 0 {
            // The file is new.
            db.file_format_version.set(self.target_file_format_version);
        } else {
            db.file_format_version.set(self.file_format_version);
            db_upgrade_file_format(
                db,
                self.options.allow_file_format_upgrade.into(),
                self.target_file_format_version,
                self.stored_history_schema_version,
                self.history_schema_version,
            ); // Throws
        }
    }
}

// ---------------------------------------------------------------------------
// The other ways to open
// ---------------------------------------------------------------------------

/// `void DB::open(BinaryData buffer, bool take_ownership)`
///
/// # Safety
/// As for [`db_open`]. `data` must be readable for `size` bytes for as long as the database. If this takes
/// ownership, it must be from `new char[]`.
#[export_name = "_ZN5realm2DB4openENS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn db_open_buffer(this: &Db, data: *const u8, size: usize, take_ownership: u32) {
    // SAFETY: same contract.
    unsafe {
        let top_ref = this.alloc.attach_buffer(data, size); // Throws
        this.set_fake_read_lock(top_ref, size); // Throws
        if take_ownership as u8 != 0 {
            this.alloc.own_buffer();
        }
    }
}

/// `void DB::open(Replication& repl, const std::string& file, const DBOptions& options)`
///
/// # Safety
/// As for [`db_open`]. `replication` must exist for longer than the database.
#[export_name = "_ZN5realm2DB4openERNS_11ReplicationERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_open_repl(
    this: &Db,
    replication: &Replication,
    file: &StdString,
    options: &DbOptions,
) {
    replication.initialize(this); // Throws
    this.replication.set(replication);
    // SAFETY: same contract.
    unsafe { db_open(this, file, options) } // Throws
}

/// `void DB::open(Replication& repl, const DBOptions& options)`: a database in memory.
///
/// # Safety
/// As for [`db_open_repl`].
#[export_name = "_ZN5realm2DB4openERNS_11ReplicationERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_open_in_memory(this: &Db, replication: &Replication, options: &DbOptions) {
    replication.initialize(this); // Throws
    this.replication.set(replication);
    this.alloc.init_in_memory_buffer(); // Throws
    // SAFETY: same contract. The logger exists for as long as the database.
    unsafe {
        this.init_logger(options); // Throws
        replication.set_logger(this.logger.get().get().cast());
    }
    this.log(LEVEL_DETAIL, c"Open memory-only realm", &[]); // Throws

    let history_type = replication.history_type();
    let schema_version = replication.history_schema_version();
    // SAFETY: this constructs the object, which exists until the mutexes and condition variables are closed.
    // The database does not use another one.
    let info = unsafe {
        let info = CxxBox::construct(|info| {
            SharedInfo::construct(info, durability::MEM_ONLY, history_type as i8, schema_version as u16) // Throws
        });
        drop(this.in_memory_info.replace(Some(info)));
        let info: &SharedInfo = this.in_memory_info.get().as_ref().expect("the object was just made");
        this.writemutex.set_shared_part(&info.writemutex);
        this.controlmutex.set_shared_part(&info.controlmutex);
        this.set_condvar_parts(info, b"", &options.temp_dir); // Throws
        this.versionlist_mutex.set_shared_part(&info.versionlist_mutex);
        info
    };

    let file_format_version = target_file_format_version(0, history_type) as u8;
    info.file_format_version.set(file_format_version);
    info.number_of_versions.swap(1, Ordering::SeqCst);
    info.latest_version_number.set(1);
    info.init_versioning(0, this.alloc.baseline() as u64, 1);
    info.num_participants.set(info.num_participants.get().wrapping_add(1));
    // SAFETY: the version manager goes away before the object and the mutex.
    unsafe {
        let version_manager = VersionManagerBox::in_memory(info, &this.versionlist_mutex); // Throws
        drop(this.version_manager.replace(Some(version_manager)));
    }
    this.file_format_version.set(file_format_version.into());
    this.info.set(info);
    this.alloc.set_read_only(true);
}

// ---------------------------------------------------------------------------
// create_new_history
// ---------------------------------------------------------------------------

/// `void DB::create_new_history(Replication& repl)`
///
/// # Safety
/// `replication` must exist for longer than the database. Nothing else may use the database.
#[export_name = "_ZN5realm2DB18create_new_historyERNS_11ReplicationE"]
pub unsafe extern "C-unwind" fn db_create_new_history(this: &Db, replication: &Replication) {
    let old = this.replication.get();
    let restore = OnDrop::new(|| this.replication.set(old));
    replication.initialize(this); // Throws
    this.replication.set(replication);
    let transaction = this.start_write(); // Throws
    let group = transaction.group();
    group.clear_history(); // Throws
    // SAFETY: the transaction can write.
    unsafe { replicate(group, &transaction, replication) }; // Throws
    commit(&transaction); // Throws
    drop(transaction);
    restore.cancel();
}

/// `void DB::create_new_history(std::unique_ptr<Replication> repl)`
///
/// # Safety
/// `replication` must have a `Replication`. Nothing else may use the database.
#[export_name = "_ZN5realm2DB18create_new_historyESt10unique_ptrINS_11ReplicationESt14default_deleteIS2_EE"]
pub unsafe extern "C-unwind" fn db_create_new_history_unique(this: &Db, replication: &mut *mut u8) {
    // SAFETY: same contract. The database owns the replication after this.
    unsafe {
        let new = Replication::from_ptr(*replication).expect("there is a replication");
        db_create_new_history(this, new); // Throws
        this.set_history(core::mem::replace(replication, null_mut()));
    }
}

// ---------------------------------------------------------------------------
// compact / write_copy
// ---------------------------------------------------------------------------

/// `Group::DefaultTableWriter`, or a class with the same members that derives from it.
#[repr(C)]
struct TableWriter {
    vptr: *const u8,
    group: *const u8,
    should_write_history: bool,
}
const _: () = assert!(size_of::<TableWriter>() == 24 && offset_of!(TableWriter, group) == 8);
const _: () = assert!(offset_of!(TableWriter, should_write_history) == 16);

impl TableWriter {
    /// `Group::DefaultTableWriter(true)`
    fn default() -> Self {
        // SAFETY: only the address of the vtable is used, which has two entries before the functions.
        Self::with_vtable(unsafe { (&raw const DEFAULT_TABLE_WRITER_VTABLE).cast::<u8>().add(16) })
    }

    /// `NoClientFileIdWriter()`
    fn without_file_id() -> Self {
        Self::with_vtable(address_point(&NO_FILE_ID_WRITER_VTABLE))
    }

    fn with_vtable(vptr: *const u8) -> Self {
        TableWriter { vptr, group: null(), should_write_history: true }
    }
}

extern "C" {
    #[link_name = "_ZTVN5realm5Group18DefaultTableWriterE"]
    static DEFAULT_TABLE_WRITER_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm5Group18DefaultTableWriterE"]
    static DEFAULT_TABLE_WRITER_TI: [u8; 0];
}

/// `NoClientFileIdWriter`, a class in `write_copy`: a `DefaultTableWriter` that writes no `sync_file_id`.
static NO_FILE_ID_WRITER_VTABLE: [Slot; 7] = {
    /// `DefaultTableWriter::HistoryInfo`
    #[repr(C)]
    struct HistoryInfo {
        history_ref: usize,
        history_type: i32,
        history_schema_version: i32,
        sync_file_id: u64,
    }
    const NAME: &str =
        "*ZN5realm2DB10write_copyESt17basic_string_viewIcSt11char_traitsIcEEPKcE20NoClientFileIdWriter\0";
    static TS: [u8; NAME.len()] = name_bytes(NAME);
    static TI: [Slot; 3] = si_class_type_info(&TS, (&raw const DEFAULT_TABLE_WRITER_TI).cast());

    /// # Safety
    /// As for `default_table_writer_write_history`.
    unsafe extern "C-unwind" fn write_history(ret: *mut HistoryInfo, this: *mut u8, out: *mut u8) -> *mut HistoryInfo {
        // SAFETY: same contract. The function writes the result.
        unsafe {
            default_table_writer_write_history(ret.cast(), this, out); // Throws
            (*ret).sync_file_id = 0;
        }
        ret
    }
    extern "C" fn d1(_this: *mut TableWriter) {}
    /// # Safety
    /// `this` must be from `new`, and is not used again.
    unsafe extern "C" fn d0(this: *mut TableWriter) {
        // SAFETY: same contract.
        unsafe { crate::cxx::operator_delete(this.cast(), size_of::<TableWriter>()) }
    }
    [
        Slot::new(null()),
        Slot::new(TI.as_ptr().cast()),
        Slot::new(default_table_writer_write_names as *const u8),
        Slot::new(default_table_writer_write_tables as *const u8),
        Slot::new(write_history as *const u8),
        Slot::new(d1 as *const u8),
        Slot::new(d0 as *const u8),
    ]
};

impl TransactionRef {
    /// `write(file, encryption_key, version_number, writer)`
    ///
    /// # Safety
    /// The key must be null or have 64 bytes.
    unsafe fn write_file(&self, file: &File, encryption_key: *const u8, version: u64, mut writer: TableWriter) {
        let file = (&raw const *file).cast_mut().cast();
        // SAFETY: same contract.
        unsafe { write_file(self.as_ptr(), file, encryption_key, version, (&raw mut writer).cast()) } // Throws
    }
}

/// `std::unique_ptr<char[]>` with an encryption key.
struct KeyBuffer(*mut [u8; 64]);

impl KeyBuffer {
    fn new(key: [u8; 64]) -> Self {
        // SAFETY: the buffer has the size of the key.
        unsafe {
            let buffer = operator_new_array(64).cast::<[u8; 64]>(); // Throws
            buffer.write(key);
            KeyBuffer(buffer)
        }
    }
}

impl Drop for KeyBuffer {
    fn drop(&mut self) {
        extern "C" {
            #[link_name = "_ZdaPv"]
            fn operator_delete_array(p: *mut u8);
        }
        // SAFETY: the buffer is from `new char[]`.
        unsafe { operator_delete_array(self.0.cast()) }
    }
}

/// `bool DB::compact(bool bump_version_number, std::optional<const char*> output_encryption_key)`
///
/// # Safety
/// If there is an encryption key, it must be null or have 64 bytes.
#[export_name = "_ZN5realm2DB7compactEbSt8optionalIPKcE"]
pub unsafe extern "C-unwind" fn db_compact(
    this: &Db,
    bump_version_number: u32,
    output_key: *const u8,
    has_output_key: u32,
) -> bool {
    let bump_version_number = bump_version_number as u8 != 0;
    let db_path = this.db_path.get();
    // SAFETY: this constructs the string.
    unsafe {
        with_built(
            |path| StdString::construct_concat(path, db_path.as_bytes(), b".tmp_compaction_space"), // Throws
            |tmp_path| {
                if !this.is_attached() {
                    let message = b": compact must be done on an open/attached DB";
                    let mut message = LocalString::concat(db_path.as_bytes(), message); // Throws
                    crate::throw::throw(Class::Exception, code::IllegalOperation, message.bytes());
                }
                let mut key_buffer = None;
                let write_key = if has_output_key as u8 != 0 {
                    output_key
                } else if let Some(encryption) = this.alloc.file().encryption() {
                    let buffer = key_buffer.insert(KeyBuffer::new(encryption.key())); // Throws
                    buffer.0.cast_const().cast()
                } else {
                    null()
                };
                this.compact_to(tmp_path, bump_version_number, write_key) // Throws
            },
        )
    }
}

impl Db {
    /// Writes the database to `tmp_path`, then moves that file to the place of the database file. False if
    /// something else uses the database.
    ///
    /// # Safety
    /// The key must be null or have 64 bytes.
    unsafe fn compact_to(&self, tmp_path: &StdString, bump_version_number: bool, write_key: *const u8) -> bool {
        let info = self.info();
        let alloc = &self.alloc;
        let _lock = self.controlmutex.lock(); // Throws
        let start = Instant::now();
        // The control mutex keeps other processes from joining.
        if info.num_participants.get() > 1 {
            return false;
        }
        let transaction = self.start_read(VersionId::LATEST); // Throws
        let size_before = transaction.group().logical_file_size();
        let _local_lock = self.mutex.lock(); // Throws
        // Only the transaction from above may exist.
        if self.transaction_count.get() != 1 {
            return false;
        }

        file_try_remove(tmp_path); // Throws
        {
            let remove = OnDrop::new(|| {
                file_try_remove(tmp_path); // Throws
            });
            File::with_new(|file| {
                file.open(tmp_path.as_bytes(), L::File_access_ReadWrite, L::File_create_Must, 0); // Throws
                let version = info.latest_version_number.get() + u64::from(bump_version_number);
                // SAFETY: same contract.
                unsafe { transaction.write_file(file, write_key, version, TableWriter::default()) }; // Throws
                if !get_disable_sync_to_disk() && info.durability != durability::UNSAFE {
                    file_sync(file); // Throws
                }
            });
            remove.cancel();
        }
        if bump_version_number {
            info.latest_version_number.set(info.latest_version_number.get() + 1);
        }

        // SAFETY: this is the only process and the only transaction that uses the file, and this has the mutex
        // of the database.
        let top_ref = unsafe {
            close_read_with_lock(&transaction); // Throws
            alloc.detach();
            file_move(tmp_path, self.db_path.get()); // Throws
            let mut config = Config {
                session_initiator: true,
                is_shared: true,
                no_create: true,
                encryption_key: write_key,
                ..Config::DEFAULT
            };
            let top_ref = alloc.attach_file(self.db_path.get(), &mut config, self.write_observer()); // Throws
            alloc.convert_from_streaming_form(top_ref); // Throws
            top_ref
        };
        let version = info.latest_version_number.get();
        alloc.init_mapping_management(version);
        info.number_of_versions.swap(1, Ordering::SeqCst);
        // SAFETY: this is the top ref of the attached file.
        let size = unsafe { self.file_size_at(top_ref) };
        self.version_manager().init_versioning(top_ref as u64, size as u64, version); // Throws
        if self.logger().is_some() {
            let time = start.microseconds_until(Instant::now());
            let args = [Printable::uint(size_before as u64), Printable::uint(size as u64), time];
            self.log(LEVEL_INFO, c"DB compacted from: %1 to %2 in %3 us", &args); // Throws
        }
        true
    }
}

/// `void DB::write_copy(std::string_view path, const char* output_encryption_key)`
///
/// # Safety
/// `path` must be readable for `path_len` bytes. The key must be null or have 64 bytes.
#[export_name = "_ZN5realm2DB10write_copyESt17basic_string_viewIcSt11char_traitsIcEEPKc"]
pub unsafe extern "C-unwind" fn db_write_copy(
    this: &Db,
    path_len: usize,
    path: *const u8,
    output_encryption_key: *const u8,
) {
    // SAFETY: same contract.
    let path = unsafe { core::slice::from_raw_parts(path, path_len) };
    let transaction = this.start_read(VersionId::LATEST); // Throws
    // Throws
    if let Some(history) = transaction.history() {
        if !history.no_pending_local_changes(transaction.version()) {
            let message = b"All client changes must be integrated in server before writing copy";
            crate::throw::throw(Class::Exception, code::IllegalOperation, message);
        }
    }
    File::with_new(|file| {
        file.open(path, L::File_access_ReadWrite, L::File_create_Must, 0); // Throws
        resize(file, 0); // Throws
        let start = Instant::now();
        let version = this.info().latest_version_number.get();
        // SAFETY: same contract.
        unsafe { transaction.write_file(file, output_encryption_key, version, TableWriter::without_file_id()) }; // Throws
        if this.logger().is_some() {
            let args = [Printable::bytes(path), start.microseconds_until(Instant::now())];
            this.log(LEVEL_INFO, c"DB written to '%1' in %2 us", &args); // Throws
        }
    })
}

// ---------------------------------------------------------------------------
// close / ~DB
// ---------------------------------------------------------------------------

/// `void DB::close(bool allow_open_read_transactions)`
///
/// # Safety
/// Nothing else may use the database during this.
#[export_name = "_ZN5realm2DB5closeEb"]
pub unsafe extern "C-unwind" fn db_close(this: &Db, allow_open_read_transactions: u32) {
    // SAFETY: same contract. The thread of the helper ends when this drops it, and until then it uses the
    // database. The helper is no longer a member then, as after `reset()`.
    drop(unsafe { this.commit_helper.replace(None) });
    if this.fake_read_lock().is_none() {
        let mut lock = UniqueIpcLock { mutex: Some(&this.controlmutex), owns: false };
        // SAFETY: same contract.
        unsafe { db_close_internal(this, &mut lock, allow_open_read_transactions) } // Throws
        return;
    }
    {
        let _lock = this.mutex.lock(); // Throws
        if allow_open_read_transactions as u8 == 0 && this.transaction_count.get() != 0 {
            throw_wrong_transaction_state(b"Closing with open read transactions");
        }
    }
    // SAFETY: same contract.
    unsafe {
        this.detach();
        drop(this.fake_read_lock_if_immutable.replace(None));
    }
}

/// `std::unique_lock<util::InterprocessMutex>`
#[repr(C)]
pub struct UniqueIpcLock<'a> {
    mutex: Option<&'a InterprocessMutex>,
    owns: bool,
}
const _: () = assert!(size_of::<UniqueIpcLock>() == 16 && offset_of!(UniqueIpcLock, owns) == 8);

impl UniqueIpcLock<'_> {
    fn lock(&mut self) {
        if !self.owns {
            self.mutex.expect("the lock has a mutex").lock().keep(); // Throws
            self.owns = true;
        }
    }

    fn unlock(&mut self) {
        if core::mem::replace(&mut self.owns, false) {
            // SAFETY: this owned the lock.
            unsafe { self.mutex.expect("the lock has a mutex").unlock() }
        }
    }
}

impl Drop for UniqueIpcLock<'_> {
    fn drop(&mut self) {
        self.unlock()
    }
}

impl Db {
    /// `if (m_alloc.is_attached()) m_alloc.detach()`
    ///
    /// # Safety
    /// No transaction may use the file after this.
    unsafe fn detach(&self) {
        if self.alloc.is_attached() {
            // SAFETY: same contract.
            unsafe { self.alloc.detach() }
        }
    }
}

/// `void DB::close_internal(std::unique_lock<InterprocessMutex> lock, bool allow_open_read_transactions)`
///
/// # Safety
/// As for [`db_close`]. `lock` must be for the control mutex.
#[export_name = "_ZN5realm2DB14close_internalESt11unique_lockINS_4util17InterprocessMutexEEb"]
pub unsafe extern "C-unwind" fn db_close_internal(
    this: &Db,
    lock: &mut UniqueIpcLock,
    allow_open_read_transactions: u32,
) {
    if !this.is_attached() {
        return;
    }
    {
        let _lock = this.mutex.lock(); // Throws
        if this.write_transaction_open.get() {
            throw_wrong_transaction_state(b"Closing with open write transactions");
        }
        if allow_open_read_transactions as u8 == 0 && this.transaction_count.get() != 0 {
            throw_wrong_transaction_state(b"Closing with open read transactions");
        }
    }
    let is_in_memory = this.in_memory_info.get().is_some();
    {
        let info = this.info();
        lock.lock(); // Throws
        // SAFETY: same contract.
        unsafe { this.detach() };
        if this.is_sync_agent.get() {
            info.sync_agent_present.set(0);
        }
        db_release_all_read_locks(this);
        let participants = info.num_participants.get().wrapping_sub(1);
        info.num_participants.set(participants);
        if participants == 0 && info.durability == durability::MEM_ONLY && !is_in_memory {
            // The session ends, and the file is only a buffer for it. It does not matter if that fails.
            try_catch_all(|| with_string(this.db_path.get().as_bytes(), |path| file_remove(path)));
        }
        lock.unlock();
    }
    let _lock = this.mutex.lock(); // Throws
    this.new_commit_available.close();
    this.pick_next_writer.close();
    // SAFETY: same contract. The mutexes in the memory are not used again.
    unsafe {
        this.info.set(null());
        if is_in_memory {
            drop(this.in_memory_info.replace(None));
        } else {
            // The other processes see that this one ends when the lock on the file goes away.
            this.file_map.get_mut().unmap();
            drop(this.version_manager.replace(None));
            let file = this.file.get();
            rw_unlock(file);
            file.close();
        }
    }
    this.log(LEVEL_DETAIL, c"DB closed", &[]); // Throws
}

/// `DB::~DB() noexcept`
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm2DBD2Ev"]
pub unsafe extern "C-unwind" fn db_d2(this: *mut Db) {
    // SAFETY: same contract.
    noexcept(|| unsafe {
        db_close(&*this, 0); // Throws
        Db::destroy_members(this);
    })
}
/// # Safety
/// As for [`db_d2`].
#[export_name = "_ZN5realm2DBD1Ev"]
pub unsafe extern "C-unwind" fn db_d1(this: *mut Db) {
    // SAFETY: same contract.
    unsafe { db_d2(this) }
}

impl Db {
    /// Destroys the members, the last one first.
    ///
    /// # Safety
    /// They must be constructed, and are not used again.
    pub(super) unsafe fn destroy_members(this: *mut Db) {
        // SAFETY: same contract.
        unsafe {
            (*this).commit_listeners.free();
            (&raw mut (*this).logger).drop_in_place();
            (&raw mut (*this).commit_helper).drop_in_place();
            (&raw mut (*this).upgrade_callback).drop_in_place();
            (&raw mut (*this).fake_read_lock_if_immutable).drop_in_place();
            StdString::destroy((*this).db_path.get_mut());
            (&raw mut (*this).in_memory_info).drop_in_place();
            (&raw mut (*this).file_map).drop_in_place();
            File::destroy((*this).file.get_mut());
            (*this).local_locks_held.free();
            (&raw mut (*this).marker_observer).drop_in_place();
            (&raw mut (*this).version_manager).drop_in_place();
            (*this).set_history(null_mut());
            SlabAlloc::destroy(&raw mut (*this).alloc);
            (&raw mut (*this).weak_this).drop_in_place();
        }
    }
}

// ---------------------------------------------------------------------------
// File format upgrade
// ---------------------------------------------------------------------------

/// `void DB::upgrade_file_format(bool allow_file_format_upgrade, int target_file_format_version,
///                               int current_hist_schema_version, int target_hist_schema_version)`
#[export_name = "_ZN5realm2DB19upgrade_file_formatEbiii"]
pub extern "C-unwind" fn db_upgrade_file_format(
    this: &Db,
    allow_file_format_upgrade: u32,
    target_file_format_version: i32,
    current_history_schema_version: i32,
    target_history_schema_version: i32,
) {
    if this.file_format_version.get() >= target_file_format_version
        && current_history_schema_version >= target_history_schema_version
    {
        return;
    }
    // Another process may upgrade the file first, so check again with the write lock.
    let transaction = this.start_write(); // Throws
    let group = transaction.group();
    let check_allowed = || {
        if allow_file_format_upgrade as u8 == 0 {
            throw_file_format_upgrade_required(this.db_path.get());
        }
    };
    let mut is_dirty = false;

    let history_schema_version = group.history_schema_version();
    if history_schema_version < target_history_schema_version {
        check_allowed();
        let replication = this.replication().expect("there is a history");
        replication.upgrade_history_schema(history_schema_version); // Throws
        group.set_history_schema_version(target_history_schema_version); // Throws
        is_dirty = true;
    }

    let file_format_version = this.alloc.committed_file_format_version();
    if file_format_version < target_file_format_version {
        check_allowed();
        // SAFETY: the transaction can write.
        unsafe { upgrade_file_format(&transaction, target_file_format_version) }; // Throws
        this.upgrade_callback.call(file_format_version, target_file_format_version); // Throws
        is_dirty = true;
    }
    group.set_file_format_version(target_file_format_version);
    this.file_format_version.set(target_file_format_version);
    if is_dirty {
        commit(&transaction); // Throws
    }
}

/// `bool DB::needs_file_format_upgrade(const std::string& file, Span<const char> encryption_key)`
///
/// # Safety
/// `key` must be readable for `key_len` bytes, which is 0 or 64.
#[export_name = "_ZN5realm2DB25needs_file_format_upgradeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEENS_4util4SpanIKcLm18446744073709551615EEE"]
pub unsafe extern "C-unwind" fn db_needs_file_format_upgrade(file: &StdString, key: *const u8, key_len: usize) -> bool {
    let encryption_key = if key_len == 0 { null() } else { key };
    let mut config = Config { read_only: true, no_create: true, encryption_key, ..Config::DEFAULT };
    let needs_upgrade = |alloc: &mut SlabAlloc| {
        let mut result = false;
        let attach = || {
            // SAFETY: same contract.
            unsafe { alloc.attach_file(file, &mut config, null_mut()) }; // Throws
            let version = alloc.committed_file_format_version();
            result = version != 0 && version < L::Group_g_current_file_format_version;
        };
        catch::<FileAccessError>(attach, |e: &Caught<FileAccessError>| {
            // SAFETY: the exception derives from `realm::Exception`.
            if exception_code(unsafe { &*e.as_ptr().cast() }) != code::FileNotFound {
                e.rethrow();
            }
        });
        result
    };
    // SAFETY: the first function constructs the allocator.
    unsafe { with_object_mut(|this| SlabAlloc::construct(this), SlabAlloc::destroy, needs_upgrade) } // Throws
}
