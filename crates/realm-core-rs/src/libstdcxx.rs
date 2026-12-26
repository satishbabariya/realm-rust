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

use core::mem::{offset_of, size_of};
use core::ptr::null_mut;

use crate::abi::layout as L;

/// libstdc++'s `std::__cxx11::basic_string<char>`: the data pointer, the
/// length, then 16 bytes that hold either the local (SSO) buffer or the heap
/// capacity. The data is NUL-terminated.
#[repr(C)]
pub(crate) struct StdString {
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
}

/// libstdc++'s `std::vector<T>`: begin, end and end-of-storage pointers.
/// An empty vector that never allocated holds three nulls.
#[repr(C)]
pub(crate) struct StdVec<T> {
    begin: *mut T,
    end: *mut T,
    cap: *mut T,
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
