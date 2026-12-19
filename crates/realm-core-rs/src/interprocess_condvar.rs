//! Port of `upstream/src/realm/util/interprocess_condvar.cpp`.
//!
//! On Linux `REALM_CONDVAR_EMULATION` is off (it follows robust-mutex
//! emulation, which glibc does not need), so an `InterprocessCondVar` is just
//! `SharedPart* m_shared_part`, where `SharedPart` is a process-shared
//! `CondVar` living in the lock file. Every named-pipe path of the source is
//! compiled out; what is left is a thin layer over `CondVar` (thread.rs).

use crate::abi::layout as L;

extern "C" {
    fn pthread_cond_wait(c: *mut u8, m: *mut u8) -> i32;
    fn pthread_cond_timedwait(c: *mut u8, m: *mut u8, tp: *const u8) -> i32;
    fn pthread_cond_broadcast(c: *mut u8) -> i32;
}

#[inline(always)]
unsafe fn shared_part(this: *mut u8) -> *mut *mut u8 {
    this.add(L::InterprocessCondVar_m_shared_part) as *mut *mut u8
}

/// `InterprocessCondVar()`: `m_shared_part = nullptr`.
#[export_name = "_ZN5realm4util19InterprocessCondVarC2Ev"]
pub unsafe extern "C" fn interprocess_condvar_ctor(this: *mut u8) {
    *shared_part(this) = core::ptr::null_mut();
}

/// C1 (no virtual bases, so the same as C2).
#[export_name = "_ZN5realm4util19InterprocessCondVarC1Ev"]
pub unsafe extern "C" fn interprocess_condvar_ctor_c1(this: *mut u8) {
    interprocess_condvar_ctor(this)
}

/// `void close() noexcept`: forgets the shared part, which other
/// `InterprocessCondVar`s may still use.
#[export_name = "_ZN5realm4util19InterprocessCondVar5closeEv"]
pub unsafe extern "C" fn interprocess_condvar_close(this: *mut u8) {
    *shared_part(this) = core::ptr::null_mut();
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
#[export_name = "_ZN5realm4util19InterprocessCondVar15set_shared_partERNS0_7CondVarENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES9_S9_"]
pub unsafe extern "C" fn interprocess_condvar_set_shared_part(
    this: *mut u8,
    shared: *mut u8,
    _base_path: *mut u8,
    _condvar_name: *mut u8,
    _tmp_path: *mut u8,
) {
    interprocess_condvar_close(this);
    *shared_part(this) = shared;
}

/// `static void init_shared_part(SharedPart&)`: placement-new
/// `CondVar(CondVar::process_shared_tag())`.
#[export_name = "_ZN5realm4util19InterprocessCondVar16init_shared_partERNS0_7CondVarE"]
pub unsafe extern "C-unwind" fn interprocess_condvar_init_shared_part(shared: *mut u8) {
    crate::thread::condvar_ctor_process_shared_c1(shared)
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
#[export_name = "_ZN5realm4util19InterprocessCondVar4waitERNS0_17InterprocessMutexEPK8timespec"]
pub unsafe extern "C-unwind" fn interprocess_condvar_wait(this: *mut u8, m: *mut u8, tp: *const u8) {
    let cv = *shared_part(this);
    let mutex = *(m.add(L::InterprocessMutex_m_shared_part) as *const *mut u8);
    // CondVar::m_impl and Mutex::m_impl are both at offset 0.
    let r = if tp.is_null() {
        pthread_cond_wait(cv, mutex)
    } else {
        let r = pthread_cond_timedwait(cv, mutex, tp);
        if r == L::ETIMEDOUT {
            return;
        }
        r
    };
    if r == 0 {
        return;
    }
    crate::thread::condvar_handle_wait_error(cv, r); // Throws
    crate::thread::robust_mutex_mark_as_consistent(mutex);
}

/// `void notify_all() noexcept`: `m_shared_part->notify_all()`, the
/// header-inline `pthread_cond_broadcast` (its result is only asserted).
#[export_name = "_ZN5realm4util19InterprocessCondVar10notify_allEv"]
pub unsafe extern "C" fn interprocess_condvar_notify_all(this: *mut u8) {
    pthread_cond_broadcast(*shared_part(this));
}
