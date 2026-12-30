//! `BinaryColumn`, the B+-tree that has the changesets of a history. Here it is a `BPlusTree<BinaryData>`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ptr::NonNull;

use crate::bplustree::TreeRef;
use crate::bpt::{construct_tree, Bpt, Tree};
use crate::collection_parent::elem::BinE;
use crate::cxx::operator_new;

/// A `std::unique_ptr<BinaryColumn>` that is not null. `Option` has the layout of any.
#[repr(transparent)]
pub(super) struct ColumnBox(NonNull<u8>);

impl ColumnBox {
    /// `std::make_unique<BinaryColumn>(alloc)`
    ///
    /// # Safety
    /// `alloc` must be a valid allocator that outlives the column.
    pub(super) unsafe fn new(alloc: *const u8) -> Self {
        // SAFETY: same contract. The block has the size of the column.
        unsafe {
            let this = operator_new(BinE::TREE_SIZE); // Throws
            construct_tree::<BinE>(this, alloc);
            ColumnBox(NonNull::new_unchecked(this))
        }
    }

    pub(super) fn tree(&self) -> Tree<'_, BinE> {
        // SAFETY: the box owns the column.
        unsafe { Tree::from_ptr(self.0.as_ptr()) }
    }

    pub(super) fn tree_ref(&self) -> TreeRef<'_> {
        // SAFETY: the box owns the column.
        unsafe { TreeRef::from_ptr(self.0.as_ptr()) }
    }
}

impl Drop for ColumnBox {
    fn drop(&mut self) {
        // SAFETY: the box owns the column, which is not used again.
        unsafe { self.tree_ref().delete() }
    }
}
