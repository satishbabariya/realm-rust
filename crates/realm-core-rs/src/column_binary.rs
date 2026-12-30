//! `BinaryIterator`: gives the bytes of a changeset, which can be in more than one node.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::btree::BTree;
use crate::collection_parent::elem::BinE;

/// The chunks of an element of a column. The default one has none.
#[derive(Clone, Copy)]
pub(crate) struct BinaryIterator<'a> {
    /// The column and the index there, or `None` after the last chunk.
    element: Option<(&'a BTree<BinE>, usize)>,
    /// Where the next chunk starts.
    start: usize,
}

impl<'a> BinaryIterator<'a> {
    pub(crate) const EMPTY: Self = BinaryIterator { element: None, start: 0 };

    /// # Safety
    /// `column` must have more than `ndx` elements, and must not change during `'a`.
    pub(crate) unsafe fn new(column: &'a BTree<BinE>, ndx: usize) -> Self {
        BinaryIterator { element: Some((column, ndx)), start: 0 }
    }

    /// `get_next()`: the next chunk, which is empty after the last.
    pub(crate) fn get_next(&mut self) -> &'a [u8] {
        let Some((column, ndx)) = self.element else { return &[] };
        let (chunk, next) = column.chunk(ndx, self.start).unwrap_or_default();
        self.start = next;
        if next == 0 {
            self.element = None;
        }
        chunk
    }
}
