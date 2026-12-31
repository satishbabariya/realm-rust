//! Port of `upstream/src/realm/util/interprocess_condvar.cpp`.
//!
//! On Linux `REALM_CONDVAR_EMULATION` is off (it follows robust-mutex
//! emulation, which glibc does not need), so this is just a process-shared
//! `CondVar` in the lock file.
//!
//! The port only notifies, for processes with the C++ code. It never waits for one (see
//! `SharedInfo::wait_for_next_turn`).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;

use crate::abi::layout as L;
use crate::thread::{condvar_destroy_failed, condvar_init_failed};


/// `util::CondVar` in memory that processes share: a `pthread_cond_t`.
#[repr(transparent)]
pub(crate) struct SharedCondVar(UnsafeCell<libc::pthread_cond_t>);
const _: () = assert!(size_of::<SharedCondVar>() == L::IpcCondVarShared_SIZE);

impl SharedCondVar {
    /// `CondVar()`
    ///
    /// # Safety
    /// `this` must be writable, with no condition variable in use there. It must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self) {
        // SAFETY: same contract.
        let error = unsafe { libc::pthread_cond_init(this.cast(), core::ptr::null()) };
        if error != 0 {
            condvar_init_failed(error); // Throws
        }
    }

    /// `~CondVar()`: ends the process if the condition variable is in use.
    pub(crate) fn destroy(&mut self) {
        // SAFETY: this is initialized. A `pthread_cond_t` of glibc has no resources, so a use after
        // this is an error, but not undefined.
        let error = unsafe { libc::pthread_cond_destroy(self.0.get()) };
        if error != 0 {
            condvar_destroy_failed(error);
        }
    }

    /// `notify_all()`
    pub(crate) fn notify_all(&self) {
        // SAFETY: this is initialized.
        unsafe { libc::pthread_cond_broadcast(self.0.get()) };
    }
}

/// `static void init_shared_part(SharedPart&)`: placement-new
/// `CondVar(CondVar::process_shared_tag())`.
///
/// # Safety
/// `shared` must be writable for a `CondVar`.
pub unsafe fn interprocess_condvar_init_shared_part(shared: *mut u8) {
    // SAFETY: same contract.
    unsafe { crate::thread::condvar_ctor_process_shared_c1(shared) } // Throws
}
