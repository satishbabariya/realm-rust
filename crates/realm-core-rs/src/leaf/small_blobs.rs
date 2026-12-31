//! `ArraySmallBlobs`: the bytes of all elements in one blob.

use crate::alloc::AllocRef;
use core::ops::Range;

use super::blob::Blob;
use super::child::{attach, Accessor, Child};
use crate::array::{Array, NodeView};
use crate::abi::layout as L;
use crate::types::NodeRef;

const ENDS: usize = 0;
const BLOB: usize = 1;
const NULLS: usize = 2;

pub(crate) struct SmallBlobs {
    root: Array,
    /// Where each element ends in the blob.
    ends: Array,
    blob: Blob,
    /// 1 for null.
    nulls: Array,
    /// Texts have a 0 after the last byte.
    has_zero: bool,
}

impl SmallBlobs {
    /// Not attached, with the allocator of `array`.
    pub(super) fn beside(array: &Array, has_zero: bool) -> Self {
        let (root, ends, nulls) = (array.sibling(), array.sibling(), array.sibling());
        SmallBlobs { root, ends, blob: Blob::beside(array), nulls, has_zero }
    }

    pub(super) fn new(alloc: AllocRef, has_zero: bool) -> Self {
        Self::beside(&Array::new(alloc), has_zero)
    }

    /// The order in which this makes the nodes decides where they are.
    pub(super) fn create(&mut self) {
        self.root.create(L::NodeHeader_type_HasRefs, false, 0, 0); // Throws
        self.ends.create_empty(L::NodeHeader_wtype_Bits); // Throws
        self.root.push(self.ends.node_ref() as i64); // Throws
        self.blob.root_mut().create_empty(L::NodeHeader_wtype_Ignore); // Throws
        self.root.push(self.blob.root().node_ref() as i64); // Throws
        // The width is that for a null, which the first element does not have to be.
        self.nulls.create(L::NodeHeader_type_Normal, false, 0, 1); // Throws
        self.root.push(self.nulls.node_ref() as i64); // Throws
    }

    fn ends_mut(&mut self) -> Child<'_, Array> {
        Child::new(&mut self.ends, &mut self.root, ENDS)
    }

    fn blob_mut(&mut self) -> Child<'_, Blob> {
        Child::new(&mut self.blob, &mut self.root, BLOB)
    }

    fn nulls_mut(&mut self) -> Child<'_, Array> {
        Child::new(&mut self.nulls, &mut self.root, NULLS)
    }

    pub(super) fn len(&self) -> usize {
        self.ends.len()
    }

    fn start(&self, ndx: usize) -> usize {
        if ndx == 0 { 0 } else { self.ends.get(ndx - 1) as usize }
    }

    /// Where the bytes of the element are in the blob, with the 0.
    fn range(&self, ndx: usize) -> Range<usize> {
        self.start(ndx)..self.ends.get(ndx) as usize
    }

    pub(super) fn get(&self, ndx: usize) -> Option<&[u8]> {
        if self.nulls.get(ndx) != 0 {
            return None;
        }
        let Range { start, end } = self.range(ndx);
        Some(&self.blob.bytes()[start..end - usize::from(self.has_zero)])
    }

    /// Calls `visit` with the index and the value of each element in `range` until it returns false. Returns whether it never did.
    pub(super) fn try_each<'a>(&'a self, mut range: Range<usize>, mut visit: impl FnMut(usize, Option<&'a [u8]>) -> bool) -> bool {
        assert!(range.end <= self.len());
        let (ends, nulls, bytes) = (self.ends.elements(), self.nulls.elements(), self.blob.bytes());
        let has_zero = usize::from(self.has_zero);
        let mut start = self.start(range.start);
        range.all(|ndx| {
            let end = ends.get(ndx) as usize;
            let value = (nulls.get(ndx) == 0).then(|| &bytes[start..end - has_zero]);
            start = end;
            visit(ndx, value)
        })
    }

    fn stored_len(&self, value: Option<&[u8]>) -> usize {
        value.map_or(0, <[u8]>::len) + usize::from(self.has_zero)
    }

    fn replace_bytes(&mut self, range: Range<usize>, value: Option<&[u8]>) {
        let has_zero = self.has_zero;
        self.blob_mut().replace(range, value.unwrap_or_default(), has_zero); // Throws
    }

    /// Adds `difference` to the ends of the elements from `ndx` on.
    fn shift_ends(&mut self, ndx: usize, difference: i64) {
        if difference == 0 {
            return;
        }
        let mut ends = self.ends_mut();
        for i in ndx..ends.len() {
            let end = ends.get(i) + difference;
            ends.set(i, end); // Throws
        }
    }

    pub(super) fn push(&mut self, value: Option<&[u8]>) {
        let blob_len = self.blob.root().len();
        let end = self.start(self.len()) + self.stored_len(value);
        self.replace_bytes(blob_len..blob_len, value); // Throws
        self.ends_mut().push(end as i64); // Throws
        self.nulls_mut().push(value.is_none().into()); // Throws
    }

    pub(super) fn set(&mut self, ndx: usize, value: Option<&[u8]>) {
        let old = self.range(ndx);
        let difference = self.stored_len(value) as i64 - old.len() as i64;
        self.replace_bytes(old, value); // Throws
        self.shift_ends(ndx, difference); // Throws
        self.nulls_mut().set(ndx, value.is_none().into()); // Throws
    }

    pub(super) fn insert(&mut self, ndx: usize, value: Option<&[u8]>) {
        let start = self.start(ndx);
        let stored_len = self.stored_len(value);
        self.replace_bytes(start..start, value); // Throws
        self.ends_mut().insert(ndx, (start + stored_len) as i64); // Throws
        self.shift_ends(ndx + 1, stored_len as i64); // Throws
        self.nulls_mut().insert(ndx, value.is_none().into()); // Throws
    }

    pub(super) fn remove(&mut self, ndx: usize) {
        let old = self.range(ndx);
        let len = old.len() as i64;
        self.blob_mut().replace(old, &[], false); // Throws
        self.ends_mut().remove(ndx); // Throws
        self.shift_ends(ndx, -len); // Throws
        self.nulls_mut().remove(ndx); // Throws
    }

    pub(super) fn truncate(&mut self, len: usize) {
        let blob_len = self.start(len);
        self.ends_mut().truncate(len); // Throws
        self.blob_mut().root_mut().truncate(blob_len); // Throws
        self.nulls_mut().truncate(len); // Throws
    }

    /// The order decides where the next nodes are.
    pub(super) fn clear(&mut self) {
        self.blob_mut().root_mut().truncate(0); // Throws
        self.ends_mut().truncate(0); // Throws
        self.nulls_mut().truncate(0); // Throws
    }

    /// Frees the nodes. The order decides which free blocks are used next.
    pub(super) fn destroy(&mut self) {
        self.blob.root_mut().destroy();
        self.ends.destroy();
        self.nulls.destroy();
        self.root.destroy();
    }

    /// The first element of `range` that is `value`.
    pub(super) fn find(&self, value: Option<&[u8]>, mut range: Range<usize>) -> Option<usize> {
        let Some(value) = value else { return self.nulls.find(1, range) };
        let (len, bytes) = (value.len() + usize::from(self.has_zero), self.blob.bytes());
        let mut end = self.start(range.start);
        range.find(|&ndx| {
            let start = core::mem::replace(&mut end, self.ends.get(ndx) as usize);
            end - start == len && self.nulls.get(ndx) == 0 && bytes[start..].starts_with(value)
        })
    }

    /// The bytes of the element, with the 0, of a leaf at this node.
    pub(super) fn get_in(node: NodeView<'_>, ndx: usize) -> Option<&[u8]> {
        let part = |ndx| node.child(ndx).expect("there are three nodes");
        if part(NULLS).elements().get(ndx) != 0 {
            return None;
        }
        let ends = part(ENDS).elements();
        let start = if ndx == 0 { 0 } else { ends.get(ndx - 1) as usize };
        Some(&part(BLOB).payload[start..ends.get(ndx) as usize])
    }
}

impl Accessor for SmallBlobs {
    fn root(&self) -> &Array {
        &self.root
    }
    fn root_mut(&mut self) -> &mut Array {
        &mut self.root
    }
    fn init_from_ref(&mut self, r#ref: NodeRef) {
        self.root.init_from_ref(r#ref);
        attach(&mut self.ends, &self.root, ENDS);
        attach(&mut self.blob, &self.root, BLOB);
        attach(&mut self.nulls, &self.root, NULLS);
    }
}
