//! libstdc++'s red-black tree, which `std::map` and `std::set` are.
//!
//! The nodes are heap objects of C++, so their sizes and the order in which they are
//! allocated and freed are those of libstdc++. The balancing is libstdc++'s own function.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cmp::Ordering;
use core::marker::PhantomPinned;
use core::mem::{align_of, offset_of, MaybeUninit};
use core::ptr::null_mut;

use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new};
use crate::libstdcxx::{Movable, StdString};

extern "C" {
    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn rb_insert_and_rebalance(left: bool, node: *mut NodeBase, parent: *mut NodeBase, header: *mut NodeBase);
    #[link_name = "_ZSt18_Rb_tree_incrementPSt18_Rb_tree_node_base"]
    fn rb_increment(node: *mut NodeBase) -> *mut NodeBase;
    #[link_name = "_ZSt18_Rb_tree_decrementPSt18_Rb_tree_node_base"]
    fn rb_decrement(node: *mut NodeBase) -> *mut NodeBase;
    #[link_name = "_ZSt28_Rb_tree_rebalance_for_erasePSt18_Rb_tree_node_baseRS_"]
    fn rb_rebalance_for_erase(node: *mut NodeBase, header: *mut NodeBase) -> *mut NodeBase;
}

#[repr(C)]
struct NodeBase {
    color: i32,
    parent: *mut NodeBase,
    left: *mut NodeBase,
    right: *mut NodeBase,
}
const _: () = {
    assert!(offset_of!(NodeBase, color) == L::RbNode_color);
    assert!(offset_of!(NodeBase, parent) == L::RbNode_parent);
    assert!(offset_of!(NodeBase, left) == L::RbNode_left);
    assert!(offset_of!(NodeBase, right) == L::RbNode_right);
};

#[repr(C)]
struct Node<T> {
    base: NodeBase,
    value: T,
}
const _: () = assert!(offset_of!(Node<u64>, value) == L::RbNode_value);

/// A `std::map` or `std::set` with nodes of `T`. For a map, that is the pair.
///
/// The header is the parent of the root, and has the first and the last node as its
/// children. The nodes point to it, so the tree must stay in place.
#[repr(C)]
pub struct RbTree<T> {
    /// The comparator, which is empty.
    compare: MaybeUninit<u64>,
    header: NodeBase,
    count: usize,
    values: [T; 0],
    _pinned: PhantomPinned,
}
const _: () = {
    assert!(size_of::<RbTree<u64>>() == L::RbTree_SIZE);
    assert!(offset_of!(RbTree<u64>, header) == L::RbTree_header);
    assert!(offset_of!(RbTree<u64>, count) == L::RbTree_node_count);
};

/// Storage for a node, which is freed when dropped.
struct NodeStorage<T>(*mut Node<T>);
impl<T> Drop for NodeStorage<T> {
    fn drop(&mut self) {
        // SAFETY: the storage is from `operator new` with this size, and has no node.
        unsafe { operator_delete(self.0.cast(), size_of::<Node<T>>()) }
    }
}

/// A new node, which is in no tree, with the value that `init` writes.
///
/// # Safety
/// `init` must construct a value at its argument.
unsafe fn new_node<T>(init: impl FnOnce(*mut T)) -> *mut NodeBase {
    const { assert!(align_of::<T>() <= 16) };
    // SAFETY: the storage has the size of a node. The base is set when the node is linked.
    unsafe {
        let new = NodeStorage(operator_new(size_of::<Node<T>>()).cast::<Node<T>>()); // Throws
        init(&raw mut (*new.0).value); // Throws
        let node = new.0.cast();
        core::mem::forget(new);
        node
    }
}

/// Destroys the value of a node and frees the node.
///
/// # Safety
/// `node` must be from [`new_node`] with this `T`, and is not used again.
unsafe fn drop_node<T>(node: *mut NodeBase, destroy_value: unsafe fn(*mut T)) {
    // SAFETY: same contract.
    unsafe {
        destroy_value(&raw mut (*node.cast::<Node<T>>()).value);
        operator_delete(node.cast(), size_of::<Node<T>>());
    }
}

/// Where a new node goes: its parent, and if it is the left child.
type Place = (*mut NodeBase, bool);

impl<T> RbTree<T> {
    /// Makes an empty tree.
    ///
    /// # Safety
    /// `this` must be writable. The tree must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            let header = &raw mut (*this).header;
            header.write(NodeBase { color: L::RbNode_red, parent: null_mut(), left: header, right: header });
            (&raw mut (*this).count).write(0);
        }
    }

    /// The value for which `order` returns `Equal`. `order` compares a value with the key.
    pub(crate) fn find(&self, order: impl Fn(&T) -> Ordering) -> Option<&T> {
        // SAFETY: the value is in the tree, which is borrowed.
        self.find_value(order).map(|value| unsafe { &*value })
    }

    /// As [`find`](Self::find). A change must not affect the order.
    pub(crate) fn find_mut(&mut self, order: impl Fn(&T) -> Ordering) -> Option<&mut T> {
        // SAFETY: the value is in the tree, and `&mut self` makes the access unique.
        self.find_value(order).map(|value| unsafe { &mut *value })
    }

    fn find_value(&self, order: impl Fn(&T) -> Ordering) -> Option<*mut T> {
        let mut node = self.header.parent;
        while !node.is_null() {
            // SAFETY: all nodes but the header have a value.
            unsafe {
                let current = node.cast::<Node<T>>();
                node = match order(&(*current).value) {
                    Ordering::Less => (*node).right,
                    Ordering::Greater => (*node).left,
                    Ordering::Equal => return Some(&raw mut (*current).value),
                };
            }
        }
        None
    }

    pub(crate) fn len(&self) -> usize {
        self.count
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The nodes in order.
    fn nodes(&self) -> impl Iterator<Item = *mut Node<T>> {
        let end = (&raw const self.header).cast_mut();
        let mut next = self.header.left;
        core::iter::from_fn(move || {
            let node = next;
            (node != end).then(|| {
                // SAFETY: `node` is not the header, so it is in the tree and has a successor.
                next = unsafe { rb_increment(node) };
                node.cast()
            })
        })
    }

    /// The values in order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        // SAFETY: all nodes but the header have a value.
        self.nodes().map(|node| unsafe { &(*node).value })
    }

    /// The values in order. A change must not affect the order.
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> {
        // SAFETY: as in `iter`. Each node comes once, and `&mut self` makes the access unique.
        self.nodes().map(|node| unsafe { &mut (*node).value })
    }

    /// Where a new value goes, or as the error the one for which `order` returns `Equal`.
    ///
    /// An absent key has only one place in the tree, so this finds the same one as
    /// `_M_get_insert_unique_pos` and `_M_get_insert_hint_unique_pos`.
    ///
    /// # Safety
    /// `this` must be constructed.
    unsafe fn place(this: *mut Self, order: impl Fn(&T) -> Ordering) -> Result<Place, *mut T> {
        // SAFETY: same contract. All nodes but the header have a value.
        unsafe {
            let mut parent = &raw mut (*this).header;
            let mut left = true;
            let mut node = (*parent).parent;
            while !node.is_null() {
                parent = node;
                let current = node.cast::<Node<T>>();
                left = match order(&(*current).value) {
                    Ordering::Less => false,
                    Ordering::Greater => true,
                    Ordering::Equal => return Err(&raw mut (*current).value),
                };
                node = if left { (*node).left } else { (*node).right };
            }
            Ok((parent, left))
        }
    }

    /// `_M_insert_node`.
    ///
    /// # Safety
    /// `place` must be from [`place`](Self::place) for the value of the node, with no
    /// change to the tree since.
    unsafe fn link(this: *mut Self, node: *mut NodeBase, (parent, left): Place) {
        // SAFETY: same contract. The parent has no child on that side.
        unsafe {
            rb_insert_and_rebalance(left, node, parent, &raw mut (*this).header);
            (*this).count += 1;
        }
    }

    /// `insert`, and `emplace` of a map after a search: when no value is equal to the key,
    /// a new node gets the value that `init` writes. Otherwise this allocates nothing.
    /// Returns the new or the equal value.
    ///
    /// # Safety
    /// `this` must be constructed. `init` must construct a value that `order` finds.
    pub(crate) unsafe fn emplace(this: *mut Self, order: impl Fn(&T) -> Ordering, init: impl FnOnce(*mut T)) -> *mut T {
        // SAFETY: same contract. The new node has a value.
        unsafe {
            match Self::place(this, order) {
                Ok(place) => {
                    let node = new_node(init); // Throws
                    Self::link(this, node, place);
                    &raw mut (*node.cast::<Node<T>>()).value
                }
                Err(value) => value,
            }
        }
    }

    /// `_M_emplace_unique`: a new node gets the value that `init` writes. It is freed again
    /// if the tree has an equal value.
    ///
    /// # Safety
    /// `this` must be constructed. `init` must construct a value, and `destroy_value` must
    /// be its destructor.
    pub(crate) unsafe fn emplace_unique(
        this: *mut Self,
        order: impl Fn(&T, &T) -> Ordering,
        init: impl FnOnce(*mut T),
        destroy_value: unsafe fn(*mut T),
    ) {
        // SAFETY: same contract. The new node has a value.
        unsafe {
            let node = new_node(init); // Throws
            match Self::place(this, |value| order(value, &(*node.cast::<Node<T>>()).value)) {
                Ok(place) => Self::link(this, node, place),
                Err(_) => drop_node(node, destroy_value),
            }
        }
    }

    /// The copy constructor. The copy has the same shape. If this unwinds, the copy is a
    /// tree with some of the nodes.
    ///
    /// # Safety
    /// `this` must be constructed and empty. `copy` must construct a value.
    pub(crate) unsafe fn copy_from(this: *mut Self, src: &Self, copy: unsafe fn(*mut T, &T)) {
        /// `_M_copy`: a node, then its right subtree by recursion, then on to the left child.
        ///
        /// # Safety
        /// `src` must be null or a node, and `link` the null link to a child of `parent`.
        unsafe fn copy_subtree<T>(
            mut src: *const NodeBase,
            mut parent: *mut NodeBase,
            mut link: *mut *mut NodeBase,
            copy: unsafe fn(*mut T, &T),
        ) {
            while !src.is_null() {
                // SAFETY: same contract. The new node has null links.
                unsafe {
                    let node = new_node(|value| copy(value, &(*src.cast::<Node<T>>()).value)); // Throws
                    node.write(NodeBase { color: (*src).color, parent, left: null_mut(), right: null_mut() });
                    link.write(node);
                    copy_subtree((*src).right, node, &raw mut (*node).right, copy);
                    (parent, link, src) = (node, &raw mut (*node).left, (*src).left);
                }
            }
        }
        // SAFETY: same contract. A tree with nodes has a first and a last one.
        unsafe {
            let header = &raw mut (*this).header;
            copy_subtree(src.header.parent, header, &raw mut (*header).parent, copy);
            let root = (*header).parent;
            if !root.is_null() {
                let (mut first, mut last) = (root, root);
                while !(*first).left.is_null() {
                    first = (*first).left;
                }
                while !(*last).right.is_null() {
                    last = (*last).right;
                }
                ((*header).left, (*header).right) = (first, last);
                (*this).count = src.count;
            }
        }
    }

    /// The destructor. `destroy_value` is that of a value.
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self, destroy_value: unsafe fn(*mut T)) {
        /// `_M_erase`: the right subtree by recursion, then on to the left child.
        ///
        /// # Safety
        /// `node` must be null or a node of the tree. No other node may be freed yet.
        unsafe fn erase<T>(mut node: *mut NodeBase, destroy_value: unsafe fn(*mut T)) {
            while !node.is_null() {
                // SAFETY: same contract. Each node is visited once.
                unsafe {
                    erase((*node).right, destroy_value);
                    let left = (*node).left;
                    drop_node(node, destroy_value);
                    node = left;
                }
            }
        }
        // SAFETY: same contract.
        unsafe { erase((*this).header.parent, destroy_value) }
    }
}

impl<T> RbTree<T> {
    /// `clear()`. `destroy_value` is the destructor of a value.
    ///
    /// # Safety
    /// `this` must be constructed.
    pub(crate) unsafe fn clear(this: *mut Self, destroy_value: unsafe fn(*mut T)) {
        // SAFETY: same contract. The destructor leaves only the nodes to free.
        unsafe {
            Self::destroy(this, destroy_value);
            Self::construct(this);
        }
    }
}

impl<T> RbTree<T> {
    /// `= std::move(src)`: frees the old nodes, and leaves `src` empty.
    ///
    /// # Safety
    /// Both trees must be constructed, and not the same. `destroy_value` must be the destructor
    /// of a value.
    pub(crate) unsafe fn move_assign(this: *mut Self, src: *mut Self, destroy_value: unsafe fn(*mut T)) {
        // SAFETY: same contract. The root is the only node that points to the header.
        unsafe {
            Self::clear(this, destroy_value);
            let root = (*src).header.parent;
            if root.is_null() {
                return;
            }
            let header = &raw mut (*this).header;
            header.write((&raw const (*src).header).read());
            (*root).parent = header;
            (*this).count = (*src).count;
            Self::construct(src);
        }
    }
}

/// A place in a tree: a value, or the end. It borrows the tree, so all changes go through it.
///
/// The values may be equal to each other, as in a `std::multimap`.
pub(crate) struct Cursor<'a, T> {
    tree: &'a mut RbTree<T>,
    /// A node of the tree, or its header at the end.
    node: *mut NodeBase,
}

impl<'a, T: Movable> Cursor<'a, T> {
    /// `end()`. The tree must be constructed.
    pub(crate) fn end(tree: &'a mut RbTree<T>) -> Self {
        let node = &raw mut tree.header;
        Cursor { tree, node }
    }

    /// The place of a C++ iterator.
    ///
    /// # Safety
    /// `node` must be from [`as_iterator`](Self::as_iterator) or an iterator of C++ into this tree,
    /// and its value must not have been removed.
    pub(crate) unsafe fn from_iterator(tree: &'a mut RbTree<T>, node: *mut u8) -> Self {
        Cursor { tree, node: node.cast() }
    }

    /// Goes to the place of a C++ iterator.
    ///
    /// # Safety
    /// As for [`from_iterator`](Self::from_iterator).
    pub(crate) unsafe fn at_iterator(self, node: *mut u8) -> Self {
        Cursor { node: node.cast(), ..self }
    }

    /// The C++ iterator for this place.
    pub(crate) fn as_iterator(&self) -> *mut u8 {
        self.node.cast()
    }

    /// The tree.
    pub(crate) fn tree(&self) -> &RbTree<T> {
        self.tree
    }

    /// The value here, or `None` at the end.
    pub(crate) fn value(&self) -> Option<&T> {
        let is_end = self.node.cast_const() == &raw const self.tree.header;
        // SAFETY: the node is in the tree, and all nodes but the header have a value.
        (!is_end).then(|| unsafe { &(*self.node.cast::<Node<T>>()).value })
    }

    /// As [`value`](Self::value). A change must not affect the order.
    pub(crate) fn value_mut(&mut self) -> Option<&mut T> {
        self.value()?;
        // SAFETY: this is not the end, so the node has a value. `&mut self` makes the access unique.
        Some(unsafe { &mut (*self.node.cast::<Node<T>>()).value })
    }

    /// `--it`. Returns false at the first value, or if there is none, and then stays there.
    pub(crate) fn move_back(&mut self) -> bool {
        if self.tree.is_empty() || self.node == self.tree.header.left {
            return false;
        }
        // SAFETY: the node is in the tree or its header, and not the first one.
        self.node = unsafe { rb_decrement(self.node) };
        true
    }

    /// `end()`
    pub(crate) fn move_to_end(&mut self) {
        self.node = &raw mut self.tree.header;
    }

    /// `++it`. Stays at the end.
    pub(crate) fn advance(&mut self) {
        if self.value().is_some() {
            // SAFETY: the node is in the tree, and not its header.
            self.node = unsafe { rb_increment(self.node) };
        }
    }

    /// `lower_bound`: goes to the first value for which `is_less` is false. The values for which it is
    /// true must be before all others.
    pub(crate) fn seek(&mut self, is_less: impl Fn(&T) -> bool) {
        self.move_to_end();
        let mut node = self.tree.header.parent;
        while !node.is_null() {
            // SAFETY: all nodes but the header have a value.
            unsafe {
                if is_less(&(*node.cast::<Node<T>>()).value) {
                    node = (*node).right;
                } else {
                    self.node = node;
                    node = (*node).left;
                }
            }
        }
    }

    /// `_M_emplace_equal`: adds a value before the first one for which `is_greater` is true, and goes
    /// there. The values for which it is true must be after all others.
    pub(crate) fn insert_equal(&mut self, value: T, is_greater: impl Fn(&T) -> bool) {
        // SAFETY: `write` constructs the value. The place is from the search, and the new node has
        // no children.
        unsafe {
            let new = new_node(|place: *mut T| place.write(value)); // Throws
            let order = |value: &T| if is_greater(value) { Ordering::Greater } else { Ordering::Less };
            let place = RbTree::place(self.tree, order).unwrap_or_else(|_| unreachable!());
            RbTree::link(self.tree, new, place);
            self.node = new;
        }
    }

    /// `erase(it)`: removes the value here and goes to the end. `None` if this was the end already.
    pub(crate) fn remove(&mut self) -> Option<T> {
        self.value()?;
        let node = self.node;
        self.move_to_end();
        // SAFETY: the node is in the tree, and not its header. Its value moves out before it is freed.
        unsafe {
            rb_rebalance_for_erase(node, &raw mut self.tree.header);
            self.tree.count -= 1;
            let value = (&raw const (*node.cast::<Node<T>>()).value).read();
            operator_delete(node.cast(), size_of::<Node<T>>());
            Some(value)
        }
    }
}

/// `std::set<std::string>`.
pub type StringSet = RbTree<StdString>;

fn string_order(a: &StdString, b: &StdString) -> Ordering {
    a.as_bytes().cmp(b.as_bytes())
}

impl StringSet {
    pub(crate) fn contains(&self, value: &[u8]) -> bool {
        self.find(|s| s.as_bytes().cmp(value)).is_some()
    }

    /// `insert(const std::string&)`: copies the string when the set does not have it.
    ///
    /// # Safety
    /// `this` must be constructed.
    pub(crate) unsafe fn insert(this: *mut Self, value: &[u8]) {
        // SAFETY: same contract. The node stays in place.
        unsafe {
            Self::emplace(this, |s| s.as_bytes().cmp(value), |s| StdString::construct_from(s, value)); // Throws
        }
    }

    /// `emplace(value)`: makes the string before it looks for it.
    ///
    /// # Safety
    /// `this` must be constructed.
    pub(crate) unsafe fn emplace_string(this: *mut Self, value: &[u8]) {
        // SAFETY: same contract. The node stays in place.
        unsafe {
            Self::emplace_unique(this, string_order, |s| StdString::construct_from(s, value), StdString::destroy);
        }
    }

    /// The copy constructor, as [`copy_from`](Self::copy_from).
    ///
    /// # Safety
    /// `this` must be constructed and empty.
    pub(crate) unsafe fn copy_strings(this: *mut Self, src: &Self) {
        /// # Safety
        /// `this` must be writable, and stay in place.
        unsafe fn copy(this: *mut StdString, src: &StdString) {
            // SAFETY: same contract.
            unsafe { StdString::construct_from(this, src.as_bytes()) } // Throws
        }
        // SAFETY: same contract. The nodes stay in place.
        unsafe { Self::copy_from(this, src, copy) } // Throws
    }
}

/// Destroys a tree when dropped: a local variable, or a result that is not complete.
pub(crate) struct TreeGuard<T> {
    tree: *mut RbTree<T>,
    destroy_value: unsafe fn(*mut T),
}

impl<T> TreeGuard<T> {
    /// Makes an empty tree.
    ///
    /// # Safety
    /// `tree` must be writable, and stay in place for as long as the guard. `destroy_value`
    /// must be the destructor of a value.
    pub(crate) unsafe fn new(tree: *mut RbTree<T>, destroy_value: unsafe fn(*mut T)) -> Self {
        // SAFETY: same contract.
        unsafe { Self::construct(tree, destroy_value, |tree| RbTree::construct(tree)) }
    }

    /// Guards the tree that `build` makes.
    ///
    /// # Safety
    /// As for [`new`](Self::new). `build` must construct the tree. If it unwinds, there is none.
    pub(crate) unsafe fn construct(
        tree: *mut RbTree<T>,
        destroy_value: unsafe fn(*mut T),
        build: impl FnOnce(*mut RbTree<T>),
    ) -> Self {
        build(tree); // Throws
        TreeGuard { tree, destroy_value }
    }

    pub(crate) fn as_mut_ptr(&self) -> *mut RbTree<T> {
        self.tree
    }

    pub(crate) fn tree(&self) -> &RbTree<T> {
        // SAFETY: the guard has a constructed tree.
        unsafe { &*self.tree }
    }

    /// Leaves the tree to its owner.
    pub(crate) fn release(self) {
        core::mem::forget(self);
    }
}

impl<T> Drop for TreeGuard<T> {
    fn drop(&mut self) {
        // SAFETY: the guard has a constructed tree, and nothing uses it after the guard.
        unsafe { RbTree::destroy(self.tree, self.destroy_value) }
    }
}
