//! `ArrayBlob`: bytes in one node, or in several if there are more than fit in one.

use core::ops::Range;

use super::child::{attach, Accessor, Child};
use crate::abi::array::Array;
use crate::abi::layout as L;

/// How many bytes one node can have.
const MAX_LEN: usize = L::ArrayBlob_max_binary_size;

/// If the context flag is set, the array has the refs of nodes with the bytes.
pub(super) struct Blob(Array);

impl Blob {
    /// Not attached, with the allocator of `array`.
    pub(super) fn beside(array: &Array) -> Self {
        Blob(array.sibling())
    }

    /// A new blob with the bytes of `data`, and a 0 after them if `add_zero` is set. Returns its ref.
    pub(super) fn create_with(array: &Array, data: &[u8], add_zero: bool) -> usize {
        let mut blob = Self::beside(array);
        blob.0.create_empty(L::NodeHeader_wtype_Ignore); // Throws
        blob.push(data, add_zero) // Throws
    }

    /// The bytes, if they are all in one node.
    pub(super) fn bytes(&self) -> &[u8] {
        assert!(!self.0.context_flag());
        &self.0.payload()[..self.0.len()]
    }

    /// Appends the bytes. Returns the ref, as [`replace`](Self::replace) does.
    fn push(&mut self, data: &[u8], add_zero: bool) -> usize {
        let len = self.0.len();
        self.replace(len..len, data, add_zero) // Throws
    }

    /// Puts `data`, and a 0 after it if `add_zero` is set, in place of `range`. The blob must be in one node. Returns the ref
    /// that it has then. If that is not the one of this accessor, a new node has the refs of all parts.
    pub(super) fn replace(&mut self, range: Range<usize>, data: &[u8], add_zero: bool) -> usize {
        let array = &mut self.0;
        let old_len = array.len();
        assert!(!array.context_flag() && range.start <= range.end && range.end <= old_len);
        let added = data.len() + usize::from(add_zero);
        let new_len = old_len - range.len() + added;
        if new_len > MAX_LEN {
            let mut parts = Blob::beside(array);
            parts.0.create(L::NodeHeader_type_HasRefs, true, 0, 0); // Throws
            parts.0.push(array.node_ref() as i64); // Throws
            return parts.replace_parts(range, old_len, data, add_zero); // Throws
        }
        let keeps_len = added == range.len();
        if keeps_len && array.is_read_only() && array.payload()[range.start..].starts_with(data) {
            return array.node_ref();
        }
        array.alloc(new_len, 1); // Throws
        let payload = array.payload_mut();
        if !keeps_len {
            payload.copy_within(range.end..old_len, range.start + added);
        }
        let gap = &mut payload[range.start..][..added];
        gap[..data.len()].copy_from_slice(data);
        gap[data.len()..].fill(0);
        array.node_ref()
    }

    /// As [`replace`](Self::replace), for a blob of `len` bytes that has parts. `range` must be empty and at the end, or
    /// everything. As in C++, a blob with parts gets no 0 at its end.
    fn replace_parts(&mut self, range: Range<usize>, len: usize, mut data: &[u8], add_zero: bool) -> usize {
        let array = &mut self.0;
        if range == (len..len) {
            let last_ndx = array.len() - 1;
            let mut last = Self::beside(array);
            attach(&mut last, array, last_ndx);
            let mut last = Child::new(&mut last, array, last_ndx);
            let first = data.split_off(..data.len().min(MAX_LEN - last.0.len())).unwrap_or_default();
            last.push(first, false); // Throws
            drop(last);
            while let Some(part) = data.split_off(..data.len().min(MAX_LEN)).filter(|part| !part.is_empty()) {
                let part = Self::create_with(array, part, false); // Throws
                array.push(part as i64); // Throws
            }
            return array.node_ref();
        }
        assert!(range == (0..len), "a blob with parts can only grow at the end");
        array.destroy_deep();
        Self::create_with(array, data, add_zero) // Throws
    }

    /// Puts `data`, and a 0 after it if `add_zero` is set, in place of everything, also if the blob has parts. Returns the ref
    /// that it has then.
    pub(super) fn replace_all(&mut self, data: &[u8], add_zero: bool) -> usize {
        if !self.0.context_flag() {
            return self.replace(0..self.0.len(), data, add_zero); // Throws
        }
        let part_len = |ndx| self.0.child(ndx).map_or(0, |part| part.header.size());
        let len = (0..self.0.len()).map(part_len).sum();
        self.replace_parts(0..len, len, data, add_zero) // Throws
    }
}

// SAFETY: this is what the array asks for.
unsafe impl Accessor for Blob {
    fn root(&self) -> &Array {
        &self.0
    }
    fn root_mut(&mut self) -> &mut Array {
        &mut self.0
    }
    unsafe fn init_from_ref(&mut self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { self.0.init_from_ref(r#ref) }
    }
}
