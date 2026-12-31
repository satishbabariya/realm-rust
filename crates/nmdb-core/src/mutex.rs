//! `std::mutex`, `util::Mutex` and the mutexes of the lock file, in objects that C++ and Rust
//! share.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::throw::throw_runtime_error;
use core::cell::UnsafeCell;

use crate::thread::{
    mutex_destroy_failed, mutex_init_as_process_shared, robust_mutex_is_valid,
    robust_mutex_low_level_lock, robust_mutex_mark_as_consistent, robust_mutex_try_low_level_lock,
};


/// A `pthread_mutex_t`. `std::mutex` and `util::Mutex` have no other member.
#[repr(C)]
pub(crate) struct Mutex(UnsafeCell<libc::pthread_mutex_t>);
// SAFETY: a mutex is made for use from more than one thread.
unsafe impl Sync for Mutex {}

/// Unlocks the mutex when dropped, as `std::lock_guard`.
pub(crate) struct Locked<'a>(&'a Mutex);

impl Mutex {
    /// `PTHREAD_MUTEX_INITIALIZER`
    pub(crate) const fn new() -> Self {
        Mutex(UnsafeCell::new(libc::PTHREAD_MUTEX_INITIALIZER))
    }

    fn as_ptr(&self) -> *mut libc::pthread_mutex_t {
        self.0.get()
    }

    /// `std::mutex::lock()`: throws `std::system_error` if that fails.
    pub(crate) fn lock(&self) -> Locked<'_> {
        // SAFETY: the mutex is initialized.
        let error = unsafe { libc::pthread_mutex_lock(self.as_ptr()) };
        if error != 0 {
            throw_mutex_failed(error)
        }
        Locked(self)
    }

    /// `~Mutex()` of `util::Mutex`: terminates if the mutex is in use.
    pub(crate) fn destroy(&mut self) {
        // SAFETY: the mutex is initialized. A `pthread_mutex_t` of glibc has no resources, so a
        // use after this is an error, but not undefined.
        let error = unsafe { libc::pthread_mutex_destroy(self.as_ptr()) };
        if error != 0 {
            mutex_destroy_failed(error);
        }
    }
}

/// `std::__throw_system_error(error)`
#[cold]
pub(crate) fn throw_mutex_failed(error: i32) -> ! {
    throw_runtime_error(std::io::Error::from_raw_os_error(error).to_string().as_bytes())
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: this thread has the lock.
        unsafe { libc::pthread_mutex_unlock(self.0.as_ptr()) };
    }
}

/// A `std::condition_variable`: a `pthread_cond_t`, for the threads of one process.
#[repr(C)]
pub(crate) struct Condition(UnsafeCell<libc::pthread_cond_t>);
// SAFETY: a condition variable is made for use from more than one thread.
unsafe impl Sync for Condition {}

impl Condition {
    /// `PTHREAD_COND_INITIALIZER`
    pub(crate) const fn new() -> Self {
        Condition(UnsafeCell::new(libc::PTHREAD_COND_INITIALIZER))
    }

    fn as_ptr(&self) -> *mut libc::pthread_cond_t {
        self.0.get()
    }

    pub(crate) fn notify_one(&self) {
        // SAFETY: the condition variable is initialized.
        unsafe { libc::pthread_cond_signal(self.as_ptr()) };
    }

    pub(crate) fn notify_all(&self) {
        // SAFETY: the condition variable is initialized.
        unsafe { libc::pthread_cond_broadcast(self.as_ptr()) };
    }

    /// `wait(lock)`: unlocks the mutex while this thread waits. It can return without a
    /// notification.
    pub(crate) fn wait<'a>(&self, lock: Locked<'a>) -> Locked<'a> {
        // SAFETY: both are initialized, and this thread has the lock.
        let error = unsafe { libc::pthread_cond_wait(self.as_ptr(), lock.0.as_ptr()) };
        assert!(error == 0, "waiting for a condition variable failed");
        lock
    }
}

/// `util::RobustMutex`: a mutex in memory that processes share. A lock tells if its last owner
/// ended without unlocking it.
#[repr(transparent)]
pub(crate) struct RobustMutex(Mutex);

impl RobustMutex {
    /// `RobustMutex()`
    ///
    /// # Safety
    /// `this` must be writable, with no mutex in use there. The mutex must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            this.write(RobustMutex(Mutex::new()));
            mutex_init_as_process_shared(this.cast(), 1); // Throws
        }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.0.as_ptr().cast()
    }

    /// `lock([] {})`: the memory of a dead owner is not repaired. Throws if the state of the mutex is lost.
    pub(crate) fn lock(&self) -> RobustLocked<'_> {
        // SAFETY: the mutex is initialized. If the last owner died, this thread has the lock.
        unsafe {
            if !robust_mutex_low_level_lock(self.as_ptr()) {
                robust_mutex_mark_as_consistent(self.as_ptr());
            }
        }
        RobustLocked(self)
    }

    /// `try_lock([] {})`, or `None` if another thread has the lock.
    pub(crate) fn try_lock(&self) -> Option<RobustLocked<'_>> {
        // SAFETY: as in `lock`.
        let is_locked = unsafe {
            match robust_mutex_try_low_level_lock(self.as_ptr()) {
                0 => false,
                1 => true,
                _ => {
                    robust_mutex_mark_as_consistent(self.as_ptr());
                    true
                }
            }
        };
        is_locked.then_some(RobustLocked(self))
    }

    /// `unlock()`
    ///
    /// # Safety
    /// This thread must have the lock, with no [`RobustLocked`] for it.
    pub(crate) unsafe fn unlock(&self) {
        // SAFETY: same contract.
        unsafe { libc::pthread_mutex_unlock(self.0.as_ptr()) };
    }

    /// False if the memory has no mutex of this C library.
    pub(crate) fn is_valid(&self) -> bool {
        // SAFETY: this borrows memory with the size of a mutex.
        unsafe { robust_mutex_is_valid(self.as_ptr()) }
    }

    /// Ends the process if the mutex is in use.
    pub(crate) fn destroy(&mut self) {
        self.0.destroy();
    }
}

/// Unlocks the mutex when dropped, as `std::lock_guard`.
pub(crate) struct RobustLocked<'a>(&'a RobustMutex);

impl RobustLocked<'_> {
    /// Keeps the lock. The caller must call [`RobustMutex::unlock`] later.
    pub(crate) fn keep(self) {
        core::mem::forget(self);
    }
}

impl Drop for RobustLocked<'_> {
    fn drop(&mut self) {
        // SAFETY: this has the lock.
        unsafe { self.0.unlock() }
    }
}
