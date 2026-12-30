//! `catch` clauses for Rust code.
//!
//! A type that can be caught implements [`Catch`]: use [`catchable!`]. Then [`catch`] is
//! `try { body(); } catch (const E& e) { handler(e); }`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use core::marker::PhantomData;
use core::ptr::null_mut;

/// A function that `try_catch_with!` makes.
pub(crate) type Frame = unsafe extern "C-unwind" fn(
    body: unsafe extern "C-unwind" fn(*mut u8),
    handler: unsafe extern "C-unwind" fn(*mut u8, *mut u8),
    data: *mut u8,
) -> bool;

/// A C++ type that Rust can catch.
///
/// # Safety
/// `FRAME` must be made by `try_catch_with!`, with the typeinfo of this type.
pub(crate) unsafe trait Catch {
    const FRAME: Frame;
}

/// A [`Catch`] type that is `std::exception` or derives from it.
///
/// # Safety
/// The type must derive from `std::exception`, which must be at its start.
pub(crate) unsafe trait Exception: Catch {}

/// Makes a type that stands for a C++ exception type, so that [`catch`] can catch it. The
/// name after `=>` is the one of the C++ frame. `: Exception` says that the type derives from
/// `std::exception`.
macro_rules! catchable {
    ($(#[$doc:meta])* $vis:vis struct $name:ident: Exception => $frame:ident, $typeinfo:literal) => {
        crate::catch::catchable!($(#[$doc])* $vis struct $name => $frame, $typeinfo);
        // SAFETY: the user of the macro says so.
        unsafe impl crate::catch::Exception for $name {}
    };
    ($(#[$doc:meta])* $vis:vis struct $name:ident => $frame:ident, $typeinfo:literal) => {
        $(#[$doc])*
        $vis struct $name;
        crate::cxx::try_catch_with!($frame, $typeinfo);
        extern "C-unwind" {
            fn $frame(
                body: unsafe extern "C-unwind" fn(*mut u8),
                handler: unsafe extern "C-unwind" fn(*mut u8, *mut u8),
                data: *mut u8,
            ) -> bool;
        }
        // SAFETY: the frame is made with this typeinfo.
        unsafe impl crate::catch::Catch for $name {
            const FRAME: crate::catch::Frame = $frame;
        }
    };
}
pub(crate) use catchable;

catchable! {
    /// `std::exception`.
    pub(crate) struct StdException: Exception => realm_rs_catch_std_exception_with, "_ZTISt9exception"
}

catchable! {
    /// `realm::InvalidDatabase`.
    pub(crate) struct InvalidDatabase: Exception => realm_rs_catch_invalid_database, "_ZTIN5realm15InvalidDatabaseE"
}

catchable! {
    /// `realm::FileAccessError`.
    pub(crate) struct FileAccessError: Exception => realm_rs_catch_file_access, "_ZTIN5realm15FileAccessErrorE"
}

/// Any exception, for [`catch_all`].
struct AnyException;

core::arch::global_asm!(include_str!("catch_all.s"), options(att_syntax));
extern "C-unwind" {
    fn realm_rs_catch_all_with(
        body: unsafe extern "C-unwind" fn(*mut u8),
        handler: unsafe extern "C-unwind" fn(*mut u8, *mut u8),
        data: *mut u8,
    ) -> bool;
}
// SAFETY: the frame catches everything. Nothing reads the object as one of this type.
unsafe impl Catch for AnyException {
    const FRAME: Frame = realm_rs_catch_all_with;
}

/// The exception that a handler of [`catch_all`] handles.
pub(crate) struct CaughtAny<'a>(&'a Caught<AnyException>);

impl CaughtAny<'_> {
    /// `throw;`
    pub(crate) fn rethrow(&self) -> ! {
        self.0.rethrow() // Throws
    }
}

/// `try { body(); } catch (...) { handler(); }`, otherwise like [`catch`].
pub(crate) fn catch_all(body: impl FnOnce(), handler: impl FnOnce(CaughtAny<'_>)) -> bool {
    catch::<AnyException>(body, |exception| handler(CaughtAny(exception))) // Throws
}

/// The exception that a handler of [`catch`] handles.
pub(crate) struct Caught<E> {
    object: *const u8,
    _type: PhantomData<E>,
}

// SAFETY: a call where no exception is handled terminates the program.
unsafe extern "C-unwind" {
    safe fn __cxa_rethrow() -> !;
}

impl<E: Catch> Caught<E> {
    /// The address of the C++ object.
    pub(crate) fn as_ptr(&self) -> *const u8 {
        self.object
    }

    /// `throw;`
    pub(crate) fn rethrow(&self) -> ! {
        __cxa_rethrow() // Throws
    }
}

impl<E: Exception> Caught<E> {
    /// The typeinfo of the class that was thrown.
    pub(crate) fn type_info(&self) -> *const u8 {
        // SAFETY: a `std::exception` starts with the pointer to its vtable. The typeinfo is before that.
        unsafe { *(*self.object.cast::<*const *const u8>()).sub(1) }
    }

    /// `e.what()`.
    pub(crate) fn what(&self) -> &CStr {
        // SAFETY: a `std::exception` starts with the pointer to its vtable, where `what()` is
        // the third function. The text lives as long as the exception.
        unsafe {
            let vtable = *self.object.cast::<*const unsafe extern "C" fn(*const u8) -> *const core::ffi::c_char>();
            let what = *vtable.add(2);
            CStr::from_ptr(what(self.object))
        }
    }
}

impl Caught<FileAccessError> {
    /// `e.code()` and `e.get_errno()`.
    pub(crate) fn file_error(&self) -> (i32, i32) {
        // SAFETY: the object is a `FileAccessError`.
        let error = unsafe { &*self.object.cast::<crate::exceptions::FileError>() };
        (error.code(), error.errno())
    }
}

/// `try { body(); } catch (const E& e) { handler(e); }`. Returns whether it caught an
/// exception. The handler runs in the `catch` clause: it can throw, and
/// `std::current_exception()` is the caught exception.
pub(crate) fn catch<E: Catch>(body: impl FnOnce(), handler: impl FnOnce(&Caught<E>)) -> bool {
    struct Closures<F, H>(Option<F>, Option<H>);

    /// # Safety
    /// `data` must point to a `Closures<F, H>` that is not in use elsewhere.
    unsafe extern "C-unwind" fn run_body<F: FnOnce(), H>(data: *mut u8) {
        // SAFETY: same contract.
        let body = unsafe { (*data.cast::<Closures<F, H>>()).0.take() };
        if let Some(body) = body {
            body(); // Throws
        }
    }

    /// # Safety
    /// As `run_body`, and `object` must be the caught `E`.
    unsafe extern "C-unwind" fn run_handler<E, F, H: FnOnce(&Caught<E>)>(data: *mut u8, object: *mut u8) {
        // SAFETY: same contract.
        let handler = unsafe { (*data.cast::<Closures<F, H>>()).1.take() };
        if let Some(handler) = handler {
            handler(&Caught { object, _type: PhantomData }); // Throws
        }
    }

    fn run<E: Catch, F: FnOnce(), H: FnOnce(&Caught<E>)>(body: F, handler: H) -> bool {
        let mut closures = Closures(Some(body), Some(handler));
        // SAFETY: the frame gives `closures` to both functions, and a caught `E` to the second.
        unsafe { E::FRAME(run_body::<F, H>, run_handler::<E, F, H>, (&raw mut closures).cast()) } // Throws
    }
    run(body, handler)
}

/// `std::exception_ptr`.
#[repr(transparent)]
pub(crate) struct ExceptionPtr(*mut u8);

extern "C-unwind" {
    #[link_name = "_ZSt17current_exceptionv"]
    fn std_current_exception(ret: *mut *mut u8) -> *mut *mut u8;
    #[link_name = "_ZNSt15__exception_ptr13exception_ptr10_M_releaseEv"]
    fn exception_ptr_release(this: *mut *mut u8);
    #[link_name = "_ZNSt15__exception_ptr13exception_ptr9_M_addrefEv"]
    fn exception_ptr_add_ref(this: *mut *mut u8);
    #[link_name = "_ZSt17rethrow_exceptionNSt15__exception_ptr13exception_ptrE"]
    fn std_rethrow_exception(exception: *mut *mut u8) -> !;
}

impl ExceptionPtr {
    pub(crate) const NULL: Self = ExceptionPtr(null_mut());

    /// `std::current_exception()`: null outside a handler.
    pub(crate) fn current() -> Self {
        let mut current = Self::NULL;
        // SAFETY: the function constructs the result, which replaces a null pointer.
        unsafe { std_current_exception(&mut current.0) };
        current
    }

    pub(crate) fn is_null(&self) -> bool {
        self.0.is_null()
    }

    /// `std::rethrow_exception(this)`. This must not be null.
    pub(crate) fn rethrow(&self) -> ! {
        assert!(!self.0.is_null());
        let mut exception = self.clone();
        // SAFETY: the pointer has an exception. It is dropped when the stack unwinds.
        unsafe { std_rethrow_exception(&mut exception.0) } // Throws
    }
}

impl Clone for ExceptionPtr {
    fn clone(&self) -> Self {
        let mut clone = ExceptionPtr(self.0);
        if !clone.0.is_null() {
            // SAFETY: `self` keeps the exception alive.
            unsafe { exception_ptr_add_ref(&mut clone.0) }
        }
        clone
    }
}

impl Drop for ExceptionPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer owns a reference to the exception.
            unsafe { exception_ptr_release(&mut self.0) }
        }
    }
}
