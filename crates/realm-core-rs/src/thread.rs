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

use crate::abi::layout as L;
use crate::abi::vtable::{address_point, Slot};
use crate::cxx::{operator_delete, PendingException};
use crate::file_mapper::throw_std_system_error;
use crate::terminate::terminate as util_terminate;
use crate::util_exception::throw_util_bad_alloc;

type MutexAttr = [u32; L::PthreadMutexattr_SIZE / 4];
type CondAttr = [u32; L::PthreadCondattr_SIZE / 4];

extern "C" {
    fn pthread_mutexattr_init(attr: *mut u32) -> c_int;
    fn pthread_mutexattr_setpshared(attr: *mut u32, pshared: c_int) -> c_int;
    fn pthread_mutexattr_setrobust(attr: *mut u32, robust: c_int) -> c_int;
    fn pthread_mutexattr_destroy(attr: *mut u32) -> c_int;
    fn pthread_mutex_init(m: *mut u8, attr: *const u32) -> c_int;
    fn pthread_mutex_lock(m: *mut u8) -> c_int;
    fn pthread_mutex_trylock(m: *mut u8) -> c_int;
    fn pthread_mutex_unlock(m: *mut u8) -> c_int;
    fn pthread_mutex_consistent(m: *mut u8) -> c_int;
    fn pthread_condattr_init(attr: *mut u32) -> c_int;
    fn pthread_condattr_setpshared(attr: *mut u32, pshared: c_int) -> c_int;
    fn pthread_condattr_destroy(attr: *mut u32) -> c_int;
    fn pthread_cond_init(c: *mut u8, attr: *const u32) -> c_int;

    #[link_name = "_ZTISt9exception"]
    static TYPEINFO_STD_EXCEPTION: u8;
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZNSt9exceptionD2Ev"]
    fn std_exception_d2(this: *mut u8);
}

/// `REALM_TERMINATE(message)` at `line` of thread.cpp.
#[cold]
fn terminate(message: &'static CStr, line: i64) -> ! {
    // `__FILE__` as the oracle was compiled.
    const FILE: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/util/thread.cpp\0");
    // SAFETY: `message` and `FILE` end with a NUL, and the list of values is empty.
    unsafe { util_terminate(message.as_ptr().cast(), FILE.as_ptr(), line, &mut [0, 0]) }
}

/// The shared shape of `{Mutex,CondVar}::{init_failed,attr_init_failed}`.
#[cold]
fn init_error(err: c_int, what: &[u8]) -> ! {
    if err == L::ENOMEM {
        throw_util_bad_alloc();
    }
    // SAFETY: this only throws an exception.
    unsafe { throw_std_system_error(err, what) }
}

// --- RobustMutex::NotRecoverable : std::exception ---------------------------

#[export_name = "_ZTSN5realm4util11RobustMutex14NotRecoverableE"]
pub static TS_NOT_RECOVERABLE: [u8; 43] = *b"N5realm4util11RobustMutex14NotRecoverableE\0";

#[export_name = "_ZTIN5realm4util11RobustMutex14NotRecoverableE"]
pub static TI_NOT_RECOVERABLE: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_NOT_RECOVERABLE.as_ptr()),
    Slot(&raw const TYPEINFO_STD_EXCEPTION),
];

/// Layout copied from thread.o: offset-to-top, typeinfo, D1, D0, `what`.
#[export_name = "_ZTVN5realm4util11RobustMutex14NotRecoverableE"]
pub static NOT_RECOVERABLE_VTABLE: [Slot; 5] = [
    Slot(core::ptr::null()),
    Slot(TI_NOT_RECOVERABLE.as_ptr().cast()),
    Slot(not_recoverable_d1 as *const u8),
    Slot(not_recoverable_d0 as *const u8),
    Slot(not_recoverable_what as *const u8),
];

/// The base object destructor.
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm4util11RobustMutex14NotRecoverableD2Ev"]
pub unsafe extern "C" fn not_recoverable_d2(this: *mut u8) {
    // SAFETY: same contract. The class adds nothing to `std::exception`.
    unsafe { std_exception_d2(this) }
}

/// The complete object destructor, which is the same.
///
/// # Safety
/// As for [`not_recoverable_d2`].
#[export_name = "_ZN5realm4util11RobustMutex14NotRecoverableD1Ev"]
pub unsafe extern "C" fn not_recoverable_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { not_recoverable_d2(this) }
}

/// The deleting destructor.
///
/// # Safety
/// As for [`not_recoverable_d2`], and `this` must come from `operator new`.
#[export_name = "_ZN5realm4util11RobustMutex14NotRecoverableD0Ev"]
pub unsafe extern "C" fn not_recoverable_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        not_recoverable_d2(this);
        operator_delete(this, L::RobustMutexNotRecoverable_SIZE);
    }
}

#[export_name = "_ZNK5realm4util11RobustMutex14NotRecoverable4whatEv"]
pub extern "C" fn not_recoverable_what(_this: *const u8) -> *const u8 {
    c"Failed to recover consistent state of shared memory".as_ptr().cast()
}

/// `throw NotRecoverable();`
#[cold]
fn throw_not_recoverable() -> ! {
    // SAFETY: the storage has the size of the exception, which is one vptr. The typeinfo
    // and destructor are those of its class.
    unsafe {
        let e = PendingException::new(L::RobustMutexNotRecoverable_SIZE);
        e.ptr().cast::<*const u8>().write(address_point(&NOT_RECOVERABLE_VTABLE));
        e.throw(TI_NOT_RECOVERABLE.as_ptr().cast(), not_recoverable_d1)
    }
}

// --- Thread -----------------------------------------------------------------

/// `void Thread::set_name(const std::string&)`: compiled without
/// `REALM_HAVE_PTHREAD_SETNAME`/`_GNU_SOURCE`, so it ignores the name.
#[export_name = "_ZN5realm4util6Thread8set_nameERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C" fn thread_set_name(_name: *const u8) {}

/// `bool Thread::get_name(std::string&) noexcept`: compiled without
/// `REALM_HAVE_PTHREAD_GETNAME`/`_GNU_SOURCE`, so it reports no name.
#[export_name = "_ZN5realm4util6Thread8get_nameERNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C" fn thread_get_name(_name: *mut u8) -> bool {
    false
}

// --- Mutex ------------------------------------------------------------------

/// `void Mutex::init_as_process_shared(bool robust_if_available)`.
/// `m_impl` is the first member.
///
/// # Safety
/// `this` must be writable, with no mutex in use there.
#[export_name = "_ZN5realm4util5Mutex22init_as_process_sharedEb"]
pub unsafe extern "C-unwind" fn mutex_init_as_process_shared(this: *mut u8, robust_if_available: i32) {
    let robust = robust_if_available as u8 != 0; // bool arrives in the low byte
    let mut attr: MutexAttr = Default::default();
    let attr = attr.as_mut_ptr();
    // SAFETY: `attr` has room for the attributes.
    let r = unsafe { pthread_mutexattr_init(attr) };
    if r != 0 {
        mutex_attr_init_failed(r); // Throws
    }
    // SAFETY: `attr` is initialized until it is destroyed. The rest is the caller's
    // guarantee.
    let r = unsafe {
        pthread_mutexattr_setpshared(attr, L::PTHREAD_PROCESS_SHARED);
        if robust {
            pthread_mutexattr_setrobust(attr, L::PTHREAD_MUTEX_ROBUST);
        }
        let r = pthread_mutex_init(this, attr);
        pthread_mutexattr_destroy(attr);
        r
    };
    if r != 0 {
        mutex_init_failed(r); // Throws
    }
}

#[export_name = "_ZN5realm4util5Mutex11init_failedEi"]
pub extern "C-unwind" fn mutex_init_failed(err: c_int) -> ! {
    init_error(err, b"pthread_mutex_init() failed")
}

#[export_name = "_ZN5realm4util5Mutex16attr_init_failedEi"]
pub extern "C-unwind" fn mutex_attr_init_failed(err: c_int) -> ! {
    init_error(err, b"pthread_mutexattr_init() failed")
}

#[export_name = "_ZN5realm4util5Mutex14destroy_failedEi"]
pub extern "C" fn mutex_destroy_failed(err: c_int) -> ! {
    match err {
        L::EBUSY => terminate(c"Destruction of mutex in use", 166),
        _ => terminate(c"pthread_mutex_destroy() failed", 167),
    }
}

#[export_name = "_ZN5realm4util5Mutex11lock_failedEi"]
pub extern "C" fn mutex_lock_failed(err: c_int) -> ! {
    match err {
        L::EDEADLK => terminate(c"pthread_mutex_lock() failed: Recursive locking of mutex (deadlock)", 175),
        L::EINVAL => terminate(c"pthread_mutex_lock() failed: Invalid mutex object provided", 177),
        L::EAGAIN => terminate(c"pthread_mutex_lock() failed: Maximum number of recursive locks exceeded", 179),
        _ => terminate(c"pthread_mutex_lock() failed", 181),
    }
}

// --- RobustMutex (privately derives from Mutex; m_impl at 0) ----------------

/// `bool RobustMutex::low_level_lock()`: false if the last owner died.
///
/// # Safety
/// `this` must be an initialized mutex.
#[export_name = "_ZN5realm4util11RobustMutex14low_level_lockEv"]
pub unsafe extern "C-unwind" fn robust_mutex_low_level_lock(this: *mut u8) -> bool {
    // SAFETY: same contract.
    match unsafe { pthread_mutex_lock(this) } {
        0 => true,
        L::EOWNERDEAD => false,
        L::ENOTRECOVERABLE => throw_not_recoverable(),
        err => mutex_lock_failed(err),
    }
}

/// `int RobustMutex::try_low_level_lock()`: 1 if locked, 0 if another thread has the
/// lock, -1 if it is locked but the last owner died.
///
/// # Safety
/// `this` must be an initialized mutex.
#[export_name = "_ZN5realm4util11RobustMutex18try_low_level_lockEv"]
pub unsafe extern "C-unwind" fn robust_mutex_try_low_level_lock(this: *mut u8) -> c_int {
    // SAFETY: same contract.
    match unsafe { pthread_mutex_trylock(this) } {
        0 => 1,
        L::EBUSY => 0,
        L::EOWNERDEAD => -1,
        L::ENOTRECOVERABLE => throw_not_recoverable(),
        err => mutex_lock_failed(err),
    }
}

/// `bool RobustMutex::is_valid() noexcept`. Mirrors the upstream FIXME: an
/// `EOWNERDEAD` trylock is left locked.
///
/// # Safety
/// `this` must be readable and writable for a mutex.
#[export_name = "_ZN5realm4util11RobustMutex8is_validEv"]
pub unsafe extern "C" fn robust_mutex_is_valid(this: *mut u8) -> bool {
    // SAFETY: same contract. The lock is ours when it is released.
    unsafe {
        let r = pthread_mutex_trylock(this);
        if r == 0 {
            pthread_mutex_unlock(this);
        }
        r != L::EINVAL
    }
}

/// `void RobustMutex::mark_as_consistent() noexcept`.
///
/// # Safety
/// `this` must be an initialized mutex.
#[export_name = "_ZN5realm4util11RobustMutex18mark_as_consistentEv"]
pub unsafe extern "C" fn robust_mutex_mark_as_consistent(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { pthread_mutex_consistent(this) };
}

// --- CondVar (m_impl at 0) --------------------------------------------------

/// `CondVar::CondVar(process_shared_tag)`. The empty tag takes no register.
///
/// # Safety
/// `this` must be writable, with no condition variable in use there.
#[export_name = "_ZN5realm4util7CondVarC2ENS1_18process_shared_tagE"]
pub unsafe extern "C-unwind" fn condvar_ctor_process_shared(this: *mut u8) {
    let mut attr: CondAttr = Default::default();
    let attr = attr.as_mut_ptr();
    // SAFETY: `attr` has room for the attributes.
    let r = unsafe { pthread_condattr_init(attr) };
    if r != 0 {
        condvar_attr_init_failed(r); // Throws
    }
    // SAFETY: `attr` is initialized until it is destroyed. The rest is the caller's
    // guarantee.
    let r = unsafe {
        pthread_condattr_setpshared(attr, L::PTHREAD_PROCESS_SHARED);
        let r = pthread_cond_init(this, attr);
        pthread_condattr_destroy(attr);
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
#[export_name = "_ZN5realm4util7CondVarC1ENS1_18process_shared_tagE"]
pub unsafe extern "C-unwind" fn condvar_ctor_process_shared_c1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { condvar_ctor_process_shared(this) } // Throws
}

#[export_name = "_ZN5realm4util7CondVar11init_failedEi"]
pub extern "C-unwind" fn condvar_init_failed(err: c_int) -> ! {
    init_error(err, b"pthread_cond_init() failed")
}

#[export_name = "_ZN5realm4util7CondVar16attr_init_failedEi"]
pub extern "C-unwind" fn condvar_attr_init_failed(err: c_int) -> ! {
    init_error(err, b"pthread_condattr_init() failed")
}

#[export_name = "_ZN5realm4util7CondVar14destroy_failedEi"]
pub extern "C" fn condvar_destroy_failed(err: c_int) -> ! {
    match err {
        L::EBUSY => terminate(c"Destruction of condition variable in use", 316),
        _ => terminate(c"pthread_cond_destroy() failed", 317),
    }
}

/// `void CondVar::handle_wait_error(int)`: a dead owner is not an error here
/// (the caller runs the recovery), an unrecoverable mutex throws, the rest
/// terminate.
#[export_name = "_ZN5realm4util7CondVar17handle_wait_errorEi"]
pub extern "C-unwind" fn condvar_handle_wait_error(_this: *mut u8, err: c_int) {
    match err {
        L::ENOTRECOVERABLE => throw_not_recoverable(),
        L::EOWNERDEAD => {}
        L::EINVAL => {
            terminate(c"pthread_cond_wait()/pthread_cond_timedwait() failed: Invalid argument provided", 294)
        }
        // Upstream's two literals concatenate without a space.
        L::EPERM => {
            terminate(c"pthread_cond_wait()/pthread_cond_timedwait() failed:Mutex not owned by calling thread", 296)
        }
        _ => terminate(c"pthread_cond_wait()/pthread_cond_timedwait() failed", 299),
    }
}
