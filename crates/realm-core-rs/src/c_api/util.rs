//! `object-store/c_api/util.cpp`: the generic entry points on any `WrapC`
//! wrapper. They dispatch through the `WrapC` vtable:
//! [D1, D0, clone, is_frozen, equals, get_thread_safe_reference]. Release
//! builds compile `cast_ptr`'s `REALM_ASSERT` on the cookie out.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::wrap_err;

use crate::alloc::c_free as free;

/// `WrapC` virtual slot `i` of `p`.
///
/// # Safety
///
/// `p` points to a live polymorphic object whose vtable has at least `i + 1` slots.
unsafe fn vslot(p: *const u8, i: usize) -> *const u8 {
    // SAFETY: the caller guarantees the object and the slot.
    unsafe {
        let vt = *(p as *const *const *const u8);
        *vt.add(i)
    }
}

const SLOT_D0: usize = 1;
const SLOT_CLONE: usize = 2;
const SLOT_IS_FROZEN: usize = 3;
const SLOT_EQUALS: usize = 4;
const SLOT_GET_TSR: usize = 5;

/// `void realm_free(void* buffer)`
///
/// # Safety
///
/// `buffer` is null or a block from `malloc` that is not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_free(buffer: *mut u8) {
    // SAFETY: the caller guarantees the block.
    unsafe {
        if !buffer.is_null() {
            free(buffer);
        }
    }
}

/// `void realm_release(void* ptr)`: `delete cast_ptr(ptr)`, the deleting
/// destructor through the vtable.
///
/// # Safety
///
/// `ptr` is null or points to a live heap `WrapC` wrapper that is not used again.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_release(ptr: *mut u8) {
    // SAFETY: the caller guarantees the wrapper; slot 1 is its deleting destructor.
    unsafe {
        if ptr.is_null() {
            return;
        }
        let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vslot(ptr, SLOT_D0));
        d0(ptr)
    }
}

/// `void* realm_clone(const void* ptr)`
#[no_mangle]
///
/// # Safety
/// `ptr` points to a live `WrapC` wrapper.
pub unsafe extern "C-unwind" fn realm_clone(ptr: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees a live wrapper; its vtable slot CLONE has
    // this signature.
    wrap_err(|| unsafe {
        let f: unsafe extern "C-unwind" fn(*const u8) -> *mut u8 = core::mem::transmute(vslot(ptr, SLOT_CLONE));
        Ptr(f(ptr))
    })
    .0
}

/// `bool realm_is_frozen(const void* ptr)`
///
/// # Safety
///
/// `ptr` points to a live `WrapC` wrapper.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_is_frozen(ptr: *const u8) -> bool {
    // SAFETY: the caller guarantees the wrapper; slot 3 is is_frozen.
    unsafe {
        let f: unsafe extern "C-unwind" fn(*const u8) -> bool = core::mem::transmute(vslot(ptr, SLOT_IS_FROZEN));
        f(ptr)
    }
}

/// `bool realm_equals(const void* a, const void* b)`
///
/// # Safety
///
/// `a` and `b` are null or point to live `WrapC` wrappers.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_equals(a: *const u8, b: *const u8) -> bool {
    // SAFETY: the caller guarantees both; slot 4 is equals.
    unsafe {
        if a == b {
            return true;
        }
        if a.is_null() || b.is_null() {
            return false;
        }
        let f: unsafe extern "C-unwind" fn(*const u8, *const u8) -> bool = core::mem::transmute(vslot(a, SLOT_EQUALS));
        f(a, b)
    }
}

/// `realm_thread_safe_reference_t* realm_create_thread_safe_reference(const void* ptr)`
#[no_mangle]
///
/// # Safety
/// `ptr` points to a live `WrapC` wrapper.
pub unsafe extern "C-unwind" fn realm_create_thread_safe_reference(ptr: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees a live wrapper; its vtable slot GET_TSR has
    // this signature.
    wrap_err(|| unsafe {
        let f: unsafe extern "C-unwind" fn(*const u8) -> *mut u8 = core::mem::transmute(vslot(ptr, SLOT_GET_TSR));
        Ptr(f(ptr))
    })
    .0
}

/// A raw pointer with `{}` = null, for `wrap_err`.
struct Ptr(*mut u8);
impl Default for Ptr {
    fn default() -> Self {
        Ptr(core::ptr::null_mut())
    }
}
