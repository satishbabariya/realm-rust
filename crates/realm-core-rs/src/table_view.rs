//! Port of `realm/table_view.cpp`: `TableView`, the result set of a query or a
//! backlink / collection view.
//!
//! The traces reach `do_sync()`, `apply_descriptors()` and
//! `apply_descriptor_ordering()` on every `query` line (Results ->
//! Query::find_all); SORT / DISTINCT / LIMIT go through the descriptor loop.
//! Those run inside a write transaction before compaction, so every heap
//! allocation mirrors the C++ (sizes, order, which bytes are written): the
//! `IndexPair` scratch vector writes only key, index and the `Mixed` type word,
//! the `TableVersions` pairs only key and version, and every `std::vector`
//! growth follows libstdc++ (`size + max(size, 1)`).
//!
//! table_view.o is the only object that emits the `TableView` vtable and RTTI,
//! the `QueryStateFindAll<std::vector<ObjKey>>` vtable, RTTI and destructors,
//! and the inline virtuals `size`, `get_key`, `get_object`,
//! `get_target_table`, `clone_obj_list`, so they are defined here as well. The
//! copy constructor and destructor of `TableView`, and the copy constructor /
//! destructors of the descriptors, have out-of-line COMDAT copies in objects
//! that are linked anyway (query.o, list.o, sort_descriptor.o): the inlined
//! C++ is the same source, so calling those is equivalent.
//!
//! The aggregates (min/max/sum/avg/count_*) mirror the templates of
//! aggregate_ops.hpp per column type; they are exercised by the unwind probe.

#![allow(clashing_extern_declarations)]

use crate::abi::layout as L;
use crate::cxx::{operator_new, PendingException};
use crate::table_ref::{
    const_table_ref_arrow, const_table_ref_bool, const_table_ref_check, const_table_ref_deref, table_ref_arrow,
    table_ref_deref, TableRefRepr,
};

const NULL_KEY: i64 = -1;
const NULL_COL: i64 = 0x7fff_ffff_ffff_ffff;
const NULL_FLOAT_BITS: u32 = 0x7fc0_00aa;
const NULL_DOUBLE_BITS: u64 = 0x7ff8_0000_0000_00aa;

const ACT_SUM: u32 = 1;
const ACT_MAX: u32 = 2;
const ACT_MIN: u32 = 3;
const ACT_AVERAGE: u32 = 6;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MixedV(pub [u64; 3]);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Dec(pub [u64; 2]);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TimestampV {
    seconds: i64,
    nanos: i32,
    is_null: u8,
    pad: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptI64 {
    value: i64,
    engaged: u8,
    pad: [u8; 7],
}

#[repr(C)]
pub(crate) struct ClusterState {
    pub(crate) split_key: i64,
    pub(crate) mem_addr: *mut u8,
    pub(crate) mem_ref: u64,
    pub(crate) index: usize,
}

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZN5realm9Allocator19get_content_versionEv"]
    fn allocator_get_content_version(alloc: *const u8) -> u64;
    #[link_name = "_ZNK5realm5Table16get_parent_groupEv"]
    fn table_get_parent_group(t: *const u8) -> *const u8;
    #[link_name = "_ZNK5realm13TableVersionseqERKS0_"]
    fn table_versions_eq(a: *const u8, b: *const u8) -> bool;
    #[link_name = "_ZNK5realm3Obj8is_validEv"]
    fn obj_is_valid(obj: *const u8) -> bool;
    #[link_name = "_ZNK5realm11ClusterTree7try_getENS_6ObjKeyE"]
    fn cluster_tree_try_get(ret: *mut ClusterState, tree: *const u8, key: i64);
    #[link_name = "_ZNK5realm11ClusterTree8is_validENS_6ObjKeyE"]
    fn cluster_tree_is_valid(tree: *const u8, key: i64) -> bool;
    #[link_name = "_ZNK5realm18DescriptorOrdering15will_apply_sortEv"]
    fn ordering_will_apply_sort(o: *const u8) -> bool;
    #[link_name = "_ZNK5realm18DescriptorOrdering19will_apply_distinctEv"]
    fn ordering_will_apply_distinct(o: *const u8) -> bool;
    #[link_name = "_ZNK5realm10Decimal1287is_nullEv"]
    fn decimal_is_null(d: *const Dec) -> bool;
    #[link_name = "_ZNK5realm10Decimal1286is_nanEv"]
    fn decimal_is_nan(d: *const Dec) -> bool;
    #[link_name = "_ZNK5realm10Decimal128gtERKS0_"]
    fn decimal_gt(a: *const Dec, b: *const Dec) -> bool;
    #[link_name = "_ZNK5realm10Decimal128ltERKS0_"]
    fn decimal_lt(a: *const Dec, b: *const Dec) -> bool;
    #[link_name = "_ZNK5realm10Decimal128eqERKS0_"]
    fn decimal_eq(a: *const Dec, b: *const Dec) -> bool;
    #[link_name = "_ZNK5realm5Mixed7compareERKS0_"]
    fn mixed_compare(a: *const MixedV, b: *const MixedV) -> i32;
    #[link_name = "_ZN5realm14SortDescriptorD1Ev"]
    fn sort_descriptor_d1(p: *mut u8);
    #[link_name = "_ZN5realm18DistinctDescriptorD1Ev"]
    fn distinct_descriptor_d1(p: *mut u8);
    #[link_name = "_ZN5realm15LimitDescriptorD1Ev"]
    fn limit_descriptor_d1(p: *mut u8);
    #[link_name = "_ZN5realm16FilterDescriptorD1Ev"]
    fn filter_descriptor_d1(p: *mut u8);
    #[link_name = "_ZN5realm9TableViewD1Ev"]
    fn table_view_d1(p: *mut u8);
    #[link_name = "_ZN5realm5QueryD1Ev"]
    fn query_d1(q: *mut u8);
    #[link_name = "_ZNSt6vectorIS_IN5realm17ExtendedColumnKeyESaIS1_EESaIS3_EED1Ev"]
    fn vec_vec_eck_d1(v: *mut u8);
    #[link_name = "_ZNSt13_Bvector_baseISaIbEE13_M_deallocateEv"]
    fn bvector_deallocate(v: *mut u8);
    #[link_name = "__dynamic_cast"]
    fn dynamic_cast(p: *const u8, src: *const u8, dst: *const u8, hint: isize) -> *const u8;
    #[link_name = "_ZTIN5realm5GroupE"]
    static TI_GROUP: u8;
    #[link_name = "_ZTIN5realm11TransactionE"]
    static TI_TRANSACTION: u8;
    #[link_name = "_ZTVN5realm18DescriptorOrderingE"]
    static DESCRIPTOR_ORDERING_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm18DistinctDescriptorE"]
    static DISTINCT_DESCRIPTOR_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm15LimitDescriptorE"]
    static LIMIT_DESCRIPTOR_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm16FilterDescriptorE"]
    static FILTER_DESCRIPTOR_VTABLE: [*const u8; 0];
    #[link_name = "_ZTISt13runtime_error"]
    static TI_RUNTIME_ERROR: u8;
}

extern "C-unwind" {
    #[link_name = "_ZNK5realm11ClusterTree13get_table_refEv"]
    fn cluster_tree_get_table_ref(tree: *const u8) -> TableRefRepr;
    #[link_name = "_ZN5realm3ObjC1ENS_8TableRefENS_6MemRefENS_6ObjKeyEm"]
    fn obj_ctor(this: *mut u8, t: *mut u8, ver: u64, addr: *mut u8, r: u64, key: i64, row: usize);
    #[link_name = "_ZNK5realm3Obj7to_jsonERSoNS_14JSONOutputModeE"]
    fn obj_to_json(obj: *const u8, out: *mut u8, mode: i32);
    #[link_name = "_ZSt16__ostream_insertIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_PKS3_l"]
    fn ostream_insert(out: *mut u8, s: *const u8, n: isize) -> *mut u8;
    #[link_name = "_ZNK5realm18DescriptorOrdering12get_versionsEPKNS_5GroupERNS_13TableVersionsE"]
    fn ordering_get_versions(o: *const u8, g: *const u8, ret: *mut u8);
    #[link_name = "_ZNK5realm5Query20get_outside_versionsERNS_13TableVersionsE"]
    fn query_get_outside_versions(q: *const u8, ret: *mut u8);
    #[link_name = "_ZNK5realm18DescriptorOrderingixEm"]
    fn ordering_at(o: *const u8, i: usize) -> *const u8;
    #[link_name = "_ZNK5realm5Query11do_find_allERNS_14QueryStateBaseE"]
    fn query_do_find_all(q: *const u8, st: *mut u8);
    #[link_name = "_ZNK5realm5Table19get_opposite_columnENS_6ColKeyE"]
    fn table_get_opposite_column(t: *const u8, col: i64) -> i64;
    #[link_name = "_ZNK5realm3Obj17get_all_backlinksENS_6ColKeyE"]
    fn obj_get_all_backlinks(ret: *mut u8, obj: *const u8, col: i64);
    #[link_name = "_ZNK5realm11ClusterNode3getENS_6ObjKeyERNS0_5StateE"]
    fn cluster_node_get(node: *const u8, key: i64, st: *mut ClusterState);
    #[link_name = "_ZNK5realm5Table12check_columnENS_6ColKeyE"]
    fn table_check_column(t: *const u8, col: i64);
    #[link_name = "_ZNK5realm5Table11is_nullableENS_6ColKeyE"]
    fn table_is_nullable(t: *const u8, col: i64) -> bool;
    #[link_name = "_ZNK5realm3Obj7is_nullENS_6ColKeyE"]
    fn obj_is_null(obj: *const u8, col: i64) -> bool;
    #[link_name = "_ZNK5realm3Obj3getIlEET_NS_6ColKeyE"]
    fn obj_get_int(obj: *const u8, col: i64) -> i64;
    #[link_name = "_ZNK5realm3Obj3getISt8optionalIlEEET_NS_6ColKeyE"]
    fn obj_get_opt_int(obj: *const u8, col: i64) -> OptI64;
    #[link_name = "_ZNK5realm3Obj3getIfEET_NS_6ColKeyE"]
    fn obj_get_float(obj: *const u8, col: i64) -> f32;
    #[link_name = "_ZNK5realm3Obj3getIdEET_NS_6ColKeyE"]
    fn obj_get_double(obj: *const u8, col: i64) -> f64;
    #[link_name = "_ZNK5realm3Obj3getINS_9TimestampEEET_NS_6ColKeyE"]
    fn obj_get_timestamp(obj: *const u8, col: i64) -> TimestampV;
    #[link_name = "_ZNK5realm3Obj3getINS_10Decimal128EEET_NS_6ColKeyE"]
    fn obj_get_decimal(obj: *const u8, col: i64) -> Dec;
    #[link_name = "_ZNK5realm3Obj3getINS_5MixedEEET_NS_6ColKeyE"]
    fn obj_get_mixed(ret: *mut MixedV, obj: *const u8, col: i64);
    #[link_name = "_ZN5realm10Decimal128C1Ev"]
    fn decimal_ctor(d: *mut Dec);
    #[link_name = "_ZN5realm10Decimal128pLES0_"]
    fn decimal_add_assign(d: *mut Dec, v: Dec) -> *mut Dec;
    #[link_name = "_ZNK5realm10Decimal128dvEm"]
    fn decimal_div(d: *const Dec, n: usize) -> Dec;
    #[link_name = "_ZNK5realm5Mixed21accumulate_numeric_toERNS_10Decimal128E"]
    fn mixed_accumulate_numeric_to(m: *const MixedV, d: *mut Dec) -> bool;
    #[link_name = "_ZN5realm5Table19batch_erase_objectsERSt6vectorINS_6ObjKeyESaIS2_EE"]
    fn table_batch_erase_objects(t: *mut u8, keys: *mut u8);
    #[link_name = "_ZN5realm18DescriptorOrderingaSERKS0_"]
    fn ordering_assign(o: *mut u8, src: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm18DescriptorOrdering20collect_dependenciesEPKNS_5TableE"]
    fn ordering_collect_dependencies(o: *mut u8, t: *const u8);
    #[link_name = "_ZNK5realm18DescriptorOrdering15get_descriptionB5cxx11ENS_13ConstTableRefE"]
    fn ordering_get_description(ret: *mut u8, o: *const u8, t: *mut u8, ver: u64) -> *mut u8;
    #[link_name = "_ZN5realm18DescriptorOrdering11append_sortENS_14SortDescriptorENS1_9MergeModeE"]
    fn ordering_append_sort(o: *mut u8, sort: *mut u8, mode: i32);
    #[link_name = "_ZN5realm18DescriptorOrdering15append_distinctENS_18DistinctDescriptorE"]
    fn ordering_append_distinct(o: *mut u8, d: *mut u8);
    #[link_name = "_ZN5realm18DescriptorOrdering12append_limitENS_15LimitDescriptorE"]
    fn ordering_append_limit(o: *mut u8, d: *mut u8);
    #[link_name = "_ZN5realm18DescriptorOrdering13append_filterENS_16FilterDescriptorE"]
    fn ordering_append_filter(o: *mut u8, d: *mut u8);
    #[link_name = "_ZN5realm14SortDescriptorC1ERKS0_"]
    fn sort_descriptor_copy(dst: *mut u8, src: *const u8);
    #[link_name = "_ZN5realm14SortDescriptorC1ESt6vectorIS1_INS_17ExtendedColumnKeyESaIS2_EESaIS4_EES1_IbSaIbEE"]
    fn sort_descriptor_ctor(this: *mut u8, cols: *mut u8, asc: *mut u8);
    #[link_name = "_ZN5realm17ColumnsDescriptorC2ESt6vectorIS1_INS_17ExtendedColumnKeyESaIS2_EESaIS4_EE"]
    fn columns_descriptor_ctor(this: *mut u8, cols: *mut u8);
    #[link_name = "_ZN5realm5QueryaSERKS0_"]
    fn query_assign(q: *mut u8, src: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm5QueryC1ERKS0_"]
    fn query_copy(q: *mut u8, src: *const u8);
    #[link_name = "_ZN5realm5QueryC1EPKS0_PNS_11TransactionENS_13PayloadPolicyE"]
    fn query_ctor_handover(q: *mut u8, src: *const u8, tr: *mut u8, policy: i32);
    #[link_name = "_ZN5realm5QueryC1EOS0_"]
    fn query_move(q: *mut u8, src: *mut u8);
    #[link_name = "_ZN5realm5QueryaSEOS0_"]
    fn query_move_assign(q: *mut u8, src: *mut u8) -> *mut u8;
    #[link_name = "_ZN5realm11Transaction14import_copy_ofENS_13ConstTableRefE"]
    fn tr_import_table(tr: *mut u8, t: *mut u8, ver: u64) -> TableRefRepr;
    #[link_name = "_ZN5realm11Transaction14import_copy_ofERKSt10unique_ptrINS_7ObjListESt14default_deleteIS2_EE"]
    fn tr_import_obj_list(ret: *mut *mut u8, tr: *mut u8, src: *const *mut u8);
    #[link_name = "_ZN5realm11Transaction14import_copy_ofERKNS_3ObjE"]
    fn tr_import_obj(ret: *mut u8, tr: *mut u8, src: *const u8);
    #[link_name = "_ZN5realm9TableViewC1ERKS0_"]
    fn table_view_copy(dst: *mut u8, src: *const u8);
    #[link_name = "_ZNSt13runtime_errorC1EPKc"]
    fn runtime_error_ctor(p: *mut u8, what: *const u8);
    #[link_name = "_ZNSt6vectorIN5realm17ExtendedColumnKeyESaIS1_EED1Ev"]
    fn vec_eck_d1(v: *mut u8);
}

extern "C" {
    #[link_name = "_ZNSt13runtime_errorD1Ev"]
    fn runtime_error_d1(p: *mut u8);
}

#[inline]
unsafe fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.add(off) as *mut T
}

#[inline]
unsafe fn vptr_fn<F: Copy>(obj: *const u8, slot: usize) -> F {
    let vt = *(obj as *const *const u8);
    *(vt.add(slot) as *const F)
}

// ---- std::vector helpers (libstdc++: start, finish, end_of_storage) ----

#[inline]
pub(crate) unsafe fn vbegin(v: *const u8) -> *mut u8 {
    *(v as *const *mut u8)
}
#[inline]
pub(crate) unsafe fn vend(v: *const u8) -> *mut u8 {
    *(v.add(8) as *const *mut u8)
}
#[inline]
pub(crate) unsafe fn vcap(v: *const u8) -> *mut u8 {
    *(v.add(16) as *const *mut u8)
}
#[inline]
pub(crate) unsafe fn vset(v: *mut u8, b: *mut u8, e: *mut u8, c: *mut u8) {
    *(v as *mut *mut u8) = b;
    *(v.add(8) as *mut *mut u8) = e;
    *(v.add(16) as *mut *mut u8) = c;
}
/// `~vector()` of trivially destructible elements.
#[inline]
pub(crate) unsafe fn vfree(v: *mut u8) {
    let b = vbegin(v);
    if !b.is_null() {
        operator_delete(b, vcap(v) as usize - b as usize);
    }
}
/// `vector::clear()` of trivially destructible elements.
#[inline]
pub(crate) unsafe fn vclear(v: *mut u8) {
    let b = vbegin(v);
    if vend(v) != b {
        *(v.add(8) as *mut *mut u8) = b;
    }
}

#[cold]
pub(crate) unsafe fn throw_length_error(what: &'static [u8]) -> ! {
    extern "C-unwind" {
        #[link_name = "_ZSt20__throw_length_errorPKc"]
        fn throw_length_error_c(what: *const u8) -> !;
    }
    throw_length_error_c(what.as_ptr())
}

/// `_M_check_len(1, ...)` for `_M_realloc_insert`: `size + max(size, 1)`,
/// capped at max_size().
pub(crate) unsafe fn grow_len(n: usize, max: usize) -> usize {
    if max - n < 1 {
        throw_length_error(b"vector::_M_realloc_insert\0");
    }
    let len = n + n.max(1);
    if len < n || len > max {
        max
    } else {
        len
    }
}

/// `std::vector<ObjKey>::push_back(k)`.
pub(crate) unsafe fn keys_push(v: *mut u8, key: i64) {
    let e = vend(v);
    if e != vcap(v) {
        *(e as *mut i64) = key;
        *(v.add(8) as *mut *mut u8) = e.add(8);
        return;
    }
    let b = vbegin(v);
    let n = (e as usize - b as usize) / 8;
    let len = grow_len(n, (isize::MAX as usize) / 8);
    let nb = operator_new(len * 8);
    *(nb.add(n * 8) as *mut i64) = key;
    if n > 0 {
        core::ptr::copy_nonoverlapping(b, nb, n * 8);
    }
    if !b.is_null() {
        operator_delete(b, vcap(v) as usize - b as usize);
    }
    vset(v, nb, nb.add((n + 1) * 8), nb.add(len * 8));
}

/// `TableVersions::emplace_back(TableKey, uint64_t)`: elements are
/// `pair<TableKey, uint64_t>` (16 bytes, 4 of padding). Only the two members
/// are written, and relocation copies them member by member, as the C++ does.
pub(crate) unsafe fn versions_emplace(v: *mut u8, key: u32, version: u64) {
    let e = vend(v);
    if e != vcap(v) {
        *(e as *mut u32) = key;
        *(e.add(8) as *mut u64) = version;
        *(v.add(8) as *mut *mut u8) = e.add(16);
        return;
    }
    let b = vbegin(v);
    let n = (e as usize - b as usize) / 16;
    let len = grow_len(n, (isize::MAX as usize) / 16);
    let nb = operator_new(len * 16);
    *(nb.add(n * 16) as *mut u32) = key;
    *(nb.add(n * 16 + 8) as *mut u64) = version;
    for i in 0..n {
        *(nb.add(i * 16) as *mut u32) = *(b.add(i * 16) as *const u32);
        *(nb.add(i * 16 + 8) as *mut u64) = *(b.add(i * 16 + 8) as *const u64);
    }
    if !b.is_null() {
        operator_delete(b, vcap(v) as usize - b as usize);
    }
    vset(v, nb, nb.add((n + 1) * 16), nb.add(len * 16));
}

/// A local `TableVersions` (freed on scope exit, also while unwinding).
struct LocalVec([u64; 3]);
impl LocalVec {
    fn new() -> Self {
        LocalVec([0; 3])
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for LocalVec {
    fn drop(&mut self) {
        unsafe { vfree(self.ptr()) }
    }
}

// ---- TableView field access ----

#[inline]
unsafe fn tv_table(this: *const u8) -> *const TableRefRepr {
    fld::<TableRefRepr>(this, L::TableView_m_table)
}
#[inline]
unsafe fn tv_keys(this: *const u8) -> *mut u8 {
    fld::<u8>(this, L::TableView_m_key_values)
}
#[inline]
unsafe fn tv_size(this: *const u8) -> usize {
    let kv = tv_keys(this);
    (vend(kv) as usize - vbegin(kv) as usize) / 8
}
#[inline]
unsafe fn tv_key(this: *const u8, i: usize) -> i64 {
    *(vbegin(tv_keys(this)) as *const i64).add(i)
}
#[inline]
unsafe fn tv_ordering(this: *const u8) -> *mut u8 {
    fld::<u8>(this, L::TableView_m_descriptor_ordering)
}
#[inline]
unsafe fn tv_query(this: *const u8) -> *mut u8 {
    fld::<u8>(this, L::TableView_m_query)
}
#[inline]
unsafe fn tv_has_query(this: *const u8) -> bool {
    *fld::<u8>(this, L::TableView_m_query + L::Query_SIZE) != 0
}
#[inline]
unsafe fn tv_versions(this: *const u8) -> *mut u8 {
    fld::<u8>(this, L::TableView_m_last_seen_versions)
}
#[inline]
unsafe fn tv_attached(this: *const u8) -> *mut u8 {
    fld::<u8>(this, L::TableView_m_key_values + L::KeyValues_m_attached)
}
#[inline]
unsafe fn tv_src_col(this: *const u8) -> i64 {
    *fld::<i64>(this, L::TableView_m_source_column_key)
}
#[inline]
unsafe fn tv_linked_obj(this: *const u8) -> *mut u8 {
    fld::<u8>(this, L::TableView_m_linked_obj)
}
#[inline]
unsafe fn tv_collection_source(this: *const u8) -> *mut u8 {
    *fld::<*mut u8>(this, L::TableView_m_collection_source)
}
#[inline]
unsafe fn ordering_is_empty(o: *const u8) -> bool {
    let d = o.add(L::DescriptorOrdering_m_descriptors);
    vbegin(d) == vend(d)
}
#[inline]
unsafe fn ordering_size(o: *const u8) -> usize {
    let d = o.add(L::DescriptorOrdering_m_descriptors);
    (vend(d) as usize - vbegin(d) as usize) / 8
}

/// `Table::valid_column(ColKey)` (inline in table.hpp).
pub(crate) unsafe fn table_valid_column(t: *const u8, col: i64) -> bool {
    if col == NULL_COL {
        return false;
    }
    let idx = (col as u64 & 0xffff) as usize;
    let v = t.add(L::Table_m_leaf_ndx2colkey);
    let n = (vend(v) as usize - vbegin(v) as usize) / 8;
    if idx >= n {
        return false;
    }
    *(vbegin(v) as *const i64).add(idx) == col
}

/// `Obj{}` as `ClusterTree::try_get_obj` writes it for a missing key.
unsafe fn write_null_obj(ret: *mut u8) {
    core::ptr::write_bytes(ret, 0, L::Obj_SIZE);
    *(ret.add(16) as *mut i64) = -1;
    core::ptr::write_bytes(ret.add(40), 0xff, 16);
}

/// `ClusterTree::try_get_obj(ObjKey) const noexcept` (cluster_tree.hpp; only
/// table_view.o emits it, and only table_view.o calls it).
pub(crate) unsafe fn try_get_obj(ret: *mut u8, tree: *const u8, key: i64) {
    let mut st = ClusterState { split_key: 0, mem_addr: core::ptr::null_mut(), mem_ref: 0, index: usize::MAX };
    cluster_tree_try_get(&mut st, tree, key);
    if st.index == usize::MAX {
        write_null_obj(ret);
        return;
    }
    let t = cluster_tree_get_table_ref(tree);
    obj_ctor(ret, t.m_table, t.m_instance_version, st.mem_addr, st.mem_ref, key, st.index);
}

/// `m_table->try_get_object(key)`
unsafe fn tv_try_get_object(ret: *mut u8, this: *const u8, key: i64) {
    let t = const_table_ref_arrow(tv_table(this));
    try_get_obj(ret, t.add(L::Table_m_clusters), key);
}

/// `m_table->is_valid(key)`: `key && m_clusters.is_valid(key)`.
unsafe fn tv_table_is_valid(this: *const u8, key: i64) -> bool {
    let t = const_table_ref_arrow(tv_table(this));
    key != NULL_KEY && cluster_tree_is_valid(t.add(L::Table_m_clusters), key)
}

// ---- inline virtuals of TableView ----

/// `size_t TableView::size() const`
#[export_name = "_ZNK5realm9TableView4sizeEv"]
pub unsafe extern "C" fn table_view_size(this: *const u8) -> usize {
    tv_size(this)
}

/// `ObjKey TableView::get_key(size_t) const`
#[export_name = "_ZNK5realm9TableView7get_keyEm"]
pub unsafe extern "C" fn table_view_get_key(this: *const u8, ndx: usize) -> i64 {
    tv_key(this, ndx)
}

/// `TableRef TableView::get_target_table() const`
#[export_name = "_ZNK5realm9TableView16get_target_tableEv"]
pub unsafe extern "C" fn table_view_get_target_table(this: *const u8) -> TableRefRepr {
    let r = &*tv_table(this);
    TableRefRepr { m_table: r.m_table, m_instance_version: r.m_instance_version }
}

/// `Obj TableView::get_object(size_t) const noexcept`
#[export_name = "_ZNK5realm9TableView10get_objectEm"]
pub unsafe extern "C-unwind" fn table_view_get_object(ret: *mut u8, this: *const u8, ndx: usize) -> *mut u8 {
    let key = tv_key(this, ndx);
    tv_try_get_object(ret, this, key);
    ret
}

/// `LinkCollectionPtr TableView::clone_obj_list() const`:
/// `std::unique_ptr<TableView>(new TableView(*this))`.
#[export_name = "_ZNK5realm9TableView14clone_obj_listEv"]
pub unsafe extern "C-unwind" fn table_view_clone_obj_list(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    struct Mem(*mut u8);
    impl Drop for Mem {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, L::TableView_SIZE) }
        }
    }
    let p = Mem(operator_new(L::TableView_SIZE));
    table_view_copy(p.0, this);
    *ret = p.0;
    core::mem::forget(p);
    ret
}

// ---- dependencies / sync ----

/// `void TableView::get_dependencies(TableVersions&) const`
#[export_name = "_ZNK5realm9TableView16get_dependenciesERNS_13TableVersionsE"]
pub unsafe extern "C-unwind" fn table_view_get_dependencies(this: *const u8, ret: *mut u8) {
    let table: *const u8 = if const_table_ref_bool(tv_table(this)) { (*tv_table(this)).m_table } else { core::ptr::null() };
    let lo = tv_linked_obj(this);
    let lo_table = &*(lo as *const TableRefRepr);
    if tv_src_col(this) != NULL_COL && (!lo_table.m_table.is_null() || lo_table.m_instance_version != 0) {
        // m_source_column_key is set when this TableView was created by Table::get_backlink_view().
        let linked = TableRefRepr { m_table: lo_table.m_table, m_instance_version: lo_table.m_instance_version };
        if const_table_ref_bool(&linked) {
            let version = allocator_get_content_version(table_ref_arrow(&linked));
            let key = *(table_ref_arrow(&linked).add(L::Table_m_key) as *const u32);
            versions_emplace(ret, key, version);
        }
    }
    else if tv_has_query(this) {
        query_get_outside_versions(tv_query(this), ret);
    }
    else {
        // This TableView was created by Table::get_distinct_view() or get_sorted_view() on collections
        let version = allocator_get_content_version(table);
        let key = *(table.add(L::Table_m_key) as *const u32);
        versions_emplace(ret, key, version);
    }
    // Finally add dependencies from sort/distinct
    if !table.is_null() {
        ordering_get_versions(tv_ordering(this), table_get_parent_group(table), ret);
    }
}

/// `m_last_seen_versions == get_dependency_versions()`
unsafe fn tv_versions_current(this: *const u8) -> bool {
    let mut tmp = LocalVec::new();
    table_view_get_dependencies(this, tmp.ptr());
    table_versions_eq(tv_versions(this), tmp.ptr())
}

/// `bool TableView::is_in_sync() const`
#[export_name = "_ZNK5realm9TableView10is_in_syncEv"]
pub unsafe extern "C-unwind" fn table_view_is_in_sync(this: *const u8) -> bool {
    const_table_ref_bool(tv_table(this)) && tv_versions_current(this)
}

/// `void TableView::sync_if_needed() const`
#[export_name = "_ZNK5realm9TableView14sync_if_neededEv"]
pub unsafe extern "C-unwind" fn table_view_sync_if_needed(this: *const u8) {
    if !table_view_is_in_sync(this) {
        table_view_do_sync(this as *mut u8);
    }
}

/// `util::CriticalSection`: leaves the race detector on scope exit.
struct CriticalSection(*mut u8);
impl CriticalSection {
    unsafe fn enter(rd: *mut u8) -> Self {
        let busy = &*(rd as *const core::sync::atomic::AtomicBool);
        if busy.swap(true, core::sync::atomic::Ordering::AcqRel) {
            let e = PendingException::new(L::StdRuntimeError_SIZE);
            runtime_error_ctor(e.ptr(), c"Race detected - critical section busy on entry".as_ptr().cast());
            e.throw(&raw const TI_RUNTIME_ERROR, runtime_error_d1);
        }
        CriticalSection(rd)
    }
}
impl Drop for CriticalSection {
    fn drop(&mut self) {
        unsafe {
            (*(self.0 as *const core::sync::atomic::AtomicBool)).store(false, core::sync::atomic::Ordering::Release)
        }
    }
}

/// `void TableView::do_sync()`
#[export_name = "_ZN5realm9TableView7do_syncEv"]
pub unsafe extern "C-unwind" fn table_view_do_sync(this: *mut u8) {
    let _cs = CriticalSection::enter(fld::<u8>(this, L::TableView_m_race_detector));
    vclear(tv_versions(this));
    let kv = tv_keys(this);

    let cs = tv_collection_source(this);
    if !cs.is_null() {
        vclear(kv);
        let size: unsafe extern "C-unwind" fn(*const u8) -> usize = vptr_fn(cs, L::ObjList_size_VSLOT);
        let sz = size(cs);
        for i in 0..sz {
            let cs = tv_collection_source(this);
            let get_key: unsafe extern "C-unwind" fn(*const u8, usize) -> i64 = vptr_fn(cs, L::ObjList_get_key_VSLOT);
            let k = get_key(cs, i);
            keys_push(kv, k);
        }
    }
    else if tv_src_col(this) != NULL_COL {
        vclear(kv);
        if const_table_ref_bool(tv_table(this)) && obj_is_valid(tv_linked_obj(this)) {
            let t = const_table_ref_arrow(tv_table(this));
            let src_col = tv_src_col(this);
            // return empty result, if column has been removed
            if table_valid_column(t, src_col) {
                let backlink_col = table_get_opposite_column(const_table_ref_arrow(tv_table(this)), tv_src_col(this));
                let mut backlinks = LocalVec::new();
                obj_get_all_backlinks(backlinks.ptr(), tv_linked_obj(this), backlink_col);
                let mut p = vbegin(backlinks.ptr());
                let e = vend(backlinks.ptr());
                while p != e {
                    keys_push(kv, *(p as *const i64));
                    p = p.add(8);
                }
            }
        }
    }
    else {
        let q = tv_query(this);
        const_table_ref_check(fld::<TableRefRepr>(q, L::Query_m_table));

        // valid query, so clear earlier results and reexecute it.
        if *tv_attached(this) != 0 {
            vclear(kv);
        }
        else {
            *tv_attached(this) = 1;
        }

        let view = *fld::<*mut u8>(q, L::Query_m_view);
        if !view.is_null() {
            let sync: unsafe extern "C-unwind" fn(*const u8) = vptr_fn(view, L::ObjList_sync_if_needed_VSLOT);
            sync(view);
        }
        let mut limit = *fld::<usize>(this, L::TableView_m_limit);
        let o = tv_ordering(this);
        if !ordering_is_empty(o) {
            let d = ordering_at(o, 0);
            let get_type: unsafe extern "C-unwind" fn(*const u8) -> i32 = vptr_fn(d, L::BaseDescriptor_get_type_VSLOT);
            if get_type(d) == L::DescriptorType_Limit {
                let l = *fld::<usize>(ordering_at(o, 0), L::LimitDescriptor_m_limit);
                if l < limit {
                    limit = l;
                }
            }
        }
        let mut st = [0u64; L::QueryStateFindAllVec_SIZE / 8];
        let s: *mut u8 = st.as_mut_ptr().cast();
        *(s as *mut *const u8) = QUERY_STATE_FIND_ALL_VEC_VTABLE.as_ptr().add(2).cast();
        *fld::<i64>(s, L::QueryStateFindFirst_m_minmax_key) = -1;
        *fld::<usize>(s, L::QueryStateFindFirst_m_limit) = limit;
        *fld::<*mut u8>(s, L::QueryStateFindAllVec_m_keys) = kv;
        query_do_find_all(q, s);
    }

    table_view_apply_descriptors(this, tv_ordering(this));
    table_view_get_dependencies(this, tv_versions(this));
}

// ---- descriptors ----

/// The `Sorter` returned by `BaseDescriptor::sorter()`, destroyed as the C++
/// inlines `~Sorter()`: the column caches, then the sort columns (a key
/// PathElement's string, then `translated_keys`), each buffer after its
/// elements.
struct SorterObj([u64; L::Sorter_SIZE / 8], bool);
impl SorterObj {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for SorterObj {
    fn drop(&mut self) {
        if !self.1 {
            return;
        }
        unsafe {
            let s = self.ptr();
            let cache = s.add(L::Sorter_m_cache);
            let mut p = vbegin(cache);
            while p != vend(cache) {
                vfree(p);
                p = p.add(L::StdVector_SIZE);
            }
            vfree(cache);
            let cols = s.add(L::Sorter_m_columns);
            let mut p = vbegin(cols);
            while p != vend(cols) {
                let pe = p.add(L::SortColumn_col_key + L::ExtendedColumnKey_m_index);
                if *(pe.add(L::PathElement_m_type) as *const i32) == L::PathElement_Type_key {
                    crate::unicode::std_string_dispose(pe);
                }
                vfree(p.add(L::SortColumn_translated_keys));
                p = p.add(L::SortColumn_SIZE);
            }
            vfree(cols);
        }
    }
}

/// `BaseDescriptor::IndexPairs` local to apply_descriptors().
struct IndexPairs([u64; 3]);
impl IndexPairs {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for IndexPairs {
    fn drop(&mut self) {
        unsafe { vfree(self.ptr()) }
    }
}

const IP: usize = L::IndexPair_SIZE;

/// `index_pairs.emplace_back(key, t)`: `IndexPair{key, t}` writes the key,
/// the index and the `Mixed` type word (0); relocation copies whole elements.
unsafe fn index_pairs_emplace(v: *mut u8, key: i64, t: usize) {
    let write = |p: *mut u8| {
        *(p.add(L::IndexPair_key_for_object) as *mut i64) = key;
        *(p.add(L::IndexPair_index_in_view) as *mut usize) = t;
        *(p.add(L::IndexPair_cached_value + L::Mixed_m_type) as *mut u32) = 0;
    };
    let e = vend(v);
    if e != vcap(v) {
        write(e);
        *(v.add(8) as *mut *mut u8) = e.add(IP);
        return;
    }
    let b = vbegin(v);
    let n = (e as usize - b as usize) / IP;
    let len = grow_len(n, (isize::MAX as usize) / IP);
    let nb = operator_new(len * IP);
    write(nb.add(n * IP));
    if n > 0 {
        core::ptr::copy_nonoverlapping(b, nb, n * IP);
    }
    if !b.is_null() {
        operator_delete(b, vcap(v) as usize - b as usize);
    }
    vset(v, nb, nb.add((n + 1) * IP), nb.add(len * IP));
}

/// `index_pairs.reserve(n)`
unsafe fn index_pairs_reserve(v: *mut u8, n: usize) {
    if n > (isize::MAX as usize) / IP {
        throw_length_error(b"vector::reserve\0");
    }
    let b = vbegin(v);
    let cap = (vcap(v) as usize - b as usize) / IP;
    if cap >= n {
        return;
    }
    let size = vend(v) as usize - b as usize;
    let nb = operator_new(n * IP);
    if size > 0 {
        core::ptr::copy_nonoverlapping(b, nb, size);
    }
    if !b.is_null() {
        operator_delete(b, vcap(v) as usize - b as usize);
    }
    vset(v, nb, nb.add(size), nb.add(n * IP));
}

/// `void TableView::apply_descriptors(const DescriptorOrdering&)`
#[export_name = "_ZN5realm9TableView17apply_descriptorsERKNS_18DescriptorOrderingE"]
pub unsafe extern "C-unwind" fn table_view_apply_descriptors(this: *mut u8, ordering: *const u8) {
    if ordering_is_empty(ordering) {
        return;
    }
    let mut sz = tv_size(this);
    if sz == 0 {
        return;
    }

    let mut detached_ref_count = 0usize;
    let mut index_pairs = IndexPairs([0; 3]);
    let ip = index_pairs.ptr();
    let mut using_indexpairs = false;
    let kv = tv_keys(this);

    let apply_indexpairs = |detached_ref_count: usize| {
        vclear(kv);
        let mut p = vbegin(ip);
        while p != vend(ip) {
            keys_push(kv, *(p.add(L::IndexPair_key_for_object) as *const i64));
            p = p.add(IP);
        }
        for _ in 0..detached_ref_count {
            keys_push(kv, NULL_KEY);
        }
    };

    let num_descriptors = ordering_size(ordering) as i32;
    let mut desc_ndx = 0i32;
    while desc_ndx < num_descriptors {
        let base_descr = ordering_at(ordering, desc_ndx as usize);
        let next = if desc_ndx + 1 < num_descriptors { ordering_at(ordering, (desc_ndx + 1) as usize) } else { core::ptr::null() };

        let need_indexpair: unsafe extern "C-unwind" fn(*const u8) -> bool =
            vptr_fn(base_descr, L::BaseDescriptor_need_indexpair_VSLOT);
        if need_indexpair(base_descr) {
            if !using_indexpairs {
                // use_indexpairs: always put any detached refs at the end of the sort
                index_pairs_reserve(ip, sz);
                vclear(ip);
                for t in 0..sz {
                    let key = tv_key(this, t);
                    if tv_table_is_valid(this, key) {
                        index_pairs_emplace(ip, key, t);
                    }
                    else {
                        detached_ref_count += 1;
                    }
                }
                using_indexpairs = true;
            }

            let sorter_fn: unsafe extern "C-unwind" fn(*mut u8, *const u8, *const u8, *const u8) -> *mut u8 =
                vptr_fn(base_descr, L::BaseDescriptor_sorter_VSLOT);
            let mut predicate = SorterObj([0; L::Sorter_SIZE / 8], false);
            let table = const_table_ref_deref(tv_table(this));
            sorter_fn(predicate.ptr(), base_descr, table, ip);
            predicate.1 = true;

            // For the first column, cache all the payload of fields of the view in a std::vector<Mixed>
            sorter_cache_first_column(predicate.ptr(), ip);

            let execute: unsafe extern "C-unwind" fn(*const u8, *mut u8, *const u8, *const u8) =
                vptr_fn(base_descr, L::BaseDescriptor_execute_indexpairs_VSLOT);
            execute(base_descr, ip, predicate.ptr(), next);
        }
        else {
            if using_indexpairs {
                apply_indexpairs(detached_ref_count);
                using_indexpairs = false;
            }
            let execute: unsafe extern "C-unwind" fn(*const u8, *const u8, *mut u8, *const u8) =
                vptr_fn(base_descr, L::BaseDescriptor_execute_keyvalues_VSLOT);
            let table = const_table_ref_deref(tv_table(this));
            execute(base_descr, table, kv, next);
            sz = tv_size(this);
        }
        desc_ndx += 1;
    }
    // Apply the results
    if using_indexpairs {
        apply_indexpairs(detached_ref_count);
    }
}

extern "C-unwind" {
    #[link_name = "_ZN5realm14BaseDescriptor6Sorter18cache_first_columnERNS0_10IndexPairsE"]
    fn sorter_cache_first_column(s: *mut u8, v: *mut u8);
}

/// `void TableView::apply_descriptor_ordering(const DescriptorOrdering&)`
#[export_name = "_ZN5realm9TableView25apply_descriptor_orderingERKNS_18DescriptorOrderingE"]
pub unsafe extern "C-unwind" fn table_view_apply_descriptor_ordering(this: *mut u8, new_ordering: *const u8) {
    ordering_assign(tv_ordering(this), new_ordering);
    ordering_collect_dependencies(tv_ordering(this), (*tv_table(this)).m_table);
    table_view_do_sync(this);
}

/// A by-value descriptor argument: destroyed after the call, also on unwind.
struct DescTemp<const W: usize>([u64; W], unsafe extern "C" fn(*mut u8));
impl<const W: usize> DescTemp<W> {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl<const W: usize> Drop for DescTemp<W> {
    fn drop(&mut self) {
        unsafe { (self.1)(self.0.as_mut_ptr().cast()) }
    }
}

/// `void TableView::sort(SortDescriptor)`
#[export_name = "_ZN5realm9TableView4sortENS_14SortDescriptorE"]
pub unsafe extern "C-unwind" fn table_view_sort(this: *mut u8, order: *mut u8) {
    // SortDescriptor declares its destructor, so std::move(order) copies.
    let mut tmp = core::mem::MaybeUninit::<[u64; L::SortDescriptor_SIZE / 8]>::uninit();
    sort_descriptor_copy(tmp.as_mut_ptr().cast(), order);
    {
        let mut arg = DescTemp(tmp.assume_init(), sort_descriptor_d1);
        ordering_append_sort(tv_ordering(this), arg.ptr(), L::SortDescriptor_MergeMode_prepend);
    }
    ordering_collect_dependencies(tv_ordering(this), (*tv_table(this)).m_table);
    table_view_apply_descriptors(this, tv_ordering(this));
}

/// `std::vector<std::vector<ExtendedColumnKey>>{{column}}`: a one-column
/// key path. The initializer lists are mirrored: the inner vector is built
/// from a temporary `ExtendedColumnKey`, then copied into the outer one.
struct ColumnPath {
    outer: [u64; 3],
    inner: [u64; 3],
}
impl ColumnPath {
    unsafe fn new(col: i64) -> Self {
        let mut cp = ColumnPath { outer: [0; 3], inner: [0; 3] };
        let inner: *mut u8 = cp.inner.as_mut_ptr().cast();
        let e = operator_new(L::ExtendedColumnKey_SIZE);
        write_eck(e, col);
        vset(inner, e, e.add(L::ExtendedColumnKey_SIZE), e.add(L::ExtendedColumnKey_SIZE));
        let outer: *mut u8 = cp.outer.as_mut_ptr().cast();
        let o = operator_new(L::StdVector_SIZE);
        vset(outer, o, o, o.add(L::StdVector_SIZE));
        let e2 = operator_new(L::ExtendedColumnKey_SIZE);
        write_eck(e2, col);
        vset(o, e2, e2.add(L::ExtendedColumnKey_SIZE), e2.add(L::ExtendedColumnKey_SIZE));
        vset(outer, o, o.add(L::StdVector_SIZE), o.add(L::StdVector_SIZE));
        cp
    }
    fn outer(&mut self) -> *mut u8 {
        self.outer.as_mut_ptr().cast()
    }
}
impl Drop for ColumnPath {
    fn drop(&mut self) {
        unsafe {
            vec_vec_eck_d1(self.outer.as_mut_ptr().cast());
            vec_eck_d1(self.inner.as_mut_ptr().cast());
        }
    }
}

/// `ExtendedColumnKey(ColKey)`: the PathElement is `all` (int_val -1).
unsafe fn write_eck(p: *mut u8, col: i64) {
    *(p.add(L::ExtendedColumnKey_m_colkey) as *mut i64) = col;
    let pe = p.add(L::ExtendedColumnKey_m_index);
    *(pe.add(L::PathElement_int_val) as *mut i64) = -1;
    *(pe.add(L::PathElement_m_type) as *mut i32) = L::PathElement_Type_all;
}

/// `void TableView::sort(ColKey, bool)`: `sort(SortDescriptor({{column}}, {ascending}))`.
#[export_name = "_ZN5realm9TableView4sortENS_6ColKeyEb"]
pub unsafe extern "C-unwind" fn table_view_sort_col(this: *mut u8, column: i64, ascending: i32) {
    with_sort_descriptor_col(column, ascending as u8 & 1 != 0, |sd| table_view_sort(this, sd));
}

/// Builds `SortDescriptor({{column}}, {ascending})` (by-value arguments
/// included), runs `f` on it, then destroys the descriptor and the
/// arguments in the oracle's order.
pub(crate) unsafe fn with_sort_descriptor_col(column: i64, ascending: bool, f: impl FnOnce(*mut u8)) {
    // Arguments are built right to left: std::vector<bool>{ascending} (one
    // word) first, then the column path.
    struct BVec([u64; 5]);
    impl Drop for BVec {
        fn drop(&mut self) {
            unsafe { bvector_deallocate(self.0.as_mut_ptr().cast()) }
        }
    }
    let mut asc = BVec([0; 5]);
    let w = operator_new(8) as *mut u64;
    *w = ascending as u64;
    // _Bvector_impl: _M_start {p, offset}, _M_finish {p, offset}, _M_end_of_storage
    asc.0 = [w as u64, 0, w as u64, 1, w.add(1) as u64];
    let mut path = ColumnPath::new(column);
    let mut sd = core::mem::MaybeUninit::<[u64; L::SortDescriptor_SIZE / 8]>::uninit();
    sort_descriptor_ctor(sd.as_mut_ptr().cast(), path.outer(), asc.0.as_mut_ptr().cast());
    let mut sd = DescTemp(sd.assume_init(), sort_descriptor_d1);
    f(sd.ptr());
}

/// `void TableView::distinct(DistinctDescriptor)`
#[export_name = "_ZN5realm9TableView8distinctENS_18DistinctDescriptorE"]
pub unsafe extern "C-unwind" fn table_view_distinct(this: *mut u8, columns: *mut u8) {
    // DistinctDescriptor's implicit move: steal m_column_keys.
    let mut tmp = DescTemp([0u64; L::DistinctDescriptor_SIZE / 8], distinct_descriptor_d1);
    let t = tmp.ptr();
    *(t as *mut *const u8) = DISTINCT_DESCRIPTOR_VTABLE.as_ptr().add(2).cast();
    let src = columns.add(L::ColumnsDescriptor_m_column_keys);
    core::ptr::copy_nonoverlapping(src, t.add(L::ColumnsDescriptor_m_column_keys), L::StdVector_SIZE);
    core::ptr::write_bytes(src, 0, L::StdVector_SIZE);
    ordering_append_distinct(tv_ordering(this), t);
    drop(tmp);
    ordering_collect_dependencies(tv_ordering(this), (*tv_table(this)).m_table);
    table_view_do_sync(this);
}

/// `void TableView::distinct(ColKey)`: `distinct(DistinctDescriptor({{column}}))`.
#[export_name = "_ZN5realm9TableView8distinctENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn table_view_distinct_col(this: *mut u8, column: i64) {
    let mut path = ColumnPath::new(column);
    // DistinctDescriptor(column_keys) : ColumnsDescriptor(std::move(column_keys))
    let mut moved = [0u64; 3];
    core::ptr::copy_nonoverlapping(path.outer() as *const u64, moved.as_mut_ptr(), 3);
    core::ptr::write_bytes(path.outer(), 0, L::StdVector_SIZE);
    struct VV([u64; 3]);
    impl Drop for VV {
        fn drop(&mut self) {
            unsafe { vec_vec_eck_d1(self.0.as_mut_ptr().cast()) }
        }
    }
    let mut moved = VV(moved);
    let mut dd = core::mem::MaybeUninit::<[u64; L::DistinctDescriptor_SIZE / 8]>::uninit();
    columns_descriptor_ctor(dd.as_mut_ptr().cast(), moved.0.as_mut_ptr().cast());
    let mut dd = DescTemp(dd.assume_init(), distinct_descriptor_d1);
    *(dd.ptr() as *mut *const u8) = DISTINCT_DESCRIPTOR_VTABLE.as_ptr().add(2).cast();
    drop(moved);
    table_view_distinct(this, dd.ptr());
}

/// `void TableView::limit(LimitDescriptor)`
#[export_name = "_ZN5realm9TableView5limitENS_15LimitDescriptorE"]
pub unsafe extern "C-unwind" fn table_view_limit(this: *mut u8, lim: *mut u8) {
    // LimitDescriptor declares its destructor, so std::move(lim) copies.
    let mut tmp = DescTemp([0u64; L::LimitDescriptor_SIZE / 8], limit_descriptor_d1);
    let t = tmp.ptr();
    *(t as *mut *const u8) = LIMIT_DESCRIPTOR_VTABLE.as_ptr().add(2).cast();
    *fld::<usize>(t, L::LimitDescriptor_m_limit) = *fld::<usize>(lim, L::LimitDescriptor_m_limit);
    ordering_append_limit(tv_ordering(this), t);
    drop(tmp);
    table_view_do_sync(this);
}

/// `void TableView::filter(FilterDescriptor)`
#[export_name = "_ZN5realm9TableView6filterENS_16FilterDescriptorE"]
pub unsafe extern "C-unwind" fn table_view_filter(this: *mut u8, filter: *mut u8) {
    // FilterDescriptor declares its destructor, so std::move(filter) copies
    // the std::function (_M_functor, _M_manager, _M_invoker).
    const CLONE_FUNCTOR: i32 = 2;
    let mut tmp = DescTemp([0u64; L::FilterDescriptor_SIZE / 8], filter_descriptor_d1);
    let t = tmp.ptr();
    *(t as *mut *const u8) = FILTER_DESCRIPTOR_VTABLE.as_ptr().add(2).cast();
    let sf = filter.add(L::FilterDescriptor_m_predicate);
    let df = t.add(L::FilterDescriptor_m_predicate);
    let manager = *(sf.add(16) as *const Option<unsafe extern "C-unwind" fn(*mut u8, *const u8, i32) -> bool>);
    if let Some(m) = manager {
        m(df, sf, CLONE_FUNCTOR);
        *(df.add(24) as *mut usize) = *(sf.add(24) as *const usize);
        *(df.add(16) as *mut usize) = *(sf.add(16) as *const usize);
    }
    ordering_append_filter(tv_ordering(this), tmp.ptr());
    drop(tmp);
    table_view_do_sync(this);
}

/// `void TableView::update_query(const Query&)`
#[export_name = "_ZN5realm9TableView12update_queryERKNS_5QueryE"]
pub unsafe extern "C-unwind" fn table_view_update_query(this: *mut u8, q: *const u8) {
    if tv_has_query(this) {
        query_assign(tv_query(this), q);
    }
    else {
        query_copy(tv_query(this), q);
        *fld::<u8>(this, L::TableView_m_query + L::Query_SIZE) = 1;
    }
    table_view_do_sync(this);
}

/// `std::string TableView::get_descriptor_ordering_description() const`
#[export_name = "_ZNK5realm9TableView35get_descriptor_ordering_descriptionB5cxx11Ev"]
pub unsafe extern "C-unwind" fn table_view_get_descriptor_ordering_description(ret: *mut u8, this: *const u8) -> *mut u8 {
    let t = &*tv_table(this);
    ordering_get_description(ret, tv_ordering(this), t.m_table, t.m_instance_version)
}

/// `bool TableView::is_in_table_order() const`
#[export_name = "_ZNK5realm9TableView17is_in_table_orderEv"]
pub unsafe extern "C-unwind" fn table_view_is_in_table_order(this: *const u8) -> bool {
    if !const_table_ref_bool(tv_table(this)) {
        false
    }
    else if !tv_collection_source(this).is_null() {
        false
    }
    else if tv_src_col(this) != NULL_COL {
        false
    }
    else if !tv_has_query(this) {
        false
    }
    else {
        let q = tv_query(this);
        const_table_ref_check(fld::<TableRefRepr>(q, L::Query_m_table));
        (*fld::<*mut u8>(q, L::Query_m_view)).is_null() && !ordering_will_apply_sort(tv_ordering(this))
    }
}

/// `bool TableView::depends_on_deleted_object() const`
#[export_name = "_ZNK5realm9TableView25depends_on_deleted_objectEv"]
pub unsafe extern "C-unwind" fn table_view_depends_on_deleted_object(this: *const u8) -> bool {
    let mut tv = this;
    loop {
        let cs = tv_collection_source(tv);
        if !cs.is_null() {
            let mut obj = [0u64; L::Obj_SIZE / 8];
            let get_owning_obj: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> *mut u8 =
                vptr_fn(cs, L::ObjList_get_owning_obj_VSLOT);
            get_owning_obj(obj.as_mut_ptr().cast(), cs);
            return !obj_is_valid(obj.as_ptr().cast());
        }
        if tv_src_col(tv) != NULL_COL && !obj_is_valid(tv_linked_obj(tv)) {
            return true;
        }
        if !tv_has_query(tv) {
            return false;
        }
        let src = *fld::<*const u8>(tv_query(tv), L::Query_m_source_table_view);
        if src.is_null() {
            return false;
        }
        tv = src;
    }
}

/// `void TableView::clear()`
#[export_name = "_ZN5realm9TableView5clearEv"]
pub unsafe extern "C-unwind" fn table_view_clear(this: *mut u8) {
    const_table_ref_check(tv_table(this));

    // If distinct is applied then removing an object may leave us out of sync
    // if there's another object with the same value in the distinct column
    // as the removed object
    let sync_to_keep = {
        let mut tmp = LocalVec::new();
        table_view_get_dependencies(this, tmp.ptr());
        table_versions_eq(tv_versions(this), tmp.ptr()) && !ordering_will_apply_distinct(tv_ordering(this))
    };

    // Remove all invalid keys (std::remove_if)
    let kv = tv_keys(this);
    let b = vbegin(kv) as *mut i64;
    let n = tv_size(this);
    let mut first = 0usize;
    while first < n && tv_table_is_valid(this, *b.add(first)) {
        first += 1;
    }
    if first < n {
        let mut i = first + 1;
        while i < n {
            if tv_table_is_valid(this, *b.add(i)) {
                *b.add(first) = *b.add(i);
                first += 1;
            }
            i += 1;
        }
    }
    *(kv.add(8) as *mut *mut u8) = b.add(first).cast();

    let parent = table_view_get_target_table(this);
    table_batch_erase_objects(table_ref_deref(&parent), kv); // Throws

    // It is important to not accidentally bring us in sync, if we were
    // not in sync to start with:
    if sync_to_keep {
        let mut tmp = LocalVec::new();
        table_view_get_dependencies(this, tmp.ptr());
        // vector move assignment: take tmp's buffer, free the old one
        let v = tv_versions(this);
        let mut old = LocalVec([0; 3]);
        core::ptr::copy_nonoverlapping(v as *const u64, old.0.as_mut_ptr(), 3);
        core::ptr::copy_nonoverlapping(tmp.0.as_ptr(), v as *mut u64, 3);
        tmp.0 = [0; 3];
        drop(old);
    }
}

/// `void TableView::to_json(std::ostream&, JSONOutputMode) const`
#[export_name = "_ZNK5realm9TableView7to_jsonERSoNS_14JSONOutputModeE"]
pub unsafe extern "C-unwind" fn table_view_to_json(this: *const u8, out: *mut u8, mode: i32) {
    // Represent table as list of objects
    ostream_insert(out, b"[".as_ptr(), 1);
    let row_count = tv_size(this);
    let mut first = true;
    for r in 0..row_count {
        let key = tv_key(this, r);
        if key != NULL_KEY {
            if first {
                first = false;
            }
            else {
                ostream_insert(out, b",".as_ptr(), 1);
            }
            // m_table->get_object(key): ClusterTree::get(key), inlined
            let t = const_table_ref_arrow(tv_table(this));
            let mut st = ClusterState { split_key: 0, mem_addr: core::ptr::null_mut(), mem_ref: 0, index: usize::MAX };
            let root = *(t.add(L::Table_m_clusters + L::ClusterTree_m_root) as *const *const u8);
            cluster_node_get(root, key, &mut st);
            let tr = cluster_tree_get_table_ref(t.add(L::Table_m_clusters));
            let mut obj = [0u64; L::Obj_SIZE / 8];
            obj_ctor(obj.as_mut_ptr().cast(), tr.m_table, tr.m_instance_version, st.mem_addr, st.mem_ref, key, st.index);
            obj_to_json(obj.as_ptr().cast(), out, mode);
        }
    }
    ostream_insert(out, b"]".as_ptr(), 1);
}

// ---- handover constructor ----

/// `TableView::TableView(TableView& src, Transaction* tr, PayloadPolicy)`
#[export_name = "_ZN5realm9TableViewC2ERS0_PNS_11TransactionENS_13PayloadPolicyE"]
pub unsafe extern "C-unwind" fn table_view_ctor_handover(this: *mut u8, src: *mut u8, tr: *mut u8, policy: i32) {
    // Default member initializers; m_source_column_key(src.m_source_column_key).
    core::ptr::write_bytes(this, 0, L::TableView_SIZE);
    *(this as *mut *const u8) = TABLE_VIEW_VTABLE.as_ptr().add(2).cast();
    *fld::<i64>(this, L::TableView_m_source_column_key) = tv_src_col(src);
    let lo = tv_linked_obj(this);
    *(lo.add(16) as *mut i64) = -1;
    *(lo.add(40) as *mut i64) = -1;
    *(lo.add(48) as *mut i64) = -1;
    *(tv_ordering(this) as *mut *const u8) = DESCRIPTOR_ORDERING_VTABLE.as_ptr().add(2).cast();
    *fld::<i64>(this, L::TableView_m_limit) = -1;

    // Every member is constructed: if anything below throws, destroy them all.
    struct Partial(*mut u8);
    impl Drop for Partial {
        fn drop(&mut self) {
            unsafe { table_view_d1(self.0) }
        }
    }
    let guard = Partial(this);

    let mut was_in_sync = table_view_is_in_sync(src);
    if tv_has_query(src) {
        // Built in place: a Query holds a std::string, which must not move.
        let mut q = crate::cxx::CxxObj::<{ L::Query_SIZE / 8 }>::new();
        query_ctor_handover(q.ptr(), tv_query(src), tr, policy);
        q.constructed(|p| unsafe { query_d1(p) });
        if tv_has_query(this) {
            query_move_assign(tv_query(this), q.ptr());
        }
        else {
            query_move(tv_query(this), q.ptr());
            *fld::<u8>(this, L::TableView_m_query + L::Query_SIZE) = 1;
        }
    }
    let st = &*tv_table(src);
    let t = tr_import_table(tr, st.m_table, st.m_instance_version);
    *(tv_table(this) as *mut TableRefRepr) = t;

    if policy == L::PayloadPolicy_Stay {
        was_in_sync = false;
    }

    let g = table_get_parent_group(const_table_ref_arrow(tv_table(src)));
    let src_tr = dynamic_cast(g, &raw const TI_GROUP, &raw const TI_TRANSACTION, 0);
    if *fld::<u64>(src_tr, L::Transaction_read_lock_version) != *fld::<u64>(tr, L::Transaction_read_lock_version) {
        was_in_sync = false;
    }

    let st = &*tv_table(src);
    let t = tr_import_table(tr, st.m_table, st.m_instance_version);
    *(tv_table(this) as *mut TableRefRepr) = t;
    let mut cs: *mut u8 = core::ptr::null_mut();
    tr_import_obj_list(&mut cs, tr, fld::<*mut u8>(src, L::TableView_m_collection_source));
    let slot = fld::<*mut u8>(this, L::TableView_m_collection_source);
    let old = *slot;
    *slot = cs;
    if !old.is_null() {
        let d0: unsafe extern "C-unwind" fn(*mut u8) = vptr_fn(old, 8);
        d0(old);
    }
    if tv_src_col(src) != NULL_COL {
        let mut obj = [0u64; L::Obj_SIZE / 8];
        tr_import_obj(obj.as_mut_ptr().cast(), tr, tv_linked_obj(src));
        // Obj's copy assignment: 61 bytes of members, not the tail padding.
        core::ptr::copy_nonoverlapping(obj.as_ptr() as *const u8, tv_linked_obj(this), 61);
    }

    if was_in_sync {
        table_view_get_dependencies(this, tv_versions(this));
    }

    // don't use methods which throw after this point...or m_table_view_key_values will leak
    let skv = tv_keys(src);
    let dkv = tv_keys(this);
    if policy == L::PayloadPolicy_Copy && *tv_attached(src) != 0 {
        // KeyValues copy assignment (the destination is empty)
        let n = vend(skv) as usize - vbegin(skv) as usize;
        if n > 0 {
            let nb = operator_new(n);
            core::ptr::copy_nonoverlapping(vbegin(skv), nb, n);
            vset(dkv, nb, nb.add(n), nb.add(n));
        }
        *tv_attached(this) = *tv_attached(src);
    }
    else if policy == L::PayloadPolicy_Move && *tv_attached(src) != 0 {
        // Requires that 'src' is a writable object
        core::ptr::copy_nonoverlapping(skv as *const u8, dkv, L::StdVector_SIZE);
        core::ptr::write_bytes(skv, 0, L::StdVector_SIZE);
        *tv_attached(this) = *tv_attached(src);
    }
    else {
        *tv_attached(this) = 1;
    }
    if policy == L::PayloadPolicy_Move {
        vclear(tv_versions(src));
    }
    ordering_assign(tv_ordering(this), tv_ordering(src));
    *fld::<usize>(this, L::TableView_m_limit) = *fld::<usize>(src, L::TableView_m_limit);
    core::mem::forget(guard);
}

#[export_name = "_ZN5realm9TableViewC1ERS0_PNS_11TransactionENS_13PayloadPolicyE"]
pub unsafe extern "C-unwind" fn table_view_ctor_handover_c1(this: *mut u8, src: *mut u8, tr: *mut u8, policy: i32) {
    table_view_ctor_handover(this, src, tr, policy)
}

// ---- aggregates ----

/// The loop shared by `aggregate<action, T>()` and `aggregate_count<T>()`:
/// every view entry that is not a detached reference, whose object exists,
/// and (for aggregates) whose value is not null.
unsafe fn for_each_obj(this: *const u8, col: i64, skip_null: bool, mut f: impl FnMut(*const u8, i64)) {
    let mut tv_index = 0usize;
    while tv_index < tv_size(this) {
        let key = tv_key(this, tv_index);
        tv_index += 1;
        // skip detached references:
        if key == NULL_KEY {
            continue;
        }
        let mut obj = [0u64; L::Obj_SIZE / 8];
        let o: *mut u8 = obj.as_mut_ptr().cast();
        tv_try_get_object(o, this, key);
        // aggregation must be robust in the face of stale keys:
        if !obj_is_valid(o) {
            continue;
        }
        if skip_null && obj_is_null(o, col) {
            continue;
        }
        f(o, key);
    }
}

fn mixed_null() -> MixedV {
    MixedV([0; 3])
}
fn mixed_int(v: i64) -> MixedV {
    MixedV([(L::Mixed_TYPE_INT as u32) as u64, v as u64, 0])
}
fn mixed_float(v: f32) -> MixedV {
    if v.to_bits() == NULL_FLOAT_BITS {
        return mixed_null();
    }
    MixedV([(L::Mixed_TYPE_FLOAT) as u64, v.to_bits() as u64, 0])
}
fn mixed_double(v: f64) -> MixedV {
    if v.to_bits() == NULL_DOUBLE_BITS {
        return mixed_null();
    }
    MixedV([L::Mixed_TYPE_DOUBLE as u64, v.to_bits(), 0])
}
fn mixed_timestamp(v: TimestampV) -> MixedV {
    if v.is_null != 0 {
        return mixed_null();
    }
    let w: [u64; 2] = unsafe { core::mem::transmute(v) };
    MixedV([L::Mixed_TYPE_TIMESTAMP as u64, w[0], w[1]])
}
unsafe fn mixed_decimal(v: Dec) -> MixedV {
    if decimal_is_null(&v) {
        return mixed_null();
    }
    MixedV([(L::Mixed_TYPE_DECIMAL + 1) as u64, v.0[0], v.0[1]])
}
#[inline]
fn mixed_type(m: &MixedV) -> u32 {
    m.0[0] as u32
}

fn float_valid(v: f32) -> bool {
    v.to_bits() != NULL_FLOAT_BITS && !v.is_nan()
}
fn double_valid(v: f64) -> bool {
    v.to_bits() != NULL_DOUBLE_BITS && !v.is_nan()
}
unsafe fn decimal_valid(v: &Dec) -> bool {
    !decimal_is_null(v) && !decimal_is_nan(v)
}
unsafe fn mixed_valid(v: &MixedV) -> bool {
    if mixed_type(v) == 0 {
        return false;
    }
    if mixed_type(v) != L::Mixed_TYPE_DECIMAL + 1 {
        return true;
    }
    let d = Dec([v.0[1], v.0[2]]);
    !decimal_is_nan(&d)
}
fn timestamp_lt(a: &TimestampV, b: &TimestampV) -> bool {
    if b.is_null != 0 {
        return false;
    }
    if a.is_null != 0 {
        return true;
    }
    a.seconds < b.seconds || (a.seconds == b.seconds && a.nanos < b.nanos)
}
fn timestamp_gt(a: &TimestampV, b: &TimestampV) -> bool {
    if a.is_null != 0 {
        return false;
    }
    if b.is_null != 0 {
        return true;
    }
    a.seconds > b.seconds || (a.seconds == b.seconds && a.nanos > b.nanos)
}
fn timestamp_eq(a: &TimestampV, b: &TimestampV) -> bool {
    if a.is_null != 0 && b.is_null != 0 {
        return true;
    }
    if (a.is_null != 0) != (b.is_null != 0) {
        return false;
    }
    a.seconds == b.seconds && a.nanos == b.nanos
}

/// Result of `aggregate<action, T>()`: the value and the counters it reports.
struct AggOut {
    result: MixedV,
    non_nulls: usize,
    last_key: i64,
}

/// `Minimum<T>` / `Maximum<T>` over the view: `valid_for_agg(v) && (!m_result
/// || Compare()(v, *m_result))` replaces the result.
unsafe fn minmax<T: Copy>(
    this: *const u8,
    col: i64,
    get: impl Fn(*const u8) -> T,
    valid: impl Fn(&T) -> bool,
    better: impl Fn(&T, &T) -> bool,
    to_mixed: impl Fn(T) -> MixedV,
) -> AggOut {
    let mut cur: Option<T> = None;
    let mut non_nulls = 0usize;
    let mut last_key = NULL_KEY;
    for_each_obj(this, col, true, |o, key| {
        let v = get(o);
        if valid(&v) && cur.as_ref().map_or(true, |c| better(&v, c)) {
            cur = Some(v);
            non_nulls += 1;
            last_key = key;
        }
    });
    let result = match cur {
        Some(v) => to_mixed(v),
        None => mixed_null(),
    };
    AggOut { result, non_nulls, last_key }
}

/// `aggregate<act_Max | act_Min, T>` for the column's type; None where the
/// type has no such aggregate.
unsafe fn aggregate_minmax(this: *const u8, col: i64, ty: i64, nullable_int: bool, max: bool) -> Option<AggOut> {
    let out = match ty {
        L::ColType_Int if nullable_int => minmax(
            this,
            col,
            |o| obj_get_opt_int(o, col),
            |v: &OptI64| v.engaged != 0,
            |a, b| if max { a.value > b.value } else { a.value < b.value },
            |v| mixed_int(v.value),
        ),
        L::ColType_Int => minmax(
            this,
            col,
            |o| obj_get_int(o, col),
            |_| true,
            |a, b| if max { a > b } else { a < b },
            mixed_int,
        ),
        L::ColType_Float => minmax(
            this,
            col,
            |o| obj_get_float(o, col),
            |v| float_valid(*v),
            |a, b| if max { a > b } else { a < b },
            mixed_float,
        ),
        L::ColType_Double => minmax(
            this,
            col,
            |o| obj_get_double(o, col),
            |v| double_valid(*v),
            |a, b| if max { a > b } else { a < b },
            mixed_double,
        ),
        L::ColType_Timestamp => minmax(
            this,
            col,
            |o| obj_get_timestamp(o, col),
            |v| v.is_null == 0,
            |a, b| if max { timestamp_gt(a, b) } else { timestamp_lt(a, b) },
            mixed_timestamp,
        ),
        L::ColType_Decimal => minmax(
            this,
            col,
            |o| obj_get_decimal(o, col),
            |v| decimal_valid(v),
            |a, b| if max { decimal_gt(a, b) } else { decimal_lt(a, b) },
            |v| mixed_decimal(v),
        ),
        L::ColType_Mixed => minmax(
            this,
            col,
            |o| {
                let mut m = MixedV([0; 3]);
                obj_get_mixed(&mut m, o, col);
                m
            },
            |v| mixed_valid(v),
            |a, b| if max { mixed_compare(a, b) > 0 } else { mixed_compare(a, b) < 0 },
            |v| v,
        ),
        _ => return None,
    };
    Some(out)
}

/// `Sum<T>` (`ColumnSumType`: int64, double, Decimal128) or `Average<T>`
/// (double, or Decimal128 for Decimal128 / Mixed) over the view.
unsafe fn aggregate_sum_avg(this: *const u8, col: i64, ty: i64, nullable_int: bool, avg: bool) -> Option<AggOut> {
    let mut count = 0usize;
    let result = match ty {
        L::ColType_Int => {
            let mut isum = 0i64;
            let mut dsum = 0f64;
            for_each_obj(this, col, true, |o, _| {
                let v = if nullable_int {
                    let v = obj_get_opt_int(o, col);
                    if v.engaged == 0 {
                        return;
                    }
                    v.value
                }
                else {
                    obj_get_int(o, col)
                };
                if avg {
                    count += 1;
                    dsum += v as f64;
                }
                else {
                    isum = (isum as u64).wrapping_add(v as u64) as i64;
                    count += 1;
                }
            });
            if avg {
                if count == 0 {
                    mixed_null()
                }
                else {
                    mixed_double(dsum / count as f64)
                }
            }
            else {
                mixed_int(isum)
            }
        }
        L::ColType_Float | L::ColType_Double => {
            let mut dsum = 0f64;
            for_each_obj(this, col, true, |o, _| {
                let v = if ty == L::ColType_Float {
                    let f = obj_get_float(o, col);
                    if !float_valid(f) {
                        return;
                    }
                    f as f64
                }
                else {
                    let d = obj_get_double(o, col);
                    if !double_valid(d) {
                        return;
                    }
                    d
                };
                count += 1;
                dsum += v;
            });
            if avg {
                if count == 0 {
                    mixed_null()
                }
                else {
                    mixed_double(dsum / count as f64)
                }
            }
            else {
                mixed_double(dsum)
            }
        }
        L::ColType_Decimal | L::ColType_Mixed => {
            let mut acc = Dec([0; 2]);
            decimal_ctor(&mut acc);
            for_each_obj(this, col, true, |o, _| {
                if ty == L::ColType_Decimal {
                    let v = obj_get_decimal(o, col);
                    if decimal_valid(&v) {
                        count += 1;
                        decimal_add_assign(&mut acc, v);
                    }
                }
                else {
                    let mut m = MixedV([0; 3]);
                    obj_get_mixed(&mut m, o, col);
                    if mixed_accumulate_numeric_to(&m, &mut acc) {
                        count += 1;
                    }
                }
            });
            if avg {
                if count == 0 {
                    mixed_null()
                }
                else {
                    mixed_decimal(decimal_div(&acc, count))
                }
            }
            else {
                mixed_decimal(acc)
            }
        }
        _ => return None,
    };
    Some(AggOut { result, non_nulls: count, last_key: NULL_KEY })
}

/// `std::optional<Mixed> TableView::aggregate<action>(ColKey, size_t*, ObjKey*) const`,
/// written to `ret` (24-byte Mixed, then the engaged flag).
unsafe fn aggregate(ret: *mut u8, this: *const u8, col: i64, count: *mut usize, return_key: *mut i64, action: u32) {
    let t = const_table_ref_arrow(tv_table(this));
    table_check_column(t, col);
    let engaged = ret.add(L::Mixed_SIZE);
    if col as u64 & L::ColKey_collection_mask != 0 {
        *engaged = 0;
        return;
    }
    let ty = (col >> 16) & 0x3f;
    let nullable_int = ty == L::ColType_Int && table_is_nullable(const_table_ref_arrow(tv_table(this)), col);
    let out = match action {
        ACT_MAX | ACT_MIN => aggregate_minmax(this, col, ty, nullable_int, action == ACT_MAX),
        _ => {
            if ty == L::ColType_Timestamp {
                None
            }
            else {
                aggregate_sum_avg(this, col, ty, nullable_int, action == ACT_AVERAGE)
            }
        }
    };
    match out {
        None => *engaged = 0,
        Some(out) => {
            if !count.is_null() {
                *count = out.non_nulls;
            }
            if (action == ACT_MAX || action == ACT_MIN) && !return_key.is_null() {
                *return_key = out.last_key;
            }
            (ret as *mut MixedV).write(out.result);
            *engaged = 1;
        }
    }
}

/// `util::Optional<Mixed> TableView::min(ColKey, ObjKey*) const`
#[export_name = "_ZNK5realm9TableView3minENS_6ColKeyEPNS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn table_view_min(ret: *mut u8, this: *const u8, col: i64, return_key: *mut i64) -> *mut u8 {
    aggregate(ret, this, col, core::ptr::null_mut(), return_key, ACT_MIN);
    ret
}

/// `util::Optional<Mixed> TableView::max(ColKey, ObjKey*) const`
#[export_name = "_ZNK5realm9TableView3maxENS_6ColKeyEPNS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn table_view_max(ret: *mut u8, this: *const u8, col: i64, return_key: *mut i64) -> *mut u8 {
    aggregate(ret, this, col, core::ptr::null_mut(), return_key, ACT_MAX);
    ret
}

/// `util::Optional<Mixed> TableView::sum(ColKey) const`
#[export_name = "_ZNK5realm9TableView3sumENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn table_view_sum(ret: *mut u8, this: *const u8, col: i64) -> *mut u8 {
    aggregate(ret, this, col, core::ptr::null_mut(), core::ptr::null_mut(), ACT_SUM);
    ret
}

/// `util::Optional<Mixed> TableView::avg(ColKey, size_t*) const`
#[export_name = "_ZNK5realm9TableView3avgENS_6ColKeyEPm"]
pub unsafe extern "C-unwind" fn table_view_avg(ret: *mut u8, this: *const u8, col: i64, value_count: *mut usize) -> *mut u8 {
    aggregate(ret, this, col, value_count, core::ptr::null_mut(), ACT_AVERAGE);
    ret
}

/// `aggregate_count<T>(col, target)`: matches among the valid objects.
unsafe fn aggregate_count(this: *const u8, col: i64, mut eq: impl FnMut(*const u8) -> bool) -> usize {
    if tv_size(this) == 0 {
        return 0;
    }
    let mut cnt = 0usize;
    for_each_obj(this, col, false, |o, _| {
        if eq(o) {
            cnt += 1;
        }
    });
    cnt
}

/// `size_t TableView::count_int(ColKey, int64_t) const`
#[export_name = "_ZNK5realm9TableView9count_intENS_6ColKeyEl"]
pub unsafe extern "C-unwind" fn table_view_count_int(this: *const u8, col: i64, target: i64) -> usize {
    if table_is_nullable(const_table_ref_arrow(tv_table(this)), col) {
        aggregate_count(this, col, |o| {
            let v = obj_get_opt_int(o, col);
            v.engaged != 0 && v.value == target
        })
    }
    else {
        aggregate_count(this, col, |o| obj_get_int(o, col) == target)
    }
}

/// `size_t TableView::count_float(ColKey, float) const`
#[export_name = "_ZNK5realm9TableView11count_floatENS_6ColKeyEf"]
pub unsafe extern "C-unwind" fn table_view_count_float(this: *const u8, col: i64, target: f32) -> usize {
    aggregate_count(this, col, |o| obj_get_float(o, col) == target)
}

/// `size_t TableView::count_double(ColKey, double) const`
#[export_name = "_ZNK5realm9TableView12count_doubleENS_6ColKeyEd"]
pub unsafe extern "C-unwind" fn table_view_count_double(this: *const u8, col: i64, target: f64) -> usize {
    aggregate_count(this, col, |o| obj_get_double(o, col) == target)
}

/// `size_t TableView::count_timestamp(ColKey, Timestamp) const`
#[export_name = "_ZNK5realm9TableView15count_timestampENS_6ColKeyENS_9TimestampE"]
pub unsafe extern "C-unwind" fn table_view_count_timestamp(this: *const u8, col: i64, target: TimestampV) -> usize {
    aggregate_count(this, col, |o| timestamp_eq(&obj_get_timestamp(o, col), &target))
}

/// `size_t TableView::count_decimal(ColKey, Decimal128) const`
#[export_name = "_ZNK5realm9TableView13count_decimalENS_6ColKeyENS_10Decimal128E"]
pub unsafe extern "C-unwind" fn table_view_count_decimal(this: *const u8, col: i64, target: Dec) -> usize {
    aggregate_count(this, col, |o| decimal_eq(&obj_get_decimal(o, col), &target))
}

/// `size_t TableView::count_mixed(ColKey, Mixed) const`
#[export_name = "_ZNK5realm9TableView11count_mixedENS_6ColKeyENS_5MixedE"]
pub unsafe extern "C-unwind" fn table_view_count_mixed(this: *const u8, col: i64, target: MixedV) -> usize {
    aggregate_count(this, col, |o| {
        let mut m = MixedV([0; 3]);
        obj_get_mixed(&mut m, o, col);
        mixed_compare(&m, &target) == 0
    })
}

// ---- QueryStateFindAll<std::vector<ObjKey>> ----

#[export_name = "_ZN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEED1Ev"]
pub extern "C" fn query_state_find_all_vec_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEED2Ev"]
pub extern "C" fn query_state_find_all_vec_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEED0Ev"]
pub unsafe extern "C" fn query_state_find_all_vec_d0(this: *mut u8) {
    operator_delete(this, L::QueryStateFindAllVec_SIZE);
}

// ---- RTTI and vtables ----

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

extern "C" {
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm7ObjListE"]
    static TI_OBJ_LIST: u8;
    #[link_name = "_ZTIN5realm14QueryStateBaseE"]
    static TI_QUERY_STATE_BASE: u8;
    #[link_name = "_ZNK5realm7ObjList7matchesERKS0_"]
    fn obj_list_matches();
    #[link_name = "_ZNK5realm7ObjList14get_owning_objEv"]
    fn obj_list_get_owning_obj();
    #[link_name = "_ZNK5realm7ObjList18get_owning_col_keyEv"]
    fn obj_list_get_owning_col_key();
    #[link_name = "_ZN5realm9TableViewD0Ev"]
    fn table_view_d0();
    #[link_name = "_ZN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEE5matchEmNS_5MixedE"]
    fn query_state_find_all_vec_match_mixed();
    #[link_name = "_ZN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEE5matchEm"]
    fn query_state_find_all_vec_match();
    #[link_name = "_ZN5realm14QueryStateBase13match_patternEmm"]
    fn query_state_base_match_pattern();
    #[link_name = "_ZN5realm14QueryStateBase7dyncastEv"]
    fn query_state_base_dyncast();
}

#[export_name = "_ZTSN5realm9TableViewE"]
pub static TS_TABLE_VIEW: [u8; 19] = *b"N5realm9TableViewE\0";

#[export_name = "_ZTIN5realm9TableViewE"]
pub static TI_TABLE_VIEW: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_TABLE_VIEW.as_ptr()),
    Slot(&raw const TI_OBJ_LIST),
];

/// Layout copied from table_view.o: offset-to-top, typeinfo, D1, D0, size,
/// get_target_table, get_key, get_object, sync_if_needed, get_dependencies,
/// is_in_sync, clone_obj_list, then ObjList's matches, get_owning_obj,
/// get_owning_col_key.
#[export_name = "_ZTVN5realm9TableViewE"]
pub static TABLE_VIEW_VTABLE: [Slot; 15] = [
    Slot(core::ptr::null()),
    Slot(TI_TABLE_VIEW.as_ptr().cast()),
    Slot(table_view_d1 as *const u8),
    Slot(table_view_d0 as *const u8),
    Slot(table_view_size as *const u8),
    Slot(table_view_get_target_table as *const u8),
    Slot(table_view_get_key as *const u8),
    Slot(table_view_get_object as *const u8),
    Slot(table_view_sync_if_needed as *const u8),
    Slot(table_view_get_dependencies as *const u8),
    Slot(table_view_is_in_sync as *const u8),
    Slot(table_view_clone_obj_list as *const u8),
    Slot(obj_list_matches as *const u8),
    Slot(obj_list_get_owning_obj as *const u8),
    Slot(obj_list_get_owning_col_key as *const u8),
];

#[export_name = "_ZTSN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEEE"]
pub static TS_QUERY_STATE_FIND_ALL_VEC: [u8; 59] = *b"N5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEEE\0";

#[export_name = "_ZTIN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEEE"]
pub static TI_QUERY_STATE_FIND_ALL_VEC: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_QUERY_STATE_FIND_ALL_VEC.as_ptr()),
    Slot(&raw const TI_QUERY_STATE_BASE),
];

/// Slots: D1, D0, match(size_t, Mixed), match(size_t), match_pattern, dyncast.
#[export_name = "_ZTVN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEEE"]
pub static QUERY_STATE_FIND_ALL_VEC_VTABLE: [Slot; 8] = [
    Slot(core::ptr::null()),
    Slot(TI_QUERY_STATE_FIND_ALL_VEC.as_ptr().cast()),
    Slot(query_state_find_all_vec_d1 as *const u8),
    Slot(query_state_find_all_vec_d0 as *const u8),
    Slot(query_state_find_all_vec_match_mixed as *const u8),
    Slot(query_state_find_all_vec_match as *const u8),
    Slot(query_state_base_match_pattern as *const u8),
    Slot(query_state_base_dyncast as *const u8),
];

const _: () = {
    assert!(L::ObjList_size_VSLOT == 16);
    assert!(L::BaseDescriptor_get_type_VSLOT == 48);
    assert!(L::QueryStateFindAllVec_SIZE == 64);
};
