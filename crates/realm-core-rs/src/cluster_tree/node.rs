//! The nodes of a [`ClusterTree`](super::ClusterTree). A node is a cluster or has other nodes below it.

use core::marker::PhantomData;
use core::ops::Deref;

use super::inner::Inner;
use super::FieldValue;
use crate::array::{MemRef, Place};
use crate::cluster::{Cluster, ClusterNode, Owner};
use crate::format::Header;
use crate::libstdcxx::StdVec;
use crate::obj::{CascadeState, State};

/// The accessor of a node.
pub(crate) enum Node {
    Leaf(Cluster),
    Inner(Inner),
}

/// Calls a method that both classes have.
macro_rules! dispatch {
    ($node:expr, $method:ident($($arg:expr),*)) => {
        match $node {
            Node::Leaf(leaf) => leaf.$method($($arg),*),
            Node::Inner(inner) => inner.$method($($arg),*),
        }
    };
}

/// The accessors of both classes start with this.
impl Deref for Node {
    type Target = ClusterNode;
    fn deref(&self) -> &ClusterNode {
        match self {
            Node::Leaf(leaf) => leaf,
            Node::Inner(inner) => inner,
        }
    }
}

impl Node {
    /// An accessor without a parent for the node at `mem`.
    ///
    /// # Safety
    /// `mem` must be a node of a tree of this owner.
    pub(super) unsafe fn at(owner: Owner, offset: u64, mem: MemRef) -> Self {
        // SAFETY: same contract. The accessor is of the class for the node.
        unsafe {
            if (*mem.addr.cast::<Header>()).is_inner_bptree_node() {
                Node::Inner(Inner::at(owner, offset, mem))
            } else {
                Node::Leaf(Cluster::at(owner, offset, mem))
            }
        }
    }

    /// An accessor for the node whose ref is in `place`, which must be one for a node of a tree of this owner.
    pub(super) fn at_place(owner: Owner, offset: u64, place: Place) -> Self {
        // SAFETY: what is in the place is the ref of a node of this kind.
        let node = unsafe { Self::at(owner, offset, owner.alloc().node(place.child_ref())) };
        node.array.set_parent(place);
        node
    }

    /// `update_from_parent()`: attaches the accessor to the node that the parent has now, which must be of this class.
    pub(super) fn update_from_parent(&self) {
        dispatch!(self, update_from_parent())
    }

    /// `node_size()`: the number of objects in a leaf, or of nodes directly below an inner node.
    pub(super) fn len(&self) -> usize {
        dispatch!(self, len())
    }

    /// `get_tree_size()`: the number of objects.
    pub(super) fn tree_len(&self) -> usize {
        match self {
            Node::Leaf(leaf) => leaf.len(),
            Node::Inner(inner) => inner.tree_len(),
        }
    }

    /// `get_sub_tree_depth()`: the number of levels below this one.
    pub(super) fn depth(&self) -> i32 {
        match self {
            Node::Leaf(_) => 0,
            Node::Inner(inner) => inner.depth(),
        }
    }

    /// `ensure_general_form()`
    pub(super) fn ensure_general_form(&self) {
        dispatch!(self, ensure_general_form()) // Throws
    }

    /// `insert_column(col)`
    pub(super) fn insert_column(&self, col_key: i64) {
        dispatch!(self, insert_column(col_key)) // Throws
    }

    /// `remove_column(col)`
    pub(super) fn remove_column(&self, col_key: i64) {
        dispatch!(self, remove_column(col_key)) // Throws
    }

    /// `insert(key, values, state)`: adds an object. Returns the ref of a new node to insert after this
    /// one if it was full, and else 0.
    pub(super) fn insert(&self, key: u64, values: &StdVec<FieldValue>, state: &mut State) -> usize {
        dispatch!(self, insert(key, values, state)) // Throws
    }

    /// `try_get(key, state)`: finds an object by its key.
    pub(crate) fn try_get(&self, key: u64, state: &mut State) -> bool {
        dispatch!(self, try_get(key, state))
    }

    /// `get(ndx, state)`: finds an object by its index, and returns its key.
    pub(super) fn get(&self, ndx: usize, state: &mut State) -> i64 {
        dispatch!(self, get(ndx, state))
    }

    /// `get_ndx(key, ndx)`: the index of an object, or [`usize::MAX`]. That of the first one here is `ndx`.
    pub(super) fn get_ndx(&self, key: u64, ndx: usize) -> usize {
        dispatch!(self, get_ndx(key, ndx))
    }

    /// `erase(key, state)`: removes an object. Returns the new [`len`](Self::len).
    pub(super) fn erase(&self, key: u64, state: &mut CascadeState) -> usize {
        dispatch!(self, erase(key, state)) // Throws
    }

    /// `nullify_incoming_links(key, state)`
    pub(super) fn nullify_incoming_links(&self, key: u64) {
        dispatch!(self, nullify_incoming_links(key)) // Throws
    }

    /// `move(ndx, new_node, key_adj)`: moves what is at `ndx` and after it to the end of a node of the same
    /// class, and subtracts `key_adj` from the keys. Both must be in the general form.
    pub(super) fn move_to(&self, ndx: usize, new_node: &Node, key_adj: i64) {
        match (self, new_node) {
            (Node::Leaf(from), Node::Leaf(to)) => from.move_to(ndx, to, key_adj), // Throws
            (Node::Inner(from), Node::Inner(to)) => from.move_to(ndx, to, key_adj), // Throws
            _ => panic!("the nodes are at different levels"),
        }
    }
}

/// The accessor of a node that has its ref in another one.
pub(super) struct Child<'a>(Node, PhantomData<&'a Inner>);

impl<'a> Child<'a> {
    /// `node` must have its place in `_parent`, or none.
    pub(super) fn new(_parent: &'a Inner, node: Node) -> Self {
        Child(node, PhantomData)
    }
}

impl Deref for Child<'_> {
    type Target = Node;
    fn deref(&self) -> &Node {
        &self.0
    }
}
