//! libstdc++'s `std::string` and `std::vector<T>` as typed Rust structs.
//!
//! Both live in C++-owned memory, so they have no `Drop`: whoever owns one
//! destroys it with the C++-matching helper (`unicode::std_string_dispose`,
//! `operator_delete` of the vector's buffer) at the point the C++ would.
//!
//! A shared reference to either type is a promise that the object is
//! constructed: its pointers describe live storage. Every way to get one
//! from a raw pointer is `unsafe` and carries that obligation, so reading
//! through a reference is safe.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{align_of, offset_of, size_of};
use core::ops::{Deref, DerefMut};
use core::ptr::null_mut;

use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new};

extern "C-unwind" {
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
}

/// libstdc++'s `std::__cxx11::basic_string<char>`: the data pointer, the
/// length, then 16 bytes that hold either the local (SSO) buffer or the heap
/// capacity. The data is NUL-terminated.
#[repr(C)]
pub struct StdString {
    ptr: *mut u8,
    len: usize,
    /// The local buffer or the heap capacity: only some bytes are written
    /// (a short string's characters and NUL, or the capacity word).
    buf: core::mem::MaybeUninit<[u64; 2]>,
}
const _: () = assert!(size_of::<StdString>() == L::StdString_SIZE);
const _: () = assert!(offset_of!(StdString, ptr) == L::StdString_ptr);
const _: () = assert!(offset_of!(StdString, len) == L::StdString_len);
const _: () = assert!(offset_of!(StdString, buf) == L::StdString_local_buf);

impl StdString {
    /// The string's bytes, without the terminating NUL.
    pub(crate) fn as_bytes(&self) -> &[u8] {
        // SAFETY: `self` is a constructed string (the type's invariant), so
        // `ptr` points to `len` initialized bytes that live as long as it.
        unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
    }

    /// The string's bytes, without the terminating NUL.
    pub(crate) fn as_bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `as_bytes`; `&mut self` makes the access unique.
        unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    /// The local buffer, which has room for 15 characters and the NUL.
    ///
    /// # Safety
    /// `this` must be writable.
    unsafe fn local_buf(this: *mut Self) -> *mut u8 {
        // SAFETY: same contract.
        unsafe { (&raw mut (*this).buf).cast() }
    }

    /// Constructs a string of `len` bytes, all zero. If they do not fit in the
    /// string, they go in a new block with room for `heap_capacity`.
    ///
    /// # Safety
    /// `this` must be writable, and `heap_capacity` not less than `len`.
    unsafe fn construct(this: *mut Self, len: usize, heap_capacity: usize) -> *mut u8 {
        // SAFETY: same contract, so either buffer has room for the NUL too.
        unsafe {
            let ptr = if len <= L::StdString_local_capacity {
                Self::local_buf(this)
            } else {
                let block = operator_new(heap_capacity + 1); // Throws
                (&raw mut (*this).buf).cast::<usize>().write(heap_capacity);
                block
            };
            ptr.write_bytes(0, len + 1);
            (&raw mut (*this).ptr).write(ptr);
            (&raw mut (*this).len).write(len);
            ptr
        }
    }

    /// `std::string(const char*, size_t)`: a heap buffer has no spare capacity.
    ///
    /// # Safety
    /// `this` must be writable. The string must stay in place.
    pub(crate) unsafe fn construct_from(this: *mut Self, bytes: &[u8]) {
        // SAFETY: same contract. The new buffer has room for `bytes`.
        unsafe {
            let ptr = Self::construct(this, bytes.len(), bytes.len()); // Throws
            ptr.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
        }
    }

    /// `std::string s; s.resize(len);`: a heap buffer has at least double the
    /// capacity of the local one.
    ///
    /// # Safety
    /// `this` must be writable. The string must stay in place.
    pub(crate) unsafe fn construct_resized<'a>(this: *mut Self, len: usize) -> &'a mut [u8] {
        let capacity = len.max(2 * L::StdString_local_capacity);
        // SAFETY: same contract. The buffer has `len` initialized bytes.
        unsafe { core::slice::from_raw_parts_mut(Self::construct(this, len, capacity), len) } // Throws
    }

    /// `basic_string(basic_string&&)`: takes a heap buffer, or copies a local one. `src`
    /// is left empty.
    ///
    /// # Safety
    /// `this` must be writable, and `src` constructed. Both must stay in place.
    pub(crate) unsafe fn move_construct(this: *mut Self, src: *mut Self) {
        // SAFETY: same contract. A local buffer has room for the NUL too.
        unsafe {
            let (src_local, len) = (Self::local_buf(src), (*src).len);
            if (*src).ptr == src_local {
                let local = Self::local_buf(this);
                local.copy_from_nonoverlapping(src_local, len + 1);
                (&raw mut (*this).ptr).write(local);
            } else {
                (&raw mut (*this).ptr).write((*src).ptr);
                let capacity = (&raw const (*src).buf).cast::<usize>().read();
                (&raw mut (*this).buf).cast::<usize>().write(capacity);
            }
            (&raw mut (*this).len).write(len);
            (*src).ptr = src_local;
            (*src).len = 0;
            src_local.write(0);
        }
    }

    /// `~basic_string()`.
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract. The capacity is set when the buffer is not local.
        unsafe {
            let ptr = (*this).ptr;
            if ptr != Self::local_buf(this) {
                operator_delete(ptr, (&raw const (*this).buf).cast::<usize>().read() + 1);
            }
        }
    }
}

/// libstdc++'s `std::vector<T>`: begin, end and end-of-storage pointers.
/// An empty vector that never allocated holds three nulls.
#[repr(C)]
pub struct StdVec<T> {
    pub(crate) begin: *mut T,
    pub(crate) end: *mut T,
    pub(crate) cap: *mut T,
}
const _: () = assert!(size_of::<StdVec<u8>>() == L::StdVector_SIZE);
const _: () = assert!(offset_of!(StdVec<u8>, begin) == L::StdVector_start);
const _: () = assert!(offset_of!(StdVec<u8>, end) == L::StdVector_finish);
const _: () = assert!(offset_of!(StdVec<u8>, cap) == L::StdVector_end_of_storage);

impl<T> StdVec<T> {
    /// The value-initialized vector: no buffer.
    pub(crate) const EMPTY: Self = StdVec { begin: null_mut(), end: null_mut(), cap: null_mut() };

    /// A vector over `[begin, cap)` with `[begin, end)` constructed.
    ///
    /// # Safety
    ///
    /// `begin`, `end` and `cap` are all null, or `begin <= end <= cap` lie in
    /// one `operator new` block of `cap - begin` elements whose first
    /// `end - begin` elements are constructed and owned by the new vector.
    pub(crate) const unsafe fn from_raw_parts(begin: *mut T, end: *mut T, cap: *mut T) -> Self {
        StdVec { begin, end, cap }
    }
    pub(crate) fn begin(&self) -> *mut T {
        self.begin
    }
    pub(crate) fn end(&self) -> *mut T {
        self.end
    }
    pub(crate) fn len(&self) -> usize {
        (self.end as usize - self.begin as usize) / size_of::<T>()
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.begin == self.end
    }
    /// Whether `end == cap`, so the next insertion reallocates.
    pub(crate) fn is_full(&self) -> bool {
        self.end == self.cap
    }
    /// The buffer's size in bytes (`cap - begin`), as `_M_deallocate` frees it.
    pub(crate) fn capacity_bytes(&self) -> usize {
        self.cap as usize - self.begin as usize
    }
    pub(crate) fn as_slice(&self) -> &[T] {
        if self.begin.is_null() {
            return &[];
        }
        // SAFETY: the type's invariant: `[begin, end)` are constructed
        // elements of this vector's live buffer.
        unsafe { core::slice::from_raw_parts(self.begin, self.len()) }
    }
    pub(crate) fn as_mut_slice(&mut self) -> &mut [T] {
        if self.begin.is_null() {
            return &mut [];
        }
        // SAFETY: as in `as_slice`; `&mut self` makes the access unique.
        unsafe { core::slice::from_raw_parts_mut(self.begin, self.len()) }
    }
    /// Marks one more element, already constructed at `end`, as part of the
    /// vector.
    ///
    /// # Safety
    ///
    /// `end < cap`, and an element was constructed at `end`.
    pub(crate) unsafe fn grow_by_one(&mut self) {
        // SAFETY: the caller guarantees `end < cap`, so `end + 1` stays in
        // (or one past) the buffer.
        self.end = unsafe { self.end.add(1) };
    }
}

/// The members that allocate do it as libstdc++ does, because the sequence of allocations
/// can reach the file.
impl<T: Copy> StdVec<T> {
    pub(crate) fn capacity(&self) -> usize {
        self.capacity_bytes() / size_of::<T>()
    }

    /// Moves the elements to a new buffer, then frees the old one.
    fn reallocate(&mut self, capacity: usize) {
        const { assert!(align_of::<T>() <= 16) };
        let elements = self.as_slice();
        // SAFETY: the callers do not ask for less than the elements need. They are `Copy`,
        // and `operator new` aligns the buffer for them.
        let grown = unsafe {
            let begin = operator_new(capacity * size_of::<T>()).cast::<T>(); // Throws
            begin.copy_from_nonoverlapping(elements.as_ptr(), elements.len());
            StdVec::from_raw_parts(begin, begin.add(elements.len()), begin.add(capacity))
        };
        self.free();
        *self = grown;
    }

    /// Frees the buffer. The vector is then empty.
    pub(crate) fn free(&mut self) {
        let old = core::mem::replace(self, Self::EMPTY);
        if !old.begin.is_null() {
            // SAFETY: the buffer is from `operator new`, with this size.
            unsafe { operator_delete(old.begin.cast(), old.capacity_bytes()) }
        }
    }

    /// `push_back`: a full vector gets a new buffer of double the size.
    pub(crate) fn push(&mut self, value: T) {
        if self.is_full() {
            let len = self.len();
            self.reallocate(len + len.max(1)); // Throws
        }
        // SAFETY: the vector is not full, so there is room for one more at its end.
        unsafe {
            self.end.write(value);
            self.grow_by_one();
        }
    }

    /// `reserve`: a new buffer has room for exactly `capacity` elements.
    pub(crate) fn reserve(&mut self, capacity: usize) {
        if capacity > isize::MAX as usize / size_of::<T>() {
            // SAFETY: the message is a C string.
            unsafe { throw_length_error(c"vector::reserve".as_ptr().cast()) }
        }
        if self.capacity() < capacity {
            self.reallocate(capacity); // Throws
        }
    }

    /// `erase(begin() + len, end())`. Panics if there are fewer elements.
    pub(crate) fn truncate(&mut self, len: usize) {
        assert!(len <= self.len());
        self.end = self.begin.wrapping_add(len);
    }

    /// `clear()`: keeps the buffer.
    pub(crate) fn clear(&mut self) {
        self.end = self.begin;
    }

    /// `erase(begin() + ndx)`. Panics if there is no such element.
    pub(crate) fn erase(&mut self, ndx: usize) {
        self.as_mut_slice().copy_within(ndx + 1.., ndx);
        self.end = self.end.wrapping_sub(1);
    }
}

/// A `std::vector<T>` that Rust owns: it frees its buffer when dropped. The elements
/// need no destructor.
pub(crate) struct LocalVec<T: Copy>(pub(crate) StdVec<T>);

impl<T: Copy> LocalVec<T> {
    pub(crate) const fn new() -> Self {
        LocalVec(StdVec::EMPTY)
    }

    /// `push_back`.
    pub(crate) fn push(&mut self, value: T) {
        self.0.push(value); // Throws
    }

    pub(crate) fn pop(&mut self) -> Option<T> {
        let last = *self.last()?;
        self.0.end = self.0.end.wrapping_sub(1);
        Some(last)
    }

    /// Gives up the ownership of the buffer.
    pub(crate) fn into_inner(mut self) -> StdVec<T> {
        core::mem::replace(&mut self.0, StdVec::EMPTY)
    }
}

impl<T: Copy> Deref for LocalVec<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        self.0.as_slice()
    }
}

impl<T: Copy> DerefMut for LocalVec<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        self.0.as_mut_slice()
    }
}

impl<T: Copy> Drop for LocalVec<T> {
    fn drop(&mut self) {
        self.0.free();
    }
}
