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
//! - `try_create_fifo(path, true)` swallows every exception (`catch (...)`)
//!   and returns false; with `false` it lets them through.
//!
//! As in the C++, `path.data()` is passed to `mkfifo`/`stat` directly, so it
//! must be NUL-terminated.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::error::attempt;
use crate::file_mapper::{error_message, throw_system_error};
use crate::throw::{format, throw_file_access_error};
use crate::types::{Printable, StringView};

extern "C" {
    fn mkfifo(path: *const u8, mode: u32) -> i32;
    fn stat(path: *const u8, buf: *mut u8) -> i32;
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
///
/// # Safety
/// A NUL must follow `path`.
unsafe fn check_is_fifo(path: &[u8]) {
    let mut buf = [0u64; L::StructStat_SIZE / 8];
    // SAFETY: `buf` has room for the `struct stat`.
    let mode = unsafe {
        if stat(path.as_ptr(), buf.as_mut_ptr().cast()) != 0 {
            return;
        }
        *buf.as_ptr().byte_add(L::StructStat_st_mode).cast::<u32>()
    };
    if mode & L::S_IFMT != L::S_IFIFO {
        throw_not_a_fifo(path);
    }
}

/// # Safety
/// A NUL must follow `path`.
unsafe fn create(path: &[u8]) {
    // SAFETY: same contract.
    if unsafe { mkfifo(path.as_ptr(), 0o666) } != -1 {
        return;
    }
    match std::io::Error::last_os_error().raw_os_error().unwrap_or(0) {
        // SAFETY: same contract.
        L::ENOSYS | L::EEXIST => unsafe { check_is_fifo(path) }, // Throws
        err => throw_create_failed(err, path),
    }
}

/// `void create_fifo(std::string_view path)`.
///
/// # Safety
/// `path` must be readable for `len` bytes and a NUL after them.
pub unsafe fn create_fifo(len: usize, path: *const u8) {
    // SAFETY: same contract.
    unsafe { create(StringView { len, data: path }.as_bytes()) } // Throws
}

/// Makes a named pipe, unless there is one. False if that did not work, and there are other paths to try.
pub(crate) fn try_create(path: &[u8], has_more_fallbacks: bool) -> bool {
    // SAFETY: the string has this length, and a NUL after that.
    crate::cxx::with_string(path, |path| unsafe {
        let path = path.as_bytes();
        try_create_fifo(path.len(), path.as_ptr(), has_more_fallbacks.into()) // Throws
    })
}

/// `bool try_create_fifo(std::string_view path, bool has_more_fallbacks)`.
///
/// # Safety
/// As for [`create_fifo`].
pub unsafe fn try_create_fifo(len: usize, path: *const u8, has_more_fallbacks: i32) -> bool {
    // SAFETY: same contract.
    let create = || unsafe { create_fifo(len, path) };
    if has_more_fallbacks as u8 != 0 {
        return attempt(create).is_ok();
    }
    create(); // Throws
    true
}
