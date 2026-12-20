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

use crate::abi::layout as L;

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

extern "C" {
    fn pthread_mutexattr_init(attr: *mut u32) -> i32;
    fn pthread_mutexattr_setpshared(attr: *mut u32, pshared: i32) -> i32;
    fn pthread_mutexattr_setrobust(attr: *mut u32, robust: i32) -> i32;
    fn pthread_mutexattr_destroy(attr: *mut u32) -> i32;
    fn pthread_mutex_init(m: *mut u8, attr: *const u32) -> i32;
    fn pthread_mutex_lock(m: *mut u8) -> i32;
    fn pthread_mutex_trylock(m: *mut u8) -> i32;
    fn pthread_mutex_unlock(m: *mut u8) -> i32;
    fn pthread_mutex_consistent(m: *mut u8) -> i32;
    fn pthread_condattr_init(attr: *mut u32) -> i32;
    fn pthread_condattr_setpshared(attr: *mut u32, pshared: i32) -> i32;
    fn pthread_condattr_destroy(attr: *mut u32) -> i32;
    fn pthread_cond_init(c: *mut u8, attr: *const u32) -> i32;

    #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
    fn util_terminate(msg: *const u8, file: *const u8, line: i64, values: *mut [usize; 2]) -> !;

    /// `static Backtrace Backtrace::capture() noexcept` (sret).
    #[link_name = "_ZN5realm4util9Backtrace7captureEv"]
    fn backtrace_capture(out: *mut u8);

    #[link_name = "_ZN5realm4util9BacktraceD1Ev"]
    fn backtrace_d1(this: *mut u8);
    #[link_name = "_ZNK5realm4util6detail26ExceptionWithBacktraceBase19materialize_messageEv"]
    fn materialize_message(base: *const u8) -> *const u8;
    #[link_name = "_ZTVSt9bad_alloc"]
    static VTABLE_STD_BAD_ALLOC: [*const u8; 0];
    #[link_name = "_ZTISt9bad_alloc"]
    static TYPEINFO_STD_BAD_ALLOC: u8;
    #[link_name = "_ZNSt9bad_allocD2Ev"]
    fn std_bad_alloc_d2(this: *mut u8);
    #[link_name = "_ZNKSt9bad_alloc4whatEv"]
    fn std_bad_alloc_what(this: *const u8) -> *const u8;
    fn __cxa_pure_virtual();
    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN10__cxxabiv121__vmi_class_type_infoE"]
    static VMI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];

    #[link_name = "_ZTISt9exception"]
    static TYPEINFO_STD_EXCEPTION: u8;
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZNSt9exceptionD2Ev"]
    fn std_exception_d2(this: *mut u8);
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
}

/// `__FILE__` of thread.cpp as the oracle was compiled.
const THREAD_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/util/thread.cpp\0");

/// `REALM_TERMINATE(msg)` at `line` of thread.cpp. `msg` is NUL-terminated.
#[cold]
unsafe fn terminate(msg: &'static [u8], line: i64) -> ! {
    let mut empty: [usize; 2] = [0, 0];
    util_terminate(msg.as_ptr(), THREAD_CPP.as_ptr(), line, &mut empty)
}

// --- util::bad_alloc = ExceptionWithBacktrace<std::bad_alloc> ---------------
//
// Its vtable, RTTI and inline members are COMDAT. thread.o is the first of
// their two definers in librealm.a (demangle.o is the other), so referencing
// them from Rust would extract thread.o. They are defined here instead, with
// `detail::ExceptionWithBacktraceBase`'s vtable and RTTI, whose first definer
// is output_stream.o (already ported). Layouts copied from thread.o; strong
// definitions here win over the weak copies in the other objects.

#[export_name = "_ZTSN5realm4util6detail26ExceptionWithBacktraceBaseE"]
pub static TS_EWB_BASE: [u8; 49] = *b"N5realm4util6detail26ExceptionWithBacktraceBaseE\0";

#[export_name = "_ZTIN5realm4util6detail26ExceptionWithBacktraceBaseE"]
pub static TI_EWB_BASE: [Slot; 2] = [
    Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_EWB_BASE.as_ptr()),
];

/// offset-to-top, typeinfo, `message` (pure).
#[export_name = "_ZTVN5realm4util6detail26ExceptionWithBacktraceBaseE"]
pub static EWB_BASE_VTABLE: [Slot; 3] = [
    Slot(core::ptr::null()),
    Slot(TI_EWB_BASE.as_ptr().cast()),
    Slot(__cxa_pure_virtual as *const u8),
];

#[export_name = "_ZTSN5realm4util22ExceptionWithBacktraceISt9bad_allocEE"]
pub static TS_UTIL_BAD_ALLOC: [u8; 52] = *b"N5realm4util22ExceptionWithBacktraceISt9bad_allocEE\0";

/// `__vmi_class_type_info`: flags 0, two public non-virtual bases,
/// `std::bad_alloc` at 0 and `ExceptionWithBacktraceBase` at 8
/// (`offset_flags` = offset << 8 | public).
#[export_name = "_ZTIN5realm4util22ExceptionWithBacktraceISt9bad_allocEE"]
pub static TI_UTIL_BAD_ALLOC: [Slot; 7] = [
    Slot((&raw const VMI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_UTIL_BAD_ALLOC.as_ptr()),
    Slot(0x2_0000_0000usize as *const u8),
    Slot(&raw const TYPEINFO_STD_BAD_ALLOC),
    Slot(0x2usize as *const u8),
    Slot(TI_EWB_BASE.as_ptr().cast()),
    Slot(((L::UtilBadAlloc_base << 8) | 0x2) as *const u8),
];

/// Primary group: offset-to-top, typeinfo, D1, D0, `what`, `message`.
/// Secondary group (`ExceptionWithBacktraceBase` at 8): -8, typeinfo,
/// `message` thunk.
#[export_name = "_ZTVN5realm4util22ExceptionWithBacktraceISt9bad_allocEE"]
pub static UTIL_BAD_ALLOC_VTABLE: [Slot; 9] = [
    Slot(core::ptr::null()),
    Slot(TI_UTIL_BAD_ALLOC.as_ptr().cast()),
    Slot(util_bad_alloc_d1 as *const u8),
    Slot(util_bad_alloc_d0 as *const u8),
    Slot(util_bad_alloc_what as *const u8),
    Slot(util_bad_alloc_message as *const u8),
    Slot((L::UtilBadAlloc_base as isize).wrapping_neg() as usize as *const u8),
    Slot(TI_UTIL_BAD_ALLOC.as_ptr().cast()),
    Slot(util_bad_alloc_message_thunk as *const u8),
];
const _: () = assert!(L::UtilBadAlloc_vptr0 == 16 && L::UtilBadAlloc_vptr1 == 64);

#[inline(always)]
fn util_bad_alloc_vptrs() -> (*const u8, *const u8) {
    let vt = UTIL_BAD_ALLOC_VTABLE.as_ptr() as *const u8;
    (vt.wrapping_add(L::UtilBadAlloc_vptr0), vt.wrapping_add(L::UtilBadAlloc_vptr1))
}

/// D2: most-derived vptrs, then `~std::string` (the materialized message),
/// `~Backtrace`, `~bad_alloc`. The base vptr is reset to the base's own
/// vtable, as GCC does, though nothing reads it.
#[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt9bad_allocED2Ev"]
pub unsafe extern "C" fn util_bad_alloc_d2(this: *mut u8) {
    let (vp0, _) = util_bad_alloc_vptrs();
    *(this as *mut *const u8) = vp0;
    *(this.add(L::UtilBadAlloc_base) as *mut *const u8) = (EWB_BASE_VTABLE.as_ptr() as *const u8).wrapping_add(16);
    crate::unicode::std_string_dispose(this.add(L::UtilBadAlloc_m_materialized_message));
    backtrace_d1(this.add(L::UtilBadAlloc_m_backtrace));
    std_bad_alloc_d2(this);
}

/// D1 (no virtual bases, so the same as D2).
#[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt9bad_allocED1Ev"]
pub unsafe extern "C" fn util_bad_alloc_d1(this: *mut u8) {
    util_bad_alloc_d2(this)
}

/// D0: D1, then `operator delete(this, sizeof(util::bad_alloc))`.
#[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt9bad_allocED0Ev"]
pub unsafe extern "C" fn util_bad_alloc_d0(this: *mut u8) {
    util_bad_alloc_d2(this);
    operator_delete(this, L::UtilBadAlloc_SIZE);
}

/// `what() const noexcept final`: `materialize_message()` on the base.
#[export_name = "_ZNK5realm4util22ExceptionWithBacktraceISt9bad_allocE4whatEv"]
pub unsafe extern "C" fn util_bad_alloc_what(this: *const u8) -> *const u8 {
    materialize_message(this.add(L::UtilBadAlloc_base))
}

/// `message() const noexcept`: `std::bad_alloc::what()`.
#[export_name = "_ZNK5realm4util22ExceptionWithBacktraceISt9bad_allocE7messageEv"]
pub unsafe extern "C" fn util_bad_alloc_message(this: *const u8) -> *const u8 {
    std_bad_alloc_what(this)
}

/// Non-virtual thunk: `message()` called through the base subobject.
#[export_name = "_ZThn8_NK5realm4util22ExceptionWithBacktraceISt9bad_allocE7messageEv"]
pub unsafe extern "C" fn util_bad_alloc_message_thunk(base: *const u8) -> *const u8 {
    std_bad_alloc_what(base.wrapping_sub(L::UtilBadAlloc_base))
}

/// `throw util::bad_alloc();`, built as GCC inlines the constructor: the
/// `std::bad_alloc` and `ExceptionWithBacktraceBase` vptrs, the captured
/// backtrace, `m_has_materialized_message = false`, an empty
/// `m_materialized_message`, then the most-derived vptrs.
#[cold]
pub(crate) unsafe fn throw_util_bad_alloc() -> ! {
    let pe = crate::cxx::PendingException::new(L::UtilBadAlloc_SIZE);
    let e = pe.ptr();
    *(e as *mut *const u8) = (&raw const VTABLE_STD_BAD_ALLOC).cast::<u8>().wrapping_add(16);
    *(e.add(L::UtilBadAlloc_base) as *mut *const u8) = (EWB_BASE_VTABLE.as_ptr() as *const u8).wrapping_add(16);
    backtrace_capture(e.add(L::UtilBadAlloc_m_backtrace));
    *e.add(L::UtilBadAlloc_m_has_materialized_message) = 0;
    let s = e.add(L::UtilBadAlloc_m_materialized_message);
    *(s as *mut *mut u8) = s.add(16);
    *(s.add(8) as *mut usize) = 0;
    *s.add(16) = 0;
    let (vp0, vp1) = util_bad_alloc_vptrs();
    *(e as *mut *const u8) = vp0;
    *(e.add(L::UtilBadAlloc_base) as *mut *const u8) = vp1;
    pe.throw(TI_UTIL_BAD_ALLOC.as_ptr().cast(), util_bad_alloc_d1)
}

/// The shared shape of `{Mutex,CondVar}::{init_failed,attr_init_failed}`.
#[cold]
unsafe fn init_error(err: i32, what: &[u8]) -> ! {
    if err == L::ENOMEM {
        throw_util_bad_alloc();
    }
    crate::file_mapper::throw_std_system_error(err, what)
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

/// `~NotRecoverable()` D2: the oracle tail-calls `std::exception::~exception()`.
#[export_name = "_ZN5realm4util11RobustMutex14NotRecoverableD2Ev"]
pub unsafe extern "C" fn not_recoverable_d2(this: *mut u8) {
    std_exception_d2(this);
}

/// D1 (no virtual bases, so the same as D2).
#[export_name = "_ZN5realm4util11RobustMutex14NotRecoverableD1Ev"]
pub unsafe extern "C" fn not_recoverable_d1(this: *mut u8) {
    not_recoverable_d2(this);
}

/// D0: D1, then `operator delete(this, sizeof(NotRecoverable))`.
#[export_name = "_ZN5realm4util11RobustMutex14NotRecoverableD0Ev"]
pub unsafe extern "C" fn not_recoverable_d0(this: *mut u8) {
    not_recoverable_d2(this);
    operator_delete(this, L::RobustMutexNotRecoverable_SIZE);
}

#[export_name = "_ZNK5realm4util11RobustMutex14NotRecoverable4whatEv"]
pub extern "C" fn not_recoverable_what(_this: *const u8) -> *const u8 {
    c"Failed to recover consistent state of shared memory".as_ptr().cast()
}

/// `throw NotRecoverable();`
#[cold]
unsafe fn throw_not_recoverable() -> ! {
    let pe = crate::cxx::PendingException::new(L::RobustMutexNotRecoverable_SIZE);
    let e = pe.ptr();
    *(e as *mut *const u8) = (NOT_RECOVERABLE_VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(TI_NOT_RECOVERABLE.as_ptr().cast(), not_recoverable_d1)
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
#[export_name = "_ZN5realm4util5Mutex22init_as_process_sharedEb"]
pub unsafe extern "C-unwind" fn mutex_init_as_process_shared(this: *mut u8, robust_if_available: i32) {
    let robust = robust_if_available as u8 != 0; // bool arrives in the low byte
    let mut attr = [0u32; L::PthreadMutexattr_SIZE / 4];
    let r = pthread_mutexattr_init(attr.as_mut_ptr());
    if r != 0 {
        mutex_attr_init_failed(r);
    }
    pthread_mutexattr_setpshared(attr.as_mut_ptr(), L::PTHREAD_PROCESS_SHARED);
    if robust {
        pthread_mutexattr_setrobust(attr.as_mut_ptr(), L::PTHREAD_MUTEX_ROBUST);
    }
    let r = pthread_mutex_init(this, attr.as_ptr());
    pthread_mutexattr_destroy(attr.as_mut_ptr());
    if r != 0 {
        mutex_init_failed(r);
    }
}

#[export_name = "_ZN5realm4util5Mutex11init_failedEi"]
pub unsafe extern "C-unwind" fn mutex_init_failed(err: i32) -> ! {
    init_error(err, b"pthread_mutex_init() failed")
}

#[export_name = "_ZN5realm4util5Mutex16attr_init_failedEi"]
pub unsafe extern "C-unwind" fn mutex_attr_init_failed(err: i32) -> ! {
    init_error(err, b"pthread_mutexattr_init() failed")
}

#[export_name = "_ZN5realm4util5Mutex14destroy_failedEi"]
pub unsafe extern "C" fn mutex_destroy_failed(err: i32) -> ! {
    if err == L::EBUSY {
        terminate(b"Destruction of mutex in use\0", 166);
    }
    terminate(b"pthread_mutex_destroy() failed\0", 167)
}

#[export_name = "_ZN5realm4util5Mutex11lock_failedEi"]
pub unsafe extern "C" fn mutex_lock_failed(err: i32) -> ! {
    match err {
        e if e == L::EDEADLK => {
            terminate(b"pthread_mutex_lock() failed: Recursive locking of mutex (deadlock)\0", 175)
        }
        e if e == L::EINVAL => terminate(b"pthread_mutex_lock() failed: Invalid mutex object provided\0", 177),
        e if e == L::EAGAIN => {
            terminate(b"pthread_mutex_lock() failed: Maximum number of recursive locks exceeded\0", 179)
        }
        _ => terminate(b"pthread_mutex_lock() failed\0", 181),
    }
}

// --- RobustMutex (privately derives from Mutex; m_impl at 0) ----------------

#[export_name = "_ZN5realm4util11RobustMutex14low_level_lockEv"]
pub unsafe extern "C-unwind" fn robust_mutex_low_level_lock(this: *mut u8) -> bool {
    let r = pthread_mutex_lock(this);
    if r == 0 {
        return true;
    }
    if r == L::EOWNERDEAD {
        return false;
    }
    if r == L::ENOTRECOVERABLE {
        throw_not_recoverable();
    }
    mutex_lock_failed(r)
}

#[export_name = "_ZN5realm4util11RobustMutex18try_low_level_lockEv"]
pub unsafe extern "C-unwind" fn robust_mutex_try_low_level_lock(this: *mut u8) -> i32 {
    let r = pthread_mutex_trylock(this);
    if r == 0 {
        return 1;
    }
    if r == L::EBUSY {
        return 0;
    }
    if r == L::EOWNERDEAD {
        return -1;
    }
    if r == L::ENOTRECOVERABLE {
        throw_not_recoverable();
    }
    mutex_lock_failed(r)
}

/// `bool RobustMutex::is_valid() noexcept`. Mirrors the upstream FIXME: an
/// `EOWNERDEAD` trylock is left locked.
#[export_name = "_ZN5realm4util11RobustMutex8is_validEv"]
pub unsafe extern "C" fn robust_mutex_is_valid(this: *mut u8) -> bool {
    let r = pthread_mutex_trylock(this);
    if r == 0 {
        pthread_mutex_unlock(this);
        return true;
    }
    r != L::EINVAL
}

#[export_name = "_ZN5realm4util11RobustMutex18mark_as_consistentEv"]
pub unsafe extern "C" fn robust_mutex_mark_as_consistent(this: *mut u8) {
    pthread_mutex_consistent(this);
}

// --- CondVar (m_impl at 0) --------------------------------------------------

/// `CondVar::CondVar(process_shared_tag)`. The empty tag takes no register.
#[export_name = "_ZN5realm4util7CondVarC2ENS1_18process_shared_tagE"]
pub unsafe extern "C-unwind" fn condvar_ctor_process_shared(this: *mut u8) {
    let mut attr = [0u32; L::PthreadCondattr_SIZE / 4];
    let r = pthread_condattr_init(attr.as_mut_ptr());
    if r != 0 {
        condvar_attr_init_failed(r);
    }
    pthread_condattr_setpshared(attr.as_mut_ptr(), L::PTHREAD_PROCESS_SHARED);
    let r = pthread_cond_init(this, attr.as_ptr());
    pthread_condattr_destroy(attr.as_mut_ptr());
    if r != 0 {
        condvar_init_failed(r);
    }
}

/// C1 (no virtual bases, so the same as C2).
#[export_name = "_ZN5realm4util7CondVarC1ENS1_18process_shared_tagE"]
pub unsafe extern "C-unwind" fn condvar_ctor_process_shared_c1(this: *mut u8) {
    condvar_ctor_process_shared(this)
}

#[export_name = "_ZN5realm4util7CondVar11init_failedEi"]
pub unsafe extern "C-unwind" fn condvar_init_failed(err: i32) -> ! {
    init_error(err, b"pthread_cond_init() failed")
}

#[export_name = "_ZN5realm4util7CondVar16attr_init_failedEi"]
pub unsafe extern "C-unwind" fn condvar_attr_init_failed(err: i32) -> ! {
    init_error(err, b"pthread_condattr_init() failed")
}

#[export_name = "_ZN5realm4util7CondVar14destroy_failedEi"]
pub unsafe extern "C" fn condvar_destroy_failed(err: i32) -> ! {
    if err == L::EBUSY {
        terminate(b"Destruction of condition variable in use\0", 316);
    }
    terminate(b"pthread_cond_destroy() failed\0", 317)
}

/// `void CondVar::handle_wait_error(int)`: a dead owner is not an error here
/// (the caller runs the recovery), an unrecoverable mutex throws, the rest
/// terminate.
#[export_name = "_ZN5realm4util7CondVar17handle_wait_errorEi"]
pub unsafe extern "C-unwind" fn condvar_handle_wait_error(_this: *mut u8, err: i32) {
    match err {
        e if e == L::ENOTRECOVERABLE => throw_not_recoverable(),
        e if e == L::EOWNERDEAD => {}
        e if e == L::EINVAL => terminate(
            b"pthread_cond_wait()/pthread_cond_timedwait() failed: Invalid argument provided\0",
            294,
        ),
        // Upstream's two literals concatenate without a space.
        e if e == L::EPERM => terminate(
            b"pthread_cond_wait()/pthread_cond_timedwait() failed:Mutex not owned by calling thread\0",
            296,
        ),
        _ => terminate(b"pthread_cond_wait()/pthread_cond_timedwait() failed\0", 299),
    }
}
