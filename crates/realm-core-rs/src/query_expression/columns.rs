//! `Columns<Link>`, `LinkCount`, `SizeOperator<int64_t>`, `ColumnListBase`,
//! `ColumnsCollection<Mixed>` and the classes built on it
//! (`ColumnListSize<Mixed>`, `ColumnListElementLength<Mixed>`,
//! `CollectionColumnAggregate<Mixed, Op>`), and
//! `Columns<StringData>::fulltext`.

use super::*;
use crate::abi::array::ArrayPtr;
use crate::cluster::leaf::{construct_at, Kind};
use crate::query_engine::strings::{link_map_destroy, LM_SIZE};

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

// Columns<Link>
const CL_LM: usize = L::ColumnsLink_m_link_map;
const CL_CMP: usize = L::ColumnsLink_m_comparison_type;
const CL_IS_LIST: usize = L::ColumnsLink_m_is_list;
const CL_SIZE: usize = L::ColumnsLink_SIZE;
const _: () = assert!(CL_LM == 8 && CL_CMP == 216 && CL_IS_LIST == 218 && CL_SIZE == 224);

// LinkCount
const LC_LM: usize = L::LinkCount_m_link_map;
const LC_COL: usize = L::LinkCount_m_column_key;
const LC_SIZE: usize = L::LinkCount_SIZE;
const _: () = assert!(LC_LM == 8 && LC_COL == 216 && LC_SIZE == 224 && LM_SIZE == 208);

// SizeOperator<int64_t>
const SO_EXPR: usize = L::SizeOperatorInt_m_expr;
const SO_SIZE: usize = L::SizeOperatorInt_SIZE;
const _: () = assert!(SO_EXPR == 8 && SO_SIZE == 16);

// ColumnListBase (offsets inside it)
const CLB_COL: usize = L::ColumnListBase_m_column_key;
const CLB_LM: usize = L::ColumnListBase_m_link_map;
const CLB_LEAF: usize = L::ColumnListBase_m_leaf;
const CLB_LEAF_ENGAGED: usize = CLB_LEAF + L::ArrayInteger_SIZE;
const CLB_CMP: usize = L::ColumnListBase_m_comparison_type;
const _: () = assert!(CLB_COL == 8 && CLB_LM == 16 && CLB_LEAF == 224 && CLB_LEAF_ENGAGED == 344 && CLB_CMP == 352);

// ColumnsCollection<Mixed> (offsets from the Subexpr2 subobject)
pub(crate) const CC_CLB: usize = L::ColumnsCollectionMixed_ColumnListBase;
pub(crate) const CC_COL: usize = CC_CLB + CLB_COL;
pub(crate) const CC_LM: usize = CC_CLB + CLB_LM;
pub(crate) const CC_LEAF: usize = CC_CLB + CLB_LEAF;
pub(crate) const CC_LEAF_ENGAGED: usize = CC_CLB + CLB_LEAF_ENGAGED;
pub(crate) const CC_CMP: usize = CC_CLB + CLB_CMP;
pub(crate) const CC_NULLABLE: usize = L::ColumnsCollectionMixed_m_is_nullable_storage;
pub(crate) const CC_INDEX: usize = L::ColumnsCollectionMixed_m_index;
pub(crate) const CC_INDEX_ENGAGED: usize = CC_INDEX + 8;
pub(crate) const CC_LIST_REFS: usize = L::ColumnsCollectionMixed_m_list_refs;
pub(crate) const CC_SIZE: usize = L::ColumnsCollectionMixed_SIZE;
const _: () = assert!(CC_CLB == 8 && CC_COL == 16 && CC_LM == 24 && CC_LEAF == 232 && CC_LEAF_ENGAGED == 352);
const _: () = assert!(CC_CMP == 360 && CC_NULLABLE == 362 && CC_INDEX == 368 && CC_LIST_REFS == 384 && CC_SIZE == 616);
const _: () = assert!(L::ColumnListSizeMixed_SIZE == CC_SIZE);

// ColumnListElementLength<Mixed> / CollectionColumnAggregate<Mixed, Op>
pub(crate) const ELL_LIST: usize = L::ColumnListElementLengthMixed_m_list;
pub(crate) const ELL_SIZE: usize = L::ColumnListElementLengthMixed_SIZE;
pub(crate) const CCA_CC: usize = L::CollectionColumnAggregateMixedSum_m_columns_collection;
pub(crate) const CCA_KEY_TYPE: usize = L::CollectionColumnAggregateMixedSum_m_dictionary_key_type;
pub(crate) const CCA_KEY_TYPE_ENGAGED: usize = CCA_KEY_TYPE + 4;
pub(crate) const CCA_SIZE: usize = L::CollectionColumnAggregateMixedSum_SIZE;
const _: () = assert!(ELL_LIST == 8 && ELL_SIZE == 624 && CCA_CC == 8 && CCA_KEY_TYPE == 624 && CCA_SIZE == 632);

/// `Columns<StringData>`: the link map and the column key.
const CS_LM: usize = 0x10;
const CS_COL: usize = 0xe0;
const _: () = assert!(L::Query_SIZE == 136 && L::Table_m_own_ref == 0x520);

const MT_DECIMAL: u32 = 12;

/// `Decimal128` returned by value (two INTEGER eightbytes, rax:rdx).
#[repr(C)]
struct Dec {
    lo: u64,
    hi: u64,
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm3Obj4_getIlEET_NS_6ColKey3IdxE"]
    fn obj_get_int_idx(obj: *const u8, idx: u32) -> i64;
    #[link_name = "_ZN5realm5_impl28get_collection_size_from_refEmRNS_9AllocatorE"]
    fn get_collection_size_from_ref(r: usize, alloc: *mut u8) -> usize;
    #[link_name = "_ZNK5realm5Table18get_opposite_tableENS_6ColKeyE"]
    fn table_get_opposite_table(t: *const u8, col: i64) -> TableRef;
    #[link_name = "_ZNK5realm9BPlusTreeINS_5MixedEE3getEm"]
    fn bptree_mixed_get(ret: *mut Mixed, this: *const u8, n: usize) -> *mut Mixed;
    #[link_name = "_ZN5realm9BPlusTreeINS_5MixedEED1Ev"]
    fn bptree_mixed_d1(this: *mut u8);
    #[link_name = "_ZN5realm13BPlusTreeBase13init_from_refEm"]
    fn bptree_init_from_ref(this: *mut u8, r: usize);
    #[link_name = "_ZNK5realm4util9Printable3strB5cxx11Ev"]
    fn printable_str(ret: *mut u8, this: *const u8) -> *mut u8;
    #[link_name = "_ZN5realmlsERSoRKNS_11PathElementE"]
    fn ostream_path_element(os: *mut u8, pe: *const u8) -> *mut u8;
    #[link_name = "_ZN5realmlsERSoRKSt6vectorINS_11PathElementESaIS2_EE"]
    fn ostream_path(os: *mut u8, path: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm5QueryC1ENS_13ConstTableRefEPNS_9TableViewE"]
    fn query_c1(this: *mut u8, table: TableRef, tv: *mut u8);
    #[link_name = "_ZN5realm5Query8fulltextENS_6ColKeyENS_10StringDataERKNS_7LinkMapE"]
    fn query_fulltext(this: *mut u8, col: i64, data: *const u8, size: usize, lm: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm5QueryC1ERKS0_"]
    fn query_copy(this: *mut u8, other: *const u8);
    #[link_name = "_ZN5realm5QueryD1Ev"]
    fn query_d1(this: *mut u8);
    #[link_name = "_ZN5realm12ArrayPayloadD2Ev"]
    fn array_payload_d2(this: *mut u8);
    #[link_name = "_ZNK5realm7Cluster9init_leafENS_6ColKeyEPNS_12ArrayPayloadE"]
    fn cluster_init_leaf(this: *const u8, col: i64, leaf: *mut u8);
    #[link_name = "_ZN5realm10DictionaryC1ERNS_9AllocatorENS_6ColKeyEm"]
    fn dictionary_c1(this: *mut u8, alloc: *mut u8, col: i64, r: usize);
    #[link_name = "_ZN5realm10DictionaryD1Ev"]
    fn dictionary_d1(this: *mut u8);
    #[link_name = "_ZNK5realm3Obj14get_dictionaryENS_6ColKeyE"]
    fn obj_get_dictionary(ret: *mut u8, obj: *const u8, col: i64) -> *mut u8;
    #[link_name = "_ZNK5realm10Dictionary4sizeEv"]
    fn dictionary_size(this: *const u8) -> usize;
    #[link_name = "_ZNK5realm10Dictionary6do_maxEPm"]
    fn dictionary_do_max(ret: *mut u8, this: *const u8, ndx: *mut usize) -> *mut u8;
    #[link_name = "_ZNK5realm10Dictionary6do_minEPm"]
    fn dictionary_do_min(ret: *mut u8, this: *const u8, ndx: *mut usize) -> *mut u8;
    #[link_name = "_ZNK5realm10Dictionary6do_sumEPm"]
    fn dictionary_do_sum(ret: *mut u8, this: *const u8, ndx: *mut usize) -> *mut u8;
    #[link_name = "_ZNK5realm10Dictionary6do_avgEPm"]
    fn dictionary_do_avg(ret: *mut u8, this: *const u8, ndx: *mut usize) -> *mut u8;
    #[link_name = "_ZN5realm10Decimal128C1Ev"]
    fn decimal_c1(this: *mut [u64; 2]);
    #[link_name = "_ZNK5realm10Decimal1287is_nullEv"]
    fn decimal_is_null(this: *const [u64; 2]) -> bool;
    #[link_name = "_ZNK5realm10Decimal1286is_nanEv"]
    fn decimal_is_nan(this: *const [u64; 2]) -> bool;
    #[link_name = "_ZNK5realm10Decimal128dvEm"]
    fn decimal_div(this: *const [u64; 2], n: usize) -> Dec;
    #[link_name = "_ZNK5realm5Mixed21accumulate_numeric_toERNS_10Decimal128E"]
    fn mixed_accumulate_numeric_to(this: *const Mixed, dest: *mut [u64; 2]) -> bool;
    #[link_name = "_ZNK5realm5Mixed7compareERKS0_"]
    fn mixed_compare(this: *const Mixed, other: *const Mixed) -> i32;
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
}

// ---------------------------------------------------------------------------
// shared helpers
// ---------------------------------------------------------------------------

#[inline]
pub(crate) unsafe fn idx_row(index: *const u8) -> usize {
    rd(index, IDX_ROW)
}
/// `index.initialize()`
#[inline]
pub(crate) unsafe fn idx_initialize(index: *const u8) -> bool {
    rd::<usize>(index, IDX_SUB) == 0
}
/// `index.set_size(s)`
#[inline]
pub(crate) unsafe fn idx_set_size(index: *mut u8, s: usize) -> bool {
    wr::<usize>(index, IDX_SUB_SIZE, s);
    s != 0
}
/// `index.get_and_incr_sub_index()`
#[inline]
pub(crate) unsafe fn idx_next(index: *mut u8) -> usize {
    let s: usize = rd(index, IDX_SUB);
    wr::<usize>(index, IDX_SUB, s + 1);
    s
}

#[inline]
pub(crate) unsafe fn arrow(t: &TableRef) -> *mut u8 {
    const_table_ref_arrow(t)
}

/// `ColKey::get_index().val`
#[inline]
pub(crate) fn col_index(col: i64) -> u32 {
    (col & 0xffff) as u32
}

pub(crate) fn mixed_null() -> Mixed {
    Mixed { m_type: MT_NULL, _pad: 0, w: [0; 2] }
}
/// `Mixed(Decimal128)`: null when the decimal is the null value.
pub(crate) unsafe fn mixed_decimal(d: [u64; 2]) -> Mixed {
    if decimal_is_null(&d) {
        mixed_null()
    } else {
        Mixed { m_type: MT_DECIMAL, _pad: 0, w: d }
    }
}
#[inline]
pub(crate) unsafe fn vb_set_value(vb: *mut u8, i: usize, m: &Mixed) {
    vb_set_mixed(vb, i, (m as *const Mixed).cast());
}

/// `std::vector<ObjKey> links = m_link_map.get_links(index);`
pub(crate) unsafe fn get_links(lm: *const u8, row: usize) -> KeyVec {
    let mut v = KeyVec(CxxVec::new());
    link_map_get_links(&mut v.0, lm, row);
    v
}
#[inline]
pub(crate) unsafe fn key_at(v: &KeyVec, i: usize) -> i64 {
    rd(v.0.begin, i * 8)
}

/// `Value<int64_t>()` constructed in place at `p`.
pub(crate) unsafe fn value_int_construct(p: *mut u8) {
    wr::<*const u8>(p, 0, value_int_vptr());
    vb_default(p.add(VAL_BASE));
    wr::<u8>(p, VAL_CMP + 1, 0);
}

/// `ArrayInteger` in `std::optional<ArrayInteger>` at `leaf` (engaged flag
/// after it): `~optional()`.
pub(crate) unsafe fn leaf_reset(leaf: *mut u8) {
    if rd::<u8>(leaf, L::ArrayInteger_SIZE) != 0 {
        wr::<u8>(leaf, L::ArrayInteger_SIZE, 0);
        let vt = crate::array_integer::rtti::VTABLE.as_ptr().cast::<u8>();
        wr::<*const u8>(leaf, 0, vt.add(L::ArrayInteger_VT_NODE));
        wr::<*const u8>(leaf, L::Array_ARRAYPARENT_BASE, vt.add(L::ArrayInteger_VT_PARENT));
        wr::<*const u8>(leaf, L::Array_SIZE, vt.add(L::ArrayInteger_VT_PAYLOAD));
        array_payload_d2(leaf.add(L::Array_SIZE));
    }
}

/// `m_leaf.emplace(m_link_map.get_base_table()->get_alloc());
/// cluster->init_leaf(col, &*m_leaf);`
pub(crate) unsafe fn emplace_leaf_and_init(leaf: *mut u8, lm: *const u8, cluster: *const u8, col: i64) {
    let base = lm_base_table(lm);
    let alloc = arrow(&base);
    leaf_reset(leaf);
    construct_at(leaf, Kind::Int, alloc);
    wr::<u8>(leaf, L::ArrayInteger_SIZE, 1);
    cluster_init_leaf(cluster, col, leaf.add(L::Array_SIZE));
}

/// `a.description(state) + b`: libstdc++ `operator+(string&&, string&&)`
/// of two description strings, both destroyed afterwards.
/// The strings are taken by reference: a `std::string` in SSO form points
/// into itself, so it must never be moved as Rust bytes.
pub(crate) unsafe fn plus_strings(ret: *mut u8, a: &mut LocalString, b: &mut LocalString) {
    let ga = StringGuard(a.ptr());
    let gb = StringGuard(b.ptr());
    s_plus_rr(ret, a.ptr(), b.ptr());
    drop(gb);
    drop(ga);
}
/// `state.describe_expression_type(cmp) + state.describe_columns(lm, col)`
pub(crate) unsafe fn describe_type_and_columns(ret: *mut u8, state: *mut u8, cmp: u16, lm: *const u8, col: i64) {
    // GCC evaluates the right operand first.
    let mut b = LocalString::new();
    describe_columns(b.ptr(), state, lm, col);
    let gb = StringGuard(b.ptr());
    let mut a = LocalString::new();
    describe_expression_type(a.ptr(), state, cmp as u32);
    core::mem::forget(gb);
    plus_strings(ret, &mut a, &mut b);
}
/// `std::move(s) + "a" + "b"`: both appends into `s`, then moved to `ret`.
pub(crate) unsafe fn append_and_move(ret: *mut u8, s: &mut LocalString, parts: &[&[u8]]) {
    let g = StringGuard(s.ptr());
    for p in parts {
        s_append(s.ptr(), p);
    }
    s_move_construct(ret, s.ptr());
    drop(g);
}

// ---------------------------------------------------------------------------
// Columns<Link>
// ---------------------------------------------------------------------------

#[inline]
unsafe fn cl_lm(this: *const u8) -> *mut u8 {
    this.add(CL_LM) as *mut u8
}

/// `void Columns<Link>::evaluate(Subexpr::Index&, ValueBase&)`
#[export_name = "_ZN5realm7ColumnsINS_4LinkEE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn columns_link_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    let lm = cl_lm(this);
    let links = get_links(lm, idx_row(index));
    let n = links.0.len();
    if lm_only_unary(lm) {
        let key = if n != 0 { key_at(&links, 0) } else { NULL_KEY };
        vb_init(dest, false, 1);
        vb_set_obj_key(dest, 0, key);
    } else {
        vb_init(dest, true, n);
        for i in 0..n {
            vb_set_obj_key(dest, i, key_at(&links, i));
        }
    }
}

#[export_name = "_ZN5realm7ColumnsINS_4LinkEE11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn columns_link_set_cluster(this: *mut u8, cluster: *const u8) {
    link_map_set_cluster(cl_lm(this), cluster)
}
#[export_name = "_ZN5realm7ColumnsINS_4LinkEE14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn columns_link_set_base_table(this: *mut u8, t: TableRef) {
    link_map_set_base_table(cl_lm(this), t)
}
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE14get_base_tableEv"]
pub unsafe extern "C-unwind" fn columns_link_get_base_table(this: *const u8) -> TableRef {
    lm_base_table(cl_lm(this))
}
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE16get_target_tableEv"]
pub unsafe extern "C-unwind" fn columns_link_get_target_table(this: *const u8) -> TableRef {
    lm_target_table(cl_lm(this))
}
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE19get_comparison_typeEv"]
pub unsafe extern "C-unwind" fn columns_link_get_comparison_type(this: *const u8) -> u16 {
    rd(this, CL_CMP)
}
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE19has_multiple_valuesEv"]
pub unsafe extern "C-unwind" fn columns_link_has_multiple_values(this: *const u8) -> bool {
    rd::<u8>(this, CL_IS_LIST) != 0 || !lm_only_unary(cl_lm(this))
}
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS4_EE"]
pub unsafe extern "C-unwind" fn columns_link_collect_dependencies(this: *const u8, tables: *mut CxxVec<4>) {
    link_map_collect_dependencies(cl_lm(this), tables)
}
/// `state.describe_expression_type(m_comparison_type) +
/// state.describe_columns(m_link_map, ColKey())`
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn columns_link_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    describe_type_and_columns(ret, state, rd(this, CL_CMP), cl_lm(this), i64::MAX);
    ret
}
/// `new Columns<Link>(*this)`
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE5cloneEv"]
pub unsafe extern "C-unwind" fn columns_link_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(CL_SIZE);
    let p = g.p;
    wr::<*const u8>(p, 0, columns_link_vptr());
    link_map_copy_c1(p.add(CL_LM), cl_lm(this));
    wr::<u16>(p, CL_CMP, rd(this, CL_CMP));
    wr::<u8>(p, CL_IS_LIST, rd(this, CL_IS_LIST));
    *ret = g.release();
    ret
}
#[export_name = "_ZN5realm7ColumnsINS_4LinkEED1Ev"]
pub unsafe extern "C-unwind" fn columns_link_d1(this: *mut u8) {
    wr::<*const u8>(this, 0, columns_link_vptr());
    link_map_destroy(cl_lm(this));
}
#[export_name = "_ZN5realm7ColumnsINS_4LinkEED0Ev"]
pub unsafe extern "C-unwind" fn columns_link_d0(this: *mut u8) {
    columns_link_d1(this);
    operator_delete(this, CL_SIZE);
}

// ---------------------------------------------------------------------------
// LinkCount
// ---------------------------------------------------------------------------

#[inline]
unsafe fn lc_lm(this: *const u8) -> *mut u8 {
    this.add(LC_LM) as *mut u8
}

/// `void LinkCount::evaluate(Subexpr::Index&, ValueBase&)`
#[export_name = "_ZN5realm9LinkCount8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn link_count_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    let lm = lc_lm(this);
    let col: i64 = rd(this, LC_COL);
    if col != i64::MAX {
        let links = get_links(lm, idx_row(index));
        let sz = links.0.len();
        if sz == 0 {
            vb_init(dest, true, 0);
        } else {
            vb_init(dest, true, sz);
            let target = lm_target_table(lm);
            let alloc = arrow(&target);
            for i in 0..sz {
                let target = lm_target_table(lm);
                let obj = LocalObj::get(arrow(&target), key_at(&links, i));
                let val = obj_get_int_idx(obj.ptr(), col_index(col));
                let s = if col_type(col) == COL_TYPE_LINK && col & ATTR_COLLECTION == 0 {
                    (val != 0) as usize
                } else if val & 1 != 0 {
                    1
                } else {
                    get_collection_size_from_ref(val as usize, alloc)
                };
                vb_set_int(dest, i, s as i64);
            }
        }
    } else {
        // destination = Value<int64_t>(m_link_map.count_links(index));
        let n = link_map_count_links(lm, idx_row(index));
        vb_init(dest, false, 1);
        vb_set_int(dest, 0, n as i64);
    }
}

/// `state.describe_columns(m_link_map, m_column_key) + "." + "@count"`
#[export_name = "_ZNK5realm9LinkCount11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn link_count_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    let mut s = LocalString::new();
    describe_columns(s.ptr(), state, lc_lm(this), rd(this, LC_COL));
    append_and_move(ret, &mut s, &[VALUE_SEPARATOR, b"@count"]);
    ret
}
#[export_name = "_ZN5realm9LinkCount11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn link_count_set_cluster(this: *mut u8, cluster: *const u8) {
    link_map_set_cluster(lc_lm(this), cluster)
}
#[export_name = "_ZN5realm9LinkCount14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn link_count_set_base_table(this: *mut u8, t: TableRef) {
    link_map_set_base_table(lc_lm(this), t)
}
#[export_name = "_ZNK5realm9LinkCount14get_base_tableEv"]
pub unsafe extern "C-unwind" fn link_count_get_base_table(this: *const u8) -> TableRef {
    lm_base_table(lc_lm(this))
}
#[export_name = "_ZNK5realm9LinkCount20collect_dependenciesERSt6vectorINS_8TableKeyESaIS2_EE"]
pub unsafe extern "C-unwind" fn link_count_collect_dependencies(this: *const u8, tables: *mut CxxVec<4>) {
    link_map_collect_dependencies(lc_lm(this), tables)
}
/// `make_subexpr<LinkCount>(*this)`
#[export_name = "_ZNK5realm9LinkCount5cloneEv"]
pub unsafe extern "C-unwind" fn link_count_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(LC_SIZE);
    let p = g.p;
    wr::<*const u8>(p, 0, link_count_vptr());
    link_map_copy_c1(p.add(LC_LM), lc_lm(this));
    wr::<i64>(p, LC_COL, rd(this, LC_COL));
    *ret = g.release();
    ret
}
#[export_name = "_ZN5realm9LinkCountD1Ev"]
pub unsafe extern "C-unwind" fn link_count_d1(this: *mut u8) {
    wr::<*const u8>(this, 0, link_count_vptr());
    link_map_destroy(lc_lm(this));
}
#[export_name = "_ZN5realm9LinkCountD0Ev"]
pub unsafe extern "C-unwind" fn link_count_d0(this: *mut u8) {
    link_count_d1(this);
    operator_delete(this, LC_SIZE);
}

// ---------------------------------------------------------------------------
// SizeOperator<int64_t>
// ---------------------------------------------------------------------------

#[inline]
unsafe fn so_expr(this: *const u8) -> *mut u8 {
    rd(this, SO_EXPR)
}

/// `SizeOperator<int64_t>(std::move(ptr))` constructed in place.
pub(crate) unsafe fn size_operator_construct(p: *mut u8, expr: *mut u8) {
    wr::<*const u8>(p, 0, size_operator_vptr());
    wr::<*mut u8>(p, SO_EXPR, expr);
}

#[export_name = "_ZN5realm12SizeOperatorIlE14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn size_operator_set_base_table(this: *mut u8, t: TableRef) {
    v_set_base_table(so_expr(this), t)
}
#[export_name = "_ZN5realm12SizeOperatorIlE11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn size_operator_set_cluster(this: *mut u8, cluster: *const u8) {
    v_set_cluster(so_expr(this), cluster)
}
#[export_name = "_ZNK5realm12SizeOperatorIlE14get_base_tableEv"]
pub unsafe extern "C-unwind" fn size_operator_get_base_table(this: *const u8) -> TableRef {
    v_get_base_table(so_expr(this))
}

/// `void SizeOperator<int64_t>::evaluate(Subexpr::Index&, ValueBase&)`
#[export_name = "_ZN5realm12SizeOperatorIlE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn size_operator_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    let mut v = local_value_int();
    v.init();
    v_evaluate(so_expr(this), index, v.vb());
    let vb = v.vb();
    let sz = vb_size(vb);
    vb_init(dest, vb_from_list(vb), sz);
    for i in 0..sz {
        vb_set_int(dest, i, vb_get_int(vb, i));
    }
}

/// `m_expr->description(state) + "." + "@size"`, or `"@size"`.
#[export_name = "_ZNK5realm12SizeOperatorIlE11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn size_operator_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    let e = so_expr(this);
    if !e.is_null() {
        let mut s = LocalString::new();
        v_description(s.ptr(), e, state);
        append_and_move(ret, &mut s, &[VALUE_SEPARATOR, b"@size"]);
    } else {
        std_string_from_bytes(ret, b"@size");
    }
    ret
}

/// `new SizeOperator(*this)`: the copy clones the operand.
#[export_name = "_ZNK5realm12SizeOperatorIlE5cloneEv"]
pub unsafe extern "C-unwind" fn size_operator_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(SO_SIZE);
    let p = g.p;
    let e = v_clone(so_expr(this));
    size_operator_construct(p, e);
    *ret = g.release();
    ret
}
#[export_name = "_ZN5realm12SizeOperatorIlED1Ev"]
pub unsafe extern "C-unwind" fn size_operator_d1(this: *mut u8) {
    wr::<*const u8>(this, 0, size_operator_vptr());
    let e = so_expr(this);
    if !e.is_null() {
        v_delete(e);
    }
}
#[export_name = "_ZN5realm12SizeOperatorIlED0Ev"]
pub unsafe extern "C-unwind" fn size_operator_d0(this: *mut u8) {
    size_operator_d1(this);
    operator_delete(this, SO_SIZE);
}

// ---------------------------------------------------------------------------
// ColumnListBase
// ---------------------------------------------------------------------------

/// `void ColumnListBase::set_cluster(const Cluster*)` (`this` is the
/// ColumnListBase subobject).
#[export_name = "_ZN5realm14ColumnListBase11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn column_list_base_set_cluster(clb: *mut u8, cluster: *const u8) {
    let lm = clb.add(CLB_LM);
    if lm_nb_hops(lm) > 0 {
        link_map_set_cluster(lm, cluster);
    } else {
        emplace_leaf_and_init(clb.add(CLB_LEAF), lm, cluster, rd(clb, CLB_COL));
    }
}

/// `void ColumnListBase::get_lists(size_t index, Value<int64_t>& destination)`
#[export_name = "_ZN5realm14ColumnListBase9get_listsEmRNS_5ValueIlEE"]
pub unsafe extern "C-unwind" fn column_list_base_get_lists(clb: *mut u8, index: usize, destination: *mut u8) {
    let dest = destination.add(VAL_BASE);
    let lm = clb.add(CLB_LM);
    let col: i64 = rd(clb, CLB_COL);
    if lm_nb_hops(lm) > 0 {
        let links = get_links(lm, index);
        let sz = links.0.len();
        if lm_only_unary(lm) {
            let mut val = 0i64;
            if sz == 1 {
                let target = lm_target_table(lm);
                let obj = LocalObj::get(arrow(&target), key_at(&links, 0));
                val = obj_get_int_idx(obj.ptr(), col_index(col));
            }
            vb_init(dest, false, 1);
            vb_set_int(dest, 0, val);
        } else {
            vb_init(dest, true, sz);
            for t in 0..sz {
                let target = lm_target_table(lm);
                let obj = LocalObj::get(arrow(&target), key_at(&links, t));
                let val = obj_get_int_idx(obj.ptr(), col_index(col));
                vb_set_int(dest, t, val);
            }
        }
    } else {
        vb_init(dest, false, 1);
        let v = ArrayPtr(clb.add(CLB_LEAF)).get(index);
        vb_set_int(dest, 0, v);
    }
}

/// `state.describe_expression_type(m_comparison_type) +
/// state.describe_columns(m_link_map, m_column_key)`
#[export_name = "_ZNK5realm14ColumnListBase11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn column_list_base_description(ret: *mut u8, clb: *const u8, state: *mut u8) -> *mut u8 {
    describe_type_and_columns(ret, state, rd(clb, CLB_CMP), clb.add(CLB_LM), rd(clb, CLB_COL));
    ret
}

// ---------------------------------------------------------------------------
// ColumnsCollection<Mixed>
// ---------------------------------------------------------------------------

#[inline]
pub(crate) unsafe fn cc_lm(cc: *const u8) -> *mut u8 {
    cc.add(CC_LM) as *mut u8
}
#[inline]
pub(crate) unsafe fn cc_col(cc: *const u8) -> i64 {
    rd(cc, CC_COL)
}
#[inline]
pub(crate) unsafe fn cc_clb(cc: *const u8) -> *mut u8 {
    cc.add(CC_CLB) as *mut u8
}
/// `get_alloc()`: the target table.
#[inline]
pub(crate) unsafe fn cc_alloc(cc: *const u8) -> *mut u8 {
    let t = lm_target_table(cc_lm(cc));
    arrow(&t)
}

/// `ColumnsCollection<Mixed>(const ColumnsCollection&)`: the base copies
/// (column key, link map, comparison type; `m_leaf` stays empty), the
/// nullable flag from the column key, `m_index`, and a fresh
/// `m_list_refs`.
pub(crate) unsafe fn cc_copy_construct(p: *mut u8, other: *const u8, vptrs: (*const u8, *const u8)) {
    wr::<i64>(p, CC_COL, cc_col(other));
    link_map_copy_c1(cc_lm(p), cc_lm(other));
    wr::<u8>(p, CC_LEAF_ENGAGED, 0);
    wr::<u16>(p, CC_CMP, rd(other, CC_CMP));
    wr::<*const u8>(p, 0, vptrs.0);
    wr::<*const u8>(p, CC_CLB, vptrs.1);
    wr::<u8>(p, CC_NULLABLE, ((cc_col(p) >> 26) & 1) as u8);
    core::ptr::copy_nonoverlapping(other.add(CC_INDEX), p.add(CC_INDEX), 16);
    value_int_construct(p.add(CC_LIST_REFS));
}

#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEEC1ERKS2_"]
pub unsafe extern "C-unwind" fn columns_collection_c1(p: *mut u8, other: *const u8) {
    cc_copy_construct(p, other, collection_vptrs(CollKind::Collection));
}
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEEC2ERKS2_"]
pub unsafe extern "C-unwind" fn columns_collection_c2(p: *mut u8, other: *const u8) {
    cc_copy_construct(p, other, collection_vptrs(CollKind::Collection));
}

/// `~ColumnsCollection()` after the vptrs: `m_list_refs`, `m_leaf`, the link
/// map.
pub(crate) unsafe fn cc_destroy_members(p: *mut u8) {
    vb_dealloc(p.add(CC_LIST_REFS + VAL_BASE));
    wr::<*const u8>(p, CC_CLB, column_list_base_vptr());
    leaf_reset(p.add(CC_LEAF));
    link_map_destroy(cc_lm(p));
}
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEED1Ev"]
pub unsafe extern "C-unwind" fn columns_collection_d1(p: *mut u8) {
    let (a, b) = collection_vptrs(CollKind::Collection);
    wr::<*const u8>(p, 0, a);
    wr::<*const u8>(p, CC_CLB, b);
    cc_destroy_members(p);
}
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEED2Ev"]
pub unsafe extern "C-unwind" fn columns_collection_d2(p: *mut u8) {
    columns_collection_d1(p)
}
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEED0Ev"]
pub unsafe extern "C-unwind" fn columns_collection_d0(p: *mut u8) {
    columns_collection_d1(p);
    operator_delete(p, CC_SIZE);
}

/// Runs a `ColumnsCollection<Mixed>` copy guarded: destroyed on unwind.
pub(crate) struct CcGuard(pub(crate) *mut u8);
impl Drop for CcGuard {
    fn drop(&mut self) {
        unsafe { columns_collection_d1(self.0) }
    }
}
/// A `ColumnsCollection<Mixed>` local on the Rust stack.
#[repr(C, align(16))]
pub(crate) struct LocalCc(pub(crate) [u8; CC_SIZE]);

#[export_name = "_ZNK5realm17ColumnsCollectionINS_5MixedEE14get_base_tableEv"]
pub unsafe extern "C-unwind" fn columns_collection_get_base_table(this: *const u8) -> TableRef {
    lm_base_table(cc_lm(this))
}
/// `m_link_map.get_target_table()->get_opposite_table(m_column_key)`
#[export_name = "_ZNK5realm17ColumnsCollectionINS_5MixedEE16get_target_tableEv"]
pub unsafe extern "C-unwind" fn columns_collection_get_target_table(this: *const u8) -> TableRef {
    let t = lm_target_table(cc_lm(this));
    table_get_opposite_table(arrow(&t), cc_col(this))
}
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEE14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn columns_collection_set_base_table(this: *mut u8, t: TableRef) {
    link_map_set_base_table(cc_lm(this), t)
}
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEE11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn columns_collection_set_cluster(this: *mut u8, cluster: *const u8) {
    column_list_base_set_cluster(cc_clb(this), cluster)
}
#[export_name = "_ZNK5realm17ColumnsCollectionINS_5MixedEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS4_EE"]
pub unsafe extern "C-unwind" fn columns_collection_collect_dependencies(this: *const u8, tables: *mut CxxVec<4>) {
    link_map_collect_dependencies(cc_lm(this), tables)
}
#[export_name = "_ZNK5realm17ColumnsCollectionINS_5MixedEE19has_multiple_valuesEv"]
pub unsafe extern "C-unwind" fn columns_collection_has_multiple_values(_this: *const u8) -> bool {
    true
}
#[export_name = "_ZNK5realm17ColumnsCollectionINS_5MixedEE19get_comparison_typeEv"]
pub unsafe extern "C-unwind" fn columns_collection_get_comparison_type(this: *const u8) -> u16 {
    rd(this, CC_CMP)
}

/// `bool ColumnsCollection<Mixed>::index(const PathElement&)`
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEE5indexERKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn columns_collection_index(this: *mut u8, pe: *const u8) -> bool {
    match rd::<i32>(pe, L::PathElement_m_type) {
        2 => {
            wr::<usize>(this, CC_INDEX, rd(pe, 0));
            wr::<u8>(this, CC_INDEX_ENGAGED, 1);
            true
        }
        3 => true,
        _ => false,
    }
}
#[export_name = "_ZThn8_N5realm17ColumnsCollectionINS_5MixedEE5indexERKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn columns_collection_index_thunk(this: *mut u8, pe: *const u8) -> bool {
    columns_collection_index(this.sub(8), pe)
}

/// The `[](std::ostream& os, const void* obj) { os << *static_cast<const
/// PathElement*>(obj); }` trampoline of `Printable(const PathElement&)`.
#[export_name = "_ZZN5realm4util9PrintableC4INS_11PathElementEvEERKT_ENUlRSoPKvE_4_FUNES7_S9_"]
pub unsafe extern "C-unwind" fn printable_path_element_fun(os: *mut u8, obj: *const u8) {
    ostream_path_element(os, obj);
}
/// The same trampoline for `Printable(const std::vector<PathElement>&)`.
#[export_name = "_ZZN5realm4util9PrintableC4ISt6vectorINS_11PathElementESaIS4_EEvEERKT_ENUlRSoPKvE_4_FUNESA_SC_"]
pub unsafe extern "C-unwind" fn printable_path_fun(os: *mut u8, obj: *const u8) {
    ostream_path(os, obj);
}
/// `util::to_string(x)` = `Printable(x).str()` for a callback printable.
pub(crate) unsafe fn to_string_callback(ret: *mut u8, obj: *const u8, fun: unsafe extern "C-unwind" fn(*mut u8, *const u8)) {
    let mut p = [0u64; 3];
    let pp = p.as_mut_ptr().cast::<u8>();
    wr::<i32>(pp, L::Printable_m_type, L::Printable_Type_Callback);
    wr::<*const u8>(pp, L::Printable_m_callback_data, obj);
    wr::<*const u8>(pp, L::Printable_m_callback_fn, fun as *const u8);
    printable_str(ret, pp);
}

/// `std::string ColumnsCollection<Mixed>::description(SerialisationState&) const`
#[export_name = "_ZNK5realm17ColumnsCollectionINS_5MixedEE11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn columns_collection_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    let mut index_string = LocalString::new();
    std_string_from_bytes(index_string.ptr(), b"");
    let ig = StringGuard(index_string.ptr());
    if rd::<u8>(this, CC_INDEX_ENGAGED) != 0 {
        // PathElement p(*m_index); "[" + util::to_string(p) + "]"
        let mut pe = [0u64; 5];
        let pp = pe.as_mut_ptr().cast::<u8>();
        wr::<usize>(pp, 0, rd(this, CC_INDEX));
        wr::<i32>(pp, L::PathElement_m_type, 2);
        let mut t = LocalString::new();
        to_string_callback(t.ptr(), pp, printable_path_element_fun);
        let tg = StringGuard(t.ptr());
        s_prepend(t.ptr(), b"[");
        s_append(t.ptr(), b"]");
        std_string_dispose(index_string.ptr());
        s_move_construct(index_string.ptr(), t.ptr());
        drop(tg);
    }
    let mut base = LocalString::new();
    column_list_base_description(base.ptr(), cc_clb(this), state);
    let bg = StringGuard(base.ptr());
    s_append(base.ptr(), s_bytes(index_string.ptr()));
    s_move_construct(ret, base.ptr());
    drop(bg);
    drop(ig);
    ret
}

/// `new ColumnsCollection(*this)`
#[export_name = "_ZNK5realm17ColumnsCollectionINS_5MixedEE5cloneEv"]
pub unsafe extern "C-unwind" fn columns_collection_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(CC_SIZE);
    cc_copy_construct(g.p, this, collection_vptrs(CollKind::Collection));
    *ret = g.release();
    ret
}

/// `SizeOperator<int64_t> ColumnsCollection<Mixed>::size()`:
/// `new ColumnListSize<Mixed>(*this)` wrapped in a SizeOperator.
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEE4sizeEv"]
pub unsafe extern "C-unwind" fn columns_collection_size(ret: *mut u8, this: *mut u8) -> *mut u8 {
    let g = NewGuard::new(CC_SIZE);
    cc_copy_construct(g.p, this, collection_vptrs(CollKind::ListSize));
    size_operator_construct(ret, g.release());
    ret
}
#[export_name = "_ZThn8_N5realm17ColumnsCollectionINS_5MixedEE4sizeEv"]
pub unsafe extern "C-unwind" fn columns_collection_size_thunk(ret: *mut u8, this: *mut u8) -> *mut u8 {
    columns_collection_size(ret, this.sub(8))
}

/// `element_lengths().clone()`
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEE18get_element_lengthEv"]
pub unsafe extern "C-unwind" fn columns_collection_get_element_length(ret: *mut *mut u8, this: *mut u8) -> *mut *mut u8 {
    make_element_length_with(ret, this, element_length_vptr(), collection_vptrs(CollKind::Collection))
}
/// `element_lengths().clone()` for any `ColumnsCollection<T>`: `ell` is the
/// vptr of `ColumnListElementLength<T>`, `ccv` the vptr pair of
/// `ColumnsCollection<T>`.
pub(crate) unsafe fn make_element_length_with(
    ret: *mut *mut u8,
    this: *const u8,
    ell: *const u8,
    ccv: (*const u8, *const u8),
) -> *mut *mut u8 {
    // ColumnListElementLength<T> tmp{*this};
    let mut tmp = LocalCc([0; CC_SIZE]);
    let tp = tmp.0.as_mut_ptr();
    cc_copy_construct(tp, this, ccv);
    let tg = CcGuard(tp);
    let g = NewGuard::new(ELL_SIZE);
    let p = g.p;
    wr::<*const u8>(p, 0, ell);
    cc_copy_construct(p.add(ELL_LIST), tp, ccv);
    *ret = g.release();
    drop(tg);
    ret
}
#[export_name = "_ZThn8_N5realm17ColumnsCollectionINS_5MixedEE18get_element_lengthEv"]
pub unsafe extern "C-unwind" fn columns_collection_get_element_length_thunk(ret: *mut *mut u8, this: *mut u8) -> *mut *mut u8 {
    columns_collection_get_element_length(ret, this.sub(8))
}

/// `Table::get_dictionary_key_type(col)` (inline).
pub(crate) unsafe fn dictionary_key_type(t: *const u8, col: i64) -> i32 {
    crate::copy_replication::table_get_dictionary_key_type(t, col)
}

/// `Op().clone()` of a `CollectionColumnAggregate<Mixed, Op>` built from
/// `*this`: the by-value parameter copy, the member copy (no move
/// constructor), the dictionary key type, then `new` + a third copy.
unsafe fn make_aggregate(ret: *mut *mut u8, this: *const u8, op: AggOp) -> *mut *mut u8 {
    make_aggregate_with(ret, this, aggregate_vptr(op), collection_vptrs(CollKind::Collection))
}
/// `make_aggregate` for any `ColumnsCollection<T>`: `agg` is the aggregate's
/// vptr, `ccv` the vptr pair of `ColumnsCollection<T>`.
pub(crate) unsafe fn make_aggregate_with(
    ret: *mut *mut u8,
    this: *const u8,
    agg_vp: *const u8,
    ccv: (*const u8, *const u8),
) -> *mut *mut u8 {
    let mut param = LocalCc([0; CC_SIZE]);
    let pp = param.0.as_mut_ptr();
    cc_copy_construct(pp, this, ccv);
    let pg = CcGuard(pp);
    let mut agg = [0u64; CCA_SIZE / 8];
    let ap = agg.as_mut_ptr().cast::<u8>();
    wr::<*const u8>(ap, 0, agg_vp);
    cc_copy_construct(ap.add(CCA_CC), pp, ccv);
    let ag = CcGuard(ap.add(CCA_CC));
    wr::<u64>(ap, CCA_KEY_TYPE, 0);
    let col = cc_col(ap.add(CCA_CC));
    if col & ATTR_DICTIONARY != 0 {
        let t = lm_target_table(cc_lm(ap.add(CCA_CC)));
        let kt = dictionary_key_type(arrow(&t), col);
        wr::<i32>(ap, CCA_KEY_TYPE, kt);
        wr::<u8>(ap, CCA_KEY_TYPE_ENGAGED, 1);
    }
    drop(pg);
    let g = NewGuard::new(CCA_SIZE);
    let p = g.p;
    wr::<*const u8>(p, 0, agg_vp);
    cc_copy_construct(p.add(CCA_CC), ap.add(CCA_CC), ccv);
    wr::<u64>(p, CCA_KEY_TYPE, rd(ap, CCA_KEY_TYPE));
    *ret = g.release();
    drop(ag);
    ret
}

macro_rules! agg_of {
    ($name:ident, $thunk:ident, $sym:literal, $tsym:literal, $op:expr) => {
        #[export_name = $sym]
        pub unsafe extern "C-unwind" fn $name(ret: *mut *mut u8, this: *mut u8) -> *mut *mut u8 {
            make_aggregate(ret, this, $op)
        }
        #[export_name = $tsym]
        pub unsafe extern "C-unwind" fn $thunk(ret: *mut *mut u8, this: *mut u8) -> *mut *mut u8 {
            make_aggregate(ret, this.sub(8), $op)
        }
    };
}
agg_of!(
    columns_collection_max_of,
    columns_collection_max_of_thunk,
    "_ZN5realm17ColumnsCollectionINS_5MixedEE6max_ofEv",
    "_ZThn8_N5realm17ColumnsCollectionINS_5MixedEE6max_ofEv",
    AggOp::Max
);
agg_of!(
    columns_collection_min_of,
    columns_collection_min_of_thunk,
    "_ZN5realm17ColumnsCollectionINS_5MixedEE6min_ofEv",
    "_ZThn8_N5realm17ColumnsCollectionINS_5MixedEE6min_ofEv",
    AggOp::Min
);
agg_of!(
    columns_collection_sum_of,
    columns_collection_sum_of_thunk,
    "_ZN5realm17ColumnsCollectionINS_5MixedEE6sum_ofEv",
    "_ZThn8_N5realm17ColumnsCollectionINS_5MixedEE6sum_ofEv",
    AggOp::Sum
);
agg_of!(
    columns_collection_avg_of,
    columns_collection_avg_of_thunk,
    "_ZN5realm17ColumnsCollectionINS_5MixedEE6avg_ofEv",
    "_ZThn8_N5realm17ColumnsCollectionINS_5MixedEE6avg_ofEv",
    AggOp::Avg
);

/// A `BPlusTree<Mixed>` local destroyed on scope exit.
#[repr(C, align(16))]
pub(crate) struct LocalMixedTree(pub(crate) [u8; L::BPlusTreeMixed_SIZE]);
pub(crate) struct MixedTreeGuard(pub(crate) *mut u8);
impl Drop for MixedTreeGuard {
    fn drop(&mut self) {
        unsafe { bptree_mixed_d1(self.0) }
    }
}
/// `BPlusTree<Mixed> list(alloc); list.init_from_ref(r);` then `f(list)`.
pub(crate) unsafe fn with_mixed_list<R>(alloc: *const u8, r: usize, f: impl FnOnce(*mut u8) -> R) -> R {
    let mut t = LocalMixedTree([0; L::BPlusTreeMixed_SIZE]);
    let tp = t.0.as_mut_ptr();
    bptree_mixed_c1(tp, alloc);
    let _g = MixedTreeGuard(tp);
    bptree_init_from_ref(tp, r);
    f(tp)
}
#[inline]
pub(crate) unsafe fn mixed_tree_size(t: *const u8) -> usize {
    rd(t, L::BPlusTreeBase_m_size)
}
#[inline]
pub(crate) unsafe fn mixed_tree_get(t: *const u8, i: usize) -> Mixed {
    let mut m = mixed_null();
    bptree_mixed_get(&mut m, t, i);
    m
}

/// `ColumnsCollection<Mixed>::evaluate<Mixed>(Subexpr::Index&, ValueBase&)`
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEE8evaluateIS1_EEvRNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn columns_collection_evaluate_mixed(this: *mut u8, index: *mut u8, dest: *mut u8) {
    vb_init(dest, true, 0);
    let refs = this.add(CC_LIST_REFS);
    if idx_initialize(index) {
        column_list_base_get_lists(cc_clb(this), idx_row(index), refs);
        if !idx_set_size(index, vb_size(refs.add(VAL_BASE))) {
            return;
        }
    }
    let r = vb_get_int(refs.add(VAL_BASE), idx_next(index)) as usize;
    if r != 0 {
        let alloc = cc_alloc(this);
        with_mixed_list(alloc, r, |list| {
            let s = mixed_tree_size(list);
            if s != 0 {
                if rd::<u8>(this, CC_INDEX_ENGAGED) != 0 {
                    vb_init(dest, true, 1);
                    let ix: usize = rd(this, CC_INDEX);
                    if ix < s {
                        vb_set_value(dest, 0, &mixed_tree_get(list, ix));
                    } else if ix == NPOS {
                        vb_set_value(dest, 0, &mixed_tree_get(list, s - 1));
                    }
                } else {
                    vb_init(dest, true, s);
                    for j in 0..s {
                        vb_set_value(dest, j, &mixed_tree_get(list, j));
                    }
                }
            }
        });
    }
}
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn columns_collection_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    columns_collection_evaluate_mixed(this, index, dest)
}

/// `std::vector<Mixed>::~vector()`
#[export_name = "_ZNSt6vectorIN5realm5MixedESaIS1_EED1Ev"]
pub unsafe extern "C-unwind" fn vector_mixed_d1(v: *mut CxxVec<24>) {
    (*v).free_storage()
}

// ---------------------------------------------------------------------------
// ColumnListSize<Mixed>
// ---------------------------------------------------------------------------

/// `ColumnListSize<Mixed>::evaluate<Mixed>(Subexpr::Index&, ValueBase&)`
#[export_name = "_ZN5realm14ColumnListSizeINS_5MixedEE8evaluateIS1_EEvRNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn column_list_size_evaluate_mixed(this: *mut u8, index: *mut u8, dest: *mut u8) {
    let alloc = cc_alloc(this);
    let mut refs = local_value_int();
    refs.init();
    column_list_base_get_lists(cc_clb(this), idx_row(index), refs.ptr());
    let rv = refs.vb();
    vb_init(dest, vb_from_list(rv), vb_size(rv));
    for i in 0..vb_size(rv) {
        let r = vb_get_int(rv, i) as usize;
        if r != 0 {
            let s = with_mixed_list(alloc, r, |list| mixed_tree_size(list));
            vb_set_int(dest, i, s as i64);
        } else {
            vb_set_int(dest, i, 0);
        }
    }
}
#[export_name = "_ZN5realm14ColumnListSizeINS_5MixedEE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn column_list_size_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    column_list_size_evaluate_mixed(this, index, dest)
}
/// `new ColumnListSize<Mixed>(*this)`
#[export_name = "_ZNK5realm14ColumnListSizeINS_5MixedEE5cloneEv"]
pub unsafe extern "C-unwind" fn column_list_size_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(CC_SIZE);
    cc_copy_construct(g.p, this, collection_vptrs(CollKind::ListSize));
    *ret = g.release();
    ret
}
#[export_name = "_ZN5realm14ColumnListSizeINS_5MixedEED1Ev"]
pub unsafe extern "C-unwind" fn column_list_size_d1(p: *mut u8) {
    let (a, b) = collection_vptrs(CollKind::ListSize);
    wr::<*const u8>(p, 0, a);
    wr::<*const u8>(p, CC_CLB, b);
    columns_collection_d2(p);
}
#[export_name = "_ZN5realm14ColumnListSizeINS_5MixedEED0Ev"]
pub unsafe extern "C-unwind" fn column_list_size_d0(p: *mut u8) {
    column_list_size_d1(p);
    operator_delete(p, CC_SIZE);
}

// ---------------------------------------------------------------------------
// ColumnListElementLength<Mixed>
// ---------------------------------------------------------------------------

#[inline]
unsafe fn ell_list(this: *const u8) -> *mut u8 {
    this.add(ELL_LIST) as *mut u8
}

/// `std::vector<Int>::reserve(n)`
pub(crate) unsafe fn vec_reserve(v: &mut CxxVec<8>, n: usize) {
    if n > (isize::MAX as usize) / 8 {
        throw_length_error(c"vector::reserve".as_ptr().cast());
    }
    if n > v.capacity() {
        let len = v.len();
        let p = operator_new(n * 8);
        if len != 0 {
            core::ptr::copy_nonoverlapping(v.begin, p, len * 8);
        }
        v.free_storage();
        v.begin = p;
        v.end = p.add(len * 8);
        v.cap = p.add(n * 8);
    }
}

/// `void ColumnListElementLength<Mixed>::evaluate(Subexpr::Index&, ValueBase&)`
#[export_name = "_ZN5realm23ColumnListElementLengthINS_5MixedEE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn element_length_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    let list = ell_list(this);
    let alloc = cc_alloc(list);
    let mut refs = local_value_int();
    refs.init();
    column_list_base_get_lists(cc_clb(list), idx_row(index), refs.ptr());
    let rv = refs.vb();
    let mut sizes = KeyVec(CxxVec::new());
    for i in 0..vb_size(rv) {
        let r = vb_get_int(rv, i) as usize;
        if r != 0 {
            with_mixed_list(alloc, r, |t| {
                let n = mixed_tree_size(t);
                let want = sizes.0.len() + n;
                vec_reserve(&mut sizes.0, want);
                for j in 0..n {
                    let v = mixed_tree_get(t, j);
                    if v.m_type == MT_STRING || v.m_type == MT_BINARY {
                        sizes.0.push(&(v.w[1] as i64).to_ne_bytes());
                    }
                }
            });
        }
    }
    let n = sizes.0.len();
    vb_init(dest, true, n);
    for i in 0..n {
        vb_set_int(dest, i, rd(sizes.0.begin, i * 8));
    }
}
#[export_name = "_ZNK5realm23ColumnListElementLengthINS_5MixedEE14get_base_tableEv"]
pub unsafe extern "C-unwind" fn element_length_get_base_table(this: *const u8) -> TableRef {
    lm_base_table(cc_lm(ell_list(this)))
}
#[export_name = "_ZN5realm23ColumnListElementLengthINS_5MixedEE14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn element_length_set_base_table(this: *mut u8, t: TableRef) {
    let l = ell_list(this);
    let f: unsafe extern "C-unwind" fn(*mut u8, TableRef) = core::mem::transmute(vfn(l, VS_SET_BASE_TABLE));
    f(l, t)
}
#[export_name = "_ZN5realm23ColumnListElementLengthINS_5MixedEE11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn element_length_set_cluster(this: *mut u8, cluster: *const u8) {
    column_list_base_set_cluster(cc_clb(ell_list(this)), cluster)
}
#[export_name = "_ZNK5realm23ColumnListElementLengthINS_5MixedEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS4_EE"]
pub unsafe extern "C-unwind" fn element_length_collect_dependencies(this: *const u8, tables: *mut CxxVec<4>) {
    link_map_collect_dependencies(cc_lm(ell_list(this)), tables)
}
#[export_name = "_ZNK5realm23ColumnListElementLengthINS_5MixedEE19has_multiple_valuesEv"]
pub unsafe extern "C-unwind" fn element_length_has_multiple_values(_this: *const u8) -> bool {
    true
}
#[export_name = "_ZNK5realm23ColumnListElementLengthINS_5MixedEE19get_comparison_typeEv"]
pub unsafe extern "C-unwind" fn element_length_get_comparison_type(this: *const u8) -> u16 {
    rd(ell_list(this), CC_CMP)
}
/// `m_list.description(state) + "." + "length"`
#[export_name = "_ZNK5realm23ColumnListElementLengthINS_5MixedEE11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn element_length_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    let mut s = LocalString::new();
    v_description(s.ptr(), ell_list(this), state);
    append_and_move(ret, &mut s, &[VALUE_SEPARATOR, b"length"]);
    ret
}
#[export_name = "_ZNK5realm23ColumnListElementLengthINS_5MixedEE5cloneEv"]
pub unsafe extern "C-unwind" fn element_length_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(ELL_SIZE);
    let p = g.p;
    wr::<*const u8>(p, 0, element_length_vptr());
    columns_collection_c1(p.add(ELL_LIST), ell_list(this));
    *ret = g.release();
    ret
}
#[export_name = "_ZN5realm23ColumnListElementLengthINS_5MixedEED1Ev"]
pub unsafe extern "C-unwind" fn element_length_d1(this: *mut u8) {
    wr::<*const u8>(this, 0, element_length_vptr());
    columns_collection_d1(ell_list(this));
}
#[export_name = "_ZN5realm23ColumnListElementLengthINS_5MixedEED0Ev"]
pub unsafe extern "C-unwind" fn element_length_d0(this: *mut u8) {
    element_length_d1(this);
    operator_delete(this, ELL_SIZE);
}

// ---------------------------------------------------------------------------
// CollectionColumnAggregate<Mixed, Op>
// ---------------------------------------------------------------------------

/// `aggregate_operations::{Minimum,Maximum,Sum,Average}<Mixed>`
pub(crate) struct Accum {
    op: AggOp,
    /// Min/Max: `util::Optional<Mixed> m_result`.
    best: Option<Mixed>,
    /// Sum/Average: `Decimal128 m_result`, `size_t m_count`.
    dec: [u64; 2],
    count: usize,
}
impl Accum {
    pub(crate) unsafe fn new(op: AggOp) -> Accum {
        let mut dec = [0u64; 2];
        if matches!(op, AggOp::Sum | AggOp::Avg) {
            decimal_c1(&mut dec);
        }
        Accum { op, best: None, dec, count: 0 }
    }
    /// `valid_for_agg(Mixed)`
    unsafe fn valid(v: &Mixed) -> bool {
        v.m_type != MT_NULL && (v.m_type != MT_DECIMAL || !decimal_is_nan(&v.w))
    }
    pub(crate) unsafe fn accumulate(&mut self, v: &Mixed) {
        match self.op {
            AggOp::Min | AggOp::Max => {
                if Self::valid(v) {
                    let better = match &self.best {
                        None => true,
                        Some(b) => {
                            let c = mixed_compare(v, b);
                            if self.op == AggOp::Min {
                                c < 0
                            } else {
                                c > 0
                            }
                        }
                    };
                    if better {
                        self.best = Some(*v);
                    }
                }
            }
            AggOp::Sum | AggOp::Avg => {
                if mixed_accumulate_numeric_to(v, &mut self.dec) {
                    self.count += 1;
                }
            }
        }
    }
    pub(crate) fn is_null(&self) -> bool {
        match self.op {
            AggOp::Min | AggOp::Max => self.best.is_none(),
            AggOp::Sum => false,
            AggOp::Avg => self.count == 0,
        }
    }
    pub(crate) unsafe fn result(&self) -> Mixed {
        match self.op {
            AggOp::Min | AggOp::Max => self.best.unwrap_or_else(mixed_null),
            AggOp::Sum => mixed_decimal(self.dec),
            AggOp::Avg => {
                let d = decimal_div(&self.dec, self.count);
                mixed_decimal([d.lo, d.hi])
            }
        }
    }
}

#[inline]
unsafe fn cca_cc(this: *const u8) -> *mut u8 {
    this.add(CCA_CC) as *mut u8
}

/// `do_dictionary_agg(dict)`: `*dict.do_max()` etc.
unsafe fn do_dictionary_agg(op: AggOp, dict: *const u8) -> Mixed {
    let mut opt = [0u64; 4];
    let o = opt.as_mut_ptr().cast::<u8>();
    match op {
        AggOp::Max => dictionary_do_max(o, dict, core::ptr::null_mut()),
        AggOp::Min => dictionary_do_min(o, dict, core::ptr::null_mut()),
        AggOp::Avg => dictionary_do_avg(o, dict, core::ptr::null_mut()),
        AggOp::Sum => dictionary_do_sum(o, dict, core::ptr::null_mut()),
    };
    core::ptr::read(o.cast::<Mixed>())
}
/// `set_value_for_empty_dictionary(destination, ndx)`
unsafe fn set_value_for_empty_dictionary(op: AggOp, dest: *mut u8, ndx: usize) {
    if op == AggOp::Sum {
        vb_set_int(dest, ndx, 0);
    } else {
        vb_set_null(dest, ndx);
    }
}

struct DictLocal([u64; L::Dictionary_SIZE / 8]);
struct DictGuard(*mut u8);
impl Drop for DictGuard {
    fn drop(&mut self) {
        unsafe { dictionary_d1(self.0) }
    }
}

/// `void CollectionColumnAggregate<Mixed, Op>::evaluate(Subexpr::Index&, ValueBase&)`
unsafe fn aggregate_evaluate(op: AggOp, this: *mut u8, index: *mut u8, dest: *mut u8) {
    let cc = cca_cc(this);
    let lm = cc_lm(cc);
    let col = cc_col(cc);
    if rd::<u8>(this, CCA_KEY_TYPE_ENGAGED) != 0 {
        if lm_nb_hops(lm) > 0 {
            let links = get_links(lm, idx_row(index));
            let sz = links.0.len();
            value_base_init_for_links(dest, (lm_only_unary(lm)) as u32, sz);
            if sz == 0 && lm_only_unary(lm) {
                set_value_for_empty_dictionary(op, dest, 0);
            }
            for t in 0..sz {
                let target = lm_target_table(lm);
                let obj = LocalObj::get(arrow(&target), key_at(&links, t));
                let mut d = DictLocal([0; L::Dictionary_SIZE / 8]);
                let dp = d.0.as_mut_ptr().cast::<u8>();
                obj_get_dictionary(dp, obj.ptr(), col);
                let _g = DictGuard(dp);
                if dictionary_size(dp) > 0 {
                    let m = do_dictionary_agg(op, dp);
                    vb_set_value(dest, t, &m);
                } else {
                    set_value_for_empty_dictionary(op, dest, t);
                }
            }
        } else {
            let r = ArrayPtr(cc.add(CC_LEAF)).get(idx_row(index));
            if r != 0 {
                let base = lm_base_table(lm);
                let alloc = arrow(&base);
                let mut d = DictLocal([0; L::Dictionary_SIZE / 8]);
                let dp = d.0.as_mut_ptr().cast::<u8>();
                dictionary_c1(dp, alloc, col, r as usize);
                let _g = DictGuard(dp);
                let m = do_dictionary_agg(op, dp);
                vb_set_value(dest, 0, &m);
            } else {
                set_value_for_empty_dictionary(op, dest, 0);
            }
        }
    } else {
        let alloc = cc_alloc(cc);
        let mut refs = local_value_int();
        refs.init();
        column_list_base_get_lists(cc_clb(cc), idx_row(index), refs.ptr());
        let rv = refs.vb();
        let sz = vb_size(rv);
        value_base_init_for_links(dest, (!vb_from_list(rv)) as u32, sz);
        for i in 0..vb_size(rv) {
            let r = vb_get_int(rv, i) as usize;
            let mut acc = Accum::new(op);
            if r != 0 {
                with_mixed_list(alloc, r, |t| {
                    let s = mixed_tree_size(t);
                    let mut j: u32 = 0;
                    while (j as usize) < s {
                        let v = mixed_tree_get(t, j as usize);
                        if v.m_type != MT_NULL {
                            acc.accumulate(&v);
                        }
                        j = j.wrapping_add(1);
                    }
                });
            }
            if acc.is_null() {
                vb_set_null(dest, i);
            } else {
                let m = acc.result();
                vb_set_value(dest, i, &m);
            }
        }
    }
}

/// `std::unique_ptr<Subexpr> clone() const`: `make_subexpr<CollectionColumnAggregate>(*this)`.
unsafe fn aggregate_clone(op: AggOp, ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(CCA_SIZE);
    let p = g.p;
    wr::<*const u8>(p, 0, aggregate_vptr(op));
    columns_collection_c1(p.add(CCA_CC), cca_cc(this));
    wr::<u64>(p, CCA_KEY_TYPE, rd(this, CCA_KEY_TYPE));
    *ret = g.release();
    ret
}
/// `m_columns_collection.description(state) + "." + Operation::description()`
unsafe fn aggregate_description(op: AggOp, ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    let mut s = LocalString::new();
    columns_collection_description(s.ptr(), cca_cc(this), state);
    let name: &[u8] = match op {
        AggOp::Min => b"@min",
        AggOp::Max => b"@max",
        AggOp::Sum => b"@sum",
        AggOp::Avg => b"@avg",
    };
    append_and_move(ret, &mut s, &[VALUE_SEPARATOR, name]);
    ret
}
unsafe fn aggregate_d1(op: AggOp, this: *mut u8) {
    wr::<*const u8>(this, 0, aggregate_vptr(op));
    columns_collection_d1(cca_cc(this));
}

macro_rules! aggregate_class {
    ($op:expr, $m:ident, $evaluate:literal, $clone:literal, $description:literal, $get_type:literal,
     $get_base_table:literal, $set_base_table:literal, $set_cluster:literal, $collect:literal, $d1:literal, $d0:literal) => {
        mod $m {
            use super::*;
            #[export_name = $evaluate]
            pub unsafe extern "C-unwind" fn evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
                aggregate_evaluate($op, this, index, dest)
            }
            #[export_name = $clone]
            pub unsafe extern "C-unwind" fn clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
                aggregate_clone($op, ret, this)
            }
            #[export_name = $description]
            pub unsafe extern "C-unwind" fn description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
                aggregate_description($op, ret, this, state)
            }
            /// `DataType(m_columns_collection.m_column_key.get_type())`
            #[export_name = $get_type]
            pub unsafe extern "C-unwind" fn get_type(this: *const u8) -> i32 {
                col_type(cc_col(cca_cc(this))) as i32
            }
            #[export_name = $get_base_table]
            pub unsafe extern "C-unwind" fn get_base_table(this: *const u8) -> TableRef {
                lm_base_table(cc_lm(cca_cc(this)))
            }
            #[export_name = $set_base_table]
            pub unsafe extern "C-unwind" fn set_base_table(this: *mut u8, t: TableRef) {
                let c = cca_cc(this);
                let f: unsafe extern "C-unwind" fn(*mut u8, TableRef) = core::mem::transmute(vfn(c, VS_SET_BASE_TABLE));
                f(c, t)
            }
            #[export_name = $set_cluster]
            pub unsafe extern "C-unwind" fn set_cluster(this: *mut u8, cluster: *const u8) {
                column_list_base_set_cluster(cc_clb(cca_cc(this)), cluster)
            }
            #[export_name = $collect]
            pub unsafe extern "C-unwind" fn collect_dependencies(this: *const u8, tables: *mut CxxVec<4>) {
                link_map_collect_dependencies(cc_lm(cca_cc(this)), tables)
            }
            #[export_name = $d1]
            pub unsafe extern "C-unwind" fn d1(this: *mut u8) {
                aggregate_d1($op, this)
            }
            #[export_name = $d0]
            pub unsafe extern "C-unwind" fn d0(this: *mut u8) {
                aggregate_d1($op, this);
                operator_delete(this, CCA_SIZE);
            }
        }
    };
}

aggregate_class!(
    AggOp::Sum,
    agg_sum,
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations3SumIS1_EEE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations3SumIS1_EEE5cloneEv",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations3SumIS1_EEE11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations3SumIS1_EEE8get_typeEv",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations3SumIS1_EEE14get_base_tableEv",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations3SumIS1_EEE14set_base_tableENS_13ConstTableRefE",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations3SumIS1_EEE11set_clusterEPKNS_7ClusterE",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations3SumIS1_EEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS6_EE",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations3SumIS1_EEED1Ev",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations3SumIS1_EEED0Ev"
);
aggregate_class!(
    AggOp::Min,
    agg_min,
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MinimumIS1_EEE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MinimumIS1_EEE5cloneEv",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MinimumIS1_EEE11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MinimumIS1_EEE8get_typeEv",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MinimumIS1_EEE14get_base_tableEv",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MinimumIS1_EEE14set_base_tableENS_13ConstTableRefE",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MinimumIS1_EEE11set_clusterEPKNS_7ClusterE",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MinimumIS1_EEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS6_EE",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MinimumIS1_EEED1Ev",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MinimumIS1_EEED0Ev"
);
aggregate_class!(
    AggOp::Max,
    agg_max,
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MaximumIS1_EEE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MaximumIS1_EEE5cloneEv",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MaximumIS1_EEE11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MaximumIS1_EEE8get_typeEv",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MaximumIS1_EEE14get_base_tableEv",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MaximumIS1_EEE14set_base_tableENS_13ConstTableRefE",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MaximumIS1_EEE11set_clusterEPKNS_7ClusterE",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MaximumIS1_EEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS6_EE",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MaximumIS1_EEED1Ev",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7MaximumIS1_EEED0Ev"
);
aggregate_class!(
    AggOp::Avg,
    agg_avg,
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7AverageIS1_EEE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7AverageIS1_EEE5cloneEv",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7AverageIS1_EEE11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7AverageIS1_EEE8get_typeEv",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7AverageIS1_EEE14get_base_tableEv",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7AverageIS1_EEE14set_base_tableENS_13ConstTableRefE",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7AverageIS1_EEE11set_clusterEPKNS_7ClusterE",
    "_ZNK5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7AverageIS1_EEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS6_EE",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7AverageIS1_EEED1Ev",
    "_ZN5realm25CollectionColumnAggregateINS_5MixedENS_20aggregate_operations7AverageIS1_EEED0Ev"
);

// ---------------------------------------------------------------------------
// Columns<StringData>::fulltext
// ---------------------------------------------------------------------------

struct QueryGuard(*mut u8);
impl Drop for QueryGuard {
    fn drop(&mut self) {
        unsafe { query_d1(self.0) }
    }
}

/// `Query Columns<StringData>::fulltext(StringData text) const`:
/// `link_map.get_base_table()->where().fulltext(column_key(), text, link_map)`
#[export_name = "_ZNK5realm7ColumnsINS_10StringDataEE8fulltextES1_"]
pub unsafe extern "C-unwind" fn columns_string_fulltext(ret: *mut u8, this: *const u8, data: *const u8, size: usize) -> *mut u8 {
    let lm = this.add(CS_LM);
    let base = lm_base_table(lm);
    let t = arrow(&base);
    let own: TableRef = rd(t, L::Table_m_own_ref);
    let mut q = [0u64; L::Query_SIZE / 8];
    let qp = q.as_mut_ptr().cast::<u8>();
    query_c1(qp, own, core::ptr::null_mut());
    let _g = QueryGuard(qp);
    let r = query_fulltext(qp, rd(this, CS_COL), data, size, lm);
    query_copy(ret, r);
    ret
}
