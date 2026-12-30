//! Port of `realm/db.cpp`: `DB` (session management over the `.lock` file,
//! read locks, the write mutex and its fairness ticketing, commit, compaction,
//! `write_copy`, file-format upgrade), its private helpers (`SharedInfo`,
//! `VersionList`, the version managers, `EncryptionMarkerObserver`,
//! `AsyncCommitHelper`, `DBLogger`) and `DisableReplication`.
//!
//! Layout. `DB` and friends are C++-shaped memory: the member offsets come from
//! the layout probe (`DB_*`, `RLI_*`, `DBOptions_*`, `Transaction_*`), the
//! private helper classes' offsets and heap sizes from the oracle's object code
//! (see `shared.rs`). Every heap allocation db.cpp makes before a commit can
//! reach the file through `Array::do_write_deep`'s padding, so allocation sizes
//! and their order are mirrored (strings via the libstdc++ growth helpers in
//! `serializer.rs`, vectors via the `size + max(size, n)` rule).
//!
//! db.o is the first archive member to emit several comdats (the
//! `IncompatibleLockFile` / `IncompatibleHistories` / `FileFormatUpgradeRequired`
//! / `DB::BadVersion` exception classes, the `DBLogger` class, the
//! `make_shared<DB>` control block, ...): the errors are
//! [`crate::error::Error`] now.
//!
//! Release build: `REALM_ASSERT[_3]` compile to nothing; `REALM_ASSERT_RELEASE`
//! and `REALM_UNREACHABLE` call `util::terminate`. Simulated failures are
//! compiled out. On Linux `InterprocessMutex` is a pointer to a `RobustMutex`
//! in the lock file (no emulation) and `is_thread_confined` is true.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{OnceCell, Cell, UnsafeCell};
use core::ffi::CStr;
use core::mem::{offset_of, MaybeUninit};
use core::sync::atomic::{AtomicI32, Ordering};
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::sync::{Arc, OnceLock, PoisonError, Weak};

use crate::error::noexcept;
use crate::abi::layout as L;
use crate::alloc_slab::SlabAlloc;
use crate::cxx::OnDrop;
use crate::error_codes::code;
use crate::file::{file_try_remove, rw_lock, try_remove_dir_recursive, File, MapBase};
use crate::interprocess_condvar::InterprocessCondVar;
use crate::libstdcxx::{CxxBox, StdString, VecCell};
use crate::logger::{LogCategory, Logger};
use crate::mutex::{InterprocessMutex, Mutex};
use crate::replication::Replication;
use crate::serializer::s_bytes;
use crate::throw::{Class, throw_foreign};
use crate::to_string::with_built;
use crate::transaction::{Stage, Transaction};
pub(crate) use crate::types::Printable;
use crate::unicode::{std_string_dispose, std_string_from_bytes};

pub(crate) mod async_helper;
mod commit_helper;
pub(crate) mod open;
mod options;
mod shared;
pub(crate) mod txn;

pub(crate) use crate::shared_ptr::{
    sp_add_ref, sp_release,
};
use commit_helper::AsyncCommitHelper;
pub(crate) use options::durability;
pub(crate) use shared::WriteMonitor;
use shared::{SharedInfo, VersionManager, SHARED_INFO_VERSION};
pub(crate) use shared::{LockType, ReadLockInfo};
pub(crate) use txn::TransactionRef;
pub(crate) use async_helper::OpenSettings;

const DB_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/db.cpp\0");
const DB_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/db.hpp\0");

extern "C" {
    #[link_name = "_ZNSt6chrono3_V212steady_clock3nowEv"]
    fn steady_clock_now() -> i64;
}

/// A time in nanoseconds, to measure how long something takes.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub(crate) struct Instant(i64);

impl Instant {
    pub(crate) const ZERO: Self = Instant(0);

    /// `std::chrono::steady_clock::now()`
    pub(crate) fn now() -> Self {
        // SAFETY: the function has no requirements.
        Instant(unsafe { steady_clock_now() })
    }

    /// The microseconds from this time to `end`, for a message.
    pub(crate) fn microseconds_until(self, end: Instant) -> Printable<'static> {
        Printable::int((end.0 - self.0) / 1000)
    }
}

// ---------------------------------------------------------------------------
// DB
// ---------------------------------------------------------------------------

/// A member that `open`, `close` and similar functions replace while the `DB` is shared.
///
/// The C++ class has the same rule for these members: nothing else may use the `DB` during such a
/// function, so that no reference from [`get`](Self::get) is in use when the value changes.
#[repr(transparent)]
struct MemberCell<T>(UnsafeCell<T>);

impl<T> MemberCell<T> {
    const fn new(value: T) -> Self {
        MemberCell(UnsafeCell::new(value))
    }

    fn get(&self) -> &T {
        // SAFETY: the contract of `get_mut` and `replace`.
        unsafe { &*self.0.get() }
    }

    /// # Safety
    /// Nothing else may use the value during `'a`.
    #[allow(clippy::mut_from_ref)]
    unsafe fn get_mut(&self) -> &mut T {
        // SAFETY: same contract.
        unsafe { &mut *self.0.get() }
    }

    /// Sets the value and returns the old one.
    ///
    /// # Safety
    /// There may be no reference to the old value.
    unsafe fn replace(&self, value: T) -> T {
        // SAFETY: same contract.
        core::mem::replace(unsafe { self.get_mut() }, value)
    }
}

/// `DB`: a database file that is open, or a database in memory.
///
/// It must stay in place, so there is only a [`DbRef`] to one. More than one thread uses it, so everything that changes is a
/// cell, and a mutex protects it. The fields are dropped in this order.
pub struct Db {
    log_id: u32,
    is_sync_agent: Cell<bool>,
    commit_listeners: std::sync::Mutex<Vec<Weak<dyn CommitListener>>>,
    logger: MemberCell<Option<Arc<Logger>>>,
    commit_helper: MemberCell<Option<Box<AsyncCommitHelper>>>,
    pick_next_writer: InterprocessCondVar,
    new_commit_available: InterprocessCondVar,
    versionlist_mutex: InterprocessMutex,
    controlmutex: InterprocessMutex,
    /// The only version, if the database is immutable.
    fake_read_lock_if_immutable: MemberCell<Option<CxxBox<ReadLockInfo>>>,
    writemutex: InterprocessMutex,
    file_format_version: Cell<i32>,
    db_path: MemberCell<StdString>,
    /// Protected by `mutex`.
    write_transaction_open: Cell<bool>,
    /// Protected by `controlmutex`.
    wait_for_change_enabled: Cell<bool>,
    /// The lock file in memory, or `in_memory_info`. Null if the database is not open.
    info: Cell<*const SharedInfo>,
    in_memory_info: MemberCell<Option<CxxBox<SharedInfo>>>,
    file_map: MemberCell<MapBase>,
    /// The lock file.
    file: MemberCell<File>,
    evac_stage: AtomicI32,
    /// The read locks of this object. Protected by `mutex`.
    local_locks_held: VecCell<ReadLockInfo>,
    used_space: Cell<usize>,
    locked_space: Cell<usize>,
    /// These three are protected by `mutex`.
    free_space: Cell<usize>,
    replication: Cell<*const Replication>,
    write_monitor: MemberCell<Option<Arc<WriteMonitor>>>,
    version_manager: MemberCell<Option<Arc<VersionManager>>>,
    /// The `Replication` that this owns, or null.
    history: OnceCell<Box<Replication>>,
    alloc: SlabAlloc,
    /// The number of transactions. Protected by `mutex`.
    transaction_count: Cell<i32>,
    mutex: Mutex,
    /// The base `std::enable_shared_from_this<DB>`.
    weak_this: OnceCell<Weak<Db>>,
}

impl Db {
    /// `m_alloc`, a `SlabAlloc`.
    pub(crate) fn alloc(&self) -> *mut u8 {
        self.alloc.as_ptr()
    }

    /// `*m_info`. The database must be open.
    fn info(&self) -> &SharedInfo {
        let info = self.info.get();
        assert!(!info.is_null(), "the database is not open");
        // SAFETY: the memory is mapped until `close`, which clears the pointer.
        unsafe { &*info }
    }

    fn version_manager(&self) -> &Arc<VersionManager> {
        self.version_manager.get().as_ref().expect("the database is open")
    }

    /// What tells other processes about writes, if this has a file.
    fn write_monitor(&self) -> Option<&Arc<WriteMonitor>> {
        self.write_monitor.get().as_ref()
    }

    /// `m_fake_read_lock_if_immutable`
    fn fake_read_lock(&self) -> Option<&ReadLockInfo> {
        self.fake_read_lock_if_immutable.get().as_deref()
    }

    fn commit_helper(&self) -> Option<&AsyncCommitHelper> {
        self.commit_helper.get().as_deref()
    }

    /// `is_attached()`
    pub(crate) fn is_attached(&self) -> bool {
        self.fake_read_lock().is_some() || !self.info.get().is_null()
    }

    /// Where the pointer to the replication is, which is null for a database without one.
    pub(crate) fn repl_slot(&self) -> *const *mut u8 {
        self.replication.as_ptr().cast_const().cast()
    }

    /// `get_replication()`
    pub(crate) fn replication(&self) -> Option<&Replication> {
        // SAFETY: C++ and `open` set it to a replication that exists for longer than the database.
        unsafe { self.replication.get().as_ref() }
    }

    /// `m_logger`
    pub(crate) fn logger(&self) -> Option<&Logger> {
        self.logger.get().as_deref()
    }

    /// `get_logger()`
    pub(crate) fn shared_logger(&self) -> Option<Arc<Logger>> {
        self.logger.get().clone()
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
        let this = self.weak_this.get().and_then(Weak::upgrade);
        DbRef(this.unwrap_or_else(|| throw_bad_weak_ptr()))
    }

    /// The address of the allocator.
    pub(crate) fn alloc_ptr(&self) -> *const u8 {
        core::ptr::from_ref(&self.alloc).cast()
    }
}

#[cold]
fn throw_bad_weak_ptr() -> ! {
    throw_foreign(Class::StdException, b"bad_weak_ptr")
}

// ---------------------------------------------------------------------------
// Logging, for files that are not converted yet
// ---------------------------------------------------------------------------

const _: () = {
    assert!(size_of::<Printable>() == L::Printable_SIZE);
    assert!(L::Printable_m_uint == 8 && L::Printable_m_string_len == 8 && L::StringView_len_then_ptr);
    assert!(L::Printable_m_callback_data == 8 && L::Printable_m_callback_fn == 16);
    assert!(L::Printable_Type_Int == Printable::INT && L::Printable_Type_Uint == Printable::UINT);
    assert!(L::Printable_Type_Double == Printable::DOUBLE && L::Printable_Type_String == Printable::STRING);
    assert!(L::Printable_Type_Callback == Printable::CALLBACK);
};

pub(crate) fn p_uint(v: u64) -> Printable<'static> {
    Printable::uint(v)
}
pub(crate) fn p_int(v: i64) -> Printable<'static> {
    Printable::int(v)
}
/// `Printable` of kind `Callback`: `f(os, data)` prints the value.
///
/// # Safety
/// During `'a`, a call of `f` with a constructed `std::ostream` and `data` must be sound.
pub(crate) unsafe fn p_callback<'a>(
    data: *const u8,
    f: unsafe extern "C-unwind" fn(*mut u8, *const u8),
) -> Printable<'a> {
    // SAFETY: same contract.
    unsafe { Printable::callback(data, f) }
}
pub(crate) fn p_bytes(s: &[u8]) -> Printable<'_> {
    Printable::bytes(s)
}
/// # Safety
/// `s` must be a `std::string` that does not change before it is printed.
pub(crate) unsafe fn p_string<'a>(s: *const u8) -> Printable<'a> {
    // SAFETY: same contract.
    p_bytes(unsafe { s_bytes(s) })
}

/// `util::format(fmt, {values...})` into the uninitialized string `ret`.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
pub(crate) unsafe fn format_into(ret: *mut u8, fmt: &CStr, values: &[Printable]) {
    // SAFETY: same contract.
    unsafe { crate::to_string::format_into(ret.cast(), fmt, values) } // Throws
}

pub(crate) const LEVEL_TRACE: i32 = 1;
pub(crate) const LEVEL_DEBUG: i32 = 2;
pub(crate) const LEVEL_DETAIL: i32 = 3;
pub(crate) const LEVEL_INFO: i32 = 4;
pub(crate) const LEVEL_ERROR: i32 = 6;

// ---------------------------------------------------------------------------
// std::string helpers
// ---------------------------------------------------------------------------

/// `lhs + rhs` (GCC 13 `__str_concat`: reserve the sum, append both) into the
/// uninitialized `ret`.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
pub(crate) unsafe fn s_concat(ret: *mut u8, lhs: &[u8], rhs: &[u8]) {
    // SAFETY: same contract.
    unsafe { StdString::construct_concat(ret.cast(), lhs, rhs) } // Throws
}

/// A `std::string` local, destroyed with the scope.
///
/// Unlike `CxxObj`, it may be returned by value: a short string points into
/// itself, so every access first re-points a short string's data pointer at
/// the object's current address (`addr` is where it was last seen; a heap
/// pointer never equals a dead stack slot's buffer address).
pub(crate) struct LocalString {
    buf: [u64; L::StdString_SIZE / 8],
    addr: usize,
    live: bool,
}
impl LocalString {
    /// `std::string(bytes)`
    pub(crate) fn from_bytes(bytes: &[u8]) -> Self {
        // SAFETY: this constructs the string.
        unsafe { Self::with(|p| std_string_from_bytes(p, bytes)) } // Throws
    }
    /// `lhs + rhs`
    pub(crate) fn concat(lhs: &[u8], rhs: &[u8]) -> Self {
        // SAFETY: this constructs the string.
        unsafe { Self::with(|p| s_concat(p, lhs, rhs)) } // Throws
    }
    /// A string built by `f` into uninitialized storage.
    ///
    /// # Safety
    /// `f` must construct a `std::string` at its argument.
    pub(crate) unsafe fn with(f: impl FnOnce(*mut u8)) -> Self {
        let mut s = LocalString { buf: [0; L::StdString_SIZE / 8], addr: 0, live: false };
        let p: *mut u8 = s.buf.as_mut_ptr().cast();
        f(p); // Throws
        s.addr = p as usize;
        s.live = true;
        s
    }
    #[inline]
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        let p: *mut u8 = self.buf.as_mut_ptr().cast();
        if self.addr != p as usize {
            let data = p.cast::<usize>();
            // SAFETY: the pointer to the data is the first field of the string.
            unsafe {
                if *data == self.addr + 16 {
                    *data = p as usize + 16;
                }
            }
            self.addr = p as usize;
        }
        p
    }
    pub(crate) fn string(&mut self) -> &mut StdString {
        assert!(self.live);
        // SAFETY: the string is constructed, and `ptr` repairs it after a move.
        unsafe { &mut *self.ptr().cast() }
    }
    #[inline]
    pub(crate) fn bytes(&mut self) -> &[u8] {
        self.string().as_bytes()
    }
    /// Destroy now (in place).
    pub(crate) fn destroy(&mut self) {
        if self.live {
            self.live = false;
            // SAFETY: the string was constructed, and this happens once.
            unsafe { std_string_dispose(self.ptr()) }
        }
    }
}
impl Drop for LocalString {
    fn drop(&mut self) {
        self.destroy()
    }
}

// ---------------------------------------------------------------------------
// Exceptions
// ---------------------------------------------------------------------------

/// `throw StaleAccessor(msg)`
#[cold]
pub(crate) fn throw_stale_accessor(msg: &[u8]) -> ! {
    crate::throw::throw(Class::StaleAccessor, code::StaleAccessor, msg)
}

/// `throw WrongTransactionState(msg)`
#[cold]
pub(crate) fn throw_wrong_transaction_state(msg: &[u8]) -> ! {
    crate::throw::throw(Class::WrongTransactionState, code::WrongTransactionState, msg)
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
fn db_terminate(msg: &CStr, line: i64) -> ! {
    let mut empty = [0usize; 2];
    // SAFETY: the strings end with a NUL.
    unsafe { crate::terminate::terminate(msg.as_ptr().cast(), DB_CPP.as_ptr(), line, &mut empty) }
}

/// `ReadLockInfo::check()`: `REALM_ASSERT_RELEASE_EX((m_top_ref & 7) == 0 &&
/// m_top_ref < m_file_size, m_version, m_reader_idx, m_top_ref, m_file_size)`.
pub(crate) fn read_lock_check(lock: &ReadLockInfo) {
    if lock.top_ref & 7 == 0 && lock.top_ref < lock.file_size {
        return;
    }
    let values = [lock.version, lock.reader_idx, lock.top_ref, lock.file_size].map(p_uint);
    let mut list = [values.as_ptr() as usize, values.len()];
    // SAFETY: the strings end with a NUL, and the list has the values.
    unsafe {
        crate::terminate::terminate_with_info(
            c"Assertion failed: (m_top_ref & 7) == 0 && m_top_ref < m_file_size".as_ptr().cast(),
            DB_HPP.as_ptr(),
            476,
            c"(m_version, m_reader_idx, m_top_ref, m_file_size)".as_ptr().cast(),
            &mut list,
        )
    }
}

// ---------------------------------------------------------------------------
// make_transaction_ref
// ---------------------------------------------------------------------------

impl Db {
    /// `make_transaction_ref(shared_from_this(), &m_alloc, lock, stage)`: a new `Transaction`, which owns the
    /// read lock from then on.
    fn make_transaction_ref(&self, lock: &ReadLockInfo, stage: Stage) -> TransactionRef {
        let mut transaction = Arc::new_uninit();
        let this = Arc::get_mut(&mut transaction).expect("there is one reference").as_mut_ptr();
        // SAFETY: this constructs the transaction, which stays in place. The allocator is that of this database.
        unsafe {
            Transaction::construct(this, self.shared_from_this(), self.alloc(), lock, stage); // Throws
            TransactionRef::new(transaction.assume_init())
        }
    }
}

// ---------------------------------------------------------------------------
// Simple members
// ---------------------------------------------------------------------------

/// `uint_fast64_t DB::get_number_of_versions()`
pub extern "C" fn db_get_number_of_versions(this: &Db) -> u64 {
    if this.fake_read_lock().is_some() {
        return 1;
    }
    this.info().number_of_versions.load(Ordering::SeqCst)
}

/// `VersionID { version_type version = max; uint_fast32_t index = 0; }` (two
/// 64-bit words), returned
/// in rax:rdx.
#[repr(C)]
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

    /// `std::string(get_core_file(base_path, type))`
    ///
    /// # Safety
    /// `ret` must be writable. The string must stay in place.
    unsafe fn construct_path(self, ret: *mut StdString, base_path: &StdString) {
        let base_path = base_path.as_bytes();
        // SAFETY: same contract.
        unsafe {
            match self {
                CoreFile::Storage => StdString::construct_from(ret, base_path), // Throws
                _ => StdString::construct_concat(ret, base_path, self.suffix()), // Throws
            }
        }
    }

    /// Calls `f` with the path of this file.
    fn with_path<R>(self, base_path: &StdString, f: impl FnOnce(&StdString) -> R) -> R {
        // SAFETY: this constructs the string.
        unsafe { with_built(|path| self.construct_path(path, base_path), |path| f(path)) } // Throws
    }
}

/// `get_core_file(path, Note)`: the path for the named pipe of the database.
pub(crate) fn note_file_path(path: &[u8]) -> Vec<u8> {
    [path, CoreFile::Note.suffix()].concat()
}

/// `void DB::delete_files(const std::string& base_path, bool* did_delete, bool delete_lockfile)`
pub fn db_delete_files(base_path: &StdString, did_delete: Option<&mut bool>, delete_lockfile: u32) {
    let deleted = CoreFile::Storage.with_path(base_path, |path| file_try_remove(path)); // Throws
    if let (true, Some(did_delete)) = (deleted, did_delete) {
        *did_delete = true;
    }
    CoreFile::Note.with_path(base_path, |path| file_try_remove(path)); // Throws
    CoreFile::Log.with_path(base_path, |path| file_try_remove(path)); // Throws
    CoreFile::Management.with_path(base_path, |path| try_remove_dir_recursive(path)); // Throws
    if delete_lockfile as u8 != 0 {
        CoreFile::Lock.with_path(base_path, |path| file_try_remove(path)); // Throws
    }
}

/// `util::FunctionRef<void(const std::string&)>`
#[repr(C)]
pub struct CallbackWithLock {
    object: *mut u8,
    call: unsafe extern "C-unwind" fn(*mut u8, &StdString),
}

/// `call_with_lock(realm_path, callback)`: false if the database is in use.
pub(crate) fn call_with_lock(realm_path: &StdString, callback: impl FnOnce(&StdString)) -> bool {
    /// # Safety
    /// `object` must be an `Option<F>`.
    unsafe extern "C-unwind" fn call<F: FnOnce(&StdString)>(object: *mut u8, path: &StdString) {
        // SAFETY: same contract.
        if let Some(callback) = unsafe { (*object.cast::<Option<F>>()).take() } {
            callback(path) // Throws
        }
    }
    fn callback_of<F: FnOnce(&StdString)>(callback: &mut Option<F>) -> CallbackWithLock {
        CallbackWithLock { object: (&raw mut *callback).cast(), call: call::<F> }
    }
    let mut callback = Some(callback);
    // SAFETY: the function belongs to the object, which lives until the end of the call.
    unsafe { db_call_with_lock(realm_path, &callback_of(&mut callback)) } // Throws
}

/// `bool DB::call_with_lock(const std::string& realm_path, CallbackWithLock&& callback)`: false if the
/// database is in use.
///
/// # Safety
/// `callback` must be valid.
pub unsafe fn db_call_with_lock(realm_path: &StdString, callback: &CallbackWithLock) -> bool {
    CoreFile::Lock.with_path(realm_path, |lockfile_path| {
        File::with_new(|lockfile| {
            lockfile.open(lockfile_path.as_bytes(), L::File_access_ReadWrite, L::File_create_Auto, 0); // Throws
            let lockfile = &*lockfile;
            let _close = OnDrop::new(|| lockfile.close());
            // C++ makes the path for a named pipe also where it needs none.
            CoreFile::Management.with_path(realm_path, |_| ()); // Throws
            let is_locked = rw_lock(lockfile, 1, 1); // Throws
            if is_locked {
                // SAFETY: same contract.
                unsafe { (callback.call)(callback.object, realm_path) } // Throws
            }
            is_locked
        })
    })
}

/// `DBOptions::get_sys_tmp_dir()`: `$TMPDIR`, or nothing.
pub(crate) fn sys_tmp_dir() -> &'static [u8] {
    static DIR: OnceLock<OsString> = OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("TMPDIR").unwrap_or_default()).as_bytes()
}
