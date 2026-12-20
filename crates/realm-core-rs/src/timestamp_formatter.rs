//! Port of `upstream/src/realm/util/timestamp_formatter.cpp`:
//! `TimestampFormatter(Config)` (C1 = C2), `format(time_t, long)` and
//! `make_format_segments(const Config&)`.
//!
//! Layout (448 bytes): `bool m_utc_time` @0, `Precision m_precision` @4,
//! `pair<string, const char*> m_format_segments` @8, `char m_buffer[64]` @48,
//! `MemoryOutputStream m_out` @112. `m_out` is an `std::ostream` whose
//! `MemoryOutputStreambuf m_streambuf` member sits right after the ostream
//! vptr (@120, 64 bytes) and whose virtual `basic_ios` base follows (@184).
//!
//! The constructor builds `m_out` in place exactly as GCC inlines
//! `MemoryOutputStream()`: `ios_base()` on the virtual base, the basic_ios
//! fields zeroed, the construction vtable (ostream-in-MemoryOutputStream)
//! installed, `basic_ios::init(&m_streambuf)`, the final vtables, the
//! streambuf constructed (null pointers, `locale()`), then
//! `imbue(locale::classic())` and `fill('0')`. The vtables, VTT and
//! construction vtable are weak and first emitted by group.o (always linked),
//! so they are referenced, not defined, here.
//!
//! `format` mirrors the inlined `util::put_time` (getloc copy, `use_facet`
//! fast path for the standard `time_put<char>`, locale released, `strlen`,
//! `widen(' ')`, `time_put::put`), the `'.' << setw(n) << value` fraction and
//! the `!m_out` check that throws `std::runtime_error`.

#![allow(clashing_extern_declarations)]

use crate::abi::layout as L;
use crate::cxx::PendingException;

const M_UTC_TIME: usize = 0;
const M_PRECISION: usize = 4;
const M_SEGMENTS: usize = 8;
const M_SEGMENTS_SECOND: usize = M_SEGMENTS + L::StdString_SIZE;
const M_BUFFER: usize = 48;
const M_BUFFER_LEN: usize = 64;
const M_OUT: usize = M_BUFFER + M_BUFFER_LEN;
const M_STREAMBUF: usize = M_OUT + 8;
const M_IOS: usize = M_STREAMBUF + L::MemoryOutputStreambuf_SIZE;

// libstdc++ basic_ios fields after ios_base.
const IOS_TIE: usize = L::StdIosBase_SIZE;
const IOS_STREAMBUF: usize = L::StdIosBase_SIZE + 16;
// ios_base::_M_ios_locale (the locale getloc() copies).
const IOS_LOCALE: usize = 208;
// basic_streambuf: vptr, eback, gptr, egptr, pbase, pptr, epptr, locale.
const SB_PBASE: usize = 32;
const SB_PPTR: usize = 40;
const SB_EPPTR: usize = 48;
const SB_LOCALE: usize = 56;
// locale::_Impl: refcount, _M_facets, _M_facets_size.
const LOCALE_IMPL_FACETS: usize = 8;
const LOCALE_IMPL_FACETS_SIZE: usize = 16;

const _: () = assert!(
    L::TimestampFormatter_SIZE == M_IOS + L::StdBasicIos_SIZE
        && L::MemoryOutputStream_SIZE == 8 + L::MemoryOutputStreambuf_SIZE + L::StdBasicIos_SIZE
        && L::TimestampFormatterConfig_SIZE == 16
        && L::BasicIos_M_fill == L::StdIosBase_SIZE + 8
        && L::BasicIos_M_fill_init == L::BasicIos_M_fill + 1
        && L::BasicIos_M_ctype == L::StdIosBase_SIZE + 24
        && L::StdBasicIos_SIZE == L::StdIosBase_SIZE + 48
        && L::IosBase_vs_BasicIos == 0
        && L::StdTm_SIZE == 56
);

extern "C" {
    #[link_name = "_ZTCN5realm4util18MemoryOutputStreamE0_So"]
    static CV_OSTREAM_IN_MOS: [u8; 0];
    #[link_name = "_ZTVN5realm4util18MemoryOutputStreamE"]
    static VT_MOS: [u8; 0];
    #[link_name = "_ZTVN5realm4util21MemoryOutputStreambufE"]
    static VT_MOSB: [u8; 0];
    #[link_name = "_ZTVSt15basic_streambufIcSt11char_traitsIcEE"]
    static VT_BASIC_STREAMBUF: [u8; 0];
    #[link_name = "_ZNKSt6locale2id5_M_idEv"]
    fn locale_id_m_id(id: *const u8) -> usize;
    #[link_name = "_ZNSt8time_putIcSt19ostreambuf_iteratorIcSt11char_traitsIcEEE2idE"]
    static TIME_PUT_ID: u8;
    #[link_name = "_ZNSt6localeD1Ev"]
    fn locale_d1(l: *mut u8);
    #[link_name = "_ZNSt6locale7classicEv"]
    fn locale_classic() -> *const u8;
    #[link_name = "_ZNKSt5ctypeIcE8do_widenEc"]
    fn ctype_char_do_widen(this: *const u8, c: i32) -> i8;
    fn strlen(s: *const u8) -> usize;
    #[link_name = "_ZNSt13runtime_errorD1Ev"]
    fn runtime_error_d1(p: *mut u8);
    #[link_name = "_ZTISt13runtime_error"]
    static TI_RUNTIME_ERROR: u8;
}

extern "C-unwind" {
    #[link_name = "_ZNSt8ios_baseC2Ev"]
    fn ios_base_c2(this: *mut u8);
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE4initEPSt15basic_streambufIcS1_E"]
    fn basic_ios_init(this: *mut u8, sb: *mut u8);
    #[link_name = "_ZNSt6localeC1Ev"]
    fn locale_c1(l: *mut u8);
    #[link_name = "_ZNSt6localeC1ERKS_"]
    fn locale_copy(l: *mut u8, other: *const u8);
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE5imbueERKSt6locale"]
    fn basic_ios_imbue(ret: *mut u8, this: *mut u8, loc: *const u8) -> *mut u8;
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE5clearESt12_Ios_Iostate"]
    fn ios_clear(ios: *mut u8, state: i32);
    #[link_name = "_ZNKSt5ctypeIcE13_M_widen_initEv"]
    fn ctype_widen_init(ct: *const u8);
    #[link_name = "_ZSt16__throw_bad_castv"]
    fn throw_bad_cast() -> !;
    #[link_name = "_ZNKSt8time_putIcSt19ostreambuf_iteratorIcSt11char_traitsIcEEE3putES3_RSt8ios_basecPK2tmPKcSB_"]
    fn time_put_put(
        this: *const u8,
        sb: *mut u8,
        failed: u64,
        io: *mut u8,
        fill: i32,
        tm: *const u8,
        beg: *const u8,
        end: *const u8,
    ) -> OstreambufIterator;
    #[link_name = "_ZNSo9_M_insertIlEERSoT_"]
    fn ostream_insert_long(out: *mut u8, v: i64) -> *mut u8;
    #[link_name = "_ZN5realm4util6gmtimeEl"]
    fn util_gmtime(ret: *mut u8, t: i64) -> *mut u8;
    #[link_name = "_ZN5realm4util9localtimeEl"]
    fn util_localtime(ret: *mut u8, t: i64) -> *mut u8;
    #[link_name = "_ZNSt13runtime_errorC1EPKc"]
    fn runtime_error_ctor(p: *mut u8, what: *const u8);
}

/// `std::ostreambuf_iterator<char>`: `_M_sbuf`, `_M_failed` (16 bytes,
/// trivially copyable: passed in two registers, returned in RAX:RDX).
#[repr(C)]
pub struct OstreambufIterator {
    sbuf: *mut u8,
    failed: u64,
}

#[inline]
unsafe fn at<T>(base: *mut u8, off: usize) -> *mut T {
    base.add(off) as *mut T
}

/// `basic_ios::widen(c)` / the first-use part of `fill()`.
unsafe fn ctype_of(ios: *mut u8) -> *const u8 {
    let ct = *at::<*const u8>(ios, L::BasicIos_M_ctype);
    if ct.is_null() {
        throw_bad_cast();
    }
    ct
}

unsafe fn widen(ios: *mut u8, c: u8) -> u8 {
    let ct = ctype_of(ios);
    if *ct.add(L::CtypeChar_M_widen_ok) != 0 {
        // _M_widen[256] follows _M_widen_ok.
        return *ct.add(L::CtypeChar_M_widen_ok + 1 + c as usize);
    }
    ctype_widen_init(ct);
    let vt = *(ct as *const *const u8);
    let f = *(vt.add(L::CtypeChar_do_widen_VOFF) as *const unsafe extern "C-unwind" fn(*const u8, i32) -> i8);
    if f as *const () == ctype_char_do_widen as *const () {
        c
    } else {
        f(ct, c as i32) as u8
    }
}

/// `basic_ios::fill(c)`: initialises the fill with `widen(' ')` first.
unsafe fn set_fill(ios: *mut u8, c: u8) {
    if *ios.add(L::BasicIos_M_fill_init) == 0 {
        let ct = ctype_of(ios);
        if *ct.add(L::CtypeChar_M_widen_ok) == 0 {
            ctype_widen_init(ct);
            let vt = *(ct as *const *const u8);
            let f = *(vt.add(L::CtypeChar_do_widen_VOFF) as *const unsafe extern "C-unwind" fn(*const u8, i32) -> i8);
            if f as *const () != ctype_char_do_widen as *const () {
                f(ct, b' ' as i32);
            }
        }
        *ios.add(L::BasicIos_M_fill_init) = 1;
    }
    *ios.add(L::BasicIos_M_fill) = c;
}

#[inline(always)]
unsafe fn ios_of(os: *mut u8) -> *mut u8 {
    let vptr = *(os as *const *const isize);
    os.offset(*vptr.offset(-3))
}

/// `make_format_segments(config)` into `ret` (pair<string, const char*>).
unsafe fn segments(ret: *mut u8, format: *const u8) {
    let mut i = format;
    loop {
        let mut ch = *i;
        i = i.add(1);
        if ch == b'%' {
            ch = *i;
            i = i.add(1);
            if ch == b'S' || ch == b'T' {
                break;
            }
        }
        if ch == 0 {
            crate::unicode::std_string_from_bytes(ret, b"");
            *at::<*const u8>(ret, L::StdString_SIZE) = format;
            return;
        }
    }
    let n = i.offset_from(format) as usize;
    crate::unicode::std_string_from_bytes(ret, core::slice::from_raw_parts(format, n));
    *at::<*const u8>(ret, L::StdString_SIZE) = i;
}

#[export_name = "_ZN5realm4util18TimestampFormatter20make_format_segmentsB5cxx11ERKNS1_6ConfigE"]
pub unsafe extern "C-unwind" fn make_format_segments(ret: *mut u8, config: *const u8) -> *mut u8 {
    segments(ret, *(config.add(8) as *const *const u8));
    ret
}

unsafe fn ctor(this: *mut u8, utc_and_precision: u64, format: *const u8) {
    *at::<u8>(this, M_UTC_TIME) = utc_and_precision as u8;
    *at::<i32>(this, M_PRECISION) = (utc_and_precision >> 32) as i32;
    segments(this.add(M_SEGMENTS), format);

    // MemoryOutputStream(): virtual base first.
    let ios = this.add(M_IOS);
    let os = this.add(M_OUT);
    let sb = this.add(M_STREAMBUF);
    ios_base_c2(ios);
    *at::<u16>(ios, L::BasicIos_M_fill) = 0;
    *at::<usize>(ios, IOS_TIE) = 0;
    let cv = (&raw const CV_OSTREAM_IN_MOS).cast::<u8>();
    *at::<*const u8>(os, 0) = cv.add(24);
    *at::<*const u8>(ios, 0) = cv.add(64);
    core::ptr::write_bytes(ios.add(IOS_STREAMBUF), 0, 32);
    basic_ios_init(ios, sb);
    let vt = (&raw const VT_MOS).cast::<u8>();
    *at::<*const u8>(ios, 0) = vt.add(64);
    *at::<*const u8>(os, 0) = vt.add(24);
    // m_streambuf: basic_streambuf() then MemoryOutputStreambuf's vptr.
    *at::<*const u8>(sb, 0) = (&raw const VT_BASIC_STREAMBUF).cast::<u8>().add(16);
    core::ptr::write_bytes(sb.add(8), 0, 48);
    locale_c1(sb.add(SB_LOCALE));
    *at::<*const u8>(sb, 0) = (&raw const VT_MOSB).cast::<u8>().add(16);

    // m_out.imbue(std::locale::classic()); m_out.fill('0');
    let classic = locale_classic();
    let mut old = [0u64; 1];
    basic_ios_imbue(old.as_mut_ptr().cast(), ios, classic);
    locale_d1(old.as_mut_ptr().cast());
    set_fill(ios, b'0');
}

#[export_name = "_ZN5realm4util18TimestampFormatterC2ENS1_6ConfigE"]
pub unsafe extern "C-unwind" fn timestamp_formatter_c2(this: *mut u8, a: u64, format: *const u8) {
    ctor(this, a, format)
}

#[export_name = "_ZN5realm4util18TimestampFormatterC1ENS1_6ConfigE"]
pub unsafe extern "C-unwind" fn timestamp_formatter_c1(this: *mut u8, a: u64, format: *const u8) {
    ctor(this, a, format)
}

/// The inlined `util::put_time(m_out, tm, format)`.
unsafe fn put_time(os: *mut u8, tm: *const u8, format: *const u8) {
    let ios = ios_of(os);
    // use_facet<time_put<char>>(out.getloc())
    let mut loc = [0u64; 1];
    let loc = loc.as_mut_ptr().cast::<u8>();
    locale_copy(loc, ios.add(IOS_LOCALE));
    let idx = locale_id_m_id(&raw const TIME_PUT_ID);
    let imp = *(loc as *const *const u8);
    let facets = *(imp.add(LOCALE_IMPL_FACETS) as *const *const *const u8);
    let nfacets = *(imp.add(LOCALE_IMPL_FACETS_SIZE) as *const usize);
    if idx >= nfacets || (*facets.add(idx)).is_null() {
        throw_bad_cast();
    }
    let facet = *facets.add(idx);
    locale_d1(loc);
    let end = format.add(strlen(format));
    let fill = widen(ios, b' ');
    let sbuf = *at::<*mut u8>(ios, IOS_STREAMBUF);
    let _ = time_put_put(facet, sbuf, (sbuf.is_null()) as u64, ios, fill as i8 as i32, tm, format, end);
}

/// libstdc++ `operator<<(ostream&, char)`.
unsafe fn insert_char(os: *mut u8, c: u8) {
    crate::to_string::insert_char(os, c);
}

/// `std::string_view` returned in RAX (length) / RDX (pointer).
#[repr(C)]
pub struct StringView {
    pub(crate) len: usize,
    pub(crate) ptr: *const u8,
}

#[export_name = "_ZN5realm4util18TimestampFormatter6formatEll"]
pub unsafe extern "C-unwind" fn format(this: *mut u8, time: i64, nanoseconds: i64) -> StringView {
    let mut tm = [0u64; L::StdTm_SIZE / 8];
    let tm = tm.as_mut_ptr().cast::<u8>();
    if *at::<u8>(this, M_UTC_TIME) != 0 {
        util_gmtime(tm, time);
    } else {
        util_localtime(tm, time);
    }
    // m_out.set_buffer(m_buffer, m_buffer + 64): setp, then clear().
    let os = this.add(M_OUT);
    let sb = this.add(M_STREAMBUF);
    let buf = this.add(M_BUFFER);
    *at::<*mut u8>(sb, SB_PBASE) = buf;
    *at::<*mut u8>(sb, SB_PPTR) = buf;
    *at::<*mut u8>(sb, SB_EPPTR) = buf.add(M_BUFFER_LEN);
    ios_clear(ios_of(os), 0);
    let first = *at::<*const u8>(this, M_SEGMENTS + L::StdString_ptr);
    put_time(os, tm, first);
    let (width, div) = match *at::<i32>(this, M_PRECISION) {
        1 => (3, 1_000_000),
        2 => (6, 1_000),
        3 => (9, 1),
        _ => (0, 0),
    };
    if width != 0 {
        insert_char(os, b'.');
        *at::<i64>(ios_of(os), L::IosBase_M_width) = width;
        ostream_insert_long(os, nanoseconds / div);
    }
    put_time(os, tm, *at::<*const u8>(this, M_SEGMENTS_SECOND));
    let state = *at::<i32>(ios_of(os), L::IosBase_M_streambuf_state);
    if state & L::IosBase_failbit_badbit != 0 {
        let e = PendingException::new(L::StdRuntimeError_SIZE);
        runtime_error_ctor(e.ptr(), c"Failed to format timestamp".as_ptr().cast());
        e.throw(&raw const TI_RUNTIME_ERROR, runtime_error_d1);
    }
    let len = (*at::<*mut u8>(sb, SB_PPTR)).offset_from(*at::<*mut u8>(sb, SB_PBASE)) as usize;
    StringView { len, ptr: buf }
}
