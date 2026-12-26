//! `object-store/c_api/list.cpp`: the `realm_list_*` entry points.
//!
//! Three wrapper classes from `c_api/types.hpp` are built here, each a
//! `WrapC` (vptr, cookie) followed by the wrapped object:
//!
//! * `realm_list` = `WrapC` + `List` (0x50), 0x60 bytes; the `List`'s own
//!   vptr is the secondary address point of `vtable for realm_list` (+0x40
//!   past the primary one).
//! * `realm_dictionary` = `WrapC` + `object_store::Dictionary` (0x50), laid
//!   out the same way.
//! * `realm_object` = `WrapC` + `Object` (0x68, no vptr of its own), 0x78.
//!
//! Their vtables and the `thread_safe_reference` typeinfo are emitted
//! (weakly) by every c_api object that can create such a wrapper, so they
//! stay weak references here, read through data words: a weak reference
//! never pulls another object into a link, and a missing definition reads
//! as null instead of being assumed non-null.
//!
//! Allocation order follows the oracle: `operator new` for the wrapper runs
//! before the accessor that fills it (`get_list`, `insert_embedded`, ...),
//! and the wrapper is freed again if that accessor throws.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::conversion::{check_value_assignable, from_capi, to_capi, RealmValue};
use super::set::{catch_resolve_errors, throw_tsr_mismatch, Ptr};
use super::wrap_err;
use crate::abi::layout as L;
use crate::collection_parent::M;
use crate::cxx::{operator_delete, operator_new};
use crate::obj::Obj;
use crate::object_store::collection::{
    collection_c1_move, collection_get_dictionary, collection_get_list, collection_insert_collection,
    collection_is_valid, collection_set_collection, collection_size, collection_verify_attached,
};
use crate::object_store::dictionary::dictionary_d2;
use crate::object_store::list::{
    list_c1_move, list_d2, list_delete_all, list_find_any, list_freeze, list_get_any, list_get_object,
    list_insert_any, list_insert_embedded, list_move, list_remove, list_remove_all, list_set_any, list_set_embedded,
};
use crate::object_store::object::{object_c1_move, object_c1_obj, object_d1};
use core::mem::{offset_of, size_of, MaybeUninit};

pub(super) const WRAPC_COOKIE: u64 = 0xdead_beef_dead_beef;
/// `sizeof(List)` and `sizeof(object_store::Dictionary)`.
const COLLECTION_SIZE: usize = 0x50;
/// `sizeof(Object)`.
const OBJECT_SIZE: usize = 0x68;
/// The wrapped collection's vptr, as an offset from the wrapper vtable's
/// primary address point.
const VT_SECONDARY: usize = 0x40;
/// Offset of a vtable's primary address point (past offset-to-top and RTTI).
pub(super) const VT_ADDRESS_POINT: usize = 0x10;
/// `Collection::m_realm`, the `shared_ptr<Realm>` that `get_realm()` returns.
const COLLECTION_REALM: usize = 0x08;
/// `realm_t`: `WrapC`, then its `shared_ptr<Realm>`.
pub(super) const REALM_SP: usize = 0x10;
/// `realm_list::thread_safe_reference`: `realm_thread_safe_reference`
/// (vptr, cookie), then its `ThreadSafeReference` base.
const TSR_BASE: usize = 0x10;
/// `CollectionType::List` / `CollectionType::Dictionary`.
pub(super) const COLLECTION_TYPE_LIST: u32 = 19;
pub(super) const COLLECTION_TYPE_DICTIONARY: u32 = 21;

/// `class WrapC`: the polymorphic base of every c_api handle.
#[repr(C)]
pub(super) struct WrapC {
    pub(super) vptr: *const u8,
    pub(super) cookie: u64,
}

/// `realm_list` / `realm_dictionary`: `WrapC`, then the 0x50-byte accessor.
#[repr(C)]
pub(super) struct CollectionWrapper {
    base: WrapC,
    coll: [usize; COLLECTION_SIZE / 8],
}
const _: () = assert!(size_of::<CollectionWrapper>() == 0x60);
const _: () = assert!(offset_of!(CollectionWrapper, coll) == 0x10);

/// `realm_object`: `WrapC`, then the `Object`.
#[repr(C)]
pub(super) struct ObjectWrapper {
    base: WrapC,
    object: [usize; OBJECT_SIZE / 8],
}
const _: () = assert!(size_of::<ObjectWrapper>() == 0x78);
const _: () = assert!(offset_of!(ObjectWrapper, object) == 0x10);

/// `PathElement(size_t ndx)`: an `Index` element. The string member of the
/// union is never constructed for this type, so destroying it is a no-op.
#[repr(C)]
struct PathElement {
    index: usize,
    _union_rest: [usize; 3],
    ty: i32,
    _pad: u32,
}
const _: () = assert!(size_of::<PathElement>() == L::PathElement_SIZE);
const _: () = assert!(offset_of!(PathElement, index) == L::PathElement_int_val);
const _: () = assert!(offset_of!(PathElement, ty) == L::PathElement_m_type);
impl PathElement {
    fn index(index: usize) -> Self {
        PathElement { index, _union_rest: [0; 3], ty: L::PathElement_Type_index, _pad: 0 }
    }
    fn as_ptr(&self) -> *const u8 {
        (self as *const Self).cast()
    }
}

core::arch::global_asm!(
    r#"
    .weak _ZTV10realm_list
    .weak _ZTV16realm_dictionary
    .weak _ZTV12realm_object
    .weak _ZTI27realm_thread_safe_reference
    .weak _ZTIN10realm_list21thread_safe_referenceE
    .section .data.rel.ro.realm_rs_capi_list_refs,"aw"
    .p2align 3
    .globl realm_rs_capi_list_refs
    .hidden realm_rs_capi_list_refs
realm_rs_capi_list_refs:
    .quad _ZTV10realm_list
    .quad _ZTV16realm_dictionary
    .quad _ZTV12realm_object
    .quad _ZTI27realm_thread_safe_reference
    .quad _ZTIN10realm_list21thread_safe_referenceE
    .text
"#,
    options(att_syntax)
);

/// The data words above, by name.
#[repr(C)]
struct Refs {
    vt_realm_list: *const u8,
    vt_realm_dictionary: *const u8,
    vt_realm_object: *const u8,
    ti_tsr: *const u8,
    ti_list_tsr: *const u8,
}

extern "C-unwind" {
    static realm_rs_capi_list_refs: Refs;

    #[link_name = "_ZN5realm19ThreadSafeReference7resolveINS_4ListEEET_RKSt10shared_ptrINS_5RealmEE"]
    fn tsr_resolve_list(ret: *mut u8, this: *mut u8, realm: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
    fn terminate(msg: *const u8, file: *const u8, line: i64, values: *mut [usize; 2]) -> !;
}

extern "C" {
    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
}

const LIST_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/list.cpp\0");

fn refs() -> &'static Refs {
    // SAFETY: the data words are written once by the linker and never
    // mutated; reading them is a plain load.
    unsafe { &realm_rs_capi_list_refs }
}

/// The `List` inside a `realm_list`.
#[inline]
pub(super) fn coll(list: *const u8) -> *mut u8 {
    list.wrapping_add(offset_of!(CollectionWrapper, coll)) as *mut u8
}

/// A stack accessor (a `List`, or a `Dictionary` when `dict`), destroyed
/// with the scope once constructed (moved-from ones included, as in the
/// oracle).
#[repr(C, align(8))]
pub(super) struct StackColl {
    buf: [u8; COLLECTION_SIZE],
    pub(super) live: bool,
    dict: bool,
}
impl StackColl {
    pub(super) fn new(dict: bool) -> Self {
        StackColl { buf: [0; COLLECTION_SIZE], live: false, dict }
    }
    pub(super) fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr()
    }
}
impl StackColl {
    /// Destroys the accessor now, in place (`drop(x)` would move it first).
    pub(super) fn destroy(&mut self) {
        if !self.live {
            return;
        }
        self.live = false;
        let p = self.buf.as_mut_ptr();
        if self.dict {
            // SAFETY: `live` says a Dictionary was constructed in `buf`.
            unsafe { dictionary_d2(p) }
        } else {
            // SAFETY: `live` says a List was constructed in `buf`.
            unsafe { list_d2(p) }
        }
    }
}
impl Drop for StackColl {
    fn drop(&mut self) {
        self.destroy()
    }
}

/// A stack `Object`, destroyed with the scope once constructed.
#[repr(C, align(8))]
struct StackObject {
    buf: [u8; OBJECT_SIZE],
    live: bool,
}
impl Drop for StackObject {
    fn drop(&mut self) {
        if self.live {
            self.live = false;
            // SAFETY: `live` says an Object was constructed in `buf`.
            unsafe { object_d1(self.buf.as_mut_ptr()) }
        }
    }
}

/// A freshly allocated wrapper that is freed again (sized delete) if the
/// expression filling it throws, as the `new`-expression's cleanup does.
pub(super) struct NewGuard {
    p: *mut u8,
    size: usize,
}
impl NewGuard {
    pub(super) fn alloc(size: usize) -> Self {
        // SAFETY: plain `operator new(size)`; it throws on failure.
        NewGuard { p: unsafe { operator_new(size) }, size }
    }
    /// The construction finished: hand the wrapper over.
    pub(super) fn release(self) -> *mut u8 {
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

/// The constructor of `realm_list` / `realm_dictionary` from its by-value
/// argument `arg`: `WrapC` base, the accessor move-constructed from `arg`,
/// then both vptrs. `arg` is destroyed by its owner afterwards.
///
/// # Safety
/// `p` is an unconstructed 0x60-byte allocation and `arg` holds a live
/// accessor of the kind `vt` wraps.
pub(super) unsafe fn construct_wrapper(p: *mut u8, arg: &mut StackColl, vt: *const u8) {
    let w = p.cast::<CollectionWrapper>();
    // SAFETY: `p` is a writable, suitably aligned 0x60-byte block.
    unsafe { (&raw mut (*w).base.cookie).write(WRAPC_COOKIE) };
    let dst = p.wrapping_add(offset_of!(CollectionWrapper, coll));
    if arg.dict {
        // `realm_dictionary(Dictionary dict) : Dictionary(std::move(dict))`:
        // the inline Dictionary move is the Collection move plus its vptr,
        // which the wrapper's own vptr store below replaces.
        // SAFETY: `arg` is live; `dst` is the unconstructed accessor slot.
        unsafe { collection_c1_move(dst, arg.ptr()) };
    } else {
        // SAFETY: as above, for a List.
        unsafe { list_c1_move(dst, arg.ptr()) };
    }
    let primary = vt.wrapping_add(VT_ADDRESS_POINT);
    // SAFETY: both vptr slots lie inside the block; the vtable addresses are
    // only stored, never dereferenced here.
    unsafe {
        (&raw mut (*w).base.vptr).write(primary);
        dst.cast::<*const u8>().write(primary.wrapping_add(VT_SECONDARY));
    }
}

/// `new realm_list_t{std::move(list)}` for a named `list`: the wrapper is
/// allocated, the by-value argument move-constructed from `list`, the base
/// from the argument, which is then destroyed.
///
/// # Safety
/// `list` holds a live `List`.
unsafe fn new_list_wrapper(list: &mut StackColl) -> *mut u8 {
    let g = NewGuard::alloc(size_of::<CollectionWrapper>());
    let mut arg = StackColl::new(false);
    // SAFETY: `list` is live, `arg` is unconstructed.
    unsafe { list_c1_move(arg.ptr(), list.ptr()) };
    arg.live = true;
    let p = g.release();
    // SAFETY: `p` is unconstructed and `arg` live.
    unsafe { construct_wrapper(p, &mut arg, refs().vt_realm_list) };
    p
}

/// `new realm_list_t{list->get_list(index)}` (or the dictionary
/// counterpart): the wrapper first, then `get_list` straight into the
/// by-value argument, which is destroyed once moved into the base.
///
/// # Safety
/// `list` is a `realm_list`.
unsafe fn new_nested(list: *const u8, index: usize, dict: bool) -> *mut u8 {
    let path = PathElement::index(index);
    let g = NewGuard::alloc(size_of::<CollectionWrapper>());
    let mut arg = StackColl::new(dict);
    if dict {
        // SAFETY: `list` is a realm_list; `arg` receives the returned value.
        unsafe { collection_get_dictionary(arg.ptr(), coll(list), path.as_ptr()) };
    } else {
        // SAFETY: as above.
        unsafe { collection_get_list(arg.ptr(), coll(list), path.as_ptr()) };
    }
    arg.live = true;
    let p = g.release();
    let r = refs();
    let vt = if dict { r.vt_realm_dictionary } else { r.vt_realm_list };
    // SAFETY: `p` is unconstructed and `arg` live.
    unsafe { construct_wrapper(p, &mut arg, vt) };
    p
}

/// `new realm_object_t({list->get_realm(), obj()})`: the wrapper first,
/// then `obj` (the List accessor that makes the object), then a temporary
/// `Object` that the base is move-constructed from.
///
/// # Safety
/// `list` is a `realm_list` or `realm_dictionary`; `obj` fills the `Obj` it is given.
pub(super) unsafe fn new_object(list: *const u8, obj: impl FnOnce(*mut Obj)) -> *mut u8 {
    let g = NewGuard::alloc(size_of::<ObjectWrapper>());
    let mut o = MaybeUninit::<Obj>::uninit();
    obj(o.as_mut_ptr());
    // SAFETY: `list` is a realm_list and `o` was filled by `obj`.
    unsafe { build_object(g, list, o.as_ptr()) }
}

/// `Object(list->get_realm(), o)` into a temporary, then the `realm_object`
/// constructor from it.
///
/// # Safety
/// `list` is a `realm_list` or `realm_dictionary` (the accessor, and its
/// realm, sit at the same offsets in both), `o` a constructed `Obj`.
pub(super) unsafe fn build_object(g: NewGuard, list: *const u8, o: *const Obj) -> *mut u8 {
    let realm = coll(list).wrapping_add(COLLECTION_REALM) as *const [usize; 2];
    let mut tmp = StackObject { buf: [0; OBJECT_SIZE], live: false };
    // SAFETY: `realm` is the list's shared_ptr<Realm>, `o` a valid Obj and
    // `tmp.buf` unconstructed.
    unsafe { object_c1_obj(tmp.buf.as_mut_ptr(), realm, o.cast()) };
    tmp.live = true;
    let p = g.release();
    let w = p.cast::<ObjectWrapper>();
    // SAFETY: `p` is an unconstructed 0x78-byte block and `tmp` live; the
    // vtable address is only stored.
    unsafe {
        (&raw mut (*w).base.cookie).write(WRAPC_COOKIE);
        object_c1_move(p.wrapping_add(offset_of!(ObjectWrapper, object)), tmp.buf.as_mut_ptr());
        (&raw mut (*w).base.vptr).write(refs().vt_realm_object.wrapping_add(VT_ADDRESS_POINT));
    }
    p
}

/// `bool realm_list_size(const realm_list_t*, size_t* out_size)`
///
/// # Safety
/// `list` is a `realm_list`; `out_size` is null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_size(list: *const u8, out_size: *mut usize) -> bool {
    wrap_err(|| {
        // SAFETY: `list` is a realm_list.
        let size = unsafe { collection_size(coll(list)) };
        if !out_size.is_null() {
            // SAFETY: non-null out-parameters are writable.
            unsafe { *out_size = size };
        }
        true
    })
}

/// `bool realm_list_get_property(const realm_list_t*, realm_property_info_t*)`:
/// `REALM_TERMINATE("Not implemented yet.")`.
///
/// # Safety
/// Always terminates.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_get_property(_list: *const u8, _out: *mut u8) -> bool {
    let mut none = [0usize; 2];
    // SAFETY: both strings are NUL-terminated and the list of printables
    // is empty.
    unsafe { terminate(c"Not implemented yet.".as_ptr().cast(), LIST_CPP.as_ptr(), 38, &mut none) }
}

/// `bool realm_list_get(const realm_list_t*, size_t index, realm_value_t* out_value)`
///
/// # Safety
/// `list` is a `realm_list`; `out_value` is null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_get(list: *const u8, index: usize, out_value: *mut RealmValue) -> bool {
    wrap_err(|| {
        let mut val = M::NULL;
        // SAFETY: `list` is a realm_list; `val` receives the Mixed.
        unsafe {
            collection_verify_attached(coll(list));
            list_get_any(&mut val, coll(list), index);
        }
        if !out_value.is_null() {
            // SAFETY: `val` came from the list; the out-parameter is writable.
            unsafe { *out_value = to_capi(&val) };
        }
        true
    })
}

/// `bool realm_list_find(const realm_list_t*, const realm_value_t*, size_t* out_index, bool* out_found)`:
/// the out-parameters are reset before anything can throw; a value the
/// list cannot hold is an error (unlike `realm_set_find`).
///
/// # Safety
/// `list` is a `realm_list`, `value` readable; the out-parameters are null
/// or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_find(
    list: *const u8,
    value: *const RealmValue,
    out_index: *mut usize,
    out_found: *mut bool,
) -> bool {
    if !out_index.is_null() {
        // SAFETY: non-null out-parameters are writable.
        unsafe { *out_index = usize::MAX };
    }
    if !out_found.is_null() {
        // SAFETY: as above.
        unsafe { *out_found = false };
    }
    wrap_err(|| {
        // SAFETY: `list` is a realm_list.
        unsafe { collection_verify_attached(coll(list)) };
        // SAFETY: `value` is readable.
        let val = unsafe { from_capi(value.read()) };
        // SAFETY: `list` is a realm_list.
        let index = unsafe {
            check_value_assignable(coll(list), &val);
            list_find_any(coll(list), val)
        };
        if !out_index.is_null() {
            // SAFETY: non-null out-parameters are writable.
            unsafe { *out_index = index };
        }
        if !out_found.is_null() {
            // SAFETY: as above; `list` is a realm_list.
            unsafe { *out_found = index < collection_size(coll(list)) };
        }
        true
    })
}

/// `bool realm_list_insert(realm_list_t*, size_t index, realm_value_t)`
///
/// # Safety
/// `list` is a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_insert(list: *mut u8, index: usize, value: RealmValue) -> bool {
    wrap_err(|| {
        // SAFETY: `value` is a by-value realm_value_t.
        let val = unsafe { from_capi(value) };
        // SAFETY: `list` is a realm_list.
        unsafe {
            check_value_assignable(coll(list), &val);
            list_insert_any(coll(list), index, val);
        }
        true
    })
}

/// `bool realm_list_set(realm_list_t*, size_t index, realm_value_t)`
///
/// # Safety
/// `list` is a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_set(list: *mut u8, index: usize, value: RealmValue) -> bool {
    wrap_err(|| {
        // SAFETY: `value` is a by-value realm_value_t.
        let val = unsafe { from_capi(value) };
        // SAFETY: `list` is a realm_list.
        unsafe {
            check_value_assignable(coll(list), &val);
            list_set_any(coll(list), index, val);
        }
        true
    })
}

/// `list->insert_collection(index, ty)` / `set_collection`, then the nested
/// accessor; the first path element is gone before the second is built.
///
/// # Safety
/// `list` is a `realm_list`.
unsafe fn make_then_get(list: *mut u8, index: usize, set: bool, dict: bool) -> *mut u8 {
    wrap_err(|| {
        let ty = if dict { COLLECTION_TYPE_DICTIONARY } else { COLLECTION_TYPE_LIST };
        {
            // This element is gone before `new_nested` builds its own.
            let path = PathElement::index(index);
            if set {
                // SAFETY: `list` is a realm_list, `path` a live PathElement.
                unsafe { collection_set_collection(coll(list), path.as_ptr(), ty) };
            } else {
                // SAFETY: as above.
                unsafe { collection_insert_collection(coll(list), path.as_ptr(), ty) };
            }
        }
        // SAFETY: `list` is a realm_list.
        Ptr(unsafe { new_nested(list, index, dict) })
    })
    .0
}

/// `realm_list_t* realm_list_insert_list(realm_list_t*, size_t index)`
///
/// # Safety
/// `list` is a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_insert_list(list: *mut u8, index: usize) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { make_then_get(list, index, false, false) }
}

/// `realm_dictionary_t* realm_list_insert_dictionary(realm_list_t*, size_t index)`
///
/// # Safety
/// `list` is a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_insert_dictionary(list: *mut u8, index: usize) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { make_then_get(list, index, false, true) }
}

/// `realm_list_t* realm_list_set_list(realm_list_t*, size_t index)`
///
/// # Safety
/// `list` is a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_set_list(list: *mut u8, index: usize) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { make_then_get(list, index, true, false) }
}

/// `realm_dictionary_t* realm_list_set_dictionary(realm_list_t*, size_t index)`
///
/// # Safety
/// `list` is a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_set_dictionary(list: *mut u8, index: usize) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    unsafe { make_then_get(list, index, true, true) }
}

/// `realm_list_t* realm_list_get_list(realm_list_t*, size_t index)`
///
/// # Safety
/// `list` is a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_get_list(list: *mut u8, index: usize) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    wrap_err(|| Ptr(unsafe { new_nested(list, index, false) })).0
}

/// `realm_dictionary_t* realm_list_get_dictionary(realm_list_t*, size_t index)`
///
/// # Safety
/// `list` is a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_get_dictionary(list: *mut u8, index: usize) -> *mut u8 {
    // SAFETY: forwarded caller contract.
    wrap_err(|| Ptr(unsafe { new_nested(list, index, true) })).0
}

/// `bool realm_list_move(realm_list_t*, size_t from_index, size_t to_index)`
///
/// # Safety
/// `list` is a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_move(list: *mut u8, from_index: usize, to_index: usize) -> bool {
    wrap_err(|| {
        // SAFETY: `list` is a realm_list.
        unsafe { list_move(coll(list), from_index, to_index) };
        true
    })
}

/// `realm_object_t* realm_list_insert_embedded(realm_list_t*, size_t index)`
///
/// # Safety
/// `list` is a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_insert_embedded(list: *mut u8, index: usize) -> *mut u8 {
    wrap_err(|| {
        let make = |o: *mut Obj| {
            // SAFETY: `list` is a realm_list; `o` is the sret slot for the
            // returned Obj.
            unsafe { list_insert_embedded(o, coll(list), index) };
        };
        // SAFETY: `list` is a realm_list and `make` fills the Obj.
        Ptr(unsafe { new_object(list, make) })
    })
    .0
}

/// `realm_object_t* realm_list_set_embedded(realm_list_t*, size_t index)`
///
/// # Safety
/// `list` is a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_set_embedded(list: *mut u8, index: usize) -> *mut u8 {
    wrap_err(|| {
        // SAFETY: `list` is a realm_list.
        unsafe { collection_verify_attached(coll(list)) };
        let make = |o: *mut Obj| {
            // SAFETY: `list` is a realm_list; `o` is the sret slot for the
            // returned Obj.
            unsafe { list_set_embedded(o, coll(list), index) };
        };
        // SAFETY: `list` is a realm_list and `make` fills the Obj.
        Ptr(unsafe { new_object(list, make) })
    })
    .0
}

/// `realm_object_t* realm_list_get_linked_object(realm_list_t*, size_t index)`:
/// the object is fetched first and the wrapper allocated only for a
/// non-null one (`Obj::operator bool`: a table reference is held).
///
/// # Safety
/// `list` is a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_get_linked_object(list: *mut u8, index: usize) -> *mut u8 {
    wrap_err(|| {
        let mut o = MaybeUninit::<Obj>::uninit();
        // SAFETY: `list` is a realm_list; `o` is the sret slot.
        unsafe {
            collection_verify_attached(coll(list));
            list_get_object(o.as_mut_ptr(), coll(list), index);
        }
        // SAFETY: `list_get_object` constructed `o`.
        let o = unsafe { o.assume_init() };
        if o.table.table.is_null() && o.table.version == 0 {
            return Ptr(core::ptr::null_mut());
        }
        let g = NewGuard::alloc(size_of::<ObjectWrapper>());
        // SAFETY: `list` is a realm_list and `o` a constructed Obj.
        Ptr(unsafe { build_object(g, list, &o) })
    })
    .0
}

/// `bool realm_list_erase(realm_list_t*, size_t index)`: `List::remove`.
///
/// # Safety
/// `list` is a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_erase(list: *mut u8, index: usize) -> bool {
    wrap_err(|| {
        // SAFETY: `list` is a realm_list.
        unsafe { list_remove(coll(list), index) };
        true
    })
}

/// `bool realm_list_clear(realm_list_t*)`: `List::remove_all()`.
///
/// # Safety
/// `list` is a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_clear(list: *mut u8) -> bool {
    wrap_err(|| {
        // SAFETY: `list` is a realm_list.
        unsafe { list_remove_all(coll(list)) };
        true
    })
}

/// `bool realm_list_remove_all(realm_list_t*)`: `List::delete_all()`.
///
/// # Safety
/// `list` is a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_remove_all(list: *mut u8) -> bool {
    wrap_err(|| {
        // SAFETY: `list` is a realm_list.
        unsafe { list_delete_all(coll(list)) };
        true
    })
}

/// `realm_list_t* realm_list_from_thread_safe_reference(const realm_t*, realm_thread_safe_reference_t*)`
///
/// # Safety
/// `realm` is a `realm_t`; `tsr` is null or a `realm_thread_safe_reference`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_from_thread_safe_reference(realm: *const u8, tsr: *mut u8) -> *mut u8 {
    wrap_err(|| {
        let r = refs();
        // dynamic_cast<realm_list::thread_safe_reference*>(tsr); without the
        // class's typeinfo in the link no such object can exist.
        let ltsr = if tsr.is_null() || r.ti_list_tsr.is_null() {
            core::ptr::null_mut()
        } else {
            // SAFETY: `tsr` is a polymorphic realm_thread_safe_reference.
            unsafe { __dynamic_cast(tsr, r.ti_tsr, r.ti_list_tsr, 0) }
        };
        if ltsr.is_null() {
            // SAFETY: throws a LogicError; nothing is held yet.
            unsafe { throw_tsr_mismatch() };
        }
        let mut list = StackColl::new(false);
        // SAFETY: `ltsr` is a realm_list::thread_safe_reference, `realm` a
        // realm_t, `list` unconstructed.
        unsafe { tsr_resolve_list(list.ptr(), ltsr.wrapping_add(TSR_BASE), realm.wrapping_add(REALM_SP)) };
        list.live = true;
        // SAFETY: `list` is live.
        Ptr(unsafe { new_list_wrapper(&mut list) })
    })
    .0
}

/// `bool realm_list_resolve_in(const realm_list_t*, const realm_t*, realm_list_t** resolved)`:
/// `NoSuchTable` and `KeyNotFound` resolve to null.
///
/// # Safety
/// `from_list` is a `realm_list`, `target_realm` a `realm_t`, `resolved`
/// writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_resolve_in(
    from_list: *const u8,
    target_realm: *const u8,
    resolved: *mut *mut u8,
) -> bool {
    wrap_err(|| {
        let caught = catch_resolve_errors(|| {
            let mut frozen = StackColl::new(false);
            let realm = target_realm.wrapping_add(REALM_SP) as *const [usize; 2];
            // SAFETY: `from_list` is a realm_list, `realm` the target's
            // shared_ptr<Realm>, `frozen` unconstructed.
            unsafe { list_freeze(frozen.ptr(), coll(from_list), realm) };
            frozen.live = true;
            // SAFETY: `frozen` is live.
            let out = if unsafe { collection_is_valid(frozen.ptr()) } {
                // SAFETY: `frozen` is live.
                unsafe { new_list_wrapper(&mut frozen) }
            } else {
                core::ptr::null_mut()
            };
            // SAFETY: `resolved` is writable.
            unsafe { *resolved = out };
        });
        if caught {
            // SAFETY: `resolved` is writable.
            unsafe { *resolved = core::ptr::null_mut() };
        }
        true
    })
}

/// `bool realm_list_is_valid(const realm_list_t*)`
///
/// # Safety
/// `list` is null or a `realm_list`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_list_is_valid(list: *const u8) -> bool {
    if list.is_null() {
        return false;
    }
    // SAFETY: `list` is a realm_list.
    unsafe { collection_is_valid(coll(list)) }
}
