//! Handles for values that are ordinary Rust types.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::handles::{WrapC, WRAPC_COOKIE};
use crate::abi::vtable::{address_point, Slot};

/// A handle that Rust code makes. The caller has its address. `realm_release()` and the other functions for all
/// kinds of handles call its virtual functions, so it starts with a vptr as the C++ class did.
#[repr(C)]
pub(crate) struct Handle<T> {
    base: WrapC,
    pub(super) value: T,
}

/// What a [`Handle`] can have.
pub(crate) trait Content: 'static {
    /// Made by [`handle_content!`].
    const VTABLE: &'static [Slot; 8];
}

impl<T: Content> Handle<T> {
    pub(super) fn new(value: T) -> Self {
        Handle { base: WrapC { vptr: address_point(T::VTABLE), cookie: WRAPC_COOKIE }, value }
    }

    /// What `handle` has, if it is one of these handles.
    pub(super) fn value_of(handle: &WrapC) -> Option<&T> {
        // SAFETY: only these handles have this vptr.
        (handle.vptr == address_point(T::VTABLE)).then(|| unsafe { &(*(&raw const *handle).cast::<Self>()).value })
    }
}

/// The destructor that keeps the memory.
///
/// # Safety
/// `this` must be a handle, which is not used again.
pub(super) unsafe extern "C-unwind" fn handle_drop<T>(this: *mut Handle<T>) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

pub(super) extern "C-unwind" fn handle_delete<T>(this: Box<Handle<T>>) {
    drop(this);
}

pub(super) extern "C-unwind" fn handle_clone<T: Content + Clone>(this: &Handle<T>) -> Box<Handle<T>> {
    Box::new(Handle::new(this.value.clone()))
}

/// For `realm_equals()`: true if both handles have equal values.
pub(super) extern "C-unwind" fn handle_equals<T: Content + PartialEq>(this: &Handle<T>, other: &WrapC) -> bool {
    Handle::value_of(other).is_some_and(|other: &T| this.value == *other)
}

/// Implements [`Content`]: the type, the name of the C++ class of the handle, the function for `realm_clone()`, and
/// the one for `realm_equals()` if there can be several handles for the same value.
macro_rules! handle_content {
    ($type:ty, $name:literal, $clone:expr) => {
        handle_content!($type, $name, $clone, crate::c_api::handles::realm_rs_h_wrapc_equals);
    };
    ($type:ty, $name:literal, $clone:expr, $equals:expr) => {
        impl crate::c_api::handle::Content for $type {
            const VTABLE: &'static [crate::abi::vtable::Slot; 8] = {
                use crate::abi::vtable::{si_class_type_info, Slot};
                use crate::c_api::handle::{handle_delete, handle_drop};
                use crate::c_api::handles::{
                    realm_rs_h_wrapc_get_tsr, realm_rs_h_wrapc_is_frozen, TI_WRAPC,
                };
                static TYPE_INFO: [Slot; 3] = si_class_type_info($name, &raw const TI_WRAPC);
                static VTABLE: [Slot; 8] = [
                    Slot::new(core::ptr::null()),
                    Slot::new((&raw const TYPE_INFO).cast()),
                    Slot::new(handle_drop::<$type> as *const u8),
                    Slot::new(handle_delete::<$type> as *const u8),
                    Slot::new($clone as *const u8),
                    Slot::new(realm_rs_h_wrapc_is_frozen as *const u8),
                    Slot::new($equals as *const u8),
                    Slot::new(realm_rs_h_wrapc_get_tsr as *const u8),
                ];
                &VTABLE
            };
        }
    };
}
pub(super) use handle_content;
