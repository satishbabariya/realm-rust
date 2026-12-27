//! `std::shared_ptr<T>`, for callers that do not look at the control block.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::replace;
use core::ptr::null_mut;

extern "C-unwind" {
    #[link_name = "_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE10_M_releaseEv"]
    fn sp_counted_base_release(control: *mut u8);
}

/// A `std::shared_ptr<T>`: the object, then the control block. It is released when dropped.
#[repr(transparent)]
pub(crate) struct SharedPtr(pub(crate) [*mut u8; 2]);

impl SharedPtr {
    pub(crate) const fn null() -> Self {
        SharedPtr([null_mut(); 2])
    }

    /// # Safety
    /// The second pointer must be null or a control block, and one reference to it is now
    /// that of the result.
    pub(crate) const unsafe fn from_raw(raw: [*mut u8; 2]) -> Self {
        SharedPtr(raw)
    }

    /// Where a function that returns a `shared_ptr` in memory can put it. Drops the old one.
    pub(crate) fn out_ptr(&mut self) -> *mut [*mut u8; 2] {
        self.reset();
        &mut self.0
    }

    /// The result of a function that returns a `shared_ptr` in memory.
    ///
    /// # Safety
    /// `init` must construct a `shared_ptr` at its argument, or leave it null.
    pub(crate) unsafe fn returned_by(init: impl FnOnce(*mut [*mut u8; 2])) -> Self {
        let mut result = Self::null();
        init(&mut result.0); // Throws
        result
    }

    pub(crate) fn get(&self) -> *mut u8 {
        self.0[0]
    }

    pub(crate) fn reset(&mut self) {
        let [_, control] = replace(&mut self.0, [null_mut(); 2]);
        if !control.is_null() {
            // SAFETY: the reference to the block is that of `self`, which is null now.
            unsafe { sp_counted_base_release(control) }
        }
    }
}

impl Clone for SharedPtr {
    fn clone(&self) -> Self {
        let [object, control] = self.0;
        if !control.is_null() {
            // SAFETY: `self` has a reference to the block, so it is alive.
            unsafe { crate::db::sp_add_ref(control) }
        }
        SharedPtr([object, control])
    }
}

impl Drop for SharedPtr {
    fn drop(&mut self) {
        self.reset();
    }
}
