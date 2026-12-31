//! Locks on files in the directory `<database>.management`.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use super::ProcessLocked;
use crate::error::{Error, OrThrow};
use crate::file::{as_path, errno_of, retry};
use crate::file_mapper::system_error;

/// Another number than any version of the C++ code has.
pub(crate) const LOCK_FILE_VERSION: u16 = 1000;

/// Another thread can release a lock than the one that took it.
pub(crate) const IS_THREAD_CONFINED: bool = false;

/// What the locks need in the memory of the lock file: nothing.
#[repr(C)]
pub(crate) struct SharedPart;

impl SharedPart {
    pub(crate) const SIZE_OF_MUTEX: usize = 0;
    pub(crate) const SIZE_OF_CONDVAR: usize = 0;

    /// # Safety
    /// None here, but there is one for the locks in memory.
    pub(crate) unsafe fn construct(_: *mut Self) {}

    pub(crate) fn is_valid(&self) -> bool {
        true
    }

    pub(crate) fn notify_of_commit(&self) {}

    pub(crate) fn notify_of_turn(&self) {}
}

/// The locks of an open database.
pub(crate) struct Locks {
    write: ProcessMutex,
    control: ProcessMutex,
    versions: ProcessMutex,
}

impl Locks {
    /// The locks of the database that has this directory for its files.
    pub(crate) fn of_directory(path: &[u8]) -> Result<Self, Error> {
        let directory = as_path(path);
        Ok(Locks {
            write: ProcessMutex::of_file(&directory.join("write.lock"))?,
            control: ProcessMutex::of_file(&directory.join("control.lock"))?,
            versions: ProcessMutex::of_file(&directory.join("versions.lock"))?,
        })
    }

    /// The locks of a database that only this process has.
    pub(crate) fn of_process() -> Self {
        let mutex = || ProcessMutex { is_taken: Mutex::new(false), freed: Condvar::new(), file: None };
        Locks { write: mutex(), control: mutex(), versions: mutex() }
    }

    pub(crate) fn write<'a>(&'a self, _: &'a SharedPart) -> &'a ProcessMutex {
        &self.write
    }

    pub(crate) fn control<'a>(&'a self, _: &'a SharedPart) -> &'a ProcessMutex {
        &self.control
    }

    pub(crate) fn versions<'a>(&'a self, _: &'a SharedPart) -> &'a ProcessMutex {
        &self.versions
    }
}

/// A lock on a file. The system has one owner for each open file, so `is_taken` is for the threads that use the same one.
pub(crate) struct ProcessMutex {
    is_taken: Mutex<bool>,
    freed: Condvar,
    file: Option<File>,
}

impl ProcessMutex {
    fn of_file(path: &Path) -> Result<Self, Error> {
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path);
        let file = file.map_err(|error| lock_error(&error))?;
        Ok(ProcessMutex { is_taken: Mutex::new(false), freed: Condvar::new(), file: Some(file) })
    }

    fn is_taken(&self) -> MutexGuard<'_, bool> {
        self.is_taken.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for the lock. Throws if the system cannot lock the file.
    pub(crate) fn lock(&self) -> ProcessLocked<'_> {
        let is_taken = self.freed.wait_while(self.is_taken(), |is_taken| *is_taken);
        *is_taken.unwrap_or_else(PoisonError::into_inner) = true;
        let lock = ProcessLocked(self);
        if let Some(file) = &self.file {
            retry(|| file.lock()).map_err(|error| lock_error(&error)).or_throw();
        }
        lock
    }

    /// `None` if another thread or process has the lock.
    pub(crate) fn try_lock(&self) -> Option<ProcessLocked<'_>> {
        if core::mem::replace(&mut *self.is_taken(), true) {
            return None;
        }
        let lock = ProcessLocked(self);
        let Some(file) = &self.file else { return Some(lock) };
        match file.try_lock() {
            Ok(()) => Some(lock),
            Err(TryLockError::WouldBlock) => None,
            Err(TryLockError::Error(error)) => Err(lock_error(&error)).or_throw(),
        }
    }

    /// Releases the lock, which this process must have.
    pub(crate) fn unlock(&self) {
        // The file comes first, because the next thread locks the same one.
        if let Some(file) = &self.file {
            let _ = file.unlock();
        }
        *self.is_taken() = false;
        self.freed.notify_one();
    }
}

#[cold]
fn lock_error(error: &io::Error) -> Error {
    system_error(errno_of(error), b"locking a file of the database failed")
}
