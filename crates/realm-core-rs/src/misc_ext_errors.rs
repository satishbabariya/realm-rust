//! Port of `upstream/src/realm/util/misc_ext_errors.cpp`: the
//! `realm.util.misc_ext` error category (`util::misc_ext_error_category`).
//!
//! `MiscExtErrorCategory` has external linkage, so its vtable, RTTI, typeinfo
//! name and destructors are exported under their C++ names (weak, as the
//! comdats are in C++). The global object's constructor is constexpr (just
//! the vptr), so it is initialized at compile time here as in C++.
//!
//! Not mirrored: the C++ static initializer also registers the destructor
//! with `__cxa_atexit`. That destructor only resets the vptr and calls the
//! empty `~error_category()`, so skipping it is unobservable, and it keeps a
//! startup hook out of every binary that links the Rust crate (the logger
//! port showed that startup ordering can reach file bytes).
//!
//! `message` returns an exact-capacity string, or an empty string for an
//! unknown value (`REALM_ASSERT(false)` compiles to nothing on this path in
//! the oracle object; checked in its disassembly).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};

use crate::error_category::{delete, destroy, typeinfo, vtable, Category, Slot};

#[export_name = "_ZTSN5realm4util20MiscExtErrorCategoryE"]
pub static TS_MISC_EXT: [u8; 36] = *b"N5realm4util20MiscExtErrorCategoryE\0";

#[export_name = "_ZTIN5realm4util20MiscExtErrorCategoryE"]
pub static TI_MISC_EXT: [Slot; 3] = typeinfo(match CStr::from_bytes_with_nul(&TS_MISC_EXT) {
    Ok(name) => name,
    Err(_) => panic!("the name ends with its only NUL"),
});

#[export_name = "_ZTVN5realm4util20MiscExtErrorCategoryE"]
pub static VTABLE_MISC_EXT: [Slot; 10] =
    vtable(&TI_MISC_EXT, misc_ext_d1, misc_ext_d0, misc_ext_name, misc_ext_message);

/// `util::MiscExtErrorCategory util::misc_ext_error_category`
#[export_name = "_ZN5realm4util23misc_ext_error_categoryE"]
pub static MISC_EXT_ERROR_CATEGORY: Category = Category::new(&VTABLE_MISC_EXT);

/// `const char* MiscExtErrorCategory::name() const noexcept`
#[export_name = "_ZNK5realm4util20MiscExtErrorCategory4nameEv"]
pub extern "C" fn misc_ext_name(_this: *const u8) -> *const c_char {
    c"realm.util.misc_ext".as_ptr()
}

/// # Safety
/// `this` must be a `MiscExtErrorCategory` that is not used again.
#[export_name = "_ZN5realm4util20MiscExtErrorCategoryD2Ev"]
pub unsafe extern "C" fn misc_ext_d2(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { destroy(this, &VTABLE_MISC_EXT) }
}

/// # Safety
/// As for [`misc_ext_d2`].
#[export_name = "_ZN5realm4util20MiscExtErrorCategoryD1Ev"]
pub unsafe extern "C" fn misc_ext_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { misc_ext_d2(this) }
}

/// # Safety
/// As for [`misc_ext_d2`], and `this` must come from `operator new`.
#[export_name = "_ZN5realm4util20MiscExtErrorCategoryD0Ev"]
pub unsafe extern "C" fn misc_ext_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { delete(this, &VTABLE_MISC_EXT) }
}

/// `std::string MiscExtErrorCategory::message(int) const` (sret).
///
/// # Safety
/// `ret` must be writable for a `std::string`.
#[export_name = "_ZNK5realm4util20MiscExtErrorCategory7messageB5cxx11Ei"]
pub unsafe extern "C-unwind" fn misc_ext_message(ret: *mut u8, _this: *const u8, value: i32) -> *mut u8 {
    let text: &[u8] = match value {
        1 => b"End of input",
        2 => b"Premature end of input",
        3 => b"Delimiter not found",
        4 => b"Operation not supported",
        _ => b"",
    };
    // SAFETY: same contract.
    unsafe { crate::unicode::std_string_from_bytes(ret, text) }; // Throws
    ret
}
