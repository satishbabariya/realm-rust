//! Port of `realm/db.cpp`: `DB` (session management over the `.lock` file,
//! read locks, the write mutex and its fairness ticketing, commit, compaction,
//! `write_copy`, file-format upgrade), its private helpers (`SharedInfo`,
//! `VersionList`, the version managers, `EncryptionMarkerObserver`,
//! `AsyncCommitHelper`, `DBLogger`) and `DisableReplication`.
//!
//! Layout. Only the lock file has a C++ layout (`SharedInfo`, the version list and the mutexes in `shared.rs`),
//! because the C++ library can open the same realm. `DB`, `Transaction` and the read locks are ordinary Rust types.
//!
//! Release build: `REALM_ASSERT[_3]` compile to nothing; `REALM_ASSERT_RELEASE`
//! and `REALM_UNREACHABLE` call `util::terminate`. Simulated failures are
//! compiled out. On Linux an `InterprocessMutex` is a `RobustMutex`
//! in the lock file (no emulation) and `is_thread_confined` is true.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::file::{Access, Create};
use core::cell::{Cell, OnceCell};
use core::ffi::CStr;
use core::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::sync::{Arc, OnceLock, PoisonError, Weak};

use crate::alloc::AllocRef;
use crate::error::{noexcept, Error};
use crate::abi::layout as L;
use crate::alloc_slab::SlabAlloc;
use crate::cxx::OnDrop;
use crate::error_codes::code;
use crate::file::{file_try_remove, rw_lock, try_remove_dir_recursive, File};
use crate::logger::{LogCategory, Logger};
use crate::mutex::Mutex;
use crate::shared_cell::SharedCell;
use crate::replication::Replication;
use crate::throw::{Class, throw_foreign};
pub(crate) use crate::types::Printable;
use crate::vec_cell::VecCell;

pub(crate) mod async_helper;
mod commit_helper;
pub(crate) mod open;
mod options;
mod shared;
pub(crate) mod txn;

use commit_helper::AsyncCommitHelper;
pub(crate) use options::durability;
pub(crate) use shared::WriteMonitor;
use shared::{Session, SharedInfo, VersionManager, SHARED_INFO_VERSION};
pub(crate) use shared::{LockType, ReadLockInfo};
pub(crate) use txn::TransactionRef;
pub(crate) use async_helper::OpenSettings;

const DB_CPP: &str = cpp_file!("/db.cpp");
const DB_HPP: &str = cpp_file!("/db.hpp");

/// `CLOCK_MONOTONIC` in nanoseconds, which is what `steady_clock` reads.
pub(crate) fn monotonic_nanos() -> i64 {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: the struct is writable; this clock always exists on Linux.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
    time.tv_sec.wrapping_mul(1_000_000_000).wrapping_add(time.tv_nsec)
}

/// A time in nanoseconds, to measure how long something takes.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub(crate) struct Instant(i64);

impl Instant {
    pub(crate) const ZERO: Self = Instant(0);

    /// `std::chrono::steady_clock::now()`
    pub(crate) fn now() -> Self {
        Instant(monotonic_nanos())
    }

    /// The microseconds from this time to `end`, for a message.
    pub(crate) fn microseconds_until(self, end: Instant) -> Printable<'static> {
        Printable::int((end.0 - self.0) / 1000)
    }
}

// ---------------------------------------------------------------------------
// DB
// ---------------------------------------------------------------------------

/// `DB`: a database file that is open, or a database in memory.
///
/// It must stay in place, so there is only a [`DbRef`] to one. More than one thread uses it, so everything that changes is a
/// cell, and a mutex protects it. The fields are dropped in this order.
pub struct Db {
    log_id: u32,
    is_sync_agent: Cell<bool>,
    commit_listeners: std::sync::Mutex<Vec<Weak<dyn CommitListener>>>,
    logger: OnceCell<Arc<Logger>>,
    commit_helper: SharedCell<Option<Arc<AsyncCommitHelper>>>,
    /// The only version, if the database is immutable.
    fake_read_lock_if_immutable: Cell<Option<ReadLockInfo>>,
    file_format_version: Cell<i32>,
    path: Vec<u8>,
    /// Protected by `mutex`.
    write_transaction_open: Cell<bool>,
    /// What this shares with other processes. `None` if the database is not open, or immutable.
    session: SharedCell<Option<Arc<Session>>>,
    evac_stage: AtomicI32,
    /// The last version if this object has made it, and that commit came to its end. The write lock protects this.
    own_version: AtomicU64,
    /// The read locks of this object. Protected by `mutex`.
    local_locks_held: VecCell<ReadLockInfo>,
    used_space: Cell<usize>,
    locked_space: Cell<usize>,
    /// These three are protected by `mutex`.
    free_space: Cell<usize>,
    write_monitor: SharedCell<Option<Arc<WriteMonitor>>>,
    version_manager: SharedCell<Option<Arc<VersionManager>>>,
    /// What writes the history. An immutable database has none.
    history: Option<Box<Replication>>,
    alloc: Arc<SlabAlloc>,
    /// The number of transactions. Protected by `mutex`.
    transaction_count: Cell<i32>,
    mutex: Mutex,
    /// The base `std::enable_shared_from_this<DB>`.
    weak_this: Weak<Db>,
}

impl Db {
    /// `m_alloc`, a `SlabAlloc`.
    pub(crate) fn alloc(&self) -> &Arc<SlabAlloc> {
        &self.alloc
    }

    /// `*m_info`. The database must be open.
    fn info(&self) -> Arc<Session> {
        self.session.get().expect("the database is open")
    }

    fn version_manager(&self) -> Arc<VersionManager> {
        self.version_manager.get().expect("the database is open")
    }

    /// What tells other processes about writes, if this has a file.
    fn write_monitor(&self) -> Option<Arc<WriteMonitor>> {
        self.write_monitor.get()
    }

    /// `m_fake_read_lock_if_immutable`
    fn fake_read_lock(&self) -> Option<ReadLockInfo> {
        self.fake_read_lock_if_immutable.get()
    }

    fn commit_helper(&self) -> Option<Arc<AsyncCommitHelper>> {
        self.commit_helper.get()
    }

    /// `is_attached()`
    pub(crate) fn is_attached(&self) -> bool {
        self.fake_read_lock().is_some() || self.session.with(Option::is_some)
    }

    /// `get_replication()`
    pub(crate) fn replication(&self) -> Option<&Replication> {
        self.history.as_deref()
    }

    /// `m_logger`
    pub(crate) fn logger(&self) -> Option<&Logger> {
        self.logger.get().map(|logger| &**logger)
    }

    /// `get_logger()`
    pub(crate) fn shared_logger(&self) -> Option<Arc<Logger>> {
        self.logger.get().cloned()
    }

    /// `if (m_logger) m_logger->log(LogCategory::transaction, level, fmt, args...)`
    pub(crate) fn log_transaction(&self, level: i32, fmt: &CStr, args: &[Printable]) {
        if let Some(logger) = self.logger() {
            logger.log_format(LogCategory::Transaction, level, fmt, args); // Throws
        }
    }

    /// `if (m_logger) m_logger->log(level, fmt, args...)`
    pub(crate) fn log(&self, level: i32, fmt: &CStr, args: &[Printable]) {
        if let Some(logger) = self.logger() {
            logger.log_format(logger.category(), level, fmt, args); // Throws
        }
    }

    /// `reset_free_space_tracking()`: frees what a write transaction wrote since the last commit.
    ///
    /// # Safety
    /// Nothing uses these nodes after this.
    pub(crate) unsafe fn reset_free_space_tracking(&self) {
        // SAFETY: same contract.
        unsafe { self.alloc.reset_free_space_tracking() } // Throws
    }

    /// The size of the free space and of the rest, after the last commit of this object.
    pub(crate) fn space(&self) -> (usize, usize) {
        let _lock = self.mutex.lock(); // Throws
        (self.free_space.get(), self.used_space.get())
    }

    /// `shared_from_this()`. Throws if there is no reference any more.
    pub(crate) fn shared_from_this(&self) -> DbRef {
        let this = self.weak_this.upgrade();
        DbRef(this.unwrap_or_else(|| throw_bad_weak_ptr()))
    }

    /// The allocator, for the accessors of nodes in the file.
    pub(crate) fn alloc_ref(&self) -> AllocRef {
        self.alloc.alloc_ref()
    }
}

#[cold]
fn throw_bad_weak_ptr() -> ! {
    throw_foreign(Class::StdException, b"bad_weak_ptr")
}

// ---------------------------------------------------------------------------
// Logging, for files that are not converted yet
// ---------------------------------------------------------------------------

pub(crate) fn p_uint(v: u64) -> Printable<'static> {
    Printable::uint(v)
}
pub(crate) fn p_int(v: i64) -> Printable<'static> {
    Printable::int(v)
}
pub(crate) fn p_bytes(s: &[u8]) -> Printable<'_> {
    Printable::bytes(s)
}

pub(crate) const LEVEL_TRACE: i32 = 1;
pub(crate) const LEVEL_DEBUG: i32 = 2;
pub(crate) const LEVEL_DETAIL: i32 = 3;
pub(crate) const LEVEL_INFO: i32 = 4;
pub(crate) const LEVEL_ERROR: i32 = 6;

// ---------------------------------------------------------------------------
// Exceptions
// ---------------------------------------------------------------------------

/// `throw StaleAccessor(msg)`
#[cold]
pub(crate) fn throw_stale_accessor(msg: &[u8]) -> ! {
    crate::throw::throw(Class::StaleAccessor, code::StaleAccessor, msg)
}

/// `WrongTransactionState(msg)`
pub(crate) fn wrong_transaction_state(msg: &[u8]) -> Error {
    Error::new(Class::WrongTransactionState, code::WrongTransactionState, msg)
}

/// `throw WrongTransactionState(msg)`
#[cold]
pub(crate) fn throw_wrong_transaction_state(msg: &[u8]) -> ! {
    wrong_transaction_state(msg).throw()
}

/// `throw RuntimeError(code, msg)`
#[cold]
fn throw_runtime_error(code: i32, msg: &[u8]) -> ! {
    crate::throw::throw(Class::RuntimeError, code, msg)
}

// ---------------------------------------------------------------------------
// Assertions
// ---------------------------------------------------------------------------

/// `REALM_ASSERT_RELEASE(c)` / `REALM_UNREACHABLE()` failure in db.cpp.
#[cold]
#[track_caller]
fn db_terminate(msg: &CStr, line: i64) -> ! {
    crate::terminate::terminate(msg, DB_CPP, line)
}

/// `ReadLockInfo::check()`: `REALM_ASSERT_RELEASE_EX((m_top_ref & 7) == 0 &&
/// m_top_ref < m_file_size, m_version, m_reader_idx, m_top_ref, m_file_size)`.
pub(crate) fn read_lock_check(lock: &ReadLockInfo) {
    if lock.top_ref & 7 == 0 && lock.top_ref < lock.file_size {
        return;
    }
    let values = [lock.version, lock.reader_idx, lock.top_ref, lock.file_size].map(p_uint);
    crate::terminate::terminate_with_info(
        c"Assertion failed: (m_top_ref & 7) == 0 && m_top_ref < m_file_size",
        DB_HPP,
        476,
        c"(m_version, m_reader_idx, m_top_ref, m_file_size)",
        &values,
    )
}

// ---------------------------------------------------------------------------
// Simple members
// ---------------------------------------------------------------------------

/// `uint_fast64_t DB::get_number_of_versions()`
pub fn db_get_number_of_versions(this: &Db) -> u64 {
    if this.fake_read_lock().is_some() {
        return 1;
    }
    this.info().number_of_versions.load(Ordering::SeqCst)
}

/// `VersionID { version_type version = max; uint_fast32_t index = 0; }`
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct VersionId {
    pub version: u64,
    pub index: u64,
}

/// `VersionID DB::get_version_id_of_latest_snapshot()`
pub fn db_get_version_id_of_latest_snapshot(this: &Db) -> VersionId {
    if let Some(fake) = this.fake_read_lock() {
        return VersionId { version: fake.version, index: 0 };
    }
    let (version, index) = this.version_manager().latest_snapshot(); // Throws
    VersionId { version, index: index.into() }
}

/// `DB::version_type DB::get_version_of_latest_snapshot()`
pub fn db_get_version_of_latest_snapshot(this: &Db) -> u64 {
    db_get_version_id_of_latest_snapshot(this).version // Throws
}

/// `DB::CommitListener`
pub(crate) trait CommitListener {
    /// There is a new version. This must not add or remove listeners.
    fn on_commit(&self);
}

impl Db {
    fn listeners(&self) -> std::sync::MutexGuard<'_, Vec<Weak<dyn CommitListener>>> {
        self.commit_listeners.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `add_commit_listener(listener)`
    pub(crate) fn add_commit_listener(&self, listener: Weak<dyn CommitListener>) {
        self.listeners().push(listener);
    }

    /// `remove_commit_listener(listener)`: it is not in use after this.
    pub(crate) fn remove_commit_listener(&self, listener: &Weak<dyn CommitListener>) {
        self.listeners().retain(|other| !Weak::ptr_eq(other, listener));
    }

    fn notify_listeners(&self) {
        self.listeners().iter().filter_map(Weak::upgrade).for_each(|listener: Arc<dyn CommitListener>| listener.on_commit()); // Throws
    }
}

/// `DBRef`
#[derive(Clone)]
pub(crate) struct DbRef(Arc<Db>);

impl core::ops::Deref for DbRef {
    type Target = Db;
    fn deref(&self) -> &Db {
        &self.0
    }
}

// ---------------------------------------------------------------------------
// File helpers (static)
// ---------------------------------------------------------------------------

/// `DB::CoreFileType`
#[derive(Clone, Copy)]
enum CoreFile {
    Lock,
    Storage,
    Management,
    Note,
    Log,
}

impl CoreFile {
    /// What comes after the path of the database.
    fn suffix(self) -> &'static [u8] {
        match self {
            CoreFile::Lock => b".lock",
            CoreFile::Storage => b"",
            CoreFile::Management => b".management",
            CoreFile::Note => b".note",
            CoreFile::Log => b".log",
        }
    }

    /// `get_core_file(base_path, type)`: the path of this file.
    fn path(self, base_path: &[u8]) -> Vec<u8> {
        [base_path, self.suffix()].concat()
    }
}

/// `get_core_file(path, Note)`: the path for the named pipe of the database.
pub(crate) fn note_file_path(path: &[u8]) -> Vec<u8> {
    [path, CoreFile::Note.suffix()].concat()
}

/// `void DB::delete_files(const std::string& base_path, bool* did_delete, bool delete_lockfile)`
pub fn db_delete_files(base_path: &[u8], did_delete: Option<&mut bool>, delete_lockfile: bool) -> Result<(), Error> {
    let deleted = file_try_remove(&CoreFile::Storage.path(base_path))?;
    if let (true, Some(did_delete)) = (deleted, did_delete) {
        *did_delete = true;
    }
    file_try_remove(&CoreFile::Note.path(base_path))?;
    file_try_remove(&CoreFile::Log.path(base_path))?;
    try_remove_dir_recursive(&CoreFile::Management.path(base_path))?;
    if delete_lockfile {
        file_try_remove(&CoreFile::Lock.path(base_path))?;
    }
    Ok(())
}

/// `bool DB::call_with_lock(const std::string& realm_path, CallbackWithLock&& callback)`: calls `callback` with the
/// path while this process has the lock file. False if the database is in use.
pub(crate) fn call_with_lock(realm_path: &[u8], callback: impl FnOnce(&[u8]) -> Result<(), Error>) -> Result<bool, Error> {
    let mut lockfile = File::new();
    lockfile.open(&CoreFile::Lock.path(realm_path), Access::ReadWrite, Create::Auto)?;
    let is_locked = rw_lock(&lockfile, true, true)?;
    if is_locked {
        callback(realm_path)?;
    }
    Ok(is_locked)
}

/// `DBOptions::get_sys_tmp_dir()`: `$TMPDIR`, or nothing.
pub(crate) fn sys_tmp_dir() -> &'static [u8] {
    static DIR: OnceLock<OsString> = OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("TMPDIR").unwrap_or_default()).as_bytes()
}
