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

use crate::abi::layout as L;

extern "C" {
    fn __cxa_demangle(mangled: *const u8, buf: *mut u8, len: *mut usize, status: *mut i32) -> *mut u8;
    fn free(p: *mut u8);
    fn strlen(s: *const u8) -> usize;
}

/// `std::free`s the `__cxa_demangle` buffer when dropped, including while a
/// C++ exception unwinds.
struct FreeOnDrop(*mut u8);
impl Drop for FreeOnDrop {
    fn drop(&mut self) {
        unsafe { free(self.0) }
    }
}

/// `std::string util::demangle(const std::string&)` (sret).
#[export_name = "_ZN5realm4util8demangleERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn util_demangle(ret: *mut u8, mangled: *const u8) -> *mut u8 {
    let mut status: i32 = 0;
    let p = __cxa_demangle(*(mangled.add(L::StdString_ptr) as *const *const u8), core::ptr::null_mut(), core::ptr::null_mut(), &mut status);
    match status {
        0 => {
            let owner = FreeOnDrop(p);
            let bytes = core::slice::from_raw_parts(p, strlen(p));
            crate::unicode::std_string_from_bytes(ret, bytes);
            drop(owner);
        }
        -1 => crate::thread::throw_util_bad_alloc(),
        _ => {
            let bytes = core::slice::from_raw_parts(
                *(mangled.add(L::StdString_ptr) as *const *const u8),
                *(mangled.add(L::StdString_len) as *const usize),
            );
            crate::unicode::std_string_from_bytes(ret, bytes);
        }
    }
    ret
}
