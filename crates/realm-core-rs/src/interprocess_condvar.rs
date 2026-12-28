//! Port of `upstream/src/realm/util/interprocess_condvar.cpp`.
//!
//! On Linux `REALM_CONDVAR_EMULATION` is off (it follows robust-mutex
//! emulation, which glibc does not need), so an `InterprocessCondVar` is just
//! `SharedPart* m_shared_part`, where `SharedPart` is a process-shared
//! `CondVar` living in the lock file. Every named-pipe path of the source is
//! compiled out; what is left is a thin layer over `CondVar` (thread.rs).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;

use crate::abi::layout as L;
use crate::thread::{condvar_destroy_failed, condvar_init_failed};

extern "C" {
    fn pthread_cond_wait(c: *mut u8, m: *mut u8) -> i32;
    fn pthread_cond_timedwait(c: *mut u8, m: *mut u8, tp: *const u8) -> i32;
    fn pthread_cond_broadcast(c: *mut u8) -> i32;
    fn pthread_cond_init(c: *mut u8, attr: *const u32) -> i32;
    fn pthread_cond_destroy(c: *mut u8) -> i32;
}

/// `util::CondVar` in memory that processes share: a `pthread_cond_t`.
#[repr(transparent)]
pub(crate) struct SharedCondVar(UnsafeCell<[u64; 6]>);
const _: () = assert!(size_of::<SharedCondVar>() == L::IpcCondVarShared_SIZE);

impl SharedCondVar {
    /// `CondVar()`
    ///
    /// # Safety
    /// `this` must be writable, with no condition variable in use there. It must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self) {
        // SAFETY: same contract.
        let error = unsafe { pthread_cond_init(this.cast(), core::ptr::null()) };
        if error != 0 {
            condvar_init_failed(error); // Throws
        }
    }

    /// `~CondVar()`: ends the process if the condition variable is in use.
    pub(crate) fn destroy(&mut self) {
        // SAFETY: this is initialized. A `pthread_cond_t` of glibc has no resources, so a use after
        // this is an error, but not undefined.
        let error = unsafe { pthread_cond_destroy(self.0.get().cast()) };
        if error != 0 {
            condvar_destroy_failed(error);
        }
    }
}

/// `InterprocessCondVar`. The shared part is a C++ `CondVar`, which is one
/// `pthread_cond_t`.
#[repr(C)]
struct CondVar {
    shared_part: *mut u8,
}
const _: () = assert!(size_of::<CondVar>() == L::InterprocessCondVar_SIZE);
const _: () = assert!(core::mem::offset_of!(CondVar, shared_part) == L::InterprocessCondVar_m_shared_part);

/// `InterprocessCondVar()`: `m_shared_part = nullptr`.
///
/// # Safety
/// `this` must be writable.
#[export_name = "_ZN5realm4util19InterprocessCondVarC2Ev"]
pub unsafe extern "C" fn interprocess_condvar_ctor(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { this.cast::<CondVar>().write(CondVar { shared_part: core::ptr::null_mut() }) }
}

/// C1 (no virtual bases, so the same as C2).
///
/// # Safety
/// As for [`interprocess_condvar_ctor`].
#[export_name = "_ZN5realm4util19InterprocessCondVarC1Ev"]
pub unsafe extern "C" fn interprocess_condvar_ctor_c1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { interprocess_condvar_ctor(this) }
}

/// `void close() noexcept`: forgets the shared part, which other
/// `InterprocessCondVar`s may still use.
///
/// # Safety
/// `this` must be constructed.
#[export_name = "_ZN5realm4util19InterprocessCondVar5closeEv"]
pub unsafe extern "C" fn interprocess_condvar_close(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { (*this.cast::<CondVar>()).shared_part = core::ptr::null_mut() };
}

/// `~InterprocessCondVar() noexcept`: `close()`. The oracle's destructor is a
/// bare `ret`: the store to an object that is going away is dead, and GCC
/// drops it. Leaving the memory alone is the same observable behaviour.
#[export_name = "_ZN5realm4util19InterprocessCondVarD2Ev"]
pub extern "C" fn interprocess_condvar_dtor(_this: *mut u8) {}

/// D1 (no virtual bases, so the same as D2).
#[export_name = "_ZN5realm4util19InterprocessCondVarD1Ev"]
pub extern "C" fn interprocess_condvar_dtor_d1(this: *mut u8) {
    interprocess_condvar_dtor(this)
}

/// `void set_shared_part(SharedPart&, std::string base_path,
/// std::string condvar_name, std::string tmp_path)`: `close()`, then point
/// at the shared part. The three strings are only used by the emulation. They
/// are passed by value, which for `std::string` means by invisible reference;
/// the caller constructs and destroys them.
///
/// # Safety
/// `this` must be constructed.
#[export_name = "_ZN5realm4util19InterprocessCondVar15set_shared_partERNS0_7CondVarENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES9_S9_"]
pub unsafe extern "C" fn interprocess_condvar_set_shared_part(
    this: *mut u8,
    shared: *mut u8,
    _base_path: *mut u8,
    _condvar_name: *mut u8,
    _tmp_path: *mut u8,
) {
    // SAFETY: same contract.
    unsafe { (*this.cast::<CondVar>()).shared_part = shared };
}

/// `static void init_shared_part(SharedPart&)`: placement-new
/// `CondVar(CondVar::process_shared_tag())`.
///
/// # Safety
/// `shared` must be writable for a `CondVar`.
#[export_name = "_ZN5realm4util19InterprocessCondVar16init_shared_partERNS0_7CondVarE"]
pub unsafe extern "C-unwind" fn interprocess_condvar_init_shared_part(shared: *mut u8) {
    // SAFETY: same contract.
    unsafe { crate::thread::condvar_ctor_process_shared_c1(shared) } // Throws
}

/// `void release_shared_part()`: nothing to release without emulation.
#[export_name = "_ZN5realm4util19InterprocessCondVar19release_shared_partEv"]
pub extern "C" fn interprocess_condvar_release_shared_part(_this: *mut u8) {}

/// `void wait(InterprocessMutex& m, const timespec* tp)`:
/// `m_shared_part->wait(*m.m_shared_part, [] {}, tp)`, the header-inline
/// `CondVar::wait(RobustMutex&, Func, const timespec*)`. A timeout returns;
/// any other error goes to `handle_wait_error`, and if that returns (the
/// previous owner died), the empty recovery runs and the mutex is marked
/// consistent.
///
/// # Safety
/// `this` and the `InterprocessMutex` `m` must have constructed shared parts, and
/// this thread must hold the mutex. `tp` must be null or a `timespec`.
#[export_name = "_ZN5realm4util19InterprocessCondVar4waitERNS0_17InterprocessMutexEPK8timespec"]
pub unsafe extern "C-unwind" fn interprocess_condvar_wait(this: *mut u8, m: *mut u8, tp: *const u8) {
    // SAFETY: CondVar::m_impl and Mutex::m_impl are both at offset 0.
    unsafe {
        let cv = (*this.cast::<CondVar>()).shared_part;
        let mutex = *m.add(L::InterprocessMutex_m_shared_part).cast::<*mut u8>();
        let r = if tp.is_null() {
            pthread_cond_wait(cv, mutex)
        } else {
            pthread_cond_timedwait(cv, mutex, tp)
        };
        if r == 0 || (r == L::ETIMEDOUT && !tp.is_null()) {
            return;
        }
        crate::thread::condvar_handle_wait_error(cv, r); // Throws
        crate::thread::robust_mutex_mark_as_consistent(mutex);
    }
}

/// `void notify_all() noexcept`: `m_shared_part->notify_all()`, the
/// header-inline `pthread_cond_broadcast` (its result is only asserted).
///
/// # Safety
/// `this` must have a constructed shared part.
#[export_name = "_ZN5realm4util19InterprocessCondVar10notify_allEv"]
pub unsafe extern "C" fn interprocess_condvar_notify_all(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { pthread_cond_broadcast((*this.cast::<CondVar>()).shared_part) };
}
