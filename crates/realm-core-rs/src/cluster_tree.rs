//! Port of `realm/cluster_tree.cpp`: `ClusterNodeInner` (the inner B+-tree node
//! of an object cluster tree, a class private to that file), `ClusterTree`
//! (the per-table tree accessor) and `ClusterTree::Iterator`.
//!
//! ## Format decisions made here
//!
//! - An inner node is an `InnerBptreeNode` array: `[keys ref or 0, depth (tagged),
//!   subtree size (tagged), child refs...]`. It is created with three slots
//!   (`create(depth)`): `0`, `depth << 1 | 1`, `1`.
//! - Compact form: while every child `i` starts at key `i << shift`
//!   (`shift = depth * 8`), the key array is absent. `add`/`insert` switch to
//!   general form only when a split key breaks that rule. The general-form key
//!   array is an `ArrayUnsigned` created with `ubound = (size - 1) << shift`,
//!   which fixes its first width.
//! - A full node (256 children) splits: if the new child goes last it starts the
//!   new sibling alone; otherwise every child after it moves to the sibling,
//!   which is in general form.
//! - Erase merges a child with its right sibling when the child has fewer than
//!   128 entries and both together fewer than 192; a child that becomes empty is
//!   destroyed, and the first child's key offset is kept at 0 by pushing it
//!   down (`adjust_keys_first_child`). A root with one child is replaced by it.
//!
//! ## Files
//!
//! `node.rs` has the two classes of nodes as an enum. `inner.rs` is `ClusterNodeInner`, and `iterator.rs` is
//! `ClusterTree::Iterator`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod inner;
pub(crate) mod iterator;
mod links;
pub(crate) mod node;

use core::cell::{Cell, UnsafeCell};

use inner::Inner;
use iterator::TreeIterator;
use node::Node;

use crate::array::{ArrayCell, MemRef, NodeView, Place};
use crate::cluster::{Cluster, Owner};
use crate::error_codes::code;
use crate::obj::{key_unresolved, CascadeState, Obj, State, NULL_KEY};
use crate::table::index::{clear_indexes, erase_from_search_indexes, update_indexes};
use crate::table::objects::{free_local_id_after_hash_collision, get_name};
use crate::table::Table;
use crate::throw::{throw, throw_format, Class};
use crate::types::{Mixed, Printable, TableRef};

/// `ClusterTree`: the objects of a table, or its tombstones.
///
/// Objects in it can change while a shared reference exists, so what changes is in cells.
pub struct ClusterTree {
    owner: Cell<Owner>,
    top_position: usize,
    /// `None` if the tree is not attached. The accessor stays at its address until the tree gets another one.
    root: UnsafeCell<Option<Box<Node>>>,
    size: Cell<usize>,
}

/// `FieldValue`: a column, its value, and whether that is the default.
#[derive(Clone, Copy)]
pub struct FieldValue<'a> {
    pub(crate) col_key: i64,
    pub(crate) value: Mixed<'a>,
    pub(crate) is_default: bool,
}

/// Whether a traversal goes on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Next = 0,
    Stop = 1,
}

impl ClusterTree {
    /// `ClusterTree(owner, alloc, top_position)`: not attached.
    pub(crate) fn new(owner: Owner, top_position: usize) -> Self {
        ClusterTree { owner: Cell::new(owner), top_position, root: UnsafeCell::new(None), size: Cell::new(0) }
    }

    /// Says which table this is the tree of. It must not be attached yet.
    pub(crate) fn set_table(&self, table: &'static Table) {
        self.owner.set(Owner::new(table));
    }

    /// The slot of the ref in the parent.
    pub(crate) fn top_position(&self) -> usize {
        self.top_position
    }

    pub(crate) fn owner(&self) -> Owner {
        self.owner.get()
    }

    /// `*get_owning_table()`
    pub(crate) fn table(&self) -> &'static Table {
        self.owner().table().expect("the tree is that of a table")
    }

    /// `get_table_ref()`
    pub(crate) fn table_ref(&self) -> TableRef {
        self.table().own_ref()
    }

    /// The number of objects.
    pub(crate) fn len(&self) -> usize {
        self.size.get()
    }

    /// `is_valid`: whether there is an object with this key.
    pub(crate) fn contains(&self, key: i64) -> bool {
        self.len() != 0 && self.locate(key).is_some()
    }

    /// `get(ObjKey)`. Throws if there is no such object.
    pub(crate) fn get(&self, key: i64) -> Obj {
        let Some(object) = self.find(key) else {
            let args = [Printable::int(key), Printable::bytes(get_name(self.table()))];
            throw_format(Class::KeyNotFound, code::KeyNotFound, c"No object with key '%1' in '%2'", &args)
        };
        object
    }

    /// The value that an object has in a column. Throws if there is no such object or column.
    pub(crate) fn value(&self, key: i64, col: i64) -> Mixed<'_> {
        let object = self.get(key); // Throws
        // SAFETY: the data is in the file, where it stays while the tree does not change.
        unsafe { object.value(col).outliving() } // Throws
    }

    /// `try_get(ObjKey)`: where the object is.
    pub(crate) fn state(&self, key: i64) -> Option<State> {
        (key != NULL_KEY).then(|| self.locate(key)).flatten()
    }

    fn locate(&self, key: i64) -> Option<State> {
        let root = &self.root().array;
        let (alloc, mut mem, mut key) = (root.allocator(), root.mem(), key as u64);
        loop {
            // SAFETY: the node is one of the tree, which does not change here.
            let node = unsafe { NodeView::at(mem, alloc) };
            if !node.header.is_inner_bptree_node() {
                return Cluster::find_in(node, key).map(|index| State { split_key: 0, mem, index });
            }
            let (child, key_in_child) = Inner::step_down(node, key)?;
            (mem, key) = (alloc.node(child), key_in_child);
        }
    }

    /// `get(size_t ndx, ObjKey&)`: the key of an object, and where it is. Throws if there are not that
    /// many.
    pub(crate) fn state_at(&self, ndx: usize) -> (i64, State) {
        if ndx >= self.len() {
            throw(Class::Exception, code::InvalidatedObject, b"Object was deleted");
        }
        let mut state = State::new();
        let key = self.root().get(ndx, &mut state);
        (key, state)
    }

    /// `get(size_t ndx)`: the object with this index. Throws if there are not that many.
    pub(crate) fn get_at(&self, ndx: usize) -> Obj {
        let (key, state) = self.state_at(ndx); // Throws
        Obj::new(self.table_ref(), state.mem(), key, state.index) // Throws
    }

    /// `get_ndx(ObjKey)`: the index of the object with this key.
    pub(crate) fn index_of(&self, key: i64) -> Option<usize> {
        let ndx = self.root().get_ndx(key as u64, 0);
        (ndx != usize::MAX).then_some(ndx)
    }

    /// `try_get_obj(ObjKey)`
    pub(crate) fn find(&self, key: i64) -> Option<Obj> {
        let state = self.state(key)?;
        Some(Obj::new(self.table_ref(), state.mem(), key, state.index))
    }

    // --- The root -----------------------------------------------------------------

    fn root_or_none(&self) -> Option<&Node> {
        // SAFETY: only `set_root` replaces the root, and nothing uses the old one after that.
        unsafe { &*self.root.get() }.as_deref()
    }

    fn root(&self) -> &Node {
        self.root_or_none().expect("the tree is attached")
    }

    /// `m_root = std::move(root)`: deletes the old one, which must not be used after this.
    fn set_root(&self, root: Option<Node>) {
        // SAFETY: as in `root_or_none`.
        unsafe { *self.root.get() = root.map(Box::new) };
    }

    /// `replace_root(new_root)`: the new root takes the place of the old one in the parent.
    fn replace_root(&self, new_root: Node) {
        new_root.array.set_parent(self.root().array.parent());
        new_root.array.update_parent(); // Throws
        self.set_root(Some(new_root));
    }

    /// `init_from_parent()`: attaches the tree to the ref in the top array of its table. Returns whether
    /// there is one.
    pub(crate) fn init_from_parent(&self) -> bool {
        // SAFETY: the top array has 0 or the ref of the tree in its slot.
        unsafe { self.init_from(self.table().top.place(self.top_position())) } // Throws
    }

    /// Attaches the tree to the ref in `place`, which is one for such a tree. Returns whether there is one.
    pub(crate) fn init_from(&self, place: Place) -> bool {
        let root = (place.child().is_some()).then(|| Node::at_place(self.owner(), 0, place)); // Throws
        self.size.set(root.as_ref().map_or(0, Node::tree_len));
        self.set_root(root);
        self.root_or_none().is_some()
    }

    /// `update_from_parent()`: the same for a tree that is attached.
    pub(crate) fn update_from_parent(&self) {
        self.root().update_from_parent();
        self.size.set(self.root().tree_len());
    }

    /// After a change of the objects, or of where they are.
    fn bump_versions(&self) {
        self.table().bump_content_version();
        self.table().bump_storage_version();
    }

    // --- Objects ------------------------------------------------------------------

    /// `get_fields_accessor(fallback, mem)`: the array of the cluster at `mem`. That is the root if it
    /// is the only cluster, and else `fallback`, attached to `mem`.
    pub(crate) fn fields_accessor<'a>(&'a self, fallback: &'a ArrayCell, mem: MemRef) -> &'a ArrayCell {
        if let Node::Leaf(root) = self.root() {
            return &root.array;
        }
        fallback.init_from_mem(mem);
        fallback
    }

    /// `update_ref_in_parent(ObjKey, ref)`: after the cluster of the object, which is not the root, got this ref.
    pub(crate) fn update_ref_in_parent(&self, key: i64, r#ref: usize) {
        let Node::Inner(root) = self.root() else { unreachable!("the root has a parent of its own") };
        root.update_ref_in_parent(key as u64, r#ref) // Throws
    }

    /// `insert_fast(ObjKey, const FieldValues&, State&)`: adds an object to the tree alone.
    pub(crate) fn insert_fast(&self, key: i64, values: &[FieldValue], state: &mut State) {
        let root = self.root();
        let sibling_ref = root.insert(key as u64, values, state); // Throws
        if sibling_ref != 0 {
            let new_root = Inner::create(self.owner(), root.depth() + 1); // Throws
            new_root.push(root.array.node_ref(), 0); // Throws
            new_root.push(sibling_ref, state.split_key as u64); // Throws
            new_root.update_tree_len(); // Throws
            self.replace_root(Node::Inner(new_root)); // Throws
        }
        self.size.set(self.len() + 1);
    }

    /// `insert(ObjKey, const FieldValues&)`. The values are sorted by the index of their column.
    pub(crate) fn insert(&self, key: i64, values: &[FieldValue]) -> Obj {
        let table = self.table();
        let mut state = State::new();
        self.insert_fast(key, values, &mut state); // Throws
        update_indexes(table, key, values); // Throws
        self.bump_versions();
        if let Some(repl) = table.repl() {
            for value in values.iter().filter(|value| value.col_key != table.primary_key_col()) {
                repl.set(table, value.col_key, key, value.value, value.is_default) // Throws
            }
        }
        Obj::new(self.table_ref(), state.mem(), key, state.index) // Throws
    }

    /// `erase(ObjKey, CascadeState&)`
    pub(crate) fn erase(&self, key: i64, state: &mut CascadeState) {
        let table = self.table();
        if !key_unresolved(key) {
            if let Some(repl) = table.repl() {
                repl.remove_object(table, key); // Throws
            }
        }
        free_local_id_after_hash_collision(table, key); // Throws
        erase_from_search_indexes(table, key); // Throws
        let mut root_len = self.root().erase(key as u64, state); // Throws
        self.bump_versions();
        self.size.set(self.len().wrapping_sub(1));
        // A root with one child is replaced by it.
        while let Node::Inner(root) = self.root() {
            if root_len != 1 {
                break;
            }
            let new_root = root.take_first_child(); // Throws
            root.array.destroy_deep(); // it has no children any more
            self.replace_root(new_root); // Throws
            root_len = self.root().len();
        }
    }

    /// `clear(CascadeState&)`
    pub(crate) fn clear(&self, state: &mut CascadeState) {
        let table = self.table();
        clear_indexes(table); // Throws
        if state.has_group {
            links::remove_all_links(self, state); // Throws
        }
        if let Some(repl) = table.repl() {
            self.traverse(|cluster| {
                for ndx in 0..cluster.len() {
                    repl.remove_object(table, cluster.key(ndx)); // Throws
                }
                Step::Next
            }); // Throws
        }
        self.root().array.destroy_deep();
        self.replace_root(Node::Leaf(Cluster::create(self.owner()))); // Throws
        self.bump_versions();
        self.size.set(0);
    }

    /// `nullify_incoming_links(ObjKey, CascadeState&)`
    pub(crate) fn nullify_incoming_links(&self, key: i64) {
        self.root().nullify_incoming_links(key as u64) // Throws
    }

    /// `get_leaf(ObjKey, IteratorState&)`: an accessor for the cluster with the first object that has this key or a greater one,
    /// and its index there.
    fn get_leaf(&self, key: i64) -> Option<(Cluster, usize)> {
        match self.root() {
            Node::Leaf(root) => {
                let ndx = root.lower_bound_key(key as u64);
                (ndx < root.len()).then(|| (Cluster::at(self.owner(), 0, root.array.mem()), ndx))
            }
            Node::Inner(root) => root.get_leaf(key as u64, 0),
        }
    }

    // --- Columns ------------------------------------------------------------------

    /// `insert_column(ColKey)`: gives every cluster an array for the column.
    pub(crate) fn insert_column(&self, col_key: i64) {
        self.root().insert_column(col_key) // Throws
    }

    /// `remove_column(ColKey)`
    pub(crate) fn remove_column(&self, col_key: i64) {
        self.root().remove_column(col_key) // Throws
    }

    // --- All clusters -------------------------------------------------------------

    /// `traverse(func)`: calls `visit` for each cluster, until it says to stop. Returns whether it did.
    pub(crate) fn traverse(&self, mut visit: impl FnMut(&Cluster) -> Step) -> bool {
        match self.root() {
            Node::Leaf(root) => visit(root) == Step::Stop,      // Throws
            Node::Inner(root) => root.traverse(&mut visit, 0), // Throws
        }
    }

    /// `update(func)`: calls `visit` for each cluster, which it can change.
    pub(crate) fn update(&self, mut visit: impl FnMut(&Cluster)) {
        match self.root() {
            Node::Leaf(root) => visit(root),                  // Throws
            Node::Inner(root) => root.update(&mut visit, 0), // Throws
        }
    }

    /// `for (auto& obj : tree)`: `visit` can change the objects, and end the loop. Throws if it
    /// removes the current one.
    pub(crate) fn for_each_object(&self, mut visit: impl FnMut(&Obj) -> Step) {
        let mut it = TreeIterator::new(self, 0); // Throws
        while it.key() != NULL_KEY && visit(it.object(self)) == Step::Next {
            it.advance(self); // Throws
        }
    }
}
