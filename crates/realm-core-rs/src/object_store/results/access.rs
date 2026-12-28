//! Validation, evaluation (`ensure_up_to_date`), size and element access:
//! `get_any`, `get_list`, `get_dictionary`, `get_dictionary_element`,
//! `index_of` and the `get`/`first`/`last`/`try_get` instantiations.


use crate::table::Table;
use super::*;
use crate::collection_parent::elem::{self, Elem};
use crate::collection_parent::M;
use crate::cxx::{operator_delete, operator_new, PendingException};
use crate::db::{sp_release, throw_stale_accessor, throw_wrong_transaction_state};
use crate::obj::Obj;
use crate::object_store::results_notifier::{sp_copy, table_view_move_assign, TvAt, TvBuf};
use crate::string_data::StringData;
use core::sync::atomic::Ordering;
use crate::cluster::cluster_d1;
use crate::cluster_tree::{
    iterator_copy_c1 as cluster_iterator_copy, iterator_go as cluster_iterator_go,
    tree_get as cluster_tree_get_ndx_key, tree_get_ndx as cluster_tree_get_ndx,
    tree_is_valid as cluster_tree_is_valid,
};
use crate::dictionary::Dictionary;
use crate::obj::{ctor_c1 as obj_ctor, is_valid as obj_is_valid};
use crate::object_store::collection::collection_c2_ptr as collection_ctor_ptr;
use crate::object_store::shared_realm::{
    audit_context as realm_audit_context, verify_thread as realm_verify_thread,
};
pub(crate) use crate::object_store::shared_realm::is_in_transaction as realm_is_in_transaction;
pub(crate) use crate::query::q::query_and_query_move as query_and_query;
use crate::query::q_exec::{
    count_ordering as query_count, find as query_find, find_all_ordering as query_find_all_ordering,
    sync_view_if_needed as query_sync_view_if_needed,
};
pub(crate) use crate::sort_descriptor::ordering_will_apply_sort;
use crate::sort_descriptor::{ordering_at, ordering_will_apply_distinct};
use crate::table::table_versions_eq;
use crate::table::columns::get_parent_group as table_get_parent_group;
use crate::table::objects::begin as table_begin;
use crate::table_ref::const_table_ref_deref;
use crate::table_view::{table_view_get_dependencies, table_view_is_in_table_order};
use crate::terminate::terminate as util_terminate;
use crate::geospatial::table_get_column_key;
use crate::mixed::compare as mixed_compare;
use crate::object_store::object_store::object_type_for_table_name;
use crate::cluster_tree::tree_get_table_ref as cluster_tree_get_table_ref;
use crate::object_store::shared_realm::read_transaction_version as realm_read_transaction_version;
use crate::table::objects::{get_class_name as table_get_class_name, get_name as table_get_name};
use crate::table_view::table_view_sync_if_needed;

// Some of these symbols are declared elsewhere in the crate with other
// (ABI-identical) Rust mirrors of the same C++ types.
extern "C" {
    #[link_name = "_ZTVN5realm4ListE"]
    static VT_LIST: u8;
    #[link_name = "_ZTVN5realm12object_store10DictionaryE"]
    static VT_DICTIONARY: u8;
}

/// `VersionID` (returned in two registers).
pub(crate) use crate::object_store::shared_realm::VersionId;

/// `ClusterNode::State`
#[repr(C)]
struct ClusterState {
    split_key: i64,
    mem_addr: *mut u8,
    mem_ref: usize,
    index: usize,
}

/// `CollectionBase` virtual slots (byte offsets into the vtable).
pub(crate) const VS_CB_SIZE: usize = 0x10;
pub(crate) const VS_CB_GET_ANY: usize = 0x18;
pub(crate) const VS_CB_SORT: usize = 0x90;
pub(crate) const VS_CB_DISTINCT: usize = 0x98;
pub(crate) const VS_CB_FIND_ANY: usize = 0xa0;
pub(crate) const VS_CB_GET_PATH_ELEMENT: usize = 0xb8;
pub(crate) const VS_CB_HAS_CHANGED: usize = 0xc8;
pub(crate) const VS_CB_IS_ATTACHED: usize = 0xd0;
pub(crate) const VS_CB_GET_DICTIONARY: usize = 0xe8;
pub(crate) const VS_CB_GET_LIST: usize = 0xf0;
/// `ResultsNotifierBase` virtual slots.
const VS_RN_GET_TABLEVIEW: usize = 0x40;
const VS_RN_GET_LIST_INDICES: usize = 0x48;
/// `BaseDescriptor::get_type()`
const VS_DESC_GET_TYPE: usize = 0x30;
/// `AuditInterface::record_query(VersionID, const TableView&)`
const VS_AUDIT_RECORD_QUERY: usize = 0x10;

const DESCRIPTOR_SORT: u32 = 0;
const DESCRIPTOR_DISTINCT: u32 = 1;
const NPOS: usize = usize::MAX;
const NULL_KEY: i64 = -1;
const NULL_TABLE_KEY: u32 = 0x7fff_ffff;
const COL_ATTR_NULLABLE: i64 = 0x400_0000;
/// `Mixed::m_type` of a `Link` and a `TypedLink`.
const MT_LINK: u32 = 13;
const MT_TYPED_LINK: u32 = 17;

static RESULTS_CPP: &[u8] = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/results.cpp\0").as_bytes();

/// `REALM_UNREACHABLE()`
#[cold]
pub(crate) fn unreachable(line: i64) -> ! {
    let mut empty = [0usize; 2];
    // SAFETY: both strings are NUL-terminated; `empty` is an empty list.
    unsafe { util_terminate(c"Unreachable code".as_ptr().cast(), RESULTS_CPP.as_ptr(), line, &mut empty) }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// # Safety
///
/// `c` points to a live `CollectionBase`.
#[inline]
pub(crate) unsafe fn cb_size(c: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let g: unsafe extern "C-unwind" fn(*const u8) -> usize = core::mem::transmute(vfn(c, VS_CB_SIZE));
        g(c)
    }
}
/// # Safety
///
/// `c` points to a live `CollectionBase`.
#[inline]
pub(crate) unsafe fn cb_get_any(c: *const u8, ndx: usize) -> M {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let g: unsafe extern "C-unwind" fn(*mut M, *const u8, usize) -> *mut M = core::mem::transmute(vfn(c, VS_CB_GET_ANY));
        let mut m = M::NULL;
        g(&mut m, c, ndx);
        m
    }
}
/// # Safety
///
/// `tv` points to a live `TableView`.
#[inline]
unsafe fn tv_size(tv: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let b: usize = rd(tv, L::TableView_m_key_values);
        let e: usize = rd(tv, L::TableView_m_key_values + 8);
        (e - b) / 8
    }
}
/// # Safety
///
/// `tv` points to a live `TableView`.
#[inline]
unsafe fn tv_key(tv: *const u8, ndx: usize) -> i64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *rd::<*const i64>(tv, L::TableView_m_key_values).add(ndx)
    }
}
/// # Safety
///
/// `t` points to a live `Table`.
#[inline]
unsafe fn table_size(t: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(t, L::Table_m_clusters + L::ClusterTree_m_size)
    }
}
/// # Safety
///
/// `t` points to a live `Table`.
#[inline]
unsafe fn table_key_of(t: *const u8) -> u32 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(t, L::Table_m_key)
    }
}
/// `Mixed(ObjLink(table, key))`: null unless both halves are set.
fn mixed_link(table: u32, key: i64) -> M {
    if table == NULL_TABLE_KEY || key == NULL_KEY {
        M::NULL
    } else {
        M { m_type: MT_TYPED_LINK, _pad: 0, w: [key as u64, table as u64] }
    }
}
/// A `std::vector`'s buffer freed (`~vector()` of a trivially destructible
/// element type).
///
/// # Safety
///
/// `v` points to a live `std::vector` of trivially destructible elements, not used again.
pub(crate) unsafe fn vec_free(v: *mut [usize; 3]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let [b, _, cap] = *v;
        if b != 0 {
            operator_delete(b as *mut u8, cap - b);
        }
    }
}

/// `throw OutOfBounds{msg, ndx, size}`: the exception is allocated before
/// `size` is evaluated, and freed if that throws.
#[cold]
pub(crate) fn throw_out_of_bounds_with(msg: &[u8], ndx: usize, size: impl FnOnce() -> usize) -> ! {
    use crate::exceptions::OutOfBounds;
    /// The thrown object's destructor.
    ///
    /// # Safety
    /// `p` points to a live `OutOfBounds`.
    unsafe extern "C" fn d1(p: *mut u8) {
        // SAFETY: the caller guarantees `p`.
        unsafe { OutOfBounds::d1(p) }
    }
    let pe = PendingException::new(L::OutOfBounds_SIZE);
    let sz = size();
    // SAFETY: `pe` holds room for an `OutOfBounds`; `msg` is `len` bytes.
    unsafe { crate::exceptions::out_of_bounds_c1(pe.ptr(), msg.len(), msg.as_ptr(), ndx, sz) };
    // SAFETY: `pe` holds the constructed exception with that typeinfo and
    // destructor.
    unsafe { pe.throw(OutOfBounds::TI.as_ptr().cast(), d1) }
}

// ---------------------------------------------------------------------------
// Validation and simple queries
// ---------------------------------------------------------------------------

/// `bool Results::is_valid() const`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results8is_validEv"]
pub unsafe extern "C-unwind" fn results_is_valid(r: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let realm = realm(r);
        if !realm.is_null() {
            realm_verify_thread(realm);
        }
        if rd::<usize>(r, R_TABLE) != 0 {
            return const_table_ref_bool(r.add(R_TABLE).cast());
        }
        let c = collection(r);
        if !c.is_null() {
            let g: unsafe extern "C-unwind" fn(*const u8) -> bool = core::mem::transmute(vfn(c, VS_CB_IS_ATTACHED));
            return g(c);
        }
        true
    }
}

/// `void Results::validate_read() const`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results13validate_readEv"]
pub unsafe extern "C-unwind" fn results_validate_read(r: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !results_is_valid(r) {
            throw_stale_accessor(b"Access to invalidated Results objects");
        }
    }
}

/// `void Results::validate_write() const`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results14validate_writeEv"]
pub unsafe extern "C-unwind" fn results_validate_write(r: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_validate_read(r);
        let realm = realm(r);
        if realm.is_null() || !realm_is_in_transaction(realm) {
            throw_wrong_transaction_state(b"Must be in a write transaction");
        }
    }
}

/// `size_t Results::actual_index(size_t) const noexcept`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results12actual_indexEm"]
pub unsafe extern "C-unwind" fn results_actual_index(r: *const u8, ndx: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if has_list_indices(r) {
            list_index(r, ndx)
        } else {
            ndx
        }
    }
}
/// The engaged half of `actual_index`.
///
/// # Safety
///
/// `r` points to a live `Results`.
#[inline]
pub(crate) unsafe fn list_index(r: *const u8, ndx: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let b: *const usize = rd(r, R_LIST_INDICES);
        let e: *const usize = rd(r, R_LIST_INDICES + 8);
        if ndx < e.offset_from(b) as usize {
            *b.add(ndx)
        } else {
            NPOS
        }
    }
}

/// `PropertyType Results::do_get_type() const`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results11do_get_typeEv"]
pub unsafe extern "C-unwind" fn results_do_get_type(r: *const u8) -> u32 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if mode(r) == MODE_COLLECTION {
            u32::from(crate::object_store::object_schema::from_core_type_col(coll_col_key(collection(r))))
        } else {
            PT_OBJECT
        }
    }
}
/// `(type & ~PropertyType::Flags) == PropertyType::Object`
#[inline]
pub(crate) fn is_object_type(t: u32) -> bool {
    (t ^ PT_OBJECT) & !PT_FLAGS & 0xffff == 0
}

/// `PropertyType Results::get_type() const`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results8get_typeEv"]
pub unsafe extern "C-unwind" fn results_get_type(r: *const u8) -> u32 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        results_validate_read(r);
        results_do_get_type(r)
    }
}

/// `Results::Mode Results::get_mode() const noexcept`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results8get_modeEv"]
pub unsafe extern "C-unwind" fn results_get_mode(r: *const u8) -> u32 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        mode(r)
    }
}

/// `StringData Results::get_object_type() const noexcept`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results15get_object_typeEv"]
pub unsafe extern "C-unwind" fn results_get_object_type(r: *const u8) -> StringData {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = r.add(R_TABLE) as *const TableRefRepr;
        if !const_table_ref_bool(t) {
            return StringData { data: core::ptr::null(), size: 0 };
        }
        object_type_for_table_name(table_get_name(Table::from_ptr(const_table_ref_arrow(t))))
    }
}

/// `const ObjectSchema& Results::get_object_schema() const`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results17get_object_schemaEv"]
pub unsafe extern "C-unwind" fn results_get_object_schema(r: *const u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_validate_read(r);
        let slot = &*(r.add(R_OBJECT_SCHEMA) as *const core::sync::atomic::AtomicPtr<u8>);
        let os = slot.load(Ordering::SeqCst);
        if !os.is_null() {
            return os;
        }
        let schema = realm(r).add(REALM_SCHEMA);
        let it = { let n = results_get_object_type(r); crate::object_store::schema::schema_find_name_const(schema, n.data, n.size) };
        slot.swap(it as *mut u8, Ordering::SeqCst);
        it
    }
}

/// `const DescriptorOrdering& Results::get_ordering() const`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results12get_orderingEv"]
pub unsafe extern "C-unwind" fn results_get_ordering(r: *const u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        r.add(R_ORDERING)
    }
}

/// `bool Results::is_in_table_order() const`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results17is_in_table_orderEv"]
pub unsafe extern "C-unwind" fn results_is_in_table_order(r: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        match mode(r) {
            MODE_QUERY => rd::<usize>(r, R_QUERY + L::Query_m_view) == 0 && !ordering_will_apply_sort(r.add(R_ORDERING)),
            MODE_TABLE_VIEW => table_view_is_in_table_order(r.add(R_TV)),
            m => m != MODE_COLLECTION,
        }
    }
}

/// `ColKey Results::key(StringData) const`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results3keyENS_10StringDataE"]
pub unsafe extern "C-unwind" fn results_key(r: *const u8, name: StringData) -> i64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        table_get_column_key(const_table_ref_arrow(r.add(R_TABLE).cast()), name)
    }
}

/// `bool Results::is_frozen() const`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results9is_frozenEv"]
pub unsafe extern "C-unwind" fn results_is_frozen(r: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let realm = realm(r);
        realm.is_null() || realm_is_frozen(realm)
    }
}

/// `bool Results::has_changed()`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results11has_changedEv"]
pub unsafe extern "C-unwind" fn results_has_changed(r: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        let c = collection(r);
        if !c.is_null() {
            let last: u64 = rd(r, R_LAST_VERSION);
            return last != collection_content_version(c);
        }
        let mut v = [0usize; 3];
        table_view_get_dependencies(r.add(R_TV), (&raw mut v).cast());
        let changed = !table_versions_eq(&*r.add(R_TV + L::TableView_m_last_seen_versions).cast(), &*(&raw const v).cast());
        vec_free(&mut v);
        changed
    }
}

/// `m_collection->get_obj().get_table()->get_content_version()`
///
/// # Safety
///
/// `c` points to a live `CollectionBase`.
unsafe fn collection_content_version(c: *const u8) -> u64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let obj = coll_obj(c);
        let t: TableRefRepr = rd(obj, 0);
        allocator_get_content_version(crate::table_ref::table_ref_arrow(&t))
    }
}

/// `ConstTableRef Results::get_table() const`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZNK5realm7Results9get_tableEv"]
pub unsafe extern "C-unwind" fn results_get_table(r: *const u8) -> TableRefRepr {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        results_validate_read(r);
        match mode(r) {
            MODE_EMPTY | MODE_QUERY => rd(r, R_QUERY + L::Query_m_table),
            MODE_TABLE_VIEW => rd(r, R_TV + L::TableView_m_table),
            MODE_COLLECTION => coll_target_table(collection(r)),
            _ => rd(r, R_TABLE),
        }
    }
}

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

/// `audit->record_query(m_realm->read_transaction_version(), m_table_view)`
/// when the Realm has an audit context.
///
/// # Safety
///
/// `r` points to a live `Results`.
unsafe fn record_query(r: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let audit = realm_audit_context(realm(r));
        if !audit.is_null() {
            let g: unsafe extern "C-unwind" fn(*mut u8, VersionId, *const u8) = core::mem::transmute(vfn(audit, VS_AUDIT_RECORD_QUERY));
            let v = realm_read_transaction_version(realm(r));
            g(audit, v, r.add(R_TV));
        }
    }
}

/// `m_query.sync_view_if_needed()`, the returned versions discarded.
///
/// # Safety
///
/// `r` points to a live `Results`.
unsafe fn sync_view(r: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut v = [0usize; 3];
        query_sync_view_if_needed((&raw mut v).cast(), r.add(R_QUERY));
        vec_free(&mut v);
    }
}

/// `m_notifier->get_tableview(m_table_view)`
///
/// # Safety
///
/// `r` points to a live `Results`. `n` points to the live notifier.
unsafe fn notifier_get_tableview(r: *mut u8, n: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let g: unsafe extern "C-unwind" fn(*mut u8, *mut u8) -> bool = core::mem::transmute(vfn(n, VS_RN_GET_TABLEVIEW));
        g(n, r.add(R_TV))
    }
}

/// `void Results::ensure_up_to_date(EvaluateMode)`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results17ensure_up_to_dateENS0_12EvaluateModeE"]
pub unsafe extern "C-unwind" fn results_ensure_up_to_date(r: *mut u8, eval: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if policy(r) == POLICY_NEVER {
            return;
        }
        match mode(r) {
            MODE_COLLECTION => ensure_collection(r, eval),
            MODE_QUERY => ensure_query(r, eval),
            MODE_TABLE_VIEW => {
                let n = notifier(r);
                if eval != EVALUATE_SNAPSHOT && n.is_null() {
                    super::ops::results_prepare_async(r, 0);
                } else if !n.is_null() {
                    notifier_get_tableview(r, n);
                }
                if policy(r) == POLICY_AUTO {
                    table_view_sync_if_needed(r.add(R_TV));
                }
                record_query(r);
            }
            _ => {}
        }
    }
}

/// # Safety
///
/// `r` points to a live `Results`.
unsafe fn ensure_collection(r: *mut u8, eval: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let o = r.add(R_ORDERING);
        if rd::<usize>(o, L::DescriptorOrdering_m_descriptors) == rd::<usize>(o, L::DescriptorOrdering_m_descriptors + 8) {
            return;
        }
        if is_object_type(results_do_get_type(r)) {
            let mut q = core::mem::MaybeUninit::<[u64; L::Query_SIZE / 8]>::uninit();
            let qp = q.as_mut_ptr().cast::<u8>();
            super::ops::results_do_get_query(qp, r);
            {
                struct Q(*mut u8);
                impl Drop for Q {
                    fn drop(&mut self) {
                        // SAFETY: the guard holds the constructed query temporary.
                        unsafe { query_d1(self.0) }
                    }
                }
                let _g = Q(qp);
                query_move_assign(r.add(R_QUERY), qp);
            }
            set_mode(r, MODE_QUERY);
            results_ensure_up_to_date(r, eval);
            return;
        }
        let n = notifier(r);
        if !n.is_null() {
            let g: unsafe extern "C-unwind" fn(*mut u8, *mut u8) -> bool = core::mem::transmute(vfn(n, VS_RN_GET_LIST_INDICES));
            if g(n, r.add(R_LIST_INDICES)) && !realm_is_in_transaction(realm(r)) {
                return;
            }
        }
        let c = collection(r);
        let hc: unsafe extern "C-unwind" fn(*const u8) -> bool = core::mem::transmute(vfn(c, VS_CB_HAS_CHANGED));
        let mut needs_update = hc(c);
        if !has_list_indices(r) {
            // m_list_indices = std::vector<size_t>{}
            *f::<u8>(r, R_LIST_INDICES_ENGAGED) = 1;
            *f::<[usize; 3]>(r, R_LIST_INDICES) = [0; 3];
            needs_update = true;
        }
        if !needs_update {
            return;
        }
        let c = collection(r);
        *f::<u64>(r, R_LAST_VERSION) = collection_content_version(c);
        let c = collection(r);
        if cb_size(c) == 0 {
            // m_list_indices->clear()
            *f::<usize>(r, R_LIST_INDICES + 8) = rd(r, R_LIST_INDICES);
            return;
        }
        let sz = (rd::<usize>(o, L::DescriptorOrdering_m_descriptors + 8) - rd::<usize>(o, L::DescriptorOrdering_m_descriptors)) / 8;
        let mut sort_order: Option<bool> = None;
        let mut do_distinct = false;
        for i in 0..sz {
            let d = ordering_at(o, i);
            let gt: unsafe extern "C-unwind" fn(*const u8) -> u32 = core::mem::transmute(vfn(d, VS_DESC_GET_TYPE));
            if gt(d) == DESCRIPTOR_SORT {
                sort_order = sort_is_ascending0(d);
            }
            let gt: unsafe extern "C-unwind" fn(*const u8) -> u32 = core::mem::transmute(vfn(d, VS_DESC_GET_TYPE));
            if gt(d) == DESCRIPTOR_DISTINCT {
                do_distinct = true;
            }
        }
        let c = collection(r);
        if do_distinct {
            // void distinct(std::vector<size_t>&, util::Optional<bool>)
            let g: unsafe extern "C-unwind" fn(*mut u8, *mut u8, u32) = core::mem::transmute(vfn(c, VS_CB_DISTINCT));
            let opt = match sort_order {
                Some(v) => 0x100 | v as u32,
                None => 0,
            };
            g(c, r.add(R_LIST_INDICES), opt);
        } else if let Some(asc) = sort_order {
            let g: unsafe extern "C-unwind" fn(*mut u8, *mut u8, u32) = core::mem::transmute(vfn(c, VS_CB_SORT));
            g(c, r.add(R_LIST_INDICES), asc as u32);
        }
    }
}

/// `util::Optional<bool> SortDescriptor::is_ascending(0)`: none when the
/// descriptor has no columns.
///
/// # Safety
///
/// `d` points to a live `SortDescriptor`.
unsafe fn sort_is_ascending0(d: *const u8) -> Option<bool> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let begin: *const u64 = rd(d, L::SortDescriptor_m_ascending);
        let end_p: *const u64 = rd(d, L::SortDescriptor_m_ascending + 0x10);
        let end_off: u32 = rd(d, L::SortDescriptor_m_ascending + 0x18);
        let size = (end_p as usize - begin as usize) * 8 + end_off as usize;
        if size == 0 {
            None
        } else {
            Some(*begin & 1 != 0)
        }
    }
}

/// # Safety
///
/// `r` points to a live `Results`.
unsafe fn ensure_query(r: *mut u8, eval: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if eval == EVALUATE_COUNT && !ordering_will_apply_distinct(r.add(R_ORDERING)) {
            sync_view(r);
            return;
        }
        let n = notifier(r);
        if !n.is_null() && notifier_get_tableview(r, n) {
            set_mode(r, MODE_TABLE_VIEW);
            record_query(r);
            return;
        }
        sync_view(r);
        if policy(r) != POLICY_ASYNC_ONLY {
            let mut buf = TvBuf([0; L::TableView_SIZE]);
            query_find_all_ordering(buf.ptr(), r.add(R_QUERY), r.add(R_ORDERING));
            let tmp = TvAt(buf.ptr());
            table_view_move_assign(r.add(R_TV), tmp.0);
        }
        set_mode(r, MODE_TABLE_VIEW);
        record_query(r);
        if eval != EVALUATE_SNAPSHOT && notifier(r).is_null() {
            super::ops::results_prepare_async(r, 0);
        }
    }
}

/// `size_t Results::do_size()`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results7do_sizeEv"]
pub unsafe extern "C-unwind" fn results_do_size(r: *mut u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_validate_read(r);
        results_ensure_up_to_date(r, EVALUATE_COUNT);
        match mode(r) {
            MODE_EMPTY => 0,
            MODE_TABLE => {
                let t = r.add(R_TABLE) as *const TableRefRepr;
                if const_table_ref_bool(t) {
                    table_size(const_table_ref_arrow(t))
                } else {
                    0
                }
            }
            MODE_COLLECTION => {
                if has_list_indices(r) {
                    (rd::<usize>(r, R_LIST_INDICES + 8) - rd::<usize>(r, R_LIST_INDICES)) / 8
                } else {
                    cb_size(collection(r))
                }
            }
            MODE_QUERY => query_count(r.add(R_QUERY), r.add(R_ORDERING)),
            _ => tv_size(r.add(R_TV)),
        }
    }
}

/// `size_t Results::size()`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results4sizeEv"]
pub unsafe extern "C-unwind" fn results_size(r: *mut u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        results_do_size(r)
    }
}

/// `void Results::evaluate_query_if_needed(bool)`
///
/// # Safety
///
/// `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results24evaluate_query_if_neededEb"]
pub unsafe extern "C-unwind" fn results_evaluate_query_if_needed(r: *mut u8, wants_notifications: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let wants = wants_notifications as u8 != 0;
        let _l = ResultsLock::new(r);
        results_validate_read(r);
        results_ensure_up_to_date(r, if wants { EVALUATE_NORMAL } else { EVALUATE_SNAPSHOT });
    }
}

// ---------------------------------------------------------------------------
// Objects
// ---------------------------------------------------------------------------

/// `Obj Results::IteratorWrapper::get(Table const&, size_t)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `Results`. `table` points to a live `Table`.
#[export_name = "_ZN5realm7Results15IteratorWrapper3getERKNS_5TableEm"]
pub unsafe extern "C-unwind" fn iterator_wrapper_get(ret: *mut Obj, this: *mut u8, table: *const u8, ndx: usize) -> *mut Obj {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if rd::<*mut u8>(this, 0).is_null() {
            if table_size(table) <= 5 {
                // const_cast<Table&>(table).get_object(ndx)
                let tree = table.add(L::Table_m_clusters);
                let mut key: i64 = NULL_KEY;
                let mut st = ClusterState { split_key: 0, mem_addr: core::ptr::null_mut(), mem_ref: 0, index: 0 };
                cluster_tree_get_ndx_key((&raw mut st).cast(), tree, ndx, &mut key);
                let t = cluster_tree_get_table_ref(tree);
                obj_ctor(ret, t.table, t.version, st.mem_addr, st.mem_ref, key, st.index);
                return ret;
            }
            let mut it = [0u64; ITERATOR_SIZE / 8];
            table_begin(it.as_mut_ptr().cast(), Table::from_ptr(table));
            struct Leaf(*mut u8);
            impl Drop for Leaf {
                fn drop(&mut self) {
                    cluster_d1(self.0)
                }
            }
            let _leaf = Leaf(it.as_mut_ptr().cast::<u8>().add(ITERATOR_LEAF));
            let p = operator_new(ITERATOR_SIZE);
            struct Free(*mut u8);
            impl Drop for Free {
                fn drop(&mut self) {
                    // SAFETY: the guard holds the fresh, unconstructed iterator block.
                    unsafe { operator_delete(self.0, ITERATOR_SIZE) }
                }
            }
            let g = Free(p);
            cluster_iterator_copy(p, it.as_ptr().cast());
            core::mem::forget(g);
            iterator_assign(this, p);
        }
        let it: *mut u8 = rd(this, 0);
        cluster_iterator_go(it, ndx);
        ret.write((*crate::cluster_tree::iterator_arrow(rd(this, 0)).cast::<Obj>()).clone());
        ret
    }
}

/// `std::optional<Obj>` (returned through a hidden pointer).
#[repr(C)]
pub(crate) struct OptObj {
    pub(crate) obj: core::mem::MaybeUninit<Obj>,
    pub(crate) e: bool,
}

/// `util::Optional<Obj> Results::try_get<Obj>(size_t)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results7try_getINS_3ObjEEESt8optionalIT_Em"]
pub unsafe extern "C-unwind" fn results_try_get_obj(ret: *mut OptObj, r: *mut u8, row: usize) -> *mut OptObj {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_validate_read(r);
        results_ensure_up_to_date(r, EVALUATE_NORMAL);
        let o = (*ret).obj.as_mut_ptr();
        match mode(r) {
            MODE_TABLE => {
                let t = r.add(R_TABLE) as *const TableRefRepr;
                if const_table_ref_bool(t) && row < table_size(const_table_ref_arrow(t)) {
                    let table = const_table_ref_deref(t);
                    iterator_wrapper_get(o, r.add(R_ITERATOR), table, row);
                    (*ret).e = true;
                    return ret;
                }
            }
            MODE_COLLECTION => {
                let c = collection(r);
                if row < cb_size(c) {
                    let m = cb_get_any(collection(r), row);
                    if m.m_type == 0 {
                        o.write(Obj::null());
                    } else if m.m_type == MT_LINK {
                        let table = Table::from_ptr(const_table_ref_arrow(r.add(R_TABLE).cast()));
                        o.write(table.clusters.get(m.w[0] as i64));
                    } else if m.m_type - 1 == MT_TYPED_LINK - 1 {
                        let g = table_get_parent_group(Table::from_ptr(const_table_ref_arrow(r.add(R_TABLE).cast())));
                        crate::group::get_object(o.cast(), g, crate::types::ObjLink::new(m.w[0] as i64, m.w[1] as u32));
                    } else {
                        (*ret).e = false;
                        return ret;
                    }
                    (*ret).e = true;
                    return ret;
                }
            }
            MODE_QUERY => unreachable(0x1a5),
            MODE_TABLE_VIEW => {
                let tv = r.add(R_TV);
                if row < tv_size(tv) {
                    let key = tv_key(tv, row);
                    let t = const_table_ref_arrow(tv.add(L::TableView_m_table).cast());
                    o.write(Table::from_ptr(t).clusters.find(key).unwrap_or(Obj::null()));
                    (*ret).e = true;
                    return ret;
                }
            }
            _ => {}
        }
        (*ret).e = false;
        ret
    }
}

/// `Mixed Results::get_any(size_t)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results7get_anyEm"]
pub unsafe extern "C-unwind" fn results_get_any(ret: *mut M, r: *mut u8, ndx: usize) -> *mut M {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        results_validate_read(r);
        results_ensure_up_to_date(r, EVALUATE_NORMAL);
        match mode(r) {
            MODE_TABLE => {
                let table: *const u8 = rd(r, R_TABLE);
                if ndx < table_size(table) {
                    let mut o = core::mem::MaybeUninit::<Obj>::uninit();
                    iterator_wrapper_get(o.as_mut_ptr(), r.add(R_ITERATOR), table, ndx);
                    ret.write(mixed_link(table_key_of(table), (*o.as_ptr()).key));
                    return ret;
                }
            }
            MODE_COLLECTION => {
                let actual = results_actual_index(r, ndx);
                if actual < cb_size(collection(r)) {
                    let c = collection(r);
                    let g: unsafe extern "C-unwind" fn(*mut M, *const u8, usize) -> *mut M = core::mem::transmute(vfn(c, VS_CB_GET_ANY));
                    g(ret, c, actual);
                    return ret;
                }
            }
            MODE_QUERY => unreachable(0x1c4),
            MODE_TABLE_VIEW => {
                let tv = r.add(R_TV);
                if ndx < tv_size(tv) {
                    if policy(r) == POLICY_NEVER {
                        // m_table_view.is_obj_valid(ndx)
                        let key = tv_key(tv, ndx);
                        let t = const_table_ref_arrow(tv.add(L::TableView_m_table).cast());
                        if key == NULL_KEY || !cluster_tree_is_valid(t.add(L::Table_m_clusters), key) {
                            ret.write(M::NULL);
                            return ret;
                        }
                    }
                    let key = tv_key(tv, ndx);
                    let tk = table_key_of(const_table_ref_arrow(r.add(R_TABLE).cast()));
                    ret.write(mixed_link(tk, key));
                    return ret;
                }
            }
            _ => {}
        }
        throw_out_of_bounds_with(b"get_any() on Results", ndx, || results_do_size(r))
    }
}

/// `List{m_realm, m_collection->get_list(path)}` and its dictionary
/// counterpart, for the element at `actual`.
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`. `vtable` is the `List` or `Dictionary` vtable for `slot`.
unsafe fn nested(ret: *mut u8, r: *mut u8, actual: usize, slot: usize, vtable: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        struct Sp([usize; 2]);
        impl Drop for Sp {
            fn drop(&mut self) {
                if self.0[1] != 0 {
                    // SAFETY: the guard owns this `shared_ptr` copy.
                    unsafe { sp_release(self.0[1] as *mut u8) }
                }
            }
        }
        // A key PathElement holds a std::string that may point into itself (SSO):
        // destroy it where it was built, never move it.
        struct Path(*mut u8);
        impl Drop for Path {
            fn drop(&mut self) {
                // SAFETY: the guard holds a constructed `PathElement`.
                unsafe {
                    let p = self.0;
                    if rd::<i32>(p, L::PathElement_m_type) == L::PathElement_Type_key {
                        crate::unicode::std_string_dispose(p);
                    }
                }
            }
        }
        let mut realm_tmp = Sp([0, 0]);
        sp_copy(realm_tmp.0.as_mut_ptr().cast(), r.add(R_REALM));
        let c = collection(r);
        let mut storage = core::mem::MaybeUninit::<[u64; L::PathElement_SIZE / 8]>::uninit();
        let gp: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize) -> *mut u8 = core::mem::transmute(vfn(c, VS_CB_GET_PATH_ELEMENT));
        gp(storage.as_mut_ptr().cast(), c, actual);
        let path = Path(storage.as_mut_ptr().cast());
        let mut got = Sp([0, 0]);
        let gl: unsafe extern "C-unwind" fn(*mut [usize; 2], *const u8, *const u8) -> *mut [usize; 2] = core::mem::transmute(vfn(c, slot));
        gl(&mut got.0, c, path.0);
        let mut arg = Sp(got.0);
        got.0 = [0, 0];
        collection_ctor_ptr(ret, &mut realm_tmp.0, &mut arg.0);
        *f::<*const u8>(ret, 0) = vtable.add(16);
        drop(arg);
        drop(got);
        drop(path);
        drop(realm_tmp);
    }
}

/// `List Results::get_list(size_t)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results8get_listEm"]
pub unsafe extern "C-unwind" fn results_get_list(ret: *mut u8, r: *mut u8, ndx: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        results_ensure_up_to_date(r, EVALUATE_NORMAL);
        let actual = results_actual_index(r, ndx);
        if actual < cb_size(collection(r)) {
            nested(ret, r, actual, VS_CB_GET_LIST, &raw const VT_LIST);
            return ret;
        }
        throw_out_of_bounds_with(b"get_list() on Results", ndx, || cb_size(collection(r)))
    }
}

/// `object_store::Dictionary Results::get_dictionary(size_t)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results14get_dictionaryEm"]
pub unsafe extern "C-unwind" fn results_get_dictionary(ret: *mut u8, r: *mut u8, ndx: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        results_ensure_up_to_date(r, EVALUATE_NORMAL);
        let actual = results_actual_index(r, ndx);
        if actual < cb_size(collection(r)) {
            nested(ret, r, actual, VS_CB_GET_DICTIONARY, &raw const VT_DICTIONARY);
            return ret;
        }
        throw_out_of_bounds_with(b"get_dictionary() on Results", ndx, || cb_size(collection(r)))
    }
}

/// `std::pair<StringData, Mixed>`
#[repr(C)]
pub(crate) struct StrMixed {
    key: StringData,
    value: M,
}

/// `std::pair<StringData, Mixed> Results::get_dictionary_element(size_t)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results22get_dictionary_elementEm"]
pub unsafe extern "C-unwind" fn results_get_dictionary_element(ret: *mut StrMixed, r: *mut u8, ndx: usize) -> *mut StrMixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        let dict = Dictionary::from_ptr(collection(r));
        results_ensure_up_to_date(r, EVALUATE_NORMAL);
        let actual = results_actual_index(r, ndx);
        if actual < dict.len() {
            let (key, value) = dict.get_pair(ndx);
            ret.write(StrMixed { key: key.get_string(), value });
            return ret;
        }
        throw_out_of_bounds_with(b"get_dictionary_element() on Results", ndx, || dict.len())
    }
}

// ---------------------------------------------------------------------------
// index_of
// ---------------------------------------------------------------------------

/// `size_t Results::index_of<Mixed>(Mixed const&)`
///
/// # Safety
///
/// `r` points to a live `Results`. `value` points to a live `Mixed`.
#[export_name = "_ZN5realm7Results8index_ofINS_5MixedEEEmRKT_"]
pub unsafe extern "C-unwind" fn results_index_of_mixed(r: *mut u8, value: *const M) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        results_validate_read(r);
        results_ensure_up_to_date(r, EVALUATE_NORMAL);
        let v = &*value;
        if v.m_type == MT_TYPED_LINK {
            let t = r.add(R_TABLE) as *const TableRefRepr;
            if const_table_ref_bool(t) && table_key_of(const_table_ref_arrow(t)) != v.w[1] as u32 {
                return NPOS;
            }
        }
        let is_link = v.m_type == MT_LINK || v.m_type == MT_TYPED_LINK;
        match mode(r) {
            MODE_EMPTY | MODE_TABLE => {
                if is_link {
                    let t = const_table_ref_arrow(r.add(R_TABLE).cast());
                    return cluster_tree_get_ndx(t.add(L::Table_m_clusters), v.w[0] as i64);
                }
            }
            MODE_COLLECTION => {
                if has_list_indices(r) {
                    let mut i = 0usize;
                    while i < (rd::<usize>(r, R_LIST_INDICES + 8) - rd::<usize>(r, R_LIST_INDICES)) / 8 {
                        let idx = *rd::<*const usize>(r, R_LIST_INDICES).add(i);
                        let m = cb_get_any(collection(r), idx);
                        if mixed_compare(&*value, &m) == 0 {
                            return i;
                        }
                        i += 1;
                    }
                    return NPOS;
                }
                let c = collection(r);
                let g: unsafe extern "C-unwind" fn(*const u8, M) -> usize = core::mem::transmute(vfn(c, VS_CB_FIND_ANY));
                return g(c, *v);
            }
            MODE_QUERY | MODE_TABLE_VIEW => {
                if is_link {
                    // m_table_view.find_by_source_ndx(key)
                    let tv = r.add(R_TV);
                    let key = v.w[0] as i64;
                    let n = tv_size(tv);
                    for i in 0..n {
                        if tv_key(tv, i) == key {
                            return i;
                        }
                    }
                    return NPOS;
                }
            }
            _ => {}
        }
        NPOS
    }
}

/// `size_t Results::index_of<Obj>(Obj const&)`
///
/// # Safety
///
/// `r` points to a live `Results`. `obj` points to a live `Obj`.
#[export_name = "_ZN5realm7Results8index_ofINS_3ObjEEEmRKT_"]
pub unsafe extern "C-unwind" fn results_index_of_obj(r: *mut u8, obj: *const Obj) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !obj_is_valid(obj) {
            crate::obj::throw_stale_accessor(b"Attempting to access an invalid object");
        }
        let t = r.add(R_TABLE) as *const TableRefRepr;
        if const_table_ref_bool(t) && (*obj).table_ref().table != (*t).table {
            let ot = (*obj).table_ref();
            let theirs = table_get_class_name(Table::from_ptr(crate::table_ref::table_ref_arrow((&raw const ot).cast())));
            let ours = table_get_class_name(Table::from_ptr(const_table_ref_arrow(t)));
            throw_object_type_mismatch(theirs, ours);
        }
        let key = M { m_type: MT_LINK, _pad: 0, w: [(*obj).key as u64, 0] };
        let key = if (*obj).key == NULL_KEY { M::NULL } else { key };
        results_index_of_mixed(r, &key)
    }
}

/// # Safety
///
/// Both `StringData` views are readable for their size.
#[cold]
unsafe fn throw_object_type_mismatch(theirs: StringData, ours: StringData) -> ! {
    // SAFETY: the caller guarantees both views.
    unsafe {
        let sd = |s: StringData| if s.size == 0 { &[][..] } else { core::slice::from_raw_parts(s.data, s.size) };
        crate::obj::throw_invalid_argument_fmt(
            crate::error_codes::code::ObjectTypeMismatch,
            c"Object of type '%1' does not match Results type '%2'",
            &[crate::db::p_bytes(sd(theirs)), crate::db::p_bytes(sd(ours))],
        )
    }
}

/// `size_t Results::index_of(Query&&)`
///
/// # Safety
///
/// `r` points to a live `Results`. `q` points to a live `Query` (moved from).
#[export_name = "_ZN5realm7Results8index_ofEONS_5QueryE"]
pub unsafe extern "C-unwind" fn results_index_of_query(r: *mut u8, q: *mut u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if ordering_will_apply_sort(r.add(R_ORDERING)) {
            let mut buf = ResultsBuf::new();
            super::ops::results_filter(buf.ptr(), r, q);
            let filtered = ResultsAt(buf.ptr());
            let mut first = core::mem::MaybeUninit::<OptObj>::uninit();
            results_first_obj(first.as_mut_ptr(), filtered.0);
            let first = first.assume_init();
            let res = if first.e { results_index_of_obj(r, first.obj.as_ptr()) } else { NPOS };
            drop(filtered);
            return res;
        }
        let mut base = core::mem::MaybeUninit::<[u64; L::Query_SIZE / 8]>::uninit();
        super::ops::results_get_query(base.as_mut_ptr().cast(), r);
        struct Q(*mut u8);
        impl Drop for Q {
            fn drop(&mut self) {
                // SAFETY: the guard holds the constructed base query.
                unsafe { query_d1(self.0) }
            }
        }
        let base = Q(base.as_mut_ptr().cast());
        let mut query = core::mem::MaybeUninit::<[u64; L::Query_SIZE / 8]>::uninit();
        // `and_query` on the temporary returns `Query&`, which is then copied.
        let joined = query_and_query(base.0, q);
        query_copy(query.as_mut_ptr().cast(), joined);
        let query = Q(query.as_mut_ptr().cast());
        drop(base);
        let mut v = [0usize; 3];
        query_sync_view_if_needed((&raw mut v).cast(), query.0);
        vec_free(&mut v);
        let row = query_find(query.0);
        let res = if row != NULL_KEY {
            let t = const_table_ref_arrow(r.add(R_TABLE).cast());
            let o = Table::from_ptr(t).clusters.get(row);
            results_index_of_obj(r, &o)
        } else {
            NPOS
        };
        drop(query);
        res
    }
}

// ---------------------------------------------------------------------------
// The typed element access templates
// ---------------------------------------------------------------------------

/// `util::Optional<T>` as returned by value (SysV classification of the
/// `repr(C)` mirror).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Opt<V: Copy> {
    v: V,
    e: bool,
}

/// `get_unwraped<T>(collection, ndx)`
///
/// # Safety
///
/// `c` points to a live `CollectionBase`.
unsafe fn get_unwrapped<E: Elem>(c: *const u8, ndx: usize) -> E::V {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let m = cb_get_any(c, ndx);
        if m.m_type != 0 {
            return E::from_mixed(&m);
        }
        E::default_value(coll_col_key(c) & COL_ATTR_NULLABLE != 0)
    }
}

/// `util::Optional<T> Results::try_get<T>(size_t)`
///
/// # Safety
///
/// `r` points to a live `Results`.
unsafe fn try_get<E: Elem>(r: *mut u8, ndx: usize) -> Opt<E::V> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_validate_read(r);
        results_ensure_up_to_date(r, EVALUATE_NORMAL);
        if mode(r) == MODE_COLLECTION {
            let ndx = results_actual_index(r, ndx);
            if ndx < cb_size(collection(r)) {
                return Opt { v: get_unwrapped::<E>(collection(r), ndx), e: true };
            }
        }
        Opt { v: core::mem::zeroed(), e: false }
    }
}

/// `T Results::get<T>(size_t)`
///
/// # Safety
///
/// `r` points to a live `Results`.
unsafe fn get<E: Elem>(r: *mut u8, ndx: usize) -> E::V {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        let row = try_get::<E>(r, ndx);
        if row.e {
            return row.v;
        }
        throw_out_of_bounds_with(b"get() on Results", ndx, || results_do_size(r))
    }
}

/// `util::Optional<T> Results::first<T>()`
///
/// # Safety
///
/// `r` points to a live `Results`.
unsafe fn first<E: Elem>(r: *mut u8) -> Opt<E::V> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        try_get::<E>(r, 0)
    }
}

/// `util::Optional<T> Results::last<T>()`
///
/// # Safety
///
/// `r` points to a live `Results`.
unsafe fn last<E: Elem>(r: *mut u8) -> Opt<E::V> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        results_validate_read(r);
        if mode(r) == MODE_QUERY {
            results_ensure_up_to_date(r, EVALUATE_NORMAL);
        }
        try_get::<E>(r, results_do_size(r).wrapping_sub(1))
    }
}

/// The four instantiations for one element type; `$m` is the mangled type
/// and `$o` the mangled `std::optional<T>` return (`St8optionalIT_` for a
/// plain `T`, the `S2_IT_` back-reference for an optional one).
macro_rules! results_type {
    ($e:ty, $m:literal, $o:literal) => {
        const _: () = {
            /// # Safety
            ///
            /// `r` points to a live `Results`.
            #[export_name = concat!("_ZN5realm7Results7try_getI", $m, "EE", $o, "Em")]
            unsafe extern "C-unwind" fn try_get_t(r: *mut u8, ndx: usize) -> Opt<<$e as Elem>::V> {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    try_get::<$e>(r, ndx)
                }
            }
            /// # Safety
            ///
            /// `r` points to a live `Results`.
            #[export_name = concat!("_ZN5realm7Results3getI", $m, "EET_m")]
            unsafe extern "C-unwind" fn get_t(r: *mut u8, ndx: usize) -> <$e as Elem>::V {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    get::<$e>(r, ndx)
                }
            }
            /// # Safety
            ///
            /// `r` points to a live `Results`.
            #[export_name = concat!("_ZN5realm7Results5firstI", $m, "EE", $o, "Ev")]
            unsafe extern "C-unwind" fn first_t(r: *mut u8) -> Opt<<$e as Elem>::V> {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    first::<$e>(r)
                }
            }
            /// # Safety
            ///
            /// `r` points to a live `Results`.
            #[export_name = concat!("_ZN5realm7Results4lastI", $m, "EE", $o, "Ev")]
            unsafe extern "C-unwind" fn last_t(r: *mut u8) -> Opt<<$e as Elem>::V> {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    last::<$e>(r)
                }
            }
        };
    };
}

results_type!(elem::Bool, "b", "St8optionalIT_");
results_type!(elem::I64, "l", "St8optionalIT_");
results_type!(elem::F32, "f", "St8optionalIT_");
results_type!(elem::F64, "d", "St8optionalIT_");
results_type!(elem::StrE, "NS_10StringDataE", "St8optionalIT_");
results_type!(elem::BinE, "NS_10BinaryDataE", "St8optionalIT_");
results_type!(elem::TsE, "NS_9TimestampE", "St8optionalIT_");
results_type!(elem::OidE, "NS_8ObjectIdE", "St8optionalIT_");
results_type!(elem::Dec, "NS_10Decimal128E", "St8optionalIT_");
results_type!(elem::UuidE, "NS_4UUIDE", "St8optionalIT_");
results_type!(elem::MixE, "NS_5MixedE", "St8optionalIT_");
results_type!(elem::OptBoolE, "St8optionalIbE", "S2_IT_");
results_type!(elem::OptI64E, "St8optionalIlE", "S2_IT_");
results_type!(elem::OptF32E, "St8optionalIfE", "S2_IT_");
results_type!(elem::OptF64E, "St8optionalIdE", "S2_IT_");
results_type!(elem::OptOidE, "St8optionalINS_8ObjectIdEE", "S2_IT_");
results_type!(elem::OptUuidE, "St8optionalINS_4UUIDEE", "S2_IT_");

/// `Obj Results::get<Obj>(size_t)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results3getINS_3ObjEEET_m"]
pub unsafe extern "C-unwind" fn results_get_obj(ret: *mut Obj, r: *mut u8, ndx: usize) -> *mut Obj {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        let mut row = core::mem::MaybeUninit::<OptObj>::uninit();
        results_try_get_obj(row.as_mut_ptr(), r, ndx);
        let row = row.assume_init();
        if row.e {
            ret.write(row.obj.assume_init());
            return ret;
        }
        throw_out_of_bounds_with(b"get() on Results", ndx, || results_do_size(r))
    }
}
/// `util::Optional<Obj> Results::first<Obj>()`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results5firstINS_3ObjEEESt8optionalIT_Ev"]
pub unsafe extern "C-unwind" fn results_first_obj(ret: *mut OptObj, r: *mut u8) -> *mut OptObj {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        results_try_get_obj(ret, r, 0)
    }
}
/// `util::Optional<Obj> Results::last<Obj>()`
///
/// # Safety
///
/// `ret` is writable storage for the result. `r` points to a live `Results`.
#[export_name = "_ZN5realm7Results4lastINS_3ObjEEESt8optionalIT_Ev"]
pub unsafe extern "C-unwind" fn results_last_obj(ret: *mut OptObj, r: *mut u8) -> *mut OptObj {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _l = ResultsLock::new(r);
        results_validate_read(r);
        if mode(r) == MODE_QUERY {
            results_ensure_up_to_date(r, EVALUATE_NORMAL);
        }
        results_try_get_obj(ret, r, results_do_size(r).wrapping_sub(1))
    }
}
