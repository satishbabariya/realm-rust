//! `ArrayBigBlobs`: a blob for each element.

use core::ops::Range;

use super::blob::Blob;
use super::child::{attach, Accessor, Child};
use crate::abi::array::Array;
use crate::abi::layout as L;

/// The refs of the blobs, or 0 for null.
pub(crate) struct BigBlobs {
    array: Array,
    /// Texts have a 0 after the last byte.
    has_zero: bool,
}

impl BigBlobs {
    /// Not attached, with the allocator of `array`.
    pub(super) fn beside(array: &Array, has_zero: bool) -> Self {
        BigBlobs { array: array.sibling(), has_zero }
    }

    pub(super) fn create(&mut self) {
        self.array.create(L::NodeHeader_type_HasRefs, true, 0, 0) // Throws
    }

    pub(super) fn len(&self) -> usize {
        self.array.len()
    }

    /// `None` also for a value that is in several nodes, which only [`chunk`](Self::chunk) can read.
    pub(super) fn get(&self, ndx: usize) -> Option<&[u8]> {
        let blob = self.array.child(ndx)?;
        let len = blob.header.size();
        (!blob.header.context_flag()).then(|| &blob.payload[..len - usize::from(self.has_zero)])
    }

    pub(super) fn is_null(&self, ndx: usize) -> bool {
        self.array.get(ndx) == 0
    }

    /// The ref to store for `value`.
    fn store(&self, value: Option<&[u8]>) -> i64 {
        value.map_or(0, |value| Blob::create_with(&self.array, value, self.has_zero) as i64) // Throws
    }

    pub(super) fn push(&mut self, value: Option<&[u8]>) {
        self.insert(self.len(), value) // Throws
    }

    pub(super) fn insert(&mut self, ndx: usize, value: Option<&[u8]>) {
        let r#ref = self.store(value); // Throws
        self.array.insert(ndx, r#ref) // Throws
    }

    pub(super) fn set(&mut self, ndx: usize, value: Option<&[u8]>) {
        let r#ref = match value {
            Some(value) if !self.is_null(ndx) => {
                let mut blob = Blob::beside(&self.array);
                attach(&mut blob, &self.array, ndx);
                let mut blob = Child::new(&mut blob, &mut self.array, ndx);
                blob.replace_all(value, self.has_zero) as i64 // Throws
            }
            Some(_) => self.store(value), // Throws
            None => {
                drop(self.array.disown(ndx));
                0
            }
        };
        self.array.set(ndx, r#ref) // Throws
    }

    pub(super) fn remove(&mut self, ndx: usize) {
        drop(self.array.disown(ndx));
        self.array.remove(ndx) // Throws
    }

    pub(super) fn truncate(&mut self, len: usize) {
        self.array.truncate_deep(len) // Throws
    }

    /// The first element of `range` that is `value`. As in C++, a value that is in several nodes is never found.
    pub(super) fn find(&self, value: Option<&[u8]>, mut range: Range<usize>) -> Option<usize> {
        match value {
            Some(_) => range.find(|&ndx| self.get(ndx) == value),
            None => range.find(|&ndx| self.is_null(ndx)),
        }
    }
}

// SAFETY: this is what the array asks for.
unsafe impl Accessor for BigBlobs {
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
