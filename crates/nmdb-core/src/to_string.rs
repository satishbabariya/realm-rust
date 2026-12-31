//! `util::format` and helpers for the strings that it makes (`realm/util/to_string.cpp`).
//!
//! C++ writes to a `std::stringstream`; here that is an [`OStream`].

#![forbid(unsafe_code)]

use core::ffi::CStr;

pub(crate) use crate::ostream::OStream;
use crate::types::Printable;

/// `format(out, fmt, args...)`: `%N` in the format is the value with that number, from 1, and `%%` is a `%`.
fn format_to(out: &mut OStream, fmt: &CStr, args: &[Printable]) {
    let mut fmt = fmt.to_bytes();
    while let Some(percent) = fmt.iter().position(|&c| c == b'%') {
        out.write(&fmt[..percent]);
        fmt = &fmt[percent + 1..];
        if let Some(rest) = fmt.strip_prefix(b"%") {
            out.put(b'%');
            fmt = rest;
            continue;
        }
        let digits = fmt.iter().take_while(|c| c.is_ascii_digit()).count();
        let number = fmt[..digits].iter().fold(0usize, |n, c| n.wrapping_mul(10).wrapping_add((c - b'0').into()));
        fmt = &fmt[digits..];
        args[number.wrapping_sub(1)].print(out, false); // Throws
    }
    out.write(fmt);
}

/// `util::format(fmt, args...)`
pub(crate) fn format(fmt: &CStr, args: &[Printable]) -> Vec<u8> {
    OStream::text_of(|out| format_to(out, fmt, args)) // Throws
}

/// Calls `f` with `util::format(fmt, args...)`.
pub(crate) fn with_format<R>(fmt: &CStr, args: &[Printable], f: impl FnOnce(&[u8]) -> R) -> R {
    f(&format(fmt, args)) // Throws
}
