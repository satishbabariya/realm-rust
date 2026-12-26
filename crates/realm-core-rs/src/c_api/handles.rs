//! The header-inline handle classes of `c_api/types.hpp` that
//! `c_api/list.cpp` creates: `realm_list`, `realm_dictionary`,
//! `realm_object`, and `realm_set` (which `c_api/object.cpp` creates), their nested `thread_safe_reference` classes and the
//! `realm_thread_safe_reference` base, plus `shared_realm` (`realm_t`), whose
//! last other definer was `c_api/realm.cpp`.
//!
//! The C++ compiler emits these members, vtables and typeinfo as weak
//! (COMDAT) definitions in every c_api object that uses them, so a program
//! gets them from whichever such object it links. With list.o gone, a
//! program that makes a dictionary or object handle through a
//! `realm_list_*` call may link no other object that has them, so they are
//! defined here the same way: weak, so that an unported object that also
//! has them (dictionary.o, object.o, ...) can win without a clash.
//!
//! The data comes from `migration/tools/gen_rtti.py` (`handles_rtti.s`); the
//! functions are Rust, published under their C++ names as weak aliases.
//! The `WrapC` base members that `realm_thread_safe_reference` inherits
//! (`clone`, `is_frozen`, `equals`, `get_thread_safe_reference`) are
//! defined here too, so a reference handle never has a null slot.
//!
//! `c_api/query.cpp` (the last c_api unit) was the only definer of
//! `realm_query`, `realm_results` and its `thread_safe_reference`, and of
//! `WrapC`'s own vtable and destructors; they are here as well.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new};
use crate::object_store::collection::{
    collection_c1_copy, collection_get_parent_column_key, collection_get_parent_object_key,
    collection_get_parent_table_key, collection_is_frozen,
};
use crate::object_store::dictionary::dictionary_d2;
use crate::object_store::list::{list_c1_copy, list_d2};
use crate::object_store::object::{object_c1_copy, object_d1, object_is_frozen};
use crate::object_store::set::{set_c1_copy, set_d2};
use core::mem::{offset_of, size_of};

core::arch::global_asm!(include_str!("handles_rtti.s"), options(att_syntax));

/// `.weak <C++ name>` + `.set <C++ name>, <Rust name>` for each pair.
macro_rules! weak_aliases {
    ($($cxx:literal = $rs:ident;)*) => {
        core::arch::global_asm!(
            $(concat!("    .weak ", $cxx, "\n    .set ", $cxx, ", ", stringify!($rs), "\n"),)*
            options(att_syntax)
        );
    };
}

weak_aliases! {
    "_ZNK5realm5c_api5WrapC5cloneEv" = realm_rs_h_wrapc_clone;
    "_ZNK5realm5c_api5WrapC9is_frozenEv" = realm_rs_h_wrapc_is_frozen;
    "_ZNK5realm5c_api5WrapC6equalsERKS1_" = realm_rs_h_wrapc_equals;
    "_ZNK5realm5c_api5WrapC25get_thread_safe_referenceEv" = realm_rs_h_wrapc_get_tsr;

    "_ZN27realm_thread_safe_referenceD1Ev" = realm_rs_h_tsr_d1;
    "_ZN27realm_thread_safe_referenceD2Ev" = realm_rs_h_tsr_d1;
    "_ZN27realm_thread_safe_referenceD0Ev" = realm_rs_h_tsr_d0;

    "_ZN10realm_listD1Ev" = realm_rs_h_list_d1;
    "_ZN10realm_listD2Ev" = realm_rs_h_list_d1;
    "_ZN10realm_listD0Ev" = realm_rs_h_list_d0;
    "_ZThn16_N10realm_listD1Ev" = realm_rs_h_list_thunk_d1;
    "_ZThn16_N10realm_listD0Ev" = realm_rs_h_list_thunk_d0;
    "_ZNK10realm_list5cloneEv" = realm_rs_h_list_clone;
    "_ZNK10realm_list9is_frozenEv" = realm_rs_h_coll_is_frozen;
    "_ZNK10realm_list6equalsERKN5realm5c_api5WrapCE" = realm_rs_h_list_equals;
    "_ZNK10realm_list25get_thread_safe_referenceEv" = realm_rs_h_list_get_tsr;
    "_ZN10realm_list21thread_safe_referenceD1Ev" = realm_rs_h_list_tsr_d1;
    "_ZN10realm_list21thread_safe_referenceD2Ev" = realm_rs_h_list_tsr_d1;
    "_ZN10realm_list21thread_safe_referenceD0Ev" = realm_rs_h_list_tsr_d0;

    "_ZN16realm_dictionaryD1Ev" = realm_rs_h_dict_d1;
    "_ZN16realm_dictionaryD2Ev" = realm_rs_h_dict_d1;
    "_ZN16realm_dictionaryD0Ev" = realm_rs_h_dict_d0;
    "_ZThn16_N16realm_dictionaryD1Ev" = realm_rs_h_dict_thunk_d1;
    "_ZThn16_N16realm_dictionaryD0Ev" = realm_rs_h_dict_thunk_d0;
    "_ZNK16realm_dictionary5cloneEv" = realm_rs_h_dict_clone;
    "_ZNK16realm_dictionary9is_frozenEv" = realm_rs_h_coll_is_frozen;
    "_ZNK16realm_dictionary6equalsERKN5realm5c_api5WrapCE" = realm_rs_h_dict_equals;
    "_ZNK16realm_dictionary25get_thread_safe_referenceEv" = realm_rs_h_dict_get_tsr;
    "_ZN16realm_dictionary21thread_safe_referenceD1Ev" = realm_rs_h_dict_tsr_d1;
    "_ZN16realm_dictionary21thread_safe_referenceD2Ev" = realm_rs_h_dict_tsr_d1;
    "_ZN16realm_dictionary21thread_safe_referenceD0Ev" = realm_rs_h_dict_tsr_d0;

    "_ZN12realm_objectD1Ev" = realm_rs_h_object_d1;
    "_ZN12realm_objectD2Ev" = realm_rs_h_object_d1;
    "_ZN12realm_objectD0Ev" = realm_rs_h_object_d0;
    "_ZNK12realm_object5cloneEv" = realm_rs_h_object_clone;
    "_ZNK12realm_object9is_frozenEv" = realm_rs_h_object_is_frozen;
    "_ZNK12realm_object6equalsERKN5realm5c_api5WrapCE" = realm_rs_h_object_equals;
    "_ZNK12realm_object25get_thread_safe_referenceEv" = realm_rs_h_object_get_tsr;
    "_ZN12realm_object21thread_safe_referenceD1Ev" = realm_rs_h_object_tsr_d1;
    "_ZN12realm_object21thread_safe_referenceD2Ev" = realm_rs_h_object_tsr_d1;
    "_ZN12realm_object21thread_safe_referenceD0Ev" = realm_rs_h_object_tsr_d0;

    "_ZN9realm_setD1Ev" = realm_rs_h_set_d1;
    "_ZN9realm_setD2Ev" = realm_rs_h_set_d1;
    "_ZN9realm_setD0Ev" = realm_rs_h_set_d0;
    "_ZThn16_N9realm_setD1Ev" = realm_rs_h_set_thunk_d1;
    "_ZThn16_N9realm_setD0Ev" = realm_rs_h_set_thunk_d0;
    "_ZNK9realm_set5cloneEv" = realm_rs_h_set_clone;
    "_ZNK9realm_set9is_frozenEv" = realm_rs_h_coll_is_frozen;
    "_ZNK9realm_set6equalsERKN5realm5c_api5WrapCE" = realm_rs_h_set_equals;
    "_ZNK9realm_set25get_thread_safe_referenceEv" = realm_rs_h_set_get_tsr;
    "_ZN9realm_set21thread_safe_referenceD1Ev" = realm_rs_h_set_tsr_d1;
    "_ZN9realm_set21thread_safe_referenceD2Ev" = realm_rs_h_set_tsr_d1;
    "_ZN9realm_set21thread_safe_referenceD0Ev" = realm_rs_h_set_tsr_d0;

    "_ZN12shared_realmD1Ev" = realm_rs_h_realm_d1;
    "_ZN12shared_realmD2Ev" = realm_rs_h_realm_d1;
    "_ZN12shared_realmD0Ev" = realm_rs_h_realm_d0;
    "_ZNK12shared_realm5cloneEv" = realm_rs_h_realm_clone;
    "_ZNK12shared_realm9is_frozenEv" = realm_rs_h_realm_is_frozen;
    "_ZNK12shared_realm6equalsERKN5realm5c_api5WrapCE" = realm_rs_h_realm_equals;
    "_ZNK12shared_realm25get_thread_safe_referenceEv" = realm_rs_h_realm_get_tsr;
    "_ZN12shared_realm21thread_safe_referenceD1Ev" = realm_rs_h_realm_tsr_d1;
    "_ZN12shared_realm21thread_safe_referenceD2Ev" = realm_rs_h_realm_tsr_d1;
    "_ZN12shared_realm21thread_safe_referenceD0Ev" = realm_rs_h_realm_tsr_d0;
    "_ZN12realm_schemaD1Ev" = realm_rs_h_schema_d1;
    "_ZN12realm_schemaD2Ev" = realm_rs_h_schema_d1;
    "_ZN12realm_schemaD0Ev" = realm_rs_h_schema_d0;
    "_ZNK12realm_schema5cloneEv" = realm_rs_h_schema_clone;
    "_ZNK12realm_schema6equalsERKN5realm5c_api5WrapCE" = realm_rs_h_schema_equals;
}

const WRAPC_COOKIE: u64 = 0xdead_beef_dead_beef;
/// Offset of a vtable's primary address point (past offset-to-top and RTTI).
const VT_ADDRESS_POINT: usize = 0x10;
/// The wrapped collection's vptr, from the wrapper vtable's primary one.
const VT_SECONDARY: usize = 0x40;
/// `Collection::m_realm`'s stored pointer, inside the accessor.
const COLLECTION_REALM: usize = 0x08;

/// `class WrapC`: vptr, then the cookie.
#[repr(C)]
struct WrapC {
    vptr: *const u8,
    cookie: u64,
}

/// `realm_list` / `realm_dictionary`.
#[repr(C)]
struct CollectionHandle {
    base: WrapC,
    coll: [usize; 0x50 / 8],
}
const _: () = assert!(size_of::<CollectionHandle>() == 0x60 && offset_of!(CollectionHandle, coll) == 0x10);

/// `realm_object`: `Object` is `{shared_ptr<Realm>, Obj, ...}`; `Obj`
/// starts with its `TableRef` (pointer, instance version), then the key.
#[repr(C)]
struct ObjectHandle {
    base: WrapC,
    realm: [usize; 2],
    table: *const u8,
    table_version: u64,
    key: i64,
    _rest: [usize; 8],
}
const _: () = assert!(size_of::<ObjectHandle>() == 0x78);
const _: () = assert!(offset_of!(ObjectHandle, table) == 0x20 && offset_of!(ObjectHandle, key) == 0x30);

/// `realm_thread_safe_reference` + `ThreadSafeReference` (one owning
/// pointer): the nested `thread_safe_reference` classes.
#[repr(C)]
struct TsrHandle {
    base: WrapC,
    tsr: usize,
}
const _: () = assert!(size_of::<TsrHandle>() == 0x18 && offset_of!(TsrHandle, tsr) == 0x10);

/// `shared_realm` (`realm_t`): `WrapC`, then the `shared_ptr<Realm>` base.
#[repr(C)]
pub(crate) struct RealmHandle {
    base: WrapC,
    pub(crate) realm: *mut u8,
    pub(crate) ctrl: *mut u8,
}
const _: () = assert!(size_of::<RealmHandle>() == 0x20 && offset_of!(RealmHandle, realm) == 0x10);

extern "C" {
    #[link_name = "_ZTV10realm_list"]
    static VT_REALM_LIST: u8;
    #[link_name = "_ZTV16realm_dictionary"]
    static VT_REALM_DICTIONARY: u8;
    #[link_name = "_ZTV12realm_object"]
    static VT_REALM_OBJECT: u8;
    #[link_name = "_ZTV27realm_thread_safe_reference"]
    static VT_TSR: u8;
    #[link_name = "_ZTVN10realm_list21thread_safe_referenceE"]
    static VT_LIST_TSR: u8;
    #[link_name = "_ZTVN16realm_dictionary21thread_safe_referenceE"]
    static VT_DICT_TSR: u8;
    #[link_name = "_ZTVN12realm_object21thread_safe_referenceE"]
    static VT_OBJECT_TSR: u8;
    #[link_name = "_ZTI10realm_list"]
    static TI_REALM_LIST: u8;
    #[link_name = "_ZTI16realm_dictionary"]
    static TI_REALM_DICTIONARY: u8;
    #[link_name = "_ZTI12realm_object"]
    static TI_REALM_OBJECT: u8;
    #[link_name = "_ZTIN5realm5c_api5WrapCE"]
    static TI_WRAPC: u8;
    #[link_name = "_ZTV9realm_set"]
    static VT_REALM_SET: u8;
    #[link_name = "_ZTVN9realm_set21thread_safe_referenceE"]
    static VT_SET_TSR: u8;
    #[link_name = "_ZTI9realm_set"]
    static TI_REALM_SET: u8;
    #[link_name = "_ZTV12shared_realm"]
    static VT_SHARED_REALM: u8;
    #[link_name = "_ZTVN12shared_realm21thread_safe_referenceE"]
    static VT_REALM_TSR: u8;
    #[link_name = "_ZTI12shared_realm"]
    static TI_SHARED_REALM: u8;
    #[link_name = "_ZTV12realm_schema"]
    static VT_REALM_SCHEMA: u8;
    #[link_name = "_ZTI12realm_schema"]
    static TI_REALM_SCHEMA: u8;

    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
}

extern "C-unwind" {
    #[link_name = "_ZN5realm19ThreadSafeReferenceC2INS_4ListEEERKT_"]
    fn tsr_c2_list(this: *mut u8, list: *const u8);
    #[link_name = "_ZN5realm19ThreadSafeReferenceC2INS_12object_store10DictionaryEEERKT_"]
    fn tsr_c2_dictionary(this: *mut u8, dict: *const u8);
    #[link_name = "_ZN5realm19ThreadSafeReferenceC2INS_6ObjectEEERKT_"]
    fn tsr_c2_object(this: *mut u8, object: *const u8);
    #[link_name = "_ZN5realm19ThreadSafeReferenceC2INS_12object_store3SetEEERKT_"]
    fn tsr_c2_set(this: *mut u8, set: *const u8);
    #[link_name = "_ZN5realm19ThreadSafeReferenceC2ISt10shared_ptrINS_5RealmEEEERKT_"]
    fn tsr_c2_realm(this: *mut u8, realm: *const u8);
    #[link_name = "_ZN5realm19ThreadSafeReferenceD2Ev"]
    fn tsr_d2(this: *mut u8);
}

/// The primary address point of vtable `vt`.
fn vptr(vt: &u8) -> *const u8 {
    (vt as *const u8).wrapping_add(VT_ADDRESS_POINT)
}

/// The accessor inside a `realm_list` / `realm_dictionary`, or the
/// `Object` inside a `realm_object`.
fn inner(handle: *const u8) -> *mut u8 {
    handle.wrapping_add(size_of::<WrapC>()) as *mut u8
}

/// A freshly allocated handle that is freed again (sized delete) if the
/// expression filling it throws.
struct NewGuard {
    p: *mut u8,
    size: usize,
}
impl NewGuard {
    fn alloc(size: usize) -> Self {
        // SAFETY: plain `operator new(size)`; it throws on failure.
        NewGuard { p: unsafe { operator_new(size) }, size }
    }
    fn release(self) -> *mut u8 {
        let p = self.p;
        core::mem::forget(self);
        p
    }
}
impl Drop for NewGuard {
    fn drop(&mut self) {
        // SAFETY: `p` came from `operator new(size)` and was never handed out.
        unsafe { operator_delete(self.p, self.size) }
    }
}

// ---------------------------------------------------------------------------
// WrapC base members
// ---------------------------------------------------------------------------

/// `WrapC::clone()`: `throw NotClonable()` (`RuntimeError(NotCloneable, "Not clonable")`).
#[no_mangle]
extern "C-unwind" fn realm_rs_h_wrapc_clone(_this: *const u8) -> *mut u8 {
    use crate::exceptions::NotClonable as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        // SAFETY: called by the C++ runtime on the thrown NotClonable.
        unsafe { T::d1(p) }
    }
    // SAFETY: allocates exception storage; nothing is thrown yet.
    let pe = unsafe { crate::cxx::PendingException::new(crate::abi::layout::Exception_SIZE) };
    let msg = b"Not clonable";
    // SAFETY: `pe` is fresh exception storage of the class's size; the
    // RuntimeError base is built first, then the derived vptr is set.
    unsafe {
        crate::exceptions::runtime_error_c1(pe.ptr(), crate::error_codes::code::NotCloneable, msg.len(), msg.as_ptr());
        pe.ptr().cast::<*const u8>().write(T::VTABLE.as_ptr().cast::<u8>().wrapping_add(VT_ADDRESS_POINT));
        pe.throw(T::TI.as_ptr().cast(), d1)
    }
}

/// `WrapC::is_frozen()`: `false`.
#[no_mangle]
extern "C" fn realm_rs_h_wrapc_is_frozen(_this: *const u8) -> bool {
    false
}

/// `WrapC::equals(other)`: identity.
#[no_mangle]
extern "C" fn realm_rs_h_wrapc_equals(this: *const u8, other: *const u8) -> bool {
    core::ptr::eq(this, other)
}

/// `WrapC::get_thread_safe_reference()`: `throw LogicError{IllegalOperation, ...}`.
#[no_mangle]
extern "C-unwind" fn realm_rs_h_wrapc_get_tsr(_this: *const u8) -> *mut u8 {
    use crate::exceptions::LogicError as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        // SAFETY: called by the C++ runtime on the thrown LogicError.
        unsafe { T::d1(p) }
    }
    // SAFETY: allocates exception storage; nothing is thrown yet.
    let pe = unsafe { crate::cxx::PendingException::new(crate::abi::layout::Exception_SIZE) };
    let msg = b"Thread safe references cannot be created for this object type";
    // SAFETY: `pe` is fresh exception storage of LogicError's size.
    unsafe {
        crate::exceptions::logic_error_c1(pe.ptr(), crate::error_codes::code::IllegalOperation, msg.len(), msg.as_ptr());
        pe.throw(T::TI.as_ptr().cast(), d1)
    }
}

// ---------------------------------------------------------------------------
// realm_thread_safe_reference
// ---------------------------------------------------------------------------

/// `~realm_thread_safe_reference()`: nothing to do.
#[no_mangle]
extern "C" fn realm_rs_h_tsr_d1(_this: *mut u8) {}

/// The deleting destructor.
///
/// # Safety
/// `this` is a heap `realm_thread_safe_reference` of exactly that type.
#[no_mangle]
unsafe extern "C" fn realm_rs_h_tsr_d0(this: *mut u8) {
    // SAFETY: the caller hands over a 0x10-byte allocation.
    unsafe { operator_delete(this, size_of::<WrapC>()) }
}

/// `new X::thread_safe_reference{*this}`: the handle first (cookie, base
/// vptr), then `ThreadSafeReference(const T&)`, then the derived vptr.
///
/// # Safety
/// `ctor` constructs a `ThreadSafeReference` from `src`.
unsafe fn new_tsr(src: *const u8, ctor: unsafe extern "C-unwind" fn(*mut u8, *const u8), vt: &u8) -> *mut u8 {
    let g = NewGuard::alloc(size_of::<TsrHandle>());
    let h = g.p.cast::<TsrHandle>();
    // SAFETY: `h` is a fresh 0x18-byte block; the TSR base is built in it
    // from `src` per the caller's contract.
    unsafe {
        (&raw mut (*h).base.cookie).write(WRAPC_COOKIE);
        (&raw mut (*h).base.vptr).write(vptr(&VT_TSR));
        ctor((&raw mut (*h).tsr).cast(), src);
        (&raw mut (*h).base.vptr).write(vptr(vt));
    }
    g.release()
}

/// `~X::thread_safe_reference()`: the derived vptr, then the
/// `ThreadSafeReference` base.
///
/// # Safety
/// `this` is a live nested `thread_safe_reference` of the class `vt` names.
unsafe fn tsr_destroy(this: *mut u8, vt: &u8) {
    let h = this.cast::<TsrHandle>();
    // SAFETY: `this` is live; its TSR base is destroyed exactly once.
    unsafe {
        (&raw mut (*h).base.vptr).write(vptr(vt));
        tsr_d2((&raw mut (*h).tsr).cast());
    }
}

// ---------------------------------------------------------------------------
// realm_list / realm_dictionary
// ---------------------------------------------------------------------------

/// `~realm_list()` / `~realm_dictionary()`: the handle's vptr, then the
/// accessor (its own vptr, then `~Collection`).
///
/// # Safety
/// `this` is a live handle of the kind `vt` names; `inner_d2` is that
/// accessor's base-object destructor.
unsafe fn coll_destroy(this: *mut u8, vt: &u8, inner_d2: unsafe extern "C-unwind" fn(*mut u8)) {
    // SAFETY: `this` is live and destroyed exactly once.
    unsafe {
        this.cast::<*const u8>().write(vptr(vt));
        inner_d2(inner(this));
    }
}

/// `realm_list::clone()` / `realm_dictionary::clone()`: the copy is
/// allocated, the cookie copied, the accessor copy-constructed, then the
/// vptrs set.
///
/// # Safety
/// `this` is a live handle of the kind `vt` names; `copy` copy-constructs
/// that accessor.
unsafe fn coll_clone(this: *const u8, vt: &u8, copy: unsafe extern "C" fn(*mut u8, *const u8)) -> *mut u8 {
    let g = NewGuard::alloc(size_of::<CollectionHandle>());
    let h = g.p.cast::<CollectionHandle>();
    let src = this.cast::<CollectionHandle>();
    let primary = vptr(vt);
    // SAFETY: `src` is live; `h` is a fresh 0x60-byte block.
    unsafe {
        (&raw mut (*h).base.cookie).write((*src).base.cookie);
        copy(inner(h.cast()), inner(this));
        (&raw mut (*h).base.vptr).write(primary);
        inner(h.cast()).cast::<*const u8>().write(primary.wrapping_add(VT_SECONDARY));
    }
    g.release()
}

/// `realm_list::equals` / `realm_dictionary::equals`: same type, same
/// realm, same parent table, column and object (the other's first).
///
/// # Safety
/// `this` is a live handle whose typeinfo is `ti`; `other` a live `WrapC`.
unsafe fn coll_equals(this: *const u8, other: *const u8, ti: &u8) -> bool {
    // SAFETY: `other` is a polymorphic WrapC.
    let o = unsafe { __dynamic_cast(other, &TI_WRAPC, ti, 0) };
    if o.is_null() {
        return false;
    }
    let (a, b) = (inner(o), inner(this));
    // SAFETY: both accessors are live; the realm pointer is a plain load.
    unsafe {
        let realm = |c: *const u8| *(c.wrapping_add(COLLECTION_REALM) as *const usize);
        realm(a) == realm(b)
            && collection_get_parent_table_key(a) == collection_get_parent_table_key(b)
            && collection_get_parent_column_key(a) == collection_get_parent_column_key(b)
            && collection_get_parent_object_key(a) == collection_get_parent_object_key(b)
    }
}

/// `is_frozen()` of either collection handle: `Collection::is_frozen()`.
///
/// # Safety
/// `this` is a live `realm_list` or `realm_dictionary`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_coll_is_frozen(this: *const u8) -> bool {
    // SAFETY: the accessor is live.
    unsafe { collection_is_frozen(inner(this)) }
}

/// # Safety
/// `this` is a live `realm_list`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_list_d1(this: *mut u8) {
    // SAFETY: forwarded caller contract.
    unsafe { coll_destroy(this, &VT_REALM_LIST, list_d2) }
}
/// # Safety
/// `this` is a heap `realm_list`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_list_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0x60-byte block is freed after.
    unsafe {
        coll_destroy(this, &VT_REALM_LIST, list_d2);
        operator_delete(this, size_of::<CollectionHandle>());
    }
}
/// # Safety
/// `this` is the `List` inside a live `realm_list`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_list_thunk_d1(this: *mut u8) {
    // SAFETY: the handle starts one WrapC before its List.
    unsafe { realm_rs_h_list_d1(this.wrapping_sub(size_of::<WrapC>())) }
}
/// # Safety
/// `this` is the `List` inside a heap `realm_list`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_list_thunk_d0(this: *mut u8) {
    // SAFETY: as above.
    unsafe { realm_rs_h_list_d0(this.wrapping_sub(size_of::<WrapC>())) }
}
/// # Safety
/// `this` is a live `realm_list`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_list_clone(this: *const u8) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { coll_clone(this, &VT_REALM_LIST, list_c1_copy) }
}
/// # Safety
/// `this` is a live `realm_list`, `other` a live `WrapC`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_list_equals(this: *const u8, other: *const u8) -> bool {
    // SAFETY: forwarded caller contract.
    unsafe { coll_equals(this, other, &TI_REALM_LIST) }
}
/// # Safety
/// `this` is a live `realm_list`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_list_get_tsr(this: *const u8) -> *mut u8 {
    // SAFETY: the List inside is what the constructor reads.
    unsafe { new_tsr(inner(this), tsr_c2_list, &VT_LIST_TSR) }
}
/// # Safety
/// `this` is a live `realm_list::thread_safe_reference`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_list_tsr_d1(this: *mut u8) {
    // SAFETY: forwarded caller contract.
    unsafe { tsr_destroy(this, &VT_LIST_TSR) }
}
/// # Safety
/// `this` is a heap `realm_list::thread_safe_reference`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_list_tsr_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0x18-byte block is freed after.
    unsafe {
        tsr_destroy(this, &VT_LIST_TSR);
        operator_delete(this, size_of::<TsrHandle>());
    }
}

/// # Safety
/// `this` is a live `realm_dictionary`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_dict_d1(this: *mut u8) {
    // SAFETY: forwarded caller contract.
    unsafe { coll_destroy(this, &VT_REALM_DICTIONARY, dictionary_d2) }
}
/// # Safety
/// `this` is a heap `realm_dictionary`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_dict_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0x60-byte block is freed after.
    unsafe {
        coll_destroy(this, &VT_REALM_DICTIONARY, dictionary_d2);
        operator_delete(this, size_of::<CollectionHandle>());
    }
}
/// # Safety
/// `this` is the `Dictionary` inside a live `realm_dictionary`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_dict_thunk_d1(this: *mut u8) {
    // SAFETY: the handle starts one WrapC before its Dictionary.
    unsafe { realm_rs_h_dict_d1(this.wrapping_sub(size_of::<WrapC>())) }
}
/// # Safety
/// `this` is the `Dictionary` inside a heap `realm_dictionary`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_dict_thunk_d0(this: *mut u8) {
    // SAFETY: as above.
    unsafe { realm_rs_h_dict_d0(this.wrapping_sub(size_of::<WrapC>())) }
}
/// `realm_dictionary::clone()`: the inline `Dictionary` copy is the
/// `Collection` copy plus its vptr, which the handle's vptr store replaces.
///
/// # Safety
/// `this` is a live `realm_dictionary`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_dict_clone(this: *const u8) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { coll_clone(this, &VT_REALM_DICTIONARY, collection_c1_copy) }
}
/// # Safety
/// `this` is a live `realm_dictionary`, `other` a live `WrapC`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_dict_equals(this: *const u8, other: *const u8) -> bool {
    // SAFETY: forwarded caller contract.
    unsafe { coll_equals(this, other, &TI_REALM_DICTIONARY) }
}
/// # Safety
/// `this` is a live `realm_dictionary`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_dict_get_tsr(this: *const u8) -> *mut u8 {
    // SAFETY: the Dictionary inside is what the constructor reads.
    unsafe { new_tsr(inner(this), tsr_c2_dictionary, &VT_DICT_TSR) }
}
/// # Safety
/// `this` is a live `realm_dictionary::thread_safe_reference`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_dict_tsr_d1(this: *mut u8) {
    // SAFETY: forwarded caller contract.
    unsafe { tsr_destroy(this, &VT_DICT_TSR) }
}
/// # Safety
/// `this` is a heap `realm_dictionary::thread_safe_reference`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_dict_tsr_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0x18-byte block is freed after.
    unsafe {
        tsr_destroy(this, &VT_DICT_TSR);
        operator_delete(this, size_of::<TsrHandle>());
    }
}

// ---------------------------------------------------------------------------
// realm_object
// ---------------------------------------------------------------------------

/// # Safety
/// `this` is a live `realm_object`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_object_d1(this: *mut u8) {
    // SAFETY: `this` is live and destroyed exactly once.
    unsafe {
        this.cast::<*const u8>().write(vptr(&VT_REALM_OBJECT));
        object_d1(inner(this));
    }
}
/// # Safety
/// `this` is a heap `realm_object`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_object_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0x78-byte block is freed after.
    unsafe {
        realm_rs_h_object_d1(this);
        operator_delete(this, size_of::<ObjectHandle>());
    }
}
/// `realm_object::clone()`: allocated, cookie copied, `Object` copied, vptr.
///
/// # Safety
/// `this` is a live `realm_object`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_object_clone(this: *const u8) -> *mut u8 {
    let g = NewGuard::alloc(size_of::<ObjectHandle>());
    let h = g.p.cast::<ObjectHandle>();
    let src = this.cast::<ObjectHandle>();
    // SAFETY: `src` is live; `h` is a fresh 0x78-byte block.
    unsafe {
        (&raw mut (*h).base.cookie).write((*src).base.cookie);
        object_c1_copy(inner(h.cast()), inner(this));
        (&raw mut (*h).base.vptr).write(vptr(&VT_REALM_OBJECT));
    }
    g.release()
}
/// # Safety
/// `this` is a live `realm_object`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_object_is_frozen(this: *const u8) -> bool {
    // SAFETY: the Object inside is live.
    unsafe { object_is_frozen(inner(this)) }
}
/// `realm_object::equals`: same type, same table (pointer and instance
/// version), same key; all three compared, as the oracle does.
///
/// # Safety
/// `this` is a live `realm_object`, `other` a live `WrapC`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_object_equals(this: *const u8, other: *const u8) -> bool {
    // SAFETY: `other` is a polymorphic WrapC.
    let o = unsafe { __dynamic_cast(other, &TI_WRAPC, &TI_REALM_OBJECT, 0) };
    if o.is_null() {
        return false;
    }
    // SAFETY: both handles are live realm_objects.
    let (a, b) = unsafe { (&*this.cast::<ObjectHandle>(), &*o.cast::<ObjectHandle>()) };
    (a.table_version == b.table_version) & (a.table == b.table) & (a.key == b.key)
}
/// # Safety
/// `this` is a live `realm_object`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_object_get_tsr(this: *const u8) -> *mut u8 {
    // SAFETY: the Object inside is what the constructor reads.
    unsafe { new_tsr(inner(this), tsr_c2_object, &VT_OBJECT_TSR) }
}
/// # Safety
/// `this` is a live `realm_object::thread_safe_reference`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_object_tsr_d1(this: *mut u8) {
    // SAFETY: forwarded caller contract.
    unsafe { tsr_destroy(this, &VT_OBJECT_TSR) }
}
/// # Safety
/// `this` is a heap `realm_object::thread_safe_reference`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_object_tsr_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0x18-byte block is freed after.
    unsafe {
        tsr_destroy(this, &VT_OBJECT_TSR);
        operator_delete(this, size_of::<TsrHandle>());
    }
}


// ---------------------------------------------------------------------------
// realm_set (laid out like realm_list: WrapC, then the 0x50-byte Set)
// ---------------------------------------------------------------------------

/// # Safety
/// `this` is a live `realm_set`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_set_d1(this: *mut u8) {
    // SAFETY: forwarded caller contract.
    unsafe { coll_destroy(this, &VT_REALM_SET, set_d2) }
}
/// # Safety
/// `this` is a heap `realm_set`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_set_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0x60-byte block is freed after.
    unsafe {
        coll_destroy(this, &VT_REALM_SET, set_d2);
        operator_delete(this, size_of::<CollectionHandle>());
    }
}
/// # Safety
/// `this` is the `Set` inside a live `realm_set`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_set_thunk_d1(this: *mut u8) {
    // SAFETY: the handle starts one WrapC before its Set.
    unsafe { realm_rs_h_set_d1(this.wrapping_sub(size_of::<WrapC>())) }
}
/// # Safety
/// `this` is the `Set` inside a heap `realm_set`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_set_thunk_d0(this: *mut u8) {
    // SAFETY: as above.
    unsafe { realm_rs_h_set_d0(this.wrapping_sub(size_of::<WrapC>())) }
}
/// # Safety
/// `this` is a live `realm_set`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_set_clone(this: *const u8) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { coll_clone(this, &VT_REALM_SET, set_c1_copy) }
}
/// # Safety
/// `this` is a live `realm_set`, `other` a live `WrapC`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_set_equals(this: *const u8, other: *const u8) -> bool {
    // SAFETY: forwarded caller contract.
    unsafe { coll_equals(this, other, &TI_REALM_SET) }
}
/// # Safety
/// `this` is a live `realm_set`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_set_get_tsr(this: *const u8) -> *mut u8 {
    // SAFETY: the Set inside is what the constructor reads.
    unsafe { new_tsr(inner(this), tsr_c2_set, &VT_SET_TSR) }
}
/// # Safety
/// `this` is a live `realm_set::thread_safe_reference`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_set_tsr_d1(this: *mut u8) {
    // SAFETY: forwarded caller contract.
    unsafe { tsr_destroy(this, &VT_SET_TSR) }
}
/// # Safety
/// `this` is a heap `realm_set::thread_safe_reference`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_set_tsr_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0x18-byte block is freed after.
    unsafe {
        tsr_destroy(this, &VT_SET_TSR);
        operator_delete(this, size_of::<TsrHandle>());
    }
}

// ---------------------------------------------------------------------------
// shared_realm (realm_t): WrapC, then shared_ptr<Realm>
// ---------------------------------------------------------------------------

/// `new shared_realm{sp}` for a `shared_ptr<Realm>` whose reference the
/// handle takes over: cookie, vptr, then the pointer pair.
///
/// # Safety
/// `h` is a fresh 0x20-byte block; `sp` is an owned `shared_ptr<Realm>`.
pub(crate) unsafe fn realm_handle_init(h: *mut u8, sp: [*mut u8; 2]) {
    let h = h.cast::<RealmHandle>();
    // SAFETY: `h` is writable per the caller's contract.
    unsafe {
        (&raw mut (*h).base.cookie).write(WRAPC_COOKIE);
        (&raw mut (*h).base.vptr).write(vptr(&VT_SHARED_REALM));
        (&raw mut (*h).realm).write(sp[0]);
        (&raw mut (*h).ctrl).write(sp[1]);
    }
}

/// `~shared_realm()`: the vptr, then the `shared_ptr` base.
///
/// # Safety
/// `this` is a live `shared_realm`, destroyed once.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_realm_d1(this: *mut u8) {
    let h = this.cast::<RealmHandle>();
    // SAFETY: `this` is live; its reference is released once.
    unsafe {
        (&raw mut (*h).base.vptr).write(vptr(&VT_SHARED_REALM));
        let ctrl = (*h).ctrl;
        if !ctrl.is_null() {
            crate::db::sp_release(ctrl);
        }
    }
}
/// # Safety
/// `this` is a heap `shared_realm`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_realm_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0x20-byte block is freed after.
    unsafe {
        realm_rs_h_realm_d1(this);
        operator_delete(this, size_of::<RealmHandle>());
    }
}
/// `new shared_realm{*this}`: the copy is laid out (cookie, pointer pair),
/// the reference taken, then the vptr set. (The oracle first stores the
/// `WrapC` vptr, which nothing can observe: no call can throw in between.)
///
/// # Safety
/// `this` is a live `shared_realm`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_realm_clone(this: *const u8) -> *mut u8 {
    let g = NewGuard::alloc(size_of::<RealmHandle>());
    let (h, src) = (g.release().cast::<RealmHandle>(), this.cast::<RealmHandle>());
    // SAFETY: `src` is live; `h` is a fresh 0x20-byte block.
    unsafe {
        (&raw mut (*h).base.cookie).write((*src).base.cookie);
        (&raw mut (*h).realm).write((*src).realm);
        (&raw mut (*h).ctrl).write((*src).ctrl);
        if !(*src).ctrl.is_null() {
            crate::db::sp_add_ref((*src).ctrl);
        }
        (&raw mut (*h).base.vptr).write(vptr(&VT_SHARED_REALM));
    }
    h.cast()
}
/// `get()->is_frozen()`.
///
/// # Safety
/// `this` is a live `shared_realm` holding a Realm.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_realm_is_frozen(this: *const u8) -> bool {
    // SAFETY: the handle's Realm is live.
    unsafe { crate::object_store::shared_realm::is_frozen((*this.cast::<RealmHandle>()).realm) }
}
/// Another `shared_realm` holding the same Realm.
///
/// # Safety
/// `this` is a live `shared_realm`, `other` a live `WrapC`.
#[no_mangle]
unsafe extern "C" fn realm_rs_h_realm_equals(this: *const u8, other: *const u8) -> bool {
    // SAFETY: `other` is a polymorphic WrapC.
    let o = unsafe { __dynamic_cast(other, &TI_WRAPC, &TI_SHARED_REALM, 0) };
    // SAFETY: both handles are live.
    !o.is_null() && unsafe { (*o.cast::<RealmHandle>()).realm == (*this.cast::<RealmHandle>()).realm }
}
/// `new thread_safe_reference{*this}`.
///
/// # Safety
/// `this` is a live `shared_realm`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_realm_get_tsr(this: *const u8) -> *mut u8 {
    // SAFETY: the shared_ptr base is what the constructor reads.
    unsafe { new_tsr(inner(this), tsr_c2_realm, &VT_REALM_TSR) }
}
/// # Safety
/// `this` is a live `shared_realm::thread_safe_reference`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_realm_tsr_d1(this: *mut u8) {
    // SAFETY: forwarded caller contract.
    unsafe { tsr_destroy(this, &VT_REALM_TSR) }
}
/// # Safety
/// `this` is a heap `shared_realm::thread_safe_reference`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_realm_tsr_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0x18-byte block is freed after.
    unsafe {
        tsr_destroy(this, &VT_REALM_TSR);
        operator_delete(this, size_of::<TsrHandle>());
    }
}

// ---------------------------------------------------------------------------
// realm_schema
// ---------------------------------------------------------------------------

/// `realm_schema`: `WrapC`, `unique_ptr<Schema> owned`, `const Schema* ptr`.
#[repr(C)]
pub(crate) struct SchemaHandle {
    base: WrapC,
    owned: *mut u8,
    ptr: *const u8,
}
const _: () = assert!(size_of::<SchemaHandle>() == 0x20 && offset_of!(SchemaHandle, ptr) == 0x18);
/// `sizeof(Schema)`: a `std::vector<ObjectSchema>`.
const SCHEMA_SIZE: usize = 0x18;

/// Builds a `realm_schema` in a fresh block: `realm_schema(std::move(owned), ptr)`
/// (the pointer defaults to the owned schema).
///
/// # Safety
/// `h` is a fresh 0x20-byte block; `owned` is null or a heap `Schema` that
/// moves in; `ptr` is null (with `owned` non-null) or a `Schema` that outlives the handle.
pub(crate) unsafe fn schema_handle_init(h: *mut u8, owned: *mut u8, ptr: *const u8) {
    let ptr = if ptr.is_null() { owned.cast_const() } else { ptr };
    // SAFETY: `h` is writable per the caller's contract.
    unsafe {
        h.cast::<SchemaHandle>().write(SchemaHandle {
            base: WrapC { vptr: vptr(&VT_REALM_SCHEMA), cookie: WRAPC_COOKIE },
            owned,
            ptr,
        })
    }
}

/// The `const Schema*` of a `realm_schema`.
///
/// # Safety
/// `h` is a live `realm_schema`.
pub(crate) unsafe fn schema_handle_ptr(h: *const u8) -> *const u8 {
    // SAFETY: caller contract.
    unsafe { (*h.cast::<SchemaHandle>()).ptr }
}

/// `~realm_schema()`: the vptr, then `~unique_ptr<Schema>`.
///
/// # Safety
/// `this` is a live `realm_schema`, destroyed once.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_schema_d1(this: *mut u8) {
    let h = this.cast::<SchemaHandle>();
    // SAFETY: `this` is live; the owned schema is destroyed once.
    unsafe {
        (&raw mut (*h).base.vptr).write(vptr(&VT_REALM_SCHEMA));
        let owned = (*h).owned;
        if !owned.is_null() {
            crate::object_store::schema::schema_d1(owned);
            operator_delete(owned, SCHEMA_SIZE);
        }
    }
}
/// # Safety
/// `this` is a heap `realm_schema`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_schema_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0x20-byte block is freed after.
    unsafe {
        realm_rs_h_schema_d1(this);
        operator_delete(this, size_of::<SchemaHandle>());
    }
}
/// `new realm_schema_t{std::make_unique<Schema>(*ptr)}`: the copy first.
///
/// # Safety
/// `this` is a live `realm_schema`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_schema_clone(this: *const u8) -> *mut u8 {
    /// The `unique_ptr<Schema>`: freed (and destroyed once built) on unwind.
    struct Owned {
        p: *mut u8,
        built: bool,
    }
    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: `p` is the fresh 0x18-byte block, built iff `built`.
            unsafe {
                if self.built {
                    crate::object_store::schema::schema_d1(self.p);
                }
                operator_delete(self.p, SCHEMA_SIZE);
            }
        }
    }
    // SAFETY: plain allocation.
    let mut o = Owned { p: unsafe { operator_new(SCHEMA_SIZE) }, built: false };
    // SAFETY: `this` is live; `o.p` is a fresh Schema-sized block.
    unsafe { crate::object_store::schema::schema_copy_c1(o.p, schema_handle_ptr(this)) };
    o.built = true;
    let g = NewGuard::alloc(size_of::<SchemaHandle>());
    let owned = o.p;
    core::mem::forget(o);
    let h = g.release();
    // SAFETY: `h` is a fresh handle block; the copy moves in.
    unsafe { schema_handle_init(h, owned, core::ptr::null()) };
    h
}
/// Another `realm_schema` whose schema compares equal.
///
/// # Safety
/// `this` is a live `realm_schema`, `other` a live `WrapC`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_schema_equals(this: *const u8, other: *const u8) -> bool {
    // SAFETY: `other` is a polymorphic WrapC.
    let o = unsafe { __dynamic_cast(other, &TI_WRAPC, &TI_REALM_SCHEMA, 0) };
    // SAFETY: both handles and their schemas are live.
    !o.is_null() && unsafe { crate::object_store::schema::schema_eq(schema_handle_ptr(this), schema_handle_ptr(o)) }
}

// ---------------------------------------------------------------------------
// realm_query, realm_results, and the WrapC base destructors
// ---------------------------------------------------------------------------
//
// `c_api/query.cpp` was the only definer of these classes' members and data
// (and of `WrapC`'s own vtable and destructors); its handles live here with
// the others, weak like them.

weak_aliases! {
    "_ZN5realm5c_api5WrapCD1Ev" = realm_rs_h_wrapc_d1;
    "_ZN5realm5c_api5WrapCD2Ev" = realm_rs_h_wrapc_d1;
    "_ZN5realm5c_api5WrapCD0Ev" = realm_rs_h_wrapc_d0;

    "_ZN11realm_queryD1Ev" = realm_rs_h_query_d1;
    "_ZN11realm_queryD2Ev" = realm_rs_h_query_d1;
    "_ZN11realm_queryD0Ev" = realm_rs_h_query_d0;
    "_ZNK11realm_query5cloneEv" = realm_rs_h_query_clone;

    "_ZN13realm_resultsD1Ev" = realm_rs_h_results_d1;
    "_ZN13realm_resultsD2Ev" = realm_rs_h_results_d1;
    "_ZN13realm_resultsD0Ev" = realm_rs_h_results_d0;
    "_ZNK13realm_results5cloneEv" = realm_rs_h_results_clone;
    "_ZNK13realm_results9is_frozenEv" = realm_rs_h_results_is_frozen;
    "_ZNK13realm_results25get_thread_safe_referenceEv" = realm_rs_h_results_get_tsr;
    "_ZN13realm_results21thread_safe_referenceD1Ev" = realm_rs_h_results_tsr_d1;
    "_ZN13realm_results21thread_safe_referenceD2Ev" = realm_rs_h_results_tsr_d1;
    "_ZN13realm_results21thread_safe_referenceD0Ev" = realm_rs_h_results_tsr_d0;
}

extern "C" {
    #[link_name = "_ZTV11realm_query"]
    static VT_REALM_QUERY: u8;
    #[link_name = "_ZTV13realm_results"]
    static VT_REALM_RESULTS: u8;
    #[link_name = "_ZTVN13realm_results21thread_safe_referenceE"]
    static VT_RESULTS_TSR: u8;
    #[link_name = "_ZTVN5realm5c_api5WrapCE"]
    static VT_WRAPC: u8;
}
extern "C-unwind" {
    #[link_name = "_ZN5realm19ThreadSafeReferenceC2INS_7ResultsEEERKT_"]
    fn tsr_c2_results(this: *mut u8, results: *const u8);
}

/// `~WrapC()`: the cookie store is dead and dropped, as in the oracle.
#[no_mangle]
extern "C" fn realm_rs_h_wrapc_d1(_this: *mut u8) {}

/// The deleting destructor of a plain `WrapC`.
///
/// # Safety
/// `this` is a heap `WrapC` of exactly that type.
#[no_mangle]
unsafe extern "C" fn realm_rs_h_wrapc_d0(this: *mut u8) {
    // SAFETY: the caller hands over a 0x10-byte allocation.
    unsafe { operator_delete(this, size_of::<WrapC>()) }
}

/// The `WrapC` base of a freshly allocated handle: its own vptr and the
/// cookie (the derived constructor then replaces the vptr).
///
/// # Safety
/// `h` is a writable handle block.
pub(crate) unsafe fn wrapc_init(h: *mut u8) {
    // SAFETY: caller contract; the vtable address is only stored.
    unsafe { h.cast::<WrapC>().write(WrapC { vptr: vptr(&VT_WRAPC), cookie: WRAPC_COOKIE }) }
}

/// `realm_query`: `WrapC`, the `Query`, `weak_ptr<Realm>`, the
/// `bind_ptr<DescriptorOrdering>` and the `std::string` that
/// `get_description` returns.
#[repr(C)]
pub(crate) struct QueryHandle {
    base: WrapC,
    pub(crate) query: [u64; L::Query_SIZE / 8],
    pub(crate) weak_realm: [*mut u8; 2],
    pub(crate) ordering: *mut u8,
    pub(crate) description: [u64; L::StdString_SIZE / 8],
}
const _: () = assert!(
    size_of::<QueryHandle>() == 0xd0
        && offset_of!(QueryHandle, query) == 0x10
        && offset_of!(QueryHandle, weak_realm) == 0x98
        && offset_of!(QueryHandle, ordering) == 0xa8
        && offset_of!(QueryHandle, description) == 0xb0
);

/// The handle's `Query`.
pub(crate) fn query_of(h: *const u8) -> *mut u8 {
    h.wrapping_add(offset_of!(QueryHandle, query)) as *mut u8
}

/// `explicit realm_query(Query query, bind_ptr<DescriptorOrdering> ordering,
/// std::weak_ptr<Realm> realm)` in the fresh block `h`: the cookie, the
/// vptr, the query moved from its argument, the weak pointer copied, the
/// ordering taken over (its argument left null) and an empty description.
///
/// # Safety
/// `h` is a fresh 0xd0-byte block, `query` a live `Query`, `ordering` a
/// `bind_ptr` slot and `weak` a live `weak_ptr<Realm>`.
pub(crate) unsafe fn query_handle_init(h: *mut u8, query: *mut u8, ordering: *mut *mut u8, weak: *const [*mut u8; 2]) {
    let q = h.cast::<QueryHandle>();
    // SAFETY: caller contract; each member is written once, in the
    // constructor's order.
    unsafe {
        (&raw mut (*q).base.cookie).write(WRAPC_COOKIE);
        (&raw mut (*q).base.vptr).write(vptr(&VT_REALM_QUERY));
        crate::query::q::query_move_c1(query_of(h), query);
        let w = *weak;
        if !w[1].is_null() {
            crate::db::sp_weak_add_ref(w[1]);
        }
        (&raw mut (*q).weak_realm).write(w);
        (&raw mut (*q).ordering).write(*ordering);
        *ordering = core::ptr::null_mut();
        crate::serializer::s_init_empty((&raw mut (*q).description).cast());
    }
}

/// `~realm_query()`: the vptr, the description, the ordering, the weak
/// pointer, then the `Query`.
///
/// # Safety
/// `this` is a live `realm_query`, destroyed once.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_query_d1(this: *mut u8) {
    let q = this.cast::<QueryHandle>();
    // SAFETY: `this` is live; each member is destroyed once, in reverse
    // declaration order.
    unsafe {
        (&raw mut (*q).base.vptr).write(vptr(&VT_REALM_QUERY));
        crate::unicode::std_string_dispose((&raw mut (*q).description).cast());
        crate::query::q::ordering_unbind((*q).ordering);
        let ctrl = (*q).weak_realm[1];
        if !ctrl.is_null() {
            crate::db::sp_weak_release(ctrl);
        }
        crate::query::q::query_d1(query_of(this));
    }
}
/// # Safety
/// `this` is a heap `realm_query`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_query_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0xd0-byte block is freed after.
    unsafe {
        realm_rs_h_query_d1(this);
        operator_delete(this, size_of::<QueryHandle>());
    }
}

/// `new realm_query{*this}` (the defaulted copy constructor): the cookie is
/// copied, then the query, the weak pointer, the ordering and the
/// description (an exact-size copy). The members built so far are destroyed
/// and the block freed if a copy throws.
///
/// # Safety
/// `this` is a live `realm_query`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_query_clone(this: *const u8) -> *mut u8 {
    /// Undoes the members copied before the description.
    struct Partial(*mut QueryHandle);
    impl Drop for Partial {
        fn drop(&mut self) {
            let q = self.0;
            // SAFETY: the query, weak pointer and ordering of `q` are live.
            unsafe {
                crate::query::q::ordering_unbind((*q).ordering);
                let ctrl = (*q).weak_realm[1];
                if !ctrl.is_null() {
                    crate::db::sp_weak_release(ctrl);
                }
                crate::query::q::query_d1(query_of(q.cast()));
            }
        }
    }
    let g = NewGuard::alloc(size_of::<QueryHandle>());
    let h = g.p.cast::<QueryHandle>();
    let src = this.cast::<QueryHandle>();
    // SAFETY: `src` is live; `h` is a fresh 0xd0-byte block.
    unsafe {
        (&raw mut (*h).base.cookie).write((*src).base.cookie);
        (&raw mut (*h).base.vptr).write(vptr(&VT_REALM_QUERY));
        crate::query::q::query_copy_c1(query_of(h.cast()), query_of(this));
    }
    // SAFETY: as above; the weak count and the ordering's reference count
    // are raised for the copies.
    let partial = unsafe {
        let w = (*src).weak_realm;
        (&raw mut (*h).weak_realm).write(w);
        if !w[1].is_null() {
            crate::db::sp_weak_add_ref(w[1]);
        }
        let o = (*src).ordering;
        crate::query::q::ordering_bind(o);
        (&raw mut (*h).ordering).write(o);
        Partial(h)
    };
    // SAFETY: the source description is a live string; the copy's slot is
    // unconstructed.
    unsafe {
        let d = crate::serializer::s_bytes((&raw const (*src).description).cast());
        crate::unicode::std_string_from_bytes((&raw mut (*h).description).cast(), d);
    }
    core::mem::forget(partial);
    g.release()
}

/// `realm_results`: `WrapC`, then the `Results` base.
#[repr(C)]
pub(crate) struct ResultsHandle {
    base: WrapC,
    pub(crate) results: [u64; RESULTS_SIZE / 8],
}
/// `sizeof(Results)`.
const RESULTS_SIZE: usize = 0x2d0;
const _: () = assert!(size_of::<ResultsHandle>() == 0x2e0 && offset_of!(ResultsHandle, results) == 0x10);

/// The handle's `Results`.
pub(crate) fn results_of(h: *const u8) -> *mut u8 {
    h.wrapping_add(offset_of!(ResultsHandle, results)) as *mut u8
}

/// `explicit realm_results(Results results)` in the fresh block `h`, from
/// its by-value argument `arg` (which its owner destroys afterwards): the
/// `WrapC` base, the `Results` moved in, then the vptr.
///
/// # Safety
/// `h` is a fresh 0x2e0-byte block and `arg` a live `Results`.
pub(crate) unsafe fn results_handle_init(h: *mut u8, arg: *mut u8) {
    // SAFETY: caller contract.
    unsafe {
        wrapc_init(h);
        crate::object_store::results::results_move_c1(results_of(h), arg);
        h.cast::<*const u8>().write(vptr(&VT_REALM_RESULTS));
    }
}

/// A stack `Results`, destroyed in place at scope exit once constructed.
#[repr(C, align(8))]
pub(crate) struct StackResults {
    buf: [u8; RESULTS_SIZE],
    live: bool,
}
impl StackResults {
    pub(crate) fn new() -> Self {
        StackResults { buf: [0; RESULTS_SIZE], live: false }
    }
    /// The storage, for a constructor (then call `built`).
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr()
    }
    /// A `Results` now lives in the storage.
    pub(crate) fn built(&mut self) {
        self.live = true;
    }
}
impl StackResults {
    /// Destroys the `Results` now, in place (`drop(x)` would move it first,
    /// breaking its self-pointers).
    pub(crate) fn destroy(&mut self) {
        if self.live {
            self.live = false;
            // SAFETY: `live` says a Results was constructed in `buf`.
            unsafe { crate::object_store::results::results_d1(self.buf.as_mut_ptr()) }
        }
    }
}
impl Drop for StackResults {
    fn drop(&mut self) {
        self.destroy()
    }
}

/// `new realm_results_t{arg}` for a by-value argument `arg` that the caller
/// built after allocating `g`: the handle is constructed from it, then `arg`
/// is destroyed with its scope.
///
/// # Safety
/// `arg` holds a live `Results`; `g` is a 0x2e0-byte allocation.
pub(crate) unsafe fn new_results_handle(g: NewHandle, arg: &mut StackResults) -> *mut u8 {
    let h = g.release();
    // SAFETY: `h` is unconstructed and `arg` live.
    unsafe { results_handle_init(h, arg.ptr()) };
    h
}

/// A freshly allocated handle block for the other c_api modules: freed
/// again if the expression that fills it throws.
pub(crate) struct NewHandle(NewGuard);
impl NewHandle {
    pub(crate) fn alloc(size: usize) -> Self {
        NewHandle(NewGuard::alloc(size))
    }
    pub(crate) fn release(self) -> *mut u8 {
        self.0.release()
    }
}

/// `~realm_results()`: the vptr, then `~Results`.
///
/// # Safety
/// `this` is a live `realm_results`, destroyed once.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_results_d1(this: *mut u8) {
    // SAFETY: `this` is live and destroyed exactly once.
    unsafe {
        this.cast::<*const u8>().write(vptr(&VT_REALM_RESULTS));
        crate::object_store::results::results_d1(results_of(this));
    }
}
/// # Safety
/// `this` is a heap `realm_results`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_results_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0x2e0-byte block is freed after.
    unsafe {
        realm_rs_h_results_d1(this);
        operator_delete(this, size_of::<ResultsHandle>());
    }
}

/// `new realm_results{static_cast<const Results&>(*this)}`: the block, then
/// the by-value copy of the `Results`, which the handle is built from (with
/// a fresh cookie) and which is then destroyed.
///
/// # Safety
/// `this` is a live `realm_results`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_results_clone(this: *const u8) -> *mut u8 {
    let g = NewHandle::alloc(size_of::<ResultsHandle>());
    let mut arg = StackResults::new();
    // SAFETY: `this` is live; `arg` is unconstructed.
    unsafe { crate::object_store::results::results_copy_c1(arg.ptr(), results_of(this)) };
    arg.built();
    // SAFETY: `arg` is live.
    unsafe { new_results_handle(g, &mut arg) }
}

/// `Results::is_frozen()`.
///
/// # Safety
/// `this` is a live `realm_results`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_results_is_frozen(this: *const u8) -> bool {
    // SAFETY: forwarded caller contract.
    unsafe { crate::object_store::results::results_is_frozen(results_of(this)) }
}

/// `new thread_safe_reference{*this}`.
///
/// # Safety
/// `this` is a live `realm_results`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_results_get_tsr(this: *const u8) -> *mut u8 {
    // SAFETY: the Results inside is what the constructor reads.
    unsafe { new_tsr(results_of(this), tsr_c2_results, &VT_RESULTS_TSR) }
}
/// # Safety
/// `this` is a live `realm_results::thread_safe_reference`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_results_tsr_d1(this: *mut u8) {
    // SAFETY: forwarded caller contract.
    unsafe { tsr_destroy(this, &VT_RESULTS_TSR) }
}
/// # Safety
/// `this` is a heap `realm_results::thread_safe_reference`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_h_results_tsr_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0x18-byte block is freed after.
    unsafe {
        tsr_destroy(this, &VT_RESULTS_TSR);
        operator_delete(this, size_of::<TsrHandle>());
    }
}
