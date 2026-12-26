//! Port of `realm/util/to_string.cpp`: `util::Printable` (the StringData
//! constructor, `print`, `print_all`, `str`) and both `util::format`
//! overloads.
//!
//! `Printable` is `{ Type m_type; union { uintmax_t; intmax_t; double;
//! string_view; Callback{data, fn}; }; }`, 24 bytes.
//!
//! The streams are libstdc++'s own: `std::stringstream` /
//! `std::ostringstream` are built and destroyed through the out-of-line
//! members that libstdc++ exports for its explicit `char` instantiations,
//! and all output goes through the same `std::ostream` members the C++
//! calls (`write`, `put`, `__ostream_insert`, `_M_insert<T>`). The heap
//! traffic (stringbuf growth, the `str()` copy) is therefore the C++'s own,
//! which matters here: `format` runs in every trace before the file is
//! written, and heap history can reach the file (see JOURNAL, "oracle heap
//! leak").
//!
//! Deviations:
//! * The file-static `std::locale locale_classic = std::locale::classic()`
//!   is not kept. `imbue` is passed `std::locale::classic()` directly; imbue
//!   copies its argument, so the stream ends up with the same locale. The
//!   classic locale's reference count is one lower for the process lifetime.
//! * `REALM_ASSERT`s in `format` are compiled out in this build
//!   (`REALM_ENABLE_ASSERTIONS=OFF`) and are not checked here either.

use crate::abi::layout as L;
use crate::cxx::CxxObj;
use crate::unicode::std_string_dispose;

const _: () = assert!(L::Printable_SIZE == 24);
const _: () = assert!(L::StringView_len_then_ptr);

pub(crate) type Ostream = u8;

extern "C-unwind" {
    #[link_name = "_ZSt16__ostream_insertIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_PKS3_l"]
    pub(crate) fn ostream_insert(out: *mut Ostream, s: *const u8, n: isize) -> *mut Ostream;
    #[link_name = "_ZNSo5writeEPKcl"]
    fn ostream_write(out: *mut Ostream, s: *const u8, n: isize) -> *mut Ostream;
    #[link_name = "_ZNSo3putEc"]
    pub(crate) fn ostream_put(out: *mut Ostream, c: i32) -> *mut Ostream;
    #[link_name = "_ZNSo9_M_insertImEERSoT_"]
    pub(crate) fn ostream_insert_ulong(out: *mut Ostream, v: u64) -> *mut Ostream;
    #[link_name = "_ZNSo9_M_insertIlEERSoT_"]
    pub(crate) fn ostream_insert_long(out: *mut Ostream, v: i64) -> *mut Ostream;
    #[link_name = "_ZNSo9_M_insertIdEERSoT_"]
    pub(crate) fn ostream_insert_double(out: *mut Ostream, v: f64) -> *mut Ostream;

    #[link_name = "_ZNSt7__cxx1118basic_stringstreamIcSt11char_traitsIcESaIcEEC1Ev"]
    pub(crate) fn stringstream_ctor(this: *mut u8);
    #[link_name = "_ZNSt7__cxx1118basic_stringstreamIcSt11char_traitsIcESaIcEED1Ev"]
    fn stringstream_dtor(this: *mut u8);
    #[link_name = "_ZNKSt7__cxx1118basic_stringstreamIcSt11char_traitsIcESaIcEE3strEv"]
    pub(crate) fn stringstream_str(ret: *mut u8, this: *const u8);
    #[link_name = "_ZNSt7__cxx1119basic_ostringstreamIcSt11char_traitsIcESaIcEEC1Ev"]
    pub(crate) fn ostringstream_ctor(this: *mut u8);
    #[link_name = "_ZNSt7__cxx1119basic_ostringstreamIcSt11char_traitsIcESaIcEED1Ev"]
    fn ostringstream_dtor(this: *mut u8);
    #[link_name = "_ZNKSt7__cxx1119basic_ostringstreamIcSt11char_traitsIcESaIcEE3strEv"]
    pub(crate) fn ostringstream_str(ret: *mut u8, this: *const u8);

    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE5imbueERKSt6locale"]
    fn ios_imbue(ret: *mut u8, ios: *mut u8, loc: *const u8) -> *mut u8;
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE5clearESt12_Ios_Iostate"]
    fn ios_clear(ios: *mut u8, state: i32);
}
extern "C" {
    #[link_name = "_ZNSt6locale7classicEv"]
    fn locale_classic() -> *const u8;
    #[link_name = "_ZNSt6localeD1Ev"]
    fn locale_dtor(this: *mut u8);
    fn strchr(s: *const u8, c: i32) -> *const u8;
    fn strlen(s: *const u8) -> usize;
    fn strtoul(s: *const u8, end: *mut *const u8, base: i32) -> u64;
}

/// The `basic_ios` virtual base of any `std::ostream`, through the vbase
/// offset stored at `vptr[-3]`.
unsafe fn ios_of(out: *mut Ostream) -> *mut u8 {
    let vptr = *(out as *const *const isize);
    out.offset(*vptr.sub(3))
}

/// `out << const char*` (non-null): `__ostream_insert(out, s, strlen(s))`.
pub(crate) unsafe fn insert_cstr(out: *mut Ostream, s: &core::ffi::CStr) -> *mut Ostream {
    let b = s.to_bytes();
    ostream_insert(out, b.as_ptr(), b.len() as isize)
}

/// libstdc++'s `operator<<(basic_ostream<char>&, char)`: padded insert when a
/// width is set, otherwise `put`.
pub(crate) unsafe fn insert_char(out: *mut Ostream, c: u8) -> *mut Ostream {
    let width = *(ios_of(out).add(L::IosBase_M_width) as *const isize);
    if width != 0 {
        return ostream_insert(out, &c, 1);
    }
    ostream_put(out, c as i8 as i32);
    out
}

pub(crate) unsafe fn destroy_ostringstream(p: *mut u8) {
    ostringstream_dtor(p)
}
pub(crate) unsafe fn destroy_stringstream(p: *mut u8) {
    stringstream_dtor(p)
}

/// On their normal exit paths the C++ functions inline the string streams'
/// destructors, which free the stringbuf's buffer with a sized `operator
/// delete`; libstdc++'s out-of-line destructor (which the C++ calls only
/// while unwinding) uses the unsized one. Before a normal-path destruction,
/// free the buffer the inlined way (it is the destructor's only
/// deallocation) and leave an empty local string for the library destructor.
pub(crate) unsafe fn release_ostringstream_buf(p: *mut u8) {
    release_stringbuf_string(p.add(L::StdOstringstream_rdbuf));
}
pub(crate) unsafe fn release_stringstream_buf(p: *mut u8) {
    release_stringbuf_string(p.add(L::StdStringstream_rdbuf));
}
unsafe fn release_stringbuf_string(sb: *mut u8) {
    let s = sb.add(L::StdStringbuf_M_string);
    std_string_dispose(s);
    let local = s.add(L::StdString_local_buf);
    *local = 0;
    (s.add(L::StdString_ptr) as *mut *mut u8).write(local);
    (s.add(L::StdString_len) as *mut usize).write(0);
}
unsafe fn destroy_locale(p: *mut u8) {
    locale_dtor(p)
}

pub(crate) const OSTRINGSTREAM_WORDS: usize = L::StdOstringstream_SIZE / 8;
pub(crate) const STRINGSTREAM_WORDS: usize = L::StdStringstream_SIZE / 8;
const STRING_WORDS: usize = L::StdString_SIZE / 8;

/// `basic_ios::imbue(const locale&)` returns the old locale by value; the
/// C++ discards it at once.
unsafe fn imbue_classic(ios: *mut u8) {
    let mut old = CxxObj::<1>::new();
    ios_imbue(old.ptr(), ios, locale_classic());
    old.constructed(destroy_locale);
}

/// `out << std::quoted(sv)` (libstdc++ `__detail::operator<<` for a
/// `_Quoted_string<string_view>`): build `"..."` with `\` escapes in a local
/// `ostringstream`, then insert its `str()`.
unsafe fn insert_quoted(out: *mut Ostream, s: &[u8]) -> *mut Ostream {
    const DELIM: u8 = b'"';
    const ESCAPE: u8 = b'\\';
    let mut ostr = CxxObj::<OSTRINGSTREAM_WORDS>::new();
    ostringstream_ctor(ostr.ptr());
    ostr.constructed(destroy_ostringstream);
    let o = ostr.ptr().add(L::StdOstringstream_ostream);
    insert_char(o, DELIM);
    for &c in s {
        if c == DELIM || c == ESCAPE {
            insert_char(o, ESCAPE);
        }
        insert_char(o, c);
    }
    insert_char(o, DELIM);
    let mut tmp = CxxObj::<STRING_WORDS>::new();
    ostringstream_str(tmp.ptr(), ostr.ptr());
    tmp.constructed(std_string_dispose);
    let t = tmp.ptr();
    let p = *(t.add(L::StdString_ptr) as *const *const u8);
    let n = *(t.add(L::StdString_len) as *const usize);
    let r = ostream_insert(out, p, n as isize);
    tmp.destroy();
    release_ostringstream_buf(ostr.ptr());
    r
    // ostr is destroyed here.
}

/// `Printable::Printable(StringData)` (complete and base object).
#[export_name = "_ZN5realm4util9PrintableC1ENS_10StringDataE"]
pub unsafe extern "C" fn printable_ctor_c1(this: *mut u8, data: *const u8, size: usize) {
    printable_ctor(this, data, size)
}

#[export_name = "_ZN5realm4util9PrintableC2ENS_10StringDataE"]
pub unsafe extern "C" fn printable_ctor_c2(this: *mut u8, data: *const u8, size: usize) {
    printable_ctor(this, data, size)
}

unsafe fn printable_ctor(this: *mut u8, data: *const u8, size: usize) {
    (this.add(L::Printable_m_type) as *mut i32).write(L::Printable_Type_String);
    let (p, n) = if data.is_null() { (b"<null>".as_ptr(), 6) } else { (data, size) };
    (this.add(L::Printable_m_string_len) as *mut usize).write(n);
    (this.add(L::Printable_m_string_len + 8) as *mut *const u8).write(p);
}

/// `void Printable::print(std::ostream&, bool quote) const`.
#[export_name = "_ZNK5realm4util9Printable5printERSob"]
pub unsafe extern "C-unwind" fn printable_print(this: *const u8, out: *mut Ostream, quote: i32) {
    let quote = quote as u8 != 0;
    let ty = *(this.add(L::Printable_m_type) as *const i32);
    let u = this.add(L::Printable_m_uint);
    match ty {
        t if t == L::Printable_Type_Bool => {
            insert_cstr(out, if *(u as *const u64) != 0 { c"true" } else { c"false" });
        }
        t if t == L::Printable_Type_Uint => {
            ostream_insert_ulong(out, *(u as *const u64));
        }
        t if t == L::Printable_Type_Int => {
            ostream_insert_long(out, *(u as *const i64));
        }
        t if t == L::Printable_Type_Double => {
            ostream_insert_double(out, *(u as *const f64));
        }
        t if t == L::Printable_Type_String => {
            let n = *(this.add(L::Printable_m_string_len) as *const usize);
            let p = *(this.add(L::Printable_m_string_len + 8) as *const *const u8);
            if quote {
                let s = if n == 0 { &[][..] } else { core::slice::from_raw_parts(p, n) };
                insert_quoted(out, s);
            }
            else {
                ostream_insert(out, p, n as isize);
            }
        }
        t if t == L::Printable_Type_Callback => {
            let data = *(this.add(L::Printable_m_callback_data) as *const *const u8);
            let f: unsafe extern "C-unwind" fn(*mut Ostream, *const u8) =
                core::mem::transmute(*(this.add(L::Printable_m_callback_fn) as *const usize));
            f(out, data);
        }
        _ => {}
    }
}

/// `static void Printable::print_all(std::ostream&, const
/// std::initializer_list<Printable>&, bool quote)`.
#[export_name = "_ZN5realm4util9Printable9print_allERSoRKSt16initializer_listIS1_Eb"]
pub unsafe extern "C-unwind" fn printable_print_all(out: *mut Ostream, values: *const [usize; 2], quote: i32) {
    let begin = (*values)[0] as *const u8;
    let len = (*values)[1];
    if len == 0 {
        return;
    }
    insert_cstr(out, c" [");
    for i in 0..len {
        if i != 0 {
            insert_cstr(out, c", ");
        }
        printable_print(begin.add(i * L::Printable_SIZE), out, quote);
    }
    insert_cstr(out, c"]");
}

/// `std::string Printable::str() const`.
#[export_name = "_ZNK5realm4util9Printable3strB5cxx11Ev"]
pub unsafe extern "C-unwind" fn printable_str(ret: *mut u8, this: *const u8) -> *mut u8 {
    let mut guard = CxxObj::<OSTRINGSTREAM_WORDS>::new();
    let ss = guard.ptr();
    ostringstream_ctor(ss);
    guard.constructed(destroy_ostringstream);
    let ios = ss.add(L::StdOstringstream_ios);
    imbue_classic(ios);
    // ss.exceptions(failbit | badbit): _M_exception = mask; clear(rdstate())
    (ios.add(L::IosBase_M_exception) as *mut i32).write(L::IosBase_failbit_badbit);
    ios_clear(ios, *(ios.add(L::IosBase_M_streambuf_state) as *const i32));
    printable_print(this, ss.add(L::StdOstringstream_ostream), 1);
    ostringstream_str(ret, ss);
    release_ostringstream_buf(ss);
    ret
    // ss is destroyed here (or during unwinding).
}

/// `void format(std::ostream&, const char* fmt, std::initializer_list<Printable>)`.
#[export_name = "_ZN5realm4util6formatERSoPKcSt16initializer_listINS0_9PrintableEE"]
pub unsafe extern "C-unwind" fn format_to(os: *mut Ostream, mut fmt: *const u8, values: *const u8, _len: usize) {
    while *fmt != 0 {
        let mut next = strchr(fmt, b'%' as i32);
        if next.is_null() {
            ostream_insert(os, fmt, strlen(fmt) as isize);
            break;
        }
        ostream_write(os, fmt, next.offset_from(fmt));
        next = next.add(1);
        if *next == b'%' {
            insert_char(os, b'%');
            fmt = next.add(1);
            continue;
        }
        // REALM_ASSERT(index < values.size()) is compiled out: like the C++,
        // an out-of-range index is not checked.
        let index = strtoul(next, &mut fmt, 10).wrapping_sub(1) as usize;
        printable_print(values.add(index.wrapping_mul(L::Printable_SIZE)), os, 0);
    }
}

/// `std::string format(const char* fmt, std::initializer_list<Printable>)`.
#[export_name = "_ZN5realm4util6formatB5cxx11EPKcSt16initializer_listINS0_9PrintableEE"]
pub unsafe extern "C-unwind" fn format(ret: *mut u8, fmt: *const u8, values: *const u8, len: usize) -> *mut u8 {
    let mut guard = CxxObj::<STRINGSTREAM_WORDS>::new();
    let ss = guard.ptr();
    stringstream_ctor(ss);
    guard.constructed(destroy_stringstream);
    imbue_classic(ss.add(L::StdStringstream_ios));
    format_to(ss.add(L::StdStringstream_ostream), fmt, values, len);
    stringstream_str(ret, ss);
    release_stringstream_buf(ss);
    ret
    // ss is destroyed here (or during unwinding).
}
