//! Port of `upstream/src/realm/util/demangle.cpp`: `util::demangle`, a
//! wrapper over `abi::__cxa_demangle`.
//!
//! - status 0: the demangled name is copied into a local `std::string`
//!   (exact capacity), moved into the return slot, then the buffer from
//!   `__cxa_demangle` is `free`d. The move allocates nothing, so building the
//!   string straight in the return slot makes the same heap calls in the same
//!   order. If the copy throws, the buffer is still freed (the C++
//!   `unique_ptr<char[], Free>`), here by a drop guard.
//! - status -1 (allocation failure): `throw util::bad_alloc{}`.
//! - anything else: a copy of the mangled name.
//!
//! Assertions are off, so the `REALM_ASSERT`s on the returned pointer are
//! unevaluated. `__cxa_demangle` never reports status 0 with a null result.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};
use core::ptr;

use crate::abi::layout as L;
use crate::unicode::std_string_from_bytes;

extern "C" {
    fn __cxa_demangle(mangled: *const c_char, buf: *mut c_char, len: *mut usize, status: *mut i32) -> *mut c_char;
    fn free(p: *mut u8);
}

/// The buffer from `__cxa_demangle`, freed when dropped, also while a C++ exception
/// unwinds.
struct FreeOnDrop(*mut c_char);
impl Drop for FreeOnDrop {
    fn drop(&mut self) {
        // SAFETY: the buffer comes from `malloc`, and nothing else frees it.
        unsafe { free(self.0.cast()) }
    }
}

/// `std::string util::demangle(const std::string&)` (sret).
///
/// # Safety
/// `mangled` must be a `std::string`, and `ret` writable for one.
#[export_name = "_ZN5realm4util8demangleERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn util_demangle(ret: *mut u8, mangled: *const u8) -> *mut u8 {
    // SAFETY: a `std::string` ends with a NUL that its length does not count. With
    // status 0, `__cxa_demangle` returns a new string.
    unsafe {
        let data = *mangled.add(L::StdString_ptr).cast::<*const u8>();
        let mut status = 0;
        let demangled = __cxa_demangle(data.cast(), ptr::null_mut(), ptr::null_mut(), &mut status);
        match status {
            0 => {
                let owner = FreeOnDrop(demangled);
                std_string_from_bytes(ret, CStr::from_ptr(owner.0).to_bytes()); // Throws
            }
            -1 => crate::util_exception::throw_util_bad_alloc(),
            _ => {
                let len = *mangled.add(L::StdString_len).cast::<usize>();
                std_string_from_bytes(ret, core::slice::from_raw_parts(data, len)); // Throws
            }
        }
    }
    ret
}
