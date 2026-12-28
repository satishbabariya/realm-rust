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

impl Slot {
    pub(crate) const fn new(address: *const u8) -> Self {
        Slot(address)
    }
}

extern "C" {
    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
}

/// The typeinfo of a class without a base class. The name ends with a NUL.
pub(crate) const fn class_type_info(name: &'static [u8]) -> [Slot; 2] {
    let vtable = (&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>();
    [Slot(vtable.wrapping_add(16)), Slot(name.as_ptr())]
}

/// The typeinfo of a class with one base class. The name ends with a NUL.
pub(crate) const fn si_class_type_info(name: &'static [u8], base: *const u8) -> [Slot; 3] {
    let vtable = (&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>();
    [Slot(vtable.wrapping_add(16)), Slot(name.as_ptr()), Slot(base)]
}

/// The bytes of a name, for a static.
pub(crate) const fn name_bytes<const N: usize>(name: &str) -> [u8; N] {
    *name.as_bytes().first_chunk().expect("the length is that of the name")
}
