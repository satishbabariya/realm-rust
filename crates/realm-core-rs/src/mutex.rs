//! `std::mutex`, `util::Mutex` and the mutexes of the lock file, in objects that C++ and Rust
//! share.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, UnsafeCell};
use core::mem::{size_of, ManuallyDrop};

use crate::abi::layout as L;
use crate::thread::{
    mutex_destroy_failed, mutex_init_as_process_shared, mutex_lock_failed, robust_mutex_is_valid,
    robust_mutex_low_level_lock, robust_mutex_mark_as_consistent, robust_mutex_try_low_level_lock,
};

extern "C" {
    fn pthread_mutex_lock(mutex: *mut Mutex) -> i32;
    fn pthread_mutex_unlock(mutex: *mut Mutex) -> i32;
    fn pthread_mutex_destroy(mutex: *mut Mutex) -> i32;
    fn pthread_cond_signal(condition: *mut Condition) -> i32;
    fn pthread_cond_broadcast(condition: *mut Condition) -> i32;
    fn pthread_cond_wait(condition: *mut Condition, mutex: *mut Mutex) -> i32;
}

/// A `pthread_mutex_t`. `std::mutex` and `util::Mutex` have no other member.
#[repr(C)]
pub(crate) struct Mutex(UnsafeCell<[u64; 5]>);
const _: () = assert!(size_of::<Mutex>() == L::StdMutex_SIZE);
// SAFETY: a mutex is made for use from more than one thread.
unsafe impl Sync for Mutex {}

/// Unlocks the mutex when dropped, as `std::lock_guard`.
pub(crate) struct Locked<'a>(&'a Mutex);

impl Mutex {
    /// `PTHREAD_MUTEX_INITIALIZER`
    pub(crate) const fn new() -> Self {
        Mutex(UnsafeCell::new([0; 5]))
    }

    fn as_ptr(&self) -> *mut Mutex {
        (&raw const *self).cast_mut()
    }

    /// `std::mutex::lock()`: throws `std::system_error` if that fails.
    pub(crate) fn lock(&self) -> Locked<'_> {
        extern "C-unwind" {
            #[link_name = "_ZSt20__throw_system_errori"]
            fn throw_system_error(error: i32) -> !;
        }
        // SAFETY: the mutex is initialized.
        let error = unsafe { pthread_mutex_lock(self.as_ptr()) };
        if error != 0 {
            // SAFETY: this only throws.
            unsafe { throw_system_error(error) }
        }
        Locked(self)
    }

    /// `util::Mutex::lock()`: terminates if that fails.
    pub(crate) fn lock_or_terminate(&self) -> Locked<'_> {
        // SAFETY: the mutex is initialized.
        let error = unsafe { pthread_mutex_lock(self.as_ptr()) };
        if error != 0 {
            mutex_lock_failed(error);
        }
        Locked(self)
    }

    /// `~Mutex()` of `util::Mutex`: terminates if the mutex is in use.
    pub(crate) fn destroy(&mut self) {
        // SAFETY: the mutex is initialized. A `pthread_mutex_t` of glibc has no resources, so a
        // use after this is an error, but not undefined.
        let error = unsafe { pthread_mutex_destroy(self.as_ptr()) };
        if error != 0 {
            mutex_destroy_failed(error);
        }
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: this thread has the lock.
        unsafe { pthread_mutex_unlock(self.0.as_ptr()) };
    }
}

/// A `std::condition_variable`: a `pthread_cond_t`, for the threads of one process.
#[repr(C)]
pub(crate) struct Condition(UnsafeCell<[u64; 6]>);
// SAFETY: a condition variable is made for use from more than one thread.
unsafe impl Sync for Condition {}

impl Condition {
    /// `PTHREAD_COND_INITIALIZER`
    pub(crate) const fn new() -> Self {
        Condition(UnsafeCell::new([0; 6]))
    }

    fn as_ptr(&self) -> *mut Condition {
        (&raw const *self).cast_mut()
    }

    pub(crate) fn notify_one(&self) {
        // SAFETY: the condition variable is initialized.
        unsafe { pthread_cond_signal(self.as_ptr()) };
    }

    pub(crate) fn notify_all(&self) {
        // SAFETY: the condition variable is initialized.
        unsafe { pthread_cond_broadcast(self.as_ptr()) };
    }

    /// `wait(lock)`: unlocks the mutex while this thread waits. It can return without a
    /// notification.
    pub(crate) fn wait<'a>(&self, lock: Locked<'a>) -> Locked<'a> {
        // SAFETY: both are initialized, and this thread has the lock.
        let error = unsafe { pthread_cond_wait(self.as_ptr(), lock.0.as_ptr()) };
        assert!(error == 0, "waiting for a condition variable failed");
        lock
    }
}

/// `util::RobustMutex`: a mutex in memory that processes share. A lock tells if its last owner
/// ended without unlocking it.
#[repr(transparent)]
pub(crate) struct RobustMutex(Mutex);
const _: () = assert!(size_of::<RobustMutex>() == L::IpcMutexShared_SIZE);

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

    /// `lock([] {})`: the memory of a dead owner is not repaired.
    fn lock(&self) {
        // SAFETY: the mutex is initialized. If the last owner died, this thread has the lock.
        unsafe {
            if !robust_mutex_low_level_lock(self.as_ptr()) {
                robust_mutex_mark_as_consistent(self.as_ptr());
            }
        }
    }

    /// `try_lock([] {})`
    fn try_lock(&self) -> bool {
        // SAFETY: as in `lock`.
        unsafe {
            match robust_mutex_try_low_level_lock(self.as_ptr()) {
                0 => false,
                1 => true,
                _ => {
                    robust_mutex_mark_as_consistent(self.as_ptr());
                    true
                }
            }
        }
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

/// `util::InterprocessMutex`: a pointer to a [`RobustMutex`], for a part of the lock file.
#[repr(transparent)]
pub(crate) struct InterprocessMutex {
    /// Null before the first `set_shared_part`.
    shared_part: Cell<*const RobustMutex>,
}
const _: () = assert!(size_of::<InterprocessMutex>() == 8 && L::InterprocessMutex_m_shared_part == 0);

/// Unlocks the mutex when dropped, as `std::lock_guard`.
pub(crate) struct InterprocessLocked<'a>(&'a InterprocessMutex);

impl InterprocessMutex {
    /// `InterprocessMutex()`: a mutex without a shared part.
    pub(crate) const fn new() -> Self {
        InterprocessMutex { shared_part: Cell::new(core::ptr::null()) }
    }

    /// The mutex at an address, for files that are not converted yet.
    ///
    /// # Safety
    /// `this` must be an `InterprocessMutex` for `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    /// `set_shared_part(part, path, name)`. The names are for systems without robust mutexes.
    ///
    /// # Safety
    /// `part` must be initialized for as long as this mutex is used.
    pub(crate) unsafe fn set_shared_part(&self, part: *const RobustMutex) {
        self.shared_part.set(part);
    }

    /// The mutex in the lock file.
    pub(crate) fn shared_part(&self) -> &RobustMutex {
        let part = self.shared_part.get();
        assert!(!part.is_null(), "the mutex has no shared part");
        // SAFETY: `set_shared_part` got an initialized mutex.
        unsafe { &*part }
    }

    /// `lock()`. Throws if the state of the mutex is lost.
    pub(crate) fn lock(&self) -> InterprocessLocked<'_> {
        self.shared_part().lock(); // Throws
        InterprocessLocked(self)
    }

    /// `try_lock()`, or `None` if another thread has the lock.
    pub(crate) fn try_lock(&self) -> Option<InterprocessLocked<'_>> {
        self.shared_part().try_lock().then(|| InterprocessLocked(self)) // Throws
    }

    /// The lock that this thread has already. It stays locked.
    ///
    /// # Safety
    /// This thread must have the lock while this exists.
    pub(crate) unsafe fn assume_locked(&self) -> ManuallyDrop<InterprocessLocked<'_>> {
        ManuallyDrop::new(InterprocessLocked(self))
    }

    /// `unlock()`
    ///
    /// # Safety
    /// This thread must have the lock, with no [`InterprocessLocked`] for it.
    pub(crate) unsafe fn unlock(&self) {
        // SAFETY: same contract.
        unsafe { pthread_mutex_unlock(self.shared_part().0.as_ptr()) };
    }
}

impl InterprocessLocked<'_> {
    /// The locked mutex.
    pub(crate) fn shared_part(&self) -> &RobustMutex {
        self.0.shared_part()
    }

    /// Keeps the lock. The caller must call [`InterprocessMutex::unlock`] later.
    pub(crate) fn keep(self) {
        core::mem::forget(self);
    }
}

impl Drop for InterprocessLocked<'_> {
    fn drop(&mut self) {
        // SAFETY: this has the lock.
        unsafe { self.0.unlock() }
    }
}
