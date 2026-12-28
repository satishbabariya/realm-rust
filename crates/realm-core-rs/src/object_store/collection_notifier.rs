//! `object-store/impl/collection_notifier.cpp`: the base of every collection
//! notifier (callbacks, key-path filters, related tables, delivery),
//! `NotifierPackage` and `NotifierRunLogger`, plus the inline members and
//! template instantiations this object file was the only one to define
//! (`DeepChangeChecker`'s move constructor and destructor, the
//! `UniqueFunction` wrappers of the change checkers, `CollectionChangeSet::
//! empty`, `NotificationCallback`'s constructor and destructor).
//!
//! Layout of `CollectionNotifier` (0x228 bytes): vptr; `m_logger` 0x8;
//! `m_description` 0x18; `m_run_time_point` 0x38; `m_change` 0x40 (a
//! `CollectionChangeBuilder`); `m_did_modify_callbacks` 0x130;
//! `m_callback_mutex` 0x138; `m_realm_mutex` 0x160; `m_realm` 0x188;
//! `m_is_alive` 0x198; `m_transaction` 0x1a0; `m_related_tables` 0x1b0;
//! `m_has_run` 0x1c8; `m_has_delivered_root_deletion_event` 0x1c9;
//! `m_key_path_array` 0x1d0; `m_all_callbacks_filtered` 0x1e8;
//! `m_any_callbacks_filtered` 0x1e9; `m_callbacks` 0x1f0; `m_have_callbacks`
//! 0x208; `m_callback_index` 0x210; `m_callback_count` 0x218; `m_next_token`
//! 0x220.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::sync::atomic::{AtomicBool, Ordering};

use super::collection_change_builder::{
    builder_assign_empty, builder_copy_construct, builder_default, builder_move_assign, builder_move_construct, ccb_finalize,
    ccb_merge, ccs_destroy, ccs_empty,
};
use super::hashtable as ht;
use super::index_set::{index_set_count, index_set_for_each_range, Set as IndexSet};
use super::list_notifier::{vslot, Lock};
use super::object::{sp_copy, sp_copy_assign, sp_destroy, sp_move_assign, OnUnwind, VersionId};
use super::object_changeset::{modifications_contains, VecColKey};
use super::object_notifier::{init_object_change_set, TablesMap};
use super::schema::vector_push;
use crate::cxx::{operator_delete, operator_new, CxxObj, StdStringObj};
use crate::db::{logger_category, logger_do_log, p_bytes, p_int, p_string, p_uint, sp_add_ref, sp_release, would_log, Printable};
use crate::serializer::s_bytes;
use crate::table_ref::{const_table_ref_deref, TableRefRepr};
use crate::to_string::{ostream_insert, ostream_insert_ulong, ostream_put, ostringstream_ctor, OSTRINGSTREAM_WORDS};
use crate::unicode::std_string_dispose;
use crate::object_store::deep_change_checker::{
    ckpcc_call_export as ckpcc_call, dcc_call, find_related_tables_export as find_related_tables,
    okpcc_call_export as okpcc_call,
};
use crate::object_store::shared_realm::{
    is_in_transaction as realm_is_in_transaction, transaction as realm_transaction,
    transaction_ref as realm_transaction_ref, verify_thread as realm_verify_thread,
};
use crate::transaction::duplicate as transaction_duplicate;
use crate::object_store::shared_realm::coordinator::wake_up_notifier_worker;
use crate::object_store::shared_realm::coordinator::notify::package_notifiers;

core::arch::global_asm!(include_str!("collection_notifier_rtti.s"), options(att_syntax));

// ---- CollectionNotifier members ----
const CN_SIZE: usize = 0x228;
const LOGGER: usize = 0x8;
const DESCRIPTION: usize = 0x18;
const RUN_TIME: usize = 0x38;
const CHANGE: usize = 0x40;
const DID_MODIFY: usize = 0x130;
const CALLBACK_MUTEX: usize = 0x138;
const REALM_MUTEX: usize = 0x160;
const REALM: usize = 0x188;
const IS_ALIVE: usize = 0x198;
const TRANSACTION: usize = 0x1a0;
const RELATED: usize = 0x1b0;
const HAS_RUN: usize = 0x1c8;
const ROOT_DELIVERED: usize = 0x1c9;
const KPA: usize = 0x1d0;
const ALL_FILTERED: usize = 0x1e8;
const ANY_FILTERED: usize = 0x1e9;
const CALLBACKS: usize = 0x1f0;
const HAVE_CALLBACKS: usize = 0x208;
const CALLBACK_INDEX: usize = 0x210;
const CALLBACK_COUNT: usize = 0x218;
const NEXT_TOKEN: usize = 0x220;

// ---- virtual slots (offsets from the vptr) ----
const VS_REATTACH: usize = 0x20;
const VS_DO_PREPARE_HANDOVER: usize = 0x28;
const VS_DO_ADD_REQUIRED_CHANGE_INFO: usize = 0x30;
const VS_PREPARE_TO_DELIVER: usize = 0x38;

// ---- CollectionChangeSet / CollectionChangeBuilder ----
const BUILDER_SIZE: usize = 0xf0;
const CCS_INSERTIONS: usize = 0x18;
const CCS_MODIFICATIONS: usize = 0x30;
const CCS_ROOT_WAS_DELETED: usize = 0x78;
const CCS_WAS_CLEARED: usize = 0x79;

// ---- NotificationCallback (0x220 bytes) ----
const NC_SIZE: usize = 0x220;
const NC_FN: usize = 0;
const NC_ACCUMULATED: usize = 0x10;
const NC_DELIVER: usize = 0x100;
const NC_KPA: usize = 0x1f0;
const NC_KPA_ENGAGED: usize = 0x208;
const NC_TOKEN: usize = 0x210;
const NC_INITIAL_DELIVERED: usize = 0x218;
const NC_SKIP_NEXT: usize = 0x219;
const NC_MAX: usize = 0x3c3c_3c3c_3c3c_3c;

// ---- DeepChangeChecker (0xf0 bytes) and its UniqueFunction wrapper ----
const DCC_SIZE: usize = 0xf0;
const DCC_VEC_A: usize = 0x20;
const DCC_VEC_B: usize = 0x38;
const DCC_RELATED: usize = 0x50;
const DCC_NOT_MODIFIED: usize = 0x58;
const DCC_PATH: usize = 0x90;
const WRAPPER_SIZE: usize = 0xf8;
const LAMBDA_SIZE: usize = 0x10;
const PAIR_LAMBDA_SIZE: usize = 0x1e8;

// ---- TransactionChangeInfo / Transaction / DB ----
const TCI_TABLES: usize = 0x18;
const TCI_SCHEMA_CHANGED: usize = 0x50;
const TR_VERSION: usize = 0x220;
const TR_INDEX: usize = 0x228;
const TR_DB: usize = 0x200;
const DB_LOGGER: usize = 0x370;
const REALM_COORDINATOR: usize = 0x10;

/// `DeepChangeChecker::RelatedTable`: the table key and a `vector<ColKey>`.
const RELATED_SIZE: usize = 0x20;
const KEY_PATH_SIZE: usize = 24;
const KEY_PATH_MAX: usize = 0x555_5555_5555_5555;

const LEVEL_TRACE: i32 = 1;
const LEVEL_DEBUG: i32 = 2;
const NPOS: usize = usize::MAX;
const EPERM: i32 = 1;

extern "C" {
    #[link_name = "_ZTVN5realm5_impl18CollectionNotifierE"]
    static CN_VTABLE: [usize; 10];
    #[link_name = "_ZTVN5realm4util14UniqueFunctionIFbNS_6ObjKeyEEE12SpecificImplINS_5_impl17DeepChangeCheckerEEE"]
    static VT_DCC: [usize; 5];
    #[link_name = "_ZTVN5realm4util14UniqueFunctionIFbNS_6ObjKeyEEE12SpecificImplINS_5_impl30CollectionKeyPathChangeCheckerEEE"]
    static VT_CKPCC: [usize; 5];
    #[link_name = "_ZTVN5realm4util14UniqueFunctionIFSt6vectorINS_6ColKeyESaIS3_EENS_6ObjKeyEEE12SpecificImplINS_5_impl26ObjectKeyPathChangeCheckerEEE"]
    static VT_OKPCC: [usize; 5];
    static realm_rs_cn_vt_l1: [usize; 5];
    static realm_rs_cn_vt_l2: [usize; 5];
    static realm_rs_cn_vt_l3: [usize; 5];

    fn pthread_mutex_lock(m: *mut u8) -> i32;
    fn pthread_mutex_unlock(m: *mut u8) -> i32;
    #[link_name = "_ZNSt6chrono3_V212steady_clock3nowEv"]
    fn steady_clock_now() -> i64;
}

#[allow(improper_ctypes, clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZSt20__throw_system_errori"]
    fn throw_system_error(e: i32) -> !;
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;

    #[link_name = "_ZNSt7__cxx1119basic_ostringstreamIcSt11char_traitsIcESaIcEED1Ev"]
    fn ostringstream_dtor(this: *mut u8);
    #[link_name = "_ZNKRSt7__cxx1115basic_stringbufIcSt11char_traitsIcESaIcEE3strEv"]
    fn stringbuf_str(ret: *mut u8, sb: *const u8) -> *mut u8;
}

#[inline]
/// The address of the field at byte offset `off` of `p`. Computing it is
/// safe; dereferencing it needs `p` to point to a live object with that field.
fn f<T>(p: *const u8, off: usize) -> *mut T {
    p.wrapping_add(off) as *mut T
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// A `std::vector`'s begin / end / capacity at `v`.
///
/// # Safety
///
/// `v` points to a valid `std::vector`.
#[inline]
unsafe fn vb(v: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<*mut u8>(v, 0)
    }
}
/// # Safety
///
/// `v` points to a valid `std::vector`.
#[inline]
unsafe fn ve(v: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<*mut u8>(v, 8)
    }
}
/// # Safety
///
/// `v` points to a valid `std::vector`.
#[inline]
unsafe fn vc(v: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<*mut u8>(v, 16)
    }
}
/// `~vector()` of a trivially destructible element type.
///
/// # Safety
///
/// `v` points to a valid `std::vector`. Its elements are destroyed; it is not used again.
#[inline]
unsafe fn vec_free(v: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let b = vb(v);
        if !b.is_null() {
            operator_delete(b, vc(v) as usize - b as usize);
        }
    }
}

/// `~KeyPathArray()`: every key path, then the outer buffer.
///
/// # Safety
///
/// `v` points to a valid `KeyPathArray`, not used again.
unsafe fn key_paths_destroy(v: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut p = vb(v);
        while p != ve(v) {
            vec_free(p);
            p = p.add(KEY_PATH_SIZE);
        }
        vec_free(v);
    }
}

/// `std::optional<KeyPathArray>` move assignment.
///
/// # Safety
///
/// `dst` and `src` point to valid `std::optional<KeyPathArray>`s; `src` is moved from.
unsafe fn opt_key_paths_move_assign(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let d_engaged = *f::<bool>(dst, 24);
        let s_engaged = *f::<bool>(src, 24);
        if d_engaged {
            if s_engaged {
                let mut old = [0usize; 3];
                core::ptr::copy_nonoverlapping(dst as *const usize, old.as_mut_ptr(), 3);
                core::ptr::copy_nonoverlapping(src as *const usize, dst as *mut usize, 3);
                core::ptr::write_bytes(src, 0, 24);
                key_paths_destroy(old.as_ptr().cast());
            } else {
                *f::<bool>(dst, 24) = false;
                key_paths_destroy(dst);
            }
        } else if s_engaged {
            core::ptr::copy_nonoverlapping(src as *const usize, dst as *mut usize, 3);
            core::ptr::write_bytes(src, 0, 24);
            *f::<bool>(dst, 24) = true;
        }
    }
}

/// `Printable(StringData(sv))`: a null pointer prints as `<null>`.
///
/// # Safety
///
/// `ptr` is null, or points to `len` bytes readable while the `Printable` is used.
unsafe fn p_sv<'a>(len: usize, ptr: *const u8) -> Printable<'a> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if ptr.is_null() {
            p_bytes(b"<null>")
        } else {
            p_bytes(core::slice::from_raw_parts(ptr, len))
        }
    }
}

#[inline]
fn notification() -> *const u8 {
    (&raw const crate::logger::CAT_NOTIFICATION).cast::<u8>()
}

/// # Safety
///
/// `p` points to a live `std::atomic<bool>` that outlives `'a`.
#[inline]
unsafe fn atomic_bool<'a>(p: *mut u8) -> &'a AtomicBool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        &*(p as *const AtomicBool)
    }
}

/// `std::unique_lock<std::mutex>` (`util::CheckedUniqueLock`): unlocked on
/// drop if still owned.
#[repr(C)]
struct UniqueLock {
    m: *mut u8,
    owns: bool,
}
impl UniqueLock {
    /// # Safety
    ///
    /// `m` points to a live `std::mutex`.
    unsafe fn new(m: *mut u8) -> UniqueLock {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let e = pthread_mutex_lock(m);
            if e != 0 {
                throw_system_error(e);
            }
            UniqueLock { m, owns: true }
        }
    }
    /// `unique_lock::unlock()`
    ///
    /// # Safety
    ///
    /// `self.m` is null or the live mutex the lock was made for.
    unsafe fn unlock(&mut self) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            if !self.owns {
                throw_system_error(EPERM);
            }
            if !self.m.is_null() {
                pthread_mutex_unlock(self.m);
                self.owns = false;
            }
        }
    }
    /// `unique_lock::lock()`
    ///
    /// # Safety
    ///
    /// `self.m` is null or the live mutex the lock was made for.
    unsafe fn lock(&mut self) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            if self.m.is_null() {
                throw_system_error(EPERM);
            }
            let e = pthread_mutex_lock(self.m);
            if e != 0 {
                throw_system_error(e);
            }
            self.owns = true;
        }
    }
}
impl Drop for UniqueLock {
    fn drop(&mut self) {
        if self.owns {
            // SAFETY: the guard is armed only while it owns what it releases.
            unsafe {
                pthread_mutex_unlock(self.m);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// NotificationCallback
// ---------------------------------------------------------------------------

/// `NotificationCallback()`
///
/// # Safety
///
/// `p` is storage for a `NotificationCallback`.
unsafe fn nc_default(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::write_bytes(p.add(NC_FN), 0, 16);
        builder_default(p.add(NC_ACCUMULATED));
        builder_default(p.add(NC_DELIVER));
        core::ptr::write_bytes(p.add(NC_KPA), 0, 24);
        *f::<bool>(p, NC_KPA_ENGAGED) = false;
        *f::<u64>(p, NC_TOKEN) = 0;
        *f::<u16>(p, NC_INITIAL_DELIVERED) = 0;
    }
}

/// `~NotificationCallback()`: members in reverse order.
///
/// # Safety
///
/// `p` points to a constructed `NotificationCallback`, not used again.
unsafe fn nc_destroy(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if *f::<bool>(p, NC_KPA_ENGAGED) {
            *f::<bool>(p, NC_KPA_ENGAGED) = false;
            key_paths_destroy(p.add(NC_KPA));
        }
        ccs_destroy(p.add(NC_DELIVER));
        ccs_destroy(p.add(NC_ACCUMULATED));
        sp_destroy(f(p, NC_FN));
    }
}

/// The implicit move constructor into uninitialized storage.
///
/// # Safety
///
/// `dst` is storage for a `NotificationCallback`; `src` points to a constructed one, moved from.
unsafe fn nc_move_construct(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::copy_nonoverlapping(src.add(NC_FN), dst.add(NC_FN), 16);
        core::ptr::write_bytes(src.add(NC_FN), 0, 16);
        builder_move_construct(dst.add(NC_ACCUMULATED), src.add(NC_ACCUMULATED));
        builder_move_construct(dst.add(NC_DELIVER), src.add(NC_DELIVER));
        *f::<bool>(dst, NC_KPA_ENGAGED) = false;
        if *f::<bool>(src, NC_KPA_ENGAGED) {
            core::ptr::copy_nonoverlapping(src.add(NC_KPA), dst.add(NC_KPA), 24);
            core::ptr::write_bytes(src.add(NC_KPA), 0, 24);
            *f::<bool>(dst, NC_KPA_ENGAGED) = true;
        }
        *f::<u64>(dst, NC_TOKEN) = *f::<u64>(src, NC_TOKEN);
        *f::<u16>(dst, NC_INITIAL_DELIVERED) = *f::<u16>(src, NC_INITIAL_DELIVERED);
    }
}

/// The implicit move assignment.
///
/// # Safety
///
/// `dst` and `src` point to constructed `NotificationCallback`s; `src` is moved from.
unsafe fn nc_move_assign(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_move_assign(f(dst, NC_FN), f(src, NC_FN));
        builder_move_assign(dst.add(NC_ACCUMULATED), src.add(NC_ACCUMULATED));
        builder_move_assign(dst.add(NC_DELIVER), src.add(NC_DELIVER));
        opt_key_paths_move_assign(dst.add(NC_KPA), src.add(NC_KPA));
        *f::<u64>(dst, NC_TOKEN) = *f::<u64>(src, NC_TOKEN);
        *f::<u16>(dst, NC_INITIAL_DELIVERED) = *f::<u16>(src, NC_INITIAL_DELIVERED);
    }
}

/// `NotificationCallback::NotificationCallback()`
///
/// # Safety
///
/// `this` is storage for a `NotificationCallback`.
#[export_name = "_ZN5realm5_impl20NotificationCallbackC2Ev"]
pub unsafe extern "C-unwind" fn notification_callback_ctor(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        nc_default(this)
    }
}
/// # Safety
///
/// `this` is storage for a `NotificationCallback`.
#[export_name = "_ZN5realm5_impl20NotificationCallbackC1Ev"]
pub unsafe extern "C-unwind" fn notification_callback_ctor_c1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        nc_default(this)
    }
}

/// `NotificationCallback::~NotificationCallback()`
///
/// # Safety
///
/// `this` points to a constructed `NotificationCallback`, not used again.
#[export_name = "_ZN5realm5_impl20NotificationCallbackD2Ev"]
pub unsafe extern "C-unwind" fn notification_callback_dtor(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        nc_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a constructed `NotificationCallback`, not used again.
#[export_name = "_ZN5realm5_impl20NotificationCallbackD1Ev"]
pub unsafe extern "C-unwind" fn notification_callback_dtor_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        nc_destroy(this)
    }
}

/// A `NotificationCallback` temporary on the stack, destroyed when dropped.
#[repr(C, align(8))]
struct NcTemp([u8; NC_SIZE]);
impl NcTemp {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}

/// A `CollectionChangeBuilder` buffer on the stack.
#[repr(C, align(8))]
struct BuilderBuf([u8; BUILDER_SIZE]);
impl BuilderBuf {
    fn new() -> Self {
        BuilderBuf([0; BUILDER_SIZE])
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}

/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[inline]
unsafe fn callbacks_begin(this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vb(this.add(CALLBACKS))
    }
}
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[inline]
unsafe fn callbacks_end(this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ve(this.add(CALLBACKS))
    }
}

/// `all_have_filters(m_callbacks)`: true when no callback has a key-path
/// filter (`all_of(... !cb.key_path_array)`).
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
unsafe fn all_have_filters(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut p = callbacks_begin(this);
        let e = callbacks_end(this);
        while p != e {
            if *f::<bool>(p, NC_KPA_ENGAGED) {
                return false;
            }
            p = p.add(NC_SIZE);
        }
        true
    }
}

/// `find_if(m_callbacks, token)`: `end()` when absent.
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
unsafe fn find_token(this: *const u8, token: u64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut p = callbacks_begin(this);
        let e = callbacks_end(this);
        while p != e && *f::<u64>(p, NC_TOKEN) != token {
            p = p.add(NC_SIZE);
        }
        p
    }
}

// ---------------------------------------------------------------------------
// DeepChangeChecker and the UniqueFunction wrappers
// ---------------------------------------------------------------------------

/// The `unordered_map<TableKey, unordered_set<ObjKey>>` of a
/// `DeepChangeChecker`: 0x50-byte nodes, the set at 0x10, the hash at 0x48.
pub(super) struct NotModifiedMap;
impl ht::Kind for NotModifiedMap {
    const NODE_SIZE: usize = 0x50;
    const KEY32: bool = true;
    /// # Safety
    ///
    /// `n` is a node of this map with a constructed value (`ht::Kind`'s contract).
    unsafe fn destroy_value(n: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            ht::destroy::<ht::Set>(n.add(0x10));
        }
    }
}

/// `DeepChangeChecker::~DeepChangeChecker()` (also that of the key-path
/// checkers, which add no members).
///
/// # Safety
///
/// `this` points to a constructed `DeepChangeChecker`, not used again.
unsafe fn dcc_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ht::destroy::<NotModifiedMap>(this.add(DCC_NOT_MODIFIED));
        vec_free(this.add(DCC_VEC_B));
        vec_free(this.add(DCC_VEC_A));
    }
}

/// `DeepChangeChecker::DeepChangeChecker(DeepChangeChecker&&)`
///
/// # Safety
///
/// `this` is storage for a `DeepChangeChecker`; `src` points to a constructed one, moved from.
unsafe fn dcc_move_construct(this: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::copy_nonoverlapping(src, this, DCC_VEC_A);
        core::ptr::copy_nonoverlapping(src.add(DCC_VEC_A), this.add(DCC_VEC_A), 48);
        core::ptr::write_bytes(src.add(DCC_VEC_A), 0, 48);
        *f::<usize>(this, DCC_RELATED) = *f::<usize>(src, DCC_RELATED);
        ht::move_construct::<NotModifiedMap>(this.add(DCC_NOT_MODIFIED), src.add(DCC_NOT_MODIFIED));
        core::ptr::copy_nonoverlapping(src.add(DCC_PATH), this.add(DCC_PATH), DCC_SIZE - DCC_PATH);
    }
}

/// # Safety
///
/// `this` is storage for a `DeepChangeChecker`; `src` points to a constructed one, moved from.
#[export_name = "_ZN5realm5_impl17DeepChangeCheckerC2EOS1_"]
pub unsafe extern "C-unwind" fn deep_change_checker_move(this: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dcc_move_construct(this, src)
    }
}
/// # Safety
///
/// `this` is storage for a `DeepChangeChecker`; `src` points to a constructed one, moved from.
#[export_name = "_ZN5realm5_impl17DeepChangeCheckerC1EOS1_"]
pub unsafe extern "C-unwind" fn deep_change_checker_move_c1(this: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dcc_move_construct(this, src)
    }
}
/// # Safety
///
/// `this` points to a constructed `DeepChangeChecker`, not used again.
#[export_name = "_ZN5realm5_impl17DeepChangeCheckerD2Ev"]
pub unsafe extern "C-unwind" fn deep_change_checker_dtor(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dcc_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a constructed `DeepChangeChecker`, not used again.
#[export_name = "_ZN5realm5_impl17DeepChangeCheckerD1Ev"]
pub unsafe extern "C-unwind" fn deep_change_checker_dtor_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dcc_destroy(this)
    }
}

/// `std::_Hashtable<ObjKey, ...>::~_Hashtable()` (`unordered_set<ObjKey>`).
///
/// # Safety
///
/// `this` points to a constructed `ObjKeySet`, not used again.
#[export_name = "_ZNSt10_HashtableIN5realm6ObjKeyES1_SaIS1_ENSt8__detail9_IdentityESt8equal_toIS1_ESt4hashIS1_ENS3_18_Mod_range_hashingENS3_20_Default_ranged_hashENS3_20_Prime_rehash_policyENS3_17_Hashtable_traitsILb1ELb1ELb1EEEED2Ev"]
pub unsafe extern "C-unwind" fn obj_key_set_dtor(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ht::destroy::<ht::Set>(this)
    }
}
/// # Safety
///
/// `this` points to a constructed `ObjKeySet`, not used again.
#[export_name = "_ZNSt10_HashtableIN5realm6ObjKeyES1_SaIS1_ENSt8__detail9_IdentityESt8equal_toIS1_ESt4hashIS1_ENS3_18_Mod_range_hashingENS3_20_Default_ranged_hashENS3_20_Prime_rehash_policyENS3_17_Hashtable_traitsILb1ELb1ELb1EEEED1Ev"]
pub unsafe extern "C-unwind" fn obj_key_set_dtor_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ht::destroy::<ht::Set>(this)
    }
}

/// `std::vector<CollectionChangeSet::Move>::~vector()`
///
/// # Safety
///
/// `this` points to a constructed `std::vector<Move>`, not used again.
#[export_name = "_ZNSt6vectorIN5realm19CollectionChangeSet4MoveESaIS2_EED2Ev"]
pub unsafe extern "C-unwind" fn moves_dtor(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vec_free(this)
    }
}
/// # Safety
///
/// `this` points to a constructed `std::vector<Move>`, not used again.
#[export_name = "_ZNSt6vectorIN5realm19CollectionChangeSet4MoveESaIS2_EED1Ev"]
pub unsafe extern "C-unwind" fn moves_dtor_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vec_free(this)
    }
}

/// `CollectionChangeSet::empty() const`
///
/// # Safety
///
/// `this` points to a live `CollectionChangeSet`.
#[export_name = "_ZNK5realm19CollectionChangeSet5emptyEv"]
pub unsafe extern "C-unwind" fn collection_change_set_empty(this: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ccs_empty(this)
    }
}

/// # Safety
///
/// `p` points to storage for an object of the class whose vtable is `vt`.
#[inline]
unsafe fn set_vptr(p: *mut u8, vt: *const [usize; 5]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *(p as *mut *const usize) = vt.cast::<usize>().add(2);
    }
}

/// `new SpecificImpl<Checker>(std::move(checker))`
///
/// # Safety
///
/// `vt` is the `SpecificImpl` vtable for the checker; `checker` points to a constructed checker, moved from.
unsafe fn wrap_checker(vt: *const [usize; 5], checker: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = operator_new(WRAPPER_SIZE);
        set_vptr(p, vt);
        dcc_move_construct(p.add(8), checker);
        p
    }
}

macro_rules! checker_wrapper {
    ($vt:ident, $d1:literal, $d2:literal, $d0:literal, $n1:ident, $n2:ident, $n0:ident) => {
        /// # Safety
        /// `this` points to a constructed checker `SpecificImpl`, not used
        /// again.
        #[export_name = $d2]
        pub unsafe extern "C-unwind" fn $n2(this: *mut u8) {
            // SAFETY: the caller guarantees `this`; the checker is at +8.
            unsafe {
                set_vptr(this, &raw const $vt);
                dcc_destroy(this.add(8));
            }
        }
        /// # Safety
        /// As the D2 destructor.
        #[export_name = $d1]
        pub unsafe extern "C-unwind" fn $n1(this: *mut u8) {
            // SAFETY: same contract.
            unsafe { $n2(this) }
        }
        /// # Safety
        /// `this` points to a heap checker `SpecificImpl`, not used again.
        #[export_name = $d0]
        pub unsafe extern "C-unwind" fn $n0(this: *mut u8) {
            // SAFETY: the caller guarantees `this`; `WRAPPER_SIZE` is its size.
            unsafe {
                $n2(this);
                operator_delete(this, WRAPPER_SIZE);
            }
        }
    };
}

checker_wrapper!(
    VT_DCC,
    "_ZN5realm4util14UniqueFunctionIFbNS_6ObjKeyEEE12SpecificImplINS_5_impl17DeepChangeCheckerEED1Ev",
    "_ZN5realm4util14UniqueFunctionIFbNS_6ObjKeyEEE12SpecificImplINS_5_impl17DeepChangeCheckerEED2Ev",
    "_ZN5realm4util14UniqueFunctionIFbNS_6ObjKeyEEE12SpecificImplINS_5_impl17DeepChangeCheckerEED0Ev",
    dcc_impl_d1,
    dcc_impl_d2,
    dcc_impl_d0
);
checker_wrapper!(
    VT_CKPCC,
    "_ZN5realm4util14UniqueFunctionIFbNS_6ObjKeyEEE12SpecificImplINS_5_impl30CollectionKeyPathChangeCheckerEED1Ev",
    "_ZN5realm4util14UniqueFunctionIFbNS_6ObjKeyEEE12SpecificImplINS_5_impl30CollectionKeyPathChangeCheckerEED2Ev",
    "_ZN5realm4util14UniqueFunctionIFbNS_6ObjKeyEEE12SpecificImplINS_5_impl30CollectionKeyPathChangeCheckerEED0Ev",
    ckpcc_impl_d1,
    ckpcc_impl_d2,
    ckpcc_impl_d0
);
checker_wrapper!(
    VT_OKPCC,
    "_ZN5realm4util14UniqueFunctionIFSt6vectorINS_6ColKeyESaIS3_EENS_6ObjKeyEEE12SpecificImplINS_5_impl26ObjectKeyPathChangeCheckerEED1Ev",
    "_ZN5realm4util14UniqueFunctionIFSt6vectorINS_6ColKeyESaIS3_EENS_6ObjKeyEEE12SpecificImplINS_5_impl26ObjectKeyPathChangeCheckerEED2Ev",
    "_ZN5realm4util14UniqueFunctionIFSt6vectorINS_6ColKeyESaIS3_EENS_6ObjKeyEEE12SpecificImplINS_5_impl26ObjectKeyPathChangeCheckerEED0Ev",
    okpcc_impl_d1,
    okpcc_impl_d2,
    okpcc_impl_d0
);

/// # Safety
///
/// `this` points to a constructed checker `SpecificImpl`; `key` points to a live `ObjKey`.
#[export_name = "_ZN5realm4util14UniqueFunctionIFbNS_6ObjKeyEEE12SpecificImplINS_5_impl17DeepChangeCheckerEE4callEOS2_"]
pub unsafe extern "C-unwind" fn dcc_impl_call(this: *mut u8, key: *mut i64) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dcc_call(this.add(8), *key)
    }
}
/// # Safety
///
/// `this` points to a constructed checker `SpecificImpl`; `key` points to a live `ObjKey`.
#[export_name = "_ZN5realm4util14UniqueFunctionIFbNS_6ObjKeyEEE12SpecificImplINS_5_impl30CollectionKeyPathChangeCheckerEE4callEOS2_"]
pub unsafe extern "C-unwind" fn ckpcc_impl_call(this: *mut u8, key: *mut i64) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ckpcc_call(this.add(8), *key)
    }
}
/// # Safety
///
/// `ret` is storage for a `std::vector<ColKey>`. `this` points to a constructed checker `SpecificImpl`; `key` points to a live `ObjKey`.
#[export_name = "_ZN5realm4util14UniqueFunctionIFSt6vectorINS_6ColKeyESaIS3_EENS_6ObjKeyEEE12SpecificImplINS_5_impl26ObjectKeyPathChangeCheckerEE4callEOS6_"]
pub unsafe extern "C-unwind" fn okpcc_impl_call(ret: *mut u8, this: *mut u8, key: *mut i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        okpcc_call(ret, this.add(8), *key)
    }
}

// The lambdas of `get_modification_checker` (vtables in the .s file).

/// `[](ObjKey) { return false; }` and `[&](ObjKey)`: nothing to destroy.
#[no_mangle]
pub extern "C-unwind" fn realm_rs_cn_l1_d1(_this: *mut u8) {}
/// # Safety
///
/// `this` points to a heap lambda `SpecificImpl`, not used again.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_cn_l1_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        operator_delete(this, LAMBDA_SIZE)
    }
}
#[no_mangle]
pub extern "C-unwind" fn realm_rs_cn_l1_call(_this: *mut u8, _key: *mut i64) -> bool {
    false
}
/// `object_change_set.modifications_contains(object_key, {})`
///
/// # Safety
///
/// `this` points to a constructed lambda `SpecificImpl`; `key` points to a live `ObjKey`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_cn_l2_call(this: *mut u8, key: *mut i64) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let ocs = *f::<*mut u8>(this, 8);
        let none: VecColKey = core::mem::zeroed();
        modifications_contains(ocs, *key as u64, &none)
    }
}
/// `key_path_checker(object_key) || deep_change_checker(object_key)`
///
/// # Safety
///
/// `this` points to a constructed lambda `SpecificImpl`; `key` points to a live `ObjKey`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_cn_l3_call(this: *mut u8, key: *mut i64) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let k = *key;
        ckpcc_call(this.add(8), k) || dcc_call(this.add(8 + DCC_SIZE), k)
    }
}
/// # Safety
///
/// `this` points to a constructed lambda `SpecificImpl`, not used again.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_cn_l3_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_vptr(this, &raw const realm_rs_cn_vt_l3);
        dcc_destroy(this.add(8 + DCC_SIZE));
        dcc_destroy(this.add(8));
    }
}
/// # Safety
///
/// `this` points to a heap lambda `SpecificImpl`, not used again.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_cn_l3_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        realm_rs_cn_l3_d1(this);
        operator_delete(this, PAIR_LAMBDA_SIZE)
    }
}

/// A checker built in a stack buffer: destroyed when dropped.
#[repr(C, align(8))]
struct CheckerBuf([u8; DCC_SIZE]);

// ---------------------------------------------------------------------------
// CollectionNotifier
// ---------------------------------------------------------------------------

/// `any_related_table_was_modified`'s lambda: the table is in
/// `info.tables` with modifications or insertions.
///
/// # Safety
///
/// `info` points to a live `TransactionChangeInfo`; `related` to a live `RelatedTable`.
unsafe fn related_table_modified(info: *const u8, related: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = ht::find::<TablesMap>(info.add(TCI_TABLES), *(related as *const u32) as u64);
        // The ObjectChangeSet is at 0x10: insertions' and modifications' sizes.
        !n.is_null() && (*f::<usize>(n, 0x98) != 0 || *f::<usize>(n, 0x60) != 0)
    }
}

/// The first related table that was modified, or the end.
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`. `info` points to a live `TransactionChangeInfo`.
unsafe fn first_modified_related(this: *const u8, info: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut p = vb(this.add(RELATED));
        let e = ve(this.add(RELATED));
        while p != e && !related_table_modified(info, p) {
            p = p.add(RELATED_SIZE);
        }
        p
    }
}

/// `bool any_related_table_was_modified(TransactionChangeInfo const&) const noexcept`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`. `info` points to a live `TransactionChangeInfo`.
#[export_name = "_ZNK5realm5_impl18CollectionNotifier30any_related_table_was_modifiedERKNS0_21TransactionChangeInfoE"]
pub unsafe extern "C-unwind" fn any_related_table_was_modified(this: *const u8, info: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        first_modified_related(this, info) != ve(this.add(RELATED))
    }
}

/// `UniqueFunction<bool(ObjKey)> get_modification_checker(info, ConstTableRef root_table)`
///
/// # Safety
///
/// `ret` is storage for a `UniqueFunction`. `this` points to a live `CollectionNotifier`. `info` points to a live `TransactionChangeInfo`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier24get_modification_checkerERKNS0_21TransactionChangeInfoENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn get_modification_checker(
    ret: *mut *mut u8,
    this: *mut u8,
    info: *const u8,
    root_table: TableRefRepr,
) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = root_table;
        if *f::<bool>(info, TCI_SCHEMA_CHANGED) {
            let _lock = Lock::new(this.add(CALLBACK_MUTEX));
            update_related_tables(this, const_table_ref_deref(&t));
        }

        let related = this.add(RELATED);
        let kpa = this.add(KPA);
        if first_modified_related(this, info) == ve(related) {
            let p = operator_new(LAMBDA_SIZE);
            set_vptr(p, &raw const realm_rs_cn_vt_l1);
            *ret = p;
            return ret;
        }

        let all = *f::<bool>(this, ALL_FILTERED);
        if ve(related) as usize - vb(related) as usize == RELATED_SIZE && !all {
            let key = *(vb(related) as *const u32);
            let n = ht::find::<TablesMap>(info.add(TCI_TABLES), key as u64);
            let p = operator_new(LAMBDA_SIZE);
            set_vptr(p, &raw const realm_rs_cn_vt_l2);
            *f::<*mut u8>(p, 8) = n.wrapping_add(0x10);
            *ret = p;
            return ret;
        }

        if all {
            let mut a = CheckerBuf([0; DCC_SIZE]);
            let ap = a.0.as_mut_ptr();
            crate::object_store::deep_change_checker::ckpcc_c1(ap, info, const_table_ref_deref(&t), related, kpa, 1);
            let _ga = OnUnwind(|| dcc_destroy(ap));
            *ret = wrap_checker(&raw const VT_CKPCC, ap);
            return ret;
        }
        if *f::<bool>(this, ANY_FILTERED) {
            let mut a = CheckerBuf([0; DCC_SIZE]);
            let ap = a.0.as_mut_ptr();
            crate::object_store::deep_change_checker::ckpcc_c1(ap, info, const_table_ref_deref(&t), related, kpa, 0);
            let _ga = OnUnwind(|| dcc_destroy(ap));
            let mut b = CheckerBuf([0; DCC_SIZE]);
            let bp = b.0.as_mut_ptr();
            crate::object_store::deep_change_checker::dcc_c1(bp, info, const_table_ref_deref(&t), related, kpa, u32::from(*f::<bool>(this, ALL_FILTERED)));
            let _gb = OnUnwind(|| dcc_destroy(bp));
            // The lambda temporary: both checkers moved in.
            let mut c0 = CheckerBuf([0; DCC_SIZE]);
            let c0p = c0.0.as_mut_ptr();
            dcc_move_construct(c0p, ap);
            let _gc0 = OnUnwind(|| dcc_destroy(c0p));
            let mut c1 = CheckerBuf([0; DCC_SIZE]);
            let c1p = c1.0.as_mut_ptr();
            dcc_move_construct(c1p, bp);
            let _gc1 = OnUnwind(|| dcc_destroy(c1p));
            let p = operator_new(PAIR_LAMBDA_SIZE);
            set_vptr(p, &raw const realm_rs_cn_vt_l3);
            dcc_move_construct(p.add(8), c0p);
            dcc_move_construct(p.add(8 + DCC_SIZE), c1p);
            *ret = p;
            return ret;
        }
        let mut a = CheckerBuf([0; DCC_SIZE]);
        let ap = a.0.as_mut_ptr();
        crate::object_store::deep_change_checker::dcc_c1(ap, info, const_table_ref_deref(&t), related, kpa, 0);
        let _ga = OnUnwind(|| dcc_destroy(ap));
        *ret = wrap_checker(&raw const VT_DCC, ap);
        ret
    }
}

/// `UniqueFunction<std::vector<ColKey>(ObjKey)> get_object_modification_checker(info, root_table)`
///
/// # Safety
///
/// `ret` is storage for a `UniqueFunction`. `this` points to a live `CollectionNotifier`. `info` points to a live `TransactionChangeInfo`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier31get_object_modification_checkerERKNS0_21TransactionChangeInfoENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn get_object_modification_checker(
    ret: *mut *mut u8,
    this: *mut u8,
    info: *const u8,
    root_table: TableRefRepr,
) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = root_table;
        let all = *f::<bool>(this, ALL_FILTERED);
        let mut a = CheckerBuf([0; DCC_SIZE]);
        let ap = a.0.as_mut_ptr();
        crate::object_store::deep_change_checker::okpcc_c1(ap, info, const_table_ref_deref(&t), this.add(RELATED), this.add(KPA), u32::from(all));
        let _ga = OnUnwind(|| dcc_destroy(ap));
        *ret = wrap_checker(&raw const VT_OKPCC, ap);
        ret
    }
}

/// `void recalculate_key_path_array()`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier26recalculate_key_path_arrayEv"]
pub unsafe extern "C-unwind" fn recalculate_key_path_array(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<bool>(this, ALL_FILTERED) = true;
        *f::<bool>(this, ANY_FILTERED) = false;
        // m_key_path_array.clear()
        let kpa = this.add(KPA);
        let b = vb(kpa);
        let mut p = b;
        while p != ve(kpa) {
            vec_free(p);
            p = p.add(KEY_PATH_SIZE);
        }
        *f::<*mut u8>(kpa, 8) = b;

        let mut cb = callbacks_begin(this);
        let e = callbacks_end(this);
        while cb != e {
            if !*f::<bool>(cb, NC_KPA_ENGAGED) {
                *f::<bool>(this, ALL_FILTERED) = false;
            } else {
                *f::<bool>(this, ANY_FILTERED) = true;
                let paths = cb.add(NC_KPA);
                let mut kp = vb(paths);
                let ke = ve(paths);
                while kp != ke {
                    let src = kp;
                    vector_push(kpa, KEY_PATH_SIZE, &[], KEY_PATH_MAX, c"vector::_M_realloc_insert", &mut |dst: *mut u8| {
                        // std::vector<std::pair<TableKey, ColKey>>(const vector&)
                        core::ptr::write_bytes(dst, 0, 24);
                        let bytes = ve(src) as usize - vb(src) as usize;
                        let nb = if bytes != 0 { operator_new(bytes) } else { core::ptr::null_mut() };
                        *f::<*mut u8>(dst, 0) = nb;
                        *f::<*mut u8>(dst, 8) = nb;
                        *f::<*mut u8>(dst, 16) = nb.wrapping_add(bytes);
                        if bytes != 0 {
                            core::ptr::copy_nonoverlapping(vb(src), nb, bytes);
                        }
                        *f::<*mut u8>(dst, 8) = nb.add(bytes);
                    });
                    kp = kp.add(KEY_PATH_SIZE);
                }
            }
            cb = cb.add(NC_SIZE);
        }
    }
}

/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZNK5realm5_impl18CollectionNotifier22any_callbacks_filteredEv"]
pub unsafe extern "C-unwind" fn any_callbacks_filtered(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<bool>(this, ANY_FILTERED)
    }
}
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZNK5realm5_impl18CollectionNotifier22all_callbacks_filteredEv"]
pub unsafe extern "C-unwind" fn all_callbacks_filtered(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<bool>(this, ALL_FILTERED)
    }
}

/// `CollectionNotifier(std::shared_ptr<Realm> realm)`
///
/// # Safety
///
/// `this` is storage for a `CollectionNotifier`; `realm` points to a live `shared_ptr<Realm>`, moved from.
unsafe fn construct(this: *mut u8, realm: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *(this as *mut *const usize) = (&raw const CN_VTABLE).cast::<usize>().add(2);
        core::ptr::write_bytes(this.add(LOGGER), 0, 16);
        // m_description: an empty short string.
        *f::<*mut u8>(this, DESCRIPTION) = this.add(DESCRIPTION + 16);
        *f::<usize>(this, DESCRIPTION + 8) = 0;
        *this.add(DESCRIPTION + 16) = 0;
        *f::<i64>(this, RUN_TIME) = 0;
        builder_default(this.add(CHANGE));
        core::ptr::write_bytes(this.add(CALLBACK_MUTEX), 0, REALM - CALLBACK_MUTEX);
        *f::<[usize; 2]>(this, REALM) = *realm;
        *realm = [0, 0];
        *f::<bool>(this, DID_MODIFY) = true;
        *f::<bool>(this, IS_ALIVE) = true;
        {
            let guard = OnUnwind(|| {
                sp_destroy(f(this, REALM));
                ccs_destroy(this.add(CHANGE));
                std_string_dispose(this.add(DESCRIPTION));
                sp_destroy(f(this, LOGGER));
            });
            realm_transaction_ref(f(this, TRANSACTION), *f::<*mut u8>(this, REALM));
            core::mem::forget(guard);
        }
        core::ptr::write_bytes(this.add(RELATED), 0, HAS_RUN - RELATED);
        *f::<u16>(this, HAS_RUN) = 0;
        core::ptr::write_bytes(this.add(KPA), 0, 24);
        *f::<u16>(this, ALL_FILTERED) = 0;
        core::ptr::write_bytes(this.add(CALLBACKS), 0, 24);
        *f::<bool>(this, HAVE_CALLBACKS) = false;
        *f::<usize>(this, CALLBACK_INDEX) = NPOS;
        *f::<usize>(this, CALLBACK_COUNT) = NPOS;
        *f::<u64>(this, NEXT_TOKEN) = 0;

        // if (auto logger = m_transaction->get_logger()) ...
        let db = *f::<*mut u8>(*f::<*mut u8>(this, TRANSACTION), TR_DB);
        let mut logger = [0usize; 2];
        sp_copy(&mut logger, f(db, DB_LOGGER));
        let lp = logger[0] as *mut u8;
        if !lp.is_null() && would_log(lp, notification(), LEVEL_DEBUG) {
            sp_copy_assign(f(this, LOGGER), &logger);
        }
        sp_destroy(&mut logger);
    }
}

/// # Safety
///
/// `this` is storage for a `CollectionNotifier`; `realm` points to a live `shared_ptr<Realm>`, moved from.
#[export_name = "_ZN5realm5_impl18CollectionNotifierC2ESt10shared_ptrINS_5RealmEE"]
pub unsafe extern "C-unwind" fn collection_notifier_ctor(this: *mut u8, realm: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        construct(this, realm)
    }
}
/// # Safety
///
/// `this` is storage for a `CollectionNotifier`; `realm` points to a live `shared_ptr<Realm>`, moved from.
#[export_name = "_ZN5realm5_impl18CollectionNotifierC1ESt10shared_ptrINS_5RealmEE"]
pub unsafe extern "C-unwind" fn collection_notifier_ctor_c1(this: *mut u8, realm: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        construct(this, realm)
    }
}

/// `~CollectionNotifier()`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`. It is not used again.
unsafe fn destruct(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *(this as *mut *const usize) = (&raw const CN_VTABLE).cast::<usize>().add(2);
        collection_notifier_unregister(this);
        let logger = *f::<*mut u8>(this, LOGGER);
        if !logger.is_null() && would_log(logger, notification(), LEVEL_DEBUG) {
            logger_do_log(logger, notification(), LEVEL_DEBUG, c"Notifier %1 gone", &[p_string(this.add(DESCRIPTION))]);
        }
        let cbs = this.add(CALLBACKS);
        let mut p = vb(cbs);
        while p != ve(cbs) {
            nc_destroy(p);
            p = p.add(NC_SIZE);
        }
        vec_free(cbs);
        key_paths_destroy(this.add(KPA));
        let related = this.add(RELATED);
        let mut r = vb(related);
        while r != ve(related) {
            vec_free(r.add(8));
            r = r.add(RELATED_SIZE);
        }
        vec_free(related);
        sp_destroy(f(this, TRANSACTION));
        sp_destroy(f(this, REALM));
        ccs_destroy(this.add(CHANGE));
        std_string_dispose(this.add(DESCRIPTION));
        sp_destroy(f(this, LOGGER));
    }
}

/// # Safety
///
/// `this` points to a live `CollectionNotifier`. It is not used again.
#[export_name = "_ZN5realm5_impl18CollectionNotifierD2Ev"]
pub unsafe extern "C-unwind" fn collection_notifier_dtor(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        destruct(this)
    }
}
/// # Safety
///
/// `this` points to a live `CollectionNotifier`. It is not used again.
#[export_name = "_ZN5realm5_impl18CollectionNotifierD1Ev"]
pub unsafe extern "C-unwind" fn collection_notifier_dtor_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        destruct(this)
    }
}
/// # Safety
///
/// `this` points to a heap `CollectionNotifier`, not used again.
#[export_name = "_ZN5realm5_impl18CollectionNotifierD0Ev"]
pub unsafe extern "C-unwind" fn collection_notifier_dtor_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        destruct(this);
        operator_delete(this, CN_SIZE);
    }
}

/// `VersionID version() const noexcept`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZNK5realm5_impl18CollectionNotifier7versionEv"]
pub(super) unsafe extern "C-unwind" fn collection_notifier_version(this: *const u8) -> VersionId {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let tr = *f::<*const u8>(this, TRANSACTION);
        VersionId { version: *f::<u64>(tr, TR_VERSION), index: *f::<u64>(tr, TR_INDEX) }
    }
}

/// `void release_data() noexcept`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier12release_dataEv"]
pub unsafe extern "C-unwind" fn collection_notifier_release_data(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let c = *f::<usize>(this, TRANSACTION + 8);
        *f::<[usize; 2]>(this, TRANSACTION) = [0, 0];
        if c != 0 {
            sp_release(c as *mut u8);
        }
    }
}

/// `uint64_t add_callback(CollectionChangeCallback, std::optional<KeyPathArray>)`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`. `callback` points to a live `CollectionChangeCallback`, moved from. `key_path_array` points to a valid `std::optional<KeyPathArray>`, moved from.
#[export_name = "_ZN5realm5_impl18CollectionNotifier12add_callbackENS_24CollectionChangeCallbackESt8optionalISt6vectorIS4_ISt4pairINS_8TableKeyENS_6ColKeyEESaIS8_EESaISA_EEE"]
pub unsafe extern "C-unwind" fn collection_notifier_add_callback(this: *mut u8, callback: *mut u8, key_path_array: *mut u8) -> u64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        realm_verify_thread(*f::<*const u8>(this, REALM));
        let lock = Lock::new(this.add(CALLBACK_MUTEX));
        if !*f::<bool>(key_path_array, 24) || all_have_filters(this) {
            *f::<bool>(this, DID_MODIFY) = true;
        }
        let token = *f::<u64>(this, NEXT_TOKEN);
        *f::<u64>(this, NEXT_TOKEN) = token.wrapping_add(1);

        // {std::move(callback), {}, {}, std::move(key_path_array), token, false, false}
        let mut tmp = NcTemp([0; NC_SIZE]);
        let tp = tmp.ptr();
        core::ptr::copy_nonoverlapping(callback, tp.add(NC_FN), 16);
        core::ptr::write_bytes(callback, 0, 16);
        builder_default(tp.add(NC_ACCUMULATED));
        builder_default(tp.add(NC_DELIVER));
        *f::<bool>(tp, NC_KPA_ENGAGED) = false;
        if *f::<bool>(key_path_array, 24) {
            core::ptr::copy_nonoverlapping(key_path_array, tp.add(NC_KPA), 24);
            core::ptr::write_bytes(key_path_array, 0, 24);
            *f::<bool>(tp, NC_KPA_ENGAGED) = true;
        }
        *f::<u64>(tp, NC_TOKEN) = token;
        *f::<u16>(tp, NC_INITIAL_DELIVERED) = 0;
        {
            let _destroy_tmp = OnUnwind(|| nc_destroy(tp));
            callbacks_push(this, tp);
        }

        if *f::<usize>(this, CALLBACK_INDEX) == NPOS {
            let realm = *f::<*mut u8>(this, REALM);
            wake_up_notifier_worker(*f::<*mut u8>(realm, REALM_COORDINATOR));
            atomic_bool(this.add(HAVE_CALLBACKS)).store(true, Ordering::SeqCst);
        }
        drop(lock);
        token
    }
}

/// `m_callbacks.push_back(std::move(*tmp))`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`. `tmp` points to a constructed `NotificationCallback`, moved from.
unsafe fn callbacks_push(this: *mut u8, tmp: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = this.add(CALLBACKS);
        let e = ve(v);
        if e != vc(v) {
            nc_move_construct(e, tmp);
            *f::<*mut u8>(v, 8) = e.add(NC_SIZE);
            return;
        }
        let ob = vb(v);
        let size = (e as usize - ob as usize) / NC_SIZE;
        if size == NC_MAX {
            throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
        }
        let grown = size + size.max(1);
        let len = if grown < size || grown > NC_MAX { NC_MAX } else { grown };
        let nb = operator_new(len * NC_SIZE);
        nc_move_construct(nb.add(size * NC_SIZE), tmp);
        for i in 0..size {
            nc_move_construct(nb.add(i * NC_SIZE), ob.add(i * NC_SIZE));
            nc_destroy(ob.add(i * NC_SIZE));
        }
        if !ob.is_null() {
            operator_delete(ob, vc(v) as usize - ob as usize);
        }
        *f::<*mut u8>(v, 0) = nb;
        *f::<*mut u8>(v, 8) = nb.add((size + 1) * NC_SIZE);
        *f::<*mut u8>(v, 16) = nb.add(len * NC_SIZE);
    }
}

/// `void remove_callback(uint64_t token)`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier15remove_callbackEm"]
pub unsafe extern "C-unwind" fn collection_notifier_remove_callback(this: *mut u8, token: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut old = NcTemp([0; NC_SIZE]);
        let op = old.ptr();
        nc_default(op);
        let _destroy_old = OnUnwind(|| nc_destroy(op));
        let lock = Lock::new(this.add(CALLBACK_MUTEX));
        let it = find_token(this, token);
        if it == callbacks_end(this) {
            return;
        }
        let idx = (it as usize - callbacks_begin(this) as usize) / NC_SIZE;
        let ci = *f::<usize>(this, CALLBACK_INDEX);
        if ci != NPOS && ci >= idx {
            *f::<usize>(this, CALLBACK_INDEX) = ci.wrapping_sub(1);
        }
        *f::<usize>(this, CALLBACK_COUNT) = f::<usize>(this, CALLBACK_COUNT).read().wrapping_sub(1);

        nc_move_assign(op, it);
        // m_callbacks.erase(it)
        let mut p = it;
        let e = callbacks_end(this);
        while p.add(NC_SIZE) != e {
            nc_move_assign(p, p.add(NC_SIZE));
            p = p.add(NC_SIZE);
        }
        let last = e.sub(NC_SIZE);
        *f::<*mut u8>(this, CALLBACKS + 8) = last;
        nc_destroy(last);

        if !*f::<bool>(op, NC_KPA_ENGAGED) || all_have_filters(this) {
            *f::<bool>(this, DID_MODIFY) = true;
        }
        atomic_bool(this.add(HAVE_CALLBACKS)).store(callbacks_begin(this) != callbacks_end(this), Ordering::SeqCst);
        drop(lock);
    }
}

/// `void suppress_next_notification(uint64_t token)`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier26suppress_next_notificationEm"]
pub unsafe extern "C-unwind" fn collection_notifier_suppress_next_notification(this: *mut u8, token: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        {
            let _lock = Lock::new(this.add(REALM_MUTEX));
            let realm = *f::<*const u8>(this, REALM);
            realm_verify_thread(realm);
            if !realm_is_in_transaction(realm) {
                crate::db::throw_wrong_transaction_state(
                    b"Suppressing the notification from a write transaction must be done from inside the write transaction.",
                );
            }
        }
        let _lock = Lock::new(this.add(CALLBACK_MUTEX));
        let it = find_token(this, token);
        if it != callbacks_end(this) {
            *f::<bool>(it, NC_SKIP_NEXT) = true;
        }
    }
}

/// `std::vector<NotificationCallback>::iterator find_callback(uint64_t token)`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier13find_callbackEm"]
pub unsafe extern "C-unwind" fn collection_notifier_find_callback(this: *mut u8, token: u64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        find_token(this, token)
    }
}

/// `void unregister() noexcept`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier10unregisterEv"]
pub unsafe extern "C-unwind" fn collection_notifier_unregister(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        {
            let _lock = Lock::new(this.add(REALM_MUTEX));
            let c = *f::<usize>(this, REALM + 8);
            *f::<[usize; 2]>(this, REALM) = [0, 0];
            if c != 0 {
                sp_release(c as *mut u8);
            }
        }
        atomic_bool(this.add(IS_ALIVE)).store(false, Ordering::Release);
    }
}

/// `bool is_alive() const noexcept`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZNK5realm5_impl18CollectionNotifier8is_aliveEv"]
pub unsafe extern "C-unwind" fn collection_notifier_is_alive(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        atomic_bool(this.add(IS_ALIVE) as *mut u8).load(Ordering::Acquire)
    }
}

/// `std::unique_lock<std::mutex> lock_target()`
///
/// # Safety
///
/// `ret` is storage for a `unique_lock`. `this` points to a live `CollectionNotifier`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier11lock_targetEv"]
pub unsafe extern "C-unwind" fn collection_notifier_lock_target(ret: *mut u8, this: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let m = this.add(REALM_MUTEX);
        *f::<*mut u8>(ret, 0) = m;
        *f::<bool>(ret, 8) = false;
        let e = pthread_mutex_lock(m);
        if e != 0 {
            throw_system_error(e);
        }
        *f::<bool>(ret, 8) = true;
        ret
    }
}

/// `void add_required_change_info(TransactionChangeInfo& info)`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`. `info` points to a live `TransactionChangeInfo`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier24add_required_change_infoERNS0_21TransactionChangeInfoE"]
pub unsafe extern "C-unwind" fn collection_notifier_add_required_change_info(this: *mut u8, info: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let g: unsafe extern "C-unwind" fn(*mut u8, *mut u8) -> bool =
            core::mem::transmute(vslot(this, VS_DO_ADD_REQUIRED_CHANGE_INFO));
        let related = this.add(RELATED);
        if !g(this, info) || vb(related) == ve(related) {
            return;
        }
        let tables = info.add(TCI_TABLES);
        ht::reserve::<TablesMap>(tables, (ve(related) as usize - vb(related) as usize) / RELATED_SIZE);
        let mut r = vb(related);
        while r != ve(related) {
            ht::map_index::<TablesMap>(tables, *(r as *const u32) as u64, init_object_change_set);
            r = r.add(RELATED_SIZE);
        }
    }
}

/// `void update_related_tables(Table const& table)`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`. `table` points to a live `Table`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier21update_related_tablesERKNS_5TableE"]
pub unsafe extern "C-unwind" fn update_related_tables(this: *mut u8, table: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let related = this.add(RELATED);
        let b = vb(related);
        let mut r = b;
        while r != ve(related) {
            vec_free(r.add(8));
            r = r.add(RELATED_SIZE);
        }
        *f::<*mut u8>(related, 8) = b;
        recalculate_key_path_array(this);
        find_related_tables(related, table, this.add(KPA));
        *f::<bool>(this, DID_MODIFY) = false;
    }
}

/// `void prepare_handover()`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier16prepare_handoverEv"]
pub unsafe extern "C-unwind" fn collection_notifier_prepare_handover(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let g: unsafe extern "C-unwind" fn(*mut u8, *mut u8) = core::mem::transmute(vslot(this, VS_DO_PREPARE_HANDOVER));
        g(this, *f::<*mut u8>(this, TRANSACTION));
        {
            let mut tmp = BuilderBuf::new();
            let tp = tmp.ptr();
            builder_move_construct(tp, this.add(CHANGE));
            let _destroy = OnUnwind(|| ccs_destroy(tp));
            collection_notifier_add_changes(this, tp);
        }
        builder_assign_empty(this.add(CHANGE));
        *f::<bool>(this, HAS_RUN) = true;
        let _lock = Lock::new(this.add(CALLBACK_MUTEX));
        *f::<i64>(this, RUN_TIME) = steady_clock_now();
    }
}

/// `void add_changes(CollectionChangeBuilder change)`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`. `change` points to a constructed `CollectionChangeBuilder`, moved from.
#[export_name = "_ZN5realm5_impl18CollectionNotifier11add_changesENS0_23CollectionChangeBuilderE"]
pub unsafe extern "C-unwind" fn collection_notifier_add_changes(this: *mut u8, change: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = Lock::new(this.add(CALLBACK_MUTEX));
        let mut cb = callbacks_begin(this);
        let e = callbacks_end(this);
        while cb != e {
            if *f::<bool>(cb, NC_SKIP_NEXT) {
                *f::<bool>(cb, NC_SKIP_NEXT) = false;
            } else if cb == callbacks_end(this).sub(NC_SIZE) {
                ccb_merge(cb.add(NC_ACCUMULATED), change);
            } else {
                let mut tmp = BuilderBuf::new();
                let tp = tmp.ptr();
                builder_copy_construct(tp, change);
                let _destroy = OnUnwind(|| ccs_destroy(tp));
                ccb_merge(cb.add(NC_ACCUMULATED), tp);
            }
            cb = cb.add(NC_SIZE);
        }
    }
}

/// `bool package_for_delivery()`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier20package_for_deliveryEv"]
pub unsafe extern "C-unwind" fn collection_notifier_package_for_delivery(this: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let g: unsafe extern "C-unwind" fn(*mut u8) -> bool = core::mem::transmute(vslot(this, VS_PREPARE_TO_DELIVER));
        if !g(this) {
            return false;
        }
        let _lock = Lock::new(this.add(CALLBACK_MUTEX));
        let mut cb = callbacks_begin(this);
        let e = callbacks_end(this);
        while cb != e {
            ccb_merge(cb.add(NC_DELIVER), cb.add(NC_ACCUMULATED));
            builder_assign_empty(cb.add(NC_ACCUMULATED));
            cb = cb.add(NC_SIZE);
        }
        *f::<usize>(this, CALLBACK_COUNT) = (callbacks_end(this) as usize - callbacks_begin(this) as usize) / NC_SIZE;
        true
    }
}

/// `for_each_callback(fn)`: `fn(lock, callback)` for each callback to
/// deliver, relocking after a callback that released the lock.
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
unsafe fn for_each_callback(this: *mut u8, mut func: impl FnMut(&mut UniqueLock, *mut u8)) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut lock = UniqueLock::new(this.add(CALLBACK_MUTEX));
        *f::<usize>(this, CALLBACK_INDEX) = 0;
        while *f::<usize>(this, CALLBACK_INDEX) < *f::<usize>(this, CALLBACK_COUNT) {
            let cb = callbacks_begin(this).add(*f::<usize>(this, CALLBACK_INDEX) * NC_SIZE);
            func(&mut lock, cb);
            if !lock.owns {
                lock.lock();
            }
            *f::<usize>(this, CALLBACK_INDEX) = f::<usize>(this, CALLBACK_INDEX).read().wrapping_add(1);
        }
        *f::<usize>(this, CALLBACK_INDEX) = NPOS;
        lock.unlock();
    }
}

/// The callback's `CollectionChangeCallback::Impl` virtual at `slot`
/// (0x10 `before`, 0x18 `after`), on a copy of the callback's pointer.
///
/// # Safety
///
/// `cb` points to a constructed `NotificationCallback`; `changes` points to a live `CollectionChangeSet`; `lock` holds the callback mutex.
unsafe fn invoke(cb: *const u8, slot: usize, changes: *mut u8, lock: &mut UniqueLock) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut func = [0usize; 2];
        sp_copy(&mut func, f(cb, NC_FN));
        let fp: *mut [usize; 2] = &mut func;
        let _release = OnUnwind(|| sp_destroy(fp));
        lock.unlock();
        let imp = func[0] as *mut u8;
        let g: unsafe extern "C-unwind" fn(*mut u8, *mut u8) = core::mem::transmute(vslot(imp, slot));
        g(imp, changes);
    }
}

/// `void before_advance()`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier14before_advanceEv"]
pub unsafe extern "C-unwind" fn collection_notifier_before_advance(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        for_each_callback(this, |lock, cb| {
            if ccs_empty(cb.add(NC_DELIVER)) {
                return;
            }
            let mut changes = BuilderBuf::new();
            let cp = changes.ptr();
            builder_copy_construct(cp, cb.add(NC_DELIVER));
            let _destroy = OnUnwind(|| ccs_destroy(cp));
            invoke(cb, 0x10, cp, lock);
        });
    }
}

/// `void after_advance()`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier13after_advanceEv"]
pub unsafe extern "C-unwind" fn collection_notifier_after_advance(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let now = steady_clock_now();
        for_each_callback(this, |lock, cb| {
            if *f::<bool>(cb, NC_INITIAL_DELIVERED) && ccs_empty(cb.add(NC_DELIVER)) {
                return;
            }
            *f::<bool>(cb, NC_INITIAL_DELIVERED) = true;
            let mut changes = BuilderBuf::new();
            let cp = changes.ptr();
            ccb_finalize(cp, cb.add(NC_DELIVER));
            let _destroy = OnUnwind(|| ccs_destroy(cp));
            builder_assign_empty(cb.add(NC_DELIVER));

            let mut func = [0usize; 2];
            sp_copy(&mut func, f(cb, NC_FN));
            let fp: *mut [usize; 2] = &mut func;
            let _release = OnUnwind(|| sp_destroy(fp));
            let elapsed = (now - *f::<i64>(this, RUN_TIME)) / 1000;
            lock.unlock();
            let desc = this.add(DESCRIPTION);
            log_changeset(*f::<*mut u8>(this, LOGGER), cp, *f::<usize>(desc, 8), *f::<*const u8>(desc, 0), elapsed);
            let imp = func[0] as *mut u8;
            let g: unsafe extern "C-unwind" fn(*mut u8, *mut u8) = core::mem::transmute(vslot(imp, 0x18));
            g(imp, cp);
        });
    }
}

/// `static void log_changeset(logger, changes, description, elapsed)`
///
/// # Safety
///
/// `logger` points to a live `Logger`; `changes` points to a live `CollectionChangeSet`; `desc` is null or `desc_len` readable bytes.
unsafe fn log_changeset(logger: *mut u8, changes: *mut u8, desc_len: usize, desc: *const u8, elapsed: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if logger.is_null() {
            return;
        }
        let cat = notification();
        if would_log(logger, cat, LEVEL_DEBUG) {
            logger_do_log(
                logger,
                cat,
                LEVEL_DEBUG,
                c"Delivering notifications for %1 after %2 us",
                &[p_sv(desc_len, desc), p_int(elapsed)],
            );
        }
        if !would_log(logger, logger_category(logger), LEVEL_TRACE) {
            return;
        }
        if ccs_empty(changes) {
            if would_log(logger, cat, LEVEL_TRACE) {
                logger_do_log(logger, cat, LEVEL_TRACE, c"   No changes", &[]);
            }
        } else if *f::<bool>(changes, CCS_ROOT_WAS_DELETED) {
            if would_log(logger, cat, LEVEL_TRACE) {
                logger_do_log(logger, cat, LEVEL_TRACE, c"   collection deleted", &[]);
            }
        } else if *f::<bool>(changes, CCS_WAS_CLEARED) {
            if would_log(logger, cat, LEVEL_TRACE) {
                logger_do_log(logger, cat, LEVEL_TRACE, c"   collection cleared", &[]);
            }
        } else {
            log_index_set(logger, b"deletions", changes as *const IndexSet);
            log_index_set(logger, b"insertions", changes.add(CCS_INSERTIONS) as *const IndexSet);
            log_index_set(logger, b"modifications", changes.add(CCS_MODIFICATIONS) as *const IndexSet);
        }
    }
}

/// `os << c` for a `char`: `put` unless a field width is set.
///
/// # Safety
///
/// `os` points to a live `std::ostream`.
unsafe fn put_char(os: *mut u8, c: u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let vbase = *(*(os as *const *const isize)).offset(-3);
        let width = *f::<i64>(os.offset(vbase), 0x10);
        if width == 0 {
            ostream_put(os, c as i32)
        } else {
            ostream_insert(os, &c, 1)
        }
    }
}

/// `log_changeset`'s `log(change, index_set)` lambda.
///
/// # Safety
///
/// `logger` points to a live `Logger`; `set` points to a valid `IndexSet`.
unsafe fn log_index_set(logger: *mut u8, change: &[u8], set: *const IndexSet) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let cnt = index_set_count(set, 0, NPOS);
        if cnt == 0 {
            return;
        }
        let mut ss = CxxObj::<OSTRINGSTREAM_WORDS>::new();
        ostringstream_ctor(ss.ptr());
        ss.constructed(|p| ostringstream_dtor(p));
        let os = ss.ptr();
        let mut first = true;
        index_set_for_each_range(set, |a, b| {
            if !first {
                put_char(os, b',');
            }
            if b > a + 1 {
                let o = put_char(os, b'[');
                let o = ostream_insert_ulong(o, a as u64);
                let o = put_char(o, b',');
                let o = ostream_insert_ulong(o, (b - 1) as u64);
                put_char(o, b']');
            } else {
                ostream_insert_ulong(os, a as u64);
            }
            first = false;
        });
        let mut s = StdStringObj::new();
        stringbuf_str(s.ptr(), os.add(crate::abi::layout::StdOstringstream_rdbuf));
        s.constructed(std_string_dispose);
        let cat = notification();
        if would_log(logger, cat, LEVEL_TRACE) {
            logger_do_log(logger, cat, LEVEL_TRACE, c"   %1 %2: %3", &[p_uint(cnt as u64), p_bytes(change), p_bytes(s_bytes(s.ptr()))]);
        }
        s.destroy();
        ss.destroy();
    }
}

/// `bool is_for_realm(Realm& realm) const noexcept`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`. `realm` points to a live `Realm`.
#[export_name = "_ZNK5realm5_impl18CollectionNotifier12is_for_realmERNS_5RealmE"]
pub unsafe extern "C-unwind" fn collection_notifier_is_for_realm(this: *mut u8, realm: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = Lock::new(this.add(REALM_MUTEX));
        *f::<*const u8>(this, REALM) == realm
    }
}

/// `void set_initial_transaction(const std::vector<std::shared_ptr<CollectionNotifier>>&)`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`. `others` points to a valid `std::vector<std::shared_ptr<CollectionNotifier>>`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier23set_initial_transactionERKSt6vectorISt10shared_ptrIS1_ESaIS4_EE"]
pub unsafe extern "C-unwind" fn collection_notifier_set_initial_transaction(this: *mut u8, others: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let own = *f::<*mut u8>(this, TRANSACTION);
        let version = *f::<u64>(own, TR_VERSION);
        let mut p = vb(others);
        let e = ve(others);
        while p != e {
            let other = *f::<*mut u8>(p, 0);
            let otr = f::<[usize; 2]>(other, TRANSACTION);
            if *f::<u64>((*otr)[0] as *const u8, TR_VERSION) == version {
                let mut tr = [0usize; 2];
                sp_copy(&mut tr, otr);
                attach_to(this, &mut tr);
                return;
            }
            p = p.add(16);
        }
        let mut tr = [0usize; 2];
        transaction_duplicate((&raw mut tr).cast(), crate::transaction::Transaction::from_ptr(own));
        attach_to(this, &mut tr);
    }
}

/// `attach_to(tr)` on a local `shared_ptr`, released afterwards.
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`. `tr` points to a live `shared_ptr<Transaction>`.
unsafe fn attach_to(this: *mut u8, tr: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _release = OnUnwind(|| sp_destroy(tr));
        collection_notifier_attach_to(this, tr);
    }
}

/// `void attach_to(std::shared_ptr<Transaction> tr)`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`. `tr` points to a live `shared_ptr<Transaction>`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier9attach_toESt10shared_ptrINS_11TransactionEE"]
pub unsafe extern "C-unwind" fn collection_notifier_attach_to(this: *mut u8, tr: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::swap(f::<[usize; 2]>(this, TRANSACTION), tr);
        let g: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vslot(this, VS_REATTACH));
        g(this)
    }
}

/// `Transaction& source_shared_group()`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier19source_shared_groupEv"]
pub unsafe extern "C-unwind" fn collection_notifier_source_shared_group(this: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        realm_transaction(*f::<*mut u8>(this, REALM))
    }
}

/// `void report_collection_root_is_deleted()`
///
/// # Safety
///
/// `this` points to a live `CollectionNotifier`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier33report_collection_root_is_deletedEv"]
pub unsafe extern "C-unwind" fn collection_notifier_report_collection_root_is_deleted(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !*f::<bool>(this, ROOT_DELIVERED) {
            *f::<bool>(this, CHANGE + CCS_ROOT_WAS_DELETED) = true;
            *f::<bool>(this, ROOT_DELIVERED) = true;
        }
    }
}

/// The inline `virtual void do_prepare_handover(Transaction&) {}`
#[export_name = "_ZN5realm5_impl18CollectionNotifier19do_prepare_handoverERNS_11TransactionE"]
pub extern "C-unwind" fn collection_notifier_do_prepare_handover(_this: *mut u8, _tr: *mut u8) {}

/// The inline `virtual bool prepare_to_deliver() { return true; }`
#[export_name = "_ZN5realm5_impl18CollectionNotifier18prepare_to_deliverEv"]
pub extern "C-unwind" fn collection_notifier_prepare_to_deliver(_this: *mut u8) -> bool {
    true
}

// ---------------------------------------------------------------------------
// NotifierPackage: m_pin_tr 0x0, m_notifiers 0x10, m_coordinator 0x28
// ---------------------------------------------------------------------------

const NP_PIN: usize = 0;
const NP_NOTIFIERS: usize = 0x10;
const NP_COORDINATOR: usize = 0x28;

/// # Safety
///
/// `this` points to a live `NotifierPackage`; `notifiers` to a valid `std::vector<std::shared_ptr<CollectionNotifier>>`, moved from.
unsafe fn np_take_notifiers(this: *mut u8, notifiers: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::copy_nonoverlapping(notifiers, this.add(NP_NOTIFIERS), 24);
        core::ptr::write_bytes(notifiers, 0, 24);
    }
}

/// `NotifierPackage(std::vector<std::shared_ptr<CollectionNotifier>>, RealmCoordinator*)`
///
/// # Safety
///
/// `this` is storage for a `NotifierPackage`; `notifiers` points to a valid notifier vector, moved from; `coordinator` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl15NotifierPackageC2ESt6vectorISt10shared_ptrINS0_18CollectionNotifierEESaIS5_EEPNS0_16RealmCoordinatorE"]
pub unsafe extern "C-unwind" fn notifier_package_ctor(this: *mut u8, notifiers: *mut u8, coordinator: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<[usize; 2]>(this, NP_PIN) = [0, 0];
        np_take_notifiers(this, notifiers);
        *f::<*mut u8>(this, NP_COORDINATOR) = coordinator;
    }
}
/// # Safety
///
/// `this` is storage for a `NotifierPackage`; `notifiers` points to a valid notifier vector, moved from; `coordinator` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl15NotifierPackageC1ESt6vectorISt10shared_ptrINS0_18CollectionNotifierEESaIS5_EEPNS0_16RealmCoordinatorE"]
pub unsafe extern "C-unwind" fn notifier_package_ctor_c1(this: *mut u8, notifiers: *mut u8, coordinator: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        notifier_package_ctor(this, notifiers, coordinator)
    }
}

/// `NotifierPackage(std::vector<std::shared_ptr<CollectionNotifier>>, std::shared_ptr<Transaction>)`
///
/// # Safety
///
/// `this` is storage for a `NotifierPackage`; `notifiers` points to a valid notifier vector, moved from; `pin_tr` points to a live `shared_ptr<Transaction>`.
#[export_name = "_ZN5realm5_impl15NotifierPackageC2ESt6vectorISt10shared_ptrINS0_18CollectionNotifierEESaIS5_EES3_INS_11TransactionEE"]
pub unsafe extern "C-unwind" fn notifier_package_ctor_tr(this: *mut u8, notifiers: *mut u8, pin_tr: *const [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let [p, c] = *pin_tr;
        *f::<[usize; 2]>(this, NP_PIN) = [p, c];
        if c != 0 {
            sp_add_ref(c as *mut u8);
        }
        np_take_notifiers(this, notifiers);
        *f::<*mut u8>(this, NP_COORDINATOR) = core::ptr::null_mut();
    }
}
/// # Safety
///
/// `this` is storage for a `NotifierPackage`; `notifiers` points to a valid notifier vector, moved from; `pin_tr` points to a live `shared_ptr<Transaction>`.
#[export_name = "_ZN5realm5_impl15NotifierPackageC1ESt6vectorISt10shared_ptrINS0_18CollectionNotifierEESaIS5_EES3_INS_11TransactionEE"]
pub unsafe extern "C-unwind" fn notifier_package_ctor_tr_c1(this: *mut u8, notifiers: *mut u8, pin_tr: *const [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        notifier_package_ctor_tr(this, notifiers, pin_tr)
    }
}

/// `std::optional<VersionID> version() const noexcept`
///
/// # Safety
///
/// `ret` is storage for a `std::optional<VersionID>`. `this` points to a live `NotifierPackage`.
#[export_name = "_ZNK5realm5_impl15NotifierPackage7versionEv"]
pub unsafe extern "C-unwind" fn notifier_package_version(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let tr = *f::<*const u8>(this, NP_PIN);
        if tr.is_null() {
            *f::<bool>(ret, 16) = false;
        } else {
            *f::<u64>(ret, 0) = *f::<u64>(tr, TR_VERSION);
            *f::<u64>(ret, 8) = *f::<u64>(tr, TR_INDEX);
            *f::<bool>(ret, 16) = true;
        }
        ret
    }
}

/// `void package_and_wait(VersionID::version_type target_version)`
///
/// # Safety
///
/// `this` points to a live `NotifierPackage`.
#[export_name = "_ZN5realm5_impl15NotifierPackage16package_and_waitEm"]
pub unsafe extern "C-unwind" fn notifier_package_package_and_wait(this: *mut u8, target_version: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let coordinator = *f::<*mut u8>(this, NP_COORDINATOR);
        let notifiers = this.add(NP_NOTIFIERS);
        if coordinator.is_null() || vb(notifiers) == ve(notifiers) {
            return;
        }
        let mut tr = [0usize; 2];
        package_notifiers((&raw mut tr).cast(), coordinator, notifiers, target_version);
        sp_move_assign(f(this, NP_PIN), &mut tr);
        sp_destroy(&mut tr);
        let pin = *f::<*const u8>(this, NP_PIN);
        if !pin.is_null() && *f::<u64>(pin, TR_VERSION) < target_version {
            let c = *f::<usize>(this, NP_PIN + 8);
            *f::<[usize; 2]>(this, NP_PIN) = [0, 0];
            if c != 0 {
                sp_release(c as *mut u8);
            }
        }
    }
}

/// `void before_advance()`
///
/// # Safety
///
/// `this` points to a live `NotifierPackage`.
#[export_name = "_ZN5realm5_impl15NotifierPackage14before_advanceEv"]
pub unsafe extern "C-unwind" fn notifier_package_before_advance(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = this.add(NP_NOTIFIERS);
        let mut p = vb(v);
        let e = ve(v);
        while p != e {
            collection_notifier_before_advance(*f::<*mut u8>(p, 0));
            p = p.add(16);
        }
    }
}

/// `void after_advance()`
///
/// # Safety
///
/// `this` points to a live `NotifierPackage`.
#[export_name = "_ZN5realm5_impl15NotifierPackage13after_advanceEv"]
pub unsafe extern "C-unwind" fn notifier_package_after_advance(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = this.add(NP_NOTIFIERS);
        let mut p = vb(v);
        let e = ve(v);
        while p != e {
            collection_notifier_after_advance(*f::<*mut u8>(p, 0));
            p = p.add(16);
        }
    }
}

// ---------------------------------------------------------------------------
// NotifierRunLogger: m_logger 0x0, m_name 0x8, m_description 0x18, m_start 0x28
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` is storage for a `NotifierRunLogger`; `logger` is null or a live `Logger`; `name` and `desc` point to `name_len` and `desc_len` readable bytes that outlive the logger.
unsafe fn run_logger_construct(this: *mut u8, logger: *mut u8, name_len: usize, name: *const u8, desc_len: usize, desc: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<*mut u8>(this, 0) = logger;
        *f::<usize>(this, 0x8) = name_len;
        *f::<*const u8>(this, 0x10) = name;
        *f::<usize>(this, 0x18) = desc_len;
        *f::<*const u8>(this, 0x20) = desc;
        *f::<i64>(this, 0x28) = 0;
        if !logger.is_null() && would_log(logger, logger_category(logger), LEVEL_DEBUG) {
            *f::<i64>(this, 0x28) = steady_clock_now();
        }
    }
}

/// # Safety
///
/// `this` is storage for a `NotifierRunLogger`; `logger` is null or a live `Logger`; `name` and `desc` point to `name_len` and `desc_len` readable bytes that outlive the logger.
#[export_name = "_ZN5realm5_impl17NotifierRunLoggerC2EPNS_4util6LoggerESt17basic_string_viewIcSt11char_traitsIcEES8_"]
pub unsafe extern "C-unwind" fn notifier_run_logger_ctor(
    this: *mut u8,
    logger: *mut u8,
    name_len: usize,
    name: *const u8,
    desc_len: usize,
    desc: *const u8,
) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        run_logger_construct(this, logger, name_len, name, desc_len, desc)
    }
}
/// # Safety
///
/// `this` is storage for a `NotifierRunLogger`; `logger` is null or a live `Logger`; `name` and `desc` point to `name_len` and `desc_len` readable bytes that outlive the logger.
#[export_name = "_ZN5realm5_impl17NotifierRunLoggerC1EPNS_4util6LoggerESt17basic_string_viewIcSt11char_traitsIcEES8_"]
pub unsafe extern "C-unwind" fn notifier_run_logger_ctor_c1(
    this: *mut u8,
    logger: *mut u8,
    name_len: usize,
    name: *const u8,
    desc_len: usize,
    desc: *const u8,
) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        run_logger_construct(this, logger, name_len, name, desc_len, desc)
    }
}

/// # Safety
///
/// `this` points to a constructed `NotifierRunLogger`, not used again.
unsafe fn run_logger_destruct(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let logger = *f::<*mut u8>(this, 0);
        if logger.is_null() {
            return;
        }
        let now = steady_clock_now();
        let elapsed = (now - *f::<i64>(this, 0x28)) / 1000;
        let cat = notification();
        if would_log(logger, cat, LEVEL_DEBUG) {
            logger_do_log(
                logger,
                cat,
                LEVEL_DEBUG,
                c"%1 %2 ran in %3 us",
                &[
                    p_sv(*f::<usize>(this, 0x8), *f::<*const u8>(this, 0x10)),
                    p_sv(*f::<usize>(this, 0x18), *f::<*const u8>(this, 0x20)),
                    p_int(elapsed),
                ],
            );
        }
    }
}

/// # Safety
///
/// `this` points to a constructed `NotifierRunLogger`, not used again.
#[export_name = "_ZN5realm5_impl17NotifierRunLoggerD2Ev"]
pub unsafe extern "C-unwind" fn notifier_run_logger_dtor(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        run_logger_destruct(this)
    }
}
/// # Safety
///
/// `this` points to a constructed `NotifierRunLogger`, not used again.
#[export_name = "_ZN5realm5_impl17NotifierRunLoggerD1Ev"]
pub unsafe extern "C-unwind" fn notifier_run_logger_dtor_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        run_logger_destruct(this)
    }
}
