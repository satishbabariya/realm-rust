//! `util::Backtrace`: the calls that led to a place, as text.

use std::backtrace::Backtrace;

/// The calls that led to this place.
pub(crate) fn backtrace_text() -> Vec<u8> {
    Backtrace::force_capture().to_string().into_bytes()
}
