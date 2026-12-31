//! Port of `upstream/src/realm/util/thread.cpp`: the out-of-line parts of
//! `Thread`, `Mutex`, `RobustMutex` and `CondVar` (process-shared and robust
//! pthread setup, and the error paths of the header-inline lock/wait code),
//! plus `RobustMutex::NotRecoverable`, whose vtable, RTTI and destructors only
//! thread.o emits, so they are defined here.
//!
//! Build configuration, as the oracle object shows it on Linux/glibc:
//! - `REALM_HAVE_PTHREAD_PROCESS_SHARED` and `REALM_HAVE_ROBUST_PTHREAD_MUTEX`
//!   are defined (glibc >= 2.12): process-shared attrs, `PTHREAD_MUTEX_ROBUST`,
//!   and the `EOWNERDEAD`/`ENOTRECOVERABLE` cases are compiled in.
//! - Neither `REALM_HAVE_PTHREAD_SETNAME`/`GETNAME` nor `_GNU_SOURCE` is set for
//!   this TU, so `Thread::set_name` does nothing and `Thread::get_name` returns
//!   false without touching its argument.
//! - Assertions are off: every `REALM_ASSERT(r == 0)` is unevaluated.
//!
//! `REALM_TERMINATE(msg)` is `util::terminate(msg, __FILE__, __LINE__, {})`;
//! the file and line are the oracle's, so the printed text is identical.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_int, CStr};
use core::mem::MaybeUninit;

use crate::file_mapper::throw_std_system_error;
use crate::terminate::terminate as util_terminate;
use crate::throw::{throw_bad_alloc, throw_foreign, Class};

/// The number of this thread, as `std::thread::id` prints it.
pub(crate) fn current_id() -> usize {
    // SAFETY: `pthread_self` has no preconditions.
    unsafe { libc::pthread_self() as usize }
}


/// `REALM_TERMINATE(message)` at `line` of thread.cpp.
#[cold]
fn terminate(message: &'static CStr, line: i64) -> ! {
    // `__FILE__` as the oracle was compiled.
    const FILE: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/util/thread.cpp");
    util_terminate(message, FILE, line)
}

/// The shared shape of `{Mutex,CondVar}::{init_failed,attr_init_failed}`.
#[cold]
fn init_error(err: c_int, what: &[u8]) -> ! {
    if err == libc::ENOMEM {
        throw_bad_alloc();
    }
    throw_std_system_error(err, what)
}

/// `throw NotRecoverable();`
#[cold]
fn throw_not_recoverable() -> ! {
    throw_foreign(Class::StdException, b"Failed to recover consistent state of shared memory")
}

// --- Mutex ------------------------------------------------------------------

/// `void Mutex::init_as_process_shared(bool robust_if_available)`.
/// `m_impl` is the first member.
///
/// # Safety
/// `this` must be writable, with no mutex in use there.
pub unsafe fn mutex_init_as_process_shared(this: *mut u8, robust_if_available: i32) {
    let robust = robust_if_available as u8 != 0; // bool arrives in the low byte
    let mut attr = MaybeUninit::<libc::pthread_mutexattr_t>::uninit();
    let attr = attr.as_mut_ptr();
    // SAFETY: `attr` has room for the attributes.
    let r = unsafe { libc::pthread_mutexattr_init(attr) };
    if r != 0 {
        mutex_attr_init_failed(r); // Throws
    }
    // SAFETY: `attr` is initialized until it is destroyed. The rest is the caller's
    // guarantee.
    let r = unsafe {
        libc::pthread_mutexattr_setpshared(attr, libc::PTHREAD_PROCESS_SHARED);
        if robust {
            libc::pthread_mutexattr_setrobust(attr, libc::PTHREAD_MUTEX_ROBUST);
        }
        let r = libc::pthread_mutex_init(this.cast(), attr);
        libc::pthread_mutexattr_destroy(attr);
        r
    };
    if r != 0 {
        mutex_init_failed(r); // Throws
    }
}

pub(crate) fn mutex_init_failed(err: c_int) -> ! {
    init_error(err, b"pthread_mutex_init() failed")
}

pub fn mutex_attr_init_failed(err: c_int) -> ! {
    init_error(err, b"pthread_mutexattr_init() failed")
}

pub(crate) fn mutex_destroy_failed(err: c_int) -> ! {
    match err {
        libc::EBUSY => terminate(c"Destruction of mutex in use", 166),
        _ => terminate(c"pthread_mutex_destroy() failed", 167),
    }
}

pub(crate) fn mutex_lock_failed(err: c_int) -> ! {
    match err {
        libc::EDEADLK => terminate(c"pthread_mutex_lock() failed: Recursive locking of mutex (deadlock)", 175),
        libc::EINVAL => terminate(c"pthread_mutex_lock() failed: Invalid mutex object provided", 177),
        libc::EAGAIN => terminate(c"pthread_mutex_lock() failed: Maximum number of recursive locks exceeded", 179),
        _ => terminate(c"pthread_mutex_lock() failed", 181),
    }
}

// --- RobustMutex (privately derives from Mutex; m_impl at 0) ----------------

/// The time in 100 ms, on the clock of `pthread_mutex_timedlock`.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn in_100_ms() -> libc::timespec {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: the time is a local.
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &raw mut time) };
    let nanoseconds = time.tv_nsec as i64 + 100_000_000;
    time.tv_sec += (nanoseconds / 1_000_000_000) as libc::time_t;
    time.tv_nsec = (nanoseconds % 1_000_000_000) as _;
    time
}

/// `bool RobustMutex::low_level_lock()`: false if the last owner died.
///
/// C++ uses `pthread_mutex_lock`, but this looks at the mutex again from time to time. `unlock` wakes only one of the threads that
/// wait. If that is killed before it has the lock, and another thread took the lock in the meantime, that one does not know that
/// there are more. So they would sleep forever, also if nobody has the lock.
///
/// # Safety
/// `this` must be an initialized mutex.
pub unsafe fn robust_mutex_low_level_lock(this: *mut u8) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let result = loop {
        // SAFETY: same contract.
        let result = unsafe { libc::pthread_mutex_timedlock(this.cast(), &in_100_ms()) };
        if result != libc::ETIMEDOUT {
            break result;
        }
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    // SAFETY: same contract.
    let result = unsafe { libc::pthread_mutex_lock(this.cast()) };
    match result {
        0 => true,
        libc::EOWNERDEAD => false,
        libc::ENOTRECOVERABLE => throw_not_recoverable(),
        err => mutex_lock_failed(err),
    }
}

/// `int RobustMutex::try_low_level_lock()`: 1 if locked, 0 if another thread has the
/// lock, -1 if it is locked but the last owner died.
///
/// # Safety
/// `this` must be an initialized mutex.
pub unsafe fn robust_mutex_try_low_level_lock(this: *mut u8) -> c_int {
    // SAFETY: same contract.
    match unsafe { libc::pthread_mutex_trylock(this.cast()) } {
        0 => 1,
        libc::EBUSY => 0,
        libc::EOWNERDEAD => -1,
        libc::ENOTRECOVERABLE => throw_not_recoverable(),
        err => mutex_lock_failed(err),
    }
}

/// `bool RobustMutex::is_valid() noexcept`. If the last owner died, C++ keeps the lock here, and then waits forever for itself
/// when it locks the mutex.
///
/// # Safety
/// `this` must be readable and writable for a mutex.
pub unsafe fn robust_mutex_is_valid(this: *mut u8) -> bool {
    // SAFETY: same contract. The lock is ours when it is released.
    unsafe {
        let r = libc::pthread_mutex_trylock(this.cast());
        if r == libc::EOWNERDEAD {
            libc::pthread_mutex_consistent(this.cast());
        }
        if r == 0 || r == libc::EOWNERDEAD {
            libc::pthread_mutex_unlock(this.cast());
        }
        r != libc::EINVAL
    }
}

/// `void RobustMutex::mark_as_consistent() noexcept`.
///
/// # Safety
/// `this` must be an initialized mutex.
pub unsafe fn robust_mutex_mark_as_consistent(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { libc::pthread_mutex_consistent(this.cast()) };
}

// --- CondVar (m_impl at 0) --------------------------------------------------

/// `CondVar::CondVar(process_shared_tag)`. The empty tag takes no register.
///
/// # Safety
/// `this` must be writable, with no condition variable in use there.
pub unsafe fn condvar_ctor_process_shared(this: *mut u8) {
    let mut attr = MaybeUninit::<libc::pthread_condattr_t>::uninit();
    let attr = attr.as_mut_ptr();
    // SAFETY: `attr` has room for the attributes.
    let r = unsafe { libc::pthread_condattr_init(attr) };
    if r != 0 {
        condvar_attr_init_failed(r); // Throws
    }
    // SAFETY: `attr` is initialized until it is destroyed. The rest is the caller's
    // guarantee.
    let r = unsafe {
        libc::pthread_condattr_setpshared(attr, libc::PTHREAD_PROCESS_SHARED);
        let r = libc::pthread_cond_init(this.cast(), attr);
        libc::pthread_condattr_destroy(attr);
        r
    };
    if r != 0 {
        condvar_init_failed(r); // Throws
    }
}

/// C1 (no virtual bases, so the same as C2).
///
/// # Safety
/// As for [`condvar_ctor_process_shared`].
pub unsafe fn condvar_ctor_process_shared_c1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { condvar_ctor_process_shared(this) } // Throws
}

pub fn condvar_init_failed(err: c_int) -> ! {
    init_error(err, b"pthread_cond_init() failed")
}

pub fn condvar_attr_init_failed(err: c_int) -> ! {
    init_error(err, b"pthread_condattr_init() failed")
}

pub fn condvar_destroy_failed(err: c_int) -> ! {
    match err {
        libc::EBUSY => terminate(c"Destruction of condition variable in use", 316),
        _ => terminate(c"pthread_cond_destroy() failed", 317),
    }
}
