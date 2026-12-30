//! `_impl::UnsupportedSchemaChange` of `object-store/impl/transact_log_handler.cpp`: thrown when another process
//! removed or renamed a table or a column.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::cxx::{operator_delete, PendingException};

#[repr(C)]
pub struct Slot(#[allow(dead_code)] *const u8);
const _: () = assert!(core::mem::size_of::<Slot>() == core::mem::size_of::<*const u8>());
// SAFETY: a `Slot` is an immutable vtable or type-info word, never written
// after link time.
unsafe impl Sync for Slot {}

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZNKSt11logic_error4whatEv"]
    fn logic_error_what();
    #[link_name = "_ZNSt11logic_errorD2Ev"]
    fn logic_error_d2(this: *mut u8);
    /// Defined (weak) by every translation unit that catches it.
    #[link_name = "_ZTIN5realm5_impl23UnsupportedSchemaChangeE"]
    static TI_UNSUPPORTED_SCHEMA_CHANGE: u8;
}
extern "C-unwind" {
    #[link_name = "_ZNSt11logic_errorC2EPKc"]
    fn logic_error_c2(this: *mut u8, what: *const u8);
}

/// offset-to-top, typeinfo, D1, D0, `what` (inherited).
#[export_name = "_ZTVN5realm5_impl23UnsupportedSchemaChangeE"]
pub static VTABLE_UNSUPPORTED_SCHEMA_CHANGE: [Slot; 5] = [
    Slot(core::ptr::null()),
    Slot(&raw const TI_UNSUPPORTED_SCHEMA_CHANGE),
    Slot(unsupported_schema_change_d1 as *const u8),
    Slot(unsupported_schema_change_d0 as *const u8),
    Slot(logic_error_what as *const u8),
];

/// `UnsupportedSchemaChange()`
///
/// # Safety
///
/// `this` is storage for an `UnsupportedSchemaChange`.
#[export_name = "_ZN5realm5_impl23UnsupportedSchemaChangeC2Ev"]
pub unsafe extern "C-unwind" fn unsupported_schema_change_ctor(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        logic_error_c2(
            this,
            c"Schema mismatch detected: another process has modified the Realm file's schema in an incompatible way"
                .as_ptr()
                .cast(),
        );
        *(this as *mut *const u8) = (&raw const VTABLE_UNSUPPORTED_SCHEMA_CHANGE).cast::<u8>().wrapping_add(16);
    }
}
/// # Safety
///
/// `this` is storage for an `UnsupportedSchemaChange`.
#[export_name = "_ZN5realm5_impl23UnsupportedSchemaChangeC1Ev"]
pub unsafe extern "C-unwind" fn unsupported_schema_change_ctor_c1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        unsupported_schema_change_ctor(this)
    }
}
/// D2 / D1: reset the vptr, then `~logic_error`.
///
/// # Safety
///
/// `this` points to a constructed `UnsupportedSchemaChange`, not used again.
#[export_name = "_ZN5realm5_impl23UnsupportedSchemaChangeD2Ev"]
pub unsafe extern "C" fn unsupported_schema_change_d2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *(this as *mut *const u8) = (&raw const VTABLE_UNSUPPORTED_SCHEMA_CHANGE).cast::<u8>().wrapping_add(16);
        logic_error_d2(this);
    }
}
/// # Safety
///
/// `this` points to a constructed `UnsupportedSchemaChange`, not used again.
#[export_name = "_ZN5realm5_impl23UnsupportedSchemaChangeD1Ev"]
pub unsafe extern "C" fn unsupported_schema_change_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        unsupported_schema_change_d2(this)
    }
}
/// D0: D1, then `operator delete(this, 16)`.
///
/// # Safety
///
/// `this` points to a heap `UnsupportedSchemaChange`, not used again.
#[export_name = "_ZN5realm5_impl23UnsupportedSchemaChangeD0Ev"]
pub unsafe extern "C" fn unsupported_schema_change_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        unsupported_schema_change_d1(this);
        operator_delete(this, crate::abi::layout::StdLogicError_SIZE);
    }
}

/// `TransactLogValidationMixin::schema_error()`
#[cold]
#[inline(never)]
pub(super) fn throw_unsupported_schema_change() -> ! {
    let pe = PendingException::new(crate::abi::layout::StdLogicError_SIZE);
    // SAFETY: `pe` is fresh storage of the exception's size; the type info
    // and destructor match the class built.
    unsafe {
        unsupported_schema_change_ctor(pe.ptr());
        pe.throw(&raw const TI_UNSUPPORTED_SCHEMA_CHANGE, unsupported_schema_change_d1)
    }
}
