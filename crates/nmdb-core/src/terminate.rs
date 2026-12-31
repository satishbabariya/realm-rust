//! `util::terminate` (`realm/util/terminate.cpp`): writes a report to stderr, and aborts the process.
//!
//! C++ can also report the name of the thread, but is built without what gives it one.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use std::io::Write;
use std::panic::Location;

use crate::backtrace;
use crate::names;
use crate::to_string::OStream;
use crate::types::Printable;

/// `REALM_TERMINATE(message)` at a line of the C++ file `file`.
#[cold]
#[track_caller]
pub(crate) fn terminate(message: &CStr, file: &str, line: i64) -> ! {
    terminate_with_info(message, file, line, c"", &[])
}

/// `terminate_with_info(message, file, line, names, values)`: also prints the values. `names` can be empty.
#[cold]
#[track_caller]
pub(crate) fn terminate_with_info(message: &CStr, file: &str, line: i64, names: &CStr, values: &[Printable]) -> ! {
    let caller = Location::caller();
    // A panic from here on must not unwind.
    crate::error::noexcept(|| {
        let mut report = OStream::text_of(|out| write_report(out, message, (file, line, caller), names, values));
        report.extend(backtrace::backtrace_text());
        report.extend(names::PLEASE_REPORT.as_bytes());
        // There is nothing to do if that fails.
        _ = std::io::stderr().write_all(&report);
    });
    crate::names::abort()
}

fn write_report(out: &mut OStream, message: &CStr, place: (&str, i64, &Location), names: &CStr, values: &[Printable]) {
    crate::names::write_place(out, place.0, place.1, place.2);
    out.write(message.to_bytes());
    if !names.is_empty() {
        out.write(b" with ").write(names.to_bytes()).write(b" = ");
    }
    for (i, value) in values.iter().enumerate() {
        out.write(if i == 0 { b" [" } else { b", " });
        value.print(out, !names.is_empty()); // Throws
    }
    if !values.is_empty() {
        out.put(b']');
    }
    out.put(b'\n');
}
