//! `DB::open` (all four), `close`, `~DB`, `compact`, `write_copy`, `create_new_history`,
//! `upgrade_file_format` and `needs_file_format_upgrade`.

use crate::file::{Access, Create};
use core::ptr::null;

use super::options::{durability, DbOptions};
use super::txn::db_release_all_read_locks;
use super::*;
use std::thread::sleep;
use std::time::Duration;

use crate::array::ArrayCell;
use crate::alloc_slab::{Config, Header, SlabAlloc};
use crate::backup_restore::{is_accepted_file_format, BackupHandler};
use crate::cxx::with_object_mut;
use crate::db::wrong_transaction_state;
use crate::error::{Class, Error, OrThrow};
use crate::throw::{
    file_format_upgrade_required, format, incompatible_histories, incompatible_lock_file, invalid_database,
    unsupported_file_format_version,
};
use crate::file::{file_move, file_remove, file_sync, get_size, prealloc, resize, rw_unlock, try_make_dir};
use crate::group::{
    read_only_version_check, target_file_format_version, validate_top_array, Group, HistoryPart, HistoryVersion,
};
use crate::interprocess_condvar::SharedCondVar;
use crate::mutex::RobustMutex;
use crate::replication::history_name;
use crate::transaction::{close_read_with_lock, commit, upgrade_file_format};

/// The size of the header of a file, which is all that an empty database has.
const EMPTY_FILE_SIZE: usize = size_of::<Header>();

/// `Replication::HistoryType`
mod history {
    pub(super) const NONE: i32 = 0;
    pub(super) const IN_REALM: i32 = 2;
    pub(super) const SYNC_CLIENT: i32 = 3;
    pub(super) const SYNC_SERVER: i32 = 4;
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

/// `std::random_device r; r()`: a random number from the system.
fn random_device_value() -> Result<u32, Error> {
    let mut value = [0u8; 4];
    // SAFETY: the buffer has 4 writable bytes.
    let n = unsafe { libc::getrandom(value.as_mut_ptr().cast(), value.len(), 0) };
    if n != 4 {
        let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        let what = b"random_device::random_device(const std::string&): device not available";
        return Err(crate::file_mapper::system_error(err, what));
    }
    Ok(u32::from_ne_bytes(value))
}

// ---------------------------------------------------------------------------
// Exceptions
// ---------------------------------------------------------------------------

/// `IncompatibleLockFile(path, util::format(fmt, args...))`
fn unfit_lock_file(path: &[u8], fmt: &CStr, args: &[Printable]) -> Error {
    incompatible_lock_file(path, &format(fmt, args))
}

/// `IncompatibleHistories(util::format(fmt, args...), path)`
fn unfit_histories(path: &[u8], fmt: &CStr, args: &[Printable]) -> Error {
    incompatible_histories(&format(fmt, args), path)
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
    path: &'a [u8],
    options: &'a DbOptions,
    lockfile_path: &'a [u8],
    /// The directory for named pipes.
    coordination_dir: &'a [u8],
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
pub unsafe fn db_open(this: &Db, path: &[u8], options: &DbOptions) -> Result<(), Error> {
    // SAFETY: same contract.
    unsafe {
        *this.db_path.get_mut() = path.to_vec();
        this.init_logger(options); // Throws
        if let Some(replication) = this.replication() {
            replication.set_logger(this.logger.get().clone());
        }
        this.log(LEVEL_DETAIL, c"Open file: %1", &[Printable::bytes(path)]); // Throws
        if options.is_immutable {
            return this.open_immutable(path, options);
        }
    }

    {
        {
            let (lockfile_path, coordination_dir) = (&CoreFile::Lock.path(path), &CoreFile::Management.path(path));
            this.alloc.set_read_only(false);
            let replication = this.replication();
            let mut opening = Opening {
                db: this,
                path,
                options,
                lockfile_path,
                coordination_dir,
                history_type: replication.map_or(0, |replication| replication.history_type()),
                history_schema_version: replication.map_or(0, |replication| replication.history_schema_version()),
                retries_left: Opening::MAX_RETRIES,
                top_ref: 0,
                file_format_version: 0,
                target_file_format_version: 0,
                stored_history_schema_version: -1,
            };
            // SAFETY: same contract.
            unsafe { opening.open_session() }?;
            opening.log(); // Throws
            // SAFETY: if something fails, nothing uses the database any more.
            let close = OnDrop::new(|| unsafe { db_close(this, 0) }.or_throw());
            opening.upgrade()?;
            close.cancel();
            this.alloc.set_read_only(true);
        }
    }
    Ok(())
}

impl Db {
    /// Sets the logger from the options, if they have one.
    ///
    /// # Safety
    /// Nothing else may use the logger.
    unsafe fn init_logger(&self, options: &DbOptions) {
        if let Some(logger) = &options.logger {
            let logger = Logger::for_database(logger, self.log_id);
            // SAFETY: same contract.
            drop(unsafe { self.logger.replace(Some(logger)) });
        }
    }

    /// Opens a file that nothing changes.
    ///
    /// # Safety
    /// As for [`db_open`].
    unsafe fn open_immutable(&self, path: &[u8], options: &DbOptions) -> Result<(), Error> {
        let mut config =
            Config { read_only: true, no_create: true, encryption_key: options.encryption_key, ..Config::DEFAULT };
        // SAFETY: same contract.
        unsafe {
            let top_ref = self.alloc.attach_file(path, &mut config, None)?;
            let detach = OnDrop::new(|| self.alloc.detach());
            read_only_version_check(&self.alloc, top_ref, path)?;
            self.set_fake_read_lock(top_ref, self.alloc.baseline()); // Throws
            detach.cancel();
        }
        Ok(())
    }

    /// `m_fake_read_lock_if_immutable = ReadLockInfo::make_fake(top_ref, file_size)`
    ///
    /// # Safety
    /// Nothing else may use the lock.
    unsafe fn set_fake_read_lock(&self, top_ref: usize, file_size: usize) {
        let (top_ref, file_size) = (top_ref as u64, file_size as u64);
        let lock = ReadLockInfo { version: 1, reader_idx: 0, top_ref, file_size, lock_type: LockType::Live };
        // SAFETY: same contract.
        unsafe { self.fake_read_lock_if_immutable.replace(Some(lock)) };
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

impl Db {
    /// Sets the shared parts of the two condition variables.
    ///
    /// # Safety
    /// `info` must exist until they are closed.
    unsafe fn set_condvar_parts(&self, info: &SharedInfo) {
        // SAFETY: same contract.
        unsafe {
            self.new_commit_available.set_shared_part(&info.new_commit_available);
            self.pick_next_writer.set_shared_part(&info.pick_next_writer);
        }
    }
}

impl Opening<'_> {
    const MAX_RETRIES: i32 = 10;

    /// Tries until there is a session.
    ///
    /// # Safety
    /// As for [`db_open`].
    unsafe fn open_session(&mut self) -> Result<(), Error> {
        let mut random = MinStdRand0::new();
        loop {
            let used = Self::MAX_RETRIES - self.retries_left;
            if used > 0 {
                if used == 1 {
                    random.seed(random_device_value()?);
                }
                sleep(Duration::from_millis(random.next() % (used as u64 * 10)));
            }
            // SAFETY: same contract.
            if let Attempt::Done = unsafe { self.try_open() }? {
                return Ok(());
            }
        }
    }

    /// Opens the lock file and joins the session of the other processes, or starts one.
    ///
    /// # Safety
    /// As for [`db_open`].
    unsafe fn try_open(&mut self) -> Result<Attempt, Error> {
        let db = self.db;
        // SAFETY: same contract: only this function uses the file and its map.
        let file = unsafe {
            let file = db.file.get_mut();
            file.open(self.lockfile_path, Access::ReadWrite, Create::Auto)?;
            db.file.get()
        };
        let close = OnDrop::new(|| file.close().or_throw());
        // SAFETY: as above. When the map goes away, there is no reference to its memory.
        let map = |size| unsafe { db.file_map.get_mut().map(file, Access::ReadWrite, size, 0) };
        // SAFETY: as above.
        let unmap = || unsafe { db.file_map.get_mut().unmap() }.or_throw();
        let shared_info = || db.file_map.get().addr().cast::<SharedInfo>();

        if rw_lock(file, 1, 1)? {
            // No other process has the file open, so what is in it is old.
            let _unlock = OnDrop::new(|| rw_unlock(file));
            resize(file, 0)?;
            prealloc(file, size_of::<SharedInfo>() as i64)?;
            map(size_of::<SharedInfo>())?;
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
        rw_lock(file, 0, 0)?;
        let unlock = OnDrop::new(|| rw_unlock(file));
        try_make_dir(self.coordination_dir)?;

        let size = match usize::try_from(get_size(file)?) {
            Ok(0) | Err(_) => return Ok(Attempt::Retry),
            Ok(size) => size.min(size_of::<SharedInfo>()),
        };
        map(size)?;
        let unmap = OnDrop::new(unmap);
        // SAFETY: the map has at least one page, and other processes change only what are cells here.
        let info = unsafe { &*shared_info() };
        if info.init_complete.load(Ordering::SeqCst) == 0 || !self.lock_file_fits(info, size)? {
            return Ok(Attempt::Retry);
        }
        // SAFETY: the mutexes are initialized. `close` or the guards are the last to use them.
        unsafe {
            db.writemutex.set_shared_part(&info.writemutex);
            db.controlmutex.set_shared_part(&info.controlmutex);
            db.versionlist_mutex.set_shared_part(&info.versionlist_mutex);
        }
        if !info.controlmutex.is_valid() {
            return Err(unfit_lock_file(
                self.path,
                c"Control mutex is invalid. This suggests that incompatible pthread libraries are in use.",
                &[],
            ));
        }

        {
            let _lock = db.controlmutex.lock(); // Throws
            // SAFETY: the version manager goes away before the file and the mutex.
            let mut version_manager = Some(unsafe { VersionManager::for_file(file, &db.versionlist_mutex) });
            // SAFETY: same contract.
            if let Attempt::Retry = unsafe { self.attach(info, &mut version_manager) }? {
                return Ok(Attempt::Retry);
            }
            unmap.cancel();
            close.cancel();
        }
        unlock.cancel();
        Ok(Attempt::Done)
    }

    /// Checks that this program can use the lock file, of which `size` bytes are in memory. If not, it may be
    /// that another process creates it, so this only fails after some retries.
    fn lock_file_fits(&mut self, info: &SharedInfo, size: usize) -> Result<bool, Error> {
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
            return Ok(true);
        };
        if self.retries_left != 0 {
            self.retries_left -= 1;
            return Ok(false);
        }
        Err(unfit_lock_file(self.path, fmt, &[Printable::uint(found as u64), Printable::uint(expected as u64)]))
    }

    /// Attaches the database file, and starts or joins the session. Takes the version manager if that is done.
    ///
    /// # Safety
    /// As for [`db_open`]. The control mutex must be locked, and `info` must be the one in the mapped lock
    /// file.
    unsafe fn attach(
        &mut self,
        info: &SharedInfo,
        version_manager: &mut Option<Arc<VersionManager>>,
    ) -> Result<Attempt, Error> {
        let (db, options) = (self.db, self.options);
        let versions = version_manager.as_ref().expect("the caller made it");
        let is_first = info.num_participants.get() == 0;
        let mut config = Config {
            encryption_key: options.encryption_key,
            is_shared: true,
            read_only: false,
            no_create: !is_first || options.no_create,
            session_initiator: is_first,
            clear_file: is_first && options.durability == durability::MEM_ONLY,
            clear_file_on_error: options.clear_on_invalid_file,
            disable_sync: matches!(options.durability, durability::MEM_ONLY | durability::UNSAFE),
        };
        // SAFETY: same contract. Nothing uses the old monitor.
        unsafe {
            let monitor = WriteMonitor::new(versions);
            drop(db.write_monitor.replace(Some(monitor)));
            self.top_ref = match db.alloc.attach_file(self.path, &mut config, db.write_monitor()) {
                Err(error) if error.is_a(Class::Retry) => return Ok(Attempt::Retry),
                attached => attached?,
            };
        }
        self.file_format_version = db.alloc.committed_file_format_version()?;
        self.target_file_format_version = target_file_format_version(self.file_format_version, self.history_type);

        let backup = BackupHandler::new(self.path);
        let mut attach = || {
            if backup.must_restore(self.file_format_version)? {
                // SAFETY: nothing uses the file yet.
                unsafe { db.alloc.detach() };
                backup.restore()?;
                return Ok(Attempt::Retry);
            }
            backup.delete_old_backups();

            // SAFETY: nothing uses the file if this does not succeed.
            let detach = OnDrop::new(|| unsafe { db.alloc.detach() });
            self.validate()?;
            if options.backup_at_file_format_change {
                backup.back_up_if_needed(self.file_format_version, self.target_file_format_version)?;
            }
            let is_accepted = match self.file_format_version {
                0 => self.top_ref == 0,
                version => is_accepted_file_format(version),
            };
            if !is_accepted {
                return Err(unsupported_file_format_version(self.file_format_version));
            }

            if is_first {
                // SAFETY: same contract, and there is no other process.
                if let Attempt::Retry = unsafe { self.begin_session(info, versions, &config) }? {
                    return Ok(Attempt::Retry);
                }
            } else {
                self.join_session(info)?;
            }

            // SAFETY: `close` closes the condition variables before it unmaps the lock file.
            unsafe { db.set_condvar_parts(info) }; // Throws
            info.num_participants.set(info.num_participants.get().wrapping_add(1));
            db.info.set(info);
            detach.cancel();
            Ok(Attempt::Done)
        };
        let attempt = attach()?;
        if let Attempt::Done = attempt {
            // SAFETY: nothing uses the old one, which is null.
            drop(unsafe { db.version_manager.replace(version_manager.take()) });
        }
        Ok(attempt)
    }

    /// Checks the top array. Fails with `InvalidDatabase`.
    fn validate(&self) -> Result<(), Error> {
        if self.top_ref == 0 {
            return Ok(());
        }
        let alloc = &self.db.alloc;
        // SAFETY: the file is attached, and this is its top ref.
        let result = unsafe { alloc.with_top_array(self.top_ref, |top| validate_top_array(top, alloc, None, None)) }; // Throws
        result.map_err(|error| match error.path().is_empty() && error.is_a(Class::InvalidDatabase) {
            true => invalid_database(error.what(), self.path),
            false => error,
        })
    }

    /// Checks that the file fits to the history of this process, and prepares the file and `info` for a new
    /// session.
    ///
    /// # Safety
    /// The file must be attached, and no other process may use it. `info` and `versions` must be of the
    /// mapped lock file.
    unsafe fn begin_session(
        &mut self,
        info: &SharedInfo,
        versions: &VersionManager,
        config: &Config,
    ) -> Result<Attempt, Error> {
        let (alloc, top_ref) = (&self.db.alloc, self.top_ref);
        // SAFETY: this is the top ref of the attached file.
        let HistoryVersion { version, history_type, history_schema_version } =
            unsafe { alloc.with_top_array(top_ref, HistoryVersion::of) };
        self.stored_history_schema_version = history_schema_version;
        self.check_history(history_type)?;

        // SAFETY: same contract.
        unsafe {
            alloc.convert_from_streaming_form(top_ref)?;
            let size_changed = match alloc.align_filesize_for_mmap(top_ref, config) {
                Err(error) if error.is_a(Class::Retry) => true,
                aligned => aligned?,
            };
            if size_changed {
                return Ok(Attempt::Retry);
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
        Ok(Attempt::Done)
    }

    /// Fails if the file has another kind of history than this process, or needs an upgrade that is not
    /// allowed.
    fn check_history(&self, stored_type: i32) -> Result<(), Error> {
        let has_data = self.top_ref != 0;
        let mismatch = match self.history_type {
            history::NONE if stored_type != history::NONE => {
                Some(c_text!("Database file at path '%1' has history type '%2', but is being opened with replication disabled."))
            }
            history::IN_REALM if !matches!(stored_type, history::NONE | history::IN_REALM) => {
                Some(c_text!("Database file at path '%1' has history type '%2', but is being opened in local history mode."))
            }
            history::SYNC_CLIENT if stored_type != history::SYNC_CLIENT && has_data => Some(
                c_text!("Database file at path '%1' has history type '%2', but is being opened in synchronized history mode."),
            ),
            history::SYNC_SERVER if stored_type != history::SYNC_SERVER && has_data => {
                Some(c_text!("Database file at path '%1' has history type '%2', but is being opened in server history mode."))
            }
            _ => None,
        };
        if let Some(fmt) = mismatch {
            let name = history_name(stored_type);
            let values = [Printable::bytes(self.path), Printable::bytes(name.to_bytes())];
            return Err(unfit_histories(self.path, fmt, &values));
        }

        let (stored, current) = (self.stored_history_schema_version, self.history_schema_version);
        let versions = [Printable::int(stored.into()), Printable::int(current.into())];
        if stored > current {
            let fmt = c"Unexpected future history schema version %1, current schema %2";
            return Err(unfit_histories(self.path, fmt, &versions));
        }
        let needs_history_upgrade = stored < current && has_data;
        let needs_format_upgrade = self.file_format_version < self.target_file_format_version && has_data;
        if !self.options.allow_file_format_upgrade && (needs_history_upgrade || needs_format_upgrade) {
            return Err(file_format_upgrade_required(self.db.db_path.get()));
        }
        Ok(())
    }

    /// Checks that this process uses the file as the ones that have it open. Fails if not.
    fn join_session(&self, info: &SharedInfo) -> Result<(), Error> {
        let inconsistent = |message: &[u8]| Error::new(Class::RuntimeError, code::IncompatibleSession, message);
        if info.durability != self.options.durability {
            return Err(inconsistent(b"Durability not consistent"));
        }
        if i32::from(info.history_type) != self.history_type {
            return Err(inconsistent(b"History type not consistent"));
        }
        if i32::from(info.history_schema_version) != self.history_schema_version {
            return Err(inconsistent(b"History schema version not consistent"));
        }
        let version = i32::from(info.file_format_version.get());
        if version != self.target_file_format_version {
            let fmt = c"Version mismatch: File format version is %1 but should be %2.";
            let values = [version, self.target_file_format_version].map(|version| Printable::int(version.into()));
            return Err(unfit_lock_file(self.path, fmt, &values));
        }
        self.db.alloc.init_mapping_management(info.latest_version_number.get());
        Ok(())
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
            let (history_size, free_space_size) = (Group::history_size_in(top), Group::free_space_size_in(top));
            log(c"   File size: %1", size(file_size));
            log(c"   User data size: %1", size(file_size.wrapping_sub(free_space_size + history_size)));
            log(c"   Free space size: %1", size(free_space_size));
            log(c"   History size: %1", size(history_size));
        };
        // SAFETY: this is the top ref of the attached file.
        unsafe { db.alloc.with_top_array(self.top_ref, log_sizes) } // Throws
    }

    /// Upgrades the file format and the history schema.
    fn upgrade(&mut self) -> Result<(), Error> {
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
            )?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// The other ways to open
// ---------------------------------------------------------------------------

/// `void DB::open(Replication& repl, const std::string& file, const DBOptions& options)`
///
/// # Safety
/// As for [`db_open`]. `replication` must exist for longer than the database.
pub unsafe fn db_open_repl(
    this: &Db,
    replication: &Replication,
    file: &[u8],
    options: &DbOptions,
) -> Result<(), Error> {
    replication.initialize(this); // Throws
    this.replication.set(replication);
    // SAFETY: same contract.
    unsafe { db_open(this, file, options) }
}

/// `void DB::open(Replication& repl, const DBOptions& options)`: a database in memory.
///
/// # Safety
/// As for [`db_open_repl`].
pub unsafe fn db_open_in_memory(this: &Db, replication: &Replication, options: &DbOptions) {
    replication.initialize(this); // Throws
    this.replication.set(replication);
    this.alloc.init_in_memory_buffer(); // Throws
    // SAFETY: same contract. The logger exists for as long as the database.
    unsafe {
        this.init_logger(options); // Throws
        replication.set_logger(this.logger.get().clone());
    }
    this.log(LEVEL_DETAIL, c_text!("Open memory-only database"), &[]); // Throws

    let history_type = replication.history_type();
    let schema_version = replication.history_schema_version();
    // SAFETY: this constructs the object, which exists until the mutexes and condition variables are closed.
    // The database does not use another one.
    let info = unsafe {
        let mut info = Box::<SharedInfo>::new_uninit();
        SharedInfo::construct(info.as_mut_ptr(), durability::MEM_ONLY, history_type as i8, schema_version as u16);
        let info = info.assume_init();
        drop(this.in_memory_info.replace(Some(info)));
        let info: &SharedInfo = this.in_memory_info.get().as_ref().expect("the object was just made");
        this.writemutex.set_shared_part(&info.writemutex);
        this.controlmutex.set_shared_part(&info.controlmutex);
        this.set_condvar_parts(info);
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
        let version_manager = VersionManager::in_memory(info, &this.versionlist_mutex); // Throws
        drop(this.version_manager.replace(Some(version_manager)));
    }
    this.file_format_version.set(file_format_version.into());
    this.info.set(info);
    this.alloc.set_read_only(true);
}

// ---------------------------------------------------------------------------
// compact / write_copy
// ---------------------------------------------------------------------------

/// `bool DB::compact(bool bump_version_number, std::optional<const char*> output_encryption_key)`
///
/// # Safety
/// If there is an encryption key, it must be null or have 64 bytes.
pub unsafe fn db_compact(
    this: &Db,
    bump_version_number: u32,
    output_key: *const u8,
    has_output_key: u32,
) -> Result<bool, Error> {
    let bump_version_number = bump_version_number as u8 != 0;
    let db_path = this.db_path.get();
    // SAFETY: this constructs the string.
    let tmp_path = &[db_path, &b".tmp_compaction_space"[..]].concat();
    if !this.is_attached() {
        let message = [db_path, &b": compact must be done on an open/attached DB"[..]].concat();
        return Err(Error::new(Class::Exception, code::IllegalOperation, message));
    }
    let mut key_buffer = None;
    let write_key = if has_output_key as u8 != 0 {
        output_key
    } else if let Some(encryption) = this.alloc.file().encryption() {
        key_buffer.insert(Box::new(encryption.key())).as_ptr()
    } else {
        null()
    };
    // SAFETY: same contract.
    unsafe { this.compact_to(tmp_path, bump_version_number, write_key) }
}

impl Db {
    /// Writes the database to `tmp_path`, then moves that file to the place of the database file. False if
    /// something else uses the database.
    ///
    /// # Safety
    /// The key must be null or have 64 bytes.
    unsafe fn compact_to(
        &self,
        tmp_path: &[u8],
        bump_version_number: bool,
        write_key: *const u8,
    ) -> Result<bool, Error> {
        let info = self.info();
        let alloc = &self.alloc;
        let _lock = self.controlmutex.lock(); // Throws
        let start = Instant::now();
        // The control mutex keeps other processes from joining.
        if info.num_participants.get() > 1 {
            return Ok(false);
        }
        let transaction = self.start_read(VersionId::LATEST); // Throws
        let size_before = transaction.group().logical_file_size();
        let _local_lock = self.mutex.lock(); // Throws
        // Only the transaction from above may exist.
        if self.transaction_count.get() != 1 {
            return Ok(false);
        }

        file_try_remove(tmp_path)?;
        {
            let remove = OnDrop::new(|| {
                let _ = file_try_remove(tmp_path); // The error is the one from before.
            });
            {
                let mut file = File::new();
                file.open(tmp_path, Access::ReadWrite, Create::Must)?;
                let version = info.latest_version_number.get() + u64::from(bump_version_number);
                // SAFETY: same contract.
                let write_key = unsafe { write_key.cast::<[u8; 64]>().as_ref() };
                transaction.group().write_file(&file, write_key, version, HistoryPart::All)?;
                if info.durability != durability::UNSAFE {
                    file_sync(&file)?;
                }
            }
            remove.cancel();
        }
        if bump_version_number {
            info.latest_version_number.set(info.latest_version_number.get() + 1);
        }

        let old_key = alloc.file().encryption().map(|encryption| encryption.key());
        let attach = |encryption_key: *const u8| {
            let mut config =
                Config { session_initiator: true, is_shared: true, no_create: true, encryption_key, ..Config::DEFAULT };
            // SAFETY: the same contract for the key. Nothing is attached.
            let top_ref = unsafe { alloc.attach_file(self.db_path.get(), &mut config, self.write_monitor()) }?;
            // SAFETY: this is the only process that uses the file.
            let converted = unsafe { alloc.convert_from_streaming_form(top_ref) };
            // SAFETY: nothing uses the file yet.
            converted.map(|()| top_ref).inspect_err(|_| unsafe { alloc.detach() })
        };
        // SAFETY: this is the only process and the only transaction that uses the file, and this has the mutex
        // of the database.
        unsafe {
            close_read_with_lock(&transaction); // Throws
            alloc.detach();
        }
        // An error can come here while the disk still has a complete file: the old one or the new one. C++ leaves the database without
        // a file then.
        let (top_ref, error) = match file_move(tmp_path, self.db_path.get()) {
            Err(error) => (attach(old_key.as_ref().map_or(null(), |key| key.as_ptr()))?, Some(error)),
            Ok(()) => match attach(write_key) {
                Err(error) => (attach(write_key)?, Some(error)),
                Ok(top_ref) => (top_ref, None),
            },
        };
        let version = info.latest_version_number.get();
        alloc.init_mapping_management(version);
        info.number_of_versions.swap(1, Ordering::SeqCst);
        // SAFETY: this is the top ref of the attached file.
        let size = unsafe { self.file_size_at(top_ref) };
        self.version_manager().init_versioning(top_ref as u64, size as u64, version); // Throws
        if let Some(error) = error {
            return Err(error);
        }
        if self.logger().is_some() {
            let time = start.microseconds_until(Instant::now());
            let args = [Printable::uint(size_before as u64), Printable::uint(size as u64), time];
            self.log(LEVEL_INFO, c"DB compacted from: %1 to %2 in %3 us", &args); // Throws
        }
        Ok(true)
    }
}

/// `void DB::write_copy(std::string_view path, const char* output_encryption_key)`
///
/// # Safety
/// `path` must be readable for `path_len` bytes. The key must be null or have 64 bytes.
pub unsafe fn db_write_copy(
    this: &Db,
    path_len: usize,
    path: *const u8,
    output_encryption_key: *const u8,
) -> Result<(), Error> {
    // SAFETY: same contract.
    let path = unsafe { core::slice::from_raw_parts(path, path_len) };
    let transaction = this.start_read(VersionId::LATEST); // Throws
    let mut file = File::new();
    file.open(path, Access::ReadWrite, Create::Must)?;
    resize(&file, 0)?;
    let start = Instant::now();
    let version = this.info().latest_version_number.get();
    // SAFETY: same contract.
    let key = unsafe { output_encryption_key.cast::<[u8; 64]>().as_ref() };
    transaction.group().write_file(&file, key, version, HistoryPart::WithoutFileId)?;
    if this.logger().is_some() {
        let args = [Printable::bytes(path), start.microseconds_until(Instant::now())];
        this.log(LEVEL_INFO, c"DB written to '%1' in %2 us", &args); // Throws
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// close / ~DB
// ---------------------------------------------------------------------------

impl Db {
    /// `compact()`: makes the file as small as possible. False if other transactions prevent it.
    pub(crate) fn compact(&self) -> Result<bool, Error> {
        // SAFETY: there is no new encryption key.
        unsafe { db_compact(self, 0, null(), 0) }
    }

    /// `write_copy(path, key)`: writes the latest version to a new file.
    pub(crate) fn write_copy(&self, path: &[u8], key: Option<&[u8; 64]>) -> Result<(), Error> {
        // SAFETY: the path has this length, and the key 64 bytes.
        unsafe { db_write_copy(self, path.len(), path.as_ptr(), key.map_or(null(), |key| key.as_ptr())) }
    }
}

/// `void DB::close(bool allow_open_read_transactions)`
///
/// # Safety
/// Nothing else may use the database during this.
pub unsafe fn db_close(this: &Db, allow_open_read_transactions: u32) -> Result<(), Error> {
    // SAFETY: same contract. The thread of the helper ends when this drops it, and until then it uses the
    // database. The helper is no longer a member then, as after `reset()`.
    drop(unsafe { this.commit_helper.replace(None) });
    if this.fake_read_lock().is_none() {
        let mut lock = UniqueIpcLock { mutex: Some(&this.controlmutex), owns: false };
        // SAFETY: same contract.
        return unsafe { db_close_internal(this, &mut lock, allow_open_read_transactions) };
    }
    {
        let _lock = this.mutex.lock(); // Throws
        if allow_open_read_transactions as u8 == 0 && this.transaction_count.get() != 0 {
            return Err(wrong_transaction_state(b"Closing with open read transactions"));
        }
    }
    // SAFETY: same contract.
    unsafe {
        this.detach();
        this.fake_read_lock_if_immutable.replace(None);
    }
    Ok(())
}

/// `std::unique_lock<util::InterprocessMutex>`
pub struct UniqueIpcLock<'a> {
    mutex: Option<&'a InterprocessMutex>,
    owns: bool,
}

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
pub unsafe fn db_close_internal(
    this: &Db,
    lock: &mut UniqueIpcLock,
    allow_open_read_transactions: u32,
) -> Result<(), Error> {
    if !this.is_attached() {
        return Ok(());
    }
    {
        let _lock = this.mutex.lock(); // Throws
        if this.write_transaction_open.get() {
            return Err(wrong_transaction_state(b"Closing with open write transactions"));
        }
        if allow_open_read_transactions as u8 == 0 && this.transaction_count.get() != 0 {
            return Err(wrong_transaction_state(b"Closing with open read transactions"));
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
            _ = file_remove(this.db_path.get());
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
            this.file_map.get_mut().unmap()?;
            drop(this.version_manager.replace(None));
            let file = this.file.get();
            rw_unlock(file);
            file.close()?;
        }
    }
    this.log(LEVEL_DETAIL, c"DB closed", &[]); // Throws
    Ok(())
}

/// `DB::~DB() noexcept`
impl Drop for Db {
    fn drop(&mut self) {
        // SAFETY: nothing else has a reference.
        noexcept(|| unsafe {
            db_close(self, 0).or_throw();
        })
    }
}

// ---------------------------------------------------------------------------
// File format upgrade
// ---------------------------------------------------------------------------

/// `void DB::upgrade_file_format(bool allow_file_format_upgrade, int target_file_format_version,
///                               int current_hist_schema_version, int target_hist_schema_version)`
pub fn db_upgrade_file_format(
    this: &Db,
    allow_file_format_upgrade: u32,
    target_file_format_version: i32,
    current_history_schema_version: i32,
    target_history_schema_version: i32,
) -> Result<(), Error> {
    if this.file_format_version.get() >= target_file_format_version
        && current_history_schema_version >= target_history_schema_version
    {
        return Ok(());
    }
    // Another process may upgrade the file first, so check again with the write lock.
    let transaction = this.start_write(); // Throws
    let group = transaction.group();
    let check_allowed = || {
        if allow_file_format_upgrade as u8 == 0 {
            return Err(file_format_upgrade_required(this.db_path.get()));
        }
        Ok(())
    };
    let mut is_dirty = false;

    let history_schema_version = group.history_schema_version();
    if history_schema_version < target_history_schema_version {
        check_allowed()?;
        // There is nothing to change in the history itself.
        group.set_history_schema_version(target_history_schema_version); // Throws
        is_dirty = true;
    }

    let file_format_version = this.alloc.committed_file_format_version()?;
    if file_format_version < target_file_format_version {
        check_allowed()?;
        // SAFETY: the transaction can write.
        unsafe { upgrade_file_format(&transaction, target_file_format_version) }; // Throws
        is_dirty = true;
    }
    group.set_file_format_version(target_file_format_version);
    this.file_format_version.set(target_file_format_version);
    if is_dirty {
        commit(&transaction)?;
    }
    Ok(())
}

/// `bool DB::needs_file_format_upgrade(const std::string& file, Span<const char> encryption_key)`
///
/// # Safety
/// `key` must be readable for `key_len` bytes, which is 0 or 64.
pub unsafe fn db_needs_file_format_upgrade(file: &[u8], key: *const u8, key_len: usize) -> Result<bool, Error> {
    let encryption_key = if key_len == 0 { null() } else { key };
    let mut config = Config { read_only: true, no_create: true, encryption_key, ..Config::DEFAULT };
    let needs_upgrade = |alloc: &mut SlabAlloc| {
        // SAFETY: same contract.
        let attached = unsafe { alloc.attach_file(file, &mut config, None) };
        match attached.and_then(|_| alloc.committed_file_format_version()) {
            Ok(version) => Ok(version != 0 && version < L::Group_g_current_file_format_version),
            Err(error) if error.is_a(Class::FileAccessError) && error.code() == code::FileNotFound => Ok(false),
            Err(error) => Err(error),
        }
    };
    // SAFETY: the first function constructs the allocator.
    unsafe { with_object_mut(|this| SlabAlloc::construct(this), |this| this.drop_in_place(), needs_upgrade) }
}
