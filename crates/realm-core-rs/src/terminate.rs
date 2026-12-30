//! Port of `upstream/src/realm/util/terminate.cpp`: `util::terminate`,
//! `util::terminate_with_info`, and the versioned abort function
//! `please_report_this_issue_in_github_realm_realm_core_v_14_14_0`.
//!
//! `terminate_with_info` builds the report in a `std::stringstream`:
//! `file << ':' << line << ": [realm-core-14.14.0] " << message`, then, with
//! `interesting_names`, `" with " << names << " = "`, then
//! `Printable::print_all(ss, values, names != nullptr)` and `'\n'`. The
//! backtrace (`Backtrace::capture().print(ss)`) and the "Please report"
//! line follow. On Linux there is no termination callback (the unnamed
//! namespace's pointer is a constant `nullptr`, and GCC folds the branch
//! away), so the stream's buffer goes to `std::cerr`, followed by the thread
//! name when `Thread::get_name` reports one. The stream and the name are
//! never destroyed (the name is, on the no-name path, which is where GCC put
//! the `_M_dispose` call): the function does not return.
//!
//! Every step is `noexcept` in the C++; an exception escaping one would hit
//! `std::terminate`. Here these are `extern "C"` (non-unwinding) functions,
//! so a foreign exception reaching them aborts the same way.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::backtrace;
use crate::cxx::StdStringObj;
use crate::serializer::s_bytes;
use crate::thread::thread_get_name;
use crate::to_string::printable_print_all as print_all;
use crate::unicode::{std_string_dispose, std_string_from_bytes};

const STRINGSTREAM_WORDS: usize = L::StdStringstream_SIZE / 8;

// The libstdc++ calls are declared `C-unwind`, as elsewhere in the crate;
// an unwind reaching this module's `extern "C"` functions aborts.
extern "C-unwind" {
    #[link_name = "_ZNSt7__cxx1118basic_stringstreamIcSt11char_traitsIcESaIcEEC1Ev"]
    fn stringstream_ctor(ss: *mut u8);
    #[link_name = "_ZStlsISt11char_traitsIcEERSt13basic_ostreamIcT_ES5_PKc"]
    fn insert_cstr(out: *mut u8, s: *const u8) -> *mut u8;
    #[link_name = "_ZStlsISt11char_traitsIcEERSt13basic_ostreamIcT_ES5_c"]
    fn insert_char(out: *mut u8, c: i32) -> *mut u8;
    #[link_name = "_ZNSo9_M_insertIlEERSoT_"]
    fn insert_long(out: *mut u8, v: i64) -> *mut u8;
    #[link_name = "_ZSt16__ostream_insertIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_PKS3_l"]
    fn ostream_insert(out: *mut u8, s: *const u8, n: isize) -> *mut u8;
    #[link_name = "_ZNSolsEPSt15basic_streambufIcSt11char_traitsIcEE"]
    fn insert_streambuf(out: *mut u8, sb: *mut u8) -> *mut u8;
    #[link_name = "_ZSt4cerr"]
    static mut STD_CERR: u8;
}

/// `extern "C" REALM_NORETURN REALM_NOINLINE` so the version shows up in a
/// crash report's stack trace.
#[no_mangle]
#[inline(never)]
#[cold]
pub extern "C" fn please_report_this_issue_in_github_realm_realm_core_v_14_14_0() -> ! {
    std::process::abort()
}

/// `REALM_TERMINATE(message)` in the C++ file `file`, which must end with a NUL.
#[cold]
pub(crate) fn terminate_at(message: &core::ffi::CStr, file: &'static str, line: i64) -> ! {
    assert!(file.ends_with('\0'));
    // SAFETY: both strings end with a NUL. There are no values.
    unsafe { terminate(message.as_ptr().cast(), file.as_ptr(), line, &mut [0, 0]) }
}

/// `REALM_NORETURN void terminate(const char* message, const char* file,
/// long line, std::initializer_list<Printable>&& values) noexcept`.
///
/// # Safety
/// `msg` and `file` must be C strings, and `values` an `initializer_list` of
/// constructed `Printable`s.
#[export_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
pub unsafe extern "C" fn terminate(msg: *const u8, file: *const u8, line: i64, values: *mut [usize; 2]) -> ! {
    // SAFETY: same contract.
    unsafe { terminate_with_info(msg, file, line, core::ptr::null(), values) }
}

/// `REALM_NORETURN void terminate_with_info(const char* message,
/// const char* file, long line, const char* interesting_names,
/// std::initializer_list<Printable>&& values) noexcept`.
///
/// # Safety
/// As for [`terminate`]. `names` must be null or a C string.
#[export_name = "_ZN5realm4util19terminate_with_infoEPKcS2_lS2_OSt16initializer_listINS0_9PrintableEE"]
pub unsafe extern "C" fn terminate_with_info(
    msg: *const u8,
    file: *const u8,
    line: i64,
    names: *const u8,
    values: *mut [usize; 2],
) -> ! {
    let mut ss = [0u64; STRINGSTREAM_WORDS];
    let ss: *mut u8 = ss.as_mut_ptr().cast();
    // SAFETY: `ss` has room for the stream, which is constructed first.
    let out = unsafe {
        stringstream_ctor(ss);
        ss.add(L::StdStringstream_ostream)
    };
    let write = |s: &[u8]| {
        // SAFETY: `out` is constructed.
        unsafe { ostream_insert(out, s.as_ptr(), s.len() as isize) };
    };

    // SAFETY: `out` is constructed, and the caller provides the strings and values.
    unsafe {
        insert_cstr(out, file);
        insert_char(out, i32::from(b':'));
        insert_long(out, line);
        write(b": [realm-core-14.14.0] ");
        insert_cstr(out, msg);
        if !names.is_null() {
            write(b" with ");
            insert_cstr(out, names);
            write(b" = ");
        }
        print_all(out, values, i32::from(!names.is_null()));
        insert_char(out, i32::from(b'\n'));
    }

    // terminate_internal(ss)
    // SAFETY: `out` is constructed.
    unsafe { backtrace::capture().print(out) };
    write(b"\n!!! IMPORTANT: Please report this at https://github.com/realm/realm-core/issues/new/choose");
    let cerr = &raw mut STD_CERR;
    // SAFETY: `cerr` is constructed when the process starts.
    unsafe { insert_streambuf(cerr, ss.add(L::StdStringstream_rdbuf)) };

    let mut name = StdStringObj::new();
    // SAFETY: `name` has room for the string, which stays in place.
    unsafe {
        std_string_from_bytes(name.ptr(), b"");
        name.constructed(std_string_dispose);
        if thread_get_name(name.ptr()) {
            let label = b"\nThread name: ";
            ostream_insert(cerr, label.as_ptr(), label.len() as isize);
            let name = s_bytes(name.ptr());
            ostream_insert(cerr, name.as_ptr(), name.len() as isize);
        }
    }
    name.destroy();
    please_report_this_issue_in_github_realm_realm_core_v_14_14_0()
}
