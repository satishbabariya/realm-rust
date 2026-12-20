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

use core::cell::UnsafeCell;

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}
const _: () = assert!(core::mem::size_of::<Slot>() == 8);

extern "C" {
    #[link_name = "_ZNSt3_V214error_categoryD2Ev"]
    fn error_category_d2(this: *mut u8);
    #[link_name = "_ZNKSt3_V214error_category10_M_messageB5cxx11Ei"]
    fn error_category_m_message();
    #[link_name = "_ZNKSt3_V214error_category23default_error_conditionEi"]
    fn error_category_default_error_condition();
    #[link_name = "_ZNKSt3_V214error_category10equivalentEiRKSt15error_condition"]
    fn error_category_equivalent_condition();
    #[link_name = "_ZNKSt3_V214error_category10equivalentERKSt10error_codei"]
    fn error_category_equivalent_code();
    #[link_name = "_ZTINSt3_V214error_categoryE"]
    static TYPEINFO_ERROR_CATEGORY: u8;
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
}

#[export_name = "_ZTSN5realm4util20MiscExtErrorCategoryE"]
pub static TS_MISC_EXT: [u8; 36] = *b"N5realm4util20MiscExtErrorCategoryE\0";

#[export_name = "_ZTIN5realm4util20MiscExtErrorCategoryE"]
pub static TI_MISC_EXT: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_MISC_EXT.as_ptr()),
    Slot(&raw const TYPEINFO_ERROR_CATEGORY),
];

/// offset-to-top, typeinfo, D1, D0, `name`, `_M_message` (inherited),
/// `message`, `default_error_condition`, both `equivalent`s (inherited).
#[export_name = "_ZTVN5realm4util20MiscExtErrorCategoryE"]
pub static VTABLE_MISC_EXT: [Slot; 10] = [
    Slot(core::ptr::null()),
    Slot(TI_MISC_EXT.as_ptr().cast()),
    Slot(misc_ext_d1 as *const u8),
    Slot(misc_ext_d0 as *const u8),
    Slot(misc_ext_name as *const u8),
    Slot(error_category_m_message as *const u8),
    Slot(misc_ext_message as *const u8),
    Slot(error_category_default_error_condition as *const u8),
    Slot(error_category_equivalent_condition as *const u8),
    Slot(error_category_equivalent_code as *const u8),
];

/// The global object: one vptr, set at compile time (constexpr ctor).
#[repr(transparent)]
pub struct Category(UnsafeCell<*const u8>);
unsafe impl Sync for Category {}

/// `util::MiscExtErrorCategory util::misc_ext_error_category`
#[export_name = "_ZN5realm4util23misc_ext_error_categoryE"]
pub static MISC_EXT_ERROR_CATEGORY: Category =
    Category(UnsafeCell::new((&raw const VTABLE_MISC_EXT).cast::<u8>().wrapping_add(16)));

/// `const char* MiscExtErrorCategory::name() const noexcept`
#[export_name = "_ZNK5realm4util20MiscExtErrorCategory4nameEv"]
pub unsafe extern "C" fn misc_ext_name(_this: *const u8) -> *const u8 {
    b"realm.util.misc_ext\0".as_ptr()
}

/// D2 / D1: reset the vptr, then `~error_category`.
#[export_name = "_ZN5realm4util20MiscExtErrorCategoryD2Ev"]
pub unsafe extern "C" fn misc_ext_d2(this: *mut u8) {
    *(this as *mut *const u8) = (&raw const VTABLE_MISC_EXT).cast::<u8>().wrapping_add(16);
    error_category_d2(this);
}
#[export_name = "_ZN5realm4util20MiscExtErrorCategoryD1Ev"]
pub unsafe extern "C" fn misc_ext_d1(this: *mut u8) {
    misc_ext_d2(this)
}

/// D0: D1, then `operator delete(this, 8)`.
#[export_name = "_ZN5realm4util20MiscExtErrorCategoryD0Ev"]
pub unsafe extern "C" fn misc_ext_d0(this: *mut u8) {
    misc_ext_d1(this);
    operator_delete(this, 8);
}

/// `std::string MiscExtErrorCategory::message(int) const` (sret).
#[export_name = "_ZNK5realm4util20MiscExtErrorCategory7messageB5cxx11Ei"]
pub unsafe extern "C-unwind" fn misc_ext_message(ret: *mut u8, _this: *const u8, value: i32) -> *mut u8 {
    let text: &[u8] = match value {
        1 => b"End of input",
        2 => b"Premature end of input",
        3 => b"Delimiter not found",
        4 => b"Operation not supported",
        _ => b"",
    };
    crate::unicode::std_string_from_bytes(ret, text);
    ret
}
