//! Port of `realm/query_engine.cpp`: the out-of-line members of the query
//! condition nodes (`ParentNode`, `NotNode`, `ExpressionNode`,
//! `StringNode<Equal|EqualIns>`, `StringNodeEqualBase`, `StringNodeFulltext`,
//! `MixedNode<Equal|EqualIns>`, `LinksToNode<Equal|NotEqual>`),
//! `IndexEvaluator`, `TwoColumnsNodeBase::update_cached_leaf_pointers_for_column`
//! and `size_of_list_from_ref`, plus the header-inline members whose only
//! linked definer was query_engine.o (destructors, `clone`, `describe*`,
//! `table_changed`/`cluster_changed`, the node vtables and typeinfo).
//!
//! None of this writes to a realm file: queries only read. What the port must
//! keep is behaviour (the row each `find_first_local` returns, the heuristic
//! bookkeeping of `NotNode`, `describe()` text including the iteration order of
//! the `unordered_set<StringData>` of IN-list needles) and the heap sequence
//! (the probe compares allocation logs), so the libstdc++ containers the nodes
//! own (`unordered_set<StringData>`, `vector<unique_ptr<char[]>>`,
//! `vector<ObjKey>`, `set<ObjKey>`, `shared_ptr<IntegerColumn>`) are mirrored
//! block for block.
//!
//! Every node is a C++ object created and destroyed by C++ code (query.o,
//! the parser): the functions here take `this` as a raw pointer and use the
//! offsets the layout probe measured.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::bplustree::TreeRef;
use crate::abi::array::ArrayPtr;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::array_string_short::StringData;
use crate::cxx::{operator_delete, operator_new};

pub(crate) mod links;
pub(crate) mod mixed;
pub(crate) mod rtti;
pub(crate) mod strings;

pub(crate) use rtti::*;
pub(crate) use crate::bplustree::base_init_from_ref as bptree_init_from_ref;
pub(crate) use crate::cluster::cluster_init_leaf;
use crate::obj::get_alloc as obj_get_alloc;
pub(crate) use crate::table::index::{
    get_search_index as table_get_search_index, search_index_type as table_search_index_type,
};
pub(crate) use crate::table_ref::const_table_ref_arrow;
use crate::terminate::terminate as util_terminate;

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

pub(crate) const NPOS: usize = usize::MAX;

// ParentNode
pub(crate) const PN_CHILD: usize = L::ParentNode_m_child;
pub(crate) const PN_CHILDREN: usize = L::ParentNode_m_children;
pub(crate) const PN_COL: usize = L::ParentNode_m_condition_column_key;
pub(crate) const PN_DD: usize = L::ParentNode_m_dD;
pub(crate) const PN_DT: usize = L::ParentNode_m_dT;
pub(crate) const PN_PROBES: usize = L::ParentNode_m_probes;
pub(crate) const PN_MATCHES: usize = L::ParentNode_m_matches;
pub(crate) const PN_TABLE: usize = L::ParentNode_m_table;
pub(crate) const PN_CLUSTER: usize = L::ParentNode_m_cluster;
pub(crate) const PN_STATE: usize = L::ParentNode_m_state;
pub(crate) const PN_SIZE: usize = L::ParentNode_SIZE;
const _: () = assert!(PN_CHILD == 8 && PN_CHILDREN == 16 && PN_COL == 40 && PN_DD == 48 && PN_DT == 56);
const _: () = assert!(PN_PROBES == 64 && PN_MATCHES == 72 && PN_TABLE == 80 && PN_CLUSTER == 96);
const _: () = assert!(PN_STATE == 104 && PN_SIZE == 112);

// Virtual slots (byte offsets from the vptr).
pub(crate) const VS_HAS_SEARCH_INDEX: usize = L::ParentNode_has_search_index_VSLOT;
pub(crate) const VS_INIT: usize = L::ParentNode_init_VSLOT;
pub(crate) const VS_COLLECT_DEPENDENCIES: usize = L::ParentNode_collect_dependencies_VSLOT;
pub(crate) const VS_FIND_FIRST_LOCAL: usize = L::ParentNode_find_first_local_VSLOT;
pub(crate) const VS_CLONE: usize = L::ParentNode_clone_VSLOT;
pub(crate) const VS_DESCRIBE: usize = L::ParentNode_describe_VSLOT;
pub(crate) const VS_DESCRIBE_CONDITION: usize = L::ParentNode_describe_condition_VSLOT;
pub(crate) const VS_DESCRIBE_EXPRESSION: usize = L::ParentNode_describe_expression_VSLOT;
pub(crate) const VS_TABLE_CHANGED: usize = L::ParentNode_table_changed_VSLOT;
pub(crate) const VS_CLUSTER_CHANGED: usize = L::ParentNode_cluster_changed_VSLOT;
pub(crate) const VS_SEARCH_INDEX_INIT: usize = L::StringNodeEqualBase_search_index_init_VSLOT;
pub(crate) const VS_FIND_FIRST_LOCAL_IMPL: usize = L::StringNodeEqualBase_find_first_local_impl_VSLOT;
const _: () = assert!(VS_HAS_SEARCH_INDEX == 0x10 && VS_INIT == 0x20 && VS_FIND_FIRST_LOCAL == 0x30);
const _: () = assert!(VS_CLONE == 0x50 && VS_DESCRIBE == 0x58 && VS_DESCRIBE_CONDITION == 0x60);
const _: () = assert!(VS_DESCRIBE_EXPRESSION == 0x68 && VS_TABLE_CHANGED == 0x70 && VS_CLUSTER_CHANGED == 0x78);
const _: () = assert!(VS_SEARCH_INDEX_INIT == 0x90 && VS_FIND_FIRST_LOCAL_IMPL == 0x98);
const _: () = assert!(L::QueryStateBase_match_VSLOT == 0x18 && L::QueryStateBase_m_source_column == 48);

// IndexEvaluator (and std::optional<IndexEvaluator>: the engaged flag follows)
pub(crate) const IE_MATCHES: usize = L::IndexEvaluator_m_index_matches;
pub(crate) const IE_ACTUAL_KEY: usize = L::IndexEvaluator_m_actual_key;
pub(crate) const IE_LAST_START_KEY: usize = L::IndexEvaluator_m_last_start_key;
pub(crate) const IE_RESULTS_START: usize = L::IndexEvaluator_m_results_start;
pub(crate) const IE_RESULTS_NDX: usize = L::IndexEvaluator_m_results_ndx;
pub(crate) const IE_RESULTS_END: usize = L::IndexEvaluator_m_results_end;
pub(crate) const IE_MATCHING_KEYS: usize = L::IndexEvaluator_m_matching_keys;
pub(crate) const IE_SIZE: usize = L::IndexEvaluator_SIZE;
const _: () = assert!(IE_MATCHES == 0 && IE_ACTUAL_KEY == 16 && IE_LAST_START_KEY == 24 && IE_RESULTS_START == 32);
const _: () = assert!(IE_RESULTS_NDX == 40 && IE_RESULTS_END == 48 && IE_MATCHING_KEYS == 56 && IE_SIZE == 64);
const _: () = assert!(L::OptIndexEvaluator_SIZE == IE_SIZE + 8);

// NotNode
const NOT_CONDITION: usize = L::NotNode_m_condition;
const NOT_RANGE_START: usize = L::NotNode_m_known_range_start;
const NOT_RANGE_END: usize = L::NotNode_m_known_range_end;
const NOT_FIRST: usize = L::NotNode_m_first_in_known_range;
const NOT_SIZE: usize = L::NotNode_SIZE;
const _: () = assert!(NOT_CONDITION == 112 && NOT_RANGE_START == 120 && NOT_RANGE_END == 128);
const _: () = assert!(NOT_FIRST == 136 && NOT_SIZE == 144);

// ExpressionNode
const EXPR: usize = L::ExpressionNode_m_expression;
const EXPR_SIZE: usize = L::ExpressionNode_SIZE;
const _: () = assert!(EXPR == 112 && EXPR_SIZE == 120);
const _: () = assert!(L::Expression_init_VSLOT == 0x10 && L::Expression_find_first_VSLOT == 0x18);
const _: () = assert!(L::Expression_set_base_table_VSLOT == 0x20 && L::Expression_set_cluster_VSLOT == 0x28);
const _: () = assert!(L::Expression_collect_dependencies_VSLOT == 0x30 && L::Expression_description_VSLOT == 0x40);
const _: () = assert!(L::Expression_clone_VSLOT == 0x48);

// Cluster/Obj/Table offsets used by `ParentNode::match`.
const _: () = assert!(L::Table_m_clusters == 0x360 && L::Obj_m_key == 0x10 && L::Obj_SIZE == 64);
const OBJ_MEM: usize = 0x18;
const OBJ_ROW_NDX: usize = 0x28;

// ColKey bits
const COL_TYPE_SHIFT: u32 = 16;
const COL_TYPE_MASK: i64 = 0x3f;
const ATTR_NULLABLE: i64 = 1 << 26;
const ATTR_DICTIONARY: i64 = 1 << 28;
pub(crate) const ATTR_COLLECTION: i64 = 0x3800_0000;
const NULL_KEY: i64 = -1;

#[inline]
pub(crate) fn col_type(col: i64) -> i64 {
    (col >> COL_TYPE_SHIFT) & COL_TYPE_MASK
}

// ---------------------------------------------------------------------------
// Raw access
// ---------------------------------------------------------------------------

/// # Safety
///
/// `p + off` is valid for a read of `T` (no alignment needed), and its bytes
/// are a valid `T`.
#[inline(always)]
pub(crate) unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (p.add(off) as *const T).read_unaligned()
    }
}
/// # Safety
///
/// `p + off` is valid for a write of `T` (no alignment needed).
#[inline(always)]
pub(crate) unsafe fn wr<T>(p: *mut u8, off: usize, v: T) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (p.add(off) as *mut T).write_unaligned(v)
    }
}
/// The function at byte offset `slot` from `obj`'s vptr.
///
/// # Safety
///
/// `obj` points to a live polymorphic object whose vtable has an entry at
/// byte offset `slot`.
#[inline(always)]
pub(crate) unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let vt: *const u8 = rd(obj, 0);
        rd(vt, slot)
    }
}

/// `ConstTableRef`: `{Table*, instance_version}`, passed in two registers.
pub use crate::types::TableRef;
const _: () = assert!(core::mem::size_of::<TableRef>() == L::ConstTableRef_SIZE);

/// # Safety
///
/// `node` points to a live `ParentNode`.
#[inline]
pub(crate) unsafe fn table_ref(node: *const u8) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(node, PN_TABLE)
    }
}
/// `m_table.unchecked_ptr()`
///
/// # Safety
///
/// `node` points to a live `ParentNode`.
#[inline]
pub(crate) unsafe fn table_ptr(node: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(node, PN_TABLE)
    }
}
/// # Safety
///
/// `node` points to a live `ParentNode`.
#[inline]
pub(crate) unsafe fn cond_col(node: *const u8) -> i64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(node, PN_COL)
    }
}
/// # Safety
///
/// `node` points to a live `ParentNode`.
#[inline]
pub(crate) unsafe fn cluster_of(node: *const u8) -> *const u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(node, PN_CLUSTER)
    }
}
/// `Table::get_alloc()`: `m_alloc` is a `WrappedAllocator` embedded at the
/// start of the table, so the allocator is the table address itself.
#[inline]
pub(crate) fn table_alloc(table: *const u8) -> *const u8 {
    table.wrapping_add(L::Table_m_alloc)
}

extern "C-unwind" {
    #[link_name = "_ZNK5realm9BPlusTreeIlE3getEm"]
    fn bptree_int_get(this: *const u8, n: usize) -> i64;
    #[link_name = "_ZSt24__throw_out_of_range_fmtPKcz"]
    pub(crate) fn throw_out_of_range_fmt(fmt: *const u8, ...) -> !;
}

/// `IndexType::General`
pub(crate) const INDEX_TYPE_GENERAL: i32 = 1;

// ---------------------------------------------------------------------------
// Virtual calls
// ---------------------------------------------------------------------------

/// # Safety
///
/// `node` points to a live `ParentNode` whose cluster is set, and `start <= end` lie
/// within the cluster.
#[inline]
pub(crate) unsafe fn v_find_first_local(node: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8, usize, usize) -> usize =
            core::mem::transmute(vfn(node, VS_FIND_FIRST_LOCAL));
        f(node, start, end)
    }
}
/// # Safety
///
/// `node` points to a live `ParentNode`.
#[inline]
pub(crate) unsafe fn v_init(node: *mut u8, will_query_ranges: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8, bool) = core::mem::transmute(vfn(node, VS_INIT));
        f(node, will_query_ranges)
    }
}
/// # Safety
///
/// `node` points to a live `ParentNode`.
#[inline]
pub(crate) unsafe fn v_has_search_index(node: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*const u8) -> bool = core::mem::transmute(vfn(node, VS_HAS_SEARCH_INDEX));
        f(node)
    }
}
/// # Safety
///
/// `node` points to a live `ParentNode` whose table is set.
#[inline]
pub(crate) unsafe fn v_table_changed(node: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(node, VS_TABLE_CHANGED));
        f(node)
    }
}
/// # Safety
///
/// `node` points to a live `ParentNode` whose cluster is set.
#[inline]
pub(crate) unsafe fn v_cluster_changed(node: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(node, VS_CLUSTER_CHANGED));
        f(node)
    }
}
/// # Safety
///
/// `node` points to a live `ParentNode`; `tables` to a live `std::vector<TableKey>`.
#[inline]
pub(crate) unsafe fn v_collect_dependencies(node: *const u8, tables: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*const u8, *mut u8) =
            core::mem::transmute(vfn(node, VS_COLLECT_DEPENDENCIES));
        f(node, tables)
    }
}
/// `node->clone()` (returns `unique_ptr<ParentNode>` in memory).
///
/// # Safety
///
/// `node` points to a live `ParentNode`.
#[inline]
pub(crate) unsafe fn v_clone(node: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut out: *mut u8 = core::ptr::null_mut();
        let f: unsafe extern "C-unwind" fn(*mut *mut u8, *const u8) -> *mut *mut u8 =
            core::mem::transmute(vfn(node, VS_CLONE));
        f(&mut out, node);
        out
    }
}
/// `node->describe_expression(state)` into the uninitialized `ret`.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `node` points to a live `ParentNode`;
/// `state` to a live `SerialisationState`.
#[inline]
pub(crate) unsafe fn v_describe_expression(ret: *mut u8, node: *const u8, state: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, *mut u8) -> *mut u8 =
            core::mem::transmute(vfn(node, VS_DESCRIBE_EXPRESSION));
        f(ret, node, state);
    }
}
/// `delete node` (virtual deleting destructor).
///
/// # Safety
///
/// `node` points to a heap-allocated `ParentNode`, which is destroyed and freed.
#[inline]
pub(crate) unsafe fn v_delete(node: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(node, 8));
        f(node)
    }
}

/// `ParentNode::set_table(table)` (header inline).
///
/// # Safety
///
/// `node` points to a live `ParentNode` (and so is each child); `table` refers to a live table.
pub(crate) unsafe fn set_table(node: *mut u8, table: TableRef) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let cur = table_ref(node);
        // `ConstTableRef::operator==` compares the table pointers only.
        if cur.table == table.table {
            return;
        }
        wr(node, PN_TABLE, table);
        let child: *mut u8 = rd(node, PN_CHILD);
        if !child.is_null() {
            set_table(child, table);
        }
        v_table_changed(node);
    }
}

/// `ParentNode::set_cluster(cluster)` (header inline).
///
/// # Safety
///
/// `node` points to a live `ParentNode` whose table is set; `cluster` points to a live
/// `Cluster` of that table.
pub(crate) unsafe fn set_cluster(node: *mut u8, cluster: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(node, PN_CLUSTER, cluster);
        let child: *mut u8 = rd(node, PN_CHILD);
        if !child.is_null() {
            set_cluster(child, cluster);
        }
        v_cluster_changed(node);
    }
}

/// `ParentNode::init(will_query_ranges)` (the inline base version derived
/// `init`s call first): `m_dD = 100.0`, then the child.
///
/// # Safety
///
/// `node` points to a live `ParentNode`.
pub(crate) unsafe fn parent_init(node: *mut u8, will_query_ranges: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(node, PN_DD, 100.0f64);
        let child: *mut u8 = rd(node, PN_CHILD);
        if !child.is_null() {
            v_init(child, will_query_ranges);
        }
    }
}

/// `ParentNode::gather_children(v)` (header inline) on a
/// `std::vector<ParentNode*>`.
///
/// # Safety
///
/// `node` points to a live `ParentNode`; `v` is a valid vector.
pub(crate) unsafe fn gather_children(node: *mut u8, v: &mut CxxVec<8>) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let children = node.add(PN_CHILDREN) as *mut CxxVec<8>;
        // m_children.clear();
        (*children).end = (*children).begin;
        let i = v.len();
        v.push(&(node as usize).to_ne_bytes());
        let child: *mut u8 = rd(node, PN_CHILD);
        if !child.is_null() {
            gather_children(child, v);
        }
        // m_children = v;
        (*children).copy_assign(v);
        // m_children.erase(m_children.begin() + i);
        (*children).erase_at(i);
        // m_children.insert(m_children.begin(), this);
        (*children).insert_at(0, &(node as usize).to_ne_bytes());
    }
}

// ---------------------------------------------------------------------------
// Small libstdc++ containers
// ---------------------------------------------------------------------------

extern "C-unwind" {
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    pub(crate) fn throw_length_error(what: *const u8) -> !;
    #[link_name = "_ZSt28__throw_bad_array_new_lengthv"]
    fn throw_bad_array_new_length() -> !;
    #[link_name = "_ZSt17__throw_bad_allocv"]
    fn throw_bad_alloc() -> !;
}

/// A `std::vector<T>` of trivially copyable `T` (`ES` bytes) in C++ memory.
#[repr(C)]
pub struct CxxVec<const ES: usize> {
    pub(crate) begin: *mut u8,
    pub(crate) end: *mut u8,
    pub(crate) cap: *mut u8,
}
const _: () = assert!(core::mem::size_of::<CxxVec<8>>() == L::StdVector_SIZE);

impl<const ES: usize> CxxVec<ES> {
    pub(crate) const fn new() -> Self {
        CxxVec { begin: core::ptr::null_mut(), end: core::ptr::null_mut(), cap: core::ptr::null_mut() }
    }
    pub(crate) fn len(&self) -> usize {
        (self.end as usize - self.begin as usize) / ES
    }
    pub(crate) fn capacity(&self) -> usize {
        (self.cap as usize - self.begin as usize) / ES
    }
    const MAX: usize = (isize::MAX as usize) / ES;

    /// `_M_check_len(1, what)`: double, at least 1, capped at `max_size()`.
    fn grow_len(&self, what: &core::ffi::CStr) -> usize {
        let size = self.len();
        if Self::MAX - size < 1 {
            // SAFETY: `what` is a C string.
            unsafe { throw_length_error(what.as_ptr().cast()) };
        }
        let len = size + core::cmp::max(size, 1);
        if len < size || len > Self::MAX {
            Self::MAX
        } else {
            len
        }
    }

    /// `_M_realloc_insert(pos, v)` / `_M_realloc_append(v)`.
    ///
    /// # Safety
    ///
    /// The vector is valid: `begin` is null or an `operator new` block of `ES`-byte elements up to `cap`, with `[begin, end)` built.
    /// `pos <= len()`, and `v` does not alias the vector.
    pub(crate) unsafe fn realloc_insert(&mut self, pos: usize, v: &[u8; ES]) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let len = self.grow_len(c"vector::_M_realloc_insert");
            let size = self.len();
            let new_start = operator_new(len * ES);
            core::ptr::copy_nonoverlapping(v.as_ptr(), new_start.add(pos * ES), ES);
            if pos != 0 {
                core::ptr::copy_nonoverlapping(self.begin, new_start, pos * ES);
            }
            if size - pos != 0 {
                core::ptr::copy_nonoverlapping(self.begin.add(pos * ES), new_start.add((pos + 1) * ES), (size - pos) * ES);
            }
            self.free_storage();
            self.begin = new_start;
            self.end = new_start.add((size + 1) * ES);
            self.cap = new_start.add(len * ES);
        }
    }

    /// `push_back(const T&)` with a non-trivial copy: `construct` copies the
    /// element into the slot it is given. When the vector is full the new
    /// storage is allocated first, as `_M_realloc_append` does (it is freed
    /// again if the copy throws); the old elements are then relocated.
    ///
    /// # Safety
    ///
    /// The vector is valid: `begin` is null or an `operator new` block of `ES`-byte elements up to `cap`, with `[begin, end)` built.
    /// `construct` builds an element at the pointer it gets.
    pub(crate) unsafe fn push_with(&mut self, construct: impl FnOnce(*mut u8)) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            if self.end != self.cap {
                construct(self.end);
                self.end = self.end.add(ES);
                return;
            }
            let len = self.grow_len(c"vector::_M_realloc_append");
            let size = self.len();
            struct G(*mut u8, usize);
            impl Drop for G {
                fn drop(&mut self) {
                    // SAFETY: the guard holds the fresh allocation of that size until it is disarmed.
                    unsafe { operator_delete(self.0, self.1) }
                }
            }
            let g = G(operator_new(len * ES), len * ES);
            construct(g.0.add(size * ES));
            let new_start = g.0;
            core::mem::forget(g);
            if size != 0 {
                core::ptr::copy_nonoverlapping(self.begin, new_start, size * ES);
            }
            self.free_storage();
            self.begin = new_start;
            self.end = new_start.add((size + 1) * ES);
            self.cap = new_start.add(len * ES);
        }
    }

    /// `push_back(v)`
    ///
    /// # Safety
    ///
    /// The vector is valid: `begin` is null or an `operator new` block of `ES`-byte elements up to `cap`, with `[begin, end)` built.
    /// `v` does not alias the vector.
    pub(crate) unsafe fn push(&mut self, v: &[u8; ES]) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            if self.end == self.cap {
                self.realloc_insert(self.len(), v);
            } else {
                core::ptr::copy_nonoverlapping(v.as_ptr(), self.end, ES);
                self.end = self.end.add(ES);
            }
        }
    }

    /// `insert(end(), first, last)` (`_M_range_insert` of a forward range
    /// that does not alias the vector): in place when it fits, else
    /// `size + max(size, n)` capped at `max_size()`.
    ///
    /// # Safety
    ///
    /// The vector is valid: `begin` is null or an `operator new` block of `ES`-byte elements up to `cap`, with `[begin, end)` built.
    /// `[first, last)` is a range of `ES`-byte elements outside the vector.
    pub(crate) unsafe fn append_range(&mut self, first: *const u8, last: *const u8) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            if first == last {
                return;
            }
            let n = (last as usize - first as usize) / ES;
            if (self.cap as usize - self.end as usize) / ES >= n {
                core::ptr::copy_nonoverlapping(first, self.end, n * ES);
                self.end = self.end.add(n * ES);
                return;
            }
            let size = self.len();
            if Self::MAX - size < n {
                throw_length_error(c"vector::_M_range_insert".as_ptr().cast());
            }
            let mut len = size + core::cmp::max(size, n);
            if len < size || len > Self::MAX {
                len = Self::MAX;
            }
            let new_start = operator_new(len * ES);
            if size != 0 {
                core::ptr::copy_nonoverlapping(self.begin, new_start, size * ES);
            }
            core::ptr::copy_nonoverlapping(first, new_start.add(size * ES), n * ES);
            self.free_storage();
            self.begin = new_start;
            self.end = new_start.add((size + n) * ES);
            self.cap = new_start.add(len * ES);
        }
    }

    /// `insert(begin() + pos, v)` (`v` does not alias the vector).
    ///
    /// # Safety
    ///
    /// The vector is valid: `begin` is null or an `operator new` block of `ES`-byte elements up to `cap`, with `[begin, end)` built.
    /// `pos <= len()`, and `v` does not alias the vector.
    pub(crate) unsafe fn insert_at(&mut self, pos: usize, v: &[u8; ES]) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let size = self.len();
            if self.end != self.cap {
                if pos == size {
                    core::ptr::copy_nonoverlapping(v.as_ptr(), self.end, ES);
                    self.end = self.end.add(ES);
                } else {
                    // `_M_insert_aux`: construct the new last element from the old
                    // last, shift the rest up by one, then assign the copy.
                    let tmp = *v;
                    core::ptr::copy_nonoverlapping(self.end.sub(ES), self.end, ES);
                    self.end = self.end.add(ES);
                    let p = self.begin.add(pos * ES);
                    core::ptr::copy(p, p.add(ES), (size - 1 - pos) * ES);
                    core::ptr::copy_nonoverlapping(tmp.as_ptr(), p, ES);
                }
            } else {
                self.realloc_insert(pos, v);
            }
        }
    }

    /// `erase(begin() + pos)`
    ///
    /// # Safety
    ///
    /// The vector is valid: `begin` is null or an `operator new` block of `ES`-byte elements up to `cap`, with `[begin, end)` built.
    /// `pos < len()`.
    unsafe fn erase_at(&mut self, pos: usize) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let p = self.begin.add(pos * ES);
            let next = p.add(ES);
            if next != self.end {
                core::ptr::copy(next, p, self.end as usize - next as usize);
            }
            self.end = self.end.sub(ES);
        }
    }

    /// Copy assignment `*this = other` (`vector::operator=`).
    ///
    /// # Safety
    ///
    /// The vector is valid: `begin` is null or an `operator new` block of `ES`-byte elements up to `cap`, with `[begin, end)` built.
    /// So is `other`.
    pub(crate) unsafe fn copy_assign(&mut self, other: &CxxVec<ES>) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let n = other.len();
            let bytes = n * ES;
            if n > self.capacity() {
                // `_M_allocate_and_copy`, then release the old block.
                let p = if n != 0 { operator_new(bytes) } else { core::ptr::null_mut() };
                if bytes != 0 {
                    core::ptr::copy_nonoverlapping(other.begin, p, bytes);
                }
                self.free_storage();
                self.begin = p;
                self.cap = p.add(bytes);
            } else if bytes != 0 {
                core::ptr::copy(other.begin, self.begin, bytes);
            }
            self.end = self.begin.add(bytes);
        }
    }

    /// `assign(first, last)` of `n` elements copied from `src` (a forward
    /// range that does not alias the vector).
    ///
    /// # Safety
    ///
    /// The vector is valid: `begin` is null or an `operator new` block of `ES`-byte elements up to `cap`, with `[begin, end)` built.
    /// `fill` writes one `ES`-byte element at each pointer it gets.
    pub(crate) unsafe fn assign_from(&mut self, n: usize, mut fill: impl FnMut(*mut u8)) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            if n > self.capacity() {
                if n > Self::MAX {
                    throw_length_error(c"cannot create std::vector larger than max_size()".as_ptr().cast());
                }
                let p = if n != 0 { operator_new(n * ES) } else { core::ptr::null_mut() };
                for i in 0..n {
                    fill(p.add(i * ES));
                }
                self.free_storage();
                self.begin = p;
                self.end = p.add(n * ES);
                self.cap = self.end;
            } else {
                for i in 0..n {
                    fill(self.begin.add(i * ES));
                }
                self.end = self.begin.add(n * ES);
            }
        }
    }

    pub(crate) fn at(&self, i: usize) -> *mut u8 {
        if i >= self.len() {
            // SAFETY: the format is a C string whose two `%zu` take the
            // two `usize` arguments.
            unsafe {
                throw_out_of_range_fmt(
                    c"vector::_M_range_check: __n (which is %zu) >= this->size() (which is %zu)".as_ptr().cast(),
                    i,
                    self.len(),
                );
            }
        }
        self.begin.wrapping_add(i * ES)
    }

    /// # Safety
    ///
    /// The vector is valid: `begin` is null or an `operator new` block of `ES`-byte elements up to `cap`, with `[begin, end)` built.
    /// The buffer is freed: reset the vector or let it die afterwards.
    pub(crate) unsafe fn free_storage(&mut self) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            if !self.begin.is_null() {
                operator_delete(self.begin, self.cap as usize - self.begin as usize);
            }
        }
    }
}

/// A `std::vector<ParentNode*>` local owned by Rust.
pub(crate) struct LocalVec(pub(crate) CxxVec<8>);
impl Drop for LocalVec {
    fn drop(&mut self) {
        // SAFETY: a `LocalVec` always holds a valid vector.
        unsafe { self.0.free_storage() }
    }
}

/// `std::string` helpers.
pub(crate) use crate::serializer::{s_append, s_bytes, s_prepend};
pub(crate) use crate::unicode::{std_string_dispose, std_string_from_bytes};

/// A `std::string` temporary owned by Rust (destroyed on unwind).
pub(crate) struct LocalString(pub(crate) [u64; 4]);
impl LocalString {
    pub(crate) fn new() -> Self {
        LocalString([0; 4])
    }
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}

// ---------------------------------------------------------------------------
// ParentNode
// ---------------------------------------------------------------------------

/// `ParentNode::ParentNode(const ParentNode& from)`: the members after
/// `m_child` and `m_children` are copied, the per-run state is reset.
///
/// # Safety
///
/// `this` is uninitialized storage for a `ParentNode`; `from` points to a live
/// one.
pub(crate) unsafe fn parent_copy_construct(this: *mut u8, from: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, parent_vptr());
        wr::<*mut u8>(this, PN_CHILD, core::ptr::null_mut());
        let child: *const u8 = rd(from, PN_CHILD);
        if !child.is_null() {
            wr(this, PN_CHILD, v_clone(child));
        }
        wr(this, PN_CHILDREN, CxxVec::<8>::new());
        wr::<i64>(this, PN_COL, rd(from, PN_COL));
        wr::<f64>(this, PN_DD, rd(from, PN_DD));
        wr::<f64>(this, PN_DT, rd(from, PN_DT));
        wr::<usize>(this, PN_PROBES, rd(from, PN_PROBES));
        wr::<usize>(this, PN_MATCHES, rd(from, PN_MATCHES));
        wr::<TableRef>(this, PN_TABLE, rd(from, PN_TABLE));
        wr::<usize>(this, PN_CLUSTER, 0);
        wr::<usize>(this, PN_STATE, 0);
    }
}

/// `ParentNode()` (defaulted): what derived inline constructors write first.
///
/// # Safety
///
/// `this` is uninitialized storage for a `ParentNode`.
pub(crate) unsafe fn parent_default_construct(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        core::ptr::write_bytes(this, 0, PN_SIZE);
        wr(this, 0, parent_vptr());
        wr::<i64>(this, PN_COL, L::ColKey_null_value);
        wr(this, PN_DT, 1.0f64);
    }
}

/// `ParentNode::~ParentNode()` (the base part of every node destructor):
/// `m_children`'s storage, then `m_child`.
///
/// # Safety
///
/// `this` points to a live `ParentNode`, whose base part is dead afterwards.
pub(crate) unsafe fn parent_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, parent_vptr());
        (*(this.add(PN_CHILDREN) as *mut CxxVec<8>)).free_storage();
        let child: *mut u8 = rd(this, PN_CHILD);
        if !child.is_null() {
            v_delete(child);
        }
    }
}

/// Unwind guard for a partially constructed node: runs the given base
/// destructor unless disarmed.
pub(crate) struct CtorGuard {
    pub(crate) this: *mut u8,
    pub(crate) dtor: unsafe fn(*mut u8),
}
impl Drop for CtorGuard {
    fn drop(&mut self) {
        // SAFETY: a `CtorGuard` is made once the part `dtor` destroys is built.
        unsafe { (self.dtor)(self.this) }
    }
}
impl CtorGuard {
    pub(crate) fn disarm(self) {
        core::mem::forget(self)
    }
}

/// # Safety
///
/// As for `parent_copy_construct`.
#[export_name = "_ZN5realm10ParentNodeC2ERKS0_"]
pub unsafe extern "C-unwind" fn parent_node_c2(this: *mut u8, from: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        parent_copy_construct(this, from)
    }
}
/// # Safety
///
/// As for `parent_copy_construct`.
#[export_name = "_ZN5realm10ParentNodeC1ERKS0_"]
pub unsafe extern "C-unwind" fn parent_node_c1(this: *mut u8, from: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        parent_copy_construct(this, from)
    }
}

/// `size_t ParentNode::find_first(size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live `ParentNode` whose cluster is set, and
/// `start <= end` lie within the cluster.
#[export_name = "_ZN5realm10ParentNode10find_firstEmm"]
pub unsafe extern "C-unwind" fn parent_node_find_first(this: *mut u8, mut start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let children = &*(this.add(PN_CHILDREN) as *const CxxVec<8>);
        let sz = children.len();
        let mut current_cond = 0usize;
        let mut nb_cond_to_test = sz;
        while start < end {
            let child: *mut u8 = rd(children.begin, current_cond * 8);
            let m = v_find_first_local(child, start, end);
            if m != start {
                nb_cond_to_test = sz;
                start = m;
            }
            nb_cond_to_test = nb_cond_to_test.wrapping_sub(1);
            if nb_cond_to_test == 0 {
                return m;
            }
            current_cond += 1;
            if current_cond == sz {
                current_cond = 0;
            }
        }
        NPOS
    }
}

/// `bool ParentNode::match(const Obj& obj)`: `Obj::evaluate` builds a
/// `Cluster` accessor for the object's leaf on the stack.
///
/// # Safety
///
/// `this` points to a live `ParentNode`; `obj` to a live `Obj` of its table.
#[export_name = "_ZN5realm10ParentNode5matchERKNS_3ObjE"]
pub unsafe extern "C-unwind" fn parent_node_match(this: *mut u8, obj: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let table = crate::table_ref::table_ref_arrow(obj.cast());
        let alloc = obj_get_alloc(obj.cast());
        let mut node = crate::cluster_tree::StackNode::new();
        let cluster = node.cluster(0, alloc, table.add(L::Table_m_clusters));
        crate::cluster::cluster_init(cluster, crate::abi::array::MemRef { addr: rd(obj, OBJ_MEM), r#ref: rd(obj, OBJ_MEM + 8) });
        let row: usize = rd(obj, OBJ_ROW_NDX);
        let key: i64 = rd(obj, L::Obj_m_key);
        let key_value = crate::cluster_tree::get_key_value(cluster, row);
        crate::cluster_tree::set_cluster_offset(cluster, (key as u64).wrapping_sub(key_value));
        set_cluster(this, cluster);
        // `node` (the stack Cluster) is destroyed in place at scope exit.
        parent_node_find_first(this, row, row + 1) != NPOS
    }
}

/// `size_t ParentNode::aggregate_local(QueryStateBase*, size_t start, size_t
/// end, size_t local_limit, ArrayPayload* source_column)`
///
/// # Safety
///
/// `this` points to a live `ParentNode` whose cluster is set, `st` to a live
/// `QueryStateBase`, and `start <= end` lie within the cluster.
#[export_name = "_ZN5realm10ParentNode15aggregate_localEPNS_14QueryStateBaseEmmmPNS_12ArrayPayloadE"]
pub unsafe extern "C-unwind" fn parent_node_aggregate_local(
    this: *mut u8,
    st: *mut u8,
    start: usize,
    end: usize,
    local_limit: usize,
    source_column: *mut u8,
) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, PN_STATE, st);
        wr(st, L::QueryStateBase_m_source_column, source_column);
        let mut local_matches = 0usize;

        let children = &*(this.add(PN_CHILDREN) as *const CxxVec<8>);
        if children.len() == 1 {
            // The virtual find_all_local: IntegerNode<Equal> with needles and
            // the integer nodes override it.
            let f: unsafe extern "C-unwind" fn(*mut u8, usize, usize) -> usize =
                core::mem::transmute(vfn(this, L::ParentNode_find_all_local_VSLOT));
            return f(this, start, end);
        }

        let mut r = start.wrapping_sub(1);
        loop {
            if local_matches == local_limit {
                wr(this, PN_DD, r.wrapping_sub(start) as f64 / (local_matches as f64 + 1.1));
                return r.wrapping_add(1);
            }
            let pos = r.wrapping_add(1);
            r = v_find_first_local(this, pos, end);
            if r == NPOS {
                wr(this, PN_DD, pos.wrapping_sub(start) as f64 / (local_matches as f64 + 1.1));
                return end;
            }
            local_matches += 1;

            let mut m = r;
            let children = &*(this.add(PN_CHILDREN) as *const CxxVec<8>);
            for c in 1..children.len() {
                let child: *mut u8 = rd(children.begin, c * 8);
                m = v_find_first_local(child, r, r + 1);
                if m != r {
                    break;
                }
            }
            if m == r && !state_match(st, r) {
                return NPOS;
            }
        }
    }
}

/// `st->match(index)` (the `bool match(size_t)` overload).
///
/// # Safety
///
/// `st` points to a live `QueryStateBase`.
#[inline]
pub(crate) unsafe fn state_match(st: *mut u8, index: usize) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8, usize) -> bool =
            core::mem::transmute(vfn(st, L::QueryStateBase_match_VSLOT));
        f(st, index)
    }
}

/// `size_t ParentNode::find_all_local(size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live `ParentNode` whose cluster is set, and
/// `start <= end` lie within the cluster.
#[export_name = "_ZN5realm10ParentNode14find_all_localEmm"]
pub unsafe extern "C-unwind" fn parent_node_find_all_local(this: *mut u8, mut start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        while start < end {
            start = v_find_first_local(this, start, end);
            if start != NPOS {
                let st: *mut u8 = rd(this, PN_STATE);
                if !state_match(st, start) {
                    return NPOS;
                }
                start += 1;
            }
        }
        end
    }
}

// ---------------------------------------------------------------------------
// IndexEvaluator
// ---------------------------------------------------------------------------

/// `IndexEvaluator{}` into `ie` (the value-initialized temporary every
/// `make_optional(IndexEvaluator{})` / `= IndexEvaluator{}` builds).
///
/// # Safety
///
/// `ie` is uninitialized storage for an `IndexEvaluator`.
pub(crate) unsafe fn ie_default(ie: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<[usize; 2]>(ie, IE_MATCHES, [0, 0]);
        wr::<i64>(ie, IE_ACTUAL_KEY, NULL_KEY);
        wr::<i64>(ie, IE_LAST_START_KEY, NULL_KEY);
        wr::<usize>(ie, IE_RESULTS_START, 0);
        wr::<usize>(ie, IE_RESULTS_NDX, 0);
        wr::<usize>(ie, IE_RESULTS_END, 0);
        wr::<usize>(ie, IE_MATCHING_KEYS, 0);
    }
}

/// Release the `shared_ptr<IntegerColumn>` of an engaged evaluator.
///
/// # Safety
///
/// `ie` points to a live `IndexEvaluator`.
#[inline]
unsafe fn ie_release(ie: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let cb: *mut u8 = rd(ie, IE_MATCHES + 8);
        if !cb.is_null() {
            crate::db::sp_release(cb);
        }
    }
}

/// `std::optional<IndexEvaluator>` at `opt`.
///
/// # Safety
///
/// `opt` points to a live `std::optional<IndexEvaluator>`.
#[inline]
pub(crate) unsafe fn opt_ie_engaged(opt: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd::<u8>(opt, IE_SIZE) != 0
    }
}

/// `opt = std::make_optional(IndexEvaluator{})` / `opt = IndexEvaluator{}`:
/// an engaged optional is move-assigned (the old `shared_ptr` is released
/// first, before the plain members are overwritten).
///
/// # Safety
///
/// `opt` points to a live `std::optional<IndexEvaluator>`.
pub(crate) unsafe fn opt_ie_assign_default(opt: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if opt_ie_engaged(opt) {
            let cb: *mut u8 = rd(opt, IE_MATCHES + 8);
            wr::<[usize; 2]>(opt, IE_MATCHES, [0, 0]);
            if !cb.is_null() {
                crate::db::sp_release(cb);
            }
            wr::<i64>(opt, IE_ACTUAL_KEY, NULL_KEY);
            wr::<i64>(opt, IE_LAST_START_KEY, NULL_KEY);
            wr::<usize>(opt, IE_RESULTS_START, 0);
            wr::<usize>(opt, IE_RESULTS_NDX, 0);
            wr::<usize>(opt, IE_RESULTS_END, 0);
            wr::<usize>(opt, IE_MATCHING_KEYS, 0);
        } else {
            wr::<u8>(opt, IE_SIZE, 1);
            ie_default(opt);
        }
    }
}

/// `opt.reset()` / `opt = std::nullopt`
///
/// # Safety
///
/// `opt` points to a live `std::optional<IndexEvaluator>`.
pub(crate) unsafe fn opt_ie_reset(opt: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if opt_ie_engaged(opt) {
            wr::<u8>(opt, IE_SIZE, 0);
            ie_release(opt);
        }
    }
}

/// `std::optional<IndexEvaluator>` copy construction into `dst`.
///
/// # Safety
///
/// `dst` is uninitialized storage for a `std::optional<IndexEvaluator>`; `src`
/// points to a live one.
pub(crate) unsafe fn opt_ie_copy_construct(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<u8>(dst, IE_SIZE, 0);
        if opt_ie_engaged(src) {
            core::ptr::copy_nonoverlapping(src, dst, IE_SIZE);
            let cb: *mut u8 = rd(src, IE_MATCHES + 8);
            if !cb.is_null() {
                crate::db::sp_add_ref(cb);
            }
            wr::<u8>(dst, IE_SIZE, 1);
        }
    }
}

/// `~optional<IndexEvaluator>()`
///
/// # Safety
///
/// `opt` points to a live `std::optional<IndexEvaluator>`, which is dead
/// afterwards.
#[inline]
pub(crate) unsafe fn opt_ie_destroy(opt: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if opt_ie_engaged(opt) {
            ie_release(opt);
        }
    }
}

/// `&*opt` or `nullptr` (`index_based_keys()`).
///
/// # Safety
///
/// `opt` points to a live `std::optional<IndexEvaluator>`.
#[inline]
pub(crate) unsafe fn opt_ie_ptr(opt: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if opt_ie_engaged(opt) {
            opt
        } else {
            core::ptr::null_mut()
        }
    }
}

/// `_Sp_counted_ptr<IntegerColumn*>`: vptr, use/weak counts, the pointer.
const SP_COUNTED_PTR_SIZE: usize = 24;

/// `FindRes`
const FIND_RES_NOT_FOUND: i32 = 0;
const FIND_RES_SINGLE: i32 = 1;
const FIND_RES_COLUMN: i32 = 2;

/// `InternalFindResult`
#[repr(C)]
struct InternalFindResult {
    payload: i64,
    start_ndx: usize,
    end_ndx: usize,
}
const _: () = assert!(core::mem::size_of::<InternalFindResult>() == L::InternalFindResult_SIZE);
const _: () = assert!(L::SearchIndex_m_root_array == 0x20 && L::SearchIndex_find_all_no_copy_VSLOT == 0x30);
const _: () = assert!(L::BPlusTreeInt_SIZE == 0xc8);

extern "C" {
    fn realm_rs_qe_vt_basic_array_null(double: bool) -> *const u8;
    fn realm_rs_qe_vt_integer_column() -> *const u8;
    fn realm_rs_qe_vt_bpt_int_leaf() -> *const u8;
}

/// `new IntegerColumn(alloc, ref)`: the inline `BPlusTree<int64_t>(alloc)`
/// constructor with `IntegerColumn`'s vptr, then `init_from_ref(ref)` when the
/// ref is non-zero.
///
/// # Safety
///
/// `alloc` points to a live `Allocator`; `r` is the ref of an integer tree in
/// it.
unsafe fn new_integer_column(alloc: *const u8, r: usize) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(L::BPlusTreeInt_SIZE);
        core::ptr::write_bytes(p, 0, L::BPlusTreeInt_SIZE);
        wr::<*const u8>(p, L::BPlusTreeBase_m_alloc, alloc);
        wr::<usize>(p, L::BPlusTreeBase_m_cached_leaf_begin, usize::MAX);
        wr::<usize>(p, L::BPlusTreeBase_m_cached_leaf_end, usize::MAX);
        let lv = realm_rs_qe_vt_bpt_int_leaf();
        let leaf = p.add(L::BPlusTreeInt_m_leaf_cache);
        wr::<*const u8>(leaf, 0, lv.add(L::BPlusTreeInt_LeafNode_VT_NODE));
        wr::<*mut u8>(leaf, L::BPlusTreeNode_m_tree, p);
        crate::abi::array::construct_array_at(
            leaf.add(L::BPlusTreeInt_LeafNode_ARRAY_BASE),
            lv.add(L::BPlusTreeInt_LeafNode_VT_ARRAY),
            lv.add(L::BPlusTreeInt_LeafNode_VT_PARENT),
            alloc,
        );
        wr::<*const u8>(leaf, L::BPlusTreeInt_LeafNode_PAYLOAD_BASE, lv.add(L::BPlusTreeInt_LeafNode_VT_PAYLOAD));
        wr::<*const u8>(p, 0, realm_rs_qe_vt_integer_column().add(0x10));
        if r != 0 {
            // A throw here leaks nothing in the oracle either: the
            // `IntegerColumn` constructor's own cleanup frees the block.
            let guard = HeapGuard(p, L::BPlusTreeInt_SIZE);
            bptree_init_from_ref(TreeRef::from_ptr(p), r);
            core::mem::forget(guard);
        }
        p
    }
}

/// Frees a heap block on unwind (a throwing constructor in a `new`
/// expression).
pub(crate) struct HeapGuard(pub(crate) *mut u8, pub(crate) usize);
impl Drop for HeapGuard {
    fn drop(&mut self) {
        // SAFETY: a `HeapGuard` holds an `operator new` block of that size until it is disarmed.
        unsafe { operator_delete(self.0, self.1) }
    }
}

/// `void IndexEvaluator::init(SearchIndex* index, Mixed value)`
///
/// # Safety
///
/// `this` points to a live `IndexEvaluator`; `index` to a live `SearchIndex`;
/// a string or binary `value` points to live bytes.
#[export_name = "_ZN5realm14IndexEvaluator4initEPNS_11SearchIndexENS_5MixedE"]
pub unsafe extern "C-unwind" fn index_evaluator_init(this: *mut u8, index: *mut u8, value: Mixed) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<usize>(this, IE_MATCHING_KEYS, 0);
        let mut res = InternalFindResult { payload: 0, start_ndx: 0, end_ndx: 0 };
        wr::<i64>(this, IE_LAST_START_KEY, NULL_KEY);
        wr::<usize>(this, IE_RESULTS_START, 0);
        let f: unsafe extern "C-unwind" fn(*const u8, Mixed, *mut InternalFindResult) -> i32 =
            core::mem::transmute(vfn(index, L::SearchIndex_find_all_no_copy_VSLOT));
        let fr = f(index, value, &mut res);

        // m_index_matches.reset();
        let cb: *mut u8 = rd(this, IE_MATCHES + 8);
        wr::<[usize; 2]>(this, IE_MATCHES, [0, 0]);
        if !cb.is_null() {
            crate::db::sp_release(cb);
        }
        match fr {
            FIND_RES_SINGLE => {
                wr::<i64>(this, IE_ACTUAL_KEY, res.payload);
                wr::<usize>(this, IE_RESULTS_END, 1);
            }
            FIND_RES_COLUMN => {
                let root: *const u8 = rd(index, L::SearchIndex_m_root_array);
                let alloc: *const u8 = rd(root, L::Array_m_alloc);
                let col = new_integer_column(alloc, res.payload as usize);
                // m_index_matches.reset(col): a new control block, then the old
                // one (empty here) is released. If the control block cannot be
                // allocated, shared_ptr's constructor deletes the column.
                struct ColGuard(*mut u8);
                impl Drop for ColGuard {
                    fn drop(&mut self) {
                        // SAFETY: the guard owns the new column until the `shared_ptr` takes it.
                        unsafe { v_delete(self.0) }
                    }
                }
                let guard = ColGuard(col);
                let cbn = operator_new(SP_COUNTED_PTR_SIZE);
                core::mem::forget(guard);
                wr::<*const u8>(cbn, 0, sp_counted_ptr_integer_column_vptr());
                wr::<u64>(cbn, 8, 0x0000_0001_0000_0001);
                wr::<*mut u8>(cbn, 16, col);
                let old: *mut u8 = rd(this, IE_MATCHES + 8);
                wr::<*mut u8>(this, IE_MATCHES, col);
                wr::<*mut u8>(this, IE_MATCHES + 8, cbn);
                if !old.is_null() {
                    crate::db::sp_release(old);
                }
                wr::<usize>(this, IE_RESULTS_START, res.start_ndx);
                wr::<usize>(this, IE_RESULTS_END, res.end_ndx);
                wr::<i64>(this, IE_ACTUAL_KEY, bptree_int_get(col, res.start_ndx));
            }
            FIND_RES_NOT_FOUND => {
                wr::<usize>(this, IE_RESULTS_END, 0);
            }
            _ => {}
        }
        wr::<usize>(this, IE_RESULTS_NDX, rd(this, IE_RESULTS_START));
    }
}

/// `void IndexEvaluator::init(std::vector<ObjKey>* storage)`
///
/// # Safety
///
/// `this` points to a live `IndexEvaluator`; `storage_raw` to a
/// `std::vector<ObjKey>` that outlives it.
#[export_name = "_ZN5realm14IndexEvaluator4initEPSt6vectorINS_6ObjKeyESaIS2_EE"]
pub unsafe extern "C-unwind" fn index_evaluator_init_storage(this: *mut u8, storage_raw: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let storage = storage_raw.cast::<CxxVec<8>>();
        wr(this, IE_MATCHING_KEYS, storage);
        wr::<i64>(this, IE_ACTUAL_KEY, NULL_KEY);
        wr::<i64>(this, IE_LAST_START_KEY, NULL_KEY);
        wr::<usize>(this, IE_RESULTS_START, 0);
        let n = (*storage).len();
        wr::<usize>(this, IE_RESULTS_END, n);
        wr::<usize>(this, IE_RESULTS_NDX, 0);
        if n != 0 {
            wr::<i64>(this, IE_ACTUAL_KEY, rd((*storage).at(0), 0));
        }
    }
}

/// `IndexEvaluator::get_internal(ndx)` (inline)
///
/// # Safety
///
/// `this` points to a live, initialized `IndexEvaluator` with more than `ndx`
/// results.
unsafe fn ie_get_internal(this: *const u8, ndx: usize) -> i64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mk: *const CxxVec<8> = rd(this, IE_MATCHING_KEYS);
        if !mk.is_null() {
            return rd((*mk).at(ndx), 0);
        }
        let col: *const u8 = rd(this, IE_MATCHES);
        if !col.is_null() {
            return bptree_int_get(col, ndx);
        }
        if rd::<usize>(this, IE_RESULTS_END) == 1 {
            return rd(this, IE_ACTUAL_KEY);
        }
        NULL_KEY
    }
}

/// `size_t IndexEvaluator::do_search_index(const Cluster*, size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live, initialized `IndexEvaluator`; `cluster` to a live
/// `Cluster`, and `start <= end` lie within it.
#[export_name = "_ZN5realm14IndexEvaluator15do_search_indexEPKNS_7ClusterEmm"]
pub unsafe extern "C-unwind" fn index_evaluator_do_search_index(
    this: *mut u8,
    cluster: *const u8,
    start: usize,
    end: usize,
) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if start >= end {
            return NPOS;
        }
        let first_key = crate::cluster_tree::get_real_key(cluster, start);
        if first_key < rd::<i64>(this, IE_LAST_START_KEY) {
            let rs: usize = rd(this, IE_RESULTS_START);
            wr(this, IE_RESULTS_NDX, rs);
            let k = if rs != rd::<usize>(this, IE_RESULTS_END) { ie_get_internal(this, rs) } else { NULL_KEY };
            wr(this, IE_ACTUAL_KEY, k);
        }
        wr(this, IE_LAST_START_KEY, first_key);

        if rd::<usize>(this, IE_RESULTS_NDX) < rd::<usize>(this, IE_RESULTS_END) {
            while first_key > rd::<i64>(this, IE_ACTUAL_KEY) {
                let n = rd::<usize>(this, IE_RESULTS_NDX) + 1;
                wr(this, IE_RESULTS_NDX, n);
                if n == rd::<usize>(this, IE_RESULTS_END) {
                    return NPOS;
                }
                wr(this, IE_ACTUAL_KEY, ie_get_internal(this, n));
            }
            let last_key = crate::cluster_tree::get_real_key(cluster, end - 1);
            let actual: i64 = rd(this, IE_ACTUAL_KEY);
            if actual > last_key {
                return NPOS;
            }
            let offset = crate::cluster_tree::cluster_offset(cluster);
            return crate::cluster_tree::cluster_lower_bound_key(cluster, (actual as u64).wrapping_sub(offset));
        }
        NPOS
    }
}

// ---------------------------------------------------------------------------
// NotNode
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` points to a live `NotNode`.
#[inline]
unsafe fn not_condition(this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(this, NOT_CONDITION)
    }
}

/// `bool NotNode::evaluate_at(size_t rowndx)`
///
/// # Safety
///
/// `this` points to a live `NotNode` whose cluster is set; `rowndx` is a row of it.
#[export_name = "_ZN5realm7NotNode11evaluate_atEm"]
pub unsafe extern "C-unwind" fn not_node_evaluate_at(this: *mut u8, rowndx: usize) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        parent_node_find_first(not_condition(this), rowndx, rowndx + 1) == NPOS
    }
}

/// `void NotNode::update_known(size_t start, size_t end, size_t first)`
///
/// # Safety
///
/// `this` points to a live `NotNode`.
#[export_name = "_ZN5realm7NotNode12update_knownEmmm"]
pub unsafe extern "C-unwind" fn not_node_update_known(this: *mut u8, start: usize, end: usize, first: usize) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, NOT_RANGE_START, start);
        wr(this, NOT_RANGE_END, end);
        wr(this, NOT_FIRST, first);
    }
}

/// `size_t NotNode::find_first_loop(size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live `NotNode` whose cluster is set, and `start <= end` lie within
/// the cluster.
#[export_name = "_ZN5realm7NotNode15find_first_loopEmm"]
pub unsafe extern "C-unwind" fn not_node_find_first_loop(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        for i in start..end {
            if not_node_evaluate_at(this, i) {
                return i;
            }
        }
        NPOS
    }
}

/// # Safety
///
/// `this` points to a live `NotNode`.
#[inline]
unsafe fn known(this: *const u8) -> (usize, usize, usize) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (rd(this, NOT_RANGE_START), rd(this, NOT_RANGE_END), rd(this, NOT_FIRST))
    }
}

/// `size_t NotNode::find_first_covers_known(size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live `NotNode` whose cluster is set, and `start <= end` lie within
/// the cluster.
#[export_name = "_ZN5realm7NotNode23find_first_covers_knownEmm"]
pub unsafe extern "C-unwind" fn not_node_find_first_covers_known(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let (ks, ke, kf) = known(this);
        let mut result = not_node_find_first_loop(this, start, ks);
        if result != NPOS {
            not_node_update_known(this, start, ke, result);
        } else if kf != NPOS {
            not_node_update_known(this, start, ke, kf);
            result = kf;
        } else {
            result = not_node_find_first_loop(this, ke, end);
            not_node_update_known(this, start, end, result);
        }
        result
    }
}

/// `size_t NotNode::find_first_covered_by_known(size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live `NotNode` whose cluster is set, and `start <= end` lie within
/// the cluster.
#[export_name = "_ZN5realm7NotNode27find_first_covered_by_knownEmm"]
pub unsafe extern "C-unwind" fn not_node_find_first_covered_by_known(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let kf: usize = rd(this, NOT_FIRST);
        if kf != NPOS {
            if kf > end {
                return NPOS;
            } else if kf >= start {
                return kf;
            }
        }
        not_node_find_first_loop(this, start, end)
    }
}

/// `size_t NotNode::find_first_overlap_lower(size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live `NotNode` whose cluster is set, and `start <= end` lie within
/// the cluster.
#[export_name = "_ZN5realm7NotNode24find_first_overlap_lowerEmm"]
pub unsafe extern "C-unwind" fn not_node_find_first_overlap_lower(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let (ks, ke, kf) = known(this);
        let mut result = not_node_find_first_loop(this, start, ks);
        if result == NPOS {
            result = kf;
        }
        not_node_update_known(this, start, ke, result);
        if result < end {
            result
        } else {
            NPOS
        }
    }
}

/// `size_t NotNode::find_first_overlap_upper(size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live `NotNode` whose cluster is set, and `start <= end` lie within
/// the cluster.
#[export_name = "_ZN5realm7NotNode24find_first_overlap_upperEmm"]
pub unsafe extern "C-unwind" fn not_node_find_first_overlap_upper(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let (ks, ke, kf) = known(this);
        let result;
        if kf != NPOS {
            if kf >= start {
                result = kf;
                not_node_update_known(this, ks, end, result);
            } else {
                result = not_node_find_first_loop(this, start, end);
                not_node_update_known(this, ks, end, kf);
            }
        } else {
            result = not_node_find_first_loop(this, ke, end);
            not_node_update_known(this, ks, end, result);
        }
        result
    }
}

/// `size_t NotNode::find_first_no_overlap(size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live `NotNode` whose cluster is set, and `start <= end` lie within
/// the cluster.
#[export_name = "_ZN5realm7NotNode21find_first_no_overlapEmm"]
pub unsafe extern "C-unwind" fn not_node_find_first_no_overlap(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let result = not_node_find_first_loop(this, start, end);
        let (ks, ke, _) = known(this);
        if end.wrapping_sub(start) > ke.wrapping_sub(ks) {
            not_node_update_known(this, start, end, result);
        }
        result
    }
}

/// `size_t NotNode::find_first_local(size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live `NotNode` whose cluster is set, and `start <= end` lie within
/// the cluster.
#[export_name = "_ZN5realm7NotNode16find_first_localEmm"]
pub unsafe extern "C-unwind" fn not_node_find_first_local(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let (ks, ke, _) = known(this);
        if start <= ks && end >= ke {
            not_node_find_first_covers_known(this, start, end)
        } else if start >= ks && end <= ke {
            not_node_find_first_covered_by_known(this, start, end)
        } else if start < ks && end >= ks {
            not_node_find_first_overlap_lower(this, start, end)
        } else if start <= ke && end > ke {
            not_node_find_first_overlap_upper(this, start, end)
        } else {
            not_node_find_first_no_overlap(this, start, end)
        }
    }
}

/// `void NotNode::table_changed()`
///
/// # Safety
///
/// `this` points to a live `NotNode` whose table is set.
#[export_name = "_ZN5realm7NotNode13table_changedEv"]
pub unsafe extern "C-unwind" fn not_node_table_changed(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        set_table(not_condition(this), table_ref(this));
    }
}

/// `void NotNode::cluster_changed()`
///
/// # Safety
///
/// `this` points to a live `NotNode` whose cluster is set.
#[export_name = "_ZN5realm7NotNode15cluster_changedEv"]
pub unsafe extern "C-unwind" fn not_node_cluster_changed(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        set_cluster(not_condition(this), cluster_of(this));
        wr::<usize>(this, NOT_RANGE_START, 0);
        wr::<usize>(this, NOT_RANGE_END, 0);
        wr::<usize>(this, NOT_FIRST, NPOS);
    }
}

/// `void NotNode::init(bool will_query_ranges)`
///
/// # Safety
///
/// `this` points to a live `NotNode`.
#[export_name = "_ZN5realm7NotNode4initEb"]
pub unsafe extern "C-unwind" fn not_node_init(this: *mut u8, will_query_ranges: u32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let will_query_ranges: bool = will_query_ranges as u8 != 0;
        parent_init(this, will_query_ranges);
        let mut v = LocalVec(CxxVec::new());
        let cond = not_condition(this);
        v_init(cond, false);
        v.0.end = v.0.begin;
        gather_children(cond, &mut v.0);
    }
}

/// `std::string NotNode::describe(SerialisationState&) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `this` points to a live `NotNode`;
/// `state` to a live `SerialisationState`.
#[export_name = "_ZNK5realm7NotNode8describeB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn not_node_describe(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let cond = not_condition(this);
        if !cond.is_null() {
            // "!(" + cond->describe_expression(state) + ")": the temporary is
            // prepended to in place, appended to, then moved into the result.
            let mut tmp = LocalString::new();
            v_describe_expression(tmp.ptr(), cond, state);
            let guard = StringGuard(tmp.ptr());
            s_prepend(tmp.ptr(), b"!(");
            s_append(tmp.ptr(), b")");
            crate::serializer::s_move_construct(ret, tmp.ptr());
            drop(guard);
        } else {
            std_string_from_bytes(ret, b"!()");
        }
        ret
    }
}

/// Destroys a `std::string` on scope exit.
pub(crate) struct StringGuard(pub(crate) *mut u8);
impl Drop for StringGuard {
    fn drop(&mut self) {
        // SAFETY: a `StringGuard` is made only over a built `std::string`.
        unsafe { std_string_dispose(self.0) }
    }
}

/// `void NotNode::collect_dependencies(std::vector<TableKey>&) const`
///
/// # Safety
///
/// `this` points to a live `NotNode`; `versions` to a live
/// `std::vector<TableKey>`.
#[export_name = "_ZNK5realm7NotNode20collect_dependenciesERSt6vectorINS_8TableKeyESaIS2_EE"]
pub unsafe extern "C-unwind" fn not_node_collect_dependencies(this: *const u8, versions: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let cond = not_condition(this);
        if !cond.is_null() {
            v_collect_dependencies(cond, versions);
        }
    }
}

/// `std::unique_ptr<ParentNode> NotNode::clone() const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<ParentNode>`; `this` points to a live `NotNode`.
#[export_name = "_ZNK5realm7NotNode5cloneEv"]
pub unsafe extern "C-unwind" fn not_node_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(NOT_SIZE);
        let hg = HeapGuard(p, NOT_SIZE);
        parent_copy_construct(p, this);
        let g = CtorGuard { this: p, dtor: parent_destroy };
        let cond = not_condition(this);
        wr::<*mut u8>(p, NOT_CONDITION, if cond.is_null() { core::ptr::null_mut() } else { v_clone(cond) });
        g.disarm();
        core::mem::forget(hg);
        wr::<usize>(p, NOT_RANGE_START, rd(this, NOT_RANGE_START));
        wr::<usize>(p, NOT_RANGE_END, rd(this, NOT_RANGE_END));
        wr::<usize>(p, NOT_FIRST, rd(this, NOT_FIRST));
        wr(p, 0, not_node_vptr());
        *ret = p;
        ret
    }
}

/// # Safety
///
/// `this` points to a live `NotNode`, which is dead afterwards.
unsafe fn not_node_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, not_node_vptr());
        let cond = not_condition(this);
        if !cond.is_null() {
            v_delete(cond);
        }
        parent_destroy(this);
    }
}

/// # Safety
///
/// `this` points to a live `NotNode`, which is dead afterwards.
#[export_name = "_ZN5realm7NotNodeD2Ev"]
pub unsafe extern "C" fn not_node_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        not_node_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live `NotNode`, which is dead afterwards.
#[export_name = "_ZN5realm7NotNodeD1Ev"]
pub unsafe extern "C" fn not_node_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        not_node_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a heap-allocated `NotNode`, which is destroyed and freed.
#[export_name = "_ZN5realm7NotNodeD0Ev"]
pub unsafe extern "C" fn not_node_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        not_node_destroy(this);
        operator_delete(this, NOT_SIZE);
    }
}

// ---------------------------------------------------------------------------
// ExpressionNode
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` points to a live `ExpressionNode`.
#[inline]
unsafe fn expression(this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(this, EXPR)
    }
}

/// # Safety
///
/// `this` is uninitialized storage for an `ExpressionNode`; `expression_slot`
/// holds an owned `Expression`, which it takes over.
unsafe fn expression_node_construct(this: *mut u8, expression_slot: *mut *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        parent_default_construct(this);
        wr(this, 0, expression_node_vptr());
        wr(this, EXPR, *expression_slot);
        *expression_slot = core::ptr::null_mut();
        wr(this, PN_DT, 50.0f64);
    }
}

/// `ExpressionNode::ExpressionNode(std::unique_ptr<Expression>)`: the
/// `unique_ptr` is passed by invisible reference and moved from.
///
/// # Safety
///
/// As for `expression_node_construct`, with `expr` as the slot.
#[export_name = "_ZN5realm14ExpressionNodeC2ESt10unique_ptrINS_10ExpressionESt14default_deleteIS2_EE"]
pub unsafe extern "C-unwind" fn expression_node_c2(this: *mut u8, expr: *mut *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        expression_node_construct(this, expr)
    }
}
/// # Safety
///
/// As for `expression_node_construct`, with `expr` as the slot.
#[export_name = "_ZN5realm14ExpressionNodeC1ESt10unique_ptrINS_10ExpressionESt14default_deleteIS2_EE"]
pub unsafe extern "C-unwind" fn expression_node_c1(this: *mut u8, expr: *mut *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        expression_node_construct(this, expr)
    }
}

/// # Safety
///
/// `this` is uninitialized storage for an `ExpressionNode`; `from` points to a
/// live one.
unsafe fn expression_node_copy_construct(this: *mut u8, from: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        parent_copy_construct(this, from);
        let g = CtorGuard { this, dtor: parent_destroy };
        let e = expression(from);
        let mut out: *mut u8 = core::ptr::null_mut();
        let f: unsafe extern "C-unwind" fn(*mut *mut u8, *const u8) -> *mut *mut u8 =
            core::mem::transmute(vfn(e, L::Expression_clone_VSLOT));
        f(&mut out, e);
        g.disarm();
        wr(this, EXPR, out);
        wr(this, 0, expression_node_vptr());
    }
}

/// # Safety
///
/// As for `expression_node_copy_construct`.
#[export_name = "_ZN5realm14ExpressionNodeC2ERKS0_"]
pub unsafe extern "C-unwind" fn expression_node_copy_c2(this: *mut u8, from: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        expression_node_copy_construct(this, from)
    }
}
/// # Safety
///
/// As for `expression_node_copy_construct`.
#[export_name = "_ZN5realm14ExpressionNodeC1ERKS0_"]
pub unsafe extern "C-unwind" fn expression_node_copy_c1(this: *mut u8, from: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        expression_node_copy_construct(this, from)
    }
}

/// `void ExpressionNode::table_changed()`
///
/// # Safety
///
/// `this` points to a live `ExpressionNode` whose table is set.
#[export_name = "_ZN5realm14ExpressionNode13table_changedEv"]
pub unsafe extern "C-unwind" fn expression_node_table_changed(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let e = expression(this);
        let f: unsafe extern "C-unwind" fn(*mut u8, TableRef) =
            core::mem::transmute(vfn(e, L::Expression_set_base_table_VSLOT));
        f(e, table_ref(this))
    }
}

/// `void ExpressionNode::cluster_changed()`
///
/// # Safety
///
/// `this` points to a live `ExpressionNode` whose cluster is set.
#[export_name = "_ZN5realm14ExpressionNode15cluster_changedEv"]
pub unsafe extern "C-unwind" fn expression_node_cluster_changed(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let e = expression(this);
        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) =
            core::mem::transmute(vfn(e, L::Expression_set_cluster_VSLOT));
        f(e, cluster_of(this))
    }
}

/// `void ExpressionNode::init(bool will_query_ranges)`
///
/// # Safety
///
/// `this` points to a live `ExpressionNode`.
#[export_name = "_ZN5realm14ExpressionNode4initEb"]
pub unsafe extern "C-unwind" fn expression_node_init(this: *mut u8, will_query_ranges: u32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let will_query_ranges: bool = will_query_ranges as u8 != 0;
        parent_init(this, will_query_ranges);
        let e = expression(this);
        let f: unsafe extern "C-unwind" fn(*mut u8) -> f64 = core::mem::transmute(vfn(e, L::Expression_init_VSLOT));
        wr(this, PN_DT, f(e));
    }
}

/// `std::string ExpressionNode::describe(SerialisationState&) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `this` points to a live `ExpressionNode`;
/// `state` to a live `SerialisationState`.
#[export_name = "_ZNK5realm14ExpressionNode8describeB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn expression_node_describe(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let e = expression(this);
        if !e.is_null() {
            let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, *mut u8) -> *mut u8 =
                core::mem::transmute(vfn(e, L::Expression_description_VSLOT));
            f(ret, e, state);
        } else {
            std_string_from_bytes(ret, b"empty expression");
        }
        ret
    }
}

/// `void ExpressionNode::collect_dependencies(std::vector<TableKey>&) const`
///
/// # Safety
///
/// `this` points to a live `ExpressionNode`; `tables` to a live
/// `std::vector<TableKey>`.
#[export_name = "_ZNK5realm14ExpressionNode20collect_dependenciesERSt6vectorINS_8TableKeyESaIS2_EE"]
pub unsafe extern "C-unwind" fn expression_node_collect_dependencies(this: *const u8, tables: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let e = expression(this);
        let f: unsafe extern "C-unwind" fn(*const u8, *mut u8) =
            core::mem::transmute(vfn(e, L::Expression_collect_dependencies_VSLOT));
        f(e, tables)
    }
}

/// `size_t ExpressionNode::find_first_local(size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live `ExpressionNode` whose cluster is set, and
/// `start <= end` lie within the cluster.
#[export_name = "_ZN5realm14ExpressionNode16find_first_localEmm"]
pub unsafe extern "C-unwind" fn expression_node_find_first_local(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let e = expression(this);
        let f: unsafe extern "C-unwind" fn(*mut u8, usize, usize) -> usize =
            core::mem::transmute(vfn(e, L::Expression_find_first_VSLOT));
        f(e, start, end)
    }
}

/// `std::unique_ptr<ParentNode> ExpressionNode::clone() const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<ParentNode>`; `this` points to a live `ExpressionNode`.
#[export_name = "_ZNK5realm14ExpressionNode5cloneEv"]
pub unsafe extern "C-unwind" fn expression_node_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(EXPR_SIZE);
        let hg = HeapGuard(p, EXPR_SIZE);
        expression_node_copy_construct(p, this);
        core::mem::forget(hg);
        *ret = p;
        ret
    }
}

/// # Safety
///
/// `this` points to a live `ExpressionNode`, which is dead afterwards.
unsafe fn expression_node_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, expression_node_vptr());
        let e = expression(this);
        if !e.is_null() {
            v_delete(e);
        }
        parent_destroy(this);
    }
}

/// # Safety
///
/// `this` points to a live `ExpressionNode`, which is dead afterwards.
#[export_name = "_ZN5realm14ExpressionNodeD2Ev"]
pub unsafe extern "C" fn expression_node_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        expression_node_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live `ExpressionNode`, which is dead afterwards.
#[export_name = "_ZN5realm14ExpressionNodeD1Ev"]
pub unsafe extern "C" fn expression_node_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        expression_node_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a heap-allocated `ExpressionNode`, which is destroyed and
/// freed.
#[export_name = "_ZN5realm14ExpressionNodeD0Ev"]
pub unsafe extern "C" fn expression_node_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        expression_node_destroy(this);
        operator_delete(this, EXPR_SIZE);
    }
}

// ---------------------------------------------------------------------------
// TwoColumnsNodeBase::update_cached_leaf_pointers_for_column
// ---------------------------------------------------------------------------

/// `ColumnType` values.
pub(crate) mod ct {
    pub(crate) const INT: i64 = 0;
    pub(crate) const BOOL: i64 = 1;
    pub(crate) const STRING: i64 = 2;
    pub(crate) const BINARY: i64 = 4;
    pub(crate) const MIXED: i64 = 6;
    pub(crate) const TIMESTAMP: i64 = 8;
    pub(crate) const FLOAT: i64 = 9;
    pub(crate) const DOUBLE: i64 = 10;
    pub(crate) const DECIMAL: i64 = 11;
    pub(crate) const LINK: i64 = 12;
    pub(crate) const OBJECT_ID: i64 = 15;
    pub(crate) const TYPED_LINK: i64 = 16;
    pub(crate) const UUID: i64 = 17;
}

static FILE_NAME: &[u8] = concat!(env!("REALM_UPSTREAM_SRC"), "/query_engine.cpp\0").as_bytes();

/// `REALM_UNREACHABLE()` at query_engine.cpp:586.
fn unreachable_586() -> ! {
    let mut list = [0usize, 0usize];
    // SAFETY: the message and file name are NUL-terminated; `list` is an
    // empty argument list.
    unsafe { util_terminate(c"Unreachable code".as_ptr().cast(), FILE_NAME.as_ptr(), 586, &mut list) }
}

/// `static std::unique_ptr<ArrayPayload>
/// TwoColumnsNodeBase::update_cached_leaf_pointers_for_column(Allocator&, const ColKey&)`
///
/// Returns the `ArrayPayload` subobject of the new leaf (`+0x70` for the
/// Array-first leaves, `+0x38` for `BasicArrayNull<T>`, `+0` for the rest).
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<ArrayPayload>`;
/// `alloc` points to a live `Allocator`; `col` to a column key.
#[export_name = "_ZN5realm18TwoColumnsNodeBase38update_cached_leaf_pointers_for_columnERNS_9AllocatorERKNS_6ColKeyE"]
pub unsafe extern "C-unwind" fn two_columns_update_cached_leaf_pointers_for_column(
    ret: *mut *mut u8,
    alloc: *const u8,
    col_key: *const i64,
) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        use crate::cluster::leaf::{construct_at, Kind};
        let col = *col_key;
        let (kind, size) = match col_type(col) {
            ct::INT if col & ATTR_NULLABLE != 0 => (Kind::IntNull, 0x78),
            ct::INT => (Kind::Int, 0x78),
            ct::BOOL => (Kind::BoolNull, 0x78),
            ct::STRING => (Kind::String, L::ArrayString_SIZE),
            ct::BINARY => (Kind::Binary, L::ArrayBinary_SIZE),
            ct::MIXED => (Kind::Mixed, L::ArrayMixed_SIZE),
            ct::TIMESTAMP => (Kind::Timestamp, L::ArrayTimestamp_SIZE),
            ct::FLOAT => (Kind::Float, 0x40),
            ct::DOUBLE => (Kind::Double, 0x40),
            ct::DECIMAL => (Kind::Decimal, 0x78),
            ct::LINK => (Kind::Key, 0x78),
            ct::OBJECT_ID => (Kind::ObjectIdNull, 0x78),
            ct::UUID => (Kind::UuidNull, 0x78),
            _ => unreachable_586(),
        };
        let p = operator_new(size);
        let hg = HeapGuard(p, size);
        let payload = match kind {
            Kind::Float | Kind::Double => {
                // `BasicArrayNull<T>(alloc)`: Node at 0, ArrayPayload at +0x38,
                // with `BasicArrayNull<T>`'s own vtable (its `get_any` returns
                // null for the null sentinel, unlike `BasicArray<T>`'s).
                let vt = realm_rs_qe_vt_basic_array_null(kind == Kind::Double);
                core::ptr::write_bytes(p, 0, size);
                wr::<*const u8>(p, 0, vt.add(0x10));
                wr::<*const u8>(p, L::Node_SIZE, vt.add(0x58));
                wr::<*const u8>(p, L::Array_m_alloc, alloc);
                p.add(L::Node_SIZE)
            }
            Kind::Int | Kind::IntNull | Kind::BoolNull => {
                construct_at(p, kind, alloc);
                p.add(L::Array_SIZE)
            }
            _ => {
                construct_at(p, kind, alloc);
                p
            }
        };
        core::mem::forget(hg);
        *ret = payload;
        ret
    }
}

// ---------------------------------------------------------------------------
// size_of_list_from_ref
// ---------------------------------------------------------------------------

extern "C" {
    fn realm_rs_qe_vt_bpt(ct: i64, nullable: bool) -> *const u8;
}

/// `size_t size_of_list_from_ref(ref_type, Allocator&, ColumnType, bool is_nullable)`
///
/// The C++ builds a `BPlusTree<T>` on the stack for the column type,
/// `init_from_ref`s it and returns `size()`. Only the tree's vtable matters to
/// what `init_from_ref` does (`create_root_from_ref` allocates the root through
/// the virtual `init_leaf_node`, or a `BPlusTreeInner`); the tree's own leaf
/// cache is never attached on this path, so its destruction is a no-op and
/// `~BPlusTree` reduces to deleting the root. That is what this port does:
/// the tree object carries the real `BPlusTree<T>` vptr and base members, and
/// the root is deleted through its virtual destructor afterwards.
///
/// # Safety
///
/// `alloc` points to a live `Allocator`; `r` is 0 or the ref of a list of
/// `col_type` in it.
#[export_name = "_ZN5realm21size_of_list_from_refEmRNS_9AllocatorENS_10ColumnTypeEb"]
pub unsafe extern "C-unwind" fn size_of_list_from_ref(r: usize, alloc: *const u8, col_type: i32, is_nullable: u32) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let is_nullable: bool = is_nullable as u8 != 0;
        let c = col_type as i64;
        let supported = matches!(
            c,
            ct::INT
                | ct::BOOL
                | ct::STRING
                | ct::BINARY
                | ct::TIMESTAMP
                | ct::FLOAT
                | ct::DOUBLE
                | ct::DECIMAL
                | ct::OBJECT_ID
                | ct::UUID
                | ct::MIXED
                | ct::LINK
                | ct::TYPED_LINK
        );
        if !supported {
            let mut list = [0usize, 0usize];
            util_terminate(c"Unsupported column type.".as_ptr().cast(), FILE_NAME.as_ptr(), 668, &mut list);
        }
        let tree_vt = realm_rs_qe_vt_bpt(c, c == ct::INT && is_nullable);
        let mut tb = StackTree([0u64; 8]);
        let t = tb.0.as_mut_ptr().cast::<u8>();
        wr::<*const u8>(t, 0, tree_vt.add(0x10));
        wr::<*const u8>(t, L::BPlusTreeBase_m_alloc, alloc);
        wr::<usize>(t, L::BPlusTreeBase_m_cached_leaf_begin, usize::MAX);
        wr::<usize>(t, L::BPlusTreeBase_m_cached_leaf_end, usize::MAX);
        bptree_init_from_ref(TreeRef::from_ptr(t), r);
        rd::<usize>(t, L::BPlusTreeBase_m_size)
    }
}

/// The `BPlusTreeBase` part of a stack `BPlusTree<T>`; deletes the root on
/// scope exit (`~BPlusTreeBase`).
struct StackTree([u64; 8]);
const _: () = assert!(L::BPlusTreeBase_m_cached_leaf_end + 8 <= 64 && L::BPlusTreeBase_m_root == 8);
impl Drop for StackTree {
    fn drop(&mut self) {
        let root = self.0[1] as *mut u8;
        if !root.is_null() {
            // SAFETY: a non-null root is the tree's own node, deleted through its vtable.
            unsafe { v_delete(root) }
        }
    }
}
