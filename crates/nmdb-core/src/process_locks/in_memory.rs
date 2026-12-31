//! Robust mutexes in the memory of the lock file, which processes with the C++ code use too. From `util/thread.cpp`,
//! `util/interprocess_mutex.hpp` and `util/interprocess_condvar.cpp` of realm-core.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::ffi::{c_int, CStr};
use core::mem::MaybeUninit;

use super::ProcessLocked;
use crate::abi::layout as L;
use crate::error::Error;
use crate::file_mapper::std_system_error;
use crate::terminate::terminate as util_terminate;
use crate::throw::{bad_alloc, throw_foreign, Class};

/// `g_shared_info_version`
pub(crate) const LOCK_FILE_VERSION: u16 = 14;

/// `InterprocessMutex::is_thread_confined`: only the thread that has a lock can release it.
pub(crate) const IS_THREAD_CONFINED: bool = true;

/// The mutexes and condition variables of `SharedInfo`.
#[repr(C)]
pub(crate) struct SharedPart {
    write: ProcessMutex,
    control: ProcessMutex,
    versions: ProcessMutex,
    _room_to_write: SharedCondVar,
    _work_to_do: SharedCondVar,
    _daemon_becomes_ready: SharedCondVar,
    new_commit_available: SharedCondVar,
    pick_next_writer: SharedCondVar,
}

impl SharedPart {
    pub(crate) const SIZE_OF_MUTEX: usize = size_of::<ProcessMutex>();
    pub(crate) const SIZE_OF_CONDVAR: usize = size_of::<SharedCondVar>();

    /// # Safety
    /// `this` must be writable, with none of these in use there. The object must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            for mutex in [&raw mut (*this).write, &raw mut (*this).control, &raw mut (*this).versions] {
                ProcessMutex::construct(mutex); // Throws
            }
            SharedCondVar::construct(&raw mut (*this)._room_to_write); // Throws
            SharedCondVar::construct(&raw mut (*this)._work_to_do); // Throws
            SharedCondVar::construct(&raw mut (*this)._daemon_becomes_ready); // Throws
            SharedCondVar::construct(&raw mut (*this).new_commit_available); // Throws
            SharedCondVar::construct(&raw mut (*this).pick_next_writer); // Throws
        }
    }

    /// False if the memory has no mutex of this C library.
    pub(crate) fn is_valid(&self) -> bool {
        self.control.is_valid()
    }

    /// Wakes processes with the C++ code that wait for a new version. If there are none, it does nothing.
    pub(crate) fn notify_of_commit(&self) {
        self.new_commit_available.notify_all();
    }

    /// Wakes processes with the C++ code that wait for their turn to write.
    pub(crate) fn notify_of_turn(&self) {
        self.pick_next_writer.notify_all();
    }
}

/// The locks of an open database: all of them are in the [`SharedPart`].
pub(crate) struct Locks;

impl Locks {
    pub(crate) fn of_directory(_: &[u8]) -> Result<Self, Error> {
        Ok(Locks)
    }

    pub(crate) fn of_process() -> Self {
        Locks
    }

    pub(crate) fn write<'a>(&'a self, shared: &'a SharedPart) -> &'a ProcessMutex {
        &shared.write
    }

    pub(crate) fn control<'a>(&'a self, shared: &'a SharedPart) -> &'a ProcessMutex {
        &shared.control
    }

    pub(crate) fn versions<'a>(&'a self, shared: &'a SharedPart) -> &'a ProcessMutex {
        &shared.versions
    }
}

/// The shared shape of `{Mutex,CondVar}::{init_failed,attr_init_failed}`: throws if `err` is an error.
fn check_init(err: c_int, what: &[u8]) {
    match err {
        0 => {}
        libc::ENOMEM => bad_alloc().throw(),
        _ => std_system_error(err, what).throw(),
    }
}

/// `util::RobustMutex`: a mutex in memory that processes share. A lock tells if its last owner
/// ended without unlocking it.
#[repr(transparent)]
pub(crate) struct ProcessMutex(UnsafeCell<libc::pthread_mutex_t>);
// SAFETY: a mutex is made for use from more than one thread.
unsafe impl Sync for ProcessMutex {}

impl ProcessMutex {
    /// `RobustMutex()`
    ///
    /// # Safety
    /// `this` must be writable, with no mutex in use there. The mutex must stay in place.
    unsafe fn construct(this: *mut Self) {
        let mut attr = MaybeUninit::<libc::pthread_mutexattr_t>::uninit();
        let attr = attr.as_mut_ptr();
        // SAFETY: `attr` has room for the attributes.
        check_init(unsafe { libc::pthread_mutexattr_init(attr) }, b"pthread_mutexattr_init() failed"); // Throws
        // SAFETY: `attr` is initialized until it is destroyed. The rest is the same contract.
        let error = unsafe {
            libc::pthread_mutexattr_setpshared(attr, libc::PTHREAD_PROCESS_SHARED);
            libc::pthread_mutexattr_setrobust(attr, libc::PTHREAD_MUTEX_ROBUST);
            let error = libc::pthread_mutex_init(this.cast(), attr);
            libc::pthread_mutexattr_destroy(attr);
            error
        };
        check_init(error, b"pthread_mutex_init() failed"); // Throws
    }

    /// `lock([] {})`: the memory of a dead owner is not repaired. Throws if the state of the mutex is lost.
    ///
    /// C++ uses `pthread_mutex_lock`, but this looks at the mutex again from time to time. `unlock` wakes only one of the threads
    /// that wait. If that is killed before it has the lock, and another thread took the lock in the meantime, that one does not
    /// know that there are more. So they would sleep forever, also if nobody has the lock.
    pub(crate) fn lock(&self) -> ProcessLocked<'_> {
        loop {
            // SAFETY: the mutex is initialized, and the time is a local.
            let result = unsafe { libc::pthread_mutex_timedlock(self.0.get(), &in_100_ms()) };
            if result != libc::ETIMEDOUT {
                return self.locked(result);
            }
        }
    }

    /// `try_lock([] {})`, or `None` if another thread has the lock.
    pub(crate) fn try_lock(&self) -> Option<ProcessLocked<'_>> {
        // SAFETY: the mutex is initialized.
        match unsafe { libc::pthread_mutex_trylock(self.0.get()) } {
            libc::EBUSY => None,
            result => Some(self.locked(result)),
        }
    }

    /// The lock after a call that returned `result`.
    fn locked(&self, result: c_int) -> ProcessLocked<'_> {
        match result {
            0 => {}
            libc::EOWNERDEAD => {
                // SAFETY: the last owner died, and this thread has the lock.
                unsafe { libc::pthread_mutex_consistent(self.0.get()) };
            }
            libc::ENOTRECOVERABLE => {
                throw_foreign(Class::StdException, b"Failed to recover consistent state of shared memory")
            }
            err => lock_failed(err),
        }
        ProcessLocked(self)
    }

    /// `unlock()`. If another thread has the lock, this does nothing: a robust mutex knows its owner.
    pub(crate) fn unlock(&self) {
        // SAFETY: the mutex is initialized.
        unsafe { libc::pthread_mutex_unlock(self.0.get()) };
    }

    /// `is_valid()`. If the last owner died, C++ keeps the lock here, and then waits forever for itself when it locks the mutex.
    fn is_valid(&self) -> bool {
        // SAFETY: this borrows memory with the size of a mutex. The lock is ours when it is released.
        unsafe {
            let result = libc::pthread_mutex_trylock(self.0.get());
            if result == libc::EOWNERDEAD {
                libc::pthread_mutex_consistent(self.0.get());
            }
            if result == 0 || result == libc::EOWNERDEAD {
                libc::pthread_mutex_unlock(self.0.get());
            }
            result != libc::EINVAL
        }
    }
}

/// The time in 100 ms, on the clock of `pthread_mutex_timedlock`.
fn in_100_ms() -> libc::timespec {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: the time is a local.
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &raw mut time) };
    let nanoseconds = time.tv_nsec as i64 + 100_000_000;
    time.tv_sec += (nanoseconds / 1_000_000_000) as libc::time_t;
    time.tv_nsec = (nanoseconds % 1_000_000_000) as _;
    time
}

/// `Mutex::lock_failed(err)`: ends the process.
#[cold]
#[track_caller]
fn lock_failed(err: c_int) -> ! {
    let (message, line): (&'static CStr, i64) = match err {
        libc::EDEADLK => (c"pthread_mutex_lock() failed: Recursive locking of mutex (deadlock)", 175),
        libc::EINVAL => (c"pthread_mutex_lock() failed: Invalid mutex object provided", 177),
        libc::EAGAIN => (c"pthread_mutex_lock() failed: Maximum number of recursive locks exceeded", 179),
        _ => (c"pthread_mutex_lock() failed", 181),
    };
    util_terminate(message, cpp_file!("/util/thread.cpp"), line)
}

/// `util::CondVar` in memory that processes share. This only notifies, and never waits for one (see
/// `SharedInfo::wait_for_next_turn`).
#[repr(transparent)]
struct SharedCondVar(UnsafeCell<libc::pthread_cond_t>);
const _: () = assert!(size_of::<SharedCondVar>() == L::IpcCondVarShared_SIZE);

impl SharedCondVar {
    /// `CondVar(CondVar::process_shared_tag())`
    ///
    /// # Safety
    /// `this` must be writable, with no condition variable in use there. It must stay in place.
    unsafe fn construct(this: *mut Self) {
        let mut attr = MaybeUninit::<libc::pthread_condattr_t>::uninit();
        let attr = attr.as_mut_ptr();
        // SAFETY: `attr` has room for the attributes.
        check_init(unsafe { libc::pthread_condattr_init(attr) }, b"pthread_condattr_init() failed"); // Throws
        // SAFETY: `attr` is initialized until it is destroyed. The rest is the same contract.
        let error = unsafe {
            libc::pthread_condattr_setpshared(attr, libc::PTHREAD_PROCESS_SHARED);
            let error = libc::pthread_cond_init(this.cast(), attr);
            libc::pthread_condattr_destroy(attr);
            error
        };
        check_init(error, b"pthread_cond_init() failed"); // Throws
    }

    fn notify_all(&self) {
        // SAFETY: this is initialized.
        unsafe { libc::pthread_cond_broadcast(self.0.get()) };
    }
}
