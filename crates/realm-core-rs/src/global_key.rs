//! Port of `upstream/src/realm/global_key.cpp`: `operator<<` / `operator>>`
//! for `GlobalKey`, `GlobalKey::to_string`, `GlobalKey::from_string` and
//! `GlobalKey::GlobalKey(Mixed)`.
//!
//! `GlobalKey` is `{ uint64_t m_lo; uint64_t m_hi; }`; the default value is
//! `{-1, -1}`.
//!
//! `operator<<` writes `'{' << setw(4) << right << setfill('0') << hex << hi
//! << '-' << ... << lo << '}' << setfill(' ') << setw(0)`. GCC inlines the
//! manipulators, so they are mirrored on the stream's fields: `width` is
//! `ios_base::_M_width`, `right` / `hex` replace the adjustfield / basefield
//! bits of `_M_flags`, and `fill(c)` first runs `widen(' ')` when the
//! stream's fill has never been initialised (`_M_fill_init`), which may call
//! `ctype<char>::_M_widen_init` and a user-overridden `do_widen`, and throws
//! `bad_cast` without a ctype facet. The chars go through
//! `operator<<(ostream&, char)` and the numbers through
//! `_M_insert<unsigned long>`.
//!
//! `operator>>` reads up to and including `'}'` into a `std::string` under
//! an `istream::sentry`, then `from_string`; on `InvalidArgument` it stores
//! the default key and sets failbit. The Rust runs the same body under
//! `cxx::try_catch_invalid_argument`, so `from_string` really throws (as
//! its allocations show) and an `InvalidArgument` rethrown by the stream is
//! handled too; any other exception (`bad_alloc`, a stream's
//! `ios_base::failure`) propagates as in the C++.

use crate::abi::layout as L;
use crate::cxx::{CxxObj, StdStringObj};

const OSTRINGSTREAM_WORDS: usize = L::StdOstringstream_SIZE / 8;

extern "C" {
    fn isxdigit(c: i32) -> i32;
    fn __isoc23_strtoull(s: *const u8, end: *mut *mut u8, base: i32) -> u64;
    #[link_name = "_ZTIN5realm15InvalidArgumentE"]
    static TYPEINFO_INVALID_ARGUMENT: u8;
    #[link_name = "_ZN5realm15InvalidArgumentD1Ev"]
    fn invalid_argument_dtor(this: *mut u8);
}

extern "C-unwind" {
    // Throws util::runtime_error when a digest step fails.
    #[link_name = "_ZN5realm4util4sha1EPKcmPh"]
    fn sha1(input: *const u8, n: usize, out: *mut u8);
    #[link_name = "_ZStlsISt11char_traitsIcEERSt13basic_ostreamIcT_ES5_c"]
    fn insert_char(out: *mut u8, c: i32) -> *mut u8;
    #[link_name = "_ZNSo9_M_insertImEERSoT_"]
    fn insert_ulong(out: *mut u8, v: u64) -> *mut u8;
    #[link_name = "_ZNKSt5ctypeIcE13_M_widen_initEv"]
    fn ctype_widen_init(ct: *const u8);
    #[link_name = "_ZSt16__throw_bad_castv"]
    fn throw_bad_cast() -> !;
    #[link_name = "_ZNSi6sentryC1ERSib"]
    fn istream_sentry_c1(sentry: *mut u8, is: *mut u8, noskipws: bool);
    #[link_name = "_ZNSi3getERc"]
    fn istream_get(is: *mut u8, c: *mut u8) -> *mut u8;
    #[link_name = "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEE9push_backEc"]
    fn string_push_back(s: *mut u8, c: i32);
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE5clearESt12_Ios_Iostate"]
    fn ios_clear(ios: *mut u8, state: i32);
    #[link_name = "_ZNSt7__cxx1119basic_ostringstreamIcSt11char_traitsIcESaIcEEC1Ev"]
    fn ostringstream_ctor(this: *mut u8);
    #[link_name = "_ZNSt7__cxx1119basic_ostringstreamIcSt11char_traitsIcESaIcEED1Ev"]
    fn ostringstream_dtor(this: *mut u8);
    #[link_name = "_ZNKSt7__cxx1119basic_ostringstreamIcSt11char_traitsIcESaIcEE3strEv"]
    fn ostringstream_str(ret: *mut u8, this: *const u8);
    #[link_name = "_ZN5realm15InvalidArgumentC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
    fn invalid_argument_ctor(this: *mut u8, code: i32, len: usize, ptr: *const u8);
}

const _: () = assert!(
    L::GlobalKey_SIZE == 16
        && L::GlobalKey_m_lo == 0
        && L::GlobalKey_m_hi == 8
        && L::IosBase_vs_BasicIos == 0
        && L::Mixed_SIZE == 24
        && L::Mixed_m_type == 0
        && L::Mixed_string_val == 8
        && L::ObjectId_SIZE == 12
        && L::UUID_SIZE == 16
);

/// `GlobalKey` as returned in RAX (lo) / RDX (hi).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GlobalKey {
    lo: u64,
    hi: u64,
}

/// `Mixed`, passed by value in memory (24 bytes, trivially copyable).
#[repr(C)]
pub struct MixedArg {
    m_type: i32,
    _pad: i32,
    a: u64,
    b: u64,
}


// `&std::ctype<char>::do_widen`, for the devirtualisation checks GCC inlines
// into `widen()`. The symbol is weak (an inline virtual) and the first
// librealm.a member emitting it used to be chunked_binary.o; a plain Rust
// reference would extract that member (now ported) from the archive. A
// weak undefined reference never extracts anything and still binds to the
// copy the linked C++ objects emit (or libstdc++'s).
core::arch::global_asm!(
    ".pushsection .data.rel.ro.realm_rs_do_widen_addr,\"aw\",@progbits",
    ".p2align 3",
    ".globl realm_rs_do_widen_addr",
    ".hidden realm_rs_do_widen_addr",
    "realm_rs_do_widen_addr:",
    ".quad _ZNKSt5ctypeIcE8do_widenEc",
    ".weak _ZNKSt5ctypeIcE8do_widenEc",
    ".popsection",
);
extern "C" {
    static realm_rs_do_widen_addr: *const ();
}
/// The address of `std::ctype<char>::do_widen` (see above).
pub(crate) fn do_widen_addr() -> *const () {
    unsafe { realm_rs_do_widen_addr }
}

// --- stream helpers ----------------------------------------------------------

#[inline(always)]
pub(crate) unsafe fn ios_of(os: *mut u8) -> *mut u8 {
    let vptr = *(os as *const *const isize);
    os.offset(*vptr.offset(-3))
}

pub(crate) unsafe fn set_width(os: *mut u8, w: i64) {
    *(ios_of(os).add(L::IosBase_M_width) as *mut i64) = w;
}

pub(crate) unsafe fn set_flags_field(os: *mut u8, mask: u32, value: u32) {
    let f = ios_of(os).add(L::IosBase_M_flags) as *mut u32;
    *f = (*f & !mask) | value;
}

/// `basic_ios::fill(char)`, inlined: the first call initialises the fill
/// with `widen(' ')`.
pub(crate) unsafe fn set_fill(os: *mut u8, c: u8) {
    let ios = ios_of(os);
    if *ios.add(L::BasicIos_M_fill_init) == 0 {
        let ct = *(ios.add(L::BasicIos_M_ctype) as *const *const u8);
        if ct.is_null() {
            throw_bad_cast();
        }
        if *ct.add(L::CtypeChar_M_widen_ok) == 0 {
            ctype_widen_init(ct);
            let vt = *(ct as *const *const u8);
            let f = *(vt.add(L::CtypeChar_do_widen_VOFF) as *const unsafe extern "C-unwind" fn(*const u8, i32) -> i8);
            if f as *const () != do_widen_addr() {
                f(ct, b' ' as i32);
            }
        }
        *ios.add(L::BasicIos_M_fill_init) = 1;
    }
    *ios.add(L::BasicIos_M_fill) = c;
}

/// `setw(4) << right << setfill('0') << hex << v`.
unsafe fn insert_hex4(os: *mut u8, v: u64) -> *mut u8 {
    set_width(os, 4);
    set_flags_field(os, L::IosFmt_adjustfield, L::IosFmt_right);
    set_fill(os, b'0');
    set_flags_field(os, L::IosFmt_basefield, L::IosFmt_hex);
    insert_ulong(os, v)
}

// --- the unit ------------------------------------------------------------------

/// `std::ostream& operator<<(std::ostream&, const GlobalKey&)`.
#[export_name = "_ZN5realmlsERSoRKNS_9GlobalKeyE"]
pub unsafe extern "C-unwind" fn global_key_insert(os: *mut u8, key: *const GlobalKey) -> *mut u8 {
    let os = insert_char(os, b'{' as i32);
    let os = insert_hex4(os, (*key).hi);
    let os = insert_char(os, b'-' as i32);
    let os = insert_hex4(os, (*key).lo);
    let os = insert_char(os, b'}' as i32);
    set_fill(os, b' ');
    set_width(os, 0);
    os
}

/// `std::string GlobalKey::to_string() const` (sret).
#[export_name = "_ZNK5realm9GlobalKey9to_stringB5cxx11Ev"]
pub unsafe extern "C-unwind" fn global_key_to_string(ret: *mut u8, this: *const GlobalKey) -> *mut u8 {
    let mut ss = CxxObj::<OSTRINGSTREAM_WORDS>::new();
    ostringstream_ctor(ss.ptr());
    ss.constructed(|p| unsafe { ostringstream_dtor(p) });
    global_key_insert(ss.ptr().add(L::StdOstringstream_ostream), this);
    ostringstream_str(ret, ss.ptr());
    crate::to_string::release_ostringstream_buf(ss.ptr());
    ss.destroy();
    ret
}

/// The checks of `from_string`, without the throw.
unsafe fn parse(data: *const u8, size: usize) -> Option<GlobalKey> {
    if size < 5 {
        return None;
    }
    let s = core::slice::from_raw_parts(data, size);
    if s[0] != b'{' || s[size - 1] != b'}' {
        return None;
    }
    let dash_index = s.iter().position(|&c| c == b'-')?;
    let hi_len = dash_index.wrapping_sub(1);
    let lo_len = size.wrapping_sub(dash_index).wrapping_sub(2);
    if hi_len == 0 || hi_len > 16 || lo_len == 0 || lo_len > 16 {
        return None;
    }
    let hi = &s[1..1 + hi_len];
    let lo = &s[dash_index + 1..dash_index + 1 + lo_len];
    if !hi.iter().all(|&c| isxdigit(c as i32) != 0) || !lo.iter().all(|&c| isxdigit(c as i32) != 0) {
        return None;
    }
    let h = __isoc23_strtoull(hi.as_ptr(), core::ptr::null_mut(), 16);
    let l = __isoc23_strtoull(lo.as_ptr(), core::ptr::null_mut(), 16);
    Some(GlobalKey { lo: l, hi: h })
}

#[cold]
unsafe fn throw_invalid_object_id() -> ! {
    let pe = crate::cxx::PendingException::new(L::InvalidArgument_SIZE);
    let msg = b"Invalid object ID.";
    invalid_argument_ctor(pe.ptr(), L::ErrorCodes_InvalidArgument, msg.len(), msg.as_ptr());
    pe.throw(&raw const TYPEINFO_INVALID_ARGUMENT, invalid_argument_dtor)
}

/// `static GlobalKey GlobalKey::from_string(StringData)`.
#[export_name = "_ZN5realm9GlobalKey11from_stringENS_10StringDataE"]
pub unsafe extern "C-unwind" fn global_key_from_string(data: *const u8, size: usize) -> GlobalKey {
    match parse(data, size) {
        Some(k) => k,
        None => throw_invalid_object_id(),
    }
}

/// `std::istream& operator>>(std::istream&, GlobalKey&)`.
///
/// The C++ `try` encloses the sentry, the reads and `from_string`, and
/// catches `InvalidArgument` only: from `from_string`, or rethrown by the
/// stream when its buffer throws one and `exceptions()` includes badbit.
/// Unwinding destroys the local string before the handler runs.
#[export_name = "_ZN5realmrsERSiRNS_9GlobalKeyE"]
pub unsafe extern "C-unwind" fn global_key_extract(is: *mut u8, key: *mut GlobalKey) -> *mut u8 {
    let caught = crate::cxx::try_catch_invalid_argument(|| {
        let mut sentry = [0u8; 8];
        istream_sentry_c1(sentry.as_mut_ptr(), is, false);
        if sentry[0] != 0 {
            let mut s = StdStringObj::new();
            let sp = s.ptr();
            *(sp.add(L::StdString_ptr) as *mut *mut u8) = sp.add(L::StdString_local_buf);
            *(sp.add(L::StdString_len) as *mut usize) = 0;
            *sp.add(L::StdString_local_buf) = 0;
            s.constructed(|p| unsafe { crate::unicode::std_string_dispose(p) });
            let mut ch: u8 = 0;
            istream_get(is, &mut ch);
            let state = |is: *mut u8| *(ios_of(is).add(L::IosBase_M_streambuf_state) as *const i32);
            while state(is) & (L::IosState_failbit | L::IosState_badbit) == 0 {
                string_push_back(sp, ch as i8 as i32);
                if ch == b'}' {
                    break;
                }
                istream_get(is, &mut ch);
            }
            let p = *(sp.add(L::StdString_ptr) as *const *const u8);
            let n = *(sp.add(L::StdString_len) as *const usize);
            *key = global_key_from_string(p, n);
            s.destroy();
        }
    });
    if caught {
        *key = GlobalKey { lo: u64::MAX, hi: u64::MAX };
        let ios = ios_of(is);
        let st = *(ios.add(L::IosBase_M_streambuf_state) as *const i32);
        ios_clear(ios, st | L::IosState_failbit);
    }
    is
}

/// `GlobalKey::GlobalKey(Mixed pk)` (C1 / C2).
#[export_name = "_ZN5realm9GlobalKeyC2ENS_5MixedE"]
pub unsafe extern "C-unwind" fn global_key_from_mixed_c2(this: *mut GlobalKey, pk: MixedArg) {
    global_key_from_mixed(this, &pk)
}
#[export_name = "_ZN5realm9GlobalKeyC1ENS_5MixedE"]
pub unsafe extern "C-unwind" fn global_key_from_mixed_c1(this: *mut GlobalKey, pk: MixedArg) {
    global_key_from_mixed(this, &pk)
}

const TYPE_INT: i32 = 0;
const TYPE_STRING: i32 = 2;
const TYPE_OBJECT_ID: i32 = 15;
const TYPE_UUID: i32 = 17;

unsafe fn global_key_from_mixed(this: *mut GlobalKey, pk: &MixedArg) {
    if pk.m_type == 0 {
        *this = GlobalKey { lo: 0, hi: 1 };
        return;
    }
    let mut outp = [0u8; 20];
    match pk.m_type - 1 {
        TYPE_STRING => {
            sha1(pk.a as *const u8, pk.b as usize, outp.as_mut_ptr());
            *this = GlobalKey {
                lo: u64::from_le_bytes(outp[0..8].try_into().unwrap()),
                hi: u64::from_le_bytes(outp[8..16].try_into().unwrap()),
            };
        }
        TYPE_OBJECT_ID => {
            let mut inp = [0u8; 12];
            inp[0..8].copy_from_slice(&pk.a.to_le_bytes());
            inp[8..12].copy_from_slice(&(pk.b as u32).to_le_bytes());
            sha1(inp.as_ptr(), 12, outp.as_mut_ptr());
            *this = GlobalKey {
                lo: u64::from_le_bytes(outp[0..8].try_into().unwrap()),
                hi: u64::from_le_bytes(outp[8..16].try_into().unwrap()),
            };
        }
        TYPE_INT => *this = GlobalKey { lo: pk.a, hi: 0 },
        TYPE_UUID => *this = GlobalKey { lo: pk.b, hi: pk.a },
        _ => *this = GlobalKey { lo: u64::MAX, hi: u64::MAX },
    }
}
