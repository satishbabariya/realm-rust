//! What Rust-defined subclasses of `std::error_category` have in common.
//!
//! Such a class adds no fields, so an object is one vptr, which its `constexpr`
//! constructor sets at compile time.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::ffi::{c_char, CStr};
use core::sync::atomic::{AtomicU8, Ordering};

pub use crate::abi::vtable::Slot;
use crate::abi::vtable::address_point;
use crate::cxx::operator_delete;

extern "C" {
    fn __cxa_guard_acquire(g: *mut u64) -> i32;
    fn __cxa_guard_release(g: *mut u64);
    fn __cxa_atexit(f: Dtor, obj: *mut u8, dso: *mut u8) -> i32;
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
}

/// `~T()`
pub(crate) type Dtor = unsafe extern "C" fn(*mut u8);
/// `const char* name() const noexcept`
pub(crate) type Name = extern "C" fn(*const u8) -> *const c_char;
/// `std::string message(int) const` (sret)
pub(crate) type Message = unsafe extern "C-unwind" fn(*mut u8, *const u8, i32) -> *mut u8;

/// The typeinfo of a class whose typeinfo name is `name`.
pub(crate) const fn typeinfo(name: &'static CStr) -> [Slot; 3] {
    [
        Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(name.as_ptr().cast()),
        Slot(&raw const TYPEINFO_ERROR_CATEGORY),
    ]
}

/// The vtable of a class that overrides only `name` and `message`.
pub(crate) const fn vtable(ti: &'static [Slot; 3], d1: Dtor, d0: Dtor, name: Name, message: Message) -> [Slot; 10] {
    [
        Slot(core::ptr::null()), // offset to top
        Slot(ti.as_ptr().cast()),
        Slot(d1 as *const u8),
        Slot(d0 as *const u8),
        Slot(name as *const u8),
        Slot(error_category_m_message as *const u8),
        Slot(message as *const u8),
        Slot(error_category_default_error_condition as *const u8),
        Slot(error_category_equivalent_condition as *const u8),
        Slot(error_category_equivalent_code as *const u8),
    ]
}

/// The destructor of a class with this vtable: reset the vptr, then
/// `~error_category`.
///
/// # Safety
/// `this` must be an object of the class that is not used again.
pub(crate) unsafe fn destroy(this: *mut u8, vtable: &'static [Slot; 10]) {
    // SAFETY: the object is one vptr.
    unsafe {
        this.cast::<*const u8>().write(address_point(vtable));
        error_category_d2(this);
    }
}

/// The deleting destructor.
///
/// # Safety
/// As for [`destroy`], and `this` must come from `operator new`.
pub(crate) unsafe fn delete(this: *mut u8, vtable: &'static [Slot; 10]) {
    // SAFETY: same contract.
    unsafe {
        destroy(this, vtable);
        operator_delete(this, size_of::<Category>());
    }
}

/// An object of such a class.
#[repr(transparent)]
pub struct Category(UnsafeCell<*const u8>);
// SAFETY: only the destructor writes to it, when the process exits.
unsafe impl Sync for Category {}

impl Category {
    pub(crate) const fn new(vtable: &'static [Slot; 10]) -> Self {
        Category(UnsafeCell::new(address_point(vtable)))
    }

    pub(crate) const fn as_ptr(&self) -> *const u8 {
        self.0.get().cast()
    }
}

/// A category in a function-local static. The object is ready at compile time, so
/// the first use only registers its destructor, as in C++.
pub(crate) struct LocalCategory {
    category: Category,
    guard: UnsafeCell<u64>,
    d1: Dtor,
}
// SAFETY: the C++ runtime synchronizes the guard, and `Category` is `Sync`.
unsafe impl Sync for LocalCategory {}

impl LocalCategory {
    /// # Safety
    /// `d1` must be the destructor of the class with this vtable.
    pub(crate) const unsafe fn new(vtable: &'static [Slot; 10], d1: Dtor) -> Self {
        LocalCategory { category: Category::new(vtable), guard: UnsafeCell::new(0), d1 }
    }

    pub(crate) fn get(&'static self) -> *const u8 {
        let obj = self.category.as_ptr();
        let guard = self.guard.get();
        // SAFETY: the first byte of a guard says if it is done, and is read with an
        // acquire load. The object is static, so it is there when the process exits.
        unsafe {
            if AtomicU8::from_ptr(guard.cast()).load(Ordering::Acquire) == 0 && __cxa_guard_acquire(guard) != 0 {
                __cxa_atexit(self.d1, obj.cast_mut(), (&raw const __dso_handle).cast_mut());
                __cxa_guard_release(guard);
            }
        }
        obj
    }
}
