//! `util::Buffer<char>` and `util::AppendBuffer<char>` in memory that C++ and Rust
//! share.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, MaybeUninit};
use core::ptr;

use crate::abi::layout as L;
use crate::cxx::operator_new_array;

extern "C" {
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
}

/// `std::unique_ptr<char[]>`: null or an array from `operator new[]`, freed when
/// dropped, also while a C++ exception unwinds.
#[repr(transparent)]
pub struct CharArray(*mut u8);

impl CharArray {
    pub(crate) const NULL: CharArray = CharArray(ptr::null_mut());

    /// `new char[size]`: the bytes are not initialized.
    pub(crate) fn uninit(size: usize) -> Self {
        // SAFETY: any size is valid.
        CharArray(unsafe { operator_new_array(size) }) // Throws
    }

    /// The array at an address, or null.
    ///
    /// # Safety
    /// `array` must be null or from `new char[]`, and this owns it from now on.
    pub(crate) unsafe fn from_raw(array: *mut u8) -> Self {
        CharArray(array)
    }

    /// `new char[size]()`
    pub(crate) fn zeroed(size: usize) -> Self {
        // SAFETY: the array has `size` bytes.
        unsafe {
            let p = operator_new_array(size); // Throws
            p.write_bytes(0, size);
            CharArray(p)
        }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.0
    }
}

impl Drop for CharArray {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this owns the array.
            unsafe { operator_delete_array(self.0) }
        }
    }
}

/// `util::Buffer<char>`: an initialized array of `capacity` bytes, or null and 0.
#[repr(C)]
pub struct Buffer {
    data: CharArray,
    capacity: usize,
}

const _: () = assert!(size_of::<Buffer>() == L::UtilBufferChar_SIZE);
const _: () = assert!(offset_of!(Buffer, data) == L::UtilBufferChar_m_data);
const _: () = assert!(offset_of!(Buffer, capacity) == L::UtilBufferChar_m_size);

impl Buffer {
    pub(crate) const fn new() -> Self {
        Buffer { data: CharArray::NULL, capacity: 0 }
    }

    /// `data()`: null if there is no array.
    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.data.as_ptr()
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        if self.data.0.is_null() {
            return &[];
        }
        // SAFETY: the array is initialized and has `capacity` bytes.
        unsafe { core::slice::from_raw_parts(self.data.0, self.capacity) }
    }

    pub(crate) fn as_mut_slice(&mut self) -> &mut [u8] {
        if self.data.0.is_null() {
            return &mut [];
        }
        // SAFETY: as in `as_slice`.
        unsafe { core::slice::from_raw_parts_mut(self.data.0, self.capacity) }
    }

    /// `reserve(used, min_capacity)`: grows by half or more, and keeps `used` bytes.
    pub(crate) fn reserve(&mut self, used: usize, min_capacity: usize) {
        if self.capacity >= min_capacity {
            return;
        }
        let capacity = (self.capacity.saturating_mul(3) / 2).max(min_capacity);
        let mut new = Buffer { data: CharArray::zeroed(capacity), capacity }; // Throws
        new.as_mut_slice()[..used].copy_from_slice(&self.as_slice()[..used]);
        *self = new; // frees the old array
    }
}

/// `util::AppendBuffer<char>`: the first `size` bytes of a buffer.
#[repr(C)]
pub struct AppendBuffer {
    buffer: Buffer,
    size: usize,
}

const _: () = assert!(size_of::<AppendBuffer>() == L::AppendBufferChar_SIZE);
const _: () = assert!(offset_of!(AppendBuffer, buffer) == L::AppendBufferChar_m_buffer);
const _: () = assert!(offset_of!(AppendBuffer, size) == L::AppendBufferChar_m_size);

impl AppendBuffer {
    pub(crate) const fn new() -> Self {
        AppendBuffer { buffer: Buffer::new(), size: 0 }
    }

    pub(crate) fn capacity(&self) -> usize {
        self.buffer.capacity
    }

    pub(crate) fn reserve(&mut self, min_capacity: usize) {
        self.buffer.reserve(self.size, min_capacity); // Throws
    }

    pub(crate) fn resize(&mut self, size: usize) {
        self.reserve(size); // Throws
        self.size = size;
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        &self.buffer.as_slice()[..self.size]
    }

    pub(crate) fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.buffer.as_mut_slice()[..self.size]
    }
}

/// The bytes of a `Span<const char>`.
///
/// # Safety
/// `data` must be readable for `size` bytes, and not modified, during `'a`. It may be
/// null if `size` is 0.
pub(crate) unsafe fn span<'a>(data: *const u8, size: usize) -> &'a [u8] {
    // SAFETY: the pointer is not null; the rest is the caller's guarantee.
    if data.is_null() { &[] } else { unsafe { core::slice::from_raw_parts(data, size) } }
}

/// The bytes of a `Span<char>` to write to, which C++ need not have initialized.
///
/// # Safety
/// `data` must be writable for `size` bytes during `'a`, and only used through the
/// result. It may be null if `size` is 0.
pub(crate) unsafe fn span_mut<'a>(data: *mut u8, size: usize) -> &'a mut [MaybeUninit<u8>] {
    // SAFETY: as in `span`.
    if data.is_null() { &mut [] } else { unsafe { core::slice::from_raw_parts_mut(data.cast(), size) } }
}
