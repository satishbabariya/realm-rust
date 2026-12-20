//! Port of `upstream/src/realm/util/misc_errors.cpp`: the `tigthdb.misc`
//! error category (sic) and `make_error_code(misc_errors)`.
//!
//! Same shape as basic_system_errors.rs: an anonymous-namespace
//! `std::error_category` subclass in a function-local static whose constexpr
//! constructor leaves only the guard / `__cxa_atexit` / release sequence to
//! run on first use. Vtable, RTTI and destructors are module-local, as they
//! are local to the C++ object; the typeinfo name keeps GCC's leading `*`.

use core::cell::UnsafeCell;

#[repr(transparent)]
struct Slot(*const u8);
unsafe impl Sync for Slot {}

extern "C" {
    fn __cxa_guard_acquire(g: *mut u64) -> i32;
    fn __cxa_guard_release(g: *mut u64);
    fn __cxa_atexit(f: unsafe extern "C" fn(*mut u8), obj: *mut u8, dso: *mut u8) -> i32;
    static __dso_handle: u8;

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

static TS_MISC_CATEGORY: [u8; 33] = *b"*N12_GLOBAL__N_113misc_categoryE\0";

static TI_MISC_CATEGORY: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_MISC_CATEGORY.as_ptr()),
    Slot(&raw const TYPEINFO_ERROR_CATEGORY),
];

/// offset-to-top, typeinfo, D1, D0, `name`, `_M_message` (inherited),
/// `message`, `default_error_condition`, both `equivalent`s (inherited).
static MISC_CATEGORY_VTABLE: [Slot; 10] = [
    Slot(core::ptr::null()),
    Slot(TI_MISC_CATEGORY.as_ptr().cast()),
    Slot(misc_category_d1 as *const u8),
    Slot(misc_category_d0 as *const u8),
    Slot(misc_category_name as *const u8),
    Slot(error_category_m_message as *const u8),
    Slot(misc_category_message as *const u8),
    Slot(error_category_default_error_condition as *const u8),
    Slot(error_category_equivalent_condition as *const u8),
    Slot(error_category_equivalent_code as *const u8),
];

/// The static object: one vptr, set at compile time (constexpr ctor).
struct Category(UnsafeCell<*const u8>);
unsafe impl Sync for Category {}

static MISC_CATEGORY: Category =
    Category(UnsafeCell::new((&raw const MISC_CATEGORY_VTABLE).cast::<u8>().wrapping_add(16)));

struct Guard(UnsafeCell<u64>);
unsafe impl Sync for Guard {}
static GUARD: Guard = Guard(UnsafeCell::new(0));

unsafe extern "C" fn misc_category_name(_this: *const u8) -> *const u8 {
    b"tigthdb.misc\0".as_ptr()
}

/// D1 (= D2): reset the vptr, then `~error_category`.
unsafe extern "C" fn misc_category_d1(this: *mut u8) {
    *(this as *mut *const u8) = (&raw const MISC_CATEGORY_VTABLE).cast::<u8>().wrapping_add(16);
    error_category_d2(this);
}

/// D0: D1, then `operator delete(this, 8)`.
unsafe extern "C" fn misc_category_d0(this: *mut u8) {
    misc_category_d1(this);
    operator_delete(this, 8);
}

/// `std::string message(int) const` (sret): "Unknown error" for
/// `error::unknown` (1); any other value falls through the switch to
/// `REALM_ASSERT(false)` (compiled out on this path) and an empty string.
unsafe extern "C-unwind" fn misc_category_message(ret: *mut u8, _this: *const u8, value: i32) -> *mut u8 {
    let text: &[u8] = if value == 1 { b"Unknown error" } else { b"" };
    crate::unicode::std_string_from_bytes(ret, text);
    ret
}

/// The function-local static's first-use path: only the destructor is
/// registered. The guard's first byte is checked with an acquire load first.
#[inline(always)]
unsafe fn category() -> *const u8 {
    let obj = MISC_CATEGORY.0.get() as *mut u8;
    let g = GUARD.0.get();
    if core::sync::atomic::AtomicU8::from_ptr(g as *mut u8).load(core::sync::atomic::Ordering::Acquire) == 0
        && __cxa_guard_acquire(g) != 0
    {
        __cxa_atexit(misc_category_d1, obj, (&raw const __dso_handle).cast_mut());
        __cxa_guard_release(g);
    }
    obj
}

/// `std::error_code` returned in RAX (value) / RDX (category).
#[repr(C)]
pub struct ErrorCode {
    value: i32,
    category: *const u8,
}

/// `std::error_code make_error_code(misc_errors)`.
#[export_name = "_ZN5realm4util5error15make_error_codeENS1_11misc_errorsE"]
pub unsafe extern "C" fn make_error_code(err: i32) -> ErrorCode {
    ErrorCode { value: err, category: category() }
}

/// `const std::error_category& misc_error_category()`.
#[export_name = "_ZN5realm4util5error19misc_error_categoryEv"]
pub unsafe extern "C" fn misc_error_category() -> *const u8 {
    category()
}
