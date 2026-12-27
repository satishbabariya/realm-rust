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

extern "C" {
    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn rb_insert_and_rebalance(left: bool, node: *mut NodeBase, parent: *mut NodeBase, header: *mut NodeBase);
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
pub(crate) struct RbTree<T> {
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
        let mut node = self.header.parent;
        while !node.is_null() {
            // SAFETY: all nodes but the header have a value.
            let current = unsafe { &*node.cast::<Node<T>>() };
            node = match order(&current.value) {
                Ordering::Less => current.base.right,
                Ordering::Greater => current.base.left,
                Ordering::Equal => return Some(&current.value),
            };
        }
        None
    }

    /// `emplace`: when no value is equal to the key, a new node gets the value that `init`
    /// writes. Otherwise this allocates nothing.
    ///
    /// An absent key has only one place in the tree, so this finds the same one as
    /// `_M_emplace_hint_unique`.
    ///
    /// # Safety
    /// `this` must be constructed. `init` must construct a value that `order` finds.
    pub(crate) unsafe fn emplace(this: *mut Self, order: impl Fn(&T) -> Ordering, init: impl FnOnce(*mut T)) {
        // SAFETY: same contract. The parent is a node or the header, and the side of it
        // that the search left the tree at has no child.
        unsafe {
            let header = &raw mut (*this).header;
            let mut parent = header;
            let mut left = true;
            let mut node = (*header).parent;
            while !node.is_null() {
                parent = node;
                left = match order(&(*node.cast::<Node<T>>()).value) {
                    Ordering::Less => false,
                    Ordering::Greater => true,
                    Ordering::Equal => return,
                };
                node = if left { (*node).left } else { (*node).right };
            }
            const { assert!(align_of::<T>() <= 16) };
            let new = NodeStorage(operator_new(size_of::<Node<T>>()).cast::<Node<T>>()); // Throws
            init(&raw mut (*new.0).value); // Throws
            let node = new.0.cast();
            core::mem::forget(new);
            rb_insert_and_rebalance(left, node, parent, header);
            (*this).count += 1;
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
                    destroy_value(&raw mut (*node.cast::<Node<T>>()).value);
                    operator_delete(node.cast(), size_of::<Node<T>>());
                    node = left;
                }
            }
        }
        // SAFETY: same contract.
        unsafe { erase((*this).header.parent, destroy_value) }
    }
}
