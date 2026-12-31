//! What says the name of the program. The crate `realm-capi` has a file like this one with the names in C++, because the comparison
//! sees them.

#[cfg(not(test))]
use std::panic::Location;

#[cfg(not(test))]
use crate::to_string::OStream;

/// A text that says what the program is called, or what C++ calls a database. C++ has another text there.
macro_rules! text {
    ($text:literal) => {
        $text
    };
}

/// The same for a text with a zero at the end.
macro_rules! c_text {
    ($text:literal) => {
        const {
            match core::ffi::CStr::from_bytes_with_nul(concat!($text, "\0").as_bytes()) {
                Ok(text) => text,
                Err(_) => panic!("a zero in the text"),
            }
        }
    };
}

/// The C++ file of an assertion. Here it has none: the report has the place in Rust.
#[cfg(not(test))]
macro_rules! cpp_file {
    ($file:literal) => {
        ""
    };
}

/// The start of a report: where the problem is, and the version.
#[cfg(not(test))]
pub(crate) fn write_place(out: &mut OStream, _: &str, _: i64, caller: &Location) {
    out.write(caller.file().as_bytes()).put(b':').long(caller.line().into());
    out.write(concat!(": [nmdb-", env!("CARGO_PKG_VERSION"), "] ").as_bytes());
}

/// The end of a report.
#[cfg(not(test))]
pub(crate) const PLEASE_REPORT: &str = "\nThis is a bug in nmdb. Please report it with the text above.";

#[cfg(not(test))]
#[cold]
pub(crate) fn abort() -> ! {
    std::process::abort()
}
