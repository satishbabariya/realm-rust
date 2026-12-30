//! `ArrayIntNull`: integers that can be null.

use core::ops::Range;

use super::child::Accessor;
use crate::abi::array::Array;
use crate::abi::layout as L;
use crate::format::{bit_width, bounds_for_width};

/// Element 0 of the array is the integer that stands for null. The others are the elements of the leaf.
pub(crate) struct NullableInts(Array);

impl NullableInts {
    /// # Safety
    /// As for [`Array::new`].
    pub(crate) unsafe fn new(alloc: *const u8) -> Self {
        // SAFETY: same contract.
        NullableInts(unsafe { Array::new(alloc) })
    }

    pub(crate) fn create(&mut self) {
        self.0.create(L::NodeHeader_type_Normal, false, 1, 0) // Throws
    }

    #[inline]
    fn null(&self) -> i64 {
        self.0.get(0)
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.0.len() - 1
    }

    #[inline]
    pub(crate) fn get(&self, ndx: usize) -> Option<i64> {
        let value = self.0.get(ndx + 1);
        (value != self.null()).then_some(value)
    }

    pub(crate) fn set(&mut self, ndx: usize, value: Option<i64>) {
        let value = self.encode(value); // Throws
        self.0.set(ndx + 1, value) // Throws
    }

    pub(crate) fn insert(&mut self, ndx: usize, value: Option<i64>) {
        let value = self.encode(value); // Throws
        self.0.insert(ndx + 1, value) // Throws
    }

    pub(crate) fn push(&mut self, value: Option<i64>) {
        self.insert(self.len(), value) // Throws
    }

    pub(crate) fn remove(&mut self, ndx: usize) {
        self.0.remove(ndx + 1) // Throws
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        self.0.truncate(len + 1) // Throws
    }

    /// Removes all elements. The integer for null is 0 again.
    pub(crate) fn clear(&mut self) {
        self.0.truncate(0); // Throws
        self.0.push(0); // Throws
    }

    /// Moves the elements from `ndx` to the end of `dst`.
    pub(crate) fn move_to(&mut self, dst: &mut Self, ndx: usize) {
        for i in ndx..self.len() {
            dst.push(self.get(i)); // Throws
        }
        self.truncate(ndx); // Throws
    }

    /// The first element of `range` that is `value`.
    pub(crate) fn find(&self, value: Option<i64>, range: Range<usize>) -> Option<usize> {
        let null = self.null();
        if value == Some(null) || range.is_empty() {
            return None; // The integer for null is not an element
        }
        self.0.find(value.unwrap_or(null), range.start + 1..range.end + 1).map(|ndx| ndx - 1)
    }

    /// The first element of `range` between `from` and `to`.
    pub(crate) fn find_between(&self, from: i64, to: i64, mut range: Range<usize>) -> Option<usize> {
        let (least, greatest) = self.0.bounds();
        if greatest < from || least > to {
            return None;
        }
        range.find(|&ndx| self.get(ndx).is_some_and(|value| (from..=to).contains(&value)))
    }

    /// The least and the greatest integer that an element can have now.
    pub(super) fn bounds(&self) -> (i64, i64) {
        self.0.bounds()
    }

    /// The integer to store for `value`. If that is the one for null, another one stands for null from now on.
    fn encode(&mut self, value: Option<i64>) -> i64 {
        let Some(value) = value else { return self.null() };
        let (least, greatest) = self.0.bounds();
        let new_null = if self.0.width() == 64 {
            if value == self.null() { None } else { return value }
        } else if (least..greatest).contains(&value) {
            return value;
        } else {
            null_for_new_width(value)
        };
        let new_null = new_null.unwrap_or_else(|| self.unused_int(value));
        self.replace_null(new_null); // Throws
        value
    }

    fn replace_null(&mut self, new_null: i64) {
        let old_null = self.null();
        self.0.set(0, new_null); // Throws
        let mut next = 1;
        while let Some(ndx) = self.0.find(old_null, next..self.0.len()) {
            self.0.set(ndx, new_null); // Throws
            next = ndx + 1;
        }
    }

    /// An integer that is neither an element nor `value`. As in C++, the search starts at an address, which is a different one
    /// each time.
    fn unused_int(&self, value: i64) -> i64 {
        const STEP: i64 = 0xffff_fffb; // A prime number
        let mut candidate = (&raw const value).addr() as i64;
        loop {
            candidate = candidate.wrapping_add(STEP);
            if candidate != value && self.find(Some(candidate), 0..self.len()).is_none() {
                return candidate;
            }
        }
    }
}

/// The integer for null when `value` needs a larger width: the greatest one of that width, or of the next width if `value` is
/// that. `None` for width 64, where any integer that is not used will do.
fn null_for_new_width(value: i64) -> Option<i64> {
    let mut width = bit_width(value);
    if width < 64 && value == bounds_for_width(width).1 {
        width = if width == 0 { 1 } else { width * 2 };
    }
    (width < 64).then(|| bounds_for_width(width).1)
}

// SAFETY: this is what the array asks for.
unsafe impl Accessor for NullableInts {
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
