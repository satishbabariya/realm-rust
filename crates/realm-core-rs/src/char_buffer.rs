//! `std::unique_ptr<char[]>`

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ptr;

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
