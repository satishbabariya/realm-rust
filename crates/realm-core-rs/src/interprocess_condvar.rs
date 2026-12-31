//! Port of `upstream/src/realm/util/interprocess_condvar.cpp`.
//!
//! On Linux `REALM_CONDVAR_EMULATION` is off (it follows robust-mutex
//! emulation, which glibc does not need), so an `InterprocessCondVar` is just
//! `SharedPart* m_shared_part`, where `SharedPart` is a process-shared
//! `CondVar` living in the lock file. Every named-pipe path of the source is
//! compiled out; what is left is a thin layer over `CondVar` (thread.rs).
//!
//! The port only notifies, for processes with the C++ code. It never waits for one (see
//! `SharedInfo::wait_for_next_turn`).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, UnsafeCell};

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
}

/// `util::InterprocessCondVar`: a pointer to a [`SharedCondVar`], for a part of the lock file.
#[repr(transparent)]
pub(crate) struct InterprocessCondVar {
    /// Null before the first `set_shared_part`, and after `close`.
    shared_part: Cell<*const SharedCondVar>,
}
const _: () = assert!(size_of::<InterprocessCondVar>() == L::InterprocessCondVar_SIZE);
const _: () = assert!(L::InterprocessCondVar_m_shared_part == 0);

impl InterprocessCondVar {
    pub(crate) const fn new() -> Self {
        InterprocessCondVar { shared_part: Cell::new(core::ptr::null()) }
    }

    /// `close()`: forgets the shared part, which others may still use.
    pub(crate) fn close(&self) {
        self.shared_part.set(core::ptr::null());
    }

    /// `set_shared_part(part, base_path, name, temp_dir)`. The names are for systems that need named
    /// pipes.
    ///
    /// # Safety
    /// `part` must be initialized until this gets another one or is closed.
    pub(crate) unsafe fn set_shared_part(&self, part: *const SharedCondVar) {
        self.shared_part.set(part);
    }

    fn shared_part(&self) -> *mut libc::pthread_cond_t {
        let part = self.shared_part.get();
        assert!(!part.is_null(), "the condition variable has no shared part");
        // SAFETY: the part is a live condition variable; this only takes the address of its cell.
        unsafe { (*part).0.get() }
    }

    /// `notify_all()`
    pub(crate) fn notify_all(&self) {
        // SAFETY: `set_shared_part` got an initialized condition variable.
        unsafe { libc::pthread_cond_broadcast(self.shared_part()) };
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
