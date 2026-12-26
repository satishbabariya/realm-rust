//! Port of `object-store/set.cpp`: `realm::object_store::Set`, the
//! object-store accessor for a set property.
//!
//! `Set` adds no fields to `object_store::Collection` (0x50 bytes). Every
//! member checks the accessor and forwards to the core set `m_coll_base`
//! points at: `Set<T>` for the primitive element types and `Mixed`, `LnkSet`
//! for `Obj` and `ObjKey`. The core set sits at offset 0 of the
//! `CollectionBase` object, so `as<T>()` and `set_base()` are the pointer
//! itself.
//!
//! The typed members mirror the oracle's inlining: `Set<T>::get`/`find` and
//! the `LnkSet` inlines (`get`, `find`, `insert`, `erase`, `size`,
//! `update_if_needed`) run here, while `Set<T>::insert`/`erase` and
//! `Set<ObjKey>::insert`/`erase`/`find` are called out of line. The
//! templated `get<T>` does not check the accessor; the `Obj` and `Mixed`
//! specializations do, and record an audit read.
//!
//! The vtable and typeinfo come from the oracle object (`set_rtti.s`).
//! `set.o` also emitted the only copies of `Node::copy_on_write()` and
//! `ArrayBoolNull::get(size_t)`; nothing else references them.

use super::collection::{
    cb_get_col_key, cb_get_obj, cb_get_target_table, coll, f, is_object, set_vptr, verify_attached,
    verify_in_transaction, vslot, COLLECTION_SIZE, QUERY_SIZE, REALM,
};
use super::object::{sp_copy, sp_destroy};
use crate::abi::layout as L;
use crate::abi_narrow::Narrow;
use crate::collection_parent::elem::{
    BinE, Bool, Dec, Elem, MixE, OidE, OptBoolE, OptF32E, OptF64E, OptI64E, OptOidE, OptUuidE, StrE, TsE, UuidE, F32,
    F64, I64,
};
use crate::collection_parent::set_t::{self, Pair};
use crate::collection_parent::{rd, wr, M};
use crate::cxx::{operator_delete, PendingException};
use crate::lst::KeyE;
use crate::obj::Obj;
use crate::table_ref::{const_table_ref_arrow, TableRefRepr};

core::arch::global_asm!(include_str!("set_rtti.s"), options(att_syntax));

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

/// `PropertyType::Set`, the type of a default-constructed `Set`.
const PROPERTY_TYPE_SET: u32 = 0x100;
/// `ObjCollectionBase` (the `ObjList` base of `LnkSet`) inside a `LnkSet`.
const LNKSET_OBJ_LIST: usize = 0x10;
/// `LnkSet::m_unresolved` and `LnkSet::m_set`.
const LS_UNRESOLVED: usize = L::LnkSet_m_unresolved;
const LS_SET: usize = L::LnkSet_m_set;
/// `SetBase` vtable slots used through `set_base()`.
const VS_SET_GET_ANY: usize = 0x18;
const VS_SET_CLEAR: usize = 0x60;
const VS_SET_FIND_ANY: usize = 0xa0;
const VS_SET_INSERT_ANY: usize = 0x120;
const VS_SET_ERASE_ANY: usize = 0x128;
/// `LnkSet::get_mutable_tree()`
const VS_GET_MUTABLE_TREE: usize = 0x158;

const NPOS: usize = usize::MAX;
const NULL_KEY: i64 = -1;
/// `CollectionBase::UpdateStatus`
const DETACHED: i32 = 0;
const UPDATED: i32 = 1;

const _: () = assert!(
    LS_UNRESOLVED == 0x18 && LS_SET == 0x30 && L::SetBase_m_tree == 8 && L::Table_m_own_ref == 0x520
);
const _: () = assert!(core::mem::size_of::<Pair>() == 16 && core::mem::size_of::<M>() == 24);

#[allow(improper_ctypes, clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm5QueryC1ENS_13ConstTableRefERKNS_7ObjListE"]
    fn query_ctor_list(this: *mut u8, table: TableRefRepr, list: *const u8);
    #[link_name = "_ZN5realm5QueryC1ERKS0_"]
    fn query_copy(this: *mut u8, other: *const u8);
    #[link_name = "_ZN5realm5Query9and_queryEOS0_"]
    fn query_and_query(this: *mut u8, q: *mut u8) -> *mut u8;
    #[link_name = "_ZNK5realm5Query4findEv"]
    fn query_find(this: *const u8) -> i64;
    #[link_name = "_ZN5realm5QueryD1Ev"]
    fn query_dtor(this: *mut u8);
    #[link_name = "_ZN5realm5Realm11transactionEv"]
    fn realm_transaction(r: *mut u8) -> *mut u8;
    #[link_name = "_ZN5realm11Transaction14import_copy_ofERKNS_14CollectionBaseE"]
    fn transaction_import_copy_of(ret: *mut [usize; 2], tr: *mut u8, src: *const u8) -> *mut [usize; 2];
    #[link_name = "_ZN5realm7ResultsC1ESt10shared_ptrINS_5RealmEES1_INS_14CollectionBaseEESt8optionalINS_5QueryEENS_14SortDescriptorE"]
    fn results_ctor(this: *mut u8, realm: *mut [usize; 2], coll: *mut [usize; 2], query: *mut u8, sort: *mut u8);
    #[link_name = "_ZN5realm5_impl12real2virtualERKSt6vectorImSaImEEm"]
    fn real2virtual(vec: *const u8, ndx: usize) -> usize;
    #[link_name = "_ZN5realm5_impl12virtual2realERKSt6vectorImSaImEEm"]
    fn virtual2real(vec: *const u8, ndx: usize) -> usize;
    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;

    #[link_name = "_ZNK5realm3SetINS_6ObjKeyEE16update_if_neededEv"]
    fn set_objkey_update_if_needed(this: *const u8) -> i32;
    #[link_name = "_ZNK5realm3SetINS_6ObjKeyEE4findES1_"]
    fn set_objkey_find(this: *const u8, key: i64) -> usize;
    #[link_name = "_ZN5realm3SetINS_6ObjKeyEE5eraseES1_"]
    fn set_objkey_erase(this: *mut u8, key: i64) -> Pair;
    #[link_name = "_ZN5realm3SetINS_6ObjKeyEE6insertES1_"]
    fn set_objkey_insert(this: *mut u8, key: i64) -> Pair;
    #[link_name = "_ZN5realm6LnkSet22remove_all_target_rowsEv"]
    fn lnkset_remove_all_target_rows(this: *mut u8);
    #[link_name = "_ZN5realm5_impl17update_unresolvedERSt6vectorImSaImEEPKNS_9BPlusTreeINS_6ObjKeyEEE"]
    fn update_unresolved(vec: *mut u8, tree: *const u8);
    #[link_name = "_ZNK5realm14CollectionBase17get_property_nameEv"]
    fn collection_base_get_property_name(this: *const u8) -> crate::array_string_short::StringData;
    #[link_name = "_ZNK5realm3Obj16get_target_tableENS_6ColKeyE"]
    fn obj_get_target_table(obj: *const u8, col: i64) -> TableRefRepr;
    #[link_name = "_ZNK5realm8TableRefptEv"]
    fn table_ref_arrow(this: *const TableRefRepr) -> *mut u8;

    #[link_name = "_ZNK5realm7SetBase12is_subset_ofERKNS_14CollectionBaseE"]
    fn setbase_is_subset_of(this: *const u8, rhs: *const u8) -> bool;
    #[link_name = "_ZNK5realm7SetBase19is_strict_subset_ofERKNS_14CollectionBaseE"]
    fn setbase_is_strict_subset_of(this: *const u8, rhs: *const u8) -> bool;
    #[link_name = "_ZNK5realm7SetBase14is_superset_ofERKNS_14CollectionBaseE"]
    fn setbase_is_superset_of(this: *const u8, rhs: *const u8) -> bool;
    #[link_name = "_ZNK5realm7SetBase21is_strict_superset_ofERKNS_14CollectionBaseE"]
    fn setbase_is_strict_superset_of(this: *const u8, rhs: *const u8) -> bool;
    #[link_name = "_ZNK5realm7SetBase10intersectsERKNS_14CollectionBaseE"]
    fn setbase_intersects(this: *const u8, rhs: *const u8) -> bool;
    #[link_name = "_ZNK5realm7SetBase10set_equalsERKNS_14CollectionBaseE"]
    fn setbase_set_equals(this: *const u8, rhs: *const u8) -> bool;
    #[link_name = "_ZN5realm7SetBase19assign_intersectionERKNS_14CollectionBaseE"]
    fn setbase_assign_intersection(this: *mut u8, rhs: *const u8);
    #[link_name = "_ZN5realm7SetBase12assign_unionERKNS_14CollectionBaseE"]
    fn setbase_assign_union(this: *mut u8, rhs: *const u8);
    #[link_name = "_ZN5realm7SetBase17assign_differenceERKNS_14CollectionBaseE"]
    fn setbase_assign_difference(this: *mut u8, rhs: *const u8);
    #[link_name = "_ZN5realm7SetBase27assign_symmetric_differenceERKNS_14CollectionBaseE"]
    fn setbase_assign_symmetric_difference(this: *mut u8, rhs: *const u8);
}
extern "C" {

    #[link_name = "_ZTVN5realm12object_store3SetE"]
    static VT_SET: u8;
    #[link_name = "_ZTIN5realm14CollectionBaseE"]
    static TI_COLLECTION_BASE: u8;
    #[link_name = "_ZTIN5realm6LnkSetE"]
    static TI_LNKSET: u8;
}

unsafe fn set_set_vptr(this: *mut u8) {
    set_vptr(this, &raw const VT_SET);
}

/// The `LnkSet` (or `Set<T>`) `m_coll_base` points at.
#[inline]
unsafe fn base(this: *const u8) -> *mut u8 {
    coll(this)
}

// ---------------------------------------------------------------------------
// LnkSet inlines
// ---------------------------------------------------------------------------

#[inline]
unsafe fn ls_set(ls: *const u8) -> *mut u8 {
    ls.add(LS_SET) as *mut u8
}
#[inline]
unsafe fn ls_unres(ls: *const u8) -> *mut u8 {
    ls.add(LS_UNRESOLVED) as *mut u8
}

/// `ObjCollectionBase<SetBase>::update_if_needed()`: the set's status, then
/// the unresolved index list. On `Updated` the tree comes from the virtual
/// `get_mutable_tree()`, which for a `LnkSet` is `m_set`'s tree.
unsafe fn ls_update_if_needed(ls: *mut u8) {
    match set_objkey_update_if_needed(ls_set(ls)) {
        DETACHED => {
            // clear_unresolved()
            let v = ls_unres(ls);
            let start: *mut u8 = rd(v, 0);
            if start != rd::<*mut u8>(v, 8) {
                wr::<*mut u8>(v, 8, start);
            }
        }
        UPDATED => {
            let g: unsafe extern "C-unwind" fn(*const u8) -> *const u8 = vslot(ls, VS_GET_MUTABLE_TREE);
            update_unresolved(ls_unres(ls), g(ls));
        }
        _ => {}
    }
}

/// `LnkSet::size()`: `m_set.size() - num_unresolved()`.
pub(super) unsafe fn ls_size(ls: *mut u8) -> usize {
    ls_update_if_needed(ls);
    let s = ls_set(ls);
    let sz = if set_objkey_update_if_needed(s) != DETACHED { crate::set::tree_size(crate::set::m_tree(s)) } else { 0 };
    let start: usize = rd(ls_unres(ls), 0);
    let finish: usize = rd(ls_unres(ls), 8);
    sz.wrapping_sub((finish - start) / 8)
}

/// `throw OutOfBounds(util::format("Invalid index into set: %1",
/// get_property_name()), ndx, size)`: the exception is allocated first.
#[cold]
unsafe fn throw_get_out_of_bounds(ls: *const u8, ndx: usize, size: usize) -> ! {
    use crate::exceptions::OutOfBounds as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let pe = PendingException::new(L::OutOfBounds_SIZE);
    let name = collection_base_get_property_name(ls);
    let mut msg = crate::db::LocalString::format(
        c"Invalid index into set: %1",
        &[crate::obj::set::string_printable(name)],
    );
    {
        let m = msg.bytes();
        crate::exceptions::out_of_bounds_c1(pe.ptr(), m.len(), m.as_ptr(), ndx, size);
    }
    msg.destroy();
    pe.throw(T::TI.as_ptr().cast(), d1)
}

/// `ObjKey LnkSet::get(size_t ndx) const`
pub(super) unsafe fn ls_get(ls: *mut u8, ndx: usize) -> i64 {
    let sz = ls_size(ls);
    if ndx >= sz {
        throw_get_out_of_bounds(ls, ndx, sz);
    }
    let tree = crate::set::m_tree(ls_set(ls));
    crate::bpt::get::<KeyE>(tree, virtual2real(ls_unres(ls), ndx))
}

/// `size_t LnkSet::find(ObjKey value) const`
unsafe fn ls_find(ls: *mut u8, key: i64) -> usize {
    // value.is_unresolved()
    if key < NULL_KEY {
        return NPOS;
    }
    ls_update_if_needed(ls);
    let ndx = set_objkey_find(ls_set(ls), key);
    if ndx == NPOS {
        return NPOS;
    }
    real2virtual(ls_unres(ls), ndx)
}

/// `std::pair<size_t, bool> LnkSet::insert(ObjKey value)`
unsafe fn ls_insert(ls: *mut u8, key: i64) -> Pair {
    ls_update_if_needed(ls);
    let r = set_objkey_insert(ls_set(ls), key);
    if r.ok {
        update_unresolved(ls_unres(ls), crate::set::m_tree(ls_set(ls)));
    }
    Pair { ndx: real2virtual(ls_unres(ls), r.ndx), ok: r.ok }
}

/// `std::pair<size_t, bool> LnkSet::erase(ObjKey value)`
unsafe fn ls_erase(ls: *mut u8, key: i64) -> Pair {
    ls_update_if_needed(ls);
    let r = set_objkey_erase(ls_set(ls), key);
    let mut ndx = r.ndx;
    if r.ok {
        update_unresolved(ls_unres(ls), crate::set::m_tree(ls_set(ls)));
        ndx = real2virtual(ls_unres(ls), ndx);
    }
    Pair { ndx, ok: r.ok }
}

/// `Obj LnkSet::get_object(size_t ndx) const`: the key first, then
/// `get_target_table()->get_object(key)`.
unsafe fn ls_get_object(ls: *mut u8, ndx: usize) -> Obj {
    let key = ls_get(ls, ndx);
    let s = ls_set(ls);
    let obj = s.add(L::SetImpl_m_obj_mem + L::ObjCollectionParent_OBJ_BASE);
    let col: i64 = rd(s, L::SetImpl_m_col_key);
    let tt = obj_get_target_table(obj, col);
    crate::obj::table_get_object(table_ref_arrow(&tt), key)
}

// ---------------------------------------------------------------------------
// Construction, assignment, destruction
// ---------------------------------------------------------------------------

#[export_name = "_ZN5realm12object_store3SetC2ERKS1_"]
pub(crate) unsafe extern "C" fn set_c2_copy(this: *mut u8, other: *const u8) {
    super::collection::collection_c2_copy(this, other);
    set_set_vptr(this);
}
#[export_name = "_ZN5realm12object_store3SetC1ERKS1_"]
pub(crate) unsafe extern "C" fn set_c1_copy(this: *mut u8, other: *const u8) {
    set_c2_copy(this, other)
}
#[export_name = "_ZN5realm12object_store3SetC2EOS1_"]
pub(crate) unsafe extern "C" fn set_c2_move(this: *mut u8, other: *mut u8) {
    super::collection::collection_c2_move(this, other);
    set_set_vptr(this);
}
#[export_name = "_ZN5realm12object_store3SetC1EOS1_"]
pub(crate) unsafe extern "C" fn set_c1_move(this: *mut u8, other: *mut u8) {
    set_c2_move(this, other)
}
#[export_name = "_ZN5realm12object_store3SetaSERKS1_"]
pub(crate) unsafe extern "C-unwind" fn set_copy_assign(this: *mut u8, other: *const u8) -> *mut u8 {
    super::collection::collection_copy_assign(this, other);
    this
}
#[export_name = "_ZN5realm12object_store3SetaSEOS1_"]
pub(crate) unsafe extern "C-unwind" fn set_move_assign(this: *mut u8, other: *mut u8) -> *mut u8 {
    super::collection::collection_move_assign(this, other);
    this
}

#[export_name = "_ZN5realm12object_store3SetD2Ev"]
pub(crate) unsafe extern "C-unwind" fn set_d2(this: *mut u8) {
    set_set_vptr(this);
    super::collection::collection_d2(this)
}
#[export_name = "_ZN5realm12object_store3SetD1Ev"]
pub(crate) unsafe extern "C-unwind" fn set_d1(this: *mut u8) {
    set_d2(this)
}
#[export_name = "_ZN5realm12object_store3SetD0Ev"]
pub(crate) unsafe extern "C-unwind" fn set_d0(this: *mut u8) {
    set_d2(this);
    operator_delete(this, COLLECTION_SIZE)
}

/// The header-inline `type_name()`; other objects emit it too.
#[export_name = "_ZNK5realm12object_store3Set9type_nameEv"]
pub(crate) unsafe extern "C" fn set_type_name(_this: *const u8) -> *const u8 {
    c"Set".as_ptr().cast()
}

// ---------------------------------------------------------------------------
// Table and query
// ---------------------------------------------------------------------------

/// `throw NotImplemented()`
#[cold]
unsafe fn throw_not_implemented() -> ! {
    use crate::exceptions::NotImplemented as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    crate::obj::throw_logic_like(
        crate::error_codes::code::IllegalOperation,
        b"Not implemented",
        T::VTABLE.as_ptr().cast(),
        T::TI.as_ptr().cast(),
        d1,
        false,
    )
}

unsafe fn get_table(this: *const u8) -> TableRefRepr {
    verify_attached(this);
    if is_object(this) {
        return cb_get_target_table(base(this));
    }
    throw_not_implemented()
}
#[export_name = "_ZNK5realm12object_store3Set9get_tableEv"]
pub(crate) unsafe extern "C-unwind" fn set_get_table(this: *const u8) -> TableRefRepr {
    get_table(this)
}

/// `get_table()->where(as<Obj>())`
unsafe fn get_query(ret: *mut u8, this: *const u8) -> *mut u8 {
    let t = get_table(this);
    let table = const_table_ref_arrow(&t);
    let own: TableRefRepr = *f::<TableRefRepr>(table, L::Table_m_own_ref);
    query_ctor_list(ret, own, base(this).add(LNKSET_OBJ_LIST));
    ret
}
#[export_name = "_ZNK5realm12object_store3Set9get_queryEv"]
pub(crate) unsafe extern "C-unwind" fn set_get_query(ret: *mut u8, this: *const u8) -> *mut u8 {
    get_query(ret, this)
}

/// A `Query` built in place on the stack and destroyed when dropped.
struct QueryTemp {
    buf: [u64; QUERY_SIZE / 8],
    live: bool,
}
impl QueryTemp {
    fn new() -> Self {
        QueryTemp { buf: [0; QUERY_SIZE / 8], live: false }
    }
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
}
impl Drop for QueryTemp {
    fn drop(&mut self) {
        if self.live {
            self.live = false;
            unsafe { query_dtor(self.ptr()) }
        }
    }
}

/// `size_t find(Query&& q) const`
#[export_name = "_ZNK5realm12object_store3Set4findEONS_5QueryE"]
pub(crate) unsafe extern "C-unwind" fn set_find_query(this: *const u8, q: *mut u8) -> usize {
    verify_attached(this);
    if !is_object(this) {
        throw_not_implemented();
    }
    let key = {
        let mut tmp = QueryTemp::new();
        get_query(tmp.ptr(), this);
        tmp.live = true;
        let and = query_and_query(tmp.ptr(), q);
        query_find(and)
    };
    if key != NULL_KEY {
        ls_find(base(this), key)
    } else {
        NPOS
    }
}

/// The by-value arguments of `Results(realm, coll, std::optional<Query>,
/// SortDescriptor)` in `filter()`, plus the `get_query()` temporary, destroyed
/// in the oracle's order: realm, collection, query, temporary, sort
/// descriptor.
#[repr(C)]
struct FilterArgs {
    realm: [usize; 2],
    coll: [usize; 2],
    sort: [u64; L::SortDescriptor_SIZE / 8],
    /// Uninitialised until the query is copied in (`query_engaged`).
    query: core::mem::MaybeUninit<[u64; QUERY_SIZE / 8]>,
    query_engaged: bool,
    tmp: QueryTemp,
    sort_live: bool,
}
const _: () = assert!(core::mem::offset_of!(FilterArgs, query_engaged) == core::mem::offset_of!(FilterArgs, query) + QUERY_SIZE);

/// Destroys the arguments in place, through a raw pointer: no reference to
/// the struct is formed while `query` may be uninitialised.
unsafe fn filter_args_destroy(a: *mut FilterArgs) {
    sp_destroy(&raw mut (*a).realm);
    sp_destroy(&raw mut (*a).coll);
    if (*a).query_engaged {
        (*a).query_engaged = false;
        query_dtor((*a).query.as_mut_ptr().cast());
    }
    if (*a).tmp.live {
        (*a).tmp.live = false;
        query_dtor((&raw mut (*a).tmp.buf).cast());
    }
    if (*a).sort_live {
        (*a).sort_live = false;
        crate::sort_descriptor::sort_d2((&raw mut (*a).sort).cast());
    }
}

/// `Results filter(Query q) const`:
/// `Results(m_realm, dynamic_pointer_cast<LnkSet>(m_coll_base), get_query().and_query(std::move(q)))`.
#[export_name = "_ZNK5realm12object_store3Set6filterENS_5QueryE"]
pub(crate) unsafe extern "C-unwind" fn set_filter(ret: *mut u8, this: *const u8, q: *mut u8) -> *mut u8 {
    verify_attached(this);
    let mut a = core::mem::MaybeUninit::<FilterArgs>::uninit();
    let p = a.as_mut_ptr();
    (&raw mut (*p).realm).write([0, 0]);
    (&raw mut (*p).coll).write([0, 0]);
    (&raw mut (*p).query_engaged).write(false);
    (&raw mut (*p).tmp).write(QueryTemp::new());
    super::collection::sort_descriptor_default((&raw mut (*p).sort).cast());
    (&raw mut (*p).sort_live).write(true);
    struct Guard(*mut FilterArgs);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { filter_args_destroy(self.0) }
        }
    }
    let _guard = Guard(p);
    let tmp: *mut u8 = (&raw mut (*p).tmp.buf).cast();

    get_query(tmp, this);
    (*p).tmp.live = true;
    let and = query_and_query(tmp, q);
    query_copy((*p).query.as_mut_ptr().cast(), and);
    (*p).query_engaged = true;

    // std::dynamic_pointer_cast<LnkSet>(m_coll_base)
    let src = *f::<[usize; 2]>(this, super::collection::COLL);
    if src[0] != 0 {
        let cast = __dynamic_cast(src[0] as *const u8, &raw const TI_COLLECTION_BASE, &raw const TI_LNKSET, 0);
        if !cast.is_null() {
            sp_copy(&raw mut (*p).coll, &[cast as usize, src[1]]);
        }
    }
    sp_copy(&raw mut (*p).realm, f(this, REALM));
    results_ctor(
        ret,
        &raw mut (*p).realm,
        &raw mut (*p).coll,
        (*p).query.as_mut_ptr().cast(),
        (&raw mut (*p).sort).cast(),
    );
    ret
}

// ---------------------------------------------------------------------------
// SetBase forwarding
// ---------------------------------------------------------------------------

#[export_name = "_ZN5realm12object_store3Set10insert_anyENS_5MixedE"]
pub(crate) unsafe extern "C-unwind" fn set_insert_any(this: *mut u8, value: M) -> Pair {
    verify_in_transaction(this);
    let c = base(this);
    vslot::<unsafe extern "C-unwind" fn(*mut u8, M) -> Pair>(c, VS_SET_INSERT_ANY)(c, value)
}
#[export_name = "_ZNK5realm12object_store3Set7get_anyEm"]
pub(crate) unsafe extern "C-unwind" fn set_get_any(ret: *mut M, this: *const u8, ndx: usize) -> *mut M {
    verify_attached(this);
    let c = base(this);
    vslot::<unsafe extern "C-unwind" fn(*mut M, *mut u8, usize) -> *mut M>(c, VS_SET_GET_ANY)(ret, c, ndx);
    super::collection::collection_record_audit_read_mixed(this, ret.cast());
    ret
}
#[export_name = "_ZN5realm12object_store3Set10remove_anyENS_5MixedE"]
pub(crate) unsafe extern "C-unwind" fn set_remove_any(this: *mut u8, value: M) -> Pair {
    verify_in_transaction(this);
    let c = base(this);
    vslot::<unsafe extern "C-unwind" fn(*mut u8, M) -> Pair>(c, VS_SET_ERASE_ANY)(c, value)
}
#[export_name = "_ZNK5realm12object_store3Set8find_anyENS_5MixedE"]
pub(crate) unsafe extern "C-unwind" fn set_find_any(this: *const u8, value: M) -> usize {
    verify_attached(this);
    let c = base(this);
    vslot::<unsafe extern "C-unwind" fn(*mut u8, M) -> usize>(c, VS_SET_FIND_ANY)(c, value)
}
#[export_name = "_ZN5realm12object_store3Set10delete_allEv"]
pub(crate) unsafe extern "C-unwind" fn set_delete_all(this: *mut u8) {
    verify_in_transaction(this);
    let c = base(this);
    if is_object(this) {
        lnkset_remove_all_target_rows(c)
    } else {
        vslot::<unsafe extern "C-unwind" fn(*mut u8)>(c, VS_SET_CLEAR)(c)
    }
}
#[export_name = "_ZN5realm12object_store3Set10remove_allEv"]
pub(crate) unsafe extern "C-unwind" fn set_remove_all(this: *mut u8) {
    verify_in_transaction(this);
    let c = base(this);
    vslot::<unsafe extern "C-unwind" fn(*mut u8)>(c, VS_SET_CLEAR)(c)
}

/// The set algebra: `set_base().op(rhs.get_impl())`, no accessor checks.
macro_rules! set_algebra {
    ($name:ident, $sym:literal, $f:ident, bool) => {
        #[export_name = $sym]
        pub(crate) unsafe extern "C-unwind" fn $name(this: *const u8, rhs: *const u8) -> bool {
            $f(base(this), base(rhs))
        }
    };
    ($name:ident, $sym:literal, $f:ident, ()) => {
        #[export_name = $sym]
        pub(crate) unsafe extern "C-unwind" fn $name(this: *mut u8, rhs: *const u8) {
            $f(base(this), base(rhs))
        }
    };
}
set_algebra!(set_is_subset_of, "_ZNK5realm12object_store3Set12is_subset_ofERKNS0_10CollectionE", setbase_is_subset_of, bool);
set_algebra!(
    set_is_strict_subset_of,
    "_ZNK5realm12object_store3Set19is_strict_subset_ofERKNS0_10CollectionE",
    setbase_is_strict_subset_of,
    bool
);
set_algebra!(set_is_superset_of, "_ZNK5realm12object_store3Set14is_superset_ofERKNS0_10CollectionE", setbase_is_superset_of, bool);
set_algebra!(
    set_is_strict_superset_of,
    "_ZNK5realm12object_store3Set21is_strict_superset_ofERKNS0_10CollectionE",
    setbase_is_strict_superset_of,
    bool
);
set_algebra!(set_intersects, "_ZNK5realm12object_store3Set10intersectsERKNS0_10CollectionE", setbase_intersects, bool);
set_algebra!(set_set_equals, "_ZNK5realm12object_store3Set10set_equalsERKNS0_10CollectionE", setbase_set_equals, bool);
set_algebra!(
    set_assign_intersection,
    "_ZN5realm12object_store3Set19assign_intersectionERKNS0_10CollectionE",
    setbase_assign_intersection,
    ()
);
set_algebra!(set_assign_union, "_ZN5realm12object_store3Set12assign_unionERKNS0_10CollectionE", setbase_assign_union, ());
set_algebra!(
    set_assign_difference,
    "_ZN5realm12object_store3Set17assign_differenceERKNS0_10CollectionE",
    setbase_assign_difference,
    ()
);
set_algebra!(
    set_assign_symmetric_difference,
    "_ZN5realm12object_store3Set27assign_symmetric_differenceERKNS0_10CollectionE",
    setbase_assign_symmetric_difference,
    ()
);

// ---------------------------------------------------------------------------
// Typed accessors
// ---------------------------------------------------------------------------

/// `get<T>`, `find<T>`, `insert<T>` and `remove<T>` for an element type whose
/// `as<T>()` is `Set<T>`; `$m` is the mangled type. `get<T>` does not check
/// the accessor.
macro_rules! set_prim {
    ($e:ty, $m:literal) => {
        const _: () = {
            #[export_name = concat!("_ZNK5realm12object_store3Set3getI", $m, "EET_m")]
            unsafe extern "C-unwind" fn get(this: *const u8, ndx: usize) -> <$e as Elem>::V {
                set_t::get::<$e>(base(this), ndx)
            }
            #[export_name = concat!("_ZNK5realm12object_store3Set4findI", $m, "EEmRKT_")]
            unsafe extern "C-unwind" fn find(this: *const u8, v: *const <$e as Elem>::V) -> usize {
                verify_attached(this);
                set_t::find::<$e>(base(this), *v)
            }
            #[export_name = concat!("_ZN5realm12object_store3Set6insertI", $m, "EESt4pairImbET_")]
            unsafe extern "C-unwind" fn insert(this: *mut u8, v: <<$e as Elem>::V as Narrow>::Reg) -> Pair {
                let v = <<$e as Elem>::V as Narrow>::from_reg(v);
                verify_in_transaction(this);
                set_t::insert::<$e>(base(this), v)
            }
            #[export_name = concat!("_ZN5realm12object_store3Set6removeI", $m, "EESt4pairImbERKT_")]
            unsafe extern "C-unwind" fn remove(this: *mut u8, v: *const <$e as Elem>::V) -> Pair {
                verify_in_transaction(this);
                set_t::erase::<$e>(base(this), *v)
            }
        };
    };
}

set_prim!(Bool, "b");
set_prim!(I64, "l");
set_prim!(F32, "f");
set_prim!(F64, "d");
set_prim!(StrE, "NS_10StringDataE");
set_prim!(BinE, "NS_10BinaryDataE");
set_prim!(TsE, "NS_9TimestampE");
set_prim!(OidE, "NS_8ObjectIdE");
set_prim!(Dec, "NS_10Decimal128E");
set_prim!(UuidE, "NS_4UUIDE");
set_prim!(OptBoolE, "St8optionalIbE");
set_prim!(OptI64E, "St8optionalIlE");
set_prim!(OptF32E, "St8optionalIfE");
set_prim!(OptF64E, "St8optionalIdE");
set_prim!(OptOidE, "St8optionalINS_8ObjectIdEE");
set_prim!(OptUuidE, "St8optionalINS_4UUIDEE");

// int: forwards to the int64_t members.

#[export_name = "_ZN5realm12object_store3Set6insertIiEESt4pairImbET_"]
pub(crate) unsafe extern "C-unwind" fn set_insert_int(this: *mut u8, v: u32) -> Pair {
    verify_in_transaction(this);
    set_t::insert::<I64>(base(this), v as i32 as i64)
}
#[export_name = "_ZN5realm12object_store3Set6removeIiEESt4pairImbERKT_"]
pub(crate) unsafe extern "C-unwind" fn set_remove_int(this: *mut u8, v: *const i32) -> Pair {
    verify_in_transaction(this);
    set_t::erase::<I64>(base(this), *v as i64)
}
#[export_name = "_ZNK5realm12object_store3Set4findIiEEmRKT_"]
pub(crate) unsafe extern "C-unwind" fn set_find_int(this: *const u8, v: *const i32) -> usize {
    verify_attached(this);
    set_t::find::<I64>(base(this), *v as i64)
}

// Mixed

#[export_name = "_ZNK5realm12object_store3Set3getINS_5MixedEEET_m"]
pub(crate) unsafe extern "C-unwind" fn set_get_mixed(ret: *mut M, this: *const u8, ndx: usize) -> *mut M {
    verify_attached(this);
    ret.write(set_t::get::<MixE>(base(this), ndx));
    super::collection::collection_record_audit_read_mixed(this, ret.cast());
    ret
}
#[export_name = "_ZNK5realm12object_store3Set4findINS_5MixedEEEmRKT_"]
pub(crate) unsafe extern "C-unwind" fn set_find_mixed(this: *const u8, v: *const M) -> usize {
    verify_attached(this);
    set_t::find::<MixE>(base(this), *v)
}
#[export_name = "_ZN5realm12object_store3Set6insertINS_5MixedEEESt4pairImbET_"]
pub(crate) unsafe extern "C-unwind" fn set_insert_mixed(this: *mut u8, v: M) -> Pair {
    verify_in_transaction(this);
    set_t::insert::<MixE>(base(this), v)
}
#[export_name = "_ZN5realm12object_store3Set6removeINS_5MixedEEESt4pairImbERKT_"]
pub(crate) unsafe extern "C-unwind" fn set_remove_mixed(this: *mut u8, v: *const M) -> Pair {
    verify_in_transaction(this);
    set_t::erase::<MixE>(base(this), *v)
}

// ObjKey: `as<ObjKey>()` is the `LnkSet`; `get<ObjKey>` checks nothing.

#[export_name = "_ZNK5realm12object_store3Set3getINS_6ObjKeyEEET_m"]
pub(crate) unsafe extern "C-unwind" fn set_get_key(this: *const u8, ndx: usize) -> i64 {
    ls_get(base(this), ndx)
}
#[export_name = "_ZNK5realm12object_store3Set4findINS_6ObjKeyEEEmRKT_"]
pub(crate) unsafe extern "C-unwind" fn set_find_key(this: *const u8, key: *const i64) -> usize {
    verify_attached(this);
    ls_find(base(this), *key)
}
#[export_name = "_ZN5realm12object_store3Set6insertINS_6ObjKeyEEESt4pairImbET_"]
pub(crate) unsafe extern "C-unwind" fn set_insert_key(this: *mut u8, key: i64) -> Pair {
    verify_in_transaction(this);
    ls_insert(base(this), key)
}
#[export_name = "_ZN5realm12object_store3Set6removeINS_6ObjKeyEEESt4pairImbERKT_"]
pub(crate) unsafe extern "C-unwind" fn set_remove_key(this: *mut u8, key: *const i64) -> Pair {
    verify_in_transaction(this);
    ls_erase(base(this), *key)
}

// Obj: checked against the target table, then handled by key.

#[export_name = "_ZNK5realm12object_store3Set3getINS_3ObjEEET_m"]
pub(crate) unsafe extern "C-unwind" fn set_get_obj(ret: *mut Obj, this: *const u8, ndx: usize) -> *mut Obj {
    verify_attached(this);
    ret.write(ls_get_object(base(this), ndx));
    super::collection::collection_record_audit_read_obj(this, ret.cast());
    ret
}
#[export_name = "_ZNK5realm12object_store3Set4findINS_3ObjEEEmRKT_"]
pub(crate) unsafe extern "C-unwind" fn set_find_obj(this: *const u8, o: *const Obj) -> usize {
    verify_attached(this);
    super::collection::collection_validate(this, o.cast());
    ls_find(base(this), (*o).key)
}
#[export_name = "_ZN5realm12object_store3Set6insertINS_3ObjEEESt4pairImbET_"]
pub(crate) unsafe extern "C-unwind" fn set_insert_obj(this: *mut u8, o: Obj) -> Pair {
    verify_in_transaction(this);
    super::collection::collection_validate(this, (&raw const o).cast());
    ls_insert(base(this), o.key)
}
#[export_name = "_ZN5realm12object_store3Set6removeINS_3ObjEEESt4pairImbERKT_"]
pub(crate) unsafe extern "C-unwind" fn set_remove_obj(this: *mut u8, o: *const Obj) -> Pair {
    verify_in_transaction(this);
    super::collection::collection_validate(this, o.cast());
    ls_erase(base(this), (*o).key)
}

// ---------------------------------------------------------------------------
// Comparison, hash, freeze
// ---------------------------------------------------------------------------

/// `operator==`: same table, owner key and column, each read from the
/// right-hand side first.
#[export_name = "_ZNK5realm12object_store3SeteqERKS1_"]
pub(crate) unsafe extern "C-unwind" fn set_eq(this: *const u8, rgt: *const u8) -> bool {
    let r = cb_get_obj(base(rgt)) as *const Obj;
    let l = cb_get_obj(base(this)) as *const Obj;
    if (*l).table.version != (*r).table.version || (*l).table.table != (*r).table.table {
        return false;
    }
    let r = cb_get_obj(base(rgt)) as *const Obj;
    let l = cb_get_obj(base(this)) as *const Obj;
    if (*l).key != (*r).key {
        return false;
    }
    let r = cb_get_col_key(base(rgt));
    let l = cb_get_col_key(base(this));
    l == r
}

#[export_name = "_ZNKSt4hashIN5realm12object_store3SetEEclERKS2_"]
pub(crate) unsafe extern "C-unwind" fn set_std_hash(_this: *const u8, set: *const u8) -> u64 {
    super::collection::collection_hash(set)
}

/// `Set freeze(const std::shared_ptr<Realm>&) const`: a `Set` over the
/// frozen realm's copy of the collection, or `Set{}` when it has none.
#[export_name = "_ZNK5realm12object_store3Set6freezeERKSt10shared_ptrINS_5RealmEE"]
pub(crate) unsafe extern "C-unwind" fn set_freeze(ret: *mut u8, this: *const u8, frozen_realm: *const [usize; 2]) -> *mut u8 {
    let tr = realm_transaction((*frozen_realm)[0] as *mut u8);
    let mut frozen = super::object::SpTemp([0, 0]);
    transaction_import_copy_of(&mut frozen.0, tr, base(this));
    if frozen.0[0] != 0 {
        let mut r = super::object::SpTemp([0, 0]);
        sp_copy(&mut r.0, frozen_realm);
        let mut c = super::object::SpTemp(core::mem::replace(&mut frozen.0, [0, 0]));
        super::collection::collection_c1_ptr(ret, &mut r.0, &mut c.0);
        set_set_vptr(ret);
        drop(r);
        drop(c);
    } else {
        super::collection::collection_c1_type(ret, PROPERTY_TYPE_SET);
        set_set_vptr(ret);
    }
    ret
}
