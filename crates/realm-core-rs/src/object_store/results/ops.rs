//! Derived Results and their queries: `do_get_query`, `get_query`,
//! `get_tableview`, `clear`, `sort`, `filter`, `limit`, `apply_ordering`,
//! `distinct`, `filter_by_method`, `sectioned_results`, `snapshot`,
//! `prepare_async`, `add_notification_callback`, `import_copy_into_realm`
//! and `freeze`, plus the key path parser behind `sort`/`distinct` by name.


use crate::table::Table;
use super::access::{is_object_type, results_do_get_type, results_ensure_up_to_date, results_validate_read, results_validate_write};
use super::*;
use crate::cxx::{operator_delete, operator_new, PendingException};
use crate::db::{p_bytes, p_string, LocalString, Printable};
use crate::object_store::object::{token_for_new_callback, OptKeyPathsRepr};
use crate::object_store::object_schema::type_string;
use crate::object_store::results_notifier::{sp_copy, vdelete};
use crate::object_store::schema::{string_for_property_type, OS_NAME, P_COLUMN_KEY, P_OBJECT_TYPE, P_TYPE};
use crate::serializer::s_bytes;
use crate::sort_descriptor::{bv_deallocate, bv_push_back, bv_reserve, veck_destroy, veck_emplace_back, vveck_destroy, vveck_reserve};
use crate::string_data::StringData;
use core::mem::MaybeUninit;
use core::ptr::null_mut;
use crate::object_store::object_schema::{
    property_for_name_const as property_for_name,
    property_for_public_name_const as property_for_public_name,
};
use crate::object_store::results::access::{results_get_object_schema, results_get_type};
use crate::object_store::results_notifier::{
    list_results_notifier_ctor1 as list_results_notifier_ctor,
    results_notifier_ctor1 as results_notifier_ctor,
};
use crate::object_store::shared_realm::{
    can_deliver_notifications as realm_can_deliver_notifications, transaction as realm_transaction,
};
use crate::query::q::query_and_query_move as query_and_query;
use crate::query::q_exec::find_all as query_find_all;
use crate::set::lnk_set::LnkSet;
use crate::sort_descriptor::ordering_will_apply_limit;
use crate::table::objects::clear as table_clear;
use crate::table_ref::const_table_ref_deref;
use crate::table_view::TableView;
use crate::object_store::shared_realm::coordinator::notify::register_notifier as realm_coordinator_register_notifier;
use crate::transaction::import::{
    import_copy_of_collection as transaction_import_copy_of,
    import_copy_of_query as tr_import_query, import_copy_of_table_view as tr_import_tv,
};
use crate::query::q::{
    query_c1_list_ptr as query_ctor_obj_list, query_c1_owned_tv as query_ctor_table_view,
    query_c1_tv as query_ctor_table,
};

// Some of these symbols are declared elsewhere in the crate with other
// (ABI-identical) Rust mirrors of the same C++ types.
extern "C" {
    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
    #[link_name = "_ZTIN5realm14CollectionBaseE"]
    static TI_COLLECTION_BASE: [usize; 0];
    #[link_name = "_ZTIN5realm6LnkLstE"]
    static TI_LNK_LST: [usize; 0];
    #[link_name = "_ZTIN5realm6LnkSetE"]
    static TI_LNK_SET: [usize; 0];
    #[link_name = "_ZTVN5realm15LimitDescriptorE"]
    static VT_LIMIT_DESCRIPTOR: [usize; 0];
    #[link_name = "_ZTVN5realm18DistinctDescriptorE"]
    static VT_DISTINCT_DESCRIPTOR: [usize; 0];
    #[link_name = "_ZTVN5realm16FilterDescriptorE"]
    static VT_FILTER_DESCRIPTOR: [usize; 0];
    #[link_name = "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm5_impl15ResultsNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static VT_SP_RESULTS_NOTIFIER: [usize; 0];
    #[link_name = "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm5_impl19ListResultsNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static VT_SP_LIST_RESULTS_NOTIFIER: [usize; 0];
}

/// `CollectionBase::clone_as_obj_list()` (byte offset into the vtable).
const VS_CB_CLONE_AS_OBJ_LIST: usize = 0xc0;
/// `CollectionBase::clear()`
const VS_CB_CLEAR: usize = 0x60;
/// `TableView::m_query` (an `optional<Query>`) and its engaged flag.
const TV_QUERY: usize = L::TableView_m_query;
const TV_QUERY_ENGAGED: usize = TV_QUERY + L::Query_SIZE;
/// `PayloadPolicy::Copy` as `import_copy_into_realm` passes it.
const PAYLOAD_COPY: i32 = 0;
/// `make_shared` control blocks: `_Sp_counted_ptr_inplace<ResultsNotifier>`
/// and `<ListResultsNotifier>`, the object at +16.
const RESULTS_NOTIFIER_BLOCK: usize = 0x478;
const LIST_RESULTS_NOTIFIER_BLOCK: usize = 0x2f8;
const SP_COUNTS_ONE: u64 = 0x1_0000_0001;

type QueryBuf = MaybeUninit<[u64; L::Query_SIZE / 8]>;
type OrderingBuf = MaybeUninit<[u64; L::DescriptorOrdering_SIZE / 8]>;

/// Destroys the `Query` at this address at scope exit.
struct QueryAt(*mut u8);
impl Drop for QueryAt {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe { query_d1(self.0) }
    }
}
/// Destroys the `DescriptorOrdering` at this address at scope exit.
struct OrderingAt(*mut u8);
impl Drop for OrderingAt {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe { ordering_d1(self.0) }
    }
}
/// A `shared_ptr` temporary, released at scope exit.
struct Sp([usize; 2]);
impl Drop for Sp {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe { sp_destroy(self.0.as_mut_ptr().cast()) }
    }
}
impl Sp {
    /// # Safety
    ///
    /// `src` points to a live `Results`.
    unsafe fn copy_of(src: *const u8) -> Sp {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let mut s = Sp([0, 0]);
            sp_copy(s.0.as_mut_ptr().cast(), src);
            s
        }
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
/// A `unique_ptr<polymorphic>` temporary, deleted (virtual `D0`) at scope exit.
struct UPtr(*mut u8);
impl Drop for UPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the guard is armed only while it owns what it releases.
            unsafe { vdelete(self.0) }
        }
    }
}

/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
unsafe fn own_ref(r: *const u8) -> TableRefRepr {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(const_table_ref_arrow(r.add(R_TABLE).cast()), L::Table_m_own_ref)
    }
}

// ---------------------------------------------------------------------------
// Queries and table views
// ---------------------------------------------------------------------------

/// `Query Results::do_get_query() const`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results12do_get_queryEv"]
pub unsafe extern "C-unwind" fn results_do_get_query(ret: *mut u8, r: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_validate_read(r);
        match mode(r) {
            MODE_TABLE => query_ctor_table(ret, own_ref(r), null_mut()),
            MODE_COLLECTION => {
                let coll = collection(r);
                let mut list = UPtr(null_mut());
                let clone: unsafe extern "C-unwind" fn(*mut *mut u8, *const u8) -> *mut *mut u8 =
                    core::mem::transmute(vfn(coll, VS_CB_CLONE_AS_OBJ_LIST));
                clone(&mut list.0, coll);
                if !list.0.is_null() {
                    query_ctor_obj_list(ret, own_ref(r), &mut list.0);
                } else {
                    query_copy(ret, r.add(R_QUERY));
                }
            }
            _ => {
                if const_table_ref_bool(r.add(R_QUERY + L::Query_m_table).cast()) {
                    query_copy(ret, r.add(R_QUERY));
                } else if rd::<u8>(r, R_TV + TV_QUERY_ENGAGED) != 0 {
                    query_copy(ret, r.add(R_TV + TV_QUERY));
                } else {
                    // Query(m_table, std::make_unique<TableView>(m_table_view))
                    if policy(r) == POLICY_AUTO {
                        TableView::from_ptr(r.add(R_TV)).sync_if_needed();
                    }
                    let p = operator_new(L::TableView_SIZE);
                    {
                        struct Raw(*mut u8);
                        impl Drop for Raw {
                            fn drop(&mut self) {
                                // SAFETY: the guard is armed only while it owns what it releases.
                                unsafe { operator_delete(self.0, L::TableView_SIZE) }
                            }
                        }
                        let raw = Raw(p);
                        table_view_copy(p, r.add(R_TV));
                        core::mem::forget(raw);
                    }
                    let mut tv = UPtr(p);
                    query_ctor_table_view(ret, table_ref(r), &mut tv.0);
                }
            }
        }
        ret
    }
}

/// `Query Results::get_query() const`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results9get_queryEv"]
pub unsafe extern "C-unwind" fn results_get_query(ret: *mut u8, r: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = ResultsLock::new(r);
        results_do_get_query(ret, r)
    }
}

/// `TableView Results::get_tableview()`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results13get_tableviewEv"]
pub unsafe extern "C-unwind" fn results_get_tableview(ret: *mut u8, r: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = ResultsLock::new(r);
        results_validate_read(r);
        results_ensure_up_to_date(r, EVALUATE_NORMAL);
        match mode(r) {
            MODE_QUERY | MODE_TABLE_VIEW => table_view_copy(ret, r.add(R_TV)),
            m => {
                let mut q = QueryBuf::uninit();
                let qp = q.as_mut_ptr().cast::<u8>();
                if m == MODE_TABLE {
                    query_ctor_table(qp, own_ref(r), null_mut());
                } else {
                    results_do_get_query(qp, r);
                }
                let q = QueryAt(qp);
                query_find_all(ret, q.0, usize::MAX);
            }
        }
        ret
    }
}

/// `void Results::clear()`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results5clearEv"]
pub unsafe extern "C-unwind" fn results_clear(r: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = ResultsLock::new(r);
        results_validate_write(r);
        results_ensure_up_to_date(r, EVALUATE_NORMAL);
        match mode(r) {
            MODE_TABLE => table_clear(Table::from_ptr(const_table_ref_deref(r.add(R_TABLE).cast()).cast_mut())),
            MODE_QUERY | MODE_TABLE_VIEW => match policy(r) {
                POLICY_AUTO => TableView::from_ptr(r.add(R_TV)).clear(),
                POLICY_ASYNC_ONLY | POLICY_NEVER => {
                    // A frozen Results' size() must not change: clear a copy.
                    let mut tv = MaybeUninit::<[u64; L::TableView_SIZE / 8]>::uninit();
                    let tp = tv.as_mut_ptr().cast::<u8>();
                    table_view_copy(tp, r.add(R_TV));
                    struct Tv(*mut u8);
                    impl Drop for Tv {
                        fn drop(&mut self) {
                            // SAFETY: the guard is armed only while it owns what it releases.
                            unsafe { table_view_d1(self.0) }
                        }
                    }
                    let copy = Tv(tp);
                    TableView::from_ptr(copy.0).clear();
                }
                _ => {}
            },
            MODE_COLLECTION => {
                let coll = collection(r);
                if !coll.is_null() {
                    let ti_base = (&raw const TI_COLLECTION_BASE).cast::<u8>();
                    let list = __dynamic_cast(coll, ti_base, (&raw const TI_LNK_LST).cast(), 0);
                    if !list.is_null() {
                        crate::lst::lnk_lst::LnkLst::from_ptr(list).remove_all_target_rows();
                        return;
                    }
                    let set = __dynamic_cast(coll, ti_base, (&raw const TI_LNK_SET).cast(), 0);
                    if !set.is_null() {
                        LnkSet::from_ptr(set).remove_all_target_rows();
                        return;
                    }
                }
                let clear: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(coll, VS_CB_CLEAR));
                clear(coll);
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Derived Results
// ---------------------------------------------------------------------------

/// The common tail of `sort`, `limit`, `apply_ordering`, `distinct` and
/// `filter_by_method`: `new_order` is moved into the by-value parameter, then
/// `Results(m_realm, m_collection, std::move(new_order))` for a collection,
/// else `Results(m_realm, do_get_query(), std::move(new_order))`.
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`. `new_order` points to a live object of its C++ type.
unsafe fn derive(ret: *mut u8, r: *const u8, new_order: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut param = OrderingBuf::uninit();
        let pp = param.as_mut_ptr().cast::<u8>();
        ordering_move(pp, new_order);
        let _param = OrderingAt(pp);
        if mode(r) == MODE_COLLECTION {
            let mut coll = Sp::copy_of(r.add(R_COLLECTION));
            let mut realm = Sp::copy_of(r.add(R_REALM));
            results_collection_c1(ret, realm.ptr(), coll.ptr(), pp);
            drop(realm);
            drop(coll);
        } else {
            let mut q = QueryBuf::uninit();
            let qp = q.as_mut_ptr().cast::<u8>();
            results_do_get_query(qp, r);
            let q = QueryAt(qp);
            let mut realm = Sp::copy_of(r.add(R_REALM));
            results_query_c1(ret, realm.ptr(), q.0, pp);
            drop(realm);
            drop(q);
        }
    }
}

/// `DescriptorOrdering new_order = m_descriptor_ordering;`
///
/// # Safety
///
/// `r` points to a live `Results`.
unsafe fn copy_ordering(buf: &mut OrderingBuf, r: *const u8) -> OrderingAt {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = buf.as_mut_ptr().cast::<u8>();
        ordering_copy(p, r.add(R_ORDERING));
        OrderingAt(p)
    }
}

/// `Results Results::sort(SortDescriptor&&) const`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`. `sort` points to a live object of its C++ type.
#[export_name = "_ZNK5realm7Results4sortEONS_14SortDescriptorE"]
pub unsafe extern "C-unwind" fn results_sort(ret: *mut u8, r: *const u8, sort: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = ResultsLock::new(r);
        let mut buf = OrderingBuf::uninit();
        let new_order = copy_ordering(&mut buf, r);
        append_sort_copy(new_order.0, sort);
        derive(ret, r, new_order.0);
        ret
    }
}

/// `Results Results::limit(size_t) const`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results5limitEm"]
pub unsafe extern "C-unwind" fn results_limit(ret: *mut u8, r: *const u8, max_count: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = ResultsLock::new(r);
        let mut buf = OrderingBuf::uninit();
        let new_order = copy_ordering(&mut buf, r);
        let mut limit = [0usize; L::LimitDescriptor_SIZE / 8];
        limit[0] = (&raw const VT_LIMIT_DESCRIPTOR).cast::<u8>().wrapping_add(16) as usize;
        limit[L::LimitDescriptor_m_limit / 8] = max_count;
        crate::sort_descriptor::ordering_append_limit(new_order.0, limit.as_mut_ptr().cast());
        derive(ret, r, new_order.0);
        ret
    }
}

/// `Results Results::apply_ordering(DescriptorOrdering&&)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`. `ordering` points to a live object of its C++ type.
#[export_name = "_ZN5realm7Results14apply_orderingEONS_18DescriptorOrderingE"]
pub unsafe extern "C-unwind" fn results_apply_ordering(ret: *mut u8, r: *mut u8, ordering: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = ResultsLock::new(r);
        let mut buf = OrderingBuf::uninit();
        let new_order = copy_ordering(&mut buf, r);
        crate::sort_descriptor::ordering_append_move(new_order.0, ordering);
        derive(ret, r, new_order.0);
        ret
    }
}

/// `Results Results::distinct(DistinctDescriptor&&) const`: the ordering is
/// built before the lock is taken.
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`. `uniqueness` points to a live object of its C++ type.
#[export_name = "_ZNK5realm7Results8distinctEONS_18DistinctDescriptorE"]
pub unsafe extern "C-unwind" fn results_distinct(ret: *mut u8, r: *const u8, uniqueness: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut buf = OrderingBuf::uninit();
        let new_order = copy_ordering(&mut buf, r);
        {
            // The by-value DistinctDescriptor parameter, moved from `uniqueness`.
            let mut param = [0usize; L::DistinctDescriptor_SIZE / 8];
            let pp = param.as_mut_ptr().cast::<u8>();
            let keys = L::ColumnsDescriptor_m_column_keys;
            *f::<*const u8>(pp, 0) = (&raw const VT_DISTINCT_DESCRIPTOR).cast::<u8>().wrapping_add(16);
            *f::<[usize; 3]>(pp, keys) = rd(uniqueness, keys);
            *f::<[usize; 3]>(uniqueness, keys) = [0; 3];
            struct Param(*mut u8);
            impl Drop for Param {
                fn drop(&mut self) {
                    // SAFETY: the guard is armed only while it owns what it releases.
                    unsafe { vveck_destroy(self.0.add(L::ColumnsDescriptor_m_column_keys)) }
                }
            }
            let p = Param(pp);
            crate::sort_descriptor::ordering_append_distinct(new_order.0, p.0);
        }
        let _lock = ResultsLock::new(r);
        derive(ret, r, new_order.0);
        ret
    }
}

/// `std::function`'s destructor: `_M_manager(functor, functor, __destroy_functor)`.
///
/// # Safety
///
/// `fun` points to a live object of its C++ type.
unsafe fn std_function_destroy(fun: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let manager: usize = rd(fun, 16);
        if manager != 0 {
            let m: unsafe extern "C-unwind" fn(*mut u8, *const u8, i32) -> bool = core::mem::transmute(manager);
            m(fun, fun, 3);
        }
    }
}

/// `Results Results::filter_by_method(std::function<bool(const Obj&)>&&) const`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`. `predicate` points to a live object of its C++ type.
#[export_name = "_ZNK5realm7Results16filter_by_methodEOSt8functionIFbRKNS_3ObjEEE"]
pub unsafe extern "C-unwind" fn results_filter_by_method(ret: *mut u8, r: *const u8, predicate: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut buf = OrderingBuf::uninit();
        let new_order = copy_ordering(&mut buf, r);
        {
            // FilterDescriptor(std::move(predicate)): the function's move
            // constructor copies the invoker, and takes the rest only from a
            // non-empty source, which it then empties.
            let mut param = [0usize; L::FilterDescriptor_SIZE / 8];
            let pp = param.as_mut_ptr().cast::<u8>();
            let fun = pp.add(L::FilterDescriptor_m_predicate);
            *f::<*const u8>(pp, 0) = (&raw const VT_FILTER_DESCRIPTOR).cast::<u8>().wrapping_add(16);
            *f::<usize>(fun, 24) = rd(predicate, 24);
            if rd::<usize>(predicate, 16) != 0 {
                *f::<[usize; 3]>(fun, 0) = rd(predicate, 0);
                *f::<[usize; 2]>(predicate, 16) = [0, 0];
            }
            struct Param(*mut u8);
            impl Drop for Param {
                fn drop(&mut self) {
                    // SAFETY: the guard is armed only while it owns what it releases.
                    unsafe { std_function_destroy(self.0.add(L::FilterDescriptor_m_predicate)) }
                }
            }
            let p = Param(pp);
            crate::sort_descriptor::ordering_append_filter(new_order.0, p.0);
        }
        let _lock = ResultsLock::new(r);
        derive(ret, r, new_order.0);
        ret
    }
}

/// `Results Results::filter(Query&&) const`:
/// `Results(m_realm, get_query().and_query(std::move(q)), m_descriptor_ordering)`,
/// its arguments built right to left.
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`. `q` points to a live `Query`.
#[export_name = "_ZNK5realm7Results6filterEONS_5QueryE"]
pub unsafe extern "C-unwind" fn results_filter(ret: *mut u8, r: *const u8, q: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if ordering_will_apply_limit(r.add(R_ORDERING)) {
            crate::obj::throw_illegal_operation(b"Filtering a Results with a limit is not yet implemented");
        }
        let mut buf = OrderingBuf::uninit();
        let ordering = copy_ordering(&mut buf, r);
        let mut base = QueryBuf::uninit();
        let bp = base.as_mut_ptr().cast::<u8>();
        results_get_query(bp, r);
        let base = QueryAt(bp);
        let joined = query_and_query(base.0, q);
        let mut query = QueryBuf::uninit();
        let qp = query.as_mut_ptr().cast::<u8>();
        query_copy(qp, joined);
        let query = QueryAt(qp);
        let mut realm = Sp::copy_of(r.add(R_REALM));
        results_query_c1(ret, realm.ptr(), query.0, ordering.0);
        drop(realm);
        drop(query);
        drop(base);
        drop(ordering);
        ret
    }
}

// ---------------------------------------------------------------------------
// Key paths
// ---------------------------------------------------------------------------

/// `std::string util::format<StringData&, std::string>(const char*, StringData&, std::string&&)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `fmt` points to a live object of its C++ type. `a` points to a live object of its C++ type. `b` points to a live object of its C++ type.
#[export_name = "_ZN5realm4util6formatIJRNS_10StringDataENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEEEES9_PKcDpOT_"]
pub unsafe extern "C-unwind" fn util_format_sd_string(ret: *mut u8, fmt: *const u8, a: *const StringData, b: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let values = [p_bytes(core::slice::from_raw_parts((*a).data, (*a).size)), p_string(b)];
        crate::db::format_into(ret, core::ffi::CStr::from_ptr(fmt.cast()), &values);
        ret
    }
}

/// The `check` lambda's failure: `throw InvalidArgument(util::format("Cannot
/// sort on key path '%1': %2.", keypath, util::format(fmt, args...)))`.
///
/// # Safety
///
/// `keypath` is readable for its size.
#[cold]
unsafe fn keypath_error(keypath: StringData, fmt: &core::ffi::CStr, args: &[Printable]) -> ! {
    // SAFETY: the caller guarantees `keypath`; `pe` holds room for the exception.
    unsafe {
        use crate::exceptions::InvalidArgument as T;
        /// The thrown object's destructor.
        ///
        /// # Safety
        /// `p` points to a live `InvalidArgument`.
        unsafe extern "C" fn d1(p: *mut u8) {
            // SAFETY: the caller guarantees `p`.
            unsafe { T::d1(p) }
        }
        let pe = PendingException::new(L::Exception_SIZE);
        let mut detail = LocalString::format(fmt, args);
        let mut msg = LocalString::with(|p| {
            util_format_sd_string(p, c"Cannot sort on key path '%1': %2.".as_ptr().cast(), &keypath, detail.ptr());
        });
        let e = pe.ptr();
        {
            let m = msg.bytes();
            crate::exceptions::invalid_argument_c1(e, crate::error_codes::code::InvalidArgument, m.len(), m.as_ptr());
        }
        msg.destroy();
        detail.destroy();
        *(e as *mut *const u8) = (T::VTABLE.as_ptr() as *const u8).wrapping_add(16);
        pe.throw(T::TI.as_ptr().cast(), d1)
    }
}

const PT_FLAGS_U16: u16 = PT_FLAGS as u16;
const PT_DATA: u16 = 3;
const PT_LINKING_OBJECTS: u16 = 8;
const PT_DICTIONARY: u16 = 0x200;

/// # Safety
///
/// `s` is readable for its size during `'a`.
#[inline]
unsafe fn sd_bytes<'a>(s: StringData) -> &'a [u8] {
    // SAFETY: the caller guarantees `s`.
    unsafe {
        if s.size == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(s.data, s.size)
        }
    }
}

/// # Safety
///
/// `p` points to the live object it names. `end` points to a live object of its C++ type.
#[inline]
unsafe fn find(mut p: *const u8, end: *const u8, c: u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        while p != end && *p != c {
            p = p.add(1);
        }
        p
    }
}

/// `static std::vector<ExtendedColumnKey> parse_keypath(StringData keypath,
/// Schema const& schema, const ObjectSchema* object_schema)` into the
/// uninitialized vector `out`. The `check` lambda takes its format arguments
/// by value, so the object schema's name is copied for each check that names
/// it, whether or not the check fails.
///
/// # Safety
///
/// `out` points to a live object of its C++ type. `schema` points to a live object of its C++ type. `object_schema` points to a live object of its C++ type.
unsafe fn parse_keypath(out: *mut u8, keypath: StringData, schema: *const u8, mut object_schema: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut begin = keypath.data;
        let end = keypath.data.wrapping_add(keypath.size);
        if begin == end {
            keypath_error(keypath, c"missing property name", &[]);
        }
        *f::<[usize; 3]>(out, 0) = [0; 3];
        struct Indices(*mut u8);
        impl Drop for Indices {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { veck_destroy(self.0) }
            }
        }
        let indices = Indices(out);
        while begin != end {
            let sep = find(begin, end, b'.');
            if !(sep != begin && sep.add(1) != end) {
                keypath_error(keypath, c"missing property name", &[]);
            }
            let mut key = StringData { data: begin, size: sep as usize - begin as usize };
            let mut index = LocalString::from_bytes(&[]);
            let begin_key = find(begin, sep, b'[');
            if begin_key != sep {
                let end_key = find(begin_key, sep, b']');
                if end_key == sep {
                    keypath_error(keypath, c"missing ']'", &[]);
                }
                let fresh = LocalString::from_bytes(core::slice::from_raw_parts(begin_key.add(1), end_key as usize - begin_key as usize - 1));
                index.destroy();
                index = fresh;
                key = StringData { data: begin, size: begin_key as usize - begin as usize };
            }
            begin = sep.add((sep != end) as usize);

            let mut prop = property_for_public_name(object_schema, key.data, key.size);
            if prop.is_null() {
                prop = property_for_name(object_schema, key.data, key.size);
            }
            let name_copy = || LocalString::from_bytes(s_bytes(object_schema.add(OS_NAME)));
            {
                let mut name = name_copy();
                if prop.is_null() {
                    keypath_error(keypath, c"property '%1.%2' does not exist", &[p_string(name.ptr()), p_bytes(sd_bytes(key))]);
                }
                name.destroy();
            }
            let ty: u16 = rd(prop, P_TYPE);
            let base = ty & !PT_FLAGS_U16;
            if ty & PT_DICTIONARY != 0 {
                if index.bytes().is_empty() {
                    keypath_error(keypath, c"missing dictionary key", &[]);
                }
            } else {
                let type_name = string_for_property_type(ty);
                let mut name = name_copy();
                let sortable = ty & PT_COLLECTION as u16 == 0 && base != PT_LINKING_OBJECTS && base != PT_DATA;
                if !sortable {
                    keypath_error(
                        keypath,
                        c"property '%1.%2' is of unsupported type '%3'",
                        &[p_string(name.ptr()), p_bytes(sd_bytes(key)), p_bytes(type_name)],
                    );
                }
                name.destroy();
            }
            let is_object = base == PT_OBJECT as u16;
            if is_object {
                let mut name = name_copy();
                if begin == end {
                    keypath_error(
                        keypath,
                        c"property '%1.%2' of type 'object' cannot be the final property in the key path",
                        &[p_string(name.ptr()), p_bytes(sd_bytes(key))],
                    );
                }
                name.destroy();
            } else {
                let mut ts = LocalString::with(|p| type_string(p, prop));
                let mut name = name_copy();
                if begin != end {
                    keypath_error(
                        keypath,
                        c"property '%1.%2' of type '%3' may only be the final property in the key path",
                        &[p_string(name.ptr()), p_bytes(sd_bytes(key)), p_string(ts.ptr())],
                    );
                }
                name.destroy();
                ts.destroy();
            }

            let col: i64 = rd(prop, P_COLUMN_KEY);
            if index.bytes().is_empty() {
                veck_emplace_back(out, col, None);
            } else {
                let bytes = index.bytes();
                veck_emplace_back(out, col, Some(core::slice::from_raw_parts(bytes.as_ptr(), bytes.len())));
            }
            if is_object {
                let ot = s_bytes(prop.add(P_OBJECT_TYPE));
                object_schema = crate::object_store::schema::schema_find_name_const(schema, ot.as_ptr(), ot.len());
            }
            index.destroy();
        }
        core::mem::forget(indices);
    }
}

/// `string_for_property_type(type & ~PropertyType::Flags)` for the
/// non-object `sort`/`distinct` errors.
fn base_type_name(ty: u32) -> &'static [u8] {
    string_for_property_type((ty & !PT_FLAGS) as u16)
}

/// The by-name `sort`/`distinct` checks for a Results of primitives.
///
/// # Safety
///
/// `first` points to the first of `count` live elements.
unsafe fn check_self_keypath(count: usize, first: *const u8, ty: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if count != 1 {
            crate::obj::throw_invalid_argument_fmt(
                crate::error_codes::code::InvalidArgument,
                c"Cannot sort array of '%1' on more than one key path",
                &[p_bytes(base_type_name(ty))],
            );
        }
        if s_bytes(first) != b"self" {
            crate::obj::throw_invalid_argument_fmt(
                crate::error_codes::code::InvalidArgument,
                c"Cannot sort on key path '%1': arrays of '%2' can only be sorted on 'self'",
                &[p_string(first), p_bytes(base_type_name(ty))],
            );
        }
    }
}

/// `std::vector<std::vector<ExtendedColumnKey>>` and `std::vector<bool>`
/// locals, destroyed at scope exit.
struct KeysVec([usize; 3]);
impl Drop for KeysVec {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe { vveck_destroy(self.0.as_mut_ptr().cast()) }
    }
}
struct BoolVec([usize; 5]);
impl Drop for BoolVec {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe { bv_deallocate(self.0.as_mut_ptr().cast()) }
    }
}
/// A `SortDescriptor` temporary, destroyed at scope exit.
struct SortAt(*mut u8);
impl Drop for SortAt {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe {
            bv_deallocate(self.0.add(L::SortDescriptor_m_ascending));
            vveck_destroy(self.0.add(L::ColumnsDescriptor_m_column_keys));
        }
    }
}

/// `std::vector<std::vector<ExtendedColumnKey>>` push_back of a moved vector
/// (capacity was reserved).
///
/// # Safety
///
/// `keys` points to a live object of its C++ type.
unsafe fn keys_push(keys: *mut u8, v: [usize; 3]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let end: *mut [usize; 3] = rd(keys, 8);
        *end = v;
        *f::<*mut [usize; 3]>(keys, 8) = end.add(1);
    }
}

/// `sort({std::move(column_keys), std::move(ascending)})`: the
/// `SortDescriptor` temporary is built from by-value parameters moved from
/// the locals, then passed to `sort(SortDescriptor&&)`.
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
unsafe fn sort_by(ret: *mut u8, r: *const u8, keys: &mut KeysVec, asc: &mut BoolVec) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut kp = KeysVec(keys.0);
        keys.0 = [0; 3];
        let mut ap = BoolVec(asc.0);
        asc.0 = [0; 5];
        let mut sd = MaybeUninit::<[u64; L::SortDescriptor_SIZE / 8]>::uninit();
        let sp = sd.as_mut_ptr().cast::<u8>();
        crate::sort_descriptor::sort_descriptor_c1(sp, kp.0.as_mut_ptr().cast(), ap.0.as_mut_ptr().cast());
        let sd = SortAt(sp);
        results_sort(ret, r, sd.0);
        drop(sd);
        drop(ap);
        drop(kp);
    }
}

/// `Results Results::sort(std::vector<std::pair<std::string, bool>> const&) const`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`. `keypaths` points to a live object of its C++ type.
#[export_name = "_ZNK5realm7Results4sortERKSt6vectorISt4pairINSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEbESaIS9_EE"]
pub unsafe extern "C-unwind" fn results_sort_keypaths(ret: *mut u8, r: *const u8, keypaths: *const [usize; 3]) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        const PAIR: usize = L::StdString_SIZE + 8;
        let (b, e) = ((*keypaths)[0], (*keypaths)[1]);
        if b == e {
            results_copy_c1(ret, r);
            return ret;
        }
        let count = (e - b) / PAIR;
        let ty = results_get_type(r);
        if !is_object_type(ty) {
            check_self_keypath(count, b as *const u8, ty);
            // sort({{{}}, {keypaths[0].second}}): one empty key list, then the flag
            let mut keys = KeysVec([0; 3]);
            let outer = operator_new(L::StdVector_SIZE);
            core::ptr::write_bytes(outer, 0, L::StdVector_SIZE);
            keys.0 = [outer as usize, outer as usize + L::StdVector_SIZE, outer as usize + L::StdVector_SIZE];
            let mut asc = BoolVec([0; 5]);
            let word = operator_new(8) as *mut u64;
            *word = rd::<u8>(b as *const u8, L::StdString_SIZE) as u64 & 1;
            asc.0 = [word as usize, 0, word as usize, 1, word as usize + 8];
            sort_by(ret, r, &mut keys, &mut asc);
            return ret;
        }
        let mut keys = KeysVec([0; 3]);
        let mut asc = BoolVec([0; 5]);
        vveck_reserve(keys.0.as_mut_ptr().cast(), count);
        bv_reserve(asc.0.as_mut_ptr().cast(), count);
        let realm = realm(r);
        let mut p = b;
        while p != e {
            let path = s_bytes(p as *const u8);
            let schema = realm.add(REALM_SCHEMA);
            let os = results_get_object_schema(r);
            let mut v = [0usize; 3];
            parse_keypath(v.as_mut_ptr().cast(), StringData { data: path.as_ptr(), size: path.len() }, schema, os);
            keys_push(keys.0.as_mut_ptr().cast(), v);
            bv_push_back(asc.0.as_mut_ptr().cast(), rd::<u8>(p as *const u8, L::StdString_SIZE) & 1 != 0);
            p += PAIR;
        }
        sort_by(ret, r, &mut keys, &mut asc);
        ret
    }
}

/// `distinct({std::move(column_keys)})` / `distinct(DistinctDescriptor({{ColKey()}}))`.
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
unsafe fn distinct_by(ret: *mut u8, r: *const u8, keys: &mut KeysVec) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut kp = KeysVec(keys.0);
        keys.0 = [0; 3];
        let mut dd = [0usize; L::DistinctDescriptor_SIZE / 8];
        let dp = dd.as_mut_ptr().cast::<u8>();
        crate::sort_descriptor::columns_descriptor_c1(dp, kp.0.as_mut_ptr().cast());
        *f::<*const u8>(dp, 0) = (&raw const VT_DISTINCT_DESCRIPTOR).cast::<u8>().wrapping_add(16);
        struct Dd(*mut u8);
        impl Drop for Dd {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { vveck_destroy(self.0.add(L::ColumnsDescriptor_m_column_keys)) }
            }
        }
        let d = Dd(dp);
        results_distinct(ret, r, d.0);
        drop(d);
        drop(kp);
    }
}

/// `Results Results::distinct(std::vector<std::string> const&) const`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`. `keypaths` points to a live object of its C++ type.
#[export_name = "_ZNK5realm7Results8distinctERKSt6vectorINSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEESaIS7_EE"]
pub unsafe extern "C-unwind" fn results_distinct_keypaths(ret: *mut u8, r: *const u8, keypaths: *const [usize; 3]) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        const S: usize = L::StdString_SIZE;
        let (b, e) = ((*keypaths)[0], (*keypaths)[1]);
        if b == e {
            results_copy_c1(ret, r);
            return ret;
        }
        let count = (e - b) / S;
        let ty = results_get_type(r);
        if !is_object_type(ty) {
            check_self_keypath(count, b as *const u8, ty);
            // {{ColKey()}}: the initializer list's inner vector, copied into the
            // outer vector.
            let eck = L::ExtendedColumnKey_SIZE;
            let mut tmp = [0u64; L::ExtendedColumnKey_SIZE / 8];
            crate::sort_descriptor::eck_construct(tmp.as_mut_ptr().cast(), i64::MAX, None);
            let buf = operator_new(eck);
            crate::sort_descriptor::eck_do_uninit_copy(tmp.as_ptr().cast(), tmp.as_ptr().cast::<u8>().add(eck), buf);
            let mut inner = [buf as usize, buf as usize + eck, buf as usize + eck];
            let ip = inner.as_mut_ptr().cast::<u8>();
            struct Inner(*mut u8);
            impl Drop for Inner {
                fn drop(&mut self) {
                    // SAFETY: the guard is armed only while it owns what it releases.
                    unsafe { veck_destroy(self.0) }
                }
            }
            let inner_g = Inner(ip);
            let mut keys = KeysVec([0; 3]);
            let outer = operator_new(L::StdVector_SIZE);
            keys.0 = [outer as usize, outer as usize, outer as usize + L::StdVector_SIZE];
            {
                let nb = operator_new(eck);
                crate::sort_descriptor::eck_do_uninit_copy(buf, buf.add(eck), nb);
                *(outer as *mut [usize; 3]) = [nb as usize, nb as usize + eck, nb as usize + eck];
                keys.0[1] = outer as usize + L::StdVector_SIZE;
            }
            // The initializer list's backing vector lives to the end of the full
            // expression, so it is freed only after distinct() returns.
            distinct_by(ret, r, &mut keys);
            drop(inner_g);
            return ret;
        }
        let mut keys = KeysVec([0; 3]);
        vveck_reserve(keys.0.as_mut_ptr().cast(), count);
        let realm = realm(r);
        let mut p = b;
        while p != e {
            let path = s_bytes(p as *const u8);
            let schema = realm.add(REALM_SCHEMA);
            let os = results_get_object_schema(r);
            let mut v = [0usize; 3];
            parse_keypath(v.as_mut_ptr().cast(), StringData { data: path.as_ptr(), size: path.len() }, schema, os);
            keys_push(keys.0.as_mut_ptr().cast(), v);
            p += S;
        }
        distinct_by(ret, r, &mut keys);
        ret
    }
}

// ---------------------------------------------------------------------------
// Sectioned results
// ---------------------------------------------------------------------------

/// `SectionedResults Results::sectioned_results(SectionedResults::SectionKeyFunc&&)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`. `func` points to a live object of its C++ type.
#[export_name = "_ZN5realm7Results17sectioned_resultsEONS_4util14UniqueFunctionIFNS_5MixedES3_RKSt10shared_ptrINS_5RealmEEEEE"]
pub unsafe extern "C-unwind" fn results_sectioned_results_fn(ret: *mut u8, r: *mut u8, func: *mut *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut uf = UPtr(*func);
        *func = null_mut();
        let mut buf = ResultsBuf::new();
        let bp = buf.ptr();
        results_copy_c1(bp, r);
        let copy = ResultsAt(bp);
        crate::object_store::sectioned_results::sectioned_results_ctor1(ret, copy.0, &mut uf.0);
        drop(copy);
        drop(uf);
        ret
    }
}

/// `std::optional<StringData>`, passed in memory.
#[repr(C)]
pub struct OptStringData {
    data: *const u8,
    size: usize,
    engaged: u8,
}

/// `SectionedResults Results::sectioned_results(SectionedResultsOperator, std::optional<StringData>)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results17sectioned_resultsENS0_24SectionedResultsOperatorESt8optionalINS_10StringDataEE"]
pub unsafe extern "C-unwind" fn results_sectioned_results_op(ret: *mut u8, r: *mut u8, op: u32, prop: OptStringData) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let (data, size) = if prop.engaged != 0 { (prop.data, prop.size) } else { (core::ptr::null(), 0) };
        let mut buf = ResultsBuf::new();
        let bp = buf.ptr();
        results_copy_c1(bp, r);
        let copy = ResultsAt(bp);
        crate::object_store::sectioned_results::sectioned_results_op_ctor1(ret, copy.0, op, data, size);
        drop(copy);
        ret
    }
}

// ---------------------------------------------------------------------------
// Snapshots
// ---------------------------------------------------------------------------

/// `Results Results::snapshot() &&`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
#[export_name = "_ZNO5realm7Results8snapshotEv"]
pub unsafe extern "C-unwind" fn results_snapshot_rvalue(ret: *mut u8, r: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = ResultsLock::new(r);
        results_validate_read(r);
        let m = mode(r);
        if m == MODE_EMPTY || m > MODE_TABLE_VIEW {
            results_default_c1(ret);
            return ret;
        }
        if m == MODE_TABLE || m == MODE_COLLECTION {
            let mut q = QueryBuf::uninit();
            let qp = q.as_mut_ptr().cast::<u8>();
            results_do_get_query(qp, r);
            let q = QueryAt(qp);
            query_move_assign(r.add(R_QUERY), q.0);
            drop(q);
            if const_table_ref_bool(r.add(R_QUERY + L::Query_m_table).cast()) {
                set_mode(r, MODE_QUERY);
            }
        }
        results_ensure_up_to_date(r, EVALUATE_SNAPSHOT);
        handle_reset(r.add(R_NOTIFIER));
        if is_object_type(results_do_get_type(r)) {
            *f::<u32>(r, R_POLICY) = POLICY_NEVER;
        }
        results_move_c1(ret, r);
        ret
    }
}

/// `Results Results::snapshot() const&`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
#[export_name = "_ZNKR5realm7Results8snapshotEv"]
pub unsafe extern "C-unwind" fn results_snapshot(ret: *mut u8, r: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_validate_read(r);
        let mut buf = ResultsBuf::new();
        let bp = buf.ptr();
        results_copy_c1(bp, r);
        let clone = ResultsAt(bp);
        results_snapshot_rvalue(ret, clone.0);
        drop(clone);
        ret
    }
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

/// `void Results::prepare_async(ForCallback force)`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results13prepare_asyncENS_4util10TaggedBoolINS_11ForCallbackEEE"]
pub unsafe extern "C-unwind" fn results_prepare_async(r: *mut u8, force: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let force = force as u8 != 0;
        if !notifier(r).is_null() {
            return;
        }
        if !crate::object_store::shared_realm::verify_notifications_available(realm(r), u32::from(force)) {
            return;
        }
        if policy(r) == POLICY_NEVER {
            if force {
                crate::obj::throw_logic_error(
                    crate::error_codes::code::IllegalOperation,
                    b"Cannot create asynchronous query for snapshotted Results.",
                );
            }
            return;
        }
        if !force {
            // No implicit background updates that cannot be delivered, or that
            // would have nothing to run.
            if !realm_can_deliver_notifications(realm(r)) {
                return;
            }
            let o = r.add(R_ORDERING);
            if !const_table_ref_bool(r.add(R_QUERY + L::Query_m_table).cast())
                && rd::<usize>(o, L::DescriptorOrdering_m_descriptors) == rd::<usize>(o, L::DescriptorOrdering_m_descriptors + 8)
            {
                return;
            }
        }
        // m_notifier = std::make_shared<ListResultsNotifier or ResultsNotifier>(*this)
        let object = is_object_type(results_do_get_type(r));
        let (size, vt, ctor): (usize, *const u8, unsafe extern "C-unwind" fn(*mut u8, *mut u8)) = if object {
            (RESULTS_NOTIFIER_BLOCK, (&raw const VT_SP_RESULTS_NOTIFIER).cast(), results_notifier_ctor)
        } else {
            (LIST_RESULTS_NOTIFIER_BLOCK, (&raw const VT_SP_LIST_RESULTS_NOTIFIER).cast(), list_results_notifier_ctor)
        };
        let block = operator_new(size);
        {
            struct Block(*mut u8, usize);
            impl Drop for Block {
                fn drop(&mut self) {
                    // SAFETY: the guard is armed only while it owns what it releases.
                    unsafe { operator_delete(self.0, self.1) }
                }
            }
            let g = Block(block, size);
            *f::<u64>(block, 8) = SP_COUNTS_ONE;
            *f::<*const u8>(block, 0) = vt.wrapping_add(16);
            ctor(block.add(16), r);
            core::mem::forget(g);
        }
        let h = r.add(R_NOTIFIER);
        handle_reset(h);
        handle_assign(h, [block.add(16) as usize, block as usize]);
        let mut arg = Sp::copy_of(h);
        realm_coordinator_register_notifier((&raw mut arg.0).cast());
    }
}

/// `NotificationToken Results::add_notification_callback(CollectionChangeCallback,
/// std::optional<KeyPathArray>) &`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`. `callback` points to a live object of its C++ type. `key_paths` points to a live object of its C++ type.
#[export_name = "_ZNR5realm7Results25add_notification_callbackENS_24CollectionChangeCallbackESt8optionalISt6vectorIS3_ISt4pairINS_8TableKeyENS_6ColKeyEESaIS7_EESaIS9_EEE"]
pub unsafe extern "C-unwind" fn results_add_notification_callback(
    ret: *mut u8,
    r: *mut u8,
    callback: *mut [usize; 2],
    key_paths: *mut OptKeyPathsRepr,
) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_prepare_async(r, 1);
        token_for_new_callback(ret, r.add(R_NOTIFIER).cast(), callback, key_paths)
    }
}

// ---------------------------------------------------------------------------
// Freezing
// ---------------------------------------------------------------------------

/// `Results Results::import_copy_into_realm(std::shared_ptr<Realm> const&)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`. `target` points to a live object of its C++ type.
#[export_name = "_ZN5realm7Results22import_copy_into_realmERKSt10shared_ptrINS_5RealmEE"]
pub unsafe extern "C-unwind" fn results_import_copy_into_realm(ret: *mut u8, r: *mut u8, target: *const [usize; 2]) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = ResultsLock::new(r);
        if mode(r) == MODE_EMPTY {
            results_copy_c1(ret, r);
            return ret;
        }
        results_validate_read(r);
        let target_realm = (*target)[0] as *mut u8;
        match mode(r) {
            MODE_TABLE => {
                let t = { let s = table_ref(r); crate::transaction::import::import_copy_of_table(realm_transaction(target_realm), s.table, s.version) };
                let mut realm = Sp::copy_of(target.cast());
                results_table_c1(ret, realm.ptr(), t);
            }
            MODE_COLLECTION => {
                let mut coll = Sp([0, 0]);
                transaction_import_copy_of((&raw mut coll.0).cast(), realm_transaction(target_realm), collection(r));
                if coll.0[0] != 0 {
                    let mut buf = OrderingBuf::uninit();
                    let ordering = copy_ordering(&mut buf, r);
                    let mut coll_arg = Sp::copy_of(coll.ptr());
                    let mut realm = Sp::copy_of(target.cast());
                    results_collection_c1(ret, realm.ptr(), coll_arg.ptr(), ordering.0);
                    drop(realm);
                    drop(coll_arg);
                    drop(ordering);
                    drop(coll);
                } else {
                    // The collection is gone: an empty selection on the table.
                    drop(coll);
                    let mut buf = OrderingBuf::uninit();
                    let op = buf.as_mut_ptr().cast::<u8>();
                    ordering_default(op);
                    let ordering = OrderingAt(op);
                    let t = { let s = table_ref(r); crate::transaction::import::import_copy_of_table(realm_transaction(target_realm), s.table, s.version) };
                    let mut tv = MaybeUninit::<[u64; L::TableView_SIZE / 8]>::uninit();
                    let tp = tv.as_mut_ptr().cast::<u8>();
                    table_view_from_table(tp, t);
                    struct Tv(*mut u8);
                    impl Drop for Tv {
                        fn drop(&mut self) {
                            // SAFETY: the guard is armed only while it owns what it releases.
                            unsafe { table_view_d1(self.0) }
                        }
                    }
                    let tv = Tv(tp);
                    let mut realm = Sp::copy_of(target.cast());
                    results_table_view_c1(ret, realm.ptr(), tv.0, ordering.0);
                    drop(realm);
                    drop(tv);
                    drop(ordering);
                }
            }
            MODE_QUERY => {
                let mut buf = OrderingBuf::uninit();
                let ordering = copy_ordering(&mut buf, r);
                // unique_ptr<Query>: Query has no virtual destructor.
                struct QueryPtr(*mut u8);
                impl Drop for QueryPtr {
                    fn drop(&mut self) {
                        if !self.0.is_null() {
                            // SAFETY: the guard is armed only while it owns what it releases.
                            unsafe {
                                query_d1(self.0);
                                crate::cxx::operator_delete(self.0, L::Query_SIZE);
                            }
                        }
                    }
                }
                let mut imported = QueryPtr(null_mut());
                tr_import_query(&mut imported.0, realm_transaction(target_realm), r.add(R_QUERY), PAYLOAD_COPY);
                let mut q = QueryBuf::uninit();
                let qp = q.as_mut_ptr().cast::<u8>();
                query_copy(qp, imported.0);
                let q = QueryAt(qp);
                let mut realm = Sp::copy_of(target.cast());
                results_query_c1(ret, realm.ptr(), q.0, ordering.0);
                drop(realm);
                drop(q);
                drop(imported);
                drop(ordering);
            }
            _ => {
                let mut buf = OrderingBuf::uninit();
                let ordering = copy_ordering(&mut buf, r);
                let mut imported = UPtr(null_mut());
                let transaction = crate::transaction::Transaction::from_ptr(realm_transaction(target_realm));
                let view = TableView::from_ptr(r.add(R_TV));
                tr_import_tv((&raw mut imported.0).cast(), transaction, view, PAYLOAD_COPY);
                let mut tv = MaybeUninit::<[u64; L::TableView_SIZE / 8]>::uninit();
                let tp = tv.as_mut_ptr().cast::<u8>();
                table_view_copy(tp, imported.0);
                struct Tv(*mut u8);
                impl Drop for Tv {
                    fn drop(&mut self) {
                        // SAFETY: the guard is armed only while it owns what it releases.
                        unsafe { table_view_d1(self.0) }
                    }
                }
                let tv = Tv(tp);
                let mut realm = Sp::copy_of(target.cast());
                let mut results = ResultsBuf::new();
                let rp = results.ptr();
                results_table_view_c1(rp, realm.ptr(), tv.0, ordering.0);
                let results = ResultsAt(rp);
                drop(realm);
                drop(tv);
                drop(imported);
                drop(ordering);
                super::access::results_evaluate_query_if_needed(results.0, 0);
                results_move_c1(ret, results.0);
                drop(results);
            }
        }
        ret
    }
}

/// `Results Results::freeze(std::shared_ptr<Realm> const&)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`. `frozen` points to a live object of its C++ type.
#[export_name = "_ZN5realm7Results6freezeERKSt10shared_ptrINS_5RealmEE"]
pub unsafe extern "C-unwind" fn results_freeze(ret: *mut u8, r: *mut u8, frozen: *const [usize; 2]) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_import_copy_into_realm(ret, r, frozen)
    }
}
