//! [`Error`]

use crate::error;

/// Why an operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    code: i32,
    message: String,
}

pub type Result<T> = core::result::Result<T, Error>;

impl Error {
    /// The error of the engine, for the user.
    pub(super) fn of(error: error::Error) -> Self {
        Error::new(error.code(), String::from_utf8_lossy(error.what()))
    }

    pub(super) fn new(code: i32, message: impl Into<String>) -> Self {
        Error { code, message: message.into() }
    }

    /// The error of a function of the user, for the engine.
    pub(super) fn into_core(self) -> error::Error {
        error::Error::new(error::Class::RuntimeError, self.code, self.message)
    }

    /// The number of the error, which is a `realm_errno_e` of the C API.
    pub fn code(&self) -> i32 {
        self.code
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
