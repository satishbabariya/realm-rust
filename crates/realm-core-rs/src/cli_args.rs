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
//! Vector growth mirrors libstdc++ `_M_realloc_append` (collection::vec_append).

#![allow(clashing_extern_declarations)]

use crate::abi::layout as L;
use crate::collection::vec_append;
use crate::cxx::PendingException;

const SV: usize = 16;
const FLAG_FOUND: usize = 8;
const FLAG_NAME: usize = 16;
const FLAG_SHORT: usize = 32;
const ARG_VALUE: usize = 40;
const SLOT_ASSIGN: usize = 2;
const SLOT_EXPECTS_VALUE: usize = 3;

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}
const _: () = assert!(core::mem::size_of::<Slot>() == 8);

/// `std::string_view` as passed in two registers (len, ptr).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StringView {
    len: usize,
    ptr: *const u8,
}
const _: () = assert!(core::mem::size_of::<StringView>() == SV);

extern "C" {
    fn strlen(s: *const u8) -> usize;
    fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32;
    fn memchr(s: *const u8, c: i32, n: usize) -> *const u8;
    #[link_name = "__isoc23_strtol"]
    fn strtol(s: *const u8, end: *mut *const u8, base: i32) -> i64;
    fn __errno_location() -> *mut i32;
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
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

#[inline]
unsafe fn fld<T>(p: *const u8, off: usize) -> *mut T {
    p.add(off) as *mut T
}
#[inline]
unsafe fn vslot(obj: *const u8, slot: usize) -> *const u8 {
    let vt = *(obj as *const *const *const u8);
    *vt.add(slot)
}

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

/// D2 / D1: reset the vptr, then `~runtime_error`.
#[export_name = "_ZN5realm4util17CliParseExceptionD2Ev"]
pub unsafe extern "C" fn cli_parse_exception_d2(this: *mut u8) {
    *(this as *mut *const u8) = (&raw const VTABLE_CLI_PARSE_EXCEPTION).cast::<u8>().wrapping_add(16);
    runtime_error_d2(this);
}
#[export_name = "_ZN5realm4util17CliParseExceptionD1Ev"]
pub unsafe extern "C" fn cli_parse_exception_d1(this: *mut u8) {
    cli_parse_exception_d2(this)
}
/// D0: D1, then `operator delete(this, 16)`.
#[export_name = "_ZN5realm4util17CliParseExceptionD0Ev"]
pub unsafe extern "C" fn cli_parse_exception_d0(this: *mut u8) {
    cli_parse_exception_d1(this);
    operator_delete(this, L::StdRuntimeError_SIZE);
}

/// `throw CliParseException(msg)`: the inherited `runtime_error(const char*)`
/// constructor, then the derived vptr.
#[cold]
unsafe fn throw_cli_parse_exception(msg: &'static [u8]) -> ! {
    let pe = PendingException::new(L::StdRuntimeError_SIZE);
    let e = pe.ptr();
    runtime_error_c2(e, msg.as_ptr());
    *(e as *mut *const u8) = (&raw const VTABLE_CLI_PARSE_EXCEPTION).cast::<u8>().wrapping_add(16);
    pe.throw(TI_CLI_PARSE_EXCEPTION.as_ptr().cast(), cli_parse_exception_d1)
}

// ---------------------------------------------------------------------------
// CliArgumentParser
// ---------------------------------------------------------------------------

/// `void CliArgumentParser::add_argument(CliFlag*)`: `m_flags.push_back`.
#[export_name = "_ZN5realm4util17CliArgumentParser12add_argumentEPNS0_7CliFlagE"]
pub unsafe extern "C-unwind" fn add_argument(this: *mut u8, flag: *mut u8) {
    vec_append(this, 8, (&flag as *const *mut u8).cast());
}

/// Destroys the result's vector if `parse` unwinds.
struct ResultGuard(*mut u8);
impl Drop for ResultGuard {
    fn drop(&mut self) {
        unsafe {
            let v = self.0.add(SV);
            let b = *fld::<*mut u8>(v, L::StdVector_start);
            if !b.is_null() {
                let cap = *fld::<*mut u8>(v, L::StdVector_end_of_storage);
                operator_delete(b, cap as usize - b as usize);
            }
        }
    }
}

/// The `find_if` predicate.
unsafe fn matches(cur: StringView, flag: *const u8) -> bool {
    if cur.len < 2 || *cur.ptr != b'-' {
        return false;
    }
    let name = *fld::<StringView>(flag, FLAG_NAME);
    if *cur.ptr.add(1) == b'-' && cur.len >= name.len.wrapping_add(2) {
        // cur_arg.substr(2, name.size()) == name
        let n = name.len.min(cur.len - 2);
        if n == name.len && (n == 0 || memcmp(cur.ptr.add(2), name.ptr, n) == 0) {
            return true;
        }
    }
    if *cur.ptr.add(1) == *fld::<u8>(flag, FLAG_SHORT) && cur.len == 2 {
        return true;
    }
    false
}

#[inline]
unsafe fn call_assign(flag: *mut u8, v: StringView) {
    let f: unsafe extern "C-unwind" fn(*mut u8, usize, *const u8) =
        core::mem::transmute(vslot(flag, SLOT_ASSIGN));
    f(flag, v.len, v.ptr)
}

/// `ParseResult CliArgumentParser::parse(int argc, const char** argv)` (sret).
#[export_name = "_ZN5realm4util17CliArgumentParser5parseEiPPKc"]
pub unsafe extern "C-unwind" fn parse(ret: *mut u8, this: *mut u8, argc: i32, argv: *const *const u8) -> *mut u8 {
    core::ptr::write_bytes(ret, 0, SV + L::StdVector_SIZE);
    let guard = ResultGuard(ret);
    let a0 = *argv;
    *fld::<StringView>(ret, 0) = StringView { len: strlen(a0), ptr: a0 };
    let fb = *fld::<*const *mut u8>(this, L::StdVector_start);
    let fe = *fld::<*const *mut u8>(this, L::StdVector_finish);
    let mut i = 1;
    while i < argc {
        let p = *argv.add(i as usize);
        let cur = StringView { len: strlen(p), ptr: p };
        let mut it = fb;
        while it != fe && !matches(cur, *it) {
            it = it.add(1);
        }
        if it == fe {
            vec_append(ret.add(SV), SV, (&cur as *const StringView).cast());
            i += 1;
            continue;
        }
        let holder = *it;
        let ev: unsafe extern "C-unwind" fn(*mut u8) -> bool =
            core::mem::transmute(vslot(holder, SLOT_EXPECTS_VALUE));
        if !ev(holder) {
            call_assign(holder, StringView { len: 0, ptr: core::ptr::null() });
            i += 1;
            continue;
        }
        let eq = if cur.len == 0 { core::ptr::null() } else { memchr(cur.ptr, b'=' as i32, cur.len) };
        if !eq.is_null() {
            let pos = eq as usize - cur.ptr as usize;
            call_assign(holder, StringView { len: cur.len - (pos + 1), ptr: cur.ptr.add(pos + 1) });
        } else {
            i += 1;
            if i == argc {
                throw_cli_parse_exception(b"not enough arguments to parse argument with value\0");
            }
            let q = *argv.add(i as usize);
            call_assign(holder, StringView { len: strlen(q), ptr: q });
        }
        i += 1;
    }
    core::mem::forget(guard);
    ret
}

// ---------------------------------------------------------------------------
// CliArgument::as<T>
// ---------------------------------------------------------------------------

/// `std::string CliArgument::as<std::string>() const` (sret).
#[export_name = "_ZNK5realm4util11CliArgument2asINSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEEET_v"]
pub unsafe extern "C-unwind" fn as_string(ret: *mut u8, this: *const u8) -> *mut u8 {
    let v = *fld::<StringView>(this, ARG_VALUE);
    if v.ptr.is_null() && v.len != 0 {
        throw_logic_error(b"basic_string: construction from null is not valid\0".as_ptr());
    }
    let bytes = if v.len == 0 { &[][..] } else { core::slice::from_raw_parts(v.ptr, v.len) };
    crate::unicode::std_string_from_bytes(ret, bytes);
    ret
}

/// `int64_t CliArgument::as<int64_t>() const`
#[export_name = "_ZNK5realm4util11CliArgument2asIlEET_v"]
pub unsafe extern "C-unwind" fn as_int64(this: *const u8) -> i64 {
    let v = *fld::<StringView>(this, ARG_VALUE);
    let val = strtol(v.ptr, core::ptr::null_mut(), 10);
    if *__errno_location() == 34 {
        throw_cli_parse_exception(b"parsing integer argument produced an integer out-of-range\0");
    }
    if val == 0 && v.len != 0 {
        throw_cli_parse_exception(b"integer argument parsed to zero, but argument was more than 1 character\0");
    }
    val
}

const _: () = assert!(FLAG_FOUND == 8);
