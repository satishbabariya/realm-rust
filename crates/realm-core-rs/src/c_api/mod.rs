//! Ports of `upstream/src/realm/object-store/c_api/`.

pub mod config;
pub mod conversion;
pub mod error;
pub mod logging;
pub mod scheduler;
pub mod set;
pub mod list;
pub mod handles;
pub mod dictionary;
pub mod object;
pub mod notifications;
pub mod query;
pub mod realm;
pub mod schema;
pub mod util;

extern "C-unwind" {
    // `try { f(d); } catch (...) { h(d, nullptr); return true; } return false;`
    // (object_store/shared_realm_catch.s); `h` runs inside the handler.
    fn realm_rs_catch_all_with(
        f: unsafe extern "C-unwind" fn(*mut u8),
        h: unsafe extern "C-unwind" fn(*mut u8, *const u8),
        d: *mut u8,
    ) -> bool;
    #[link_name = "_ZSt17current_exceptionv"]
    fn std_current_exception(ret: *mut *mut u8) -> *mut *mut u8;
    #[link_name = "_ZNSt15__exception_ptr13exception_ptr10_M_releaseEv"]
    fn exception_ptr_release(p: *mut *mut u8);
    #[link_name = "_ZN5realm5c_api18set_last_exceptionENSt15__exception_ptr13exception_ptrE"]
    fn set_last_exception(e: *mut *mut u8);
}

/// `wrap_err(f)` from `c_api/util.hpp`:
/// `try { return f(); } catch (...) { set_last_exception(std::current_exception()); return {}; }`.
/// `R::default()` stands for the value-initialised `{}`.
pub(crate) fn wrap_err<R: Default, F: FnOnce() -> R>(f: F) -> R {
    unsafe extern "C-unwind" fn body<R, F: FnOnce() -> R>(d: *mut u8) {
        let slot = &mut *(d as *mut (Option<F>, Option<R>));
        slot.1 = Some((slot.0.take().unwrap())());
    }
    unsafe extern "C-unwind" fn handler<R, F: FnOnce() -> R>(_d: *mut u8, _e: *const u8) {
        // set_last_exception(std::current_exception()): the exception_ptr is
        // a by-value class argument, passed by reference to a caller-owned
        // temporary that the caller destroys afterwards.
        let mut tmp: *mut u8 = core::ptr::null_mut();
        std_current_exception(&mut tmp);
        set_last_exception(&mut tmp);
        if !tmp.is_null() {
            exception_ptr_release(&mut tmp);
        }
    }
    let mut slot: (Option<F>, Option<R>) = (Some(f), None);
    let caught = unsafe { realm_rs_catch_all_with(body::<R, F>, handler::<R, F>, (&raw mut slot).cast()) };
    if caught {
        R::default()
    } else {
        slot.1.take().unwrap()
    }
}
