//! [`Error`]

use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::error::{self, Class};
use crate::error_codes::code as codes;

/// Why an operation failed. Its text is for people, and can change. A program decides by [`kind`](Self::kind).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    code: i32,
    message: String,
    path: Option<PathBuf>,
    /// The number of the operating system
    errno: Option<i32>,
}

pub type Result<T> = core::result::Result<T, Error>;

/// What went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The file or its directory does not exist.
    FileNotFound,
    /// There is already a file.
    FileExists,
    /// The program may not use the file.
    PermissionDenied,
    /// The disk is full, or the quota of the user.
    DiskFull,
    /// Another error of the operating system. [`Error::os_error`] has it, if there is one.
    Io,
    /// The file is no database or is damaged, or it is encrypted and no key was given.
    InvalidFile,
    /// The encryption key does not fit the file, or a page of the file is damaged. These look the same.
    WrongKey,
    /// The file is from a version, or has a kind of history, that this one cannot use.
    UnsupportedFile,
    /// The file is open with other settings, or must not be open for this.
    AlreadyOpen,
    /// The classes of the program are not valid, or do not fit those in the file.
    Schema,
    /// The text of a query, or an argument for it, is not valid.
    Query,
    /// There is no such class.
    NoSuchClass,
    /// The class has no such property.
    NoSuchProperty,
    /// There is no such object or key, or not any more.
    NotFound,
    /// There is already an object with this primary key.
    DuplicateKey,
    /// The property cannot have a value of this type.
    TypeMismatch,
    /// The index is past the end.
    OutOfBounds,
    /// The value is larger than the file can have.
    TooLarge,
    /// A name, a key or another argument is not valid.
    InvalidArgument,
    /// The operation is not possible for this object, or not at this time.
    NotAllowed,
    /// Any other error
    Other,
}

impl Error {
    /// The error of the engine, for the user.
    pub(super) fn of(error: error::Error) -> Self {
        let errno = Some(error.errno()).filter(|errno| *errno != 0);
        let message = String::from_utf8_lossy(error.what());
        let message = match errno {
            // The engine has the text of C++, such as "write() failed: File too large: File too large (27)".
            Some(errno) if matches!(error.class(), Class::SystemError | Class::OutOfDiskSpace) => {
                let cause = io::Error::from_raw_os_error(errno);
                match message.split_once("() ") {
                    Some((function, _)) if !function.contains(' ') => {
                        format!("The system call {function} failed: {cause}")
                    }
                    _ => format!("A system call failed: {cause}"),
                }
            }
            _ => message.into_owned(),
        };
        let path = Some(error.path()).filter(|path| !path.is_empty()).map(|path| OsStr::from_bytes(path).into());
        let code = if error.is_wrong_key() { codes::DecryptionFailed } else { error.code() };
        Error { code, message, path, errno }
    }

    pub(super) fn new(code: i32, message: impl Into<String>) -> Self {
        Error { code, message: message.into(), path: None, errno: None }
    }

    /// The error of a function of the user, for the engine.
    pub(super) fn into_core(self) -> error::Error {
        let path = self.path.as_ref().map_or(&b""[..], |path| path.as_os_str().as_bytes());
        error::Error::file(Class::RuntimeError, self.code, self.message, path, self.errno.unwrap_or(0))
    }

    /// What went wrong.
    pub fn kind(&self) -> ErrorKind {
        use ErrorKind::*;
        match self.code {
            codes::FileNotFound => FileNotFound,
            codes::FileAlreadyExists => FileExists,
            codes::PermissionDenied => PermissionDenied,
            codes::OutOfDiskSpace => DiskFull,
            codes::FileOperationFailed | codes::SystemError | codes::AddressSpaceExhausted => Io,
            codes::InvalidDatabase => InvalidFile,
            codes::DecryptionFailed | codes::InvalidEncryptionKey => WrongKey,
            codes::UnsupportedFileFormatVersion
            | codes::FileFormatUpgradeRequired
            | codes::IncompatibleHistories
            | codes::IncompatibleLockFile => UnsupportedFile,
            codes::MismatchedConfig | codes::DeleteOnOpenDatabase => AlreadyOpen,
            codes::SchemaVersionMismatch
            | codes::SchemaValidationFailed
            | codes::SchemaMismatch
            | codes::InvalidSchemaVersion
            | codes::InvalidSchemaChange
            | codes::MigrationFailed => Schema,
            codes::InvalidQuery | codes::InvalidQueryArg | codes::SyntaxError | codes::InvalidSortDescriptor => Query,
            codes::NoSuchTable | codes::InvalidTableRef => NoSuchClass,
            codes::InvalidProperty => NoSuchProperty,
            codes::KeyNotFound | codes::StaleAccessor | codes::InvalidatedObject => NotFound,
            codes::ObjectAlreadyExists | codes::KeyAlreadyUsed => DuplicateKey,
            codes::TypeMismatch | codes::PropertyNotNullable | codes::ObjectTypeMismatch => TypeMismatch,
            codes::OutOfBounds => OutOfBounds,
            codes::LimitExceeded | codes::MaximumFileSizeExceeded => TooLarge,
            codes::InvalidArgument
            | codes::InvalidName
            | codes::InvalidDictionaryKey
            | codes::InvalidDictionaryValue
            | codes::MissingPrimaryKey
            | codes::MissingPropertyValue
            | codes::UnexpectedPrimaryKey
            | codes::TableNameInUse => InvalidArgument,
            codes::IllegalOperation
            | codes::IllegalCombination
            | codes::ModifyPrimaryKey
            | codes::ReadOnlyDB
            | codes::ReadOnlyProperty
            | codes::TopLevelObject
            | codes::NotSupported
            | codes::ClosedDatabase
            | codes::CrossTableLinkTarget
            | codes::WrongThread
            | codes::WrongTransactionState => NotAllowed,
            _ => Other,
        }
    }

    /// The file that the error is about, if it is known.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The error of the operating system, if it is the cause.
    pub fn os_error(&self) -> Option<io::Error> {
        self.errno.map(io::Error::from_raw_os_error)
    }
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// As [`attempt`], for a body that has the errors that are not rare as a result.
pub(super) fn run<T>(body: impl FnOnce() -> core::result::Result<T, error::Error>) -> Result<T> {
    attempt(body)?.map_err(Error::of)
}

/// Runs `body`, which can throw.
pub(super) fn attempt<T>(body: impl FnOnce() -> T) -> Result<T> {
    error::attempt(body).map_err(Error::of)
}
