//! What says the name of the program, as in C++. `nmdb-core` has a file like this one with its own names.

use std::panic::Location;

use crate::to_string::OStream;

/// The texts of C++ that differ in more than the name.
const TEXTS: [(&str, &str); 9] = [
    ("nmdb-commit", "realm-commit"),
    ("nmdb-notifier", "realm-notifier"),
    ("Open memory-only database", "Open memory-only realm"),
    ("Encryption is not supported for in-memory databases", "Encryption is not supported for in-memory realms"),
    ("Cannot access a database that has been closed.", "Cannot access realm that has been closed."),
    ("Assertion failed: reserve_ndx != npos", "Assertion failed: reserve_ndx != realm::npos"),
    (
        "header has invalid mnemonic. The file does not appear to be a database file.",
        "header has invalid mnemonic. The file does not appear to be Realm file.",
    ),
    (
        "\nIf your app is running in development mode, you can delete the database and restart the app to update your schema.",
        "\nIf your app is running in development mode, you can delete the realm and restart the app to update your schema.",
    ),
    (
        "Database file '%1' is currently open in another process which cannot share access with this process: it has a \
         different architecture, or an incompatible version. Underlying problem: %2",
        "Realm file '%1' is currently open in another process which cannot share access with this \
                process. This could either be due to the existing process being a different architecture or due \
                to the existing process using an incompatible version of Realm. If the other process is Realm \
                Studio, you may need to update it (or update Realm if your Studio version is too new), and if \
                using an iOS simulator, make sure that you are using a 64-bit simulator. Underlying problem: %2",
    ),
];

const fn starts_with(text: &[u8], at: usize, word: &[u8]) -> bool {
    let mut i = 0;
    while i < word.len() {
        if at + i >= text.len() || text[at + i] != word[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// The length of the word at `at` that is `Realm` in C++, or 0.
const fn name_at(text: &[u8], at: usize) -> usize {
    if starts_with(text, at, b"database") || starts_with(text, at, b"Database") {
        8
    } else if starts_with(text, at, b"nmdb") {
        4
    } else {
        0
    }
}

/// The text of C++ for one that is in the table.
const fn from_table(text: &str) -> Option<&'static str> {
    let mut i = 0;
    while i < TEXTS.len() {
        if text.len() == TEXTS[i].0.len() && starts_with(text.as_bytes(), 0, TEXTS[i].0.as_bytes()) {
            return Some(TEXTS[i].1);
        }
        i += 1;
    }
    None
}

/// A size that is enough for the text of C++ and a zero.
pub(crate) const fn room(text: &str) -> usize {
    match from_table(text) {
        Some(text) => text.len() + 1,
        // Each name that gets longer has at least four characters.
        None => 2 * text.len() + 1,
    }
}

/// The text of C++ in a buffer of [`room`] bytes, and its length.
pub(crate) const fn cpp_text<const N: usize>(text: &str) -> ([u8; N], usize) {
    let (from, whole) = match from_table(text) {
        Some(text) => (text.as_bytes(), true),
        None => (text.as_bytes(), false),
    };
    let mut out = [0; N];
    let (mut read, mut written) = (0, 0);
    while read < from.len() {
        let name = if whole { 0 } else { name_at(from, read) };
        let (part, length) = if name > 0 { (b"Realm".split_at(5).0, name) } else { (from.split_at(read).1.split_at(1).0, 1) };
        let mut i = 0;
        while i < part.len() {
            out[written] = part[i];
            written += 1;
            i += 1;
        }
        read += length;
    }
    (out, written)
}

/// A text of the engine as C++ has it.
macro_rules! text {
    ($text:literal) => {
        const {
            const TEXT: &([u8; $crate::names::room($text)], usize) = &$crate::names::cpp_text($text);
            match core::str::from_utf8(TEXT.0.split_at(TEXT.1).0) {
                Ok(text) => text,
                Err(_) => panic!("not UTF-8"),
            }
        }
    };
}

/// The same with a zero at the end.
macro_rules! c_text {
    ($text:literal) => {
        const {
            const TEXT: &([u8; $crate::names::room($text)], usize) = &$crate::names::cpp_text($text);
            match core::ffi::CStr::from_bytes_with_nul(TEXT.0.split_at(TEXT.1 + 1).0) {
                Ok(text) => text,
                Err(_) => panic!("a zero in the text"),
            }
        }
    };
}

/// The C++ file of an assertion.
macro_rules! cpp_file {
    ($file:literal) => {
        concat!(env!("REALM_UPSTREAM_SRC"), $file)
    };
}

/// The start of a report: where the problem is in C++, and the version.
pub(crate) fn write_place(out: &mut OStream, file: &str, line: i64, _: &Location) {
    out.write(file.as_bytes()).put(b':').long(line);
    out.write(b": [realm-core-14.14.0] ");
}

/// The end of a report.
pub(crate) const PLEASE_REPORT: &str =
    "\n!!! IMPORTANT: Please report this at https://github.com/realm/realm-core/issues/new/choose";

/// `extern "C" REALM_NORETURN REALM_NOINLINE` so the version shows up in a
/// crash report's stack trace.
#[no_mangle]
#[inline(never)]
#[cold]
pub extern "C" fn please_report_this_issue_in_github_realm_realm_core_v_14_14_0() -> ! {
    std::process::abort()
}

#[cold]
pub(crate) fn abort() -> ! {
    please_report_this_issue_in_github_realm_realm_core_v_14_14_0()
}
