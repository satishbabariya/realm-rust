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

use crate::abi::layout as L;
use crate::cxx::StdStringObj;
use crate::db::{format_into, p_bytes, p_string};
use crate::serializer::s_bytes;
use crate::unicode::std_string_dispose;

extern "C" {
    fn mkfifo(path: *const u8, mode: u32) -> i32;
    fn stat(path: *const u8, buf: *mut u8) -> i32;
    fn __errno_location() -> *mut i32;

    #[link_name = "_ZN5realm15FileAccessErrorD1Ev"]
    fn file_access_error_d1(this: *mut u8);
    #[link_name = "_ZTIN5realm15FileAccessErrorE"]
    static TYPEINFO_FILE_ACCESS_ERROR: u8;
}

extern "C-unwind" {
    #[link_name = "_ZN5realm15FileAccessErrorC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEES6_i"]
    fn file_access_error_ctor(
        this: *mut u8,
        code: i32,
        msg_len: usize,
        msg: *const u8,
        path_len: usize,
        path: *const u8,
        err: i32,
    );
}

const _: () = assert!(L::StructStat_st_mode + 4 <= L::StructStat_SIZE);

/// `SystemError(int err_no, std::string_view msg)` (complete object).
#[export_name = "_ZN5realm11SystemErrorC1EiSt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn system_error_c1(this: *mut u8, err_no: i32, len: usize, msg: *const u8) {
    crate::file_mapper::system_error_construct(this, err_no, core::slice::from_raw_parts(msg, len));
}

/// Base-object constructor: identical (no virtual bases).
#[export_name = "_ZN5realm11SystemErrorC2EiSt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn system_error_c2(this: *mut u8, err_no: i32, len: usize, msg: *const u8) {
    system_error_c1(this, err_no, len, msg)
}

unsafe extern "C" fn d_file_access_error(p: *mut u8) {
    file_access_error_d1(p)
}

/// The anonymous-namespace `check_is_fifo(path)`.
unsafe fn check_is_fifo(path: &[u8]) {
    let mut buf = [0u64; L::StructStat_SIZE / 8];
    if stat(path.as_ptr(), buf.as_mut_ptr().cast()) == 0 {
        let mode = *(buf.as_ptr().cast::<u8>().add(L::StructStat_st_mode) as *const u32);
        if mode & L::S_IFMT != L::S_IFIFO {
            let pe = crate::cxx::PendingException::new(L::FileAccessError_SIZE);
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
            pe.throw(&raw const TYPEINFO_FILE_ACCESS_ERROR, d_file_access_error);
        }
    }
}

unsafe fn create(path: &[u8]) {
    if mkfifo(path.as_ptr(), 0o666) == -1 {
        let mut err = *__errno_location();
        if err == L::ENOSYS {
            err = L::EEXIST;
        }
        if err == L::EEXIST {
            return check_is_fifo(path);
        }
        // `format_errno(fmt, err, path)`: the error's message is a temporary
        // of the `util::format` call; the formatted string one of the throw
        // expression.
        let mut msg = StdStringObj::new();
        {
            let cat = crate::basic_system_errors::basic_system_error_category();
            let vt = *(cat as *const *const u8);
            let message: unsafe extern "C-unwind" fn(*mut u8, *const u8, i32) -> *mut u8 =
                core::mem::transmute(*(vt.add(L::ErrorCategory_vt_message) as *const usize));
            let mut m = StdStringObj::new();
            message(m.ptr(), cat, err);
            m.constructed(std_string_dispose);
            format_into(msg.ptr(), c"Failed to create fifo at '%2': %1", &[p_string(m.ptr()), p_bytes(path)]);
            msg.constructed(std_string_dispose);
            m.destroy();
        }
        crate::file_mapper::throw_system_error_temp(err, &mut msg);
    }
}

/// `void create_fifo(std::string_view path)`.
#[export_name = "_ZN5realm4util11create_fifoESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn create_fifo(len: usize, path: *const u8) {
    create(core::slice::from_raw_parts(path, len));
}

/// `bool try_create_fifo(std::string_view path, bool has_more_fallbacks)`.
#[export_name = "_ZN5realm4util15try_create_fifoESt17basic_string_viewIcSt11char_traitsIcEEb"]
pub unsafe extern "C-unwind" fn try_create_fifo(len: usize, path: *const u8, has_more_fallbacks: i32) -> bool {
    let p = core::slice::from_raw_parts(path, len);
    if has_more_fallbacks as u8 != 0 {
        return !crate::cxx::try_catch_all(|| create(p));
    }
    create(p);
    true
}
