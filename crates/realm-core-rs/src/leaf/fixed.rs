//! `ArrayFixedBytes` and `ArrayFixedBytesNull`: values of `N` bytes, which are those of an `ObjectId` or a `UUID`.

use core::ops::Range;

use super::child::Accessor;
use crate::abi::array::Array;
use crate::abi::layout as L;
use crate::fixed_blocks as blocks;

pub(crate) trait FixedBytes {
    /// The bytes that null has in the file.
    const NULL: Self;
}

impl FixedBytes for [u8; 12] {
    const NULL: Self = L::ObjectId_NULL_SENTINEL;
}

impl FixedBytes for [u8; 16] {
    const NULL: Self = L::UUID_NULL_SENTINEL;
}

/// The length of the array is that of the elements in bytes.
pub(crate) struct Fixed<const N: usize>(Array);

impl<const N: usize> Fixed<N>
where
    [u8; N]: FixedBytes,
{
    /// # Safety
    /// As for [`Array::new`].
    pub(crate) unsafe fn new(alloc: *const u8) -> Self {
        // SAFETY: same contract.
        Fixed(unsafe { Array::new(alloc) })
    }

    pub(crate) fn create(&mut self) {
        self.0.create_empty(L::NodeHeader_wtype_Multiply) // Throws
    }

    pub(crate) fn len(&self) -> usize {
        blocks::element_count(N, self.0.len())
    }

    #[inline]
    pub(crate) fn get(&self, ndx: usize) -> Option<[u8; N]> {
        // An array of width 0 has no bytes: all elements are null.
        if self.0.width() == 0 { None } else { blocks::get(self.0.payload(), ndx) }
    }

    /// The bytes of the element, also if it is null.
    #[inline]
    pub(crate) fn bytes(&self, ndx: usize) -> [u8; N] {
        blocks::value(self.0.payload(), ndx)
    }

    pub(crate) fn set(&mut self, ndx: usize, value: Option<[u8; N]>) {
        assert!(ndx < self.len());
        let payload = self.0.payload_mut(); // Throws
        blocks::set_value(payload, ndx, &value.unwrap_or(<[u8; N]>::NULL));
        blocks::set_null_bit::<N>(payload, ndx, value.is_none());
    }

    pub(crate) fn insert(&mut self, ndx: usize, value: Option<[u8; N]>) {
        let len = self.len();
        assert!(ndx <= len);
        self.0.alloc(blocks::payload_len(N, len + 1), 1); // Throws
        let payload = self.0.payload_mut();
        blocks::insert(payload, len, ndx, &value.unwrap_or(<[u8; N]>::NULL));
        if value.is_none() {
            blocks::set_null_bit::<N>(payload, ndx, true);
        }
    }

    pub(crate) fn remove(&mut self, ndx: usize) {
        let len = self.len();
        assert!(ndx < len);
        self.0.set_len(blocks::payload_len(N, len - 1)); // Throws
        blocks::erase::<N>(self.0.payload_mut(), len, ndx);
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        self.0.truncate(blocks::payload_len(N, len)) // Throws
    }

    pub(crate) fn move_to(&mut self, dst: &mut Self, ndx: usize) {
        let (len, dst_len) = (self.len(), dst.len());
        dst.0.alloc(blocks::payload_len(N, dst_len + len - ndx), 1); // Throws
        blocks::append::<N>(dst.0.payload_mut(), dst_len, self.0.payload(), ndx..len);
        self.truncate(ndx); // Throws
    }

    /// The first element of `range` that is `value`.
    pub(crate) fn find(&self, value: Option<[u8; N]>, mut range: Range<usize>) -> Option<usize> {
        let payload = self.0.payload();
        match value {
            Some(_) => range.find(|&ndx| blocks::get(payload, ndx) == value),
            None => blocks::find_null::<N>(payload, range),
        }
    }
}

// SAFETY: this is what the array asks for.
unsafe impl<const N: usize> Accessor for Fixed<N> {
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
