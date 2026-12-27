//! `BPlusTree<T>` for the functions of a table that make one, for a list in a column.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::marker::PhantomData;

use super::Table;
use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::bplustree::{base_bptree_insert, base_create, base_init_from_ref, FRef};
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
    unsafe { with_tree(t, |tree| base_init_from_ref(tree, r#ref), f) } // Throws
}

/// Runs `f` with a new tree, whose nodes stay in the file.
pub(super) fn with_new_tree<E: Elem, R>(t: &Table, f: impl FnOnce(&mut Tree<E>) -> R) -> R {
    // SAFETY: this attaches the tree.
    unsafe { with_tree(t, |tree| base_create(tree), f) } // Throws
}

impl<E: Elem> Tree<E> {
    /// `m_size`
    fn size(&self) -> *mut usize {
        // SAFETY: the tree has the field at this offset.
        unsafe { self.0.add(L::BPlusTreeBase_m_size).cast() }
    }

    pub(super) fn len(&self) -> usize {
        // SAFETY: the tree is alive.
        unsafe { *self.size() }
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
        let len = self.len();
        let insert = FRef::new((&raw mut value).cast(), E::insert_fun());
        // SAFETY: same contract. The function takes a value of this type.
        unsafe {
            base_bptree_insert(self.0, len, insert); // Throws
            *self.size() = len + 1;
        }
    }

    /// `get_ref()`
    pub(super) fn node_ref(&self) -> usize {
        const NODE_GET_REF: usize = 0x20;
        // SAFETY: the tree is attached, so it has a root. The slot is that of `get_ref`.
        unsafe {
            let root = *self.0.add(L::BPlusTreeBase_m_root).cast::<*const u8>();
            vtable_fn::<unsafe extern "C-unwind" fn(*const u8) -> usize>(root, NODE_GET_REF)(root)
        }
    }
}
