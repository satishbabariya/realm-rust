//! Port of `realm/collection.cpp`: the `_impl` unresolved-link index helpers,
//! `get_collection_size_from_ref`, `Collection::get_any` (path queries into
//! nested Mixed collections), `CollectionBase::do_init_from_parent`,
//! and `CollectionBase::out_of_bounds`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) mod base;
pub(crate) mod unresolved;

use crate::throw::{format, throw_out_of_bounds};
use core::ffi::CStr;
use core::mem::offset_of;

use crate::abi::array::LocalArray;
use crate::abi::layout as L;
use crate::btree::BTree;
use crate::group::Group;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::lst::key::KeyE;
use crate::path_element::{Path};
use crate::table::objects::get_class_name;
use crate::table::Table;
use crate::to_string::{string_printable};
pub use crate::types::Mixed;
use crate::types::Printable;
use base::CollectionBase;
use unresolved::is_unresolved;

// ---------------------------------------------------------------------------
// _impl helpers
// ---------------------------------------------------------------------------

/// `_impl::virtual2real(tree, ndx)`
pub(crate) fn to_real_index(keys: &BTree<KeyE>, ndx: usize) -> usize {
    if !keys.context_flag() {
        return ndx;
    }
    let (mut visited, mut unresolved) = (0, 0);
    // Throws
    keys.all(|key| {
        if visited == ndx {
            return false;
        }
        visited += 1;
        unresolved += usize::from(is_unresolved(key));
        true
    });
    ndx.wrapping_sub(unresolved)
}

/// `_impl::check_for_last_unresolved(tree)`: clears the flag of the tree if it has no unresolved links any more.
pub(crate) fn check_for_last_unresolved(keys: &BTree<KeyE>) {
    // Throws
    if keys.all(|key| !is_unresolved(key)) {
        keys.set_context_flag(false);
    }
}

/// `size_t _impl::get_collection_size_from_ref(ref_type, Allocator&)`
///
/// # Safety
/// `alloc` must be a valid allocator, and the ref 0 or that of a collection in it.
pub unsafe fn get_collection_size_from_ref(r#ref: usize, alloc: *const u8) -> usize {
    if r#ref == 0 {
        return 0;
    }
    // SAFETY: same contract. The first ref of a dictionary is that of the tree with the keys.
    unsafe {
        let array = LocalArray::new(alloc);
        let node = array.as_ptr();
        node.init_from_ref(r#ref);
        if node.is_inner_bptree_node() {
            // The last element of an inner node is the size of the tree, with a tag.
            array.get(array.len() - 1) as usize >> 1
        } else if node.has_refs() {
            get_collection_size_from_ref(array.get_ref(0), alloc)
        } else {
            array.len()
        }
    }
}

// ---------------------------------------------------------------------------
// Collection
// ---------------------------------------------------------------------------

/// `Collection::QueryCtrlBlock`: a path into nested collections, and what is found for it.
#[repr(C)]
pub struct QueryCtrlBlock {
    path: Path,
    /// The values for each time that the end of the path is reached.
    matches: StdVec<LocalVec<Mixed>>,
    path_only_unary_keys: bool,
    alloc: *const u8,
    group: *const Group,
}
const _: () = {
    assert!(size_of::<QueryCtrlBlock>() == L::QueryCtrlBlock_SIZE);
    assert!(offset_of!(QueryCtrlBlock, path) == L::QueryCtrlBlock_path);
    assert!(offset_of!(QueryCtrlBlock, matches) == L::QueryCtrlBlock_matches);
    assert!(offset_of!(QueryCtrlBlock, path_only_unary_keys) == L::QueryCtrlBlock_path_only_unary_keys);
    assert!(offset_of!(QueryCtrlBlock, alloc) == L::QueryCtrlBlock_alloc);
    assert!(offset_of!(QueryCtrlBlock, group) == L::QueryCtrlBlock_group);
};

// ---------------------------------------------------------------------------
// CollectionBase
// ---------------------------------------------------------------------------

/// `void CollectionBase::out_of_bounds(const char*, size_t, size_t) const`: throws `OutOfBounds` with
/// the place of the collection.
pub(crate) fn out_of_bounds(this: &dyn CollectionBase, msg: &CStr, index: usize, size: usize) -> ! {
    let mut path = this.short_path(); // Throws
    path.erase_first(); // Throws
    let property = this.property_name(); // Throws
    let obj = this.obj();
    // SAFETY: the table of the object is alive.
    let class_name = get_class_name(unsafe { Table::from_ref(&obj.table_ref()) }); // Throws
    let type_name = this.collection_type().name();
    let args = [
        Printable::bytes(msg.to_bytes()),
        Printable::bytes(type_name),
        string_printable(class_name),
        string_printable(property),
        Printable::Value(&path),
    ];
    throw_out_of_bounds(&format(c"%1 on %2 '%3.%4%5'", &args), index, size) // Throws
}
