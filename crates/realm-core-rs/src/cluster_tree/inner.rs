//! `ClusterNodeInner`, a node of a [`ClusterTree`] that has other nodes below it. The class is private
//! to `cluster_tree.cpp`.

use core::cell::Cell;
use core::mem::offset_of;
use core::ops::Deref;

use super::node::{is_inner, Node, NodeBox, NodeBuf};
use super::{rtti, ClusterTree, FieldValue, FunctionRef, Step};
use crate::abi::array::{translate, MemRef};
use crate::abi::layout as L;
use crate::array::get_from_header;
use crate::array_unsigned::UnsignedCell;
use crate::cluster::{cluster_node_size_from_header, Cluster, ClusterNode, IteratorState};
use crate::cxx::{operator_delete, operator_new};
use crate::error_codes::code;
use crate::libstdcxx::{StdString, StdVec};
use crate::obj::{CascadeState, State, NULL_KEY};
use crate::throw::{throw, Class};

/// The slot of the ref of the array with the first key of each child, or 0 in the compact form.
const KEYS: usize = 0;
/// The slot of the depth, a tagged number.
const DEPTH: usize = 1;
/// The slot of the number of objects, a tagged number.
const TREE_LEN: usize = 2;
/// The slot of the ref of the first child.
pub(super) const FIRST_CHILD: usize = 3;
/// `node_shift_factor`: a full node of depth `d` has `2^(8 * d)` children or objects per child.
const SHIFT_PER_LEVEL: i32 = 8;
/// `cluster_node_size`: the most children.
const MAX_LEN: usize = 1 << SHIFT_PER_LEVEL;

/// A reference to one promises what [`ClusterNode`] says.
#[repr(C)]
pub struct Inner {
    node: ClusterNode,
    depth: Cell<i32>,
    /// The number of bits of the keys below a child.
    shift: Cell<i32>,
}
// The class is not in a header, so this is from the disassembly.
const _: () = {
    assert!(size_of::<Inner>() == 0xc8);
    assert!(offset_of!(Inner, depth) == 0xc0);
    assert!(offset_of!(Inner, shift) == 0xc4);
};

impl Deref for Inner {
    type Target = ClusterNode;
    fn deref(&self) -> &ClusterNode {
        &self.node
    }
}

/// `ChildInfo`: the child that a key belongs to.
struct Child {
    ndx: usize,
    /// The first key that can be below the child.
    offset: u64,
    /// The key, relative to that.
    key: u64,
}

/// `throw KeyNotFound(message)`
#[cold]
fn throw_key_not_found(message: &[u8]) -> ! {
    throw(Class::KeyNotFound, code::KeyNotFound, message)
}

/// Whether an accessor for a child tells this node about a new ref.
#[derive(Clone, Copy)]
enum Link {
    /// It is only read.
    None,
    Parent,
}

impl Inner {
    /// # Safety
    /// `this` must be an inner node that keeps the promises of [`ClusterNode`] during `'a`.
    pub(super) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    /// `ClusterNodeInner(alloc, tree)`, which is not attached.
    ///
    /// # Safety
    /// As for [`ClusterNode::construct`].
    pub(super) unsafe fn construct(this: *mut Self, tree: &ClusterTree) {
        // SAFETY: same contract.
        unsafe {
            ClusterNode::construct(this.cast(), rtti::inner_vtable(), 0, tree);
            (&raw mut (*this).depth).write(Cell::new(0));
            (&raw mut (*this).shift).write(Cell::new(0));
        }
    }

    fn set_depth(&self, depth: i32) {
        self.depth.set(depth);
        self.shift.set(depth.wrapping_mul(SHIFT_PER_LEVEL));
    }

    /// `create(depth)`: attaches the accessor to a new node without children.
    pub(super) fn create(&self, depth: i32) {
        self.array.create(L::NodeHeader_type_InnerBptreeNode, false, FIRST_CHILD, 0); // Throws
        self.array.set_tagged(DEPTH, depth as u64); // Throws
        self.array.set_tagged(TREE_LEN, 0); // Throws
        self.set_depth(depth);
    }

    /// The depth in the node.
    fn stored_depth(&self) -> i32 {
        self.array.get(DEPTH) as i32 >> 1
    }

    /// `init(mem)`: attaches the accessor to a node.
    ///
    /// # Safety
    /// `mem` must be an inner node of the tree.
    pub(super) unsafe fn init(&self, mem: MemRef) {
        // SAFETY: same contract. The slot has 0 or the ref of the keys.
        unsafe {
            self.array.init_from_mem(mem);
            match self.array.get_ref(KEYS) {
                0 => self.keys.detach(),
                keys => self.keys.init_from_ref(keys),
            }
        }
        self.set_depth(self.stored_depth());
    }

    /// `update_from_parent()`
    ///
    /// # Safety
    /// There must be a parent, which has an inner node.
    pub(super) unsafe fn update_from_parent(&self) {
        // SAFETY: same contract. The slot has 0 or the ref of the keys. Like C++, this keeps an old
        // array of keys if there is none now.
        unsafe {
            self.array.as_ptr().init_from_parent();
            let keys = self.array.get_ref(KEYS);
            if keys != 0 {
                self.keys.init_from_ref(keys);
            }
        }
        self.depth.set(self.stored_depth());
    }

    pub(super) fn depth(&self) -> i32 {
        self.depth.get()
    }

    /// `node_size()`: the number of children.
    pub(super) fn len(&self) -> usize {
        self.array.len() - FIRST_CHILD
    }

    /// `get_tree_size()`: the number of objects.
    pub(super) fn tree_len(&self) -> usize {
        self.array.get(TREE_LEN) as usize >> 1
    }

    fn set_tree_len(&self, len: usize) {
        self.array.set_tagged(TREE_LEN, len as u64) // Throws
    }

    // --- Children -----------------------------------------------------------------

    /// The first key below the child at `ndx` in the compact form, where the keys have no gaps.
    fn compact_offset(&self, ndx: usize) -> u64 {
        (ndx as u64).wrapping_shl(self.shift.get() as u32)
    }

    /// The first key that can be below the child at `ndx`.
    pub(super) fn child_offset(&self, ndx: usize) -> u64 {
        self.keys().map_or_else(|| self.compact_offset(ndx), |keys| keys.get(ndx))
    }

    /// The index of the child in the compact form that has a key, or the last one.
    fn compact_child(&self, key: u64) -> usize {
        let ndx = key.wrapping_shr(self.shift.get() as u32) as usize;
        ndx.min(self.len().wrapping_sub(1))
    }

    /// `find_child(key)`: `None` if the key is less than all here.
    fn find_child(&self, key: u64) -> Option<Child> {
        let ndx = match self.keys() {
            Some(keys) => keys.upper_bound(key).checked_sub(1)?,
            None => self.compact_child(key),
        };
        let offset = self.child_offset(ndx);
        Some(Child { ndx, offset, key: key.wrapping_sub(offset) })
    }

    /// [`Self::find_child`], or throws.
    fn expect_child(&self, key: u64) -> Child {
        self.find_child(key).unwrap_or_else(|| throw_key_not_found(b"Child not found in recurse"))
    }

    fn child_ref(&self, ndx: usize) -> usize {
        self.array.get_ref(ndx + FIRST_CHILD)
    }

    /// Where the child at `ndx` is.
    fn child_mem(&self, ndx: usize) -> MemRef {
        let r#ref = self.child_ref(ndx);
        // SAFETY: the slot has the ref of a node.
        MemRef { addr: unsafe { translate(self.array.allocator(), r#ref) }, r#ref }
    }

    /// The number of objects below the child at `ndx`.
    fn child_tree_len(&self, ndx: usize) -> usize {
        let mem = self.child_mem(ndx);
        // SAFETY: this is a node, and the function is the one for its class.
        unsafe {
            if is_inner(mem) {
                get_from_header(mem.addr, TREE_LEN) as usize >> 1
            } else {
                cluster_node_size_from_header(self.array.allocator(), mem.addr)
            }
        }
    }

    /// An accessor in `buffer` for the child at `ndx`.
    fn child<'b>(&'b self, buffer: &'b mut NodeBuf, ndx: usize, offset: u64, link: Link) -> Node<'b> {
        // SAFETY: the slot has a node of the tree. This outlives the accessor.
        unsafe {
            let child = buffer.attach(self.tree(), offset, self.child_mem(ndx));
            if let Link::Parent = link {
                child.base().array.set_parent(self.array.as_array_parent(), ndx + FIRST_CHILD);
            }
            child
        }
    }

    /// The same for a key that [`Self::find_child`] found, with the offset in the whole tree.
    fn found_child<'b>(&'b self, buffer: &'b mut NodeBuf, child: &Child, link: Link) -> Node<'b> {
        self.child(buffer, child.ndx, child.offset.wrapping_add(self.offset()), link)
    }

    /// `m_tree_top.get_node(this, ndx + s_first_node_index)`
    pub(super) fn new_child(&self, ndx: usize) -> NodeBox {
        // SAFETY: the slot has a node of the tree.
        unsafe { self.tree().new_node(self.array.as_array_parent(), ndx + FIRST_CHILD) } // Throws
    }

    /// `ensure_general_form()`: creates an array for the keys if there is none.
    pub(super) fn ensure_general_form(&self) {
        if self.keys().is_none() {
            let len = self.len();
            self.keys.create(len, self.compact_offset(len.wrapping_sub(1))); // Throws
            self.keys.update_parent(); // Throws
            for ndx in 0..len {
                self.keys.set(ndx, self.compact_offset(ndx)); // Throws
            }
        }
    }

    /// The keys, after [`Self::ensure_general_form`].
    fn general_keys(&self) -> &UnsignedCell {
        self.ensure_general_form(); // Throws
        &self.keys
    }

    /// `add(ref, key_value)`: adds a child at the end.
    pub(super) fn push(&self, r#ref: usize, key_value: u64) {
        if self.keys().is_some() || key_value != self.compact_offset(self.len()) {
            self.general_keys().push(key_value); // Throws
        }
        self.array.push(r#ref as i64); // Throws
    }

    /// Removes the child at `ndx` from this node.
    fn remove_child(&self, ndx: usize) {
        self.ensure_general_form(); // Throws
        self.array.remove(ndx + FIRST_CHILD); // Throws
        self.keys.remove(ndx); // Throws
    }

    /// `update_sub_tree_size()`: counts the objects.
    pub(super) fn update_tree_len(&self) -> usize {
        let len = (0..self.len()).fold(0, |len: usize, ndx| len.wrapping_add(self.child_tree_len(ndx)));
        self.set_tree_len(len); // Throws
        len
    }

    // --- Objects --------------------------------------------------------------------

    /// `ensure_writeable(key)`: copies the cluster for a key if it is in the file.
    pub(super) fn ensure_writeable(&self, key: u64) -> MemRef {
        let child = self.expect_child(key); // Throws
        self.found_child(&mut NodeBuf::new(), &child, Link::Parent).ensure_writeable(child.key) // Throws
    }

    /// `update_ref_in_parent(key, ref)`: sets the ref of the cluster for a key.
    ///
    /// # Safety
    /// `ref` must be that of the cluster.
    pub(super) unsafe fn update_ref_in_parent(&self, key: u64, r#ref: usize) {
        let Some(child) = self.find_child(key) else {
            throw_key_not_found(b"Child not found in update_ref_in_parent")
        };
        if self.depth() == 1 {
            self.array.set(child.ndx + FIRST_CHILD, r#ref as i64); // Throws
        } else {
            let mut buffer = NodeBuf::new();
            // SAFETY: same contract.
            unsafe { self.found_child(&mut buffer, &child, Link::Parent).update_ref_in_parent(child.key, r#ref) }
            // Throws
        }
    }

    /// `insert(key, values, state)`: as [`Node::insert`].
    pub(super) fn insert(&self, key: u64, values: &StdVec<FieldValue>, state: &mut State) -> usize {
        let child = self.expect_child(key); // Throws
        let mut buffer = NodeBuf::new();
        let node = self.found_child(&mut buffer, &child, Link::Parent);
        let sibling_ref = node.insert(child.key, values, state); // Throws
        self.set_tree_len(self.tree_len() + 1); // Throws
        if sibling_ref == 0 {
            return 0;
        }

        let sibling_ndx = child.ndx + 1;
        let split_key = (state.split_key as u64).wrapping_add(child.offset);
        let len = self.len();
        if len < MAX_LEN {
            if self.keys().is_some() || split_key != self.compact_offset(len) {
                self.general_keys().insert(sibling_ndx, split_key); // Throws
            }
            self.array.insert(sibling_ndx + FIRST_CHILD, sibling_ref as i64); // Throws
            return 0;
        }

        // This node is full, so what follows the new child moves to a new node.
        let mut buffer = NodeBuf::new();
        let new_node = buffer.inner(self.tree());
        new_node.create(self.depth()); // Throws
        if sibling_ndx == len {
            new_node.push(sibling_ref, 0); // Throws
            state.split_key = split_key as i64;
        } else {
            let first_key = self.key_value(sibling_ndx) as i64;
            new_node.ensure_general_form(); // Throws
            self.move_to(sibling_ndx, new_node, first_key); // Throws
            self.push(sibling_ref, split_key); // Throws
            state.split_key = first_key;
        }
        let moved = new_node.update_tree_len(); // Throws
        self.set_tree_len(self.tree_len().wrapping_sub(moved)); // Throws
        new_node.array.node_ref()
    }

    /// `move(ndx, new_node, key_adj)`: as [`Node::move_to`].
    pub(super) fn move_to(&self, ndx: usize, new_node: &Inner, key_adj: i64) {
        for ndx in ndx..self.len() {
            new_node.array.push(self.child_ref(ndx) as i64); // Throws
        }
        if let Some(keys) = self.keys() {
            for ndx in ndx..keys.len() {
                new_node.keys.push(keys.get(ndx).wrapping_sub(key_adj as u64)); // Throws
            }
        }
        self.array.truncate(ndx + FIRST_CHILD); // Throws
        if let Some(keys) = self.keys() {
            keys.truncate(ndx); // Throws
        }
    }

    /// `try_get(key, state)`: as [`Node::try_get`].
    pub(super) fn try_get(&self, key: u64, state: &mut State) -> bool {
        let Some(child) = self.find_child(key) else { return false };
        self.found_child(&mut NodeBuf::new(), &child, Link::Parent).try_get(child.key, state)
    }

    /// `get(ndx, state)`: as [`Node::get`].
    pub(super) fn get(&self, mut ndx: usize, state: &mut State) -> i64 {
        for child_ndx in 0..self.len() {
            let child_len = self.child_tree_len(child_ndx);
            if ndx < child_len {
                let offset = self.child_offset(child_ndx).wrapping_add(self.offset());
                return self.child(&mut NodeBuf::new(), child_ndx, offset, Link::None).get(ndx, state);
            }
            ndx -= child_len;
        }
        NULL_KEY
    }

    /// `get_ndx(key, ndx)`: as [`Node::get_ndx`].
    pub(super) fn get_ndx(&self, key: u64, ndx: usize) -> usize {
        let Some(child) = self.find_child(key) else { return usize::MAX };
        let ndx = (0..child.ndx).fold(ndx, |ndx, before| ndx.wrapping_add(self.child_tree_len(before)));
        self.found_child(&mut NodeBuf::new(), &child, Link::None).get_ndx(child.key, ndx)
    }

    /// `adjust_keys(adj)`: adds `adj` to all keys below this node.
    fn adjust_keys(&self, adj: i64) {
        self.general_keys().adjust_from(0, adj); // Throws
        self.adjust_first_child(adj); // Throws
    }

    /// `adjust_keys_first_child(adj)`: the first child must start at 0, so its keys change instead.
    fn adjust_first_child(&self, adj: i64) {
        match self.child(&mut NodeBuf::new(), 0, 0, Link::Parent) {
            Node::Inner(child) => child.adjust_keys(adj), // Throws
            Node::Leaf(child) => {
                child.ensure_general_form(); // Throws
                child.keys.adjust_from(0, adj); // Throws
            }
        }
        self.keys.set(0, 0); // Throws
    }

    /// `erase(key, state)`: as [`Node::erase`].
    pub(super) fn erase(&self, key: u64, state: &mut CascadeState) -> usize {
        let child = self.expect_child(key); // Throws
        let mut buffer = NodeBuf::new();
        let node = self.found_child(&mut buffer, &child, Link::Parent);
        let len = node.erase(child.key, state); // Throws
        self.set_tree_len(self.tree_len().wrapping_sub(1)); // Throws
        if len == 0 {
            // SAFETY: the node is empty, and is not used after this.
            unsafe { node.base().array.as_ptr().destroy_deep() };
            self.remove_child(child.ndx); // Throws
            if child.ndx == 0 && self.keys.len() > 0 {
                self.adjust_first_child(self.keys.get(0) as i64); // Throws
            }
        } else if len < MAX_LEN / 2 && child.ndx + 1 < self.len() {
            self.merge_next(node, len, &child); // Throws
        }
        self.len()
    }

    /// Moves what the sibling after `node` has to `node`, if there is room.
    fn merge_next(&self, node: Node<'_>, len: usize, child: &Child) {
        let sibling_ndx = child.ndx + 1;
        let mut buffer = NodeBuf::new();
        let sibling = self.child(&mut buffer, sibling_ndx, child.offset, Link::Parent);
        if sibling.len() + len >= MAX_LEN * 3 / 4 {
            return;
        }
        let key_adj = match self.keys() {
            Some(keys) => keys.get(child.ndx).wrapping_sub(keys.get(sibling_ndx)) as i64,
            None => i64::from(1i32.wrapping_shl(self.shift.get() as u32).wrapping_neg()),
        };
        sibling.ensure_general_form(); // Throws
        node.ensure_general_form(); // Throws
        sibling.move_to(0, node, key_adj); // Throws
        if let Node::Inner(node) = node {
            node.update_tree_len(); // Throws
        }
        // SAFETY: the sibling is empty, and is not used after this.
        unsafe { sibling.base().array.as_ptr().destroy_deep() };
        self.remove_child(sibling_ndx); // Throws
    }

    /// `nullify_incoming_links(key, state)`
    pub(super) fn nullify_incoming_links(&self, key: u64, state: &mut CascadeState) {
        let child = self.expect_child(key); // Throws
        self.found_child(&mut NodeBuf::new(), &child, Link::Parent).nullify_incoming_links(child.key, state) // Throws
    }

    /// `get_leaf(key, state)`: sets `state` to the first object with this key or a greater one. Returns
    /// whether there is one.
    pub(super) fn get_leaf(&self, key: u64, state: &IteratorState) -> bool {
        let first = match self.keys() {
            Some(keys) => keys.upper_bound(key).saturating_sub(1),
            None => self.compact_child(key),
        };
        for ndx in first..self.len() {
            let offset = self.child_offset(ndx);
            let key = key.saturating_sub(offset);
            let outer_offset = state.key_offset.get();
            state.key_offset.set(outer_offset.wrapping_add_unsigned(offset));
            let mem = self.child_mem(ndx);
            // SAFETY: this is a node of the tree, and each accessor is of its class.
            let found = unsafe {
                if is_inner(mem) {
                    let mut buffer = NodeBuf::new();
                    let child = buffer.inner(self.tree());
                    child.init(mem);
                    child.get_leaf(key, state)
                } else {
                    let leaf = state.leaf();
                    leaf.init(mem);
                    leaf.set_offset(state.key_offset.get() as u64);
                    state.index.set(leaf.lower_bound_key(key));
                    state.index.get() < leaf.len()
                }
            };
            if found {
                return true;
            }
            state.key_offset.set(outer_offset);
        }
        false
    }

    /// `traverse(func, key_offset)`: calls `visit` for each cluster, which it does not change, until it
    /// says to stop. Returns whether it did.
    pub(super) fn traverse(&self, visit: &mut dyn FnMut(&Cluster) -> Step, key_offset: i64) -> bool {
        for ndx in 0..self.len() {
            let offset = self.child_offset(ndx).wrapping_add_signed(key_offset);
            let stop = match self.child(&mut NodeBuf::new(), ndx, offset, Link::None) {
                Node::Leaf(cluster) => visit(cluster) == Step::Stop,                  // Throws
                Node::Inner(child) => child.traverse(visit, offset as i64), // Throws
            };
            if stop {
                return true;
            }
        }
        false
    }

    /// `update(func, key_offset)`: calls `visit` for each cluster, which it can change.
    pub(super) fn update(&self, visit: &mut dyn FnMut(&Cluster), key_offset: i64) {
        for ndx in 0..self.len() {
            let offset = self.child_offset(ndx).wrapping_add_signed(key_offset);
            match self.child(&mut NodeBuf::new(), ndx, offset, Link::Parent) {
                Node::Leaf(cluster) => visit(cluster),                     // Throws
                Node::Inner(child) => child.update(visit, offset as i64), // Throws
            }
        }
    }

    /// `get_last_key_value()`: the greatest key, without the offset of this node.
    pub(super) fn last_key_value(&self) -> i64 {
        let ndx = self.len() - 1;
        let offset = self.child_offset(ndx);
        let last = self.child(&mut NodeBuf::new(), ndx, offset, Link::None).last_key_value();
        last.wrapping_add_unsigned(offset)
    }

    // --- Columns --------------------------------------------------------------------

    /// `nb_columns()`
    pub(super) fn column_count(&self) -> usize {
        self.child(&mut NodeBuf::new(), 0, 0, Link::None).column_count()
    }

    /// Calls `change` for each child. C++ has them in a `std::shared_ptr`.
    fn for_each_child(&self, change: impl Fn(Node<'_>)) {
        for ndx in 0..self.len() {
            let child = SharedChild::new(self.new_child(ndx)); // Throws
            change(child.node.node()); // Throws
        }
    }

    /// `insert_column(col)`
    pub(super) fn insert_column(&self, col_key: i64) {
        self.for_each_child(|child| child.insert_column(col_key)) // Throws
    }

    /// `remove_column(col)`
    pub(super) fn remove_column(&self, col_key: i64) {
        self.for_each_child(|child| child.remove_column(col_key)) // Throws
    }

    /// `dump_objects(key_offset, lead)`: prints the node and all below it for a developer.
    pub(super) fn dump_objects(&self, key_offset: i64, lead: &StdString) {
        super::dump::dump_inner(self, key_offset, lead) // Throws
    }
}

/// The size of the control block of a `std::shared_ptr` that was a `std::unique_ptr`.
const CONTROL_BLOCK_SIZE: usize = 0x18;

struct ControlBlock(*mut u8);
impl Drop for ControlBlock {
    fn drop(&mut self) {
        // SAFETY: the block is from `operator_new` with this size.
        unsafe { operator_delete(self.0, CONTROL_BLOCK_SIZE) }
    }
}

/// `std::shared_ptr<ClusterNode>`. It is not shared, so only the allocation of its block and the order
/// are the same: the node is freed first.
struct SharedChild {
    node: NodeBox,
    _block: ControlBlock,
}

impl SharedChild {
    fn new(node: NodeBox) -> Self {
        // SAFETY: the function has no preconditions.
        let block = ControlBlock(unsafe { operator_new(CONTROL_BLOCK_SIZE) }); // Throws
        SharedChild { node, _block: block }
    }
}

// ---------------------------------------------------------------------------
// The C++ names
// ---------------------------------------------------------------------------

/// `ClusterNodeInner(Allocator&, const ClusterTree&)`. The allocator is that of the tree.
///
/// # Safety
/// As for [`Inner::construct`].
#[export_name = "_ZN5realm16ClusterNodeInnerC1ERNS_9AllocatorERKNS_11ClusterTreeE"]
pub unsafe extern "C" fn inner_c1(this: *mut Inner, _alloc: *const u8, tree: &ClusterTree) {
    // SAFETY: same contract.
    unsafe { Inner::construct(this, tree) }
}
/// # Safety
/// As for [`inner_c1`].
#[export_name = "_ZN5realm16ClusterNodeInnerC2ERNS_9AllocatorERKNS_11ClusterTreeE"]
pub unsafe extern "C" fn inner_c2(this: *mut Inner, _alloc: *const u8, tree: &ClusterTree) {
    // SAFETY: same contract.
    unsafe { Inner::construct(this, tree) }
}
#[export_name = "_ZNK5realm16ClusterNodeInner7is_leafEv"]
pub extern "C" fn inner_is_leaf(_this: &Inner) -> bool {
    false
}
#[export_name = "_ZNK5realm16ClusterNodeInner18get_sub_tree_depthEv"]
pub extern "C" fn inner_get_sub_tree_depth(this: &Inner) -> i32 {
    this.depth()
}
#[export_name = "_ZNK5realm16ClusterNodeInner9node_sizeEv"]
pub extern "C" fn inner_node_size(this: &Inner) -> usize {
    this.len()
}
#[export_name = "_ZNK5realm16ClusterNodeInner13get_tree_sizeEv"]
pub extern "C" fn inner_get_tree_size(this: &Inner) -> usize {
    this.tree_len()
}
#[export_name = "_ZN5realm16ClusterNodeInner6createEi"]
pub extern "C-unwind" fn inner_create(this: &Inner, depth: i32) {
    this.create(depth) // Throws
}
/// # Safety
/// As for [`Inner::init`].
#[export_name = "_ZN5realm16ClusterNodeInner4initENS_6MemRefE"]
pub unsafe extern "C" fn inner_init(this: &Inner, mem: MemRef) {
    // SAFETY: same contract.
    unsafe { this.init(mem) }
}
/// # Safety
/// As for [`Inner::update_from_parent`].
#[export_name = "_ZN5realm16ClusterNodeInner18update_from_parentEv"]
pub unsafe extern "C" fn inner_update_from_parent(this: &Inner) {
    // SAFETY: same contract.
    unsafe { this.update_from_parent() }
}
#[export_name = "_ZN5realm16ClusterNodeInner16ensure_writeableENS_11ClusterNode6RowKeyE"]
pub extern "C-unwind" fn inner_ensure_writeable(this: &Inner, key: u64) -> MemRef {
    this.ensure_writeable(key) // Throws
}
/// # Safety
/// As for [`Inner::update_ref_in_parent`].
#[export_name = "_ZN5realm16ClusterNodeInner20update_ref_in_parentENS_11ClusterNode6RowKeyEm"]
pub unsafe extern "C-unwind" fn inner_update_ref_in_parent(this: &Inner, key: u64, r#ref: usize) {
    // SAFETY: same contract.
    unsafe { this.update_ref_in_parent(key, r#ref) } // Throws
}
#[export_name = "_ZN5realm16ClusterNodeInner6insertENS_11ClusterNode6RowKeyERKNS_11FieldValuesERNS1_5StateE"]
pub extern "C-unwind" fn inner_insert(
    this: &Inner,
    key: u64,
    values: &StdVec<FieldValue>,
    state: &mut State,
) -> usize {
    this.insert(key, values, state) // Throws
}
#[export_name = "_ZNK5realm16ClusterNodeInner7try_getENS_11ClusterNode6RowKeyERNS1_5StateE"]
pub extern "C" fn inner_try_get(this: &Inner, key: u64, state: &mut State) -> bool {
    this.try_get(key, state)
}
#[export_name = "_ZNK5realm16ClusterNodeInner3getEmRNS_11ClusterNode5StateE"]
pub extern "C" fn inner_get(this: &Inner, ndx: usize, state: &mut State) -> i64 {
    this.get(ndx, state)
}
#[export_name = "_ZNK5realm16ClusterNodeInner7get_ndxENS_11ClusterNode6RowKeyEm"]
pub extern "C" fn inner_get_ndx(this: &Inner, key: u64, ndx: usize) -> usize {
    this.get_ndx(key, ndx)
}
#[export_name = "_ZN5realm16ClusterNodeInner11adjust_keysEl"]
pub extern "C-unwind" fn inner_adjust_keys(this: &Inner, adj: i64) {
    this.adjust_keys(adj) // Throws
}
#[export_name = "_ZN5realm16ClusterNodeInner23adjust_keys_first_childEl"]
pub extern "C-unwind" fn inner_adjust_keys_first_child(this: &Inner, adj: i64) {
    this.adjust_first_child(adj) // Throws
}
#[export_name = "_ZN5realm16ClusterNodeInner5eraseENS_11ClusterNode6RowKeyERNS_12CascadeStateE"]
pub extern "C-unwind" fn inner_erase(this: &Inner, key: u64, state: &mut CascadeState) -> usize {
    this.erase(key, state) // Throws
}
#[export_name = "_ZN5realm16ClusterNodeInner22nullify_incoming_linksENS_11ClusterNode6RowKeyERNS_12CascadeStateE"]
pub extern "C-unwind" fn inner_nullify_incoming_links(this: &Inner, key: u64, state: &mut CascadeState) {
    this.nullify_incoming_links(key, state) // Throws
}
#[export_name = "_ZN5realm16ClusterNodeInner19ensure_general_formEv"]
pub extern "C-unwind" fn inner_ensure_general_form(this: &Inner) {
    this.ensure_general_form() // Throws
}
#[export_name = "_ZN5realm16ClusterNodeInner13insert_columnENS_6ColKeyE"]
pub extern "C-unwind" fn inner_insert_column(this: &Inner, col_key: i64) {
    this.insert_column(col_key) // Throws
}
#[export_name = "_ZN5realm16ClusterNodeInner13remove_columnENS_6ColKeyE"]
pub extern "C-unwind" fn inner_remove_column(this: &Inner, col_key: i64) {
    this.remove_column(col_key) // Throws
}
#[export_name = "_ZNK5realm16ClusterNodeInner10nb_columnsEv"]
pub extern "C" fn inner_nb_columns(this: &Inner) -> usize {
    this.column_count()
}
#[export_name = "_ZN5realm16ClusterNodeInner3addEml"]
pub extern "C-unwind" fn inner_add(this: &Inner, r#ref: usize, key_value: i64) {
    this.push(r#ref, key_value as u64) // Throws
}
#[export_name = "_ZNK5realm16ClusterNodeInner8get_leafENS_11ClusterNode6RowKeyERNS1_13IteratorStateE"]
pub extern "C" fn inner_get_leaf(this: &Inner, key: u64, state: &IteratorState) -> bool {
    this.get_leaf(key, state)
}
#[export_name = "_ZN5realm16ClusterNodeInner4moveEmPNS_11ClusterNodeEl"]
pub extern "C-unwind" fn inner_move(this: &Inner, ndx: usize, new_node: &Inner, key_adj: i64) {
    this.move_to(ndx, new_node, key_adj) // Throws
}
#[export_name = "_ZN5realm16ClusterNodeInner20update_sub_tree_sizeEv"]
pub extern "C-unwind" fn inner_update_sub_tree_size(this: &Inner) -> usize {
    this.update_tree_len() // Throws
}
/// `bool ClusterNodeInner::traverse(TraverseFunction, int64_t) const`
#[export_name = "_ZNK5realm16ClusterNodeInner8traverseENS_4util11FunctionRefIFNS_15IteratorControlEPKNS_7ClusterEEEEl"]
pub extern "C-unwind" fn inner_traverse(this: &Inner, visit: FunctionRef<i32>, key_offset: i64) -> bool {
    this.traverse(&mut |cluster| visit.step(cluster), key_offset) // Throws
}
/// `void ClusterNodeInner::update(UpdateFunction, int64_t)`
#[export_name = "_ZN5realm16ClusterNodeInner6updateENS_4util11FunctionRefIFvPNS_7ClusterEEEEl"]
pub extern "C-unwind" fn inner_update(this: &Inner, visit: FunctionRef<()>, key_offset: i64) {
    this.update(&mut |cluster| visit.call(cluster), key_offset) // Throws
}
#[export_name = "_ZNK5realm16ClusterNodeInner18get_last_key_valueEv"]
pub extern "C" fn inner_get_last_key_value(this: &Inner) -> i64 {
    this.last_key_value()
}
/// `void ClusterNodeInner::dump_objects(int64_t, std::string) const`
#[export_name = "_ZNK5realm16ClusterNodeInner12dump_objectsElNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn inner_dump_objects(this: &Inner, key_offset: i64, lead: &StdString) {
    this.dump_objects(key_offset, lead) // Throws
}
