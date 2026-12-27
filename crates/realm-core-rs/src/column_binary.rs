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

use core::mem::offset_of;

use crate::abi::layout as L;
use crate::array_binary::get_at as array_binary_get_at;
use crate::bplustree::{NodeFn, NodeRef, TreeRef};
use crate::bpt::Tree;
use crate::collection_parent::elem::BinE;
pub use crate::types::BinaryData;

const _: () = assert!(L::BPlusTreeBinary_LeafNode_NODE_BASE == 0);

/// # Safety
/// `this` must be an attached `BinaryColumn` with more than `ndx` elements, and `pos`
/// must be valid. `*pos` must be 0 or what the last call for `ndx` left there.
#[export_name = "_ZNK5realm12BinaryColumn6get_atEmRm"]
pub unsafe extern "C" fn binary_column_get_at(this: *const u8, ndx: usize, pos: *mut usize) -> BinaryData {
    // SAFETY: same contract. The leaf array is inside the node, and the cached leaf is attached if
    // it has elements.
    unsafe {
        let tree = TreeRef::from_ptr(this.cast_mut());
        if let Some(ndx_in_leaf) = tree.index_in_cached_leaf(ndx) {
            let leaf = this.add(L::BPlusTreeBinary_m_leaf_cache + L::BPlusTreeBinary_LeafNode_ARRAY_BASE);
            return array_binary_get_at(leaf, ndx_in_leaf, pos);
        }
        let mut value = BinaryData::NULL;
        let mut get = |leaf: NodeRef<'_>, ndx_in_leaf| {
            let leaf = leaf.as_ptr().add(L::BPlusTreeBinary_LeafNode_ARRAY_BASE);
            value = array_binary_get_at(leaf, ndx_in_leaf, pos);
        };
        tree.access(ndx, NodeFn::new(&mut get));
        value
    }
}

/// `BinaryIterator`: gives the chunks of an element of a column. The default one has none.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BinaryIterator<'a> {
    end_of_data: bool,
    column: Option<Tree<'a, BinE>>,
    ndx: usize,
    pos: usize,
    /// The element, in an iterator without a column.
    binary: BinaryData,
}
const _: () = {
    assert!(size_of::<BinaryIterator>() == L::BinaryIterator_SIZE);
    assert!(offset_of!(BinaryIterator, end_of_data) == L::BinaryIterator_m_end_of_data);
    assert!(offset_of!(BinaryIterator, column) == L::BinaryIterator_m_binary_col);
    assert!(offset_of!(BinaryIterator, ndx) == L::BinaryIterator_m_ndx);
    assert!(offset_of!(BinaryIterator, pos) == L::BinaryIterator_m_pos);
    assert!(offset_of!(BinaryIterator, binary) == L::BinaryIterator_m_binary);
};

impl<'a> BinaryIterator<'a> {
    pub(crate) const EMPTY: Self =
        BinaryIterator { end_of_data: false, column: None, ndx: 0, pos: 0, binary: BinaryData::NULL };

    /// # Safety
    /// `column` must be a `BinaryColumn` with more than `ndx` elements, and must not change during
    /// `'a`.
    pub(crate) unsafe fn new(column: Tree<'a, BinE>, ndx: usize) -> Self {
        BinaryIterator { column: Some(column), ndx, ..Self::EMPTY }
    }

    /// `get_next()`: the next chunk, which is empty after the last.
    pub(crate) fn get_next(&mut self) -> &'a [u8] {
        if self.end_of_data {
            return &[];
        }
        // SAFETY: `new` requires the column to have the element and its data to stay as it is.
        unsafe {
            let chunk = match self.column {
                Some(column) => {
                    let chunk = binary_column_get_at(column.as_ptr(), self.ndx, &mut self.pos);
                    self.end_of_data = self.pos == 0;
                    chunk
                }
                None => {
                    self.end_of_data = !self.binary.is_null();
                    self.binary
                }
            };
            if chunk.is_null() {
                &[]
            } else {
                core::slice::from_raw_parts(chunk.data, chunk.size)
            }
        }
    }
}
