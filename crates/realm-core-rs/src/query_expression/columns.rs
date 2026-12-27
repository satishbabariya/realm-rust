//! `Columns<Link>`, `LinkCount`, `SizeOperator<int64_t>`, `ColumnListBase`,
//! `ColumnsCollection<Mixed>` and the classes built on it
//! (`ColumnListSize<Mixed>`, `ColumnListElementLength<Mixed>`,
//! `CollectionColumnAggregate<Mixed, Op>`), and
//! `Columns<StringData>::fulltext`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::bplustree::TreeRef;
use crate::table::Table;
use super::*;
use crate::abi::array::ArrayPtr;
use crate::cluster::leaf::{construct_at, Kind};
use crate::query_engine::strings::{link_map_destroy, LM_SIZE};
use crate::bplustree::base_init_from_ref as bptree_init_from_ref;
use crate::cluster::cluster_init_leaf;
use crate::collection::get_collection_size_from_ref;
use crate::collection_parent::{ostream_path, ostream_path_element};
use crate::decimal128::{
    is_nan as decimal_is_nan, is_null as decimal_is_null,
};
use crate::dictionary::{ctor_alloc as dictionary_c1, d1 as dictionary_d1, size as dictionary_size};
use crate::mixed::{accumulate_numeric_to as mixed_accumulate_numeric_to, compare as mixed_compare};
use crate::node::array_payload_d2;
use crate::obj::get_int as obj_get_int_idx;
use crate::obj::collections::get_dictionary as obj_get_dictionary;
use crate::query::q::{query_copy_c1 as query_copy, query_d1};
use crate::to_string::printable_str;
use crate::decimal128::div_usize as decimal_div;
use crate::query::q::query_c1_tv as query_c1;
use crate::table::columns::get_opposite_table as table_get_opposite_table;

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


#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm9BPlusTreeINS_5MixedEE3getEm"]
    fn bptree_mixed_get(ret: *mut Mixed, this: *const u8, n: usize) -> *mut Mixed;
    #[link_name = "_ZN5realm9BPlusTreeINS_5MixedEED1Ev"]
    fn bptree_mixed_d1(this: *mut u8);
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
}

// ---------------------------------------------------------------------------
// shared helpers
// ---------------------------------------------------------------------------

/// # Safety
///
/// `index` points to a live `Subexpr::Index`.
#[inline]
pub(crate) unsafe fn idx_row(index: *const u8) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(index, IDX_ROW)
    }
}
/// `index.initialize()`
///
/// # Safety
///
/// `index` points to a live `Subexpr::Index`.
#[inline]
pub(crate) unsafe fn idx_initialize(index: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd::<usize>(index, IDX_SUB) == 0
    }
}
/// `index.set_size(s)`
///
/// # Safety
///
/// `index` points to a live `Subexpr::Index`.
#[inline]
pub(crate) unsafe fn idx_set_size(index: *mut u8, s: usize) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<usize>(index, IDX_SUB_SIZE, s);
        s != 0
    }
}
/// `index.get_and_incr_sub_index()`
///
/// # Safety
///
/// `index` points to a live `Subexpr::Index`.
#[inline]
pub(crate) unsafe fn idx_next(index: *mut u8) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let s: usize = rd(index, IDX_SUB);
        wr::<usize>(index, IDX_SUB, s + 1);
        s
    }
}

/// # Safety
///
/// `t` refers to a live table.
#[inline]
pub(crate) unsafe fn arrow(t: &TableRef) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        const_table_ref_arrow(core::ptr::from_ref(t).cast()).cast_mut()
    }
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
pub(crate) fn mixed_decimal(d: [u64; 2]) -> Mixed {
    if decimal_is_null(&crate::abi::decimal::Decimal128 { w: d }) {
        mixed_null()
    } else {
        Mixed { m_type: MT_DECIMAL, _pad: 0, w: d }
    }
}
/// # Safety
///
/// `vb` points to a live `ValueBase` with more than `i` values.
#[inline]
pub(crate) unsafe fn vb_set_value(vb: *mut u8, i: usize, m: &Mixed) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        vb_set_mixed(vb, i, (m as *const Mixed).cast());
    }
}

/// `std::vector<ObjKey> links = m_link_map.get_links(index);`
///
/// # Safety
///
/// `lm` points to a live `LinkMap` whose cluster is set, and `row` is a
/// row of that cluster.
pub(crate) unsafe fn get_links(lm: *const u8, row: usize) -> KeyVec {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut v = KeyVec(CxxVec::new());
        link_map_get_links(&mut v.0, lm, row);
        v
    }
}
/// # Safety
///
/// `v` has more than `i` keys.
#[inline]
pub(crate) unsafe fn key_at(v: &KeyVec, i: usize) -> i64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(v.0.begin, i * 8)
    }
}

/// `Value<int64_t>()` constructed in place at `p`.
///
/// # Safety
///
/// `p` is uninitialized storage for a `Value<int64_t>`.
pub(crate) unsafe fn value_int_construct(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<*const u8>(p, 0, value_int_vptr());
        vb_default(p.add(VAL_BASE));
        wr::<u8>(p, VAL_CMP + 1, 0);
    }
}

/// `ArrayInteger` in `std::optional<ArrayInteger>` at `leaf` (engaged flag
/// after it): `~optional()`.
///
/// # Safety
///
/// `leaf` points to a `std::optional<ArrayInteger>`.
pub(crate) unsafe fn leaf_reset(leaf: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if rd::<u8>(leaf, L::ArrayInteger_SIZE) != 0 {
            wr::<u8>(leaf, L::ArrayInteger_SIZE, 0);
            let vt = crate::array_integer::rtti::VTABLE.as_ptr().cast::<u8>();
            wr::<*const u8>(leaf, 0, vt.add(L::ArrayInteger_VT_NODE));
            wr::<*const u8>(leaf, L::Array_ARRAYPARENT_BASE, vt.add(L::ArrayInteger_VT_PARENT));
            wr::<*const u8>(leaf, L::Array_SIZE, vt.add(L::ArrayInteger_VT_PAYLOAD));
            array_payload_d2(leaf.add(L::Array_SIZE));
        }
    }
}

/// `m_leaf.emplace(m_link_map.get_base_table()->get_alloc());
/// cluster->init_leaf(col, &*m_leaf);`
///
/// # Safety
///
/// `leaf` points to a `std::optional<ArrayInteger>`, `lm` to a live `LinkMap`
/// and `cluster` to a live `Cluster` of its base table that has the column `col`.
pub(crate) unsafe fn emplace_leaf_and_init(leaf: *mut u8, lm: *const u8, cluster: *const u8, col: i64) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let base = lm_base_table(lm);
        let alloc = arrow(&base);
        leaf_reset(leaf);
        construct_at(leaf, Kind::Int, alloc);
        wr::<u8>(leaf, L::ArrayInteger_SIZE, 1);
        cluster_init_leaf(cluster, col, leaf.add(L::Array_SIZE));
    }
}

/// `a.description(state) + b`: libstdc++ `operator+(string&&, string&&)`
/// of two description strings, both destroyed afterwards.
/// The strings are taken by reference: a `std::string` in SSO form points
/// into itself, so it must never be moved as Rust bytes.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `a` and `b` hold
/// built strings.
pub(crate) unsafe fn plus_strings(ret: *mut u8, a: &mut LocalString, b: &mut LocalString) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let ga = StringGuard(a.ptr());
        let gb = StringGuard(b.ptr());
        s_plus_rr(ret, a.ptr(), b.ptr());
        drop(gb);
        drop(ga);
    }
}
/// `state.describe_expression_type(cmp) + state.describe_columns(lm, col)`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `state` points to a
/// live `SerialisationState` and `lm` to a live `LinkMap`.
pub(crate) unsafe fn describe_type_and_columns(ret: *mut u8, state: *mut u8, cmp: u16, lm: *const u8, col: i64) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        // GCC evaluates the right operand first.
        let mut b = LocalString::new();
        describe_columns(b.ptr(), state, lm, col);
        let gb = StringGuard(b.ptr());
        let mut a = LocalString::new();
        describe_expression_type(a.ptr(), state, cmp as u32);
        core::mem::forget(gb);
        plus_strings(ret, &mut a, &mut b);
    }
}
/// `std::move(s) + "a" + "b"`: both appends into `s`, then moved to `ret`.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `s` holds a built
/// string, which is moved from; each part is a byte string (no NUL needed).
pub(crate) unsafe fn append_and_move(ret: *mut u8, s: &mut LocalString, parts: &[&[u8]]) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = StringGuard(s.ptr());
        for p in parts {
            s_append(s.ptr(), p);
        }
        s_move_construct(ret, s.ptr());
        drop(g);
    }
}

// ---------------------------------------------------------------------------
// Columns<Link>
// ---------------------------------------------------------------------------

#[inline]
fn cl_lm(this: *const u8) -> *mut u8 {
    this.wrapping_add(CL_LM) as *mut u8
}

/// `void Columns<Link>::evaluate(Subexpr::Index&, ValueBase&)`
///
/// # Safety
///
/// `this` points to a live `Columns<Link>`, `index` to a live `Subexpr::Index` and `dest` to a live `ValueBase`.
#[export_name = "_ZN5realm7ColumnsINS_4LinkEE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn columns_link_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}

/// # Safety
///
/// `this` points to a live `Columns<Link>` whose base table is set; `cluster` points
/// to a live `Cluster` of that table.
#[export_name = "_ZN5realm7ColumnsINS_4LinkEE11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn columns_link_set_cluster(this: *mut u8, cluster: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_map_set_cluster(cl_lm(this), cluster)
    }
}
/// # Safety
///
/// `this` points to a live `Columns<Link>`; `t` refers to a live table.
#[export_name = "_ZN5realm7ColumnsINS_4LinkEE14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn columns_link_set_base_table(this: *mut u8, t: TableRef) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_map_set_base_table(cl_lm(this), t)
    }
}
/// # Safety
///
/// `this` points to a live `Columns<Link>`.
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE14get_base_tableEv"]
pub unsafe extern "C-unwind" fn columns_link_get_base_table(this: *const u8) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        lm_base_table(cl_lm(this))
    }
}
/// # Safety
///
/// `this` points to a live `Columns<Link>`.
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE16get_target_tableEv"]
pub unsafe extern "C-unwind" fn columns_link_get_target_table(this: *const u8) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        lm_target_table(cl_lm(this))
    }
}
/// # Safety
///
/// `this` points to a live `Columns<Link>`.
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE19get_comparison_typeEv"]
pub unsafe extern "C-unwind" fn columns_link_get_comparison_type(this: *const u8) -> u16 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(this, CL_CMP)
    }
}
/// # Safety
///
/// `this` points to a live `Columns<Link>`.
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE19has_multiple_valuesEv"]
pub unsafe extern "C-unwind" fn columns_link_has_multiple_values(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd::<u8>(this, CL_IS_LIST) != 0 || !lm_only_unary(cl_lm(this))
    }
}
/// # Safety
///
/// `this` points to a live `Columns<Link>`; `tables` points to a live
/// `std::vector<TableKey>`.
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS4_EE"]
pub unsafe extern "C-unwind" fn columns_link_collect_dependencies(this: *const u8, tables: *mut CxxVec<4>) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_map_collect_dependencies(cl_lm(this), tables)
    }
}
/// `state.describe_expression_type(m_comparison_type) +
/// state.describe_columns(m_link_map, ColKey())`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`;
/// `this` points to a live `Columns<Link>`; `state` points to a live `SerialisationState`.
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn columns_link_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        describe_type_and_columns(ret, state, rd(this, CL_CMP), cl_lm(this), i64::MAX);
        ret
    }
}
/// `new Columns<Link>(*this)`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<Subexpr>`;
/// `this` points to a live `Columns<Link>`.
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE5cloneEv"]
pub unsafe extern "C-unwind" fn columns_link_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = NewGuard::new(CL_SIZE);
        let p = g.p;
        wr::<*const u8>(p, 0, columns_link_vptr());
        link_map_copy_c1(p.add(CL_LM), cl_lm(this));
        wr::<u16>(p, CL_CMP, rd(this, CL_CMP));
        wr::<u8>(p, CL_IS_LIST, rd(this, CL_IS_LIST));
        *ret = g.release();
        ret
    }
}
/// # Safety
///
/// `this` points to a live `Columns<Link>`, which is dead afterwards.
#[export_name = "_ZN5realm7ColumnsINS_4LinkEED1Ev"]
pub unsafe extern "C-unwind" fn columns_link_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<*const u8>(this, 0, columns_link_vptr());
        link_map_destroy(cl_lm(this));
    }
}
/// # Safety
///
/// `this` points to a heap-allocated `Columns<Link>`, which is destroyed and
/// freed.
#[export_name = "_ZN5realm7ColumnsINS_4LinkEED0Ev"]
pub unsafe extern "C-unwind" fn columns_link_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        columns_link_d1(this);
        operator_delete(this, CL_SIZE);
    }
}

// ---------------------------------------------------------------------------
// LinkCount
// ---------------------------------------------------------------------------

#[inline]
fn lc_lm(this: *const u8) -> *mut u8 {
    this.wrapping_add(LC_LM) as *mut u8
}

/// `void LinkCount::evaluate(Subexpr::Index&, ValueBase&)`
///
/// # Safety
///
/// `this` points to a live `LinkCount`, `index` to a live `Subexpr::Index` and `dest` to a live `ValueBase`.
#[export_name = "_ZN5realm9LinkCount8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn link_count_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
                    let val = obj_get_int_idx(obj.ptr().cast(), col_index(col));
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
}

/// `state.describe_columns(m_link_map, m_column_key) + "." + "@count"`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`;
/// `this` points to a live `LinkCount`; `state` points to a live `SerialisationState`.
#[export_name = "_ZNK5realm9LinkCount11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn link_count_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut s = LocalString::new();
        describe_columns(s.ptr(), state, lc_lm(this), rd(this, LC_COL));
        append_and_move(ret, &mut s, &[VALUE_SEPARATOR, b"@count"]);
        ret
    }
}
/// # Safety
///
/// `this` points to a live `LinkCount` whose base table is set; `cluster` points
/// to a live `Cluster` of that table.
#[export_name = "_ZN5realm9LinkCount11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn link_count_set_cluster(this: *mut u8, cluster: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_map_set_cluster(lc_lm(this), cluster)
    }
}
/// # Safety
///
/// `this` points to a live `LinkCount`; `t` refers to a live table.
#[export_name = "_ZN5realm9LinkCount14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn link_count_set_base_table(this: *mut u8, t: TableRef) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_map_set_base_table(lc_lm(this), t)
    }
}
/// # Safety
///
/// `this` points to a live `LinkCount`.
#[export_name = "_ZNK5realm9LinkCount14get_base_tableEv"]
pub unsafe extern "C-unwind" fn link_count_get_base_table(this: *const u8) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        lm_base_table(lc_lm(this))
    }
}
/// # Safety
///
/// `this` points to a live `LinkCount`; `tables` points to a live
/// `std::vector<TableKey>`.
#[export_name = "_ZNK5realm9LinkCount20collect_dependenciesERSt6vectorINS_8TableKeyESaIS2_EE"]
pub unsafe extern "C-unwind" fn link_count_collect_dependencies(this: *const u8, tables: *mut CxxVec<4>) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_map_collect_dependencies(lc_lm(this), tables)
    }
}
/// `make_subexpr<LinkCount>(*this)`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<Subexpr>`;
/// `this` points to a live `LinkCount`.
#[export_name = "_ZNK5realm9LinkCount5cloneEv"]
pub unsafe extern "C-unwind" fn link_count_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = NewGuard::new(LC_SIZE);
        let p = g.p;
        wr::<*const u8>(p, 0, link_count_vptr());
        link_map_copy_c1(p.add(LC_LM), lc_lm(this));
        wr::<i64>(p, LC_COL, rd(this, LC_COL));
        *ret = g.release();
        ret
    }
}
/// # Safety
///
/// `this` points to a live `LinkCount`, which is dead afterwards.
#[export_name = "_ZN5realm9LinkCountD1Ev"]
pub unsafe extern "C-unwind" fn link_count_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<*const u8>(this, 0, link_count_vptr());
        link_map_destroy(lc_lm(this));
    }
}
/// # Safety
///
/// `this` points to a heap-allocated `LinkCount`, which is destroyed and
/// freed.
#[export_name = "_ZN5realm9LinkCountD0Ev"]
pub unsafe extern "C-unwind" fn link_count_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_count_d1(this);
        operator_delete(this, LC_SIZE);
    }
}

// ---------------------------------------------------------------------------
// SizeOperator<int64_t>
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` points to a live `SizeOperator<int64_t>`.
#[inline]
unsafe fn so_expr(this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(this, SO_EXPR)
    }
}

/// `SizeOperator<int64_t>(std::move(ptr))` constructed in place.
///
/// # Safety
///
/// `p` is uninitialized storage for a `SizeOperator<int64_t>`; `expr` is an
/// owned `Subexpr`, which it takes over.
pub(crate) unsafe fn size_operator_construct(p: *mut u8, expr: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<*const u8>(p, 0, size_operator_vptr());
        wr::<*mut u8>(p, SO_EXPR, expr);
    }
}

/// # Safety
///
/// `this` points to a live `SizeOperator<int64_t>`; `t` refers to a live table.
#[export_name = "_ZN5realm12SizeOperatorIlE14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn size_operator_set_base_table(this: *mut u8, t: TableRef) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        v_set_base_table(so_expr(this), t)
    }
}
/// # Safety
///
/// `this` points to a live `SizeOperator<int64_t>` whose base table is set; `cluster` points
/// to a live `Cluster` of that table.
#[export_name = "_ZN5realm12SizeOperatorIlE11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn size_operator_set_cluster(this: *mut u8, cluster: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        v_set_cluster(so_expr(this), cluster)
    }
}
/// # Safety
///
/// `this` points to a live `SizeOperator<int64_t>`.
#[export_name = "_ZNK5realm12SizeOperatorIlE14get_base_tableEv"]
pub unsafe extern "C-unwind" fn size_operator_get_base_table(this: *const u8) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        v_get_base_table(so_expr(this))
    }
}

/// `void SizeOperator<int64_t>::evaluate(Subexpr::Index&, ValueBase&)`
///
/// # Safety
///
/// `this` points to a live `SizeOperator<int64_t>`, `index` to a live `Subexpr::Index` and `dest` to a live `ValueBase`.
#[export_name = "_ZN5realm12SizeOperatorIlE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn size_operator_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}

/// `m_expr->description(state) + "." + "@size"`, or `"@size"`.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`;
/// `this` points to a live `SizeOperator<int64_t>`; `state` points to a live `SerialisationState`.
#[export_name = "_ZNK5realm12SizeOperatorIlE11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn size_operator_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}

/// `new SizeOperator(*this)`: the copy clones the operand.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<Subexpr>`;
/// `this` points to a live `SizeOperator<int64_t>`.
#[export_name = "_ZNK5realm12SizeOperatorIlE5cloneEv"]
pub unsafe extern "C-unwind" fn size_operator_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = NewGuard::new(SO_SIZE);
        let p = g.p;
        let e = v_clone(so_expr(this));
        size_operator_construct(p, e);
        *ret = g.release();
        ret
    }
}
/// # Safety
///
/// `this` points to a live `SizeOperator<int64_t>`, which is dead afterwards.
#[export_name = "_ZN5realm12SizeOperatorIlED1Ev"]
pub unsafe extern "C-unwind" fn size_operator_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<*const u8>(this, 0, size_operator_vptr());
        let e = so_expr(this);
        if !e.is_null() {
            v_delete(e);
        }
    }
}
/// # Safety
///
/// `this` points to a heap-allocated `SizeOperator<int64_t>`, which is destroyed and
/// freed.
#[export_name = "_ZN5realm12SizeOperatorIlED0Ev"]
pub unsafe extern "C-unwind" fn size_operator_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        size_operator_d1(this);
        operator_delete(this, SO_SIZE);
    }
}

// ---------------------------------------------------------------------------
// ColumnListBase
// ---------------------------------------------------------------------------

/// `void ColumnListBase::set_cluster(const Cluster*)` (`this` is the
/// ColumnListBase subobject).
///
/// # Safety
///
/// `clb` points to the live `ColumnListBase` subobject of a column list
/// whose base table is set; `cluster` points to a live `Cluster` of that table.
#[export_name = "_ZN5realm14ColumnListBase11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn column_list_base_set_cluster(clb: *mut u8, cluster: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let lm = clb.add(CLB_LM);
        if lm_nb_hops(lm) > 0 {
            link_map_set_cluster(lm, cluster);
        } else {
            emplace_leaf_and_init(clb.add(CLB_LEAF), lm, cluster, rd(clb, CLB_COL));
        }
    }
}

/// `void ColumnListBase::get_lists(size_t index, Value<int64_t>& destination)`
///
/// # Safety
///
/// `clb` points to a live `ColumnListBase` subobject whose cluster is set,
/// `index` is a row of that cluster, and `destination` points to a live `Value<int64_t>`.
#[export_name = "_ZN5realm14ColumnListBase9get_listsEmRNS_5ValueIlEE"]
pub unsafe extern "C-unwind" fn column_list_base_get_lists(clb: *mut u8, index: usize, destination: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
                    val = obj_get_int_idx(obj.ptr().cast(), col_index(col));
                }
                vb_init(dest, false, 1);
                vb_set_int(dest, 0, val);
            } else {
                vb_init(dest, true, sz);
                for t in 0..sz {
                    let target = lm_target_table(lm);
                    let obj = LocalObj::get(arrow(&target), key_at(&links, t));
                    let val = obj_get_int_idx(obj.ptr().cast(), col_index(col));
                    vb_set_int(dest, t, val);
                }
            }
        } else {
            vb_init(dest, false, 1);
            let v = ArrayPtr(clb.add(CLB_LEAF)).get(index);
            vb_set_int(dest, 0, v);
        }
    }
}

/// `state.describe_expression_type(m_comparison_type) +
/// state.describe_columns(m_link_map, m_column_key)`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `clb` points to a live
/// `ColumnListBase` subobject; `state` to a live `SerialisationState`.
#[export_name = "_ZNK5realm14ColumnListBase11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn column_list_base_description(ret: *mut u8, clb: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        describe_type_and_columns(ret, state, rd(clb, CLB_CMP), clb.add(CLB_LM), rd(clb, CLB_COL));
        ret
    }
}

// ---------------------------------------------------------------------------
// ColumnsCollection<Mixed>
// ---------------------------------------------------------------------------

#[inline]
pub(crate) fn cc_lm(cc: *const u8) -> *mut u8 {
    cc.wrapping_add(CC_LM) as *mut u8
}
/// # Safety
///
/// `cc` points to a live `ColumnsCollection`.
#[inline]
pub(crate) unsafe fn cc_col(cc: *const u8) -> i64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(cc, CC_COL)
    }
}
#[inline]
pub(crate) fn cc_clb(cc: *const u8) -> *mut u8 {
    cc.wrapping_add(CC_CLB) as *mut u8
}
/// `get_alloc()`: the target table.
///
/// # Safety
///
/// `cc` points to a live `ColumnsCollection`.
#[inline]
pub(crate) unsafe fn cc_alloc(cc: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t = lm_target_table(cc_lm(cc));
        arrow(&t)
    }
}

/// `ColumnsCollection<Mixed>(const ColumnsCollection&)`: the base copies
/// (column key, link map, comparison type; `m_leaf` stays empty), the
/// nullable flag from the column key, `m_index`, and a fresh
/// `m_list_refs`.
///
/// # Safety
///
/// `p` is uninitialized storage for a `ColumnsCollection`; `other` points to a
/// live one; `vptrs` are the class's two vtable pointers.
pub(crate) unsafe fn cc_copy_construct(p: *mut u8, other: *const u8, vptrs: (*const u8, *const u8)) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}

/// # Safety
///
/// `p` is uninitialized storage for a `ColumnsCollection<Mixed>`; `other`
/// points to a live one.
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEEC1ERKS2_"]
pub unsafe extern "C-unwind" fn columns_collection_c1(p: *mut u8, other: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        cc_copy_construct(p, other, collection_vptrs(CollKind::Collection));
    }
}
/// # Safety
///
/// As for `columns_collection_c1`.
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEEC2ERKS2_"]
pub unsafe extern "C-unwind" fn columns_collection_c2(p: *mut u8, other: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        cc_copy_construct(p, other, collection_vptrs(CollKind::Collection));
    }
}

/// `~ColumnsCollection()` after the vptrs: `m_list_refs`, `m_leaf`, the link
/// map.
///
/// # Safety
///
/// `p` points to a live `ColumnsCollection`, whose members are dead afterwards.
pub(crate) unsafe fn cc_destroy_members(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        vb_dealloc(p.add(CC_LIST_REFS + VAL_BASE));
        wr::<*const u8>(p, CC_CLB, column_list_base_vptr());
        leaf_reset(p.add(CC_LEAF));
        link_map_destroy(cc_lm(p));
    }
}
/// # Safety
///
/// `p` points to a live `ColumnsCollection<Mixed>`, which is dead afterwards.
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEED1Ev"]
pub unsafe extern "C-unwind" fn columns_collection_d1(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let (a, b) = collection_vptrs(CollKind::Collection);
        wr::<*const u8>(p, 0, a);
        wr::<*const u8>(p, CC_CLB, b);
        cc_destroy_members(p);
    }
}
/// # Safety
///
/// `p` points to a live `ColumnsCollection<Mixed>`, which is dead afterwards.
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEED2Ev"]
pub unsafe extern "C-unwind" fn columns_collection_d2(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        columns_collection_d1(p)
    }
}
/// # Safety
///
/// `p` points to a heap-allocated `ColumnsCollection<Mixed>`, which is destroyed and
/// freed.
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEED0Ev"]
pub unsafe extern "C-unwind" fn columns_collection_d0(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        columns_collection_d1(p);
        operator_delete(p, CC_SIZE);
    }
}

/// Runs a `ColumnsCollection<Mixed>` copy guarded: destroyed on unwind.
pub(crate) struct CcGuard(pub(crate) *mut u8);
impl Drop for CcGuard {
    fn drop(&mut self) {
        // SAFETY: a `CcGuard` is made only over a built `ColumnsCollection<Mixed>`.
        unsafe { columns_collection_d1(self.0) }
    }
}
/// A `ColumnsCollection<Mixed>` local on the Rust stack.
#[repr(C, align(16))]
pub(crate) struct LocalCc(pub(crate) [u8; CC_SIZE]);

/// # Safety
///
/// `this` points to a live `ColumnsCollection<Mixed>`.
#[export_name = "_ZNK5realm17ColumnsCollectionINS_5MixedEE14get_base_tableEv"]
pub unsafe extern "C-unwind" fn columns_collection_get_base_table(this: *const u8) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        lm_base_table(cc_lm(this))
    }
}
/// `m_link_map.get_target_table()->get_opposite_table(m_column_key)`
///
/// # Safety
///
/// `this` points to a live `ColumnsCollection<Mixed>`.
#[export_name = "_ZNK5realm17ColumnsCollectionINS_5MixedEE16get_target_tableEv"]
pub unsafe extern "C-unwind" fn columns_collection_get_target_table(this: *const u8) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t = lm_target_table(cc_lm(this));
        table_get_opposite_table(Table::from_ptr(arrow(&t)), cc_col(this))
    }
}
/// # Safety
///
/// `this` points to a live `ColumnsCollection<Mixed>`; `t` refers to a live table.
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEE14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn columns_collection_set_base_table(this: *mut u8, t: TableRef) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_map_set_base_table(cc_lm(this), t)
    }
}
/// # Safety
///
/// `this` points to a live `ColumnsCollection<Mixed>` whose base table is set; `cluster` points
/// to a live `Cluster` of that table.
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEE11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn columns_collection_set_cluster(this: *mut u8, cluster: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        column_list_base_set_cluster(cc_clb(this), cluster)
    }
}
/// # Safety
///
/// `this` points to a live `ColumnsCollection<Mixed>`; `tables` points to a live
/// `std::vector<TableKey>`.
#[export_name = "_ZNK5realm17ColumnsCollectionINS_5MixedEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS4_EE"]
pub unsafe extern "C-unwind" fn columns_collection_collect_dependencies(this: *const u8, tables: *mut CxxVec<4>) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_map_collect_dependencies(cc_lm(this), tables)
    }
}
#[export_name = "_ZNK5realm17ColumnsCollectionINS_5MixedEE19has_multiple_valuesEv"]
pub extern "C-unwind" fn columns_collection_has_multiple_values(_this: *const u8) -> bool {
    true
}
/// # Safety
///
/// `this` points to a live `ColumnsCollection<Mixed>`.
#[export_name = "_ZNK5realm17ColumnsCollectionINS_5MixedEE19get_comparison_typeEv"]
pub unsafe extern "C-unwind" fn columns_collection_get_comparison_type(this: *const u8) -> u16 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(this, CC_CMP)
    }
}

/// `bool ColumnsCollection<Mixed>::index(const PathElement&)`
///
/// # Safety
///
/// `this` points to a live `ColumnsCollection<Mixed>`; `pe` points to a live
/// `PathElement`.
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEE5indexERKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn columns_collection_index(this: *mut u8, pe: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}
/// # Safety
///
/// `this` points to the `ColumnListBase` subobject (8 bytes in) of a live
/// `ColumnsCollection<Mixed>`; `pe` points to a live `PathElement`.
#[export_name = "_ZThn8_N5realm17ColumnsCollectionINS_5MixedEE5indexERKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn columns_collection_index_thunk(this: *mut u8, pe: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        columns_collection_index(this.sub(8), pe)
    }
}

/// The `[](std::ostream& os, const void* obj) { os << *static_cast<const
/// PathElement*>(obj); }` trampoline of `Printable(const PathElement&)`.
///
/// # Safety
///
/// `os` points to a live `std::ostream`; `obj` to a live `PathElement`.
#[export_name = "_ZZN5realm4util9PrintableC4INS_11PathElementEvEERKT_ENUlRSoPKvE_4_FUNES7_S9_"]
pub unsafe extern "C-unwind" fn printable_path_element_fun(os: *mut u8, obj: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ostream_path_element(os, obj);
    }
}
/// The same trampoline for `Printable(const std::vector<PathElement>&)`.
///
/// # Safety
///
/// `os` points to a live `std::ostream`; `obj` to a live
/// `std::vector<PathElement>`.
#[export_name = "_ZZN5realm4util9PrintableC4ISt6vectorINS_11PathElementESaIS4_EEvEERKT_ENUlRSoPKvE_4_FUNESA_SC_"]
pub unsafe extern "C-unwind" fn printable_path_fun(os: *mut u8, obj: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ostream_path(os, obj);
    }
}
/// `util::to_string(x)` = `Printable(x).str()` for a callback printable.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `obj` is valid for
/// `fun`, a callback that prints it.
pub(crate) unsafe fn to_string_callback(ret: *mut u8, obj: *const u8, fun: unsafe extern "C-unwind" fn(*mut u8, *const u8)) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut p = [0u64; 3];
        let pp = p.as_mut_ptr().cast::<u8>();
        wr::<i32>(pp, L::Printable_m_type, L::Printable_Type_Callback);
        wr::<*const u8>(pp, L::Printable_m_callback_data, obj);
        wr::<*const u8>(pp, L::Printable_m_callback_fn, fun as *const u8);
        printable_str(ret, pp.cast());
    }
}

/// `std::string ColumnsCollection<Mixed>::description(SerialisationState&) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`;
/// `this` points to a live `ColumnsCollection<Mixed>`; `state` points to a live `SerialisationState`.
#[export_name = "_ZNK5realm17ColumnsCollectionINS_5MixedEE11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn columns_collection_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}

/// `new ColumnsCollection(*this)`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<Subexpr>`;
/// `this` points to a live `ColumnsCollection<Mixed>`.
#[export_name = "_ZNK5realm17ColumnsCollectionINS_5MixedEE5cloneEv"]
pub unsafe extern "C-unwind" fn columns_collection_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = NewGuard::new(CC_SIZE);
        cc_copy_construct(g.p, this, collection_vptrs(CollKind::Collection));
        *ret = g.release();
        ret
    }
}

/// `SizeOperator<int64_t> ColumnsCollection<Mixed>::size()`:
/// `new ColumnListSize<Mixed>(*this)` wrapped in a SizeOperator.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `SizeOperator<int64_t>`; `this` points
/// to a live `ColumnsCollection<Mixed>`.
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEE4sizeEv"]
pub unsafe extern "C-unwind" fn columns_collection_size(ret: *mut u8, this: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = NewGuard::new(CC_SIZE);
        cc_copy_construct(g.p, this, collection_vptrs(CollKind::ListSize));
        size_operator_construct(ret, g.release());
        ret
    }
}
/// # Safety
///
/// `ret` is as for `columns_collection_size`; `this` points to the
/// `ColumnListBase` subobject (8 bytes in) of a live `ColumnsCollection<Mixed>`.
#[export_name = "_ZThn8_N5realm17ColumnsCollectionINS_5MixedEE4sizeEv"]
pub unsafe extern "C-unwind" fn columns_collection_size_thunk(ret: *mut u8, this: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        columns_collection_size(ret, this.sub(8))
    }
}

/// `element_lengths().clone()`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<Subexpr>`; `this`
/// points to a live `ColumnsCollection<Mixed>`.
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEE18get_element_lengthEv"]
pub unsafe extern "C-unwind" fn columns_collection_get_element_length(ret: *mut *mut u8, this: *mut u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        make_element_length_with(ret, this, element_length_vptr(), collection_vptrs(CollKind::Collection))
    }
}
/// `element_lengths().clone()` for any `ColumnsCollection<T>`: `ell` is the
/// vptr of `ColumnListElementLength<T>`, `ccv` the vptr pair of
/// `ColumnsCollection<T>`.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<Subexpr>`; `this`
/// points to a live `ColumnsCollection<T>` and `ell`/`ccv` are that `T`'s vtable
/// pointers.
pub(crate) unsafe fn make_element_length_with(
    ret: *mut *mut u8,
    this: *const u8,
    ell: *const u8,
    ccv: (*const u8, *const u8),
) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}
/// # Safety
///
/// As for `columns_collection_get_element_length`, with `this` pointing to the
/// `ColumnListBase` subobject (8 bytes in).
#[export_name = "_ZThn8_N5realm17ColumnsCollectionINS_5MixedEE18get_element_lengthEv"]
pub unsafe extern "C-unwind" fn columns_collection_get_element_length_thunk(ret: *mut *mut u8, this: *mut u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        columns_collection_get_element_length(ret, this.sub(8))
    }
}

/// `Table::get_dictionary_key_type(col)` (inline).
///
/// # Safety
///
/// `t` points to a live `Table` with the dictionary column `col`.
pub(crate) unsafe fn dictionary_key_type(t: *const u8, col: i64) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        crate::copy_replication::table_get_dictionary_key_type(t, col)
    }
}

/// `Op().clone()` of a `CollectionColumnAggregate<Mixed, Op>` built from
/// `*this`: the by-value parameter copy, the member copy (no move
/// constructor), the dictionary key type, then `new` + a third copy.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<Subexpr>`; `this`
/// points to a live `ColumnsCollection<Mixed>`.
unsafe fn make_aggregate(ret: *mut *mut u8, this: *const u8, op: AggOp) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        make_aggregate_with(ret, this, aggregate_vptr(op), collection_vptrs(CollKind::Collection))
    }
}
/// `make_aggregate` for any `ColumnsCollection<T>`: `agg` is the aggregate's
/// vptr, `ccv` the vptr pair of `ColumnsCollection<T>`.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<Subexpr>`; `this`
/// points to a live `ColumnsCollection<T>` and `agg_vp`/`ccv` are the matching
/// vtable pointers.
pub(crate) unsafe fn make_aggregate_with(
    ret: *mut *mut u8,
    this: *const u8,
    agg_vp: *const u8,
    ccv: (*const u8, *const u8),
) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}

macro_rules! agg_of {
    ($name:ident, $thunk:ident, $sym:literal, $tsym:literal, $op:expr) => {
        /// # Safety
        ///
        /// As for `make_aggregate`.
        #[export_name = $sym]
        pub unsafe extern "C-unwind" fn $name(ret: *mut *mut u8, this: *mut u8) -> *mut *mut u8 {
            // SAFETY: the caller's contract (see `# Safety`).
            unsafe { make_aggregate(ret, this, $op) }
        }
        /// # Safety
        ///
        /// As for `make_aggregate`, with `this` pointing to the
        /// `ColumnListBase` subobject (8 bytes in).
        #[export_name = $tsym]
        pub unsafe extern "C-unwind" fn $thunk(ret: *mut *mut u8, this: *mut u8) -> *mut *mut u8 {
            // SAFETY: the caller's contract; the full object starts 8 bytes
            // before the subobject.
            unsafe { make_aggregate(ret, this.sub(8), $op) }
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
        // SAFETY: a `MixedTreeGuard` is made only over a built `BPlusTree<Mixed>`.
        unsafe { bptree_mixed_d1(self.0) }
    }
}
/// `BPlusTree<Mixed> list(alloc); list.init_from_ref(r);` then `f(list)`.
///
/// # Safety
///
/// `alloc` points to a live `Allocator`, and `r` is the ref of a
/// `BPlusTree<Mixed>` in it (or 0).
pub(crate) unsafe fn with_mixed_list<R>(alloc: *const u8, r: usize, f: impl FnOnce(*mut u8) -> R) -> R {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut t = LocalMixedTree([0; L::BPlusTreeMixed_SIZE]);
        let tp = t.0.as_mut_ptr();
        bptree_mixed_c1(tp, alloc);
        let _g = MixedTreeGuard(tp);
        bptree_init_from_ref(TreeRef::from_ptr(tp), r);
        f(tp)
    }
}
/// # Safety
///
/// `t` points to a live `BPlusTree<Mixed>`.
#[inline]
pub(crate) unsafe fn mixed_tree_size(t: *const u8) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(t, L::BPlusTreeBase_m_size)
    }
}
/// # Safety
///
/// `t` points to a live `BPlusTree<Mixed>` with more than `i` elements.
#[inline]
pub(crate) unsafe fn mixed_tree_get(t: *const u8, i: usize) -> Mixed {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut m = mixed_null();
        bptree_mixed_get(&mut m, t, i);
        m
    }
}

/// `ColumnsCollection<Mixed>::evaluate<Mixed>(Subexpr::Index&, ValueBase&)`
///
/// # Safety
///
/// `this` points to a live `ColumnsCollection<Mixed>`, `index` to a live `Subexpr::Index` and `dest` to a live `ValueBase`.
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEE8evaluateIS1_EEvRNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn columns_collection_evaluate_mixed(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}
/// # Safety
///
/// `this` points to a live `ColumnsCollection<Mixed>`, `index` to a live `Subexpr::Index` and `dest` to a live `ValueBase`.
#[export_name = "_ZN5realm17ColumnsCollectionINS_5MixedEE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn columns_collection_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        columns_collection_evaluate_mixed(this, index, dest)
    }
}

/// `std::vector<Mixed>::~vector()`
///
/// # Safety
///
/// `v` points to a live `std::vector<Mixed>`, which is dead afterwards.
#[export_name = "_ZNSt6vectorIN5realm5MixedESaIS1_EED1Ev"]
pub unsafe extern "C-unwind" fn vector_mixed_d1(v: *mut CxxVec<24>) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*v).free_storage()
    }
}

// ---------------------------------------------------------------------------
// ColumnListSize<Mixed>
// ---------------------------------------------------------------------------

/// `ColumnListSize<Mixed>::evaluate<Mixed>(Subexpr::Index&, ValueBase&)`
///
/// # Safety
///
/// `this` points to a live `ColumnListSize<Mixed>`, `index` to a live `Subexpr::Index` and `dest` to a live `ValueBase`.
#[export_name = "_ZN5realm14ColumnListSizeINS_5MixedEE8evaluateIS1_EEvRNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn column_list_size_evaluate_mixed(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}
/// # Safety
///
/// `this` points to a live `ColumnListSize<Mixed>`, `index` to a live `Subexpr::Index` and `dest` to a live `ValueBase`.
#[export_name = "_ZN5realm14ColumnListSizeINS_5MixedEE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn column_list_size_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        column_list_size_evaluate_mixed(this, index, dest)
    }
}
/// `new ColumnListSize<Mixed>(*this)`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<Subexpr>`;
/// `this` points to a live `ColumnListSize<Mixed>`.
#[export_name = "_ZNK5realm14ColumnListSizeINS_5MixedEE5cloneEv"]
pub unsafe extern "C-unwind" fn column_list_size_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = NewGuard::new(CC_SIZE);
        cc_copy_construct(g.p, this, collection_vptrs(CollKind::ListSize));
        *ret = g.release();
        ret
    }
}
/// # Safety
///
/// `p` points to a live `ColumnListSize<Mixed>`, which is dead afterwards.
#[export_name = "_ZN5realm14ColumnListSizeINS_5MixedEED1Ev"]
pub unsafe extern "C-unwind" fn column_list_size_d1(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let (a, b) = collection_vptrs(CollKind::ListSize);
        wr::<*const u8>(p, 0, a);
        wr::<*const u8>(p, CC_CLB, b);
        columns_collection_d2(p);
    }
}
/// # Safety
///
/// `p` points to a heap-allocated `ColumnListSize<Mixed>`, which is destroyed and
/// freed.
#[export_name = "_ZN5realm14ColumnListSizeINS_5MixedEED0Ev"]
pub unsafe extern "C-unwind" fn column_list_size_d0(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        column_list_size_d1(p);
        operator_delete(p, CC_SIZE);
    }
}

// ---------------------------------------------------------------------------
// ColumnListElementLength<Mixed>
// ---------------------------------------------------------------------------

#[inline]
fn ell_list(this: *const u8) -> *mut u8 {
    this.wrapping_add(ELL_LIST) as *mut u8
}

/// `std::vector<Int>::reserve(n)`
///
/// # Safety
///
/// `v` is a valid vector (its buffer, if any, came from `operator new`).
pub(crate) unsafe fn vec_reserve(v: &mut CxxVec<8>, n: usize) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}

/// `void ColumnListElementLength<Mixed>::evaluate(Subexpr::Index&, ValueBase&)`
///
/// # Safety
///
/// `this` points to a live `ColumnListElementLength<Mixed>`, `index` to a live `Subexpr::Index` and `dest` to a live `ValueBase`.
#[export_name = "_ZN5realm23ColumnListElementLengthINS_5MixedEE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn element_length_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}
/// # Safety
///
/// `this` points to a live `ColumnListElementLength<Mixed>`.
#[export_name = "_ZNK5realm23ColumnListElementLengthINS_5MixedEE14get_base_tableEv"]
pub unsafe extern "C-unwind" fn element_length_get_base_table(this: *const u8) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        lm_base_table(cc_lm(ell_list(this)))
    }
}
/// # Safety
///
/// `this` points to a live `ColumnListElementLength<Mixed>`; `t` refers to a live table.
#[export_name = "_ZN5realm23ColumnListElementLengthINS_5MixedEE14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn element_length_set_base_table(this: *mut u8, t: TableRef) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let l = ell_list(this);
        let f: unsafe extern "C-unwind" fn(*mut u8, TableRef) = core::mem::transmute(vfn(l, VS_SET_BASE_TABLE));
        f(l, t)
    }
}
/// # Safety
///
/// `this` points to a live `ColumnListElementLength<Mixed>` whose base table is set; `cluster` points
/// to a live `Cluster` of that table.
#[export_name = "_ZN5realm23ColumnListElementLengthINS_5MixedEE11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn element_length_set_cluster(this: *mut u8, cluster: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        column_list_base_set_cluster(cc_clb(ell_list(this)), cluster)
    }
}
/// # Safety
///
/// `this` points to a live `ColumnListElementLength<Mixed>`; `tables` points to a live
/// `std::vector<TableKey>`.
#[export_name = "_ZNK5realm23ColumnListElementLengthINS_5MixedEE20collect_dependenciesERSt6vectorINS_8TableKeyESaIS4_EE"]
pub unsafe extern "C-unwind" fn element_length_collect_dependencies(this: *const u8, tables: *mut CxxVec<4>) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_map_collect_dependencies(cc_lm(ell_list(this)), tables)
    }
}
#[export_name = "_ZNK5realm23ColumnListElementLengthINS_5MixedEE19has_multiple_valuesEv"]
pub extern "C-unwind" fn element_length_has_multiple_values(_this: *const u8) -> bool {
    true
}
/// # Safety
///
/// `this` points to a live `ColumnListElementLength<Mixed>`.
#[export_name = "_ZNK5realm23ColumnListElementLengthINS_5MixedEE19get_comparison_typeEv"]
pub unsafe extern "C-unwind" fn element_length_get_comparison_type(this: *const u8) -> u16 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(ell_list(this), CC_CMP)
    }
}
/// `m_list.description(state) + "." + "length"`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`;
/// `this` points to a live `ColumnListElementLength<Mixed>`; `state` points to a live `SerialisationState`.
#[export_name = "_ZNK5realm23ColumnListElementLengthINS_5MixedEE11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn element_length_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut s = LocalString::new();
        v_description(s.ptr(), ell_list(this), state);
        append_and_move(ret, &mut s, &[VALUE_SEPARATOR, b"length"]);
        ret
    }
}
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<Subexpr>`;
/// `this` points to a live `ColumnListElementLength<Mixed>`.
#[export_name = "_ZNK5realm23ColumnListElementLengthINS_5MixedEE5cloneEv"]
pub unsafe extern "C-unwind" fn element_length_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = NewGuard::new(ELL_SIZE);
        let p = g.p;
        wr::<*const u8>(p, 0, element_length_vptr());
        columns_collection_c1(p.add(ELL_LIST), ell_list(this));
        *ret = g.release();
        ret
    }
}
/// # Safety
///
/// `this` points to a live `ColumnListElementLength<Mixed>`, which is dead afterwards.
#[export_name = "_ZN5realm23ColumnListElementLengthINS_5MixedEED1Ev"]
pub unsafe extern "C-unwind" fn element_length_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<*const u8>(this, 0, element_length_vptr());
        columns_collection_d1(ell_list(this));
    }
}
/// # Safety
///
/// `this` points to a heap-allocated `ColumnListElementLength<Mixed>`, which is destroyed and
/// freed.
#[export_name = "_ZN5realm23ColumnListElementLengthINS_5MixedEED0Ev"]
pub unsafe extern "C-unwind" fn element_length_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        element_length_d1(this);
        operator_delete(this, ELL_SIZE);
    }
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
    pub(crate) fn new(op: AggOp) -> Accum {
        let mut dec = [0u64; 2];
        if matches!(op, AggOp::Sum | AggOp::Avg) {
            dec = crate::abi::decimal::Decimal128::new().w;
        }
        Accum { op, best: None, dec, count: 0 }
    }
    /// `valid_for_agg(Mixed)`
    fn valid(v: &Mixed) -> bool {
        v.m_type != MT_NULL && (v.m_type != MT_DECIMAL || !decimal_is_nan(&crate::abi::decimal::Decimal128 { w: v.w }))
    }
    /// # Safety
    ///
    /// `v` is a valid `Mixed` (a string or binary points to live bytes).
    pub(crate) unsafe fn accumulate(&mut self, v: &Mixed) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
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
                    if mixed_accumulate_numeric_to(v, (&raw mut self.dec).cast()) {
                        self.count += 1;
                    }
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
    pub(crate) fn result(&self) -> Mixed {
        match self.op {
            AggOp::Min | AggOp::Max => self.best.unwrap_or_else(mixed_null),
            AggOp::Sum => mixed_decimal(self.dec),
            AggOp::Avg => {
                let d = decimal_div(&crate::abi::decimal::Decimal128 { w: self.dec }, self.count);
                mixed_decimal(d.w)
            }
        }
    }
}

#[inline]
fn cca_cc(this: *const u8) -> *mut u8 {
    this.wrapping_add(CCA_CC) as *mut u8
}

/// `do_dictionary_agg(dict)`: `*dict.do_max()` etc.
///
/// # Safety
///
/// `dict` points to a live `Dictionary`.
unsafe fn do_dictionary_agg(op: AggOp, dict: *const u8) -> Mixed {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut opt = [0u64; 4];
        let o = opt.as_mut_ptr().cast::<u8>();
        match op {
            AggOp::Max => crate::dictionary::agg::do_max(o.cast(), dict.cast_mut(), core::ptr::null_mut()).cast::<u8>(),
            AggOp::Min => crate::dictionary::agg::do_min(o.cast(), dict.cast_mut(), core::ptr::null_mut()).cast::<u8>(),
            AggOp::Avg => crate::dictionary::agg::do_avg(o.cast(), dict.cast_mut(), core::ptr::null_mut()).cast::<u8>(),
            AggOp::Sum => crate::dictionary::agg::do_sum(o.cast(), dict.cast_mut(), core::ptr::null_mut()).cast::<u8>(),
        };
        core::ptr::read(o.cast::<Mixed>())
    }
}
/// `set_value_for_empty_dictionary(destination, ndx)`
///
/// # Safety
///
/// `dest` points to a live `ValueBase` with more than `ndx` values.
unsafe fn set_value_for_empty_dictionary(op: AggOp, dest: *mut u8, ndx: usize) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if op == AggOp::Sum {
            vb_set_int(dest, ndx, 0);
        } else {
            vb_set_null(dest, ndx);
        }
    }
}

struct DictLocal([u64; L::Dictionary_SIZE / 8]);
struct DictGuard(*mut u8);
impl Drop for DictGuard {
    fn drop(&mut self) {
        // SAFETY: a `DictGuard` is made only over a built `Dictionary`.
        unsafe { dictionary_d1(self.0) }
    }
}

/// `void CollectionColumnAggregate<Mixed, Op>::evaluate(Subexpr::Index&, ValueBase&)`
///
/// # Safety
///
/// `this` points to a live `CollectionColumnAggregate<Mixed, Op>` for `op`,
/// `index` to a live `Subexpr::Index` and `dest` to a live `ValueBase`.
unsafe fn aggregate_evaluate(op: AggOp, this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
                    obj_get_dictionary(dp, obj.ptr().cast(), col);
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
}

/// `std::unique_ptr<Subexpr> clone() const`: `make_subexpr<CollectionColumnAggregate>(*this)`.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<Subexpr>`; `this`
/// points to a live `CollectionColumnAggregate<Mixed, Op>` for `op`.
unsafe fn aggregate_clone(op: AggOp, ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = NewGuard::new(CCA_SIZE);
        let p = g.p;
        wr::<*const u8>(p, 0, aggregate_vptr(op));
        columns_collection_c1(p.add(CCA_CC), cca_cc(this));
        wr::<u64>(p, CCA_KEY_TYPE, rd(this, CCA_KEY_TYPE));
        *ret = g.release();
        ret
    }
}
/// `m_columns_collection.description(state) + "." + Operation::description()`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `this` points to a live
/// `CollectionColumnAggregate<Mixed, Op>` for `op`; `state` to a live `SerialisationState`.
unsafe fn aggregate_description(op: AggOp, ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}
/// # Safety
///
/// `this` points to a live `CollectionColumnAggregate<Mixed, Op>` for `op`,
/// which is dead afterwards.
unsafe fn aggregate_d1(op: AggOp, this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<*const u8>(this, 0, aggregate_vptr(op));
        columns_collection_d1(cca_cc(this));
    }
}

macro_rules! aggregate_class {
    ($op:expr, $m:ident, $evaluate:literal, $clone:literal, $description:literal, $get_type:literal,
     $get_base_table:literal, $set_base_table:literal, $set_cluster:literal, $collect:literal, $d1:literal, $d0:literal) => {
        mod $m {
            use super::*;
            /// # Safety
            ///
            /// `this` points to a live `CollectionColumnAggregate<Mixed, Op>`, `index` to a live `Subexpr::Index` and `dest` to a live `ValueBase`.
            #[export_name = $evaluate]
            pub unsafe extern "C-unwind" fn evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
                // SAFETY: the caller's contract (see `# Safety`).
                unsafe {
                    aggregate_evaluate($op, this, index, dest)
                }
            }
            /// # Safety
            ///
            /// `ret` is uninitialized storage for a `std::unique_ptr<Subexpr>`;
            /// `this` points to a live `CollectionColumnAggregate<Mixed, Op>`.
            #[export_name = $clone]
            pub unsafe extern "C-unwind" fn clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
                // SAFETY: the caller's contract (see `# Safety`).
                unsafe {
                    aggregate_clone($op, ret, this)
                }
            }
            /// # Safety
            ///
            /// `ret` is uninitialized storage for a `std::string`;
            /// `this` points to a live `CollectionColumnAggregate<Mixed, Op>`; `state` points to a live `SerialisationState`.
            #[export_name = $description]
            pub unsafe extern "C-unwind" fn description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
                // SAFETY: the caller's contract (see `# Safety`).
                unsafe {
                    aggregate_description($op, ret, this, state)
                }
            }
            /// `DataType(m_columns_collection.m_column_key.get_type())`
            ///
            /// # Safety
            ///
            /// `this` points to a live `CollectionColumnAggregate<Mixed, Op>`.
            #[export_name = $get_type]
            pub unsafe extern "C-unwind" fn get_type(this: *const u8) -> i32 {
                // SAFETY: the caller's contract (see `# Safety`).
                unsafe {
                    col_type(cc_col(cca_cc(this))) as i32
                }
            }
            /// # Safety
            ///
            /// `this` points to a live `CollectionColumnAggregate<Mixed, Op>`.
            #[export_name = $get_base_table]
            pub unsafe extern "C-unwind" fn get_base_table(this: *const u8) -> TableRef {
                // SAFETY: the caller's contract (see `# Safety`).
                unsafe {
                    lm_base_table(cc_lm(cca_cc(this)))
                }
            }
            /// # Safety
            ///
            /// `this` points to a live `CollectionColumnAggregate<Mixed, Op>`; `t` refers to a live table.
            #[export_name = $set_base_table]
            pub unsafe extern "C-unwind" fn set_base_table(this: *mut u8, t: TableRef) {
                // SAFETY: the caller's contract (see `# Safety`).
                unsafe {
                    let c = cca_cc(this);
                    let f: unsafe extern "C-unwind" fn(*mut u8, TableRef) = core::mem::transmute(vfn(c, VS_SET_BASE_TABLE));
                    f(c, t)
                }
            }
            /// # Safety
            ///
            /// `this` points to a live `CollectionColumnAggregate<Mixed, Op>` whose base table is set; `cluster` points
            /// to a live `Cluster` of that table.
            #[export_name = $set_cluster]
            pub unsafe extern "C-unwind" fn set_cluster(this: *mut u8, cluster: *const u8) {
                // SAFETY: the caller's contract (see `# Safety`).
                unsafe {
                    column_list_base_set_cluster(cc_clb(cca_cc(this)), cluster)
                }
            }
            /// # Safety
            ///
            /// `this` points to a live `CollectionColumnAggregate<Mixed, Op>`; `tables` points to a live
            /// `std::vector<TableKey>`.
            #[export_name = $collect]
            pub unsafe extern "C-unwind" fn collect_dependencies(this: *const u8, tables: *mut CxxVec<4>) {
                // SAFETY: the caller's contract (see `# Safety`).
                unsafe {
                    link_map_collect_dependencies(cc_lm(cca_cc(this)), tables)
                }
            }
            /// # Safety
            ///
            /// `this` points to a live `CollectionColumnAggregate<Mixed, Op>`, which is dead
            /// afterwards.
            #[export_name = $d1]
            pub unsafe extern "C-unwind" fn d1(this: *mut u8) {
                // SAFETY: the caller's contract (see `# Safety`).
                unsafe {
                    aggregate_d1($op, this)
                }
            }
            /// # Safety
            ///
            /// `this` points to a heap-allocated `CollectionColumnAggregate<Mixed, Op>`,
            /// which is destroyed and freed.
            #[export_name = $d0]
            pub unsafe extern "C-unwind" fn d0(this: *mut u8) {
                // SAFETY: the caller's contract (see `# Safety`).
                unsafe {
                    aggregate_d1($op, this);
                    operator_delete(this, CCA_SIZE);
                }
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
        // SAFETY: a `QueryGuard` is made only over a built `Query`.
        unsafe { query_d1(self.0) }
    }
}

/// `Query Columns<StringData>::fulltext(StringData text) const`:
/// `link_map.get_base_table()->where().fulltext(column_key(), text, link_map)`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `Query`; `this` points to a live
/// `Columns<StringData>`; `data` points to `size` readable bytes.
#[export_name = "_ZNK5realm7ColumnsINS_10StringDataEE8fulltextES1_"]
pub unsafe extern "C-unwind" fn columns_string_fulltext(ret: *mut u8, this: *const u8, data: *const u8, size: usize) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let lm = this.add(CS_LM);
        let base = lm_base_table(lm);
        let t = arrow(&base);
        let own: TableRef = rd(t, L::Table_m_own_ref);
        let mut q = [0u64; L::Query_SIZE / 8];
        let qp = q.as_mut_ptr().cast::<u8>();
        query_c1(qp, own, core::ptr::null_mut());
        let _g = QueryGuard(qp);
        let r = crate::query::q_build::fulltext_link_map(qp, rd(this, CS_COL), crate::types::StringData { data, size }, lm);
        query_copy(ret, r);
        ret
    }
}
