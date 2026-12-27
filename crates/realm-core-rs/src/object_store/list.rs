//! Port of `object-store/list.cpp`: `realm::List`, the object-store accessor
//! for a list property.
//!
//! `List` adds no fields to `object_store::Collection` (0x50 bytes); every
//! member checks the accessor (`verify_attached` or `verify_in_transaction`)
//! and forwards to the core list `m_coll_base` points at: `Lst<T>` for the
//! primitive element types and `Mixed`, `LnkLst` for `Obj` and `ObjKey`.
//! The core list sits at offset 0 of the `CollectionBase` object, so
//! `as<T>()` is the pointer itself.
//!
//! The vtable and typeinfo of `List` are copied from the oracle object in
//! `list_rtti.s`. `list.o` also emits the only weak copy of
//! `util::format<StringData, StringData>`, exported here.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::collection::{
    cb_get_col_key, cb_get_obj, cb_get_target_table, coll, f, is_object, set_vptr, verify_attached,
    verify_in_transaction, vslot, COLLECTION_SIZE, EMBEDDED, QUERY_SIZE, REALM,
};
use super::object::{sp_copy, sp_destroy};
use crate::abi::layout as L;
use crate::abi_narrow::Narrow;
use crate::collection_parent::elem::{
    BinE, Bool, Dec, Elem, OidE, OptBoolE, OptF32E, OptF64E, OptI64E, OptOidE, OptUuidE, StrE, TsE, UuidE, F32, F64,
    I64,
};
use crate::collection_parent::M;
use crate::cxx::operator_delete;
use crate::lst::lnk_lst::LnkLst;
use crate::lst::mixed::LstMixed;
use crate::lst::Lst;
use crate::obj::Obj;
use crate::table_ref::{const_table_ref_arrow, TableRefRepr};
use crate::obj::is_valid as obj_is_valid;
use crate::object_store::shared_realm::transaction as realm_transaction;
use crate::query::q::{
    query_and_query_move as query_and_query, query_c1_list as query_ctor_list,
    query_copy_c1 as query_copy, query_d1 as query_dtor,
};
use crate::query::q_exec::find as query_find;
use crate::transaction::import::import_copy_of_collection as transaction_import_copy_of;

core::arch::global_asm!(include_str!("list_rtti.s"), options(att_syntax));

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

/// `PropertyType::Array`, the type of a default-constructed `List`.
const PROPERTY_TYPE_ARRAY: u32 = 0x80;
/// `ObjCollectionBase` (the `ObjList` base of `LnkLst`) inside a `LnkLst`.
const LNKLST_OBJ_LIST: usize = 8;
/// `LstBase` vtable slots used through `list_base()`.
const VS_LST_GET_ANY: usize = 0x18;
const VS_LST_CLEAR: usize = 0x60;
const VS_LST_FIND_ANY: usize = 0xa0;
const VS_LST_SET_ANY: usize = 0x120;
const VS_LST_INSERT_ANY: usize = 0x130;
const VS_LST_REMOVE: usize = 0x140;
const VS_LST_MOVE: usize = 0x148;
const VS_LST_SWAP: usize = 0x150;

const NPOS: usize = usize::MAX;
const NULL_KEY: i64 = -1;

const _: () = assert!(L::Obj_SIZE == 0x40 && L::Table_m_own_ref == 0x520);

#[allow(improper_ctypes, clashing_extern_declarations)]
extern "C-unwind" {
    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
}
extern "C" {
    #[link_name = "_ZTVN5realm4ListE"]
    static VT_LIST: u8;
    #[link_name = "_ZTIN5realm14CollectionBaseE"]
    static TI_COLLECTION_BASE: u8;
    #[link_name = "_ZTIN5realm6LnkLstE"]
    static TI_LNKLST: u8;
}

/// # Safety
///
/// `this` points to `List` storage.
unsafe fn set_list_vptr(this: *mut u8) {
    // SAFETY: the caller guarantees `this`.
    unsafe {
        set_vptr(this, &raw const VT_LIST);
    }
}

/// The `LnkLst` (or `Lst<T>`) `m_coll_base` points at.
///
/// # Safety
///
/// `this` points to a live `List`.
#[inline]
unsafe fn base(this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        coll(this)
    }
}

// ---------------------------------------------------------------------------
// Construction, assignment, destruction
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` is `List` storage; `other` points to a live `List`.
#[export_name = "_ZN5realm4ListC2ERKS0_"]
pub unsafe extern "C" fn list_c2_copy(this: *mut u8, other: *const u8) {
    // SAFETY: the caller guarantees both.
    unsafe {
        super::collection::collection_c2_copy(this, other);
        set_list_vptr(this);
    }
}
/// # Safety
///
/// `this` is `List` storage; `other` points to a live `List`.
#[export_name = "_ZN5realm4ListC1ERKS0_"]
pub unsafe extern "C" fn list_c1_copy(this: *mut u8, other: *const u8) {
    // SAFETY: the caller guarantees both.
    unsafe {
        list_c2_copy(this, other)
    }
}
/// # Safety
///
/// `this` is `List` storage; `other` points to a live `List`.
#[export_name = "_ZN5realm4ListC2EOS0_"]
pub unsafe extern "C" fn list_c2_move(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees both.
    unsafe {
        super::collection::collection_c2_move(this, other);
        set_list_vptr(this);
    }
}
/// # Safety
///
/// `this` is `List` storage; `other` points to a live `List`.
#[export_name = "_ZN5realm4ListC1EOS0_"]
pub unsafe extern "C" fn list_c1_move(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees both.
    unsafe {
        list_c2_move(this, other)
    }
}
/// # Safety
///
/// `this` points to a live `List`. `other` points to a live `List`.
#[export_name = "_ZN5realm4ListaSERKS0_"]
pub unsafe extern "C-unwind" fn list_copy_assign(this: *mut u8, other: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        super::collection::collection_copy_assign(this, other);
        this
    }
}
/// # Safety
///
/// `this` points to a live `List`. `other` points to a live `List`.
#[export_name = "_ZN5realm4ListaSEOS0_"]
pub unsafe extern "C-unwind" fn list_move_assign(this: *mut u8, other: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        super::collection::collection_move_assign(this, other);
        this
    }
}

/// # Safety
///
/// `this` points to a live `List`, not used again.
#[export_name = "_ZN5realm4ListD2Ev"]
pub unsafe extern "C-unwind" fn list_d2(this: *mut u8) {
    // SAFETY: the caller guarantees `this`.
    unsafe {
        set_list_vptr(this);
        super::collection::collection_d2(this)
    }
}
/// # Safety
///
/// `this` points to a live `List`, not used again.
#[export_name = "_ZN5realm4ListD1Ev"]
pub unsafe extern "C-unwind" fn list_d1(this: *mut u8) {
    // SAFETY: the caller guarantees `this`.
    unsafe {
        list_d2(this)
    }
}
/// # Safety
///
/// `this` points to a live heap `List`, not used again.
#[export_name = "_ZN5realm4ListD0Ev"]
pub unsafe extern "C-unwind" fn list_d0(this: *mut u8) {
    // SAFETY: the caller guarantees `this`.
    unsafe {
        list_d2(this);
        operator_delete(this, COLLECTION_SIZE)
    }
}

#[export_name = "_ZNK5realm4List9type_nameEv"]
pub extern "C" fn list_type_name(_this: *const u8) -> *const u8 {
    c"List".as_ptr().cast()
}

// ---------------------------------------------------------------------------
// Table and query
// ---------------------------------------------------------------------------

/// `throw NotImplemented()`
#[cold]
fn throw_not_implemented() -> ! {
    use crate::exceptions::NotImplemented as T;
    /// The thrown object's destructor.
    ///
    /// # Safety
    /// `p` points to a live `NotImplemented`.
    unsafe extern "C" fn d1(p: *mut u8) {
        // SAFETY: the caller guarantees `p`.
        unsafe { T::d1(p) }
    }
    // SAFETY: the vtable, typeinfo and destructor are `NotImplemented`'s.
    unsafe { crate::obj::throw_logic_like(
        crate::error_codes::code::IllegalOperation,
        b"Not implemented",
        T::VTABLE.as_ptr().cast(),
        T::TI.as_ptr().cast(),
        d1,
        false,
    ) }
}

/// # Safety
///
/// `this` points to a live `List`.
unsafe fn get_table(this: *const u8) -> TableRefRepr {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        if is_object(this) {
            return cb_get_target_table(base(this));
        }
        throw_not_implemented()
    }
}
/// # Safety
///
/// `this` points to a live `List`.
#[export_name = "_ZNK5realm4List9get_tableEv"]
pub unsafe extern "C-unwind" fn list_get_table(this: *const u8) -> TableRefRepr {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        get_table(this)
    }
}

/// `get_table()->where(as<Obj>())`: a query over the table's own ref,
/// restricted to the list's objects.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `List`.
unsafe fn get_query(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = get_table(this);
        let table = const_table_ref_arrow(&t);
        let own: TableRefRepr = *f::<TableRefRepr>(table, L::Table_m_own_ref);
        query_ctor_list(ret, own, base(this).add(LNKLST_OBJ_LIST));
        ret
    }
}
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `List`.
#[export_name = "_ZNK5realm4List9get_queryEv"]
pub unsafe extern "C-unwind" fn list_get_query(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        get_query(ret, this)
    }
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
            // SAFETY: `live` means `buf` holds a constructed `Query`.
            unsafe { query_dtor(self.ptr()) }
        }
    }
}

/// `size_t find(Query&& q) const`
///
/// # Safety
///
/// `this` points to a live `List`. `q` points to a live object of its C++ type.
#[export_name = "_ZNK5realm4List4findEONS_5QueryE"]
pub unsafe extern "C-unwind" fn list_find_query(this: *const u8, q: *mut u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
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
            links(base(this)).find_first(key)
        } else {
            NPOS
        }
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
///
/// # Safety
///
/// `a` points to `FilterArgs` whose flags say which fields are live.
unsafe fn filter_args_destroy(a: *mut FilterArgs) {
    // SAFETY: the caller guarantees `a`; fields are reached by raw pointer only.
    unsafe {
        sp_destroy(&raw mut (*a).realm);
        sp_destroy(&raw mut (*a).coll);
        if (*a).query_engaged {
            (*a).query_engaged = false;
            query_dtor((*a).query.as_mut_ptr().cast());
        }
        // destroyed in place: a Query is not relocatable
        if (*a).tmp.live {
            (*a).tmp.live = false;
            query_dtor((&raw mut (*a).tmp.buf).cast());
        }
        if (*a).sort_live {
            (*a).sort_live = false;
            crate::sort_descriptor::sort_d2((&raw mut (*a).sort).cast());
        }
    }
}

/// `Results filter(Query q) const`:
/// `Results(m_realm, dynamic_pointer_cast<LnkLst>(m_coll_base), get_query().and_query(std::move(q)))`.
/// The arguments are built right to left: the default sort descriptor, the
/// query, the collection pointer, then the realm.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `List`. `q` points to a live object of its C++ type.
#[export_name = "_ZNK5realm4List6filterENS_5QueryE"]
pub unsafe extern "C-unwind" fn list_filter(ret: *mut u8, this: *const u8, q: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        let mut a = core::mem::MaybeUninit::<FilterArgs>::uninit();
        let p = a.as_mut_ptr();
        (&raw mut (*p).realm).write([0, 0]);
        (&raw mut (*p).coll).write([0, 0]);
        (&raw mut (*p).query_engaged).write(false);
        (&raw mut (*p).tmp).write(QueryTemp::new());
        super::collection::sort_descriptor_default((&raw mut (*p).sort).cast());
        (&raw mut (*p).sort_live).write(true);
        // Every field but the disengaged query is initialized: from here on the
        // guard destroys them in place, on unwind as well as on return.
        struct Guard(*mut FilterArgs);
        impl Drop for Guard {
            fn drop(&mut self) {
                // SAFETY: armed once every field but the query is initialized.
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

        // std::dynamic_pointer_cast<LnkLst>(m_coll_base)
        let src = *f::<[usize; 2]>(this, super::collection::COLL);
        if src[0] != 0 {
            let cast = __dynamic_cast(src[0] as *const u8, &raw const TI_COLLECTION_BASE, &raw const TI_LNKLST, 0);
            if !cast.is_null() {
                sp_copy(&raw mut (*p).coll, &[cast as usize, src[1]]);
            }
        }
        sp_copy(&raw mut (*p).realm, f(this, REALM));
        crate::object_store::results::core_impl::results_collection_sort_c1(
            ret,
            (&raw mut (*p).realm).cast(),
            (&raw mut (*p).coll).cast(),
            (*p).query.as_mut_ptr().cast(),
            (&raw mut (*p).sort).cast(),
        );
        ret
    }
}

// ---------------------------------------------------------------------------
// LstBase forwarding
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` points to a live `List`.
#[export_name = "_ZN5realm4List4moveEmm"]
pub unsafe extern "C-unwind" fn list_move(this: *mut u8, from: usize, to: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        let c = base(this);
        vslot::<unsafe extern "C-unwind" fn(*mut u8, usize, usize)>(c, VS_LST_MOVE)(c, from, to)
    }
}
/// # Safety
///
/// `this` points to a live `List`.
#[export_name = "_ZN5realm4List4swapEmm"]
pub unsafe extern "C-unwind" fn list_swap(this: *mut u8, ndx1: usize, ndx2: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        let c = base(this);
        vslot::<unsafe extern "C-unwind" fn(*mut u8, usize, usize)>(c, VS_LST_SWAP)(c, ndx1, ndx2)
    }
}
/// # Safety
///
/// `c` points to a live object of its C++ type.
unsafe fn lst_remove(c: *mut u8, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vslot::<unsafe extern "C-unwind" fn(*mut u8, usize, usize)>(c, VS_LST_REMOVE)(c, ndx, ndx + 1)
    }
}
/// # Safety
///
/// `c` points to a live object of its C++ type.
unsafe fn lst_clear(c: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vslot::<unsafe extern "C-unwind" fn(*mut u8)>(c, VS_LST_CLEAR)(c)
    }
}
/// # Safety
///
/// `this` points to a live `List`.
#[export_name = "_ZN5realm4List6removeEm"]
pub unsafe extern "C-unwind" fn list_remove(this: *mut u8, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        lst_remove(base(this), ndx)
    }
}
/// # Safety
///
/// `this` points to a live `List`.
#[export_name = "_ZN5realm4List10remove_allEv"]
pub unsafe extern "C-unwind" fn list_remove_all(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        lst_clear(base(this))
    }
}
/// # Safety
///
/// `this` points to a live `List`. A string or binary value must stay readable for the call.
#[export_name = "_ZN5realm4List10insert_anyEmNS_5MixedE"]
pub(crate) unsafe extern "C-unwind" fn list_insert_any(this: *mut u8, ndx: usize, value: M) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        let c = base(this);
        vslot::<unsafe extern "C-unwind" fn(*mut u8, usize, M)>(c, VS_LST_INSERT_ANY)(c, ndx, value)
    }
}
/// # Safety
///
/// `this` points to a live `List`. A string or binary value must stay readable for the call.
#[export_name = "_ZN5realm4List7set_anyEmNS_5MixedE"]
pub(crate) unsafe extern "C-unwind" fn list_set_any(this: *mut u8, ndx: usize, value: M) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        let c = base(this);
        vslot::<unsafe extern "C-unwind" fn(*mut u8, usize, M)>(c, VS_LST_SET_ANY)(c, ndx, value)
    }
}
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `List`.
#[export_name = "_ZNK5realm4List7get_anyEm"]
pub(crate) unsafe extern "C-unwind" fn list_get_any(ret: *mut M, this: *const u8, ndx: usize) -> *mut M {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        let c = base(this);
        vslot::<unsafe extern "C-unwind" fn(*mut M, *mut u8, usize) -> *mut M>(c, VS_LST_GET_ANY)(ret, c, ndx);
        super::collection::collection_record_audit_read_mixed(this, ret.cast());
        ret
    }
}
/// # Safety
///
/// `this` points to a live `List`. A string or binary value must stay readable for the call.
#[export_name = "_ZNK5realm4List8find_anyENS_5MixedE"]
pub(crate) unsafe extern "C-unwind" fn list_find_any(this: *const u8, value: M) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        let c = base(this);
        vslot::<unsafe extern "C-unwind" fn(*mut u8, M) -> usize>(c, VS_LST_FIND_ANY)(c, value)
    }
}

/// `as<Obj>()`: the list of a `List` of links.
///
/// # Safety
/// `list` must be a `LnkLst` that lives during `'a`.
unsafe fn links<'a>(list: *const u8) -> &'a LnkLst {
    // SAFETY: same contract.
    unsafe { LnkLst::from_ptr(list) }
}

/// `as<Mixed>()`: the list of a `List` of mixed values.
///
/// # Safety
/// `list` must be a `Lst<Mixed>` that lives during `'a`.
unsafe fn mixed<'a>(list: *const u8) -> &'a LstMixed {
    // SAFETY: same contract.
    unsafe { LstMixed::from_ptr(list) }
}

/// # Safety
///
/// `this` points to a live `List`.
#[export_name = "_ZN5realm4List9delete_atEm"]
pub unsafe extern "C-unwind" fn list_delete_at(this: *mut u8, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        if is_object(this) {
            links(base(this)).remove_target_row(ndx)
        } else {
            lst_remove(base(this), ndx)
        }
    }
}
/// # Safety
///
/// `this` points to a live `List`.
#[export_name = "_ZN5realm4List10delete_allEv"]
pub unsafe extern "C-unwind" fn list_delete_all(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        if is_object(this) {
            links(base(this)).remove_all_target_rows()
        } else {
            lst_clear(base(this))
        }
    }
}

// ---------------------------------------------------------------------------
// Embedded objects
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` points to a live `List`.
unsafe fn check_embedded(this: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if *f::<u8>(this, EMBEDDED) == 0 {
            crate::obj::throw_illegal_operation(b"Not a list of embedded objects");
        }
    }
}
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `List`.
#[export_name = "_ZN5realm4List12add_embeddedEv"]
pub unsafe extern "C-unwind" fn list_add_embedded(ret: *mut Obj, this: *mut u8) -> *mut Obj {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        check_embedded(this);
        let c = base(this);
        let n = super::collection::collection_size(this);
        ret.write(links(c).create_and_insert(n));
        ret
    }
}
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `List`.
#[export_name = "_ZN5realm4List12set_embeddedEm"]
pub unsafe extern "C-unwind" fn list_set_embedded(ret: *mut Obj, this: *mut u8, ndx: usize) -> *mut Obj {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        check_embedded(this);
        ret.write(links(base(this)).create_and_set(ndx));
        ret
    }
}
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `List`.
#[export_name = "_ZN5realm4List15insert_embeddedEm"]
pub unsafe extern "C-unwind" fn list_insert_embedded(ret: *mut Obj, this: *mut u8, ndx: usize) -> *mut Obj {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        check_embedded(this);
        ret.write(links(base(this)).create_and_insert(ndx));
        ret
    }
}

/// `Obj get_object(size_t)`: `Obj{}` unless the list holds links.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `List`.
#[export_name = "_ZN5realm4List10get_objectEm"]
pub unsafe extern "C-unwind" fn list_get_object(ret: *mut Obj, this: *mut u8, ndx: usize) -> *mut Obj {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        if is_object(this) {
            ret.write(links(base(this)).object(ndx));
        } else {
            ret.write(Obj::null());
        }
        ret
    }
}

// ---------------------------------------------------------------------------
// Comparison, hash, freeze
// ---------------------------------------------------------------------------

/// `operator==`: same table, owner key and column, each read from the
/// right-hand side first.
///
/// # Safety
///
/// `this` points to a live `List`. `rgt` points to a live `List`.
#[export_name = "_ZNK5realm4ListeqERKS0_"]
pub unsafe extern "C-unwind" fn list_eq(this: *const u8, rgt: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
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
}

/// # Safety
///
/// `list` points to a live object of its C++ type.
#[export_name = "_ZNKSt4hashIN5realm4ListEEclERKS1_"]
pub unsafe extern "C-unwind" fn list_std_hash(_this: *const u8, list: *const u8) -> u64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        super::collection::collection_hash(list)
    }
}

/// `List freeze(const std::shared_ptr<Realm>&) const`: a `List` over the
/// frozen realm's copy of the collection, or `List{}` when it has none.
///
/// # Safety
///
/// `ret` is writable `List` storage; `this` points to a live `List`; `frozen_realm` to a live `shared_ptr<Realm>`.
#[export_name = "_ZNK5realm4List6freezeERKSt10shared_ptrINS_5RealmEE"]
pub unsafe extern "C-unwind" fn list_freeze(ret: *mut u8, this: *const u8, frozen_realm: *const [usize; 2]) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let tr = realm_transaction((*frozen_realm)[0] as *mut u8);
        let mut frozen = super::object::SpTemp([0, 0]);
        transaction_import_copy_of((&raw mut frozen.0).cast(), tr, base(this));
        if frozen.0[0] != 0 {
            let mut r = super::object::SpTemp([0, 0]);
            sp_copy(&mut r.0, frozen_realm);
            let mut c = super::object::SpTemp(core::mem::replace(&mut frozen.0, [0, 0]));
            super::collection::collection_c1_ptr(ret, &mut r.0, &mut c.0);
            set_list_vptr(ret);
            drop(r);
            drop(c);
        } else {
            super::collection::collection_c1_type(ret, PROPERTY_TYPE_ARRAY);
            set_list_vptr(ret);
        }
        ret
    }
}

// ---------------------------------------------------------------------------
// Typed accessors
// ---------------------------------------------------------------------------

/// `get<T>`, `find<T>`, `add<T>`, `insert<T>` and `set<T>` for an element
/// type whose `as<T>()` is `Lst<T>`; `$m` is the mangled type.
macro_rules! list_prim {
    ($e:ty, $m:literal) => {
        const _: () = {
            /// # Safety
            ///
            /// `this` points to a live `List` whose collection is the core collection of this instantiation's element type.
            #[export_name = concat!("_ZNK5realm4List3getI", $m, "EET_m")]
            unsafe extern "C-unwind" fn get(this: *const u8, ndx: usize) -> <$e as Elem>::V {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    verify_attached(this);
                    Lst::<$e>::from_ptr(base(this)).get(ndx)
                }
            }
            /// # Safety
            ///
            /// `this` points to a live `List` whose collection is the core collection of this instantiation's element type. `v` points to a live object of its C++ type.
            #[export_name = concat!("_ZNK5realm4List4findI", $m, "EEmRKT_")]
            unsafe extern "C-unwind" fn find(this: *const u8, v: *const <$e as Elem>::V) -> usize {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    verify_attached(this);
                    Lst::<$e>::from_ptr(base(this)).find_first(*v)
                }
            }
            /// # Safety
            ///
            /// `this` points to a live `List` whose collection is the core collection of this instantiation's element type.
            #[export_name = concat!("_ZN5realm4List3addI", $m, "EEvT_")]
            unsafe extern "C-unwind" fn add(this: *mut u8, v: <<$e as Elem>::V as Narrow>::Reg) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    let v = <<$e as Elem>::V as Narrow>::from_reg(v);
                    verify_in_transaction(this);
                    Lst::<$e>::from_ptr(base(this)).add(v)
                }
            }
            /// # Safety
            ///
            /// `this` points to a live `List` whose collection is the core collection of this instantiation's element type.
            #[export_name = concat!("_ZN5realm4List6insertI", $m, "EEvmT_")]
            unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, v: <<$e as Elem>::V as Narrow>::Reg) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    let v = <<$e as Elem>::V as Narrow>::from_reg(v);
                    verify_in_transaction(this);
                    Lst::<$e>::from_ptr(base(this)).insert(ndx, v)
                }
            }
            /// # Safety
            ///
            /// `this` points to a live `List` whose collection is the core collection of this instantiation's element type.
            #[export_name = concat!("_ZN5realm4List3setI", $m, "EEvmT_")]
            unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, v: <<$e as Elem>::V as Narrow>::Reg) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    let v = <<$e as Elem>::V as Narrow>::from_reg(v);
                    verify_in_transaction(this);
                    Lst::<$e>::from_ptr(base(this)).set(ndx, v);
                }
            }
        };
    };
}

list_prim!(Bool, "b");
list_prim!(I64, "l");
list_prim!(F32, "f");
list_prim!(F64, "d");
list_prim!(StrE, "NS_10StringDataE");
list_prim!(BinE, "NS_10BinaryDataE");
list_prim!(TsE, "NS_9TimestampE");
list_prim!(OidE, "NS_8ObjectIdE");
list_prim!(Dec, "NS_10Decimal128E");
list_prim!(UuidE, "NS_4UUIDE");
list_prim!(OptBoolE, "St8optionalIbE");
list_prim!(OptI64E, "St8optionalIlE");
list_prim!(OptF32E, "St8optionalIfE");
list_prim!(OptF64E, "St8optionalIdE");
list_prim!(OptOidE, "St8optionalINS_8ObjectIdEE");
list_prim!(OptUuidE, "St8optionalINS_4UUIDEE");

// ObjKey: `as<ObjKey>()` is the `LnkLst`.

/// # Safety
///
/// `this` points to a live `List`. Its collection holds links (a `LnkLst` or `LnkSet`).
#[export_name = "_ZNK5realm4List3getINS_6ObjKeyEEET_m"]
pub unsafe extern "C-unwind" fn list_get_key(this: *const u8, ndx: usize) -> i64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        links(base(this)).get(ndx)
    }
}
/// # Safety
///
/// `this` points to a live `List`. `key` points to a live object of its C++ type. Its collection holds links (a `LnkLst` or `LnkSet`).
#[export_name = "_ZNK5realm4List4findINS_6ObjKeyEEEmRKT_"]
pub unsafe extern "C-unwind" fn list_find_key(this: *const u8, key: *const i64) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        links(base(this)).find_first(*key)
    }
}
/// # Safety
///
/// `this` points to a live `List`. Its collection holds links (a `LnkLst` or `LnkSet`).
#[export_name = "_ZN5realm4List3addINS_6ObjKeyEEEvT_"]
pub unsafe extern "C-unwind" fn list_add_key(this: *mut u8, key: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        let c = base(this);
        links(c).insert(links(c).len(), key)
    }
}
/// # Safety
///
/// `this` points to a live `List`. Its collection holds links (a `LnkLst` or `LnkSet`).
#[export_name = "_ZN5realm4List6insertINS_6ObjKeyEEEvmT_"]
pub unsafe extern "C-unwind" fn list_insert_key(this: *mut u8, ndx: usize, key: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        links(base(this)).insert(ndx, key)
    }
}
/// # Safety
///
/// `this` points to a live `List`. Its collection holds links (a `LnkLst` or `LnkSet`).
#[export_name = "_ZN5realm4List3setINS_6ObjKeyEEEvmT_"]
pub unsafe extern "C-unwind" fn list_set_key(this: *mut u8, ndx: usize, key: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        links(base(this)).set(ndx, key);
    }
}

// Obj: the target object of the link, validated against the target table.

/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `List`. Its collection holds links (a `LnkLst` or `LnkSet`).
#[export_name = "_ZNK5realm4List3getINS_3ObjEEET_m"]
pub unsafe extern "C-unwind" fn list_get_obj(ret: *mut Obj, this: *const u8, ndx: usize) -> *mut Obj {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        let c = base(this);
        let tt = cb_get_target_table(c);
        let t = crate::table_ref::table_ref_arrow(&tt);
        let key = links(c).get(ndx);
        ret.write(crate::obj::table_get_object(t, key));
        super::collection::collection_record_audit_read_obj(this, ret.cast());
        ret
    }
}
/// # Safety
///
/// `this` points to a live `List`. `o` points to a live object of its C++ type. Its collection holds links (a `LnkLst` or `LnkSet`).
#[export_name = "_ZNK5realm4List4findINS_3ObjEEEmRKT_"]
pub unsafe extern "C-unwind" fn list_find_obj(this: *const u8, o: *const Obj) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        if !obj_is_valid(o) {
            return NPOS;
        }
        super::collection::collection_validate(this, o.cast());
        links(base(this)).find_first((*o).key)
    }
}
/// # Safety
///
/// `this` points to a live `List`. Its collection holds links (a `LnkLst` or `LnkSet`).
#[export_name = "_ZN5realm4List3addINS_3ObjEEEvT_"]
pub unsafe extern "C-unwind" fn list_add_obj(this: *mut u8, o: Obj) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        super::collection::collection_validate(this, (&raw const o).cast());
        let c = base(this);
        links(c).insert(links(c).len(), o.key)
    }
}
/// # Safety
///
/// `this` points to a live `List`. Its collection holds links (a `LnkLst` or `LnkSet`).
#[export_name = "_ZN5realm4List6insertINS_3ObjEEEvmT_"]
pub unsafe extern "C-unwind" fn list_insert_obj(this: *mut u8, ndx: usize, o: Obj) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        super::collection::collection_validate(this, (&raw const o).cast());
        links(base(this)).insert(ndx, o.key)
    }
}
/// # Safety
///
/// `this` points to a live `List`. Its collection holds links (a `LnkLst` or `LnkSet`).
#[export_name = "_ZN5realm4List3setINS_3ObjEEEvmT_"]
pub unsafe extern "C-unwind" fn list_set_obj(this: *mut u8, ndx: usize, o: Obj) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        super::collection::collection_validate(this, (&raw const o).cast());
        links(base(this)).set(ndx, o.key);
    }
}

// Mixed: `Lst<Mixed>`; reads are audited.

/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `List`.
#[export_name = "_ZNK5realm4List3getINS_5MixedEEET_m"]
pub(crate) unsafe extern "C-unwind" fn list_get_mixed(ret: *mut M, this: *const u8, ndx: usize) -> *mut M {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        ret.write(mixed(base(this)).get(ndx));
        super::collection::collection_record_audit_read_mixed(this, ret.cast());
        ret
    }
}
/// # Safety
///
/// `this` points to a live `List`. `v` points to a live object of its C++ type. A string or binary value must stay readable for the call.
#[export_name = "_ZNK5realm4List4findINS_5MixedEEEmRKT_"]
pub(crate) unsafe extern "C-unwind" fn list_find_mixed(this: *const u8, v: *const M) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        mixed(base(this)).find_first(*v)
    }
}
/// # Safety
///
/// `this` points to a live `List`. A string or binary value must stay readable for the call.
#[export_name = "_ZN5realm4List3addINS_5MixedEEEvT_"]
pub(crate) unsafe extern "C-unwind" fn list_add_mixed(this: *mut u8, v: M) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        let c = base(this);
        mixed(c).insert(mixed(c).len(), v)
    }
}
/// # Safety
///
/// `this` points to a live `List`. A string or binary value must stay readable for the call.
#[export_name = "_ZN5realm4List6insertINS_5MixedEEEvmT_"]
pub(crate) unsafe extern "C-unwind" fn list_insert_mixed(this: *mut u8, ndx: usize, v: M) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        mixed(base(this)).insert(ndx, v)
    }
}
/// # Safety
///
/// `this` points to a live `List`. A string or binary value must stay readable for the call.
#[export_name = "_ZN5realm4List3setINS_5MixedEEEvmT_"]
pub(crate) unsafe extern "C-unwind" fn list_set_mixed(this: *mut u8, ndx: usize, v: M) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        mixed(base(this)).set(ndx, v);
    }
}

// ---------------------------------------------------------------------------
// util::format<StringData, StringData>
// ---------------------------------------------------------------------------

/// `std::string util::format<StringData, StringData>(const char*, StringData&&, StringData&&)`
///
/// # Safety
///
/// `ret` is writable `std::string` storage; `fmt` is NUL-terminated; `a` and `b` point to live `StringData`.
#[export_name = "_ZN5realm4util6formatIJNS_10StringDataES2_EEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEPKcDpOT_"]
pub unsafe extern "C-unwind" fn util_format_string_data_2(
    ret: *mut u8,
    fmt: *const u8,
    a: *const crate::string_data::StringData,
    b: *const crate::string_data::StringData,
) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut printable = [[0u64; L::Printable_SIZE / 8]; 2];
        crate::to_string::printable_ctor_c1(printable[0].as_mut_ptr().cast(), (*a).data, (*a).size);
        crate::to_string::printable_ctor_c1(printable[1].as_mut_ptr().cast(), (*b).data, (*b).size);
        crate::to_string::format(ret, fmt, printable.as_ptr().cast(), 2)
    }
}

