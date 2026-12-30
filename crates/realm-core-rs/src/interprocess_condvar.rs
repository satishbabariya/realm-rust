//! Port of `upstream/src/realm/util/interprocess_condvar.cpp`.
//!
//! On Linux `REALM_CONDVAR_EMULATION` is off (it follows robust-mutex
//! emulation, which glibc does not need), so an `InterprocessCondVar` is just
//! `SharedPart* m_shared_part`, where `SharedPart` is a process-shared
//! `CondVar` living in the lock file. Every named-pipe path of the source is
//! compiled out; what is left is a thin layer over `CondVar` (thread.rs).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, UnsafeCell};

use crate::abi::layout as L;
use crate::mutex::InterprocessLocked;
use crate::thread::{condvar_destroy_failed, condvar_init_failed};

extern "C" {
    fn pthread_cond_wait(c: *mut u8, m: *mut u8) -> i32;
    fn pthread_cond_timedwait(c: *mut u8, m: *mut u8, tp: *const u8) -> i32;
    fn pthread_cond_broadcast(c: *mut u8) -> i32;
    fn pthread_cond_init(c: *mut u8, attr: *const u32) -> i32;
    fn pthread_cond_destroy(c: *mut u8) -> i32;
}

/// `util::CondVar` in memory that processes share: a `pthread_cond_t`.
#[repr(transparent)]
pub(crate) struct SharedCondVar(UnsafeCell<[u64; 6]>);
const _: () = assert!(size_of::<SharedCondVar>() == L::IpcCondVarShared_SIZE);

impl SharedCondVar {
    /// `CondVar()`
    ///
    /// # Safety
    /// `this` must be writable, with no condition variable in use there. It must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self) {
        // SAFETY: same contract.
        let error = unsafe { pthread_cond_init(this.cast(), core::ptr::null()) };
        if error != 0 {
            condvar_init_failed(error); // Throws
        }
    }

    /// `~CondVar()`: ends the process if the condition variable is in use.
    pub(crate) fn destroy(&mut self) {
        // SAFETY: this is initialized. A `pthread_cond_t` of glibc has no resources, so a use after
        // this is an error, but not undefined.
        let error = unsafe { pthread_cond_destroy(self.0.get().cast()) };
        if error != 0 {
            condvar_destroy_failed(error);
        }
    }
}

/// A `timespec`: a time of the real-time clock.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Timespec {
    pub(crate) seconds: i64,
    pub(crate) nanoseconds: i64,
}

impl Timespec {
    /// The time now, in microseconds.
    pub(crate) fn now() -> Self {
        #[repr(C)]
        struct Timeval {
            seconds: i64,
            microseconds: i64,
        }
        extern "C" {
            fn gettimeofday(time: *mut Timeval, zone: *mut u8) -> i32;
        }
        let mut time = Timeval { seconds: 0, microseconds: 0 };
        // SAFETY: `time` is writable, and the zone may be null.
        unsafe { gettimeofday(&mut time, core::ptr::null_mut()) };
        Timespec { seconds: time.seconds, nanoseconds: time.microseconds * 1000 }
    }

    /// This many nanoseconds, less than a second, later.
    pub(crate) fn add_nanoseconds(self, nanoseconds: i64) -> Self {
        let nanoseconds = self.nanoseconds + nanoseconds;
        if nanoseconds >= 1_000_000_000 {
            Timespec { seconds: self.seconds + 1, nanoseconds: nanoseconds - 1_000_000_000 }
        } else {
            Timespec { nanoseconds, ..self }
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

    fn shared_part(&self) -> *mut u8 {
        let part = self.shared_part.get();
        assert!(!part.is_null(), "the condition variable has no shared part");
        part.cast_mut().cast()
    }

    /// `notify_all()`
    pub(crate) fn notify_all(&self) {
        // SAFETY: `set_shared_part` got an initialized condition variable.
        unsafe { pthread_cond_broadcast(self.shared_part()) };
    }

    /// `wait(mutex, deadline)`: unlocks the mutex while this thread waits. It can return without a
    /// notification.
    pub(crate) fn wait(&self, lock: &InterprocessLocked<'_>, deadline: Option<&Timespec>) {
        let condition = self.shared_part();
        let mutex = lock.shared_part().as_ptr();
        // SAFETY: both are initialized, and this thread has the lock. That is still so after an error.
        unsafe {
            let error = match deadline {
                None => pthread_cond_wait(condition, mutex),
                Some(deadline) => pthread_cond_timedwait(condition, mutex, (&raw const *deadline).cast()),
            };
            if error == 0 || (error == L::ETIMEDOUT && deadline.is_some()) {
                return;
            }
            crate::thread::condvar_handle_wait_error(condition, error); // Throws
            // The last owner of the mutex died.
            crate::thread::robust_mutex_mark_as_consistent(mutex);
        }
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
