//! Port of `upstream/src/realm/impl/simulated_failure.cpp` as built here:
//! `REALM_ENABLE_SIMULATED_FAILURE` is off, so the object holds only the
//! `realm.simulated_failure` error category (anonymous namespace, so its
//! vtable / RTTI / destructors are module-local and the typeinfo name keeps
//! GCC's leading `*`) and `make_error_code(SimulatedFailure::FailureType)`.
//!
//! `g_error_category` is a namespace-scope constant-initialized object; the
//! C++ registers its destructor with `__cxa_atexit` from `.init_array`. As in
//! misc_ext_errors.rs, that exit-time vptr reset is not mirrored.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};

use crate::error_category::{delete, destroy, typeinfo, vtable, Category, Slot};
pub use crate::types::ErrorCode;

const NAME: &CStr = c"*N12_GLOBAL__N_113ErrorCategoryE";
static TYPEINFO: [Slot; 3] = typeinfo(NAME);
static VTABLE: [Slot; 10] = vtable(&TYPEINFO, d1, d0, name, message);
static CATEGORY: Category = Category::new(&VTABLE);

extern "C" fn name(_this: *const u8) -> *const c_char {
    c"realm.simulated_failure".as_ptr()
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

/// `std::string message(int) const` (sret). Values outside the enum (and
/// `_num_failure_types`) reach `REALM_ASSERT(false)`, compiled out, and
/// return an empty string.
///
/// # Safety
/// `ret` must be writable for a `std::string`.
unsafe extern "C-unwind" fn message(ret: *mut u8, _this: *const u8, value: i32) -> *mut u8 {
    let text: &[u8] = match value {
        0 => b"Simulated failure (generic)",
        1 => b"Simulated failure (group_writer__commit)",
        2 => b"Simulated failure (slab_alloc__reset_free_space_tracking)",
        3 => b"Simulated failure (slab_alloc__remap)",
        4 => b"Simulated failure (shared_group__grow_reader_mapping)",
        5 => b"Simulated failure (sync_client__read_head)",
        6 => b"Simulated failure (sync_server__read_head)",
        _ => b"",
    };
    // SAFETY: same contract.
    unsafe { crate::unicode::std_string_from_bytes(ret, text) }; // Throws
    ret
}

#[export_name = "_ZN5realm5_impl15make_error_codeENS0_16SimulatedFailure11FailureTypeE"]
pub extern "C" fn make_error_code(failure_type: i32) -> ErrorCode {
    ErrorCode { value: failure_type, category: CATEGORY.as_ptr().cast() }
}
