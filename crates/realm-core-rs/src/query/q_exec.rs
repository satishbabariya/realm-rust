//! `query.cpp`, part 3: running a `Query` — `init`, the node scheduler
//! (`find_best_node` / `aggregate_internal`), `find`, `find_all`, `count`,
//! the aggregates, the descriptions and the table-version bookkeeping.
//!
//! The logging calls mirror the C++ exactly: the description is only built
//! when the query category logs at debug, the `limit = 0` and
//! "no condition" lines go through `log()` (which checks the level itself).

use crate::table::Table;
use super::catch::{catch_exception, exception_what};
use super::inline::{rd, table_view_from_query, vslot, wr, TvRet};
use super::q::*;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::cluster_tree::Step;
use crate::db::{logger_log, logger_log_cat, p_bytes, p_int, p_string, p_uint, would_log, LEVEL_DEBUG, Printable};
use crate::obj::{self, Obj};
use crate::query_engine::{gather_children, set_cluster, v_collect_dependencies, v_describe_expression, CxxVec, LocalVec, NPOS, PN_CHILD, PN_CHILDREN, PN_DD, PN_DT};
use crate::serializer::{s_append, s_assign, s_bytes, s_len, s_move_assign, s_prepend};
use crate::table::aggregates::{self as agg, AggLeaf, Extreme};
use crate::types::OptMixed;
use crate::table_ref::{const_table_ref_check, const_table_ref_deref, table_ref_arrow};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::mem::MaybeUninit;
use crate::cluster_tree::iterator::TreeIterator;
use crate::sort_descriptor::ordering_at;
use crate::table::columns::get_parent_group as table_get_parent_group;
use crate::table::{TableVersion, TableVersions};
use crate::table_view::{DescriptorOrdering, TableView};
use crate::transaction::group_get_table;

extern "C" {
    #[link_name = "_ZNSt6chrono3_V212steady_clock3nowEv"]
    fn steady_clock_now() -> i64;
}

extern "C-unwind" {
    #[link_name = "_ZNK5realm9BPlusTreeIlE3getEm"]
    fn int_column_get(this: *const u8, ndx: usize) -> i64;
    #[link_name = "_ZN5realm9Allocator19get_content_versionEv"]
    fn allocator_get_content_version(alloc: *const u8) -> u64;
}

const QS_KEY_OFFSET: usize = 16;
const QS_KEY_VALUES: usize = 24;
const QS_MATCH_COUNT: usize = 32;
const QS_LIMIT: usize = 40;
const VS_QS_MATCH_MIXED: usize = L::QueryStateBase_match_mixed_VSLOT;
const VS_INDEX_BASED_KEYS: usize = L::ParentNode_index_based_keys_VSLOT;
const VS_AGGREGATE_LOCAL: usize = L::ParentNode_aggregate_local_VSLOT;
const VS_VALIDATE: usize = L::ParentNode_validate_VSLOT;
const VS_OL_SIZE: usize = L::ObjList_size_VSLOT;
const VS_OL_GET_KEY: usize = L::ObjList_get_key_VSLOT;
const VS_OL_GET_OBJECT: usize = L::ObjList_get_key_VSLOT + 8;
const VS_OL_SYNC_IF_NEEDED: usize = L::ObjList_sync_if_needed_VSLOT;
const VS_OL_GET_DEPENDENCIES: usize = L::ObjList_sync_if_needed_VSLOT + 8;
const _: () = assert!(VS_OL_GET_OBJECT == 40 && VS_OL_GET_DEPENDENCIES == 56 && VS_QS_MATCH_MIXED == 16);
const TABLE_CLUSTERS: usize = L::Table_m_clusters;
const CLUSTER_TREE_SIZE: usize = 40;
const CLUSTER_KEYS: usize = L::ClusterNode_m_keys;
const CLUSTER_OFFSET: usize = 0xb8;
const NULL_KEY: i64 = -1;
const DESCRIPTOR_TYPE_LIMIT: i32 = 2;
const LIMIT_DESCRIPTOR_LIMIT: usize = 8;
const MIXED_NULL: Mixed = Mixed { m_type: 0, _pad: 0, w: [0, 0] };

#[inline]
fn cat_query() -> *const u8 {
    (&raw const crate::logger::CAT_QUERY).cast()
}

/// A local `std::string`, always constructed, destroyed on scope exit.
/// A `std::string` return slot on the stack. Like a C++ temporary, it is
/// destroyed only once the call that constructs it has returned: a throwing
/// callee has already destroyed its (NRVO) result, so call `arm()` right
/// after the constructing call.
struct Str([u64; 4], bool);
impl Str {
    const fn new() -> Self {
        Str([0; 4], false)
    }
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    fn arm(&mut self) {
        self.1 = true;
    }
}
impl Drop for Str {
    fn drop(&mut self) {
        if self.1 {
            // SAFETY: armed only once the constructing call returned a `std::string` here.
            unsafe { std_string_dispose(self.p()) }
        }
    }
}

/// A `std::string` result slot (`ret`) destroyed if the body unwinds.
struct RetString(*mut u8);
impl Drop for RetString {
    fn drop(&mut self) {
        // SAFETY: `self.0` is the `std::string` result constructed so far.
        unsafe { std_string_dispose(self.0) }
    }
}

// --- ParentNode / ObjList / QueryStateBase calls -------------------------------

#[inline]
/// # Safety
/// `pn` points to a live `ParentNode`.
unsafe fn children(pn: *mut u8) -> *mut CxxVec<8> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        pn.add(PN_CHILDREN) as *mut CxxVec<8>
    }
}
#[inline]
/// # Safety
/// `pn` points to a live `ParentNode` with more than `i` children.
unsafe fn child(pn: *mut u8, i: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *((*children(pn)).begin as *const *mut u8).add(i)
    }
}
/// `ParentNode::cost()`: `8 * 64 / m_dD + m_dT`.
#[inline]
///
/// # Safety
/// `n` points to a live `ParentNode`.
unsafe fn cost(n: *const u8) -> f64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        512.0 / rd::<f64>(n, PN_DD) + rd::<f64>(n, PN_DT)
    }
}
/// # Safety
/// `n` points to a live `ParentNode`.
unsafe fn index_based_keys(n: *mut u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8) -> *const u8 = core::mem::transmute(vslot(n, VS_INDEX_BASED_KEYS));
        f(n)
    }
}
/// # Safety
/// `n` points to a live, initialized `ParentNode` with its cluster set; `st` to a live `QueryStateBase`; `source` is null or a live `ArrayPayload`; `start..end` is within the leaf.
unsafe fn aggregate_local(n: *mut u8, st: *mut u8, start: usize, end: usize, local_limit: usize, source: *mut u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize, usize, usize, *mut u8) -> usize =
            core::mem::transmute(vslot(n, VS_AGGREGATE_LOCAL));
        f(n, st, start, end, local_limit, source)
    }
}
/// `m_children[best] = m_children.back(); m_children.pop_back();`
///
/// # Safety
/// `pn` points to a live `ParentNode` with more than `best` children.
unsafe fn remove_child(pn: *mut u8, best: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = &mut *children(pn);
        let last = (v.end as *mut *mut u8).sub(1);
        *(v.begin as *mut *mut u8).add(best) = *last;
        v.end = last.cast();
    }
}

/// `IndexEvaluator::size()`
///
/// # Safety
/// `ie` points to a live `IndexEvaluator`.
unsafe fn ie_size(ie: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mk: *const CxxVec<8> = rd(ie, crate::query_engine::IE_MATCHING_KEYS);
        if !mk.is_null() {
            return (*mk).len();
        }
        rd::<usize>(ie, crate::query_engine::IE_RESULTS_END) - rd::<usize>(ie, crate::query_engine::IE_RESULTS_START)
    }
}
/// `IndexEvaluator::get(ndx)`
///
/// # Safety
/// `ie` points to a live `IndexEvaluator`; `ndx` is less than its size.
unsafe fn ie_get(ie: *const u8, ndx: usize) -> i64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let ndx = ndx + rd::<usize>(ie, crate::query_engine::IE_RESULTS_START);
        let mk: *const CxxVec<8> = rd(ie, crate::query_engine::IE_MATCHING_KEYS);
        if !mk.is_null() {
            return *((*mk).at(ndx) as *const i64);
        }
        let matches: *const u8 = rd(ie, crate::query_engine::IE_MATCHES);
        if !matches.is_null() {
            int_column_get(matches, ndx)
        } else if rd::<usize>(ie, crate::query_engine::IE_RESULTS_END) == 1 {
            rd(ie, crate::query_engine::IE_ACTUAL_KEY)
        } else {
            NULL_KEY
        }
    }
}

/// # Safety
/// `v` points to a live `ObjList`.
unsafe fn ol_size(v: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*const u8) -> usize = core::mem::transmute(vslot(v, VS_OL_SIZE));
        f(v)
    }
}
/// # Safety
/// `v` points to a live `ObjList`; `i` is less than its size.
unsafe fn ol_get_key(v: *const u8, i: usize) -> i64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*const u8, usize) -> i64 = core::mem::transmute(vslot(v, VS_OL_GET_KEY));
        f(v, i)
    }
}
/// # Safety
/// `v` points to a live `ObjList`; `i` is less than its size.
unsafe fn ol_get_object(v: *const u8, i: usize) -> Obj {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut o = MaybeUninit::<Obj>::uninit();
        let f: unsafe extern "C-unwind" fn(*mut Obj, *const u8, usize) -> *mut Obj = core::mem::transmute(vslot(v, VS_OL_GET_OBJECT));
        f(o.as_mut_ptr(), v, i);
        o.assume_init()
    }
}

/// # Safety
/// `st` points to a live `QueryStateBase`; `m`'s string or binary payload, if any, is readable.
unsafe fn st_match_mixed(st: *mut u8, i: usize, m: Mixed) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8, usize, Mixed) -> bool = core::mem::transmute(vslot(st, VS_QS_MATCH_MIXED));
        f(st, i, m)
    }
}
/// `st.m_key_offset = cluster->get_offset(); st.m_key_values = cluster->get_key_array();`
///
/// # Safety
/// `st` points to a live `QueryStateBase`; `cluster` to a live `Cluster`.
unsafe fn st_set_cluster(st: *mut u8, cluster: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr::<u64>(st, QS_KEY_OFFSET, rd(cluster, CLUSTER_OFFSET));
        let keys = cluster.add(CLUSTER_KEYS);
        let attached = crate::abi::array::ArrayPtr(keys.cast_mut()).is_attached();
        wr::<*const u8>(st, QS_KEY_VALUES, if attached { keys } else { core::ptr::null() });
    }
}
#[inline]
/// # Safety
/// `st` points to a live `QueryStateBase`.
unsafe fn st_limit(st: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(st, QS_LIMIT)
    }
}
#[inline]
/// # Safety
/// `st` points to a live `QueryStateBase`.
unsafe fn st_match_count(st: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(st, QS_MATCH_COUNT)
    }
}

/// `Table::traverse_clusters(f)` with a Rust closure returning `true` to stop.
///
/// # Safety
/// `t` points to a live `Table`.
unsafe fn traverse_clusters<F: FnMut(*const u8) -> bool>(t: *const u8, mut f: F) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        Table::from_ptr(t).clusters.traverse(|cluster| if f(cluster.as_ptr()) { Step::Stop } else { Step::Next });
    }
}

#[inline]
fn obj_is_valid(o: &Obj) -> bool {
    o.is_valid()
}

/// `m_table->get_logger()` (checked `operator->`).
///
/// # Safety
/// `q` points to a live `Query`.
unsafe fn logger_of(q: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::table::misc::get_logger(Table::from_ptr(table_arrow(q)))
    }
}
/// # Safety
/// `logger` points to a live `util::Logger`; `values` match the `%` placeholders in `fmt`.
unsafe fn log_debug(logger: *mut u8, fmt: &core::ffi::CStr, values: &[Printable]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        logger_log_cat(logger, cat_query(), LEVEL_DEBUG, fmt, values)
    }
}
/// `logger->log(query, debug, fmt, get_description_safe(), extra...)`: the
/// description is a temporary that dies after the call.
///
/// # Safety
/// `q` points to a live `Query`; `logger` to a live `util::Logger`; `fmt` takes the description (and `extra`).
unsafe fn log_with_description(q: *const u8, logger: *mut u8, fmt: &core::ffi::CStr, extra: Option<Printable>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut d = Str::new();
        get_description_safe(d.p(), q);
        d.arm();
        match extra {
            Some(e) => log_debug(logger, fmt, &[p_string(d.p()), e]),
            None => log_debug(logger, fmt, &[p_string(d.p())]),
        }
    }
}
#[inline]
fn micros_since(t1: i64) -> i64 {
    // SAFETY: `steady_clock::now()` has no preconditions.
    (unsafe { steady_clock_now() } - t1) / 1000
}

// --- init / scheduler -----------------------------------------------------------

/// `void Query::init() const`
#[export_name = "_ZNK5realm5Query4initEv"]
///
/// # Safety
/// `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn init(q: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        const_table_ref_check((&raw mut (*qp(q)).table).cast());
        let root = root_node(q);
        if !root.is_null() {
            crate::query_engine::v_init(root, view(q).is_null());
            let mut vec = LocalVec(CxxVec::new());
            gather_children(root, &mut vec.0);
        }
    }
}

/// `size_t Query::find_best_node(ParentNode*) const`: `std::min_element` by cost.
#[export_name = "_ZNK5realm5Query14find_best_nodeEPNS_10ParentNodeE"]
///
/// # Safety
/// `pn` points to a live `ParentNode` with at least one child.
pub unsafe extern "C-unwind" fn find_best_node(_q: *const u8, pn: *mut u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = (*children(pn)).len();
        let mut best = 0;
        if n == 0 {
            return 0;
        }
        for i in 1..n {
            if cost(child(pn, i)) < cost(child(pn, best)) {
                best = i;
            }
        }
        best
    }
}

/// `void Query::aggregate_internal(ParentNode*, QueryStateBase*, size_t, size_t, ArrayPayload*) const`
#[export_name = "_ZNK5realm5Query18aggregate_internalEPNS_10ParentNodeEPNS_14QueryStateBaseEmmPNS_12ArrayPayloadE"]
///
/// # Safety
/// `q` points to a live `Query`; `pn` to its initialized root node; `st` to a live `QueryStateBase`; `source` is null or a live `ArrayPayload`.
pub unsafe extern "C-unwind" fn aggregate_internal(q: *const u8, pn: *mut u8, st: *mut u8, mut start: usize, end: usize, source: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        const FINDLOCALS: usize = 64;
        const BESTDIST: usize = 512;
        const PROBE_MATCHES: usize = 4;
        while start < end {
            let best = find_best_node(q, pn);
            start = aggregate_local(child(pn, best), st, start, end, FINDLOCALS, source);
            let current_cost = cost(child(pn, best));
            let mut c = 0;
            while c < (*children(pn)).len() && start < end {
                if c != best {
                    let ch = child(pn, c);
                    let dt = rd::<f64>(ch, PN_DT);
                    if dt < current_cost {
                        let max_d = if dt == 0.0 { end - start } else { BESTDIST };
                        let td = if dt == 0.0 {
                            end
                        } else if start + max_d > end {
                            end
                        } else {
                            start + max_d
                        };
                        start = aggregate_local(child(pn, c), st, start, td, PROBE_MATCHES, source);
                    }
                }
                c += 1;
            }
        }
    }
}

/// `bool Query::eval_object(const Obj&) const`
#[export_name = "_ZNK5realm5Query11eval_objectERKNS_3ObjE"]
///
/// # Safety
/// `q` points to a live `Query`; `obj` to a live `Obj`.
pub unsafe extern "C-unwind" fn eval_object(q: *const u8, obj: *const Obj) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if has_conditions(q) {
            return obj_is_valid(&*obj) && crate::query_engine::parent_node_match(root_node(q), obj.cast());
        }
        true
    }
}

// --- aggregates -------------------------------------------------------------------

/// `obj.get<T>(col)` as the `Mixed` handed to `st.match(0, ...)`.
///
/// # Safety
/// `col` is a column of `o`'s table whose type `kind` names.
unsafe fn obj_get_as_mixed(o: &Obj, col: i64, kind: AggLeaf) -> Mixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        match kind {
            AggLeaf::Int => Mixed::from_int(obj::get_t_int(o, col)),
            AggLeaf::IntNull => {
                let v = obj::get_t_opt_int(o, col);
                if v.engaged {
                    Mixed::from_int(v.v)
                } else {
                    MIXED_NULL
                }
            }
            AggLeaf::Float => agg::mixed_float(obj::get_t_float(o, col)),
            AggLeaf::Double => agg::mixed_double(obj::get_t_double(o, col)),
            AggLeaf::Decimal => {
                let d = obj::get_t_decimal(o, col);
                agg::mixed_decimal(&d)
            }
            AggLeaf::Timestamp => {
                let t = obj::get_t_timestamp(o, col);
                agg::mixed_timestamp(&t)
            }
            AggLeaf::Mixed => {
                let mut m = MaybeUninit::<Mixed>::uninit();
                obj::get_t_mixed(m.as_mut_ptr(), o, col);
                m.assume_init()
            }
        }
    }
}

/// `template <typename T> void Query::aggregate(QueryStateBase&, ColKey) const`
///
/// # Safety
/// `q` points to a live `Query`; `st` to a live `QueryStateBase` of the type `kind` names; `col` is a column of the query's table.
pub(crate) unsafe fn aggregate(q: *const u8, st: *mut u8, col: i64, kind: AggLeaf) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !has_conditions(q) && view(q).is_null() {
            agg::aggregate(Table::from_ptr(table_ptr(q)), st, col, kind);
            return;
        }
        init(q);
        let v = view(q);
        if v.is_null() {
            let pn = root_node(q);
            let best = find_best_node(q, pn);
            let node = child(pn, best);
            let keys = index_based_keys(node);
            if !keys.is_null() {
                remove_child(pn, best);
                let num_keys = ie_size(keys);
                for i in 0..num_keys {
                    let o = Table::from_ptr(table_arrow(q)).clusters.get(ie_get(keys, i));
                    if (*children(pn)).len() == 0 || eval_object(q, &o) {
                        wr::<i64>(st, QS_KEY_OFFSET, o.key);
                        st_match_mixed(st, 0, obj_get_as_mixed(&o, col, kind));
                    }
                }
            } else {
                let t = table_ptr(q);
                agg::with_leaf(Table::from_ptr(t), kind, |payload| {
                    traverse_clusters(t, |cluster| {
                        let e = crate::cluster::Cluster::from_ptr(cluster).len();
                        set_cluster(pn, cluster);
                        crate::cluster::Cluster::from_ptr(cluster).init_leaf(col, payload);
                        st_set_cluster(st, cluster);
                        aggregate_internal(q, pn, st, 0, e, payload);
                        false
                    });
                });
            }
        } else {
            let sz = ol_size(v);
            for i in 0..sz {
                let o = ol_get_object(v, i);
                if obj_is_valid(&o) && eval_object(q, &o) {
                    wr::<i64>(st, QS_KEY_OFFSET, o.key);
                    st_match_mixed(st, 0, obj_get_as_mixed(&o, col, kind));
                }
            }
        }
    }
}

macro_rules! query_aggregate_export {
    ($name:ident, $sym:literal, $kind:expr) => {
        #[export_name = $sym]
        /// `Query::aggregate<T>(st, col)` for the `T` the symbol names.
        ///
        /// # Safety
        /// `q` points to a live `Query`; `st` to a live `QueryStateBase`
        /// of that `T`; `col` is a column of the query's table.
        pub unsafe extern "C-unwind" fn $name(q: *const u8, st: *mut u8, col: i64) {
            // SAFETY: the caller's contract (see `# Safety`).
            unsafe { aggregate(q, st, col, $kind) }
        }
    };
}
query_aggregate_export!(aggregate_int, "_ZNK5realm5Query9aggregateIlEEvRNS_14QueryStateBaseENS_6ColKeyE", AggLeaf::Int);
query_aggregate_export!(aggregate_opt_int, "_ZNK5realm5Query9aggregateISt8optionalIlEEEvRNS_14QueryStateBaseENS_6ColKeyE", AggLeaf::IntNull);
query_aggregate_export!(aggregate_float, "_ZNK5realm5Query9aggregateIfEEvRNS_14QueryStateBaseENS_6ColKeyE", AggLeaf::Float);
query_aggregate_export!(aggregate_double, "_ZNK5realm5Query9aggregateIdEEvRNS_14QueryStateBaseENS_6ColKeyE", AggLeaf::Double);
query_aggregate_export!(aggregate_decimal, "_ZNK5realm5Query9aggregateINS_10Decimal128EEEvRNS_14QueryStateBaseENS_6ColKeyE", AggLeaf::Decimal);
query_aggregate_export!(aggregate_mixed, "_ZNK5realm5Query9aggregateINS_5MixedEEEvRNS_14QueryStateBaseENS_6ColKeyE", AggLeaf::Mixed);
query_aggregate_export!(aggregate_timestamp, "_ZNK5realm5Query9aggregateINS_9TimestampEEEvRNS_14QueryStateBaseENS_6ColKeyE", AggLeaf::Timestamp);

/// `*m_table` (checked)
#[inline]
///
/// # Safety
/// `q` points to a live `Query` that outlives the returned reference.
unsafe fn table_deref<'a>(q: *const u8) -> &'a Table {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        Table::from_ptr(const_table_ref_deref((&raw mut (*qp(q)).table).cast()))
    }
}

/// `std::optional<Mixed> Query::sum(ColKey) const`
#[export_name = "_ZNK5realm5Query3sumENS_6ColKeyE"]
///
/// # Safety
/// `q` points to a live `Query`; `col` is a column of its table.
pub unsafe extern "C-unwind" fn sum(q: *const u8, col: i64) -> OptMixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        agg::helper_sum(table_deref(q), col, |st, kind| aggregate(q, st, col, kind))
    }
}
/// `std::optional<Mixed> Query::avg(ColKey, size_t*) const`
#[export_name = "_ZNK5realm5Query3avgENS_6ColKeyEPm"]
///
/// # Safety
/// `q` points to a live `Query`; `col` is a column of its table.
pub unsafe extern "C-unwind" fn avg(q: *const u8, col: i64, value_count: Option<&mut usize>) -> OptMixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        agg::helper_avg(table_deref(q), col, value_count, |st, kind| aggregate(q, st, col, kind))
    }
}
/// `std::optional<Mixed> Query::min(ColKey, ObjKey*) const`
#[export_name = "_ZNK5realm5Query3minENS_6ColKeyEPNS_6ObjKeyE"]
///
/// # Safety
/// `q` points to a live `Query`; `col` is a column of its table.
pub unsafe extern "C-unwind" fn min(q: *const u8, col: i64, return_ndx: Option<&mut i64>) -> OptMixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        agg::helper_minmax(table_deref(q), col, return_ndx, Extreme::Min, |st, kind| aggregate(q, st, col, kind))
    }
}
/// `std::optional<Mixed> Query::max(ColKey, ObjKey*) const`
#[export_name = "_ZNK5realm5Query3maxENS_6ColKeyEPNS_6ObjKeyE"]
///
/// # Safety
/// `q` points to a live `Query`; `col` is a column of its table.
pub unsafe extern "C-unwind" fn max(q: *const u8, col: i64, return_ndx: Option<&mut i64>) -> OptMixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        agg::helper_minmax(table_deref(q), col, return_ndx, Extreme::Max, |st, kind| aggregate(q, st, col, kind))
    }
}

// --- find -------------------------------------------------------------------------

/// `ObjKey Query::find() const`
#[export_name = "_ZNK5realm5Query4findEv"]
///
/// # Safety
/// `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn find(q: *const u8) -> i64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut ret = NULL_KEY;
        if !table_valid(q) {
            return ret;
        }
        let logger = logger_of(q);
        let mut do_log = false;
        let mut t1 = 0;
        if !logger.is_null() && would_log(logger, cat_query(), LEVEL_DEBUG) {
            log_with_description(q, logger, c"Query find first: '%1'", None);
            t1 = steady_clock_now();
            do_log = true;
        }

        init(q);

        let o = ordering(q);
        if !o.is_null()
            && (crate::sort_descriptor::ordering_will_apply_sort(o) || crate::sort_descriptor::ordering_will_apply_distinct(o))
        {
            let mut tv = [0u64; L::TableView_SIZE / 8];
            let tvp: *mut u8 = tv.as_mut_ptr().cast();
            find_all(tvp, q, usize::MAX);
            let g = TvRet(tvp);
            let view = TableView::from_ptr(tvp);
            if view.len() > 0 {
                ret = view.key(0);
            }
            drop(g);
        } else if !has_conditions(q) {
            let v = view(q);
            if !v.is_null() {
                if ol_size(v) > 0 {
                    ret = ol_get_key(v, 0);
                }
            } else if rd::<usize>(table_arrow(q).add(TABLE_CLUSTERS), CLUSTER_TREE_SIZE) == 0 {
                ret = NULL_KEY;
            } else {
                ret = TreeIterator::with(&Table::from_ptr(table_ptr(q)).clusters, 0, |it| it.object().key);
            }
        } else {
            let v = view(q);
            if !v.is_null() {
                let sz = ol_size(v);
                for i in 0..sz {
                    let o = ol_get_object(v, i);
                    if eval_object(q, &o) {
                        ret = o.key;
                        break;
                    }
                }
            } else {
                let node = root_node(q);
                let mut key = NULL_KEY;
                traverse_clusters(table_arrow(q), |cluster| {
                    let end = crate::cluster::Cluster::from_ptr(cluster).len();
                    set_cluster(node, cluster);
                    let res = crate::query_engine::parent_node_find_first(node, 0, end);
                    if res != NPOS {
                        key = crate::cluster::Cluster::from_ptr(cluster).key(res);
                        return true;
                    }
                    false
                });
                ret = key;
            }
        }

        if do_log {
            let d = micros_since(t1);
            log_debug(logger, c"Query first found: %1, Duration: %2 us", &[
                crate::table::objects::print_obj_key(&ret),
                p_int(d),
            ]);
        }
        ret
    }
}

/// `void Query::do_find_all(QueryStateBase&) const`
#[export_name = "_ZNK5realm5Query11do_find_allERNS_14QueryStateBaseE"]
///
/// # Safety
/// `q` points to a live `Query`; `st` to a live `QueryStateBase`.
pub unsafe extern "C-unwind" fn do_find_all(q: *const u8, st: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let logger = logger_of(q);
        let mut t1 = 0;
        let mut do_log = false;

        if st_limit(st) == 0 {
            if !logger.is_null() {
                log_debug(logger, c"Query find all: limit = 0 -> result: 0", &[]);
            }
            return;
        }

        if !logger.is_null() && would_log(logger, cat_query(), LEVEL_DEBUG) {
            log_with_description(q, logger, c"Query find all: '%1', limit = %2", Some(p_int(st_limit(st) as i64)));
            t1 = steady_clock_now();
            do_log = true;
        }

        init(q);

        let has_cond = has_conditions(q);
        let v = view(q);
        if !v.is_null() {
            let sz = ol_size(v);
            for t in 0..sz {
                let o = ol_get_object(v, t);
                if eval_object(q, &o) {
                    wr::<i64>(st, QS_KEY_OFFSET, o.key);
                    if !st_match_mixed(st, 0, MIXED_NULL) {
                        break;
                    }
                }
            }
        } else if !has_cond {
            traverse_clusters(table_arrow(q), |cluster| {
                let sz = crate::cluster::Cluster::from_ptr(cluster).len();
                st_set_cluster(st, cluster);
                for i in 0..sz {
                    if !st_match_mixed(st, i, MIXED_NULL) {
                        return true;
                    }
                }
                false
            });
        } else {
            let pn = root_node(q);
            let best = find_best_node(q, pn);
            let node = child(pn, best);
            let keys = index_based_keys(node);
            if !keys.is_null() {
                remove_child(pn, best);
                let num_keys = ie_size(keys);
                for i in 0..num_keys {
                    let key = ie_get(keys, i);
                    wr::<i64>(st, QS_KEY_OFFSET, key);
                    if (*children(pn)).len() == 0 {
                        if !st_match_mixed(st, 0, MIXED_NULL) {
                            break;
                        }
                    } else {
                        let o = Table::from_ptr(table_arrow(q)).clusters.get(key);
                        if eval_object(q, &o) && !st_match_mixed(st, 0, MIXED_NULL) {
                            break;
                        }
                    }
                }
            } else {
                traverse_clusters(table_arrow(q), |cluster| {
                    let e = crate::cluster::Cluster::from_ptr(cluster).len();
                    set_cluster(pn, cluster);
                    st_set_cluster(st, cluster);
                    aggregate_internal(q, pn, st, 0, e, core::ptr::null_mut());
                    st_match_count(st) == st_limit(st)
                });
            }
        }

        if do_log {
            let d = micros_since(t1);
            log_debug(logger, c"Query found: %1, Duration: %2 us", &[p_uint(st_match_count(st) as u64), p_int(d)]);
        }
    }
}

/// `TableView Query::find_all(size_t limit) const`
#[export_name = "_ZNK5realm5Query8find_allEm"]
///
/// # Safety
/// `ret` is storage for a `TableView`; `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn find_all(ret: *mut u8, q: *const u8, limit: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        table_view_from_query(ret, q, limit);
        let g = TvRet(ret);
        let o = ordering(q);
        if !o.is_null() {
            TableView::from_ptr(ret).set_ordering(&*o.cast::<DescriptorOrdering>());
        } else {
            TableView::from_ptr(ret).do_sync();
        }
        g.release();
        ret
    }
}

/// `TableView Query::find_all(const DescriptorOrdering&) const`
#[export_name = "_ZNK5realm5Query8find_allERKNS_18DescriptorOrderingE"]
///
/// # Safety
/// `ret` is storage for a `TableView`; `q` points to a live `Query`; `descriptor` to a live `DescriptorOrdering`.
pub unsafe extern "C-unwind" fn find_all_ordering(ret: *mut u8, q: *const u8, descriptor: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let ds = &*(descriptor.add(L::DescriptorOrdering_m_descriptors) as *const CxxVec<8>);
        if ds.len() == 0 {
            return find_all(ret, q, usize::MAX);
        }
        let mut only_limit = true;
        let mut min_limit = usize::MAX;
        for i in 0..ds.len() {
            if crate::sort_descriptor::ordering_get_type(descriptor, i) != DESCRIPTOR_TYPE_LIMIT {
                only_limit = false;
                break;
            }
            let limit: usize = rd(ordering_at(descriptor, i), LIMIT_DESCRIPTOR_LIMIT);
            min_limit = min_limit.min(limit);
        }
        if only_limit {
            return find_all(ret, q, min_limit);
        }
        table_view_from_query(ret, q, usize::MAX);
        let g = TvRet(ret);
        TableView::from_ptr(ret).set_ordering(&*descriptor.cast::<DescriptorOrdering>());
        g.release();
        ret
    }
}

// --- count ------------------------------------------------------------------------

/// `size_t Query::do_count(size_t limit) const`
#[export_name = "_ZNK5realm5Query8do_countEm"]
///
/// # Safety
/// `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn do_count(q: *const u8, limit: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let logger = logger_of(q);
        let mut t1 = 0;
        let mut do_log = false;

        if limit == 0 {
            if !logger.is_null() {
                log_debug(logger, c"Query count: limit = 0 -> result: 0", &[]);
            }
            return 0;
        }

        if !has_conditions(q) {
            let v = view(q);
            let total = if !v.is_null() { ol_size(v) } else { rd::<usize>(table_arrow(q).add(TABLE_CLUSTERS), CLUSTER_TREE_SIZE) };
            let cnt_all = total.min(limit);
            if !logger.is_null() {
                log_debug(logger, c"Query count (no condition): limit = %1 -> result: %2", &[p_int(limit as i64), p_uint(cnt_all as u64)]);
            }
            return cnt_all;
        }

        if !logger.is_null() && would_log(logger, cat_query(), LEVEL_DEBUG) {
            log_with_description(q, logger, c"Query count: '%1', limit = %2", Some(p_int(limit as i64)));
            t1 = steady_clock_now();
            do_log = true;
        }
        let mut cnt: usize = 0;

        init(q);

        let v = view(q);
        if !v.is_null() {
            let sz = ol_size(v);
            for i in 0..sz {
                let o = ol_get_object(v, i);
                if obj_is_valid(&o) && eval_object(q, &o) {
                    cnt += 1;
                }
            }
        } else {
            let pn = root_node(q);
            let best = find_best_node(q, pn);
            let node = child(pn, best);
            let keys = index_based_keys(node);
            if !keys.is_null() {
                if (*children(pn)).len() > 1 {
                    remove_child(pn, best);
                    let num_keys = ie_size(keys);
                    for i in 0..num_keys {
                        let o = Table::from_ptr(table_arrow(q)).clusters.get(ie_get(keys, i));
                        if eval_object(q, &o) {
                            cnt += 1;
                            if cnt == limit {
                                break;
                            }
                        }
                    }
                } else {
                    cnt = limit.min(ie_size(keys));
                }
            } else {
                // QueryStateCount st(limit)
                let mut st = [0u64; L::QueryStateCount_SIZE / 8];
                let stp: *mut u8 = st.as_mut_ptr().cast();
                wr(stp, 0, (&raw const crate::array::rtti::QUERY_STATE_COUNT_VTABLE).cast::<u8>().add(16));
                wr::<i64>(stp, 8, -1);
                wr::<usize>(stp, QS_LIMIT, limit);
                traverse_clusters(table_arrow(q), |cluster| {
                    let e = crate::cluster::Cluster::from_ptr(cluster).len();
                    set_cluster(pn, cluster);
                    st_set_cluster(stp, cluster);
                    aggregate_internal(q, pn, stp, 0, e, core::ptr::null_mut());
                    st_match_count(stp) == st_limit(stp)
                });
                cnt = st_match_count(stp);
            }
        }

        if do_log {
            let d = micros_since(t1);
            log_debug(logger, c"Query matches: %1, Duration: %2 us", &[p_uint(cnt as u64), p_int(d)]);
        }
        cnt
    }
}

/// `size_t Query::count() const`
#[export_name = "_ZNK5realm5Query5countEv"]
///
/// # Safety
/// `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn count(q: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !table_valid(q) {
            return 0;
        }
        do_count(q, usize::MAX)
    }
}

/// `size_t Query::count(const DescriptorOrdering&) const`
#[export_name = "_ZNK5realm5Query5countERKNS_18DescriptorOrderingE"]
///
/// # Safety
/// `q` points to a live `Query`; `descriptor` to a live `DescriptorOrdering`.
pub unsafe extern "C-unwind" fn count_ordering(q: *const u8, descriptor: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !table_valid(q) {
            return 0;
        }
        let min_limit = crate::sort_descriptor::ordering_get_min_limit(descriptor);
        if min_limit.engaged != 0 && min_limit.value == 0 {
            return 0;
        }
        let mut limit = usize::MAX;
        if !crate::sort_descriptor::ordering_will_apply_distinct(descriptor)
            && !crate::sort_descriptor::ordering_will_apply_filter(descriptor)
        {
            if min_limit.engaged != 0 {
                limit = min_limit.value;
            }
            return do_count(q, limit);
        }
        let mut tv = [0u64; L::TableView_SIZE / 8];
        let tvp: *mut u8 = tv.as_mut_ptr().cast();
        table_view_from_query(tvp, q, limit);
        let g = TvRet(tvp);
        TableView::from_ptr(tvp).set_ordering(&*descriptor.cast::<DescriptorOrdering>());
        let n = TableView::from_ptr(tvp).len();
        drop(g);
        n
    }
}

/// `size_t Query::remove() const`
#[export_name = "_ZNK5realm5Query6removeEv"]
///
/// # Safety
/// `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn remove(q: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut tv = [0u64; L::TableView_SIZE / 8];
        let tvp: *mut u8 = tv.as_mut_ptr().cast();
        find_all(tvp, q, usize::MAX);
        let g = TvRet(tvp);
        let rows = TableView::from_ptr(tvp).len();
        TableView::from_ptr(tvp).clear();
        drop(g);
        rows
    }
}

/// `size_t Query::find_internal(size_t start, size_t end) const`
#[export_name = "_ZNK5realm5Query13find_internalEmm"]
///
/// # Safety
/// `q` points to a live, initialized `Query`.
pub unsafe extern "C-unwind" fn find_internal(q: *const u8, start: usize, mut end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let tsize = || rd::<usize>(table_ptr(q).add(TABLE_CLUSTERS), CLUSTER_TREE_SIZE);
        if end == usize::MAX {
            end = tsize();
        }
        if start == end {
            return NPOS;
        }
        let root = root_node(q);
        let r = if !root.is_null() { crate::query_engine::parent_node_find_first(root, start, end) } else { start };
        if r == tsize() {
            NPOS
        } else {
            r
        }
    }
}

// --- descriptions -------------------------------------------------------------------

/// `std::string Query::validate() const`
#[export_name = "_ZNK5realm5Query8validateB5cxx11Ev"]
///
/// # Safety
/// `ret` is storage for a `std::string`; `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn validate(ret: *mut u8, q: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if (*groups(q)).len() == 0 {
            std_string_from_bytes(ret, b"");
            return ret;
        }
        let err = (&raw mut (*qp(q)).error_code).cast::<u8>();
        if s_len(err) != 0 {
            std_string_from_bytes(ret, s_bytes(err));
            return ret;
        }
        let root = root_node(q);
        if root.is_null() {
            std_string_from_bytes(ret, b"Syntax error");
            return ret;
        }
        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> *mut u8 = core::mem::transmute(vslot(root, VS_VALIDATE));
        f(ret, root)
    }
}

/// `std::string Query::get_description(util::serializer::SerialisationState&) const`
#[export_name = "_ZNK5realm5Query15get_descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
///
/// # Safety
/// `ret` is storage for a `std::string`; `q` points to a live `Query`; `state` to a live `util::serializer::SerialisationState`.
pub unsafe extern "C-unwind" fn get_description_state(ret: *mut u8, q: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        std_string_from_bytes(ret, b"");
        let g = RetString(ret);
        let root = root_node(q);
        if !root.is_null() {
            let mut tmp = Str::new();
            v_describe_expression(tmp.p(), root, state);
            tmp.arm();
            s_move_assign(ret, tmp.p());
        }
        let v = view(q);
        if !v.is_null() {
            let mut tmp = Str::new();
            crate::db::format_into(tmp.p(), c" VIEW { %1 element(s) }", &[p_uint(ol_size(v) as u64)]);
            tmp.arm();
            s_append(ret, s_bytes(tmp.p()));
        }
        if s_len(ret) == 0 {
            s_assign(ret, b"TRUEPREDICATE");
        }
        let o = ordering(q);
        if !o.is_null() {
            // " " + m_ordering->get_description(m_table): insert(0, " ") on the
            // temporary, which is then moved into the operator's result.
            let mut d = Str::new();
            { let t = table(q); crate::sort_descriptor::ordering_get_description(d.p(), o, t.table, t.version) };
            d.arm();
            s_prepend(d.p(), b" ");
            let mut moved = Str::new();
            crate::serializer::s_move_construct(moved.p(), d.p());
            moved.arm();
            s_append(ret, s_bytes(moved.p()));
        }
        core::mem::forget(g);
        ret
    }
}

/// `util::serializer::SerialisationState state(group)` (48 bytes).
struct SerState([u64; 6]);
impl SerState {
    fn new(group: *mut u8) -> SerState {
        SerState([0, 0, 0, group as u64, 0, 0])
    }
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for SerState {
    fn drop(&mut self) {
        // ~vector<std::string> subquery_prefix_list
        // SAFETY: the words are a `SerialisationState` built by `SerState::new` and the C++ calls given `p()`.
        unsafe {
            let b = self.0[0] as *mut u8;
            let e = self.0[1] as *mut u8;
            let mut p = b;
            while p != e {
                std_string_dispose(p);
                p = p.add(32);
            }
            if !b.is_null() {
                crate::cxx::operator_delete(b, self.0[2] as usize - b as usize);
            }
        }
    }
}

/// `std::string Query::get_description() const`
#[export_name = "_ZNK5realm5Query15get_descriptionB5cxx11Ev"]
///
/// # Safety
/// `ret` is storage for a `std::string`; `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn get_description(ret: *mut u8, q: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut state = SerState::new(table_get_parent_group(Table::from_ptr(table_arrow(q))));
        get_description_state(ret, q, state.p())
    }
}

/// `std::string Query::get_description_safe() const noexcept`
#[export_name = "_ZNK5realm5Query20get_description_safeB5cxx11Ev"]
///
/// # Safety
/// `ret` is storage for a `std::string`; `q` points to a live `Query`.
pub unsafe extern "C" fn get_description_safe(ret: *mut u8, q: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let caught = catch_exception(
            || {
                get_description(ret, q);
            },
            |e| {
                let logger = logger_of(q);
                if !logger.is_null() {
                    let what = core::ffi::CStr::from_ptr(exception_what(e).cast());
                    logger_log(logger, L::LogLevel_warn, c"Query::get_description() failed: '%1'", &[p_bytes(what.to_bytes())]);
                }
                false
            },
        );
        if caught {
            std_string_from_bytes(ret, b"Unknown Query");
        }
        ret
    }
}

// --- versions -------------------------------------------------------------------------

/// `ParentNode::get_link_dependencies(std::vector<TableKey>&) const`
///
/// # Safety
/// `node` is null or points to a live `ParentNode`; `tables` to a live `std::vector<TableKey>`.
unsafe fn get_link_dependencies(mut node: *const u8, tables: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        while !node.is_null() {
            v_collect_dependencies(node, tables);
            node = rd(node, PN_CHILD);
        }
    }
}

/// `void Query::get_outside_versions(TableVersions&) const`
#[export_name = "_ZNK5realm5Query20get_outside_versionsERNS_13TableVersionsE"]
///
/// # Safety
/// `q` points to a live `Query`; `versions` to a live `TableVersions`.
pub unsafe extern "C-unwind" fn get_outside_versions(q: *const u8, versions: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !table_valid(q) {
            return;
        }
        let t = table_ptr(q);
        let keys = &mut (*qp(q)).table_keys;
        if keys.len() == 0 {
            keys.push(&rd::<[u8; 4]>(t, L::Table_m_key));
            let root = root_node(q);
            if !root.is_null() {
                get_link_dependencies(root, (keys as *mut CxxVec<4>).cast());
            }
        }
        let content_version = allocator_get_content_version(t);
        (*versions.cast::<TableVersions>()).push(TableVersion { table: rd(t, L::Table_m_key), content_version });
        let g = table_get_parent_group(Table::from_ptr(t));
        if !g.is_null() {
            let n = keys.len();
            for i in 1..n {
                let key = *((*qp(q)).table_keys.begin as *const u32).add(i);
                let tr = group_get_table(g, key);
                let version = allocator_get_content_version(table_ref_arrow(&tr));
                (*versions.cast::<TableVersions>()).push(TableVersion { table: key, content_version: version });
            }
        }
        let v = view(q);
        if !v.is_null() {
            let f: unsafe extern "C-unwind" fn(*const u8, *mut u8) = core::mem::transmute(vslot(v, VS_OL_GET_DEPENDENCIES));
            f(v, versions);
        }
    }
}

/// `TableVersions Query::sync_view_if_needed() const`
#[export_name = "_ZNK5realm5Query19sync_view_if_neededEv"]
///
/// # Safety
/// `ret` is storage for a `TableVersions`; `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn sync_view_if_needed(ret: *mut u8, q: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = view(q);
        if !v.is_null() {
            let f: unsafe extern "C-unwind" fn(*const u8) = core::mem::transmute(vslot(v, VS_OL_SYNC_IF_NEEDED));
            f(v);
        }
        core::ptr::write_bytes(ret, 0, 24);
        let g = VersionsRet(ret);
        get_outside_versions(q, ret);
        core::mem::forget(g);
        ret
    }
}
struct VersionsRet(*mut u8);
impl Drop for VersionsRet {
    fn drop(&mut self) {
        // SAFETY: `self.0` is the zeroed or filled `TableVersions` result.
        unsafe { super::inline::vec_free(self.0) }
    }
}
