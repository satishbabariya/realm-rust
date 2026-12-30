//! Derived Results and their queries: `do_get_query`, `get_query`,
//! `get_tableview`, `clear`, `sort`, `filter`, `limit`, `apply_ordering`,
//! `distinct`, `filter_by_method`, `snapshot`,
//! `prepare_async`, `add_notification_callback`, `import_copy_into_realm`
//! and `freeze`, plus the key path parser behind `sort`/`distinct` by name.


use crate::table::Table;
use super::access::{is_object_type, results_do_get_type, results_ensure_up_to_date, results_validate_read, results_validate_write};
use super::*;
use crate::cxx::{operator_delete, operator_new};
use crate::object_store::collection_notifier::{Callback, NotificationToken};
use crate::object_store::deep_change_checker::KeyPathArray;
use crate::object_store::results::helpers::{sp_copy, vdelete};
use core::mem::MaybeUninit;
use core::ptr::null_mut;
use crate::object_store::results_notifier::{list_results_notifier, results_notifier};
use crate::object_store::shared_realm::{
    R_COORD, can_deliver_notifications as realm_can_deliver_notifications, transaction as realm_transaction,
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
    #[link_name = "_ZTVN5realm16FilterDescriptorE"]
    static VT_FILTER_DESCRIPTOR: [usize; 0];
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
        set_notifier(r, None);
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
pub unsafe extern "C-unwind" fn results_prepare_async(r: *mut u8, force: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let force = force as u8 != 0;
        if notifier(r).is_some() {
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
        let new = if is_object_type(results_do_get_type(r)) {
            results_notifier(r) // Throws
        } else {
            list_results_notifier(r) // Throws
        };
        set_notifier(r, Some(NotifierHandle::new(new.clone())));
        realm_coordinator_register_notifier(rd(realm(r), R_COORD), new); // Throws
    }
}

/// `add_notification_callback(callback, key_paths)`
///
/// # Safety
///
/// `r` points to a live `Results`.
pub(crate) unsafe fn results_add_notification_callback(
    r: *mut u8,
    callback: Callback,
    key_paths: Option<KeyPathArray>,
) -> NotificationToken {
    // SAFETY: same contract.
    let notifier = unsafe {
        results_prepare_async(r, 1); // Throws
        notifier(r)
    };
    notifier.expect("a callback needs a notifier").add_callback(callback, key_paths) // Throws
}

// ---------------------------------------------------------------------------
// Freezing
// ---------------------------------------------------------------------------

/// `Results Results::import_copy_into_realm(std::shared_ptr<Realm> const&)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`. `target` points to a live object of its C++ type.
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
