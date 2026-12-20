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

use crate::abi::layout as L;

const STRINGSTREAM_WORDS: usize = L::StdStringstream_SIZE / 8;
const BACKTRACE_WORDS: usize = L::UtilBacktrace_SIZE / 8;
const STRING_WORDS: usize = L::StdString_SIZE / 8;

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

extern "C" {
    #[link_name = "_ZN5realm4util9Printable9print_allERSoRKSt16initializer_listIS1_Eb"]
    fn print_all(out: *mut u8, values: *const [usize; 2], quote: bool);
    #[link_name = "_ZN5realm4util9Backtrace7captureEv"]
    fn backtrace_capture(ret: *mut u8);
    #[link_name = "_ZNK5realm4util9Backtrace5printERSo"]
    fn backtrace_print(bt: *const u8, out: *mut u8);
    #[link_name = "_ZN5realm4util9BacktraceD1Ev"]
    fn backtrace_dtor(bt: *mut u8);
    #[link_name = "_ZN5realm4util6Thread8get_nameERNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn thread_get_name(name: *mut u8) -> bool;
    #[link_name = "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEE10_M_disposeEv"]
    fn string_dispose(s: *mut u8);

    fn abort() -> !;
}

const _: () = assert!(L::StdString_ptr == 0 && L::StdString_len == 8 && L::StdString_local_buf == 16);

/// `extern "C" REALM_NORETURN REALM_NOINLINE` so the version shows up in a
/// crash report's stack trace.
#[no_mangle]
#[inline(never)]
#[cold]
pub extern "C" fn please_report_this_issue_in_github_realm_realm_core_v_14_14_0() -> ! {
    unsafe { abort() }
}

/// `REALM_NORETURN void terminate(const char* message, const char* file,
/// long line, std::initializer_list<Printable>&& values) noexcept`.
#[export_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
pub unsafe extern "C" fn terminate(msg: *const u8, file: *const u8, line: i64, values: *mut [usize; 2]) -> ! {
    terminate_with_info(msg, file, line, core::ptr::null(), values)
}

/// `REALM_NORETURN void terminate_with_info(const char* message,
/// const char* file, long line, const char* interesting_names,
/// std::initializer_list<Printable>&& values) noexcept`.
#[export_name = "_ZN5realm4util19terminate_with_infoEPKcS2_lS2_OSt16initializer_listINS0_9PrintableEE"]
pub unsafe extern "C" fn terminate_with_info(
    msg: *const u8,
    file: *const u8,
    line: i64,
    names: *const u8,
    values: *mut [usize; 2],
) -> ! {
    let mut ss = [0u64; STRINGSTREAM_WORDS];
    let ss = ss.as_mut_ptr() as *mut u8;
    stringstream_ctor(ss);
    let o = ss.add(L::StdStringstream_ostream);

    let r = insert_cstr(o, file);
    let r = insert_char(r, b':' as i32);
    let r = insert_long(r, line);
    let ver = b": [realm-core-14.14.0] ";
    ostream_insert(r, ver.as_ptr(), ver.len() as isize);
    insert_cstr(r, msg);
    if !names.is_null() {
        let with = b" with ";
        ostream_insert(o, with.as_ptr(), with.len() as isize);
        let r = insert_cstr(o, names);
        insert_cstr(r, c" = ".as_ptr() as *const u8);
    }
    print_all(o, values, !names.is_null());
    insert_char(o, b'\n' as i32);

    // terminate_internal(ss)
    let mut bt = [0u64; BACKTRACE_WORDS];
    let bt = bt.as_mut_ptr() as *mut u8;
    backtrace_capture(bt);
    backtrace_print(bt, o);
    backtrace_dtor(bt);
    insert_cstr(
        o,
        c"\n!!! IMPORTANT: Please report this at https://github.com/realm/realm-core/issues/new/choose".as_ptr()
            as *const u8,
    );
    let cerr = &raw mut STD_CERR;
    insert_streambuf(cerr, ss.add(L::StdStringstream_rdbuf));

    let mut name = [0u64; STRING_WORDS];
    let name = name.as_mut_ptr() as *mut u8;
    *(name.add(L::StdString_ptr) as *mut *mut u8) = name.add(L::StdString_local_buf);
    *(name.add(L::StdString_len) as *mut usize) = 0;
    *name.add(L::StdString_local_buf) = 0;
    if thread_get_name(name) {
        let label = b"\nThread name: ";
        ostream_insert(cerr, label.as_ptr(), label.len() as isize);
        let p = *(name.add(L::StdString_ptr) as *const *const u8);
        let n = *(name.add(L::StdString_len) as *const usize);
        ostream_insert(cerr, p, n as isize);
    }
    string_dispose(name);
    please_report_this_issue_in_github_realm_realm_core_v_14_14_0()
}
