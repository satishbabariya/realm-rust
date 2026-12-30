//! `Results` construction, copy, move and destruction, the optional mutex,
//! and the inline `TableView` / `DescriptorOrdering` members they use.


use crate::shared_ptr::SharedPtr;
use super::*;
use crate::cxx::{operator_delete, operator_new};
use crate::db::{sp_add_ref, sp_release};
use crate::object_store::results_notifier::{
    opt_engaged, opt_reset, optional_vec_move_assign, sp_copy, sp_move_assign, table_view_default, table_view_move_assign,
    v_copy_assign, vdelete,
};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};
use crate::cluster::cluster_d1;
use crate::cluster_tree::iterator::TreeIterator;
pub(crate) use crate::object_store::collection_notifier::collection_notifier_unregister as notifier_unregister;
pub(crate) use crate::object_store::shared_realm::is_frozen as realm_is_frozen;
pub(crate) use crate::query::inline::{ordering_d1, table_view_copy, table_view_d1};
pub(crate) use crate::query::q::{
    query_c1 as query_default, query_copy_assign, query_copy_c1 as query_copy, query_d1,
    query_move_assign, query_move_c1 as query_move,
};
pub(crate) use crate::sort_descriptor::{
    ordering_append_sort, ordering_assign as ordering_copy_assign,
    ordering_copy_c1 as ordering_copy,
};
use crate::sort_descriptor::{
    sort_d1 as sort_descriptor_d1, sort_descriptor_copy_c1 as sort_descriptor_copy,
};
pub(crate) use crate::table_ref::{const_table_ref_arrow, const_table_ref_bool};
pub(crate) use crate::obj::get_target_table as obj_get_target_table;

// Some of these symbols are declared elsewhere in the crate with other
// (ABI-identical) Rust mirrors of the same C++ types.
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm9Allocator19get_content_versionEv"]
    pub(crate) fn allocator_get_content_version(alloc: *const u8) -> u64;
    #[link_name = "_ZSt20__throw_system_errori"]
    fn throw_system_error(e: i32) -> !;
    #[link_name = "_ZSt28__throw_bad_array_new_lengthv"]
    fn throw_bad_array_new_length() -> !;
}
extern "C" {
    fn pthread_mutex_lock(m: *mut u8) -> i32;
    fn pthread_mutex_unlock(m: *mut u8) -> i32;
    #[link_name = "_ZTVN5realm18DescriptorOrderingE"]
    static VT_DESCRIPTOR_ORDERING: [usize; 0];
}

/// `CollectionBase` virtual slots (byte offsets into the vtable).
pub(crate) const VS_CB_GET_OBJ: usize = 0xa8;
pub(crate) const VS_CB_GET_COL_KEY: usize = 0xb0;

/// # Safety
///
/// `obj` points to a live polymorphic object.
#[inline]
pub(crate) unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *((*(obj as *const *const u8)).add(slot) as *const *const u8)
    }
}

/// `collection.get_target_table()` (inline in `collection.hpp`):
/// `get_obj().get_target_table(get_col_key())`.
///
/// # Safety
///
/// `coll` points to a live `CollectionBase`.
pub(crate) unsafe fn coll_target_table(coll: *const u8) -> TableRefRepr {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let get_obj: unsafe extern "C-unwind" fn(*const u8) -> *const u8 = core::mem::transmute(vfn(coll, VS_CB_GET_OBJ));
        let obj = get_obj(coll);
        let get_col: unsafe extern "C-unwind" fn(*const u8) -> i64 = core::mem::transmute(vfn(coll, VS_CB_GET_COL_KEY));
        let col = get_col(coll);
        obj_get_target_table(obj.cast(), col)
    }
}
/// `collection.get_col_key()`
///
/// # Safety
///
/// `coll` points to a live `CollectionBase`.
pub(crate) unsafe fn coll_col_key(coll: *const u8) -> i64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let get_col: unsafe extern "C-unwind" fn(*const u8) -> i64 = core::mem::transmute(vfn(coll, VS_CB_GET_COL_KEY));
        get_col(coll)
    }
}
/// `collection.get_obj()`
///
/// # Safety
///
/// `coll` points to a live `CollectionBase`.
pub(crate) unsafe fn coll_obj(coll: *const u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let get_obj: unsafe extern "C-unwind" fn(*const u8) -> *const u8 = core::mem::transmute(vfn(coll, VS_CB_GET_OBJ));
        get_obj(coll)
    }
}

// ---------------------------------------------------------------------------
// util::CheckedOptionalMutex / CheckedUniqueLock
// ---------------------------------------------------------------------------

/// `util::CheckedUniqueLock lock(m_mutex)`: locks only when the Results has
/// a mutex (a frozen Realm's).
pub(crate) struct ResultsLock {
    m: *mut u8,
}
impl ResultsLock {
    /// # Safety
    ///
    /// `r` points to a live `Results`.
    pub(crate) unsafe fn new(r: *const u8) -> ResultsLock {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let m: *mut u8 = rd(r, R_MUTEX);
            if !m.is_null() {
                let e = pthread_mutex_lock(m);
                if e != 0 {
                    throw_system_error(e);
                }
            }
            ResultsLock { m }
        }
    }
}
impl Drop for ResultsLock {
    fn drop(&mut self) {
        if !self.m.is_null() {
            // SAFETY: a non-null mutex was locked by this guard's constructor.
            unsafe {
                pthread_mutex_unlock(self.m);
            }
        }
    }
}

/// `make_unique<std::mutex>()`
fn new_mutex() -> *mut u8 {
    // SAFETY: a fresh MUTEX_SIZE block, zeroed (`PTHREAD_MUTEX_INITIALIZER`).
    unsafe {
        let m = operator_new(MUTEX_SIZE);
        core::ptr::write_bytes(m, 0, MUTEX_SIZE);
        m
    }
}
/// `m_mutex(m_realm && m_realm->is_frozen())`
///
/// # Safety
///
/// `r` points to a live `Results`.
unsafe fn init_mutex(r: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let realm: *const u8 = rd(r, R_REALM);
        if !realm.is_null() && realm_is_frozen(realm) {
            *f::<*mut u8>(r, R_MUTEX) = new_mutex();
        } else {
            *f::<*mut u8>(r, R_MUTEX) = null_mut();
        }
    }
}
/// `unique_ptr<std::mutex>` reset/assign: store, then free the old one.
///
/// # Safety
///
/// `r` points to a live `Results`. `m` is null or an owned `std::mutex`.
unsafe fn mutex_assign(r: *mut u8, m: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let old: *mut u8 = rd(r, R_MUTEX);
        *f::<*mut u8>(r, R_MUTEX) = m;
        if !old.is_null() {
            operator_delete(old, MUTEX_SIZE);
        }
    }
}

// ---------------------------------------------------------------------------
// Table::Iterator (unique_ptr in IteratorWrapper)
// ---------------------------------------------------------------------------

/// # Safety
///
/// `it` is null or an owned `Table::Iterator`.
pub(crate) unsafe fn iterator_delete(it: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        cluster_d1(it.add(ITERATOR_LEAF));
        operator_delete(it, ITERATOR_SIZE);
    }
}
/// `m_it = std::make_unique<Table::Iterator>(*src)`
///
/// # Safety
///
/// `slot` points to a live `unique_ptr<Table::Iterator>`.
pub(crate) unsafe fn iterator_assign_copy(slot: *mut u8, src: &TreeIterator) {
    // SAFETY: the caller guarantees the slot. The new block has the size of an iterator, which stays in it.
    unsafe {
        let it = operator_new(ITERATOR_SIZE);
        TreeIterator::copy_construct(it.cast(), src);
        iterator_assign(slot, it);
    }
}
/// `unique_ptr<Table::Iterator> = p`: store, then delete the old one.
///
/// # Safety
///
/// `slot` points to a live `unique_ptr<Table::Iterator>`. `it` is null or an owned `Table::Iterator`.
pub(crate) unsafe fn iterator_assign(slot: *mut u8, it: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let old: *mut u8 = rd(slot, 0);
        *f::<*mut u8>(slot, 0) = it;
        if !old.is_null() {
            iterator_delete(old);
        }
    }
}

/// `Results::IteratorWrapper::IteratorWrapper(IteratorWrapper const&)`
///
/// # Safety
///
/// `this` points to a live `Results`. `rgt` points to a live `Results`.
#[export_name = "_ZN5realm7Results15IteratorWrapperC1ERKS1_"]
pub unsafe extern "C-unwind" fn iterator_wrapper_copy_c1(this: *mut u8, rgt: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<*mut u8>(this, 0) = null_mut();
        iterator_wrapper_assign(this, rgt);
    }
}
/// # Safety
///
/// `this` points to a live `Results`. `rgt` points to a live `Results`.
#[export_name = "_ZN5realm7Results15IteratorWrapperC2ERKS1_"]
pub unsafe extern "C-unwind" fn iterator_wrapper_copy_c2(this: *mut u8, rgt: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        iterator_wrapper_copy_c1(this, rgt)
    }
}
/// `Results::IteratorWrapper::operator=(IteratorWrapper const&)`
///
/// # Safety
///
/// `this` points to a live `Results`. `rgt` points to a live `Results`.
#[export_name = "_ZN5realm7Results15IteratorWrapperaSERKS1_"]
pub unsafe extern "C-unwind" fn iterator_wrapper_assign(this: *mut u8, rgt: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let it: *const u8 = rd(rgt, 0);
        if !it.is_null() {
            iterator_assign_copy(this, TreeIterator::from_ptr(it));
        }
        this
    }
}

// ---------------------------------------------------------------------------
// CollectionNotifier::Handle<ResultsNotifierBase>
// ---------------------------------------------------------------------------

/// `Handle::reset()`: unregister, then release.
///
/// # Safety
///
/// `h` points to a live notifier `Handle`.
pub(crate) unsafe fn handle_reset(h: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n: *mut u8 = rd(h, 0);
        if !n.is_null() {
            notifier_unregister(n);
            let cb: *mut u8 = rd(h, 8);
            *f::<[usize; 2]>(h, 0) = [0, 0];
            if !cb.is_null() {
                sp_release(cb);
            }
        }
    }
}
/// `Handle::operator=(shared_ptr&&)`: reset, then the move assignment.
///
/// # Safety
///
/// `h` points to a live notifier `Handle`.
pub(crate) unsafe fn handle_assign(h: *mut u8, v: [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        handle_reset(h);
        sp_move_assign(h, v);
    }
}

/// `CollectionNotifier::Handle<ResultsNotifierBase>::~Handle()`
///
/// # Safety
///
/// `h` points to a live notifier `Handle`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier6HandleINS0_19ResultsNotifierBaseEED1Ev"]
pub unsafe extern "C-unwind" fn handle_d1(h: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        handle_reset(h);
        let cb: *mut u8 = rd(h, 8);
        if !cb.is_null() {
            sp_release(cb);
        }
    }
}
/// # Safety
///
/// `h` points to a live notifier `Handle`.
#[export_name = "_ZN5realm5_impl18CollectionNotifier6HandleINS0_19ResultsNotifierBaseEED2Ev"]
pub unsafe extern "C-unwind" fn handle_d2(h: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        handle_d1(h)
    }
}

// ---------------------------------------------------------------------------
// shared_ptr helpers
// ---------------------------------------------------------------------------

/// `shared_ptr` move construction from `*src`.
///
/// # Safety
///
/// `dst` points to a `shared_ptr` slot. `src` points to the live source member.
#[inline]
pub(crate) unsafe fn sp_move(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<[usize; 2]>(dst, 0) = rd(src, 0);
        *f::<[usize; 2]>(src, 0) = [0, 0];
    }
}
/// `shared_ptr` copy assignment.
///
/// # Safety
///
/// `dst` points to a `shared_ptr` slot. `src` points to the live source member.
pub(crate) unsafe fn sp_copy_assign(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v: [usize; 2] = rd(src, 0);
        let old: *mut u8 = rd(dst, 8);
        if v[1] as *mut u8 != old {
            if v[1] != 0 {
                sp_add_ref(v[1] as *mut u8);
            }
            if !old.is_null() {
                sp_release(old);
            }
        }
        *f::<[usize; 2]>(dst, 0) = v;
    }
}
/// `shared_ptr` destruction.
///
/// # Safety
///
/// `p` points to a live `shared_ptr`, not used again.
#[inline]
pub(crate) unsafe fn sp_destroy(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let cb: *mut u8 = rd(p, 8);
        if !cb.is_null() {
            sp_release(cb);
        }
    }
}

// ---------------------------------------------------------------------------
// DescriptorOrdering (inline move members)
// ---------------------------------------------------------------------------

const DO_DESCRIPTORS: usize = L::DescriptorOrdering_m_descriptors;
const DO_DEPENDENCIES: usize = DO_DESCRIPTORS + 24;

/// `DescriptorOrdering()`
///
/// # Safety
///
/// `o` points to the live member it names.
pub(crate) unsafe fn ordering_default(o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<*const u8>(o, 0) = (&raw const VT_DESCRIPTOR_ORDERING).cast::<u8>().wrapping_add(16);
        core::ptr::write_bytes(o.add(8), 0, L::DescriptorOrdering_SIZE - 8);
    }
}
/// `DescriptorOrdering(DescriptorOrdering&&)`: a zero reference count, both
/// vectors taken over.
///
/// # Safety
///
/// `o` points to the live member it names. `src` points to the live source member.
pub(crate) unsafe fn ordering_move(o: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<*const u8>(o, 0) = (&raw const VT_DESCRIPTOR_ORDERING).cast::<u8>().wrapping_add(16);
        *f::<u64>(o, 8) = 0;
        core::ptr::copy_nonoverlapping(src.add(DO_DESCRIPTORS), o.add(DO_DESCRIPTORS), 48);
        core::ptr::write_bytes(src.add(DO_DESCRIPTORS), 0, 48);
    }
}
/// `DescriptorOrdering::operator=(DescriptorOrdering&&)`: the descriptors
/// vector, then the dependencies.
///
/// # Safety
///
/// `d` points to the live (or, for a constructor, writable) destination member. `s` points to the live source member.
pub(crate) unsafe fn ordering_move_assign(d: *mut u8, s: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let old: [*mut *mut u8; 3] = rd(d, DO_DESCRIPTORS);
        *f::<[usize; 3]>(d, DO_DESCRIPTORS) = rd(s, DO_DESCRIPTORS);
        *f::<[usize; 3]>(s, DO_DESCRIPTORS) = [0; 3];
        let mut p = old[0];
        while p != old[1] {
            if !(*p).is_null() {
                vdelete(*p);
            }
            p = p.add(1);
        }
        if !old[0].is_null() {
            operator_delete(old[0].cast(), old[2] as usize - old[0] as usize);
        }
        crate::object_store::results_notifier::v_move_assign(d.add(DO_DEPENDENCIES), s.add(DO_DEPENDENCIES));
    }
}

// ---------------------------------------------------------------------------
// TableView (inline members)
// ---------------------------------------------------------------------------

const TV_TABLE: usize = L::TableView_m_table;
const TV_COLLECTION_SOURCE: usize = L::TableView_m_collection_source;
const TV_ORDERING: usize = L::TableView_m_descriptor_ordering;
const TV_QUERY: usize = L::TableView_m_query;
const TV_QUERY_ENGAGED: usize = TV_QUERY + L::Query_SIZE;
const TV_LIMIT: usize = L::TableView_m_limit;
const TV_LAST_SEEN: usize = L::TableView_m_last_seen_versions;
const TV_KEY_VALUES: usize = L::TableView_m_key_values;
const TV_KEY_VALUES_FLAG: usize = TV_KEY_VALUES + 24;
const TV_RACE: usize = L::TableView_m_race_detector;
/// `ObjList::clone_obj_list()` (byte offset into the vtable).
const VS_CLONE_OBJ_LIST: usize = 0x48;

/// `TableView::TableView(ConstTableRef parent)` (inline in table_view.hpp).
///
/// # Safety
///
/// `t` is writable `TableView` storage (or a live one for assignments).
pub(crate) unsafe fn table_view_from_table(t: *mut u8, table: TableRefRepr) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        table_view_default(t);
        *f::<TableRefRepr>(t, TV_TABLE) = table;
        (*(t.add(TV_RACE) as *const AtomicBool)).store(false, Ordering::SeqCst);
        // m_key_values.create()
        *f::<u8>(t, TV_KEY_VALUES_FLAG) = 1;
        let tr = t.add(TV_TABLE) as *const TableRefRepr;
        if const_table_ref_bool(tr) {
            let version = allocator_get_content_version(const_table_ref_arrow(tr));
            let key: u32 = rd(const_table_ref_arrow(tr), L::Table_m_key);
            // m_last_seen_versions.emplace_back(key, version) on an empty vector
            let p = operator_new(16);
            *f::<u32>(p, 0) = key;
            *f::<u64>(p, 8) = version;
            *f::<[*mut u8; 3]>(t, TV_LAST_SEEN) = [p, p.add(16), p.add(16)];
        }
    }
}

/// # Safety
///
/// `t` is writable `TableView` storage (or a live one for assignments).
#[export_name = "_ZN5realm9TableViewC1ENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn table_view_ctor_table_c1(t: *mut u8, table: TableRefRepr) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        table_view_from_table(t, table)
    }
}
/// # Safety
///
/// `t` is writable `TableView` storage (or a live one for assignments).
#[export_name = "_ZN5realm9TableViewC2ENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn table_view_ctor_table_c2(t: *mut u8, table: TableRefRepr) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        table_view_from_table(t, table)
    }
}
/// `TableView::TableView(const TableView&)` (base-object constructor).
///
/// # Safety
///
/// `t` is writable `TableView` storage (or a live one for assignments). `src` points to the live source member.
#[export_name = "_ZN5realm9TableViewC2ERKS0_"]
pub unsafe extern "C-unwind" fn table_view_copy_c2(t: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        table_view_copy(t, src)
    }
}

/// `TableView(TableView&&)` (inline, noexcept).
///
/// # Safety
///
/// `d` points to the live (or, for a constructor, writable) destination member. `s` points to the live source member.
pub(crate) unsafe fn table_view_move(d: *mut u8, s: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // ObjList base, m_table, m_source_column_key, m_linked_obj
        core::ptr::copy_nonoverlapping(s, d, TV_COLLECTION_SOURCE);
        *f::<*mut u8>(d, TV_COLLECTION_SOURCE) = rd(s, TV_COLLECTION_SOURCE);
        *f::<*mut u8>(s, TV_COLLECTION_SOURCE) = null_mut();
        ordering_move(d.add(TV_ORDERING), s.add(TV_ORDERING));
        *f::<u8>(d, TV_QUERY_ENGAGED) = 0;
        if rd::<u8>(s, TV_QUERY_ENGAGED) != 0 {
            query_move(d.add(TV_QUERY), s.add(TV_QUERY));
            *f::<u8>(d, TV_QUERY_ENGAGED) = 1;
        }
        *f::<u64>(d, TV_LIMIT) = rd(s, TV_LIMIT);
        core::ptr::copy_nonoverlapping(s.add(TV_LAST_SEEN), d.add(TV_LAST_SEEN), 24);
        core::ptr::write_bytes(s.add(TV_LAST_SEEN), 0, 24);
        core::ptr::copy_nonoverlapping(s.add(TV_KEY_VALUES), d.add(TV_KEY_VALUES), 24);
        core::ptr::write_bytes(s.add(TV_KEY_VALUES), 0, 24);
        *f::<u8>(d, TV_KEY_VALUES_FLAG) = rd(s, TV_KEY_VALUES_FLAG);
        *f::<u8>(d, TV_RACE) = 0;
        (*(d.add(TV_RACE) as *const AtomicBool)).store(false, Ordering::SeqCst);
    }
}

/// `TableView::operator=(const TableView&)` (inline).
///
/// # Safety
///
/// `d` points to the live (or, for a constructor, writable) destination member. `s` points to the live source member.
pub(crate) unsafe fn table_view_copy_assign(d: *mut u8, s: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if core::ptr::eq(d, s) {
            return;
        }
        v_copy_assign(d.add(TV_KEY_VALUES), s.add(TV_KEY_VALUES), 0x7fff_ffff_ffff_fff8);
        *f::<u8>(d, TV_KEY_VALUES_FLAG) = rd(s, TV_KEY_VALUES_FLAG);
        let de = rd::<u8>(d, TV_QUERY_ENGAGED) != 0;
        let se = rd::<u8>(s, TV_QUERY_ENGAGED) != 0;
        if de && se {
            query_copy_assign(d.add(TV_QUERY), s.add(TV_QUERY));
        } else if de {
            *f::<u8>(d, TV_QUERY_ENGAGED) = 0;
            query_d1(d.add(TV_QUERY));
        } else if se {
            query_copy(d.add(TV_QUERY), s.add(TV_QUERY));
            *f::<u8>(d, TV_QUERY_ENGAGED) = 1;
        }
        v_copy_assign(d.add(TV_LAST_SEEN), s.add(TV_LAST_SEEN), 0x7fff_ffff_ffff_fff0);
        *f::<u64>(d, TV_LIMIT) = rd(s, TV_LIMIT);
        // m_source_column_key, m_linked_obj
        core::ptr::copy_nonoverlapping(s.add(0x18), d.add(0x18), 0x5d - 0x18);
        // m_collection_source = clone or null
        let cs: *const u8 = rd(s, TV_COLLECTION_SOURCE);
        let mut clone: *mut u8 = null_mut();
        if !cs.is_null() {
            let f_clone: unsafe extern "C-unwind" fn(*mut *mut u8, *const u8) -> *mut *mut u8 =
                core::mem::transmute(vfn(cs, VS_CLONE_OBJ_LIST));
            f_clone(&mut clone, cs);
        }
        let old: *mut u8 = rd(d, TV_COLLECTION_SOURCE);
        *f::<*mut u8>(d, TV_COLLECTION_SOURCE) = clone;
        if !old.is_null() {
            vdelete(old);
        }
        ordering_copy_assign(d.add(TV_ORDERING), s.add(TV_ORDERING));
    }
}

// ---------------------------------------------------------------------------
// optional<vector<size_t>>
// ---------------------------------------------------------------------------

/// Copy construction (the destination is uninitialized).
///
/// # Safety
///
/// `d` points to the live (or, for a constructor, writable) destination member. `s` points to the live source member.
unsafe fn list_indices_copy(d: *mut u8, s: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<u8>(d, 0x18) = 0;
        if opt_engaged(s) {
            vec8_copy(d, s);
            *f::<u8>(d, 0x18) = 1;
        }
    }
}
/// `std::vector<size_t>` copy construction: an exactly sized buffer.
///
/// # Safety
///
/// `d` points to the live (or, for a constructor, writable) destination member. `s` points to the live source member.
pub(crate) unsafe fn vec8_copy(d: *mut u8, s: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let b: *const u8 = rd(s, 0);
        let e: *const u8 = rd(s, 8);
        let n = e as usize - b as usize;
        *f::<[usize; 3]>(d, 0) = [0; 3];
        let p = if n == 0 {
            null_mut()
        } else {
            if n > 0x7fff_ffff_ffff_fff8 {
                throw_bad_array_new_length();
            }
            operator_new(n)
        };
        *f::<[*mut u8; 3]>(d, 0) = [p, p, p.wrapping_add(n)];
        if n > 0 {
            core::ptr::copy(b, p, n);
        }
        *f::<*mut u8>(d, 8) = p.wrapping_add(n);
    }
}
/// Copy assignment.
///
/// # Safety
///
/// `d` points to the live (or, for a constructor, writable) destination member. `s` points to the live source member.
unsafe fn list_indices_copy_assign(d: *mut u8, s: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let de = opt_engaged(d);
        let se = opt_engaged(s);
        if de && se {
            v_copy_assign(d, s, 0x7fff_ffff_ffff_fff8);
        } else if de {
            opt_reset(d);
        } else if se {
            vec8_copy(d, s);
            *f::<u8>(d, 0x18) = 1;
        }
    }
}
/// Move construction.
///
/// # Safety
///
/// `d` points to the live (or, for a constructor, writable) destination member. `s` points to the live source member.
unsafe fn list_indices_move(d: *mut u8, s: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<u8>(d, 0x18) = 0;
        if opt_engaged(s) {
            core::ptr::copy_nonoverlapping(s, d, 24);
            core::ptr::write_bytes(s, 0, 24);
            *f::<u8>(d, 0x18) = 1;
        }
    }
}

// ---------------------------------------------------------------------------
// Constructors
// ---------------------------------------------------------------------------

/// Destroys the members built so far if a constructor unwinds.
struct CtorGuard {
    r: *mut u8,
    /// 1: + query; 2: + table view; 3: + ordering; 4: + collection
    stage: u8,
}
impl Drop for CtorGuard {
    fn drop(&mut self) {
        // SAFETY: `stage` records which members of `r` are constructed.
        unsafe {
            let r = self.r;
            if self.stage >= 4 {
                sp_destroy(r.add(R_COLLECTION));
            }
            if self.stage >= 3 {
                ordering_d1(r.add(R_ORDERING));
            }
            if self.stage >= 2 {
                table_view_d1(r.add(R_TV));
            }
            if self.stage >= 1 {
                query_d1(r.add(R_QUERY));
            }
            sp_destroy(r.add(R_REALM));
        }
    }
}

/// `other.m_object_schema.load()`: `get_object_schema()` fills that slot
/// with an atomic exchange.
///
/// # Safety
///
/// `o` points to the `Results` whose object schema is loaded.
#[inline]
unsafe fn load_object_schema(o: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (*(o.add(R_OBJECT_SCHEMA) as *const core::sync::atomic::AtomicPtr<u8>)).load(core::sync::atomic::Ordering::SeqCst)
    }
}

/// The members after `m_descriptor_ordering`, for `mode`.
///
/// # Safety
///
/// `r` is a `Results` whose members up to the collection are built.
unsafe fn init_tail(r: *mut u8, mode: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<u8>(r, R_LIST_INDICES_ENGAGED) = 0;
        *f::<u32>(r, R_MODE) = mode;
        *f::<u32>(r, R_POLICY) = POLICY_AUTO;
        *f::<u64>(r, R_LAST_VERSION) = 0;
        *f::<u64>(r, R_ITERATOR) = 0;
        *f::<[u64; 2]>(r, R_NOTIFIER) = [0, 0];
        init_mutex(r);
    }
}

/// `Results::Results()`
///
/// # Safety
///
/// `r` is `Results` storage.
#[export_name = "_ZN5realm7ResultsC1Ev"]
pub unsafe extern "C-unwind" fn results_default_c1(r: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<[u64; 2]>(r, R_REALM) = [0, 0];
        *f::<u64>(r, R_OBJECT_SCHEMA) = 0;
        query_default(r.add(R_QUERY));
        *f::<[u64; 2]>(r, R_TABLE) = [0, 0];
        table_view_default(r.add(R_TV));
        ordering_default(r.add(R_ORDERING));
        *f::<[u64; 2]>(r, R_COLLECTION) = [0, 0];
        *f::<u8>(r, R_LIST_INDICES_ENGAGED) = 0;
        *f::<[u64; 2]>(r, R_NOTIFIER) = [0, 0];
        *f::<[u32; 2]>(r, R_MODE) = [MODE_EMPTY, POLICY_AUTO];
        *f::<u64>(r, R_LAST_VERSION) = 0;
        *f::<u64>(r, R_ITERATOR) = 0;
        *f::<u64>(r, R_MUTEX) = 0;
    }
}
/// # Safety
///
/// `r` is `Results` storage.
#[export_name = "_ZN5realm7ResultsC2Ev"]
pub unsafe extern "C-unwind" fn results_default_c2(r: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_default_c1(r)
    }
}

/// `Results::Results(SharedRealm r, Query q, DescriptorOrdering o)`
///
/// # Safety
///
/// `r` is `Results` storage. `realm` points to a `shared_ptr<Realm>` (moved from). `q` points to a live `Query` (moved from). `o` points to a `DescriptorOrdering` (moved from).
#[export_name = "_ZN5realm7ResultsC1ESt10shared_ptrINS_5RealmEENS_5QueryENS_18DescriptorOrderingE"]
pub unsafe extern "C-unwind" fn results_query_c1(r: *mut u8, realm: *mut u8, q: *mut u8, o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_move(r.add(R_REALM), realm);
        *f::<u64>(r, R_OBJECT_SCHEMA) = 0;
        let mut g = CtorGuard { r, stage: 0 };
        query_move(r.add(R_QUERY), q);
        g.stage = 1;
        let table: TableRefRepr = rd(r, R_QUERY + L::Query_m_table);
        *f::<TableRefRepr>(r, R_TABLE) = table;
        table_view_from_table(r.add(R_TV), table);
        g.stage = 2;
        ordering_move(r.add(R_ORDERING), o);
        g.stage = 3;
        *f::<[u64; 2]>(r, R_COLLECTION) = [0, 0];
        // init_tail allocates the mutex for a frozen realm and can throw.
        init_tail(r, MODE_QUERY);
        core::mem::forget(g);
    }
}
/// # Safety
///
/// `r` is `Results` storage. `realm` points to a `shared_ptr<Realm>` (moved from). `q` points to a live `Query` (moved from). `o` points to a `DescriptorOrdering` (moved from).
#[export_name = "_ZN5realm7ResultsC2ESt10shared_ptrINS_5RealmEENS_5QueryENS_18DescriptorOrderingE"]
pub unsafe extern "C-unwind" fn results_query_c2(r: *mut u8, realm: *mut u8, q: *mut u8, o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_query_c1(r, realm, q, o)
    }
}

/// `Results::Results(SharedRealm r, ConstTableRef table)`
///
/// # Safety
///
/// `r` is `Results` storage. `realm` points to a `shared_ptr<Realm>` (moved from). `table` is a live table ref.
#[export_name = "_ZN5realm7ResultsC1ESt10shared_ptrINS_5RealmEENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn results_table_c1(r: *mut u8, realm: *mut u8, table: TableRefRepr) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_move(r.add(R_REALM), realm);
        *f::<u64>(r, R_OBJECT_SCHEMA) = 0;
        let mut g = CtorGuard { r, stage: 0 };
        query_default(r.add(R_QUERY));
        g.stage = 1;
        *f::<TableRefRepr>(r, R_TABLE) = table;
        table_view_from_table(r.add(R_TV), table);
        g.stage = 2;
        ordering_default(r.add(R_ORDERING));
        g.stage = 3;
        *f::<[u64; 2]>(r, R_COLLECTION) = [0, 0];
        init_tail(r, MODE_TABLE);
        core::mem::forget(g);
    }
}
/// # Safety
///
/// `r` is `Results` storage. `realm` points to a `shared_ptr<Realm>` (moved from). `table` is a live table ref.
#[export_name = "_ZN5realm7ResultsC2ESt10shared_ptrINS_5RealmEENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn results_table_c2(r: *mut u8, realm: *mut u8, table: TableRefRepr) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_table_c1(r, realm, table)
    }
}

/// `Results::Results(const Class& cls)`: `Results(cls.get_realm(), cls.get_table())`.
///
/// # Safety
///
/// `r` is `Results` storage. `cls` points to a live `Class`.
#[export_name = "_ZN5realm7ResultsC1ERKNS_5ClassE"]
pub unsafe extern "C-unwind" fn results_class_c1(r: *mut u8, cls: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut realm = [0usize; 2];
        sp_copy(realm.as_mut_ptr().cast(), cls);
        struct Release([usize; 2]);
        impl Drop for Release {
            fn drop(&mut self) {
                // SAFETY: the guard owns this `shared_ptr` copy.
                unsafe { sp_destroy(self.0.as_mut_ptr().cast()) }
            }
        }
        let mut param = Release(realm);
        results_table_c1(r, param.0.as_mut_ptr().cast(), rd(cls, 0x18));
    }
}
/// # Safety
///
/// `r` is `Results` storage. `cls` points to a live `Class`.
#[export_name = "_ZN5realm7ResultsC2ERKNS_5ClassE"]
pub unsafe extern "C-unwind" fn results_class_c2(r: *mut u8, cls: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_class_c1(r, cls)
    }
}

/// The start shared by the collection constructors: realm, a default query,
/// `m_table(coll->get_target_table())`, a default table view.
///
/// # Safety
///
/// `r` is `Results` storage. `realm` points to a `shared_ptr<Realm>` (moved from). `coll` points to a `shared_ptr<CollectionBase>` (moved from).
unsafe fn collection_head(r: *mut u8, realm: *mut u8, coll: *const u8) -> CtorGuard {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_move(r.add(R_REALM), realm);
        *f::<u64>(r, R_OBJECT_SCHEMA) = 0;
        let mut g = CtorGuard { r, stage: 0 };
        query_default(r.add(R_QUERY));
        g.stage = 1;
        *f::<TableRefRepr>(r, R_TABLE) = coll_target_table(rd(coll, 0));
        table_view_default(r.add(R_TV));
        g.stage = 2;
        g
    }
}

/// `Results(realm, collection)`: all elements, in their own order.
///
/// # Safety
/// `r` must be memory for a `Results`, `realm` a live `Realm` and `collection` a collection of it.
pub(crate) unsafe fn construct_from_collection(r: *mut u8, mut realm: SharedPtr, mut collection: SharedPtr) {
    // SAFETY: same contract. The two pointers are moved from.
    unsafe {
        let collection: *mut u8 = (&raw mut collection).cast();
        let mut g = collection_head(r, (&raw mut realm).cast(), collection);
        ordering_default(r.add(R_ORDERING));
        g.stage = 3;
        sp_move(r.add(R_COLLECTION), collection);
        g.stage = 4;
        init_tail(r, MODE_COLLECTION);
        core::mem::forget(g);
    }
}

/// `Results::Results(shared_ptr<Realm> r, shared_ptr<CollectionBase> coll,
/// util::Optional<Query> q, SortDescriptor s)`
///
/// # Safety
///
/// `r` is `Results` storage. `realm` points to a `shared_ptr<Realm>` (moved from). `coll` points to a `shared_ptr<CollectionBase>` (moved from). `q` points to an `optional<Query>` and `s` to a `SortDescriptor` (both moved from).
#[export_name = "_ZN5realm7ResultsC1ESt10shared_ptrINS_5RealmEES1_INS_14CollectionBaseEESt8optionalINS_5QueryEENS_14SortDescriptorE"]
pub unsafe extern "C-unwind" fn results_collection_sort_c1(r: *mut u8, realm: *mut u8, coll: *mut u8, q: *mut u8, s: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut g = collection_head(r, realm, coll);
        ordering_default(r.add(R_ORDERING));
        g.stage = 3;
        sp_move(r.add(R_COLLECTION), coll);
        g.stage = 4;
        init_tail(r, MODE_COLLECTION);
        // The body: from here a throw also destroys the later members.
        let body = BodyGuard(r);
        core::mem::forget(g);
        if rd::<u8>(q, L::Query_SIZE) != 0 {
            query_move_assign(r.add(R_QUERY), q);
            set_mode(r, MODE_QUERY);
        }
        append_sort_copy(r.add(R_ORDERING), s);
        core::mem::forget(body);
    }
}
/// # Safety
///
/// `r` is `Results` storage. `realm` points to a `shared_ptr<Realm>` (moved from). `coll` points to a `shared_ptr<CollectionBase>` (moved from). `q` points to an `optional<Query>` and `s` to a `SortDescriptor` (both moved from).
#[export_name = "_ZN5realm7ResultsC2ESt10shared_ptrINS_5RealmEES1_INS_14CollectionBaseEESt8optionalINS_5QueryEENS_14SortDescriptorE"]
pub unsafe extern "C-unwind" fn results_collection_sort_c2(r: *mut u8, realm: *mut u8, coll: *mut u8, q: *mut u8, s: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_collection_sort_c1(r, realm, coll, q, s)
    }
}

/// `ordering.append_sort(std::move(s))`: SortDescriptor declares its
/// destructor, so the by-value argument is a copy.
///
/// # Safety
///
/// `ordering` points to a live `DescriptorOrdering`, `s` to a live `SortDescriptor`.
pub(crate) unsafe fn append_sort_copy(ordering: *mut u8, s: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut tmp = core::mem::MaybeUninit::<[u64; L::SortDescriptor_SIZE / 8]>::uninit();
        sort_descriptor_copy(tmp.as_mut_ptr().cast(), s);
        struct Arg([u64; L::SortDescriptor_SIZE / 8]);
        impl Drop for Arg {
            fn drop(&mut self) {
                // SAFETY: the guard holds the constructed descriptor copy.
                unsafe { sort_descriptor_d1(self.0.as_mut_ptr().cast()) }
            }
        }
        let mut arg = Arg(tmp.assume_init());
        ordering_append_sort(ordering, arg.0.as_mut_ptr().cast(), L::SortDescriptor_MergeMode_prepend);
    }
}

/// Destroys a fully built Results if a constructor body unwinds.
struct BodyGuard(*mut u8);
impl Drop for BodyGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only over a fully built `Results`.
        unsafe { results_d1(self.0) }
    }
}

/// `Results::Results(shared_ptr<Realm> r, shared_ptr<CollectionBase> coll,
/// DescriptorOrdering o)`
///
/// # Safety
///
/// `r` is `Results` storage. `realm` points to a `shared_ptr<Realm>` (moved from). `coll` points to a `shared_ptr<CollectionBase>` (moved from). `o` points to a `DescriptorOrdering` (moved from).
#[export_name = "_ZN5realm7ResultsC1ESt10shared_ptrINS_5RealmEES1_INS_14CollectionBaseEENS_18DescriptorOrderingE"]
pub unsafe extern "C-unwind" fn results_collection_c1(r: *mut u8, realm: *mut u8, coll: *mut u8, o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut g = collection_head(r, realm, coll);
        ordering_move(r.add(R_ORDERING), o);
        g.stage = 3;
        sp_move(r.add(R_COLLECTION), coll);
        g.stage = 4;
        init_tail(r, MODE_COLLECTION);
        core::mem::forget(g);
    }
}
/// # Safety
///
/// `r` is `Results` storage. `realm` points to a `shared_ptr<Realm>` (moved from). `coll` points to a `shared_ptr<CollectionBase>` (moved from). `o` points to a `DescriptorOrdering` (moved from).
#[export_name = "_ZN5realm7ResultsC2ESt10shared_ptrINS_5RealmEES1_INS_14CollectionBaseEENS_18DescriptorOrderingE"]
pub unsafe extern "C-unwind" fn results_collection_c2(r: *mut u8, realm: *mut u8, coll: *mut u8, o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_collection_c1(r, realm, coll, o)
    }
}

/// `Results::Results(shared_ptr<Realm> r, TableView tv, DescriptorOrdering o)`
///
/// # Safety
///
/// `r` is `Results` storage. `realm` points to a `shared_ptr<Realm>` (moved from). `tv` points to a live `TableView` (moved from). `o` points to a `DescriptorOrdering` (moved from).
#[export_name = "_ZN5realm7ResultsC1ESt10shared_ptrINS_5RealmEENS_9TableViewENS_18DescriptorOrderingE"]
pub unsafe extern "C-unwind" fn results_table_view_c1(r: *mut u8, realm: *mut u8, tv: *mut u8, o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_move(r.add(R_REALM), realm);
        *f::<u64>(r, R_OBJECT_SCHEMA) = 0;
        let mut g = CtorGuard { r, stage: 0 };
        query_default(r.add(R_QUERY));
        g.stage = 1;
        *f::<[u64; 2]>(r, R_TABLE) = [0, 0];
        table_view_move(r.add(R_TV), tv);
        g.stage = 2;
        ordering_move(r.add(R_ORDERING), o);
        g.stage = 3;
        *f::<[u64; 2]>(r, R_COLLECTION) = [0, 0];
        init_tail(r, MODE_TABLE_VIEW);
        core::mem::forget(g);
        // m_table = m_table_view.get_parent()
        *f::<[u64; 2]>(r, R_TABLE) = rd(r, R_TV + TV_TABLE);
    }
}
/// # Safety
///
/// `r` is `Results` storage. `realm` points to a `shared_ptr<Realm>` (moved from). `tv` points to a live `TableView` (moved from). `o` points to a `DescriptorOrdering` (moved from).
#[export_name = "_ZN5realm7ResultsC2ESt10shared_ptrINS_5RealmEENS_9TableViewENS_18DescriptorOrderingE"]
pub unsafe extern "C-unwind" fn results_table_view_c2(r: *mut u8, realm: *mut u8, tv: *mut u8, o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_table_view_c1(r, realm, tv, o)
    }
}

// ---------------------------------------------------------------------------
// Copy, move, destruction
// ---------------------------------------------------------------------------

/// `Results::Results(const Results&)`
///
/// # Safety
///
/// `r` is `Results` storage. `o` points to a live `Results`.
#[export_name = "_ZN5realm7ResultsC1ERKS0_"]
pub unsafe extern "C-unwind" fn results_copy_c1(r: *mut u8, o: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_copy(r.add(R_REALM), o.add(R_REALM));
        *f::<*mut u8>(r, R_OBJECT_SCHEMA) = load_object_schema(o);
        let mut g = CtorGuard { r, stage: 0 };
        query_copy(r.add(R_QUERY), o.add(R_QUERY));
        g.stage = 1;
        *f::<[u64; 2]>(r, R_TABLE) = rd(o, R_TABLE);
        table_view_copy(r.add(R_TV), o.add(R_TV));
        g.stage = 2;
        ordering_copy(r.add(R_ORDERING), o.add(R_ORDERING));
        g.stage = 3;
        sp_copy(r.add(R_COLLECTION), o.add(R_COLLECTION));
        struct Coll(*mut u8);
        impl Drop for Coll {
            fn drop(&mut self) {
                // SAFETY: armed right after the collection pointer is copied.
                unsafe { sp_destroy(self.0) }
            }
        }
        let gc = Coll(r.add(R_COLLECTION));
        list_indices_copy(r.add(R_LIST_INDICES), o.add(R_LIST_INDICES));
        core::mem::forget(gc);
        core::mem::forget(g);
        *f::<[u64; 2]>(r, R_NOTIFIER) = [0, 0];
        *f::<u64>(r, R_MODE) = rd(o, R_MODE);
        *f::<u64>(r, R_LAST_VERSION) = rd(o, R_LAST_VERSION);
        *f::<u64>(r, R_ITERATOR) = 0;
        *f::<u64>(r, R_MUTEX) = 0;
        let body = BodyGuard(r);
        iterator_wrapper_assign(r.add(R_ITERATOR), o.add(R_ITERATOR));
        if !rd::<*const u8>(o, R_MUTEX).is_null() {
            *f::<*mut u8>(r, R_MUTEX) = new_mutex();
        }
        core::mem::forget(body);
    }
}
/// # Safety
///
/// `r` is `Results` storage. `o` points to a live `Results`.
#[export_name = "_ZN5realm7ResultsC2ERKS0_"]
pub unsafe extern "C-unwind" fn results_copy_c2(r: *mut u8, o: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_copy_c1(r, o)
    }
}

/// `Results::Results(Results&&)`
///
/// # Safety
///
/// `r` is `Results` storage. `o` points to a live `Results` (moved from).
#[export_name = "_ZN5realm7ResultsC1EOS0_"]
pub unsafe extern "C-unwind" fn results_move_c1(r: *mut u8, o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_move(r.add(R_REALM), o.add(R_REALM));
        *f::<*mut u8>(r, R_OBJECT_SCHEMA) = load_object_schema(o);
        let g = CtorGuard { r, stage: 0 };
        query_move(r.add(R_QUERY), o.add(R_QUERY));
        core::mem::forget(g);
        *f::<[u64; 2]>(r, R_TABLE) = rd(o, R_TABLE);
        table_view_move(r.add(R_TV), o.add(R_TV));
        ordering_move(r.add(R_ORDERING), o.add(R_ORDERING));
        sp_move(r.add(R_COLLECTION), o.add(R_COLLECTION));
        list_indices_move(r.add(R_LIST_INDICES), o.add(R_LIST_INDICES));
        sp_move(r.add(R_NOTIFIER), o.add(R_NOTIFIER));
        *f::<u64>(r, R_MODE) = rd(o, R_MODE);
        *f::<u64>(r, R_LAST_VERSION) = rd(o, R_LAST_VERSION);
        *f::<u64>(r, R_ITERATOR) = rd(o, R_ITERATOR);
        *f::<u64>(o, R_ITERATOR) = 0;
        *f::<u64>(r, R_MUTEX) = rd(o, R_MUTEX);
        *f::<u64>(o, R_MUTEX) = 0;
    }
}
/// # Safety
///
/// `r` is `Results` storage. `o` points to a live `Results` (moved from).
#[export_name = "_ZN5realm7ResultsC2EOS0_"]
pub unsafe extern "C-unwind" fn results_move_c2(r: *mut u8, o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_move_c1(r, o)
    }
}

/// `Results& Results::operator=(const Results&)`
///
/// # Safety
///
/// `r` and `o` point to live `Results`s.
#[export_name = "_ZN5realm7ResultsaSERKS0_"]
pub unsafe extern "C-unwind" fn results_copy_assign(r: *mut u8, o: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_copy_assign(r.add(R_REALM), o.add(R_REALM));
        *f::<*mut u8>(r, R_OBJECT_SCHEMA) = load_object_schema(o);
        query_copy_assign(r.add(R_QUERY), o.add(R_QUERY));
        *f::<[u64; 2]>(r, R_TABLE) = rd(o, R_TABLE);
        table_view_copy_assign(r.add(R_TV), o.add(R_TV));
        ordering_copy_assign(r.add(R_ORDERING), o.add(R_ORDERING));
        sp_copy_assign(r.add(R_COLLECTION), o.add(R_COLLECTION));
        list_indices_copy_assign(r.add(R_LIST_INDICES), o.add(R_LIST_INDICES));
        if !core::ptr::eq(r, o) {
            handle_reset(r.add(R_NOTIFIER));
        }
        *f::<u64>(r, R_MODE) = rd(o, R_MODE);
        *f::<u64>(r, R_LAST_VERSION) = rd(o, R_LAST_VERSION);
        iterator_wrapper_assign(r.add(R_ITERATOR), o.add(R_ITERATOR));
        if !core::ptr::eq(r, o) {
            if !rd::<*const u8>(o, R_MUTEX).is_null() {
                mutex_assign(r, new_mutex());
            } else {
                mutex_assign(r, null_mut());
            }
        }
        r
    }
}

/// `Results& Results::operator=(Results&&)`
///
/// # Safety
///
/// `r` and `o` point to live `Results`s (`o` moved from).
#[export_name = "_ZN5realm7ResultsaSEOS0_"]
pub unsafe extern "C-unwind" fn results_move_assign(r: *mut u8, o: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v: [usize; 2] = rd(o, R_REALM);
        *f::<[usize; 2]>(o, R_REALM) = [0, 0];
        sp_move_assign(r.add(R_REALM), v);
        *f::<*mut u8>(r, R_OBJECT_SCHEMA) = load_object_schema(o);
        query_move_assign(r.add(R_QUERY), o.add(R_QUERY));
        *f::<[u64; 2]>(r, R_TABLE) = rd(o, R_TABLE);
        table_view_move_assign(r.add(R_TV), o.add(R_TV));
        ordering_move_assign(r.add(R_ORDERING), o.add(R_ORDERING));
        let v: [usize; 2] = rd(o, R_COLLECTION);
        *f::<[usize; 2]>(o, R_COLLECTION) = [0, 0];
        sp_move_assign(r.add(R_COLLECTION), v);
        optional_vec_move_assign(r.add(R_LIST_INDICES), o.add(R_LIST_INDICES));
        let v: [usize; 2] = rd(o, R_NOTIFIER);
        *f::<[usize; 2]>(o, R_NOTIFIER) = [0, 0];
        handle_assign(r.add(R_NOTIFIER), v);
        *f::<u64>(r, R_MODE) = rd(o, R_MODE);
        *f::<u64>(r, R_LAST_VERSION) = rd(o, R_LAST_VERSION);
        let it: *mut u8 = rd(o, R_ITERATOR);
        *f::<u64>(o, R_ITERATOR) = 0;
        iterator_assign(r.add(R_ITERATOR), it);
        let m: *mut u8 = rd(o, R_MUTEX);
        *f::<u64>(o, R_MUTEX) = 0;
        mutex_assign(r, m);
        r
    }
}

/// `Results::~Results()`
///
/// # Safety
///
/// `r` points to a live `Results`, not used again.
#[export_name = "_ZN5realm7ResultsD1Ev"]
pub unsafe extern "C-unwind" fn results_d1(r: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let m: *mut u8 = rd(r, R_MUTEX);
        if !m.is_null() {
            operator_delete(m, MUTEX_SIZE);
        }
        let it: *mut u8 = rd(r, R_ITERATOR);
        if !it.is_null() {
            iterator_delete(it);
        }
        handle_d1(r.add(R_NOTIFIER));
        if has_list_indices(r) {
            opt_reset(r.add(R_LIST_INDICES));
        }
        sp_destroy(r.add(R_COLLECTION));
        ordering_d1(r.add(R_ORDERING));
        table_view_d1(r.add(R_TV));
        query_d1(r.add(R_QUERY));
        sp_destroy(r.add(R_REALM));
    }
}
/// # Safety
///
/// `r` points to a live `Results`, not used again.
#[export_name = "_ZN5realm7ResultsD2Ev"]
pub unsafe extern "C-unwind" fn results_d2(r: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_d1(r)
    }
}

/// A `Results` built in place on the stack (never moved once constructed).
#[repr(C, align(8))]
pub(crate) struct ResultsBuf(pub(crate) [u8; R_SIZE]);
impl ResultsBuf {
    pub(crate) fn new() -> ResultsBuf {
        ResultsBuf([0; R_SIZE])
    }
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}
/// Destroys the `Results` at this address at scope exit.
pub(crate) struct ResultsAt(pub(crate) *mut u8);
impl Drop for ResultsAt {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only over a fully built `Results`.
        unsafe { results_d1(self.0) }
    }
}
