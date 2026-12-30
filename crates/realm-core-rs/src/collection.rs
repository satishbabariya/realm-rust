//! Port of `realm/collection.cpp`: the `_impl` unresolved-link index helpers,
//! `get_collection_size_from_ref`, `Collection::get_any` (path queries into
//! nested Mixed collections), `CollectionBase::do_init_from_parent`,
//! and `CollectionBase::out_of_bounds`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) mod base;
pub(crate) mod unresolved;

use crate::alloc::AllocRef;
use crate::throw::{format, throw_out_of_bounds};
use core::ffi::CStr;

use crate::array::NodeView;
use crate::btree::BTree;
use crate::lst::key::KeyE;
use crate::table::objects::get_class_name;
use crate::table::Table;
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
/// The ref must be 0 or that of a collection in this allocator.
pub unsafe fn get_collection_size_from_ref(r#ref: usize, alloc: AllocRef) -> usize {
    if r#ref == 0 {
        return 0;
    }
    // SAFETY: same contract. Nothing changes the nodes here.
    collection_size(unsafe { NodeView::new(r#ref, alloc) })
}

fn collection_size(node: NodeView<'_>) -> usize {
    let (header, elements) = (node.header, node.elements());
    if header.is_inner_bptree_node() {
        // The last element of an inner node is the size of the tree, with a tag.
        elements.get(elements.len() - 1) as usize >> 1
    } else if header.has_refs() {
        // The first ref of a dictionary is that of the tree with the keys.
        node.child(0).map_or(0, collection_size)
    } else {
        elements.len()
    }
}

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
        Printable::bytes(class_name),
        Printable::bytes(property),
        Printable::Value(&path),
    ];
    throw_out_of_bounds(&format(c"%1 on %2 '%3.%4%5'", &args), index, size) // Throws
}
