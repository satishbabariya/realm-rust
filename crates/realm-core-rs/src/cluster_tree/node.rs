//! The nodes of a [`ClusterTree`]: which class an accessor has, and where one is constructed.

use core::mem::{ManuallyDrop, MaybeUninit};
use core::ptr::NonNull;

use super::inner::Inner;
use super::ClusterTree;
use crate::abi::array::{header_at, MemRef};
use crate::cluster::{
    cluster_dump_objects, cluster_ensure_writeable, cluster_erase, cluster_get, cluster_get_last_key_value,
    cluster_get_ndx, cluster_insert, cluster_insert_column, cluster_move, cluster_nb_columns,
    cluster_nullify_incoming_links, cluster_remove_column, cluster_try_get, cluster_update_from_parent,
    cluster_update_ref_in_parent, Cluster, ClusterNode,
};
use crate::cxx::{operator_delete, operator_new};
use crate::libstdcxx::{StdString, StdVec};
use crate::obj::{CascadeState, State};

use super::FieldValue;

/// A `ClusterNode` as an accessor of its class. The methods are the virtual functions of C++.
#[derive(Clone, Copy)]
pub(crate) enum Node<'a> {
    Leaf(&'a Cluster),
    Inner(&'a Inner),
}

/// Calls a function of the class of a node.
macro_rules! dispatch {
    ($node:expr, $leaf:path, $inner:path $(, $arg:expr)*) => {
        match $node {
            Node::Leaf(leaf) => $leaf(leaf $(, $arg)*),
            Node::Inner(inner) => $inner(inner $(, $arg)*),
        }
    };
}

/// Whether the node at `mem` has other nodes below it.
///
/// # Safety
/// `mem` must be a node.
pub(super) unsafe fn is_inner(mem: MemRef) -> bool {
    // SAFETY: same contract.
    unsafe { header_at(mem.addr) }.is_inner_bptree_node()
}

impl<'a> Node<'a> {
    pub(crate) fn of(node: &'a ClusterNode) -> Self {
        // SAFETY: these are the only two classes of nodes.
        unsafe {
            if node.is_leaf() {
                Node::Leaf(Cluster::from_ptr(node.as_ptr()))
            } else {
                Node::Inner(Inner::from_ptr(node.as_ptr()))
            }
        }
    }

    pub(crate) fn base(self) -> &'a ClusterNode {
        match self {
            Node::Leaf(leaf) => leaf,
            Node::Inner(inner) => inner,
        }
    }

    pub(super) fn is_leaf(self) -> bool {
        matches!(self, Node::Leaf(_))
    }

    /// `init(mem)`: attaches the accessor.
    ///
    /// # Safety
    /// `mem` must be a node of the tree, and of this class.
    pub(super) unsafe fn init(self, mem: MemRef) {
        // SAFETY: same contract.
        unsafe { dispatch!(self, Cluster::init, Inner::init, mem) }
    }

    /// `update_from_parent()`: attaches the accessor to the node that the parent has now.
    ///
    /// # Safety
    /// There must be a parent, which has a node of this class.
    pub(super) unsafe fn update_from_parent(self) {
        // SAFETY: same contract.
        unsafe { dispatch!(self, cluster_update_from_parent, Inner::update_from_parent) }
    }

    /// `node_size()`: the number of objects in a leaf, or of nodes directly below an inner node.
    pub(super) fn len(self) -> usize {
        dispatch!(self, Cluster::len, Inner::len)
    }

    /// `get_tree_size()`: the number of objects.
    pub(super) fn tree_len(self) -> usize {
        dispatch!(self, Cluster::len, Inner::tree_len)
    }

    /// `get_sub_tree_depth()`: the number of levels below this one.
    pub(super) fn depth(self) -> i32 {
        match self {
            Node::Leaf(_) => 0,
            Node::Inner(inner) => inner.depth(),
        }
    }

    /// `get_last_key_value()`
    pub(super) fn last_key_value(self) -> i64 {
        dispatch!(self, cluster_get_last_key_value, Inner::last_key_value)
    }

    /// `nb_columns()`
    pub(super) fn column_count(self) -> usize {
        dispatch!(self, cluster_nb_columns, Inner::column_count)
    }

    /// `ensure_general_form()`
    pub(super) fn ensure_general_form(self) {
        dispatch!(self, Cluster::ensure_general_form, Inner::ensure_general_form) // Throws
    }

    /// `ensure_writeable(key)`
    pub(super) fn ensure_writeable(self, key: u64) -> MemRef {
        dispatch!(self, cluster_ensure_writeable, Inner::ensure_writeable, key) // Throws
    }

    /// `update_ref_in_parent(key, ref)`, which only an inner node has.
    ///
    /// # Safety
    /// `ref` must be that of the cluster for the key.
    pub(super) unsafe fn update_ref_in_parent(self, key: u64, r#ref: usize) {
        match self {
            Node::Leaf(leaf) => cluster_update_ref_in_parent(leaf, key, r#ref),
            // SAFETY: same contract.
            Node::Inner(inner) => unsafe { inner.update_ref_in_parent(key, r#ref) }, // Throws
        }
    }

    /// `insert_column(col)`
    pub(super) fn insert_column(self, col_key: i64) {
        dispatch!(self, cluster_insert_column, Inner::insert_column, col_key) // Throws
    }

    /// `remove_column(col)`
    pub(super) fn remove_column(self, col_key: i64) {
        dispatch!(self, cluster_remove_column, Inner::remove_column, col_key) // Throws
    }

    /// `insert(key, values, state)`: adds an object. Returns the ref of a new node to insert after this
    /// one if it was full, and else 0.
    pub(super) fn insert(self, key: u64, values: &StdVec<FieldValue>, state: &mut State) -> usize {
        dispatch!(self, cluster_insert, Inner::insert, key, values, state) // Throws
    }

    /// `try_get(key, state)`: finds an object by its key.
    pub(crate) fn try_get(self, key: u64, state: &mut State) -> bool {
        dispatch!(self, cluster_try_get, Inner::try_get, key, state)
    }

    /// `get(ndx, state)`: finds an object by its index, and returns its key.
    pub(super) fn get(self, ndx: usize, state: &mut State) -> i64 {
        dispatch!(self, cluster_get, Inner::get, ndx, state)
    }

    /// `get_ndx(key, ndx)`: the index of an object, or [`usize::MAX`]. That of the first one here is `ndx`.
    pub(super) fn get_ndx(self, key: u64, ndx: usize) -> usize {
        dispatch!(self, cluster_get_ndx, Inner::get_ndx, key, ndx)
    }

    /// `erase(key, state)`: removes an object. Returns the new [`len`](Self::len).
    pub(super) fn erase(self, key: u64, state: &mut CascadeState) -> usize {
        dispatch!(self, cluster_erase, Inner::erase, key, state) // Throws
    }

    /// `nullify_incoming_links(key, state)`
    pub(super) fn nullify_incoming_links(self, key: u64, state: &mut CascadeState) {
        dispatch!(self, cluster_nullify_incoming_links, Inner::nullify_incoming_links, key, state) // Throws
    }

    /// `move(ndx, new_node, key_adj)`: moves what is at `ndx` and after it to the end of a node of the same
    /// class, and subtracts `key_adj` from the keys. Both must be in the general form.
    pub(super) fn move_to(self, ndx: usize, new_node: Node<'_>, key_adj: i64) {
        match (self, new_node) {
            (Node::Leaf(from), Node::Leaf(to)) => cluster_move(from, ndx, to, key_adj), // Throws
            (Node::Inner(from), Node::Inner(to)) => from.move_to(ndx, to, key_adj),     // Throws
            _ => panic!("the nodes are at different levels"),
        }
    }

    /// `dump_objects(key_offset, lead)`
    pub(super) fn dump_objects(self, key_offset: i64, lead: &StdString) {
        dispatch!(self, cluster_dump_objects, Inner::dump_objects, key_offset, lead) // Throws
    }
}

/// Storage for one accessor on the stack. The destructors of both classes do nothing.
pub(crate) struct NodeBuf(MaybeUninit<Inner>);
const _: () = assert!(size_of::<Cluster>() <= size_of::<Inner>() && align_of::<Cluster>() <= align_of::<Inner>());

impl NodeBuf {
    pub(crate) fn new() -> Self {
        NodeBuf(MaybeUninit::uninit())
    }

    /// `Cluster cluster(offset, alloc, tree);`, which is not attached.
    pub(crate) fn cluster<'b>(&'b mut self, tree: &'b ClusterTree, offset: u64) -> &'b Cluster {
        let this: *mut Cluster = self.0.as_mut_ptr().cast();
        // SAFETY: there is room for a cluster, which stays in place while it is borrowed.
        unsafe {
            Cluster::construct(this, offset, tree);
            &*this
        }
    }

    /// `ClusterNodeInner node(alloc, tree);`, which is not attached.
    pub(super) fn inner<'b>(&'b mut self, tree: &'b ClusterTree) -> &'b Inner {
        let this = self.0.as_mut_ptr();
        // SAFETY: as in `cluster`.
        unsafe {
            Inner::construct(this, tree);
            &*this
        }
    }

    /// An accessor for the node at `mem`, without a parent.
    ///
    /// # Safety
    /// `mem` must be a node of the tree.
    pub(super) unsafe fn attach<'b>(&'b mut self, tree: &'b ClusterTree, offset: u64, mem: MemRef) -> Node<'b> {
        // SAFETY: same contract. The accessor is of the class for the node.
        unsafe {
            let node = if is_inner(mem) {
                let inner = self.inner(tree);
                inner.set_offset(offset);
                Node::Inner(inner)
            } else {
                Node::Leaf(self.cluster(tree, offset))
            };
            node.init(mem);
            node
        }
    }
}

/// `std::unique_ptr<ClusterNode>` that is not null. `Option<NodeBox>` is any such pointer.
#[repr(transparent)]
pub(crate) struct NodeBox(NonNull<ClusterNode>);
const _: () = assert!(size_of::<Option<NodeBox>>() == size_of::<*mut u8>());

impl NodeBox {
    /// `std::make_unique<Cluster>(0, alloc, tree)`
    pub(super) fn new_leaf(tree: &ClusterTree) -> Self {
        // SAFETY: the storage has the size of a cluster. The tree owns its nodes, so it outlives them.
        unsafe {
            let this = operator_new(size_of::<Cluster>()).cast::<Cluster>(); // Throws
            Cluster::construct(this, 0, tree);
            NodeBox(NonNull::new_unchecked(this.cast()))
        }
    }

    /// `std::make_unique<ClusterNodeInner>(alloc, tree)`
    pub(super) fn new_inner(tree: &ClusterTree) -> Self {
        // SAFETY: as in `new_leaf`.
        unsafe {
            let this = operator_new(size_of::<Inner>()).cast::<Inner>(); // Throws
            Inner::construct(this, tree);
            NodeBox(NonNull::new_unchecked(this.cast()))
        }
    }

    /// # Safety
    /// `node` must be from [`Self::into_raw`], and is not used again.
    pub(super) unsafe fn from_raw(node: NonNull<ClusterNode>) -> Self {
        NodeBox(node)
    }

    /// `release()`
    pub(super) fn into_raw(self) -> NonNull<ClusterNode> {
        ManuallyDrop::new(self).0
    }

    pub(super) fn node(&self) -> Node<'_> {
        // SAFETY: the node is alive.
        Node::of(unsafe { self.0.as_ref() })
    }
}

impl Drop for NodeBox {
    fn drop(&mut self) {
        let size = match self.node() {
            Node::Leaf(_) => size_of::<Cluster>(),
            Node::Inner(_) => size_of::<Inner>(),
        };
        // SAFETY: this owns the node, which was allocated with the size of its class.
        unsafe { operator_delete(self.0.as_ptr().cast(), size) }
    }
}
