//! Port of `upstream/src/realm/util/cli_args.cpp`: `CliArgumentParser`
//! (`add_argument`, `parse`), `CliArgument::as<std::string>` /
//! `as<int64_t>`, and the header-only `CliParseException` (vtable, RTTI,
//! destructors), whose only emitter is this object.
//!
//! Object layouts (Itanium ABI, from the header):
//! `CliFlag`: vptr, `bool m_found` @8, `string_view m_name` @16 (len, ptr),
//! `char m_short_name` @32; `CliArgument::m_value` @40. Virtual slots:
//! D1, D0, `assign(string_view)`, `expects_value()`.
//! `ParseResult` (sret): `program_name` @0, `vector<string_view>` @16.

#![allow(clashing_extern_declarations)]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, c_int, CStr};
use core::ptr::null_mut;

use crate::abi::layout as L;
use crate::abi::vtable::{address_point, Slot};
use crate::collection::vec_append;
use crate::cxx::{operator_delete, PendingException};
use crate::libstdcxx::{LocalVec, StdVec};
use crate::types::StringView;
use crate::unicode::std_string_from_bytes;

extern "C" {
    #[link_name = "__isoc23_strtol"]
    fn strtol(s: *const u8, end: *mut *const u8, base: c_int) -> i64;
    fn __errno_location() -> *mut c_int;
    #[link_name = "_ZNKSt13runtime_error4whatEv"]
    fn runtime_error_what();
    #[link_name = "_ZNSt13runtime_errorD2Ev"]
    fn runtime_error_d2(this: *mut u8);
    #[link_name = "_ZTISt13runtime_error"]
    static TYPEINFO_RUNTIME_ERROR: u8;
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
}
extern "C-unwind" {
    #[link_name = "_ZNSt13runtime_errorC2EPKc"]
    fn runtime_error_c2(this: *mut u8, what: *const u8);
    #[link_name = "_ZSt19__throw_logic_errorPKc"]
    fn throw_logic_error(what: *const u8) -> !;
}

const ERANGE: c_int = 34;

// ---------------------------------------------------------------------------
// CliParseException
// ---------------------------------------------------------------------------

#[export_name = "_ZTSN5realm4util17CliParseExceptionE"]
pub static TS_CLI_PARSE_EXCEPTION: [u8; 33] = *b"N5realm4util17CliParseExceptionE\0";

#[export_name = "_ZTIN5realm4util17CliParseExceptionE"]
pub static TI_CLI_PARSE_EXCEPTION: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_CLI_PARSE_EXCEPTION.as_ptr()),
    Slot(&raw const TYPEINFO_RUNTIME_ERROR),
];

/// offset-to-top, typeinfo, D1, D0, `what` (inherited).
#[export_name = "_ZTVN5realm4util17CliParseExceptionE"]
pub static VTABLE_CLI_PARSE_EXCEPTION: [Slot; 5] = [
    Slot(core::ptr::null()),
    Slot(TI_CLI_PARSE_EXCEPTION.as_ptr().cast()),
    Slot(cli_parse_exception_d1 as *const u8),
    Slot(cli_parse_exception_d0 as *const u8),
    Slot(runtime_error_what as *const u8),
];

/// The base object destructor.
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm4util17CliParseExceptionD2Ev"]
pub unsafe extern "C" fn cli_parse_exception_d2(this: *mut u8) {
    // SAFETY: same contract. The class adds nothing to `std::runtime_error`.
    unsafe { runtime_error_d2(this) }
}

/// The complete object destructor, which is the same.
///
/// # Safety
/// As for [`cli_parse_exception_d2`].
#[export_name = "_ZN5realm4util17CliParseExceptionD1Ev"]
pub unsafe extern "C" fn cli_parse_exception_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { cli_parse_exception_d2(this) }
}

/// The deleting destructor.
///
/// # Safety
/// As for [`cli_parse_exception_d2`], and `this` must come from `operator new`.
#[export_name = "_ZN5realm4util17CliParseExceptionD0Ev"]
pub unsafe extern "C" fn cli_parse_exception_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        cli_parse_exception_d2(this);
        operator_delete(this, L::StdRuntimeError_SIZE);
    }
}

/// `throw CliParseException(message)`.
#[cold]
fn throw_cli_parse_exception(message: &'static CStr) -> ! {
    // SAFETY: the storage has the size of the exception that is built in it: a
    // `std::runtime_error` with the vptr of the derived class. The typeinfo and
    // destructor are those of its class.
    unsafe {
        let e = PendingException::new(L::StdRuntimeError_SIZE);
        runtime_error_c2(e.ptr(), message.as_ptr().cast()); // Throws
        e.ptr().cast::<*const u8>().write(address_point(&VTABLE_CLI_PARSE_EXCEPTION));
        e.throw(TI_CLI_PARSE_EXCEPTION.as_ptr().cast(), cli_parse_exception_d1)
    }
}

// ---------------------------------------------------------------------------
// CliArgumentParser
// ---------------------------------------------------------------------------

/// The virtual functions of a `CliFlag`.
#[repr(C)]
struct CliFlagMethods {
    destructors: [*const u8; 2],
    assign: unsafe extern "C-unwind" fn(*mut CliFlag, StringView),
    expects_value: unsafe extern "C-unwind" fn(*mut CliFlag) -> bool,
}

/// A C++ `CliFlag`.
#[repr(C)]
pub struct CliFlag {
    methods: *const CliFlagMethods,
    found: bool,
    name: StringView,
    short_name: u8,
}

/// A C++ `CliArgument`.
#[repr(C)]
pub struct CliArgument {
    flag: CliFlag,
    value: StringView,
}

/// A C++ `CliArgumentParser`.
#[repr(C)]
pub struct CliArgumentParser {
    flags: StdVec<*mut CliFlag>,
}

/// A C++ `CliArgumentParser::ParseResult`.
#[repr(C)]
pub struct ParseResult {
    program_name: StringView,
    unmatched_arguments: StdVec<StringView>,
}

const _: () = {
    use core::mem::offset_of;
    assert!(size_of::<CliFlagMethods>() == 32 && size_of::<CliFlag>() == 40);
    assert!(size_of::<CliArgument>() == 56 && size_of::<CliArgumentParser>() == L::StdVector_SIZE);
    assert!(size_of::<ParseResult>() == 40);
    assert!(offset_of!(CliFlag, found) == 8 && offset_of!(CliFlag, name) == 16);
    assert!(offset_of!(CliFlag, short_name) == 32 && offset_of!(CliArgument, value) == 40);
    assert!(offset_of!(ParseResult, unmatched_arguments) == 16);
};

/// `void CliArgumentParser::add_argument(CliFlag*)`: `m_flags.push_back`.
///
/// # Safety
/// `flag` must be constructed while the parser is used.
#[export_name = "_ZN5realm4util17CliArgumentParser12add_argumentEPNS0_7CliFlagE"]
pub unsafe extern "C-unwind" fn add_argument(this: &mut CliArgumentParser, flag: *mut CliFlag) {
    // SAFETY: the vector's elements are pointers, and `vec_append` copies one.
    unsafe { vec_append((&raw mut this.flags).cast(), size_of::<*mut CliFlag>(), (&raw const flag).cast()) };
}

/// Whether `arg` is `--name`, `--name=value` or `-n`. As upstream, the name only has to
/// be a prefix.
fn matches(arg: &[u8], name: &[u8], short_name: u8) -> bool {
    match arg {
        [b'-', b'-', rest @ ..] if rest.starts_with(name) => true,
        [b'-', c] => *c == short_name,
        _ => false,
    }
}

/// # Safety
/// `s` must be a C string that outlives `'a`.
unsafe fn c_str<'a>(s: *const c_char) -> &'a [u8] {
    // SAFETY: same contract.
    unsafe { CStr::from_ptr(s) }.to_bytes()
}

fn view(s: &[u8]) -> StringView {
    StringView { len: s.len(), data: s.as_ptr() }
}

/// `ParseResult CliArgumentParser::parse(int argc, const char** argv)` (sret).
///
/// # Safety
/// `ret` must be writable, the flags constructed, and `argv` an array of `argc` C
/// strings, at least one. The result and the arguments point into them.
#[export_name = "_ZN5realm4util17CliArgumentParser5parseEiPPKc"]
pub unsafe extern "C-unwind" fn parse(
    ret: *mut ParseResult,
    this: &CliArgumentParser,
    argc: c_int,
    argv: *const *const c_char,
) -> *mut ParseResult {
    // SAFETY: same contract.
    let argv = unsafe { core::slice::from_raw_parts(argv, argc.max(1) as usize) };
    // SAFETY: same contract.
    let mut args = argv.iter().map(|&s| unsafe { c_str(s) });
    let program_name = view(args.next().unwrap_or_default());
    let mut unmatched = LocalVec::new();
    while let Some(arg) = args.next() {
        // SAFETY: same contract.
        let is_match = |flag: &*mut CliFlag| unsafe { matches(arg, (**flag).name.as_bytes(), (**flag).short_name) };
        let Some(flag) = this.flags.as_slice().iter().copied().find(is_match) else {
            unmatched.push(view(arg)); // Throws
            continue;
        };
        // SAFETY: the flag is constructed, so it has the functions of its class.
        let CliFlagMethods { assign, expects_value, .. } = unsafe { &*(*flag).methods };
        // SAFETY: as above.
        let value = if !unsafe { expects_value(flag) } {
            StringView { len: 0, data: core::ptr::null() }
        } else if let Some(pos) = arg.iter().position(|&c| c == b'=') {
            view(&arg[pos + 1..])
        } else {
            match args.next() {
                Some(value) => view(value),
                None => throw_cli_parse_exception(c"not enough arguments to parse argument with value"),
            }
        };
        // SAFETY: as above.
        unsafe { assign(flag, value) }; // Throws
    }
    // SAFETY: same contract.
    unsafe { ret.write(ParseResult { program_name, unmatched_arguments: unmatched.into_inner() }) };
    ret
}

// ---------------------------------------------------------------------------
// CliArgument::as<T>
// ---------------------------------------------------------------------------

/// `std::string CliArgument::as<std::string>() const` (sret).
///
/// # Safety
/// `ret` must be writable for a `std::string`, and the value readable.
#[export_name = "_ZNK5realm4util11CliArgument2asINSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEEET_v"]
pub unsafe extern "C-unwind" fn as_string(ret: *mut u8, this: &CliArgument) -> *mut u8 {
    // SAFETY: same contract.
    unsafe {
        if this.value.data.is_null() && this.value.len != 0 {
            throw_logic_error(c"basic_string: construction from null is not valid".as_ptr().cast());
        }
        std_string_from_bytes(ret, this.value.as_bytes()); // Throws
    }
    ret
}

/// `int64_t CliArgument::as<int64_t>() const`
///
/// # Safety
/// The value must be a C string.
#[export_name = "_ZNK5realm4util11CliArgument2asIlEET_v"]
pub unsafe extern "C-unwind" fn as_int64(this: &CliArgument) -> i64 {
    // SAFETY: same contract.
    let (value, errno) = unsafe { (strtol(this.value.data, null_mut(), 10), *__errno_location()) };
    if errno == ERANGE {
        throw_cli_parse_exception(c"parsing integer argument produced an integer out-of-range");
    }
    if value == 0 && this.value.len != 0 {
        throw_cli_parse_exception(c"integer argument parsed to zero, but argument was more than 1 character");
    }
    value
}
