//! The C++ `BasicArray<T>` and `BasicArrayNull<T>`: the leaves of `float` and `double` columns.
//! The elements are the bits of the numbers, side by side, and one NaN stands for null.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::marker::PhantomData;
use core::slice;

use crate::abi::array::{get_size_from_header, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::node::{allocator_alloc, init_header, node_alloc};

/// `float` or `double`.
pub(crate) trait Real: Copy + PartialEq {
    /// The integer with the bits of the number. It keeps those of a NaN.
    type Bits: Copy + Eq;
    /// `null::get_null_float<T>()`
    const NULL: Self::Bits;
    fn from_bits(bits: Self::Bits) -> Self;
    fn to_bits(self) -> Self::Bits;
}

impl Real for f32 {
    type Bits = u32;
    const NULL: u32 = 0x7fc0_00aa;
    fn from_bits(bits: u32) -> f32 {
        f32::from_bits(bits)
    }
    fn to_bits(self) -> u32 {
        self.to_bits()
    }
}

impl Real for f64 {
    type Bits = u64;
    const NULL: u64 = 0x7ff8_0000_0000_00aa;
    fn from_bits(bits: u64) -> f64 {
        f64::from_bits(bits)
    }
    fn to_bits(self) -> u64 {
        self.to_bits()
    }
}

/// A `BasicArray<T>` that is valid during `'a`, with a parent that is null or valid. If it is
/// attached, its node has `m_size` elements of this type. All methods but [`create`] and those
/// that attach it need it to be attached. No method returns a reference into the array.
///
/// [`create`]: BasicArray::create
#[derive(Clone, Copy)]
pub(crate) struct BasicArray<'a, T>(ArrayPtr, PhantomData<&'a T>);

impl<T: Real> BasicArray<'_, T> {
    const WIDTH: usize = size_of::<T::Bits>();

    /// # Safety
    /// `this` must be as this type says.
    pub(crate) unsafe fn from_ptr(this: *mut u8) -> Self {
        BasicArray(ArrayPtr(this), PhantomData)
    }

    fn is_attached(self) -> bool {
        // SAFETY: the array is valid.
        unsafe { self.0.is_attached() }
    }

    /// `size()`
    pub(crate) fn len(self) -> usize {
        // SAFETY: the array is valid.
        unsafe { self.0.size() }
    }

    /// The elements. The callers do nothing that changes the array while they use this.
    fn elements(&self) -> &[T::Bits] {
        assert!(self.is_attached());
        // SAFETY: the payload of a node is aligned to 8 bytes and has these elements.
        unsafe { slice::from_raw_parts(self.0.data().cast(), self.len()) }
    }

    /// The elements, after `copy_on_write()`. The callers use the array in no other way while they
    /// use this.
    fn elements_mut(&mut self) -> &mut [T::Bits] {
        assert!(self.is_attached());
        // SAFETY: as for `elements`. The node is writable now.
        unsafe {
            self.0.copy_on_write(); // Throws
            slice::from_raw_parts_mut(self.0.data().cast(), self.len())
        }
    }

    /// Changes the size to `len`, which must not be more than it is.
    fn shrink(self, len: usize) {
        assert!(self.is_attached() && len <= self.len());
        // SAFETY: the array is attached, and writable once it is copied.
        unsafe {
            self.0.copy_on_write(); // Throws
            self.0.set_size_field(len);
            self.0.set_header_size(len);
        }
    }

    pub(crate) fn get(self, ndx: usize) -> T {
        T::from_bits(self.elements()[ndx])
    }

    /// `BasicArrayNull<T>::get(ndx)`
    pub(crate) fn get_nullable(self, ndx: usize) -> Option<T> {
        let bits = self.elements()[ndx];
        (bits != T::NULL).then(|| T::from_bits(bits))
    }

    /// `set(ndx, value)`: writes nothing if the element is equal to `value`, so `-0.0` does not
    /// replace `0.0`.
    pub(crate) fn set(mut self, ndx: usize, value: T) {
        if self.get(ndx) != value {
            self.elements_mut()[ndx] = value.to_bits(); // Throws
        }
    }

    /// `BasicArrayNull<T>::set(ndx, value)`: writes null also in place of null, because a NaN is
    /// equal to nothing.
    pub(crate) fn set_nullable(mut self, ndx: usize, value: Option<T>) {
        match value {
            Some(value) => self.set(ndx, value), // Throws
            None => self.elements_mut()[ndx] = T::NULL, // Throws
        }
    }

    /// `insert(ndx, value)`
    pub(crate) fn insert(self, ndx: usize, value: T) {
        self.insert_bits(ndx, value.to_bits()) // Throws
    }

    /// `BasicArrayNull<T>::insert(ndx, value)`
    pub(crate) fn insert_nullable(self, ndx: usize, value: Option<T>) {
        self.insert_bits(ndx, value.map_or(T::NULL, T::to_bits)) // Throws
    }

    fn insert_bits(mut self, ndx: usize, bits: T::Bits) {
        let old_len = self.len();
        assert!(self.is_attached() && ndx <= old_len);
        // SAFETY: the array is attached.
        unsafe {
            self.0.copy_on_write(); // Throws
            node_alloc(self.0 .0, (old_len + 1) * Self::WIDTH, old_len + 1, Self::WIDTH); // Throws
        }
        let elements = self.elements_mut();
        elements.copy_within(ndx..old_len, ndx + 1);
        elements[ndx] = bits;
    }

    /// `erase(ndx)`
    pub(crate) fn remove(mut self, ndx: usize) {
        let elements = self.elements_mut(); // Throws
        assert!(ndx < elements.len());
        elements.copy_within(ndx + 1.., ndx);
        self.shrink(self.len() - 1);
    }

    /// `truncate(len)`
    pub(crate) fn truncate(self, len: usize) {
        self.shrink(len) // Throws
    }

    /// `move(dst, ndx)`: moves the elements from `ndx` to the end of `dst`.
    pub(crate) fn move_to(self, dst: BasicArray<T>, ndx: usize) {
        for i in ndx..self.len() {
            let bits = self.elements()[i];
            dst.insert_bits(dst.len(), bits); // Throws
        }
        self.truncate(ndx); // Throws
    }

    /// The first element of `begin..end` that `matches` accepts. `end` can be `usize::MAX` for the
    /// size.
    fn position(self, begin: usize, end: usize, matches: impl Fn(T::Bits) -> bool) -> Option<usize> {
        let elements = self.elements();
        let end = if end == usize::MAX { elements.len() } else { end };
        (begin..end).find(|&ndx| matches(elements[ndx]))
    }

    /// `find_first(value, begin, end)`
    pub(crate) fn find(self, value: T, begin: usize, end: usize) -> Option<usize> {
        self.position(begin, end, |bits| T::from_bits(bits) == value)
    }

    /// `BasicArrayNull<T>::find_first(value, begin, end)`
    pub(crate) fn find_nullable(self, value: Option<T>, begin: usize, end: usize) -> Option<usize> {
        match value {
            Some(value) => self.find(value, begin, end),
            None => self.position(begin, end, |bits| bits == T::NULL),
        }
    }

    /// `create()`: attaches the array to a new node.
    pub(crate) fn create(self) {
        const INITIAL_CAPACITY: usize = 128;
        // SAFETY: a valid array has a valid allocator. The new node has room for its header.
        unsafe {
            let mem = allocator_alloc(self.0.alloc_ptr(), INITIAL_CAPACITY); // Throws
            let wtype = L::NodeHeader_wtype_Multiply;
            init_header(mem.addr, false, false, false, wtype, Self::WIDTH as i32, 0, INITIAL_CAPACITY);
            self.init_from_mem(mem);
        }
    }

    /// `init_from_mem(mem)`
    ///
    /// # Safety
    /// `mem` must be a node of this class in the allocator of the array.
    pub(crate) unsafe fn init_from_mem(self, mem: MemRef) {
        // SAFETY: same contract.
        unsafe {
            self.0.set_mem(mem);
            self.0.set_size_field(get_size_from_header(mem.addr));
        }
    }
}
