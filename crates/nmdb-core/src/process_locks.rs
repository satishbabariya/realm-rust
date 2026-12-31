//! The locks that processes with the same database share. There are three: one for the writer, one for who joins or leaves, and one
//! for the list of versions.
//!
//! Two modules have them, with the same names inside:
//! - `in_memory`: robust mutexes in the memory of the lock file, as in C++. Programs with the C++ code can use the database at the same
//!   time. Only Linux has such mutexes.
//! - `in_files`: locks of the operating system on small files. This is for all other systems. The lock file has a version of its own, so
//!   that a program with the C++ code gives an error and does not use the database without the locks.
//!
//! In both, the system frees the lock of a process that ends. `RUSTFLAGS="--cfg nmdb_locks_in_files"` chooses the second one on
//! Linux too, to test it there.

#[cfg(all(target_os = "linux", not(nmdb_locks_in_files)))]
#[path = "process_locks/in_memory.rs"]
mod chosen;
#[cfg(not(all(target_os = "linux", not(nmdb_locks_in_files))))]
#[path = "process_locks/in_files.rs"]
mod chosen;

pub(crate) use chosen::{Locks, ProcessMutex, SharedPart, IS_THREAD_CONFINED, LOCK_FILE_VERSION};

/// Unlocks the mutex when dropped, as `std::lock_guard`.
pub(crate) struct ProcessLocked<'a>(&'a ProcessMutex);

impl ProcessLocked<'_> {
    /// Keeps the lock. The caller must call [`ProcessMutex::unlock`] later.
    pub(crate) fn keep(self) {
        core::mem::forget(self);
    }
}

impl Drop for ProcessLocked<'_> {
    fn drop(&mut self) {
        self.0.unlock();
    }
}
