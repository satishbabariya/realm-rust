//! Ports of `upstream/src/realm/object-store/c_api/`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub mod config;
pub mod conversion;
pub mod error;
pub mod logging;
pub mod scheduler;
pub mod collection;
pub mod set;
pub mod list;
mod handle;
pub mod handles;
pub mod dictionary;
pub mod object;
pub mod notifications;
pub mod query;
pub mod realm;
pub mod schema;
pub mod util;

use crate::c_api::error::set_last_exception;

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
}

/// `wrap_err(f)` from `c_api/util.hpp`:
/// `try { return f(); } catch (...) { set_last_exception(std::current_exception()); return {}; }`.
/// `R::default()` stands for the value-initialised `{}`.
pub(crate) fn wrap_err<R: Default, F: FnOnce() -> R>(f: F) -> R {
    /// Runs the closure and stores its result.
    ///
    /// # Safety
    /// `d` points to a live `(Option<F>, Option<R>)`.
    unsafe extern "C-unwind" fn body<R, F: FnOnce() -> R>(d: *mut u8) {
        // SAFETY: the caller guarantees `d`.
        let slot = unsafe { &mut *(d as *mut (Option<F>, Option<R>)) };
        slot.1 = Some((slot.0.take().unwrap())());
    }
    /// The `catch (...)` clause, run while the catch is active.
    ///
    /// # Safety
    /// Called only from inside a C++ catch handler.
    unsafe extern "C-unwind" fn handler<R, F: FnOnce() -> R>(_d: *mut u8, _e: *const u8) {
        // set_last_exception(std::current_exception()): the exception_ptr is
        // a by-value class argument, passed by reference to a caller-owned
        // temporary that the caller destroys afterwards.
        let mut tmp: *mut u8 = core::ptr::null_mut();
        // SAFETY: `tmp` is a null `exception_ptr` the frame owns; the catch
        // is active, so `current_exception` fills it.
        unsafe {
            std_current_exception(&mut tmp);
            set_last_exception(&mut tmp);
            if !tmp.is_null() {
                exception_ptr_release(&mut tmp);
            }
        }
    }
    let mut slot: (Option<F>, Option<R>) = (Some(f), None);
    // SAFETY: `slot` lives across the call and matches `body`'s and
    // `handler`'s types.
    let caught = unsafe { realm_rs_catch_all_with(body::<R, F>, handler::<R, F>, (&raw mut slot).cast()) };
    if caught {
        R::default()
    } else {
        slot.1.take().unwrap()
    }
}
