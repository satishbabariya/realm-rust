//! Port of `upstream/src/realm/impl/simulated_failure.cpp` as built here:
//! `REALM_ENABLE_SIMULATED_FAILURE` is off, so the object holds only the
//! `realm.simulated_failure` error category (anonymous namespace, so its
//! vtable / RTTI / destructors are module-local and the typeinfo name keeps
//! GCC's leading `*`) and `make_error_code(SimulatedFailure::FailureType)`.
//!
//! `g_error_category` is a namespace-scope constant-initialized object; the
//! C++ registers its destructor with `__cxa_atexit` from `.init_array`. As in
//! misc_ext_errors.rs, that exit-time vptr reset is not mirrored.

use core::cell::UnsafeCell;

#[repr(transparent)]
struct Slot(*const u8);
unsafe impl Sync for Slot {}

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

static TS_CATEGORY: [u8; 33] = *b"*N12_GLOBAL__N_113ErrorCategoryE\0";

static TI_CATEGORY: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_CATEGORY.as_ptr()),
    Slot(&raw const TYPEINFO_ERROR_CATEGORY),
];

/// offset-to-top, typeinfo, D1, D0, `name`, `_M_message` (inherited),
/// `message`, `default_error_condition`, both `equivalent`s (inherited).
static CATEGORY_VTABLE: [Slot; 10] = [
    Slot(core::ptr::null()),
    Slot(TI_CATEGORY.as_ptr().cast()),
    Slot(category_d1 as *const u8),
    Slot(category_d0 as *const u8),
    Slot(category_name as *const u8),
    Slot(error_category_m_message as *const u8),
    Slot(category_message as *const u8),
    Slot(error_category_default_error_condition as *const u8),
    Slot(error_category_equivalent_condition as *const u8),
    Slot(error_category_equivalent_code as *const u8),
];

struct Category(UnsafeCell<*const u8>);
unsafe impl Sync for Category {}

static G_ERROR_CATEGORY: Category =
    Category(UnsafeCell::new((&raw const CATEGORY_VTABLE).cast::<u8>().wrapping_add(16)));

unsafe extern "C" fn category_name(_this: *const u8) -> *const u8 {
    b"realm.simulated_failure\0".as_ptr()
}

/// D1 (= D2): reset the vptr, then `~error_category`.
unsafe extern "C" fn category_d1(this: *mut u8) {
    *(this as *mut *const u8) = (&raw const CATEGORY_VTABLE).cast::<u8>().wrapping_add(16);
    error_category_d2(this);
}

/// D0: D1, then `operator delete(this, 8)`.
unsafe extern "C" fn category_d0(this: *mut u8) {
    category_d1(this);
    operator_delete(this, 8);
}

/// `std::string message(int) const` (sret). Values outside the enum (and
/// `_num_failure_types`) reach `REALM_ASSERT(false)`, compiled out, and
/// return an empty string.
unsafe extern "C-unwind" fn category_message(ret: *mut u8, _this: *const u8, value: i32) -> *mut u8 {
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
    crate::unicode::std_string_from_bytes(ret, text);
    ret
}

/// `std::error_code` returned in RAX (value) / RDX (category).
#[repr(C)]
pub struct ErrorCode {
    value: i32,
    category: *const u8,
}

#[export_name = "_ZN5realm5_impl15make_error_codeENS0_16SimulatedFailure11FailureTypeE"]
pub unsafe extern "C" fn make_error_code(failure_type: i32) -> ErrorCode {
    ErrorCode { value: failure_type, category: G_ERROR_CATEGORY.0.get() as *const u8 }
}
