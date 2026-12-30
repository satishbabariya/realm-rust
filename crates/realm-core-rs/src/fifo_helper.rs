//! Port of `upstream/src/realm/util/fifo_helper.cpp`: `create_fifo` and
//! `try_create_fifo`, plus the header-inline `SystemError(int, std::string_view)`
//! constructor, whose first emitter in the archive is fifo_helper.o: it is
//! exported here so that other C++ users of it do not pull fifo_helper.o
//! back in.
//!
//! - **`#ifdef REALM_ANDROID` is true on every platform**: features.h
//!   always defines `REALM_ANDROID`, as 1 or 0. So the oracle takes the
//!   Android branches: `mkfifo(path, 0666)`, and `ENOSYS` is treated as
//!   `EEXIST`. The unwind probe caught a first draft that used 0600.
//! - On `EEXIST`, `stat` the path and throw
//!   `FileAccessError(FileAlreadyExists, "Cannot create fifo at path ...",
//!   path)` if it exists and is not a FIFO.
//! - Any other error: `throw SystemError(err, format_errno("Failed to create
//!   fifo at '%2': %1", err, path))`, where `format_errno` puts the
//!   `realm.basic_system` message of `err` first.
//! - `try_create(path, true)` swallows every exception (`catch (...)`)
//!   and returns false; with `false` it lets them through.
//!
//! As in the C++, `mkfifo` and `stat` see the path only up to a NUL in it.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};

use crate::abi::layout as L;
use crate::error::attempt;
use crate::file_mapper::{error_message, throw_system_error};
use crate::throw::{format, throw_file_access_error};
use crate::types::Printable;

extern "C" {
    fn mkfifo(path: *const c_char, mode: u32) -> i32;
    fn stat(path: *const c_char, buf: *mut u8) -> i32;
}

const _: () = assert!(L::StructStat_st_mode + 4 <= L::StructStat_SIZE);

#[cold]
fn throw_not_a_fifo(path: &[u8]) -> ! {
    let fmt = c"Cannot create fifo at path '%1': a non-fifo entry already exists at that path.";
    throw_file_access_error(L::ErrorCodes_FileAlreadyExists, &format(fmt, &[Printable::bytes(path)]), path, 0)
}

/// `throw SystemError(err, format_errno("Failed to create fifo at '%2': %1", err, path))`
#[cold]
fn throw_create_failed(err: i32, path: &[u8]) -> ! {
    throw_system_error(err, &format(c"Failed to create fifo at '%2': %1", &[&error_message(err), path].map(Printable::bytes)))
}

/// The anonymous-namespace `check_is_fifo(path)`.
fn check_is_fifo(path: &CStr) {
    let mut buf = [0u64; L::StructStat_SIZE / 8];
    // SAFETY: `buf` has room for the `struct stat`.
    let mode = unsafe {
        if stat(path.as_ptr(), buf.as_mut_ptr().cast()) != 0 {
            return;
        }
        *buf.as_ptr().byte_add(L::StructStat_st_mode).cast::<u32>()
    };
    if mode & L::S_IFMT != L::S_IFIFO {
        throw_not_a_fifo(path.to_bytes());
    }
}

fn create(path: &CStr) {
    // SAFETY: the path is a C string.
    if unsafe { mkfifo(path.as_ptr(), 0o666) } != -1 {
        return;
    }
    match std::io::Error::last_os_error().raw_os_error().unwrap_or(0) {
        L::ENOSYS | L::EEXIST => check_is_fifo(path), // Throws
        err => throw_create_failed(err, path.to_bytes()),
    }
}

/// Makes a named pipe, unless there is one. False if that did not work, and there are other paths to try.
pub(crate) fn try_create(path: &[u8], has_more_fallbacks: bool) -> bool {
    let path = [path, b"\0"].concat();
    let path = CStr::from_bytes_until_nul(&path).expect("there is a NUL at the end");
    if has_more_fallbacks {
        return attempt(|| create(path)).is_ok();
    }
    create(path); // Throws
    true
}
