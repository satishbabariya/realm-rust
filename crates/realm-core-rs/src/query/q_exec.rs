//! `query.cpp`, part 3: running a `Query` — `init`, the node scheduler
//! (`find_best_node` / `aggregate_internal`), `find`, `find_all`, `count`,
//! the aggregates, the descriptions and the table-version bookkeeping.
//!
//! The logging calls mirror the C++ exactly: the description is only built
//! when the query category logs at debug, the `limit = 0` and
//! "no condition" lines go through `log()` (which checks the level itself).

use crate::logger::{level, LogCategory, Logger};
use crate::table::Table;
use crate::error::{catch, Class};
use super::inline::{rd, vslot, wr};
use crate::libstdcxx;
use super::q::*;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::cluster_tree::Step;
use crate::db::{p_bytes, p_int, p_string, p_uint, LEVEL_DEBUG, Printable};
use crate::obj::{self, Obj};
use crate::query_engine::{gather_children, set_cluster, v_collect_dependencies, v_describe_expression, CxxVec, LocalVec, NPOS, pn, iev};
use crate::serializer::{s_append, s_assign, s_bytes, s_len, s_move_assign};
use crate::table::aggregates::{self as agg, AggLeaf, Extreme};
use crate::types::OptMixed;
use crate::table_ref::{const_table_ref_check, const_table_ref_deref};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::mem::MaybeUninit;
use crate::cluster_tree::iterator::TreeIterator;
use crate::table::columns::get_parent_group as table_get_parent_group;
use crate::table::{TableVersion, TableVersions};
use crate::table_view::{DescriptorOrdering, TableView};

extern "C" {
    #[link_name = "_ZNSt6chrono3_V212steady_clock3nowEv"]
    fn steady_clock_now() -> i64;
}

extern "C-unwind" {
}

const QS_KEY_OFFSET: usize = 16;
const QS_KEY_VALUES: usize = 24;
const QS_MATCH_COUNT: usize = 32;
const QS_LIMIT: usize = 40;
const VS_QS_MATCH_MIXED: usize = L::QueryStateBase_match_mixed_VSLOT;
const VS_INDEX_BASED_KEYS: usize = L::ParentNode_index_based_keys_VSLOT;
const VS_AGGREGATE_LOCAL: usize = L::ParentNode_aggregate_local_VSLOT;
const _: () = assert!(VS_QS_MATCH_MIXED == 16);
const CLUSTER_KEYS: usize = L::ClusterNode_m_keys;
const CLUSTER_OFFSET: usize = 0xb8;
const NULL_KEY: i64 = -1;
const MIXED_NULL: Mixed = Mixed { m_type: 0, _pad: 0, w: [0, 0] };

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
        &raw mut (*crate::query_engine::pn(pn)).children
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
        512.0 / (*pn(n)).dd + (*pn(n)).dt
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
        let mk: *const CxxVec<8> = (*iev(ie)).matching_keys;
        if !mk.is_null() {
            return (*mk).len();
        }
        (*iev(ie)).results_end - (*iev(ie)).results_start
    }
}
/// `IndexEvaluator::get(ndx)`
///
/// # Safety
/// `ie` points to a live `IndexEvaluator`; `ndx` is less than its size.
unsafe fn ie_get(ie: *const u8, ndx: usize) -> i64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let ndx = ndx + (*iev(ie)).results_start;
        let mk: *const CxxVec<8> = (*iev(ie)).matching_keys;
        if !mk.is_null() {
            return *((*mk).at(ndx) as *const i64);
        }
        let matches: *const u8 = (*iev(ie)).index_matches;
        if !matches.is_null() {
            crate::bpt::Tree::<crate::collection_parent::elem::I64>::from_ptr(matches).get(ndx)
        } else if (*iev(ie)).results_end == 1 {
            (*iev(ie)).actual_key
        } else {
            NULL_KEY
        }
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
unsafe fn logger_of<'a>(q: *const u8) -> Option<&'a Logger> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`). The table keeps its logger.
    unsafe {
        crate::table::misc::get_logger(Table::from_ptr(table_arrow(q)))
    }
}
/// The logger of [`logger_of`], if it logs messages about queries.
///
/// # Safety
/// `q` points to a live `Query`.
unsafe fn query_logger<'a>(q: *const u8) -> Option<&'a Logger> {
    // SAFETY: same contract.
    unsafe { logger_of(q) }.filter(|logger| logger.would_log(LogCategory::Query, LEVEL_DEBUG))
}
fn log_debug(logger: &Logger, fmt: &core::ffi::CStr, values: &[Printable]) {
    logger.log_format(LogCategory::Query, LEVEL_DEBUG, fmt, values)
}
/// `logger->log(query, debug, fmt, get_description_safe(), extra...)`: the
/// description is a temporary that dies after the call.
///
/// # Safety
/// `q` points to a live `Query`; `fmt` takes the description (and `extra`).
unsafe fn log_with_description(q: *const u8, logger: &Logger, fmt: &core::ffi::CStr, extra: Option<Printable>) {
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
///
/// # Safety
/// `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn init(q: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        const_table_ref_check(&(*qp(q)).table);
        let root = root_node(q);
        if !root.is_null() {
            crate::query_engine::v_init(root, (*qp(q)).list().is_none());
            let mut vec = LocalVec(CxxVec::new());
            gather_children(root, &mut vec.0);
        }
    }
}

/// `size_t Query::find_best_node(ParentNode*) const`: `std::min_element` by cost.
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

/// `void Query::aggregate_internal(ParentNode*, QueryStateBase*, size_t, size_t, ArrayPayload*) const`. The
/// source is a [`Leaf`](crate::cluster::leaf::Leaf) or null.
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
                    let dt = (*crate::query_engine::pn(ch)).dt;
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
        if !has_conditions(q) && (*qp(q)).list().is_none() {
            agg::aggregate(Table::from_ptr(table_ptr(q)), st, col, kind);
            return;
        }
        init(q);
        let v = (*qp(q)).list();
        if v.is_none() {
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
                agg::with_leaf(Table::from_ptr(t), kind, |leaf| {
                    traverse_clusters(t, |cluster| {
                        let e = crate::cluster::Cluster::from_ptr(cluster).len();
                        set_cluster(pn, cluster);
                        crate::cluster::Cluster::from_ptr(cluster).init_leaf(col, leaf);
                        st_set_cluster(st, cluster);
                        aggregate_internal(q, pn, st, 0, e, (&raw const leaf).cast_mut().cast());
                        false
                    });
                });
            }
        } else {
            let v = v.expect("there is a list");
            for i in 0..v.len() {
                let o = v.object(i);
                if obj_is_valid(&o) && eval_object(q, &o) {
                    wr::<i64>(st, QS_KEY_OFFSET, o.key);
                    st_match_mixed(st, 0, obj_get_as_mixed(&o, col, kind));
                }
            }
        }
    }
}

/// `*m_table` (checked)
#[inline]
///
/// # Safety
/// `q` points to a live `Query` that outlives the returned reference.
unsafe fn table_deref<'a>(q: *const u8) -> &'a Table {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        Table::from_ptr(const_table_ref_deref(&(*qp(q)).table))
    }
}

/// `std::optional<Mixed> Query::sum(ColKey) const`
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
        let mut t1 = 0;
        let logger = query_logger(q);
        if let Some(logger) = logger {
            log_with_description(q, logger, c"Query find first: '%1'", None);
            t1 = steady_clock_now();
        }

        init(q);

        let query = &*qp(q);
        if query.ordering.as_ref().is_some_and(|ordering| ordering.will_apply_sort() || ordering.will_apply_distinct()) {
            let view = query.find_all(usize::MAX);
            if view.len() > 0 {
                ret = view.key(0);
            }
        } else if !has_conditions(q) {
            if let Some(v) = (*qp(q)).list() {
                if v.len() > 0 {
                    ret = v.key(0);
                }
            } else if crate::table::Table::from_ptr(table_arrow(q)).clusters.len() == 0 {
                ret = NULL_KEY;
            } else {
                ret = TreeIterator::with(&Table::from_ptr(table_ptr(q)).clusters, 0, |it| it.object().key);
            }
        } else {
            if let Some(v) = (*qp(q)).list() {
                let sz = v.len();
                for i in 0..sz {
                    let o = v.object(i);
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

        if let Some(logger) = logger {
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
///
/// # Safety
/// `q` points to a live `Query`; `st` to a live `QueryStateBase`.
pub unsafe extern "C-unwind" fn do_find_all(q: *const u8, st: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let logger = query_logger(q);
        let mut t1 = 0;

        if st_limit(st) == 0 {
            if let Some(logger) = logger {
                log_debug(logger, c"Query find all: limit = 0 -> result: 0", &[]);
            }
            return;
        }

        if let Some(logger) = logger {
            log_with_description(q, logger, c"Query find all: '%1', limit = %2", Some(p_int(st_limit(st) as i64)));
            t1 = steady_clock_now();
        }

        init(q);

        let has_cond = has_conditions(q);
        if let Some(v) = (*qp(q)).list() {
            let sz = v.len();
            for t in 0..sz {
                let o = v.object(t);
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

        if let Some(logger) = logger {
            let d = micros_since(t1);
            log_debug(logger, c"Query found: %1, Duration: %2 us", &[p_uint(st_match_count(st) as u64), p_int(d)]);
        }
    }
}

impl Query {
    /// `find_all(limit)`
    pub(crate) fn find_all(&self, limit: usize) -> TableView {
        let view = TableView::of_query(self, limit); // Throws
        match &self.ordering {
            Some(ordering) => view.set_ordering(ordering), // Throws
            None => view.do_sync(),                        // Throws
        }
        view
    }

    /// `find_all(ordering)`
    pub(crate) fn find_all_ordered(&self, ordering: &DescriptorOrdering) -> TableView {
        if ordering.is_empty() {
            return self.find_all(usize::MAX); // Throws
        }
        let limits: Option<Vec<usize>> =
            ordering.with_descriptors(|descriptors| descriptors.iter().map(|descriptor| descriptor.as_limit()).collect());
        if let Some(limits) = limits {
            return self.find_all(limits.into_iter().min().unwrap_or(usize::MAX)); // Throws
        }
        self.find_all_and_apply(ordering) // Throws
    }

    fn find_all_and_apply(&self, ordering: &DescriptorOrdering) -> TableView {
        let view = TableView::of_query(self, usize::MAX); // Throws
        view.set_ordering(ordering); // Throws
        view
    }

    /// `count(ordering)`
    pub(crate) fn count(&self, ordering: &DescriptorOrdering) -> usize {
        if !self.has_table() {
            return 0;
        }
        let limit = ordering.min_limit();
        if limit == Some(0) {
            return 0;
        }
        // No `FilterDescriptor` is made in this port.
        if ordering.will_apply_distinct() {
            self.find_all_and_apply(ordering).len() // Throws
        } else {
            // SAFETY: this is a query.
            unsafe { do_count((&raw const *self).cast(), limit.unwrap_or(usize::MAX)) } // Throws
        }
    }
}

// --- count ------------------------------------------------------------------------

/// `size_t Query::do_count(size_t limit) const`
///
/// # Safety
/// `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn do_count(q: *const u8, limit: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let logger = query_logger(q);
        let mut t1 = 0;

        if limit == 0 {
            if let Some(logger) = logger {
                log_debug(logger, c"Query count: limit = 0 -> result: 0", &[]);
            }
            return 0;
        }

        if !has_conditions(q) {
            let total = if let Some(v) = (*qp(q)).list() { v.len() } else { crate::table::Table::from_ptr(table_arrow(q)).clusters.len() };
            let cnt_all = total.min(limit);
            if let Some(logger) = logger {
                log_debug(logger, c"Query count (no condition): limit = %1 -> result: %2", &[p_int(limit as i64), p_uint(cnt_all as u64)]);
            }
            return cnt_all;
        }

        if let Some(logger) = logger {
            log_with_description(q, logger, c"Query count: '%1', limit = %2", Some(p_int(limit as i64)));
            t1 = steady_clock_now();
        }
        let mut cnt: usize = 0;

        init(q);

        if let Some(v) = (*qp(q)).list() {
            let sz = v.len();
            for i in 0..sz {
                let o = v.object(i);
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

        if let Some(logger) = logger {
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

// --- descriptions -------------------------------------------------------------------

/// `std::string Query::get_description(util::serializer::SerialisationState&) const`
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
        if let Some(v) = (*qp(q)).list() {
            let mut tmp = Str::new();
            crate::db::format_into(tmp.p(), c" VIEW { %1 element(s) }", &[p_uint(v.len() as u64)]);
            tmp.arm();
            s_append(ret, s_bytes(tmp.p()));
        }
        if s_len(ret) == 0 {
            s_assign(ret, b"TRUEPREDICATE");
        }
        if let Some(ordering) = &(*qp(q)).ordering {
            // " " + m_ordering->get_description(m_table)
            let description = ordering.description((*qp(q)).table()); // Throws
            s_append(ret, b" ");
            s_append(ret, &description);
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
///
/// # Safety
/// `ret` is storage for a `std::string`; `q` points to a live `Query`.
pub unsafe extern "C" fn get_description_safe(ret: *mut u8, q: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if let Err(error) = catch(Class::Exception, || get_description(ret, q)) {
            if let Some(logger) = logger_of(q) {
                let args = [p_bytes(error.what())];
                logger.log_format(logger.category(), level::WARN, c"Query::get_description() failed: '%1'", &args);
            }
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
            node = (*pn(node)).child;
        }
    }
}

impl Query {
    /// `get_outside_versions(versions)`: adds the versions of the tables that this depends on.
    pub(crate) fn add_versions(&self, versions: &mut TableVersions) {
        if !self.has_table() {
            return;
        }
        let table = self.table();
        let mut add = |table: &Table| versions.push(TableVersion { table: table.key(), content_version: table.content_version() }); // Throws
        add(table);
        let keys = self.table_keys.get_or_init(|| {
            let mut keys = libstdcxx::LocalVec::<u32>::new();
            keys.push(table.key());
            // SAFETY: the vector is for keys of tables. The root is null or a node.
            unsafe { get_link_dependencies(self.root_node(), (&raw mut keys).cast()) }; // Throws
            keys.0.as_slice()[1..].to_vec()
        });
        if let Some(group) = table.parent_group() {
            keys.iter().for_each(|key| {
                // SAFETY: the group has the table, and keeps its accessor.
                add(unsafe { Table::from_ref(&group.table_ref(*key)) }) // Throws
            });
        }
        if let Some(list) = self.list() {
            list.add_dependencies(versions); // Throws
        }
    }

    /// `sync_view_if_needed()`: the versions of the tables that this depends on.
    pub(crate) fn sync_view_if_needed(&self) -> libstdcxx::LocalVec<TableVersion> {
        if let Some(list) = self.list() {
            list.sync_if_needed(); // Throws
        }
        let mut versions = libstdcxx::LocalVec::new();
        self.add_versions(&mut versions.0); // Throws
        versions
    }
}
