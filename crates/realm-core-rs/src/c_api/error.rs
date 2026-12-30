//! `object-store/c_api/error.cpp`: the last error of each thread, `realm_async_error_t`, `realm_wrap_exceptions` and
//! `realm_register_user_code_callback_error`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, RefCell};
use core::ffi::{c_char, c_void};
use core::mem::MaybeUninit;
use core::ptr::null;

use super::handle::{AnyHandle, Content, Handle, OwnedHandle};
use super::{user_code, wrap_err};
use crate::error::{Class, Error};
use crate::error_codes::error_categories;

/// `realm_error_t`
#[repr(C)]
pub struct ErrorC {
    error: i32,
    categories: u32,
    message: *const c_char,
    user_code_error: *mut c_void,
    path: *const c_char,
}

/// An error as the C API gives it to the user.
#[derive(Clone, Default)]
pub(crate) struct StoredError {
    code: i32,
    categories: u32,
    /// Ends with a NUL.
    message: Vec<u8>,
    /// The address of what the user registered, or 0.
    user_error: usize,
    /// Ends with a NUL. `None` if this is not an error of a file.
    path: Option<Vec<u8>>,
}

impl PartialEq for StoredError {
    fn eq(&self, other: &Self) -> bool {
        self.code == other.code && self.message == other.message
    }
}

impl StoredError {
    fn new(error: &Error) -> Self {
        StoredError {
            code: error.code(),
            // As in C++, something that is not a `std::exception` has no categories.
            categories: if error.class() == Class::Unknown { 0 } else { error_categories(error.code()) },
            message: [error.what(), b"\0"].concat(),
            user_error: error.user_error(),
            path: error.is_a(Class::FileAccessError).then(|| [error.path(), b"\0"].concat()),
        }
    }

    /// The pointers are valid as long as this error.
    fn to_c(&self) -> ErrorC {
        ErrorC {
            error: self.code,
            categories: self.categories,
            message: self.message.as_ptr().cast(),
            user_code_error: self.user_error as *mut c_void,
            path: self.path.as_ref().map_or(null(), |path| path.as_ptr().cast()),
        }
    }
}

/// `realm_async_error_t`
type AsyncErrorHandle = Handle<StoredError>;

impl Content for StoredError {
    fn clone_handle(&self) -> OwnedHandle {
        Handle::new(self.clone()).into()
    }

    fn is_same_as(&self, other: AnyHandle) -> bool {
        other.get().is_some_and(|other: &Self| self == other)
    }
}

/// `ErrorStorage`: what a thread keeps.
#[derive(Default)]
struct ErrorStorage {
    is_set: Cell<bool>,
    /// This stays when the error is cleared, because the user can still have the pointers.
    error: RefCell<StoredError>,
    /// What the user registered, for the next callback that fails.
    user_error: Cell<usize>,
}

thread_local! {
    static STORAGE: ErrorStorage = ErrorStorage::default();
}

/// `set_last_exception(error)`
pub(super) fn set_last_error(error: &Error) {
    STORAGE.with(|storage| {
        storage.error.replace(StoredError::new(error));
        storage.is_set.set(true);
    });
}

/// `get_and_clear_user_code_error()`: the address of what the user registered, or 0.
pub(super) fn take_user_error() -> usize {
    STORAGE.with(|storage| storage.user_error.take())
}

/// `bool realm_get_last_error(realm_error_t*)`: false if there is no error.
#[no_mangle]
pub extern "C" fn realm_get_last_error(err: Option<&mut MaybeUninit<ErrorC>>) -> bool {
    STORAGE.with(|storage| {
        if let Some(err) = err.filter(|_| storage.is_set.get()) {
            err.write(storage.error.borrow().to_c());
        }
        storage.is_set.get()
    })
}

/// `bool realm_clear_last_error()`: false if there was no error.
#[no_mangle]
pub extern "C" fn realm_clear_last_error() -> bool {
    STORAGE.with(|storage| storage.is_set.take())
}

/// `realm_async_error_t* realm_get_last_error_as_async_error()`: null if there is no error.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_last_error_as_async_error() -> Option<Box<AsyncErrorHandle>> {
    STORAGE.with(|storage| storage.is_set.get().then(|| Handle::new(storage.error.borrow().clone())))
}

/// `bool realm_get_async_error(const realm_async_error_t*, realm_error_t*)`: false if there is no error.
#[no_mangle]
pub(crate) extern "C" fn realm_get_async_error(
    async_err: Option<&AsyncErrorHandle>,
    out_err: Option<&mut MaybeUninit<ErrorC>>,
) -> bool {
    if let (Some(async_err), Some(out_err)) = (async_err, out_err) {
        out_err.write(async_err.value.to_c());
    }
    async_err.is_some()
}

/// `RLM_EXPORT bool realm_wrap_exceptions(void (*func)()) noexcept` (C++ linkage).
///
/// # Safety
/// `func` must be safe to call.
#[export_name = "_Z21realm_wrap_exceptionsPFvvE"]
pub unsafe extern "C" fn realm_wrap_exceptions(func: unsafe extern "C-unwind" fn()) -> bool {
    wrap_err(|| {
        // SAFETY: same contract.
        user_code::call(|| unsafe { func() }); // Throws
        true
    })
}

/// `void realm_register_user_code_callback_error(void*)`: the pointer is only stored.
#[no_mangle]
pub extern "C" fn realm_register_user_code_callback_error(user_code_error: *mut c_void) {
    STORAGE.with(|storage| storage.user_error.set(user_code_error as usize));
}
