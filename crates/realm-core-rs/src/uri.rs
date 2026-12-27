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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, MaybeUninit};

use crate::abi::layout as L;
use crate::cxx::{with_string, CxxObj, PendingException, StdStringObj};
use crate::exceptions::{exception_from_status_c1, Exception};
use crate::libstdcxx::StdString;
use crate::status::Status;
use crate::terminate::terminate;
use crate::to_string::{format, ostringstream_str_of};
use crate::types::{Printable, StringView};
use crate::util_exception::{
    throw_constructed_util_runtime_error, throw_util_invalid_argument, util_runtime_error_ctor_string,
};

/// A C++ `Uri`. Each part has its delimiters, so that the whole is the parts in order.
#[repr(C)]
pub struct Uri {
    scheme: StdString,
    auth: StdString,
    path: StdString,
    query: StdString,
    frag: StdString,
}

/// A C++ `StatusWith<Uri>`: `value` is constructed if `engaged` is true.
#[repr(C)]
pub struct StatusWithUri {
    status: Status,
    value: MaybeUninit<Uri>,
    engaged: bool,
}

const _: () = {
    assert!(size_of::<Uri>() == L::Uri_SIZE);
    assert!(offset_of!(Uri, scheme) == L::Uri_m_scheme);
    assert!(offset_of!(Uri, auth) == L::Uri_m_auth);
    assert!(offset_of!(Uri, path) == L::Uri_m_path);
    assert!(offset_of!(Uri, query) == L::Uri_m_query);
    assert!(offset_of!(Uri, frag) == L::Uri_m_frag);
    assert!(size_of::<StatusWithUri>() == L::StatusWithUri_SIZE);
    assert!(offset_of!(StatusWithUri, status) == L::StatusWithUri_m_status);
    assert!(offset_of!(StatusWithUri, value) == L::StatusWithUri_m_value + L::OptionalUri_payload);
    assert!(offset_of!(StatusWithUri, engaged) == L::StatusWithUri_m_value + L::OptionalUri_engaged);
    assert!(L::StringView_len_then_ptr);
};

const STATUS_WITH_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/status_with.hpp\0");

// SAFETY: `isalnum` has this signature, and any byte is a valid argument.
unsafe extern "C" {
    pub(crate) safe fn isalnum(c: i32) -> i32;
}

/// `std::find_first_of(b, e, set)`: the index of the first byte in `set`, or the length.
fn find_first_of(s: &[u8], set: &[u8]) -> usize {
    s.iter().position(|c| set.contains(c)).unwrap_or(s.len())
}

/// The scheme, authority, path, query and fragment of a URI.
fn split(uri: &[u8]) -> [&[u8]; 5] {
    let scheme_end = find_first_of(uri, b":/?#");
    let has_scheme = uri.get(scheme_end) == Some(&b':');
    let (scheme, rest) = uri.split_at(if has_scheme { scheme_end + 1 } else { 0 });
    let auth_len = match rest.strip_prefix(b"//") {
        Some(auth) => 2 + find_first_of(auth, b"/?#"),
        None => 0,
    };
    let (auth, rest) = rest.split_at(auth_len);
    let (path, rest) = rest.split_at(find_first_of(rest, b"?#"));
    let (query, frag) = rest.split_at(find_first_of(rest, b"#"));
    [scheme, auth, path, query, frag]
}

/// A `Uri` that is under construction, or local. The parts before `len` are destroyed with it.
struct UriGuard {
    uri: *mut Uri,
    len: usize,
}

impl UriGuard {
    /// Constructs the next part.
    ///
    /// # Safety
    /// `uri` must be writable, with fewer than 5 parts so far, and must stay in place.
    unsafe fn construct_part(&mut self, bytes: &[u8]) {
        // SAFETY: same contract. A `Uri` is 5 strings.
        unsafe { StdString::construct_from(self.uri.cast::<StdString>().add(self.len), bytes) }; // Throws
        self.len += 1;
    }

    /// Leaves the `Uri` to its owner.
    fn release(mut self) {
        self.len = 0;
    }
}

impl Drop for UriGuard {
    fn drop(&mut self) {
        for i in (0..self.len).rev() {
            // SAFETY: the guard owns these parts.
            unsafe { StdString::destroy(self.uri.cast::<StdString>().add(i)) }
        }
    }
}

impl Uri {
    /// `Uri(std::string_view)`.
    ///
    /// # Safety
    /// `this` must be writable. The `Uri` must stay in place.
    unsafe fn construct(this: *mut Uri, text: &[u8]) -> UriGuard {
        let mut guard = UriGuard { uri: this, len: 0 };
        // SAFETY: same contract.
        unsafe {
            for _ in 0..5 {
                guard.construct_part(b"");
            }
            // The parts are assigned to, so a buffer has room for at least 30 bytes.
            let [scheme, auth, path, query, frag] = split(text);
            (*this).scheme.assign(scheme); // Throws
            (*this).auth.assign(auth); // Throws
            (*this).path.assign(path); // Throws
            (*this).query.assign(query); // Throws
            (*this).frag.assign(frag); // Throws
        }
        guard
    }

    fn parts(&self) -> [&StdString; 5] {
        [&self.scheme, &self.auth, &self.path, &self.query, &self.frag]
    }

    /// `~Uri()`.
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    unsafe fn destroy(this: *mut Uri) {
        drop(UriGuard { uri: this, len: 5 });
    }
}

/// `Uri::Uri(std::string_view)`.
///
/// # Safety
/// `this` must be writable, and `len` bytes readable at `data`.
#[export_name = "_ZN5realm4util3UriC1ESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn uri_c1(this: *mut Uri, len: usize, data: *const u8) {
    // SAFETY: same contract.
    unsafe { Uri::construct(this, StringView { len, data }.as_bytes()) }.release(); // Throws
}

/// Base-object constructor: identical.
///
/// # Safety
/// As for [`uri_c1`].
#[export_name = "_ZN5realm4util3UriC2ESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn uri_c2(this: *mut Uri, len: usize, data: *const u8) {
    // SAFETY: same contract.
    unsafe { uri_c1(this, len, data) } // Throws
}

/// `Status(ErrorCodes::BadServerUrl, util::format(fmt, uri))`.
fn bad_url(fmt: &'static core::ffi::CStr, uri: &[u8]) -> Status {
    let mut reason = StdStringObj::new();
    // SAFETY: the guard has room for the string, which stays in place. The format uses one value.
    unsafe {
        reason.construct(|ret| {
            format(ret, fmt.as_ptr().cast(), &Printable::bytes(uri), 1); // Throws
        });
    }
    let status = Status::new(L::ErrorCodes_BadServerUrl, reason.string().as_bytes()); // Throws
    reason.destroy();
    status
}

/// `static StatusWith<Uri> Uri::try_parse(std::string_view)`.
///
/// # Safety
/// `ret` must be writable, and `len` bytes readable at `data`.
#[export_name = "_ZN5realm4util3Uri9try_parseESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn uri_try_parse(
    ret: *mut StatusWithUri,
    len: usize,
    data: *const u8,
) -> *mut StatusWithUri {
    let mut local = MaybeUninit::<Uri>::uninit();
    // SAFETY: same contract. `local` stays in place, and is constructed when it is read.
    unsafe {
        let text = StringView { len, data }.as_bytes();
        let guard = Uri::construct(local.as_mut_ptr(), text); // Throws
        let uri = local.assume_init_mut();
        let status = if uri.scheme.as_bytes().is_empty() {
            bad_url(c"URL missing scheme: %1", text) // Throws
        } else if uri.auth.as_bytes().is_empty() {
            bad_url(c"URL missing server: %1", text) // Throws
        } else {
            Status::OK
        };
        let ok = status.is_ok();
        (&raw mut (*ret).status).write(status);
        (&raw mut (*ret).engaged).write(ok);
        if ok {
            let value = (&raw mut (*ret).value).cast::<StdString>();
            for i in 0..5 {
                StdString::move_construct(value.add(i), (&raw mut *uri).cast::<StdString>().add(i));
            }
        }
        drop(guard);
    }
    ret
}

/// `static Uri Uri::parse(std::string_view)`.
///
/// # Safety
/// `ret` must be writable, and `len` bytes readable at `data`.
#[export_name = "_ZN5realm4util3Uri5parseESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn uri_parse(ret: *mut Uri, len: usize, data: *const u8) -> *mut Uri {
    let mut parsed = CxxObj::<{ size_of::<StatusWithUri>() / 8 }>::new();
    // SAFETY: same contract. The guard has room for the object, which stays in place.
    unsafe {
        uri_try_parse(parsed.ptr().cast(), len, data); // Throws
        parsed.constructed(|parsed| core::ptr::drop_in_place(parsed.cast::<StatusWithUri>()));
        let result = &*parsed.ptr().cast::<StatusWithUri>();
        if !result.status.is_ok() {
            throw_status(&result.status);
        }
        if !result.engaged {
            terminate(c"Assertion failed: m_value".as_ptr().cast(), STATUS_WITH_HPP.as_ptr(), 100, &mut [0; 2]);
        }
        let mut copy = UriGuard { uri: ret, len: 0 };
        for part in result.value.assume_init_ref().parts() {
            copy.construct_part(part.as_bytes()); // Throws
        }
        copy.release();
        parsed.destroy();
    }
    ret
}

impl Drop for StatusWithUri {
    /// `~StatusWith<Uri>()`: the value, then the status.
    fn drop(&mut self) {
        if self.engaged {
            // SAFETY: the value is constructed.
            unsafe { Uri::destroy(self.value.as_mut_ptr()) }
        }
    }
}

/// `throw Exception(status);`
#[cold]
fn throw_status(status: &Status) -> ! {
    // SAFETY: the storage has the size of the exception that is built in it, and the typeinfo
    // and destructor are those of its class. The constructor moves the copy of the status.
    unsafe {
        let e = PendingException::new(L::Exception_SIZE);
        exception_from_status_c1(e.ptr(), status.clone().as_mut_ptr());
        e.throw(Exception::TI.as_ptr().cast(), Exception::d1)
    }
}

/// `void Uri::set_scheme(const std::string&)`.
#[export_name = "_ZN5realm4util3Uri10set_schemeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn uri_set_scheme(this: &mut Uri, val: &StdString) {
    if let Some((last, name)) = val.as_bytes().split_last() {
        if *last != b':' {
            throw_util_invalid_argument(c"URI scheme part must have a trailing ':'");
        }
        // The C++ searches in a `substr`, which can allocate.
        let bad = with_string(name, |name| find_first_of(name.as_bytes(), b":/?#") != name.as_bytes().len()); // Throws
        if bad {
            throw_util_invalid_argument(
                c"URI scheme part must not contain '/', '?' or '#', nor may it contain more than one ':'",
            );
        }
    }
    this.scheme.copy_assign(val); // Throws
}

/// `void Uri::set_auth(const std::string&)`.
#[export_name = "_ZN5realm4util3Uri8set_authERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn uri_set_auth(this: &mut Uri, val: &StdString) {
    if !val.as_bytes().is_empty() {
        let Some(auth) = val.as_bytes().strip_prefix(b"//") else {
            throw_util_invalid_argument(c"URI authority part must have '//' as a prefix");
        };
        if find_first_of(auth, b"/?#") != auth.len() {
            throw_util_invalid_argument(
                c"URI authority part must not contain '?' or '#', nor may it contain '/' beyond the two in the prefix",
            );
        }
    }
    this.auth.copy_assign(val); // Throws
}

/// `void Uri::set_path(const std::string&)`.
#[export_name = "_ZN5realm4util3Uri8set_pathERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn uri_set_path(this: &mut Uri, val: &StdString) {
    let path = val.as_bytes();
    if find_first_of(path, b"?#") != path.len() {
        throw_util_invalid_argument(c"URI path part must not contain '?' or '#'");
    }
    this.path.copy_assign(val); // Throws
}

/// `void Uri::set_query(const std::string&)`.
#[export_name = "_ZN5realm4util3Uri9set_queryERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn uri_set_query(this: &mut Uri, val: &StdString) {
    if !val.as_bytes().is_empty() {
        let Some(query) = val.as_bytes().strip_prefix(b"?") else {
            throw_util_invalid_argument(c"URI query string must have a leading '?'");
        };
        if query.contains(&b'#') {
            throw_util_invalid_argument(c"URI query string must not contain '#'");
        }
    }
    this.query.copy_assign(val); // Throws
}

/// `void Uri::set_frag(const std::string&)`.
#[export_name = "_ZN5realm4util3Uri8set_fragERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn uri_set_frag(this: &mut Uri, val: &StdString) {
    if val.as_bytes().first().is_some_and(|c| *c != b'#') {
        throw_util_invalid_argument(c"Fragment identifier must have a leading '#'");
    }
    this.frag.copy_assign(val); // Throws
}

/// `void Uri::canonicalize()`: clears the parts that are only delimiters.
#[export_name = "_ZN5realm4util3Uri12canonicalizeEv"]
pub extern "C" fn uri_canonicalize(this: &mut Uri) {
    let clear_if = |part: &mut StdString, len: usize| {
        if part.as_bytes().len() == len {
            part.clear();
        }
    };
    clear_if(&mut this.scheme, 1);
    clear_if(&mut this.auth, 2);
    if this.path.as_bytes().is_empty() && !(this.scheme.as_bytes().is_empty() && this.auth.as_bytes().is_empty()) {
        this.path.push(b'/');
    }
    clear_if(&mut this.query, 1);
    clear_if(&mut this.frag, 1);
}

/// `bool Uri::get_auth(std::string& userinfo, std::string& host, std::string& port) const`.
///
/// Panics if the authority does not have its `//`, which the C++ asserts.
#[export_name = "_ZNK5realm4util3Uri8get_authERNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_S8_"]
pub extern "C-unwind" fn uri_get_auth(
    this: &Uri,
    userinfo: &mut StdString,
    host: &mut StdString,
    port: &mut StdString,
) -> bool {
    if this.auth.as_bytes().is_empty() {
        return false;
    }
    let auth = &this.auth.as_bytes()[2..];
    let assign_copy = |dst: &mut StdString, part: &[u8]| with_string(part, |copy| dst.move_assign(copy)); // Throws
    with_string(b"", |userinfo_2| {
        with_string(b"", |host_2| {
            with_string(b"", |port_2| {
                let mut rest = auth;
                if let Some(at) = auth.iter().position(|&c| c == b'@') {
                    assign_copy(userinfo_2, &auth[..at]);
                    rest = &auth[at + 1..];
                }
                // The C++ searches in a `substr`, which can allocate.
                let colon = with_string(rest, |rest| rest.as_bytes().iter().rposition(|&c| c == b':'));
                if let Some(colon) = colon {
                    assign_copy(port_2, &rest[colon + 1..]);
                    rest = &rest[..colon];
                }
                assign_copy(host_2, rest);
                userinfo.move_assign(userinfo_2);
                host.move_assign(host_2);
                port.move_assign(port_2);
            });
        });
    });
    true
}

/// `is_unreserved` (unnamed namespace)
fn is_unreserved(ch: u8) -> bool {
    isalnum(ch.into()) != 0 || b"-._~".contains(&ch)
}

fn decode_char(ch: u8) -> Option<u8> {
    match ch {
        b'0'..=b'9' => Some(ch - b'0'),
        b'A'..=b'F' => Some(10 + (ch - b'A')),
        b'a'..=b'f' => Some(10 + (ch - b'a')),
        _ => None,
    }
}

/// `std::string util::uri_percent_encode(const std::string&)`.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
#[export_name = "_ZN5realm4util18uri_percent_encodeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn uri_percent_encode(ret: *mut StdString, unescaped: &StdString) -> *mut StdString {
    // SAFETY: same contract.
    unsafe {
        ostringstream_str_of(ret, |out| {
            out.ios().set_fill(b'0'); // Throws
            out.ios().set_flags(L::IosFmt_basefield, L::IosFmt_hex);
            for &ch in unescaped.as_bytes() {
                if is_unreserved(ch) {
                    out.put(ch); // Throws
                } else {
                    out.ios().set_flags(0, L::IosFmt_uppercase);
                    out.put(b'%'); // Throws
                    out.ios().set_width(2);
                    out.int(ch.into()); // Throws
                    out.ios().set_flags(L::IosFmt_uppercase, 0);
                }
            }
        });
    }
    ret
}

/// `throw util::runtime_error("Invalid character in escaped string: " + escaped)`
#[cold]
fn throw_invalid_escape(escaped: &[u8]) -> ! {
    const PREFIX: &[u8] = b"Invalid character in escaped string: ";
    // SAFETY: the storage has the size of the exception, which is constructed when it is thrown.
    unsafe {
        let e = PendingException::new(L::UtilRuntimeError_SIZE);
        with_string(b"", |what| {
            what.reserve(PREFIX.len() + escaped.len()); // Throws
            what.append(PREFIX);
            what.append(escaped);
            util_runtime_error_ctor_string(e.ptr(), (&raw const *what).cast()); // Throws
        });
        throw_constructed_util_runtime_error(e)
    }
}

/// `std::string util::uri_percent_decode(const std::string&)`.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
#[export_name = "_ZN5realm4util18uri_percent_decodeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn uri_percent_decode(ret: *mut StdString, escaped: &StdString) -> *mut StdString {
    let escaped = escaped.as_bytes();
    // SAFETY: same contract.
    unsafe {
        ostringstream_str_of(ret, |out| {
            let mut rest = escaped;
            while let Some((&ch, tail)) = rest.split_first() {
                if ch == b'%' {
                    let [high, low, tail @ ..] = tail else { throw_invalid_escape(escaped) };
                    let (Some(high), Some(low)) = (decode_char(*high), decode_char(*low)) else {
                        throw_invalid_escape(escaped)
                    };
                    out.put(high * 16 + low); // Throws
                    rest = tail;
                } else if is_unreserved(ch) {
                    out.put(ch); // Throws
                    rest = tail;
                } else {
                    throw_invalid_escape(escaped);
                }
            }
        });
    }
    ret
}
