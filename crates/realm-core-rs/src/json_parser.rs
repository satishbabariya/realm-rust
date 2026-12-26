//! Port of `upstream/src/realm/util/json_parser.cpp`: the
//! `JSONParser::ErrorCategory` (vtable, RTTI, destructors, `name`,
//! `message`), the `JSONParser::error_category` object,
//! `make_error_condition(JSONParser::Error)` and
//! `JSONParser::Event::unescape_string`.
//!
//! `ErrorCategory` is a named class, so its vtable / typeinfo / typeinfo name
//! and D0/D1/D2 are exported (this object is their only emitter).
//! `error_category` is constant-initialized (constexpr `error_category`
//! ctor); the C++ object also registers its destructor with `__cxa_atexit` from
//! `.init_array`. As in misc_ext_errors.rs that exit-time vptr reset is not
//! mirrored: it is unobservable and Rust has no static constructor here.
//!
//! `unescape_string` keeps the oracle's quirks: a surrogate pair combines as
//! `(hi & 0x3ff) << 10 | (lo & 0x3ff)` (no `+ 0x10000`), the hex test is
//! `isxdigit` of the "C" locale, an invalid `\u` escape writes
//! `\u` and continues with the following characters as plain text, and a
//! trailing lone backslash is dropped. Its `REALM_ASSERT`s are compiled out.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};
use core::mem::MaybeUninit;

use crate::char_buffer::{span, span_mut};
use crate::error_category::{delete, destroy, typeinfo, vtable, Category, Slot};
use crate::terminate::terminate;
pub use crate::types::StringData;

const JSON_PARSER_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/util/json_parser.cpp\0");

#[export_name = "_ZTSN5realm4util10JSONParser13ErrorCategoryE"]
pub static TS_ERROR_CATEGORY: [u8; 41] = *b"N5realm4util10JSONParser13ErrorCategoryE\0";

#[export_name = "_ZTIN5realm4util10JSONParser13ErrorCategoryE"]
pub static TI_ERROR_CATEGORY: [Slot; 3] = typeinfo(match CStr::from_bytes_with_nul(&TS_ERROR_CATEGORY) {
    Ok(name) => name,
    Err(_) => panic!("the name ends with its only NUL"),
});

#[export_name = "_ZTVN5realm4util10JSONParser13ErrorCategoryE"]
pub static ERROR_CATEGORY_VTABLE: [Slot; 10] =
    vtable(&TI_ERROR_CATEGORY, error_category_d1, error_category_d0, error_category_name, error_category_message);

/// `JSONParser::error_category`
#[export_name = "_ZN5realm4util10JSONParser14error_categoryE"]
pub static ERROR_CATEGORY: Category = Category::new(&ERROR_CATEGORY_VTABLE);

#[export_name = "_ZNK5realm4util10JSONParser13ErrorCategory4nameEv"]
pub extern "C" fn error_category_name(_this: *const u8) -> *const c_char {
    c"realm::util::JSONParser::ErrorCategory".as_ptr()
}

/// D1 (= D2)
///
/// # Safety
/// `this` must be an `ErrorCategory` that is not used again.
#[export_name = "_ZN5realm4util10JSONParser13ErrorCategoryD1Ev"]
pub unsafe extern "C" fn error_category_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { destroy(this, &ERROR_CATEGORY_VTABLE) }
}

/// # Safety
/// As for [`error_category_d1`].
#[export_name = "_ZN5realm4util10JSONParser13ErrorCategoryD2Ev"]
pub unsafe extern "C" fn error_category_d2_export(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { error_category_d1(this) }
}

/// # Safety
/// As for [`error_category_d1`], and `this` must come from `operator new`.
#[export_name = "_ZN5realm4util10JSONParser13ErrorCategoryD0Ev"]
pub unsafe extern "C" fn error_category_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { delete(this, &ERROR_CATEGORY_VTABLE) }
}

/// `std::string message(int) const` (sret); other values are unreachable.
///
/// # Safety
/// `ret` must be writable for a `std::string`.
#[export_name = "_ZNK5realm4util10JSONParser13ErrorCategory7messageB5cxx11Ei"]
pub unsafe extern "C-unwind" fn error_category_message(ret: *mut u8, _this: *const u8, ec: i32) -> *mut u8 {
    let text: &[u8] = match ec {
        1 => b"unexpected token",
        2 => b"unexpected end of stream",
        // SAFETY: the strings end with a NUL, and the list of values is empty.
        _ => unsafe {
            terminate(c"Unreachable code".as_ptr().cast(), JSON_PARSER_CPP.as_ptr(), 68, &mut [0; 2])
        },
    };
    // SAFETY: same contract.
    unsafe { crate::unicode::std_string_from_bytes(ret, text) }; // Throws
    ret
}

/// `std::error_condition` returned in RAX (value) / RDX (category).
#[repr(C)]
pub struct ErrorCondition {
    value: i32,
    category: *const u8,
}

#[export_name = "_ZN5realm4util20make_error_conditionENS0_10JSONParser5ErrorE"]
pub extern "C" fn make_error_condition(e: i32) -> ErrorCondition {
    ErrorCondition { value: e, category: ERROR_CATEGORY.as_ptr() }
}

/// `JSONParser::Event`, as far as it is used here.
#[repr(C)]
pub struct Event {
    event_type: i32,
    /// The text of the token, as a `StringData`.
    range_data: *const u8,
    range_size: usize,
}

/// The code unit that starts `s` as four hex digits.
fn hex4(s: &[u8]) -> Option<u32> {
    s.get(..4)?.iter().try_fold(0, |unit, c| Some(unit << 4 | char::from(*c).to_digit(16)?))
}

/// The text written so far. The unescaped form is never longer than the escaped one, so
/// the buffer has room.
struct Output<'a> {
    buffer: &'a mut [MaybeUninit<u8>],
    size: usize,
}

impl Output<'_> {
    fn put(&mut self, c: u8) {
        self.buffer[self.size].write(c);
        self.size += 1;
    }

    /// Writes `utf32` as 1..6 bytes (pre-RFC 3629 UTF-8). The C++
    /// `REALM_ASSERT_EX(utf32 <= 0x7fffffff)` is compiled out.
    fn put_utf8(&mut self, utf32: u32) {
        let n = match utf32 {
            0..=0x7f => return self.put(utf32 as u8),
            0x80..=0x07ff => 2,
            0x0800..=0xffff => 3,
            0x1_0000..=0x1f_ffff => 4,
            0x20_0000..=0x3ff_ffff => 5,
            _ => 6,
        };
        // (0xfc << (6 - n)) | the top bits, truncated to char.
        self.put(((0xfcu32 << (6 - n)) | (utf32 >> (6 * (n - 1)))) as u8);
        for i in (0..n - 1).rev() {
            self.put((0x80 | (utf32 >> (6 * i) & 0x3f)) as u8);
        }
    }
}

/// The code point of the `\u` escape whose digits start `s`, and how much of `s` it
/// takes. `None` if the escape is not valid.
fn unicode_escape(s: &[u8]) -> Option<(u32, usize)> {
    let unit = hex4(s)?;
    match unit {
        0xd800..=0xdbff => {
            // Surrogate UTF-16
            let low = hex4(s[4..].strip_prefix(b"\\u")?)?;
            let pair = (unit & 0x3ff) << 10 | low & 0x3ff;
            (0xdc00..=0xdfff).contains(&low).then_some((pair, 10))
        }
        0xdc00..=0xdfff => None, // low surrogate without high surrogate
        _ => Some((unit, 4)),
    }
}

fn unescape(mut s: &[u8], out: &mut Output<'_>) {
    while let [c, rest @ ..] = s {
        s = rest;
        if *c != b'\\' {
            out.put(*c);
            continue;
        }
        let [c, rest @ ..] = s else { return };
        s = rest;
        match c {
            b'"' | b'\\' | b'/' => out.put(*c),
            b'b' => out.put(0x08),
            b'f' => out.put(0x0c),
            b'n' => out.put(b'\n'),
            b'r' => out.put(b'\r'),
            b't' => out.put(b'\t'),
            b'u' => match unicode_escape(s) {
                Some((utf32, n)) => {
                    out.put_utf8(utf32);
                    s = &s[n..];
                }
                None => {
                    // Invalid Unicode hex sequence, so don't unescape.
                    out.put(b'\\');
                    out.put(b'u');
                }
            },
            _ => {
                out.put(b'\\');
                out.put(*c);
            }
        }
    }
}

/// `StringData JSONParser::Event::unescape_string(char* buffer) const noexcept`
///
/// # Safety
/// The event must be a string whose text is still there. `buffer` must be writable for
/// the length of `escaped_string_value()`, and not overlap the text.
#[export_name = "_ZNK5realm4util10JSONParser5Event15unescape_stringEPc"]
pub unsafe extern "C" fn unescape_string(this: &Event, buffer: *mut u8) -> StringData {
    // SAFETY: same contract. The text of a string starts and ends with a quote.
    let (escaped, buffer) = unsafe {
        let size = this.range_size - 2;
        (span(this.range_data.add(1), size), span_mut(buffer, size))
    };
    let data = buffer.as_ptr().cast();
    let mut out = Output { buffer, size: 0 };
    unescape(escaped, &mut out);
    StringData { data, size: out.size }
}
