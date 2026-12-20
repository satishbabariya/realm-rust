//! Port of `upstream/src/realm/util/uri.cpp`: `Uri(std::string_view)` (C1 =
//! C2), `try_parse`, `parse`, the five checked setters, `canonicalize`,
//! `get_auth(userinfo, host, port)`, `uri_percent_encode` and
//! `uri_percent_decode`.
//!
//! Layout: `Uri` is five `std::string`s (scheme @0, auth @32, path @64,
//! query @96, frag @128; 160 bytes). `StatusWith<Uri>` is the `Status`
//! (one `bind_ptr<ErrorInfo>`) @0 and `std::optional<Uri>` @8 (payload @8,
//! engaged flag @168; 176 bytes).
//!
//! Heap fidelity. The constructor's `assign(first, last)` calls are
//! `_M_replace` on an empty string: up to 15 bytes stay local, longer ones go
//! through `_M_create(n, 15)`, which rounds a request below 30 up to 30. The
//! setters' `m_x = val` is the library's `_M_assign`. `substr` temporaries are
//! exact-capacity copies, assigned by move. Uri's copy constructor (in
//! `parse`) copies each string exactly. The two string streams are built with
//! libstdc++'s constructor; on the normal path their buffer is freed the way
//! GCC's inlined destructor does it (sized delete) before the library
//! destructor runs. A failing `uri_percent_decode` mirrors the cold path:
//! `__cxa_allocate_exception`, `operator+` (reserve, append, append), the
//! out-of-line `ExceptionWithBacktrace<runtime_error>(std::string&&)`, the
//! temporary's disposal, then the throw.
//!
//! The REALM_ASSERT in `get_auth` is compiled out in this build; `parse`'s
//! `REALM_ASSERT_RELEASE(m_value)` (status_with.hpp:100) is kept.

#![allow(clashing_extern_declarations)]

use core::sync::atomic::{AtomicU32, Ordering};

use crate::abi::layout as L;
use crate::cxx::{operator_new, CxxObj, PendingException, StdStringObj};
use crate::global_key::{set_fill, set_flags_field, set_width};
use crate::serializer::{s_append, s_len, s_move_assign, s_ptr, string_reserve};
use crate::to_string::{
    destroy_ostringstream, insert_char, ostream_insert, ostringstream_ctor, ostringstream_str,
    release_ostringstream_buf, Ostream,
};
use crate::unicode::{std_string_dispose, std_string_from_bytes};

const _: () = assert!(
    L::Uri_SIZE == 160
        && L::Uri_m_scheme == 0
        && L::Uri_m_auth == 32
        && L::Uri_m_path == 64
        && L::Uri_m_query == 96
        && L::Uri_m_frag == 128
        && L::StdString_SIZE == 32
        && L::StatusWithUri_SIZE == 176
        && L::StatusWithUri_m_status == 0
        && L::OptionalUri_payload == 0
        && L::StringView_len_then_ptr
        && L::Printable_SIZE == 24
        && L::StatusErrorInfo_m_refs == 0
);

const FIELDS: [usize; 5] = [L::Uri_m_scheme, L::Uri_m_auth, L::Uri_m_path, L::Uri_m_query, L::Uri_m_frag];
const SW_VALUE: usize = L::StatusWithUri_m_value + L::OptionalUri_payload;
const SW_ENGAGED: usize = L::StatusWithUri_m_value + L::OptionalUri_engaged;

const STATUS_WITH_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/status_with.hpp\0");

extern "C" {
    fn isalnum(c: i32) -> i32;
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
    fn util_terminate(msg: *const u8, file: *const u8, line: i64, values: *mut [usize; 2]) -> !;
}

extern "C-unwind" {
    #[link_name = "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEE9_M_assignERKS4_"]
    fn string_m_assign(dst: *mut u8, src: *const u8);
    #[link_name = "_ZN5realm4util6formatB5cxx11EPKcSt16initializer_listINS0_9PrintableEE"]
    fn util_format(ret: *mut u8, fmt: *const u8, args: *const u8, n: usize) -> *mut u8;
    #[link_name = "_ZN5realm6Status9ErrorInfo6createENS_10ErrorCodes5ErrorEONSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn error_info_create(ret: *mut *mut u8, code: i32, reason: *mut u8) -> *mut *mut u8;
    #[link_name = "_ZNSolsEi"]
    fn ostream_insert_int(out: *mut Ostream, v: i32) -> *mut Ostream;
}

#[inline]
unsafe fn field(uri: *const u8, off: usize) -> *mut u8 {
    uri.add(off) as *mut u8
}

#[inline]
unsafe fn bytes<'a>(s: *const u8) -> &'a [u8] {
    core::slice::from_raw_parts(s_ptr(s), s_len(s))
}

/// `std::string()` in place.
unsafe fn init_empty(s: *mut u8) {
    let local = s.add(L::StdString_local_buf);
    *(s.add(L::StdString_ptr) as *mut *mut u8) = local;
    *(s.add(L::StdString_len) as *mut usize) = 0;
    *local = 0;
}

/// `s.assign(first, last)` on an empty string: `_M_replace(0, 0, p, n)`.
unsafe fn assign_into_empty(s: *mut u8, src: &[u8]) {
    let n = src.len();
    let p = if n <= L::StdString_local_capacity {
        s_ptr(s)
    } else {
        let cap = if n < 2 * L::StdString_local_capacity { 2 * L::StdString_local_capacity } else { n };
        let p = operator_new(cap + 1);
        *(s.add(L::StdString_ptr) as *mut *mut u8) = p;
        *(s.add(L::StdString_heap_capacity) as *mut usize) = cap;
        p
    };
    if n != 0 {
        core::ptr::copy_nonoverlapping(src.as_ptr(), p, n);
    }
    *(s.add(L::StdString_len) as *mut usize) = n;
    *p.add(n) = 0;
}

/// `~Uri()`: the members in reverse order.
unsafe fn uri_destroy(uri: *mut u8) {
    for &off in FIELDS.iter().rev() {
        std_string_dispose(uri.add(off));
    }
}

/// Destroys the first `n` members of a `Uri` under construction if a
/// constructor unwinds.
struct PartialUri {
    uri: *mut u8,
    n: usize,
}
impl Drop for PartialUri {
    fn drop(&mut self) {
        for &off in FIELDS[..self.n].iter().rev() {
            unsafe { std_string_dispose(self.uri.add(off)) }
        }
    }
}

/// `std::find_first_of(b, e, set)`: the index of the first byte in `set`.
fn find_first_of(s: &[u8], from: usize, set: &[u8]) -> usize {
    let mut i = from;
    while i < s.len() && !set.contains(&s[i]) {
        i += 1;
    }
    i
}

unsafe fn uri_construct(this: *mut u8, len: usize, data: *const u8) {
    for &off in FIELDS.iter() {
        init_empty(this.add(off));
    }
    let mut guard = PartialUri { uri: this, n: FIELDS.len() };
    let s: &[u8] = if len == 0 { &[] } else { core::slice::from_raw_parts(data, len) };
    let e = s.len();
    let mut b = 0;

    // Scheme
    let p = find_first_of(s, b, b":/?#");
    if p != e && s[p] == b':' {
        assign_into_empty(field(this, L::Uri_m_scheme), &s[b..p + 1]);
        b = p + 1;
    }
    // Authority
    if e - b >= 2 && s[b] == b'/' && s[b + 1] == b'/' {
        let p = find_first_of(s, b + 2, b"/?#");
        assign_into_empty(field(this, L::Uri_m_auth), &s[b..p]);
        b = p;
    }
    // Path
    let p = find_first_of(s, b, b"?#");
    assign_into_empty(field(this, L::Uri_m_path), &s[b..p]);
    b = p;
    // Query
    let p = find_first_of(s, b, b"#");
    assign_into_empty(field(this, L::Uri_m_query), &s[b..p]);
    b = p;
    // Fragment
    assign_into_empty(field(this, L::Uri_m_frag), &s[b..e]);

    guard.n = 0;
}

/// `Uri::Uri(std::string_view)`
#[export_name = "_ZN5realm4util3UriC1ESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn uri_c1(this: *mut u8, len: usize, data: *const u8) {
    uri_construct(this, len, data)
}

#[export_name = "_ZN5realm4util3UriC2ESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn uri_c2(this: *mut u8, len: usize, data: *const u8) {
    uri_construct(this, len, data)
}

/// The callback of `Printable(const std::string_view&)`: `out << sv`.
unsafe extern "C-unwind" fn print_string_view(out: *mut u8, sv: *const u8) {
    let sv = sv as *const usize;
    ostream_insert(out, *sv.add(1) as *const u8, *sv as isize);
}

/// `return {ErrorCodes::BadServerUrl, util::format(fmt, str)}` into `ret`:
/// the formatted reason, the `Status(code, Reason&&)` copy of it
/// (`std::string{std::string_view{reason}}`) moved into
/// `ErrorInfo::create`, the copy's and then the reason's destruction.
unsafe fn status_with_error(ret: *mut u8, fmt: &'static [u8], len: usize, data: *const u8) {
    let sv: [usize; 2] = [len, data as usize];
    let arg: [u64; 3] = [L::Printable_Type_Callback as u32 as u64, (&raw const sv) as u64, print_string_view as *const () as u64];
    let mut reason = StdStringObj::new();
    util_format(reason.ptr(), fmt.as_ptr(), arg.as_ptr().cast(), 1);
    reason.constructed(std_string_dispose);
    let mut copy = StdStringObj::new();
    std_string_from_bytes(copy.ptr(), bytes(reason.ptr()));
    copy.constructed(std_string_dispose);
    error_info_create(ret.add(L::StatusWithUri_m_status) as *mut *mut u8, L::ErrorCodes_BadServerUrl, copy.ptr());
    *ret.add(SW_ENGAGED) = 0;
    copy.destroy();
    reason.destroy();
}

/// `static StatusWith<Uri> Uri::try_parse(std::string_view)`
#[export_name = "_ZN5realm4util3Uri9try_parseESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn uri_try_parse(ret: *mut u8, len: usize, data: *const u8) -> *mut u8 {
    let mut uri = CxxObj::<{ L::Uri_SIZE / 8 }>::new();
    uri_construct(uri.ptr(), len, data);
    uri.constructed(uri_destroy);
    if s_len(field(uri.ptr(), L::Uri_m_scheme)) == 0 {
        status_with_error(ret, b"URL missing scheme: %1\0", len, data);
    } else if s_len(field(uri.ptr(), L::Uri_m_auth)) == 0 {
        status_with_error(ret, b"URL missing server: %1\0", len, data);
    } else {
        // `return uri;`: moved into the by-value parameter, then into
        // `m_value`, with `m_status` OK.
        *(ret.add(L::StatusWithUri_m_status) as *mut *mut u8) = core::ptr::null_mut();
        for &off in FIELDS.iter() {
            crate::serializer::s_move_construct(ret.add(SW_VALUE + off), uri.ptr().add(off));
        }
        *ret.add(SW_ENGAGED) = 1;
    }
    uri.destroy();
    ret
}

/// `bind_ptr<ErrorInfo>` release: `unbind_ptr()`, deleting the info with
/// its reason when the count drops to zero.
unsafe fn status_release(slot: *mut *mut u8) {
    let info = *slot;
    if !info.is_null() && (*(info.add(L::StatusErrorInfo_m_refs) as *const AtomicU32)).fetch_sub(1, Ordering::AcqRel) == 1 {
        std_string_dispose(info.add(L::StatusErrorInfo_m_reason));
        operator_delete(info, L::StatusErrorInfo_SIZE);
    }
}

/// `~StatusWith<Uri>()`: the optional value, then the status.
unsafe fn status_with_destroy(sw: *mut u8) {
    if *sw.add(SW_ENGAGED) != 0 {
        uri_destroy(sw.add(SW_VALUE));
    }
    status_release(sw.add(L::StatusWithUri_m_status) as *mut *mut u8);
}

/// `Uri(const Uri&)`: each member copied with exact capacity.
unsafe fn uri_copy_construct(dst: *mut u8, src: *const u8) {
    let mut guard = PartialUri { uri: dst, n: 0 };
    for &off in FIELDS.iter() {
        std_string_from_bytes(dst.add(off), bytes(src.add(off)));
        guard.n += 1;
    }
    guard.n = 0;
}

/// `static Uri Uri::parse(std::string_view)`
#[export_name = "_ZN5realm4util3Uri5parseESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn uri_parse(ret: *mut u8, len: usize, data: *const u8) -> *mut u8 {
    let mut sw = CxxObj::<{ L::StatusWithUri_SIZE / 8 }>::new();
    uri_try_parse(sw.ptr(), len, data);
    sw.constructed(status_with_destroy);
    let info = *(sw.ptr().add(L::StatusWithUri_m_status) as *const *mut u8);
    if !info.is_null() {
        // throw Exception(status.get_status()): the by-value Status is a
        // copy (one more reference), moved into the exception.
        use crate::exceptions::Exception;
        let pe = PendingException::new(L::Exception_SIZE);
        (*(info.add(L::StatusErrorInfo_m_refs) as *const AtomicU32)).fetch_add(1, Ordering::Relaxed);
        let mut arg = info;
        crate::exceptions::exception_from_status_c1(pe.ptr(), &mut arg);
        pe.throw(Exception::TI.as_ptr().cast(), Exception::d1)
    }
    if *sw.ptr().add(SW_ENGAGED) == 0 {
        let mut values = [0usize; 2];
        util_terminate(
            b"Assertion failed: m_value\0".as_ptr(),
            STATUS_WITH_HPP.as_ptr(),
            100,
            &mut values,
        );
    }
    uri_copy_construct(ret, sw.ptr().add(SW_VALUE));
    sw.destroy();
    ret
}

/// `void Uri::set_scheme(const std::string&)`
#[export_name = "_ZN5realm4util3Uri10set_schemeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn uri_set_scheme(this: *mut u8, val: *const u8) {
    let v = bytes(val);
    if !v.is_empty() {
        if v[v.len() - 1] != b':' {
            crate::time::throw_util_invalid_argument(b"URI scheme part must have a trailing ':'\0");
        }
        // val.substr(0, val.size() - 1).find_first_of(":/?#")
        let mut sub = StdStringObj::new();
        std_string_from_bytes(sub.ptr(), &v[..v.len() - 1]);
        sub.constructed(std_string_dispose);
        let sb = bytes(sub.ptr());
        let found = find_first_of(sb, 0, b":/?#") != sb.len();
        sub.destroy();
        if found {
            crate::time::throw_util_invalid_argument(
                b"URI scheme part must not contain '/', '?' or '#', nor may it contain more than one ':'\0",
            );
        }
    }
    string_m_assign(field(this, L::Uri_m_scheme), val);
}

/// `void Uri::set_auth(const std::string&)`
#[export_name = "_ZN5realm4util3Uri8set_authERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn uri_set_auth(this: *mut u8, val: *const u8) {
    let v = bytes(val);
    if !v.is_empty() {
        if v.len() < 2 || v[0] != b'/' || v[1] != b'/' {
            crate::time::throw_util_invalid_argument(b"URI authority part must have '//' as a prefix\0");
        }
        if find_first_of(v, 2, b"/?#") != v.len() {
            crate::time::throw_util_invalid_argument(
                b"URI authority part must not contain '?' or '#', nor may it contain '/' beyond the two in the prefix\0",
            );
        }
    }
    string_m_assign(field(this, L::Uri_m_auth), val);
}

/// `void Uri::set_path(const std::string&)`
#[export_name = "_ZN5realm4util3Uri8set_pathERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn uri_set_path(this: *mut u8, val: *const u8) {
    let v = bytes(val);
    if find_first_of(v, 0, b"?#") != v.len() {
        crate::time::throw_util_invalid_argument(b"URI path part must not contain '?' or '#'\0");
    }
    string_m_assign(field(this, L::Uri_m_path), val);
}

/// `void Uri::set_query(const std::string&)`
#[export_name = "_ZN5realm4util3Uri9set_queryERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn uri_set_query(this: *mut u8, val: *const u8) {
    let v = bytes(val);
    if !v.is_empty() {
        if v[0] != b'?' {
            crate::time::throw_util_invalid_argument(b"URI query string must have a leading '?'\0");
        }
        if find_first_of(v, 1, b"#") != v.len() {
            crate::time::throw_util_invalid_argument(b"URI query string must not contain '#'\0");
        }
    }
    string_m_assign(field(this, L::Uri_m_query), val);
}

/// `void Uri::set_frag(const std::string&)`
#[export_name = "_ZN5realm4util3Uri8set_fragERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn uri_set_frag(this: *mut u8, val: *const u8) {
    let v = bytes(val);
    if !v.is_empty() && v[0] != b'#' {
        crate::time::throw_util_invalid_argument(b"Fragment identifier must have a leading '#'\0");
    }
    string_m_assign(field(this, L::Uri_m_frag), val);
}

/// `s.clear()`
unsafe fn clear(s: *mut u8) {
    *(s.add(L::StdString_len) as *mut usize) = 0;
    *s_ptr(s) = 0;
}

/// `void Uri::canonicalize()`
#[export_name = "_ZN5realm4util3Uri12canonicalizeEv"]
pub unsafe extern "C" fn uri_canonicalize(this: *mut u8) {
    let len = |off| s_len(field(this, off));
    if len(L::Uri_m_scheme) == 1 {
        clear(field(this, L::Uri_m_scheme));
    }
    if len(L::Uri_m_auth) == 2 {
        clear(field(this, L::Uri_m_auth));
    }
    if len(L::Uri_m_path) == 0 && (len(L::Uri_m_scheme) != 0 || len(L::Uri_m_auth) != 0) {
        // m_path = '/': assign(1, '/') into an empty string, which always
        // has room for one byte.
        let p = field(this, L::Uri_m_path);
        *s_ptr(p) = b'/';
        *(p.add(L::StdString_len) as *mut usize) = 1;
        *s_ptr(p).add(1) = 0;
    }
    if len(L::Uri_m_query) == 1 {
        clear(field(this, L::Uri_m_query));
    }
    if len(L::Uri_m_frag) == 1 {
        clear(field(this, L::Uri_m_frag));
    }
}

/// `bool Uri::get_auth(std::string& userinfo, std::string& host,
/// std::string& port) const`
#[export_name = "_ZNK5realm4util3Uri8get_authERNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_S8_"]
pub unsafe extern "C-unwind" fn uri_get_auth(this: *const u8, userinfo: *mut u8, host: *mut u8, port: *mut u8) -> bool {
    let auth = field(this, L::Uri_m_auth);
    if s_len(auth) == 0 {
        return false;
    }
    let mut userinfo_2 = StdStringObj::new();
    init_empty(userinfo_2.ptr());
    userinfo_2.constructed(std_string_dispose);
    let mut host_2 = StdStringObj::new();
    init_empty(host_2.ptr());
    host_2.constructed(std_string_dispose);
    let mut port_2 = StdStringObj::new();
    init_empty(port_2.ptr());
    port_2.constructed(std_string_dispose);

    // `dst = m_auth.substr(pos, n)`: an exact copy, move-assigned.
    let assign_substr = |dst: *mut u8, pos: usize, n: usize| {
        let a = bytes(auth);
        let end = pos + core::cmp::min(n, a.len() - pos);
        let mut tmp = StdStringObj::new();
        std_string_from_bytes(tmp.ptr(), &a[pos..end]);
        tmp.constructed(std_string_dispose);
        s_move_assign(dst, tmp.ptr());
        tmp.destroy();
    };

    let size = s_len(auth);
    let mut i = 2usize;
    let a = bytes(auth);
    if let Some(j) = a[i..].iter().position(|&c| c == b'@').map(|j| j + i) {
        assign_substr(userinfo_2.ptr(), i, j - i);
        i = j + 1;
    }
    // m_auth.substr(i).rfind(':')
    let k = {
        let mut tmp = StdStringObj::new();
        std_string_from_bytes(tmp.ptr(), &a[i..]);
        tmp.constructed(std_string_dispose);
        let r = bytes(tmp.ptr()).iter().rposition(|&c| c == b':');
        tmp.destroy();
        r
    };
    let k = match k {
        None => size,
        Some(k) => {
            let k = i + k;
            assign_substr(port_2.ptr(), k + 1, usize::MAX);
            k
        }
    };
    assign_substr(host_2.ptr(), i, k - i);

    s_move_assign(userinfo, userinfo_2.ptr());
    s_move_assign(host, host_2.ptr());
    s_move_assign(port, port_2.ptr());
    port_2.destroy();
    host_2.destroy();
    userinfo_2.destroy();
    true
}

/// `is_unreserved` (unnamed namespace)
unsafe fn is_unreserved(ch: u8) -> bool {
    isalnum(ch as i32) != 0 || ch == b'-' || ch == b'.' || ch == b'_' || ch == b'~'
}

fn decode_char(ch: u8) -> i32 {
    match ch {
        b'0'..=b'9' => (ch - b'0') as i32,
        b'A'..=b'F' => 10 + (ch - b'A') as i32,
        b'a'..=b'f' => 10 + (ch - b'a') as i32,
        _ => -1,
    }
}

fn decode_pair_of_char(ch_1: u8, ch_2: u8) -> i32 {
    let r1 = decode_char(ch_1);
    if r1 == -1 {
        return -1;
    }
    let r2 = decode_char(ch_2);
    if r2 == -1 {
        return -1;
    }
    r1 * 16 + r2
}

type OstringstreamObj = CxxObj<{ L::StdOstringstream_SIZE / 8 }>;

/// `std::ostringstream os;`
unsafe fn new_ostringstream(os: &mut OstringstreamObj) -> *mut u8 {
    ostringstream_ctor(os.ptr());
    os.constructed(destroy_ostringstream);
    os.ptr()
}

/// `return os.str();` and the inlined destructor of `os`.
unsafe fn finish_ostringstream(ret: *mut u8, os: &mut OstringstreamObj) {
    ostringstream_str(ret, os.ptr());
    release_ostringstream_buf(os.ptr());
    os.destroy();
}

/// `std::string util::uri_percent_encode(const std::string&)`
#[export_name = "_ZN5realm4util18uri_percent_encodeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn uri_percent_encode(ret: *mut u8, unescaped: *const u8) -> *mut u8 {
    let mut escaped = OstringstreamObj::new();
    let os = new_ostringstream(&mut escaped);
    set_fill(os, b'0');
    set_flags_field(os, L::IosFmt_basefield, L::IosFmt_hex);
    let mut i = 0;
    while i < s_len(unescaped) {
        let ch = *s_ptr(unescaped).add(i);
        if is_unreserved(ch) {
            insert_char(os, ch);
        } else {
            set_flags_field(os, 0, L::IosFmt_uppercase);
            insert_char(os, b'%');
            set_width(os, 2);
            ostream_insert_int(os, ch as i32);
            set_flags_field(os, L::IosFmt_uppercase, 0);
        }
        i += 1;
    }
    finish_ostringstream(ret, &mut escaped);
    ret
}

/// `throw util::runtime_error("Invalid character in escaped string: " +
/// escaped)`
#[cold]
unsafe fn throw_invalid_escape(escaped: *const u8) -> ! {
    const PREFIX: &[u8] = b"Invalid character in escaped string: ";
    let pe = PendingException::new(L::UtilRuntimeError_SIZE);
    let mut tmp = StdStringObj::new();
    init_empty(tmp.ptr());
    tmp.constructed(std_string_dispose);
    string_reserve(tmp.ptr(), PREFIX.len() + s_len(escaped));
    s_append(tmp.ptr(), PREFIX);
    s_append(tmp.ptr(), bytes(escaped));
    crate::sha_crypto::util_runtime_error_ctor_string(pe.ptr(), tmp.ptr());
    tmp.destroy();
    crate::sha_crypto::throw_constructed_util_runtime_error(pe)
}

/// `std::string util::uri_percent_decode(const std::string&)`
#[export_name = "_ZN5realm4util18uri_percent_decodeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn uri_percent_decode(ret: *mut u8, escaped: *const u8) -> *mut u8 {
    let mut unescaped = OstringstreamObj::new();
    let os = new_ostringstream(&mut unescaped);
    let mut pos = 0usize;
    while pos < s_len(escaped) {
        let p = s_ptr(escaped);
        let ch = *p.add(pos);
        if ch == b'%' {
            if pos + 2 >= s_len(escaped) {
                throw_invalid_escape(escaped);
            }
            let result = decode_pair_of_char(*p.add(pos + 1), *p.add(pos + 2));
            if result == -1 {
                throw_invalid_escape(escaped);
            }
            insert_char(os, result as u8);
            pos += 3;
        } else if is_unreserved(ch) {
            insert_char(os, ch);
            pos += 1;
        } else {
            throw_invalid_escape(escaped);
        }
    }
    finish_ostringstream(ret, &mut unescaped);
    ret
}

