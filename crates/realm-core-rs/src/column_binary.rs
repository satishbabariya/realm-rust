//! Port of `upstream/src/realm/column_binary.cpp`:
//! `BinaryColumn::get_at(size_t ndx, size_t& pos) const noexcept`, the
//! chunked read used for history changesets.
//!
//! `BinaryColumn` is a `BPlusTree<BinaryData>`. Inside the cached leaf
//! range the call goes straight to the leaf cache's `ArrayBinary::get_at`;
//! otherwise `m_root->bptree_access(ndx, func)` runs a lambda capturing
//! `{&value, &pos}` that calls `ArrayBinary::get_at` on the leaf (the
//! `ArrayBinary` base of `LeafNode`). `REALM_ASSERT_3` is compiled out.
//! `FunctionRef` (object pointer, trampoline) travels in two registers.
//!
//! Only sync code calls this, so no trace reaches it; history.cpp links it
//! through object-store's dictionary.o. The unwind probe checks it.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::array_binary::get_at as array_binary_get_at;
use crate::bpt::n_bptree_access;
pub use crate::types::BinaryData;
use crate::types::FunctionRef;

const _: () = assert!(L::BPlusTreeBinary_LeafNode_NODE_BASE == 0);

/// What the lambda captures.
#[repr(C)]
struct Capture {
    value: *mut BinaryData,
    pos: *mut usize,
}

/// The lambda's `FunctionRef` trampoline: `value = leaf->get_at(ndx, pos)`.
///
/// # Safety
/// `obj` must point to a [`Capture`] of valid pointers, and `node` to an attached
/// leaf of a binary column with more than `ndx_in_leaf` elements.
unsafe extern "C-unwind" fn access_cb(obj: *mut u8, node: *mut u8, ndx_in_leaf: usize) {
    // SAFETY: the leaf's array is inside the node object.
    unsafe {
        let cap = &*obj.cast::<Capture>();
        let leaf = node.add(L::BPlusTreeBinary_LeafNode_ARRAY_BASE);
        *cap.value = array_binary_get_at(leaf, ndx_in_leaf, cap.pos);
    }
}

/// # Safety
/// `this` must be an attached `BinaryColumn` with more than `ndx` elements, and `pos`
/// must be valid. `*pos` must be 0 or what the last call for `ndx` left there.
#[export_name = "_ZNK5realm12BinaryColumn6get_atEmRm"]
pub unsafe extern "C" fn binary_column_get_at(this: *const u8, ndx: usize, pos: *mut usize) -> BinaryData {
    // SAFETY: the cached leaf is attached if its range is not empty, and the root of
    // an attached column is a live node.
    unsafe {
        let begin = *this.add(L::BPlusTreeBase_m_cached_leaf_begin).cast::<usize>();
        let end = *this.add(L::BPlusTreeBase_m_cached_leaf_end).cast::<usize>();
        if (begin..end).contains(&ndx) {
            let leaf = this.add(L::BPlusTreeBinary_m_leaf_cache + L::BPlusTreeBinary_LeafNode_ARRAY_BASE);
            return array_binary_get_at(leaf, ndx - begin, pos);
        }
        let mut value = BinaryData::NULL;
        let mut cap = Capture { value: &mut value, pos };
        let root = *this.add(L::BPlusTreeBase_m_root).cast::<*mut u8>();
        n_bptree_access(root, ndx, FunctionRef { obj: (&raw mut cap).cast(), call: access_cb as *const u8 });
        value
    }
}
