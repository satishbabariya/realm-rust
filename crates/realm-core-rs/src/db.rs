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
//! `make_shared<DB>` control block, ...): those are defined here or in
//! `exceptions.rs`.
//!
//! Release build: `REALM_ASSERT[_3]` compile to nothing; `REALM_ASSERT_RELEASE`
//! and `REALM_UNREACHABLE` call `util::terminate`. Simulated failures are
//! compiled out. On Linux `InterprocessMutex` is a pointer to a `RobustMutex`
//! in the lock file (no emulation) and `is_thread_confined` is true.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, UnsafeCell};
use core::ffi::{c_char, CStr};
use core::mem::{offset_of, MaybeUninit};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, PoisonError, Weak};

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::abi::vtable::{address_point, Slot};
use crate::alloc_slab::SlabAlloc;
use crate::cxx::{noexcept, OnDrop, OnUnwind, PendingException};
use crate::error_codes::code;
use crate::file::{file_try_remove, rw_lock, try_remove_dir_recursive, File, MapBase};
use crate::interprocess_condvar::InterprocessCondVar;
use crate::libstdcxx::{CxxBox, Movable, StdString, VecCell};
use crate::logger::{LogCategory, Logger, CAT_TRANSACTION};
use crate::mutex::{InterprocessMutex, Mutex};
use crate::replication::handle::Replication;
use crate::serializer::s_bytes;
use crate::throw::Class;
use crate::to_string::with_built;
use crate::transaction::{close as transaction_close, initialize_replication, transaction_d0, Stage, Transaction};
pub(crate) use crate::types::Printable;
use crate::unicode::{std_string_dispose, std_string_from_bytes};

pub(crate) mod async_helper;
mod commit_helper;
mod logger;
pub(crate) mod open;
mod options;
mod shared;
pub(crate) mod txn;

pub(crate) use crate::shared_ptr::{
    sp_add_ref, sp_add_ref_lock, sp_counts, sp_release, sp_weak_add_ref, sp_weak_release, SharedPtr, WeakPtr, SP_USE,
};
use commit_helper::AsyncCommitHelper;
pub(crate) use options::durability;
use options::UpgradeCallback;
use shared::{EncryptionMarkerObserver, SharedInfo, VersionManagerBox, SHARED_INFO_VERSION};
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
/// The object is made by `std::make_shared`, and C++ functions that are not ported read its fields.
/// More than one thread uses it, so everything that changes is a cell, and a mutex protects it.
#[repr(C)]
pub struct Db {
    /// The base `std::enable_shared_from_this<DB>`.
    weak_this: MemberCell<WeakPtr>,
    mutex: Mutex,
    /// The number of transactions. Protected by `mutex`.
    transaction_count: Cell<i32>,
    alloc: SlabAlloc,
    /// The `Replication` that this owns, or null.
    history: Cell<*mut u8>,
    version_manager: MemberCell<Option<VersionManagerBox>>,
    marker_observer: MemberCell<Option<CxxBox<EncryptionMarkerObserver>>>,
    replication: Cell<*const Replication>,
    /// These three are protected by `mutex`.
    free_space: Cell<usize>,
    locked_space: Cell<usize>,
    used_space: Cell<usize>,
    /// The read locks of this object. Protected by `mutex`.
    local_locks_held: VecCell<ReadLockInfo>,
    evac_stage: AtomicI32,
    /// The lock file.
    file: MemberCell<File>,
    file_map: MemberCell<MapBase>,
    in_memory_info: MemberCell<Option<CxxBox<SharedInfo>>>,
    /// The lock file in memory, or `in_memory_info`. Null if the database is not open.
    info: Cell<*const SharedInfo>,
    /// Protected by `controlmutex`.
    wait_for_change_enabled: Cell<bool>,
    /// Protected by `mutex`.
    write_transaction_open: Cell<bool>,
    db_path: MemberCell<StdString>,
    file_format_version: Cell<i32>,
    writemutex: InterprocessMutex,
    /// The only version, if the database is immutable.
    fake_read_lock_if_immutable: MemberCell<Option<CxxBox<ReadLockInfo>>>,
    controlmutex: InterprocessMutex,
    versionlist_mutex: InterprocessMutex,
    new_commit_available: InterprocessCondVar,
    pick_next_writer: InterprocessCondVar,
    upgrade_callback: UpgradeCallback,
    commit_helper: MemberCell<Option<CxxBox<AsyncCommitHelper>>>,
    logger: MemberCell<SharedPtr>,
    commit_listeners: std::sync::Mutex<Vec<Weak<dyn CommitListener>>>,
    /// C++ has larger types for the listeners.
    _unused: [u64; 4],
    is_sync_agent: Cell<bool>,
    log_id: u32,
}

const _: () = {
    assert!(size_of::<Db>() == L::DB_SIZE && offset_of!(Db, weak_this) == 0);
    assert!(offset_of!(Db, mutex) == L::DB_m_mutex);
    assert!(offset_of!(Db, transaction_count) == L::DB_m_transaction_count);
    assert!(offset_of!(Db, alloc) == L::DB_m_alloc && offset_of!(Db, history) == L::DB_m_history);
    assert!(offset_of!(Db, version_manager) == L::DB_m_version_manager);
    assert!(offset_of!(Db, marker_observer) == L::DB_m_marker_observer);
    assert!(offset_of!(Db, replication) == L::DB_m_replication);
    assert!(offset_of!(Db, free_space) == L::DB_m_free_space);
    assert!(offset_of!(Db, locked_space) == L::DB_m_locked_space);
    assert!(offset_of!(Db, used_space) == L::DB_m_used_space);
    assert!(offset_of!(Db, local_locks_held) == L::DB_m_local_locks_held);
    assert!(offset_of!(Db, evac_stage) == L::DB_m_evac_stage);
    assert!(offset_of!(Db, file) == L::DB_m_file && offset_of!(Db, file_map) == L::DB_m_file_map);
    assert!(offset_of!(Db, in_memory_info) == L::DB_m_in_memory_info && offset_of!(Db, info) == L::DB_m_info);
    assert!(offset_of!(Db, wait_for_change_enabled) == L::DB_m_wait_for_change_enabled);
    assert!(offset_of!(Db, write_transaction_open) == L::DB_m_write_transaction_open);
    assert!(offset_of!(Db, db_path) == L::DB_m_db_path);
    assert!(offset_of!(Db, file_format_version) == L::DB_m_file_format_version);
    assert!(offset_of!(Db, writemutex) == L::DB_m_writemutex);
    assert!(offset_of!(Db, fake_read_lock_if_immutable) == L::DB_m_fake_read_lock_if_immutable);
    assert!(offset_of!(Db, controlmutex) == L::DB_m_controlmutex);
    assert!(offset_of!(Db, versionlist_mutex) == L::DB_m_versionlist_mutex);
    assert!(offset_of!(Db, new_commit_available) == L::DB_m_new_commit_available);
    assert!(offset_of!(Db, pick_next_writer) == L::DB_m_pick_next_writer);
    assert!(offset_of!(Db, upgrade_callback) == L::DB_m_upgrade_callback);
    assert!(offset_of!(Db, commit_helper) == L::DB_m_commit_helper && offset_of!(Db, logger) == L::DB_m_logger);
    assert!(offset_of!(Db, is_sync_agent) == L::DB_m_is_sync_agent && offset_of!(Db, log_id) == L::DB_m_log_id);
};

impl Db {
    /// The `DB` at an address, for files that are not converted yet.
    ///
    /// # Safety
    /// `this` must be a constructed `DB` that exists during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Db {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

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

    fn version_manager(&self) -> &VersionManagerBox {
        self.version_manager.get().as_ref().expect("the database is open")
    }

    /// The marker observer as a C++ `WriteMarker*`, or null.
    fn write_marker(&self) -> *mut u8 {
        self.marker_observer.get().as_ref().map_or(null_mut(), |observer| observer.as_write_marker())
    }

    /// The marker observer as a C++ `WriteObserver*`, or null.
    fn write_observer(&self) -> *mut u8 {
        self.marker_observer.get().as_ref().map_or(null_mut(), |observer| observer.as_write_observer())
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

    /// `get_replication()`
    pub(crate) fn replication(&self) -> Option<&Replication> {
        // SAFETY: C++ and `open` set it to a replication that exists for longer than the database.
        unsafe { self.replication.get().as_ref() }
    }

    /// `m_logger`
    pub(crate) fn logger(&self) -> Option<&Logger> {
        // SAFETY: the `shared_ptr` has a `util::Logger`, or null.
        unsafe { self.logger.get().get().cast::<Logger>().as_ref() }
    }

    /// `get_logger()`
    pub(crate) fn shared_logger(&self) -> SharedPtr {
        self.logger.get().clone()
    }

    /// `if (m_logger) m_logger->log(LogCategory::transaction, level, fmt, args...)`
    pub(crate) fn log_transaction(&self, level: i32, fmt: &CStr, args: &[Printable]) {
        if let Some(logger) = self.logger() {
            logger.log_format(CAT_TRANSACTION.get(), level, fmt, args); // Throws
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

    /// `shared_from_this()`. Throws if there is no `shared_ptr` any more.
    pub(crate) fn shared_from_this(&self) -> SharedPtr {
        self.weak_this.get().lock().unwrap_or_else(|| throw_bad_weak_ptr())
    }

    /// `m_history = std::move(history)`: deletes the old one.
    ///
    /// # Safety
    /// `history` must be null or a `Replication` from `new`, which this owns now. The old one is not
    /// used again.
    unsafe fn set_history(&self, history: *mut u8) {
        // SAFETY: same contract.
        unsafe { delete_replication(self.history.replace(history)) }
    }
}

/// `delete replication`
///
/// # Safety
/// `replication` must be null or a `Replication` from `new`, and is not used again.
unsafe fn delete_replication(replication: *mut u8) {
    if !replication.is_null() {
        // SAFETY: same contract. The deleting destructor is the second function.
        unsafe { vtable_fn::<unsafe extern "C-unwind" fn(*mut u8)>(replication, 8)(replication) }
    }
}

#[cold]
fn throw_bad_weak_ptr() -> ! {
    extern "C" {
        #[link_name = "_ZTISt12bad_weak_ptr"]
        static BAD_WEAK_PTR_TI: [u8; 0];
        #[link_name = "_ZTVSt12bad_weak_ptr"]
        static BAD_WEAK_PTR_VTABLE: [*const u8; 0];
        #[link_name = "_ZNSt12bad_weak_ptrD1Ev"]
        fn bad_weak_ptr_d1(p: *mut u8);
    }
    let exception = PendingException::new(size_of::<*const u8>());
    // SAFETY: the class has only the vptr.
    unsafe {
        exception.ptr().cast::<*const u8>().write((&raw const BAD_WEAK_PTR_VTABLE).cast::<u8>().add(16));
        exception.throw((&raw const BAD_WEAK_PTR_TI).cast(), bad_weak_ptr_d1)
    }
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

/// `logger.would_log(cat, level)`
///
/// # Safety
/// `logger` must be a `util::Logger`, and `cat` a `LogCategory`.
pub(crate) unsafe fn would_log(logger: *const u8, cat: *const u8, level: i32) -> bool {
    // SAFETY: same contract.
    unsafe { (*logger.cast::<Logger>()).would_log(&*cat.cast(), level) }
}

/// `Logger::do_log(cat, level, fmt, params...)` (the template): format, then
/// the virtual `do_log`.
///
/// # Safety
/// `logger` must be a `util::Logger`, and `cat` a `LogCategory`.
pub(crate) unsafe fn logger_do_log(logger: *mut u8, cat: *const u8, level: i32, fmt: &CStr, values: &[Printable]) {
    // SAFETY: same contract. This constructs the string.
    unsafe {
        with_built(
            |text| crate::to_string::format_into(text, fmt, values),
            |text| Logger::log(logger.cast(), &*cat.cast::<LogCategory>(), level, text),
        ) // Throws
    }
}

/// `logger->log(cat, level, fmt, params...)`
///
/// # Safety
/// As for [`logger_do_log`].
pub(crate) unsafe fn logger_log_cat(logger: *mut u8, cat: *const u8, level: i32, fmt: &CStr, values: &[Printable]) {
    // SAFETY: same contract.
    unsafe { (*logger.cast::<Logger>()).log_format(&*cat.cast(), level, fmt, values) } // Throws
}

/// `logger->log(level, fmt, params...)` (the logger's own category)
///
/// # Safety
/// `logger` must be a `util::Logger`.
pub(crate) unsafe fn logger_log(logger: *mut u8, level: i32, fmt: &CStr, values: &[Printable]) {
    // SAFETY: same contract.
    let logger = unsafe { &*logger.cast::<Logger>() };
    logger.log_format(logger.category(), level, fmt, values) // Throws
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
    /// `util::format(fmt, values...)`
    pub(crate) fn format(fmt: &CStr, values: &[Printable]) -> Self {
        // SAFETY: this constructs the string.
        unsafe { Self::with(|p| format_into(p, fmt, values)) } // Throws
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

/// `_Sp_counted_deleter<Transaction*, TransactionDeleter, std::allocator<void>>`: the control block of
/// a `TransactionRef`. The class is local to db.cpp, and nothing uses its typeinfo.
#[repr(C)]
struct TransactionBlock {
    vptr: *const u8,
    use_count: i32,
    weak_count: i32,
    transaction: *mut Transaction,
}
const _: () = assert!(size_of::<TransactionBlock>() == 0x18 && offset_of!(TransactionBlock, transaction) == 0x10);
// SAFETY: no field points into the object.
unsafe impl Movable for TransactionBlock {}

static TRANSACTION_BLOCK_VTABLE: [Slot; 7] = [
    Slot::new(core::ptr::null()),
    Slot::new(core::ptr::null()),
    Slot::new(transaction_block_d1 as *const u8),
    Slot::new(transaction_block_free as *const u8),
    Slot::new(transaction_block_dispose as *const u8),
    Slot::new(transaction_block_free as *const u8),
    Slot::new(transaction_block_get_deleter as *const u8),
];

extern "C" fn transaction_block_d1(_this: *mut TransactionBlock) {}

/// The deleting destructor, and `_M_destroy()`.
///
/// # Safety
/// `this` must be from `make_transaction_ref`, and is not used again.
unsafe extern "C" fn transaction_block_free(this: *mut TransactionBlock) {
    // SAFETY: same contract.
    drop(unsafe { CxxBox::from_raw(this) });
}

/// `_M_dispose()`
///
/// # Safety
/// The last `shared_ptr` to the transaction must be gone.
unsafe extern "C-unwind" fn transaction_block_dispose(this: *mut TransactionBlock) {
    // SAFETY: same contract.
    unsafe { delete_transaction((*this).transaction) } // Throws
}

extern "C" fn transaction_block_get_deleter(_this: *mut TransactionBlock, _type_info: *const u8) -> *mut u8 {
    null_mut()
}

/// `TransactionDeleter(t)`: `t->close(); delete t;`
///
/// # Safety
/// `transaction` must be a `Transaction` from `new`, and is not used again.
unsafe fn delete_transaction(transaction: *mut Transaction) {
    // SAFETY: same contract. The class has no subclass.
    unsafe {
        transaction_close(&*transaction); // Throws
        transaction_d0(transaction);
    }
}

impl Db {
    /// `make_transaction_ref(shared_from_this(), &m_alloc, lock, stage)`: a new `Transaction`, which owns the
    /// read lock from then on.
    fn make_transaction_ref(&self, lock: &ReadLockInfo, stage: Stage) -> TransactionRef {
        let db = self.shared_from_this(); // Throws
        // SAFETY: this constructs the transaction, which copies the pointer to the database. If there
        // is no memory for the control block, C++ also calls the deleter.
        unsafe {
            let transaction = CxxBox::construct(|this| {
                Transaction::construct(this, &db, self.alloc(), lock, stage) // Throws
            })
            .into_raw();
            drop(db);
            let on_unwind = OnUnwind::new(transaction, |transaction| delete_transaction(transaction));
            let block = CxxBox::new(TransactionBlock {
                vptr: address_point(&TRANSACTION_BLOCK_VTABLE),
                use_count: 1,
                weak_count: 1,
                transaction,
            }); // Throws
            on_unwind.disarm();
            TransactionRef::new(SharedPtr::from_raw([transaction.cast(), block.into_raw().cast()]))
        }
    }
}

// ---------------------------------------------------------------------------
// Simple members
// ---------------------------------------------------------------------------

/// `size_t DB::get_allocated_size() const`
#[export_name = "_ZNK5realm2DB18get_allocated_sizeEv"]
pub extern "C" fn db_get_allocated_size(this: &Db) -> usize {
    this.alloc.allocated_size()
}

/// `bool DB::other_writers_waiting_for_lock() const`
#[export_name = "_ZNK5realm2DB30other_writers_waiting_for_lockEv"]
pub extern "C" fn db_other_writers_waiting_for_lock(this: &Db) -> bool {
    let info = this.info();
    let next_ticket = info.next_ticket.load(Ordering::Relaxed);
    let next_served = info.next_served.load(Ordering::Relaxed);
    next_ticket > next_served.wrapping_add(1)
}

/// `uint_fast64_t DB::get_number_of_versions()`
#[export_name = "_ZN5realm2DB22get_number_of_versionsEv"]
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
#[export_name = "_ZN5realm2DB33get_version_id_of_latest_snapshotEv"]
pub extern "C-unwind" fn db_get_version_id_of_latest_snapshot(this: &Db) -> VersionId {
    if let Some(fake) = this.fake_read_lock() {
        return VersionId { version: fake.version, index: 0 };
    }
    let (version, index) = this.version_manager().latest_snapshot(); // Throws
    VersionId { version, index: index.into() }
}

/// `DB::version_type DB::get_version_of_latest_snapshot()`
#[export_name = "_ZN5realm2DB30get_version_of_latest_snapshotEv"]
pub extern "C-unwind" fn db_get_version_of_latest_snapshot(this: &Db) -> u64 {
    db_get_version_id_of_latest_snapshot(this).version // Throws
}

/// `bool DB::has_changed(TransactionRef& tr)`
///
/// # Safety
/// `tr` must have a `Transaction`.
#[export_name = "_ZN5realm2DB11has_changedERSt10shared_ptrINS_11TransactionEE"]
pub unsafe extern "C-unwind" fn db_has_changed(this: &Db, tr: &SharedPtr) -> bool {
    // SAFETY: same contract.
    this.fake_read_lock().is_none() && unsafe { Transaction::from_ptr(tr.get()) }.version() != db_get_version_of_latest_snapshot(this)
    // Throws
}

/// `bool DB::wait_for_change(TransactionRef& tr)`
///
/// # Safety
/// `tr` must have a `Transaction` of this database.
#[export_name = "_ZN5realm2DB15wait_for_changeERSt10shared_ptrINS_11TransactionEE"]
pub unsafe extern "C-unwind" fn db_wait_for_change(this: &Db, tr: &SharedPtr) -> bool {
    let lock = this.controlmutex.lock(); // Throws
    // SAFETY: same contract.
    let version = unsafe { Transaction::from_ptr(tr.get()) }.version();
    let latest_version = &this.info().latest_version_number;
    while version == latest_version.get() && this.wait_for_change_enabled.get() {
        this.new_commit_available.wait(&lock, None); // Throws
    }
    version != latest_version.get()
}

/// `void DB::wait_for_change_release()`
#[export_name = "_ZN5realm2DB23wait_for_change_releaseEv"]
pub extern "C-unwind" fn db_wait_for_change_release(this: &Db) {
    if this.fake_read_lock().is_some() {
        return;
    }
    let _lock = this.controlmutex.lock(); // Throws
    this.wait_for_change_enabled.set(false);
    this.new_commit_available.notify_all();
}

/// `void DB::enable_wait_for_change()`
#[export_name = "_ZN5realm2DB22enable_wait_for_changeEv"]
pub extern "C-unwind" fn db_enable_wait_for_change(this: &Db) {
    let _lock = this.controlmutex.lock(); // Throws
    this.wait_for_change_enabled.set(true);
}

/// `bool DB::try_claim_sync_agent()`
#[export_name = "_ZN5realm2DB20try_claim_sync_agentEv"]
pub extern "C-unwind" fn db_try_claim_sync_agent(this: &Db) -> bool {
    let _lock = this.controlmutex.lock(); // Throws
    let sync_agent_present = &this.info().sync_agent_present;
    if sync_agent_present.get() != 0 {
        return false;
    }
    sync_agent_present.set(1);
    this.is_sync_agent.set(true);
    true
}

/// `void DB::claim_sync_agent()`
#[export_name = "_ZN5realm2DB16claim_sync_agentEv"]
pub extern "C-unwind" fn db_claim_sync_agent(this: &Db) {
    // Throws
    if !db_try_claim_sync_agent(this) {
        let message = b"Multiple sync agents attempted to join the same session";
        crate::throw::throw(Class::MultipleSyncAgents, code::MultipleSyncAgents, message);
    }
}

/// `void DB::release_sync_agent()`
#[export_name = "_ZN5realm2DB18release_sync_agentEv"]
pub extern "C-unwind" fn db_release_sync_agent(this: &Db) {
    let _lock = this.controlmutex.lock(); // Throws
    if this.is_sync_agent.replace(false) {
        this.info().sync_agent_present.set(0);
    }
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

/// `DBRef`: a `shared_ptr` that has a `DB`.
#[repr(transparent)]
#[derive(Clone)]
pub(crate) struct DbRef(SharedPtr);

impl core::ops::Deref for DbRef {
    type Target = Db;
    fn deref(&self) -> &Db {
        // SAFETY: the pointer has a database.
        unsafe { Db::from_ptr(self.0.get()) }
    }
}

// ---------------------------------------------------------------------------
// DisableReplication
// ---------------------------------------------------------------------------

/// `DisableReplication`: the database has no replication while this exists.
#[repr(C)]
pub struct DisableReplication {
    transaction: *const Transaction,
    owner: SharedPtr,
    replication: *const Replication,
    version: u64,
}
const _: () = {
    assert!(offset_of!(DisableReplication, owner) == 8 && offset_of!(DisableReplication, replication) == 24);
    assert!(offset_of!(DisableReplication, version) == 32 && size_of::<DisableReplication>() == 40);
};

impl DisableReplication {
    /// # Safety
    /// `transaction` must be a `Transaction` for as long as the result exists.
    unsafe fn new(transaction: &Transaction) -> Self {
        let owner = transaction.clone_db();
        let replication = transaction.db().replication.replace(core::ptr::null());
        transaction.forget_history();
        DisableReplication { transaction, owner, replication, version: transaction.version() }
    }
}

/// `~DisableReplication()`
impl Drop for DisableReplication {
    fn drop(&mut self) {
        // SAFETY: the contract of `new`, and this owns the database.
        let (db, transaction) = unsafe { (Db::from_ptr(self.owner.get()), &*self.transaction) };
        db.replication.set(self.replication);
        if self.version != transaction.version() {
            initialize_replication(transaction); // Throws
        }
    }
}

/// `DisableReplication(Transaction& t)`
///
/// # Safety
/// `this` must be writable. The rest is as for `DisableReplication::new`.
#[export_name = "_ZN5realm18DisableReplicationC1ERNS_11TransactionE"]
pub unsafe extern "C" fn disable_replication_c1(this: *mut DisableReplication, t: &Transaction) {
    // SAFETY: same contract.
    unsafe { this.write(DisableReplication::new(t)) }
}

/// # Safety
/// As for [`disable_replication_c1`].
#[export_name = "_ZN5realm18DisableReplicationC2ERNS_11TransactionE"]
pub unsafe extern "C" fn disable_replication_c2(this: *mut DisableReplication, t: &Transaction) {
    // SAFETY: same contract.
    unsafe { this.write(DisableReplication::new(t)) }
}

/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm18DisableReplicationD1Ev"]
pub unsafe extern "C-unwind" fn disable_replication_d1(this: *mut DisableReplication) {
    // SAFETY: same contract.
    noexcept(|| unsafe { this.drop_in_place() })
}

/// # Safety
/// As for [`disable_replication_d1`].
#[export_name = "_ZN5realm18DisableReplicationD2Ev"]
pub unsafe extern "C-unwind" fn disable_replication_d2(this: *mut DisableReplication) {
    // SAFETY: same contract.
    noexcept(|| unsafe { this.drop_in_place() })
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

/// `std::string DB::get_core_file(const std::string& base_path, CoreFileType)`
///
/// # Safety
/// `ret` must be writable. The string must stay in place.
#[export_name = "_ZN5realm2DB13get_core_fileERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEENS0_12CoreFileTypeE"]
pub unsafe extern "C-unwind" fn db_get_core_file(ret: *mut StdString, base_path: &StdString, ty: u32) -> *mut StdString {
    let file = match ty as u8 {
        0 => CoreFile::Lock,
        1 => CoreFile::Storage,
        2 => CoreFile::Management,
        3 => CoreFile::Note,
        4 => CoreFile::Log,
        _ => db_terminate(c"Unreachable code", 2661),
    };
    // SAFETY: same contract.
    unsafe { file.construct_path(ret, base_path) }; // Throws
    ret
}

/// `get_core_file(path, Note)`: the path for the named pipe of the database.
pub(crate) fn note_file_path(path: &[u8]) -> Vec<u8> {
    [path, CoreFile::Note.suffix()].concat()
}

/// `void DB::delete_files(const std::string& base_path, bool* did_delete, bool delete_lockfile)`
#[export_name = "_ZN5realm2DB12delete_filesERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEPbb"]
pub extern "C-unwind" fn db_delete_files(base_path: &StdString, did_delete: Option<&mut bool>, delete_lockfile: u32) {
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
#[export_name = "_ZN5realm2DB14call_with_lockERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEONS_4util11FunctionRefIFvS8_EEE"]
pub unsafe extern "C-unwind" fn db_call_with_lock(realm_path: &StdString, callback: &CallbackWithLock) -> bool {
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

// ---------------------------------------------------------------------------
// Static initialization: `DBOptions::sys_tmp_dir`
// ---------------------------------------------------------------------------

/// A `std::string` that `init_statics` constructs.
#[repr(transparent)]
pub struct StaticString(UnsafeCell<MaybeUninit<StdString>>);
// SAFETY: `init_statics` runs before there is another thread. After that, the string is only read,
// until the process exits.
unsafe impl Sync for StaticString {}

impl StaticString {
    pub(crate) fn get(&'static self) -> &'static StdString {
        // SAFETY: the static initializer runs before the code that uses the string.
        unsafe { &*self.0.get().cast() }
    }
}

/// `std::string DBOptions::sys_tmp_dir`
#[export_name = "_ZN5realm9DBOptions11sys_tmp_dirB5cxx11E"]
pub static DBOPTIONS_SYS_TMP_DIR: StaticString = StaticString(UnsafeCell::new(MaybeUninit::zeroed()));

/// `_GLOBAL__sub_I_db.cpp`: `sys_tmp_dir = getenv("TMPDIR") ? getenv("TMPDIR") : ""`
/// and the destructor's `atexit` registration. Run from group.rs's
/// init-order hook, at the oracle's position.
///
/// # Safety
/// This must run once, before there is another thread.
pub(crate) unsafe fn init_statics() {
    extern "C" {
        fn getenv(name: *const c_char) -> *const c_char;
        fn __cxa_atexit(f: unsafe extern "C" fn(*mut u8), arg: *mut u8, dso: *mut u8) -> i32;
        static __dso_handle: u8;
    }
    /// # Safety
    /// `string` must be constructed, and is not used again.
    unsafe extern "C" fn destroy(string: *mut u8) {
        // SAFETY: same contract.
        unsafe { StdString::destroy(string.cast()) }
    }
    let string = DBOPTIONS_SYS_TMP_DIR.0.get().cast::<StdString>();
    // SAFETY: same contract. The string stays in place, and nothing changes the environment.
    unsafe {
        let value = getenv(c"TMPDIR".as_ptr());
        let value = if value.is_null() { b"" } else { CStr::from_ptr(value).to_bytes() };
        StdString::construct_from(string, value); // Throws
        __cxa_atexit(destroy, string.cast(), (&raw const __dso_handle).cast_mut());
    }
}
