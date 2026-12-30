//! `Results` construction, copy, move and destruction, the optional mutex,
//! and the inline `TableView` / `DescriptorOrdering` members they use.

use crate::shared_ptr::SharedPtr;
use crate::table_view::TableView;
use super::*;
use crate::cxx::{operator_delete, operator_new};
use crate::object_store::results::helpers::table_view_default;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::table_view::DescriptorOrdering;
use core::mem::size_of;
use core::ptr::null_mut;
use crate::cluster::cluster_d1;
use crate::cluster_tree::iterator::TreeIterator;
use crate::object_store::shared_realm::Realm;
pub(crate) use crate::query::inline::ordering_d1;
pub(crate) use crate::table_view::{table_view_copy, table_view_d1, table_view_from_table};
pub(crate) use crate::query::q::{
    query_c1 as query_default, query_copy_c1 as query_copy, query_d1,
    query_move_assign, query_move_c1 as query_move,
};
pub(crate) use crate::sort_descriptor::{
    ordering_copy_c1 as ordering_copy,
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
            let m: *mut u8 = (*rp(r)).mutex;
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
        let r = rp(r);
        let realm: *const u8 = (*r).realm.0[0];
        let frozen = !realm.is_null() && Realm::from_ptr(realm).is_frozen();
        (&raw mut (*r).mutex).write(if frozen { new_mutex() } else { null_mut() });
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


// ---------------------------------------------------------------------------
// shared_ptr helpers
// ---------------------------------------------------------------------------

/// `shared_ptr` destruction.
///
/// # Safety
///
/// `p` points to a live `shared_ptr`, not used again.
#[inline]
pub(crate) unsafe fn sp_destroy(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe { core::ptr::drop_in_place(p.cast::<SharedPtr>()) }
}

/// `shared_ptr` move construction: the pointer at `src` is taken, and null is left there.
///
/// # Safety
///
/// `src` points to a live `shared_ptr`.
#[inline]
unsafe fn sp_take(src: *mut u8) -> SharedPtr {
    // SAFETY: the caller guarantees the pointer (see `# Safety`).
    unsafe { core::ptr::replace(src.cast::<SharedPtr>(), SharedPtr::null()) }
}

// ---------------------------------------------------------------------------
// DescriptorOrdering (inline move members)
// ---------------------------------------------------------------------------

/// `DescriptorOrdering()`
///
/// # Safety
///
/// `o` points to writable storage for a `DescriptorOrdering`.
pub(crate) unsafe fn ordering_default(o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe { o.cast::<DescriptorOrdering>().write(DescriptorOrdering::new()) }
}
/// `DescriptorOrdering(DescriptorOrdering&&)`: a zero reference count, both
/// vectors taken over.
///
/// # Safety
///
/// `o` points to writable storage for a `DescriptorOrdering`. `src` points to the live source.
pub(crate) unsafe fn ordering_move(o: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe { o.cast::<DescriptorOrdering>().write((*src.cast::<DescriptorOrdering>()).take()) }
}

// ---------------------------------------------------------------------------
// TableView (inline members)
// ---------------------------------------------------------------------------

/// `TableView(TableView&&)` (inline, noexcept).
///
/// # Safety
///
/// `d` points to writable storage for a `TableView`. `s` points to the live source.
pub(crate) unsafe fn table_view_move(d: *mut u8, s: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe { TableView::construct_move(d.cast(), &mut *s.cast::<TableView>()) }
}

// ---------------------------------------------------------------------------
// optional<vector<size_t>>
// ---------------------------------------------------------------------------

/// `std::vector<size_t>` copy construction: an exactly sized buffer.
///
/// # Safety
///
/// `d` points to writable storage for a vector. `s` points to the live source vector.
pub(crate) unsafe fn vec8_copy(d: *mut u8, s: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let source = &*s.cast::<StdVec<usize>>();
        let n = source.len() * 8;
        d.cast::<StdVec<usize>>().write(StdVec::EMPTY);
        let p = if n == 0 {
            null_mut()
        } else {
            if n > 0x7fff_ffff_ffff_fff8 {
                throw_bad_array_new_length();
            }
            operator_new(n)
        };
        if n > 0 {
            core::ptr::copy(source.begin().cast::<u8>(), p, n);
        }
        let p = p.cast::<usize>();
        d.cast::<StdVec<usize>>().write(StdVec::from_raw_parts(p, p.wrapping_add(n / 8), p.wrapping_add(n / 8)));
    }
}

// ---------------------------------------------------------------------------
// Constructors
// ---------------------------------------------------------------------------

/// Destroys the members built so far if a constructor unwinds.
struct CtorGuard {
    r: *mut Results,
    /// 1: + query; 2: + table view; 3: + ordering; 4: + collection
    stage: u8,
}
impl Drop for CtorGuard {
    fn drop(&mut self) {
        // SAFETY: `stage` records which members of `r` are constructed.
        unsafe {
            let r = self.r;
            if self.stage >= 4 {
                core::ptr::drop_in_place(&raw mut (*r).collection);
            }
            if self.stage >= 3 {
                ordering_d1((&raw mut (*r).ordering).cast());
            }
            if self.stage >= 2 {
                table_view_d1((&raw mut (*r).table_view).cast());
            }
            if self.stage >= 1 {
                query_d1((&raw mut (*r).query).cast());
            }
            core::ptr::drop_in_place(&raw mut (*r).realm);
        }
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
        let t = rp(r);
        (&raw mut (*t).list_indices).write(StdVec::EMPTY);
        (&raw mut (*t).list_indices_engaged).write(false);
        (&raw mut (*t).notifier).write(None);
        (&raw mut (*t).mode).write(mode);
        (&raw mut (*t).policy).write(POLICY_AUTO);
        (&raw mut (*t).last_version).write(0);
        (&raw mut (*t).iterator).write(null_mut());
        init_mutex(r);
    }
}

/// `Results::Results()`
///
/// # Safety
///
/// `r` is `Results` storage.
pub unsafe fn results_default_c1(r: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = rp(r);
        (&raw mut (*t).realm).write(SharedPtr::null());
        query_default(field!(r, query));
        (&raw mut (*t).table).write(TableRefRepr { table: null_mut(), version: 0 });
        table_view_default(field!(r, table_view));
        ordering_default(field!(r, ordering));
        (&raw mut (*t).collection).write(SharedPtr::null());
        (&raw mut (*t).list_indices).write(StdVec::EMPTY);
        (&raw mut (*t).list_indices_engaged).write(false);
        (&raw mut (*t).notifier).write(None);
        (&raw mut (*t).mode).write(MODE_EMPTY);
        (&raw mut (*t).policy).write(POLICY_AUTO);
        (&raw mut (*t).last_version).write(0);
        (&raw mut (*t).iterator).write(null_mut());
        (&raw mut (*t).mutex).write(null_mut());
    }
}

/// `Results::Results(SharedRealm r, Query q, DescriptorOrdering o)`
///
/// # Safety
///
/// `r` is `Results` storage. `realm` points to a `shared_ptr<Realm>` (moved from). `q` points to a live `Query` (moved from). `o` points to a `DescriptorOrdering` (moved from).
pub unsafe fn results_query_c1(r: *mut u8, realm: *mut u8, q: *mut u8, o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = rp(r);
        (&raw mut (*t).realm).write(sp_take(realm));
        let mut g = CtorGuard { r: t, stage: 0 };
        query_move(field!(r, query), q);
        g.stage = 1;
        let table = (*t).query.table;
        (&raw mut (*t).table).write(table);
        table_view_from_table(field!(r, table_view), table);
        g.stage = 2;
        ordering_move(field!(r, ordering), o);
        g.stage = 3;
        (&raw mut (*t).collection).write(SharedPtr::null());
        // init_tail allocates the mutex for a frozen realm and can throw.
        init_tail(r, MODE_QUERY);
        core::mem::forget(g);
    }
}

/// `Results::Results(SharedRealm r, ConstTableRef table)`
///
/// # Safety
///
/// `r` is `Results` storage. `realm` points to a `shared_ptr<Realm>` (moved from). `table` is a live table ref.
pub unsafe fn results_table_c1(r: *mut u8, realm: *mut u8, table: TableRefRepr) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = rp(r);
        (&raw mut (*t).realm).write(sp_take(realm));
        let mut g = CtorGuard { r: t, stage: 0 };
        query_default(field!(r, query));
        g.stage = 1;
        (&raw mut (*t).table).write(table);
        table_view_from_table(field!(r, table_view), table);
        g.stage = 2;
        ordering_default(field!(r, ordering));
        g.stage = 3;
        (&raw mut (*t).collection).write(SharedPtr::null());
        init_tail(r, MODE_TABLE);
        core::mem::forget(g);
    }
}

/// The start shared by the collection constructors: realm, a default query,
/// `m_table(coll->get_target_table())`, a default table view.
///
/// # Safety
///
/// `r` is `Results` storage. `realm` points to a `shared_ptr<Realm>` (moved from). `coll` points to a live `shared_ptr<CollectionBase>`.
unsafe fn collection_head(r: *mut u8, realm: *mut u8, coll: *const u8) -> CtorGuard {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = rp(r);
        (&raw mut (*t).realm).write(sp_take(realm));
        let mut g = CtorGuard { r: t, stage: 0 };
        query_default(field!(r, query));
        g.stage = 1;
        (&raw mut (*t).table).write(coll_target_table((*coll.cast::<SharedPtr>()).0[0]));
        table_view_default(field!(r, table_view));
        g.stage = 2;
        g
    }
}

/// `Results(realm, collection)`: all elements, in their own order.
///
/// # Safety
/// `r` must be memory for a `Results`, `realm` a live `Realm` and `collection` a collection of it.
pub(crate) unsafe fn construct_from_collection(r: *mut u8, mut realm: SharedPtr, collection: SharedPtr) {
    // SAFETY: same contract. The realm pointer is moved from.
    unsafe {
        let mut g = collection_head(r, (&raw mut realm).cast(), (&raw const collection).cast());
        ordering_default(field!(r, ordering));
        g.stage = 3;
        (&raw mut (*rp(r)).collection).write(collection);
        g.stage = 4;
        init_tail(r, MODE_COLLECTION);
        core::mem::forget(g);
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
pub unsafe fn results_collection_c1(r: *mut u8, realm: *mut u8, coll: *mut u8, o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut g = collection_head(r, realm, coll);
        ordering_move(field!(r, ordering), o);
        g.stage = 3;
        (&raw mut (*rp(r)).collection).write(sp_take(coll));
        g.stage = 4;
        init_tail(r, MODE_COLLECTION);
        core::mem::forget(g);
    }
}

/// `Results::Results(shared_ptr<Realm> r, TableView tv, DescriptorOrdering o)`
///
/// # Safety
///
/// `r` is `Results` storage. `realm` points to a `shared_ptr<Realm>` (moved from). `tv` points to a live `TableView` (moved from). `o` points to a `DescriptorOrdering` (moved from).
pub unsafe fn results_table_view_c1(r: *mut u8, realm: *mut u8, tv: *mut u8, o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = rp(r);
        (&raw mut (*t).realm).write(sp_take(realm));
        let mut g = CtorGuard { r: t, stage: 0 };
        query_default(field!(r, query));
        g.stage = 1;
        (&raw mut (*t).table).write(TableRefRepr { table: null_mut(), version: 0 });
        table_view_move(field!(r, table_view), tv);
        g.stage = 2;
        ordering_move(field!(r, ordering), o);
        g.stage = 3;
        (&raw mut (*t).collection).write(SharedPtr::null());
        init_tail(r, MODE_TABLE_VIEW);
        core::mem::forget(g);
        // m_table = m_table_view.get_parent()
        (*t).table = (*t).table_view.table_ref();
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
pub unsafe fn results_copy_c1(r: *mut u8, o: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let (t, src) = (rp(r), &*rp(o));
        (&raw mut (*t).realm).write(src.realm.clone());
        let mut g = CtorGuard { r: t, stage: 0 };
        query_copy(field!(r, query), field!(o, query));
        g.stage = 1;
        (&raw mut (*t).table).write(src.table);
        table_view_copy(field!(r, table_view), field!(o, table_view));
        g.stage = 2;
        ordering_copy(field!(r, ordering), field!(o, ordering));
        g.stage = 3;
        (&raw mut (*t).collection).write(src.collection.clone());
        g.stage = 4;
        (&raw mut (*t).list_indices_engaged).write(false);
        (&raw mut (*t).list_indices).write(StdVec::EMPTY);
        if src.list_indices_engaged {
            vec8_copy(field!(r, list_indices), field!(o, list_indices));
            (*t).list_indices_engaged = true;
        }
        core::mem::forget(g);
        (&raw mut (*t).notifier).write(None);
        (&raw mut (*t).mode).write(src.mode);
        (&raw mut (*t).policy).write(src.policy);
        (&raw mut (*t).last_version).write(src.last_version);
        (&raw mut (*t).iterator).write(null_mut());
        (&raw mut (*t).mutex).write(null_mut());
        let body = BodyGuard(r);
        if !src.iterator.is_null() {
            iterator_assign_copy(field!(r, iterator), TreeIterator::from_ptr(src.iterator));
        }
        if !src.mutex.is_null() {
            (*t).mutex = new_mutex();
        }
        core::mem::forget(body);
    }
}

/// `Results::Results(Results&&)`
///
/// # Safety
///
/// `r` is `Results` storage. `o` points to a live `Results` (moved from).
pub unsafe fn results_move_c1(r: *mut u8, o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let (t, src) = (rp(r), rp(o));
        (&raw mut (*t).realm).write(sp_take(field!(o, realm)));
        let g = CtorGuard { r: t, stage: 0 };
        query_move(field!(r, query), field!(o, query));
        core::mem::forget(g);
        (&raw mut (*t).table).write((*src).table);
        table_view_move(field!(r, table_view), field!(o, table_view));
        ordering_move(field!(r, ordering), field!(o, ordering));
        (&raw mut (*t).collection).write(sp_take(field!(o, collection)));
        (&raw mut (*t).list_indices_engaged).write(false);
        (&raw mut (*t).list_indices).write(StdVec::EMPTY);
        if (*src).list_indices_engaged {
            (*t).list_indices = core::mem::replace(&mut (*src).list_indices, StdVec::EMPTY);
            (*t).list_indices_engaged = true;
        }
        (&raw mut (*t).notifier).write((*src).notifier.take());
        (&raw mut (*t).mode).write((*src).mode);
        (&raw mut (*t).policy).write((*src).policy);
        (&raw mut (*t).last_version).write((*src).last_version);
        (&raw mut (*t).iterator).write(core::mem::replace(&mut (*src).iterator, null_mut()));
        (&raw mut (*t).mutex).write(core::mem::replace(&mut (*src).mutex, null_mut()));
    }
}

/// `Results::~Results()`
///
/// # Safety
///
/// `r` points to a live `Results`, not used again.
pub unsafe fn results_d1(r: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = rp(r);
        if !(*t).mutex.is_null() {
            operator_delete((*t).mutex, MUTEX_SIZE);
        }
        if !(*t).iterator.is_null() {
            iterator_delete((*t).iterator);
        }
        set_notifier(r, None);
        if (*t).list_indices_engaged {
            (*t).list_indices_engaged = false;
            drop(LocalVec(core::mem::replace(&mut (*t).list_indices, StdVec::EMPTY)));
        }
        core::ptr::drop_in_place(&raw mut (*t).collection);
        ordering_d1(field!(r, ordering));
        table_view_d1(field!(r, table_view));
        query_d1(field!(r, query));
        core::ptr::drop_in_place(&raw mut (*t).realm);
    }
}

/// A `Results` built in place on the stack (never moved once constructed).
#[repr(C, align(8))]
pub(crate) struct ResultsBuf(pub(crate) [u8; size_of::<Results>()]);
impl ResultsBuf {
    pub(crate) fn new() -> ResultsBuf {
        ResultsBuf([0; size_of::<Results>()])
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
