//! `Status` (`realm/status.cpp`): OK, or an error code with its reason.

#![forbid(unsafe_code)]

use core::ffi::CStr;
use std::sync::Arc;

use crate::types::Printable;

struct ErrorInfo {
    code: i32,
    reason: Vec<u8>,
}

/// `Status`
#[derive(Clone)]
pub(crate) struct Status(Option<Arc<ErrorInfo>>);

impl Status {
    pub(crate) const OK: Self = Status(None);

    pub(crate) fn is_ok(&self) -> bool {
        self.0.is_none()
    }

    /// `code()`: `ErrorCodes::OK` (0) if this is OK.
    pub(crate) fn code(&self) -> i32 {
        self.0.as_ref().map_or(0, |info| info.code)
    }

    /// `reason()`, or `None` if this is OK.
    pub(crate) fn reason(&self) -> Option<&[u8]> {
        self.0.as_ref().map(|info| &*info.reason)
    }

    /// `Status(code, reason)`.
    pub(crate) fn new(code: i32, reason: &[u8]) -> Self {
        Status(Some(Arc::new(ErrorInfo { code, reason: reason.to_vec() })))
    }

    /// `Status(code, util::format(fmt, args...))`. The format may use no more than `args`.
    pub(crate) fn format(code: i32, fmt: &CStr, args: &[Printable]) -> Self {
        Self::new(code, &crate::to_string::format(fmt, args)) // Throws
    }
}
