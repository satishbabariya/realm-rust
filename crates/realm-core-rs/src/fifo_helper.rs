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

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::basic_system_errors::basic_system_error_category;
use crate::cxx::{PendingException, StdStringObj};
use crate::db::{format_into, p_bytes, p_string};
use crate::error_category::Message;
use crate::exceptions::file_access_error_c1 as file_access_error_ctor;
use crate::file_mapper::{system_error_construct, throw_system_error_temp};
use crate::serializer::s_bytes;
use crate::types::StringView;
use crate::unicode::std_string_dispose;

extern "C" {
    fn mkfifo(path: *const u8, mode: u32) -> i32;
    fn stat(path: *const u8, buf: *mut u8) -> i32;

    #[link_name = "_ZN5realm15FileAccessErrorD1Ev"]
    fn file_access_error_d1(this: *mut u8);
    #[link_name = "_ZTIN5realm15FileAccessErrorE"]
    static TYPEINFO_FILE_ACCESS_ERROR: u8;
}

const _: () = assert!(L::StructStat_st_mode + 4 <= L::StructStat_SIZE);

/// `SystemError(int err_no, std::string_view msg)` (complete object).
///
/// # Safety
/// `this` must be writable for a `SystemError`, and `msg` readable for `len` bytes.
#[export_name = "_ZN5realm11SystemErrorC1EiSt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn system_error_c1(this: *mut u8, err_no: i32, len: usize, msg: *const u8) {
    // SAFETY: same contract.
    unsafe { system_error_construct(this, err_no, StringView { len, data: msg }.as_bytes()) } // Throws
}

/// Base-object constructor: identical (no virtual bases).
///
/// # Safety
/// As for [`system_error_c1`].
#[export_name = "_ZN5realm11SystemErrorC2EiSt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn system_error_c2(this: *mut u8, err_no: i32, len: usize, msg: *const u8) {
    // SAFETY: same contract.
    unsafe { system_error_c1(this, err_no, len, msg) } // Throws
}

#[cold]
fn throw_not_a_fifo(path: &[u8]) -> ! {
    // SAFETY: the storage has the size of the exception that is built in it, and the
    // typeinfo and destructor are those of its class.
    unsafe {
        let pe = PendingException::new(L::FileAccessError_SIZE);
        // The formatted message is a temporary of the throw expression:
        // it outlives the exception's constructor.
        let mut msg = StdStringObj::new();
        format_into(
            msg.ptr(),
            c"Cannot create fifo at path '%1': a non-fifo entry already exists at that path.",
            &[p_bytes(path)],
        );
        msg.constructed(std_string_dispose);
        let m = s_bytes(msg.ptr());
        file_access_error_ctor(
            pe.ptr(),
            L::ErrorCodes_FileAlreadyExists,
            m.len(),
            m.as_ptr(),
            path.len(),
            path.as_ptr(),
            0,
        );
        msg.destroy();
        pe.throw(&raw const TYPEINFO_FILE_ACCESS_ERROR, file_access_error_d1)
    }
}

/// `throw SystemError(err, format_errno("Failed to create fifo at '%2': %1", err, path))`
#[cold]
fn throw_create_failed(err: i32, path: &[u8]) -> ! {
    // The error's message is a temporary of the `util::format` call; the formatted
    // string one of the throw expression.
    let mut msg = StdStringObj::new();
    // SAFETY: each string is constructed before it is read, and slot
    // `ErrorCategory_vt_message` of a category's vtable is `message`.
    unsafe {
        let category = basic_system_error_category();
        let message = vtable_fn::<Message>(category, L::ErrorCategory_vt_message);
        let mut m = StdStringObj::new();
        message(m.ptr(), category, err);
        m.constructed(std_string_dispose);
        format_into(msg.ptr(), c"Failed to create fifo at '%2': %1", &[p_string(m.ptr()), p_bytes(path)]);
        msg.constructed(std_string_dispose);
        m.destroy();
        throw_system_error_temp(err, &mut msg)
    }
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
#[export_name = "_ZN5realm4util11create_fifoESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn create_fifo(len: usize, path: *const u8) {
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
#[export_name = "_ZN5realm4util15try_create_fifoESt17basic_string_viewIcSt11char_traitsIcEEb"]
pub unsafe extern "C-unwind" fn try_create_fifo(len: usize, path: *const u8, has_more_fallbacks: i32) -> bool {
    // SAFETY: same contract.
    let create = || unsafe { create_fifo(len, path) };
    if has_more_fallbacks as u8 != 0 {
        return !crate::cxx::try_catch_all(create);
    }
    create(); // Throws
    true
}
