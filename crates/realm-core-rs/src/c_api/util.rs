//! `object-store/c_api/util.cpp`: the functions for all kinds of handles, and `realm_free()`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::handle::{AnyHandle, OwnedHandle};
use super::wrap_err;
use crate::alloc::c_free;

/// `void realm_free(void* buffer)`
///
/// # Safety
/// `buffer` must be null or a block from `malloc` that is not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_free(buffer: *mut u8) {
    // SAFETY: same contract.
    unsafe { c_free(buffer) }
}

/// `void realm_release(void* ptr)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_release(handle: Option<OwnedHandle>) {
    drop(handle);
}

/// `void* realm_clone(const void* ptr)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_clone(handle: AnyHandle) -> Option<OwnedHandle> {
    wrap_err(|| Some(handle.content().clone_handle())) // Throws
}

/// `bool realm_is_frozen(const void* ptr)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_is_frozen(handle: AnyHandle) -> bool {
    handle.content().is_frozen()
}

/// `bool realm_equals(const void* a, const void* b)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_equals(a: Option<AnyHandle>, b: Option<AnyHandle>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.is(b) || a.content().is_same_as(b), // Throws
        (a, b) => a.is_none() && b.is_none(),
    }
}

/// `realm_thread_safe_reference_t* realm_create_thread_safe_reference(const void* ptr)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_create_thread_safe_reference(handle: AnyHandle) -> Option<OwnedHandle> {
    wrap_err(|| Some(handle.content().reference())) // Throws
}
