//! `query.cpp`, part 3: running a `Query` — `init`, the node scheduler
//! (`find_best_node` / `aggregate_internal`), `find`, `find_all`, `count`,
//! the aggregates, the descriptions and the table-version bookkeeping.
//!
//! The logging calls mirror the C++ exactly: the description is only built
//! when the query category logs at debug, the `limit = 0` and
//! "no condition" lines go through `log()` (which checks the level itself).

use super::catch::{catch_exception, exception_what};
use super::inline::{rd, table_view_from_query, vslot, wr, TvRet};
use super::q::*;
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::cluster::{cluster_init_leaf, cluster_node_size, get_real_key};
use crate::cluster_tree::tree_traverse;
use crate::db::{logger_log, logger_log_cat, p_bytes, p_int, p_string, p_uint, would_log, LEVEL_DEBUG, Printable};
use crate::obj::{self, Obj};
use crate::query_engine::{gather_children, set_cluster, v_collect_dependencies, v_describe_expression, CxxVec, LocalVec, NPOS, PN_CHILD, PN_CHILDREN, PN_DD, PN_DT};
use crate::serializer::{s_append, s_assign, s_bytes, s_len, s_move_assign, s_prepend};
use crate::table::aggregates::{self as agg, AggLeaf, OptMixed};
use crate::table_ref::{const_table_ref_check, const_table_ref_deref, table_ref_arrow, TableRefRepr};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::mem::MaybeUninit;

extern "C" {
    #[link_name = "_ZNSt6chrono3_V212steady_clock3nowEv"]
    fn steady_clock_now() -> i64;
}

extern "C-unwind" {
    #[link_name = "_ZNK5realm9BPlusTreeIlE3getEm"]
    fn int_column_get(this: *const u8, ndx: usize) -> i64;
    #[link_name = "_ZNK5realm5Table16get_parent_groupEv"]
    fn table_get_parent_group(t: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm5Group9get_tableENS_8TableKeyE"]
    fn group_get_table(g: *mut u8, key: u32) -> TableRefRepr;
    #[link_name = "_ZN5realm9Allocator19get_content_versionEv"]
    fn allocator_get_content_version(alloc: *const u8) -> u64;
    #[link_name = "_ZN5realm9TableView25apply_descriptor_orderingERKNS_18DescriptorOrderingE"]
    fn tv_apply_descriptor_ordering(tv: *mut u8, o: *const u8);
    #[link_name = "_ZN5realm9TableView7do_syncEv"]
    fn tv_do_sync(tv: *mut u8);
    #[link_name = "_ZN5realm9TableView5clearEv"]
    fn tv_clear(tv: *mut u8);
    #[link_name = "_ZNK5realm18DescriptorOrderingixEm"]
    fn ordering_at(o: *const u8, i: usize) -> *const u8;
    #[link_name = "_ZNK5realm18DescriptorOrdering15get_descriptionB5cxx11ENS_13ConstTableRefE"]
    fn ordering_get_description(ret: *mut u8, o: *const u8, t: TableRefRepr) -> *mut u8;
    #[link_name = "_ZNK5realm11ClusterTree8IteratorptEv"]
    fn ct_iterator_arrow(it: *const u8) -> *const u8;
    #[link_name = "_ZNK5realm5Table5beginEv"]
    fn table_begin(ret: *mut u8, t: *const u8);
    #[link_name = "_ZN5realm7ClusterD1Ev"]
    fn cluster_d1(c: *mut u8);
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
unsafe fn cat_query() -> *const u8 {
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
            unsafe { std_string_dispose(self.p()) }
        }
    }
}

/// A `std::string` result slot (`ret`) destroyed if the body unwinds.
struct RetString(*mut u8);
impl Drop for RetString {
    fn drop(&mut self) {
        unsafe { std_string_dispose(self.0) }
    }
}

// --- ParentNode / ObjList / QueryStateBase calls -------------------------------

#[inline]
unsafe fn children(pn: *mut u8) -> *mut CxxVec<8> {
    pn.add(PN_CHILDREN) as *mut CxxVec<8>
}
#[inline]
unsafe fn child(pn: *mut u8, i: usize) -> *mut u8 {
    *((*children(pn)).begin as *const *mut u8).add(i)
}
/// `ParentNode::cost()`: `8 * 64 / m_dD + m_dT`.
#[inline]
unsafe fn cost(n: *const u8) -> f64 {
    512.0 / rd::<f64>(n, PN_DD) + rd::<f64>(n, PN_DT)
}
unsafe fn index_based_keys(n: *mut u8) -> *const u8 {
    let f: unsafe extern "C-unwind" fn(*mut u8) -> *const u8 = core::mem::transmute(vslot(n, VS_INDEX_BASED_KEYS));
    f(n)
}
unsafe fn aggregate_local(n: *mut u8, st: *mut u8, start: usize, end: usize, local_limit: usize, source: *mut u8) -> usize {
    let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize, usize, usize, *mut u8) -> usize =
        core::mem::transmute(vslot(n, VS_AGGREGATE_LOCAL));
    f(n, st, start, end, local_limit, source)
}
/// `m_children[best] = m_children.back(); m_children.pop_back();`
unsafe fn remove_child(pn: *mut u8, best: usize) {
    let v = &mut *children(pn);
    let last = (v.end as *mut *mut u8).sub(1);
    *(v.begin as *mut *mut u8).add(best) = *last;
    v.end = last.cast();
}

/// `IndexEvaluator::size()`
unsafe fn ie_size(ie: *const u8) -> usize {
    let mk: *const CxxVec<8> = rd(ie, crate::query_engine::IE_MATCHING_KEYS);
    if !mk.is_null() {
        return (*mk).len();
    }
    rd::<usize>(ie, crate::query_engine::IE_RESULTS_END) - rd::<usize>(ie, crate::query_engine::IE_RESULTS_START)
}
/// `IndexEvaluator::get(ndx)`
unsafe fn ie_get(ie: *const u8, ndx: usize) -> i64 {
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

unsafe fn ol_size(v: *const u8) -> usize {
    let f: unsafe extern "C-unwind" fn(*const u8) -> usize = core::mem::transmute(vslot(v, VS_OL_SIZE));
    f(v)
}
unsafe fn ol_get_key(v: *const u8, i: usize) -> i64 {
    let f: unsafe extern "C-unwind" fn(*const u8, usize) -> i64 = core::mem::transmute(vslot(v, VS_OL_GET_KEY));
    f(v, i)
}
unsafe fn ol_get_object(v: *const u8, i: usize) -> Obj {
    let mut o = MaybeUninit::<Obj>::uninit();
    let f: unsafe extern "C-unwind" fn(*mut Obj, *const u8, usize) -> *mut Obj = core::mem::transmute(vslot(v, VS_OL_GET_OBJECT));
    f(o.as_mut_ptr(), v, i);
    o.assume_init()
}

unsafe fn st_match_mixed(st: *mut u8, i: usize, m: Mixed) -> bool {
    let f: unsafe extern "C-unwind" fn(*mut u8, usize, Mixed) -> bool = core::mem::transmute(vslot(st, VS_QS_MATCH_MIXED));
    f(st, i, m)
}
/// `st.m_key_offset = cluster->get_offset(); st.m_key_values = cluster->get_key_array();`
unsafe fn st_set_cluster(st: *mut u8, cluster: *const u8) {
    wr::<u64>(st, QS_KEY_OFFSET, rd(cluster, CLUSTER_OFFSET));
    let keys = cluster.add(CLUSTER_KEYS);
    let attached = crate::abi::array::ArrayPtr(keys.cast_mut()).is_attached();
    wr::<*const u8>(st, QS_KEY_VALUES, if attached { keys } else { core::ptr::null() });
}
#[inline]
unsafe fn st_limit(st: *const u8) -> usize {
    rd(st, QS_LIMIT)
}
#[inline]
unsafe fn st_match_count(st: *const u8) -> usize {
    rd(st, QS_MATCH_COUNT)
}

/// `Table::traverse_clusters(f)` with a Rust closure returning `true` to stop.
unsafe fn traverse_clusters<F: FnMut(*const u8) -> bool>(t: *const u8, mut f: F) {
    unsafe extern "C-unwind" fn cb<F: FnMut(*const u8) -> bool>(d: *mut u8, cluster: *const u8) -> i32 {
        ((*(d as *mut F))(cluster)) as i32
    }
    tree_traverse(t.add(TABLE_CLUSTERS), (&raw mut f).cast(), cb::<F> as *const ());
}

#[inline]
unsafe fn obj_is_valid(o: &Obj) -> bool {
    obj::is_valid(o)
}

/// `m_table->get_logger()` (checked `operator->`).
unsafe fn logger_of(q: *const u8) -> *mut u8 {
    crate::table::misc::get_logger(table_arrow(q))
}
unsafe fn log_debug(logger: *mut u8, fmt: &core::ffi::CStr, values: &[Printable]) {
    logger_log_cat(logger, cat_query(), LEVEL_DEBUG, fmt, values)
}
/// `logger->log(query, debug, fmt, get_description_safe(), extra...)`: the
/// description is a temporary that dies after the call.
unsafe fn log_with_description(q: *const u8, logger: *mut u8, fmt: &core::ffi::CStr, extra: Option<Printable>) {
    let mut d = Str::new();
    get_description_safe(d.p(), q);
    d.arm();
    match extra {
        Some(e) => log_debug(logger, fmt, &[p_string(d.p()), e]),
        None => log_debug(logger, fmt, &[p_string(d.p())]),
    }
}
#[inline]
unsafe fn micros_since(t1: i64) -> i64 {
    (steady_clock_now() - t1) / 1000
}

// --- init / scheduler -----------------------------------------------------------

/// `void Query::init() const`
#[export_name = "_ZNK5realm5Query4initEv"]
pub unsafe extern "C-unwind" fn init(q: *const u8) {
    const_table_ref_check(q.add(Q_TABLE).cast());
    let root = root_node(q);
    if !root.is_null() {
        crate::query_engine::v_init(root, view(q).is_null());
        let mut vec = LocalVec(CxxVec::new());
        gather_children(root, &mut vec.0);
    }
}

/// `size_t Query::find_best_node(ParentNode*) const`: `std::min_element` by cost.
#[export_name = "_ZNK5realm5Query14find_best_nodeEPNS_10ParentNodeE"]
pub unsafe extern "C-unwind" fn find_best_node(_q: *const u8, pn: *mut u8) -> usize {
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

/// `void Query::aggregate_internal(ParentNode*, QueryStateBase*, size_t, size_t, ArrayPayload*) const`
#[export_name = "_ZNK5realm5Query18aggregate_internalEPNS_10ParentNodeEPNS_14QueryStateBaseEmmPNS_12ArrayPayloadE"]
pub unsafe extern "C-unwind" fn aggregate_internal(q: *const u8, pn: *mut u8, st: *mut u8, mut start: usize, end: usize, source: *mut u8) {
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

/// `bool Query::eval_object(const Obj&) const`
#[export_name = "_ZNK5realm5Query11eval_objectERKNS_3ObjE"]
pub unsafe extern "C-unwind" fn eval_object(q: *const u8, obj: *const Obj) -> bool {
    if has_conditions(q) {
        return obj_is_valid(&*obj) && crate::query_engine::parent_node_match(root_node(q), obj.cast());
    }
    true
}

// --- aggregates -------------------------------------------------------------------

/// `obj.get<T>(col)` as the `Mixed` handed to `st.match(0, ...)`.
unsafe fn obj_get_as_mixed(o: &Obj, col: i64, kind: AggLeaf) -> Mixed {
    match kind {
        AggLeaf::Int => agg::mixed_int(obj::get_t_int(o, col)),
        AggLeaf::IntNull => {
            let v = obj::get_t_opt_int(o, col);
            if v.engaged {
                agg::mixed_int(v.v)
            } else {
                MIXED_NULL
            }
        }
        AggLeaf::Float => agg::mixed_float(obj::get_t_float(o, col)),
        AggLeaf::Double => agg::mixed_double(obj::get_t_double(o, col)),
        AggLeaf::Decimal => {
            let d = obj::get_t_decimal(o, col);
            agg::mixed_decimal(&Decimal128 { w: [d.lo, d.hi] })
        }
        AggLeaf::Timestamp => {
            let t = obj::get_t_timestamp(o, col);
            agg::mixed_timestamp((&raw const t).cast())
        }
        AggLeaf::Mixed => {
            let mut m = MaybeUninit::<Mixed>::uninit();
            obj::get_t_mixed(m.as_mut_ptr(), o, col);
            m.assume_init()
        }
    }
}

/// `template <typename T> void Query::aggregate(QueryStateBase&, ColKey) const`
pub(crate) unsafe fn aggregate(q: *const u8, st: *mut u8, col: i64, kind: AggLeaf) {
    if !has_conditions(q) && view(q).is_null() {
        agg::aggregate(table_ptr(q), st, col, kind);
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
                let o = obj::table_get_object(table_arrow(q), ie_get(keys, i));
                if (*children(pn)).len() == 0 || eval_object(q, &o) {
                    wr::<i64>(st, QS_KEY_OFFSET, o.key);
                    st_match_mixed(st, 0, obj_get_as_mixed(&o, col, kind));
                }
            }
        } else {
            let t = table_ptr(q);
            agg::with_leaf(t, kind, |_leaf, payload| {
                traverse_clusters(t, |cluster| {
                    let e = cluster_node_size(cluster);
                    set_cluster(pn, cluster);
                    cluster_init_leaf(cluster, col, payload);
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

macro_rules! query_aggregate_export {
    ($name:ident, $sym:literal, $kind:expr) => {
        #[export_name = $sym]
        pub unsafe extern "C-unwind" fn $name(q: *const u8, st: *mut u8, col: i64) {
            aggregate(q, st, col, $kind)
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
unsafe fn table_deref(q: *const u8) -> *const u8 {
    const_table_ref_deref(q.add(Q_TABLE).cast())
}

/// `std::optional<Mixed> Query::sum(ColKey) const`
#[export_name = "_ZNK5realm5Query3sumENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn sum(ret: *mut OptMixed, q: *const u8, col: i64) -> *mut OptMixed {
    agg::helper_sum(ret, table_deref(q), q, aggregate, col)
}
/// `std::optional<Mixed> Query::avg(ColKey, size_t*) const`
#[export_name = "_ZNK5realm5Query3avgENS_6ColKeyEPm"]
pub unsafe extern "C-unwind" fn avg(ret: *mut OptMixed, q: *const u8, col: i64, value_count: *mut usize) -> *mut OptMixed {
    agg::helper_avg(ret, table_deref(q), q, aggregate, col, value_count)
}
/// `std::optional<Mixed> Query::min(ColKey, ObjKey*) const`
#[export_name = "_ZNK5realm5Query3minENS_6ColKeyEPNS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn min(ret: *mut OptMixed, q: *const u8, col: i64, return_ndx: *mut i64) -> *mut OptMixed {
    agg::helper_minmax(ret, table_deref(q), q, aggregate, col, return_ndx, false)
}
/// `std::optional<Mixed> Query::max(ColKey, ObjKey*) const`
#[export_name = "_ZNK5realm5Query3maxENS_6ColKeyEPNS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn max(ret: *mut OptMixed, q: *const u8, col: i64, return_ndx: *mut i64) -> *mut OptMixed {
    agg::helper_minmax(ret, table_deref(q), q, aggregate, col, return_ndx, true)
}

// --- find -------------------------------------------------------------------------

/// A stack `ClusterTree::Iterator` (`~Iterator` = `~Cluster` on `m_leaf`).
struct CtIter([u64; L::ClusterTreeIterator_SIZE / 8]);
impl Drop for CtIter {
    fn drop(&mut self) {
        unsafe { cluster_d1(self.0.as_mut_ptr().cast::<u8>().add(L::ClusterTreeIterator_m_leaf)) }
    }
}

/// `ObjKey Query::find() const`
#[export_name = "_ZNK5realm5Query4findEv"]
pub unsafe extern "C-unwind" fn find(q: *const u8) -> i64 {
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
        if crate::table_view::table_view_size(tvp) > 0 {
            ret = crate::table_view::table_view_get_key(tvp, 0);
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
            let mut it = MaybeUninit::<[u64; L::ClusterTreeIterator_SIZE / 8]>::uninit();
            table_begin(it.as_mut_ptr().cast(), table_ptr(q));
            let mut it = CtIter(it.assume_init());
            let obj = ct_iterator_arrow(it.0.as_mut_ptr().cast()) as *const Obj;
            ret = (*obj).key;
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
                let end = cluster_node_size(cluster);
                set_cluster(node, cluster);
                let res = crate::query_engine::parent_node_find_first(node, 0, end);
                if res != NPOS {
                    key = get_real_key(cluster, res);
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
            crate::db::p_callback((&raw const ret).cast(), crate::replication::print_obj_key_cb),
            p_int(d),
        ]);
    }
    ret
}

/// `void Query::do_find_all(QueryStateBase&) const`
#[export_name = "_ZNK5realm5Query11do_find_allERNS_14QueryStateBaseE"]
pub unsafe extern "C-unwind" fn do_find_all(q: *const u8, st: *mut u8) {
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
            let sz = cluster_node_size(cluster);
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
                    let o = obj::table_get_object(table_arrow(q), key);
                    if eval_object(q, &o) && !st_match_mixed(st, 0, MIXED_NULL) {
                        break;
                    }
                }
            }
        } else {
            traverse_clusters(table_arrow(q), |cluster| {
                let e = cluster_node_size(cluster);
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

/// `TableView Query::find_all(size_t limit) const`
#[export_name = "_ZNK5realm5Query8find_allEm"]
pub unsafe extern "C-unwind" fn find_all(ret: *mut u8, q: *const u8, limit: usize) -> *mut u8 {
    table_view_from_query(ret, q, limit);
    let g = TvRet(ret);
    let o = ordering(q);
    if !o.is_null() {
        tv_apply_descriptor_ordering(ret, o);
    } else {
        tv_do_sync(ret);
    }
    g.release();
    ret
}

/// `TableView Query::find_all(const DescriptorOrdering&) const`
#[export_name = "_ZNK5realm5Query8find_allERKNS_18DescriptorOrderingE"]
pub unsafe extern "C-unwind" fn find_all_ordering(ret: *mut u8, q: *const u8, descriptor: *const u8) -> *mut u8 {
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
    tv_apply_descriptor_ordering(ret, descriptor);
    g.release();
    ret
}

// --- count ------------------------------------------------------------------------

/// `size_t Query::do_count(size_t limit) const`
#[export_name = "_ZNK5realm5Query8do_countEm"]
pub unsafe extern "C-unwind" fn do_count(q: *const u8, limit: usize) -> usize {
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
                    let o = obj::table_get_object(table_arrow(q), ie_get(keys, i));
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
                let e = cluster_node_size(cluster);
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

/// `size_t Query::count() const`
#[export_name = "_ZNK5realm5Query5countEv"]
pub unsafe extern "C-unwind" fn count(q: *const u8) -> usize {
    if !table_valid(q) {
        return 0;
    }
    do_count(q, usize::MAX)
}

/// `size_t Query::count(const DescriptorOrdering&) const`
#[export_name = "_ZNK5realm5Query5countERKNS_18DescriptorOrderingE"]
pub unsafe extern "C-unwind" fn count_ordering(q: *const u8, descriptor: *const u8) -> usize {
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
    tv_apply_descriptor_ordering(tvp, descriptor);
    let n = crate::table_view::table_view_size(tvp);
    drop(g);
    n
}

/// `size_t Query::remove() const`
#[export_name = "_ZNK5realm5Query6removeEv"]
pub unsafe extern "C-unwind" fn remove(q: *const u8) -> usize {
    let mut tv = [0u64; L::TableView_SIZE / 8];
    let tvp: *mut u8 = tv.as_mut_ptr().cast();
    find_all(tvp, q, usize::MAX);
    let g = TvRet(tvp);
    let rows = crate::table_view::table_view_size(tvp);
    tv_clear(tvp);
    drop(g);
    rows
}

/// `size_t Query::find_internal(size_t start, size_t end) const`
#[export_name = "_ZNK5realm5Query13find_internalEmm"]
pub unsafe extern "C-unwind" fn find_internal(q: *const u8, start: usize, mut end: usize) -> usize {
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

// --- descriptions -------------------------------------------------------------------

/// `std::string Query::validate() const`
#[export_name = "_ZNK5realm5Query8validateB5cxx11Ev"]
pub unsafe extern "C-unwind" fn validate(ret: *mut u8, q: *const u8) -> *mut u8 {
    if (*groups(q)).len() == 0 {
        std_string_from_bytes(ret, b"");
        return ret;
    }
    let err = q.add(Q_ERROR);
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

/// `std::string Query::get_description(util::serializer::SerialisationState&) const`
#[export_name = "_ZNK5realm5Query15get_descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn get_description_state(ret: *mut u8, q: *const u8, state: *mut u8) -> *mut u8 {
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
        ordering_get_description(d.p(), o, table(q));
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
pub unsafe extern "C-unwind" fn get_description(ret: *mut u8, q: *const u8) -> *mut u8 {
    let mut state = SerState::new(table_get_parent_group(table_arrow(q)));
    get_description_state(ret, q, state.p())
}

/// `std::string Query::get_description_safe() const noexcept`
#[export_name = "_ZNK5realm5Query20get_description_safeB5cxx11Ev"]
pub unsafe extern "C" fn get_description_safe(ret: *mut u8, q: *const u8) -> *mut u8 {
    let caught = catch_exception(
        || unsafe {
            get_description(ret, q);
        },
        |e| unsafe {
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

// --- versions -------------------------------------------------------------------------

/// `ParentNode::get_link_dependencies(std::vector<TableKey>&) const`
unsafe fn get_link_dependencies(mut node: *const u8, tables: *mut u8) {
    while !node.is_null() {
        v_collect_dependencies(node, tables);
        node = rd(node, PN_CHILD);
    }
}

/// `void Query::get_outside_versions(TableVersions&) const`
#[export_name = "_ZNK5realm5Query20get_outside_versionsERNS_13TableVersionsE"]
pub unsafe extern "C-unwind" fn get_outside_versions(q: *const u8, versions: *mut u8) {
    if !table_valid(q) {
        return;
    }
    let t = table_ptr(q);
    let keys = &mut *(q.add(Q_TABLE_KEYS) as *mut CxxVec<4>);
    if keys.len() == 0 {
        keys.push(&rd::<[u8; 4]>(t, L::Table_m_key));
        let root = root_node(q);
        if !root.is_null() {
            get_link_dependencies(root, (keys as *mut CxxVec<4>).cast());
        }
    }
    crate::table_view::versions_emplace(versions, rd(t, L::Table_m_key), allocator_get_content_version(t));
    let g = table_get_parent_group(t);
    if !g.is_null() {
        let n = keys.len();
        for i in 1..n {
            let key = *((*(q.add(Q_TABLE_KEYS) as *const CxxVec<4>)).begin as *const u32).add(i);
            let tr = group_get_table(g, key);
            let version = allocator_get_content_version(table_ref_arrow(&tr));
            crate::table_view::versions_emplace(versions, key, version);
        }
    }
    let v = view(q);
    if !v.is_null() {
        let f: unsafe extern "C-unwind" fn(*const u8, *mut u8) = core::mem::transmute(vslot(v, VS_OL_GET_DEPENDENCIES));
        f(v, versions);
    }
}

/// `TableVersions Query::sync_view_if_needed() const`
#[export_name = "_ZNK5realm5Query19sync_view_if_neededEv"]
pub unsafe extern "C-unwind" fn sync_view_if_needed(ret: *mut u8, q: *const u8) -> *mut u8 {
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
struct VersionsRet(*mut u8);
impl Drop for VersionsRet {
    fn drop(&mut self) {
        unsafe { super::inline::vec_free(self.0) }
    }
}
