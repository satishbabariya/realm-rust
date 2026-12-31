//! The errors of the crate: [`Error`] stands for every C++ exception class of realm-core.
//!
//! [`throw`] unwinds the stack with an `Error`, and [`attempt`] or [`catch`] stops that. This is a Rust unwind
//! that does not run the panic hook. A panic is something else: its hook ends the process (`panic_abort.rs`), so
//! what unwinds is always an `Error`. A C++ exception from a function of the user becomes an `Error` where the
//! crate calls the function (`c_api/user_code.rs`).

#![forbid(unsafe_code)]

use std::any::Any;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

use crate::error_codes::code;

/// The class of an error. The names are those of the C++ classes. `Std` is `std::`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Class {
    // `realm::Exception` and what derives from it
    Exception,
    AddressSpaceExhausted,
    BadVersion,
    CallbackFailed,
    CrossTableLinkTarget,
    DecryptionFailed,
    FileAccessError,
    FileFormatUpgradeRequired,
    IllegalOperation,
    IncompatibleHistories,
    IncompatibleLockFile,
    InvalidArgument,
    InvalidColumnKey,
    InvalidDatabase,
    InvalidEncryptionKey,
    InvalidQueryArgError,
    InvalidQueryError,
    InvalidTableRef,
    KeyAlreadyUsed,
    KeyNotFound,
    LogicError,
    MaximumFileSizeExceeded,
    MigrationFailed,
    NoSuchTable,
    NotCloneable,
    NotImplemented,
    NotNullable,
    ObjectAlreadyExists,
    OutOfBounds,
    OutOfDiskSpace,
    RuntimeError,
    StaleAccessor,
    SyntaxError,
    SystemError,
    TableNameInUse,
    UnsupportedFileFormatVersion,
    WrongTransactionState,
    // `std::exception` and what derives from it
    StdException,
    StdBadAlloc,
    StdInvalidArgument,
    StdLogicError,
    StdOutOfRange,
    StdRuntimeError,
    /// `UnsupportedSchemaChange`
    UnsupportedSchemaChange,
    // Others
    /// `SlabAlloc::Retry`
    Retry,
    /// Something that a function of the user threw
    Unknown,
}

impl Class {
    /// The class that this one derives from.
    fn parent(self) -> Option<Class> {
        use Class::*;
        Some(match self {
            StdException | Retry | Unknown => return None,
            Exception | StdBadAlloc | StdLogicError | StdRuntimeError => StdException,
            StdInvalidArgument | StdOutOfRange | UnsupportedSchemaChange => StdLogicError,
            BadVersion | KeyAlreadyUsed | LogicError | RuntimeError | UnsupportedFileFormatVersion => Exception,
            AddressSpaceExhausted | CallbackFailed | FileAccessError | MaximumFileSizeExceeded | NotCloneable
            | ObjectAlreadyExists | OutOfDiskSpace | SystemError => RuntimeError,
            DecryptionFailed | FileFormatUpgradeRequired | IncompatibleHistories | IncompatibleLockFile
            | InvalidDatabase => FileAccessError,
            CrossTableLinkTarget | IllegalOperation | InvalidArgument | InvalidTableRef | MigrationFailed
            | NotImplemented | StaleAccessor | WrongTransactionState => LogicError,
            InvalidColumnKey | InvalidEncryptionKey | InvalidQueryArgError | InvalidQueryError | KeyNotFound
            | NoSuchTable | NotNullable | OutOfBounds | SyntaxError | TableNameInUse => InvalidArgument,
        })
    }

    /// Whether a `catch` of `class` catches this one.
    fn is_a(self, class: Class) -> bool {
        self == class || self.parent().is_some_and(|parent| parent.is_a(class))
    }

    /// The code that the C API gives to an error of a class outside of `realm::Exception`.
    fn code(self) -> i32 {
        match self {
            Class::StdInvalidArgument => code::InvalidArgument,
            Class::StdOutOfRange => code::OutOfBounds,
            Class::StdLogicError => code::LogicError,
            Class::StdRuntimeError => code::RuntimeError,
            Class::StdBadAlloc => code::OutOfMemory,
            _ => self.parent().map_or(code::UnknownError, Class::code),
        }
    }
}

/// An error that unwinds the stack.
#[derive(Clone, Debug)]
pub(crate) struct Error {
    class: Class,
    code: i32,
    message: Vec<u8>,
    path: Vec<u8>,
    errno: i32,
    user_error: usize,
}

impl Error {
    /// One of the classes of `realm::Exception`.
    pub(crate) fn new(class: Class, code: i32, message: impl Into<Vec<u8>>) -> Self {
        Error { class, code, message: message.into(), path: Vec::new(), errno: 0, user_error: 0 }
    }

    /// One of the other classes, which have no code of their own.
    pub(crate) fn foreign(class: Class, message: impl Into<Vec<u8>>) -> Self {
        Self::new(class, class.code(), message)
    }

    /// `FileAccessError`, or a class that derives from it.
    pub(crate) fn file(class: Class, code: i32, message: impl Into<Vec<u8>>, path: &[u8], errno: i32) -> Self {
        Error { path: path.to_vec(), errno, ..Self::new(class, code, message) }
    }

    /// `CallbackFailed`. `user_error` is the address of what the user registered, or 0.
    pub(crate) fn callback_failed(user_error: usize) -> Self {
        let message = b"User-provided callback failed";
        Error { user_error, ..Self::new(Class::CallbackFailed, code::CallbackFailed, message) }
    }

    pub(crate) fn is_a(&self, class: Class) -> bool {
        self.class.is_a(class)
    }

    pub(crate) fn class(&self) -> Class {
        self.class
    }

    pub(crate) fn code(&self) -> i32 {
        self.code
    }

    /// `what()`: a C string, so it ends at the first NUL of the message.
    pub(crate) fn what(&self) -> &[u8] {
        self.message.split(|byte| *byte == 0).next().unwrap_or_default()
    }

    /// The path of a file error. Empty for others.
    pub(crate) fn path(&self) -> &[u8] {
        &self.path
    }

    pub(crate) fn errno(&self) -> i32 {
        self.errno
    }

    pub(crate) fn user_error(&self) -> usize {
        self.user_error
    }

    #[cold]
    pub(crate) fn throw(self) -> ! {
        resume_unwind(Box::new(self))
    }
}

/// For callers that still throw: the value, or the error thrown.
pub(crate) trait OrThrow<R> {
    fn or_throw(self) -> R;
}

impl<R> OrThrow<R> for Result<R, Error> {
    fn or_throw(self) -> R {
        self.unwrap_or_else(|error| error.throw())
    }
}

/// `try { body() } catch (...)`
pub(crate) fn attempt<R>(body: impl FnOnce() -> R) -> Result<R, Error> {
    catch_unwind(AssertUnwindSafe(body)).map_err(|payload: Box<dyn Any + Send>| match payload.downcast::<Error>() {
        Ok(error) => *error,
        // The hook for panics ends the process, so this is not one.
        Err(other) => resume_unwind(other),
    })
}

/// `try { body() } catch (const class&)`. Throws the errors of other classes again.
pub(crate) fn catch<R>(class: Class, body: impl FnOnce() -> R) -> Result<R, Error> {
    match attempt(body) {
        Err(error) if !error.is_a(class) => error.throw(), // Throws
        result => result,
    }
}

/// Runs the body of a `noexcept` function: an error that leaves it ends the process.
pub(crate) fn noexcept<R>(body: impl FnOnce() -> R) -> R {
    struct End;
    impl Drop for End {
        fn drop(&mut self) {
            eprintln!("terminate called after throwing an exception in a function that can't throw");
            std::process::abort();
        }
    }
    let end = End;
    let result = body();
    std::mem::forget(end);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_class_is_caught_by_the_ones_it_derives_from() {
        let result: Result<(), Error> =
            catch(Class::LogicError, || Error::new(Class::KeyNotFound, code::KeyNotFound, b"no such key").throw());
        let error = result.unwrap_err();
        assert_eq!((error.class(), error.code(), error.what()), (Class::KeyNotFound, code::KeyNotFound, &b"no such key"[..]));
        assert!(error.is_a(Class::StdException) && !error.is_a(Class::RuntimeError));
    }

    #[test]
    fn other_classes_go_on() {
        let outer = attempt(|| catch(Class::RuntimeError, || -> () { Error::foreign(Class::StdOutOfRange, b"a").throw() }));
        assert_eq!(outer.unwrap_err().code(), code::OutOfBounds);
        assert_eq!(attempt(|| 5).unwrap(), 5);
    }

    #[test]
    fn codes_of_the_classes_outside_of_realm() {
        assert_eq!(Class::UnsupportedSchemaChange.code(), code::LogicError);
        assert_eq!(Class::StdException.code(), code::UnknownError);
        assert_eq!(Class::Unknown.code(), code::UnknownError);
    }

    #[test]
    fn what_ends_at_a_nul() {
        assert_eq!(Error::new(Class::Exception, 1, b"ab\0cd").what(), b"ab");
        assert_eq!(Error::new(Class::Exception, 1, b"").what(), b"");
    }
}
