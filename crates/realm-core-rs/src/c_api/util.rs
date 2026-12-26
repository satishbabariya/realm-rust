//! `object-store/c_api/util.cpp`: the generic entry points on any `WrapC`
//! wrapper. They dispatch through the `WrapC` vtable:
//! [D1, D0, clone, is_frozen, equals, get_thread_safe_reference]. Release
//! builds compile `cast_ptr`'s `REALM_ASSERT` on the cookie out.

use super::wrap_err;

use crate::alloc::c_free as free;

/// `WrapC` virtual slot `i` of `p`.
unsafe fn vslot(p: *const u8, i: usize) -> *const u8 {
    let vt = *(p as *const *const *const u8);
    *vt.add(i)
}

const SLOT_D0: usize = 1;
const SLOT_CLONE: usize = 2;
const SLOT_IS_FROZEN: usize = 3;
const SLOT_EQUALS: usize = 4;
const SLOT_GET_TSR: usize = 5;

/// `void realm_free(void* buffer)`
#[no_mangle]
pub unsafe extern "C" fn realm_free(buffer: *mut u8) {
    if !buffer.is_null() {
        free(buffer);
    }
}

/// `void realm_release(void* ptr)`: `delete cast_ptr(ptr)`, the deleting
/// destructor through the vtable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_release(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vslot(ptr, SLOT_D0));
    d0(ptr)
}

/// `void* realm_clone(const void* ptr)`
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_clone(ptr: *const u8) -> *mut u8 {
    wrap_err(|| unsafe {
        let f: unsafe extern "C-unwind" fn(*const u8) -> *mut u8 = core::mem::transmute(vslot(ptr, SLOT_CLONE));
        Ptr(f(ptr))
    })
    .0
}

/// `bool realm_is_frozen(const void* ptr)`
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_is_frozen(ptr: *const u8) -> bool {
    let f: unsafe extern "C-unwind" fn(*const u8) -> bool = core::mem::transmute(vslot(ptr, SLOT_IS_FROZEN));
    f(ptr)
}

/// `bool realm_equals(const void* a, const void* b)`
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_equals(a: *const u8, b: *const u8) -> bool {
    if a == b {
        return true;
    }
    if a.is_null() || b.is_null() {
        return false;
    }
    let f: unsafe extern "C-unwind" fn(*const u8, *const u8) -> bool = core::mem::transmute(vslot(a, SLOT_EQUALS));
    f(a, b)
}

/// `realm_thread_safe_reference_t* realm_create_thread_safe_reference(const void* ptr)`
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_create_thread_safe_reference(ptr: *const u8) -> *mut u8 {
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
