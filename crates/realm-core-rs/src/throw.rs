//! `throw E(code, message)` for the exception classes that add nothing to `realm::Exception`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;

use crate::abi::layout as L;
use crate::cxx::PendingException;
use crate::db::LocalString;
use crate::error_codes::code;
use crate::exceptions as e;
use crate::to_string::with_built_string;
use crate::types::Printable;

/// An exception class.
#[derive(Clone, Copy)]
pub(crate) enum Class {
    CrossTableLinkTarget,
    Exception,
    IllegalOperation,
    InvalidArgument,
    InvalidColumnKey,
    InvalidEncryptionKey,
    KeyAlreadyUsed,
    KeyNotFound,
    LogicError,
    MaximumFileSizeExceeded,
    MigrationFailed,
    NoSuchTable,
    ObjectAlreadyExists,
    RuntimeError,
    StaleAccessor,
    TableNameInUse,
    WrongTransactionState,
}

/// A `Class(ErrorCodes::Error, std::string_view)` constructor.
type Constructor = unsafe extern "C-unwind" fn(*mut u8, i32, usize, *const u8);

/// What it takes to throw a class: the constructor of its base, and its own vtable, type info
/// and destructor.
struct Parts {
    base: Constructor,
    vptr: *const u8,
    type_info: *const u8,
    destroy: unsafe extern "C" fn(*mut u8),
}

macro_rules! parts {
    ($class:ident, $base:ident) => {
        Parts {
            base: e::$base,
            vptr: crate::abi::vtable::address_point(&e::$class::VTABLE),
            type_info: e::$class::TI.as_ptr().cast(),
            destroy: e::$class::d1,
        }
    };
}

impl Class {
    fn parts(self) -> Parts {
        match self {
            Class::CrossTableLinkTarget => parts!(CrossTableLinkTarget, logic_error_c1),
            Class::Exception => parts!(Exception, exception_c1),
            Class::IllegalOperation => parts!(IllegalOperation, logic_error_c1),
            Class::InvalidArgument => parts!(InvalidArgument, invalid_argument_c1),
            Class::InvalidColumnKey => parts!(InvalidColumnKey, invalid_argument_c1),
            Class::InvalidEncryptionKey => parts!(InvalidEncryptionKey, invalid_argument_c1),
            Class::KeyAlreadyUsed => parts!(KeyAlreadyUsed, exception_c1),
            Class::KeyNotFound => parts!(KeyNotFound, logic_error_c1),
            Class::LogicError => parts!(LogicError, logic_error_c1),
            Class::MaximumFileSizeExceeded => parts!(MaximumFileSizeExceeded, runtime_error_c1),
            Class::MigrationFailed => parts!(MigrationFailed, logic_error_c1),
            Class::NoSuchTable => parts!(NoSuchTable, invalid_argument_c1),
            Class::ObjectAlreadyExists => parts!(ObjectAlreadyExists, runtime_error_c1),
            Class::RuntimeError => parts!(RuntimeError, runtime_error_c1),
            Class::StaleAccessor => parts!(StaleAccessor, logic_error_c1),
            Class::TableNameInUse => parts!(TableNameInUse, invalid_argument_c1),
            Class::WrongTransactionState => parts!(WrongTransactionState, logic_error_c1),
        }
    }
}

/// Constructs the exception in `pending` and throws it. `free_message` runs in between.
fn throw_pending(pending: PendingException, class: Class, code: i32, message: &[u8], free_message: impl FnOnce()) -> ! {
    let parts = class.parts();
    // SAFETY: the storage has the size of every class here. The parts are those of the class,
    // whose base has all of its fields.
    unsafe {
        (parts.base)(pending.ptr(), code, message.len(), message.as_ptr()); // Throws
        free_message();
        pending.ptr().cast::<*const u8>().write(parts.vptr);
        pending.throw(parts.type_info, parts.destroy)
    }
}

/// `throw Class(code, message)`
#[cold]
pub(crate) fn throw(class: Class, code: i32, message: &[u8]) -> ! {
    throw_pending(PendingException::new(L::Exception_SIZE), class, code, message, || ())
}

/// `Class(code, message);`: an exception that C++ does not throw.
pub(crate) fn make_and_drop(class: Class, code: i32, message: &[u8]) {
    let parts = class.parts();
    let mut storage = [0u64; L::Exception_SIZE / size_of::<u64>()];
    let exception: *mut u8 = storage.as_mut_ptr().cast();
    // SAFETY: as in `throw_pending`. The object stays in place until it is destroyed.
    unsafe {
        (parts.base)(exception, code, message.len(), message.as_ptr()); // Throws
        exception.cast::<*const u8>().write(parts.vptr);
        (parts.destroy)(exception);
    }
}

/// `throw Class(code, util::format(fmt, args...))`. The format may use no more than `args`.
#[cold]
pub(crate) fn throw_format(class: Class, code: i32, fmt: &CStr, args: &[Printable]) -> ! {
    throw_format_in(PendingException::new(L::Exception_SIZE), class, code, fmt, args)
}

/// [`throw_format`] in storage that the caller allocated before it evaluated the arguments.
#[cold]
pub(crate) fn throw_format_in(
    pending: PendingException,
    class: Class,
    code: i32,
    fmt: &CStr,
    args: &[Printable],
) -> ! {
    // SAFETY: a `Printable` borrows what it prints. The string stays in place, and its bytes are
    // not used after it is destroyed.
    unsafe {
        let mut message = LocalString::format(fmt, args); // Throws
        let bytes: *const [u8] = message.bytes();
        throw_pending(pending, class, code, &*bytes, || message.destroy())
    }
}

/// `throw OutOfBounds(message, ndx, len)`
#[cold]
pub(crate) fn throw_out_of_bounds(message: &[u8], ndx: usize, len: usize) -> ! {
    let pending = PendingException::new(L::OutOfBounds_SIZE); // Throws
    // SAFETY: the storage has the size of the class, and these are its type info and destructor.
    unsafe {
        e::out_of_bounds_c1(pending.ptr(), message.len(), message.as_ptr(), ndx, len); // Throws
        pending.throw(e::OutOfBounds::TI.as_ptr().cast(), e::OutOfBounds::d1)
    }
}

/// `throw InvalidArgument(message)`.
#[cold]
pub(crate) fn throw_invalid_argument(message: &[u8]) -> ! {
    throw(Class::InvalidArgument, code::InvalidArgument, message)
}

/// `throw InvalidArgument(message)`, where `build` makes the message.
///
/// # Safety
/// `build` must construct a `std::string` at its argument.
#[cold]
pub(crate) unsafe fn throw_invalid_argument_built(build: impl FnOnce(*mut u8)) -> ! {
    // SAFETY: same contract.
    let message = unsafe { with_built_string(|string| build(string.cast()), |message| message.to_vec()) }; // Throws
    throw_invalid_argument(&message)
}
