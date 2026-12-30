//! `ArrayTimestamp`: the seconds, which can be null, and the nanoseconds.

use core::cmp::Ordering;
use core::ops::Range;

use super::child::{attach, Accessor, Child};
use super::ints::NullableInts;
use crate::abi::array::Array;
use crate::abi::layout as L;
use crate::types::Timestamp;

const SECONDS: usize = 0;
const NANOSECONDS: usize = 1;

pub(crate) struct Timestamps {
    root: Array,
    seconds: NullableInts,
    nanoseconds: Array,
}

impl Timestamps {
    /// # Safety
    /// As for [`Array::new`].
    pub(crate) unsafe fn new(alloc: *const u8) -> Self {
        // SAFETY: same contract.
        unsafe { Timestamps { root: Array::new(alloc), seconds: NullableInts::new(alloc), nanoseconds: Array::new(alloc) } }
    }

    /// The order in which this makes the nodes decides where they are.
    pub(crate) fn create(&mut self) {
        self.root.create(L::NodeHeader_type_HasRefs, false, 2, 0); // Throws
        self.seconds.create(); // Throws
        self.root.set(SECONDS, self.seconds.root().node_ref() as i64); // Throws
        self.nanoseconds.create(L::NodeHeader_type_Normal, false, 0, 0); // Throws
        self.root.set(NANOSECONDS, self.nanoseconds.node_ref() as i64); // Throws
    }

    fn seconds_mut(&mut self) -> Child<'_, NullableInts> {
        Child::new(&mut self.seconds, &mut self.root, SECONDS)
    }

    fn nanoseconds_mut(&mut self) -> Child<'_, Array> {
        Child::new(&mut self.nanoseconds, &mut self.root, NANOSECONDS)
    }

    pub(crate) fn len(&self) -> usize {
        self.seconds.len()
    }

    #[inline]
    pub(crate) fn get(&self, ndx: usize) -> Option<Timestamp> {
        let seconds = self.seconds.get(ndx)?;
        Some(Timestamp { seconds, nanoseconds: self.nanoseconds.get(ndx) as i32, is_null: false })
    }

    /// Null leaves the nanoseconds as they are.
    pub(crate) fn set(&mut self, ndx: usize, value: Option<Timestamp>) {
        self.seconds_mut().set(ndx, value.map(|value| value.seconds)); // Throws
        if let Some(value) = value {
            self.nanoseconds_mut().set(ndx, value.nanoseconds.into()); // Throws
        }
    }

    pub(crate) fn insert(&mut self, ndx: usize, value: Option<Timestamp>) {
        self.seconds_mut().insert(ndx, value.map(|value| value.seconds)); // Throws
        self.nanoseconds_mut().insert(ndx, value.map_or(0, |value| value.nanoseconds.into())); // Throws
    }

    pub(crate) fn remove(&mut self, ndx: usize) {
        self.seconds_mut().remove(ndx); // Throws
        self.nanoseconds_mut().remove(ndx); // Throws
    }

    pub(crate) fn clear(&mut self) {
        self.seconds_mut().clear(); // Throws
        self.nanoseconds_mut().truncate(0); // Throws
    }

    pub(crate) fn move_to(&mut self, dst: &mut Self, ndx: usize) {
        self.seconds_mut().move_to(&mut dst.seconds_mut(), ndx); // Throws
        self.nanoseconds_mut().move_to(&mut dst.nanoseconds_mut(), ndx); // Throws
    }

    /// How the element compares with `value`, or `None` if it is null.
    fn cmp(&self, ndx: usize, value: Timestamp) -> Option<Ordering> {
        let seconds = self.seconds.get(ndx)?;
        let nanoseconds = || self.nanoseconds.get(ndx).cmp(&value.nanoseconds.into());
        Some(seconds.cmp(&value.seconds).then_with(nanoseconds))
    }

    /// The first element of `range` that is `value`.
    pub(crate) fn find(&self, value: Option<Timestamp>, mut range: Range<usize>) -> Option<usize> {
        range.find(|&ndx| match value {
            Some(value) => self.cmp(ndx, value) == Some(Ordering::Equal),
            None => self.seconds.get(ndx).is_none(),
        })
    }

    /// The first element of `range` between `from` and `to`.
    pub(crate) fn find_between(&self, from: Timestamp, to: Timestamp, mut range: Range<usize>) -> Option<usize> {
        let (least, greatest) = self.seconds.bounds();
        if greatest < from.seconds || least > to.seconds {
            return None;
        }
        range.find(|&ndx| {
            self.cmp(ndx, from).is_some_and(Ordering::is_ge) && self.cmp(ndx, to).is_some_and(Ordering::is_le)
        })
    }
}

// SAFETY: the node has the refs of the two others.
unsafe impl Accessor for Timestamps {
    fn root(&self) -> &Array {
        &self.root
    }
    fn root_mut(&mut self) -> &mut Array {
        &mut self.root
    }
    unsafe fn init_from_ref(&mut self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { self.root.init_from_ref(r#ref) };
        attach(&mut self.seconds, &self.root, SECONDS);
        attach(&mut self.nanoseconds, &self.root, NANOSECONDS);
    }
}
