//! `ArrayStringShort`: texts of at most 63 bytes, in blocks of the same size.

use core::ops::Range;

use super::child::Accessor;
use crate::abi::array::{Array, ArrayCell, NodeView};
use crate::abi::layout as L;
use crate::short_string::{block_width, decode, encode, widen};

/// The width of the array is that of a block in bytes. At width 0, every element is the default.
pub(crate) struct ShortTexts {
    array: Array,
    /// If this is not set, null is the same as "".
    nullable: bool,
}

impl ShortTexts {
    /// # Safety
    /// As for [`Array::new`].
    pub(crate) unsafe fn new(alloc: *const u8, nullable: bool) -> Self {
        // SAFETY: same contract.
        ShortTexts { array: unsafe { Array::new(alloc) }, nullable }
    }

    /// The array, for code that needs only that.
    ///
    /// # Safety
    /// `this` must be constructed, stay in place during `'a`, and be in a cell.
    pub(crate) unsafe fn as_cell<'a>(this: *mut Self) -> &'a ArrayCell {
        // SAFETY: same contract. `ArrayCell` is a transparent cell with an `Array`.
        unsafe { &*(&raw mut (*this).array).cast() }
    }

    pub(crate) fn create(&mut self) {
        self.array.create_empty(L::NodeHeader_wtype_Multiply) // Throws
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.array.len()
    }

    /// The text as this sees it.
    fn normalized<'a>(&self, value: Option<&'a [u8]>) -> Option<&'a [u8]> {
        if self.nullable { value } else { Some(value.unwrap_or_default()) }
    }

    #[inline]
    /// The element of a leaf at `node` in which a text can be null.
    pub(super) fn get_in(node: NodeView<'_>, ndx: usize) -> Option<&[u8]> {
        match node.header.width() {
            0 => None,
            width => decode(&node.payload[ndx * width..][..width]),
        }
    }

    pub(crate) fn get(&self, ndx: usize) -> Option<&[u8]> {
        assert!(ndx < self.len());
        let value = match self.array.width() {
            0 => None,
            width => decode(&self.array.payload()[ndx * width..][..width]),
        };
        self.normalized(value)
    }

    pub(crate) fn set(&mut self, ndx: usize, value: Option<&[u8]>) {
        let len = self.len();
        assert!(ndx < len);
        let old_width = self.array.width();
        if old_width == 0 && self.normalized(value) == self.normalized(None) {
            return; // Every element has this value
        }
        let value_len = value.map_or(0, <[u8]>::len);
        if old_width <= value_len {
            // The block has the text and one more byte.
            let width = block_width(value_len + 1);
            self.array.alloc(len, width); // Throws
            widen(&mut self.array.payload_mut()[..len * width], old_width, width);
        } else if self.array.is_read_only() && self.get(ndx) == value {
            return;
        }
        let width = self.array.width();
        encode(&mut self.array.payload_mut()[ndx * width..][..width], value); // Throws
    }

    pub(crate) fn insert(&mut self, ndx: usize, value: Option<&[u8]>) {
        let (len, width) = (self.len(), self.array.width());
        assert!(ndx <= len);
        self.array.alloc(len + 1, width); // Throws
        self.array.payload_mut().copy_within(ndx * width..len * width, (ndx + 1) * width);
        self.set(ndx, value); // Throws
    }

    pub(crate) fn push(&mut self, value: Option<&[u8]>) {
        self.insert(self.len(), value) // Throws
    }

    pub(crate) fn remove(&mut self, ndx: usize) {
        let (len, width) = (self.len(), self.array.width());
        assert!(ndx < len);
        self.array.payload_mut().copy_within((ndx + 1) * width..len * width, ndx * width); // Throws
        self.array.set_len(len - 1);
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        self.array.truncate(len) // Throws
    }

    /// The first element of `range` that is `value`. At width 0 this is the first one of `range`, also if that is empty, as in
    /// C++.
    pub(crate) fn find(&self, value: Option<&[u8]>, mut range: Range<usize>) -> Option<usize> {
        let value = self.normalized(value);
        if self.array.width() == 0 {
            return (value == self.normalized(None) && range.start < self.len()).then_some(range.start);
        }
        range.find(|&ndx| self.get(ndx) == value)
    }
}

// SAFETY: this is what the array asks for.
unsafe impl Accessor for ShortTexts {
    fn root(&self) -> &Array {
        &self.array
    }
    fn root_mut(&mut self) -> &mut Array {
        &mut self.array
    }
    unsafe fn init_from_ref(&mut self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { self.array.init_from_ref(r#ref) }
    }
}
