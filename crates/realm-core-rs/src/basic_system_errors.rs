//! Port of `upstream/src/realm/util/basic_system_errors.cpp`: the
//! `realm.basic_system` error category and `make_error_code`.
//!
//! The category is an anonymous-namespace `std::error_category` subclass held
//! in a function-local static. Its constructor is constexpr, so the object
//! (just a vptr) is initialized at compile time; the guard only registers the
//! destructor with `__cxa_atexit` on first use. That is mirrored exactly: a
//! static object with its vptr already set, a guard word, and the same
//! acquire / atexit / release sequence.
//!
//! The class has internal linkage, so its vtable, RTTI and destructors are
//! local to this module, as they are local to the C++ object. The typeinfo
//! name keeps GCC's leading `*`, which makes libstdc++ compare it by address.
//!
//! `message` uses the GNU `strerror_r` (it returns the message pointer; on
//! null the result is "Unknown error"), copied into an exact-capacity string.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};

use crate::error_category::{delete, destroy, typeinfo, vtable, LocalCategory, Slot};
pub use crate::types::ErrorCode;

extern "C" {
    fn strerror_r(errnum: i32, buf: *mut c_char, len: usize) -> *mut c_char;
}

const NAME: &CStr = c"*N12_GLOBAL__N_115system_categoryE";
static TYPEINFO: [Slot; 3] = typeinfo(NAME);
static VTABLE: [Slot; 10] = vtable(&TYPEINFO, d1, d0, name, message);
// SAFETY: `d1` destroys an object with this vtable.
static CATEGORY: LocalCategory = unsafe { LocalCategory::new(&VTABLE, d1) };

extern "C" fn name(_this: *const u8) -> *const c_char {
    c"realm.basic_system".as_ptr()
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

/// `std::string message(int) const` (sret).
///
/// # Safety
/// `ret` must be writable for a `std::string`.
unsafe extern "C-unwind" fn message(ret: *mut u8, _this: *const u8, value: i32) -> *mut u8 {
    let mut buffer = [0; 257];
    // SAFETY: `strerror_r` gets one byte less than the buffer has, and returns null, a
    // string in the buffer or a static one.
    unsafe {
        let msg = strerror_r(value, buffer.as_mut_ptr(), 256);
        let msg = if msg.is_null() { c"Unknown error" } else { CStr::from_ptr(msg) };
        crate::unicode::std_string_from_bytes(ret, msg.to_bytes()); // Throws
    }
    ret
}

/// `std::error_code make_error_code(basic_system_errors) noexcept`.
#[export_name = "_ZN5realm4util5error15make_error_codeENS1_19basic_system_errorsE"]
pub extern "C" fn make_error_code(err: i32) -> ErrorCode {
    ErrorCode { value: err, category: CATEGORY.get().cast() }
}

/// `const std::error_category& basic_system_error_category()`.
#[export_name = "_ZN5realm4util5error27basic_system_error_categoryEv"]
pub extern "C" fn basic_system_error_category() -> *const u8 {
    CATEGORY.get()
}
