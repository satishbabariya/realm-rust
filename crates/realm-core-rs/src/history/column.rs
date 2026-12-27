//! The header-inline members of `BinaryColumn`, the B+-tree that has the changesets of a history,
//! with its vtable and typeinfo.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ptr::{null, NonNull};

use super::si_class_typeinfo;
use crate::abi::layout as L;
use crate::abi::vtable::{address_point, Slot};
use crate::bplustree::TreeRef;
use crate::bpt::{construct_tree, tree_d1, Bpt, Tree};
use crate::collection_parent::elem::BinE;
use crate::cxx::{operator_delete, operator_new};

const _: () = assert!(L::BinaryColumn_SIZE == BinE::TREE_SIZE);

/// A `std::unique_ptr<BinaryColumn>` that is not null. `Option` has the layout of any.
#[repr(transparent)]
pub(super) struct ColumnBox(NonNull<u8>);

impl ColumnBox {
    /// `std::make_unique<BinaryColumn>(alloc)`
    ///
    /// # Safety
    /// `alloc` must be a valid allocator that outlives the column.
    pub(super) unsafe fn new(alloc: *const u8) -> Self {
        // SAFETY: same contract. The block has the size of the column, whose vptr is at the start.
        unsafe {
            let this = operator_new(L::BinaryColumn_SIZE); // Throws
            construct_tree::<BinE>(this, alloc);
            this.cast::<*const u8>().write(address_point(&BINARY_COLUMN_VTABLE));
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

/// `BinaryColumn::~BinaryColumn()`
///
/// # Safety
/// `this` must be a constructed `BinaryColumn` that is not used again.
#[export_name = "_ZN5realm12BinaryColumnD2Ev"]
pub unsafe extern "C-unwind" fn binary_column_d2(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { tree_d1(this) }
}

/// # Safety
/// As for [`binary_column_d2`].
#[export_name = "_ZN5realm12BinaryColumnD1Ev"]
pub unsafe extern "C-unwind" fn binary_column_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { binary_column_d2(this) }
}

/// # Safety
/// As for [`binary_column_d2`]. The column must be from `operator new`.
#[export_name = "_ZN5realm12BinaryColumnD0Ev"]
pub unsafe extern "C-unwind" fn binary_column_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        binary_column_d2(this);
        operator_delete(this, L::BinaryColumn_SIZE);
    }
}

#[export_name = "_ZTSN5realm12BinaryColumnE"]
pub static BINARY_COLUMN_TYPEINFO_NAME: [u8; 23] = *b"N5realm12BinaryColumnE\0";

#[export_name = "_ZTIN5realm12BinaryColumnE"]
pub static BINARY_COLUMN_TYPEINFO: [Slot; 3] = {
    extern "C" {
        #[link_name = "_ZTIN5realm9BPlusTreeINS_10BinaryDataEEE"]
        static TYPEINFO_BPTREE_BINARY: u8;
    }
    si_class_typeinfo(BINARY_COLUMN_TYPEINFO_NAME.as_ptr(), &raw const TYPEINFO_BPTREE_BINARY)
};

/// The class overrides only the destructor of `BPlusTree<BinaryData>`.
#[export_name = "_ZTVN5realm12BinaryColumnE"]
pub static BINARY_COLUMN_VTABLE: [Slot; 11] = {
    extern "C" {
        #[link_name = "_ZN5realm9BPlusTreeINS_10BinaryDataEE5eraseEm"]
        fn erase();
        #[link_name = "_ZN5realm9BPlusTreeINS_10BinaryDataEE5clearEv"]
        fn clear();
        #[link_name = "_ZN5realm9BPlusTreeINS_10BinaryDataEE4swapEmm"]
        fn swap();
        #[link_name = "_ZN5realm9BPlusTreeINS_10BinaryDataEE16create_leaf_nodeEv"]
        fn create_leaf_node();
        #[link_name = "_ZN5realm9BPlusTreeINS_10BinaryDataEE14init_leaf_nodeEm"]
        fn init_leaf_node();
        #[link_name = "_ZN5realm9BPlusTreeINS_10BinaryDataEE10cache_leafENS_6MemRefE"]
        fn cache_leaf();
        #[link_name = "_ZN5realm9BPlusTreeINS_10BinaryDataEE12replace_rootESt10unique_ptrINS_13BPlusTreeNodeESt14default_deleteIS4_EE"]
        fn replace_root();
    }
    [
        Slot(null()),
        Slot(BINARY_COLUMN_TYPEINFO.as_ptr().cast()),
        Slot(binary_column_d1 as *const u8),
        Slot(binary_column_d0 as *const u8),
        Slot(erase as *const u8),
        Slot(clear as *const u8),
        Slot(swap as *const u8),
        Slot(create_leaf_node as *const u8),
        Slot(init_leaf_node as *const u8),
        Slot(cache_leaf as *const u8),
        Slot(replace_root as *const u8),
    ]
};
