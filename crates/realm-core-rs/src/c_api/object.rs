//! `object-store/c_api/object.cpp`: the `realm_object_*`, `realm_get_*` and
//! `realm_set_*` entry points.
//!
//! A `realm_object` is a `WrapC` (vptr, cookie) followed by an `Object`
//! (0x68 bytes, no vptr of its own); its handle class lives in `handles.rs`.
//! The collection handles built here (`realm_list`, `realm_dictionary`,
//! `realm_set`) are `WrapC` followed by the 0x50-byte accessor.
//!
//! Allocation order follows the oracle, which depends on how each
//! `new`-expression's argument is spelled:
//!
//! * `new realm_object_t{std::move(object)}` for a named `object`: the
//!   `Object` exists first, then `operator new`, then the by-value argument
//!   is move-constructed from it and the base from the argument.
//! * `new realm_object_t{Object{...}}` (and the collection counterparts):
//!   `operator new` first, then the temporary is built straight into the
//!   by-value argument, which the base is move-constructed from.
//!
//! In both cases the wrapper is freed again if building the argument throws.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::conversion::{check_value_assignable_in, from_capi, report_type_mismatch, schema_for_table, to_capi, RealmValue};
use super::dictionary::{ResultsWrapper, StackResults};
use super::list::{
    construct_wrapper, CollectionWrapper, NewGuard, StackColl, WrapC, COLLECTION_TYPE_DICTIONARY, COLLECTION_TYPE_LIST,
    VT_ADDRESS_POINT, WRAPC_COOKIE,
};
use super::set::{catch_resolve_errors, throw_tsr_mismatch, Ptr};
use super::wrap_err;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::array_string_short::StringData;
use crate::collection_parent::M;
use crate::cxx::PendingException;
use crate::obj::{Obj, TRef};
use crate::object_store::collection::collection_c1_obj;
use crate::object_store::object::{
    object_c1_copy, object_c1_move, object_c1_obj, object_d1, object_freeze, object_verify_attached,
    throw_missing_primary_key,
};
use crate::object_store::results::{results_move_c1, results_table_c1};
use crate::object_store::set::{set_c1_move, set_d2};
use crate::table_ref::{const_table_ref_arrow, table_ref_arrow, table_ref_deref, TableRefRepr};
use core::mem::{offset_of, size_of};

/// `sizeof(Object)`.
const OBJECT_SIZE: usize = 0x68;
/// `sizeof(object_store::Set)`.
const SET_SIZE: usize = 0x50;
/// The wrapped collection's vptr, as an offset from the wrapper vtable's
/// primary address point.
const VT_SECONDARY: usize = 0x40;
/// `realm_object::thread_safe_reference`: `realm_thread_safe_reference`
/// (vptr, cookie), then its `ThreadSafeReference` base.
const TSR_BASE: usize = 0x10;
/// The null `ColKey` / `ObjKey` / `TableKey`.
const NULL_COL_KEY: i64 = i64::MAX;
const NULL_OBJ_KEY: i64 = -1;
const NULL_TABLE_KEY: u32 = 0x7fff_ffff;
// `ColKey` bits: the type at 16..22, the attributes above.
const COL_TYPE_SHIFT: u32 = 16;
const COL_TYPE_MASK: i64 = 0x3f;
const COL_TYPE_MIXED: i64 = 6;
const COL_ATTR_NULLABLE: i64 = 0x0400_0000;
const COL_ATTR_LIST: i64 = 0x0800_0000;
const COL_ATTR_DICTIONARY: i64 = 0x1000_0000;
const COL_ATTR_SET: i64 = 0x2000_0000;
const COL_ATTR_COLLECTION: i64 = COL_ATTR_LIST | COL_ATTR_DICTIONARY | COL_ATTR_SET;
/// `Mixed::m_type` of a `type_Link` value (`DataType + 1`).
const M_LINK: u32 = 13;
/// `Mixed::m_type` of a `type_TypedLink` value.
const M_TYPED_LINK: u32 = 17;
/// `Table::UpdateMode::all`, the mode of the two-argument
/// `create_object_with_primary_key`.
const UPDATE_MODE_ALL: i32 = 2;

/// `class Object`: the realm, the `Obj`, the schema and the notifier handle.
#[repr(C)]
struct ObjectRepr {
    realm: [usize; 2],
    obj: Obj,
    object_schema: *const u8,
    notifier: [usize; 2],
}
const _: () = assert!(size_of::<ObjectRepr>() == OBJECT_SIZE);
const _: () = assert!(offset_of!(ObjectRepr, obj) == 0x10 && offset_of!(ObjectRepr, object_schema) == 0x50);

/// `realm_object`: `WrapC`, then the `Object`.
#[repr(C)]
struct RealmObject {
    base: WrapC,
    object: ObjectRepr,
}
const _: () = assert!(size_of::<RealmObject>() == 0x78 && offset_of!(RealmObject, object) == 0x10);

/// `realm_t`: `WrapC`, then its `shared_ptr<Realm>`.
#[repr(C)]
struct RealmT {
    base: WrapC,
    realm: [usize; 2],
}
const _: () = assert!(size_of::<RealmT>() == 0x20 && offset_of!(RealmT, realm) == 0x10);

/// `realm_set`: `WrapC`, then the `object_store::Set`.
#[repr(C)]
struct SetWrapper {
    base: WrapC,
    set: [usize; SET_SIZE / 8],
}
const _: () = assert!(size_of::<SetWrapper>() == 0x60 && offset_of!(SetWrapper, set) == 0x10);

extern "C" {
    #[link_name = "_ZTV12realm_object"]
    static VT_REALM_OBJECT: u8;
    #[link_name = "_ZTV10realm_list"]
    static VT_REALM_LIST: u8;
    #[link_name = "_ZTV16realm_dictionary"]
    static VT_REALM_DICTIONARY: u8;
    #[link_name = "_ZTV9realm_set"]
    static VT_REALM_SET: u8;
    #[link_name = "_ZTI27realm_thread_safe_reference"]
    static TI_TSR: u8;
    #[link_name = "_ZTIN12realm_object21thread_safe_referenceE"]
    static TI_OBJECT_TSR: u8;

    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
    // The C signature; older modules declare it returning `*mut u8`.
    #[allow(clashing_extern_declarations)]
    fn malloc(size: usize) -> *mut core::ffi::c_void;
}

extern "C-unwind" {
    // `ThreadSafeReference` is not ported (thread_safe_reference.cpp).
    #[link_name = "_ZN5realm19ThreadSafeReference7resolveINS_6ObjectEEET_RKSt10shared_ptrINS_5RealmEE"]
    fn tsr_resolve_object(ret: *mut u8, this: *mut u8, realm: *const [usize; 2]) -> *mut u8;
}

// `vtable for realm_results` is still emitted only by unported c_api
// objects, so it stays a weak reference read through a data word.
core::arch::global_asm!(
    r#"
    .weak _ZTV13realm_results
    .section .data.rel.ro.realm_rs_capi_object_refs,"aw"
    .p2align 3
    .globl realm_rs_capi_object_refs
    .hidden realm_rs_capi_object_refs
realm_rs_capi_object_refs:
    .quad _ZTV13realm_results
    .text
"#,
    options(att_syntax)
);

extern "C" {
    static realm_rs_capi_object_refs: *const u8;
}

const OBJECT_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/object.cpp\0");
const NATIVE_COPY_LINE: i64 = 155;
const NATIVE_MOVE_LINE: i64 = 165;
const NATIVE_SIZE_ASSERT: &[u8] = b"Assertion failed: n == sizeof(Object)\0";

/// The primary address point of vtable `vt`.
fn vptr(vt: &u8) -> *const u8 {
    (vt as *const u8).wrapping_add(VT_ADDRESS_POINT)
}

/// The `Object` inside a `realm_object`.
fn object_of(o: *const u8) -> *mut u8 {
    o.wrapping_add(offset_of!(RealmObject, object)) as *mut u8
}

/// The `Obj` inside a `realm_object`.
fn obj_of(o: *const u8) -> *mut Obj {
    object_of(o).wrapping_add(offset_of!(ObjectRepr, obj)).cast()
}

/// `object->get_realm()`: the `shared_ptr<Realm>` of a `realm_object`.
fn object_realm(o: *const u8) -> *const [usize; 2] {
    object_of(o).cast_const().cast()
}

/// The `shared_ptr<Realm>` of a `realm_t`.
fn realm_sp(r: *const u8) -> *const [usize; 2] {
    r.wrapping_add(offset_of!(RealmT, realm)).cast()
}

/// The `Realm*` a `shared_ptr<Realm>` holds.
///
/// # Safety
/// `sp` points at a live `shared_ptr<Realm>`.
unsafe fn realm_ptr(sp: *const [usize; 2]) -> *mut u8 {
    // SAFETY: caller contract.
    unsafe { (*sp)[0] as *mut u8 }
}

/// `TableRef` as the `TableRef` accessors take it.
fn table_ref(t: TRef) -> TableRefRepr {
    TableRefRepr { m_table: t.ptr, m_instance_version: t.ver }
}

/// `TableKey Table::get_key() const`.
///
/// # Safety
/// `t` is a live `Table`.
unsafe fn table_key(t: *const u8) -> u32 {
    // SAFETY: caller contract; `m_key` lies inside the table.
    unsafe { t.add(L::Table_m_key).cast::<u32>().read() }
}

/// `rlm.read_group().get_table(TableKey(key))` for the `Realm` behind `sp`.
///
/// # Safety
/// `sp` points at a live `shared_ptr<Realm>`.
unsafe fn get_table(sp: *const [usize; 2], key: u32) -> TableRefRepr {
    // SAFETY: caller contract.
    let t = unsafe {
        let g = crate::object_store::shared_realm::read_group(realm_ptr(sp));
        crate::transaction::group_get_table(g, key)
    };
    TableRefRepr { m_table: t.table, m_instance_version: t.version }
}

fn m_to_mixed(m: M) -> Mixed {
    Mixed { m_type: m.m_type, _pad: 0, w: m.w }
}
fn mixed_to_m(m: &Mixed) -> M {
    M { m_type: m.m_type, _pad: 0, w: m.w }
}

/// `ColKey::get_type()`.
fn col_type(col: i64) -> i64 {
    (col >> COL_TYPE_SHIFT) & COL_TYPE_MASK
}

/// A copy of a `shared_ptr<Realm>` (a by-value argument), released with the
/// scope. Declared before the accessor it is handed to, so the accessor is
/// destroyed first; the stack accessors are never moved (they may point into
/// themselves), only dropped where they lie.
struct SpCopy([*mut u8; 2]);
impl SpCopy {
    /// # Safety
    /// `src` points at a live `shared_ptr`.
    unsafe fn new(src: *const [usize; 2]) -> Self {
        // SAFETY: caller contract.
        let [p, cb] = unsafe { *src };
        if cb != 0 {
            // SAFETY: `cb` is the live control block of `src`.
            unsafe { crate::db::sp_add_ref(cb as *mut u8) };
        }
        SpCopy([p as *mut u8, cb as *mut u8])
    }
    fn ptr(&mut self) -> *mut [usize; 2] {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for SpCopy {
    fn drop(&mut self) {
        if !self.0[1].is_null() {
            // SAFETY: the reference taken in `new` (or handed over by a
            // callee that left the pointer in place) is released once.
            unsafe { crate::db::sp_release(self.0[1]) }
        }
    }
}

/// A stack `Object`, destroyed with the scope once constructed.
#[repr(C, align(8))]
struct StackObject {
    buf: [u8; OBJECT_SIZE],
    live: bool,
}
impl StackObject {
    fn new() -> Self {
        StackObject { buf: [0; OBJECT_SIZE], live: false }
    }
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr()
    }
    fn obj(&self) -> *const Obj {
        self.buf.as_ptr().wrapping_add(offset_of!(ObjectRepr, obj)).cast()
    }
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

/// A stack `object_store::Set`, destroyed with the scope once constructed.
#[repr(C, align(8))]
struct StackSet {
    buf: [u8; SET_SIZE],
    live: bool,
}
impl Drop for StackSet {
    fn drop(&mut self) {
        if self.live {
            self.live = false;
            // SAFETY: `live` says a Set was constructed in `buf`.
            unsafe { set_d2(self.buf.as_mut_ptr()) }
        }
    }
}

/// An empty `FieldValues` (a `std::vector<FieldValue>`), freed with the
/// scope if a callee left storage in it.
struct EmptyFieldValues([*mut u8; 3]);
impl EmptyFieldValues {
    fn new() -> Self {
        EmptyFieldValues([core::ptr::null_mut(); 3])
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for EmptyFieldValues {
    fn drop(&mut self) {
        // SAFETY: the vector is live (null, or storage a callee left).
        unsafe { crate::cluster::field_values_d1(self.ptr()) }
    }
}

/// The `realm_object` constructor from its by-value argument `arg`: `WrapC`
/// base, the `Object` move-constructed from `arg`, then the vptr. `arg` is
/// destroyed by its owner afterwards.
///
/// # Safety
/// `p` is an unconstructed 0x78-byte allocation and `arg` holds a live
/// `Object`.
unsafe fn construct_object_wrapper(p: *mut u8, arg: &mut StackObject) {
    let w = p.cast::<RealmObject>();
    // SAFETY: `p` is a writable 0x78-byte block, `arg` live; the vtable
    // address is only stored.
    unsafe {
        (&raw mut (*w).base.cookie).write(WRAPC_COOKIE);
        object_c1_move(object_of(p), arg.ptr());
        (&raw mut (*w).base.vptr).write(vptr(&VT_REALM_OBJECT));
    }
}

/// `new realm_object_t{std::move(object)}` for a named, live `object`.
fn new_object_named(object: &mut StackObject) -> *mut u8 {
    let g = NewGuard::alloc(size_of::<RealmObject>());
    let mut arg = StackObject::new();
    // SAFETY: `object` is live (the callers construct it), `arg` unconstructed.
    unsafe { object_c1_move(arg.ptr(), object.ptr()) };
    arg.live = true;
    let p = g.release();
    // SAFETY: `p` is unconstructed and `arg` live.
    unsafe { construct_object_wrapper(p, &mut arg) };
    p
}

/// `new realm_object_t{Object{realm, o}}` (or `({realm, o})`): the wrapper
/// first, then the `Object` straight into the by-value argument.
///
/// # Safety
/// `realm` points at a live `shared_ptr<Realm>` and `o` at a constructed `Obj`.
unsafe fn new_object_from(realm: *const [usize; 2], o: *const Obj) -> *mut u8 {
    let g = NewGuard::alloc(size_of::<RealmObject>());
    let mut arg = StackObject::new();
    // SAFETY: caller contract; `arg` is unconstructed.
    unsafe { object_c1_obj(arg.ptr(), realm, o.cast()) };
    arg.live = true;
    let p = g.release();
    // SAFETY: `p` is unconstructed and `arg` live.
    unsafe { construct_object_wrapper(p, &mut arg) };
    p
}

/// `Object{realm, o}` into the named local `object`.
///
/// # Safety
/// As for [`new_object_from`]; `object` is unconstructed.
unsafe fn make_object(object: &mut StackObject, realm: *const [usize; 2], o: *const Obj) {
    // SAFETY: caller contract.
    unsafe { object_c1_obj(object.ptr(), realm, o.cast()) };
    object.live = true;
}

/// `new realm_list_t{List{object->get_realm(), obj, col}}` (or the
/// dictionary counterpart): the wrapper, then a copy of the realm pointer
/// for the by-value argument, then the accessor in place; the accessor is
/// destroyed before the (moved-from) realm argument.
///
/// # Safety
/// `object` is a `realm_object`.
unsafe fn new_collection(object: *const u8, col: i64, dict: bool) -> *mut u8 {
    let g = NewGuard::alloc(size_of::<CollectionWrapper>());
    // SAFETY: `object` is a realm_object.
    let mut sp = unsafe { SpCopy::new(object_realm(object)) };
    let mut arg = StackColl::new(dict);
    // SAFETY: `arg` is unconstructed; `sp` is handed over by value.
    unsafe { collection_c1_obj(arg.ptr(), sp.ptr(), obj_of(object).cast(), col) };
    arg.live = true;
    let p = g.release();
    let vt = if dict {
        // SAFETY: only the address of the vtable is taken.
        unsafe { &VT_REALM_DICTIONARY }
    } else {
        // SAFETY: as above.
        unsafe { &VT_REALM_LIST }
    };
    // SAFETY: `p` is unconstructed and `arg` live.
    unsafe { construct_wrapper(p, &mut arg, (vt as *const u8).cast()) };
    p
}

/// `new realm_set_t{object_store::Set{object->get_realm(), obj, col}}`, in
/// the order of [`new_collection`].
///
/// # Safety
/// `object` is a `realm_object`.
unsafe fn new_set(object: *const u8, col: i64) -> *mut u8 {
    let g = NewGuard::alloc(size_of::<SetWrapper>());
    // SAFETY: `object` is a realm_object.
    let mut sp = unsafe { SpCopy::new(object_realm(object)) };
    let mut arg = StackSet { buf: [0; SET_SIZE], live: false };
    // SAFETY: `arg` is unconstructed; `sp` is handed over by value.
    unsafe { collection_c1_obj(arg.buf.as_mut_ptr(), sp.ptr(), obj_of(object).cast(), col) };
    arg.live = true;
    let p = g.release();
    let w = p.cast::<SetWrapper>();
    let dst = p.wrapping_add(offset_of!(SetWrapper, set));
    // SAFETY: `p` is an unconstructed 0x60-byte block and `arg` live; the
    // vtable addresses are only stored.
    unsafe {
        (&raw mut (*w).base.cookie).write(WRAPC_COOKIE);
        set_c1_move(dst, arg.buf.as_mut_ptr());
        let primary = vptr(&VT_REALM_SET);
        (&raw mut (*w).base.vptr).write(primary);
        dst.cast::<*const u8>().write(primary.wrapping_add(VT_SECONDARY));
    }
    p
}

/// `object->verify_attached()`.
///
/// # Safety
/// `object` is a `realm_object`.
unsafe fn verify_attached(object: *const u8) {
    // SAFETY: caller contract.
    unsafe { object_verify_attached(object_of(object)) }
}

/// `throw PropertyTypeMismatch{schema.name, table->get_column_name(col)}`
/// for the table `table` refers to.
///
/// # Safety
/// `object` is a `realm_object`; `table` refers to its table.
unsafe fn throw_collection_mismatch(object: *const u8, table: &TableRefRepr, col: i64) -> ! {
    // SAFETY: caller contract.
    unsafe {
        let t = table_ref_arrow(table);
        report_type_mismatch(realm_ptr(object_realm(object)), t, col)
    }
}

/// `bool realm_get_num_objects(const realm_t*, realm_class_key_t, size_t* out_count)`
///
/// # Safety
/// `realm` is a `realm_t`; `out_count` is null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_num_objects(realm: *const u8, key: u32, out_count: *mut usize) -> bool {
    wrap_err(|| {
        // SAFETY: `realm` is a realm_t.
        let table = unsafe { get_table(realm_sp(realm), key) };
        if !out_count.is_null() {
            // SAFETY: `table` came from the group; `out_count` is writable.
            unsafe { *out_count = crate::table::objects::size(table_ref_arrow(&table)) };
        }
        true
    })
}

/// `realm_object_t* realm_get_object(const realm_t*, realm_class_key_t, realm_object_key_t)`
///
/// # Safety
/// `realm` is a `realm_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_object(realm: *const u8, tbl_key: u32, obj_key: i64) -> *mut u8 {
    wrap_err(|| {
        let sp = realm_sp(realm);
        let mut object = StackObject::new();
        // SAFETY: `realm` is a realm_t; the table comes from its group.
        unsafe {
            let table = get_table(sp, tbl_key);
            let o = crate::obj::table_get_object(table_ref_arrow(&table), obj_key);
            make_object(&mut object, sp, &o);
        }
        Ptr(new_object_named(&mut object))
    })
    .0
}

/// `bool realm_object_get_parent(const realm_object_t*, realm_object_t** parent, realm_class_key_t* class_key)`
///
/// # Safety
/// `object` is a `realm_object`; `parent` and `class_key` are null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_get_parent(object: *const u8, parent: *mut *mut u8, class_key: *mut u32) -> bool {
    wrap_err(|| {
        let mut obj = Obj::null();
        // SAFETY: `object` is a realm_object; `obj` receives the result.
        unsafe { crate::obj::get_parent_object(&mut obj, obj_of(object)) };
        if !class_key.is_null() {
            let table = table_ref(obj.table);
            // SAFETY: `table` is the parent's table; `class_key` is writable.
            unsafe { *class_key = table_key(table_ref_arrow(&table)) };
        }
        if !parent.is_null() {
            // SAFETY: `object` is a realm_object, `obj` constructed; `parent`
            // is writable.
            unsafe { *parent = new_object_from(object_realm(object), &obj) };
        }
        true
    })
}

/// `realm_object_t* realm_object_find_with_primary_key(const realm_t*, realm_class_key_t, realm_value_t pk, bool* out_found)`
///
/// # Safety
/// `realm` is a `realm_t`; `out_found` is null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_find_with_primary_key(
    realm: *const u8,
    class_key: u32,
    pk: RealmValue,
    out_found: *mut bool,
) -> *mut u8 {
    let set_found = |found: bool| {
        if !out_found.is_null() {
            // SAFETY: `out_found` is writable.
            unsafe { *out_found = found };
        }
    };
    wrap_err(|| {
        let sp = realm_sp(realm);
        // SAFETY: `realm` is a realm_t.
        let table = unsafe { get_table(sp, class_key) };
        // SAFETY: `pk` is a caller-initialized realm_value_t.
        let pk_val = unsafe { from_capi(pk) };
        // SAFETY: `table` came from the group.
        let pk_col = unsafe { crate::table::objects::get_primary_key_column(table_ref_arrow(&table)) };
        if pk_val.m_type == 0 {
            if pk_col & COL_ATTR_NULLABLE == 0 {
                set_found(false);
                return Ptr(core::ptr::null_mut());
            }
        } else if i64::from(pk_val.m_type - 1) != col_type(pk_col) && col_type(pk_col) != COL_TYPE_MIXED {
            set_found(false);
            return Ptr(core::ptr::null_mut());
        }
        // SAFETY: as above.
        let obj_key = unsafe { crate::table::objects::find_primary_key(table_ref_arrow(&table), m_to_mixed(pk_val)) };
        if obj_key == NULL_OBJ_KEY {
            set_found(false);
            return Ptr(core::ptr::null_mut());
        }
        set_found(true);
        // SAFETY: as above; `sp` is the realm's shared_ptr.
        unsafe {
            let o = crate::obj::table_get_object(table_ref_arrow(&table), obj_key);
            Ptr(new_object_from(sp, &o))
        }
    })
    .0
}

/// `realm_results_t* realm_object_find_all(const realm_t*, realm_class_key_t)`
///
/// # Safety
/// `realm` is a `realm_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_find_all(realm: *const u8, key: u32) -> *mut u8 {
    wrap_err(|| {
        let r = realm_sp(realm);
        // SAFETY: `realm` is a realm_t.
        let table = unsafe { get_table(r, key) };
        let g = NewGuard::alloc(size_of::<ResultsWrapper>());
        // SAFETY: `r` is the realm's shared_ptr.
        let mut sp = unsafe { SpCopy::new(r) };
        let mut arg = StackResults::new();
        // SAFETY: `arg` is unconstructed; `sp` is handed over by value.
        unsafe { results_table_c1(arg.ptr(), sp.ptr().cast(), table) };
        arg.live = true;
        let p = g.release();
        let w = p.cast::<ResultsWrapper>();
        // SAFETY: `p` is an unconstructed 0x2e0-byte block and `arg` live; the
        // vtable address is only stored.
        unsafe {
            (&raw mut (*w).cookie).write(WRAPC_COOKIE);
            results_move_c1(p.wrapping_add(offset_of!(ResultsWrapper, results)), arg.ptr());
            (&raw mut (*w).vptr).write(realm_rs_capi_object_refs.wrapping_add(VT_ADDRESS_POINT));
        }
        Ptr(p)
    })
    .0
}

/// `realm_object_t* realm_object_create(realm_t*, realm_class_key_t)`
///
/// # Safety
/// `realm` is a `realm_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_create(realm: *mut u8, table_key: u32) -> *mut u8 {
    wrap_err(|| {
        let sp = realm_sp(realm);
        // SAFETY: `realm` is a realm_t.
        let table = unsafe { get_table(sp, table_key) };
        // SAFETY: `table` came from the group.
        if unsafe { crate::table::objects::get_primary_key_column(table_ref_arrow(&table)) } != NULL_COL_KEY {
            // SAFETY: as above; an ObjectSchema starts with its name.
            unsafe { throw_missing_primary_key(schema_for_table(realm_ptr(sp), table_key)) };
        }
        let mut obj = Obj::null();
        {
            let values = EmptyFieldValues::new();
            // SAFETY: as above; `values` is an empty vector.
            unsafe {
                crate::table::objects::create_object(&mut obj, table_ref_arrow(&table), NULL_OBJ_KEY, values.0.as_ptr().cast())
            };
        }
        let mut object = StackObject::new();
        // SAFETY: `sp` is the realm's shared_ptr and `obj` constructed.
        unsafe { make_object(&mut object, sp, &obj) };
        Ptr(new_object_named(&mut object))
    })
    .0
}

/// `realm_object_t* realm_object_create_with_primary_key(realm_t*, realm_class_key_t, realm_value_t pk)`
///
/// # Safety
/// `realm` is a `realm_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_create_with_primary_key(realm: *mut u8, table_key: u32, pk: RealmValue) -> *mut u8 {
    let mut did_create = false;
    // SAFETY: forwarded caller contract; `did_create` is writable.
    let mut object = unsafe { realm_object_get_or_create_with_primary_key(realm, table_key, pk, &mut did_create) };
    if !object.is_null() && !did_create {
        // `delete object`: the virtual deleting destructor (slot 1).
        // SAFETY: `object` is a heap realm_object; its vtable's second slot
        // is the deleting destructor.
        unsafe {
            let vt = *object.cast::<*const unsafe extern "C-unwind" fn(*mut u8)>();
            (*vt.add(1))(object);
        }
        object = wrap_err(|| {
            // SAFETY: `realm` is a realm_t; `pk` was initialized by the caller.
            unsafe { throw_object_already_exists(realm, table_key, pk) }
        })
        .0;
    }
    object
}

/// `throw ObjectAlreadyExists(shared_realm->read_group().get_class_name(TableKey(table_key)), from_capi(pk))`:
/// the exception object is allocated before the arguments are evaluated.
///
/// # Safety
/// `realm` is a `realm_t`; `pk` is initialized.
unsafe fn throw_object_already_exists(realm: *const u8, table_key: u32, pk: RealmValue) -> Ptr {
    // SAFETY: plain `__cxa_allocate_exception`; freed again on unwind.
    let pe = unsafe { PendingException::new(L::Exception_SIZE) };
    // SAFETY: caller contract.
    let pk = unsafe { from_capi(pk) };
    // SAFETY: `realm` is a realm_t; `get_class_name` checks the key.
    let name: StringData = unsafe {
        let g = crate::object_store::shared_realm::read_group(realm_ptr(realm_sp(realm)));
        let ndx = crate::group::group_key2ndx_checked(g, table_key);
        let n = crate::array_string_short::get(g.add(L::Group_m_table_names), ndx);
        crate::obj::table_name_to_class_name(n)
    };
    // SAFETY: `name` points into the group's table names.
    unsafe { crate::table::objects::throw_object_already_exists_in(pe, name, &m_to_mixed(pk)) }
}

/// `realm_object_t* realm_object_get_or_create_with_primary_key(realm_t*, realm_class_key_t, realm_value_t pk, bool* did_create)`
///
/// # Safety
/// `realm` is a `realm_t`; `did_create` is null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_get_or_create_with_primary_key(
    realm: *mut u8,
    table_key: u32,
    pk: RealmValue,
    did_create: *mut bool,
) -> *mut u8 {
    wrap_err(|| {
        let sp = realm_sp(realm);
        // SAFETY: `realm` is a realm_t.
        let table = unsafe { get_table(sp, table_key) };
        // SAFETY: `pk` was initialized by the caller.
        let pkval = m_to_mixed(unsafe { from_capi(pk) });
        if !did_create.is_null() {
            // SAFETY: `did_create` is writable.
            unsafe { *did_create = false };
        }
        let mut obj = Obj::null();
        {
            // SAFETY: `table` came from the group.
            let t = unsafe { table_ref_arrow(&table) };
            let mut values = EmptyFieldValues::new();
            // SAFETY: `values` is unconstructed vector storage; an empty
            // initializer list allocates nothing.
            unsafe { crate::cluster::field_values_c1(values.ptr(), core::ptr::null(), 0) };
            // SAFETY: `t` came from the group; `values` is a live, empty vector.
            unsafe {
                crate::table::objects::create_object_with_primary_key(
                    &mut obj,
                    t,
                    &pkval,
                    values.ptr().cast(),
                    UPDATE_MODE_ALL,
                    did_create,
                )
            };
        }
        let mut object = StackObject::new();
        // SAFETY: `sp` is the realm's shared_ptr and `obj` constructed.
        unsafe { make_object(&mut object, sp, &obj) };
        Ptr(new_object_named(&mut object))
    })
    .0
}

/// `bool realm_object_delete(realm_object_t*)`
///
/// # Safety
/// `obj` is a `realm_object`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_delete(obj: *mut u8) -> bool {
    wrap_err(|| {
        // SAFETY: `obj` is a realm_object.
        unsafe {
            verify_attached(obj);
            crate::obj::remove(obj_of(obj));
        }
        true
    })
}

/// `REALM_ASSERT_RELEASE(n == sizeof(Object))`.
fn check_native_size(n: usize, line: i64) {
    if n != OBJECT_SIZE {
        let mut values = [0usize; 2];
        // SAFETY: both strings are NUL-terminated; an empty value list.
        unsafe {
            crate::terminate::terminate(
                NATIVE_SIZE_ASSERT.as_ptr().cast(),
                OBJECT_CPP.as_ptr().cast(),
                line,
                (&raw mut values).cast(),
            )
        }
    }
}

/// `realm_object_t* _realm_object_from_native_copy(const void* pobj, size_t n)`
///
/// # Safety
/// `pobj` is a live `Object` of `n` bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn _realm_object_from_native_copy(pobj: *const u8, n: usize) -> *mut u8 {
    check_native_size(n, NATIVE_COPY_LINE);
    wrap_err(|| {
        let g = NewGuard::alloc(size_of::<RealmObject>());
        let mut arg = StackObject::new();
        // SAFETY: `pobj` is a live Object, `arg` unconstructed.
        unsafe { object_c1_copy(arg.ptr(), pobj) };
        arg.live = true;
        let p = g.release();
        // SAFETY: `p` is unconstructed and `arg` live.
        unsafe { construct_object_wrapper(p, &mut arg) };
        Ptr(p)
    })
    .0
}

/// `realm_object_t* _realm_object_from_native_move(void* pobj, size_t n)`
///
/// # Safety
/// `pobj` is a live `Object` of `n` bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn _realm_object_from_native_move(pobj: *mut u8, n: usize) -> *mut u8 {
    check_native_size(n, NATIVE_MOVE_LINE);
    wrap_err(|| {
        let g = NewGuard::alloc(size_of::<RealmObject>());
        let mut arg = StackObject::new();
        // SAFETY: `pobj` is a live Object, `arg` unconstructed.
        unsafe { object_c1_move(arg.ptr(), pobj) };
        arg.live = true;
        let p = g.release();
        // SAFETY: `p` is unconstructed and `arg` live.
        unsafe { construct_object_wrapper(p, &mut arg) };
        Ptr(p)
    })
    .0
}

/// `const void* _realm_object_get_native_ptr(realm_object_t*)`: the
/// `Object` base (null stays null).
#[no_mangle]
pub extern "C" fn _realm_object_get_native_ptr(obj: *mut u8) -> *const u8 {
    if obj.is_null() {
        core::ptr::null()
    } else {
        object_of(obj)
    }
}

/// `bool realm_object_resolve_in(const realm_object_t*, const realm_t*, realm_object_t** resolved)`:
/// a missing table or object resolves to null.
///
/// # Safety
/// `from_object` is a `realm_object`, `target_realm` a `realm_t`;
/// `resolved` is writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_resolve_in(
    from_object: *const u8,
    target_realm: *const u8,
    resolved: *mut *mut u8,
) -> bool {
    wrap_err(|| {
        let caught = catch_resolve_errors(|| {
            let mut new_obj = StackObject::new();
            {
                // SAFETY: `target_realm` is a realm_t.
                let mut sp = unsafe { SpCopy::new(realm_sp(target_realm)) };
                // SAFETY: `from_object` is a realm_object, `new_obj`
                // unconstructed; `sp` is the by-value argument.
                unsafe { object_freeze(new_obj.ptr(), object_of(from_object), sp.ptr()) };
                new_obj.live = true;
            }
            // SAFETY: `new_obj` is live.
            let valid = unsafe { crate::obj::is_valid(new_obj.obj()) };
            let r = if valid { new_object_named(&mut new_obj) } else { core::ptr::null_mut() };
            // SAFETY: `resolved` is writable.
            unsafe { *resolved = r };
        });
        if caught {
            // SAFETY: as above.
            unsafe { *resolved = core::ptr::null_mut() };
        }
        true
    })
}

/// `bool realm_object_add_int(realm_object_t*, realm_property_key_t, int64_t value)`
///
/// # Safety
/// `object` is a `realm_object`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_add_int(object: *mut u8, property_key: i64, value: i64) -> bool {
    wrap_err(|| {
        // SAFETY: `object` is a realm_object.
        unsafe {
            verify_attached(object);
            crate::obj::set::add_int(obj_of(object), property_key, value);
        }
        true
    })
}

/// `bool realm_object_is_valid(const realm_object_t*)`
///
/// # Safety
/// `obj` is a `realm_object`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_is_valid(obj: *const u8) -> bool {
    // SAFETY: `obj` is a realm_object.
    unsafe { crate::obj::is_valid(obj_of(obj)) }
}

/// `realm_object_key_t realm_object_get_key(const realm_object_t*)`
///
/// # Safety
/// `obj` is a `realm_object`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_get_key(obj: *const u8) -> i64 {
    // SAFETY: `obj` is a realm_object.
    unsafe { (*obj_of(obj)).key }
}

/// `realm_class_key_t realm_object_get_table(const realm_object_t*)`
///
/// # Safety
/// `obj` is a `realm_object`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_get_table(obj: *const u8) -> u32 {
    // SAFETY: `obj` is a realm_object.
    let table = table_ref(unsafe { (*obj_of(obj)).table });
    // SAFETY: the object's table reference.
    unsafe { table_key(table_ref_arrow(&table)) }
}

/// `realm_link_t`: `{target_table, target}`.
#[repr(C)]
pub struct RealmLink {
    target_table: u32,
    target: i64,
}

/// `realm_link_t realm_object_as_link(const realm_object_t*)`
///
/// # Safety
/// `object` is a `realm_object`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_as_link(object: *const u8) -> RealmLink {
    // SAFETY: `object` is a realm_object.
    let obj = unsafe { &*obj_of(object) };
    let table = table_ref(obj.table);
    // SAFETY: the object's table reference.
    let target_table = unsafe { table_key(table_ref_arrow(&table)) };
    RealmLink { target_table, target: obj.key }
}

/// `realm_object_t* realm_object_from_thread_safe_reference(const realm_t*, realm_thread_safe_reference_t*)`
///
/// # Safety
/// `realm` is a `realm_t`; `tsr` is null or a `realm_thread_safe_reference`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_from_thread_safe_reference(realm: *const u8, tsr: *mut u8) -> *mut u8 {
    wrap_err(|| {
        let otsr = if tsr.is_null() {
            core::ptr::null_mut()
        } else {
            // SAFETY: `tsr` is a polymorphic realm_thread_safe_reference.
            unsafe { __dynamic_cast(tsr, &TI_TSR, &TI_OBJECT_TSR, 0) }
        };
        if otsr.is_null() {
            // SAFETY: plain throw.
            unsafe { throw_tsr_mismatch() };
        }
        let mut obj = StackObject::new();
        // SAFETY: `otsr` is a realm_object::thread_safe_reference, `realm` a
        // realm_t; `obj` receives the returned Object.
        unsafe { tsr_resolve_object(obj.ptr(), otsr.add(TSR_BASE), realm_sp(realm)) };
        obj.live = true;
        Ptr(new_object_named(&mut obj))
    })
    .0
}

/// `bool realm_get_value(const realm_object_t*, realm_property_key_t, realm_value_t* out_value)`
///
/// # Safety
/// As for [`realm_get_values`] with one property.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_value(obj: *const u8, col: i64, out_value: *mut RealmValue) -> bool {
    // SAFETY: forwarded caller contract.
    unsafe { realm_get_values(obj, 1, &col, out_value) }
}

/// `bool realm_get_values(const realm_object_t*, size_t num_values, const realm_property_key_t*, realm_value_t* out_values)`:
/// a collection property throws `PropertyTypeMismatch`; a `type_Link` value
/// comes out as a typed link into the column's target table.
///
/// # Safety
/// `obj` is a `realm_object`; `properties` holds `num_values` keys;
/// `out_values` is null or has room for `num_values` values.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_values(
    obj: *const u8,
    num_values: usize,
    properties: *const i64,
    out_values: *mut RealmValue,
) -> bool {
    wrap_err(|| {
        // SAFETY: `obj` is a realm_object.
        unsafe { verify_attached(obj) };
        // SAFETY: as above.
        let o: Obj = unsafe { *obj_of(obj) };
        for i in 0..num_values {
            // SAFETY: `properties` holds `num_values` keys.
            let col = unsafe { *properties.add(i) };
            if col & COL_ATTR_COLLECTION != 0 {
                // SAFETY: `obj` is a realm_object and `o` its Obj.
                unsafe { throw_collection_mismatch(obj, &table_ref(o.table), col) };
            }
            let mut val = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
            // SAFETY: `o` is attached; `val` receives the value.
            unsafe { crate::obj::get_any(&mut val, &o, col) };
            if !out_values.is_null() {
                let table = table_ref(o.table);
                // SAFETY: the object's table reference.
                let t = unsafe { table_ref_deref(&table) };
                // SAFETY: `t` is live; `out_values` has room for `num_values`.
                unsafe { *out_values.add(i) = to_capi(&objkey_to_typed_link(&val, col, t)) };
            }
        }
        true
    })
}

/// `Mixed objkey_to_typed_link(Mixed val, ColKey col_key, const Table& table)`
/// (util.hpp:96); `Mixed(ObjLink)` is null for a null link.
///
/// # Safety
/// `t` is a live `Table` with column `col`.
unsafe fn objkey_to_typed_link(val: &Mixed, col: i64, t: *mut u8) -> M {
    if val.m_type != M_LINK {
        return mixed_to_m(val);
    }
    // SAFETY: caller contract.
    let target = table_ref(unsafe { crate::table::columns::get_link_target(t, col) });
    // SAFETY: the column's target table reference.
    let target_key = unsafe { table_key(const_table_ref_arrow(&target)) };
    let obj_key = val.w[0] as i64;
    if target_key == NULL_TABLE_KEY || obj_key == NULL_OBJ_KEY {
        return M::NULL;
    }
    M { m_type: M_TYPED_LINK, _pad: 0, w: [obj_key as u64, u64::from(target_key)] }
}

/// The body of `realm_get_value_by_property_index` (schema.cpp): the value
/// of the object's `prop_index`th persisted property, converted as
/// `realm_get_values` does (no collection check; `REALM_ASSERT` on the index
/// is compiled out).
///
/// # Safety
/// `obj` is a `realm_object` whose schema has more than `prop_index`
/// persisted properties.
pub(super) unsafe fn value_by_property_index(obj: *const u8, prop_index: usize) -> RealmValue {
    // SAFETY: `obj` is a realm_object.
    unsafe { verify_attached(obj) };
    // SAFETY: as above; the schema is live while the object is.
    let col = unsafe {
        let os = (*object_of(obj).cast::<ObjectRepr>()).object_schema;
        let props = crate::object_store::schema::vbegin(os.add(crate::object_store::schema::OS_PERSISTED));
        props
            .add(prop_index * crate::object_store::schema::PROPERTY_SIZE + crate::object_store::schema::P_COLUMN_KEY)
            .cast::<i64>()
            .read()
    };
    // SAFETY: as above.
    let o: Obj = unsafe { *obj_of(obj) };
    let mut val = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
    // SAFETY: `o` is attached; `val` receives the value.
    unsafe { crate::obj::get_any(&mut val, &o, col) };
    let table = table_ref(o.table);
    // SAFETY: the object's table reference.
    let t = unsafe { table_ref_deref(&table) };
    // SAFETY: `t` is live.
    unsafe { to_capi(&objkey_to_typed_link(&val, col, t)) }
}

/// `bool realm_set_value(realm_object_t*, realm_property_key_t, realm_value_t new_value, bool is_default)`
///
/// # Safety
/// As for [`realm_set_values`] with one property.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_value(obj: *mut u8, col: i64, new_value: RealmValue, is_default: bool) -> bool {
    // SAFETY: forwarded caller contract.
    unsafe { realm_set_values(obj, 1, &col, &new_value, is_default) }
}

/// `bool realm_set_values(realm_object_t*, size_t num_values, const realm_property_key_t*, const realm_value_t*, bool is_default)`:
/// every property and value is validated before the first one is written.
///
/// # Safety
/// `obj` is a `realm_object`; `properties` and `values` hold `num_values`
/// entries.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_values(
    obj: *mut u8,
    num_values: usize,
    properties: *const i64,
    values: *const RealmValue,
    is_default: bool,
) -> bool {
    wrap_err(|| {
        // SAFETY: `obj` is a realm_object.
        unsafe { verify_attached(obj) };
        // SAFETY: as above.
        let mut o: Obj = unsafe { *obj_of(obj) };
        let table = table_ref(o.table);
        // SAFETY: as above.
        let realm = unsafe { realm_ptr(object_realm(obj)) };
        for i in 0..num_values {
            // SAFETY: `properties` and `values` hold `num_values` entries.
            let (col, v) = unsafe { (*properties.add(i), *values.add(i)) };
            // SAFETY: the object's table reference.
            unsafe { crate::query::inline::table_check_column(table_ref_arrow(&table), col) };
            if col & COL_ATTR_COLLECTION != 0 {
                // SAFETY: `obj` is a realm_object and `table` its table.
                unsafe { throw_collection_mismatch(obj, &table, col) };
            }
            // SAFETY: `v` was initialized by the caller.
            let val = unsafe { from_capi(v) };
            // SAFETY: the object's table reference; `col` was checked.
            unsafe { check_value_assignable_in(realm, table_ref_deref(&table), col, &val) };
        }
        for i in 0..num_values {
            // SAFETY: as above.
            let (col, v) = unsafe { (*properties.add(i), *values.add(i)) };
            // SAFETY: as above; `o` is attached.
            unsafe {
                let val = from_capi(v);
                crate::obj::set::set_any(&mut o, col, m_to_mixed(val), u32::from(is_default));
            }
        }
        true
    })
}

/// `bool realm_set_json(realm_object_t*, realm_property_key_t, const char* json_string)`
///
/// # Safety
/// `obj` is a `realm_object`; `json_string` is null or NUL-terminated.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_json(obj: *mut u8, col: i64, json_string: *const u8) -> bool {
    wrap_err(|| {
        // SAFETY: `obj` is a realm_object.
        unsafe { verify_attached(obj) };
        // SAFETY: as above.
        let mut o: Obj = unsafe { *obj_of(obj) };
        if col_type(col) != COL_TYPE_MIXED {
            // SAFETY: `obj` is a realm_object and `o` its Obj.
            unsafe { throw_collection_mismatch(obj, &table_ref(o.table), col) };
        }
        let size = if json_string.is_null() {
            0
        } else {
            // SAFETY: a non-null `json_string` is NUL-terminated.
            unsafe { core::ffi::CStr::from_ptr(json_string.cast()).count_bytes() }
        };
        // SAFETY: `o` is attached; the string view covers `size` bytes.
        unsafe { crate::to_json::insert::obj_set_json((&raw mut o).cast(), col, StringData { data: json_string, size }) };
        true
    })
}

/// `realm_object_t* realm_set_embedded(realm_object_t*, realm_property_key_t)`
///
/// # Safety
/// `obj` is a `realm_object`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_embedded(obj: *mut u8, col: i64) -> *mut u8 {
    wrap_err(|| {
        // SAFETY: `obj` is a realm_object.
        unsafe { verify_attached(obj) };
        let g = NewGuard::alloc(size_of::<RealmObject>());
        let mut linked = Obj::null();
        // SAFETY: `obj` is attached; `linked` receives the new object.
        unsafe { crate::obj::set::create_and_set_linked_object(&mut linked, obj_of(obj), col, 0) };
        let mut arg = StackObject::new();
        // SAFETY: `arg` is unconstructed; `linked` constructed.
        unsafe { object_c1_obj(arg.ptr(), object_realm(obj), (&raw const linked).cast()) };
        arg.live = true;
        let p = g.release();
        // SAFETY: `p` is unconstructed and `arg` live.
        unsafe { construct_object_wrapper(p, &mut arg) };
        Ptr(p)
    })
    .0
}

/// `realm_list_t* realm_set_list(realm_object_t*, realm_property_key_t)`
///
/// # Safety
/// `object` is a `realm_object`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_list(object: *mut u8, col: i64) -> *mut u8 {
    wrap_err(|| {
        // SAFETY: `object` is a realm_object.
        unsafe {
            verify_attached(object);
            crate::obj::set::set_collection(obj_of(object), col, COLLECTION_TYPE_LIST as i32);
            Ptr(new_collection(object, col, false))
        }
    })
    .0
}

/// `realm_dictionary_t* realm_set_dictionary(realm_object_t*, realm_property_key_t)`
///
/// # Safety
/// `object` is a `realm_object`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_dictionary(object: *mut u8, col: i64) -> *mut u8 {
    wrap_err(|| {
        // SAFETY: `object` is a realm_object.
        unsafe {
            verify_attached(object);
            crate::obj::set::set_collection(obj_of(object), col, COLLECTION_TYPE_DICTIONARY as i32);
            Ptr(new_collection(object, col, true))
        }
    })
    .0
}

/// `realm_object_t* realm_get_linked_object(realm_object_t*, realm_property_key_t)`:
/// null for a null link.
///
/// # Safety
/// `obj` is a `realm_object`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_linked_object(obj: *mut u8, col: i64) -> *mut u8 {
    wrap_err(|| {
        // SAFETY: `obj` is a realm_object.
        unsafe { verify_attached(obj) };
        let o = obj_of(obj);
        let mut link = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
        let mut linked = Obj::null();
        // SAFETY: `o` is attached; `link` and `linked` receive the results.
        unsafe {
            crate::obj::get_any(&mut link, o, col);
            crate::obj::_get_linked_object(&mut linked, o, col, link);
        }
        // `explicit operator bool`: `m_table != nullptr` (pointer or version).
        if linked.table.ptr.is_null() && linked.table.ver == 0 {
            return Ptr(core::ptr::null_mut());
        }
        // SAFETY: `obj` is a realm_object and `linked` constructed.
        Ptr(unsafe { new_object_from(object_realm(obj), &linked) })
    })
    .0
}

/// The shared body of `realm_get_list` / `realm_get_set` /
/// `realm_get_dictionary`: the column is checked, then its kind (`attr`, or
/// any `Mixed` column).
///
/// # Safety
/// `object` is a `realm_object`.
unsafe fn check_collection_column(object: *const u8, col: i64, attr: i64) {
    // SAFETY: `object` is a realm_object.
    unsafe { verify_attached(object) };
    // SAFETY: as above.
    let table = table_ref(unsafe { (*obj_of(object)).table });
    // SAFETY: the object's table reference.
    unsafe { crate::query::inline::table_check_column(table_ref_arrow(&table), col) };
    if col & attr == 0 && col_type(col) != COL_TYPE_MIXED {
        // SAFETY: as above.
        unsafe { report_type_mismatch(realm_ptr(object_realm(object)), table_ref_deref(&table), col) };
    }
}

/// `realm_list_t* realm_get_list(realm_object_t*, realm_property_key_t)`
///
/// # Safety
/// `object` is a `realm_object`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_list(object: *mut u8, key: i64) -> *mut u8 {
    wrap_err(|| {
        // SAFETY: `object` is a realm_object.
        unsafe {
            check_collection_column(object, key, COL_ATTR_LIST);
            Ptr(new_collection(object, key, false))
        }
    })
    .0
}

/// `realm_set_t* realm_get_set(realm_object_t*, realm_property_key_t)`
///
/// # Safety
/// `object` is a `realm_object`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_set(object: *mut u8, key: i64) -> *mut u8 {
    wrap_err(|| {
        // SAFETY: `object` is a realm_object.
        unsafe {
            check_collection_column(object, key, COL_ATTR_SET);
            Ptr(new_set(object, key))
        }
    })
    .0
}

/// `realm_dictionary_t* realm_get_dictionary(realm_object_t*, realm_property_key_t)`
///
/// # Safety
/// `object` is a `realm_object`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_dictionary(object: *mut u8, key: i64) -> *mut u8 {
    wrap_err(|| {
        // SAFETY: `object` is a realm_object.
        unsafe {
            check_collection_column(object, key, COL_ATTR_DICTIONARY);
            Ptr(new_collection(object, key, true))
        }
    })
    .0
}

/// `char* realm_object_to_string(realm_object_t*)`: `duplicate_string` of
/// `Obj::to_string()` (a `malloc`ed copy).
///
/// # Safety
/// `object` is a `realm_object`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_object_to_string(object: *mut u8) -> *mut u8 {
    wrap_err(|| {
        // SAFETY: `object` is a realm_object.
        unsafe { verify_attached(object) };
        // SAFETY: as above; the string is built in place.
        let mut s = unsafe { crate::db::LocalString::with(|p| _ = crate::obj::path::to_string(p, obj_of(object))) };
        // SAFETY: `s` is live.
        let bytes = unsafe { s.bytes() };
        // SAFETY: plain malloc; the copy and the NUL fit its `len + 1` bytes.
        let ret = unsafe { malloc(bytes.len() + 1) }.cast::<u8>();
        // SAFETY: as above.
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), ret, bytes.len());
            *ret.add(bytes.len()) = 0;
        }
        s.destroy();
        Ptr(ret)
    })
    .0
}
