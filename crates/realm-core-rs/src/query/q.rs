//! `Query`'s construction, copying, destruction and grouping (`query.cpp`).
//!
//! `Query` is laid out as GCC lays out the class (136 bytes):
//! `error_code` (std::string), `m_groups` (vector<QueryGroup>),
//! `m_table_keys` (vector<TableKey>), `m_table`, `m_view`,
//! `m_source_collection`, `m_source_table_view`,
//! `m_owned_source_table_view`, `m_ordering`.
//!
//! Every exported member mirrors the heap traffic of the oracle's code:
//! vectors grow as libstdc++ grows them, nodes are cloned and deleted in the
//! same order, and moved-from `unique_ptr` slots stay owned by the caller
//! until the point where C++ moves them.

use super::inline::{rd, vdtor, vec_free, wr};
use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new};
use crate::query_engine::{parent_default_construct, set_table as node_set_table, v_clone, v_delete, CxxVec, HeapGuard, TableRef, PN_CHILDREN, PN_DT};
use crate::table_ref::TableRefRepr;
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::sync::atomic::{AtomicUsize, Ordering};
use crate::query::inline::table_view_copy;
use crate::query_engine::expression_node_c1;
use crate::transaction::import::{
    import_copy_of_obj_list_ptr as tr_import_list, import_copy_of_table_view as tr_import_tv,
};

pub(crate) const Q_ERROR: usize = 0;
pub(crate) const Q_GROUPS: usize = 0x20;
pub(crate) const Q_TABLE_KEYS: usize = 0x38;
pub(crate) const Q_TABLE: usize = L::Query_m_table;
pub(crate) const Q_VIEW: usize = L::Query_m_view;
pub(crate) const Q_SRC_COLL: usize = 0x68;
pub(crate) const Q_SRC_TV: usize = L::Query_m_source_table_view;
pub(crate) const Q_OWNED_TV: usize = 0x78;
pub(crate) const Q_ORDERING: usize = 0x80;
pub(crate) const Q_SIZE: usize = L::Query_SIZE;
const _: () = assert!(Q_TABLE == 0x50 && Q_VIEW == 0x60 && Q_SRC_TV == 0x70 && Q_SIZE == 0x88);

/// `QueryGroup`: `{unique_ptr<ParentNode> m_root_node; bool m_pending_not;
/// State m_state;}`.
pub(crate) const G_ROOT: usize = 0;
pub(crate) const G_PENDING_NOT: usize = 8;
pub(crate) const G_STATE: usize = 12;
pub(crate) const G_SIZE: usize = 16;
pub(crate) const STATE_OR_CONDITION: u32 = 1;
pub(crate) const STATE_OR_CONDITION_CHILDREN: u32 = 2;

const VS_D0: usize = 8;
const VS_CLONE_OBJ_LIST: usize = L::ObjList_clone_obj_list_VSLOT;
const TABLE_TYPE_ASYMMETRIC: u8 = 2;
const NOT_CONDITION: usize = L::NotNode_m_condition;
const NOT_SIZE: usize = L::NotNode_SIZE;
const EXPR_NODE_SIZE: usize = L::ExpressionNode_SIZE;
/// `Expression::get_base_table()`: between `collect_dependencies` and
/// `description`.
const VS_EXPR_GET_BASE_TABLE: usize = L::Expression_collect_dependencies_VSLOT + 8;
const _: () = assert!(VS_EXPR_GET_BASE_TABLE + 8 == L::Expression_description_VSLOT);


// --- small accessors --------------------------------------------------------

#[inline]
/// # Safety
/// `q` points to a live `Query`.
pub(crate) unsafe fn groups(q: *const u8) -> *mut CxxVec<G_SIZE> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        q.add(Q_GROUPS) as *mut CxxVec<G_SIZE>
    }
}
#[inline]
/// # Safety
/// `q` points to a live `Query`.
pub(crate) unsafe fn table(q: *const u8) -> TableRefRepr {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(q, Q_TABLE)
    }
}
#[inline]
/// # Safety
/// `q` points to a live `Query`.
pub(crate) unsafe fn view(q: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(q, Q_VIEW)
    }
}
#[inline]
/// # Safety
/// `q` points to a live `Query`.
pub(crate) unsafe fn ordering(q: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(q, Q_ORDERING)
    }
}
/// `m_table` as a `ConstTableRef` in the node layer's representation.
#[inline]
///
/// # Safety
/// `q` points to a live `Query`.
pub(crate) unsafe fn node_table(q: *const u8) -> TableRef {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(q, Q_TABLE)
    }
}
/// `bool(m_table)`: a non-null table whose instance version still matches.
#[inline]
///
/// # Safety
/// `q` points to a live `Query`.
pub(crate) unsafe fn table_valid(q: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::table_ref::const_table_ref_bool(q.add(Q_TABLE).cast())
    }
}
/// `m_table->` (checked: throws `StaleAccessor`).
#[inline]
///
/// # Safety
/// `q` points to a live `Query`.
pub(crate) unsafe fn table_arrow(q: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::table_ref::table_ref_arrow(q.add(Q_TABLE).cast())
    }
}
/// `m_table.unchecked_ptr()`
#[inline]
///
/// # Safety
/// `q` points to a live `Query`.
pub(crate) unsafe fn table_ptr(q: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(q, Q_TABLE)
    }
}
/// `root_node()`: `m_groups[0].m_root_node.get()`.
#[inline]
///
/// # Safety
/// `q` points to a live `Query` with at least one group.
pub(crate) unsafe fn root_node(q: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd((*groups(q)).begin, G_ROOT)
    }
}
/// `has_conditions()`
#[inline]
///
/// # Safety
/// `q` points to a live `Query`.
pub(crate) unsafe fn has_conditions(q: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let g = &*groups(q);
        g.len() > 0 && !rd::<*mut u8>(g.begin, G_ROOT).is_null()
    }
}
#[inline]
/// # Safety
/// `q` points to a live `Query` with at least one group.
unsafe fn back(q: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (*groups(q)).end.sub(G_SIZE)
    }
}

/// `delete p` on a `unique_ptr<ParentNode>` slot's pointer, if any.
#[inline]
///
/// # Safety
/// `p` is null or points to a live, heap-allocated `ParentNode` that nothing else owns.
pub(crate) unsafe fn delete_node(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !p.is_null() {
            v_delete(p);
        }
    }
}

/// A `unique_ptr<ParentNode>` temporary owned by Rust code: deletes what it
/// still holds when it goes out of scope (also on unwind).
pub(crate) struct NodeSlot(pub(crate) *mut u8);
impl Drop for NodeSlot {
    fn drop(&mut self) {
        // SAFETY: the slot holds null or a heap node that it alone owns.
        unsafe { delete_node(self.0) }
    }
}
impl NodeSlot {
    pub(crate) fn slot(&mut self) -> *mut *mut u8 {
        &mut self.0
    }
}

// --- bind_ptr<DescriptorOrdering> --------------------------------------------

/// `bind_ptr` copy: `lock add $1, 8(p)`.
#[inline]
///
/// # Safety
/// `p` is null or points to a live `DescriptorOrdering`.
pub(crate) unsafe fn ordering_bind(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !p.is_null() {
            (*(p.add(8) as *const AtomicUsize)).fetch_add(1, Ordering::SeqCst);
        }
    }
}
/// `bind_ptr` release: `lock sub $1, 8(p)`; the last owner deletes through
/// the virtual deleting destructor.
#[inline]
///
/// # Safety
/// `p` is null or points to a live `DescriptorOrdering` whose reference the caller gives up.
pub(crate) unsafe fn ordering_unbind(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !p.is_null() && (*(p.add(8) as *const AtomicUsize)).fetch_sub(1, Ordering::SeqCst) == 1 {
            vdtor(p, VS_D0);
        }
    }
}

// --- std::vector<QueryGroup> --------------------------------------------------

/// `m_groups.emplace_back()`: a zeroed `QueryGroup`.
///
/// # Safety
/// `q` points to a live `Query`.
pub(crate) unsafe fn groups_emplace_back(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let g = &mut *groups(q);
        if g.end != g.cap {
            core::ptr::write_bytes(g.end, 0, G_SIZE);
            g.end = g.end.add(G_SIZE);
        } else {
            let pos = g.len();
            g.realloc_insert(pos, &[0u8; G_SIZE]);
        }
    }
}

/// `~QueryGroup()` over `[b, e)` (std::_Destroy: front to back).
///
/// # Safety
/// `b..e` is a range of live `QueryGroup`s, not used again.
unsafe fn destroy_groups(b: *mut u8, e: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut p = b;
        while p != e {
            delete_node(rd(p, G_ROOT));
            p = p.add(G_SIZE);
        }
    }
}
/// `~vector<QueryGroup>()`
///
/// # Safety
/// `v` points to a live `std::vector<QueryGroup>`, not used again.
pub(crate) unsafe fn groups_destroy(v: *mut CxxVec<G_SIZE>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        destroy_groups((*v).begin, (*v).end);
        vec_free(v.cast());
    }
}

/// `QueryGroup(const QueryGroup&)` into raw storage at `dst`.
///
/// # Safety
/// `dst` is storage for a `QueryGroup`; `src` points to a live one.
unsafe fn group_copy_construct(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let root: *mut u8 = rd(src, G_ROOT);
        wr(dst, G_ROOT, if root.is_null() { core::ptr::null_mut() } else { v_clone(root) });
        wr::<u8>(dst, G_PENDING_NOT, rd(src, G_PENDING_NOT));
        wr::<u32>(dst, G_STATE, rd(src, G_STATE));
    }
}
/// `QueryGroup::operator=(const QueryGroup&)`: `m_state` is not copied.
///
/// # Safety
/// `dst` and `src` point to live `QueryGroup`s.
unsafe fn group_copy_assign(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if dst as *const u8 == src {
            return;
        }
        let root: *mut u8 = rd(src, G_ROOT);
        let new = if root.is_null() { core::ptr::null_mut() } else { v_clone(root) };
        let old: *mut u8 = rd(dst, G_ROOT);
        wr(dst, G_ROOT, new);
        delete_node(old);
        wr::<u8>(dst, G_PENDING_NOT, rd(src, G_PENDING_NOT));
    }
}

/// `std::__uninitialized_copy_a` of groups: on unwind the constructed
/// prefix is destroyed.
///
/// # Safety
/// `src_b..src_e` is a range of live `QueryGroup`s; `dst` is storage for as many.
unsafe fn uninit_copy_groups(src_b: *const u8, src_e: *const u8, dst: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        struct G {
            b: *mut u8,
            e: *mut u8,
        }
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: `b..e` is the prefix of groups constructed so far.
                unsafe { destroy_groups(self.b, self.e) }
            }
        }
        let mut g = G { b: dst, e: dst };
        let mut s = src_b;
        while s != src_e {
            group_copy_construct(g.e, s);
            g.e = g.e.add(G_SIZE);
            s = s.add(G_SIZE);
        }
        let e = g.e;
        core::mem::forget(g);
        e
    }
}

/// Exact-size storage for `n` groups (`_M_allocate`).
fn groups_allocate(n: usize) -> *mut u8 {
    if n == 0 {
        core::ptr::null_mut()
    } else {
        // SAFETY: `operator new` has no preconditions (it throws on failure).
        unsafe { operator_new(n * G_SIZE) }
    }
}

/// `vector<QueryGroup>(const vector&)` into the zeroed `dst`.
///
/// # Safety
/// `dst` points to a zeroed `std::vector<QueryGroup>`; `src` to a live one.
pub(crate) unsafe fn groups_copy_construct(dst: *mut CxxVec<G_SIZE>, src: *const CxxVec<G_SIZE>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = (*src).len();
        let p = groups_allocate(n);
        (*dst).begin = p;
        (*dst).end = p;
        (*dst).cap = p.wrapping_add(n * G_SIZE);
        let hg = if p.is_null() { None } else { Some(HeapGuard(p, n * G_SIZE)) };
        let e = uninit_copy_groups((*src).begin, (*src).end, p);
        core::mem::forget(hg);
        (*dst).end = e;
    }
}

/// `vector<QueryGroup>::operator=(const vector&)`
///
/// # Safety
/// `dst` and `src` point to live `std::vector<QueryGroup>`s.
pub(crate) unsafe fn groups_copy_assign(dst: *mut CxxVec<G_SIZE>, src: *const CxxVec<G_SIZE>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if dst as *const CxxVec<G_SIZE> == src {
            return;
        }
        let n = (*src).len();
        let (sb, se) = ((*src).begin, (*src).end);
        if n > (*dst).capacity() {
            // _M_allocate_and_copy, then destroy and release the old storage.
            let p = groups_allocate(n);
            let hg = if p.is_null() { None } else { Some(HeapGuard(p, n * G_SIZE)) };
            uninit_copy_groups(sb, se, p);
            core::mem::forget(hg);
            destroy_groups((*dst).begin, (*dst).end);
            vec_free(dst.cast());
            (*dst).begin = p;
            (*dst).cap = p.add(n * G_SIZE);
            (*dst).end = p.add(n * G_SIZE);
        } else if (*dst).len() >= n {
            let b = (*dst).begin;
            for i in 0..n {
                group_copy_assign(b.add(i * G_SIZE), sb.add(i * G_SIZE));
            }
            let new_end = b.add(n * G_SIZE);
            destroy_groups(new_end, (*dst).end);
            (*dst).end = new_end;
        } else {
            let b = (*dst).begin;
            let have = (*dst).len();
            for i in 0..have {
                group_copy_assign(b.add(i * G_SIZE), sb.add(i * G_SIZE));
            }
            uninit_copy_groups(sb.add(have * G_SIZE), se, (*dst).end);
            (*dst).end = b.add(n * G_SIZE);
        }
    }
}

// --- construction -------------------------------------------------------------

/// The default member initializers: everything zero, `m_table` null.
///
/// # Safety
/// `q` is storage for a `Query`.
unsafe fn zero_members(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::write_bytes(q, 0, Q_SIZE);
        // error_code: an empty SSO string.
        std_string_from_bytes(q.add(Q_ERROR), b"");
    }
}

/// `~Query()` member by member, in reverse declaration order.
///
/// # Safety
/// `q` points to a live `Query`, not used again.
pub(crate) unsafe fn query_destroy(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ordering_unbind(ordering(q));
        let tv: *mut u8 = rd(q, Q_OWNED_TV);
        if !tv.is_null() {
            vdtor(tv, VS_D0);
        }
        let sc: *mut u8 = rd(q, Q_SRC_COLL);
        if !sc.is_null() {
            vdtor(sc, VS_D0);
        }
        vec_free(q.add(Q_TABLE_KEYS));
        groups_destroy(groups(q));
        std_string_dispose(q.add(Q_ERROR));
    }
}

/// Runs `query_destroy` on unwind (a constructor body that throws after all
/// members are initialized).
pub(crate) struct QueryGuard(pub(crate) *mut u8);
impl Drop for QueryGuard {
    fn drop(&mut self) {
        // SAFETY: armed only while `self.0` is a `Query` whose members are all initialized.
        unsafe { query_destroy(self.0) }
    }
}
impl QueryGuard {
    pub(crate) fn disarm(self) {
        core::mem::forget(self)
    }
}

/// `void Query::create()`
///
/// # Safety
/// `q` points to a live `Query`.
pub(crate) unsafe fn create(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if table_valid(q) && rd::<u8>(table_arrow(q), L::Table_m_table_type) == TABLE_TYPE_ASYMMETRIC {
            crate::obj::throw_illegal_operation(b"Query on ephemeral objects not allowed");
        }
        groups_emplace_back(q);
    }
}

/// Members initialized, then `create()`; on unwind the members are destroyed.
///
/// # Safety
/// `q` points to a `Query` whose members are initialized; on unwind they are destroyed.
unsafe fn construct_then_create(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let g = QueryGuard(q);
        create(q);
        g.disarm();
    }
}

/// `Query::Query()`
///
/// # Safety
/// `q` is storage for a `Query`.
pub(crate) unsafe fn query_default(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        zero_members(q);
        construct_then_create(q);
    }
}
#[export_name = "_ZN5realm5QueryC2Ev"]
/// # Safety
/// `q` is storage for a `Query`.
pub unsafe extern "C-unwind" fn query_c2(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_default(q)
    }
}
#[export_name = "_ZN5realm5QueryC1Ev"]
/// # Safety
/// `q` is storage for a `Query`.
pub unsafe extern "C-unwind" fn query_c1(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_default(q)
    }
}

/// `Query(ConstTableRef table, TableView* tv = nullptr)`
///
/// # Safety
/// `q` is storage for a `Query`; `t` is a valid (possibly null) `ConstTableRef`; `tv` is null or points to a `TableView` that outlives the query.
pub(crate) unsafe fn query_with_tv(q: *mut u8, t: TableRefRepr, tv: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        zero_members(q);
        wr(q, Q_TABLE, t);
        wr(q, Q_VIEW, tv);
        wr(q, Q_SRC_TV, tv);
        construct_then_create(q);
    }
}
#[export_name = "_ZN5realm5QueryC2ENS_13ConstTableRefEPNS_9TableViewE"]
/// # Safety
/// `q` is storage for a `Query`; `t` is a valid (possibly null) `ConstTableRef`; `tv` is null or points to a `TableView` that outlives the query.
pub unsafe extern "C-unwind" fn query_c2_tv(q: *mut u8, t: TableRefRepr, tv: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_with_tv(q, t, tv)
    }
}
#[export_name = "_ZN5realm5QueryC1ENS_13ConstTableRefEPNS_9TableViewE"]
/// # Safety
/// `q` is storage for a `Query`; `t` is a valid (possibly null) `ConstTableRef`; `tv` is null or points to a `TableView` that outlives the query.
pub unsafe extern "C-unwind" fn query_c1_tv(q: *mut u8, t: TableRefRepr, tv: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_with_tv(q, t, tv)
    }
}

/// `Query(ConstTableRef table, std::unique_ptr<TableView> tv)`: the
/// argument is passed by invisible reference and moved from.
///
/// # Safety
/// `q` is storage for a `Query`; `t` is a valid (possibly null) `ConstTableRef`; `tv` points to a live `std::unique_ptr<TableView>`, moved from.
unsafe fn query_with_owned_tv(q: *mut u8, t: TableRefRepr, tv: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        zero_members(q);
        wr(q, Q_TABLE, t);
        let p = *tv;
        wr(q, Q_VIEW, p);
        wr(q, Q_SRC_TV, p);
        *tv = core::ptr::null_mut();
        wr(q, Q_OWNED_TV, p);
        construct_then_create(q);
    }
}
#[export_name = "_ZN5realm5QueryC2ENS_13ConstTableRefESt10unique_ptrINS_9TableViewESt14default_deleteIS3_EE"]
/// # Safety
/// `q` is storage for a `Query`; `t` is a valid (possibly null) `ConstTableRef`; `tv` points to a live `std::unique_ptr<TableView>`, moved from.
pub unsafe extern "C-unwind" fn query_c2_owned_tv(q: *mut u8, t: TableRefRepr, tv: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_with_owned_tv(q, t, tv)
    }
}
#[export_name = "_ZN5realm5QueryC1ENS_13ConstTableRefESt10unique_ptrINS_9TableViewESt14default_deleteIS3_EE"]
/// # Safety
/// `q` is storage for a `Query`; `t` is a valid (possibly null) `ConstTableRef`; `tv` points to a live `std::unique_ptr<TableView>`, moved from.
pub unsafe extern "C-unwind" fn query_c1_owned_tv(q: *mut u8, t: TableRefRepr, tv: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_with_owned_tv(q, t, tv)
    }
}

/// `list.clone_obj_list()` into `out`.
///
/// # Safety
/// `out` is storage for a `std::unique_ptr<ObjList>`; `list` points to a live `ObjList`.
unsafe fn clone_obj_list(out: *mut *mut u8, list: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut *mut u8, *const u8) -> *mut *mut u8 =
            core::mem::transmute(super::inline::vslot(list, VS_CLONE_OBJ_LIST));
        f(out, list);
    }
}

/// `Query(ConstTableRef table, const ObjList& list)`
///
/// # Safety
/// `q` is storage for a `Query`; `t` is a valid (possibly null) `ConstTableRef`; `list` points to a live `ObjList`.
unsafe fn query_with_list(q: *mut u8, t: TableRefRepr, list: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        zero_members(q);
        wr(q, Q_TABLE, t);
        {
            // m_source_collection(list.clone_obj_list()): the members before it
            // are destroyed if the clone throws.
            let g = QueryGuard(q);
            clone_obj_list(q.add(Q_SRC_COLL).cast(), list);
            g.disarm();
        }
        wr::<*mut u8>(q, Q_VIEW, rd(q, Q_SRC_COLL));
        construct_then_create(q);
    }
}
#[export_name = "_ZN5realm5QueryC2ENS_13ConstTableRefERKNS_7ObjListE"]
/// # Safety
/// `q` is storage for a `Query`; `t` is a valid (possibly null) `ConstTableRef`; `list` points to a live `ObjList`.
pub unsafe extern "C-unwind" fn query_c2_list(q: *mut u8, t: TableRefRepr, list: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_with_list(q, t, list)
    }
}
#[export_name = "_ZN5realm5QueryC1ENS_13ConstTableRefERKNS_7ObjListE"]
/// # Safety
/// `q` is storage for a `Query`; `t` is a valid (possibly null) `ConstTableRef`; `list` points to a live `ObjList`.
pub unsafe extern "C-unwind" fn query_c1_list(q: *mut u8, t: TableRefRepr, list: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_with_list(q, t, list)
    }
}

/// `Query(ConstTableRef table, LinkCollectionPtr&& list_ptr)`
///
/// # Safety
/// `q` is storage for a `Query`; `t` is a valid (possibly null) `ConstTableRef`; `list` points to a live `LinkCollectionPtr`, moved from.
unsafe fn query_with_list_ptr(q: *mut u8, t: TableRefRepr, list: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        zero_members(q);
        wr(q, Q_TABLE, t);
        let p = *list;
        *list = core::ptr::null_mut();
        wr(q, Q_SRC_COLL, p);
        wr(q, Q_VIEW, p);
        construct_then_create(q);
    }
}
#[export_name = "_ZN5realm5QueryC2ENS_13ConstTableRefEOSt10unique_ptrINS_7ObjListESt14default_deleteIS3_EE"]
/// # Safety
/// `q` is storage for a `Query`; `t` is a valid (possibly null) `ConstTableRef`; `list` points to a live `LinkCollectionPtr`, moved from.
pub unsafe extern "C-unwind" fn query_c2_list_ptr(q: *mut u8, t: TableRefRepr, list: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_with_list_ptr(q, t, list)
    }
}
#[export_name = "_ZN5realm5QueryC1ENS_13ConstTableRefEOSt10unique_ptrINS_7ObjListESt14default_deleteIS3_EE"]
/// # Safety
/// `q` is storage for a `Query`; `t` is a valid (possibly null) `ConstTableRef`; `list` points to a live `LinkCollectionPtr`, moved from.
pub unsafe extern "C-unwind" fn query_c1_list_ptr(q: *mut u8, t: TableRefRepr, list: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_with_list_ptr(q, t, list)
    }
}

/// `source.m_owned_source_table_view->clone()`: `new TableView(*tv)`.
///
/// # Safety
/// `tv` points to a live `TableView`.
unsafe fn clone_table_view(tv: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = operator_new(L::TableView_SIZE);
        let hg = HeapGuard(p, L::TableView_SIZE);
        table_view_copy(p, tv);
        core::mem::forget(hg);
        p
    }
}

/// `Query::Query(const Query& source)`
///
/// # Safety
/// `q` is storage for a `Query`; `src` points to a live `Query`.
pub(crate) unsafe fn query_copy(q: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::write_bytes(q, 0, Q_SIZE);
        std_string_from_bytes(q.add(Q_ERROR), crate::serializer::s_bytes(src.add(Q_ERROR)));
        {
            struct ErrGuard(*mut u8);
            impl Drop for ErrGuard {
                fn drop(&mut self) {
                    // SAFETY: `self.0` is the `std::string` constructed just before.
                    unsafe { std_string_dispose(self.0) }
                }
            }
            let eg = ErrGuard(q.add(Q_ERROR));
            groups_copy_construct(groups(q), groups(src));
            core::mem::forget(eg);
        }
        wr::<TableRefRepr>(q, Q_TABLE, rd(src, Q_TABLE));
        let o = ordering(src);
        ordering_bind(o);
        wr(q, Q_ORDERING, o);

        let g = QueryGuard(q);
        let owned: *const u8 = rd(src, Q_OWNED_TV);
        if !owned.is_null() {
            let p = clone_table_view(owned);
            wr(q, Q_OWNED_TV, p);
            wr(q, Q_SRC_TV, p);
        } else {
            wr::<*mut u8>(q, Q_SRC_TV, rd(src, Q_SRC_TV));
            let sc: *const u8 = rd(src, Q_SRC_COLL);
            if !sc.is_null() {
                let mut tmp: *mut u8 = core::ptr::null_mut();
                clone_obj_list(&mut tmp, sc);
                let old: *mut u8 = rd(q, Q_SRC_COLL);
                wr(q, Q_SRC_COLL, tmp);
                if !old.is_null() {
                    vdtor(old, VS_D0);
                }
            } else {
                let old: *mut u8 = rd(q, Q_SRC_COLL);
                wr(q, Q_SRC_COLL, core::ptr::null_mut::<u8>());
                if !old.is_null() {
                    vdtor(old, VS_D0);
                }
            }
        }
        g.disarm();
        let stv: *mut u8 = rd(q, Q_SRC_TV);
        if !stv.is_null() {
            wr(q, Q_VIEW, stv);
        } else {
            let sc: *mut u8 = rd(q, Q_SRC_COLL);
            if !sc.is_null() {
                wr(q, Q_VIEW, sc);
            }
        }
    }
}
#[export_name = "_ZN5realm5QueryC2ERKS0_"]
/// # Safety
/// `q` is storage for a `Query`; `src` points to a live `Query`.
pub unsafe extern "C-unwind" fn query_copy_c2(q: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_copy(q, src)
    }
}
#[export_name = "_ZN5realm5QueryC1ERKS0_"]
/// # Safety
/// `q` is storage for a `Query`; `src` points to a live `Query`.
pub unsafe extern "C-unwind" fn query_copy_c1(q: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_copy(q, src)
    }
}

/// `Query::Query(Query&&) = default`
///
/// # Safety
/// `q` is storage for a `Query`; `src` points to a live `Query`, left moved-from.
pub(crate) unsafe fn query_move(q: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::serializer::s_move_construct(q.add(Q_ERROR), src.add(Q_ERROR));
        // The vectors, pointers and the bind_ptr are stolen; the source's are
        // left null.
        core::ptr::copy_nonoverlapping(src.add(Q_GROUPS), q.add(Q_GROUPS), Q_SIZE - Q_GROUPS);
        core::ptr::write_bytes(src.add(Q_GROUPS), 0, 48);
        wr::<usize>(src, Q_SRC_COLL, 0);
        wr::<usize>(src, Q_OWNED_TV, 0);
        wr::<usize>(src, Q_ORDERING, 0);
    }
}
#[export_name = "_ZN5realm5QueryC2EOS0_"]
/// # Safety
/// `q` is storage for a `Query`; `src` points to a live `Query`, left moved-from.
pub unsafe extern "C-unwind" fn query_move_c2(q: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_move(q, src)
    }
}
#[export_name = "_ZN5realm5QueryC1EOS0_"]
/// # Safety
/// `q` is storage for a `Query`; `src` points to a live `Query`, left moved-from.
pub unsafe extern "C-unwind" fn query_move_c1(q: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_move(q, src)
    }
}

#[export_name = "_ZN5realm5QueryD2Ev"]
/// # Safety
/// `q` points to a live `Query`, not used again.
pub unsafe extern "C-unwind" fn query_d2(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_destroy(q)
    }
}
#[export_name = "_ZN5realm5QueryD1Ev"]
/// # Safety
/// `q` points to a live `Query`, not used again.
pub unsafe extern "C-unwind" fn query_d1(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_destroy(q)
    }
}

/// `Query& Query::operator=(const Query& source)`
#[export_name = "_ZN5realm5QueryaSERKS0_"]
///
/// # Safety
/// `q` and `src` point to live `Query`s.
pub unsafe extern "C-unwind" fn query_copy_assign(q: *mut u8, src: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if q as *const u8 == src {
            return q;
        }
        groups_copy_assign(groups(q), groups(src));
        wr::<TableRefRepr>(q, Q_TABLE, rd(src, Q_TABLE));
        let owned: *const u8 = rd(src, Q_OWNED_TV);
        if !owned.is_null() {
            let p = clone_table_view(owned);
            let old: *mut u8 = rd(q, Q_OWNED_TV);
            wr(q, Q_OWNED_TV, p);
            if !old.is_null() {
                vdtor(old, VS_D0);
            }
            wr(q, Q_SRC_TV, p);
            let old: *mut u8 = rd(q, Q_SRC_COLL);
            wr(q, Q_SRC_COLL, core::ptr::null_mut::<u8>());
            if !old.is_null() {
                vdtor(old, VS_D0);
            }
        } else {
            wr::<*mut u8>(q, Q_SRC_TV, rd(src, Q_SRC_TV));
            let old: *mut u8 = rd(q, Q_OWNED_TV);
            wr(q, Q_OWNED_TV, core::ptr::null_mut::<u8>());
            if !old.is_null() {
                vdtor(old, VS_D0);
            }
            let sc: *const u8 = rd(src, Q_SRC_COLL);
            let mut tmp: *mut u8 = core::ptr::null_mut();
            if !sc.is_null() {
                clone_obj_list(&mut tmp, sc);
            }
            let old: *mut u8 = rd(q, Q_SRC_COLL);
            wr(q, Q_SRC_COLL, tmp);
            if !old.is_null() {
                vdtor(old, VS_D0);
            }
        }
        let stv: *mut u8 = rd(q, Q_SRC_TV);
        if !stv.is_null() {
            wr(q, Q_VIEW, stv);
        } else {
            let sc: *mut u8 = rd(q, Q_SRC_COLL);
            if !sc.is_null() {
                wr(q, Q_VIEW, sc);
            }
        }
        // m_ordering = source.m_ordering (bind_ptr copy-and-swap).
        let o = ordering(src);
        ordering_bind(o);
        let old = ordering(q);
        wr(q, Q_ORDERING, o);
        ordering_unbind(old);
        q
    }
}

/// `Query& Query::operator=(Query&&) = default`
#[export_name = "_ZN5realm5QueryaSEOS0_"]
/// No self-move guard: like libstdc++'s vector move-assign, a self-move
/// leaves the vectors empty. `ptr::copy` keeps that case defined.
///
/// # Safety
/// `q` and `src` point to live `Query`s; `src` is left moved-from.
pub unsafe extern "C-unwind" fn query_move_assign(q: *mut u8, src: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::serializer::s_move_assign(q.add(Q_ERROR), src.add(Q_ERROR));
        // m_groups: steal, then destroy and free the old contents.
        {
            let old = core::ptr::read(groups(q));
            core::ptr::copy(src.add(Q_GROUPS), q.add(Q_GROUPS), 24);
            core::ptr::write_bytes(src.add(Q_GROUPS), 0, 24);
            destroy_groups(old.begin, old.end);
            if !old.begin.is_null() {
                operator_delete(old.begin, old.cap as usize - old.begin as usize);
            }
        }
        // m_table_keys
        {
            let ob: *mut u8 = rd(q, Q_TABLE_KEYS);
            let oc: *mut u8 = rd(q, Q_TABLE_KEYS + 16);
            core::ptr::copy(src.add(Q_TABLE_KEYS), q.add(Q_TABLE_KEYS), 24);
            core::ptr::write_bytes(src.add(Q_TABLE_KEYS), 0, 24);
            if !ob.is_null() {
                operator_delete(ob, oc as usize - ob as usize);
            }
        }
        wr::<TableRefRepr>(q, Q_TABLE, rd(src, Q_TABLE));
        wr::<*mut u8>(q, Q_VIEW, rd(src, Q_VIEW));
        let p: *mut u8 = rd(src, Q_SRC_COLL);
        wr::<usize>(src, Q_SRC_COLL, 0);
        let old: *mut u8 = rd(q, Q_SRC_COLL);
        wr(q, Q_SRC_COLL, p);
        if !old.is_null() {
            vdtor(old, VS_D0);
        }
        wr::<*mut u8>(q, Q_SRC_TV, rd(src, Q_SRC_TV));
        let p: *mut u8 = rd(src, Q_OWNED_TV);
        wr::<usize>(src, Q_OWNED_TV, 0);
        let old: *mut u8 = rd(q, Q_OWNED_TV);
        wr(q, Q_OWNED_TV, p);
        if !old.is_null() {
            vdtor(old, VS_D0);
        }
        let p: *mut u8 = rd(src, Q_ORDERING);
        wr::<usize>(src, Q_ORDERING, 0);
        let old = ordering(q);
        wr(q, Q_ORDERING, p);
        ordering_unbind(old);
        q
    }
}

/// `Query::Query(const Query* source, Transaction* tr, PayloadPolicy policy)`
#[export_name = "_ZN5realm5QueryC1EPKS0_PNS_11TransactionENS_13PayloadPolicyE"]
///
/// # Safety
/// `q` is storage for a `Query`; `src` points to a live `Query` of another transaction; `tr` to a live `Transaction`.
pub unsafe extern "C-unwind" fn query_import_c1(q: *mut u8, src: *const u8, tr: *mut u8, policy: i32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_import(q, src, tr, policy)
    }
}
#[export_name = "_ZN5realm5QueryC2EPKS0_PNS_11TransactionENS_13PayloadPolicyE"]
/// # Safety
/// `q` is storage for a `Query`; `src` points to a live `Query` of another transaction; `tr` to a live `Transaction`.
pub unsafe extern "C-unwind" fn query_import_c2(q: *mut u8, src: *const u8, tr: *mut u8, policy: i32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_import(q, src, tr, policy)
    }
}
/// # Safety
/// `q` is storage for a `Query`; `src` points to a live `Query` of another transaction; `tr` to a live `Transaction`.
unsafe fn query_import(q: *mut u8, src: *const u8, tr: *mut u8, policy: i32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        zero_members(q);
        let g = QueryGuard(q);
        let stv: *mut u8 = rd(src, Q_SRC_TV);
        if !stv.is_null() {
            let mut tmp: *mut u8 = core::ptr::null_mut();
            let (transaction, view) = (crate::transaction::Transaction::from_ptr(tr), crate::table_view::TableView::from_ptr(stv));
            tr_import_tv((&raw mut tmp).cast(), transaction, view, policy);
            let old: *mut u8 = rd(q, Q_OWNED_TV);
            wr(q, Q_OWNED_TV, tmp);
            if !old.is_null() {
                vdtor(old, VS_D0);
            }
            wr(q, Q_SRC_TV, tmp);
            wr(q, Q_VIEW, tmp);
        }
        if !rd::<*mut u8>(src, Q_SRC_COLL).is_null() {
            let mut tmp: *mut u8 = core::ptr::null_mut();
            tr_import_list(&mut tmp, tr, src.add(Q_SRC_COLL).cast());
            let old: *mut u8 = rd(q, Q_SRC_COLL);
            wr(q, Q_SRC_COLL, tmp);
            if !old.is_null() {
                vdtor(old, VS_D0);
            }
            wr(q, Q_VIEW, tmp);
        }
        groups_copy_assign(groups(q), groups(src));
        if table_valid(src) {
            let t = { let s = table(src); crate::transaction::import::import_copy_of_table(tr, s.table, s.version) };
            set_table(q, t);
        }
        g.disarm();
    }
}

/// `Query::Query(std::unique_ptr<Expression> expr)`
///
/// # Safety
/// `q` is storage for a `Query`; `expr` points to a live `std::unique_ptr<Expression>`, moved from.
unsafe fn query_with_expression(q: *mut u8, expr: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_default(q);
        let g = QueryGuard(q);
        let e = *expr;
        let f: unsafe extern "C-unwind" fn(*const u8) -> TableRefRepr =
            core::mem::transmute(super::inline::vslot(e, VS_EXPR_GET_BASE_TABLE));
        let t = f(e);
        if crate::table_ref::const_table_ref_bool(&t) {
            set_table(q, t);
        }
        add_expression_node(q, expr);
        g.disarm();
    }
}
#[export_name = "_ZN5realm5QueryC2ESt10unique_ptrINS_10ExpressionESt14default_deleteIS2_EE"]
/// # Safety
/// `q` is storage for a `Query`; `expr` points to a live `std::unique_ptr<Expression>`, moved from.
pub unsafe extern "C-unwind" fn query_c2_expr(q: *mut u8, expr: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_with_expression(q, expr)
    }
}
#[export_name = "_ZN5realm5QueryC1ESt10unique_ptrINS_10ExpressionESt14default_deleteIS2_EE"]
/// # Safety
/// `q` is storage for a `Query`; `expr` points to a live `std::unique_ptr<Expression>`, moved from.
pub unsafe extern "C-unwind" fn query_c1_expr(q: *mut u8, expr: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        query_with_expression(q, expr)
    }
}

/// `void Query::set_table(TableRef tr)`
///
/// # Safety
/// `q` points to a live `Query`; `t` is a valid (possibly null) `ConstTableRef`.
pub(crate) unsafe fn set_table(q: *mut u8, t: TableRefRepr) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let cur = table(q);
        if t.table == cur.table && t.version == cur.version {
            return;
        }
        let tp = crate::table_ref::table_ref_arrow(&t);
        if rd::<u8>(tp, L::Table_m_table_type) == TABLE_TYPE_ASYMMETRIC {
            crate::obj::throw_illegal_operation(b"Query on ephemeral objects not allowed");
        }
        wr(q, Q_TABLE, t);
        if table_valid(q) {
            let root = root_node(q);
            if !root.is_null() {
                node_set_table(root, node_table(q));
            }
        }
    }
}
#[export_name = "_ZN5realm5Query9set_tableENS_8TableRefE"]
/// # Safety
/// `q` points to a live `Query`; `t` is a valid (possibly null) `ConstTableRef`.
pub unsafe extern "C-unwind" fn query_set_table(q: *mut u8, t: TableRefRepr) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_table(q, t)
    }
}

/// `void Query::add_expression_node(std::unique_ptr<Expression>)`:
/// `add_node(unique_ptr<ParentNode>(new ExpressionNode(std::move(expr))))`.
///
/// # Safety
/// `q` points to a live `Query`; `expr` to a live `std::unique_ptr<Expression>`, moved from.
pub(crate) unsafe fn add_expression_node(q: *mut u8, expr: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = operator_new(EXPR_NODE_SIZE);
        // ExpressionNode's constructor does not throw.
        expression_node_c1(p, expr);
        let mut n = NodeSlot(p);
        add_node(q, n.slot());
    }
}

// --- add_node and grouping ------------------------------------------------------

/// `OrNode::m_conditions`
#[inline]
///
/// # Safety
/// `or_node` points to a live `OrNode`.
unsafe fn or_conditions(or_node: *mut u8) -> *mut CxxVec<8> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        or_node.add(super::or_node::OR_CONDITIONS).cast()
    }
}

/// `void Query::add_node(std::unique_ptr<ParentNode> node)`; `node` is the
/// caller's slot, emptied where C++ moves from it.
///
/// # Safety
/// `q` points to a live `Query`; `node` to a live `std::unique_ptr<ParentNode>`, moved from.
pub(crate) unsafe fn add_node(q: *mut u8, node: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if table_valid(q) {
            node_set_table(*node, node_table(q));
        }
        let g = back(q);
        match rd::<u32>(g, G_STATE) {
            STATE_OR_CONDITION => {
                let or_node: *mut u8 = rd(g, G_ROOT);
                (*or_conditions(or_node)).push(&(*node as usize).to_ne_bytes());
                *node = core::ptr::null_mut();
                wr::<u32>(g, G_STATE, STATE_OR_CONDITION_CHILDREN);
            }
            STATE_OR_CONDITION_CHILDREN => {
                let or_node: *mut u8 = rd(g, G_ROOT);
                let conds = &*or_conditions(or_node);
                let last: *mut u8 = rd(conds.end.sub(8), 0);
                add_child(last, node);
            }
            _ => {
                let root: *mut u8 = rd(g, G_ROOT);
                if root.is_null() {
                    wr(g, G_ROOT, *node);
                    *node = core::ptr::null_mut();
                } else {
                    add_child(root, node);
                }
            }
        }
        handle_pending_not(q);
    }
}
#[export_name = "_ZN5realm5Query8add_nodeESt10unique_ptrINS_10ParentNodeESt14default_deleteIS2_EE"]
/// # Safety
/// `q` points to a live `Query`; `node` to a live `std::unique_ptr<ParentNode>`, moved from.
pub unsafe extern "C-unwind" fn query_add_node(q: *mut u8, node: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        add_node(q, node)
    }
}

/// `node->add_child(std::move(child))`: the argument temporary is moved
/// from `child` and destroyed after the call.
///
/// # Safety
/// `node` points to a live `ParentNode`; `child` to a live `std::unique_ptr<ParentNode>`, moved from.
unsafe fn add_child(node: *mut u8, child: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut tmp = NodeSlot(*child);
        *child = core::ptr::null_mut();
        crate::query::node::parent_node_add_child(node, tmp.slot());
    }
}

/// `Query& Query::group()`
///
/// # Safety
/// `q` points to a live `Query`.
pub(crate) unsafe fn group(q: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        groups_emplace_back(q);
        q
    }
}
#[export_name = "_ZN5realm5Query5groupEv"]
/// # Safety
/// `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn query_group(q: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        group(q)
    }
}

/// `Query& Query::end_group()`
///
/// # Safety
/// `q` points to a live `Query`.
pub(crate) unsafe fn end_group(q: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if (*groups(q)).len() < 2 {
            crate::serializer::s_assign(q.add(Q_ERROR), b"Unbalanced group");
            return q;
        }
        let g = back(q);
        let mut end_root = NodeSlot(rd(g, G_ROOT));
        wr::<usize>(g, G_ROOT, 0);
        // pop_back(): ~QueryGroup of the (now empty) last group.
        (*groups(q)).end = g;
        if !end_root.0.is_null() {
            add_node(q, end_root.slot());
        }
        drop(end_root);
        handle_pending_not(q);
        q
    }
}
#[export_name = "_ZN5realm5Query9end_groupEv"]
/// # Safety
/// `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn query_end_group(q: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        end_group(q)
    }
}

/// `Query& Query::Not()`
#[export_name = "_ZN5realm5Query3NotEv"]
///
/// # Safety
/// `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn query_not(q: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        group(q);
        wr::<u8>(back(q), G_PENDING_NOT, 1);
        q
    }
}

/// `new NotNode(std::move(condition))` (condition non-null here).
///
/// # Safety
/// `condition` points to a live, heap-allocated `ParentNode`; the new node takes ownership.
unsafe fn new_not_node(condition: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = operator_new(NOT_SIZE);
        parent_default_construct(p);
        wr(p, PN_DT, 50.0f64);
        wr(p, NOT_CONDITION, condition);
        wr(p, 0, crate::query_engine::rtti::not_node_vptr());
        p
    }
}

/// `void Query::handle_pending_not()`
///
/// # Safety
/// `q` points to a live `Query`.
pub(crate) unsafe fn handle_pending_not(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let g = back(q);
        if (*groups(q)).len() > 1 && rd::<u8>(g, G_PENDING_NOT) != 0 {
            wr::<u8>(g, G_PENDING_NOT, 0);
            let not_root: *mut u8 = rd(g, G_ROOT);
            wr::<usize>(g, G_ROOT, 0);
            if !not_root.is_null() {
                let mut not_slot = NodeSlot(not_root);
                // make_unique<NotNode>(std::move(not_root_node))
                let p = new_not_node(not_slot.0);
                not_slot.0 = core::ptr::null_mut();
                let mut n = NodeSlot(p);
                add_node(q, n.slot());
                drop(n);
                drop(not_slot);
            }
            end_group(q);
        }
    }
}
#[export_name = "_ZN5realm5Query18handle_pending_notEv"]
/// # Safety
/// `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn query_handle_pending_not(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        handle_pending_not(q)
    }
}

/// `Query& Query::Or()`
///
/// # Safety
/// `q` points to a live `Query`.
pub(crate) unsafe fn or(q: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let g = back(q);
        if rd::<u32>(g, G_STATE) != STATE_OR_CONDITION_CHILDREN {
            // make_unique<OrNode>(std::move(current_group.m_root_node))
            let p = operator_new(super::or_node::OR_SIZE);
            let mut cond = NodeSlot(rd(g, G_ROOT));
            wr::<usize>(g, G_ROOT, 0);
            let hg = HeapGuard(p, super::or_node::OR_SIZE);
            super::or_node::or_construct(p, cond.slot());
            core::mem::forget(hg);
            drop(cond);
            let mut n = NodeSlot(p);
            add_node(q, n.slot());
        }
        // `current_group` was bound before add_node: the write goes to the
        // same element even if the vector shrank meanwhile.
        wr::<u32>(g, G_STATE, STATE_OR_CONDITION);
        q
    }
}
#[export_name = "_ZN5realm5Query2OrEv"]
/// # Safety
/// `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn query_or(q: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        or(q)
    }
}

/// `Query& Query::and_query(Query&& q)`
///
/// # Safety
/// `this` and `other` point to live `Query`s; `other` is left moved-from.
pub(crate) unsafe fn and_query_move(this: *mut u8, other: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !root_node(other).is_null() {
            let slot = (*groups(other)).begin.add(G_ROOT) as *mut *mut u8;
            let mut tmp = NodeSlot(*slot);
            *slot = core::ptr::null_mut();
            add_node(this, tmp.slot());
            drop(tmp);
            let sc: *mut u8 = rd(other, Q_SRC_COLL);
            if !sc.is_null() {
                wr::<usize>(other, Q_SRC_COLL, 0);
                let old: *mut u8 = rd(this, Q_SRC_COLL);
                wr(this, Q_SRC_COLL, sc);
                if !old.is_null() {
                    vdtor(old, VS_D0);
                }
                wr(this, Q_VIEW, sc);
            }
        }
        this
    }
}
#[export_name = "_ZN5realm5Query9and_queryEOS0_"]
/// # Safety
/// `this` and `other` point to live `Query`s; `other` is left moved-from.
pub unsafe extern "C-unwind" fn query_and_query_move(this: *mut u8, other: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        and_query_move(this, other)
    }
}
/// `Query& Query::and_query(const Query& q)`: a copy, then the move overload.
#[export_name = "_ZN5realm5Query9and_queryERKS0_"]
///
/// # Safety
/// `this` and `other` point to live `Query`s.
pub unsafe extern "C-unwind" fn query_and_query(this: *mut u8, other: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut copy = [0u64; Q_SIZE / 8];
        let c = copy.as_mut_ptr().cast::<u8>();
        query_copy(c, other);
        let g = QueryGuard(c);
        and_query_move(this, c);
        drop(g);
        this
    }
}

/// `Query& Query::set_ordering(util::bind_ptr<DescriptorOrdering>)`: the
/// argument is passed by invisible reference; it is moved into `m_ordering`
/// and the old ordering released.
#[export_name = "_ZN5realm5Query12set_orderingENS_4util8bind_ptrINS_18DescriptorOrderingEEE"]
///
/// # Safety
/// `q` points to a live `Query`; `o` to a live `bind_ptr<DescriptorOrdering>`, moved from.
pub unsafe extern "C-unwind" fn query_set_ordering(q: *mut u8, o: *mut *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = *o;
        *o = core::ptr::null_mut();
        let old = ordering(q);
        wr(q, Q_ORDERING, p);
        ordering_unbind(old);
        q
    }
}
/// `util::bind_ptr<DescriptorOrdering> Query::get_ordering()`: moved out.
#[export_name = "_ZN5realm5Query12get_orderingEv"]
///
/// # Safety
/// `ret` is storage for a `bind_ptr<DescriptorOrdering>`; `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn query_get_ordering(ret: *mut *mut u8, q: *mut u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *ret = ordering(q);
        wr::<usize>(q, Q_ORDERING, 0);
        ret
    }
}

// The by-value `std::vector<QueryGroup>` copy in `TableView` and elsewhere is
// reached through the copy constructor above; children of `ParentNode` are
// reached through `PN_CHILDREN` by the execution code.
#[allow(dead_code)]
const _PN_CHILDREN: usize = PN_CHILDREN;

/// `void Query::create()` (exported for out-of-line callers)
#[export_name = "_ZN5realm5Query6createEv"]
///
/// # Safety
/// `q` points to a live `Query`.
pub unsafe extern "C-unwind" fn query_create(q: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        create(q)
    }
}
/// `void Query::add_expression_node(std::unique_ptr<Expression>)`
#[export_name = "_ZN5realm5Query19add_expression_nodeESt10unique_ptrINS_10ExpressionESt14default_deleteIS2_EE"]
///
/// # Safety
/// `q` points to a live `Query`; `expr` to a live `std::unique_ptr<Expression>`, moved from.
pub unsafe extern "C-unwind" fn query_add_expression_node(q: *mut u8, expr: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        add_expression_node(q, expr)
    }
}
