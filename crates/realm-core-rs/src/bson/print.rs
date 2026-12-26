//! `operator<<(std::ostream&, const Bson&)` (canonical extended JSON),
//! `Bson::to_string()` and `Bson::toJson()`.
//!
//! The stream is the caller's (or a libstdc++ `std::stringstream`), written
//! through libstdc++'s own inserters in the C++'s call order, so the
//! stringbuf grows identically. The C++ prints from copies: a document or
//! array value is copied (`static_cast<BsonDocument>(b)`), each document
//! entry is returned by value, and strings and keys go through a temporary
//! `nlohmann::json` and its `dump()`; all of those allocations are mirrored,
//! including the end-of-full-expression destruction order of temporaries.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::exc::{concat, throw_type_error, Slot, Temp};
use super::value::*;
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new, CxxObj};
use crate::object_id::{to_string as object_id_to_string, ObjectIdV};
use crate::to_string::{
    ostream_insert, ostream_insert_double, ostream_insert_long, ostream_insert_ulong, release_stringstream_buf,
    stringstream_ctor, stringstream_str, Ostream, STRINGSTREAM_WORDS,
};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use crate::libstdcxx::StdString;
use core::pin::{pin, Pin};
use core::mem::MaybeUninit;
use crate::base64::base64_encode;
use crate::bson_regex::{regex_option_insert, regex_options, regex_pattern};
use crate::decimal128::{
    eq as decimal128_eq, is_nan as decimal128_is_nan, to_string as decimal128_to_string,
};
use crate::uuid::{to_base64 as uuid_to_base64, UuidV};

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNSolsEi"]
    fn ostream_insert_int(out: *mut Ostream, v: i32) -> *mut Ostream;
    #[link_name = "_ZStlsISt11char_traitsIcEERSt13basic_ostreamIcT_ES5_c"]
    fn ostream_insert_char(out: *mut Ostream, c: i32) -> *mut Ostream;
}

/// A live `std::ostream` that the printer writes to.
#[derive(Clone, Copy)]
struct Out(*mut Ostream);
impl Out {
    /// # Safety
    ///
    /// `p` is a constructed `std::ostream` that stays alive, and is not
    /// written by anything else, while the `Out` (or a copy) is used.
    unsafe fn new(p: *mut Ostream) -> Out {
        Out(p)
    }
    fn lit(self, s: &[u8]) {
        // SAFETY: `self.0` is a live stream (`Out::new`); the inserter reads
        // `s.len()` bytes of `s`.
        unsafe { ostream_insert(self.0, s.as_ptr(), s.len() as isize) };
    }
    fn chr(self, c: u8) {
        // SAFETY: `self.0` is a live stream (`Out::new`).
        unsafe { ostream_insert_char(self.0, c as i8 as i32) };
    }
    fn int(self, v: i32) {
        // SAFETY: `self.0` is a live stream (`Out::new`).
        unsafe { ostream_insert_int(self.0, v) };
    }
    fn long(self, v: i64) {
        // SAFETY: `self.0` is a live stream (`Out::new`).
        unsafe { ostream_insert_long(self.0, v) };
    }
    fn ulong(self, v: u64) {
        // SAFETY: `self.0` is a live stream (`Out::new`).
        unsafe { ostream_insert_ulong(self.0, v) };
    }
    fn double(self, v: f64) {
        // SAFETY: `self.0` is a live stream (`Out::new`).
        unsafe { ostream_insert_double(self.0, v) };
    }
    /// `out.precision(p)`, returning the old precision.
    fn precision(self, p: i64) -> i64 {
        // SAFETY: `self.0` is a live stream (`Out::new`), so its vptr gives
        // the offset of its `ios_base`, whose `_M_precision` is an i64.
        unsafe {
            let prec = crate::global_key::ios_of(self.0).add(L::IosBase_M_precision).cast::<i64>();
            core::mem::replace(&mut *prec, p)
        }
    }
    /// `regex_option_insert(out, option)`
    fn regex_options(self, opt: i32) {
        // SAFETY: `self.0` is a live stream (`Out::new`); `opt` is read only.
        unsafe { regex_option_insert(self.0, &opt) };
    }
    /// A string built into a slot by `make`, streamed, then destroyed.
    fn built(self, make: impl FnOnce(Pin<&mut Slot>)) {
        let mut s = pin!(Slot::new());
        make(s.as_mut());
        self.lit(s.bytes());
        s.as_mut().dispose();
    }
}

// ---------------------------------------------------------------------------
// nlohmann::json(std::string).dump()
// ---------------------------------------------------------------------------

/// A temporary `nlohmann::json` holding a string: the 32-byte string object
/// (`create<string_t>`), then its copy-constructed buffer.
struct JsonStr(*mut StdString);
impl JsonStr {
    fn new(s: &[u8]) -> JsonStr {
        // SAFETY: `operator_new` returns a fresh 32-byte block (or throws),
        // freed by the guard if the string constructor throws; a string is
        // then constructed in it, owned by the `JsonStr`.
        unsafe {
            let p = operator_new(32);
            let guard = Block(p, 32);
            std_string_from_bytes(p, s);
            core::mem::forget(guard);
            JsonStr(p.cast())
        }
    }
    fn bytes(&self) -> &[u8] {
        // SAFETY: a live `JsonStr` owns a constructed heap string.
        unsafe { &*self.0 }.as_bytes()
    }
    /// `~basic_json()`: `json_value::destroy(string)`.
    fn destroy(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the block holds the constructed string from `new`,
            // destroyed and freed once (the pointer is cleared).
            unsafe {
                std_string_dispose(self.0.cast());
                operator_delete(self.0.cast(), 32);
            }
            self.0 = core::ptr::null_mut();
        }
    }
}
impl Drop for JsonStr {
    fn drop(&mut self) {
        self.destroy()
    }
}

/// The serializer's heap: the `make_shared<output_string_adapter>` control
/// block (32 bytes) and `indent_string(512, ' ')`; destroyed as the
/// serializer's members are (the indent string, then the adapter). Built in
/// place and never moved.
struct Serializer {
    cb: *mut u8,
    indent: MaybeUninit<[u64; 4]>,
    indent_live: bool,
}
impl Serializer {
    fn build(&mut self) {
        // SAFETY: a fresh 32-byte block for the control block, then a string
        // constructed in `indent`, which holds nothing yet.
        unsafe {
            self.cb = operator_new(32);
            std_string_from_bytes(self.indent.as_mut_ptr().cast(), &[b' '; 512]);
        }
        self.indent_live = true;
    }
}
impl Drop for Serializer {
    fn drop(&mut self) {
        // SAFETY: `indent` holds a constructed string while `indent_live`,
        // and `cb` is null or the 32-byte block from `build`.
        unsafe {
            if self.indent_live {
                std_string_dispose(self.indent.as_mut_ptr().cast());
            }
            if !self.cb.is_null() {
                operator_delete(self.cb, 32);
            }
        }
    }
}

const UTF8_ACCEPT: u8 = 0;
const UTF8_REJECT: u8 = 1;
#[rustfmt::skip]
static UTF8D: [u8; 400] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9,
    7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    8, 8, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2,
    0xA, 0x3, 0x3, 0x3, 0x3, 0x3, 0x3, 0x3, 0x3, 0x3, 0x3, 0x3, 0x3, 0x4, 0x3, 0x3,
    0xB, 0x6, 0x6, 0x6, 0x5, 0x8, 0x8, 0x8, 0x8, 0x8, 0x8, 0x8, 0x8, 0x8, 0x8, 0x8,
    0x0, 0x1, 0x2, 0x3, 0x5, 0x8, 0x7, 0x1, 0x1, 0x1, 0x4, 0x6, 0x1, 0x1, 0x1, 0x1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1, 1, 1, 1, 1, 0, 1, 0, 1, 1, 1, 1, 1, 1,
    1, 2, 1, 1, 1, 1, 1, 2, 1, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 2, 1, 1, 1, 1, 1, 1, 1, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 3, 1, 3, 1, 1, 1, 1, 1, 1,
    1, 3, 1, 1, 1, 1, 1, 3, 1, 3, 1, 1, 1, 1, 1, 1, 1, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
];

/// `serializer::decode`
fn decode(state: &mut u8, codep: &mut u32, byte: u8) -> u8 {
    let ty = UTF8D[byte as usize];
    *codep = if *state != UTF8_ACCEPT {
        (byte as u32 & 0x3f) | (*codep << 6)
    } else {
        (0xffu32 >> ty) & byte as u32
    };
    *state = UTF8D[256 + *state as usize * 16 + ty as usize];
    *state
}

/// `serializer::hex_bytes(byte)`
fn hex_bytes(byte: u8) -> [u8; 2] {
    const H: &[u8; 16] = b"0123456789ABCDEF";
    [H[(byte / 16) as usize], H[(byte % 16) as usize]]
}

/// `serializer::dump_escaped(s, ensure_ascii = false)` with the strict
/// error handler, writing to `result` (`write_characters` = append).
fn dump_escaped(mut result: Pin<&mut Slot>, s: &[u8]) {
    let mut buf = [0u8; 512];
    let mut codepoint = 0u32;
    let mut state = UTF8_ACCEPT;
    let mut bytes = 0usize;
    for (i, &byte) in s.iter().enumerate() {
        match decode(&mut state, &mut codepoint, byte) {
            UTF8_ACCEPT => {
                let esc = match codepoint {
                    0x08 => Some(b'b'),
                    0x09 => Some(b't'),
                    0x0A => Some(b'n'),
                    0x0C => Some(b'f'),
                    0x0D => Some(b'r'),
                    0x22 => Some(b'"'),
                    0x5C => Some(b'\\'),
                    _ => None,
                };
                if let Some(e) = esc {
                    buf[bytes] = b'\\';
                    buf[bytes + 1] = e;
                    bytes += 2;
                } else if codepoint <= 0x1f {
                    // snprintf("\\u%04x", codepoint)
                    const H: &[u8; 16] = b"0123456789abcdef";
                    let c = codepoint as u16;
                    buf[bytes..bytes + 6].copy_from_slice(&[
                        b'\\',
                        b'u',
                        H[(c >> 12) as usize & 15],
                        H[(c >> 8) as usize & 15],
                        H[(c >> 4) as usize & 15],
                        H[c as usize & 15],
                    ]);
                    bytes += 6;
                } else {
                    buf[bytes] = byte;
                    bytes += 1;
                }
                if 512 - bytes < 13 {
                    result.as_mut().append(&buf[..bytes]);
                    bytes = 0;
                }
            }
            UTF8_REJECT => {
                // concat("invalid UTF-8 byte at index ", std::to_string(i),
                // ": 0x", hex_bytes(byte)): the short temporaries are
                // local strings.
                let mut ib = [0u8; 20];
                let idx = utoa(i as u64, &mut ib);
                let hex = hex_bytes(byte);
                throw_concat(&[b"invalid UTF-8 byte at index ", idx, b": 0x", &hex]);
            }
            _ => {
                buf[bytes] = byte;
                bytes += 1;
            }
        }
    }
    if state == UTF8_ACCEPT {
        if bytes > 0 {
            result.as_mut().append(&buf[..bytes]);
        }
    } else {
        let hex = hex_bytes(*s.last().unwrap());
        throw_concat(&[b"incomplete UTF-8 string; last byte: 0x", &hex]);
    }
}

/// `JSON_THROW(type_error::create(316, concat(parts...), nullptr))`
fn throw_concat(parts: &[&[u8]]) -> ! {
    let mut what = pin!(Temp::unbuilt());
    // SAFETY: `what` is unbuilt storage that `concat` constructs a string in;
    // it is not moved before it is read.
    unsafe {
        concat(what.as_mut().p(), parts);
        throw_type_error(316, what.bytes())
    }
}

fn utoa(v: u64, buf: &mut [u8; 20]) -> &[u8] {
    let mut i = buf.len();
    let mut v = v;
    loop {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    &buf[i..]
}

/// `basic_json::dump()` of a string value, built in `result` (NRVO: the
/// slot is armed first, so it is destroyed if the dump throws).
fn dump_string(mut result: Pin<&mut Slot>, s: &[u8]) {
    result.as_mut().build(b"");
    let mut ser = Serializer { cb: core::ptr::null_mut(), indent: MaybeUninit::uninit(), indent_live: false };
    ser.build();
    result.as_mut().push(b'"');
    dump_escaped(result.as_mut(), s);
    result.as_mut().push(b'"');
    ser.destroy();
}

/// `out << nlohmann::json(s).dump()`: the dump result dies first, then the
/// json.
fn json_string(out: Out, s: &[u8]) {
    let mut j = JsonStr::new(s);
    let mut r = pin!(Slot::new());
    dump_string(r.as_mut(), j.bytes());
    out.lit(r.bytes());
    r.as_mut().dispose();
    j.destroy();
}

impl Serializer {
    /// Destroy now (in place), leaving nothing for `Drop`.
    fn destroy(&mut self) {
        // SAFETY: as in `Drop`; both are cleared so they are freed once.
        unsafe {
            if self.indent_live {
                self.indent_live = false;
                std_string_dispose(self.indent.as_mut_ptr().cast());
            }
            if !self.cb.is_null() {
                operator_delete(self.cb, 32);
                self.cb = core::ptr::null_mut();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// operator<<
// ---------------------------------------------------------------------------

/// `std::ostream& operator<<(std::ostream&, const Bson&)`
///
/// # Safety
///
/// `out` is a constructed `std::ostream` and `b` a constructed `Bson`, both
/// live for the call.
#[export_name = "_ZN5realm4bsonlsERSoRKNS0_4BsonE"]
pub unsafe extern "C-unwind" fn bson_insert(out: *mut Ostream, b: *const u8) -> *mut Ostream {
    // SAFETY: the caller guarantees both objects.
    insert(unsafe { Out::new(out) }, unsafe { &*b.cast::<Bson>() });
    out
}

fn insert(out: Out, b: &Bson) {
    match b.view() {
        View::Null => out.lit(b"null"),
        View::Int32(v) => {
            out.lit(b"{");
            out.lit(b"\"$numberInt\"");
            out.lit(b":");
            out.chr(b'"');
            out.int(v);
            out.chr(b'"');
            out.lit(b"}");
        }
        View::Int64(v) => {
            out.lit(b"{");
            out.lit(b"\"$numberLong\"");
            out.lit(b":");
            out.chr(b'"');
            out.long(v);
            out.chr(b'"');
            out.lit(b"}");
        }
        View::Bool(v) => out.lit(if v { &b"true"[..] } else { &b"false"[..] }),
        View::Double(d) => {
            out.lit(b"{");
            out.lit(b"\"$numberDouble\"");
            out.lit(b":");
            out.chr(b'"');
            if d.is_nan() {
                out.lit(b"NaN");
            } else if d == f64::INFINITY {
                out.lit(b"Infinity");
            } else if d == -f64::INFINITY {
                out.lit(b"-Infinity");
            } else {
                // PrecisionGuard(out, max_digits10)
                let guard = PrecisionGuard(out, out.precision(17));
                out.double(d);
                drop(guard);
            }
            out.chr(b'"');
            out.lit(b"}");
        }
        View::String(v) => json_string(out, v),
        View::Binary(data) => {
            let mut enc = pin!(Slot::new());
            enc.as_mut().build(b"");
            let buf = enc.as_mut().resize(4 * data.len().div_ceil(3), 0);
            // SAFETY: `buf` is the string's buffer of `buf.len()` bytes, the
            // exact encoded length of `data`.
            unsafe { base64_encode(data.as_ptr(), data.len(), buf.as_mut_ptr(), buf.len()) };
            out.lit(b"{\"$binary\":{\"base64\":\"");
            out.lit(enc.bytes());
            out.lit(b"\",\"subType\":\"00\"}}");
            enc.as_mut().dispose();
        }
        View::Timestamp([t, i]) => {
            out.lit(b"{\"$timestamp\":{\"t\":");
            out.ulong(t as u64);
            out.lit(b",\"i\":");
            out.ulong(i as u64);
            out.lit(b"}}");
        }
        View::Datetime(ts) => {
            out.lit(b"{\"$date\":{\"$numberLong\":\"");
            // (secs * 1000) + nanos / 1000000, wrapping like the C++'s
            // 64-bit arithmetic.
            out.long(ts.seconds.wrapping_mul(1000).wrapping_add((ts.nanoseconds / 1_000_000) as i64));
            out.lit(b"\"}}");
        }
        View::ObjectId(bytes) => {
            let oid = ObjectIdV { bytes };
            out.lit(b"{");
            out.lit(b"\"$oid\"");
            out.lit(b":");
            out.chr(b'"');
            // SAFETY: `to_string` constructs its result in the unbuilt slot
            // (or throws, leaving nothing), which is then armed.
            out.built(|mut s: Pin<&mut Slot>| unsafe {
                object_id_to_string(s.as_mut().p(), &oid);
                s.as_mut().arm();
            });
            out.chr(b'"');
            out.lit(b"}");
        }
        View::Decimal128(d) => {
            out.lit(b"{");
            out.lit(b"\"$numberDecimal\"");
            out.lit(b":");
            out.chr(b'"');
            if decimal_is_nan(&d) {
                out.lit(b"NaN");
            } else if decimal_eq(&d, &decimal_from(b"Infinity\0")) {
                out.lit(b"Infinity");
            } else if decimal_eq(&d, &decimal_from(b"-Infinity\0")) {
                out.lit(b"-Infinity");
            } else {
                // SAFETY: `to_string` constructs its result in the unbuilt
                // slot (or throws, leaving nothing), which is then armed.
                out.built(|mut s: Pin<&mut Slot>| unsafe {
                    decimal128_to_string(s.as_mut().p(), &d);
                    s.as_mut().arm();
                });
            }
            out.chr(b'"');
            out.lit(b"}");
        }
        View::Regex { pattern, options } => {
            // const RegularExpression& regex = static_cast<RegularExpression>(b)
            let mut re = RegexCopy([0; 5], false);
            re.build(pattern, options);
            out.lit(b"{\"$regularExpression\":{\"pattern\":\"");
            let mut pat = pin!(Slot::new());
            // SAFETY: `re` is a constructed `RegularExpression`; `pattern()`
            // constructs its result in the unbuilt slot, which is then armed.
            unsafe {
                regex_pattern(pat.as_mut().p(), re.p());
                pat.as_mut().arm();
            }
            out.lit(pat.bytes());
            out.lit(b"\",\"options\":\"");
            // SAFETY: `re` is a constructed `RegularExpression`.
            out.regex_options(unsafe { regex_options(re.p()) });
            out.lit(b"\"}}");
            pat.as_mut().dispose();
            re.destroy();
        }
        View::MaxKey => out.lit(b"{\"$maxKey\":1}"),
        View::MinKey => out.lit(b"{\"$minKey\":1}"),
        View::Document(src) => {
            let mut doc = DocGuard(DocCopy([0; DOC_SIZE / 8]), false);
            // SAFETY: `src` is a constructed document; `doc` holds nothing.
            unsafe { doc.0.of((src as *const Document).cast()) };
            doc.1 = true;
            // SAFETY: `doc` holds the constructed copy until `destroy` below,
            // and is not otherwise touched while `d` is used.
            let d = unsafe { &*doc.0.p().cast::<Document>() };
            out.lit(b"{");
            for i in 0..d.len() {
                // `*it`: `auto key = m_keys[idx]; return {key, m_map.at(key)};`
                let mut e = Entry::new();
                {
                    let mut key = pin!(Slot::new());
                    key.as_mut().build(d.key(i));
                    e.set_key(key.bytes());
                    e.set_value(d.at(key.bytes()));
                    key.as_mut().dispose();
                }
                if i != 0 {
                    out.chr(b',');
                }
                let mut j = JsonStr::new(e.key());
                let mut r = pin!(Slot::new());
                dump_string(r.as_mut(), j.bytes());
                out.lit(r.bytes());
                out.chr(b':');
                insert(out, e.value());
                r.as_mut().dispose();
                j.destroy();
                e.destroy();
            }
            out.lit(b"}");
            doc.destroy();
        }
        View::Array(src) => {
            let mut arr = ArrGuard(ArrCopy([0; 3]), false);
            // SAFETY: `src` is a constructed array; `arr` holds nothing.
            unsafe { arr.0.of((src as *const Array).cast()) };
            arr.1 = true;
            // SAFETY: `arr` holds the constructed copy until `destroy` below.
            let a = unsafe { &*arr.0.p().cast::<Array>() }.as_slice();
            out.lit(b"[");
            for (i, v) in a.iter().enumerate() {
                if i != 0 {
                    out.chr(b',');
                }
                insert(out, v);
            }
            out.lit(b"]");
            arr.destroy();
        }
        View::Uuid(bytes) => {
            let u = UuidV { bytes };
            out.lit(b"{\"$binary\":{\"base64\":\"");
            // SAFETY: `to_base64` constructs its result in the unbuilt slot
            // (or throws, leaving nothing), which is then armed.
            out.built(|mut s: Pin<&mut Slot>| unsafe {
                uuid_to_base64(s.as_mut().p(), &u);
                s.as_mut().arm();
            });
            out.lit(b"\",\"subType\":\"04\"}}");
        }
        View::Other => {}
    }
}

fn decimal_is_nan(d: &Decimal128) -> bool {
    // SAFETY: `is_nan` reads the value only.
    unsafe { decimal128_is_nan(d) }
}
fn decimal_eq(a: &Decimal128, b: &Decimal128) -> bool {
    // SAFETY: `operator==` reads both values only.
    unsafe { decimal128_eq(a, b) }
}
/// `Decimal128(StringData(s))`; `s` ends with a NUL that is not counted.
fn decimal_from(s: &[u8]) -> Decimal128 {
    let mut d = Decimal128 { w: [0; 2] };
    let init = crate::types::StringData { data: s.as_ptr(), size: s.len() - 1 };
    // SAFETY: the constructor writes `d` and reads `init.size` bytes of `s`.
    unsafe { crate::decimal128::ctor_string_c1(&mut d, init) };
    d
}

struct PrecisionGuard(Out, i64);
impl Drop for PrecisionGuard {
    fn drop(&mut self) {
        self.0.precision(self.1);
    }
}

/// A stack `RegularExpression` copy (pattern string, then options), built
/// in place and never moved.
struct RegexCopy([u64; 5], bool);
impl RegexCopy {
    fn build(&mut self, pattern: &[u8], options: i32) {
        self.destroy();
        // SAFETY: the copy holds no string, so its first 32 bytes are free
        // string storage.
        unsafe { std_string_from_bytes(self.p(), pattern) };
        self.1 = true;
        self.0[4] = options as u32 as u64;
    }
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    fn destroy(&mut self) {
        if self.1 {
            self.1 = false;
            // SAFETY: the pattern string is constructed while `self.1`.
            unsafe { std_string_dispose(self.p()) }
        }
    }
}
impl Drop for RegexCopy {
    fn drop(&mut self) {
        self.destroy()
    }
}

struct DocGuard(DocCopy, bool);
impl DocGuard {
    fn destroy(&mut self) {
        if self.1 {
            self.1 = false;
            // SAFETY: the copy is constructed while `self.1`.
            unsafe { doc_destroy(self.0.p()) }
        }
    }
}
impl Drop for DocGuard {
    fn drop(&mut self) {
        self.destroy()
    }
}
struct ArrGuard(ArrCopy, bool);
impl ArrGuard {
    fn destroy(&mut self) {
        if self.1 {
            self.1 = false;
            // SAFETY: the copy is constructed while `self.1`.
            unsafe { arr_destroy(self.0.p()) }
        }
    }
}
impl Drop for ArrGuard {
    fn drop(&mut self) {
        self.destroy()
    }
}

/// `std::pair<std::string, Bson>` returned by `IndexedMap::operator[](idx)`;
/// destroyed value first, then key. Built in place and never moved.
struct Entry {
    key: MaybeUninit<StdString>,
    val: MaybeUninit<Bson>,
    key_live: bool,
    val_live: bool,
}
impl Entry {
    fn new() -> Entry {
        Entry { key: MaybeUninit::uninit(), val: MaybeUninit::uninit(), key_live: false, val_live: false }
    }
    fn set_key(&mut self, k: &[u8]) {
        assert!(!self.key_live);
        // SAFETY: the key storage holds nothing.
        unsafe { std_string_from_bytes(self.key.as_mut_ptr().cast(), k) };
        self.key_live = true;
    }
    fn set_value(&mut self, v: &Bson) {
        assert!(!self.val_live);
        // SAFETY: the value storage holds nothing; `v` is constructed.
        unsafe { bson_copy_construct(self.val.as_mut_ptr().cast(), (v as *const Bson).cast()) };
        self.val_live = true;
    }
    fn key(&self) -> &[u8] {
        assert!(self.key_live);
        // SAFETY: the key is constructed while `key_live`.
        unsafe { self.key.assume_init_ref() }.as_bytes()
    }
    fn value(&self) -> &Bson {
        assert!(self.val_live);
        // SAFETY: the value is constructed while `val_live`.
        unsafe { self.val.assume_init_ref() }
    }
    fn destroy(&mut self) {
        // SAFETY: each member is constructed while its flag is set, and is
        // destroyed once (the flag is cleared).
        unsafe {
            if self.val_live {
                self.val_live = false;
                bson_destroy(self.val.as_mut_ptr().cast());
            }
            if self.key_live {
                self.key_live = false;
                std_string_dispose(self.key.as_mut_ptr().cast());
            }
        }
    }
}
impl Drop for Entry {
    fn drop(&mut self) {
        self.destroy()
    }
}

/// `std::stringstream s; s << *this; return s.str();`
///
/// # Safety
///
/// `ret` is writable `std::string` storage holding nothing, and `this` a
/// constructed `Bson`.
unsafe fn to_string_impl(ret: *mut u8, this: *const u8) -> *mut u8 {
    let mut guard = CxxObj::<STRINGSTREAM_WORDS>::new();
    let ss = guard.ptr();
    // SAFETY: `ss` is stringstream-sized storage, destroyed by the guard once
    // constructed; `ret` and `this` are as the caller guarantees.
    unsafe {
        stringstream_ctor(ss);
        guard.constructed(crate::to_string::destroy_stringstream);
        bson_insert(ss.add(L::StdStringstream_ostream), this);
        stringstream_str(ret, ss);
        release_stringstream_buf(ss);
    }
    ret
}

/// `std::string Bson::to_string() const`
///
/// # Safety
///
/// As [`to_string_impl`].
#[export_name = "_ZNK5realm4bson4Bson9to_stringB5cxx11Ev"]
pub unsafe extern "C-unwind" fn bson_to_string(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller's guarantees are those of `to_string_impl`.
    unsafe { to_string_impl(ret, this) }
}
/// `std::string Bson::toJson() const`
///
/// # Safety
///
/// As [`to_string_impl`].
#[export_name = "_ZNK5realm4bson4Bson6toJsonB5cxx11Ev"]
pub unsafe extern "C-unwind" fn bson_to_json(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller's guarantees are those of `to_string_impl`.
    unsafe { to_string_impl(ret, this) }
}
