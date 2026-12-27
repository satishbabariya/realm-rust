//! `BPlusTree<T>` for the functions of a table that make one, for a list in a column.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::marker::PhantomData;

use super::Table;
use crate::abi::array::vtable_fn;
use crate::bplustree::{base_create, base_init_from_ref, NodeFn, TreeRef};
use crate::collection_parent::elem::Elem;
use crate::collection_parent::set_t::construct_tree;
use crate::cxx::CxxObj;

/// The size of the largest `BPlusTree<T>`.
const MAX_SIZE: usize = 0x250;

/// A `BPlusTree<E>`, which is attached.
pub(super) struct Tree<E: Elem>(*mut u8, PhantomData<E>);

/// The destructor.
///
/// # Safety
/// `tree` must be a constructed tree that is not used again.
unsafe fn destroy(tree: *mut u8) {
    // SAFETY: same contract. The first slot is that of the destructor.
    unsafe { vtable_fn::<unsafe extern "C-unwind" fn(*mut u8)>(tree, 0)(tree) }
}

/// `BPlusTree<E> tree(alloc)`: attaches the tree with `attach`, and runs `f` with it.
///
/// # Safety
/// `attach` gets a constructed tree, and must attach it.
unsafe fn with_tree<E: Elem, R>(t: &Table, attach: impl FnOnce(*mut u8), f: impl FnOnce(&mut Tree<E>) -> R) -> R {
    const { assert!(E::TREE_SIZE <= MAX_SIZE) };
    let mut tree = CxxObj::<{ MAX_SIZE / 8 }>::new();
    // SAFETY: the storage is large enough, and the tree stays in place, because it points into
    // itself. The table is its own allocator.
    unsafe { construct_tree::<E>(tree.ptr(), t.as_ptr()) };
    tree.constructed(destroy);
    attach(tree.ptr()); // Throws
    f(&mut Tree(tree.ptr(), PhantomData))
}

/// Runs `f` with the tree at a ref.
///
/// # Safety
/// `ref` must be that of a `BPlusTree<E>` in the file of the table.
pub(super) unsafe fn with_tree_at<E: Elem, R>(t: &Table, r#ref: usize, f: impl FnOnce(&mut Tree<E>) -> R) -> R {
    // SAFETY: same contract. This attaches the tree.
    unsafe { with_tree(t, |tree| base_init_from_ref(TreeRef::from_ptr(tree), r#ref), f) } // Throws
}

/// Runs `f` with a new tree, whose nodes stay in the file.
pub(super) fn with_new_tree<E: Elem, R>(t: &Table, f: impl FnOnce(&mut Tree<E>) -> R) -> R {
    // SAFETY: this attaches the tree.
    unsafe { with_tree(t, |tree| base_create(TreeRef::from_ptr(tree)), f) } // Throws
}

impl<E: Elem> Tree<E> {
    fn base(&self) -> TreeRef<'_> {
        // SAFETY: the tree is alive.
        unsafe { TreeRef::from_ptr(self.0) }
    }

    pub(super) fn len(&self) -> usize {
        self.base().len()
    }

    /// `get_uncached(ndx)`. A string or binary value points into the tree.
    pub(super) fn get(&self, ndx: usize) -> E::V {
        assert!(ndx < self.len());
        // SAFETY: the tree is attached and has this element.
        unsafe { E::get_uncached(self.0, ndx) } // Throws
    }

    /// `add(value)`
    ///
    /// # Safety
    /// The data of a string or binary value must be readable.
    pub(super) unsafe fn push(&mut self, mut value: E::V) {
        // SAFETY: same contract. The function takes a value of this type.
        let insert = unsafe { NodeFn::from_raw((&raw mut value).cast(), E::insert_fun()) };
        self.base().insert_with(self.len(), insert); // Throws
    }

    /// `get_ref()`
    pub(super) fn node_ref(&self) -> usize {
        self.base().node_ref()
    }
}
