//! `util::terminate` (`realm/util/terminate.cpp`): writes a report to stderr, and aborts the process.
//!
//! C++ can also report the name of the thread, but is built without what gives it one.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use std::io::Write;

use crate::backtrace;
use crate::to_string::OStream;
use crate::types::Printable;

/// `extern "C" REALM_NORETURN REALM_NOINLINE` so the version shows up in a
/// crash report's stack trace.
#[no_mangle]
#[inline(never)]
#[cold]
pub extern "C" fn please_report_this_issue_in_github_realm_realm_core_v_14_14_0() -> ! {
    std::process::abort()
}

/// `REALM_TERMINATE(message)` at a line of the C++ file `file`.
#[cold]
pub(crate) fn terminate(message: &CStr, file: &str, line: i64) -> ! {
    terminate_with_info(message, file, line, c"", &[])
}

/// `terminate_with_info(message, file, line, names, values)`: also prints the values. `names` can be empty.
#[cold]
pub(crate) fn terminate_with_info(message: &CStr, file: &str, line: i64, names: &CStr, values: &[Printable]) -> ! {
    // A panic from here on must not unwind.
    crate::error::noexcept(|| {
        let mut report = OStream::text_of(|out| write_report(out, message, file, line, names, values));
        report.extend(backtrace::backtrace_text());
        report.extend(b"\n!!! IMPORTANT: Please report this at https://github.com/realm/realm-core/issues/new/choose");
        // There is nothing to do if that fails.
        _ = std::io::stderr().write_all(&report);
    });
    please_report_this_issue_in_github_realm_realm_core_v_14_14_0()
}

fn write_report(out: &mut OStream, message: &CStr, file: &str, line: i64, names: &CStr, values: &[Printable]) {
    out.write(file.as_bytes()).put(b':').long(line);
    out.write(b": [realm-core-14.14.0] ").write(message.to_bytes());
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
