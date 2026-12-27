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
//! The templated `get<T>` does not check the accessor; the `Obj` and `Mixed`
//! specializations do, and record an audit read.
//!
//! The vtable and typeinfo come from the oracle object (`set_rtti.s`).
//! `set.o` also emitted the only copies of `Node::copy_on_write()` and
//! `ArrayBoolNull::get(size_t)`; nothing else references them.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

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
use crate::collection_parent::set_t::{Pair, Set as CoreSet};
use crate::collection_parent::M;
use crate::cxx::operator_delete;
use crate::obj::Obj;
use crate::table_ref::{const_table_ref_arrow, TableRefRepr};
use crate::object_store::shared_realm::transaction as realm_transaction;
use crate::query::q::{
    query_and_query_move as query_and_query, query_c1_list as query_ctor_list,
    query_copy_c1 as query_copy, query_d1 as query_dtor,
};
use crate::query::q_exec::find as query_find;
use crate::collection::base::CollectionBase;
use crate::set::lnk_set::{self, LnkSet};
use crate::set::SetBase;
use crate::transaction::import::import_copy_of_collection as transaction_import_copy_of;

core::arch::global_asm!(include_str!("set_rtti.s"), options(att_syntax));

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

/// `PropertyType::Set`, the type of a default-constructed `Set`.
const PROPERTY_TYPE_SET: u32 = 0x100;
/// `SetBase` vtable slots used through `set_base()`.
const VS_SET_GET_ANY: usize = 0x18;
const VS_SET_CLEAR: usize = 0x60;
const VS_SET_FIND_ANY: usize = 0xa0;
const VS_SET_INSERT_ANY: usize = 0x120;
const VS_SET_ERASE_ANY: usize = 0x128;

const NPOS: usize = usize::MAX;
const NULL_KEY: i64 = -1;

const _: () = assert!(core::mem::size_of::<Pair>() == 16 && core::mem::size_of::<M>() == 24);

#[allow(improper_ctypes, clashing_extern_declarations)]
extern "C-unwind" {
    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
}
extern "C" {
    #[link_name = "_ZTVN5realm12object_store3SetE"]
    static VT_SET: u8;
    #[link_name = "_ZTIN5realm14CollectionBaseE"]
    static TI_COLLECTION_BASE: u8;
    #[link_name = "_ZTIN5realm6LnkSetE"]
    static TI_LNKSET: u8;
}

/// # Safety
///
/// `this` points to a live `object_store::Set`.
unsafe fn set_set_vptr(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_vptr(this, &raw const VT_SET);
    }
}

/// The `LnkSet` (or `Set<T>`) `m_coll_base` points at.
///
/// # Safety
///
/// `this` points to a live `object_store::Set`.
#[inline]
unsafe fn base(this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        coll(this)
    }
}

/// The `LnkSet` of a set of objects.
///
/// # Safety
///
/// `this` points to a live `object_store::Set`.
unsafe fn links<'a>(this: *const u8) -> &'a LnkSet {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        LnkSet::from_ptr(base(this))
    }
}

// ---------------------------------------------------------------------------
// Construction, assignment, destruction
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` is `object_store::Set` storage; `other` points to a live `object_store::Set`.
#[export_name = "_ZN5realm12object_store3SetC2ERKS1_"]
pub(crate) unsafe extern "C" fn set_c2_copy(this: *mut u8, other: *const u8) {
    // SAFETY: the caller guarantees both.
    unsafe {
        super::collection::collection_c2_copy(this, other);
        set_set_vptr(this);
    }
}
/// # Safety
///
/// `this` is `object_store::Set` storage; `other` points to a live `object_store::Set`.
#[export_name = "_ZN5realm12object_store3SetC1ERKS1_"]
pub(crate) unsafe extern "C" fn set_c1_copy(this: *mut u8, other: *const u8) {
    // SAFETY: the caller guarantees both.
    unsafe {
        set_c2_copy(this, other)
    }
}
/// # Safety
///
/// `this` is `object_store::Set` storage; `other` points to a live `object_store::Set`.
#[export_name = "_ZN5realm12object_store3SetC2EOS1_"]
pub(crate) unsafe extern "C" fn set_c2_move(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees both.
    unsafe {
        super::collection::collection_c2_move(this, other);
        set_set_vptr(this);
    }
}
/// # Safety
///
/// `this` is `object_store::Set` storage; `other` points to a live `object_store::Set`.
#[export_name = "_ZN5realm12object_store3SetC1EOS1_"]
pub(crate) unsafe extern "C" fn set_c1_move(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees both.
    unsafe {
        set_c2_move(this, other)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`. `other` points to a live `object_store::Set`.
#[export_name = "_ZN5realm12object_store3SetaSERKS1_"]
pub(crate) unsafe extern "C-unwind" fn set_copy_assign(this: *mut u8, other: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        super::collection::collection_copy_assign(this, other);
        this
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`. `other` points to a live `object_store::Set`.
#[export_name = "_ZN5realm12object_store3SetaSEOS1_"]
pub(crate) unsafe extern "C-unwind" fn set_move_assign(this: *mut u8, other: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        super::collection::collection_move_assign(this, other);
        this
    }
}

/// # Safety
///
/// `this` points to a live `object_store::Set`, not used again.
#[export_name = "_ZN5realm12object_store3SetD2Ev"]
pub(crate) unsafe extern "C-unwind" fn set_d2(this: *mut u8) {
    // SAFETY: the caller guarantees `this`.
    unsafe {
        set_set_vptr(this);
        super::collection::collection_d2(this)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`, not used again.
#[export_name = "_ZN5realm12object_store3SetD1Ev"]
pub(crate) unsafe extern "C-unwind" fn set_d1(this: *mut u8) {
    // SAFETY: the caller guarantees `this`.
    unsafe {
        set_d2(this)
    }
}
/// # Safety
///
/// `this` points to a live heap `object_store::Set`, not used again.
#[export_name = "_ZN5realm12object_store3SetD0Ev"]
pub(crate) unsafe extern "C-unwind" fn set_d0(this: *mut u8) {
    // SAFETY: the caller guarantees `this`.
    unsafe {
        set_d2(this);
        operator_delete(this, COLLECTION_SIZE)
    }
}

/// The header-inline `type_name()`; other objects emit it too.
#[export_name = "_ZNK5realm12object_store3Set9type_nameEv"]
pub(crate) extern "C" fn set_type_name(_this: *const u8) -> *const u8 {
    c"Set".as_ptr().cast()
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
/// `this` points to a live `object_store::Set`.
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
/// `this` points to a live `object_store::Set`.
#[export_name = "_ZNK5realm12object_store3Set9get_tableEv"]
pub(crate) unsafe extern "C-unwind" fn set_get_table(this: *const u8) -> TableRefRepr {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        get_table(this)
    }
}

/// `get_table()->where(as<Obj>())`
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Set`.
unsafe fn get_query(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = get_table(this);
        let table = const_table_ref_arrow(&t);
        let own: TableRefRepr = *f::<TableRefRepr>(table, L::Table_m_own_ref);
        query_ctor_list(ret, own, base(this).add(lnk_set::OBJ_LIST));
        ret
    }
}
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Set`.
#[export_name = "_ZNK5realm12object_store3Set9get_queryEv"]
pub(crate) unsafe extern "C-unwind" fn set_get_query(ret: *mut u8, this: *const u8) -> *mut u8 {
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
/// `this` points to a live `object_store::Set`. `q` points to a live object of its C++ type.
#[export_name = "_ZNK5realm12object_store3Set4findEONS_5QueryE"]
pub(crate) unsafe extern "C-unwind" fn set_find_query(this: *const u8, q: *mut u8) -> usize {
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
            links(this).find(key)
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
/// `Results(m_realm, dynamic_pointer_cast<LnkSet>(m_coll_base), get_query().and_query(std::move(q)))`.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Set`. `q` points to a live object of its C++ type.
#[export_name = "_ZNK5realm12object_store3Set6filterENS_5QueryE"]
pub(crate) unsafe extern "C-unwind" fn set_filter(ret: *mut u8, this: *const u8, q: *mut u8) -> *mut u8 {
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

        // std::dynamic_pointer_cast<LnkSet>(m_coll_base)
        let src = *f::<[usize; 2]>(this, super::collection::COLL);
        if src[0] != 0 {
            let cast = __dynamic_cast(src[0] as *const u8, &raw const TI_COLLECTION_BASE, &raw const TI_LNKSET, 0);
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
// SetBase forwarding
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` points to a live `object_store::Set`. A string or binary value must stay readable for the call.
#[export_name = "_ZN5realm12object_store3Set10insert_anyENS_5MixedE"]
pub(crate) unsafe extern "C-unwind" fn set_insert_any(this: *mut u8, value: M) -> Pair {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        let c = base(this);
        vslot::<unsafe extern "C-unwind" fn(*mut u8, M) -> Pair>(c, VS_SET_INSERT_ANY)(c, value)
    }
}
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Set`.
#[export_name = "_ZNK5realm12object_store3Set7get_anyEm"]
pub(crate) unsafe extern "C-unwind" fn set_get_any(ret: *mut M, this: *const u8, ndx: usize) -> *mut M {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        let c = base(this);
        vslot::<unsafe extern "C-unwind" fn(*mut M, *mut u8, usize) -> *mut M>(c, VS_SET_GET_ANY)(ret, c, ndx);
        super::collection::collection_record_audit_read_mixed(this, ret.cast());
        ret
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`. A string or binary value must stay readable for the call.
#[export_name = "_ZN5realm12object_store3Set10remove_anyENS_5MixedE"]
pub(crate) unsafe extern "C-unwind" fn set_remove_any(this: *mut u8, value: M) -> Pair {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        let c = base(this);
        vslot::<unsafe extern "C-unwind" fn(*mut u8, M) -> Pair>(c, VS_SET_ERASE_ANY)(c, value)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`. A string or binary value must stay readable for the call.
#[export_name = "_ZNK5realm12object_store3Set8find_anyENS_5MixedE"]
pub(crate) unsafe extern "C-unwind" fn set_find_any(this: *const u8, value: M) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        let c = base(this);
        vslot::<unsafe extern "C-unwind" fn(*mut u8, M) -> usize>(c, VS_SET_FIND_ANY)(c, value)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`.
#[export_name = "_ZN5realm12object_store3Set10delete_allEv"]
pub(crate) unsafe extern "C-unwind" fn set_delete_all(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        let c = base(this);
        if is_object(this) {
            links(this).remove_all_target_rows()
        } else {
            vslot::<unsafe extern "C-unwind" fn(*mut u8)>(c, VS_SET_CLEAR)(c)
        }
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`.
#[export_name = "_ZN5realm12object_store3Set10remove_allEv"]
pub(crate) unsafe extern "C-unwind" fn set_remove_all(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        let c = base(this);
        vslot::<unsafe extern "C-unwind" fn(*mut u8)>(c, VS_SET_CLEAR)(c)
    }
}

/// The set algebra: `set_base().op(rhs.get_impl())`, no accessor checks.
macro_rules! set_algebra {
    ($name:ident, $sym:literal, $f:ident, bool) => {
        #[export_name = $sym]
        /// The set algebra entry point.
        ///
        /// # Safety
        /// `this` and `rhs` point to live `object_store::Collection`s.
        pub(crate) unsafe extern "C-unwind" fn $name(this: *const u8, rhs: *const u8) -> bool {
            // SAFETY: the caller guarantees both collections.
            unsafe { SetBase::from_ptr(base(this)).$f(CollectionBase::from_ptr(base(rhs))) }
        }
    };
    ($name:ident, $sym:literal, $f:ident, ()) => {
        #[export_name = $sym]
        /// The set algebra entry point.
        ///
        /// # Safety
        /// `this` and `rhs` point to live `object_store::Collection`s.
        pub(crate) unsafe extern "C-unwind" fn $name(this: *mut u8, rhs: *const u8) {
            // SAFETY: the caller guarantees both collections.
            unsafe { SetBase::from_ptr(base(this)).$f(CollectionBase::from_ptr(base(rhs))) }
        }
    };
}
set_algebra!(set_is_subset_of, "_ZNK5realm12object_store3Set12is_subset_ofERKNS0_10CollectionE", is_subset_of, bool);
set_algebra!(
    set_is_strict_subset_of,
    "_ZNK5realm12object_store3Set19is_strict_subset_ofERKNS0_10CollectionE",
    is_strict_subset_of,
    bool
);
set_algebra!(set_is_superset_of, "_ZNK5realm12object_store3Set14is_superset_ofERKNS0_10CollectionE", is_superset_of, bool);
set_algebra!(
    set_is_strict_superset_of,
    "_ZNK5realm12object_store3Set21is_strict_superset_ofERKNS0_10CollectionE",
    is_strict_superset_of,
    bool
);
set_algebra!(set_intersects, "_ZNK5realm12object_store3Set10intersectsERKNS0_10CollectionE", intersects, bool);
set_algebra!(set_set_equals, "_ZNK5realm12object_store3Set10set_equalsERKNS0_10CollectionE", set_equals, bool);
set_algebra!(
    set_assign_intersection,
    "_ZN5realm12object_store3Set19assign_intersectionERKNS0_10CollectionE",
    assign_intersection,
    ()
);
set_algebra!(set_assign_union, "_ZN5realm12object_store3Set12assign_unionERKNS0_10CollectionE", assign_union, ());
set_algebra!(
    set_assign_difference,
    "_ZN5realm12object_store3Set17assign_differenceERKNS0_10CollectionE",
    assign_difference,
    ()
);
set_algebra!(
    set_assign_symmetric_difference,
    "_ZN5realm12object_store3Set27assign_symmetric_differenceERKNS0_10CollectionE",
    assign_symmetric_difference,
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
            /// # Safety
            ///
            /// `this` points to a live `object_store::Set` whose collection is the core set of this instantiation's element type.
            #[export_name = concat!("_ZNK5realm12object_store3Set3getI", $m, "EET_m")]
            unsafe extern "C-unwind" fn get(this: *const u8, ndx: usize) -> <$e as Elem>::V {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    CoreSet::<$e>::from_ptr(base(this)).get(ndx)
                }
            }
            /// # Safety
            ///
            /// `this` points to a live `object_store::Set` whose collection is the core set of this instantiation's element type. `v` points to a live object of its C++ type.
            #[export_name = concat!("_ZNK5realm12object_store3Set4findI", $m, "EEmRKT_")]
            unsafe extern "C-unwind" fn find(this: *const u8, v: *const <$e as Elem>::V) -> usize {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    verify_attached(this);
                    CoreSet::<$e>::from_ptr(base(this)).find(*v)
                }
            }
            /// # Safety
            ///
            /// `this` points to a live `object_store::Set` whose collection is the core set of this instantiation's element type.
            #[export_name = concat!("_ZN5realm12object_store3Set6insertI", $m, "EESt4pairImbET_")]
            unsafe extern "C-unwind" fn insert(this: *mut u8, v: <<$e as Elem>::V as Narrow>::Reg) -> Pair {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    let v = <<$e as Elem>::V as Narrow>::from_reg(v);
                    verify_in_transaction(this);
                    CoreSet::<$e>::from_ptr(base(this)).insert(v)
                }
            }
            /// # Safety
            ///
            /// `this` points to a live `object_store::Set` whose collection is the core set of this instantiation's element type. `v` points to a live object of its C++ type.
            #[export_name = concat!("_ZN5realm12object_store3Set6removeI", $m, "EESt4pairImbERKT_")]
            unsafe extern "C-unwind" fn remove(this: *mut u8, v: *const <$e as Elem>::V) -> Pair {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    verify_in_transaction(this);
                    CoreSet::<$e>::from_ptr(base(this)).erase(*v)
                }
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

/// # Safety
///
/// `this` points to a live `object_store::Set`.
#[export_name = "_ZN5realm12object_store3Set6insertIiEESt4pairImbET_"]
pub(crate) unsafe extern "C-unwind" fn set_insert_int(this: *mut u8, v: u32) -> Pair {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        CoreSet::<I64>::from_ptr(base(this)).insert(v as i32 as i64)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`. `v` points to a live object of its C++ type.
#[export_name = "_ZN5realm12object_store3Set6removeIiEESt4pairImbERKT_"]
pub(crate) unsafe extern "C-unwind" fn set_remove_int(this: *mut u8, v: *const i32) -> Pair {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        CoreSet::<I64>::from_ptr(base(this)).erase(*v as i64)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`. `v` points to a live object of its C++ type.
#[export_name = "_ZNK5realm12object_store3Set4findIiEEmRKT_"]
pub(crate) unsafe extern "C-unwind" fn set_find_int(this: *const u8, v: *const i32) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        CoreSet::<I64>::from_ptr(base(this)).find(*v as i64)
    }
}

// Mixed

/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Set`.
#[export_name = "_ZNK5realm12object_store3Set3getINS_5MixedEEET_m"]
pub(crate) unsafe extern "C-unwind" fn set_get_mixed(ret: *mut M, this: *const u8, ndx: usize) -> *mut M {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        ret.write(CoreSet::<MixE>::from_ptr(base(this)).get(ndx));
        super::collection::collection_record_audit_read_mixed(this, ret.cast());
        ret
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`. `v` points to a live object of its C++ type. A string or binary value must stay readable for the call.
#[export_name = "_ZNK5realm12object_store3Set4findINS_5MixedEEEmRKT_"]
pub(crate) unsafe extern "C-unwind" fn set_find_mixed(this: *const u8, v: *const M) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        CoreSet::<MixE>::from_ptr(base(this)).find(*v)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`. A string or binary value must stay readable for the call.
#[export_name = "_ZN5realm12object_store3Set6insertINS_5MixedEEESt4pairImbET_"]
pub(crate) unsafe extern "C-unwind" fn set_insert_mixed(this: *mut u8, v: M) -> Pair {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        CoreSet::<MixE>::from_ptr(base(this)).insert(v)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`. `v` points to a live object of its C++ type. A string or binary value must stay readable for the call.
#[export_name = "_ZN5realm12object_store3Set6removeINS_5MixedEEESt4pairImbERKT_"]
pub(crate) unsafe extern "C-unwind" fn set_remove_mixed(this: *mut u8, v: *const M) -> Pair {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        CoreSet::<MixE>::from_ptr(base(this)).erase(*v)
    }
}

// ObjKey: `as<ObjKey>()` is the `LnkSet`; `get<ObjKey>` checks nothing.

/// # Safety
///
/// `this` points to a live `object_store::Set`. Its collection is a `LnkSet`.
#[export_name = "_ZNK5realm12object_store3Set3getINS_6ObjKeyEEET_m"]
pub(crate) unsafe extern "C-unwind" fn set_get_key(this: *const u8, ndx: usize) -> i64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        links(this).get(ndx)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`. `key` points to a live object of its C++ type. Its collection is a `LnkSet`.
#[export_name = "_ZNK5realm12object_store3Set4findINS_6ObjKeyEEEmRKT_"]
pub(crate) unsafe extern "C-unwind" fn set_find_key(this: *const u8, key: *const i64) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        links(this).find(*key)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`. Its collection is a `LnkSet`.
#[export_name = "_ZN5realm12object_store3Set6insertINS_6ObjKeyEEESt4pairImbET_"]
pub(crate) unsafe extern "C-unwind" fn set_insert_key(this: *mut u8, key: i64) -> Pair {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        links(this).insert(key)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`. `key` points to a live object of its C++ type. Its collection is a `LnkSet`.
#[export_name = "_ZN5realm12object_store3Set6removeINS_6ObjKeyEEESt4pairImbERKT_"]
pub(crate) unsafe extern "C-unwind" fn set_remove_key(this: *mut u8, key: *const i64) -> Pair {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        links(this).erase(*key)
    }
}

// Obj: checked against the target table, then handled by key.

/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Set`. Its collection is a `LnkSet`.
#[export_name = "_ZNK5realm12object_store3Set3getINS_3ObjEEET_m"]
pub(crate) unsafe extern "C-unwind" fn set_get_obj(ret: *mut Obj, this: *const u8, ndx: usize) -> *mut Obj {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        ret.write(links(this).object(ndx));
        super::collection::collection_record_audit_read_obj(this, ret.cast());
        ret
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`. `o` points to a live object of its C++ type. Its collection is a `LnkSet`.
#[export_name = "_ZNK5realm12object_store3Set4findINS_3ObjEEEmRKT_"]
pub(crate) unsafe extern "C-unwind" fn set_find_obj(this: *const u8, o: *const Obj) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        super::collection::collection_validate(this, o.cast());
        links(this).find((*o).key)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`. Its collection is a `LnkSet`.
#[export_name = "_ZN5realm12object_store3Set6insertINS_3ObjEEESt4pairImbET_"]
pub(crate) unsafe extern "C-unwind" fn set_insert_obj(this: *mut u8, o: Obj) -> Pair {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        super::collection::collection_validate(this, (&raw const o).cast());
        links(this).insert(o.key)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Set`. `o` points to a live object of its C++ type. Its collection is a `LnkSet`.
#[export_name = "_ZN5realm12object_store3Set6removeINS_3ObjEEESt4pairImbERKT_"]
pub(crate) unsafe extern "C-unwind" fn set_remove_obj(this: *mut u8, o: *const Obj) -> Pair {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        super::collection::collection_validate(this, o.cast());
        links(this).erase((*o).key)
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
/// `this` points to a live `object_store::Set`. `rgt` points to a live `object_store::Set`.
#[export_name = "_ZNK5realm12object_store3SeteqERKS1_"]
pub(crate) unsafe extern "C-unwind" fn set_eq(this: *const u8, rgt: *const u8) -> bool {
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
/// `set` points to a live object of its C++ type.
#[export_name = "_ZNKSt4hashIN5realm12object_store3SetEEclERKS2_"]
pub(crate) unsafe extern "C-unwind" fn set_std_hash(_this: *const u8, set: *const u8) -> u64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        super::collection::collection_hash(set)
    }
}

/// `Set freeze(const std::shared_ptr<Realm>&) const`: a `Set` over the
/// frozen realm's copy of the collection, or `Set{}` when it has none.
///
/// # Safety
///
/// `ret` is writable `object_store::Set` storage; `this` points to a live `object_store::Set`; `frozen_realm` to a live `shared_ptr<Realm>`.
#[export_name = "_ZNK5realm12object_store3Set6freezeERKSt10shared_ptrINS_5RealmEE"]
pub(crate) unsafe extern "C-unwind" fn set_freeze(ret: *mut u8, this: *const u8, frozen_realm: *const [usize; 2]) -> *mut u8 {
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
            set_set_vptr(ret);
            drop(r);
            drop(c);
        } else {
            super::collection::collection_c1_type(ret, PROPERTY_TYPE_SET);
            set_set_vptr(ret);
        }
        ret
    }
}
