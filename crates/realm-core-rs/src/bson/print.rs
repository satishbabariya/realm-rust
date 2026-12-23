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

use super::exc::{concat, throw_type_error, Temp};
use super::value::*;
use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new, CxxObj};
use crate::serializer::{s_append, s_bytes, string_push_back};
use crate::to_string::{
    ostream_insert, ostream_insert_double, ostream_insert_long, ostream_insert_ulong, release_stringstream_buf,
    stringstream_ctor, stringstream_str, Ostream, STRINGSTREAM_WORDS,
};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::mem::MaybeUninit;

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNSolsEi"]
    fn ostream_insert_int(out: *mut Ostream, v: i32) -> *mut Ostream;
    #[link_name = "_ZStlsISt11char_traitsIcEERSt13basic_ostreamIcT_ES5_c"]
    fn ostream_insert_char(out: *mut Ostream, c: i32) -> *mut Ostream;
    #[link_name = "_ZNK5realm8ObjectId9to_stringB5cxx11Ev"]
    fn object_id_to_string(ret: *mut u8, oid: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm10Decimal1289to_stringB5cxx11Ev"]
    fn decimal128_to_string(ret: *mut u8, d: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm10Decimal1286is_nanEv"]
    fn decimal128_is_nan(d: *const u8) -> bool;
    #[link_name = "_ZNK5realm10Decimal128eqERKS0_"]
    fn decimal128_eq(a: *const u8, b: *const u8) -> bool;
    #[link_name = "_ZN5realm10Decimal128C1ENS_10StringDataE"]
    fn decimal128_from_sd(this: *mut u8, data: *const u8, size: usize);
    #[link_name = "_ZNK5realm4UUID9to_base64B5cxx11Ev"]
    fn uuid_to_base64(ret: *mut u8, u: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm4bson17RegularExpression7patternB5cxx11Ev"]
    fn regex_pattern(ret: *mut u8, re: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm4bson17RegularExpression7optionsEv"]
    fn regex_options(re: *const u8) -> i32;
    #[link_name = "_ZN5realm4bsonlsERSoRKNS0_17RegularExpression6OptionE"]
    fn regex_option_insert(out: *mut Ostream, o: *const i32) -> *mut Ostream;
    #[link_name = "_ZN5realm4util13base64_encodeENS0_4SpanIKcLm18446744073709551615EEENS1_IcLm18446744073709551615EEE"]
    fn base64_encode(in_p: *const u8, in_n: usize, out_p: *mut u8, out_n: usize) -> usize;
}
extern "C" {
    fn snprintf(buf: *mut u8, n: usize, fmt: *const u8, ...) -> i32;
}

/// Destroy a guard holding a live C++ object in place (`drop(x)` would move
/// it first, breaking a local string's self-pointer).
macro_rules! destroy {
    ($x:ident) => {{
        core::ptr::drop_in_place(&mut $x);
        core::mem::forget($x);
    }};
}

#[inline]
unsafe fn lit(out: *mut Ostream, s: &[u8]) {
    ostream_insert(out, s.as_ptr(), s.len() as isize);
}
#[inline]
unsafe fn chr(out: *mut Ostream, c: u8) {
    ostream_insert_char(out, c as i8 as i32);
}

/// A `std::string` result slot, armed for destruction only once the call
/// that builds it has returned (a throwing callee destroys its own result).
struct Slot([u64; 4], bool);
impl Slot {
    const fn new() -> Slot {
        Slot([0; 4], false)
    }
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    fn arm(&mut self) {
        self.1 = true;
    }
    unsafe fn bytes<'a>(&self) -> &'a [u8] {
        s_bytes(self.0.as_ptr().cast())
    }
    /// Destroy now (in place).
    unsafe fn dispose(&mut self) {
        if self.1 {
            self.1 = false;
            std_string_dispose(self.p());
        }
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        unsafe { self.dispose() }
    }
}

// ---------------------------------------------------------------------------
// nlohmann::json(std::string).dump()
// ---------------------------------------------------------------------------

/// A temporary `nlohmann::json` holding a string: the 32-byte string object
/// (`create<string_t>`), then its copy-constructed buffer.
struct JsonStr(*mut u8);
impl JsonStr {
    unsafe fn new(s: &[u8]) -> JsonStr {
        let p = operator_new(32);
        let guard = Block(p, 32);
        std_string_from_bytes(p, s);
        core::mem::forget(guard);
        JsonStr(p)
    }
    /// `~basic_json()`: `json_value::destroy(string)`.
    unsafe fn destroy(&mut self) {
        if !self.0.is_null() {
            std_string_dispose(self.0);
            operator_delete(self.0, 32);
            self.0 = core::ptr::null_mut();
        }
    }
}
impl Drop for JsonStr {
    fn drop(&mut self) {
        unsafe { self.destroy() }
    }
}

/// The serializer's heap: the `make_shared<output_string_adapter>` control
/// block (32 bytes) and `indent_string(512, ' ')`; destroyed as the
/// serializer's members are (the indent string, then the adapter).
struct Serializer {
    cb: *mut u8,
    indent: MaybeUninit<[u64; 4]>,
    indent_live: bool,
}
impl Drop for Serializer {
    fn drop(&mut self) {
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
unsafe fn dump_escaped(result: *mut u8, s: &[u8]) {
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
                    snprintf(buf.as_mut_ptr().add(bytes), 7, c"\\u%04x".as_ptr().cast(), codepoint as u16 as u32);
                    bytes += 6;
                } else {
                    buf[bytes] = byte;
                    bytes += 1;
                }
                if 512 - bytes < 13 {
                    s_append(result, &buf[..bytes]);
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
                let mut what = Temp::unbuilt();
                concat(what.p(), &[b"invalid UTF-8 byte at index ", idx, b": 0x", &hex]);
                throw_type_error(316, what.bytes());
            }
            _ => {
                buf[bytes] = byte;
                bytes += 1;
            }
        }
    }
    if state == UTF8_ACCEPT {
        if bytes > 0 {
            s_append(result, &buf[..bytes]);
        }
    } else {
        let hex = hex_bytes(*s.last().unwrap());
        let mut what = Temp::unbuilt();
        concat(what.p(), &[b"incomplete UTF-8 string; last byte: 0x", &hex]);
        throw_type_error(316, what.bytes());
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

/// `basic_json::dump()` of a string value into the uninitialized `result`
/// (NRVO: destroyed here only if the dump throws).
unsafe fn dump_string(result: &mut Slot, s: &[u8]) {
    std_string_from_bytes(result.p(), b"");
    result.arm();
    let mut ser = Serializer { cb: core::ptr::null_mut(), indent: MaybeUninit::uninit(), indent_live: false };
    ser.cb = operator_new(32);
    std_string_from_bytes(ser.indent.as_mut_ptr().cast(), &[b' '; 512]);
    ser.indent_live = true;
    string_push_back(result.p(), b'"');
    dump_escaped(result.p(), s);
    string_push_back(result.p(), b'"');
    destroy!(ser);
    result.1 = false; // ownership passes to the caller's slot
}

// ---------------------------------------------------------------------------
// operator<<
// ---------------------------------------------------------------------------

/// `std::ostream& operator<<(std::ostream&, const Bson&)`
#[export_name = "_ZN5realm4bsonlsERSoRKNS0_4BsonE"]
pub unsafe extern "C-unwind" fn bson_insert(out: *mut Ostream, b: *const u8) -> *mut Ostream {
    let v = val(b);
    match ty(b) {
        T_NULL => lit(out, b"null"),
        T_INT32 => {
            lit(out, b"{");
            lit(out, b"\"$numberInt\"");
            lit(out, b":");
            chr(out, b'"');
            ostream_insert_int(out, v.cast::<i32>().read());
            chr(out, b'"');
            lit(out, b"}");
        }
        T_INT64 => {
            lit(out, b"{");
            lit(out, b"\"$numberLong\"");
            lit(out, b":");
            chr(out, b'"');
            ostream_insert_long(out, v.cast::<i64>().read());
            chr(out, b'"');
            lit(out, b"}");
        }
        T_BOOL => lit(out, if *v != 0 { &b"true"[..] } else { &b"false"[..] }),
        T_DOUBLE => {
            let d = v.cast::<f64>().read();
            lit(out, b"{");
            lit(out, b"\"$numberDouble\"");
            lit(out, b":");
            chr(out, b'"');
            if d.is_nan() {
                lit(out, b"NaN");
            } else if d == f64::INFINITY {
                lit(out, b"Infinity");
            } else if d == -f64::INFINITY {
                lit(out, b"-Infinity");
            } else {
                // PrecisionGuard(out, max_digits10)
                let prec = crate::global_key::ios_of(out).add(L::IosBase_M_precision).cast::<i64>();
                let old = prec.read();
                prec.write(17);
                let guard = PrecisionGuard(prec, old);
                ostream_insert_double(out, d);
                drop(guard);
            }
            chr(out, b'"');
            lit(out, b"}");
        }
        T_STRING => {
            // out << nlohmann::json(str).dump(): the dump result dies first,
            // then the json.
            let mut j = JsonStr::new(s_bytes(v));
            let mut r = Slot::new();
            dump_string(&mut r, s_bytes(j.0));
            r.arm();
            lit(out, r.bytes());
            r.dispose();
            j.destroy();
        }
        T_BINARY => {
            let n = v_bytes(v).len();
            let mut enc = Slot::new();
            std_string_from_bytes(enc.p(), b"");
            enc.arm();
            crate::serializer::string_resize(enc.p(), 4 * ((n + 2) / 3), 0);
            let data = v_bytes(v);
            base64_encode(data.as_ptr(), data.len(), crate::serializer::s_ptr(enc.p()), enc.bytes().len());
            lit(out, b"{\"$binary\":{\"base64\":\"");
            lit(out, enc.bytes());
            lit(out, b"\",\"subType\":\"00\"}}");
            enc.1 = false;
            std_string_dispose(enc.p());
        }
        T_TIMESTAMP => {
            lit(out, b"{\"$timestamp\":{\"t\":");
            ostream_insert_ulong(out, v.cast::<u32>().read() as u64);
            lit(out, b",\"i\":");
            ostream_insert_ulong(out, v.add(4).cast::<u32>().read() as u64);
            lit(out, b"}}");
        }
        T_DATETIME => {
            let secs = v.cast::<i64>().read();
            let nanos = v.add(8).cast::<i32>().read();
            lit(out, b"{\"$date\":{\"$numberLong\":\"");
            // (secs * 1000) + nanos / 1000000, wrapping like the C++'s
            // 64-bit arithmetic.
            ostream_insert_long(out, secs.wrapping_mul(1000).wrapping_add((nanos / 1_000_000) as i64));
            lit(out, b"\"}}");
        }
        T_OBJECT_ID => {
            let mut oid = [0u8; 12];
            core::ptr::copy_nonoverlapping(v, oid.as_mut_ptr(), 12);
            lit(out, b"{");
            lit(out, b"\"$oid\"");
            lit(out, b":");
            chr(out, b'"');
            let mut s = Slot::new();
            object_id_to_string(s.p(), oid.as_ptr());
            s.arm();
            lit(out, s.bytes());
            s.dispose();
            chr(out, b'"');
            lit(out, b"}");
        }
        T_DECIMAL128 => {
            let mut d = [0u64; 2];
            core::ptr::copy_nonoverlapping(v, d.as_mut_ptr().cast(), 16);
            let dp: *const u8 = d.as_ptr().cast();
            lit(out, b"{");
            lit(out, b"\"$numberDecimal\"");
            lit(out, b":");
            chr(out, b'"');
            if decimal128_is_nan(dp) {
                lit(out, b"NaN");
            } else if {
                let mut inf = [0u64; 2];
                decimal128_from_sd(inf.as_mut_ptr().cast(), b"Infinity\0".as_ptr(), 8);
                decimal128_eq(dp, inf.as_ptr().cast())
            } {
                lit(out, b"Infinity");
            } else if {
                let mut ninf = [0u64; 2];
                decimal128_from_sd(ninf.as_mut_ptr().cast(), b"-Infinity\0".as_ptr(), 9);
                decimal128_eq(dp, ninf.as_ptr().cast())
            } {
                lit(out, b"-Infinity");
            } else {
                let mut s = Slot::new();
                decimal128_to_string(s.p(), dp);
                s.arm();
                lit(out, s.bytes());
                s.dispose();
            }
            chr(out, b'"');
            lit(out, b"}");
        }
        T_REGEX => {
            // const RegularExpression& regex = static_cast<RegularExpression>(b)
            let mut re = RegexCopy([0; 5], false);
            std_string_from_bytes(re.p(), s_bytes(v));
            re.1 = true;
            re.0[4] = v.add(32).cast::<u32>().read() as u64;
            lit(out, b"{\"$regularExpression\":{\"pattern\":\"");
            let mut pat = Slot::new();
            regex_pattern(pat.p(), re.p());
            pat.arm();
            lit(out, pat.bytes());
            lit(out, b"\",\"options\":\"");
            let opt = regex_options(re.p());
            regex_option_insert(out, &opt);
            lit(out, b"\"}}");
            pat.dispose();
            destroy!(re);
        }
        T_MAX_KEY => lit(out, b"{\"$maxKey\":1}"),
        T_MIN_KEY => lit(out, b"{\"$minKey\":1}"),
        T_DOCUMENT => {
            let mut doc = DocGuard(DocCopy([0; DOC_SIZE / 8]), false);
            doc.0.of(v.cast::<*const u8>().read());
            doc.1 = true;
            let d = doc.0.p();
            lit(out, b"{");
            let n = doc_len(d);
            for i in 0..n {
                // `*it`: `auto key = m_keys[idx]; return {key, m_map.at(key)};`
                let mut e = Entry::new();
                {
                    let mut key = MaybeUninit::<Temp>::uninit();
                    let key = Temp::init(&mut key, doc_key(d, i));
                    std_string_from_bytes(e.key(), key.bytes());
                    e.key_live = true;
                    bson_copy_construct(e.val(), doc_at(d, key.bytes()));
                    e.val_live = true;
                    core::ptr::drop_in_place(key);
                }
                if i != 0 {
                    chr(out, b',');
                }
                let mut j = JsonStr::new(s_bytes(e.key()));
                let mut r = Slot::new();
                dump_string(&mut r, s_bytes(j.0));
                r.arm();
                lit(out, r.bytes());
                chr(out, b':');
                bson_insert(out, e.val());
                r.dispose();
                j.destroy();
                destroy!(e);
            }
            lit(out, b"}");
            destroy!(doc);
        }
        T_ARRAY => {
            let mut arr = ArrGuard2(ArrCopy([0; 3]), false);
            arr.0.of(v.cast::<*const u8>().read());
            arr.1 = true;
            let a = arr.0.p();
            lit(out, b"[");
            for i in 0..arr_len(a) {
                if i != 0 {
                    chr(out, b',');
                }
                bson_insert(out, arr_at(a, i));
            }
            lit(out, b"]");
            destroy!(arr);
        }
        T_UUID => {
            let mut u = [0u8; 16];
            core::ptr::copy_nonoverlapping(v, u.as_mut_ptr(), 16);
            lit(out, b"{\"$binary\":{\"base64\":\"");
            let mut s = Slot::new();
            uuid_to_base64(s.p(), u.as_ptr());
            s.arm();
            lit(out, s.bytes());
            s.dispose();
            lit(out, b"\",\"subType\":\"04\"}}");
        }
        _ => {}
    }
    out
}

struct PrecisionGuard(*mut i64, i64);
impl Drop for PrecisionGuard {
    fn drop(&mut self) {
        unsafe { self.0.write(self.1) }
    }
}

/// A stack `RegularExpression` copy (pattern string, then options).
struct RegexCopy([u64; 5], bool);
impl RegexCopy {
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for RegexCopy {
    fn drop(&mut self) {
        if self.1 {
            unsafe { std_string_dispose(self.p()) }
        }
    }
}

struct DocGuard(DocCopy, bool);
impl Drop for DocGuard {
    fn drop(&mut self) {
        if self.1 {
            unsafe { doc_destroy(self.0.p()) }
        }
    }
}
struct ArrGuard2(ArrCopy, bool);
impl Drop for ArrGuard2 {
    fn drop(&mut self) {
        if self.1 {
            unsafe { arr_destroy(self.0.p()) }
        }
    }
}

/// `std::pair<std::string, Bson>` returned by `IndexedMap::operator[](idx)`;
/// destroyed value first, then key.
struct Entry {
    buf: [u64; 10],
    key_live: bool,
    val_live: bool,
}
impl Entry {
    fn new() -> Entry {
        Entry { buf: [0; 10], key_live: false, val_live: false }
    }
    fn key(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    fn val(&mut self) -> *mut u8 {
        unsafe { self.key().add(32) }
    }
}
impl Drop for Entry {
    fn drop(&mut self) {
        unsafe {
            if self.val_live {
                bson_destroy(self.val());
            }
            if self.key_live {
                std_string_dispose(self.key());
            }
        }
    }
}

/// `std::stringstream s; s << *this; return s.str();`
unsafe fn to_string_impl(ret: *mut u8, this: *const u8) -> *mut u8 {
    let mut guard = CxxObj::<STRINGSTREAM_WORDS>::new();
    let ss = guard.ptr();
    stringstream_ctor(ss);
    guard.constructed(crate::to_string::destroy_stringstream);
    bson_insert(ss.add(L::StdStringstream_ostream), this);
    stringstream_str(ret, ss);
    release_stringstream_buf(ss);
    ret
}

/// `std::string Bson::to_string() const`
#[export_name = "_ZNK5realm4bson4Bson9to_stringB5cxx11Ev"]
pub unsafe extern "C-unwind" fn bson_to_string(ret: *mut u8, this: *const u8) -> *mut u8 {
    to_string_impl(ret, this)
}
/// `std::string Bson::toJson() const`
#[export_name = "_ZNK5realm4bson4Bson6toJsonB5cxx11Ev"]
pub unsafe extern "C-unwind" fn bson_to_json(ret: *mut u8, this: *const u8) -> *mut u8 {
    to_string_impl(ret, this)
}
