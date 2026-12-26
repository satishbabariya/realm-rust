//! Port of `upstream/src/realm/util/misc_errors.cpp`: the `tigthdb.misc`
//! error category (sic) and `make_error_code(misc_errors)`.
//!
//! Same shape as basic_system_errors.rs: an anonymous-namespace
//! `std::error_category` subclass in a function-local static whose constexpr
//! constructor leaves only the guard / `__cxa_atexit` / release sequence to
//! run on first use. Vtable, RTTI and destructors are module-local, as they
//! are local to the C++ object; the typeinfo name keeps GCC's leading `*`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};

use crate::error_category::{delete, destroy, typeinfo, vtable, LocalCategory, Slot};
pub use crate::types::ErrorCode;

const NAME: &CStr = c"*N12_GLOBAL__N_113misc_categoryE";
static TYPEINFO: [Slot; 3] = typeinfo(NAME);
static VTABLE: [Slot; 10] = vtable(&TYPEINFO, d1, d0, name, message);
// SAFETY: `d1` destroys an object with this vtable.
static CATEGORY: LocalCategory = unsafe { LocalCategory::new(&VTABLE, d1) };

extern "C" fn name(_this: *const u8) -> *const c_char {
    c"tigthdb.misc".as_ptr()
}

/// D1 (= D2)
///
/// # Safety
/// As for [`destroy`].
unsafe extern "C" fn d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { destroy(this, &VTABLE) }
}

/// # Safety
/// As for [`delete`].
unsafe extern "C" fn d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { delete(this, &VTABLE) }
}

/// `std::string message(int) const` (sret): "Unknown error" for
/// `error::unknown` (1); any other value falls through the switch to
/// `REALM_ASSERT(false)` (compiled out on this path) and an empty string.
///
/// # Safety
/// `ret` must be writable for a `std::string`.
unsafe extern "C-unwind" fn message(ret: *mut u8, _this: *const u8, value: i32) -> *mut u8 {
    let text: &[u8] = if value == 1 { b"Unknown error" } else { b"" };
    // SAFETY: same contract.
    unsafe { crate::unicode::std_string_from_bytes(ret, text) }; // Throws
    ret
}

/// `std::error_code make_error_code(misc_errors)`.
#[export_name = "_ZN5realm4util5error15make_error_codeENS1_11misc_errorsE"]
pub extern "C" fn make_error_code(err: i32) -> ErrorCode {
    ErrorCode { value: err, category: CATEGORY.get().cast() }
}

/// `const std::error_category& misc_error_category()`.
#[export_name = "_ZN5realm4util5error19misc_error_categoryEv"]
pub extern "C" fn misc_error_category() -> *const u8 {
    CATEGORY.get()
}
