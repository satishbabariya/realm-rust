//! `ClusterNodeInner`, a node of a [`ClusterTree`](super::ClusterTree) that has other nodes below it.

use core::cell::Cell;
use core::ops::Deref;

use super::node::{Child, Node};
use super::{FieldValue, Step};
use crate::array::{MemRef, NodeView};
use crate::abi::layout as L;
use crate::array_unsigned::ArrayUnsigned;
use crate::cluster::{cluster_node_size, Cluster, ClusterNode, Owner};
use crate::error_codes::code;
use crate::obj::{CascadeState, State, NULL_KEY};
use crate::throw::{throw, Class};
use crate::types::NodeRef;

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

/// The accessor of a node with other nodes below it.
pub(crate) struct Inner {
    node: ClusterNode,
    depth: Cell<i32>,
    /// The number of bits of the keys below a child.
    shift: Cell<i32>,
}

impl Deref for Inner {
    type Target = ClusterNode;
    fn deref(&self) -> &ClusterNode {
        &self.node
    }
}

/// `ChildInfo`: the child that a key belongs to.
struct Found {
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

impl Inner {
    /// `ClusterNodeInner(alloc, tree)`, which is not attached.
    fn new(owner: Owner, offset: u64) -> Self {
        Inner { node: ClusterNode::new(owner, offset), depth: Cell::new(0), shift: Cell::new(0) }
    }

    /// An accessor without a parent for the node at `mem`.
    pub(super) fn at(owner: Owner, offset: u64, mem: MemRef) -> Self {
        let this = Self::new(owner, offset);
        this.array.init_from_mem(mem);
        this.attach_keys();
        this.set_depth(this.stored_depth());
        this
    }

    /// Attaches the keys to what the node has, if there are any.
    fn attach_keys(&self) {
        if let Some(keys) = self.array.node_at(KEYS) {
            self.attach_keys_at(keys);
        }
    }

    fn set_depth(&self, depth: i32) {
        self.depth.set(depth);
        self.shift.set(depth.wrapping_mul(SHIFT_PER_LEVEL));
    }

    /// `create(depth)`: a new node without children.
    pub(super) fn create(owner: Owner, depth: i32) -> Self {
        let this = Self::new(owner, 0);
        this.array.create(L::NodeHeader_type_InnerBptreeNode, false, FIRST_CHILD, 0); // Throws
        this.array.set_tagged(DEPTH, depth as u64); // Throws
        this.array.set_tagged(TREE_LEN, 0); // Throws
        this.set_depth(depth);
        this
    }

    /// The depth in the node.
    fn stored_depth(&self) -> i32 {
        self.array.get(DEPTH) as i32 >> 1
    }

    /// `update_from_parent()`: attaches the accessor to the node that the parent has now. Like C++, this keeps an old array of
    /// keys if there is none now.
    pub(super) fn update_from_parent(&self) {
        self.array.init_from_parent();
        self.attach_keys();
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
    fn find_child(&self, key: u64) -> Option<Found> {
        let ndx = match self.keys() {
            Some(keys) => keys.upper_bound(key).checked_sub(1)?,
            None => self.compact_child(key),
        };
        let offset = self.child_offset(ndx);
        Some(Found { ndx, offset, key: key.wrapping_sub(offset) })
    }

    /// [`Self::find_child`], or throws.
    fn expect_child(&self, key: u64) -> Found {
        self.find_child(key).unwrap_or_else(|| throw_key_not_found(b"Child not found in recurse"))
    }

    fn child_ref(&self, ndx: usize) -> NodeRef {
        self.array.child_at(ndx + FIRST_CHILD)
    }

    /// Where the child at `ndx` is.
    fn child_mem(&self, ndx: usize) -> MemRef {
        self.array.allocator().node(self.child_ref(ndx))
    }

    /// The number of objects below the child at `ndx`.
    fn child_tree_len(&self, ndx: usize) -> usize {
        // SAFETY: the child is a node of the tree, and nothing changes it here.
        let node = unsafe { NodeView::new(self.child_ref(ndx), self.array.allocator()) };
        if node.header.is_inner_bptree_node() {
            node.elements().get(TREE_LEN) as usize >> 1
        } else {
            cluster_node_size(node)
        }
    }

    /// An accessor for the child at `ndx`, which is only read.
    fn read_child(&self, ndx: usize, offset: u64) -> Child<'_> {
        Child::new(self, Node::at(self.owner(), offset, self.child_mem(ndx)))
    }

    /// An accessor for the child at `ndx`, which gives this node the new ref after a change.
    fn child(&self, ndx: usize, offset: u64) -> Child<'_> {
        let child = self.read_child(ndx, offset);
        // SAFETY: the slot has a node of the tree. This outlives the accessor.
        child.array.set_parent(unsafe { self.array.place(ndx + FIRST_CHILD) });
        child
    }

    /// The same for a key that [`Self::find_child`] found, with the offset in the whole tree.
    fn found_child(&self, found: &Found) -> Child<'_> {
        self.child(found.ndx, found.offset.wrapping_add(self.offset()))
    }

    /// The first child, which this node does not have any more.
    pub(super) fn take_first_child(&self) -> Node {
        let child = Node::at(self.owner(), 0, self.child_mem(0));
        self.array.set(FIRST_CHILD, 0); // Throws
        child
    }

    /// `ensure_general_form()`: creates an array for the keys if there is none.
    pub(super) fn ensure_general_form(&self) {
        if self.keys().is_none() {
            let len = self.len();
            self.change_keys(|keys| {
                keys.create(len, self.compact_offset(len.wrapping_sub(1))); // Throws
                keys.update_parent(); // Throws
                for ndx in 0..len {
                    keys.set(ndx, self.compact_offset(ndx)); // Throws
                }
            });
        }
    }

    /// Changes the keys, after [`Self::ensure_general_form`].
    fn change_general_keys(&self, change: impl FnOnce(&mut ArrayUnsigned)) {
        self.ensure_general_form(); // Throws
        self.change_keys(change) // Throws
    }

    /// `add(ref, key_value)`: adds a child at the end.
    pub(super) fn push(&self, r#ref: usize, key_value: u64) {
        if self.keys().is_some() || key_value != self.compact_offset(self.len()) {
            self.change_general_keys(|keys| keys.push(key_value)); // Throws
        }
        self.array.push(r#ref as i64); // Throws
    }

    /// Removes the child at `ndx` from this node.
    fn remove_child(&self, ndx: usize) {
        self.ensure_general_form(); // Throws
        self.array.remove(ndx + FIRST_CHILD); // Throws
        self.change_keys(|keys| keys.remove(ndx)); // Throws
    }

    /// `update_sub_tree_size()`: counts the objects.
    pub(super) fn update_tree_len(&self) -> usize {
        let len = (0..self.len()).fold(0, |len: usize, ndx| len.wrapping_add(self.child_tree_len(ndx)));
        self.set_tree_len(len); // Throws
        len
    }

    // --- Objects --------------------------------------------------------------------

    /// `update_ref_in_parent(key, ref)`: sets the ref of the cluster for a key, which was in memory before.
    pub(super) fn update_ref_in_parent(&self, key: u64, r#ref: usize) {
        let Some(child) = self.find_child(key) else {
            throw_key_not_found(b"Child not found in update_ref_in_parent")
        };
        if self.depth() == 1 {
            self.array.set(child.ndx + FIRST_CHILD, r#ref as i64); // Throws
        } else {
            let Node::Inner(node) = &*self.found_child(&child) else { unreachable!("the depth is more than 1") };
            node.update_ref_in_parent(child.key, r#ref) // Throws
        }
    }

    /// `insert(key, values, state)`: as [`Node::insert`].
    pub(super) fn insert(&self, key: u64, values: &[FieldValue], state: &mut State) -> usize {
        let child = self.expect_child(key); // Throws
        let node = self.found_child(&child);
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
                self.change_general_keys(|keys| keys.insert(sibling_ndx, split_key)); // Throws
            }
            self.array.insert(sibling_ndx + FIRST_CHILD, sibling_ref as i64); // Throws
            return 0;
        }

        // This node is full, so what follows the new child moves to a new node.
        let new_node = Inner::create(self.owner(), self.depth()); // Throws
        if sibling_ndx == len {
            new_node.push(sibling_ref, 0); // Throws
            state.split_key = split_key as i64;
        } else {
            let first_key = self.key_value(sibling_ndx) as i64;
            new_node.ensure_general_form(); // Throws
            self.move_to(sibling_ndx, &new_node, first_key); // Throws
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
            new_node.array.push(self.child_ref(ndx).get() as i64); // Throws
        }
        if let Some(keys) = self.keys() {
            new_node.change_keys(|new_keys| {
                for ndx in ndx..keys.len() {
                    new_keys.push(keys.get(ndx).wrapping_sub(key_adj as u64)); // Throws
                }
            });
        }
        self.array.truncate(ndx + FIRST_CHILD); // Throws
        if self.keys().is_some() {
            self.change_keys(|keys| keys.truncate(ndx)); // Throws
        }
    }

    /// Where the child is that a key belongs to, and the key relative to its offset. It reads only the node, which must be one of
    /// this kind: a lookup is much faster without an accessor for each node on its way.
    pub(super) fn step_down(node: NodeView<'_>, key: u64) -> Option<(NodeRef, u64)> {
        let (ndx, offset) = match node.child(KEYS) {
            Some(keys) => {
                let keys = keys.unsigned_elements();
                let ndx = keys.upper_bound(key).checked_sub(1)?;
                (ndx, keys.get(ndx))
            }
            None => {
                let depth = node.elements().get(DEPTH) as i32 >> 1;
                let shift = depth.wrapping_mul(SHIFT_PER_LEVEL) as u32;
                let ndx = (key.wrapping_shr(shift) as usize).min(node.header.size() - FIRST_CHILD - 1);
                (ndx, (ndx as u64).wrapping_shl(shift))
            }
        };
        Some((node.child_at(ndx + FIRST_CHILD), key.wrapping_sub(offset)))
    }

    /// `get(ndx, state)`: as [`Node::get`].
    pub(super) fn get(&self, mut ndx: usize, state: &mut State) -> i64 {
        for child_ndx in 0..self.len() {
            let child_len = self.child_tree_len(child_ndx);
            if ndx < child_len {
                let offset = self.child_offset(child_ndx).wrapping_add(self.offset());
                return self.read_child(child_ndx, offset).get(ndx, state);
            }
            ndx -= child_len;
        }
        NULL_KEY
    }

    /// `get_ndx(key, ndx)`: as [`Node::get_ndx`].
    pub(super) fn get_ndx(&self, key: u64, ndx: usize) -> usize {
        let Some(child) = self.find_child(key) else { return usize::MAX };
        let ndx = (0..child.ndx).fold(ndx, |ndx, before| ndx.wrapping_add(self.child_tree_len(before)));
        self.read_child(child.ndx, child.offset.wrapping_add(self.offset())).get_ndx(child.key, ndx)
    }

    /// `adjust_keys(adj)`: adds `adj` to all keys below this node.
    fn adjust_keys(&self, adj: i64) {
        self.change_general_keys(|keys| keys.adjust_from(0, adj)); // Throws
        self.adjust_first_child(adj); // Throws
    }

    /// `adjust_keys_first_child(adj)`: the first child must start at 0, so its keys change instead.
    fn adjust_first_child(&self, adj: i64) {
        match &*self.child(0, 0) {
            Node::Inner(child) => child.adjust_keys(adj), // Throws
            Node::Leaf(child) => {
                child.ensure_general_form(); // Throws
                child.change_keys(|keys| keys.adjust_from(0, adj)); // Throws
            }
        }
        self.change_keys(|keys| keys.set(0, 0)); // Throws
    }

    /// `erase(key, state)`: as [`Node::erase`].
    pub(super) fn erase(&self, key: u64, state: &mut CascadeState) -> usize {
        let child = self.expect_child(key); // Throws
        let node = self.found_child(&child);
        let len = node.erase(child.key, state); // Throws
        self.set_tree_len(self.tree_len().wrapping_sub(1)); // Throws
        if len == 0 {
            node.array.destroy_deep();
            self.remove_child(child.ndx); // Throws
            let first_key = self.keys().filter(|keys| keys.len() > 0).map(|keys| keys.get(0));
            if let (0, Some(first_key)) = (child.ndx, first_key) {
                self.adjust_first_child(first_key as i64); // Throws
            }
        } else if len < MAX_LEN / 2 && child.ndx + 1 < self.len() {
            self.merge_next(&node, len, &child); // Throws
        }
        self.len()
    }

    /// Moves what the sibling after `node` has to `node`, if there is room.
    fn merge_next(&self, node: &Node, len: usize, child: &Found) {
        let sibling_ndx = child.ndx + 1;
        let sibling = self.child(sibling_ndx, child.offset);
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
        sibling.array.destroy_deep();
        self.remove_child(sibling_ndx); // Throws
    }

    /// `nullify_incoming_links(key, state)`
    pub(super) fn nullify_incoming_links(&self, key: u64) {
        let child = self.expect_child(key); // Throws
        self.found_child(&child).nullify_incoming_links(child.key) // Throws
    }

    /// `get_leaf(key, state)`: the cluster with the first object that has this key or a greater one, and its index there.
    /// The keys here are relative to `key_offset`.
    pub(super) fn get_leaf(&self, key: u64, key_offset: u64) -> Option<(Cluster, usize)> {
        let first = match self.keys() {
            Some(keys) => keys.upper_bound(key).saturating_sub(1),
            None => self.compact_child(key),
        };
        (first..self.len()).find_map(|ndx| {
            let offset = self.child_offset(ndx);
            let key = key.saturating_sub(offset);
            let key_offset = key_offset.wrapping_add(offset);
            match Node::at(self.owner(), key_offset, self.child_mem(ndx)) {
                Node::Inner(child) => child.get_leaf(key, key_offset),
                Node::Leaf(leaf) => {
                    let ndx = leaf.lower_bound_key(key);
                    (ndx < leaf.len()).then_some((leaf, ndx))
                }
            }
        })
    }

    /// `traverse(func, key_offset)`: calls `visit` for each cluster, which it does not change, until it
    /// says to stop. Returns whether it did.
    pub(super) fn traverse(&self, visit: &mut dyn FnMut(&Cluster) -> Step, key_offset: i64) -> bool {
        for ndx in 0..self.len() {
            let offset = self.child_offset(ndx).wrapping_add_signed(key_offset);
            let stop = match &*self.read_child(ndx, offset) {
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
            match &*self.child(ndx, offset) {
                Node::Leaf(cluster) => visit(cluster),                     // Throws
                Node::Inner(child) => child.update(visit, offset as i64), // Throws
            }
        }
    }

    // --- Columns --------------------------------------------------------------------

    /// `insert_column(col)`
    pub(super) fn insert_column(&self, col_key: i64) {
        (0..self.len()).for_each(|ndx| self.child(ndx, 0).insert_column(col_key)) // Throws
    }

    /// `remove_column(col)`
    pub(super) fn remove_column(&self, col_key: i64) {
        (0..self.len()).for_each(|ndx| self.child(ndx, 0).remove_column(col_key)) // Throws
    }
}
