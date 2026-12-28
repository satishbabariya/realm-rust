//! `util::UniqueFunction<void()>`: owns an object with a virtual call operator.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ptr::null_mut;

/// The vtable of `UniqueFunction<void()>::Impl`, from its address point.
#[repr(C)]
struct ImplVtable {
    destroy: unsafe extern "C-unwind" fn(*mut Impl),
    delete: unsafe extern "C-unwind" fn(*mut Impl),
    call: unsafe extern "C-unwind" fn(*mut Impl),
}

/// `UniqueFunction<void()>::Impl`. What follows depends on the function.
#[repr(C)]
pub(crate) struct Impl {
    vtable: *const ImplVtable,
}

impl Impl {
    /// The base of an object with the vtable that `vptr` points to.
    ///
    /// # Safety
    /// `vptr` must be the address point of a vtable of a subclass of `Impl`, for an object
    /// that has this base at its start.
    pub(crate) const unsafe fn new(vptr: *const u8) -> Self {
        Impl { vtable: vptr.cast() }
    }
}

/// `util::UniqueFunction<void()>`.
#[repr(transparent)]
pub(crate) struct UniqueFunction(*mut Impl);

// SAFETY: a pointer to an object on the heap can move.
unsafe impl crate::libstdcxx::Movable for UniqueFunction {}

impl UniqueFunction {
    /// # Safety
    /// `object` must be null or a new object from `operator new`, which this owns now.
    pub(crate) unsafe fn from_raw(object: *mut Impl) -> Self {
        UniqueFunction(object)
    }

    pub(crate) const fn empty() -> Self {
        UniqueFunction(null_mut())
    }

    /// The object of the function, or null.
    pub(crate) fn as_ptr(&self) -> *mut Impl {
        self.0
    }

    /// Moves the function out. This is then empty.
    pub(crate) fn take(&mut self) -> Self {
        UniqueFunction(core::mem::replace(&mut self.0, null_mut()))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_null()
    }

    /// Calls the function, which must not be empty.
    pub(crate) fn call(&self) {
        assert!(!self.0.is_null());
        // SAFETY: the pointer is to a live object with this vtable.
        unsafe { ((*(*self.0).vtable).call)(self.0) } // Throws
    }
}

impl Drop for UniqueFunction {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this owns the object, whose deleting destructor is in its vtable.
            unsafe { ((*(*self.0).vtable).delete)(self.0) }
        }
    }
}
