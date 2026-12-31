//! `DB::open` (all four), `close`, `~DB`, `compact`, `write_copy`, `create_new_history`,
//! `upgrade_file_format` and `needs_file_format_upgrade`.

use crate::file::{Access, Create};

use super::options::{durability, DbOptions};
use super::txn::db_release_all_read_locks;
use super::*;
use std::thread::sleep;
use std::time::Duration;

use crate::array::ArrayCell;
use crate::alloc_slab::{Config, Header, SlabAlloc};
use crate::backup_restore::{is_accepted_file_format, BackupHandler};
use crate::db::wrong_transaction_state;
use crate::error::{Class, Error, OrThrow};
use crate::throw::{
    file_format_upgrade_required, format, incompatible_histories, incompatible_lock_file, invalid_database,
    unsupported_file_format_version,
};
use crate::file::{file_move, file_remove, file_sync, get_size, prealloc, resize, rw_unlock, try_make_dir, MapBase};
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
    options: &'a DbOptions<'a>,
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
/// Nothing else may use the database yet.
pub(super) unsafe fn db_open(this: &Db, options: &DbOptions) -> Result<(), Error> {
    let path = this.path();
    this.init_logger(options);
    this.log(LEVEL_DETAIL, c"Open file: %1", &[Printable::bytes(path)]); // Throws
    if options.is_immutable {
        return this.open_immutable(options);
    }

    this.alloc.set_read_only(false);
    let replication = this.replication();
    let mut opening = Opening {
        db: this,
        options,
        lockfile_path: &CoreFile::Lock.path(path),
        coordination_dir: &CoreFile::Management.path(path),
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
    let close = OnDrop::new(|| unsafe { db_close(this, false) }.or_throw());
    opening.upgrade()?;
    close.cancel();
    this.alloc.set_read_only(true);
    Ok(())
}

impl Db {
    fn path(&self) -> &[u8] {
        &self.path
    }

    /// Sets the logger from the options, if they have one, also for the replication.
    fn init_logger(&self, options: &DbOptions) {
        if let Some(logger) = &options.logger {
            _ = self.logger.set(Logger::for_database(logger, self.log_id));
        }
        if let Some(replication) = self.replication() {
            replication.set_logger(self.shared_logger());
        }
    }

    /// Opens a file that nothing changes.
    fn open_immutable(&self, options: &DbOptions) -> Result<(), Error> {
        let mut config =
            Config { read_only: true, no_create: true, encryption_key: options.encryption_key, ..Config::DEFAULT };
        let top_ref = self.alloc.attach_file(self.path(), &mut config, None)?;
        // SAFETY: nothing uses the file if this does not succeed.
        let detach = OnDrop::new(|| unsafe { self.alloc.detach() });
        read_only_version_check(&self.alloc, top_ref, self.path())?;
        // `ReadLockInfo::make_fake(top_ref, file_size)`
        let (top_ref, file_size) = (top_ref as u64, self.alloc.baseline() as u64);
        let lock = ReadLockInfo { version: 1, reader_idx: 0, top_ref, file_size, lock_type: LockType::Live };
        self.fake_read_lock_if_immutable.set(Some(lock));
        detach.cancel();
        Ok(())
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
        let mut file = File::new();
        file.open(self.lockfile_path, Access::ReadWrite, Create::Auto)?;
        let map_info = |size| -> Result<MapBase, Error> {
            let mut map = MapBase::new();
            map.map(&file, Access::ReadWrite, size, 0)?;
            Ok(map)
        };

        if rw_lock(&file, 1, 1)? {
            // No other process has the file open, so what is in it is old.
            let _unlock = OnDrop::new(|| rw_unlock(&file));
            resize(&file, 0)?;
            prealloc(&file, size_of::<SharedInfo>() as i64)?;
            let map = map_info(size_of::<SharedInfo>())?;
            let info = map.addr().cast::<SharedInfo>();
            let history_type = self.history_type as i8;
            let schema_version = self.history_schema_version as u16;
            // SAFETY: the map has room for the object, and no other process uses it.
            unsafe {
                SharedInfo::construct(info, self.options.durability, history_type, schema_version); // Throws
                (*info).init_complete.swap(1, Ordering::SeqCst);
            }
        }

        // The shared lock tells other processes that the file is in use. It ends when the file is closed.
        rw_lock(&file, 0, 0)?;
        try_make_dir(self.coordination_dir)?;

        let size = match usize::try_from(get_size(&file)?) {
            Ok(0) | Err(_) => return Ok(Attempt::Retry),
            Ok(size) => size.min(size_of::<SharedInfo>()),
        };
        let map = map_info(size)?;
        // SAFETY: the map has at least one page, and other processes change only what are cells here.
        let info = unsafe { &*map.addr().cast::<SharedInfo>() };
        if info.init_complete.load(Ordering::SeqCst) == 0 || !self.lock_file_fits(info, size)? {
            return Ok(Attempt::Retry);
        }
        // SAFETY: the file has the shared lock, and its memory a whole object that is complete.
        let session = unsafe { Session::of_file(file, map) };
        if !session.controlmutex.is_valid() {
            return Err(unfit_lock_file(
                self.db.path(),
                c"Control mutex is invalid. This suggests that incompatible pthread libraries are in use.",
                &[],
            ));
        }

        let _lock = session.controlmutex.lock(); // Throws
        let versions = VersionManager::new(&session)?;
        // SAFETY: same contract.
        let attempt = unsafe { self.attach(&session, &versions) }?;
        if let Attempt::Done = attempt {
            self.db.version_manager.set(Some(versions));
            self.db.session.set(Some(session.clone()));
        }
        Ok(attempt)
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
        Err(unfit_lock_file(self.db.path(), fmt, &[Printable::uint(found as u64), Printable::uint(expected as u64)]))
    }

    /// Attaches the database file, and starts or joins the session.
    ///
    /// # Safety
    /// As for [`db_open`]. The control mutex must be locked.
    unsafe fn attach(&mut self, info: &SharedInfo, versions: &Arc<VersionManager>) -> Result<Attempt, Error> {
        let (db, options) = (self.db, self.options);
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
        let monitor = WriteMonitor::new(versions);
        db.write_monitor.set(Some(monitor.clone()));
        self.top_ref = match db.alloc.attach_file(db.path(), &mut config, Some(&monitor)) {
            Err(error) if error.is_a(Class::Retry) => return Ok(Attempt::Retry),
            attached => attached?,
        };
        self.file_format_version = db.alloc.committed_file_format_version()?;
        self.target_file_format_version = target_file_format_version(self.file_format_version, self.history_type);

        let backup = BackupHandler::new(self.db.path());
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

            info.num_participants.set(info.num_participants.get().wrapping_add(1));
            detach.cancel();
            Ok(Attempt::Done)
        };
        attach()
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
            true => invalid_database(error.what(), self.db.path()),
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
        if self.options.encryption_key.is_some() {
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
            let values = [Printable::bytes(self.db.path()), Printable::bytes(name.to_bytes())];
            return Err(unfit_histories(self.db.path(), fmt, &values));
        }

        let (stored, current) = (self.stored_history_schema_version, self.history_schema_version);
        let versions = [Printable::int(stored.into()), Printable::int(current.into())];
        if stored > current {
            let fmt = c"Unexpected future history schema version %1, current schema %2";
            return Err(unfit_histories(self.db.path(), fmt, &versions));
        }
        let needs_history_upgrade = stored < current && has_data;
        let needs_format_upgrade = self.file_format_version < self.target_file_format_version && has_data;
        if !self.options.allow_file_format_upgrade && (needs_history_upgrade || needs_format_upgrade) {
            return Err(file_format_upgrade_required(self.db.path()));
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
            return Err(unfit_lock_file(self.db.path(), fmt, &values));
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
        let has_key: &[u8] = if self.options.encryption_key.is_some() { b"yes" } else { b"no" };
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

/// `void DB::open(Replication& repl, const DBOptions& options)`: a database in memory, which must have a history.
///
/// # Safety
/// As for [`db_open`].
pub(super) unsafe fn db_open_in_memory(this: &Db, options: &DbOptions) -> Result<(), Error> {
    let replication = this.replication().expect("a database in memory has a history");
    this.alloc.init_in_memory_buffer(); // Throws
    this.init_logger(options);
    this.log(LEVEL_DETAIL, c_text!("Open memory-only database"), &[]); // Throws

    let history_type = replication.history_type();
    let info = Session::on_heap(history_type as i8, replication.history_schema_version() as u16); // Throws
    let file_format_version = target_file_format_version(0, history_type) as u8;
    info.file_format_version.set(file_format_version);
    info.number_of_versions.swap(1, Ordering::SeqCst);
    info.latest_version_number.set(1);
    let versions = VersionManager::new(&info)?;
    versions.init_versioning(0, this.alloc.baseline() as u64, 1); // Throws
    info.num_participants.set(info.num_participants.get().wrapping_add(1));
    this.version_manager.set(Some(versions));
    this.file_format_version.set(file_format_version.into());
    this.session.set(Some(info));
    this.alloc.set_read_only(true);
    Ok(())
}

// ---------------------------------------------------------------------------
// compact / write_copy
// ---------------------------------------------------------------------------

impl Db {
    /// `compact()`: makes the file as small as possible, with the same key. False if something else uses the database.
    pub(crate) fn compact(&self) -> Result<bool, Error> {
        let db_path = self.path();
        if !self.is_attached() {
            let message = [db_path, &b": compact must be done on an open/attached DB"[..]].concat();
            return Err(Error::new(Class::Exception, code::IllegalOperation, message));
        }
        let key = self.alloc.file().encryption().map(|encryption| Box::new(encryption.key()));
        self.compact_to(&[db_path, &b".tmp_compaction_space"[..]].concat(), key.as_deref())
    }

    /// Writes the database to `tmp_path`, then moves that file to the place of the database file. False if
    /// something else uses the database.
    fn compact_to(&self, tmp_path: &[u8], key: Option<&[u8; 64]>) -> Result<bool, Error> {
        let info = self.info();
        let alloc = &self.alloc;
        let _lock = info.controlmutex.lock(); // Throws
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
                transaction.group().write_file(&file, key, info.latest_version_number.get(), HistoryPart::All)?;
                if info.durability != durability::UNSAFE {
                    file_sync(&file)?;
                }
            }
            remove.cancel();
        }

        let attach = || {
            let mut config = Config {
                session_initiator: true,
                is_shared: true,
                no_create: true,
                encryption_key: key,
                ..Config::DEFAULT
            };
            let top_ref = alloc.attach_file(self.path(), &mut config, self.write_monitor().as_ref())?;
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
        let (top_ref, error) = match file_move(tmp_path, self.path()) {
            Err(error) => (attach()?, Some(error)),
            Ok(()) => match attach() {
                Err(error) => (attach()?, Some(error)),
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

impl Db {
    /// `write_copy(path, key)`: writes the latest version to a new file.
    pub(crate) fn write_copy(&self, path: &[u8], key: Option<&[u8; 64]>) -> Result<(), Error> {
        let transaction = self.start_read(VersionId::LATEST); // Throws
        let mut file = File::new();
        file.open(path, Access::ReadWrite, Create::Must)?;
        resize(&file, 0)?;
        let start = Instant::now();
        let version = self.info().latest_version_number.get();
        transaction.group().write_file(&file, key, version, HistoryPart::WithoutFileId)?;
        if self.logger().is_some() {
            let args = [Printable::bytes(path), start.microseconds_until(Instant::now())];
            self.log(LEVEL_INFO, c"DB written to '%1' in %2 us", &args); // Throws
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// close / ~DB
// ---------------------------------------------------------------------------

/// `void DB::close(bool allow_open_read_transactions)`
///
/// # Safety
/// Nothing else may use the database during this.
pub unsafe fn db_close(this: &Db, allow_open_read_transactions: bool) -> Result<(), Error> {
    // The thread of the helper uses the database until it ends. The helper is no longer a member then, as after `reset()`.
    if let Some(helper) = this.commit_helper.take() {
        helper.stop();
    }
    let session = this.session.get();
    if session.is_none() && this.fake_read_lock().is_none() {
        return Ok(());
    }
    {
        let _lock = this.mutex.lock(); // Throws
        if this.write_transaction_open.get() {
            return Err(wrong_transaction_state(b"Closing with open write transactions"));
        }
        if !allow_open_read_transactions && this.transaction_count.get() != 0 {
            return Err(wrong_transaction_state(b"Closing with open read transactions"));
        }
    }
    let Some(session) = session else {
        // SAFETY: same contract.
        unsafe { this.detach() };
        this.fake_read_lock_if_immutable.set(None);
        return Ok(());
    };
    {
        let _lock = session.controlmutex.lock(); // Throws
                                                 // SAFETY: same contract.
        unsafe { this.detach() };
        if this.is_sync_agent.get() {
            session.sync_agent_present.set(0);
        }
        db_release_all_read_locks(this);
        let participants = session.num_participants.get().wrapping_sub(1);
        session.num_participants.set(participants);
        if participants == 0 && session.durability == durability::MEM_ONLY && !session.is_in_memory() {
            // The session ends, and the file is only a buffer for it. It does not matter if that fails.
            _ = file_remove(this.path());
        }
    }
    // The other processes see that this one ends when the session goes away, and with it the lock on the file.
    let _lock = this.mutex.lock(); // Throws
    this.session.take();
    this.version_manager.take();
    drop(session);
    this.log(LEVEL_DETAIL, c"DB closed", &[]); // Throws
    Ok(())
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

/// `DB::~DB() noexcept`
impl Drop for Db {
    fn drop(&mut self) {
        // SAFETY: nothing else has a reference.
        noexcept(|| unsafe {
            db_close(self, false).or_throw();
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
            return Err(file_format_upgrade_required(this.path()));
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
pub(crate) fn needs_file_format_upgrade(file: &[u8], encryption_key: Option<&[u8; 64]>) -> Result<bool, Error> {
    let mut config = Config { read_only: true, no_create: true, encryption_key, ..Config::DEFAULT };
    let alloc = SlabAlloc::new();
    let attached = alloc.attach_file(file, &mut config, None);
    match attached.and_then(|_| alloc.committed_file_format_version()) {
        Ok(version) => Ok(version != 0 && version < L::Group_g_current_file_format_version),
        Err(error) if error.is_a(Class::FileAccessError) && error.code() == code::FileNotFound => Ok(false),
        Err(error) => Err(error),
    }
}
