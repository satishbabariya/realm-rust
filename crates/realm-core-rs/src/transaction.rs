//! Port of `realm/transaction.cpp`: `Transaction` (a `Group` bound to a read
//! lock of a `DB`), its commit / rollback / end-read paths, the async-write
//! state machine (`m_async_stage` under `m_async_mutex`), `import_copy_of`
//! for every accessor kind, file-format upgrade, `copy_to` / `replicate`
//! (in `transaction/replicate.rs`), `cow_outliers` (the `NodeTree` walk) and
//! the `log_stage` map.
//!
//! Layout. `Transaction` is C++-shaped memory: member offsets come from the
//! layout probe (`Transaction_*`). transaction.o was the only definer of the
//! `Transaction` vtable, RTTI and the inline virtuals `is_frozen` / `get_repl`;
//! all are defined here.
//!
//! The C++ inlines several header constructors (`LnkLst()`, `LnkSet()`,
//! `LnkLst(const Obj&, ColKey)` through `Obj::get_linklist_ptr`, `LnkSet(...)`
//! through `Obj::get_linkset_ptr`, `CopyReplication(TransactionRef)`). They are
//! mirrored store by store from the oracle's object code (see
//! `transaction/import.rs`), since the heap layout of those objects is what the
//! rest of the C++ reads.
//!
//! Release build: `REALM_ASSERT` compiles to nothing; `REALM_UNREACHABLE`
//! calls `util::terminate`.

#![allow(clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::db::{
    cat_transaction, db_logger, logger_do_log, p_int, p_uint, repl_initiate_transact,
    throw_wrong_transaction_state, would_log, SharedPtr, LEVEL_INFO, LEVEL_TRACE,
};
use core::ptr::null_mut;

mod advance_read;
pub(crate) mod observe;
mod catch;
mod import;
pub(crate) mod replicate;
mod statics;

pub(crate) use statics::init_statics;

pub(crate) const TRANSACTION_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/transaction.cpp\0");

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

// --- layout ---------------------------------------------------------------------

const T_DB: usize = L::Transaction_db;
const T_DB_CB: usize = L::Transaction_db + 8;
const T_HIST_READ: usize = L::Transaction_m_history_read;
const T_HIST: usize = L::Transaction_m_history;
const T_RL: usize = L::Transaction_m_read_lock;
const T_OLDEST: usize = L::Transaction_m_oldest_version_not_persisted;
/// `std::optional<ReadLockInfo>::_M_engaged`
const T_OLDEST_SET: usize = T_OLDEST + L::RLI_SIZE;
const T_COMMIT_EXC: usize = L::Transaction_m_commit_exception;
const T_ASYNC_FAILED: usize = L::Transaction_m_async_commit_has_failed;
const T_MUTEX: usize = L::Transaction_m_async_mutex;
const T_CV: usize = L::Transaction_m_async_cv;
const T_ASTAGE: usize = L::Transaction_m_async_stage;
const T_REQ_TP: usize = L::Transaction_m_request_time_point;
const T_WAIT_WL: usize = L::Transaction_m_waiting_for_write_lock;
const T_WAIT_SYNC: usize = L::Transaction_m_waiting_for_sync;
const T_STAGE: usize = L::Transaction_m_transact_stage;
const T_LOG_ID: usize = L::Transaction_m_log_id;
const STD_MUTEX_SIZE: usize = 40;
/// `util::Logger::Level::error`
const LEVEL_ERROR: i32 = 6;
/// `IndexType::General`
const INDEX_TYPE_GENERAL: i32 = 1;
/// `Table::Type::TopLevelAsymmetric`
const TABLE_TYPE_ASYMMETRIC: u8 = 2;
/// `ClusterTree::m_size`
const CLUSTER_TREE_M_SIZE: usize = 0x28;
const _: () = assert!(L::Table_m_table_type == 0x578 && L::Table_m_clusters == 0x360);

const _: () = assert!(
    T_DB == 0x200 && T_HIST_READ == 0x210 && T_HIST == 0x218 && T_RL == 0x220 && T_OLDEST == 0x248 && T_OLDEST_SET == 0x270
);
const _: () = assert!(
    T_COMMIT_EXC == 0x278 && T_ASYNC_FAILED == 0x280 && T_MUTEX == 0x288 && T_CV == 0x2b0 && T_ASTAGE == 0x2e0
);
const _: () = assert!(
    T_REQ_TP == 0x2e8 && T_WAIT_WL == 0x2f0 && T_WAIT_SYNC == 0x2f1 && T_STAGE == 0x2f4 && T_LOG_ID == 0x2f8
);
const _: () = assert!(T_MUTEX + STD_MUTEX_SIZE == T_CV && L::Transaction_SIZE == 0x300 && L::Group_SIZE == T_DB);
const _: () = assert!(L::RLI_SIZE == 40 && L::RLI_m_top_ref == 16 && L::RLI_m_file_size == 24 && L::RLI_m_type == 32);

// DB::TransactStage
const STAGE_READY: i32 = 0;
const STAGE_READING: i32 = 1;
const STAGE_WRITING: i32 = 2;
const STAGE_FROZEN: i32 = 3;

// Transaction::AsyncState
const ASYNC_IDLE: i32 = 0;
const ASYNC_REQUESTING: i32 = 1;
const ASYNC_HAS_LOCK: i32 = 2;
const ASYNC_HAS_COMMITS: i32 = 3;
const ASYNC_SYNCING: i32 = 4;

/// `DB::ReadLockInfo::Type::Live`
const RLI_LIVE: u32 = 1;

/// `Replication` virtuals used here.
const REPL_GET_HISTORY_WRITE: usize = 0x110;
const REPL_CREATE_HISTORY_READ: usize = 0x118;
/// `_impl::History::set_group(Group*, bool)`
const HISTORY_SET_GROUP: usize = 0x40;
/// Deleting destructor slot of a class with a virtual destructor first.
const D0_VSLOT: usize = 8;

/// `realm::VersionID` (both members `uint_fast64_t`), returned in RAX:RDX.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VersionID {
    pub version: u64,
    pub index: u64,
}
const _: () = assert!(core::mem::size_of::<VersionID>() == 16);

/// `DB::ReadLockInfo`
#[repr(C)]
#[derive(Clone, Copy)]
struct Rli([u64; L::RLI_SIZE / 8]);
impl Rli {
    /// `ReadLockInfo()`: `m_version = max`, `m_reader_idx = 0`, refs 0, `Live`.
    fn new() -> Self {
        Rli([u64::MAX, 0, 0, 0, RLI_LIVE as u64])
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    fn version(&self) -> u64 {
        self.0[0]
    }
    fn reader_idx(&self) -> u64 {
        self.0[1]
    }
}

// --- externs --------------------------------------------------------------------

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm5GroupC2EPNS_9SlabAllocE"]
    fn group_c2(this: *mut u8, alloc: *mut u8);
    #[link_name = "_ZN5realm5GroupD2Ev"]
    fn group_d2(this: *mut u8);
    #[link_name = "_ZN5realm5Group13attach_sharedEmmbNS_9VersionIDE"]
    fn group_attach_shared(this: *mut u8, top_ref: u64, file_size: u64, writable: bool, version: u64, index: u64);
    #[link_name = "_ZN5realm5Group6detachEv"]
    fn group_detach(this: *mut u8);
    #[link_name = "_ZN5realm5Group26flush_accessors_for_commitEv"]
    fn group_flush_accessors_for_commit(this: *mut u8);
    #[link_name = "_ZN5realm5Group21remap_and_update_refsEmmb"]
    fn group_remap_and_update_refs(this: *mut u8, top_ref: u64, file_size: u64, writable: bool);
    #[link_name = "_ZNK5realm5Group23get_file_format_versionEv"]
    fn group_get_file_format_version(this: *const u8) -> i32;

    #[link_name = "_ZN5realm2DB9do_commitERNS_11TransactionEb"]
    fn db_do_commit(db: *mut u8, tr: *mut u8, commit_to_disk: bool) -> u64;
    #[link_name = "_ZN5realm2DB14grab_read_lockENS0_12ReadLockInfo4TypeENS_9VersionIDE"]
    fn db_grab_read_lock(ret: *mut u8, db: *mut u8, ty: u32, version: u64, index: u64) -> *mut u8;
    #[link_name = "_ZN5realm2DB17release_read_lockERNS0_12ReadLockInfoE"]
    fn db_release_read_lock(db: *mut u8, rl: *mut u8);
    #[link_name = "_ZN5realm2DB20do_release_read_lockERNS0_12ReadLockInfoE"]
    fn db_do_release_read_lock(db: *mut u8, rl: *mut u8);
    #[link_name = "_ZN5realm2DB14leak_read_lockERNS0_12ReadLockInfoE"]
    fn db_leak_read_lock(db: *mut u8, rl: *mut u8);
    #[link_name = "_ZN5realm2DB27end_write_on_correct_threadEv"]
    fn db_end_write_on_correct_thread(db: *mut u8);
    #[link_name = "_ZN5realm2DB29do_begin_possibly_async_writeEv"]
    fn db_do_begin_possibly_async_write(db: *mut u8);
    #[link_name = "_ZN5realm2DB15async_end_writeEv"]
    fn db_async_end_write(db: *mut u8);
    #[link_name = "_ZN5realm2DB18async_sync_to_diskENS_4util14UniqueFunctionIFvvEEE"]
    fn db_async_sync_to_disk(db: *mut u8, f: *mut *mut u8);
    #[link_name = "_ZN5realm2DB10start_readENS_9VersionIDE"]
    fn db_start_read(ret: *mut [*mut u8; 2], db: *mut u8, version: u64, index: u64) -> *mut [*mut u8; 2];
    #[link_name = "_ZN5realm2DB12start_frozenENS_9VersionIDE"]
    fn db_start_frozen(ret: *mut [*mut u8; 2], db: *mut u8, version: u64, index: u64) -> *mut [*mut u8; 2];

    #[link_name = "_ZN5realm9SlabAlloc25reset_free_space_trackingEv"]
    fn slab_reset_free_space_tracking(this: *mut u8);
    #[link_name = "_ZN5realm14GroupCommitterC1ERNS_11TransactionENS_9DBOptions10DurabilityEPNS_4util11WriteMarkerE"]
    fn group_committer_c1(this: *mut u8, tr: *mut u8, dura: i32, marker: *mut u8);
    #[link_name = "_ZN5realm14GroupCommitterD1Ev"]
    fn group_committer_d1(this: *mut u8);
    #[link_name = "_ZN5realm14GroupCommitter6commitEm"]
    fn group_committer_commit(this: *mut u8, new_top_ref: u64);

    #[link_name = "_ZNSt18condition_variableC1Ev"]
    fn cv_c1(cv: *mut u8);
    #[link_name = "_ZNSt18condition_variableD1Ev"]
    fn cv_d1(cv: *mut u8);
    #[link_name = "_ZNSt18condition_variable10notify_allEv"]
    fn cv_notify_all(cv: *mut u8);
    #[link_name = "_ZNSt18condition_variable4waitERSt11unique_lockISt5mutexE"]
    fn cv_wait(cv: *mut u8, lock: *mut UniqueLockRepr);
    #[link_name = "_ZNSt15__exception_ptr13exception_ptr10_M_releaseEv"]
    fn exception_ptr_release(p: *mut u8);
    #[link_name = "_ZSt20__throw_system_errori"]
    fn throw_system_error(e: i32) -> !;
    #[link_name = "_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE10_M_releaseEv"]
    fn sp_release_raw(ctrl: *mut u8);
    #[link_name = "_ZdlPvm"]
    fn operator_delete_sized(p: *mut u8, n: usize);
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(msg: *const u8) -> !;
}
extern "C" {
    fn pthread_mutex_lock(m: *mut u8) -> i32;
    fn pthread_mutex_unlock(m: *mut u8) -> i32;
}

#[inline(always)]
unsafe fn db(t: *const u8) -> *mut u8 {
    *fld::<*mut u8>(t, T_DB)
}
#[inline(always)]
unsafe fn stage(t: *const u8) -> i32 {
    *fld::<i32>(t, T_STAGE)
}
#[inline(always)]
unsafe fn log_id(t: *const u8) -> u64 {
    *fld::<u32>(t, T_LOG_ID) as u64
}
#[inline(always)]
unsafe fn oldest_set(t: *const u8) -> bool {
    *fld::<bool>(t, T_OLDEST_SET)
}

// --- std::mutex / unique_lock ----------------------------------------------------

unsafe fn std_mutex_lock(m: *mut u8) {
    let e = pthread_mutex_lock(m);
    if e != 0 {
        throw_system_error(e);
    }
}

/// `std::unique_lock<std::mutex>` as `condition_variable::wait` sees it.
#[repr(C)]
struct UniqueLockRepr {
    m: *mut u8,
    owns: bool,
}

/// `util::CheckedLockGuard` / `CheckedUniqueLock` on `m_async_mutex`.
struct AsyncLock(UniqueLockRepr);
impl AsyncLock {
    unsafe fn new(t: *mut u8) -> Self {
        let m = t.add(T_MUTEX);
        std_mutex_lock(m);
        AsyncLock(UniqueLockRepr { m, owns: true })
    }
    unsafe fn unlock(&mut self) {
        pthread_mutex_unlock(self.0.m);
        self.0.owns = false;
    }
    /// `m_async_cv.wait(lck, [&] { return !*flag; })`
    unsafe fn wait_while(&mut self, t: *mut u8, flag: usize) {
        while *fld::<bool>(t, flag) {
            cv_wait(t.add(T_CV), &mut self.0);
        }
    }
}
impl Drop for AsyncLock {
    fn drop(&mut self) {
        if self.0.owns {
            unsafe { pthread_mutex_unlock(self.0.m) };
        }
    }
}

// --- vtable / RTTI ---------------------------------------------------------------

core::arch::global_asm!(
    ".pushsection .data.rel.ro,\"aw\"",
    ".p2align 3",
    ".globl _ZTVN5realm11TransactionE",
    ".type _ZTVN5realm11TransactionE, @object",
    ".size _ZTVN5realm11TransactionE, 64",
    "_ZTVN5realm11TransactionE:",
    ".quad 0",
    ".quad _ZTIN5realm11TransactionE",
    ".quad _ZN5realm11TransactionD1Ev",
    ".quad _ZN5realm11TransactionD0Ev",
    ".quad _ZNK5realm5Group13get_child_refEm",
    ".quad _ZN5realm5Group16update_child_refEmm",
    ".quad _ZNK5realm11Transaction9is_frozenEv",
    ".quad _ZNK5realm11Transaction8get_replEv",
    ".globl _ZTIN5realm11TransactionE",
    ".type _ZTIN5realm11TransactionE, @object",
    ".size _ZTIN5realm11TransactionE, 24",
    "_ZTIN5realm11TransactionE:",
    ".quad _ZTVN10__cxxabiv120__si_class_type_infoE+16",
    ".quad _ZTSN5realm11TransactionE",
    ".quad _ZTIN5realm5GroupE",
    ".popsection",
    ".pushsection .rodata,\"a\"",
    ".globl _ZTSN5realm11TransactionE",
    ".type _ZTSN5realm11TransactionE, @object",
    ".size _ZTSN5realm11TransactionE, 23",
    "_ZTSN5realm11TransactionE: .asciz \"N5realm11TransactionE\"",
    ".popsection",
);

extern "C" {
    #[link_name = "_ZTVN5realm11TransactionE"]
    static TRANSACTION_VTABLE: [usize; 8];
}

/// `bool Transaction::is_frozen() const noexcept` (inline virtual)
#[export_name = "_ZNK5realm11Transaction9is_frozenEv"]
pub unsafe extern "C" fn transaction_is_frozen(this: *const u8) -> bool {
    stage(this) == STAGE_FROZEN
}

/// `Replication* const* Transaction::get_repl() const` (inline virtual):
/// `db->get_repl()`, the address of `DB::m_replication`.
#[export_name = "_ZNK5realm11Transaction8get_replEv"]
pub unsafe extern "C" fn transaction_get_repl(this: *const u8) -> *mut *mut u8 {
    fld::<*mut u8>(db(this), L::DB_m_replication)
}

#[inline]
unsafe fn get_replication(this: *const u8) -> *mut u8 {
    *transaction_get_repl(this)
}

// --- construction / destruction --------------------------------------------------

/// The member destructors `~Transaction` runs after its (empty) body, also the
/// constructor's cleanup once `m_async_cv` exists: `m_async_cv`,
/// `m_commit_exception`, `m_history_read`, `db`, then the `Group` base.
unsafe fn destroy_members(this: *mut u8) {
    cv_d1(this.add(T_CV));
    if !(*fld::<*mut u8>(this, T_COMMIT_EXC)).is_null() {
        exception_ptr_release(this.add(T_COMMIT_EXC));
    }
    let h = *fld::<*mut u8>(this, T_HIST_READ);
    if !h.is_null() {
        let d: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(h, D0_VSLOT));
        d(h);
    }
    let cb = *fld::<*mut u8>(this, T_DB_CB);
    if !cb.is_null() {
        sp_release_raw(cb);
    }
    group_d2(this);
}

/// `Transaction(DBRef db, SlabAlloc* alloc, DB::ReadLockInfo& rli, DB::TransactStage stage)`
#[export_name = "_ZN5realm11TransactionC2ESt10shared_ptrINS_2DBEEPNS_9SlabAllocERNS2_12ReadLockInfoENS2_13TransactStageE"]
pub unsafe extern "C-unwind" fn transaction_c2(this: *mut u8, dbref: *const [*mut u8; 2], alloc: *mut u8, rli: *const u8, stage: i32) {
    group_c2(this, alloc);
    *fld::<*const u8>(this, 0) = TRANSACTION_VTABLE.as_ptr().add(2).cast();
    // db(_db): a copy of the shared_ptr
    *fld::<*mut u8>(this, T_DB) = (*dbref)[0];
    let cb = (*dbref)[1];
    *fld::<*mut u8>(this, T_DB_CB) = cb;
    if !cb.is_null() {
        crate::db::sp_add_ref(cb);
    }
    *fld::<*mut u8>(this, T_HIST_READ) = null_mut();
    *fld::<*mut u8>(this, T_HIST) = null_mut();
    core::ptr::copy_nonoverlapping(rli, this.add(T_RL), L::RLI_SIZE);
    *fld::<bool>(this, T_OLDEST_SET) = false;
    *fld::<*mut u8>(this, T_COMMIT_EXC) = null_mut();
    *fld::<bool>(this, T_ASYNC_FAILED) = false;
    core::ptr::write_bytes(this.add(T_MUTEX), 0, STD_MUTEX_SIZE);
    cv_c1(this.add(T_CV));

    struct Guard(*mut u8);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { destroy_members(self.0) }
        }
    }
    let guard = Guard(this);

    *fld::<i32>(this, T_ASTAGE) = ASYNC_IDLE;
    *fld::<u64>(this, T_REQ_TP) = 0;
    *fld::<bool>(this, T_WAIT_WL) = false;
    *fld::<bool>(this, T_WAIT_SYNC) = false;
    // m_log_id(util::gen_log_id(this))
    *fld::<u32>(this, T_LOG_ID) = ((this as usize >> 4) & 0xffff) as u32;
    let writable = stage == STAGE_WRITING;
    // m_transact_stage = transact_Ready; set_transact_stage(stage);
    *fld::<i32>(this, T_STAGE) = stage;
    group_attach_shared(
        this,
        *fld::<u64>(this, T_RL + L::RLI_m_top_ref),
        *fld::<u64>(this, T_RL + L::RLI_m_file_size),
        writable,
        *fld::<u64>(rli, L::RLI_m_version),
        *fld::<u64>(rli, L::RLI_m_reader_idx),
    );
    let logger = db_logger(db(this));
    if !logger.is_null() {
        let name = statics::log_stage_lookup(stage);
        if would_log(logger, cat_transaction(), LEVEL_TRACE) {
            logger_do_log(
                logger,
                cat_transaction(),
                LEVEL_TRACE,
                c"Start %1 %2: %3 ref %4",
                &[
                    p_cstr(name),
                    p_uint(log_id(this)),
                    p_uint(*fld::<u64>(rli, L::RLI_m_version)),
                    p_uint(*fld::<u64>(this, T_RL + L::RLI_m_top_ref)),
                ],
            );
        }
    }
    core::mem::forget(guard);
}
#[export_name = "_ZN5realm11TransactionC1ESt10shared_ptrINS_2DBEEPNS_9SlabAllocERNS2_12ReadLockInfoENS2_13TransactStageE"]
pub unsafe extern "C-unwind" fn transaction_c1(this: *mut u8, dbref: *const [*mut u8; 2], alloc: *mut u8, rli: *const u8, stage: i32) {
    transaction_c2(this, dbref, alloc, rli, stage)
}

/// `~Transaction()`
#[export_name = "_ZN5realm11TransactionD2Ev"]
pub unsafe extern "C" fn transaction_d2(this: *mut u8) {
    *fld::<*const u8>(this, 0) = TRANSACTION_VTABLE.as_ptr().add(2).cast();
    destroy_members(this);
}
#[export_name = "_ZN5realm11TransactionD1Ev"]
pub unsafe extern "C" fn transaction_d1(this: *mut u8) {
    transaction_d2(this)
}
#[export_name = "_ZN5realm11TransactionD0Ev"]
pub unsafe extern "C" fn transaction_d0(this: *mut u8) {
    transaction_d2(this);
    operator_delete_sized(this, L::Transaction_SIZE);
}

// --- small members --------------------------------------------------------------

/// `void Transaction::set_transact_stage(DB::TransactStage) noexcept`
#[export_name = "_ZN5realm11Transaction18set_transact_stageENS_2DB13TransactStageE"]
pub unsafe extern "C" fn set_transact_stage(this: *mut u8, s: i32) {
    *fld::<i32>(this, T_STAGE) = s;
}

/// `Group::check_attached()`: `throw StaleAccessor("Stale transaction")`.
#[inline]
unsafe fn check_attached(this: *const u8) {
    if !*fld::<bool>(this, L::Group_m_attached) {
        crate::serializer::throw_stale_accessor();
    }
}

/// `bool Transaction::is_attached()` (inline): not Ready, and the DB attached.
#[inline]
unsafe fn is_attached(this: *const u8) -> bool {
    stage(this) != STAGE_READY && crate::db::db_is_attached(db(this))
}

/// `bool Transaction::holds_write_mutex() const noexcept` (inline)
unsafe fn holds_write_mutex(this: *mut u8) -> bool {
    let _lck = AsyncLock::new(this);
    let s = *fld::<i32>(this, T_ASTAGE);
    s == ASYNC_HAS_LOCK || s == ASYNC_HAS_COMMITS
}

/// `bool Transaction::is_async() noexcept` (inline)
pub(crate) unsafe fn is_async(this: *mut u8) -> bool {
    let _lck = AsyncLock::new(this);
    *fld::<i32>(this, T_ASTAGE) != ASYNC_IDLE
}

/// `bool Transaction::is_synchronizing() noexcept` (inline)
pub(crate) unsafe fn is_synchronizing(this: *mut u8) -> bool {
    let _lck = AsyncLock::new(this);
    *fld::<i32>(this, T_ASTAGE) == ASYNC_SYNCING
}

/// `bool Transaction::has_unsynced_commits() noexcept` (inline)
pub(crate) unsafe fn has_unsynced_commits(this: *mut u8) -> bool {
    let _lck = AsyncLock::new(this);
    oldest_set(this)
}

/// `std::exception_ptr Transaction::get_commit_exception() noexcept` (inline):
/// moves `m_commit_exception` out, leaving it null.
pub(crate) unsafe fn take_commit_exception(this: *mut u8) -> *mut u8 {
    let _lck = AsyncLock::new(this);
    core::mem::replace(&mut *fld::<*mut u8>(this, T_COMMIT_EXC), null_mut())
}

/// `bool Transaction::holds_write_mutex() const noexcept` for other modules.
pub(crate) unsafe fn holds_write_mutex_pub(this: *mut u8) -> bool {
    holds_write_mutex(this)
}

/// `size_t Transaction::get_commit_size() const`
#[export_name = "_ZNK5realm11Transaction15get_commit_sizeEv"]
pub unsafe extern "C" fn get_commit_size(this: *const u8) -> usize {
    if stage(this) == STAGE_WRITING {
        let alloc = *fld::<*const u8>(this, L::Group_m_alloc);
        *fld::<usize>(alloc, L::SlabAlloc_m_commit_size)
    } else {
        0
    }
}

/// `void Transaction::close()`
#[export_name = "_ZN5realm11Transaction5closeEv"]
pub unsafe extern "C-unwind" fn close(this: *mut u8) {
    if stage(this) == STAGE_WRITING {
        rollback(this);
    }
    let s = stage(this);
    if s == STAGE_READING || s == STAGE_FROZEN {
        do_end_read(this);
    }
}

/// `DB::version_type Transaction::commit()`
#[export_name = "_ZN5realm11Transaction6commitEv"]
pub unsafe extern "C-unwind" fn commit(this: *mut u8) -> u64 {
    check_attached(this);
    if stage(this) != STAGE_WRITING {
        throw_wrong_transaction_state(b"Not a write transaction");
    }
    group_flush_accessors_for_commit(this);
    let new_version = db_do_commit(db(this), this, true);
    // grab a read lock on the latest snapshot and release it again, so that
    // m_read_lock is valid for wait_for_change
    let mut lock_after_commit = Rli::new();
    db_grab_read_lock(lock_after_commit.ptr(), db(this), RLI_LIVE, u64::MAX, 0);
    db_release_read_lock(db(this), lock_after_commit.ptr());
    db_end_write_on_correct_thread(db(this));
    do_end_read(this);
    core::ptr::copy_nonoverlapping(lock_after_commit.ptr(), this.add(T_RL), L::RLI_SIZE);
    new_version
}

/// `void Transaction::rollback()`
#[export_name = "_ZN5realm11Transaction8rollbackEv"]
pub unsafe extern "C-unwind" fn rollback(this: *mut u8) {
    // The DB may have been detached during exception handling: back out
    // without changing state.
    if !is_attached(this) {
        return;
    }
    if stage(this) == STAGE_READY {
        return;
    }
    if stage(this) != STAGE_WRITING {
        throw_wrong_transaction_state(b"Not a write transaction");
    }
    // db->reset_free_space_tracking()
    slab_reset_free_space_tracking(db(this).add(L::DB_m_alloc));
    if !holds_write_mutex(this) {
        db_end_write_on_correct_thread(db(this));
    }
    do_end_read(this);
}

/// `void Transaction::end_read()`
#[export_name = "_ZN5realm11Transaction8end_readEv"]
pub unsafe extern "C-unwind" fn end_read(this: *mut u8) {
    if stage(this) == STAGE_READY {
        return;
    }
    if stage(this) == STAGE_WRITING {
        throw_wrong_transaction_state(b"Illegal end_read when in write mode");
    }
    do_end_read(this);
}

/// `VersionID Transaction::commit_and_continue_as_read(bool commit_to_disk)`
#[export_name = "_ZN5realm11Transaction27commit_and_continue_as_readEb"]
pub unsafe extern "C-unwind" fn commit_and_continue_as_read(this: *mut u8, commit_to_disk: u32) -> VersionID {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let commit_to_disk: bool = commit_to_disk as u8 != 0;
    check_attached(this);
    if stage(this) != STAGE_WRITING {
        throw_wrong_transaction_state(b"Not a write transaction");
    }
    group_flush_accessors_for_commit(this);
    let version = db_do_commit(db(this), this, commit_to_disk);

    let mut reader_idx = 0u64;
    catch::catch_std_exception(
        || {
            // Grabbing the new lock before releasing the old one keeps the
            // transaction count from going to zero.
            let mut new_read_lock = Rli::new();
            db_grab_read_lock(new_read_lock.ptr(), db(this), RLI_LIVE, u64::MAX, 0);
            *fld::<*mut u8>(this, T_HIST) = null_mut();
            set_transact_stage(this, STAGE_READING);
            if commit_to_disk || oldest_set(this) {
                db_release_read_lock(db(this), this.add(T_RL));
            } else {
                // m_oldest_version_not_persisted = m_read_lock
                core::ptr::copy_nonoverlapping(this.add(T_RL), this.add(T_OLDEST), L::RLI_SIZE);
                *fld::<bool>(this, T_OLDEST_SET) = true;
            }
            if commit_to_disk && oldest_set(this) {
                db_release_read_lock(db(this), this.add(T_OLDEST));
                *fld::<bool>(this, T_OLDEST_SET) = false;
            }
            core::ptr::copy_nonoverlapping(new_read_lock.ptr(), this.add(T_RL), L::RLI_SIZE);
            {
                let _lck = AsyncLock::new(this);
                let st = fld::<i32>(this, T_ASTAGE);
                if commit_to_disk {
                    if *st == ASYNC_REQUESTING {
                        *st = ASYNC_HAS_LOCK;
                    } else {
                        db_end_write_on_correct_thread(db(this));
                        *st = ASYNC_IDLE;
                    }
                } else {
                    *st = ASYNC_HAS_COMMITS;
                }
            }
            // Remap the file if it has grown, and update refs in the node structure.
            group_remap_and_update_refs(
                this,
                *fld::<u64>(this, T_RL + L::RLI_m_top_ref),
                *fld::<u64>(this, T_RL + L::RLI_m_file_size),
                false,
            );
            reader_idx = new_read_lock.reader_idx();
        },
        |e| {
            let logger = db_logger(db(this));
            if !logger.is_null() && would_log(logger, cat_transaction(), LEVEL_ERROR) {
                logger_do_log(
                    logger,
                    cat_transaction(),
                    LEVEL_ERROR,
                    c"Tr %1: Commit failed with exception: \"%2\"",
                    &[p_uint(log_id(this)), p_cstr(catch::exception_what(e))],
                );
            }
            // further use of the transaction for reading is unsafe
            set_transact_stage(this, STAGE_READY);
            true
        },
    );
    VersionID { version, index: reader_idx }
}

/// `VersionID Transaction::commit_and_continue_writing()`
#[export_name = "_ZN5realm11Transaction27commit_and_continue_writingEv"]
pub unsafe extern "C-unwind" fn commit_and_continue_writing(this: *mut u8) -> VersionID {
    check_attached(this);
    if stage(this) != STAGE_WRITING {
        throw_wrong_transaction_state(b"Not a write transaction");
    }
    group_flush_accessors_for_commit(this);
    let version = db_do_commit(db(this), this, true);
    let mut lock_after_commit = Rli::new();
    db_grab_read_lock(lock_after_commit.ptr(), db(this), RLI_LIVE, u64::MAX, 0);
    db_release_read_lock(db(this), this.add(T_RL));
    core::ptr::copy_nonoverlapping(lock_after_commit.ptr(), this.add(T_RL), L::RLI_SIZE);
    let repl = *fld::<*mut u8>(db(this), L::DB_m_replication);
    if !repl.is_null() {
        repl_initiate_transact(repl, this, lock_after_commit.version(), false);
    }
    group_remap_and_update_refs(
        this,
        *fld::<u64>(this, T_RL + L::RLI_m_top_ref),
        *fld::<u64>(this, T_RL + L::RLI_m_file_size),
        true,
    );
    VersionID { version, index: lock_after_commit.reader_idx() }
}

/// `TransactionRef Transaction::freeze()`
#[export_name = "_ZN5realm11Transaction6freezeEv"]
pub unsafe extern "C-unwind" fn freeze(ret: *mut [*mut u8; 2], this: *mut u8) -> *mut [*mut u8; 2] {
    if stage(this) != STAGE_READING {
        throw_wrong_transaction_state(b"Can only freeze a read transaction");
    }
    let rl = this.add(T_RL);
    db_start_frozen(ret, db(this), *fld::<u64>(rl, L::RLI_m_version), *fld::<u64>(rl, L::RLI_m_reader_idx))
}

/// `TransactionRef Transaction::duplicate()`
#[export_name = "_ZN5realm11Transaction9duplicateEv"]
pub unsafe extern "C-unwind" fn duplicate(ret: *mut [*mut u8; 2], this: *mut u8) -> *mut [*mut u8; 2] {
    let rl = this.add(T_RL);
    let version = *fld::<u64>(rl, L::RLI_m_version);
    let index = *fld::<u64>(rl, L::RLI_m_reader_idx);
    match stage(this) {
        STAGE_READY => throw_wrong_transaction_state(b"Cannot duplicate a transaction which does not have a read lock."),
        STAGE_READING => db_start_read(ret, db(this), version, index),
        STAGE_FROZEN => db_start_frozen(ret, db(this), version, index),
        STAGE_WRITING => {
            if get_commit_size(this) != 0 {
                throw_wrong_transaction_state(
                    b"Can only duplicate a write transaction before any changes have been made.",
                );
            }
            db_start_read(ret, db(this), version, index)
        }
        _ => {
            // REALM_UNREACHABLE()
            let mut empty = [0usize; 2];
            crate::terminate::terminate(b"Unreachable code\0".as_ptr(), TRANSACTION_CPP.as_ptr(), 394, &mut empty)
        }
    }
}

/// `_impl::History* Transaction::get_history() const`
#[export_name = "_ZNK5realm11Transaction11get_historyEv"]
pub unsafe extern "C-unwind" fn get_history(this: *const u8) -> *mut u8 {
    let this = this.cast_mut();
    if (*fld::<*mut u8>(this, T_HIST)).is_null() {
        let repl = get_replication(this);
        if !repl.is_null() {
            match stage(this) {
                STAGE_READING | STAGE_FROZEN => {
                    if (*fld::<*mut u8>(this, T_HIST_READ)).is_null() {
                        // m_history_read = repl->_create_history_read();
                        let f: unsafe extern "C-unwind" fn(*mut *mut u8, *mut u8) -> *mut *mut u8 =
                            core::mem::transmute(vfn(repl, REPL_CREATE_HISTORY_READ));
                        let mut tmp: *mut u8 = null_mut();
                        f(&mut tmp, repl);
                        let old = core::mem::replace(&mut *fld::<*mut u8>(this, T_HIST_READ), tmp);
                        if !old.is_null() {
                            let d: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(old, D0_VSLOT));
                            d(old);
                        }
                    }
                    let h = *fld::<*mut u8>(this, T_HIST_READ);
                    *fld::<*mut u8>(this, T_HIST) = h;
                    let g: unsafe extern "C-unwind" fn(*mut u8, *mut u8, bool) =
                        core::mem::transmute(vfn(h, HISTORY_SET_GROUP));
                    g(h, this, false);
                }
                STAGE_WRITING => {
                    let f: unsafe extern "C-unwind" fn(*mut u8) -> *mut u8 =
                        core::mem::transmute(vfn(repl, REPL_GET_HISTORY_WRITE));
                    *fld::<*mut u8>(this, T_HIST) = f(repl);
                }
                _ => {}
            }
        }
    }
    *fld::<*mut u8>(this, T_HIST)
}

/// `void Transaction::promote_to_async()`
#[export_name = "_ZN5realm11Transaction16promote_to_asyncEv"]
pub unsafe extern "C-unwind" fn promote_to_async(this: *mut u8) {
    let _lck = AsyncLock::new(this);
    let st = fld::<i32>(this, T_ASTAGE);
    if *st == ASYNC_IDLE {
        *st = ASYNC_HAS_LOCK;
    }
}

/// `void Transaction::initialize_replication()`
#[export_name = "_ZN5realm11Transaction22initialize_replicationEv"]
pub unsafe extern "C-unwind" fn initialize_replication(this: *mut u8) {
    if stage(this) == STAGE_WRITING {
        let repl = get_replication(this);
        if !repl.is_null() {
            let current_version = *fld::<u64>(this, T_RL + L::RLI_m_version);
            repl_initiate_transact(repl, this, current_version, false);
        }
    }
}

// --- async commits ---------------------------------------------------------------

/// `void Transaction::complete_async_commit()`
#[export_name = "_ZN5realm11Transaction21complete_async_commitEv"]
pub unsafe extern "C-unwind" fn complete_async_commit(this: *mut u8) {
    // sync to disk:
    let mut read_lock = Rli::new();
    let rl = read_lock.ptr();
    catch::catch_std_exception(
        || {
            let mut tmp = Rli::new();
            db_grab_read_lock(tmp.ptr(), db(this), RLI_LIVE, u64::MAX, 0);
            core::ptr::copy_nonoverlapping(tmp.ptr(), rl, L::RLI_SIZE);
            let logger = db_logger(db(this));
            if !logger.is_null() && would_log(logger, cat_transaction(), LEVEL_TRACE) {
                logger_do_log(
                    logger,
                    cat_transaction(),
                    LEVEL_TRACE,
                    c"Tr %1: Committing ref %2 to disk",
                    &[p_uint(log_id(this)), p_uint(*fld::<u64>(rl, L::RLI_m_top_ref))],
                );
            }
            // GroupCommitter out(*this);
            struct Gc([u64; L::GroupCommitter_SIZE / 8]);
            let mut gc_buf = Gc([0; L::GroupCommitter_SIZE / 8]);
            let gc = gc_buf.0.as_mut_ptr().cast::<u8>();
            group_committer_c1(gc, this, 0, null_mut());
            struct GcGuard(*mut u8);
            impl Drop for GcGuard {
                fn drop(&mut self) {
                    unsafe { group_committer_d1(self.0) }
                }
            }
            let _g = GcGuard(gc);
            group_committer_commit(gc, *fld::<u64>(rl, L::RLI_m_top_ref));
            // release before the callback, which may re-request the write mutex
            db_release_read_lock(db(this), rl);
            if oldest_set(this) {
                db_release_read_lock(db(this), this.add(T_OLDEST));
                *fld::<bool>(this, T_OLDEST_SET) = false;
            }
        },
        |e| {
            catch::current_exception_into(this.add(T_COMMIT_EXC));
            let logger = db_logger(db(this));
            if !logger.is_null() && would_log(logger, cat_transaction(), LEVEL_ERROR) {
                logger_do_log(
                    logger,
                    cat_transaction(),
                    LEVEL_ERROR,
                    c"Tr %1: Committing to disk failed with exception: \"%2\"",
                    &[p_uint(log_id(this)), p_cstr(catch::exception_what(e))],
                );
            }
            *fld::<bool>(this, T_ASYNC_FAILED) = true;
            db_release_read_lock(db(this), rl);
            false
        },
    );
}

/// `void Transaction::async_complete_writes(util::UniqueFunction<void()> when_synchronized)`
#[export_name = "_ZN5realm11Transaction21async_complete_writesENS_4util14UniqueFunctionIFvvEEE"]
pub unsafe extern "C-unwind" fn async_complete_writes(this: *mut u8, when_synchronized: *mut *mut u8) {
    let _lck = AsyncLock::new(this);
    let st = fld::<i32>(this, T_ASTAGE);
    if *st == ASYNC_HAS_LOCK {
        // Nothing to commit to disk - just release the write lock
        *st = ASYNC_IDLE;
        db_async_end_write(db(this));
    } else if *st == ASYNC_HAS_COMMITS {
        *st = ASYNC_SYNCING;
        // m_commit_exception = std::exception_ptr();
        let old = core::mem::replace(&mut *fld::<*mut u8>(this, T_COMMIT_EXC), null_mut());
        if !old.is_null() {
            let mut tmp = old;
            exception_ptr_release((&raw mut tmp).cast());
        }
        // get a callback on the helper thread, in which to sync to disk
        let cb = core::mem::replace(&mut *when_synchronized, null_mut());
        let mut f = statics::new_async_complete_lambda(this, cb);
        struct UfGuard(*mut *mut u8);
        impl Drop for UfGuard {
            fn drop(&mut self) {
                unsafe { statics::uf_delete(*self.0) }
            }
        }
        let _g = UfGuard(&mut f);
        db_async_sync_to_disk(db(this), &mut f);
    }
}

/// The body of the lambda `async_complete_writes` hands to `async_sync_to_disk`
/// (`noexcept`).
unsafe fn async_complete_lambda_body(this: *mut u8, cb: *mut u8) {
    complete_async_commit(this);
    let _lck = AsyncLock::new(this);
    *fld::<i32>(this, T_ASTAGE) = ASYNC_IDLE;
    if *fld::<bool>(this, T_WAIT_SYNC) {
        *fld::<bool>(this, T_WAIT_SYNC) = false;
        cv_notify_all(this.add(T_CV));
    } else {
        statics::uf_call(cb);
    }
}

/// `void Transaction::prepare_for_close()`
#[export_name = "_ZN5realm11Transaction17prepare_for_closeEv"]
pub unsafe extern "C-unwind" fn prepare_for_close(this: *mut u8) {
    let mut lck = AsyncLock::new(this);
    match *fld::<i32>(this, T_ASTAGE) {
        ASYNC_REQUESTING => {
            // A wait on the write lock cannot be cancelled: wait for it.
            *fld::<bool>(this, T_WAIT_WL) = true;
            lck.wait_while(this, T_WAIT_WL);
            db_end_write_on_correct_thread(db(this));
        }
        ASYNC_HAS_LOCK => {
            if stage(this) == STAGE_WRITING {
                slab_reset_free_space_tracking(db(this).add(L::DB_m_alloc));
                *fld::<i32>(this, T_STAGE) = STAGE_READING;
            }
            if oldest_set(this) {
                complete_async_commit(this);
            }
            db_end_write_on_correct_thread(db(this));
        }
        ASYNC_HAS_COMMITS => {
            complete_async_commit(this);
            db_end_write_on_correct_thread(db(this));
        }
        ASYNC_SYNCING => {
            // The worker thread is writing: wait for it to complete.
            *fld::<bool>(this, T_WAIT_SYNC) = true;
            lck.wait_while(this, T_WAIT_SYNC);
        }
        _ => {}
    }
    *fld::<i32>(this, T_ASTAGE) = ASYNC_IDLE;
}

/// `void Transaction::acquire_write_lock()`
#[export_name = "_ZN5realm11Transaction18acquire_write_lockEv"]
pub unsafe extern "C-unwind" fn acquire_write_lock(this: *mut u8) {
    let mut lck = AsyncLock::new(this);
    match *fld::<i32>(this, T_ASTAGE) {
        ASYNC_IDLE => {
            lck.unlock();
            db_do_begin_possibly_async_write(db(this));
        }
        ASYNC_REQUESTING => {
            *fld::<bool>(this, T_WAIT_WL) = true;
            lck.wait_while(this, T_WAIT_WL);
        }
        ASYNC_SYNCING => {
            *fld::<bool>(this, T_WAIT_SYNC) = true;
            lck.wait_while(this, T_WAIT_SYNC);
            lck.unlock();
            db_do_begin_possibly_async_write(db(this));
        }
        _ => {}
    }
}

/// `void Transaction::do_end_read() noexcept`
#[export_name = "_ZN5realm11Transaction11do_end_readEv"]
pub unsafe extern "C-unwind" fn do_end_read(this: *mut u8) {
    crate::cxx::noexcept(|| {
        let logger = db_logger(db(this));
        if !logger.is_null() && would_log(logger, cat_transaction(), LEVEL_TRACE) {
            logger_do_log(logger, cat_transaction(), LEVEL_TRACE, c"End transaction %1", &[p_uint(log_id(this))]);
        }
        prepare_for_close(this);
        group_detach(this);
        // Async commits that failed are lost; the version the top pointer
        // references must not be released (overwriting it would corrupt the
        // file).
        if oldest_set(this) {
            db_leak_read_lock(db(this), this.add(T_OLDEST));
        }
        db_release_read_lock(db(this), this.add(T_RL));
        set_transact_stage(this, STAGE_READY);
        reset_db(this);
    })
}

/// `db.reset()`
#[inline]
unsafe fn reset_db(this: *mut u8) {
    let cb = *fld::<*mut u8>(this, T_DB_CB);
    *fld::<*mut u8>(this, T_DB) = null_mut();
    *fld::<*mut u8>(this, T_DB_CB) = null_mut();
    if !cb.is_null() {
        sp_release_raw(cb);
    }
}

/// `void Transaction::close_read_with_lock()`: `do_end_read` with the DB
/// mutex held and no async commits outstanding.
#[export_name = "_ZN5realm11Transaction20close_read_with_lockEv"]
pub unsafe extern "C-unwind" fn close_read_with_lock(this: *mut u8) {
    {
        let _lck = AsyncLock::new(this);
    }
    group_detach(this);
    db_do_release_read_lock(db(this), this.add(T_RL));
    set_transact_stage(this, STAGE_READY);
    reset_db(this);
}

// --- file format upgrade ---------------------------------------------------------

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm5Group4sizeEv"]
    fn group_size(this: *const u8) -> usize;
    #[link_name = "_ZN5realm16TableKeyIteratordeEv"]
    fn table_key_iterator_deref(it: *mut u8) -> u32;
    #[link_name = "_ZN5realm16TableKeyIteratorppEv"]
    fn table_key_iterator_inc(it: *mut u8) -> *mut u8;
    #[link_name = "_ZNK5realm8TableRefptEv"]
    fn table_ref_arrow(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm5Table22get_primary_key_columnEv"]
    fn table_get_primary_key_column(t: *const u8) -> i64;
    #[link_name = "_ZN5realm5Table19do_add_search_indexENS_6ColKeyENS_9IndexTypeE"]
    fn table_do_add_search_index(t: *mut u8, col: i64, ty: i32);
    #[link_name = "_ZN5realm5Table5clearEv"]
    fn table_clear(t: *mut u8);
    #[link_name = "_ZN5realm5Table29migrate_sets_and_dictionariesEv"]
    fn table_migrate_sets_and_dictionaries(t: *mut u8);
    #[link_name = "_ZN5realm5Table21migrate_set_orderingsEv"]
    fn table_migrate_set_orderings(t: *mut u8);
    #[link_name = "_ZN5realm5Table16migrate_col_keysEv"]
    fn table_migrate_col_keys(t: *mut u8);
    #[link_name = "_ZNK5realm5Group15key2ndx_checkedENS_8TableKeyE"]
    fn group_key2ndx_checked(this: *const u8, key: u32) -> usize;
    #[link_name = "_ZN5realm5Group12do_get_tableEm"]
    fn group_do_get_table(this: *mut u8, ndx: usize) -> *mut u8;
    #[link_name = "_ZN5realm9Allocator20get_instance_versionEv"]
    fn allocator_get_instance_version(this: *mut u8) -> u64;
}

/// `TableRef` / `ConstTableRef` by value (RAX:RDX).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct TableRef {
    pub table: *mut u8,
    pub version: u64,
}
const _: () = assert!(core::mem::size_of::<TableRef>() == L::TableRef_SIZE);
impl TableRef {
    unsafe fn arrow(&self) -> *mut u8 {
        table_ref_arrow(self)
    }
}

/// `TableRef Group::get_table(TableKey)` (inline): `check_attached()`,
/// `key2ndx_checked`, `do_get_table`, the table's instance version.
pub(crate) unsafe fn group_get_table(g: *mut u8, key: u32) -> TableRef {
    check_attached(g);
    let ndx = group_key2ndx_checked(g, key);
    let t = group_do_get_table(g, ndx);
    TableRef { table: t, version: if t.is_null() { 0 } else { allocator_get_instance_version(t) } }
}

/// `util::Printable(const char*)`: a string view of `strlen(s)` bytes.
unsafe fn p_cstr(s: *const u8) -> crate::db::Printable {
    crate::db::p_bytes(core::ffi::CStr::from_ptr(s.cast()).to_bytes())
}

/// `TableRef Group::get_table(TableKey) const` and its non-const twin: inline
/// in group.hpp, emitted out of line only by transaction.o (sort_descriptor
/// calls the const one).
#[export_name = "_ZNK5realm5Group9get_tableENS_8TableKeyE"]
pub unsafe extern "C-unwind" fn group_get_table_const_export(g: *mut u8, key: u32) -> TableRef {
    group_get_table(g, key)
}
#[export_name = "_ZN5realm5Group9get_tableENS_8TableKeyE"]
pub unsafe extern "C-unwind" fn group_get_table_export(g: *mut u8, key: u32) -> TableRef {
    group_get_table(g, key)
}

/// `TableKeys` iteration: `TableKeyIterator(group, pos)`.
#[repr(C)]
pub(crate) struct TableKeyIter {
    group: *const u8,
    pos: usize,
    index_in_group: usize,
    key: u32,
}
const _: () = assert!(
    L::TableKeyIterator_m_group == 0 && L::TableKeyIterator_m_pos == 8 && L::TableKeyIterator_m_index_in_group == 16
);
const _: () = assert!(L::TableKeyIterator_m_table_key == 24 && L::TableKey_null_value == 0x7fff_ffff);
impl TableKeyIter {
    pub(crate) fn new(g: *const u8) -> Self {
        TableKeyIter { group: g, pos: 0, index_in_group: 0, key: L::TableKey_null_value }
    }
    pub(crate) fn pos(&self) -> usize {
        self.pos
    }
    pub(crate) unsafe fn get(&mut self) -> u32 {
        table_key_iterator_deref((self as *mut Self).cast())
    }
    pub(crate) unsafe fn inc(&mut self) {
        table_key_iterator_inc((self as *mut Self).cast());
    }
}

/// `for (auto k : get_table_keys()) f(k)`: the end position is `size()` read
/// once, as the range-for does.
pub(crate) unsafe fn for_each_table_key(g: *mut u8, mut f: impl FnMut(u32)) {
    let mut it = TableKeyIter::new(g);
    let end = group_size(g);
    while it.pos() != end {
        f(it.get());
        it.inc();
    }
}

/// `void Transaction::upgrade_file_format(int target_file_format_version)`
#[export_name = "_ZN5realm11Transaction19upgrade_file_formatEi"]
pub unsafe extern "C-unwind" fn upgrade_file_format(this: *mut u8, target: i32) {
    let fake = &*(&raw const crate::group::FAKE_TARGET_FILE_FORMAT);
    if fake[1] as u8 != 0 && fake[0] == target {
        // Testing, mockup scenario, not a real upgrade.
        return;
    }
    let current = group_get_file_format_version(this);
    {
        // if (auto logger = get_logger()) logger->info(...)
        let d = db(this);
        let logger = *fld::<*mut u8>(d, L::DB_m_logger);
        let mut sp = SharedPtr([logger, *fld::<*mut u8>(d, L::DB_m_logger + 8)]);
        if !sp.0[1].is_null() {
            crate::db::sp_add_ref(sp.0[1]);
        }
        if !logger.is_null() {
            let cat = crate::db::logger_category(logger);
            if would_log(logger, cat, LEVEL_INFO) {
                logger_do_log(
                    logger,
                    cat,
                    LEVEL_INFO,
                    c"Upgrading from file format version %1 to %2",
                    &[p_int(current as i64), p_int(target as i64)],
                );
            }
        }
        sp.reset();
    }
    // Ensure a search index on every primary key column.
    if current < 22 {
        for_each_table_key(this, |k| {
            let t = group_get_table(this, k);
            let col = table_get_primary_key_column(t.arrow());
            if col != i64::MAX {
                table_do_add_search_index(t.arrow(), col, INDEX_TYPE_GENERAL);
            }
        });
    }
    if current == 22 {
        // Asymmetric tables must be empty.
        for_each_table_key(this, |k| {
            let t = group_get_table(this, k);
            if *fld::<u8>(t.arrow(), L::Table_m_table_type) == TABLE_TYPE_ASYMMETRIC
                && *fld::<usize>(t.arrow(), L::Table_m_clusters + CLUSTER_TREE_M_SIZE) > 0
            {
                table_clear(t.arrow());
            }
        });
    }
    if (21..23).contains(&current) {
        // Upgrade Set and Dictionary columns.
        for_each_table_key(this, |k| {
            let t = group_get_table(this, k);
            table_migrate_sets_and_dictionaries(t.arrow());
        });
    }
    if current < 24 {
        for_each_table_key(this, |k| {
            let t = group_get_table(this, k);
            // rewrite sets to use the new string/binary order
            table_migrate_set_orderings(t.arrow());
            table_migrate_col_keys(t.arrow());
        });
    }
}

// --- cow_outliers ------------------------------------------------------------------

/// `std::vector<size_t>`
#[repr(C)]
struct VecUsize {
    begin: *mut usize,
    end: *mut usize,
    cap: *mut usize,
}
impl VecUsize {
    unsafe fn len(&self) -> usize {
        self.end.offset_from(self.begin) as usize
    }
    /// `push_back` (libstdc++ `_M_realloc_insert`: capacity `size + max(size, 1)`).
    unsafe fn push_back(&mut self, v: usize) {
        if self.end != self.cap {
            *self.end = v;
            self.end = self.end.add(1);
            return;
        }
        let n = self.len();
        if n == usize::MAX / 16 {
            throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
        }
        let mut len = n + n.max(1);
        if len < n || len > usize::MAX / 16 {
            len = usize::MAX / 16;
        }
        let p = crate::cxx::operator_new(len * 8).cast::<usize>();
        *p.add(n) = v;
        if n > 0 {
            core::ptr::copy(self.begin, p, n);
        }
        if !self.begin.is_null() {
            operator_delete_sized(self.begin.cast(), (self.cap as usize) - (self.begin as usize));
        }
        self.begin = p;
        self.end = p.add(n + 1);
        self.cap = p.add(len);
    }
}

/// The `NodeTree` local class: copy-on-write every node that lies (partly)
/// above `evac_limit`, until `work_limit` bytes / entries have been spent.
struct NodeTree {
    evac_limit: usize,
    work_limit: i64,
    moved: usize,
}

impl NodeTree {
    /// `bool trv(Array& current_node, unsigned level, std::vector<size_t>& progress)`
    unsafe fn trv(&mut self, current: crate::abi::array::ArrayPtr, level: usize, progress: &mut VecUsize) -> bool {
        if self.work_limit < 0 {
            return false;
        }
        if current.is_read_only() {
            let byte_size = crate::array::get_byte_size(current.0);
            if current.r#ref() + byte_size > self.evac_limit {
                current.copy_on_write();
                self.moved += 1;
                self.work_limit -= byte_size as i64;
            }
        }
        if current.has_refs() {
            let sz = current.size();
            self.work_limit -= sz as i64;
            if progress.len() == level {
                progress.push_back(0);
            }
            let mut ndx = *progress.begin.add(level);
            while ndx < sz {
                let val = current.get(ndx);
                if val != 0 && val & 1 == 0 {
                    let mut arr = crate::abi::array::stack_array(current.alloc_ptr());
                    let a = arr.ptr();
                    a.set_parent(current.as_array_parent(), ndx);
                    a.init_from_parent();
                    if !self.trv(a, level + 1, progress) {
                        return false;
                    }
                }
                let slot = progress.begin.add(level);
                *slot += 1;
                ndx = *slot;
            }
            while progress.len() > level {
                progress.end = progress.end.sub(1);
            }
        }
        true
    }
}

const S_TABLE_NAME_NDX: usize = 0;
const S_TABLE_REFS_NDX: usize = 1;
const S_HIST_REF_NDX: usize = 8;

/// `void Transaction::cow_outliers(std::vector<size_t>& progress, size_t evac_limit, size_t work_limit)`
#[export_name = "_ZN5realm11Transaction12cow_outliersERSt6vectorImSaImEEmm"]
pub unsafe extern "C-unwind" fn cow_outliers(this: *mut u8, progress: *mut u8, evac_limit: usize, work_limit: usize) {
    use crate::abi::array::ArrayPtr;
    let progress = &mut *progress.cast::<VecUsize>();
    let mut node_tree = NodeTree { evac_limit, work_limit: work_limit as i64, moved: 0 };
    if progress.len() == 0 {
        progress.push_back(S_TABLE_NAME_NDX);
    }
    if *progress.begin == S_TABLE_NAME_NDX {
        if !node_tree.trv(ArrayPtr(this.add(L::Group_m_table_names)), 1, progress) {
            return;
        }
        *progress.end.sub(1) = S_TABLE_REFS_NDX; // tables next
    }
    if *progress.begin == S_TABLE_REFS_NDX {
        if !node_tree.trv(ArrayPtr(this.add(L::Group_m_tables)), 1, progress) {
            return;
        }
        *progress.end.sub(1) = S_HIST_REF_NDX; // history next
    }
    let top = ArrayPtr(this.add(L::Group_m_top));
    if *progress.begin == S_HIST_REF_NDX && top.get(S_HIST_REF_NDX) != 0 {
        let mut hist = crate::abi::array::stack_array(top.alloc_ptr());
        let h = hist.ptr();
        h.set_parent(top.as_array_parent(), S_HIST_REF_NDX);
        h.init_from_parent();
        if !node_tree.trv(h, 1, progress) {
            return;
        }
    }
    let _ = node_tree.moved;
    // progress.clear()
    progress.end = progress.begin;
}

// --- import_copy_of / copy_to / replicate (submodules) ---------------------------


