//! Port of `upstream/src/realm/bplustree.cpp`.
//!
//! A B+-tree of `REALM_MAX_BPNODE_SIZE` (1000) element leaves. Leaves are the
//! typed `BPlusTree<T>::LeafNode`s defined inline in bplustree.hpp; this unit
//! owns the type-independent machinery:
//!
//! - `BPlusTreeInner`, the interior node (defined only in this .cpp). Its Array
//!   holds `[rot, child refs..., tree_size << 1 | 1]`. `rot` is either
//!   `elems_per_child << 1 | 1` (compact form: every child but the last is full)
//!   or the ref of an `ArrayUnsigned` of cumulative child offsets (general form,
//!   one entry per child except the last).
//! - `BPlusTreeBase` insert/erase at the root, root replacement and splitting.
//! - `BPlusTreeLeaf`'s split-on-insert, and `BPlusTree<int64_t>::split_root`.
//! - The vtables and typeinfo of `BPlusTreeNode`, `BPlusTreeLeaf`,
//!   `BPlusTreeBase`, `BPlusTreeInner` and `ArrayUnsigned`, which only this
//!   object emitted.
//!
//! Every format decision is mirrored from the C++, including the compact-form
//! arithmetic, when offsets are materialised (`ensure_offsets`), the split
//! points, and when siblings are merged on erase (combined size < 750).
//!
//! ## Handles
//!
//! Every tree is a class derived from `BPlusTreeBase`, and every node one derived from
//! `BPlusTreeNode`, so Rust code has pointers to them: [`TreeRef`] and [`NodeRef`]. Both carry
//! the promises that make their methods safe.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use core::marker::PhantomData;
use core::mem::{offset_of, ManuallyDrop, MaybeUninit};
use core::ops::Deref;
use core::ptr::{self, NonNull};
use core::slice;

use crate::abi::array::{
    child_ref_in, construct_array_at, destroy_deep_ref, destroy_ref, header_at, translate, update_child_ref_in, vtable_fn, ArrayCell, LocalArray, MemRef,
    OwnedNode, HEADER_SIZE,
};
use crate::abi::layout as L;
use crate::cluster::leaf::{construct_at, Kind, Leaf};
use crate::array_unsigned::UnsignedCell;
use crate::cxx::{operator_delete, operator_new};
use crate::format::Elements;

const NPOS: usize = usize::MAX;
const REALM_MAX_BPNODE_SIZE: usize = 1000;

// ---------------------------------------------------------------------------
// FunctionRef
// ---------------------------------------------------------------------------

type RawNodeFn<R> = unsafe extern "C-unwind" fn(*mut u8, NodeRef<'_>, usize) -> R;

/// `util::FunctionRef<R(BPlusTreeNode*, size_t)>`: a borrowed function that gets a leaf and an
/// index. It is the `InsertFunc`, `AccessFunc`, `EraseFunc` or `TraverseFunc` of a tree.
///
/// The function uses the tree only through the leaf that it gets.
#[repr(C)]
pub struct NodeFn<'a, R> {
    obj: *mut u8,
    call: RawNodeFn<R>,
    function: PhantomData<&'a mut dyn FnMut(NodeRef<'_>, usize) -> R>,
}
const _: () = assert!(size_of::<NodeFn<'_, usize>>() == size_of::<crate::types::FunctionRef>());

impl<'a, R> NodeFn<'a, R> {
    /// # Safety
    /// `f` must use the tree only through its argument, and must not keep that.
    pub(crate) unsafe fn new<F: FnMut(NodeRef<'_>, usize) -> R>(f: &'a mut F) -> Self {
        /// # Safety
        /// `f` must point to an `F` that nothing else uses.
        unsafe extern "C-unwind" fn call<R, F: FnMut(NodeRef<'_>, usize) -> R>(
            f: *mut u8,
            node: NodeRef<'_>,
            ndx: usize,
        ) -> R {
            // SAFETY: same contract.
            unsafe { (*f.cast::<F>())(node, ndx) }
        }
        NodeFn { obj: (&raw mut *f).cast(), call: call::<R, F>, function: PhantomData }
    }

    /// The function `call(obj, node, ndx)`.
    ///
    /// # Safety
    /// `call` must be a function with the signature of the field, that can be called with `obj`
    /// during `'a`. The rest is as for [`NodeFn::new`].
    pub(crate) unsafe fn from_raw(obj: *mut u8, call: *const u8) -> Self {
        // SAFETY: same contract.
        NodeFn { obj, call: unsafe { core::mem::transmute::<*const u8, RawNodeFn<R>>(call) }, function: PhantomData }
    }

    fn call(&mut self, node: NodeRef<'_>, ndx: usize) -> R {
        // SAFETY: the function has this signature, and `obj` is borrowed for it.
        unsafe { (self.call)(self.obj, node, ndx) } // Throws
    }

    fn reborrow(&mut self) -> NodeFn<'_, R> {
        NodeFn { obj: self.obj, call: self.call, function: PhantomData }
    }
}

/// `IteratorControl`
#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum IteratorControl {
    AdvanceToNext = 0,
    Stop = 1,
}

// ---------------------------------------------------------------------------
// BPlusTreeNode
// ---------------------------------------------------------------------------

/// `BPlusTreeNode::State`: what an insertion that split a node tells its parent.
#[repr(C)]
#[derive(Default)]
pub struct State {
    split_offset: i64,
    split_size: usize,
}

/// `realm::BPlusTreeNode`, the base at the start of each node.
#[repr(C)]
pub(crate) struct Node {
    /// The class of the array of a leaf, or `None` for an inner node.
    leaf_kind: Option<Kind>,
    m_tree: *mut TreeBase,
}
const _: () = assert!(offset_of!(Node, m_tree) == L::BPlusTreeNode_m_tree && size_of::<Node>() == LEAF_ARRAY);
/// The leaf array in a leaf node.
pub(crate) const LEAF_ARRAY: usize = 16;

impl Node {
    fn new(leaf_kind: Option<Kind>, tree: TreeRef<'_>) -> Self {
        Node { leaf_kind, m_tree: tree.0.as_ptr() }
    }
}

/// A `BPlusTreeNode*`: a node that lives in place during `'a`, as does its tree.
///
/// It is attached to a node in the allocator of its tree, and the parent that it has there is null
/// or alive. The tree deletes its root when it replaces that, and attaches its cached leaf to
/// others, so code that keeps a node may not let the tree do that.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct NodeRef<'a>(NonNull<Node>, PhantomData<&'a Node>);

impl<'a> NodeRef<'a> {
    /// # Safety
    /// `node` must point to a valid node, as described above, that is so during `'a`.
    pub(crate) unsafe fn from_ptr(node: *mut u8) -> Self {
        // SAFETY: same contract.
        NodeRef(unsafe { NonNull::new_unchecked(node.cast()) }, PhantomData)
    }

    /// The address of the node, which is an object of a class derived from `BPlusTreeNode`.
    pub(crate) fn as_ptr(self) -> *mut u8 {
        self.0.as_ptr().cast()
    }

    fn leaf_kind(self) -> Option<Kind> {
        // SAFETY: the node is alive.
        unsafe { (*self.0.as_ptr()).leaf_kind }
    }

    fn tree(self) -> TreeRef<'a> {
        // SAFETY: the node is alive, and has a tree.
        unsafe { TreeRef(NonNull::new_unchecked((*self.0.as_ptr()).m_tree), PhantomData) }
    }

    fn parts(self) -> Parts<'a> {
        // SAFETY: a leaf has an array of its kind behind the base. Each other node is a `BPlusTreeInner`.
        unsafe {
            match self.leaf_kind() {
                Some(kind) => Parts::Leaf(Leaf::from_ptr(self.as_ptr().add(LEAF_ARRAY), kind)),
                None => Parts::Inner(self.0.cast().as_ref()),
            }
        }
    }

    /// The node as an inner one, or `None` for a leaf.
    fn inner(self) -> Option<&'a Inner<'a>> {
        match self.parts() {
            Parts::Leaf(_) => None,
            Parts::Inner(inner) => Some(inner),
        }
    }

    /// The array of a leaf node.
    pub(crate) fn leaf(self) -> Leaf<'a> {
        match self.parts() {
            Parts::Leaf(leaf) => leaf,
            Parts::Inner(_) => unreachable!("the node is a leaf"),
        }
    }

    pub(crate) fn is_leaf(self) -> bool {
        self.leaf_kind().is_some()
    }

    fn is_compact(self) -> bool {
        self.inner().is_none_or(|inner| inner.array.get_tagged(0).is_some())
    }

    fn node_ref(self) -> usize {
        match self.parts() {
            Parts::Leaf(leaf) => leaf.get_ref(),
            Parts::Inner(inner) => inner.array.node_ref(),
        }
    }

    /// `init_from_ref(ref)`
    ///
    /// # Safety
    /// `ref` must be that of a node of the same kind in the allocator of the tree.
    unsafe fn init_from_ref(self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe {
            match self.parts() {
                Parts::Leaf(leaf) => leaf.init_from_ref(r#ref),
                Parts::Inner(inner) => inner.init_from_mem(self.tree().mem(r#ref)),
            }
        }
    }

    /// `bp_set_parent(parent, ndx_in_parent)`
    ///
    /// # Safety
    /// As for [`ArrayCell::set_parent`].
    unsafe fn set_parent(self, parent: *mut u8, ndx_in_parent: usize) {
        // SAFETY: same contract.
        unsafe {
            match self.parts() {
                Parts::Leaf(leaf) => leaf.set_parent(parent, ndx_in_parent),
                Parts::Inner(inner) => inner.array.set_parent(parent, ndx_in_parent),
            }
        }
    }

    fn update_parent(self) {
        match self.parts() {
            Parts::Leaf(leaf) => leaf.update_parent(),          // Throws
            Parts::Inner(inner) => inner.array.update_parent(), // Throws
        }
    }

    /// `get_node_size()`: the number of elements of a leaf, or of children of an inner node.
    fn len(self) -> usize {
        match self.parts() {
            Parts::Leaf(leaf) => leaf.len(),
            Parts::Inner(inner) => inner.len(),
        }
    }

    /// `get_tree_size()`: the number of elements in the leaves below.
    fn tree_len(self) -> usize {
        match self.parts() {
            Parts::Leaf(leaf) => leaf.len(),
            Parts::Inner(inner) => inner.tree_len(),
        }
    }

    /// Returns the ref of the new sibling if this node was split.
    fn bptree_insert(self, ndx: usize, state: &mut State, func: NodeFn<'_, usize>) -> usize {
        match self.inner() {
            None => leaf_bptree_insert(self, ndx, state, func), // Throws
            Some(inner) => inner.bptree_insert(ndx, state, func), // Throws
        }
    }

    fn bptree_access(self, ndx: usize, mut func: NodeFn<'_, ()>) {
        match self.inner() {
            None => func.call(self, ndx), // Throws
            Some(inner) => inner.bptree_access(ndx, func), // Throws
        }
    }

    /// Returns the number of elements or children that this has then.
    fn bptree_erase(self, ndx: usize, mut func: NodeFn<'_, usize>) -> usize {
        match self.inner() {
            None => func.call(self, ndx), // Throws
            Some(inner) => inner.bptree_erase(ndx, func), // Throws
        }
    }

    fn bptree_traverse(self, mut func: NodeFn<'_, IteratorControl>) -> bool {
        match self.inner() {
            None => func.call(self, 0) == IteratorControl::Stop, // Throws
            Some(inner) => inner.bptree_traverse(func), // Throws
        }
    }
}

/// What a node has behind its base.
enum Parts<'a> {
    Leaf(Leaf<'a>),
    Inner(&'a Inner<'a>),
}

/// `std::unique_ptr<BPlusTreeNode>` that is not null. `Option` adds the null.
///
/// A `unique_ptr<BPlusTreeLeaf>` is the same, because the base is at the start of the node.
#[repr(transparent)]
pub struct NodeBox<'a>(NodeRef<'a>);
const _: () = assert!(size_of::<Option<NodeBox<'_>>>() == size_of::<*mut u8>());

impl<'a> NodeBox<'a> {
    /// # Safety
    /// `node` must be a node in a block of its own, that nothing else owns.
    pub(crate) unsafe fn from_ptr(node: *mut u8) -> Self {
        // SAFETY: same contract.
        NodeBox(unsafe { NodeRef::from_ptr(node) })
    }

    fn into_raw(self) -> NodeRef<'a> {
        ManuallyDrop::new(self).0
    }
}

impl Drop for NodeBox<'_> {
    fn drop(&mut self) {
        let size = self.0.leaf_kind().map_or(IN_SIZE, leaf_node_size);
        // SAFETY: this owns the node, whose block has this size, and does not use it again. The parts
        // of a node own nothing: strings in a tree are never those of an enum column.
        unsafe { operator_delete(self.0.as_ptr(), size) }
    }
}

/// `bool BPlusTreeNode::get_context_flag() const noexcept`
pub extern "C" fn node_get_context_flag(this: NodeRef<'_>) -> bool {
    // SAFETY: a node has a header in the allocator of its tree.
    unsafe { header_at(this.tree().mem(this.node_ref()).addr) }.context_flag()
}

/// `void BPlusTreeNode::set_context_flag(bool) noexcept`
pub extern "C" fn node_set_context_flag(this: NodeRef<'_>, value: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let value = value as u8 != 0;
    if node_get_context_flag(this) == value {
        return;
    }
    let r#ref = this.node_ref();
    // SAFETY: the ref is that of a node in the allocator, which outlives the tree. The new ref is
    // that of a copy of the node.
    unsafe {
        let array = LocalArray::new(this.tree().allocator());
        array.init_from_mem(this.tree().mem(r#ref));
        array.set_context_flag(value);
        let new_ref = array.node_ref();
        if new_ref != r#ref {
            this.init_from_ref(new_ref);
            this.update_parent();
        }
    }
}

// ---------------------------------------------------------------------------
// BPlusTreeLeaf
// ---------------------------------------------------------------------------

/// `ref_type BPlusTreeLeaf::bptree_insert(size_t ndx, State&, InsertFunc)`: returns the ref of the
/// new sibling if the leaf was split.
fn leaf_bptree_insert(
    this: NodeRef<'_>,
    ndx: usize,
    state: &mut State,
    mut func: NodeFn<'_, usize>,
) -> usize {
    let len = this.len();
    let ndx = ndx.min(len);
    let tree = this.tree();
    if len < REALM_MAX_BPNODE_SIZE {
        func.call(this, ndx); // Throws
        tree.adjust_leaf_bounds(1);
        return 0; // Leaf was not split
    }

    // Split leaf node
    let new_leaf = tree.create_leaf_node(); // Throws
    if ndx == len {
        func.call(new_leaf.0, 0); // Throws
        state.split_offset = ndx as i64;
    } else {
        this.leaf().move_to(new_leaf.0.leaf(), ndx); // Throws
        func.call(this, ndx); // Throws
        state.split_offset = ndx as i64 + 1;
        tree.invalidate_leaf_cache();
    }
    state.split_size = len + 1;

    new_leaf.0.node_ref()
}

// ---------------------------------------------------------------------------
// BPlusTreeInner
// ---------------------------------------------------------------------------

/// `realm::BPlusTreeInner`, which C++ defines only in bplustree.cpp. The offsets are read off its
/// constructor and the size that its deleting destructor frees.
///
/// It is attached, but for a new one until `create` or `init_from_mem`. It stays in place, because
/// it is the parent of its offsets.
#[repr(C)]
pub(crate) struct Inner<'t> {
    node: Node,
    /// `[rot, child refs..., tree_size << 1 | 1]`
    array: ArrayCell,
    /// `m_offsets`: attached in the general form.
    offsets: UnsignedCell,
    /// `m_my_offset`: the index in the tree of the first element.
    my_offset: Cell<usize>,
    tree: PhantomData<TreeRef<'t>>,
}

const IN_ARRAY: usize = offset_of!(Inner<'_>, array);
const IN_PARENT: usize = IN_ARRAY + L::Array_ARRAYPARENT_BASE;
const IN_SIZE: usize = size_of::<Inner<'_>>();
const _: () = {
    assert!(IN_ARRAY == 0x10 && IN_PARENT == 0x48 && IN_SIZE == 0xc8);
    assert!(offset_of!(Inner<'_>, offsets) == 0x80 && offset_of!(Inner<'_>, my_offset) == 0xc0);
};

/// The memory of an [`Inner`] on the stack. Its destructor is trivial (the oracle's D1 is `ret`),
/// so nothing runs when it goes away.
struct InnerSlot<'t>(MaybeUninit<Inner<'t>>);

impl<'t> InnerSlot<'t> {
    fn new() -> Self {
        InnerSlot(MaybeUninit::uninit())
    }

    /// `BPlusTreeInner node(tree)`
    fn construct(&mut self, tree: TreeRef<'t>) -> &Inner<'t> {
        // SAFETY: this has the memory. The node stays in place while the result borrows it.
        unsafe {
            Inner::construct(self.0.as_mut_ptr(), tree);
            self.0.assume_init_ref()
        }
    }
}

/// `std::unique_ptr<BPlusTreeInner>`
struct InnerBox<'t>(NodeBox<'t>);

impl<'t> InnerBox<'t> {
    /// `std::make_unique<BPlusTreeInner>(tree)`
    fn new(tree: TreeRef<'t>) -> Self {
        // SAFETY: the block has the size of the node, and `operator new` does not return null.
        unsafe {
            let inner = operator_new(IN_SIZE).cast::<Inner<'t>>(); // Throws
            Inner::construct(inner, tree);
            InnerBox(NodeBox(NodeRef(NonNull::new_unchecked(inner.cast()), PhantomData)))
        }
    }
}

impl<'t> Deref for InnerBox<'t> {
    type Target = Inner<'t>;
    fn deref(&self) -> &Inner<'t> {
        self.0 .0.inner().expect("the node is an inner one")
    }
}

/// A child of an inner node, and the parent of what is changed in it.
enum Child<'a, 't> {
    /// The cached leaf of the tree.
    Leaf(NodeRef<'t>),
    Inner(&'a Inner<'t>),
}

impl<'t> Inner<'t> {
    /// `BPlusTreeInner(BPlusTreeBase* tree)`
    ///
    /// # Safety
    /// `this` must point to memory for the node, where it stays.
    unsafe fn construct(this: *mut Self, tree: TreeRef<'t>) {
        // SAFETY: this fills all fields. The allocator outlives the tree.
        unsafe {
            (&raw mut (*this).node).write(Node::new(None, tree));
            construct_array_at((&raw mut (*this).array).cast(), tree.allocator());
            let offsets = UnsignedCell::new(tree.allocator());
            (&raw mut (*this).offsets).write(offsets);
            (&raw mut (*this).my_offset).write(Cell::new(0));
            (*this).offsets.set_parent((*this).array.as_array_parent(), 0);
        }
    }

    fn tree(&self) -> TreeRef<'t> {
        // SAFETY: the node was constructed with this tree.
        unsafe { TreeRef(NonNull::new_unchecked(self.node.m_tree), PhantomData) }
    }

    /// `void create(size_t elems_per_child)`: born with only the tagged
    /// `elems_per_child << 1 | 1`.
    fn create(&self, elems_per_child: usize) {
        let tagged = (elems_per_child << 1).wrapping_add(1);
        self.array.create(L::NodeHeader_type_InnerBptreeNode, false, 1, tagged as i64); // Throws
    }

    /// `void init_from_mem(MemRef)`
    ///
    /// # Safety
    /// `mem` must be an inner node in the allocator of the tree.
    unsafe fn init_from_mem(&self, mem: MemRef) {
        // SAFETY: same contract. The first element is a tagged integer or the ref of the offsets.
        unsafe {
            self.array.init_from_mem(mem);
            if self.array.get_tagged(0).is_some() {
                self.offsets.detach();
            } else {
                self.offsets.init_from_ref(self.array.get_ref(0));
            }
        }
    }

    /// `get_node_size()`: the number of children.
    fn len(&self) -> usize {
        self.array.len() - 2
    }

    fn tree_len(&self) -> usize {
        self.array.get(self.array.len() - 1) as usize >> 1
    }

    fn elems_per_child(&self) -> usize {
        self.array.get(0) as usize >> 1
    }

    /// `get_bp_node_ref(ndx)`
    fn child_ref(&self, ndx: usize) -> usize {
        self.array.get_ref(ndx + 1)
    }

    /// `get_bp_node_offset(ndx)`: the index in this node of the first element of a child. Only for
    /// the general form.
    fn stored_offset(&self, ndx: usize) -> usize {
        match ndx {
            0 => 0,
            _ => self.offsets.get(ndx - 1) as usize,
        }
    }

    /// The index in this node of the first element of a child, in either form.
    fn child_offset(&self, ndx: usize) -> usize {
        if self.offsets.is_attached() {
            self.stored_offset(ndx)
        } else {
            ndx * self.elems_per_child()
        }
    }

    fn append_tree_size(&self, len: usize) {
        self.array.push(((len << 1) + 1) as i64); // Throws
    }

    fn set_tree_size(&self, len: usize) {
        self.array.set(self.array.len() - 1, ((len << 1) + 1) as i64); // Throws
    }

    /// Adds to the tree size.
    fn adjust_tree_size(&self, diff: i64) {
        let last = self.array.len() - 1;
        self.array.set(last, self.array.get(last).wrapping_add(diff * 2)); // Throws
    }

    /// `add_bp_node_ref(ref, offset)`
    fn push_child(&self, r#ref: usize, offset: i64) {
        self.array.push(r#ref as i64); // Throws
        if offset != 0 && self.offsets.is_attached() {
            self.offsets.push(offset as u64); // Throws
        }
    }

    /// `ref_type clear_first_bp_node_ref()`
    fn take_first_child_ref(&self) -> usize {
        let old = self.child_ref(0);
        self.array.set(1, 0); // Throws
        old
    }

    /// `BPlusTreeLeaf* cache_leaf(MemRef, size_t ndx, size_t offset)`: attaches the cached leaf of
    /// the tree to the child at `ndx`, which must be the leaf `mem`.
    fn cache_leaf(&self, mem: MemRef, ndx: usize, offset: usize) -> NodeRef<'t> {
        let tree = self.tree();
        // SAFETY: a child that is not an inner node is a leaf of the tree. It is used while this
        // node is, or gets a new parent.
        let leaf = unsafe {
            let leaf = tree.cache_leaf(mem);
            leaf.set_parent(self.array.as_array_parent(), ndx + 1);
            leaf
        };
        tree.set_leaf_bounds(offset, offset + leaf.len());
        leaf
    }

    /// The child at `ndx`, which has its first element at `offset` in this node. An inner node is
    /// constructed in `slot`.
    fn child<'a>(&'a self, slot: &'a mut InnerSlot<'t>, ndx: usize, offset: usize) -> Child<'a, 't> {
        // SAFETY: a child is a node in the allocator.
        let (mem, is_inner) = unsafe {
            let mem = self.tree().mem(self.child_ref(ndx));
            (mem, header_at(mem.addr).is_inner_bptree_node())
        };
        let offset = offset + self.my_offset.get();
        if !is_inner {
            return Child::Leaf(self.cache_leaf(mem, ndx, offset));
        }
        let child = slot.construct(self.tree());
        // SAFETY: `mem` is an inner node, and this node outlives its use.
        unsafe {
            child.array.set_parent(self.array.as_array_parent(), ndx + 1);
            child.init_from_mem(mem);
        }
        child.my_offset.set(offset);
        Child::Inner(child)
    }

    /// `void ensure_offsets()`: changes the node to the general form.
    fn ensure_offsets(&self) {
        if self.offsets.is_attached() {
            return;
        }
        let elems_per_child = self.elems_per_child();
        let len = self.array.len().saturating_sub(3);
        self.offsets.create(len, (len * elems_per_child) as u64); // Throws
        for i in 0..len {
            self.offsets.set(i, ((i + 1) * elems_per_child) as u64);
        }
        self.array.set(0, self.offsets.node_ref() as i64); // Throws
    }

    /// `void erase_and_destroy_bp_node(size_t ndx)`. Only for the general form.
    ///
    /// # Safety
    /// Nothing may use the child after this.
    unsafe fn erase_and_destroy_child(&self, ndx: usize) {
        let r#ref = self.child_ref(ndx);
        self.array.remove(ndx + 1); // Throws
        // SAFETY: same contract. The child is a node in the allocator.
        unsafe { destroy_deep_ref(r#ref, self.tree().allocator()) };
        let len = self.offsets.len();
        if len != 0 {
            self.offsets.remove(ndx.min(len - 1)); // Throws
        }
    }

    /// `void move(BPlusTreeNode* new_node, size_t ndx, int64_t adj)`
    fn move_to(&self, to: &Inner<'_>, ndx: usize, adj: i64) {
        for i in ndx..self.len() {
            let offset = self.stored_offset(i) as i64;
            to.push_child(self.child_ref(i), offset.wrapping_sub(adj)); // Throws
        }
        self.array.truncate(ndx + 1); // Throws
        if ndx > 0 {
            self.offsets.truncate(ndx - 1); // Throws
        }
    }

    /// `std::unique_ptr<BPlusTreeInner> split_root()`
    ///
    /// # Safety
    /// This frees the node in the file, so nothing may use it but to replace this node.
    unsafe fn split_root(&self) -> InnerBox<'t> {
        let new_root = InnerBox::new(self.tree()); // Throws
        let len = self.len();
        let elems_per_child = self.elems_per_child();
        new_root.create(REALM_MAX_BPNODE_SIZE * elems_per_child); // Throws
        new_root.array.set_context_flag(self.array.context_flag());
        let tree_len = self.tree_len();
        let mut ndx = 0;
        let mut accumulated_len = 0;
        while ndx < len {
            let mut slot = InnerSlot::new();
            let new_inner = slot.construct(self.tree());
            let to_move = REALM_MAX_BPNODE_SIZE.min(len - ndx);
            new_inner.create(elems_per_child); // Throws
            for _ in 0..to_move {
                new_inner.push_child(self.child_ref(ndx), 0); // Throws
                ndx += 1;
            }
            let new_len = (to_move * elems_per_child).min(tree_len - accumulated_len);
            accumulated_len += new_len;
            new_inner.append_tree_size(new_len); // Throws
            new_root.push_child(new_inner.array.node_ref(), 0); // Throws
        }
        new_root.append_tree_size(tree_len); // Throws
        // SAFETY: same contract. The children have a new parent.
        unsafe { self.array.destroy() };
        new_root
    }

    /// `ref_type insert_bp_node(size_t child_ndx, ref_type new_sibling_ref, State&)`: returns the
    /// ref of the new sibling if this node was split.
    fn insert_child(&self, child_ndx: usize, new_sibling_ref: usize, state: &mut State) -> usize {
        let new_ref_ndx = child_ndx + 1;

        let len = self.len();
        if len < REALM_MAX_BPNODE_SIZE {
            // Room in current node for the new child
            self.adjust_tree_size(1); // Throws
            if self.offsets.is_attached() {
                let offset = self.stored_offset(child_ndx) as i64;
                self.offsets.insert(child_ndx, offset.wrapping_add(state.split_offset) as u64); // Throws
                self.offsets.adjust_from(child_ndx + 1, 1); // Throws
            }
            self.array.insert(new_ref_ndx + 1, new_sibling_ref as i64); // Throws
            return 0;
        }

        // This node has to be split
        let mut slot = InnerSlot::new();
        let new_sibling = slot.construct(self.tree());

        let offset = self.child_offset(child_ndx);
        if self.offsets.is_attached() {
            new_sibling.create(0); // Throws
            new_sibling.ensure_offsets(); // Throws
        } else {
            new_sibling.create(self.elems_per_child()); // Throws
        }

        let new_split_offset;
        let new_split_size;
        if new_ref_ndx == len {
            // Case 1/2: the split child was the last child.
            new_split_offset = (offset as i64).wrapping_add(state.split_offset) as usize;
            new_split_size = offset + state.split_size;
            new_sibling.push_child(new_sibling_ref, 0); // Throws
            self.set_tree_size(new_split_offset); // Throws
        } else {
            // Case 2/2: the split child was not the last child.
            new_split_offset = offset + state.split_size;
            new_split_size = self.tree_len() + 1;

            self.move_to(new_sibling, new_ref_ndx, (new_split_offset - 1) as i64); // Throws
            self.push_child(new_sibling_ref, (offset as i64).wrapping_add(state.split_offset)); // Throws
            self.append_tree_size(new_split_offset); // Throws
        }

        new_sibling.append_tree_size(new_split_size - new_split_offset); // Throws

        state.split_offset = new_split_offset as i64;
        state.split_size = new_split_size;

        new_sibling.array.node_ref()
    }

    fn bptree_access(&self, ndx: usize, mut func: NodeFn<'_, ()>) {
        let child_ndx = if self.offsets.is_attached() {
            self.offsets.upper_bound(ndx as u64)
        } else {
            ndx / self.elems_per_child()
        };
        let child_offset = self.child_offset(child_ndx);
        match self.child(&mut InnerSlot::new(), child_ndx, child_offset) {
            Child::Leaf(leaf) => func.call(leaf, ndx - child_offset), // Throws
            Child::Inner(node) => node.bptree_access(ndx - child_offset, func), // Throws
        }
    }

    /// Returns the ref of the new sibling if this node was split.
    fn bptree_insert(&self, mut ndx: usize, state: &mut State, func: NodeFn<'_, usize>) -> usize {
        let child_ndx;
        let child_offset;
        if ndx != NPOS {
            self.ensure_offsets(); // Throws
            child_ndx = self.offsets.upper_bound(ndx as u64);
            child_offset = self.child_offset(child_ndx);
            ndx -= child_offset;
        } else {
            child_ndx = self.len() - 1;
            child_offset = self.child_offset(child_ndx);
        }

        let new_sibling_ref = match self.child(&mut InnerSlot::new(), child_ndx, child_offset) {
            Child::Leaf(leaf) => leaf_bptree_insert(leaf, ndx, state, func), // Throws
            Child::Inner(node) => node.bptree_insert(ndx, state, func),   // Throws
        };
        if new_sibling_ref != 0 {
            return self.insert_child(child_ndx, new_sibling_ref, state); // Throws
        }

        self.adjust_tree_size(1); // Throws
        if self.offsets.is_attached() {
            self.offsets.adjust_from(child_ndx, 1); // Throws
        }
        0
    }

    /// Returns the number of children that this has then, or 0 if it is empty.
    fn bptree_erase(&self, ndx: usize, mut func: NodeFn<'_, usize>) -> usize {
        self.ensure_offsets(); // Throws

        let child_ndx = self.offsets.upper_bound(ndx as u64);
        let child_offset = self.stored_offset(child_ndx);

        // Call bptree_erase recursively and ultimately call 'func' on leaf
        let mut slot = InnerSlot::new();
        let child = self.child(&mut slot, child_ndx, child_offset);
        let erase_node_size;
        match child {
            Child::Leaf(leaf) => {
                erase_node_size = func.call(leaf, ndx - child_offset); // Throws
                if erase_node_size == 0 {
                    self.tree().invalidate_leaf_cache();
                } else {
                    self.tree().adjust_leaf_bounds(-1);
                }
            }
            Child::Inner(node) => erase_node_size = node.bptree_erase(ndx - child_offset, func), // Throws
        }

        self.adjust_tree_size(-1); // Throws
        self.offsets.adjust_from(child_ndx, -1); // Throws

        // Check if some nodes could be merged
        let num_children = self.len();
        if erase_node_size == 0 {
            if num_children == 1 {
                // Only child empty - delete this one too
                return 0;
            }
            // Child leaf is empty - destroy it!
            // SAFETY: the child is not used again.
            unsafe { self.erase_and_destroy_child(child_ndx) }; // Throws
            return num_children - 1;
        }
        if erase_node_size < REALM_MAX_BPNODE_SIZE / 2
            && child_ndx < num_children - 1
            && self.merge_with_next(child_ndx, child, erase_node_size) // Throws
        {
            return num_children - 1;
        }
        num_children
    }

    /// Moves the content of the next sibling into the child at `child_ndx`, which has `child_len`
    /// elements, unless there is too much.
    fn merge_with_next(&self, child_ndx: usize, child: Child<'_, 't>, child_len: usize) -> bool {
        const MAX_COMBINED: usize = REALM_MAX_BPNODE_SIZE * 3 / 4;
        let sibling_ndx = child_ndx + 1;
        let sibling_ref = self.child_ref(sibling_ndx);
        let parent = self.array.as_array_parent();
        match child {
            Child::Leaf(leaf) => {
                // SAFETY: the sibling of a leaf is a leaf, and this node outlives the use of both.
                let sibling = unsafe {
                    let sibling = self.tree().init_leaf_node(sibling_ref); // Throws
                    sibling.0.set_parent(parent, sibling_ndx + 1);
                    sibling
                };
                if sibling.0.len() + child_len >= MAX_COMBINED {
                    return false;
                }
                self.drop_offset_of(sibling_ndx); // Throws
                sibling.0.leaf().move_to(leaf.leaf(), 0); // Throws
                // SAFETY: the sibling is empty. Its accessor only goes away after this.
                unsafe {
                    self.tree().invalidate_leaf_cache();
                    self.erase_and_destroy_child(sibling_ndx); // Throws
                }
            }
            Child::Inner(node) => {
                let mut slot = InnerSlot::new();
                let sibling = slot.construct(self.tree());
                // SAFETY: the sibling of an inner node is one, and this node outlives the use of it.
                unsafe {
                    sibling.init_from_mem(self.tree().mem(sibling_ref));
                    sibling.array.set_parent(parent, sibling_ndx + 1);
                }
                if sibling.len() + child_len >= MAX_COMBINED {
                    return false;
                }
                node.ensure_offsets(); // Throws
                sibling.ensure_offsets(); // Throws
                // Offset adjustment is negative as the sibling has bigger offsets
                let sibling_offset = self.stored_offset(sibling_ndx) as i64;
                let offset_adj = (self.stored_offset(child_ndx) as i64).wrapping_sub(sibling_offset);
                self.drop_offset_of(sibling_ndx); // Throws

                let combined_len = node.tree_len() + sibling.tree_len();
                // Remove size field from node as the move operation will just add
                node.array.remove(node.array.len() - 1); // Throws
                sibling.move_to(node, 0, offset_adj); // Throws
                node.append_tree_size(combined_len); // Throws
                // SAFETY: the sibling is empty and not used again.
                unsafe { self.erase_and_destroy_child(sibling_ndx) }; // Throws
            }
        }
        true
    }

    /// The part of a merge that makes the child before `ndx` end where that one does. The last
    /// offset is the one that goes away with the child.
    fn drop_offset_of(&self, ndx: usize) {
        if ndx < self.offsets.len() {
            self.offsets.set(ndx - 1, self.offsets.get(ndx)); // Throws
        }
    }

    fn bptree_traverse(&self, mut func: NodeFn<'_, IteratorControl>) -> bool {
        (0..self.len()).any(|i| {
            let child_offset = self.child_offset(i);
            match self.child(&mut InnerSlot::new(), i, child_offset) {
                Child::Leaf(leaf) => {
                    func.call(leaf, child_offset + self.my_offset.get()) == IteratorControl::Stop // Throws
                }
                Child::Inner(node) => node.bptree_traverse(func.reborrow()), // Throws
            }
        })
    }
}

// ---------------------------------------------------------------------------
// BPlusTreeBase
// ---------------------------------------------------------------------------

/// `realm::BPlusTreeBase`, the base at the start of each tree.
#[repr(C)]
pub(crate) struct TreeBase {
    /// The class of the arrays of the leaves.
    leaf_kind: Kind,
    m_root: Cell<*mut Node>,
    m_alloc: *const u8,
    m_parent: Cell<*mut u8>,
    m_ndx_in_parent: Cell<usize>,
    m_size: Cell<usize>,
    m_cached_leaf_begin: Cell<usize>,
    m_cached_leaf_end: Cell<usize>,
}
const _: () = {
    assert!(offset_of!(TreeBase, m_root) == L::BPlusTreeBase_m_root);
    assert!(offset_of!(TreeBase, m_alloc) == L::BPlusTreeBase_m_alloc);
    assert!(offset_of!(TreeBase, m_parent) == L::BPlusTreeBase_m_parent);
    assert!(offset_of!(TreeBase, m_ndx_in_parent) == L::BPlusTreeBase_m_ndx_in_parent);
    assert!(offset_of!(TreeBase, m_size) == L::BPlusTreeBase_m_size);
    assert!(offset_of!(TreeBase, m_cached_leaf_begin) == L::BPlusTreeBase_m_cached_leaf_begin);
    assert!(offset_of!(TreeBase, m_cached_leaf_end) == L::BPlusTreeBase_m_cached_leaf_end);
    assert!(size_of::<TreeBase>() == L::BPlusTreeInt_m_leaf_cache);
};

impl TreeBase {
    /// The base of a tree with no root.
    fn new(leaf_kind: Kind, alloc: *const u8) -> Self {
        TreeBase {
            leaf_kind,
            m_root: Cell::new(ptr::null_mut()),
            m_alloc: alloc,
            m_parent: Cell::new(ptr::null_mut()),
            m_ndx_in_parent: Cell::new(0),
            m_size: Cell::new(0),
            m_cached_leaf_begin: Cell::new(NPOS),
            m_cached_leaf_end: Cell::new(NPOS),
        }
    }
}

/// `m_leaf_cache` in a tree.
pub(crate) const LEAF_CACHE: usize = size_of::<TreeBase>();

/// The size of a leaf node.
pub(crate) const fn leaf_node_size(kind: Kind) -> usize {
    LEAF_ARRAY + kind.size()
}

/// The size of a tree, which ends with its leaf cache.
pub(crate) const fn tree_size(kind: Kind) -> usize {
    LEAF_CACHE + leaf_node_size(kind)
}

/// `LeafNode::LeafNode(BPlusTreeBase* tree)`
///
/// # Safety
/// `node` must point to memory for a leaf node of the tree.
unsafe fn construct_leaf(node: *mut u8, tree: TreeRef<'_>) {
    let kind = tree.base().leaf_kind;
    // SAFETY: same contract. The constructors do not throw.
    unsafe {
        node.cast::<Node>().write(Node::new(Some(kind), tree));
        construct_at(node.add(LEAF_ARRAY), kind, tree.allocator());
    }
}

/// `BPlusTree<T>(alloc)`, whose leaves have arrays of the class for `kind`.
///
/// # Safety
/// `this` must point to memory of [`tree_size`] for the tree, where it stays. `alloc` must be a valid
/// allocator that outlives it.
pub(crate) unsafe fn construct_tree(this: *mut u8, kind: Kind, alloc: *const u8) {
    // SAFETY: same contract.
    unsafe {
        this.cast::<TreeBase>().write(TreeBase::new(kind, alloc));
        construct_leaf(this.add(LEAF_CACHE), TreeRef::from_ptr(this));
    }
}

/// A `BPlusTreeBase*`: a constructed tree of a derived class, that lives in place during `'t`.
///
/// Its allocator outlives it, and its parent is null or alive. It is **attached** when it has a
/// root. That is a node, and all refs in the nodes of the tree are those of nodes of the right
/// kind in the allocator. The methods that need a root panic without one.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct TreeRef<'t>(NonNull<TreeBase>, PhantomData<&'t TreeBase>);

impl<'t> TreeRef<'t> {
    /// # Safety
    /// `tree` must point to a valid tree, as described above, that is so during `'t`.
    pub(crate) unsafe fn from_ptr(tree: *mut u8) -> Self {
        // SAFETY: same contract.
        TreeRef(unsafe { NonNull::new_unchecked(tree.cast()) }, PhantomData)
    }

    /// The address of the tree, which is an object of a class derived from `BPlusTreeBase`.
    pub(crate) fn as_ptr(self) -> *mut u8 {
        self.0.as_ptr().cast()
    }

    fn base(self) -> &'t TreeBase {
        // SAFETY: the tree is alive, and all that changes are cells.
        unsafe { self.0.as_ref() }
    }

    /// `m_leaf_cache`
    pub(crate) fn cached_leaf(self) -> NodeRef<'t> {
        // SAFETY: the cached leaf is in the tree.
        unsafe { NodeRef::from_ptr(self.as_ptr().add(LEAF_CACHE)) }
    }

    pub(crate) fn allocator(self) -> *const u8 {
        self.base().m_alloc
    }

    /// `MemRef(ref, alloc)`
    ///
    /// # Safety
    /// `ref` must be that of a node in the allocator.
    unsafe fn mem(self, r#ref: usize) -> MemRef {
        // SAFETY: same contract.
        MemRef { addr: unsafe { translate(self.allocator(), r#ref) }, r#ref }
    }

    /// The root, if the tree is attached. It is not to be used after the tree replaces it.
    fn try_root(self) -> Option<NodeRef<'t>> {
        NonNull::new(self.base().m_root.get()).map(|root| NodeRef(root, PhantomData))
    }

    fn root(self) -> NodeRef<'t> {
        self.try_root().expect("the tree is attached")
    }

    /// `std::move(m_root)`
    fn take_root(self) -> Option<NodeBox<'t>> {
        let root = self.try_root().map(NodeBox);
        self.base().m_root.set(ptr::null_mut());
        root
    }

    /// `m_root = std::move(root)`, which deletes the old root.
    fn put_root(self, root: NodeBox<'t>) {
        let old = self.take_root();
        self.base().m_root.set(root.into_raw().0.as_ptr());
        drop(old);
    }

    /// `detach()`: deletes the root.
    pub(crate) fn detach(self) {
        drop(self.take_root());
    }

    pub(crate) fn is_attached(self) -> bool {
        self.try_root().is_some()
    }

    /// `m_size`
    pub(crate) fn len(self) -> usize {
        self.base().m_size.get()
    }

    pub(crate) fn set_len(self, len: usize) {
        self.base().m_size.set(len)
    }

    /// `get_ref()`
    pub(crate) fn node_ref(self) -> usize {
        self.root().node_ref()
    }

    /// `m_root->get_node_size()`
    pub(crate) fn root_len(self) -> usize {
        self.root().len()
    }

    /// `get_context_flag()`
    pub(crate) fn context_flag(self) -> bool {
        node_get_context_flag(self.root())
    }

    /// `set_context_flag(value)`
    pub(crate) fn set_context_flag(self, value: bool) {
        node_set_context_flag(self.root(), u32::from(value))
    }

    /// `m_root->bptree_access(ndx, func)`
    pub(crate) fn access(self, ndx: usize, func: NodeFn<'_, ()>) {
        self.root().bptree_access(ndx, func) // Throws
    }

    /// `m_root->bptree_traverse(func)`: calls `func` with each leaf and the index of its first
    /// element, until that says to stop. Returns if it did.
    pub(crate) fn traverse(self, func: NodeFn<'_, IteratorControl>) -> bool {
        self.root().bptree_traverse(func) // Throws
    }

    /// `bptree_insert(ndx, func)`, and the size grows by one.
    pub(crate) fn insert_with(self, ndx: usize, func: NodeFn<'_, usize>) {
        base_bptree_insert(self, ndx, func); // Throws
        self.set_len(self.len() + 1);
    }

    /// The part of `BPlusTree<T>::erase` that does not depend on `T`: `bptree_erase(ndx, func)`,
    /// and the size shrinks by one.
    pub(crate) fn erase_with(self, ndx: usize, func: NodeFn<'_, usize>) {
        base_bptree_erase(self, ndx, func); // Throws
        self.set_len(self.len() - 1);
    }

    /// `BPlusTree<T>::clear()`. If the root is a leaf, `clear_leaf` gets it and clears it.
    pub(crate) fn clear_with(self, clear_leaf: impl FnOnce(NodeRef<'_>)) {
        let root = self.root();
        if root.is_leaf() {
            clear_leaf(root); // Throws
        } else {
            // SAFETY: the tree gets a new root.
            unsafe { base_destroy(self) };
            base_create(self); // Throws
            let parent = self.base().m_parent.get();
            if !parent.is_null() {
                // SAFETY: the parent is alive.
                unsafe { update_child_ref_in(parent, self.base().m_ndx_in_parent.get(), self.node_ref()) }; // Throws
            }
        }
        self.set_len(0);
    }

    /// `delete this`
    ///
    /// # Safety
    /// The tree must be from `operator new`. It is not used again.
    pub(crate) unsafe fn delete(self) {
        // SAFETY: same contract. The block has this size.
        unsafe {
            base_d2(self);
            operator_delete(self.as_ptr(), tree_size(self.base().leaf_kind))
        }
    }

    /// `set_parent(parent, ndx_in_parent)`
    ///
    /// # Safety
    /// As for [`ArrayCell::set_parent`].
    pub(crate) unsafe fn set_parent(self, parent: *mut u8, ndx_in_parent: usize) {
        self.base().m_parent.set(parent);
        self.base().m_ndx_in_parent.set(ndx_in_parent);
        if let Some(root) = self.try_root() {
            // SAFETY: same contract.
            unsafe { root.set_parent(parent, ndx_in_parent) }
        }
    }

    /// `init_from_parent()`: attaches the tree to the ref in its parent, if there is one.
    ///
    /// # Safety
    /// The tree must have a parent, and the ref there must be 0 or that of a tree of this class.
    pub(crate) unsafe fn init_from_parent(self) -> bool {
        // SAFETY: same contract.
        unsafe {
            let r#ref = child_ref_in(self.base().m_parent.get(), self.base().m_ndx_in_parent.get());
            if r#ref == 0 {
                return false;
            }
            base_init_from_ref(self, r#ref); // Throws
        }
        true
    }

    /// Gives `root` the parent of the tree.
    fn adopt(self, root: NodeRef<'_>) {
        // SAFETY: the parent of the tree is null or alive.
        unsafe { root.set_parent(self.base().m_parent.get(), self.base().m_ndx_in_parent.get()) }
    }

    /// The index in the cached leaf of the element at `ndx`, if that is there.
    pub(crate) fn index_in_cached_leaf(self, ndx: usize) -> Option<usize> {
        let begin = self.base().m_cached_leaf_begin.get();
        (begin..self.base().m_cached_leaf_end.get()).contains(&ndx).then(|| ndx - begin)
    }

    pub(crate) fn invalidate_leaf_cache(self) {
        self.set_leaf_bounds(NPOS, NPOS)
    }

    fn set_leaf_bounds(self, begin: usize, end: usize) {
        self.base().m_cached_leaf_begin.set(begin);
        self.base().m_cached_leaf_end.set(end);
    }

    /// `m_cached_leaf_end += diff`, which wraps for no cached leaf.
    fn adjust_leaf_bounds(self, diff: isize) {
        let end = &self.base().m_cached_leaf_end;
        end.set(end.get().wrapping_add_signed(diff));
    }

    /// `std::make_unique<LeafNode>(this)`, which is not attached.
    fn new_leaf(self) -> NodeBox<'t> {
        // SAFETY: the block has the size of the node.
        unsafe {
            let node = operator_new(leaf_node_size(self.base().leaf_kind)); // Throws
            construct_leaf(node, self);
            NodeBox::from_ptr(node)
        }
    }

    /// `create_leaf_node()`: a new, empty leaf.
    fn create_leaf_node(self) -> NodeBox<'t> {
        let node = self.new_leaf(); // Throws
        node.0.leaf().create(); // Throws
        node
    }

    /// `init_leaf_node(ref)`
    ///
    /// # Safety
    /// `ref` must be that of a leaf of this tree.
    unsafe fn init_leaf_node(self, r#ref: usize) -> NodeBox<'t> {
        let node = self.new_leaf(); // Throws
        // SAFETY: same contract.
        unsafe { node.0.leaf().init_from_ref(r#ref) };
        node
    }

    /// `cache_leaf(mem)`: attaches the cached leaf to `mem`.
    ///
    /// # Safety
    /// `mem` must be a leaf of this tree.
    unsafe fn cache_leaf(self, mem: MemRef) -> NodeRef<'t> {
        let node = self.cached_leaf();
        // SAFETY: same contract.
        unsafe { node.leaf().init_from_mem(mem) };
        node
    }

    /// `replace_root(root)`
    fn replace_root(self, root: NodeBox<'t>) {
        self.adopt(root.0);
        root.0.update_parent(); // Throws
        self.put_root(root);
    }

    /// `create_root_from_ref(ref)`. It uses the old root again if it can, which leaves the tree
    /// without one.
    ///
    /// # Safety
    /// `ref` must be that of a tree of this class in the allocator.
    unsafe fn create_root_from_ref(self, r#ref: usize) -> NodeBox<'t> {
        // SAFETY: same contract. In each case the node is of the kind of the root.
        unsafe {
            let is_leaf = !header_at(self.mem(r#ref).addr).is_inner_bptree_node();
            if self.try_root().is_some_and(|root| root.is_leaf() == is_leaf) {
                self.root().init_from_ref(r#ref);
                return self.take_root().expect("the tree has a root");
            }
            if is_leaf {
                return self.init_leaf_node(r#ref); // Throws
            }
            let root = InnerBox::new(self); // Throws
            root.init_from_mem(self.mem(r#ref));
            root.0
        }
    }

    /// `BPlusTree<T>::split_root()`: divides the root, which is too large, into the nodes of a new
    /// one. If it is a leaf, `split_leaf` gets it, and calls its second argument with the ref of
    /// each new leaf.
    pub(crate) fn split_root(self, split_leaf: impl FnOnce(NodeRef<'_>, &mut dyn FnMut(usize))) {
        let root = self.root();
        if let Some(inner) = root.inner() {
            // SAFETY: the new root replaces this one.
            let new_root = unsafe { inner.split_root() }; // Throws
            self.replace_root(new_root.0); // Throws
            return;
        }
        let len = root.len();
        let orig_root_ref = root.node_ref();
        let new_root = InnerBox::new(self); // Throws
        new_root.create(REALM_MAX_BPNODE_SIZE); // Throws
        split_leaf(root, &mut |leaf| new_root.push_child(leaf, 0)); // Throws
        new_root.append_tree_size(len); // Throws
        self.replace_root(new_root.0); // Throws
        // destroy after replace_root in case we need a valid context flag lookup
        // SAFETY: nothing uses the old root any more.
        unsafe { destroy_ref(orig_root_ref, self.allocator()) }
    }
}

/// `BPlusTreeBase::~BPlusTreeBase()`: destroys the root.
///
/// # Safety
/// The tree must not be used again.
pub(crate) unsafe fn base_d2(this: TreeRef<'_>) {
    drop(this.take_root());
}

/// `void BPlusTreeBase::create()`
pub fn base_create(this: TreeRef<'_>) {
    type UpdateChildRef = unsafe extern "C-unwind" fn(*mut u8, usize, usize);
    if this.is_attached() {
        return;
    }
    this.put_root(this.create_leaf_node()); // Throws
    let parent = this.base().m_parent.get();
    if !parent.is_null() {
        // SAFETY: the parent is an `ArrayParent`, whose slot has this signature. It owns the new
        // node once it has the ref.
        unsafe {
            let node = OwnedNode::new(this.node_ref(), this.allocator());
            let update = vtable_fn::<UpdateChildRef>(parent, L::ArrayParent_update_child_ref_VSLOT);
            update(parent, this.base().m_ndx_in_parent.get(), this.node_ref()); // Throws
            node.release();
        }
    }
    this.adopt(this.root());
}

/// `void BPlusTreeBase::destroy()`
///
/// # Safety
/// Nothing may use the nodes of the tree after this.
pub unsafe extern "C-unwind" fn base_destroy(this: TreeRef<'_>) {
    if this.is_attached() {
        // SAFETY: same contract.
        unsafe { destroy_deep_ref(this.node_ref(), this.allocator()) };
        drop(this.take_root());
    }
    this.invalidate_leaf_cache();
}

/// `void BPlusTreeBase::bptree_insert(size_t n, InsertFunc)`
pub fn base_bptree_insert(this: TreeRef<'_>, ndx: usize, func: NodeFn<'_, usize>) {
    let root = this.root();
    let ndx = if ndx == root.tree_len() { NPOS } else { ndx };
    let mut state = State::default();
    let new_sibling_ref = root.bptree_insert(ndx, &mut state, func); // Throws
    if new_sibling_ref == 0 {
        return;
    }
    let compact_form = ndx == NPOS && root.is_compact();
    let new_root = InnerBox::new(this); // Throws
    if compact_form {
        new_root.create(state.split_offset as usize); // Throws
    } else {
        new_root.create(0); // Throws
        new_root.ensure_offsets(); // Throws
    }

    new_root.push_child(root.node_ref(), 0); // Throws
    new_root.push_child(new_sibling_ref, state.split_offset); // Throws
    new_root.append_tree_size(state.split_size); // Throws
    this.replace_root(new_root.0); // Throws
}

/// `void BPlusTreeBase::bptree_erase(size_t n, EraseFunc)`
pub fn base_bptree_erase(this: TreeRef<'_>, ndx: usize, func: NodeFn<'_, usize>) {
    let root = this.root();
    let mut root_size = root.bptree_erase(ndx, func); // Throws
    while root_size == 1 {
        let Some(node) = this.root().inner() else { break };
        let orig_root_ref = this.node_ref();
        let new_root_ref = node.take_first_child_ref(); // Throws
        // SAFETY: the child of an inner node is one of the tree.
        let new_root = unsafe { this.create_root_from_ref(new_root_ref) }; // Throws

        this.replace_root(new_root); // Throws
        root_size = this.root_len();
        // destroy after replace_root for valid context flag lookup
        // SAFETY: nothing uses the old root any more, and it has no child.
        unsafe { destroy_deep_ref(orig_root_ref, this.allocator()) }
    }
}

/// `void BPlusTreeBase::init_from_ref(ref_type)` (inline in bplustree.hpp).
///
/// # Safety
/// `ref` must be that of a tree of this class in the allocator.
pub unsafe fn base_init_from_ref(this: TreeRef<'_>, r#ref: usize) {
    // SAFETY: same contract.
    let new_root = unsafe { this.create_root_from_ref(r#ref) }; // Throws
    this.adopt(new_root.0);
    this.put_root(new_root);
    this.invalidate_leaf_cache();
    this.set_len(this.root().tree_len());
}

/// `static size_t BPlusTreeBase::size_from_header(const char*)`
///
/// # Safety
/// `header` must be that of a node of a tree.
pub unsafe extern "C" fn base_size_from_header(header: *const u8) -> usize {
    // SAFETY: same contract. The elements follow the header.
    let elements = unsafe {
        let node = header_at(header);
        let (len, width) = (node.size(), node.width());
        if !node.is_inner_bptree_node() {
            return len;
        }
        let payload = slice::from_raw_parts(header.add(HEADER_SIZE), (len * width).div_ceil(8));
        Elements::new(payload, width, len)
    };
    elements.get(elements.len() - 1) as usize >> 1
}
