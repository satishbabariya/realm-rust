//! `std::mutex` and `util::Mutex` in objects that C++ and Rust share.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::mem::size_of;

use crate::abi::layout as L;
use crate::thread::{mutex_destroy_failed, mutex_lock_failed};

extern "C" {
    fn pthread_mutex_lock(mutex: *mut Mutex) -> i32;
    fn pthread_mutex_unlock(mutex: *mut Mutex) -> i32;
    fn pthread_mutex_destroy(mutex: *mut Mutex) -> i32;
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
