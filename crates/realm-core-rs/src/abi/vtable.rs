//! Words of vtables and typeinfo objects that Rust defines for C++ classes.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

/// One word of a vtable or a typeinfo object: an address, an offset or null.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub struct Slot(pub(crate) *const u8);
// SAFETY: a slot is a constant that nothing writes to, and reading it does not read
// what it points to.
unsafe impl Sync for Slot {}
const _: () = assert!(size_of::<Slot>() == 8);

/// The address that a vptr to `vtable` has: after the offset to top and the typeinfo.
pub(crate) const fn address_point(vtable: &'static [Slot]) -> *const u8 {
    vtable.as_ptr().cast::<u8>().wrapping_add(16)
}
