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
//! ## Linking
//!
//! cluster_tree.o is the first archive member to emit the `ClusterNodeInner`
//! and `ClusterTree` class objects (vtable, typeinfo, name) and the inline
//! `ClusterNodeInner` virtuals; all are defined here. Everything else it emits
//! weakly (Array/BPlusTree class objects, FunctionRef thunks for its own
//! lambdas, the `shared_ptr<ClusterNode>` control block class) is either
//! emitted by an object the hybrid links anyway (cluster.o, query.o, ...) or is
//! replaced here by Rust code with the same effect. `BPlusTree<Mixed>`'s
//! destructor is reached through collection.rs's weak thunk (collection.o is
//! its first definer).
//!
//! Release build: `REALM_ASSERT` compiles to nothing; `verify()` is empty.
//!
//! ## Files
//!
//! `node.rs` has the two classes of nodes as an enum, which replaces the virtual calls, and the
//! storage of accessors. `inner.rs` is `ClusterNodeInner`, `iterator.rs` is `ClusterTree::Iterator`,
//! `rtti.rs` has the class objects, and `exports.rs` the C++ names of the members of `ClusterTree`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod dump;
mod exports;
mod inner;
pub(crate) mod iterator;
mod links;
pub(crate) mod node;
mod rtti;

use core::cell::Cell;
use core::mem::{offset_of, MaybeUninit};
use core::ptr::NonNull;

use inner::FIRST_CHILD;
use iterator::TreeIterator;
use node::{is_inner, Node, NodeBox};

use crate::abi::array::{translate, vtable_fn, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array_string;
use crate::cluster::leaf::{Kind, LeafBuf};
use crate::cluster::{
    cluster_create, cluster_tree_get, cluster_upgrade_string_to_enum, Cluster, ClusterNode, IteratorState,
};
use crate::cxx::{operator_delete, operator_new};
use crate::error_codes::code;
use crate::libstdcxx::StdVec;
use crate::obj::{key_unresolved, CascadeState, Obj, State, NULL_KEY};
use crate::table::index::{clear_indexes, erase_from_search_indexes, update_indexes};
use crate::table::objects::free_local_id_after_hash_collision;
use crate::table::Table;
use crate::throw::{throw, Class};
use crate::types::{Mixed, StringData, TableRef};

/// A C++ `ClusterTree`: the objects of a table, or its tombstones.
///
/// A reference to one is a promise that it is constructed, that its table is alive, and that it
/// is attached if the table is. Objects in it can change while a shared reference exists, so all
/// of its fields are cells. It must stay in place.
#[repr(C)]
pub struct ClusterTree {
    vptr: Cell<*const u8>,
    alloc: Cell<*mut u8>,
    owner: Cell<*mut Table>,
    top_position: Cell<usize>,
    /// It owns the root. Null if the tree is not attached.
    root: Cell<Option<NonNull<ClusterNode>>>,
    size: Cell<usize>,
}
const _: () = {
    assert!(size_of::<ClusterTree>() == L::ClusterTree_SIZE);
    assert!(offset_of!(ClusterTree, alloc) == 0x08);
    assert!(offset_of!(ClusterTree, owner) == L::ClusterTree_m_owner);
    assert!(offset_of!(ClusterTree, top_position) == L::ClusterTree_m_top_position_for_cluster_tree);
    assert!(offset_of!(ClusterTree, root) == L::ClusterTree_m_root);
    assert!(offset_of!(ClusterTree, size) == L::ClusterTree_m_size);
};

/// `FieldValue`: a column, its value, and whether that is the default.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FieldValue {
    pub(crate) col_key: i64,
    pub(crate) value: Mixed,
    pub(crate) is_default: bool,
}
const _: () = {
    assert!(size_of::<FieldValue>() == 0x28);
    assert!(offset_of!(FieldValue, col_key) == 0);
    assert!(offset_of!(FieldValue, value) == 8);
    assert!(offset_of!(FieldValue, is_default) == 0x20);
};

/// Whether a traversal goes on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Next = 0,
    Stop = 1,
}

/// `util::FunctionRef<R(Cluster*)>`. Having one is a promise that the callback takes this object and a
/// cluster.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FunctionRef<R> {
    object: *mut u8,
    callback: unsafe extern "C-unwind" fn(*mut u8, &Cluster) -> R,
}

impl<R> FunctionRef<R> {
    fn call(self, cluster: &Cluster) -> R {
        // SAFETY: the callback takes these.
        unsafe { (self.callback)(self.object, cluster) } // Throws
    }
}

impl FunctionRef<i32> {
    /// Calls a function that returns an `IteratorControl`.
    fn step(self, cluster: &Cluster) -> Step {
        if self.call(cluster) == Step::Stop as i32 { Step::Stop } else { Step::Next } // Throws
    }
}

/// `parent->get_child_ref(ndx)`
///
/// # Safety
/// `parent` must be an `ArrayParent` with a ref in this slot.
unsafe fn ref_in_parent(parent: *mut u8, ndx: usize) -> usize {
    type GetChildRef = unsafe extern "C" fn(*mut u8, usize) -> usize;
    // SAFETY: same contract. The slot has this signature.
    unsafe { vtable_fn::<GetChildRef>(parent, L::ArrayParent_get_child_ref_VSLOT)(parent, ndx) }
}

/// The storage for a `std::unique_ptr<ClusterNode>` that a function returns.
type ReturnedRoot = MaybeUninit<Option<NodeBox>>;

impl ClusterTree {
    /// `ClusterTree(owner, alloc, top_position)`
    ///
    /// # Safety
    /// `this` must be writable. `alloc` must be a valid allocator. `owner` must be null, or a table with
    /// this allocator. Both must outlive the tree.
    pub(crate) unsafe fn construct(this: *mut Self, owner: *mut Table, alloc: *mut u8, top_position: usize) {
        let tree = ClusterTree {
            vptr: Cell::new(rtti::cluster_tree_vptr()),
            alloc: Cell::new(alloc),
            owner: Cell::new(owner),
            top_position: Cell::new(top_position),
            root: Cell::new(None),
            size: Cell::new(0),
        };
        // SAFETY: same contract.
        unsafe { this.write(tree) }
    }

    /// `~ClusterTree()`
    ///
    /// # Safety
    /// `this` must be a tree that is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe { &*this }.set_root(None)
    }

    /// `std::make_unique<ClusterTree>(owner, alloc, top_position)`. The table is its own allocator.
    ///
    /// # Safety
    /// `owner` must be a table that outlives the tree. The caller then owns the tree.
    pub(crate) unsafe fn new(owner: *mut Table, top_position: usize) -> *mut Self {
        // SAFETY: same contract. The storage has the size of a tree.
        unsafe {
            let this = operator_new(size_of::<Self>()).cast::<Self>(); // Throws
            Self::construct(this, owner, owner.cast(), top_position);
            this
        }
    }

    /// `delete this`
    ///
    /// # Safety
    /// `this` must be from [`Self::new`], and is not used again.
    pub(crate) unsafe fn delete(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            Self::destroy(this);
            operator_delete(this.cast(), size_of::<Self>());
        }
    }

    /// The slot of the ref in the parent.
    pub(crate) fn top_position(&self) -> usize {
        self.top_position.get()
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        (&raw const *self).cast_mut().cast()
    }

    /// # Safety
    /// `this` must be a tree that keeps the promises of [`ClusterTree`] during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    /// `get_owning_table()`
    pub(crate) fn owner(&self) -> Option<&Table> {
        // SAFETY: the table is null or alive.
        unsafe { self.owner.get().as_ref() }
    }

    /// `*get_owning_table()`
    fn table(&self) -> &Table {
        self.owner().expect("the tree is that of a table")
    }

    /// `get_table_ref()`
    pub(crate) fn table_ref(&self) -> TableRef {
        self.table().own_ref()
    }

    /// `get_alloc()`
    pub(crate) fn allocator(&self) -> *const u8 {
        self.alloc.get()
    }

    /// The number of objects.
    pub(crate) fn len(&self) -> usize {
        self.size.get()
    }

    /// `is_valid`: whether there is an object with this key.
    pub(crate) fn contains(&self, key: i64) -> bool {
        self.len() != 0 && self.root().try_get(key as u64, &mut State::new())
    }

    /// `get(ObjKey)`. Throws if there is no such object.
    pub(crate) fn get(&self, key: i64) -> Obj {
        cluster_tree_get(self, key) // Throws
    }

    /// `try_get(ObjKey)`: where the object is.
    pub(crate) fn state(&self, key: i64) -> Option<State> {
        let mut state = State::new();
        (key != NULL_KEY && self.root().try_get(key as u64, &mut state)).then_some(state)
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
        // SAFETY: this is the place of the object.
        unsafe { Obj::new(self.table_ref(), state.mem(), key, state.index) } // Throws
    }

    /// `get_ndx(ObjKey)`: the index of the object with this key.
    pub(crate) fn index_of(&self, key: i64) -> Option<usize> {
        let ndx = self.root().get_ndx(key as u64, 0);
        (ndx != usize::MAX).then_some(ndx)
    }

    /// `try_get_obj(ObjKey)`
    pub(crate) fn find(&self, key: i64) -> Option<Obj> {
        let state = self.state(key)?;
        // SAFETY: the tree is valid, and this is the place of the object.
        Some(unsafe { Obj::new(self.table_ref(), state.mem(), key, state.index) })
    }

    // --- The root -----------------------------------------------------------------

    fn root_or_none(&self) -> Option<Node<'_>> {
        // SAFETY: the tree owns the root, which is alive until the tree gets another one.
        self.root.get().map(|root| Node::of(unsafe { root.as_ref() }))
    }

    fn root(&self) -> Node<'_> {
        self.root_or_none().expect("the tree is attached")
    }

    pub(crate) fn root_node(&self) -> &ClusterNode {
        self.root().base()
    }

    /// `m_root = std::move(root)`: deletes the old one.
    fn set_root(&self, root: Option<NodeBox>) {
        let old = self.root.replace(root.map(NodeBox::into_raw));
        // SAFETY: the tree owned the root.
        drop(old.map(|old| unsafe { NodeBox::from_raw(old) }));
    }

    /// Where the node with a ref is.
    ///
    /// # Safety
    /// `ref` must be that of a node in the allocator of the tree.
    unsafe fn mem_of(&self, r#ref: usize) -> MemRef {
        // SAFETY: same contract.
        MemRef { addr: unsafe { translate(self.allocator(), r#ref) }, r#ref }
    }

    /// Allocates an accessor for a node.
    ///
    /// # Safety
    /// `mem` must be a node of the tree. `parent` must be the `ArrayParent` with its ref in the slot `ndx`.
    unsafe fn new_node_at(&self, mem: MemRef, parent: *mut u8, ndx: usize) -> NodeBox {
        // SAFETY: same contract. The accessor is of the class for the node.
        unsafe {
            let node = if is_inner(mem) { NodeBox::new_inner(self) } else { NodeBox::new_leaf(self) }; // Throws
            node.node().init(mem);
            node.node().base().array.set_parent(parent, ndx);
            node
        }
    }

    /// `get_node(parent, ndx)`: allocates an accessor for a node below the root.
    ///
    /// # Safety
    /// `parent` must be an `ArrayParent` with the ref of a node of the tree in the slot `ndx`.
    unsafe fn new_node(&self, parent: *mut u8, ndx: usize) -> NodeBox {
        // SAFETY: same contract.
        unsafe { self.new_node_at(self.mem_of(ref_in_parent(parent, ndx)), parent, ndx) } // Throws
    }

    /// `create_root_from_parent(parent, ndx)`: an accessor for the root, or `None` if the ref is 0. It is
    /// the one that the tree had if that is of the right class.
    ///
    /// # Safety
    /// `parent` must be an `ArrayParent` with 0 or the ref of a cluster tree in the slot `ndx`.
    pub(crate) unsafe fn create_root_from_parent(&self, parent: *mut u8, ndx: usize) -> Option<NodeBox> {
        // SAFETY: same contract. The tree gives up the root that it owned.
        unsafe {
            let r#ref = ref_in_parent(parent, ndx);
            if r#ref == 0 {
                return None;
            }
            let mem = self.mem_of(r#ref);
            match self.root_or_none() {
                Some(root) if root.is_leaf() != is_inner(mem) => {
                    root.init(mem);
                    self.root.take().map(|root| NodeBox::from_raw(root))
                }
                _ => Some(self.new_node_at(mem, parent, ndx)), // Throws
            }
        }
    }

    /// `replace_root(new_root)`: the new root takes the place of the old one in the parent.
    fn replace_root(&self, new_root: NodeBox) {
        let old = &self.root_node().array;
        let new = &new_root.node().base().array;
        // SAFETY: the parent has the ref of the root in this slot.
        unsafe { new.set_parent(old.parent(), old.ndx_in_parent()) };
        new.update_parent(); // Throws
        self.set_root(Some(new_root));
    }

    /// `init_from_parent()`: attaches the tree to the ref in its parent. Returns whether there is one.
    pub(crate) fn init_from_parent(&self) -> bool {
        type GetRootFromParent = unsafe extern "C-unwind" fn(&mut ReturnedRoot, &ClusterTree) -> *mut ReturnedRoot;
        let mut root = ReturnedRoot::uninit();
        // SAFETY: the slot has this signature. The function writes the result.
        let root = unsafe {
            let slot = L::ClusterTree_get_root_from_parent_VSLOT;
            vtable_fn::<GetRootFromParent>(self.as_ptr(), slot)(&mut root, self); // Throws
            root.assume_init()
        };
        self.set_root(root);
        self.size.set(self.root_or_none().map_or(0, Node::tree_len));
        self.root.get().is_some()
    }

    /// `update_from_parent()`: the same for a tree that is attached.
    pub(crate) fn update_from_parent(&self) {
        // SAFETY: the parent has the ref of the root.
        unsafe { self.root().update_from_parent() };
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
    ///
    /// # Safety
    /// `fallback` must be an array with the allocator of the table. `mem` must be a cluster of this tree.
    pub(crate) unsafe fn fields_accessor(&self, fallback: ArrayPtr, mem: MemRef) -> *mut u8 {
        if let Node::Leaf(root) = self.root() {
            return root.as_ptr();
        }
        // SAFETY: same contract.
        unsafe { fallback.init_from_mem(mem) };
        fallback.0
    }

    /// `ensure_writeable(ObjKey)`: copies the cluster of the object if it is in the file. Returns
    /// where it is now.
    pub(crate) fn ensure_writeable(&self, key: i64) -> MemRef {
        self.root().ensure_writeable(key as u64) // Throws
    }

    /// `update_ref_in_parent(ObjKey, ref)`: after the cluster of the object got another ref.
    ///
    /// # Safety
    /// `ref` must be that of the cluster.
    pub(crate) unsafe fn update_ref_in_parent(&self, key: i64, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { self.root().update_ref_in_parent(key as u64, r#ref) } // Throws
    }

    /// `insert_fast(ObjKey, const FieldValues&, State&)`: adds an object to the tree alone.
    pub(crate) fn insert_fast(&self, key: i64, values: &StdVec<FieldValue>, state: &mut State) {
        let root = self.root();
        let sibling_ref = root.insert(key as u64, values, state); // Throws
        if sibling_ref != 0 {
            let new_root = NodeBox::new_inner(self); // Throws
            if let Node::Inner(node) = new_root.node() {
                node.create(root.depth() + 1); // Throws
                node.push(root.base().array.node_ref(), 0); // Throws
                node.push(sibling_ref, state.split_key as u64); // Throws
                node.update_tree_len(); // Throws
            }
            self.replace_root(new_root); // Throws
        }
        self.size.set(self.len() + 1);
    }

    /// `insert(ObjKey, const FieldValues&)`. The values are sorted by the index of their column.
    pub(crate) fn insert(&self, key: i64, values: &StdVec<FieldValue>) -> Obj {
        let table = self.table();
        let mut state = State::new();
        self.insert_fast(key, values, &mut state); // Throws
        update_indexes(table, key, values); // Throws
        self.bump_versions();
        if let Some(repl) = table.repl() {
            for value in values.as_slice().iter().filter(|value| value.col_key != table.primary_key_col()) {
                // SAFETY: the data of a value for a field is readable.
                unsafe { repl.set_or_default(table, value.col_key, key, value.value, value.is_default) } // Throws
            }
        }
        // SAFETY: this is the place of the object.
        unsafe { Obj::new(self.table_ref(), state.mem(), key, state.index) } // Throws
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
            let new_root = root.new_child(0); // Throws
            root.array.set(FIRST_CHILD, 0); // Throws
            // SAFETY: the root has no children any more, and is not used after this.
            unsafe { root.array.as_ptr().destroy_deep() };
            self.replace_root(new_root); // Throws
            root_len = self.root().len();
        }
    }

    /// `clear(CascadeState&)`
    pub(crate) fn clear(&self, state: &mut CascadeState) {
        let table = self.table();
        clear_indexes(table); // Throws
        if state.group().is_some() {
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
        // SAFETY: the nodes are not used after this.
        unsafe { self.root_node().array.as_ptr().destroy_deep() };
        let new_root = NodeBox::new_leaf(self); // Throws
        if let Node::Leaf(cluster) = new_root.node() {
            cluster_create(cluster); // Throws
        }
        self.replace_root(new_root); // Throws
        self.bump_versions();
        self.size.set(0);
    }

    /// `nullify_incoming_links(ObjKey, CascadeState&)`
    pub(crate) fn nullify_incoming_links(&self, key: i64, state: &mut CascadeState) {
        self.root().nullify_incoming_links(key as u64, state) // Throws
    }

    /// `get_leaf(ObjKey, IteratorState&)`: sets `state` to the first object with this key or a greater one.
    /// Returns whether there is one.
    fn get_leaf(&self, key: i64, state: &IteratorState) -> bool {
        state.clear();
        match self.root() {
            Node::Leaf(root) => {
                let leaf = state.leaf();
                state.key_offset.set(0);
                // SAFETY: the root is a cluster of the tree.
                unsafe { leaf.init(root.array.mem()) };
                leaf.set_offset(0);
                state.index.set(root.lower_bound_key(key as u64));
                state.index.get() < leaf.len()
            }
            Node::Inner(root) => root.get_leaf(key as u64, state),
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

    /// `set_spec(ArrayPayload&, ColKey::Idx)`: tells the accessor of a leaf about the column. The tree of
    /// an old dictionary has no table.
    ///
    /// # Safety
    /// `leaf` must be a constructed `ArrayPayload` of the class for the column, and the table must have it.
    pub(crate) unsafe fn set_spec(&self, leaf: *mut u8, col_ndx: usize) {
        type SetSpec = unsafe extern "C-unwind" fn(*mut u8, *const u8, usize);
        const SET_SPEC: usize = 0x30;
        if let Some(table) = self.owner() {
            // SAFETY: same contract. The slot has this signature.
            unsafe { vtable_fn::<SetSpec>(leaf, SET_SPEC)(leaf, table.spec_ptr(), table.leaf_ndx2spec_ndx(col_ndx)) }
        }
    }

    /// `enumerate_string_column(ColKey)`: replaces the strings by indexes of the unique ones.
    pub(crate) fn enumerate_string_column(&self, col_key: i64) {
        let (mut unique_buffer, mut leaf_buffer) = (LeafBuf::new(), LeafBuf::new());
        // SAFETY: the accessors have the class for a column of strings, and stay in place. The strings are
        // used before their leaf changes. The spec is not used in another way during the call.
        unsafe {
            // It is destroyed last, as in C++.
            let unique = unique_buffer.construct(Kind::String, self.allocator());
            let leaf = leaf_buffer.construct(Kind::String, self.allocator()).as_ptr();
            unique.create(); // Throws
            let strings = unique.as_ptr();
            self.traverse(|cluster| {
                cluster.init_leaf(col_key, leaf); // Throws
                for ndx in 0..array_string::size(leaf) {
                    let value: StringData = array_string::get(leaf, ndx);
                    let pos = array_string::lower_bound(strings, value);
                    if pos == array_string::size(strings) || !array_string::get(strings, pos).eq(value) {
                        array_string::insert(strings, pos, value); // Throws
                    }
                }
                Step::Next
            }); // Throws
            let table = self.table();
            let spec = crate::spec::spec_of_mut(table.as_ptr());
            crate::spec::upgrade_string_to_enum(spec, table.colkey2spec_ndx(col_key), unique.get_ref()); // Throws
            self.update(|cluster| cluster_upgrade_string_to_enum(cluster, col_key, strings)); // Throws
        }
    }

    // --- All clusters -------------------------------------------------------------

    /// `dump_objects()`: prints them.
    pub(crate) fn dump_objects(&self) {
        crate::cxx::with_string(b"", |lead| self.root().dump_objects(0, lead)) // Throws
    }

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
        TreeIterator::with(self, 0, |it| {
            while it.key() != NULL_KEY && visit(it.object()) == Step::Next {
                it.advance(); // Throws
            }
        }) // Throws
    }
}
