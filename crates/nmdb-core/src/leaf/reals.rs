//! `BasicArray` and `BasicArrayNull`: `float` or `double` numbers, side by side. One NaN stands for null.

use crate::alloc::AllocRef;
use core::marker::PhantomData;
use core::ops::Range;

use super::child::Accessor;
use crate::array::Array;
use crate::types::NodeRef;

/// `f32` or `f64`.
pub(crate) trait Real: Copy + PartialEq {
    const WIDTH: usize;
    /// `null::get_null_float<T>()`
    const NULL: Self;
    /// The bits of the number, which are the same for a NaN.
    fn bits(self) -> u64;
    /// `bytes` must have [`WIDTH`](Self::WIDTH) bytes.
    fn read(bytes: &[u8]) -> Self;
    fn write(self, bytes: &mut [u8]);
    fn is_null(self) -> bool {
        self.bits() == Self::NULL.bits()
    }
}

macro_rules! real {
    ($T:ident, $null:literal) => {
        impl Real for $T {
            const WIDTH: usize = size_of::<$T>();
            const NULL: Self = $T::from_bits($null);
            fn bits(self) -> u64 {
                self.to_bits().into()
            }
            #[inline]
            fn read(bytes: &[u8]) -> Self {
                $T::from_le_bytes(bytes.try_into().expect("an element has the size of the number"))
            }
            fn write(self, bytes: &mut [u8]) {
                bytes.copy_from_slice(&self.to_le_bytes())
            }
        }
    };
}
real!(f32, 0x7fc0_00aa);
real!(f64, 0x7ff8_0000_0000_00aa);

pub(crate) struct Reals<T>(Array, PhantomData<T>);

impl<T: Real> Reals<T> {
    pub(crate) fn new(alloc: AllocRef) -> Self {
        Reals(Array::new(alloc), PhantomData)
    }

    pub(crate) fn create(&mut self) {
        self.0.create_wide(T::WIDTH) // Throws
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    /// The element, which is a NaN if it is null.
    #[inline]
    pub(crate) fn number(&self, ndx: usize) -> T {
        T::read(&self.0.payload()[ndx * T::WIDTH..][..T::WIDTH])
    }

    /// The elements in `range`, as [`number`](Self::number) gives them.
    pub(crate) fn numbers(&self, range: Range<usize>) -> impl Iterator<Item = T> + '_ {
        self.0.payload()[range.start * T::WIDTH..range.end * T::WIDTH].chunks_exact(T::WIDTH).map(T::read)
    }

    #[inline]
    pub(crate) fn get(&self, ndx: usize) -> Option<T> {
        Some(self.number(ndx)).filter(|number| !number.is_null())
    }

    /// Writes nothing if the element is equal to `value`, so `-0.0` does not replace `0.0`. Null is written also in place of null,
    /// because a NaN is equal to nothing.
    pub(crate) fn set(&mut self, ndx: usize, value: Option<T>) {
        let value = value.unwrap_or(T::NULL);
        if self.number(ndx) != value {
            value.write(&mut self.0.payload_mut()[ndx * T::WIDTH..][..T::WIDTH]); // Throws
        }
    }

    pub(crate) fn insert(&mut self, ndx: usize, value: Option<T>) {
        let len = self.len();
        assert!(ndx <= len);
        self.0.copy_on_write(); // Throws
        self.0.alloc(len + 1, T::WIDTH); // Throws
        let payload = self.0.payload_mut();
        payload.copy_within(ndx * T::WIDTH..len * T::WIDTH, (ndx + 1) * T::WIDTH);
        value.unwrap_or(T::NULL).write(&mut payload[ndx * T::WIDTH..][..T::WIDTH]);
    }

    pub(crate) fn remove(&mut self, ndx: usize) {
        let len = self.len();
        assert!(ndx < len);
        self.0.payload_mut().copy_within((ndx + 1) * T::WIDTH..len * T::WIDTH, ndx * T::WIDTH); // Throws
        self.0.set_len(len - 1);
    }

    /// Unlike an array of integers, this keeps its width if it is empty.
    pub(crate) fn truncate(&mut self, len: usize) {
        assert!(len <= self.len());
        self.0.set_len(len) // Throws
    }

    pub(crate) fn move_to(&mut self, dst: &mut Self, ndx: usize) {
        for i in ndx..self.len() {
            dst.insert(dst.len(), Some(self.number(i))); // Throws
        }
        self.truncate(ndx); // Throws
    }

    /// The first element of `range` that is `value`.
    pub(crate) fn find(&self, value: Option<T>, mut range: Range<usize>) -> Option<usize> {
        range.find(|&ndx| match value {
            Some(value) => self.number(ndx) == value,
            None => self.number(ndx).is_null(),
        })
    }
}

// SAFETY: this is what the array asks for.
impl<T> Accessor for Reals<T> {
    fn root(&self) -> &Array {
        &self.0
    }
    fn root_mut(&mut self) -> &mut Array {
        &mut self.0
    }
    fn init_from_ref(&mut self, r#ref: NodeRef) {
        self.0.init_from_ref(r#ref)
    }
}
