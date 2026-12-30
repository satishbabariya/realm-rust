//! `realm_set_log_callback`, and the functions for the levels and categories of messages.
//!
//! In C++ all of them but `realm_get_category_names` are `noexcept`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, c_void, CStr};
use std::sync::Once;

use super::user_code;
use crate::error::noexcept;
use crate::logger::{default_logger, set_default_level, set_default_logger, LogCategory, Logger};

/// `realm_free_userdata_func_t`
type FreeFn = unsafe extern "C-unwind" fn(*mut c_void);
/// `realm_log_func_t`
type LogFn = unsafe extern "C-unwind" fn(*mut c_void, *const c_char, i32, *const c_char);

/// A callback of the user with its data, which this frees.
struct UserCallback {
    callback: LogFn,
    userdata: *mut c_void,
    free: Option<FreeFn>,
}

// SAFETY: the user of `realm_set_log_callback` promises that every thread can call the functions.
unsafe impl Send for UserCallback {}
// SAFETY: as above.
unsafe impl Sync for UserCallback {}

impl UserCallback {
    fn call(&self, category: &CStr, level: i32, message: &CStr) {
        // SAFETY: the user promises that the function can be called with the data. The strings live during it.
        user_code::call(|| unsafe { (self.callback)(self.userdata, category.as_ptr(), level, message.as_ptr()) }) // Throws
    }
}

impl Drop for UserCallback {
    fn drop(&mut self) {
        if let Some(free) = self.free.filter(|_| !self.userdata.is_null()) {
            // SAFETY: the user promises that the function can be called with the data, and this does it once.
            noexcept(|| unsafe { free(self.userdata) })
        }
    }
}

/// Releases the default logger when the process exits, so that the user gets the call that frees their data.
fn release_logger_at_exit() {
    unsafe extern "C" {
        safe fn atexit(function: extern "C" fn()) -> i32;
    }
    extern "C" fn release() {
        set_default_logger(None);
        crate::geospatial::release_loggers();
    }
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        // If there is no room for it, the data is not freed, and the process exits anyway.
        atexit(release);
    });
}

/// `void realm_set_log_callback(callback, userdata, userdata_free) noexcept`: sets the default logger. Without a
/// callback it writes to `stderr`.
///
/// # Safety
/// Every thread must be able to call `callback` with `userdata`, until `userdata_free` is called, which can be from any
/// thread.
#[no_mangle]
pub unsafe extern "C" fn realm_set_log_callback(callback: Option<LogFn>, userdata: *mut c_void, userdata_free: Option<FreeFn>) {
    noexcept(|| {
        let logger = callback.map(|callback| {
            release_logger_at_exit();
            let user = UserCallback { callback, userdata, free: userdata_free };
            Logger::with_callback(Box::new(move |category, level, message| user.call(category, level, message)))
        });
        set_default_logger(logger);
    })
}

/// `void realm_set_log_level(realm_log_level_e) noexcept`: the level of all categories.
#[no_mangle]
pub extern "C" fn realm_set_log_level(level: i32) {
    noexcept(|| set_default_level(LogCategory::Realm, level))
}

/// The category with this name. C++ throws an exception that ends the process if there is none.
///
/// # Safety
/// `name` must be a string that ends with a zero.
unsafe fn category_named(name: *const c_char) -> LogCategory {
    // SAFETY: same contract.
    LogCategory::by_name(unsafe { CStr::from_ptr(name) }).expect("a log category has this name")
}

/// `realm_log_level_e realm_set_log_level_category(name, level) noexcept`: the level of a category and its parts. It
/// returns the old one of the category.
///
/// # Safety
/// `category_name` must be the name of a category, as a string that ends with a zero.
#[no_mangle]
pub unsafe extern "C" fn realm_set_log_level_category(category_name: *const c_char, level: i32) -> i32 {
    noexcept(|| {
        // SAFETY: same contract.
        let category = unsafe { category_named(category_name) };
        let old = default_logger().threshold(category);
        set_default_level(category, level);
        old
    })
}

/// `realm_log_level_e realm_get_log_level_category(name) noexcept`
///
/// # Safety
/// As for [`realm_set_log_level_category`].
#[no_mangle]
pub unsafe extern "C" fn realm_get_log_level_category(category_name: *const c_char) -> i32 {
    // SAFETY: same contract.
    noexcept(|| default_logger().threshold(unsafe { category_named(category_name) }))
}

/// `size_t realm_get_category_names(num_values, out_values)`: writes at most `num_values` names, and returns how many.
/// If `num_values` is 0, it returns how many there are.
///
/// # Safety
/// `out_values` must have room for `num_values` pointers.
#[no_mangle]
pub unsafe extern "C" fn realm_get_category_names(num_values: usize, out_values: *mut *const c_char) -> usize {
    if num_values == 0 {
        return LogCategory::COUNT;
    }
    let names = LogCategory::ALL.map(|category| category.name().as_ptr());
    let count = num_values.min(names.len());
    // SAFETY: same contract.
    unsafe { out_values.copy_from_nonoverlapping(names.as_ptr(), count) };
    count
}
