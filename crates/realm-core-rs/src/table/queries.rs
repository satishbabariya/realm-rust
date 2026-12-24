//! The `Table` lookups built on `Query`, `find_first<T>`, and the small
//! public members that the traces never reach (counts, sorted views,
//! `where(Dictionary)`, enumerated strings, incoming link columns).

use super::columns::vslot;
use super::index::{get_search_index, MIXED_NULL};
use super::*;
use crate::array_mixed::Mixed;
use crate::cluster::leaf::{Kind, LeafBuf};
use crate::cluster::{cluster_init_leaf, get_real_key};
use crate::cluster_tree::tree_traverse;
use crate::cxx::{CxxObj, PendingException};

const QUERY_WORDS: usize = L::Query_SIZE / 8;
const VS_SI_COUNT: usize = 0x38;
const VS_CLUSTER_NODE_SIZE: usize = 0x48;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptI64 {
    v: i64,
    engaged: bool,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptBool {
    v: bool,
    engaged: bool,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptF32 {
    v: f32,
    engaged: bool,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptF64 {
    v: f64,
    engaged: bool,
}
/// `ObjectId` (12 bytes) / `UUID` (16 bytes), passed by value.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Oid([u8; 12]);
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Uuid([u8; 16]);
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptOid {
    v: Oid,
    engaged: bool,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptUuid {
    v: Uuid,
    engaged: bool,
}
/// `Timestamp` {seconds, nanoseconds, is_null}.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Ts {
    seconds: i64,
    nanoseconds: i32,
    is_null: bool,
}
/// `Decimal128`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Dec([u64; 2]);
const _: () = {
    assert!(core::mem::size_of::<OptI64>() == 16 && core::mem::size_of::<OptBool>() == 2);
    assert!(core::mem::size_of::<OptF32>() == 8 && core::mem::size_of::<OptF64>() == 16);
    assert!(core::mem::size_of::<Oid>() == L::ObjectId_SIZE && core::mem::size_of::<Uuid>() == L::UUID_SIZE);
    assert!(core::mem::size_of::<OptOid>() == 13 && core::mem::size_of::<OptUuid>() == 17);
    assert!(core::mem::size_of::<Ts>() == 16 && core::mem::size_of::<Dec>() == 16);
};

#[allow(improper_ctypes, clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm5QueryC1ENS_13ConstTableRefEPNS_9TableViewE"]
    fn query_c1(this: *mut u8, table: TRef, tv: *mut u8);
    #[link_name = "_ZN5realm5QueryC1ENS_13ConstTableRefEOSt10unique_ptrINS_7ObjListESt14default_deleteIS3_EE"]
    fn query_c1_list(this: *mut u8, table: TRef, list: *mut *mut u8);
    #[link_name = "_ZN5realm5QueryD1Ev"]
    fn query_d1(this: *mut u8);
    #[link_name = "_ZN5realm5Query5equalENS_6ColKeyEl"]
    fn query_equal_int(q: *mut u8, col: i64, v: i64) -> *mut u8;
    #[link_name = "_ZN5realm5Query5equalENS_6ColKeyEb"]
    fn query_equal_bool(q: *mut u8, col: i64, v: bool) -> *mut u8;
    #[link_name = "_ZN5realm5Query5equalENS_6ColKeyEf"]
    fn query_equal_float(q: *mut u8, col: i64, v: f32) -> *mut u8;
    #[link_name = "_ZN5realm5Query5equalENS_6ColKeyEd"]
    fn query_equal_double(q: *mut u8, col: i64, v: f64) -> *mut u8;
    #[link_name = "_ZN5realm5Query5equalENS_6ColKeyENS_10StringDataEb"]
    fn query_equal_string(q: *mut u8, col: i64, v: StringData, case_sensitive: bool) -> *mut u8;
    #[link_name = "_ZN5realm5Query5equalENS_6ColKeyENS_4nullE"]
    fn query_equal_null(q: *mut u8, col: i64) -> *mut u8;
    #[link_name = "_ZN5realm5Query8fulltextENS_6ColKeyENS_10StringDataE"]
    fn query_fulltext(q: *mut u8, col: i64, terms: StringData) -> *mut u8;
    #[link_name = "_ZNK5realm5Query5countEv"]
    fn query_count(q: *const u8) -> usize;
    #[link_name = "_ZNK5realm5Query4findEv"]
    fn query_find(q: *const u8) -> i64;
    #[link_name = "_ZNK5realm5Query8find_allEm"]
    fn query_find_all(ret: *mut u8, q: *const u8, limit: usize) -> *mut u8;
    #[link_name = "_ZN5realm9TableViewD1Ev"]
    fn table_view_d1(tv: *mut u8);
    #[link_name = "_ZN5realm9TableView4sortENS_6ColKeyEb"]
    fn table_view_sort_col(tv: *mut u8, col: i64, ascending: bool);
    #[link_name = "_ZN5realm9TableView4sortENS_14SortDescriptorE"]
    fn table_view_sort(tv: *mut u8, order: *mut u8);
    #[link_name = "_ZN5realm14SortDescriptorC1ERKS0_"]
    fn sort_descriptor_copy_c1(this: *mut u8, other: *const u8);
    #[link_name = "_ZN5realm14SortDescriptorD1Ev"]
    fn sort_descriptor_d1(this: *mut u8);
    #[link_name = "_ZNK5realm10Dictionary17clone_as_obj_listEv"]
    fn dictionary_clone_as_obj_list(ret: *mut *mut u8, d: *const u8) -> *mut *mut u8;

    #[link_name = "_ZNK5realm4Spec19is_string_enum_typeEm"]
    fn spec_is_string_enum_type(spec: *const u8, ndx: usize) -> bool;
    #[link_name = "_ZN5realm4Spec16get_enumkeys_refEmRPNS_11ArrayParentE"]
    fn spec_get_enumkeys_ref(spec: *mut u8, ndx: usize, parent: *mut *mut u8) -> usize;
    #[link_name = "_ZN5realm11ClusterTree23enumerate_string_columnENS_6ColKeyE"]
    fn tree_enumerate_string_column(tree: *mut u8, col: i64);
    #[link_name = "_ZN5realm13BPlusTreeBase13init_from_refEm"]
    fn bptree_init_from_ref(tree: *mut u8, r: usize);

    #[link_name = "_ZNK5realm5Array10find_firstElmm"]
    fn array_find_first(a: *const u8, v: i64, begin: usize, end: usize) -> usize;
    #[link_name = "_ZNK5realm12ArrayIntNull10find_firstESt8optionalIlEmm"]
    fn array_int_null_find_first(a: *const u8, v: OptI64, begin: usize, end: usize) -> usize;
    #[link_name = "_ZNK5realm11ArrayString10find_firstENS_10StringDataEmm"]
    fn array_string_find_first(a: *const u8, v: StringData, begin: usize, end: usize) -> usize;
    #[link_name = "_ZNK5realm11ArrayBinary10find_firstENS_10BinaryDataEmm"]
    fn array_binary_find_first(a: *const u8, v: StringData, begin: usize, end: usize) -> usize;
    #[link_name = "_ZNK5realm10ArrayMixed10find_firstENS_5MixedEmm"]
    fn array_mixed_find_first(a: *const u8, v: Mixed, begin: usize, end: usize) -> usize;
    #[link_name = "_ZNK5realm14ArrayTimestamp10find_firstINS_5EqualEEEmNS_9TimestampEmm"]
    fn array_timestamp_find_first(a: *const u8, v: Ts, begin: usize, end: usize) -> usize;
    #[link_name = "_ZNK5realm15ArrayDecimal12810find_firstENS_10Decimal128Emm"]
    fn array_decimal_find_first(a: *const u8, v: Dec, begin: usize, end: usize) -> usize;
    #[link_name = "_ZNK5realm15ArrayFixedBytesINS_8ObjectIdELi12EE10find_firstERKS1_mm"]
    fn array_oid_find_first(a: *const u8, v: *const Oid, begin: usize, end: usize) -> usize;
    #[link_name = "_ZNK5realm19ArrayFixedBytesNullINS_8ObjectIdELi12EE15find_first_nullEmm"]
    fn array_oid_find_first_null(a: *const u8, begin: usize, end: usize) -> usize;
    #[link_name = "_ZNK5realm15ArrayFixedBytesINS_4UUIDELi16EE10find_firstERKS1_mm"]
    fn array_uuid_find_first(a: *const u8, v: *const Uuid, begin: usize, end: usize) -> usize;
    #[link_name = "_ZNK5realm19ArrayFixedBytesNullINS_4UUIDELi16EE15find_first_nullEmm"]
    fn array_uuid_find_first_null(a: *const u8, begin: usize, end: usize) -> usize;
}

unsafe fn query_d1_shim(p: *mut u8) {
    query_d1(p)
}

/// `where()`: `Query(m_own_ref)` built in place in `q` (a `Query` points
/// into itself, so it is never moved), destroyed on scope exit.
unsafe fn where_(q: &mut CxxObj<QUERY_WORDS>, t: *const u8) {
    query_c1(q.ptr(), rd::<TRef>(t, OWN_REF), core::ptr::null_mut());
    q.constructed(query_d1_shim);
}

/// `where().<cond>.count()`
unsafe fn count_where(t: *const u8, cond: impl FnOnce(*mut u8) -> *mut u8) -> usize {
    let mut q = CxxObj::<QUERY_WORDS>::new();
    where_(&mut q, t);
    let r = query_count(cond(q.ptr()));
    q.destroy();
    r
}
/// `where().<cond>.find_all()` into `ret`
unsafe fn find_all_where(ret: *mut u8, t: *const u8, cond: impl FnOnce(*mut u8) -> *mut u8) -> *mut u8 {
    let mut q = CxxObj::<QUERY_WORDS>::new();
    where_(&mut q, t);
    query_find_all(ret, cond(q.ptr()), usize::MAX);
    q.destroy();
    ret
}

// ---------------------------------------------------------------------------
// count
// ---------------------------------------------------------------------------

unsafe fn index_count(index: *mut u8, v: &Mixed) -> usize {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const Mixed) -> usize = vslot(index, VS_SI_COUNT);
    f(index, v)
}

/// `size_t Table::count_int(ColKey, int64_t) const`
#[export_name = "_ZNK5realm5Table9count_intENS_6ColKeyEl"]
pub unsafe extern "C-unwind" fn count_int(t: *const u8, col: i64, value: i64) -> usize {
    let index = get_search_index(t, col);
    if !index.is_null() {
        return index_count(index, &super::index::mixed_of(0, value as u64, 0));
    }
    count_where(t, |q| query_equal_int(q, col, value))
}
/// `size_t Table::count_float(ColKey, float) const`
#[export_name = "_ZNK5realm5Table11count_floatENS_6ColKeyEf"]
pub unsafe extern "C-unwind" fn count_float(t: *const u8, col: i64, value: f32) -> usize {
    count_where(t, |q| query_equal_float(q, col, value))
}
/// `size_t Table::count_double(ColKey, double) const`
#[export_name = "_ZNK5realm5Table12count_doubleENS_6ColKeyEd"]
pub unsafe extern "C-unwind" fn count_double(t: *const u8, col: i64, value: f64) -> usize {
    count_where(t, |q| query_equal_double(q, col, value))
}
/// `size_t Table::count_string(ColKey, StringData) const`
#[export_name = "_ZNK5realm5Table12count_stringENS_6ColKeyENS_10StringDataE"]
pub unsafe extern "C-unwind" fn count_string(t: *const u8, col: i64, value: StringData) -> usize {
    let index = get_search_index(t, col);
    if !index.is_null() {
        return index_count(index, &mixed_string(value));
    }
    count_where(t, |q| query_equal_string(q, col, value, true))
}

struct CountDecimal {
    leaf: *mut u8,
    col: i64,
    value: Dec,
    null_value: bool,
    cnt: usize,
}
unsafe extern "C-unwind" fn count_decimal_cb(obj: *mut u8, cluster: *const u8) -> i32 {
    let c = &mut *(obj as *mut CountDecimal);
    cluster_init_leaf(cluster, c.col, c.leaf);
    let arr = c.leaf.add(8);
    let sz = ArrayPtr(arr).size();
    for i in 0..sz {
        let v = crate::array_decimal128::get(c.leaf, i);
        if (c.null_value && crate::decimal128::is_null(&v)) || crate::decimal128::eq(&v, (&raw const c.value).cast()) {
            c.cnt += 1;
        }
    }
    0
}
/// `size_t Table::count_decimal(ColKey, Decimal128) const`
#[export_name = "_ZNK5realm5Table13count_decimalENS_6ColKeyENS_10Decimal128E"]
pub unsafe extern "C-unwind" fn count_decimal(t: *const u8, col: i64, value: Dec) -> usize {
    let mut buf = LeafBuf::new();
    let leaf = buf.construct(Kind::Decimal, t);
    let null_value = crate::decimal128::is_null((&raw const value).cast());
    let mut c = CountDecimal { leaf: leaf.p, col, value, null_value, cnt: 0 };
    tree_traverse(t.add(CLUSTERS), (&raw mut c).cast(), count_decimal_cb as *const ());
    c.cnt
}

// ---------------------------------------------------------------------------
// find_first
// ---------------------------------------------------------------------------

/// `Mixed(StringData)` / `Mixed(BinaryData)`: null for a null string.
fn mixed_string(v: StringData) -> Mixed {
    if v.data.is_null() {
        MIXED_NULL
    } else {
        super::index::mixed_of(2, v.data as u64, v.size as u64)
    }
}
fn mixed_binary(v: StringData) -> Mixed {
    if v.data.is_null() {
        MIXED_NULL
    } else {
        super::index::mixed_of(4, v.data as u64, v.size as u64)
    }
}

/// One `find_first<T>` instantiation: the null test, the `Mixed` the index
/// and primary-key paths see, and the leaf scan.
trait FindFirst: Copy {
    const KIND: Kind;
    /// `ColKey::is_nullable()` is irrelevant / `value_is_null(value)`
    fn is_null(&self) -> bool;
    /// `Mixed(value)`; `None` for `ObjKey`, which skips both paths.
    unsafe fn mixed(&self) -> Option<Mixed>;
    /// `leaf.find_first(value, begin, end)`
    unsafe fn leaf_find(&self, leaf: *mut u8, begin: usize, end: usize) -> usize;
}

/// The `ArrayPayload` of a constructed leaf (what `init_leaf` fills).
unsafe fn payload(leaf: *mut u8, kind: Kind) -> *mut u8 {
    match kind {
        Kind::Int | Kind::IntNull | Kind::BoolNull => leaf.add(L::Array_SIZE),
        Kind::Float | Kind::Double => leaf.add(L::Node_SIZE),
        _ => leaf,
    }
}

struct FfCtx<T> {
    key: i64,
    col: i64,
    value: T,
    leaf: *mut u8,
    payload: *mut u8,
}
unsafe extern "C-unwind" fn find_first_cb<T: FindFirst>(obj: *mut u8, cluster: *const u8) -> i32 {
    let c = &mut *(obj as *mut FfCtx<T>);
    cluster_init_leaf(cluster, c.col, c.payload);
    let node_size: unsafe extern "C-unwind" fn(*const u8) -> usize = vslot(cluster, VS_CLUSTER_NODE_SIZE);
    let row = c.value.leaf_find(c.leaf, 0, node_size(cluster));
    if row != usize::MAX {
        c.key = get_real_key(cluster, row);
        return 1;
    }
    0
}

unsafe fn find_first<T: FindFirst>(t: *const u8, col: i64, value: T) -> i64 {
    check_column(t, col);
    if col_attrs(col) & ATTR_NULLABLE == 0 && value.is_null() {
        return NULL_KEY;
    }
    if let Some(m) = value.mixed() {
        let index = (*vec::<*mut u8>(t, INDEX_ACCESSORS)).get(col_index(col));
        if !index.is_null() {
            return super::objects::index_find_first(index, &m);
        }
        if col == rd::<i64>(t, PRIMARY_KEY_COL) {
            return super::objects::find_primary_key(t, m);
        }
    }
    let mut buf = LeafBuf::new();
    let leaf = buf.construct(T::KIND, t);
    let mut c = FfCtx { key: NULL_KEY, col, value, leaf: leaf.p, payload: payload(leaf.p, T::KIND) };
    tree_traverse(t.add(CLUSTERS), (&raw mut c).cast(), find_first_cb::<T> as *const ());
    // ~LeafType for the Array/Node-derived leaves ends in ~ArrayPayload.
    match T::KIND {
        Kind::Int | Kind::IntNull | Kind::BoolNull | Kind::Float | Kind::Double => {
            super::index::array_payload_d2(c.payload)
        }
        _ => {}
    }
    c.key
}
const NULL_KEY: i64 = -1;

impl FindFirst for i64 {
    const KIND: Kind = Kind::Int;
    fn is_null(&self) -> bool {
        false
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        Some(super::index::mixed_of(0, *self as u64, 0))
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        array_find_first(leaf, *self, b, e)
    }
}
impl FindFirst for bool {
    const KIND: Kind = Kind::BoolNull;
    fn is_null(&self) -> bool {
        false
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        Some(super::index::mixed_of(1, *self as u64, 0))
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        array_find_first(leaf, *self as i64, b, e)
    }
}
impl FindFirst for OptBool {
    const KIND: Kind = Kind::BoolNull;
    fn is_null(&self) -> bool {
        !self.engaged
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        Some(if self.engaged { super::index::mixed_of(1, self.v as u64, 0) } else { MIXED_NULL })
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        // ArrayBool::find_first(Optional<bool>): `null_value` is 3.
        array_find_first(leaf, if self.engaged { self.v as i64 } else { 3 }, b, e)
    }
}
impl FindFirst for OptI64 {
    const KIND: Kind = Kind::IntNull;
    fn is_null(&self) -> bool {
        !self.engaged
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        Some(if self.engaged { super::index::mixed_of(0, self.v as u64, 0) } else { MIXED_NULL })
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        array_int_null_find_first(leaf, *self, b, e)
    }
}
/// `BasicArray<T>::find_first`: `std::find` with `==` (a NaN never matches).
unsafe fn basic_find<T: Copy + PartialEq>(leaf: *mut u8, v: T, b: usize, e: usize) -> usize {
    let a = ArrayPtr(leaf);
    let end = if e == usize::MAX { a.size() } else { e };
    let data = a.data() as *const T;
    let mut i = b;
    while i != end {
        if *data.add(i) == v {
            return i;
        }
        i += 1;
    }
    usize::MAX
}
impl FindFirst for f32 {
    const KIND: Kind = Kind::Float;
    fn is_null(&self) -> bool {
        crate::obj::is_null_float_bits(self.to_bits())
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        Some(super::index::mixed_of(9, self.to_bits() as u64, 0))
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        basic_find(leaf, *self, b, e)
    }
}
impl FindFirst for f64 {
    const KIND: Kind = Kind::Double;
    fn is_null(&self) -> bool {
        crate::obj::is_null_double_bits(self.to_bits())
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        Some(super::index::mixed_of(10, self.to_bits(), 0))
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        basic_find(leaf, *self, b, e)
    }
}
impl FindFirst for Dec {
    const KIND: Kind = Kind::Decimal;
    fn is_null(&self) -> bool {
        unsafe { crate::decimal128::is_null((self as *const Dec).cast()) }
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        Some(if self.is_null() { MIXED_NULL } else { super::index::mixed_of(11, self.0[0], self.0[1]) })
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        array_decimal_find_first(leaf, *self, b, e)
    }
}
impl FindFirst for Oid {
    const KIND: Kind = Kind::ObjectIdNull;
    fn is_null(&self) -> bool {
        false
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        let mut m = super::index::mixed_of(15, 0, 0);
        core::ptr::copy_nonoverlapping(self.0.as_ptr(), (&raw mut m).cast::<u8>().add(8), 12);
        Some(m)
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        array_oid_find_first(leaf, self, b, e)
    }
}
impl FindFirst for OptOid {
    const KIND: Kind = Kind::ObjectIdNull;
    fn is_null(&self) -> bool {
        !self.engaged
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        if self.engaged {
            self.v.mixed()
        } else {
            Some(MIXED_NULL)
        }
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        if self.engaged {
            array_oid_find_first(leaf, &self.v, b, e)
        } else {
            array_oid_find_first_null(leaf, b, e)
        }
    }
}
impl FindFirst for Uuid {
    const KIND: Kind = Kind::UuidNull;
    fn is_null(&self) -> bool {
        false
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        let mut m = super::index::mixed_of(17, 0, 0);
        core::ptr::copy_nonoverlapping(self.0.as_ptr(), (&raw mut m).cast::<u8>().add(8), 16);
        Some(m)
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        array_uuid_find_first(leaf, self, b, e)
    }
}
impl FindFirst for OptUuid {
    const KIND: Kind = Kind::UuidNull;
    fn is_null(&self) -> bool {
        !self.engaged
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        if self.engaged {
            self.v.mixed()
        } else {
            Some(MIXED_NULL)
        }
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        if self.engaged {
            array_uuid_find_first(leaf, &self.v, b, e)
        } else {
            array_uuid_find_first_null(leaf, b, e)
        }
    }
}
impl FindFirst for Ts {
    const KIND: Kind = Kind::Timestamp;
    fn is_null(&self) -> bool {
        self.is_null
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        Some(if self.is_null {
            MIXED_NULL
        } else {
            super::index::mixed_of(8, self.seconds as u64, self.nanoseconds as u32 as u64)
        })
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        array_timestamp_find_first(leaf, *self, b, e)
    }
}
/// `StringData`
#[derive(Clone, Copy)]
struct Str(StringData);
impl FindFirst for Str {
    const KIND: Kind = Kind::String;
    fn is_null(&self) -> bool {
        self.0.data.is_null()
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        Some(mixed_string(self.0))
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        array_string_find_first(leaf, self.0, b, e)
    }
}
/// `BinaryData`
#[derive(Clone, Copy)]
struct Bin(StringData);
impl FindFirst for Bin {
    const KIND: Kind = Kind::Binary;
    fn is_null(&self) -> bool {
        self.0.data.is_null()
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        Some(mixed_binary(self.0))
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        array_binary_find_first(leaf, self.0, b, e)
    }
}
impl FindFirst for Mixed {
    const KIND: Kind = Kind::Mixed;
    fn is_null(&self) -> bool {
        unsafe { (*(self as *const Mixed as *const u32)) == 0 }
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        Some(*self)
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        array_mixed_find_first(leaf, *self, b, e)
    }
}
/// `ObjKey`: no index or primary-key path.
#[derive(Clone, Copy)]
struct Key(i64);
impl FindFirst for Key {
    const KIND: Kind = Kind::Key;
    fn is_null(&self) -> bool {
        self.0 == NULL_KEY
    }
    unsafe fn mixed(&self) -> Option<Mixed> {
        None
    }
    unsafe fn leaf_find(&self, leaf: *mut u8, b: usize, e: usize) -> usize {
        // ArrayKey::find_first: keys are stored + 1.
        array_find_first(leaf.add(8), self.0 + 1, b, e)
    }
}

macro_rules! find_first_export {
    ($name:ident, $sym:literal, $ty:ty, $wrap:expr) => {
        #[export_name = $sym]
        pub unsafe extern "C-unwind" fn $name(t: *const u8, col: i64, value: <$ty as crate::abi_narrow::Narrow>::Reg) -> i64 {
            let value = <$ty as crate::abi_narrow::Narrow>::from_reg(value);
            find_first(t, col, $wrap(value))
        }
    };
}
fn id<T>(v: T) -> T {
    v
}
find_first_export!(find_first_i64, "_ZNK5realm5Table10find_firstIlEENS_6ObjKeyENS_6ColKeyET_", i64, id);
find_first_export!(find_first_bool_t, "_ZNK5realm5Table10find_firstIbEENS_6ObjKeyENS_6ColKeyET_", bool, id);
find_first_export!(find_first_f32, "_ZNK5realm5Table10find_firstIfEENS_6ObjKeyENS_6ColKeyET_", f32, id);
find_first_export!(find_first_f64, "_ZNK5realm5Table10find_firstIdEENS_6ObjKeyENS_6ColKeyET_", f64, id);
find_first_export!(find_first_dec, "_ZNK5realm5Table10find_firstINS_10Decimal128EEENS_6ObjKeyENS_6ColKeyET_", Dec, id);
find_first_export!(find_first_oid, "_ZNK5realm5Table10find_firstINS_8ObjectIdEEENS_6ObjKeyENS_6ColKeyET_", Oid, id);
find_first_export!(find_first_key, "_ZNK5realm5Table10find_firstINS_6ObjKeyEEES2_NS_6ColKeyET_", i64, Key);
find_first_export!(find_first_opt_bool, "_ZNK5realm5Table10find_firstISt8optionalIbEEENS_6ObjKeyENS_6ColKeyET_", OptBool, id);
find_first_export!(find_first_opt_i64, "_ZNK5realm5Table10find_firstISt8optionalIlEEENS_6ObjKeyENS_6ColKeyET_", OptI64, id);
find_first_export!(find_first_str, "_ZNK5realm5Table10find_firstINS_10StringDataEEENS_6ObjKeyENS_6ColKeyET_", StringData, Str);
find_first_export!(find_first_bin, "_ZNK5realm5Table10find_firstINS_10BinaryDataEEENS_6ObjKeyENS_6ColKeyET_", StringData, Bin);
find_first_export!(find_first_ts, "_ZNK5realm5Table10find_firstINS_9TimestampEEENS_6ObjKeyENS_6ColKeyET_", Ts, id);
find_first_export!(find_first_uuid_t, "_ZNK5realm5Table10find_firstINS_4UUIDEEENS_6ObjKeyENS_6ColKeyET_", Uuid, id);
find_first_export!(find_first_opt_oid, "_ZNK5realm5Table10find_firstISt8optionalINS_8ObjectIdEEEENS_6ObjKeyENS_6ColKeyET_", OptOid, id);
find_first_export!(find_first_opt_uuid, "_ZNK5realm5Table10find_firstISt8optionalINS_4UUIDEEEENS_6ObjKeyENS_6ColKeyET_", OptUuid, id);

/// `find_first<Mixed>`: the `Mixed` is passed in memory.
#[export_name = "_ZNK5realm5Table10find_firstINS_5MixedEEENS_6ObjKeyENS_6ColKeyET_"]
pub unsafe extern "C-unwind" fn find_first_mixed(t: *const u8, col: i64, value: Mixed) -> i64 {
    find_first(t, col, value)
}

/// `ObjKey Table::find_first_null(ColKey) const`
#[export_name = "_ZNK5realm5Table15find_first_nullENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn find_first_null(t: *const u8, col: i64) -> i64 {
    let mut q = CxxObj::<QUERY_WORDS>::new();
    where_(&mut q, t);
    let r = query_find(query_equal_null(q.ptr(), col));
    q.destroy();
    r
}
/// `find_first<null>`
#[export_name = "_ZNK5realm5Table10find_firstINS_4nullEEENS_6ObjKeyENS_6ColKeyET_"]
pub unsafe extern "C-unwind" fn find_first_null_t(t: *const u8, col: i64) -> i64 {
    find_first_null(t, col)
}
/// `find_first<util::Optional<float>>`
#[export_name = "_ZNK5realm5Table10find_firstISt8optionalIfEEENS_6ObjKeyENS_6ColKeyET_"]
pub unsafe extern "C-unwind" fn find_first_opt_f32(t: *const u8, col: i64, value: OptF32) -> i64 {
    if value.engaged {
        find_first(t, col, value.v)
    } else {
        find_first_null(t, col)
    }
}
/// `find_first<util::Optional<double>>`
#[export_name = "_ZNK5realm5Table10find_firstISt8optionalIdEEENS_6ObjKeyENS_6ColKeyET_"]
pub unsafe extern "C-unwind" fn find_first_opt_f64(t: *const u8, col: i64, value: OptF64) -> i64 {
    if value.engaged {
        find_first(t, col, value.v)
    } else {
        find_first_null(t, col)
    }
}

/// `ObjKey Table::find_first_int(ColKey, int64_t) const`
#[export_name = "_ZNK5realm5Table14find_first_intENS_6ColKeyEl"]
pub unsafe extern "C-unwind" fn find_first_int(t: *const u8, col: i64, value: i64) -> i64 {
    if super::objects::is_nullable(t, col) {
        find_first(t, col, OptI64 { v: value, engaged: true })
    } else {
        find_first(t, col, value)
    }
}
/// `ObjKey Table::find_first_bool(ColKey, bool) const`
#[export_name = "_ZNK5realm5Table15find_first_boolENS_6ColKeyEb"]
pub unsafe extern "C-unwind" fn find_first_bool(t: *const u8, col: i64, value: u32) -> i64 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let value: bool = value as u8 != 0;
    if super::objects::is_nullable(t, col) {
        find_first(t, col, OptBool { v: value, engaged: true })
    } else {
        find_first(t, col, value)
    }
}
find_first_export!(find_first_timestamp, "_ZNK5realm5Table20find_first_timestampENS_6ColKeyENS_9TimestampE", Ts, id);
find_first_export!(find_first_object_id, "_ZNK5realm5Table20find_first_object_idENS_6ColKeyENS_8ObjectIdE", Oid, id);
find_first_export!(find_first_float, "_ZNK5realm5Table16find_first_floatENS_6ColKeyEf", f32, id);
find_first_export!(find_first_double, "_ZNK5realm5Table17find_first_doubleENS_6ColKeyEd", f64, id);
find_first_export!(find_first_decimal, "_ZNK5realm5Table18find_first_decimalENS_6ColKeyENS_10Decimal128E", Dec, id);
find_first_export!(find_first_string, "_ZNK5realm5Table17find_first_stringENS_6ColKeyENS_10StringDataE", StringData, Str);
find_first_export!(find_first_binary, "_ZNK5realm5Table17find_first_binaryENS_6ColKeyENS_10BinaryDataE", StringData, Bin);
find_first_export!(find_first_uuid, "_ZNK5realm5Table15find_first_uuidENS_6ColKeyENS_4UUIDE", Uuid, id);

// ---------------------------------------------------------------------------
// find_all and sorted views
// ---------------------------------------------------------------------------

macro_rules! find_all_export {
    ($name:ident, $sym:literal, $cname:ident, $csym:literal, $ty:ty, $eq:expr) => {
        #[export_name = $sym]
        pub unsafe extern "C-unwind" fn $name(ret: *mut u8, t: *mut u8, col: i64, value: <$ty as crate::abi_narrow::Narrow>::Reg) -> *mut u8 {
            let value = <$ty as crate::abi_narrow::Narrow>::from_reg(value);
            find_all_where(ret, t, |q| $eq(q, col, value))
        }
        #[export_name = $csym]
        pub unsafe extern "C-unwind" fn $cname(ret: *mut u8, t: *const u8, col: i64, value: <$ty as crate::abi_narrow::Narrow>::Reg) -> *mut u8 {
            let value = <$ty as crate::abi_narrow::Narrow>::from_reg(value);
            find_all_where(ret, t, |q| $eq(q, col, value))
        }
    };
}
find_all_export!(
    find_all_int,
    "_ZN5realm5Table12find_all_intENS_6ColKeyEl",
    find_all_int_c,
    "_ZNK5realm5Table12find_all_intENS_6ColKeyEl",
    i64,
    |q, c, v| query_equal_int(q, c, v)
);
find_all_export!(
    find_all_float,
    "_ZN5realm5Table14find_all_floatENS_6ColKeyEf",
    find_all_float_c,
    "_ZNK5realm5Table14find_all_floatENS_6ColKeyEf",
    f32,
    |q, c, v| query_equal_float(q, c, v)
);
find_all_export!(
    find_all_double,
    "_ZN5realm5Table15find_all_doubleENS_6ColKeyEd",
    find_all_double_c,
    "_ZNK5realm5Table15find_all_doubleENS_6ColKeyEd",
    f64,
    |q, c, v| query_equal_double(q, c, v)
);
find_all_export!(
    find_all_string,
    "_ZN5realm5Table15find_all_stringENS_6ColKeyENS_10StringDataE",
    find_all_string_c,
    "_ZNK5realm5Table15find_all_stringENS_6ColKeyENS_10StringDataE",
    StringData,
    |q, c, v| query_equal_string(q, c, v, true)
);

/// `TableView Table::find_all_bool(ColKey, bool)`
#[export_name = "_ZN5realm5Table13find_all_boolENS_6ColKeyEb"]
pub unsafe extern "C-unwind" fn find_all_bool(ret: *mut u8, t: *mut u8, col: i64, value: u32) -> *mut u8 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let value: bool = value as u8 != 0;
    find_all_where(ret, t, |q| query_equal_bool(q, col, value))
}
/// `TableView Table::find_all_bool(ColKey, bool) const`: the C++ calls
/// `find_all<int64_t>`, so the query compares as an integer.
#[export_name = "_ZNK5realm5Table13find_all_boolENS_6ColKeyEb"]
pub unsafe extern "C-unwind" fn find_all_bool_c(ret: *mut u8, t: *const u8, col: i64, value: u32) -> *mut u8 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let value: bool = value as u8 != 0;
    find_all_where(ret, t, |q| query_equal_int(q, col, value as i64))
}

/// `TableView Table::find_all_null(ColKey)`
#[export_name = "_ZN5realm5Table13find_all_nullENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn find_all_null(ret: *mut u8, t: *mut u8, col: i64) -> *mut u8 {
    find_all_where(ret, t, |q| query_equal_null(q, col))
}
#[export_name = "_ZNK5realm5Table13find_all_nullENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn find_all_null_c(ret: *mut u8, t: *const u8, col: i64) -> *mut u8 {
    find_all_where(ret, t, |q| query_equal_null(q, col))
}

/// `TableView Table::find_all_binary(ColKey, BinaryData)`: not supported.
#[export_name = "_ZN5realm5Table15find_all_binaryENS_6ColKeyENS_10BinaryDataE"]
pub unsafe extern "C-unwind" fn find_all_binary(_ret: *mut u8, _t: *mut u8, _col: i64, _value: StringData) -> *mut u8 {
    use crate::exceptions::Exception as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let pe = PendingException::new(L::Exception_SIZE);
    let msg = b"Table::find_all_binary not supported";
    crate::exceptions::exception_c1(pe.ptr(), crate::error_codes::code::IllegalOperation, msg.len(), msg.as_ptr());
    pe.throw(T::TI.as_ptr().cast(), d1)
}
#[export_name = "_ZNK5realm5Table15find_all_binaryENS_6ColKeyENS_10BinaryDataE"]
pub unsafe extern "C-unwind" fn find_all_binary_c(ret: *mut u8, t: *const u8, col: i64, value: StringData) -> *mut u8 {
    find_all_binary(ret, t.cast_mut(), col, value)
}

/// `TableView Table::find_all_fulltext(ColKey, StringData) const`
#[export_name = "_ZNK5realm5Table17find_all_fulltextENS_6ColKeyENS_10StringDataE"]
pub unsafe extern "C-unwind" fn find_all_fulltext(ret: *mut u8, t: *const u8, col: i64, terms: StringData) -> *mut u8 {
    find_all_where(ret, t, |q| query_fulltext(q, col, terms))
}

/// `TableView tv = where().find_all();` built in `ret`, destroyed if a
/// later step unwinds.
struct TvGuard(*mut u8);
impl Drop for TvGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { table_view_d1(self.0) }
        }
    }
}

/// `TableView Table::get_sorted_view(ColKey, bool)`
#[export_name = "_ZN5realm5Table15get_sorted_viewENS_6ColKeyEb"]
pub unsafe extern "C-unwind" fn get_sorted_view_col(ret: *mut u8, t: *mut u8, col: i64, ascending: u32) -> *mut u8 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let ascending: bool = ascending as u8 != 0;
    find_all_where(ret, t, |q| q);
    let mut g = TvGuard(ret);
    table_view_sort_col(ret, col, ascending);
    g.0 = core::ptr::null_mut();
    ret
}
#[export_name = "_ZNK5realm5Table15get_sorted_viewENS_6ColKeyEb"]
pub unsafe extern "C-unwind" fn get_sorted_view_col_c(ret: *mut u8, t: *const u8, col: i64, ascending: u32) -> *mut u8 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let ascending: bool = ascending as u8 != 0;
    get_sorted_view_col(ret, t.cast_mut(), col, (ascending) as u32)
}

/// A `SortDescriptor` copy (a user-declared destructor means no move
/// constructor: `std::move` into a by-value parameter copies).
struct SdCopy(CxxObj<{ L::SortDescriptor_SIZE / 8 }>);
impl SdCopy {
    /// The copy is built in place, never moved afterwards.
    unsafe fn copy_from(&mut self, from: *const u8) {
        sort_descriptor_copy_c1(self.0.ptr(), from);
        self.0.constructed(sd_d1_shim);
    }
}
unsafe fn sd_d1_shim(p: *mut u8) {
    sort_descriptor_d1(p)
}

/// `TableView Table::get_sorted_view(SortDescriptor)`
#[export_name = "_ZN5realm5Table15get_sorted_viewENS_14SortDescriptorE"]
pub unsafe extern "C-unwind" fn get_sorted_view(ret: *mut u8, t: *mut u8, order: *mut u8) -> *mut u8 {
    find_all_where(ret, t, |q| q);
    let mut g = TvGuard(ret);
    {
        let mut tmp = SdCopy(CxxObj::new());
        tmp.copy_from(order);
        table_view_sort(ret, tmp.0.ptr());
        tmp.0.destroy();
    }
    g.0 = core::ptr::null_mut();
    ret
}
#[export_name = "_ZNK5realm5Table15get_sorted_viewENS_14SortDescriptorE"]
pub unsafe extern "C-unwind" fn get_sorted_view_c(ret: *mut u8, t: *const u8, order: *mut u8) -> *mut u8 {
    let mut tmp = SdCopy(CxxObj::new());
        tmp.copy_from(order);
    get_sorted_view(ret, t.cast_mut(), tmp.0.ptr());
    tmp.0.destroy();
    ret
}

/// `Query Table::where(const Dictionary&) const`
#[export_name = "_ZNK5realm5Table5whereERKNS_10DictionaryE"]
pub unsafe extern "C-unwind" fn where_dictionary(ret: *mut u8, t: *const u8, dict: *const u8) -> *mut u8 {
    struct Uptr(*mut u8);
    impl Drop for Uptr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { virtual_d0(self.0) }
            }
        }
    }
    let mut list = Uptr(core::ptr::null_mut());
    dictionary_clone_as_obj_list(&mut list.0, dict);
    query_c1_list(ret, rd::<TRef>(t, OWN_REF), &mut list.0);
    ret
}

// ---------------------------------------------------------------------------
// Enumerated strings
// ---------------------------------------------------------------------------

/// `void Table::enumerate_string_column(ColKey)`
#[export_name = "_ZN5realm5Table23enumerate_string_columnENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn enumerate_string_column(t: *mut u8, col: i64) {
    check_column(t, col);
    let column_ndx = colkey2spec_ndx(t, col);
    if col_type(col) == COL_TYPE_STRING && col_attrs(col) & ATTR_COLLECTION == 0 && !spec_is_string_enum_type(t.add(SPEC), column_ndx) {
        tree_enumerate_string_column(t.add(CLUSTERS), col);
    }
}

/// `size_t Table::get_num_unique_values(ColKey) const`
#[export_name = "_ZNK5realm5Table21get_num_unique_valuesENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_num_unique_values(t: *const u8, col: i64) -> usize {
    if !spec_is_string_enum_type(t.add(SPEC), colkey2spec_ndx(t, col)) {
        return 0;
    }
    let mut parent = core::ptr::null_mut();
    let r = spec_get_enumkeys_ref(t.add(SPEC).cast_mut(), colkey2spec_ndx(t, col), &mut parent);
    let mut tree = super::nullability::StackTree::new();
    super::nullability::construct_tree::<crate::collection_parent::elem::StrE>(&mut tree, t.cast_mut());
    bptree_init_from_ref(tree.p(), r);
    rd::<usize>(tree.p(), L::BPlusTreeBase_m_size)
}

// ---------------------------------------------------------------------------
// Backlink columns
// ---------------------------------------------------------------------------

/// `std::vector<std::pair<TableKey, ColKey>> Table::get_incoming_link_columns() const noexcept`
#[export_name = "_ZNK5realm5Table25get_incoming_link_columnsEv"]
pub unsafe extern "C-unwind" fn get_incoming_link_columns(ret: *mut Vec3<[u64; 2]>, t: *const u8) -> *mut Vec3<[u64; 2]> {
    ret.write(Vec3::EMPTY);
    let v = *vec::<i64>(t, LEAF_NDX2COLKEY);
    let mut p = v.b;
    while p != v.e {
        let col = *p;
        p = p.add(1);
        if col == COLKEY_NULL || col_type(col) != COL_TYPE_BACKLINK {
            continue;
        }
        let origin_table_key = super::columns::get_opposite_table_key(t, col);
        let origin_link_col = get_opposite_column(t, col);
        (*ret).push([origin_table_key as u64, origin_link_col as u64]);
    }
    ret
}

/// `Table::BacklinkOrigin Table::find_backlink_origin(StringData, StringData) const noexcept`
#[export_name = "_ZNK5realm5Table20find_backlink_originENS_10StringDataES1_"]
pub unsafe extern "C-unwind" fn find_backlink_origin_by_name(
    ret: *mut super::objects::OptBacklinkOrigin,
    t: *const u8,
    origin_table_name: StringData,
    origin_col_name: StringData,
) -> *mut super::objects::OptBacklinkOrigin {
    (*ret).clear();
    let v = *vec::<i64>(t, LEAF_NDX2COLKEY);
    let mut p = v.b;
    while p != v.e {
        let col = *p;
        p = p.add(1);
        if col == COLKEY_NULL || col_type(col) != COL_TYPE_BACKLINK {
            continue;
        }
        let origin_table = get_opposite_table(t, col);
        let origin_link_col = get_opposite_column(t, col);
        let r = crate::table_ref::TableRefRepr { m_table: origin_table.ptr as *mut u8, m_instance_version: origin_table.ver };
        let ot = crate::table_ref::table_ref_arrow(&r);
        if crate::query_engine::strings::sd_eq(super::objects::get_name(ot), origin_table_name) {
            let ot = crate::table_ref::table_ref_arrow(&r);
            if crate::query_engine::strings::sd_eq(super::index::get_column_name(ot, origin_link_col), origin_col_name) {
                (*ret).set(origin_table, origin_link_col);
                break;
            }
        }
    }
    ret
}

/// `ColKey Table::find_opposite_column(ColKey) const`
#[export_name = "_ZNK5realm5Table20find_opposite_columnENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn find_opposite_column(t: *const u8, col: i64) -> i64 {
    let a = arr(t, OPPOSITE_COLUMN);
    let n = a.size();
    for i in 0..n {
        if a.get(i) == col {
            return crate::spec::get_key(t.add(SPEC), leaf_ndx2spec_ndx(t, i));
        }
    }
    COLKEY_NULL
}

// ---------------------------------------------------------------------------
// Small members
// ---------------------------------------------------------------------------

/// `bool Table::is_list(ColKey) const`
#[export_name = "_ZNK5realm5Table7is_listENS_6ColKeyE"]
pub extern "C" fn is_list(_t: *const u8, col: i64) -> bool {
    col_attrs(col) & ATTR_LIST != 0
}

/// `void Table::verify() const`: empty without `REALM_DEBUG`.
#[export_name = "_ZNK5realm5Table6verifyEv"]
pub extern "C" fn verify(_t: *const u8) {}

/// `void Table::set_col_key_sequence_number(uint64_t)`
#[export_name = "_ZN5realm5Table27set_col_key_sequence_numberEm"]
pub unsafe extern "C-unwind" fn set_col_key_sequence_number(t: *mut u8, seq: u64) {
    arr(t, TOP).set(TOP_COLUMN_KEY, super::columns::make_tagged(seq));
}

/// `static const uint64_t Table::max_num_columns`
#[export_name = "_ZN5realm5Table15max_num_columnsE"]
pub static MAX_NUM_COLUMNS: u64 = 0xFFFF;
crate::narrow_identity!(OptI64, OptBool, OptF32, OptF64, Oid, Uuid, OptOid, OptUuid, Ts, Dec);
