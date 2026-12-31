//! `std::mutex`, `util::Mutex` and `std::condition_variable`: a lock without a value, for the threads of one process.

use std::sync::{self, Condvar, MutexGuard, PoisonError};

#[derive(Default)]
pub(crate) struct Mutex(sync::Mutex<()>);

/// Unlocks the mutex when dropped, as `std::lock_guard`.
pub(crate) struct Locked<'a>(MutexGuard<'a, ()>);

impl Mutex {
    pub(crate) const fn new() -> Self {
        Mutex(sync::Mutex::new(()))
    }

    pub(crate) fn lock(&self) -> Locked<'_> {
        Locked(self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

#[derive(Default)]
pub(crate) struct Condition(Condvar);

impl Condition {
    pub(crate) const fn new() -> Self {
        Condition(Condvar::new())
    }

    pub(crate) fn notify_one(&self) {
        self.0.notify_one();
    }

    pub(crate) fn notify_all(&self) {
        self.0.notify_all();
    }

    /// Unlocks the mutex while this thread waits. It can return without a notification.
    pub(crate) fn wait<'a>(&self, lock: Locked<'a>) -> Locked<'a> {
        Locked(self.0.wait(lock.0).unwrap_or_else(PoisonError::into_inner))
    }
}
