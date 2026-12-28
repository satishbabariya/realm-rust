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

#![allow(clippy::missing_safety_doc)]

use crate::file::File;
use crate::mutex::{InterprocessLocked, InterprocessMutex};
pub(crate) use shared::{LockType, ReadLockInfo};
use crate::abi::layout as L;
use crate::libstdcxx::{CxxBox, VecCell};
use crate::cxx::{operator_new, PendingException, StdStringObj};
use crate::serializer::{s_append, s_bytes, s_copy_assign, s_init_empty, s_len, string_reserve};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicI32, Ordering};

pub(crate) mod async_helper;
pub(crate) mod open;
pub(crate) use open::LocalOptions;
mod shared;
pub(crate) mod txn;

use shared::*;
use crate::alloc_slab::{
    align_filesize_for_mmap as slab_align_filesize_for_mmap, attach_buffer as slab_attach_buffer,
    attach_file as slab_attach_file,
    convert_from_streaming_form as slab_convert_from_streaming_form,
    get_allocated_size as slab_get_allocated_size,
    get_committed_file_format_version as slab_get_committed_file_format_version,
    get_file as slab_get_file, init_in_memory_buffer as slab_init_in_memory_buffer,
    init_mapping_management as slab_init_mapping_management,
    purge_old_mappings_export as slab_purge_old_mappings,
    reset_free_space_tracking as slab_reset_free_space_tracking, slab_alloc_c1 as slab_c1,
    slab_alloc_d1 as slab_d1,
};
use crate::backup_restore::{
    backup_realm_if_needed, cleanup_backups as backup_cleanup_backups, ctor_c1 as backup_handler_c1,
    is_accepted_file_format as backup_is_accepted_file_format,
    must_restore_from_backup as backup_must_restore_from_backup,
    restore_from_backup as backup_restore_from_backup,
};
use crate::disable_sync_to_disk::get_disable_sync_to_disk;
use crate::file::{
    file_c1, file_close_export as file_close, file_d1, file_move, file_remove, file_sync,
    file_try_remove, get_size as file_get_size_raw,
    mapbase_c2, mapbase_d2, mapbase_map, mapbase_unmap_export as mapbase_unmap,
    open_internal as file_open_internal, prealloc as file_prealloc_raw, resize as file_resize,
    rw_unlock as file_rw_unlock, try_make_dir, try_remove_dir_recursive,
};
use crate::history::handle::HistoryRef;
use crate::group::{
    clear_history as group_clear_history, do_get_table as group_do_get_table,
    get_free_space_size as group_get_free_space_size,
    get_history_schema_version as group_get_history_schema_version,
    get_history_size as group_get_history_size,
    get_target_file_format_version_for_session as group_get_target_file_format_version_for_session,
    get_version_and_history_info as group_get_version_and_history_info, group_key2ndx_checked,
    set_file_format_version as group_set_file_format_version, write_file as group_write_to_file,
};
use crate::group_writer::{
    group_committer_c1, group_committer_commit, group_committer_d1, group_writer_c1,
    group_writer_d1, group_writer_prepare_evacuation, group_writer_sync_according_to_durability,
    group_writer_write_group,
};
use crate::replication::{
    history_type_name as replication_history_type_name,
    prepare_commit as replication_prepare_commit,
};
use crate::table::objects::clear as table_clear;
use crate::transaction::{
    close as transaction_close, close_read_with_lock as transaction_close_read_with_lock,
    commit as transaction_commit, cow_outliers as transaction_cow_outliers,
    get_history as transaction_get_history,
    initialize_replication as transaction_initialize_replication, transaction_c1,
    upgrade_file_format as transaction_upgrade_file_format,
};
use crate::transaction::replicate::replicate as transaction_replicate;
use crate::utilities::millisleep;
use crate::alloc_slab::slab_alloc_detach as slab_detach;
use crate::group::{
    read_only_version_check as group_read_only_version_check,
    validate_top_array as group_validate_top_array,
};
use crate::file::rw_lock as file_rw_lock;

pub(crate) const DB_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/db.cpp\0");
const DB_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/db.hpp\0");

#[inline(always)]
unsafe fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.add(off).cast_mut().cast()
}

/// The function in the vtable of `obj` at byte offset `off` from the address
/// point.
#[inline(always)]
unsafe fn vfn(obj: *const u8, off: usize) -> *const u8 {
    let vptr = *(obj as *const *const u8);
    *(vptr.add(off) as *const *const u8)
}

mod libc {
    extern "C" {
        pub fn pthread_mutex_lock(m: *mut u8) -> i32;
        pub fn pthread_mutex_unlock(m: *mut u8) -> i32;
        pub fn pthread_self() -> u64;
        pub fn getpid() -> i32;
        pub fn gettimeofday(tv: *mut [i64; 2], tz: *mut u8) -> i32;
        pub fn getenv(name: *const u8) -> *const u8;
        pub fn strlen(s: *const u8) -> usize;
    }
}

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "__libc_single_threaded"]
    static LIBC_SINGLE_THREADED: u8;
    #[link_name = "_ZN5realm4util11LogCategory11transactionE"]
    static LOG_CATEGORY_TRANSACTION: [u8; 0];
    #[link_name = "_ZN5realm4util11LogCategory7storageE"]
    static LOG_CATEGORY_STORAGE: [u8; 0];
    #[link_name = "_ZNSt6chrono3_V212steady_clock3nowEv"]
    fn steady_clock_now() -> i64;
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(msg: *const u8) -> !;
    #[link_name = "_ZSt20__throw_system_errori"]
    fn throw_system_error(e: i32) -> !;
}

// ---------------------------------------------------------------------------
// Small C++ library pieces, mirrored
// ---------------------------------------------------------------------------

/// `std::mutex::lock()`
#[inline]
unsafe fn std_mutex_lock(m: *mut u8) {
    let r = libc::pthread_mutex_lock(m);
    if r != 0 {
        throw_system_error(r);
    }
}
#[inline]
unsafe fn std_mutex_unlock(m: *mut u8) {
    libc::pthread_mutex_unlock(m);
}

/// `std::lock_guard<std::mutex>` / `CheckedLockGuard`.
pub(crate) struct StdLock(*mut u8);
impl StdLock {
    #[inline]
    pub(crate) unsafe fn new(m: *mut u8) -> Self {
        std_mutex_lock(m);
        StdLock(m)
    }
}
impl Drop for StdLock {
    #[inline]
    fn drop(&mut self) {
        unsafe { std_mutex_unlock(self.0) }
    }
}

/// `std::lock_guard<InterprocessMutex>`
pub(crate) unsafe fn ipc_lock_guard<'a>(m: *mut u8) -> InterprocessLocked<'a> {
    InterprocessMutex::from_ptr(m).lock()
}

// ---------------------------------------------------------------------------
// Logging (`m_logger->log(...)`)
// ---------------------------------------------------------------------------

pub(crate) use crate::types::Printable;
const _: () = {
    assert!(core::mem::size_of::<Printable>() == L::Printable_SIZE);
    assert!(L::Printable_m_uint == 8 && L::Printable_m_string_len == 8 && L::StringView_len_then_ptr);
    assert!(L::Printable_m_callback_data == 8 && L::Printable_m_callback_fn == 16);
    assert!(L::Printable_Type_Int == Printable::INT && L::Printable_Type_Uint == Printable::UINT);
    assert!(L::Printable_Type_Double == Printable::DOUBLE && L::Printable_Type_String == Printable::STRING);
    assert!(L::Printable_Type_Callback == Printable::CALLBACK);
};

pub(crate) fn p_uint(v: u64) -> Printable {
    Printable::uint(v)
}
pub(crate) fn p_int(v: i64) -> Printable {
    Printable::int(v)
}
/// `Printable` of kind `Callback`: `f(os, data)` prints the value.
pub(crate) fn p_callback(data: *const u8, f: unsafe extern "C-unwind" fn(*mut u8, *const u8)) -> Printable {
    Printable::callback(data, f)
}
pub(crate) fn p_bytes(s: &[u8]) -> Printable {
    Printable::str(s.as_ptr(), s.len())
}
pub(crate) unsafe fn p_string(s: *const u8) -> Printable {
    p_bytes(s_bytes(s))
}

/// `util::format(fmt, {values...})` into the uninitialized string `ret`.
pub(crate) unsafe fn format_into(ret: *mut u8, fmt: &core::ffi::CStr, values: &[Printable]) {
    crate::to_string::format(ret, fmt.as_ptr().cast(), values.as_ptr().cast(), values.len());
}

/// `logger.would_log(cat, level)`
pub(crate) unsafe fn would_log(logger: *const u8, cat: *const u8, level: i32) -> bool {
    let index = *fld::<usize>(cat, L::LogCategory_m_index);
    let levels = *fld::<*const AtomicI32>(logger, L::Logger_m_level_thresholds);
    level >= (*levels.add(index)).load(Ordering::Relaxed)
}
/// `logger.m_category`
#[inline]
pub(crate) unsafe fn logger_category(logger: *const u8) -> *const u8 {
    *fld::<*const u8>(logger, L::Logger_m_category)
}

/// The virtual `Logger::do_log(category, level, message)`.
pub(crate) unsafe fn logger_do_log_virtual(logger: *mut u8, cat: *const u8, level: i32, msg: *const u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i32, *const u8) =
        core::mem::transmute(vfn(logger, L::Logger_do_log_VSLOT));
    f(logger, cat, level, msg)
}

/// `Logger::do_log(cat, level, fmt, params...)` (the template): format, then
/// the virtual `do_log`.
pub(crate) unsafe fn logger_do_log(logger: *mut u8, cat: *const u8, level: i32, fmt: &core::ffi::CStr, values: &[Printable]) {
    let mut msg = StdStringObj::new();
    format_into(msg.ptr(), fmt, values);
    msg.constructed(std_string_dispose);
    logger_do_log_virtual(logger, cat, level, msg.ptr());
    msg.destroy();
}

/// `logger->log(cat, level, fmt, params...)`
pub(crate) unsafe fn logger_log_cat(logger: *mut u8, cat: *const u8, level: i32, fmt: &core::ffi::CStr, values: &[Printable]) {
    if would_log(logger, cat, level) {
        logger_do_log(logger, cat, level, fmt, values);
    }
}
/// `logger->log(level, fmt, params...)` (the logger's own category)
pub(crate) unsafe fn logger_log(logger: *mut u8, level: i32, fmt: &core::ffi::CStr, values: &[Printable]) {
    logger_log_cat(logger, logger_category(logger), level, fmt, values)
}

#[inline]
pub(crate) unsafe fn db_logger(db: *const u8) -> *mut u8 {
    *fld::<*mut u8>(db, L::DB_m_logger)
}
#[inline]
pub(crate) fn cat_transaction() -> *const u8 {
    (&raw const LOG_CATEGORY_TRANSACTION).cast()
}
#[inline]
pub(crate) fn cat_storage() -> *const u8 {
    (&raw const LOG_CATEGORY_STORAGE).cast()
}

pub(crate) const LEVEL_TRACE: i32 = 1;
pub(crate) const LEVEL_DEBUG: i32 = 2;
pub(crate) const LEVEL_DETAIL: i32 = 3;
pub(crate) const LEVEL_INFO: i32 = 4;

// ---------------------------------------------------------------------------
// std::string helpers
// ---------------------------------------------------------------------------

/// `lhs + rhs` (GCC 13 `__str_concat`: reserve the sum, append both) into the
/// uninitialized `ret`.
pub(crate) unsafe fn s_concat(ret: *mut u8, lhs: &[u8], rhs: &[u8]) {
    s_init_empty(ret);
    string_reserve(ret, lhs.len() + rhs.len());
    s_append(ret, lhs);
    s_append(ret, rhs);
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
    unsafe fn build(f: impl FnOnce(*mut u8)) -> Self {
        let mut s = LocalString { buf: [0; L::StdString_SIZE / 8], addr: 0, live: false };
        let p: *mut u8 = s.buf.as_mut_ptr().cast();
        f(p);
        s.addr = p as usize;
        s.live = true;
        s
    }
    /// `std::string(bytes)`
    pub(crate) unsafe fn from_bytes(bytes: &[u8]) -> Self {
        Self::build(|p| std_string_from_bytes(p, bytes))
    }
    /// `lhs + rhs`
    pub(crate) unsafe fn concat(lhs: &[u8], rhs: &[u8]) -> Self {
        Self::build(|p| s_concat(p, lhs, rhs))
    }
    /// `util::format(fmt, values...)`
    pub(crate) unsafe fn format(fmt: &core::ffi::CStr, values: &[Printable]) -> Self {
        Self::build(|p| format_into(p, fmt, values))
    }
    /// A string built by `f` into uninitialized storage.
    pub(crate) unsafe fn with(f: impl FnOnce(*mut u8)) -> Self {
        Self::build(f)
    }
    #[inline]
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        let p: *mut u8 = self.buf.as_mut_ptr().cast();
        if self.addr != p as usize {
            let data = p as *mut usize;
            unsafe {
                if *data == self.addr + 16 {
                    *data = p as usize + 16;
                }
            }
            self.addr = p as usize;
        }
        p
    }
    pub(crate) fn string(&mut self) -> &mut crate::libstdcxx::StdString {
        assert!(self.live);
        // SAFETY: the string is constructed, and `ptr` repairs it after a move.
        unsafe { &mut *self.ptr().cast() }
    }
    #[inline]
    pub(crate) unsafe fn bytes(&mut self) -> &[u8] {
        s_bytes(self.ptr())
    }
    /// Destroy now (in place).
    pub(crate) fn destroy(&mut self) {
        if self.live {
            self.live = false;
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

/// `throw T(msg)` for a `LogicError` subclass whose ctor is
/// `LogicError(code, msg)` plus the vtable.
unsafe fn throw_logic_error_as(code: i32, msg: &[u8], vtable: *const u8, ti: *const u8, d1: unsafe extern "C" fn(*mut u8)) -> ! {
    let pe = PendingException::new(L::Exception_SIZE);
    let e = pe.ptr();
    crate::exceptions::logic_error_c1(e, code, msg.len(), msg.as_ptr());
    *(e as *mut *const u8) = vtable.wrapping_add(16);
    pe.throw(ti, d1)
}

/// `throw StaleAccessor(msg)`
pub(crate) unsafe fn throw_stale_accessor(msg: &[u8]) -> ! {
    use crate::exceptions::StaleAccessor as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    throw_logic_error_as(crate::error_codes::code::StaleAccessor, msg, T::VTABLE.as_ptr().cast(), T::TI.as_ptr().cast(), d1)
}
/// `throw WrongTransactionState(msg)`
pub(crate) unsafe fn throw_wrong_transaction_state(msg: &[u8]) -> ! {
    use crate::exceptions::WrongTransactionState as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    throw_logic_error_as(crate::error_codes::code::WrongTransactionState, msg, T::VTABLE.as_ptr().cast(), T::TI.as_ptr().cast(), d1)
}
/// `throw RuntimeError(code, msg)`
pub(crate) unsafe fn throw_runtime_error(code: i32, msg: &[u8]) -> ! {
    use crate::exceptions::RuntimeError as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let pe = PendingException::new(L::Exception_SIZE);
    crate::exceptions::runtime_error_c1(pe.ptr(), code, msg.len(), msg.as_ptr());
    pe.throw(T::TI.as_ptr().cast(), d1)
}
/// `throw Exception(code, msg)`
pub(crate) unsafe fn throw_exception(code: i32, msg: &[u8]) -> ! {
    use crate::exceptions::Exception as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let pe = PendingException::new(L::Exception_SIZE);
    crate::exceptions::exception_c1(pe.ptr(), code, msg.len(), msg.as_ptr());
    pe.throw(T::TI.as_ptr().cast(), d1)
}

// ---------------------------------------------------------------------------
// Assertions
// ---------------------------------------------------------------------------

/// `REALM_ASSERT_RELEASE(c)` / `REALM_UNREACHABLE()` failure in db.cpp.
#[cold]
pub(crate) unsafe fn db_terminate(msg: &[u8], line: i64) -> ! {
    let mut empty = [0usize; 2];
    crate::terminate::terminate(msg.as_ptr(), DB_CPP.as_ptr(), line, &mut empty)
}

/// `ReadLockInfo::check()`: `REALM_ASSERT_RELEASE_EX((m_top_ref & 7) == 0 &&
/// m_top_ref < m_file_size, m_version, m_reader_idx, m_top_ref, m_file_size)`.
pub(crate) fn read_lock_check(lock: &ReadLockInfo) {
    if lock.top_ref & 7 == 0 && lock.top_ref < lock.file_size {
        return;
    }
    let values = [lock.version, lock.reader_idx, lock.top_ref, lock.file_size].map(p_uint);
    let mut list = [values.as_ptr() as usize, values.len()];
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
// DB member access
// ---------------------------------------------------------------------------

#[inline]
pub(crate) unsafe fn db_mutex(db: *mut u8) -> *mut u8 {
    db.add(L::DB_m_mutex)
}
#[inline]
pub(crate) unsafe fn db_alloc(db: *mut u8) -> *mut u8 {
    db.add(L::DB_m_alloc)
}
/// `*m_info`
#[inline]
unsafe fn db_info<'a>(db: *const u8) -> &'a SharedInfo {
    &**fld::<*const SharedInfo>(db, L::DB_m_info)
}
/// `m_in_memory_info`
#[inline]
unsafe fn db_in_memory_info(db: *mut u8) -> *mut Option<CxxBox<SharedInfo>> {
    fld(db, L::DB_m_in_memory_info)
}
/// `m_version_manager`
#[inline]
unsafe fn db_version_manager(db: *const u8) -> *mut Option<VersionManagerBox> {
    fld(db, L::DB_m_version_manager)
}
/// `*m_version_manager`
#[inline]
unsafe fn db_vm<'a>(db: *const u8) -> &'a VersionManagerBox {
    (*db_version_manager(db)).as_ref().expect("the database is open")
}
/// `m_marker_observer`
#[inline]
unsafe fn db_marker_observer(db: *mut u8) -> *mut Option<CxxBox<EncryptionMarkerObserver>> {
    fld(db, L::DB_m_marker_observer)
}
/// `m_commit_listeners`. The caller must have `m_commit_listener_mutex`.
#[inline]
unsafe fn db_commit_listeners<'a>(db: *mut u8) -> &'a VecCell<*mut u8> {
    &*fld(db, L::DB_m_commit_listeners)
}
/// `m_versionlist_mutex`
#[inline]
unsafe fn db_versionlist_mutex<'a>(db: *mut u8) -> &'a InterprocessMutex {
    InterprocessMutex::from_ptr(db.add(L::DB_m_versionlist_mutex))
}
#[inline]
pub(crate) unsafe fn db_fake_read_lock(db: *const u8) -> *mut ReadLockInfo {
    *fld::<*mut ReadLockInfo>(db, L::DB_m_fake_read_lock_if_immutable)
}
#[inline]
pub(crate) unsafe fn db_replication(db: *const u8) -> *mut u8 {
    *fld::<*mut u8>(db, L::DB_m_replication)
}
#[inline]
pub(crate) unsafe fn db_writemutex(db: *mut u8) -> *mut u8 {
    db.add(L::DB_m_writemutex)
}
#[inline]
pub(crate) unsafe fn db_controlmutex(db: *mut u8) -> *mut u8 {
    db.add(L::DB_m_controlmutex)
}
/// `DB::is_attached()`
#[inline]
pub(crate) unsafe fn db_is_attached(db: *const u8) -> bool {
    !db_fake_read_lock(db).is_null() || !(*fld::<*const SharedInfo>(db, L::DB_m_info)).is_null()
}
#[inline]
pub(crate) unsafe fn db_commit_helper(db: *const u8) -> *mut u8 {
    *fld::<*mut u8>(db, L::DB_m_commit_helper)
}

/// `Allocator::set_read_only(ro)`
#[inline]
pub(crate) unsafe fn alloc_set_read_only(alloc: *mut u8, ro: bool) {
    *fld::<bool>(alloc, L::Allocator_m_is_read_only) = ro;
}
/// `SlabAlloc::is_attached()`
#[inline]
pub(crate) unsafe fn slab_is_attached(alloc: *const u8) -> bool {
    *fld::<i32>(alloc, L::SlabAlloc_m_attach_mode) != L::SlabAlloc_attach_None
}
/// `SlabAlloc::get_baseline()`
#[inline]
pub(crate) unsafe fn slab_get_baseline(alloc: *const u8) -> usize {
    (*fld::<core::sync::atomic::AtomicUsize>(alloc, L::Allocator_m_baseline)).load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// Virtual calls on Replication / History
// ---------------------------------------------------------------------------

const REPL_INITIALIZE: usize = 0xe8;
const REPL_GET_HISTORY_TYPE: usize = 0xf0;
const REPL_GET_HISTORY_SCHEMA_VERSION: usize = 0xf8;
const REPL_IS_UPGRADABLE_HISTORY_SCHEMA: usize = 0x100;
const REPL_UPGRADE_HISTORY_SCHEMA: usize = 0x108;
const REPL_GET_HISTORY_WRITE: usize = 0x110;
const REPL_DO_INITIATE_TRANSACT: usize = 0x120;
const REPL_FINALIZE_CHANGESET: usize = 0x130;
const _: () = assert!(L::Replication_get_history_type_VSLOT == REPL_GET_HISTORY_TYPE);

pub(crate) unsafe fn repl_initialize(repl: *mut u8, db: *mut u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8) = core::mem::transmute(vfn(repl, REPL_INITIALIZE));
    f(repl, db)
}
pub(crate) unsafe fn repl_get_history_type(repl: *mut u8) -> i32 {
    let f: unsafe extern "C-unwind" fn(*mut u8) -> i32 = core::mem::transmute(vfn(repl, REPL_GET_HISTORY_TYPE));
    f(repl)
}
pub(crate) unsafe fn repl_get_history_schema_version(repl: *mut u8) -> i32 {
    let f: unsafe extern "C-unwind" fn(*mut u8) -> i32 =
        core::mem::transmute(vfn(repl, REPL_GET_HISTORY_SCHEMA_VERSION));
    f(repl)
}
pub(crate) unsafe fn repl_is_upgradable_history_schema(repl: *mut u8, v: i32) -> bool {
    let f: unsafe extern "C-unwind" fn(*mut u8, i32) -> bool =
        core::mem::transmute(vfn(repl, REPL_IS_UPGRADABLE_HISTORY_SCHEMA));
    f(repl, v)
}
pub(crate) unsafe fn repl_upgrade_history_schema(repl: *mut u8, v: i32) {
    let f: unsafe extern "C-unwind" fn(*mut u8, i32) = core::mem::transmute(vfn(repl, REPL_UPGRADE_HISTORY_SCHEMA));
    f(repl, v)
}
/// `Replication::set_logger(logger)`
#[inline]
pub(crate) unsafe fn repl_set_logger(repl: *mut u8, logger: *mut u8) {
    *fld::<*mut u8>(repl, L::Replication_m_logger) = logger;
}
/// `Replication::initiate_transact(group, version, history_updated)` (inline).
pub(crate) unsafe fn repl_initiate_transact(repl: *mut u8, group: *mut u8, version: u64, history_updated: bool) {
    let f: unsafe extern "C-unwind" fn(*mut u8) -> *mut u8 = core::mem::transmute(vfn(repl, REPL_GET_HISTORY_WRITE));
    if let Some(history) = HistoryRef::from_ptr(f(repl)) {
        history.set_group(group, history_updated);
    }
    let d: unsafe extern "C-unwind" fn(*mut u8, *mut u8, u64, bool) =
        core::mem::transmute(vfn(repl, REPL_DO_INITIATE_TRANSACT));
    d(repl, group, version, history_updated);
    crate::replication::unselect_all(repl);
}
/// `Replication::finalize_commit()` (inline): the virtual `finalize_changeset()`.
pub(crate) unsafe fn repl_finalize_commit(repl: *mut u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(repl, REPL_FINALIZE_CHANGESET));
    f(repl)
}

// ---------------------------------------------------------------------------
// shared_ptr plumbing
// ---------------------------------------------------------------------------

/// `_Sp_counted_base`: vptr, use_count, weak_count.
pub(crate) const SP_USE: usize = 8;
const SP_WEAK: usize = 12;

#[inline]
pub(crate) unsafe fn sp_counts(cb: *mut u8, off: usize) -> &'static AtomicI32 {
    &*(cb.add(off) as *const AtomicI32)
}

/// `_Sp_counted_base::_M_add_ref_copy()`
pub(crate) unsafe fn sp_add_ref(cb: *mut u8) {
    if LIBC_SINGLE_THREADED != 0 {
        *fld::<i32>(cb, SP_USE) += 1;
    } else {
        sp_counts(cb, SP_USE).fetch_add(1, Ordering::AcqRel);
    }
}
/// `_Sp_counted_base::_M_add_ref_lock()` (`weak_ptr::lock` / `shared_ptr(weak)`):
/// false if expired.
pub(crate) unsafe fn sp_add_ref_lock(cb: *mut u8) -> bool {
    let a = sp_counts(cb, SP_USE);
    let mut cur = a.load(Ordering::Relaxed);
    loop {
        if cur == 0 {
            return false;
        }
        match a.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(c) => cur = c,
        }
    }
}
/// `_Sp_counted_base::_M_release()`
pub(crate) unsafe fn sp_release(cb: *mut u8) {
    sp_release_raw(cb)
}
/// `_Sp_counted_base::_M_weak_add_ref()`
pub(crate) unsafe fn sp_weak_add_ref(cb: *mut u8) {
    if LIBC_SINGLE_THREADED != 0 {
        *fld::<i32>(cb, SP_WEAK) += 1;
    } else {
        sp_counts(cb, SP_WEAK).fetch_add(1, Ordering::AcqRel);
    }
}
/// `_Sp_counted_base::_M_weak_release()`
pub(crate) unsafe fn sp_weak_release(cb: *mut u8) {
    let last = if LIBC_SINGLE_THREADED != 0 {
        let w = fld::<i32>(cb, SP_WEAK);
        *w -= 1;
        *w == 0
    } else {
        sp_counts(cb, SP_WEAK).fetch_sub(1, Ordering::AcqRel) == 1
    };
    if last {
        // _M_destroy (vtable slot 3)
        let f: unsafe extern "C" fn(*mut u8) = core::mem::transmute(vfn(cb, 0x18));
        f(cb);
    }
}

pub(crate) use crate::shared_ptr::SharedPtr;

/// `shared_from_this()`: a new owner of the DB (`enable_shared_from_this`'s
/// weak_ptr at DB+0); throws `bad_weak_ptr` if it has expired.
pub(crate) unsafe fn db_shared_from_this(db: *mut u8) -> SharedPtr {
    let cb = *fld::<*mut u8>(db, 8);
    if cb.is_null() || !sp_add_ref_lock(cb) {
        throw_bad_weak_ptr();
    }
    SharedPtr::from_raw([*fld::<*mut u8>(db, 0), cb])
}

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZTISt12bad_weak_ptr"]
    static BAD_WEAK_PTR_TI: [u8; 0];
    #[link_name = "_ZTVSt12bad_weak_ptr"]
    static BAD_WEAK_PTR_VTABLE: [*const u8; 0];
    #[link_name = "_ZNSt12bad_weak_ptrD1Ev"]
    fn bad_weak_ptr_d1(p: *mut u8);
}
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE10_M_releaseEv"]
    fn sp_release_raw(ctrl: *mut u8);
}
#[cold]
unsafe fn throw_bad_weak_ptr() -> ! {
    let pe = PendingException::new(8);
    *(pe.ptr() as *mut *const u8) = (&raw const BAD_WEAK_PTR_VTABLE).cast::<u8>().add(16);
    pe.throw((&raw const BAD_WEAK_PTR_TI).cast(), bad_weak_ptr_d1)
}

// ---------------------------------------------------------------------------
// make_transaction_ref
// ---------------------------------------------------------------------------

#[repr(C)]
struct VTable5([*const u8; 7]);
unsafe impl Sync for VTable5 {}

/// `_Sp_counted_deleter<Transaction*, TransactionDeleter, allocator<void>>`
/// (a 24-byte control block local to db.cpp): offset-to-top, typeinfo, D1,
/// D0, `_M_dispose`, `_M_destroy`, `_M_get_deleter`. Nothing takes its RTTI.
static TRANSACTION_DELETER_VTABLE: VTable5 = VTable5([
    null(),
    null(),
    tr_deleter_d1 as *const u8,
    tr_deleter_d0 as *const u8,
    tr_deleter_dispose as *const u8,
    tr_deleter_destroy as *const u8,
    tr_deleter_get_deleter as *const u8,
]);
const TR_DELETER_SIZE: usize = 0x18;

unsafe extern "C" fn tr_deleter_d1(_cb: *mut u8) {}
unsafe extern "C" fn tr_deleter_d0(cb: *mut u8) {
    operator_delete(cb, TR_DELETER_SIZE)
}
/// `TransactionDeleter(t)`: `t->close(); delete t;`
unsafe extern "C-unwind" fn tr_deleter_dispose(cb: *mut u8) {
    let t = *fld::<*mut u8>(cb, 0x10);
    transaction_delete(t);
}
unsafe extern "C" fn tr_deleter_destroy(cb: *mut u8) {
    operator_delete(cb, TR_DELETER_SIZE)
}
unsafe extern "C" fn tr_deleter_get_deleter(_cb: *mut u8, _ti: *const u8) -> *mut u8 {
    null_mut()
}

/// `t->close(); delete t;` (the deleting destructor is virtual slot 1).
unsafe fn transaction_delete(t: *mut u8) {
    transaction_close(t);
    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(t, 8));
    f(t)
}

/// `make_transaction_ref(std::move(db), alloc, read_lock, stage)`:
/// `TransactionRef(new Transaction(...), TransactionDeleter)`.
/// `db` is moved from.
pub(crate) unsafe fn make_transaction_ref(db: &mut SharedPtr, alloc: *mut u8, rl: &ReadLockInfo, stage: i32) -> SharedPtr {
    let t = operator_new(L::Transaction_SIZE);
    {
        struct FreeOnThrow(*mut u8);
        impl Drop for FreeOnThrow {
            fn drop(&mut self) {
                unsafe { operator_delete(self.0, L::Transaction_SIZE) }
            }
        }
        let g = FreeOnThrow(t);
        // The `shared_ptr<DB>` parameter is a temporary moved from `db`; the
        // callee leaves it empty or not, and the caller destroys it.
        let mut arg = SharedPtr::from_raw(db.0);
        db.0 = [null_mut(); 2];
        transaction_c1(t, &mut arg.0, alloc, rl, stage);
        drop(arg);
        core::mem::forget(g);
    }
    // __shared_count(p, deleter): new control block; on bad_alloc, the
    // deleter runs on `t` and the exception propagates.
    struct DeleteOnThrow(*mut u8);
    impl Drop for DeleteOnThrow {
        fn drop(&mut self) {
            unsafe { transaction_delete(self.0) }
        }
    }
    let g = DeleteOnThrow(t);
    let cb = operator_new(TR_DELETER_SIZE);
    core::mem::forget(g);
    *(cb as *mut *const u8) = TRANSACTION_DELETER_VTABLE.0.as_ptr().add(2).cast();
    *fld::<u64>(cb, 8) = 0x1_0000_0001;
    *fld::<*mut u8>(cb, 0x10) = t;
    SharedPtr::from_raw([t, cb])
}

// ---------------------------------------------------------------------------
// Simple members
// ---------------------------------------------------------------------------

/// `size_t DB::get_allocated_size() const`
#[export_name = "_ZNK5realm2DB18get_allocated_sizeEv"]
pub unsafe extern "C" fn db_get_allocated_size(this: *const u8) -> usize {
    slab_get_allocated_size(this.add(L::DB_m_alloc))
}

/// `bool DB::other_writers_waiting_for_lock() const`
#[export_name = "_ZNK5realm2DB30other_writers_waiting_for_lockEv"]
pub unsafe extern "C" fn db_other_writers_waiting_for_lock(this: *const u8) -> bool {
    let info = db_info(this);
    let next_ticket = info.next_ticket.load(Ordering::Relaxed);
    let next_served = info.next_served.load(Ordering::Relaxed);
    next_ticket > next_served.wrapping_add(1)
}

/// `uint_fast64_t DB::get_number_of_versions()`
#[export_name = "_ZN5realm2DB22get_number_of_versionsEv"]
pub unsafe extern "C" fn db_get_number_of_versions(this: *mut u8) -> u64 {
    if !db_fake_read_lock(this).is_null() {
        return 1;
    }
    db_info(this).number_of_versions.load(Ordering::SeqCst)
}

/// `VersionID DB::get_version_id_of_latest_snapshot()`
#[export_name = "_ZN5realm2DB33get_version_id_of_latest_snapshotEv"]
pub unsafe extern "C-unwind" fn db_get_version_id_of_latest_snapshot(this: *mut u8) -> VersionId {
    let fake = db_fake_read_lock(this);
    if !fake.is_null() {
        return VersionId { version: (*fake).version, index: 0 };
    }
    let (version, index) = db_vm(this).latest_snapshot();
    VersionId { version, index: index as u64 }
}

/// `DB::version_type DB::get_version_of_latest_snapshot()`
#[export_name = "_ZN5realm2DB30get_version_of_latest_snapshotEv"]
pub unsafe extern "C-unwind" fn db_get_version_of_latest_snapshot(this: *mut u8) -> u64 {
    db_get_version_id_of_latest_snapshot(this).version
}

/// `VersionID { version_type version = max; uint_fast32_t index = 0; }` (two
/// 64-bit words), returned
/// in rax:rdx.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VersionId {
    pub version: u64,
    pub index: u64,
}

/// `bool DB::has_changed(TransactionRef& tr)`
#[export_name = "_ZN5realm2DB11has_changedERSt10shared_ptrINS_11TransactionEE"]
pub unsafe extern "C-unwind" fn db_has_changed(this: *mut u8, tr: *mut [*mut u8; 2]) -> bool {
    if !db_fake_read_lock(this).is_null() {
        return false;
    }
    let t = (*tr)[0];
    *fld::<u64>(t, L::Transaction_m_read_lock + L::RLI_m_version) != db_get_version_of_latest_snapshot(this)
}

/// `bool DB::wait_for_change(TransactionRef& tr)`
#[export_name = "_ZN5realm2DB15wait_for_changeERSt10shared_ptrINS_11TransactionEE"]
pub unsafe extern "C-unwind" fn db_wait_for_change(this: *mut u8, tr: *mut [*mut u8; 2]) -> bool {
    let cm = db_controlmutex(this);
    let _g = ipc_lock_guard(cm);
    let t = (*tr)[0];
    let rv = fld::<u64>(t, L::Transaction_m_read_lock + L::RLI_m_version);
    while *rv == db_info(this).latest_version_number.get()
        && *fld::<bool>(this, L::DB_m_wait_for_change_enabled)
    {
        crate::interprocess_condvar::interprocess_condvar_wait(this.add(L::DB_m_new_commit_available), cm, null());
    }
    *rv != db_info(this).latest_version_number.get()
}

/// `void DB::wait_for_change_release()`
#[export_name = "_ZN5realm2DB23wait_for_change_releaseEv"]
pub unsafe extern "C-unwind" fn db_wait_for_change_release(this: *mut u8) {
    if !db_fake_read_lock(this).is_null() {
        return;
    }
    let _g = ipc_lock_guard(db_controlmutex(this));
    *fld::<bool>(this, L::DB_m_wait_for_change_enabled) = false;
    crate::interprocess_condvar::interprocess_condvar_notify_all(this.add(L::DB_m_new_commit_available));
}

/// `void DB::enable_wait_for_change()`
#[export_name = "_ZN5realm2DB22enable_wait_for_changeEv"]
pub unsafe extern "C-unwind" fn db_enable_wait_for_change(this: *mut u8) {
    let _g = ipc_lock_guard(db_controlmutex(this));
    *fld::<bool>(this, L::DB_m_wait_for_change_enabled) = true;
}

/// `bool DB::try_claim_sync_agent()`
#[export_name = "_ZN5realm2DB20try_claim_sync_agentEv"]
pub unsafe extern "C-unwind" fn db_try_claim_sync_agent(this: *mut u8) -> bool {
    let _g = ipc_lock_guard(db_controlmutex(this));
    let info = db_info(this);
    if info.sync_agent_present.get() != 0 {
        return false;
    }
    info.sync_agent_present.set(1);
    *fld::<bool>(this, L::DB_m_is_sync_agent) = true;
    true
}

/// `void DB::claim_sync_agent()`
#[export_name = "_ZN5realm2DB16claim_sync_agentEv"]
pub unsafe extern "C-unwind" fn db_claim_sync_agent(this: *mut u8) {
    if !db_try_claim_sync_agent(this) {
        use crate::exceptions::MultipleSyncAgents as T;
        unsafe extern "C" fn d1(p: *mut u8) {
            T::d1(p)
        }
        let msg = b"Multiple sync agents attempted to join the same session";
        let pe = PendingException::new(L::Exception_SIZE);
        crate::exceptions::runtime_error_c1(pe.ptr(), crate::error_codes::code::MultipleSyncAgents, msg.len(), msg.as_ptr());
        *(pe.ptr() as *mut *const u8) = (T::VTABLE.as_ptr() as *const u8).wrapping_add(16);
        pe.throw(T::TI.as_ptr().cast(), d1)
    }
}

/// `void DB::release_sync_agent()`
#[export_name = "_ZN5realm2DB18release_sync_agentEv"]
pub unsafe extern "C-unwind" fn db_release_sync_agent(this: *mut u8) {
    let _g = ipc_lock_guard(db_controlmutex(this));
    if !*fld::<bool>(this, L::DB_m_is_sync_agent) {
        return;
    }
    db_info(this).sync_agent_present.set(0);
    *fld::<bool>(this, L::DB_m_is_sync_agent) = false;
}

/// `void DB::add_commit_listener(CommitListener*)`: `push_back`.
#[export_name = "_ZN5realm2DB19add_commit_listenerEPNS0_14CommitListenerE"]
pub unsafe extern "C-unwind" fn db_add_commit_listener(this: *mut u8, listener: *mut u8) {
    let _g = StdLock::new(this.add(L::DB_m_commit_listener_mutex));
    db_commit_listeners(this).push(listener);
}

/// `void DB::remove_commit_listener(CommitListener*)`: erase-remove.
#[export_name = "_ZN5realm2DB22remove_commit_listenerEPNS0_14CommitListenerE"]
pub unsafe extern "C-unwind" fn db_remove_commit_listener(this: *mut u8, listener: *mut u8) {
    let _g = StdLock::new(this.add(L::DB_m_commit_listener_mutex));
    let listeners = db_commit_listeners(this);
    let mut ndx = 0;
    while let Some(other) = listeners.get(ndx) {
        if other == listener {
            listeners.erase(ndx);
        } else {
            ndx += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// DisableReplication
// ---------------------------------------------------------------------------

// class DisableReplication { Transaction& m_tr; DBRef m_owner; Replication* m_repl; version_type m_version; }
const DR_TR: usize = 0;
const DR_OWNER: usize = 8;
const DR_REPL: usize = 24;
const DR_VERSION: usize = 32;

/// `Transaction::get_version()` (inline): `m_read_lock.m_version`.
#[inline]
unsafe fn transaction_get_version(t: *const u8) -> u64 {
    *fld::<u64>(t, L::Transaction_m_read_lock + L::RLI_m_version)
}

/// `DisableReplication(Transaction& t)`
unsafe fn disable_replication_construct(this: *mut u8, t: *mut u8) {
    *fld::<*mut u8>(this, DR_TR) = t;
    // m_owner(t.get_db()): a copy of the transaction's `db` shared_ptr.
    let db = *fld::<*mut u8>(t, L::Transaction_db);
    let cb = *fld::<*mut u8>(t, L::Transaction_db + 8);
    if !cb.is_null() {
        sp_add_ref(cb);
    }
    *fld::<*mut u8>(this, DR_OWNER) = db;
    *fld::<*mut u8>(this, DR_OWNER + 8) = cb;
    *fld::<*mut u8>(this, DR_REPL) = db_replication(db);
    *fld::<u64>(this, DR_VERSION) = transaction_get_version(t);
    *fld::<*mut u8>(db, L::DB_m_replication) = null_mut();
    *fld::<*mut u8>(t, L::Transaction_m_history) = null_mut();
}
#[export_name = "_ZN5realm18DisableReplicationC1ERNS_11TransactionE"]
pub unsafe extern "C" fn disable_replication_c1(this: *mut u8, t: *mut u8) {
    disable_replication_construct(this, t)
}
#[export_name = "_ZN5realm18DisableReplicationC2ERNS_11TransactionE"]
pub unsafe extern "C" fn disable_replication_c2(this: *mut u8, t: *mut u8) {
    disable_replication_construct(this, t)
}

/// `~DisableReplication()`
unsafe fn disable_replication_destroy(this: *mut u8) {
    struct ReleaseOwner(*mut u8);
    impl Drop for ReleaseOwner {
        fn drop(&mut self) {
            unsafe {
                let cb = *fld::<*mut u8>(self.0, DR_OWNER + 8);
                if !cb.is_null() {
                    sp_release(cb);
                }
            }
        }
    }
    let _g = ReleaseOwner(this);
    let db = *fld::<*mut u8>(this, DR_OWNER);
    *fld::<*mut u8>(db, L::DB_m_replication) = *fld::<*mut u8>(this, DR_REPL);
    let t = *fld::<*mut u8>(this, DR_TR);
    if *fld::<u64>(this, DR_VERSION) != transaction_get_version(t) {
        transaction_initialize_replication(t);
    }
}
#[export_name = "_ZN5realm18DisableReplicationD1Ev"]
pub unsafe extern "C-unwind" fn disable_replication_d1(this: *mut u8) {
    crate::cxx::noexcept(|| disable_replication_destroy(this))
}
#[export_name = "_ZN5realm18DisableReplicationD2Ev"]
pub unsafe extern "C-unwind" fn disable_replication_d2(this: *mut u8) {
    crate::cxx::noexcept(|| disable_replication_destroy(this))
}

// ---------------------------------------------------------------------------
// File helpers (static)
// ---------------------------------------------------------------------------

/// `DB::CoreFileType`
const CORE_LOCK: i32 = 0;
const CORE_STORAGE: i32 = 1;
const CORE_MANAGEMENT: i32 = 2;
const CORE_NOTE: i32 = 3;
const CORE_LOG: i32 = 4;

/// `std::string DB::get_core_file(const std::string& base_path, CoreFileType)`
#[export_name = "_ZN5realm2DB13get_core_fileERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEENS0_12CoreFileTypeE"]
pub unsafe extern "C-unwind" fn db_get_core_file(ret: *mut u8, base_path: *const u8, ty: i32) -> *mut u8 {
    let base = s_bytes(base_path);
    match ty as u8 as i32 {
        CORE_LOCK => s_concat(ret, base, b".lock"),
        CORE_STORAGE => std_string_from_bytes(ret, base),
        CORE_MANAGEMENT => s_concat(ret, base, b".management"),
        CORE_NOTE => s_concat(ret, base, b".note"),
        CORE_LOG => s_concat(ret, base, b".log"),
        _ => db_terminate(b"Unreachable code\0", 2661),
    }
    ret
}

/// `get_core_file(base, type)` as a local.
unsafe fn core_file(base: *const u8, ty: i32) -> LocalString {
    LocalString::with(|p| {
        db_get_core_file(p, base, ty);
    })
}

/// `void DB::delete_files(const std::string& base_path, bool* did_delete, bool delete_lockfile)`
#[export_name = "_ZN5realm2DB12delete_filesERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEPbb"]
pub unsafe extern "C-unwind" fn db_delete_files(base_path: *const u8, did_delete: *mut bool, delete_lockfile: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let delete_lockfile: bool = delete_lockfile as u8 != 0;
    {
        let mut s = core_file(base_path, CORE_STORAGE);
        if file_try_remove(s.string()) && !did_delete.is_null() {
            *did_delete = true;
        }
        s.destroy();
    }
    {
        let mut s = core_file(base_path, CORE_NOTE);
        file_try_remove(s.string());
        s.destroy();
    }
    {
        let mut s = core_file(base_path, CORE_LOG);
        file_try_remove(s.string());
        s.destroy();
    }
    {
        let mut s = core_file(base_path, CORE_MANAGEMENT);
        try_remove_dir_recursive(s.string());
        s.destroy();
    }
    if delete_lockfile {
        let mut s = core_file(base_path, CORE_LOCK);
        file_try_remove(s.string());
        s.destroy();
    }
}

/// `util::File` local (48 bytes), destroyed with the scope. Its path member
/// is a `std::string` (self-pointing while short), so the object is
/// constructed on first use, at its final address, and never moved after.
pub(crate) struct LocalFile([u64; L::UtilFile_SIZE / 8], bool);
impl LocalFile {
    pub(crate) fn new() -> Self {
        LocalFile([0; L::UtilFile_SIZE / 8], false)
    }
    #[inline]
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        let p: *mut u8 = self.0.as_mut_ptr().cast();
        if !self.1 {
            unsafe { file_c1(p.cast()) };
            self.1 = true;
        }
        p
    }
    /// `~File()` now, in place.
    pub(crate) fn destroy(&mut self) {
        if self.1 {
            self.1 = false;
            unsafe { file_d1(self.0.as_mut_ptr().cast()) }
        }
    }
}
impl Drop for LocalFile {
    fn drop(&mut self) {
        self.destroy()
    }
}

/// `File::open(path, access, create, flags)` (inline): `open_internal`.
pub(crate) unsafe fn file_open(file: *mut u8, path: &[u8], access: i32, create: i32, flags: i32) {
    file_open_internal(File::from_ptr(file), path.len(), path.as_ptr(), access, create, flags, null_mut());
}
/// `File::try_rw_lock_exclusive()` (inline): `rw_lock(true, true)`.
pub(crate) unsafe fn file_try_rw_lock_exclusive(file: *mut u8) -> bool {
    file_rw_lock(File::from_ptr(file), 1, 1)
}

/// `bool DB::call_with_lock(const std::string& realm_path, CallbackWithLock&& callback)`
/// `CallbackWithLock` is `util::FunctionRef<void(const std::string&)>`, passed
/// by reference: `{ void* obj; void (*cb)(void*, const std::string&) }`.
#[export_name = "_ZN5realm2DB14call_with_lockERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEONS_4util11FunctionRefIFvS8_EEE"]
pub unsafe extern "C-unwind" fn db_call_with_lock(realm_path: *const u8, callback: *mut [*mut u8; 2]) -> bool {
    let mut lockfile_path = core_file(realm_path, CORE_LOCK);
    let mut lockfile = LocalFile::new();
    file_open(lockfile.ptr(), lockfile_path.bytes(), L::File_access_ReadWrite, L::File_create_Auto, 0);
    // File::CloseGuard
    struct CloseGuard(*mut u8);
    impl Drop for CloseGuard {
        fn drop(&mut self) {
            unsafe { file_close(File::from_ptr(self.0)) }
        }
    }
    let _fcg = CloseGuard(lockfile.ptr());
    // set_fifo_path(realm_path + ".management", "lock.fifo"): a no-op on
    // Linux, but its arguments are still built and destroyed.
    {
        let mut a = LocalString::concat(s_bytes(realm_path), b".management");
        a.destroy();
    }
    let r = if file_try_rw_lock_exclusive(lockfile.ptr()) {
        let obj = (*callback)[0];
        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) = core::mem::transmute((*callback)[1]);
        f(obj, realm_path);
        true
    } else {
        false
    };
    let _ = &mut lockfile_path;
    r
}

// ---------------------------------------------------------------------------
// Static initialization: `DBOptions::sys_tmp_dir`
// ---------------------------------------------------------------------------

/// `std::string DBOptions::sys_tmp_dir`
#[export_name = "_ZN5realm9DBOptions11sys_tmp_dirB5cxx11E"]
pub static mut DBOPTIONS_SYS_TMP_DIR: [u64; 4] = [0; 4];

extern "C" {
    fn __cxa_atexit(f: unsafe extern "C" fn(*mut u8), arg: *mut u8, dso: *mut u8) -> i32;
    static __dso_handle: u8;
}

unsafe extern "C" fn sys_tmp_dir_dtor(s: *mut u8) {
    std_string_dispose(s)
}

/// `_GLOBAL__sub_I_db.cpp`: `sys_tmp_dir = getenv("TMPDIR") ? getenv("TMPDIR") : ""`
/// and the destructor's `atexit` registration. Run from group.rs's
/// init-order hook, at the oracle's position.
pub(crate) unsafe fn init_statics() {
    let s = (&raw mut DBOPTIONS_SYS_TMP_DIR).cast::<u8>();
    let t = libc::getenv(c"TMPDIR".as_ptr().cast());
    let bytes: &[u8] = if t.is_null() {
        b""
    } else {
        let t = libc::getenv(c"TMPDIR".as_ptr().cast());
        core::slice::from_raw_parts(t, libc::strlen(t))
    };
    std_string_from_bytes(s, bytes);
    __cxa_atexit(sys_tmp_dir_dtor, s, (&raw const __dso_handle).cast_mut());
}
