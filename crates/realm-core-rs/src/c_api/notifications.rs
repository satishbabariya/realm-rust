//! `object-store/c_api/notifications.cpp`: key path arrays, the
//! `realm_*_add_notification_callback` entry points and the change-set
//! getters.
//!
//! Handles built here, each a `WrapC` (vptr, cookie) followed by the wrapped
//! value:
//!
//! * `realm_key_path_array` = `WrapC` + `KeyPathArray` (a vector), 0x28.
//! * `realm_notification_token` = `WrapC` + `NotificationToken` (0x18), 0x28.
//! * `realm_object_changes` / `realm_collection_changes` = `WrapC` +
//!   `CollectionChangeSet` (0xe8), 0xf8.
//! * `realm_dictionary_changes` = `WrapC` + `DictionaryChangeSet` (0x68), 0x78.
//!
//! `notifications.o` is the only archive member that emits their vtables
//! and typeinfo (header-inline, so weak), and the typeinfo of the bases
//! they name; `notifications_rtti.s` copies them, still weak.
//!
//! A callback is `{ UserdataPtr m_userdata; on_change }` (0x18:
//! `unique_ptr<void, free_func>` is deleter then pointer). Object, list, set
//! and results callbacks go into `CollectionChangeCallback::Impl<T>` (vptr +
//! callback, 0x20) inside a 0x30 `_Sp_counted_ptr_inplace` block; dictionary
//! callbacks into `UniqueFunction<void(DictionaryChangeSet)>::SpecificImpl<T>`
//! (0x20). Their vtables and typeinfo are local, named with a leading `*`,
//! as in the oracle.
//!
//! Each `realm_*_add_notification_callback` moves the key path array into
//! a local `std::optional` first, allocates the callback block, calls the
//! accessor, releases the callback and the optional, then allocates the
//! token handle (0x28) and moves the token in through a by-value temporary.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::conversion::{to_capi, RealmValue};
use super::collection::CollectionHandle;
use super::handles::{NewGuard, Ptr, RealmHandle, WrapC, VT_ADDRESS_POINT, WRAPC_COOKIE};
use super::wrap_err;
use crate::array_mixed::Mixed;
use crate::collection_parent::M;
use crate::cxx::operator_delete;
use crate::db::sp_release;
use crate::object_store::collection::{Collection, Dictionary, List, Set};
use crate::object_store::collection_change_builder::{
    ccs_copy_construct, ccs_destroy, ccs_move_construct, CCS_SIZE, COLUMNS, DELETIONS, INSERTIONS, MODIFICATIONS,
    MODIFICATIONS_NEW, MOVES, ROOT_WAS_DELETED, WAS_CLEARED,
};
use crate::object_store::collection_notifications::{
    notification_token_dtor, notification_token_move_ctor,
};
use crate::object_store::dictionary::{
    change_set_c1_copy, change_set_d1, add_key_based_notification_callback, ChangeSet,
};
use crate::object_store::index_set::{for_each_range, index_set_count, RawVec, Set as IndexSet};
use crate::object_store::object::{object_add_notification_callback, OptKeyPathsRepr};
use crate::object_store::results::results_add_notification_callback;
use crate::object_store::shared_realm::{create_key_path_array_key, kpa_destroy};
use core::mem::{offset_of, size_of, MaybeUninit};
use core::ptr::null_mut;

type FreeFn = unsafe extern "C-unwind" fn(*mut u8);
/// `realm_on_{object,collection,dictionary}_change_func_t`.
type ChangeFn = unsafe extern "C-unwind" fn(*mut u8, *const u8);

/// `sizeof(NotificationToken)`.
const TOKEN_SIZE: usize = 0x18;
/// `sizeof(DictionaryChangeSet)`.
const DCS_SIZE: usize = 0x68;
/// Both shared-pointer counts one.
const SP_COUNTS_ONE: u64 = 0x1_0000_0001;

/// The anonymous callback structs: `UserdataPtr` (deleter, pointer), then
/// the change function.
#[repr(C)]
struct Callback {
    free: Option<FreeFn>,
    userdata: *mut u8,
    on_change: Option<ChangeFn>,
}
const _: () = assert!(size_of::<Callback>() == 0x18);

impl Callback {
    /// `~UserdataPtr()`: the deleter runs for a non-null pointer and a
    /// non-null deleter.
    ///
    /// # Safety
    /// `free` (if set) accepts `userdata`, which is not freed elsewhere.
    unsafe fn free_userdata(&mut self) {
        if !self.userdata.is_null() {
            if let Some(f) = self.free {
                // SAFETY: the caller's contract: `f` is the user's deleter
                // for this pointer.
                unsafe { f(self.userdata) }
            }
        }
    }
}

/// `CollectionChangeCallback::Impl<T>` and `SpecificImpl<T>`: vptr, callback.
#[repr(C)]
struct CallbackImpl {
    vptr: *const u8,
    cb: Callback,
}
const _: () = assert!(size_of::<CallbackImpl>() == 0x20);

/// `_Sp_counted_ptr_inplace<Impl<T>>`: vptr, counts, then the object.
#[repr(C)]
struct ImplBlock {
    vptr: *const u8,
    counts: u64,
    imp: CallbackImpl,
}
const _: () = assert!(size_of::<ImplBlock>() == 0x30);
const _: () = assert!(offset_of!(ImplBlock, imp) == 0x10);

/// `realm_object_changes` / `realm_collection_changes`.
#[repr(C)]
struct CollectionChanges {
    base: WrapC,
    ccs: [u64; CCS_SIZE / 8],
}
const _: () = assert!(size_of::<CollectionChanges>() == 0xf8);
const _: () = assert!(offset_of!(CollectionChanges, ccs) == 0x10);

/// `realm_dictionary_changes`.
#[repr(C)]
struct DictionaryChanges {
    base: WrapC,
    dcs: ChangeSet,
}
const _: () = assert!(size_of::<DictionaryChanges>() == 0x78);
const _: () = assert!(size_of::<ChangeSet>() == DCS_SIZE);

/// `realm_notification_token`.
#[repr(C)]
struct TokenHandle {
    base: WrapC,
    token: [u64; TOKEN_SIZE / 8],
}
const _: () = assert!(size_of::<TokenHandle>() == 0x28);

/// `realm_key_path_array`.
#[repr(C)]
struct KeyPathHandle {
    base: WrapC,
    kpa: [*mut u8; 3],
}
const _: () = assert!(size_of::<KeyPathHandle>() == 0x28);

/// The `columns` map (`unordered_map<int64_t, IndexSet>`) as far as the
/// getters read it: the node list head and the element count.
#[repr(C)]
struct ColumnsMap {
    buckets: *mut u8,
    bucket_count: usize,
    before_begin: *const ColumnsNode,
    element_count: usize,
}
/// A `columns` node: next, then the key (the hash is not cached).
#[repr(C)]
struct ColumnsNode {
    next: *const ColumnsNode,
    key: i64,
}

/// `CollectionChangeSet::Move`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Move {
    from: usize,
    to: usize,
}

// The handle vtables and typeinfo, plus the base typeinfo only this object
// emitted in the oracle.
core::arch::global_asm!(include_str!("notifications_rtti.s"), options(att_syntax));

// The anonymous callback classes and their control blocks, slot for slot as
// in the oracle.
core::arch::global_asm!(
    r#"
    .weak _ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE

    .section .rodata.realm_rs_ntf_names,"a"
    .p2align 4
realm_rs_ntf_ts_dict:
    .asciz "*N5realm4util14UniqueFunctionIFvNS_19DictionaryChangeSetEEE12SpecificImplINS_5c_api12_GLOBAL__N_131DictionaryNotificationsCallbackEEE"
    .p2align 4
realm_rs_ntf_ts_obj:
    .asciz "*N5realm24CollectionChangeCallback4ImplINS_5c_api12_GLOBAL__N_127ObjectNotificationsCallbackEEE"
    .p2align 4
realm_rs_ntf_ts_coll:
    .asciz "*N5realm24CollectionChangeCallback4ImplINS_5c_api12_GLOBAL__N_131CollectionNotificationsCallbackEEE"
    .p2align 4
realm_rs_ntf_ts_sp_obj:
    .asciz "*St23_Sp_counted_ptr_inplaceIN5realm24CollectionChangeCallback4ImplINS0_5c_api12_GLOBAL__N_127ObjectNotificationsCallbackEEESaIvELN9__gnu_cxx12_Lock_policyE2EE"
    .p2align 4
realm_rs_ntf_ts_sp_coll:
    .asciz "*St23_Sp_counted_ptr_inplaceIN5realm24CollectionChangeCallback4ImplINS0_5c_api12_GLOBAL__N_131CollectionNotificationsCallbackEEESaIvELN9__gnu_cxx12_Lock_policyE2EE"

    .section .data.rel.ro.realm_rs_ntf_rtti,"aw"
    .p2align 3
realm_rs_ntf_ti_dict:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_ntf_ts_dict
    .quad _ZTIN5realm4util14UniqueFunctionIFvNS_19DictionaryChangeSetEEE4ImplE
realm_rs_ntf_ti_obj:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_ntf_ts_obj
    .quad _ZTIN5realm24CollectionChangeCallback4BaseE
realm_rs_ntf_ti_coll:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_ntf_ts_coll
    .quad _ZTIN5realm24CollectionChangeCallback4BaseE
realm_rs_ntf_ti_sp_obj:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_ntf_ts_sp_obj
    .quad _ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE
realm_rs_ntf_ti_sp_coll:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_ntf_ts_sp_coll
    .quad _ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE

    .globl realm_rs_ntf_vt_dict
    .hidden realm_rs_ntf_vt_dict
realm_rs_ntf_vt_dict:
    .quad 0
    .quad realm_rs_ntf_ti_dict
    .quad realm_rs_ntf_dict_d1
    .quad realm_rs_ntf_dict_d0
    .quad realm_rs_ntf_dict_call

    .globl realm_rs_ntf_vt_obj
    .hidden realm_rs_ntf_vt_obj
realm_rs_ntf_vt_obj:
    .quad 0
    .quad realm_rs_ntf_ti_obj
    .quad realm_rs_ntf_obj_d1
    .quad realm_rs_ntf_obj_d0
    .quad realm_rs_ntf_nop
    .quad realm_rs_ntf_obj_after

    .globl realm_rs_ntf_vt_coll
    .hidden realm_rs_ntf_vt_coll
realm_rs_ntf_vt_coll:
    .quad 0
    .quad realm_rs_ntf_ti_coll
    .quad realm_rs_ntf_coll_d1
    .quad realm_rs_ntf_coll_d0
    .quad realm_rs_ntf_nop
    .quad realm_rs_ntf_coll_after

    .globl realm_rs_ntf_vt_sp_obj
    .hidden realm_rs_ntf_vt_sp_obj
realm_rs_ntf_vt_sp_obj:
    .quad 0
    .quad realm_rs_ntf_ti_sp_obj
    .quad realm_rs_ntf_nop
    .quad realm_rs_ntf_sp_free
    .quad realm_rs_ntf_sp_obj_dispose
    .quad realm_rs_ntf_sp_free
    .quad realm_rs_ntf_sp_get_deleter

    .globl realm_rs_ntf_vt_sp_coll
    .hidden realm_rs_ntf_vt_sp_coll
realm_rs_ntf_vt_sp_coll:
    .quad 0
    .quad realm_rs_ntf_ti_sp_coll
    .quad realm_rs_ntf_nop
    .quad realm_rs_ntf_sp_free
    .quad realm_rs_ntf_sp_coll_dispose
    .quad realm_rs_ntf_sp_free
    .quad realm_rs_ntf_sp_get_deleter
    .text
"#,
    options(att_syntax)
);

// The handle classes' members named by the vtables above. Weak, like the
// data: the oracle emits them as COMDAT copies.
macro_rules! weak_aliases {
    ($($cxx:literal = $rs:ident;)*) => {
        core::arch::global_asm!(
            $(concat!("    .weak ", $cxx, "\n    .set ", $cxx, ", ", stringify!($rs), "\n"),)*
            options(att_syntax)
        );
    };
}

weak_aliases! {
    "_ZN20realm_key_path_arrayD1Ev" = realm_rs_ntf_kpa_d1;
    "_ZN20realm_key_path_arrayD2Ev" = realm_rs_ntf_kpa_d1;
    "_ZN20realm_key_path_arrayD0Ev" = realm_rs_ntf_kpa_d0;
    "_ZN24realm_notification_tokenD1Ev" = realm_rs_ntf_token_d1;
    "_ZN24realm_notification_tokenD2Ev" = realm_rs_ntf_token_d1;
    "_ZN24realm_notification_tokenD0Ev" = realm_rs_ntf_token_d0;
    "_ZN20realm_object_changesD1Ev" = realm_rs_ntf_oc_d1;
    "_ZN20realm_object_changesD2Ev" = realm_rs_ntf_oc_d1;
    "_ZN20realm_object_changesD0Ev" = realm_rs_ntf_oc_d0;
    "_ZNK20realm_object_changes5cloneEv" = realm_rs_ntf_oc_clone;
    "_ZN24realm_collection_changesD1Ev" = realm_rs_ntf_cc_d1;
    "_ZN24realm_collection_changesD2Ev" = realm_rs_ntf_cc_d1;
    "_ZN24realm_collection_changesD0Ev" = realm_rs_ntf_cc_d0;
    "_ZNK24realm_collection_changes5cloneEv" = realm_rs_ntf_cc_clone;
    "_ZN24realm_dictionary_changesD1Ev" = realm_rs_ntf_dc_d1;
    "_ZN24realm_dictionary_changesD2Ev" = realm_rs_ntf_dc_d1;
    "_ZN24realm_dictionary_changesD0Ev" = realm_rs_ntf_dc_d0;
    "_ZNK24realm_dictionary_changes5cloneEv" = realm_rs_ntf_dc_clone;
}

extern "C" {
    #[link_name = "_ZTV20realm_key_path_array"]
    static VT_KEY_PATH_ARRAY: u8;
    #[link_name = "_ZTV24realm_notification_token"]
    static VT_NOTIFICATION_TOKEN: u8;
    #[link_name = "_ZTV20realm_object_changes"]
    static VT_OBJECT_CHANGES: u8;
    #[link_name = "_ZTV24realm_collection_changes"]
    static VT_COLLECTION_CHANGES: u8;
    #[link_name = "_ZTV24realm_dictionary_changes"]
    static VT_DICTIONARY_CHANGES: u8;

    static realm_rs_ntf_vt_dict: u8;
    static realm_rs_ntf_vt_obj: u8;
    static realm_rs_ntf_vt_coll: u8;
    static realm_rs_ntf_vt_sp_obj: u8;
    static realm_rs_ntf_vt_sp_coll: u8;
}

/// The primary address point of a vtable.
fn vptr(vt: *const u8) -> *const u8 {
    vt.wrapping_add(VT_ADDRESS_POINT)
}

/// Runs `f` when dropped, so on unwind and, unless forgotten, on return.
struct Defer<F: FnMut()>(F);
impl<F: FnMut()> Drop for Defer<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}

// ---------------------------------------------------------------------------
// Change-set handles
// ---------------------------------------------------------------------------

/// Which `CollectionChangeSet` handle: `realm_object_changes` or
/// `realm_collection_changes` (same layout, different vtable).
#[derive(Clone, Copy)]
enum Kind {
    Object,
    Collection,
}
impl Kind {
    fn vtable(self) -> *const u8 {
        match self {
            Kind::Object => &raw const VT_OBJECT_CHANGES,
            Kind::Collection => &raw const VT_COLLECTION_CHANGES,
        }
    }
}

/// `realm_*_changes(CollectionChangeSet changes)` into `p` from a by-value
/// argument `arg`: `WrapC` base, the set move-constructed, then the vptr.
///
/// # Safety
/// `p` is an unconstructed, writable `CollectionChanges`; `arg` holds a live
/// change set, left moved-from.
unsafe fn construct_changes(p: *mut CollectionChanges, arg: *mut u8, kind: Kind) {
    // SAFETY: `p` is writable; `arg` is live and `p.ccs` unconstructed.
    unsafe {
        (&raw mut (*p).base.cookie).write(WRAPC_COOKIE);
        ccs_move_construct((&raw mut (*p).ccs).cast(), arg);
        (&raw mut (*p).base.vptr).write(vptr(kind.vtable()));
    }
}

/// `~realm_*_changes()`: vptr, then `~CollectionChangeSet()`.
///
/// # Safety
/// `this` is a live `CollectionChanges`; it is dead afterwards.
unsafe fn changes_destroy(this: *mut CollectionChanges, kind: Kind) {
    // SAFETY: the caller's contract.
    unsafe {
        (&raw mut (*this).base.vptr).write(vptr(kind.vtable()));
        ccs_destroy((&raw mut (*this).ccs).cast());
    }
}

/// `clone() const`: `new realm_*_changes{static_cast<const CollectionChangeSet&>(*this)}`:
/// the handle is allocated, the set copied into the by-value argument, moved
/// into the base, and the argument destroyed. The handle is freed again if
/// the copy throws.
///
/// # Safety
/// `this` is a live `CollectionChanges`.
unsafe fn changes_clone(this: *const CollectionChanges, kind: Kind) -> *mut u8 {
    let g = NewGuard::alloc(size_of::<CollectionChanges>());
    let mut arg = MaybeUninit::<[u64; CCS_SIZE / 8]>::uninit();
    // SAFETY: `this` is live; `arg` is unconstructed storage of the set's size.
    unsafe { ccs_copy_construct(arg.as_mut_ptr().cast(), (&raw const (*this).ccs).cast()) };
    let p = g.release();
    // SAFETY: `p` is a fresh 0xf8-byte block and `arg` live; `arg` is
    // destroyed once, after the move.
    unsafe {
        construct_changes(p.cast(), arg.as_mut_ptr().cast(), kind);
        ccs_destroy(arg.as_mut_ptr().cast());
    }
    p
}

/// # Safety
/// `this` is a live `realm_object_changes`.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_ntf_oc_d1(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { changes_destroy(this.cast(), Kind::Object) }
}
/// # Safety
/// `this` is a live, heap-allocated `realm_object_changes`.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_ntf_oc_d0(this: *mut u8) {
    // SAFETY: the caller's contract; the block came from `operator new(0xf8)`.
    unsafe {
        changes_destroy(this.cast(), Kind::Object);
        operator_delete(this, size_of::<CollectionChanges>());
    }
}
/// # Safety
/// `this` is a live `realm_object_changes`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_oc_clone(this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract.
    unsafe { changes_clone(this.cast(), Kind::Object) }
}
/// # Safety
/// `this` is a live `realm_collection_changes`.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_ntf_cc_d1(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { changes_destroy(this.cast(), Kind::Collection) }
}
/// # Safety
/// `this` is a live, heap-allocated `realm_collection_changes`.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_ntf_cc_d0(this: *mut u8) {
    // SAFETY: the caller's contract; the block came from `operator new(0xf8)`.
    unsafe {
        changes_destroy(this.cast(), Kind::Collection);
        operator_delete(this, size_of::<CollectionChanges>());
    }
}
/// # Safety
/// `this` is a live `realm_collection_changes`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_cc_clone(this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract.
    unsafe { changes_clone(this.cast(), Kind::Collection) }
}

/// `~realm_dictionary_changes()`: vptr, then `~DictionaryChangeSet()`.
///
/// # Safety
/// `this` is a live `DictionaryChanges`; it is dead afterwards.
unsafe fn dict_changes_destroy(this: *mut DictionaryChanges) {
    // SAFETY: the caller's contract.
    unsafe {
        (&raw mut (*this).base.vptr).write(vptr(&raw const VT_DICTIONARY_CHANGES));
        change_set_d1(&raw mut (*this).dcs);
    }
}

/// `realm_dictionary_changes(DictionaryChangeSet changes)` into `p`: the
/// defaulted move of the argument is a member-wise copy that leaves its
/// vectors empty (the flags stay), so destroying it frees nothing.
///
/// # Safety
/// `p` is unconstructed and writable; `arg` is live.
unsafe fn construct_dict_changes(p: *mut DictionaryChanges, arg: *mut ChangeSet) {
    // SAFETY: the caller's contract; the vectors change owner exactly once.
    unsafe {
        (&raw mut (*p).base.cookie).write(WRAPC_COOKIE);
        core::ptr::copy_nonoverlapping(arg, &raw mut (*p).dcs, 1);
        (*arg).deletions = RawVec::null();
        (*arg).insertions = RawVec::null();
        (*arg).modifications = RawVec::null();
        (*arg).strings = RawVec::null();
        (&raw mut (*p).base.vptr).write(vptr(&raw const VT_DICTIONARY_CHANGES));
    }
}

/// # Safety
/// `this` is a live `realm_dictionary_changes`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_dc_d1(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { dict_changes_destroy(this.cast()) }
}
/// # Safety
/// `this` is a live, heap-allocated `realm_dictionary_changes`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_dc_d0(this: *mut u8) {
    // SAFETY: the caller's contract; the block came from `operator new(0x78)`.
    unsafe {
        dict_changes_destroy(this.cast());
        operator_delete(this, size_of::<DictionaryChanges>());
    }
}
/// `clone() const`: the handle, then the copy into the argument, moved in.
/// The oracle does not call the moved-from argument's destructor (it frees
/// nothing).
///
/// # Safety
/// `this` is a live `realm_dictionary_changes`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_dc_clone(this: *const u8) -> *mut u8 {
    let this = this.cast::<DictionaryChanges>();
    let g = NewGuard::alloc(size_of::<DictionaryChanges>());
    let mut arg = MaybeUninit::<ChangeSet>::uninit();
    // SAFETY: `this` is live; `arg` is unconstructed storage.
    unsafe { change_set_c1_copy(arg.as_mut_ptr(), &raw const (*this).dcs) };
    let p = g.release();
    // SAFETY: `p` is a fresh 0x78-byte block, `arg` live.
    unsafe { construct_dict_changes(p.cast(), arg.as_mut_ptr()) };
    p
}

// ---------------------------------------------------------------------------
// Token and key path handles
// ---------------------------------------------------------------------------

/// # Safety
/// `this` is a live `realm_notification_token`.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_ntf_token_d1(this: *mut u8) {
    let h = this.cast::<TokenHandle>();
    // SAFETY: the caller's contract.
    unsafe {
        (&raw mut (*h).base.vptr).write(vptr(&raw const VT_NOTIFICATION_TOKEN));
        notification_token_dtor((&raw mut (*h).token).cast());
    }
}
/// # Safety
/// `this` is a live, heap-allocated `realm_notification_token`.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_ntf_token_d0(this: *mut u8) {
    // SAFETY: the caller's contract; the block came from `operator new(0x28)`.
    unsafe {
        realm_rs_ntf_token_d1(this);
        operator_delete(this, size_of::<TokenHandle>());
    }
}
/// # Safety
/// `this` is a live `realm_key_path_array`.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_ntf_kpa_d1(this: *mut u8) {
    let h = this.cast::<KeyPathHandle>();
    // SAFETY: the caller's contract.
    unsafe {
        (&raw mut (*h).base.vptr).write(vptr(&raw const VT_KEY_PATH_ARRAY));
        kpa_destroy(&raw mut (*h).kpa);
    }
}
/// # Safety
/// `this` is a live, heap-allocated `realm_key_path_array`.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_ntf_kpa_d0(this: *mut u8) {
    // SAFETY: the caller's contract; the block came from `operator new(0x28)`.
    unsafe {
        realm_rs_ntf_kpa_d1(this);
        operator_delete(this, size_of::<KeyPathHandle>());
    }
}

// ---------------------------------------------------------------------------
// The callback classes
// ---------------------------------------------------------------------------

/// `before()` and the control blocks' complete destructor.
#[no_mangle]
pub extern "C" fn realm_rs_ntf_nop() {}

/// `operator()(const CollectionChangeSet& changes)` of the object and
/// collection callbacks: with a change function set, `realm_*_changes_t
/// c{changes}` (the set copied into the by-value argument, moved in, the
/// argument destroyed), then `m_on_change(m_userdata.get(), &c)`; `c` is
/// destroyed on return and on unwind.
///
/// # Safety
/// `cb` is a live callback; `changes` a live change set.
unsafe fn invoke_collection(cb: *const Callback, changes: *const u8, kind: Kind) {
    // SAFETY: `cb` is live.
    let Some(on_change) = (unsafe { (*cb).on_change }) else { return };
    let mut arg = MaybeUninit::<[u64; CCS_SIZE / 8]>::uninit();
    let mut c = MaybeUninit::<CollectionChanges>::uninit();
    // SAFETY: `changes` is live; `arg` and `c` are unconstructed; `arg` is
    // destroyed once, after the move.
    unsafe {
        ccs_copy_construct(arg.as_mut_ptr().cast(), changes);
        construct_changes(c.as_mut_ptr(), arg.as_mut_ptr().cast(), kind);
        ccs_destroy(arg.as_mut_ptr().cast());
    }
    let cp = c.as_mut_ptr();
    // SAFETY: `c` was constructed above and is destroyed exactly once, here.
    let _c = Defer(|| unsafe { changes_destroy(cp, kind) });
    // SAFETY: the user's change function with its own userdata.
    unsafe { on_change((*cb).userdata, cp.cast()) }
}

/// `Impl<ObjectNotificationsCallback>::after(changes)`.
///
/// # Safety
/// `this` is a live `Impl`, `changes` a live change set.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_obj_after(this: *mut u8, changes: *const u8) {
    // SAFETY: the caller's contract.
    unsafe { invoke_collection(&raw const (*this.cast::<CallbackImpl>()).cb, changes, Kind::Object) }
}
/// `Impl<CollectionNotificationsCallback>::after(changes)`.
///
/// # Safety
/// `this` is a live `Impl`, `changes` a live change set.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_coll_after(this: *mut u8, changes: *const u8) {
    // SAFETY: the caller's contract.
    unsafe { invoke_collection(&raw const (*this.cast::<CallbackImpl>()).cb, changes, Kind::Collection) }
}

/// `~Impl()` / `~SpecificImpl()`: the vptr, then the `UserdataPtr`.
///
/// # Safety
/// `this` is a live callback object of the class `vt` describes.
unsafe fn impl_destroy(this: *mut CallbackImpl, vt: *const u8) {
    // SAFETY: the caller's contract; the user data is owned by this object.
    unsafe {
        (&raw mut (*this).vptr).write(vptr(vt));
        (*this).cb.free_userdata();
    }
}

/// # Safety
/// `this` is a live `Impl<ObjectNotificationsCallback>`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_obj_d1(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { impl_destroy(this.cast(), &raw const realm_rs_ntf_vt_obj) }
}
/// # Safety
/// `this` is a live, heap-allocated `Impl<ObjectNotificationsCallback>`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_obj_d0(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe {
        impl_destroy(this.cast(), &raw const realm_rs_ntf_vt_obj);
        operator_delete(this, size_of::<CallbackImpl>());
    }
}
/// # Safety
/// `this` is a live `Impl<CollectionNotificationsCallback>`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_coll_d1(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { impl_destroy(this.cast(), &raw const realm_rs_ntf_vt_coll) }
}
/// # Safety
/// `this` is a live, heap-allocated `Impl<CollectionNotificationsCallback>`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_coll_d0(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe {
        impl_destroy(this.cast(), &raw const realm_rs_ntf_vt_coll);
        operator_delete(this, size_of::<CallbackImpl>());
    }
}
/// # Safety
/// `this` is a live `SpecificImpl<DictionaryNotificationsCallback>`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_dict_d1(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { impl_destroy(this.cast(), &raw const realm_rs_ntf_vt_dict) }
}
/// # Safety
/// `this` is a live, heap-allocated `SpecificImpl<DictionaryNotificationsCallback>`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_dict_d0(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe {
        impl_destroy(this.cast(), &raw const realm_rs_ntf_vt_dict);
        operator_delete(this, size_of::<CallbackImpl>());
    }
}

/// `SpecificImpl<DictionaryNotificationsCallback>::call(DictionaryChangeSet&&)`:
/// `realm_dictionary_changes_t c{changes}` (a copy into the argument, moved
/// in, the argument destroyed), the change function, then `c` destroyed.
///
/// # Safety
/// `this` is a live `SpecificImpl`, `changes` a live `DictionaryChangeSet`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_dict_call(this: *mut u8, changes: *mut u8) {
    let cb = this.cast::<CallbackImpl>();
    // SAFETY: `this` is live.
    let Some(on_change) = (unsafe { (*cb).cb.on_change }) else { return };
    let mut arg = MaybeUninit::<ChangeSet>::uninit();
    let mut c = MaybeUninit::<DictionaryChanges>::uninit();
    // SAFETY: `changes` is live; `arg` and `c` are unconstructed; the
    // moved-from argument is destroyed once.
    unsafe {
        change_set_c1_copy(arg.as_mut_ptr(), changes.cast());
        construct_dict_changes(c.as_mut_ptr(), arg.as_mut_ptr());
        change_set_d1(arg.as_mut_ptr());
    }
    let cp = c.as_mut_ptr();
    // SAFETY: `c` was constructed above and is destroyed exactly once, here.
    let _c = Defer(|| unsafe { change_set_d1(&raw mut (*cp).dcs) });
    // SAFETY: the user's change function with its own userdata.
    unsafe { on_change((*cb).cb.userdata, cp.cast()) }
}

/// Control block `_M_dispose()`: `~Impl()` on the object (the vptr of `vt`).
///
/// # Safety
/// `block` is a live `ImplBlock` whose object has not been disposed.
unsafe fn sp_dispose(block: *mut u8, vt: *const u8) {
    // SAFETY: the caller's contract.
    unsafe { impl_destroy(&raw mut (*block.cast::<ImplBlock>()).imp, vt) }
}
/// # Safety
/// As for `sp_dispose`, for an object callback.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_sp_obj_dispose(block: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { sp_dispose(block, &raw const realm_rs_ntf_vt_obj) }
}
/// # Safety
/// As for `sp_dispose`, for a collection callback.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_ntf_sp_coll_dispose(block: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { sp_dispose(block, &raw const realm_rs_ntf_vt_coll) }
}
/// Control block deleting destructor and `_M_destroy()`.
///
/// # Safety
/// `block` came from `operator new(0x30)` and is no longer used.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_ntf_sp_free(block: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { operator_delete(block, size_of::<ImplBlock>()) }
}
/// `_M_get_deleter(ti)`.
///
/// # Safety
/// `block` is a live control block and `ti` a `std::type_info`.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_ntf_sp_get_deleter(block: *mut u8, ti: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract.
    unsafe { crate::shared_ptr::InPlaceBlock::<u128>::get_deleter(block.cast(), ti).cast() }
}

// ---------------------------------------------------------------------------
// Adding callbacks
// ---------------------------------------------------------------------------

/// The accessor a callback is registered with.
enum Target<'a> {
    /// The handle of an `Object`.
    Object(*mut u8),
    Collection(&'a mut Collection),
    /// The handle of a `Results`.
    Results(*mut u8),
    Dictionary(&'a mut Dictionary),
}

/// `build_key_path_array(key_path_array)`: an engaged optional moved from
/// the handle's vector (left empty), or a disengaged one.
///
/// # Safety
/// `kpa` is null or a live `realm_key_path_array`.
unsafe fn build_key_path_array(kpa: *mut u8) -> OptKeyPathsRepr {
    let mut opt = OptKeyPathsRepr { words: [0; 3], engaged: false };
    if !kpa.is_null() {
        let h = kpa.cast::<KeyPathHandle>();
        // SAFETY: `kpa` is live; its vector changes owner.
        unsafe {
            opt.words = core::mem::transmute::<[*mut u8; 3], [usize; 3]>((*h).kpa);
            (*h).kpa = [null_mut(); 3];
        }
        opt.engaged = true;
    }
    opt
}

/// The shared body of the `realm_*_add_notification_callback` entry points.
///
/// # Safety
/// A handle in `target` is a live one of its kind; `kpa` is null or a live `realm_key_path_array`; `free` (if set) accepts `userdata`.
unsafe fn add_callback(
    target: Target,
    userdata: *mut u8,
    free: Option<FreeFn>,
    kpa: *mut u8,
    on_change: Option<ChangeFn>,
) -> *mut u8 {
    // SAFETY: the caller's contract.
    let mut opt = unsafe { build_key_path_array(kpa) };
    let optp: *mut OptKeyPathsRepr = &mut opt;
    // SAFETY: `opt` lives to the end of this function; its vector is
    // destroyed once, here or on unwind (the callee may have moved it out).
    let _opt = Defer(|| unsafe {
        if (*optp).engaged {
            (*optp).engaged = false;
            kpa_destroy((&raw mut (*optp).words).cast());
        }
    });

    // The callback, moved into its heap object. If that allocation throws,
    // the moved callback is destroyed, which frees the user data.
    let mut cb = Callback { free, userdata, on_change };
    let cbp: *mut Callback = &mut cb;
    // SAFETY: `cb` owns the user data until the heap object takes it.
    let free_guard = Defer(|| unsafe { (*cbp).free_userdata() });
    let mut token = MaybeUninit::<[u64; TOKEN_SIZE / 8]>::uninit();
    let tp = token.as_mut_ptr().cast::<u8>();
    if let Target::Dictionary(dictionary) = target {
        // UniqueFunction<void(DictionaryChangeSet)>(std::move(cb))
        let imp = NewGuard::alloc(size_of::<CallbackImpl>()).release().cast::<CallbackImpl>();
        core::mem::forget(free_guard);
        // SAFETY: `imp` is a fresh 0x20-byte block.
        unsafe {
            imp.write(CallbackImpl {
                vptr: vptr(&raw const realm_rs_ntf_vt_dict),
                cb: core::ptr::read(cbp),
            })
        };
        let mut func: *mut u8 = imp.cast();
        let fp: *mut *mut u8 = &mut func;
        // SAFETY: whatever is left in `func` is destroyed through its
        // virtual deleting destructor (slot 1), once.
        let _func = Defer(|| unsafe {
            let f = *fp;
            if !f.is_null() {
                let vt = *f.cast::<*const unsafe extern "C-unwind" fn(*mut u8)>();
                (*vt.add(1))(f);
            }
        });
        // SAFETY: `tp` receives the token. The callback and the key paths are moved from.
        unsafe { add_key_based_notification_callback(tp, dictionary, fp, optp) };
    } else {
        // CollectionChangeCallback(std::move(cb)): make_shared<Impl<T>>.
        let (vt_sp, vt_imp) = match target {
            Target::Object(_) => (&raw const realm_rs_ntf_vt_sp_obj, &raw const realm_rs_ntf_vt_obj),
            _ => (&raw const realm_rs_ntf_vt_sp_coll, &raw const realm_rs_ntf_vt_coll),
        };
        let block = NewGuard::alloc(size_of::<ImplBlock>()).release().cast::<ImplBlock>();
        core::mem::forget(free_guard);
        // SAFETY: `block` is a fresh 0x30-byte block.
        unsafe {
            block.write(ImplBlock {
                vptr: vptr(vt_sp),
                counts: SP_COUNTS_ONE,
                imp: CallbackImpl { vptr: vptr(vt_imp), cb: core::ptr::read(cbp) },
            })
        };
        // SAFETY: `block` is live; the field address is in bounds.
        let imp = unsafe { &raw mut (*block).imp };
        let mut callback: [usize; 2] = [imp as usize, block as usize];
        let callp: *mut [usize; 2] = &mut callback;
        // SAFETY: whatever control block is left is released once.
        let _callback = Defer(|| unsafe {
            let c = (*callp)[1] as *mut u8;
            if !c.is_null() {
                sp_release(c);
            }
        });
        // SAFETY: a handle is a live one of its kind, and the accessor is after its `WrapC`. `tp`
        // receives the token. The callback and the key paths are moved from.
        unsafe {
            let accessor = |handle: *mut u8| handle.add(size_of::<WrapC>());
            match target {
                Target::Object(handle) => _ = object_add_notification_callback(tp, accessor(handle), callp, optp),
                Target::Results(handle) => _ = results_add_notification_callback(tp, accessor(handle), callp, optp),
                Target::Collection(collection) => collection.add_notification_callback(tp, callp.cast(), optp),
                Target::Dictionary(_) => unreachable!("it has another type of callback"),
            }
        };
    }
    // SAFETY: the token was constructed by the accessor and is destroyed
    // once, after the release of the callback and the key paths above.
    unsafe { new_token_handle(tp) }
}

/// `new realm_notification_token_t{std::move(token)}`: the handle first,
/// then the by-value argument moved from `token`, the base moved from the
/// argument, the argument destroyed; `token` is destroyed on every path.
///
/// # Safety
/// `token` is a live `NotificationToken`; it is dead afterwards.
unsafe fn new_token_handle(token: *mut u8) -> *mut u8 {
    // SAFETY: `token` is live and destroyed exactly once.
    let _token = Defer(|| unsafe { notification_token_dtor(token) });
    let h = NewGuard::alloc(size_of::<TokenHandle>()).release().cast::<TokenHandle>();
    let mut arg = MaybeUninit::<[u64; TOKEN_SIZE / 8]>::uninit();
    let ap = arg.as_mut_ptr().cast::<u8>();
    // SAFETY: `h` is a fresh 0x28-byte block; the two moves leave `token`
    // and `arg` empty, and `arg` is destroyed once.
    unsafe {
        notification_token_move_ctor(ap, token);
        (&raw mut (*h).base.cookie).write(WRAPC_COOKIE);
        notification_token_move_ctor((&raw mut (*h).token).cast(), ap);
        (&raw mut (*h).base.vptr).write(vptr(&raw const VT_NOTIFICATION_TOKEN));
        notification_token_dtor(ap);
    }
    h.cast()
}

/// `realm_key_path_array_t* realm_create_key_path_array(realm, class_key, num_key_paths, user_key_paths)`
///
/// # Safety
/// `user_key_paths` is null or holds
/// `num_key_paths` C strings.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_create_key_path_array(
    realm: &RealmHandle,
    object_class_key: u32,
    num_key_paths: usize,
    user_key_paths: *const *const u8,
) -> *mut u8 {
    wrap_err(|| {
        let mut ret: [*mut u8; 3] = [null_mut(); 3];
        if !user_key_paths.is_null() {
            let r = realm.shared().get();
            // SAFETY: the caller's contract; the result is moved into `ret`.
            unsafe { create_key_path_array_key(&mut ret, r, object_class_key, num_key_paths, user_key_paths) };
        }
        let rp: *mut [*mut u8; 3] = &mut ret;
        // SAFETY: `ret` is destroyed once, if the allocation throws.
        let guard = Defer(|| unsafe { kpa_destroy(rp) });
        let h = NewGuard::alloc(size_of::<KeyPathHandle>()).release().cast::<KeyPathHandle>();
        core::mem::forget(guard);
        // SAFETY: `h` is a fresh 0x28-byte block; the vector changes owner.
        unsafe {
            h.write(KeyPathHandle {
                base: WrapC { vptr: vptr(&raw const VT_KEY_PATH_ARRAY), cookie: WRAPC_COOKIE },
                kpa: ret,
            })
        };
        Ptr(h.cast())
    })
    .0
}

/// `realm_notification_token_t* realm_object_add_notification_callback(obj, userdata, free, key_path_array, on_change)`
///
/// # Safety
/// `obj` is a live `realm_object_t`; `key_path_array` is null or live.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_add_notification_callback(
    obj: *mut u8,
    userdata: *mut u8,
    free: Option<FreeFn>,
    key_path_array: *mut u8,
    on_change: Option<ChangeFn>,
) -> *mut u8 {
    // SAFETY: the caller's contract.
    wrap_err(|| Ptr(unsafe { add_callback(Target::Object(obj), userdata, free, key_path_array, on_change) })).0
}

/// `realm_notification_token_t* realm_list_add_notification_callback(list, userdata, free, key_path_array, on_change)`
///
/// # Safety
/// `key_path_array` is null or live.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_list_add_notification_callback(
    list: &mut CollectionHandle<List>,
    userdata: *mut u8,
    free: Option<FreeFn>,
    key_path_array: *mut u8,
    on_change: Option<ChangeFn>,
) -> *mut u8 {
    // SAFETY: the caller's contract.
    wrap_err(|| Ptr(unsafe { add_callback(Target::Collection(&mut list.value), userdata, free, key_path_array, on_change) }))
        .0
}

/// `realm_notification_token_t* realm_set_add_notification_callback(set, userdata, free, key_path_array, on_change)`
///
/// # Safety
/// `key_path_array` is null or live.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_set_add_notification_callback(
    set: &mut CollectionHandle<Set>,
    userdata: *mut u8,
    free: Option<FreeFn>,
    key_path_array: *mut u8,
    on_change: Option<ChangeFn>,
) -> *mut u8 {
    // SAFETY: the caller's contract.
    wrap_err(|| Ptr(unsafe { add_callback(Target::Collection(&mut set.value), userdata, free, key_path_array, on_change) })).0
}

/// `realm_notification_token_t* realm_dictionary_add_notification_callback(dict, userdata, free, key_path_array, on_change)`
///
/// # Safety
/// `key_path_array` is null or live.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_dictionary_add_notification_callback(
    dict: &mut CollectionHandle<Dictionary>,
    userdata: *mut u8,
    free: Option<FreeFn>,
    key_path_array: *mut u8,
    on_change: Option<ChangeFn>,
) -> *mut u8 {
    // SAFETY: the caller's contract.
    wrap_err(|| Ptr(unsafe { add_callback(Target::Dictionary(&mut dict.value), userdata, free, key_path_array, on_change) }))
        .0
}

/// `realm_notification_token_t* realm_results_add_notification_callback(results, userdata, free, key_path_array, on_change)`
///
/// # Safety
/// `results` is a live `realm_results_t`; `key_path_array` is null or live.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_results_add_notification_callback(
    results: *mut u8,
    userdata: *mut u8,
    free: Option<FreeFn>,
    key_path_array: *mut u8,
    on_change: Option<ChangeFn>,
) -> *mut u8 {
    // SAFETY: the caller's contract.
    wrap_err(|| Ptr(unsafe { add_callback(Target::Results(results), userdata, free, key_path_array, on_change) }))
        .0
}

// ---------------------------------------------------------------------------
// Getters
// ---------------------------------------------------------------------------

/// The change set inside a `realm_object_changes` / `realm_collection_changes`.
///
/// # Safety
/// `changes` is a live `CollectionChanges`.
unsafe fn ccs(changes: *const u8) -> *const u8 {
    // SAFETY: the caller's contract; the field address is in bounds.
    unsafe { (&raw const (*changes.cast::<CollectionChanges>()).ccs).cast() }
}

/// A change set's `IndexSet` member at `off`.
///
/// # Safety
/// `changes` is a live `CollectionChanges`; `off` names an `IndexSet`.
unsafe fn index_set(changes: *const u8, off: usize) -> *const IndexSet {
    // SAFETY: the caller's contract.
    unsafe { ccs(changes).add(off).cast() }
}

/// `moves` of a change set, as a slice.
///
/// # Safety
/// `changes` is a live `CollectionChanges`.
unsafe fn moves<'a>(changes: *const u8) -> &'a [Move] {
    // SAFETY: the caller's contract: `moves` is a live vector of `Move`.
    unsafe {
        let v = &*ccs(changes).add(MOVES).cast::<RawVec<Move>>();
        if v.b.is_null() {
            &[]
        } else {
            core::slice::from_raw_parts(v.b, v.e.offset_from(v.b) as usize)
        }
    }
}

/// A change set's flag at `off`.
///
/// # Safety
/// `changes` is a live `CollectionChanges`; `off` names a `bool`.
unsafe fn flag(changes: *const u8, off: usize) -> bool {
    // SAFETY: the caller's contract.
    unsafe { *ccs(changes).add(off).cast::<bool>() }
}

/// Stores `v` through `out` unless it is null.
///
/// # Safety
/// `out` is null or writable.
unsafe fn put<T>(out: *mut T, v: impl FnOnce() -> T) {
    if !out.is_null() {
        // SAFETY: the caller's contract.
        unsafe { out.write(v()) }
    }
}

/// `std::distance(set.begin(), set.end())`: the number of ranges.
///
/// # Safety
/// `set` is a live `IndexSet`.
unsafe fn range_count(set: *const IndexSet) -> usize {
    let mut n = 0;
    // SAFETY: the caller's contract.
    unsafe {
        for_each_range(set, |_, _| {
            n += 1;
            true
        })
    };
    n
}

/// `bool realm_object_changes_is_deleted(const realm_object_changes_t*)`:
/// `!deletions.empty()`.
///
/// # Safety
/// `changes` is a live `realm_object_changes_t`.
#[no_mangle]
pub unsafe extern "C" fn realm_object_changes_is_deleted(changes: *const u8) -> bool {
    // SAFETY: the caller's contract.
    let v = unsafe { &*index_set(changes, DELETIONS) };
    v.b != v.e
}

/// The `columns` map of a change set.
///
/// # Safety
/// `changes` is a live `realm_object_changes_t`.
unsafe fn columns<'a>(changes: *const u8) -> &'a ColumnsMap {
    // SAFETY: the caller's contract.
    unsafe { &*ccs(changes).add(COLUMNS).cast::<ColumnsMap>() }
}

/// `size_t realm_object_changes_get_num_modified_properties(changes)`: `columns.size()`.
///
/// # Safety
/// `changes` is a live `realm_object_changes_t`.
#[no_mangle]
pub unsafe extern "C" fn realm_object_changes_get_num_modified_properties(changes: *const u8) -> usize {
    // SAFETY: the caller's contract.
    unsafe { columns(changes) }.element_count
}

/// `size_t realm_object_changes_get_modified_properties(changes, out_properties, max)`:
/// the column keys in node order, at most `max`; `columns.size()` when
/// `out_properties` is null.
///
/// # Safety
/// `changes` is a live `realm_object_changes_t`; `out_properties` is null
/// or has room for `max` keys.
#[no_mangle]
pub unsafe extern "C" fn realm_object_changes_get_modified_properties(
    changes: *const u8,
    out_properties: *mut i64,
    max: usize,
) -> usize {
    // SAFETY: the caller's contract.
    let map = unsafe { columns(changes) };
    if out_properties.is_null() {
        return map.element_count;
    }
    let mut i = 0;
    let mut node = map.before_begin;
    while !node.is_null() && i < max {
        // SAFETY: `node` is a live node of the map; `out_properties` has
        // room for `max` keys.
        unsafe {
            *out_properties.add(i) = (*node).key;
            node = (*node).next;
        }
        i += 1;
    }
    i
}

/// `void realm_collection_changes_get_num_ranges(changes, out_deletion, out_insertion, out_modification, out_moves)`
///
/// # Safety
/// `changes` is a live `realm_collection_changes_t`; each output is null or
/// writable.
#[no_mangle]
pub unsafe extern "C" fn realm_collection_changes_get_num_ranges(
    changes: *const u8,
    out_num_deletion_ranges: *mut usize,
    out_num_insertion_ranges: *mut usize,
    out_num_modification_ranges: *mut usize,
    out_num_moves: *mut usize,
) {
    // SAFETY: the caller's contract.
    unsafe {
        put(out_num_deletion_ranges, || range_count(index_set(changes, DELETIONS)));
        put(out_num_insertion_ranges, || range_count(index_set(changes, INSERTIONS)));
        put(out_num_modification_ranges, || range_count(index_set(changes, MODIFICATIONS)));
        put(out_num_moves, || moves(changes).len());
    }
}

/// `void realm_collection_changes_get_num_changes(changes, out_deletions, out_insertions,
/// out_modifications, out_moves, out_collection_was_cleared, out_collection_was_deleted)`
///
/// # Safety
/// `changes` is a live `realm_collection_changes_t`; each output is null or
/// writable.
#[no_mangle]
pub unsafe extern "C" fn realm_collection_changes_get_num_changes(
    changes: *const u8,
    out_num_deletions: *mut usize,
    out_num_insertions: *mut usize,
    out_num_modifications: *mut usize,
    out_num_moves: *mut usize,
    out_collection_was_cleared: *mut bool,
    out_collection_was_deleted: *mut bool,
) {
    // SAFETY: the caller's contract.
    unsafe {
        put(out_num_deletions, || index_set_count(index_set(changes, DELETIONS), 0, usize::MAX));
        put(out_num_insertions, || index_set_count(index_set(changes, INSERTIONS), 0, usize::MAX));
        put(out_num_modifications, || index_set_count(index_set(changes, MODIFICATIONS), 0, usize::MAX));
        put(out_num_moves, || moves(changes).len());
        put(out_collection_was_cleared, || flag(changes, WAS_CLEARED));
        put(out_collection_was_deleted, || flag(changes, ROOT_WAS_DELETED));
    }
}

/// `copy_index_ranges(index_set, out_ranges, max)`
///
/// # Safety
/// `set` is a live `IndexSet`; `out` has room for `max` ranges.
unsafe fn copy_index_ranges(set: *const IndexSet, out: *mut [usize; 2], max: usize) {
    let mut i = 0;
    // SAFETY: the caller's contract.
    unsafe {
        for_each_range(set, |from, to| {
            if i >= max {
                return false;
            }
            *out.add(i) = [from, to];
            i += 1;
            true
        })
    }
}

/// `copy_indices(index_set, out_indices, max)`
///
/// # Safety
/// `set` is a live `IndexSet`; `out` has room for `max` indices.
unsafe fn copy_indices(set: *const IndexSet, out: *mut usize, max: usize) {
    // `for (auto index : index_set.as_indexes()) { if (i >= max) return; ... }`
    let mut i = 0;
    // SAFETY: the caller's contract.
    unsafe {
        for_each_range(set, |from, to| {
            for index in from..to {
                if i >= max {
                    return false;
                }
                *out.add(i) = index;
                i += 1;
            }
            true
        })
    }
}

/// The moves loop shared by `get_ranges` and `get_changes`.
///
/// # Safety
/// `changes` is live; `out` has room for `max` moves.
unsafe fn copy_moves(changes: *const u8, out: *mut [usize; 2], max: usize) {
    // SAFETY: the caller's contract.
    for (i, m) in unsafe { moves(changes) }.iter().enumerate() {
        if i >= max {
            break;
        }
        // SAFETY: `i < max`.
        unsafe { *out.add(i) = [m.from, m.to] };
    }
}

/// `void realm_collection_changes_get_ranges(changes, deletions, max, insertions, max,
/// modifications, max, modifications_after, max, moves, max)`
///
/// # Safety
/// `changes` is a live `realm_collection_changes_t`; each output is null or
/// has room for its maximum.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn realm_collection_changes_get_ranges(
    changes: *const u8,
    out_deletion_ranges: *mut [usize; 2],
    max_deletion_ranges: usize,
    out_insertion_ranges: *mut [usize; 2],
    max_insertion_ranges: usize,
    out_modification_ranges: *mut [usize; 2],
    max_modification_ranges: usize,
    out_modification_ranges_after: *mut [usize; 2],
    max_modification_ranges_after: usize,
    out_moves: *mut [usize; 2],
    max_moves: usize,
) {
    // SAFETY: the caller's contract.
    unsafe {
        for (set, out, max) in [
            (DELETIONS, out_deletion_ranges, max_deletion_ranges),
            (INSERTIONS, out_insertion_ranges, max_insertion_ranges),
            (MODIFICATIONS, out_modification_ranges, max_modification_ranges),
            (MODIFICATIONS_NEW, out_modification_ranges_after, max_modification_ranges_after),
        ] {
            if !out.is_null() {
                copy_index_ranges(index_set(changes, set), out, max);
            }
        }
        if !out_moves.is_null() {
            copy_moves(changes, out_moves, max_moves);
        }
    }
}

/// `void realm_collection_changes_get_changes(changes, deletions, max, insertions, max,
/// modifications, max, modifications_after, max, moves, max)`
///
/// # Safety
/// `changes` is a live `realm_collection_changes_t`; each output is null or
/// has room for its maximum.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn realm_collection_changes_get_changes(
    changes: *const u8,
    out_deletions: *mut usize,
    max_deletions: usize,
    out_insertions: *mut usize,
    max_insertions: usize,
    out_modifications: *mut usize,
    max_modifications: usize,
    out_modifications_after: *mut usize,
    max_modifications_after: usize,
    out_moves: *mut [usize; 2],
    max_moves: usize,
) {
    // SAFETY: the caller's contract.
    unsafe {
        for (set, out, max) in [
            (DELETIONS, out_deletions, max_deletions),
            (INSERTIONS, out_insertions, max_insertions),
            (MODIFICATIONS, out_modifications, max_modifications),
            (MODIFICATIONS_NEW, out_modifications_after, max_modifications_after),
        ] {
            if !out.is_null() {
                copy_indices(index_set(changes, set), out, max);
            }
        }
        if !out_moves.is_null() {
            copy_moves(changes, out_moves, max_moves);
        }
    }
}

/// The `DictionaryChangeSet` of a `realm_dictionary_changes`.
///
/// # Safety
/// `changes` is a live `realm_dictionary_changes_t`.
unsafe fn dcs<'a>(changes: *const u8) -> &'a ChangeSet {
    // SAFETY: the caller's contract.
    unsafe { &(*changes.cast::<DictionaryChanges>()).dcs }
}

/// The keys of one of the change set's vectors.
///
/// # Safety
/// `v` is a live vector of `Mixed`.
unsafe fn keys(v: &RawVec<Mixed>) -> &[Mixed] {
    if v.b.is_null() {
        &[]
    } else {
        // SAFETY: the caller's contract: `[b, e)` are live elements.
        unsafe { core::slice::from_raw_parts(v.b, v.e.offset_from(v.b) as usize) }
    }
}

/// `void realm_dictionary_get_changes(changes, out_deletions_size, out_insertion_size,
/// out_modification_size, out_was_deleted)`
///
/// # Safety
/// `changes` is a live `realm_dictionary_changes_t`; each output is null or
/// writable.
#[no_mangle]
pub unsafe extern "C" fn realm_dictionary_get_changes(
    changes: *const u8,
    out_deletions_size: *mut usize,
    out_insertion_size: *mut usize,
    out_modification_size: *mut usize,
    out_was_deleted: *mut bool,
) {
    // SAFETY: the caller's contract.
    unsafe {
        let c = dcs(changes);
        put(out_deletions_size, || keys(&c.deletions).len());
        put(out_insertion_size, || keys(&c.insertions).len());
        put(out_modification_size, || keys(&c.modifications).len());
        put(out_was_deleted, || c.collection_root_was_deleted);
    }
}

/// The `fill` lambda of `realm_dictionary_get_changed_keys`: nothing unless
/// both pointers are set; `*n = 0` for an empty vector or too small a
/// buffer, else every key converted and `*n` the count.
///
/// # Safety
/// `out` and `n` are null or `out` has room for `*n` values.
unsafe fn fill(keys: &[Mixed], out: *mut RealmValue, n: *mut usize) {
    if out.is_null() || n.is_null() {
        return;
    }
    // SAFETY: `n` is non-null and, by the caller's contract, valid.
    let n = unsafe { &mut *n };
    if keys.is_empty() || *n < keys.len() {
        *n = 0;
        return;
    }
    for (i, k) in keys.iter().enumerate() {
        // SAFETY: `Mixed` and `M` are the same 24-byte layout; `i < *n`.
        unsafe { *out.add(i) = to_capi(&*(k as *const Mixed).cast::<M>()) };
    }
    *n = keys.len();
}

/// `void realm_dictionary_get_changed_keys(changes, deletion_keys, deletions_size,
/// insertion_keys, insertions_size, modification_keys, modifications_size, collection_was_cleared)`
///
/// # Safety
/// `changes` is a live `realm_dictionary_changes_t`; each key buffer has
/// room for its size; `collection_was_cleared` is null or writable.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn realm_dictionary_get_changed_keys(
    changes: *const u8,
    deletion_keys: *mut RealmValue,
    deletions_size: *mut usize,
    insertion_keys: *mut RealmValue,
    insertions_size: *mut usize,
    modification_keys: *mut RealmValue,
    modifications_size: *mut usize,
    collection_was_cleared: *mut bool,
) {
    // SAFETY: the caller's contract.
    unsafe {
        let c = dcs(changes);
        fill(keys(&c.deletions), deletion_keys, deletions_size);
        fill(keys(&c.insertions), insertion_keys, insertions_size);
        fill(keys(&c.modifications), modification_keys, modifications_size);
        put(collection_was_cleared, || c.collection_was_cleared);
    }
}
