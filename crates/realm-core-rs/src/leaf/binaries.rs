//! `ArrayBinary`: binary values, which can be null.

use core::mem;
use core::ops::Range;

use super::big_blobs::BigBlobs;
use super::child::Accessor;
use super::small_blobs::SmallBlobs;
use crate::abi::array::{Array, NodeView};

/// The length up to which a value can be in a [`SmallBlobs`]. The leaf changes to [`BigBlobs`] when it gets a longer one, and
/// never back.
const MAX_SMALL: usize = 64;

/// The context flag of the node says which of them it is.
pub(crate) enum Binaries {
    Small(SmallBlobs),
    Big(BigBlobs),
}

/// Runs the same code for both.
macro_rules! both {
    ($leaf:expr, $blobs:ident => $result:expr) => {
        match $leaf {
            Binaries::Small($blobs) => $result,
            Binaries::Big($blobs) => $result,
        }
    };
}

impl Binaries {
    /// # Safety
    /// As for [`Array::new`].
    pub(crate) unsafe fn new(alloc: *const u8) -> Self {
        // SAFETY: same contract.
        Binaries::Small(unsafe { SmallBlobs::new(alloc, false) })
    }

    /// The leaf must not have been attached before.
    pub(crate) fn create(&mut self) {
        both!(self, blobs => blobs.create()) // Throws
    }

    pub(crate) fn len(&self) -> usize {
        both!(self, blobs => blobs.len())
    }

    /// `None` also for a value of more than 16 MB, which only [`chunk`](Self::chunk) can read.
    pub(crate) fn get(&self, ndx: usize) -> Option<&[u8]> {
        both!(self, blobs => blobs.get(ndx))
    }

    pub(crate) fn is_null(&self, ndx: usize) -> bool {
        match self {
            Binaries::Small(blobs) => blobs.get(ndx).is_none(),
            Binaries::Big(blobs) => blobs.is_null(ndx),
        }
    }

    /// As [`BigBlobs::chunk`].
    pub(crate) fn chunk(&self, ndx: usize, start: usize) -> Option<(&[u8], usize)> {
        match self {
            Binaries::Small(blobs) => blobs.get(ndx).map(|value| (value, 0)),
            Binaries::Big(blobs) => blobs.chunk(ndx, start),
        }
    }

    /// Changes the leaf to one that can have `value`. The order in which this makes and frees the nodes decides where they are.
    fn make_room_for(&mut self, value: Option<&[u8]>) {
        let Binaries::Small(old) = self else { return };
        if value.is_none_or(|value| value.len() <= MAX_SMALL) {
            return;
        }
        let mut new = BigBlobs::beside(old.root(), false);
        new.create(); // Throws
        (0..old.len()).for_each(|ndx| new.push(old.get(ndx))); // Throws
        let parent = old.root().parent();
        old.destroy();
        // SAFETY: the new leaf takes the place of the old one.
        unsafe { new.root_mut().set_parent(parent) };
        new.root_mut().update_parent(); // Throws
        *self = Binaries::Big(new);
    }

    pub(crate) fn push(&mut self, value: Option<&[u8]>) {
        self.make_room_for(value); // Throws
        both!(self, blobs => blobs.push(value)) // Throws
    }

    pub(crate) fn set(&mut self, ndx: usize, value: Option<&[u8]>) {
        self.make_room_for(value); // Throws
        both!(self, blobs => blobs.set(ndx, value)) // Throws
    }

    pub(crate) fn insert(&mut self, ndx: usize, value: Option<&[u8]>) {
        self.make_room_for(value); // Throws
        both!(self, blobs => blobs.insert(ndx, value)) // Throws
    }

    pub(crate) fn remove(&mut self, ndx: usize) {
        both!(self, blobs => blobs.remove(ndx)) // Throws
    }

    pub(crate) fn clear(&mut self) {
        match self {
            Binaries::Small(blobs) => blobs.clear(), // Throws
            Binaries::Big(blobs) => blobs.truncate(0), // Throws
        }
    }

    pub(crate) fn move_to(&mut self, dst: &mut Self, ndx: usize) {
        (ndx..self.len()).for_each(|ndx| dst.push(self.get(ndx))); // Throws
        both!(self, blobs => blobs.truncate(ndx)) // Throws
    }

    /// The first element of `range` that is `value`.
    pub(crate) fn find(&self, value: Option<&[u8]>, range: Range<usize>) -> Option<usize> {
        both!(self, blobs => blobs.find(value, range))
    }
}

// SAFETY: the context flag says what the node is.
unsafe impl Accessor for Binaries {
    fn root(&self) -> &Array {
        both!(self, blobs => blobs.root())
    }
    fn root_mut(&mut self) -> &mut Array {
        both!(self, blobs => blobs.root_mut())
    }
    unsafe fn init_from_ref(&mut self, r#ref: usize) {
        let (old, parent) = (self.root(), self.root().parent());
        // SAFETY: same contract. The parent stays the same.
        unsafe {
            let is_big = NodeView::new(r#ref, old.allocator()).header.context_flag();
            if is_big != matches!(self, Binaries::Big(_)) {
                let new = if is_big {
                    Binaries::Big(BigBlobs::beside(old, false))
                } else {
                    Binaries::Small(SmallBlobs::beside(old, false))
                };
                drop(mem::replace(self, new));
                self.root_mut().set_parent(parent);
            }
            both!(self, blobs => blobs.init_from_ref(r#ref))
        }
    }
}

/// As [`Binaries::get`], for a leaf at `node`.
pub(crate) fn binary_in(node: NodeView<'_>, ndx: usize) -> Option<&[u8]> {
    if !node.header.context_flag() {
        return SmallBlobs::get_in(node, ndx);
    }
    let blob = node.child(ndx)?;
    // A value that is split over nodes is not in this one.
    (!blob.header.context_flag()).then(|| &blob.payload[..blob.header.size()])
}
