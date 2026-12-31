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
//! As in the C++, the system calls see the path only up to a NUL in it.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;

use crate::abi::layout as L;
use crate::error::Error;
use crate::file_mapper::{errno, error_message, system_error};
use crate::throw::{file_access_error, format};
use crate::types::Printable;

fn not_a_fifo(path: &[u8]) -> Error {
    let fmt = c"Cannot create fifo at path '%1': a non-fifo entry already exists at that path.";
    file_access_error(L::ErrorCodes_FileAlreadyExists, &format(fmt, &[Printable::bytes(path)]), path, 0)
}

/// `SystemError(err, format_errno("Failed to create fifo at '%2': %1", err, path))`
fn create_failed(err: i32, path: &[u8]) -> Error {
    system_error(err, &format(c"Failed to create fifo at '%2': %1", &[&error_message(err), path].map(Printable::bytes)))
}

/// The anonymous-namespace `check_is_fifo(path)`.
fn check_is_fifo(path: &CStr) -> Result<(), Error> {
    let path = path.to_bytes();
    if fs::metadata(OsStr::from_bytes(path)).is_ok_and(|entry| !entry.file_type().is_fifo()) {
        return Err(not_a_fifo(path));
    }
    Ok(())
}

fn create(path: &CStr) -> Result<(), Error> {
    // SAFETY: the path is a C string.
    if unsafe { libc::mkfifo(path.as_ptr(), 0o666) } != -1 {
        return Ok(());
    }
    match errno() {
        libc::ENOSYS | libc::EEXIST => check_is_fifo(path),
        err => Err(create_failed(err, path.to_bytes())),
    }
}

/// Makes a named pipe, unless there is one. False if that did not work, and there are other paths to try.
pub(crate) fn try_create(path: &[u8], has_more_fallbacks: bool) -> Result<bool, Error> {
    let path = [path, b"\0"].concat();
    let path = CStr::from_bytes_until_nul(&path).expect("there is a NUL at the end");
    if has_more_fallbacks {
        return Ok(create(path).is_ok());
    }
    create(path)?;
    Ok(true)
}
