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

use crate::abi::layout as L;
use crate::cxx::{operator_new, PendingException, StdStringObj};
use crate::serializer::{s_append, s_bytes, s_copy_assign, s_init_empty, s_len, s_ptr, string_reserve};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

mod async_helper;
mod catch;
mod open;
pub(crate) use open::LocalOptions;
mod shared;
mod txn;

use shared::*;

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
        pub fn pthread_cond_init(c: *mut u8, attr: *const u32) -> i32;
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
    #[link_name = "_ZN5realm24get_disable_sync_to_diskEv"]
    fn get_disable_sync_to_disk() -> bool;
    #[link_name = "_ZNK5realm9SlabAlloc18get_allocated_sizeEv"]
    fn slab_get_allocated_size(this: *const u8) -> usize;
    #[link_name = "_ZNSt6chrono3_V212steady_clock3nowEv"]
    fn steady_clock_now() -> i64;
    #[link_name = "_ZNK5realm11Transaction11get_historyEv"]
    fn transaction_get_history(this: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm4util4File14get_encryptionEv"]
    fn file_get_encryption(this: *const u8) -> *mut u8;
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(msg: *const u8) -> !;
    #[link_name = "_ZSt20__throw_system_errori"]
    fn throw_system_error(e: i32) -> !;

    // --- util::File / File::MapBase
    #[link_name = "_ZN5realm4util4FileC1Ev"]
    fn file_c1(this: *mut u8);
    #[link_name = "_ZN5realm4util4FileD1Ev"]
    fn file_d1(this: *mut u8);
    #[link_name = "_ZN5realm4util4File13open_internalESt17basic_string_viewIcSt11char_traitsIcEENS1_10AccessModeENS1_10CreateModeEiPb"]
    fn file_open_internal(this: *mut u8, len: usize, path: *const u8, a: i32, c: i32, flags: i32, success: *mut bool);
    #[link_name = "_ZN5realm4util4File5closeEv"]
    fn file_close(this: *mut u8);
    #[link_name = "_ZN5realm4util4File6resizeEl"]
    fn file_resize(this: *mut u8, size: i64);
    #[link_name = "_ZN5realm4util4File8preallocEl"]
    fn file_prealloc_raw(this: *mut u8, size: i64);
    #[link_name = "_ZNK5realm4util4File8get_sizeEv"]
    fn file_get_size_raw(this: *const u8) -> i64;
    #[link_name = "_ZN5realm4util4File7rw_lockEbb"]
    fn file_rw_lock(this: *mut u8, exclusive: bool, non_blocking: bool) -> bool;
    #[link_name = "_ZN5realm4util4File9rw_unlockEv"]
    fn file_rw_unlock(this: *mut u8);
    #[link_name = "_ZN5realm4util4File4syncEv"]
    fn file_sync(this: *mut u8);
    #[link_name = "_ZN5realm4util4File10try_removeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn file_try_remove(path: *const u8) -> bool;
    #[link_name = "_ZN5realm4util4File6removeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn file_remove(path: *const u8);
    #[link_name = "_ZN5realm4util4File4moveERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES9_"]
    fn file_move(from: *const u8, to: *const u8);
    #[link_name = "_ZN5realm4util12try_make_dirERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn try_make_dir(path: *const u8) -> bool;
    #[link_name = "_ZN5realm4util24try_remove_dir_recursiveERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn try_remove_dir_recursive(path: *const u8) -> bool;
    #[link_name = "_ZN5realm4util4File7MapBaseC2Ev"]
    fn mapbase_c2(this: *mut u8);
    #[link_name = "_ZN5realm4util4File7MapBaseD2Ev"]
    fn mapbase_d2(this: *mut u8);
    #[link_name = "_ZN5realm4util4File7MapBase5unmapEv"]
    fn mapbase_unmap(this: *mut u8);
    #[link_name = "_ZN5realm4util4File7MapBase3mapERKS1_NS1_10AccessModeEmlPNS0_13WriteObserverE"]
    fn mapbase_map(this: *mut u8, file: *const u8, access: i32, size: usize, offset: i64, observer: *mut u8);

    // --- SlabAlloc
    #[link_name = "_ZN5realm9SlabAllocC1Ev"]
    fn slab_c1(this: *mut u8);
    #[link_name = "_ZN5realm9SlabAllocD1Ev"]
    fn slab_d1(this: *mut u8);
    #[link_name = "_ZN5realm9SlabAlloc11attach_fileERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERNS0_6ConfigEPNS_4util13WriteObserverE"]
    fn slab_attach_file(this: *mut u8, path: *const u8, cfg: *mut u8, observer: *mut u8) -> usize;
    #[link_name = "_ZN5realm9SlabAlloc13attach_bufferEPKcm"]
    fn slab_attach_buffer(this: *mut u8, data: *const u8, size: usize) -> usize;
    #[link_name = "_ZN5realm9SlabAlloc21init_in_memory_bufferEv"]
    fn slab_init_in_memory_buffer(this: *mut u8);
    #[link_name = "_ZN5realm9SlabAlloc6detachEb"]
    fn slab_detach(this: *mut u8, keep_file_open: bool);
    #[link_name = "_ZN5realm9SlabAlloc18purge_old_mappingsEmm"]
    fn slab_purge_old_mappings(this: *mut u8, oldest: u64, youngest: u64);
    #[link_name = "_ZN5realm9SlabAlloc23init_mapping_managementEm"]
    fn slab_init_mapping_management(this: *mut u8, version: u64);
    #[link_name = "_ZN5realm9SlabAlloc25reset_free_space_trackingEv"]
    fn slab_reset_free_space_tracking(this: *mut u8);
    #[link_name = "_ZN5realm9SlabAlloc27convert_from_streaming_formEm"]
    fn slab_convert_from_streaming_form(this: *mut u8, top_ref: usize);
    #[link_name = "_ZN5realm9SlabAlloc23align_filesize_for_mmapEmRNS0_6ConfigE"]
    fn slab_align_filesize_for_mmap(this: *mut u8, top_ref: usize, cfg: *mut u8) -> bool;
    #[link_name = "_ZN5realm9SlabAlloc33get_committed_file_format_versionEv"]
    fn slab_get_committed_file_format_version(this: *mut u8) -> i32;
    #[link_name = "_ZN5realm9SlabAlloc8get_fileEv"]
    fn slab_get_file(this: *mut u8) -> *mut u8;

    // --- Group / Transaction
    #[link_name = "_ZN5realm5Group23set_file_format_versionEi"]
    fn group_set_file_format_version(this: *mut u8, v: i32);
    #[link_name = "_ZN5realm5Group26get_history_schema_versionEv"]
    fn group_get_history_schema_version(this: *mut u8) -> i32;
    #[link_name = "_ZN5realm5Group13clear_historyEv"]
    fn group_clear_history(this: *mut u8);
    #[link_name = "_ZN5realm5Group16get_history_sizeERKNS_5ArrayE"]
    fn group_get_history_size(top: *const u8) -> usize;
    #[link_name = "_ZN5realm5Group19get_free_space_sizeERKNS_5ArrayE"]
    fn group_get_free_space_size(top: *const u8) -> usize;
    #[link_name = "_ZN5realm5Group42get_target_file_format_version_for_sessionEii"]
    fn group_get_target_file_format_version_for_session(current: i32, hist_type: i32) -> i32;
    #[link_name = "_ZN5realm5Group28get_version_and_history_infoERKNS_5ArrayERmRiS5_"]
    fn group_get_version_and_history_info(top: *const u8, version: *mut u64, ht: *mut i32, hsv: *mut i32);
    #[link_name = "_ZN5realm5Group23read_only_version_checkERNS_9SlabAllocEmRKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn group_read_only_version_check(alloc: *mut u8, top_ref: usize, path: *const u8);
    #[link_name = "_ZN5realm5Group18validate_top_arrayERKNS_5ArrayERKNS_9SlabAllocESt8optionalImES8_"]
    fn group_validate_top_array(top: *const u8, alloc: *const u8, a: usize, a_set: bool, b: usize, b_set: bool);
    #[link_name = "_ZNK5realm5Group5writeERNS_4util4FileEPKcmRNS0_11TableWriterE"]
    fn group_write_to_file(this: *const u8, file: *mut u8, key: *const u8, version: u64, writer: *mut u8);
    #[link_name = "_ZNK5realm5Group15key2ndx_checkedENS_8TableKeyE"]
    fn group_key2ndx_checked(this: *const u8, key: u32) -> usize;
    #[link_name = "_ZN5realm5Group12do_get_tableEm"]
    fn group_do_get_table(this: *mut u8, ndx: usize) -> *mut u8;
    #[link_name = "_ZN5realm5Table5clearEv"]
    fn table_clear(this: *mut u8);
    #[link_name = "_ZN5realm11TransactionC1ESt10shared_ptrINS_2DBEEPNS_9SlabAllocERNS2_12ReadLockInfoENS2_13TransactStageE"]
    fn transaction_c1(this: *mut u8, db: *mut [*mut u8; 2], alloc: *mut u8, rli: *mut u8, stage: i32);
    #[link_name = "_ZN5realm11Transaction5closeEv"]
    fn transaction_close(this: *mut u8);
    #[link_name = "_ZN5realm11Transaction6commitEv"]
    fn transaction_commit(this: *mut u8) -> u64;
    #[link_name = "_ZN5realm11Transaction20close_read_with_lockEv"]
    fn transaction_close_read_with_lock(this: *mut u8);
    #[link_name = "_ZN5realm11Transaction19upgrade_file_formatEi"]
    fn transaction_upgrade_file_format(this: *mut u8, v: i32);
    #[link_name = "_ZN5realm11Transaction22initialize_replicationEv"]
    fn transaction_initialize_replication(this: *mut u8);
    #[link_name = "_ZN5realm11Transaction12cow_outliersERSt6vectorImSaImEEmm"]
    fn transaction_cow_outliers(this: *mut u8, progress: *mut u8, limit: usize, work_limit: usize);
    #[link_name = "_ZNK5realm11Transaction9replicateEPS0_RNS_11ReplicationE"]
    fn transaction_replicate(this: *const u8, dest: *mut u8, repl: *mut u8);

    // --- Replication
    #[link_name = "_ZN5realm11Replication14prepare_commitEm"]
    fn replication_prepare_commit(this: *mut u8, current: u64) -> u64;
    #[link_name = "_ZN5realm11Replication17history_type_nameEi"]
    fn replication_history_type_name(ht: i32) -> *const u8;

    // --- GroupWriter / GroupCommitter
    #[link_name = "_ZN5realm11GroupWriterC1ERNS_11TransactionENS_9DBOptions10DurabilityEPNS_4util11WriteMarkerE"]
    fn group_writer_c1(this: *mut u8, tr: *mut u8, dura: i32, marker: *mut u8);
    #[link_name = "_ZN5realm11GroupWriterD1Ev"]
    fn group_writer_d1(this: *mut u8);
    #[link_name = "_ZN5realm11GroupWriter18prepare_evacuationEv"]
    fn group_writer_prepare_evacuation(this: *mut u8);
    #[link_name = "_ZN5realm11GroupWriter11write_groupEv"]
    fn group_writer_write_group(this: *mut u8) -> usize;
    #[link_name = "_ZN5realm11GroupWriter28sync_according_to_durabilityEv"]
    fn group_writer_sync_according_to_durability(this: *mut u8);
    #[link_name = "_ZN5realm14GroupCommitterC1ERNS_11TransactionENS_9DBOptions10DurabilityEPNS_4util11WriteMarkerE"]
    fn group_committer_c1(this: *mut u8, tr: *mut u8, dura: i32, marker: *mut u8);
    #[link_name = "_ZN5realm14GroupCommitterD1Ev"]
    fn group_committer_d1(this: *mut u8);
    #[link_name = "_ZN5realm14GroupCommitter6commitEm"]
    fn group_committer_commit(this: *mut u8, top_ref: usize);

    // --- BackupHandler
    #[link_name = "_ZN5realm13BackupHandlerC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKSt6vectorIiSaIiEERKS9_ISt4pairIiiESaISF_EE"]
    fn backup_handler_c1(this: *mut u8, path: *const u8, accepted: *const u8, to_be_deleted: *const u8);
    #[link_name = "_ZNK5realm13BackupHandler24must_restore_from_backupEi"]
    fn backup_must_restore_from_backup(this: *const u8, v: i32) -> bool;
    #[link_name = "_ZNK5realm13BackupHandler23is_accepted_file_formatEi"]
    fn backup_is_accepted_file_format(this: *const u8, v: i32) -> bool;
    #[link_name = "_ZN5realm13BackupHandler19restore_from_backupEv"]
    fn backup_restore_from_backup(this: *mut u8);
    #[link_name = "_ZN5realm13BackupHandler15cleanup_backupsEv"]
    fn backup_cleanup_backups(this: *mut u8);
    #[link_name = "_ZN5realm13BackupHandler22backup_realm_if_neededEii"]
    fn backup_realm_if_needed(this: *mut u8, current: i32, target: i32);

    // --- misc
    #[link_name = "_ZN5realm10millisleepEm"]
    fn millisleep(ms: u64);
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

/// The `RobustMutex` an `InterprocessMutex` points at.
#[inline]
unsafe fn ipc_shared(m: *mut u8) -> *mut u8 {
    *fld::<*mut u8>(m, L::InterprocessMutex_m_shared_part)
}

/// `InterprocessMutex::lock()`: `RobustMutex::lock([]{})`.
pub(crate) unsafe fn ipc_mutex_lock(m: *mut u8) {
    let rm = ipc_shared(m);
    if !crate::thread::robust_mutex_low_level_lock(rm) {
        crate::thread::robust_mutex_mark_as_consistent(rm);
    }
}
/// `InterprocessMutex::unlock()`
pub(crate) unsafe fn ipc_mutex_unlock(m: *mut u8) {
    libc::pthread_mutex_unlock(ipc_shared(m));
}
/// `InterprocessMutex::try_lock()`
unsafe fn ipc_mutex_try_lock(m: *mut u8) -> bool {
    let rm = ipc_shared(m);
    match crate::thread::robust_mutex_try_low_level_lock(rm) {
        0 => false,
        1 => true,
        _ => {
            crate::thread::robust_mutex_mark_as_consistent(rm);
            true
        }
    }
}
/// `InterprocessMutex::set_shared_part(shared, path, name)` (no emulation).
#[inline]
unsafe fn ipc_mutex_set_shared_part(m: *mut u8, shared: *mut u8) {
    *fld::<*mut u8>(m, L::InterprocessMutex_m_shared_part) = shared;
}

/// Unlocks an `InterprocessMutex` held by the current scope
/// (`std::lock_guard<InterprocessMutex>`).
pub(crate) struct IpcUnlock(pub(crate) *mut u8);
impl Drop for IpcUnlock {
    #[inline]
    fn drop(&mut self) {
        unsafe { ipc_mutex_unlock(self.0) }
    }
}
/// `std::lock_guard<InterprocessMutex>`
pub(crate) unsafe fn ipc_lock_guard(m: *mut u8) -> IpcUnlock {
    ipc_mutex_lock(m);
    IpcUnlock(m)
}

// --- Exported names shared.rs uses -----------------------------------------------

pub(crate) use crate::thread::condvar_init_failed;
pub(crate) use crate::thread::mutex_init_as_process_shared;

pub(crate) unsafe fn ipc_condvar_init_shared_part(shared: *mut u8) {
    crate::interprocess_condvar::interprocess_condvar_init_shared_part(shared)
}
pub(crate) unsafe fn mapbase_c1(this: *mut u8) {
    mapbase_c2(this)
}
pub(crate) unsafe fn mapbase_d1(this: *mut u8) {
    mapbase_d2(this)
}
pub(crate) unsafe fn file_get_size(file: *const u8) -> i64 {
    file_get_size_raw(file)
}
pub(crate) unsafe fn file_prealloc(file: *mut u8, size: usize) {
    file_prealloc_raw(file, size as i64)
}
/// `SimulatedFailure::trigger(...)`: compiled out (no
/// `REALM_ENABLE_SIMULATED_FAILURE`).
#[inline(always)]
pub(crate) fn simulated_failure_trigger(_kind: i32) {}
pub(crate) const SF_SHARED_GROUP_GROW_READER_MAPPING: i32 = 0;

// --- std::map<uint64_t, VersionInfo> (TopRefMap) -----------------------------------
//
// An empty map is `{ color 0, parent null, left = right = &header, count 0 }`
// after the comparator; nodes are 80 bytes: the 32-byte node base, the key,
// then `VersionInfo { top_ref, logical_file_size, std::vector reachable_blocks }`.

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn rb_insert_and_rebalance(left: bool, z: *mut u8, p: *mut u8, header: *mut u8);
}

pub(crate) const TOP_REF_MAP_SIZE: usize = 48;

#[inline]
unsafe fn trm_header(m: *mut u8) -> *mut u8 {
    m.add(L::RbTree_header)
}
#[inline]
unsafe fn n_left(n: *mut u8) -> *mut u8 {
    *fld::<*mut u8>(n, L::RbNode_left)
}
#[inline]
unsafe fn n_right(n: *mut u8) -> *mut u8 {
    *fld::<*mut u8>(n, L::RbNode_right)
}
#[inline]
unsafe fn n_key(n: *mut u8) -> u64 {
    *fld::<u64>(n, L::RbNode_value)
}

/// `TopRefMap top_refs;`
pub(crate) unsafe fn top_ref_map_init(m: *mut u8) {
    let h = trm_header(m);
    *fld::<u32>(h, L::RbNode_color) = 0;
    *fld::<*mut u8>(h, L::RbNode_parent) = null_mut();
    *fld::<*mut u8>(h, L::RbNode_left) = h;
    *fld::<*mut u8>(h, L::RbNode_right) = h;
    *fld::<usize>(m, L::RbTree_node_count) = 0;
}
#[inline]
pub(crate) unsafe fn top_ref_map_size(m: *mut u8) -> usize {
    *fld::<usize>(m, L::RbTree_node_count)
}
/// `top_refs.begin()->first`
#[inline]
pub(crate) unsafe fn top_ref_map_first_key(m: *mut u8) -> u64 {
    n_key(*fld::<*mut u8>(trm_header(m), L::RbNode_left))
}
/// `top_refs.emplace(key, VersionInfo{top, size})` (C++17 map::emplace: a
/// `lower_bound`, then `emplace_hint` only when the key is new; one 80-byte
/// node).
pub(crate) unsafe fn top_ref_map_emplace(m: *mut u8, key: u64, top: u64, size: u64) {
    let h = trm_header(m);
    // lower_bound(key)
    let mut x = *fld::<*mut u8>(h, L::RbNode_parent);
    let mut y = h;
    while !x.is_null() {
        if !(n_key(x) < key) {
            y = x;
            x = n_left(x);
        } else {
            x = n_right(x);
        }
    }
    if y != h && !(key < n_key(y)) {
        return; // already present
    }
    let z = operator_new(L::RbNodeVersionInfo_SIZE);
    let v = z.add(L::RbNode_value);
    *fld::<u64>(v, 0) = key;
    *fld::<u64>(v, 8 + L::VersionInfo_top_ref) = top;
    *fld::<u64>(v, 8 + L::VersionInfo_logical_file_size) = size;
    core::ptr::write_bytes(v.add(8 + L::VersionInfo_reachable_blocks), 0, 24);
    // _M_get_insert_unique_pos(key)
    let mut x = *fld::<*mut u8>(h, L::RbNode_parent);
    let mut p = h;
    let mut comp = true;
    while !x.is_null() {
        p = x;
        comp = key < n_key(x);
        x = if comp { n_left(x) } else { n_right(x) };
    }
    let _ = comp;
    let left = p == h || key < n_key(p);
    rb_insert_and_rebalance(left, z, p, h);
    *fld::<usize>(m, L::RbTree_node_count) += 1;
}
unsafe fn top_ref_map_erase_subtree(mut x: *mut u8) {
    while !x.is_null() {
        top_ref_map_erase_subtree(n_right(x));
        let y = n_left(x);
        let vb = x.add(L::RbNode_value + 8 + L::VersionInfo_reachable_blocks);
        let start = *fld::<*mut u8>(vb, 0);
        if !start.is_null() {
            operator_delete(start, *fld::<usize>(vb, 16) - start as usize);
        }
        operator_delete(x, L::RbNodeVersionInfo_SIZE);
        x = y;
    }
}
/// `~TopRefMap()`
pub(crate) unsafe fn top_ref_map_destroy(m: *mut u8) {
    top_ref_map_erase_subtree(*fld::<*mut u8>(trm_header(m), L::RbNode_parent));
}
/// `dst = std::move(src)` where both use `std::allocator` (`_M_move_assign`):
/// `dst` is cleared, then takes `src`'s nodes; `src` is left empty.
pub(crate) unsafe fn top_ref_map_move_assign(dst: *mut u8, src: *mut u8) {
    top_ref_map_destroy(dst);
    top_ref_map_init(dst);
    let sh = trm_header(src);
    let root = *fld::<*mut u8>(sh, L::RbNode_parent);
    if !root.is_null() {
        let dh = trm_header(dst);
        *fld::<u32>(dh, L::RbNode_color) = *fld::<u32>(sh, L::RbNode_color);
        *fld::<*mut u8>(dh, L::RbNode_parent) = root;
        *fld::<*mut u8>(dh, L::RbNode_left) = *fld::<*mut u8>(sh, L::RbNode_left);
        *fld::<*mut u8>(dh, L::RbNode_right) = *fld::<*mut u8>(sh, L::RbNode_right);
        *fld::<*mut u8>(root, L::RbNode_parent) = dh;
        *fld::<usize>(dst, L::RbTree_node_count) = *fld::<usize>(src, L::RbTree_node_count);
        top_ref_map_init(src);
    }
}

// ---------------------------------------------------------------------------
// Logging (`m_logger->log(...)`)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Printable {
    kind: i32,
    _pad: u32,
    a: u64,
    b: u64,
}
const _: () = assert!(core::mem::size_of::<Printable>() == L::Printable_SIZE);

pub(crate) fn p_uint(v: u64) -> Printable {
    Printable { kind: L::Printable_Type_Uint, _pad: 0, a: v, b: 0 }
}
pub(crate) fn p_int(v: i64) -> Printable {
    Printable { kind: L::Printable_Type_Int, _pad: 0, a: v as u64, b: 0 }
}
/// `Printable` of kind `Callback`: `f(os, data)` prints the value.
pub(crate) fn p_callback(data: *const u8, f: unsafe extern "C-unwind" fn(*mut u8, *const u8)) -> Printable {
    Printable { kind: L::Printable_Type_Callback, _pad: 0, a: data as u64, b: f as usize as u64 }
}
pub(crate) fn p_bytes(s: &[u8]) -> Printable {
    Printable { kind: L::Printable_Type_String, _pad: 0, a: s.len() as u64, b: s.as_ptr() as u64 }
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

/// `throw BadVersion(version)`
pub(crate) unsafe fn throw_bad_version(version: u64) -> ! {
    crate::exceptions::throw_db_bad_version(version)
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
pub(crate) unsafe fn read_lock_check(rl: *const u8) {
    let top = *fld::<u64>(rl, L::RLI_m_top_ref);
    let size = *fld::<u64>(rl, L::RLI_m_file_size);
    if top & 7 == 0 && top < size {
        return;
    }
    let values = [
        p_uint(*fld::<u64>(rl, L::RLI_m_version)),
        p_uint(*fld::<u64>(rl, L::RLI_m_reader_idx)),
        p_uint(top),
        p_uint(size),
    ];
    let mut list = [values.as_ptr() as usize, values.len()];
    crate::terminate::terminate_with_info(
        c"Assertion failed: (m_top_ref & 7) == 0 && m_top_ref < m_file_size".as_ptr().cast(),
        DB_HPP.as_ptr(),
        476,
        c"(m_version, m_reader_idx, m_top_ref, m_file_size)".as_ptr().cast(),
        &mut list,
    )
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
#[inline]
pub(crate) unsafe fn db_info(db: *const u8) -> *mut u8 {
    *fld::<*mut u8>(db, L::DB_m_info)
}
#[inline]
pub(crate) unsafe fn db_vm(db: *const u8) -> *mut u8 {
    *fld::<*mut u8>(db, L::DB_m_version_manager)
}
#[inline]
pub(crate) unsafe fn db_fake_read_lock(db: *const u8) -> *mut u8 {
    *fld::<*mut u8>(db, L::DB_m_fake_read_lock_if_immutable)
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
    !db_fake_read_lock(db).is_null() || !db_info(db).is_null()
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

// --- SharedInfo field access -------------------------------------------------------

#[inline]
pub(crate) unsafe fn si_atomic_u32(info: *mut u8, off: usize) -> &'static AtomicU32 {
    &*(info.add(off) as *const AtomicU32)
}
#[inline]
pub(crate) unsafe fn si_atomic_u64(info: *mut u8, off: usize) -> &'static AtomicU64 {
    &*(info.add(off) as *const AtomicU64)
}
#[inline]
pub(crate) unsafe fn si_durability(info: *mut u8) -> i32 {
    *fld::<u16>(info, SI_DURABILITY) as i32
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

const HISTORY_SET_OLDEST_BOUND_VERSION: usize = 0x28;
const HISTORY_SET_GROUP: usize = 0x40;
const HISTORY_NO_PENDING_LOCAL_CHANGES: usize = 0x38;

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
    let hist = f(repl);
    if !hist.is_null() {
        let g: unsafe extern "C-unwind" fn(*mut u8, *mut u8, bool) = core::mem::transmute(vfn(hist, HISTORY_SET_GROUP));
        g(hist, group, history_updated);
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
pub(crate) unsafe fn history_set_oldest_bound_version(hist: *mut u8, v: u64) {
    let f: unsafe extern "C-unwind" fn(*mut u8, u64) = core::mem::transmute(vfn(hist, HISTORY_SET_OLDEST_BOUND_VERSION));
    f(hist, v)
}
/// `bool History::no_pending_local_changes(version_type) const` (header
/// inline virtual; db.o was its first definer in the archive).
#[export_name = "_ZNK5realm5_impl7History24no_pending_local_changesEm"]
pub extern "C" fn history_default_no_pending_local_changes(_this: *const u8, _v: u64) -> bool {
    true
}
pub(crate) unsafe fn history_no_pending_local_changes(hist: *mut u8, v: u64) -> bool {
    let f: unsafe extern "C-unwind" fn(*mut u8, u64) -> bool =
        core::mem::transmute(vfn(hist, HISTORY_NO_PENDING_LOCAL_CHANGES));
    f(hist, v)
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

/// A `std::shared_ptr<T>` local: `[ptr, control block]`, released with the scope.
pub(crate) struct SharedPtr(pub(crate) [*mut u8; 2]);
impl SharedPtr {
    pub(crate) fn null() -> Self {
        SharedPtr([null_mut(); 2])
    }
    #[inline]
    pub(crate) fn get(&self) -> *mut u8 {
        self.0[0]
    }
    pub(crate) unsafe fn reset(&mut self) {
        let cb = self.0[1];
        self.0 = [null_mut(); 2];
        if !cb.is_null() {
            sp_release(cb);
        }
    }
}
impl Drop for SharedPtr {
    fn drop(&mut self) {
        unsafe { self.reset() }
    }
}

/// `shared_from_this()`: a new owner of the DB (`enable_shared_from_this`'s
/// weak_ptr at DB+0); throws `bad_weak_ptr` if it has expired.
pub(crate) unsafe fn db_shared_from_this(db: *mut u8) -> SharedPtr {
    let cb = *fld::<*mut u8>(db, 8);
    if cb.is_null() || !sp_add_ref_lock(cb) {
        throw_bad_weak_ptr();
    }
    SharedPtr([*fld::<*mut u8>(db, 0), cb])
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
pub(crate) unsafe fn make_transaction_ref(db: &mut SharedPtr, alloc: *mut u8, rl: *mut u8, stage: i32) -> SharedPtr {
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
        let mut arg = SharedPtr(db.0);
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
    SharedPtr([t, cb])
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
    let next_ticket = si_atomic_u32(info, SI_NEXT_TICKET).load(Ordering::Relaxed);
    let next_served = si_atomic_u32(info, SI_NEXT_SERVED).load(Ordering::Relaxed);
    next_ticket > next_served.wrapping_add(1)
}

/// `uint_fast64_t DB::get_number_of_versions()`
#[export_name = "_ZN5realm2DB22get_number_of_versionsEv"]
pub unsafe extern "C" fn db_get_number_of_versions(this: *mut u8) -> u64 {
    if !db_fake_read_lock(this).is_null() {
        return 1;
    }
    si_atomic_u64(db_info(this), SI_NUMBER_OF_VERSIONS).load(Ordering::SeqCst)
}

/// `VersionID DB::get_version_id_of_latest_snapshot()`
#[export_name = "_ZN5realm2DB33get_version_id_of_latest_snapshotEv"]
pub unsafe extern "C-unwind" fn db_get_version_id_of_latest_snapshot(this: *mut u8) -> VersionId {
    let fake = db_fake_read_lock(this);
    if !fake.is_null() {
        return VersionId { version: *fld::<u64>(fake, L::RLI_m_version), index: 0 };
    }
    let (version, index) = vm_get_version_id_of_latest_snapshot(db_vm(this));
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
    while *rv == *fld::<u64>(db_info(this), SI_LATEST_VERSION_NUMBER)
        && *fld::<bool>(this, L::DB_m_wait_for_change_enabled)
    {
        crate::interprocess_condvar::interprocess_condvar_wait(this.add(L::DB_m_new_commit_available), cm, null());
    }
    *rv != *fld::<u64>(db_info(this), SI_LATEST_VERSION_NUMBER)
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
    if *fld::<u8>(info, SI_SYNC_AGENT_PRESENT) != 0 {
        return false;
    }
    *fld::<u8>(info, SI_SYNC_AGENT_PRESENT) = 1;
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
    *fld::<u8>(db_info(this), SI_SYNC_AGENT_PRESENT) = 0;
    *fld::<bool>(this, L::DB_m_is_sync_agent) = false;
}

/// `void DB::add_commit_listener(CommitListener*)`: `push_back`.
#[export_name = "_ZN5realm2DB19add_commit_listenerEPNS0_14CommitListenerE"]
pub unsafe extern "C-unwind" fn db_add_commit_listener(this: *mut u8, listener: *mut u8) {
    let _g = StdLock::new(this.add(L::DB_m_commit_listener_mutex));
    vec_ptr_push_back(this.add(L::DB_m_commit_listeners), listener);
}

/// `void DB::remove_commit_listener(CommitListener*)`: erase-remove.
#[export_name = "_ZN5realm2DB22remove_commit_listenerEPNS0_14CommitListenerE"]
pub unsafe extern "C-unwind" fn db_remove_commit_listener(this: *mut u8, listener: *mut u8) {
    let _g = StdLock::new(this.add(L::DB_m_commit_listener_mutex));
    let v = this.add(L::DB_m_commit_listeners);
    let start = *fld::<*mut *mut u8>(v, 0);
    let finish = *fld::<*mut *mut u8>(v, 8);
    let n = finish.offset_from(start) as usize;
    let mut out = 0usize;
    for i in 0..n {
        let p = *start.add(i);
        if p != listener {
            *start.add(out) = p;
            out += 1;
        }
    }
    *fld::<*mut *mut u8>(v, 8) = start.add(out);
}

/// `std::vector<T*>::push_back(p)` (libstdc++ `_M_realloc_insert` growth).
unsafe fn vec_ptr_push_back(v: *mut u8, p: *mut u8) {
    let start = *fld::<*mut *mut u8>(v, 0);
    let finish = *fld::<*mut *mut u8>(v, 8);
    let eos = *fld::<*mut *mut u8>(v, 16);
    if finish != eos {
        *finish = p;
        *fld::<*mut *mut u8>(v, 8) = finish.add(1);
        return;
    }
    let size = finish.offset_from(start) as usize;
    let max = (isize::MAX as usize) / 8;
    if size == max {
        throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
    }
    let mut len = size + core::cmp::max(size, 1);
    if len < size || len > max {
        len = max;
    }
    let new_start = operator_new(len * 8) as *mut *mut u8;
    *new_start.add(size) = p;
    if size != 0 {
        core::ptr::copy(start, new_start, size);
    }
    if !start.is_null() {
        operator_delete(start.cast(), eos as usize - start as usize);
    }
    *fld::<*mut *mut u8>(v, 0) = new_start;
    *fld::<*mut *mut u8>(v, 8) = new_start.add(size + 1);
    *fld::<*mut *mut u8>(v, 16) = new_start.add(len);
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
        if file_try_remove(s.ptr()) && !did_delete.is_null() {
            *did_delete = true;
        }
        s.destroy();
    }
    {
        let mut s = core_file(base_path, CORE_NOTE);
        file_try_remove(s.ptr());
        s.destroy();
    }
    {
        let mut s = core_file(base_path, CORE_LOG);
        file_try_remove(s.ptr());
        s.destroy();
    }
    {
        let mut s = core_file(base_path, CORE_MANAGEMENT);
        try_remove_dir_recursive(s.ptr());
        s.destroy();
    }
    if delete_lockfile {
        let mut s = core_file(base_path, CORE_LOCK);
        file_try_remove(s.ptr());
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
            unsafe { file_c1(p) };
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
    file_open_internal(file, path.len(), path.as_ptr(), access, create, flags, null_mut());
}
/// `File::try_rw_lock_exclusive()` (inline): `rw_lock(true, true)`.
pub(crate) unsafe fn file_try_rw_lock_exclusive(file: *mut u8) -> bool {
    file_rw_lock(file, true, true)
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
            unsafe { file_close(self.0) }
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

// silence unused warnings for helpers only some configurations use
#[allow(dead_code)]
fn _unused() {
    let _ = s_len;
    let _ = s_ptr;
    let _ = s_copy_assign;
}
