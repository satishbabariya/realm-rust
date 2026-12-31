//! Port of `upstream/src/realm/mixed.cpp`: the out-of-line members of
//! `realm::Mixed` and `operator<<(std::ostream&, const Mixed&)`.
//!
//! Format relevance: `compare` orders `Set<Mixed>` and the string index, and
//! `get_index_data` produces the bytes the string index stores. Both are
//! reached from every trace that writes an indexed or Mixed column.
//!
//! `Mixed` is `uint32_t m_type` (0 = null, else `DataType + 1`) and a 16-byte
//! union at 8 (24 bytes, trivially copyable, returned through a hidden
//! pointer). `Mixed()` writes only `m_type`; one that is built here is all zero.
//!
//! Notes on matching the compiled C++:
//! * `REALM_ASSERT` is compiled out in this build; `REALM_ASSERT_RELEASE`
//!   failures go to `util::terminate` with the oracle's message, file and line.
//! * `int(float)`/`int(double)` in `get_index_data` give INT_MIN out of range in
//!   the C++. That never equals the value it came from, except for INT_MIN, so
//!   [`exact_i32`] decides the same without it.
//! * Int `/` traps on `INT64_MIN / -1` in the C++ (SIGFPE), and panics here, which
//!   aborts. Both end the process.
//! * Float `+ - * /` keep the payload of a NaN operand as SSE does; see [`Sse`].
//! * `to_string` on Binary indexes `hex_chars[c >> 4]` with a signed `char`
//!   in C++, so for a byte >= 0x80 it reads memory before the array. Here it
//!   writes the right digit.
//! * `to_string` builds its result in Rust for the string, binary and
//!   timestamp cases, so the intermediate `std::string` heap traffic differs.
//!   It is a logging helper and never runs before the file is written.
//!   `use_buffer`, which does run before commit, mirrors libstdc++'s
//!   construct + move-assign allocation sequence exactly.
//! * `TypeOfValue(int64_t)` throws on 0 inside the `noexcept` `compare`; the
//!   C++ then calls `std::terminate`, here the exception aborts at the Rust
//!   frame (also SIGABRT, different stderr).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cmp::Ordering;
use core::ffi::CStr;

use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::decimal128 as dec;
use crate::query_value::type_of_value;
use crate::serializer::{
    print_value_binary, print_value_bool, print_value_obj_key, print_value_object_id, print_value_string, print_value_timestamp,
    print_value_uuid, timestamp_text,
};
use crate::table::aggregates::{mixed_decimal, mixed_double, mixed_float};
use crate::terminate::terminate as util_terminate;
use crate::printable::Print;
use crate::to_string::OStream;
use crate::types::{data_type, Mixed};

const MIXED: i32 = L::DataType_Mixed;

/// `REALM_ASSERT_RELEASE(false && message)`
#[cold]
fn unsupported(msg: &'static CStr, line: i64) -> ! {
    /// `__FILE__` of mixed.cpp as the oracle was compiled.
    const MIXED_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/mixed.cpp");
    util_terminate(msg, MIXED_CPP, line)
}

// --- the value ------------------------------------------------------------------

impl Mixed<'_> {
    /// `export_to_type<float>()`: zero for a type that is not converted.
    fn to_f32(self) -> f32 {
        match self {
            Mixed::Int(value) => value as f32,
            Mixed::Float(value) => value,
            _ => 0.0,
        }
    }
    /// `export_to_type<double>()`
    pub(crate) fn to_f64(self) -> f64 {
        match self {
            Mixed::Int(value) => value as f64,
            Mixed::Float(value) => value.into(),
            Mixed::Double(value) => value,
            _ => 0.0,
        }
    }
    /// `export_to_type<Decimal128>()`. A float keeps 7 digits and a double 15.
    fn to_decimal(self) -> Decimal128 {
        match self {
            Mixed::Int(value) => Decimal128::from_i64(value),
            Mixed::Float(value) => Decimal128::from_f64(value.into(), true),
            Mixed::Double(value) => Decimal128::from_f64(value, false),
            Mixed::Decimal(value) => value,
            _ => Decimal128::new(),
        }
    }
}

// --- comparability ----------------------------------------------------------

fn is_numeric(t: i32) -> bool {
    matches!(t, data_type::INT | data_type::FLOAT | data_type::DOUBLE | data_type::DECIMAL | MIXED)
}

/// `static bool Mixed::data_types_are_comparable(DataType, DataType)`
pub fn data_types_are_comparable(l_type: i32, r_type: i32) -> bool {
    l_type == r_type || (is_numeric(l_type) && is_numeric(r_type)) || l_type == MIXED || r_type == MIXED
}

/// `static bool Mixed::types_are_comparable(const Mixed&, const Mixed&)`: false if either is null.
pub fn types_are_comparable(lhs: &Mixed, rhs: &Mixed) -> bool {
    !lhs.is_null() && !rhs.is_null() && data_types_are_comparable(lhs.data_type(), rhs.data_type())
}

/// `bool Mixed::accumulate_numeric_to(Decimal128&) const noexcept`: adds the value, if it is a
/// number.
pub fn accumulate_numeric_to(this: &Mixed, destination: &mut Decimal128) -> bool {
    let is_number = match this {
        Mixed::Int(_) | Mixed::Double(_) | Mixed::Float(_) => true,
        Mixed::Decimal(value) => !value.is_nan(),
        _ => false,
    };
    if is_number {
        dec::add_assign(destination, this.to_decimal());
    }
    is_number
}

// --- compare ----------------------------------------------------------------

/// Orders NaNs first, and by their bits among each other.
fn compare_float<T: PartialOrd + Copy, B: Ord>(a: T, b: T, bits: fn(T) -> B) -> Ordering {
    let is_nan = |v: T| v.partial_cmp(&v).is_none();
    a.partial_cmp(&b).unwrap_or_else(|| match (is_nan(a), is_nan(b)) {
        (true, true) => bits(a).cmp(&bits(b)),
        (true, false) => Ordering::Less,
        _ => Ordering::Greater,
    })
}

fn compare_f64(a: f64, b: f64) -> Ordering {
    compare_float(a, b, f64::to_bits)
}

fn compare_long_to_double(lhs: i64, rhs: f64) -> Ordering {
    const END_OF_PRECISE_DOUBLES: i64 = 1 << 53;
    const BOUND_OF_LONG_RANGE: f64 = 9223372036854775808.0; // 2**63
    if rhs.is_nan() {
        Ordering::Greater
    } else if (-END_OF_PRECISE_DOUBLES..=END_OF_PRECISE_DOUBLES).contains(&lhs) {
        compare_f64(lhs as f64, rhs)
    } else if rhs >= BOUND_OF_LONG_RANGE {
        Ordering::Less
    } else if rhs < -BOUND_OF_LONG_RANGE {
        Ordering::Greater
    } else {
        lhs.cmp(&(rhs as i64))
    }
}

/// `int Mixed::compare(const Mixed&) const noexcept`
pub fn compare(this: &Mixed, other: &Mixed) -> i32 {
    cmp(this, other) as i32
}

/// The order of values of types that are not compared by value. "Changing these values breaks the file format for
/// `Set<Mixed>`."
fn sorting_rank(value: &Mixed) -> i32 {
    match value {
        Mixed::Null => -1,
        Mixed::Bool(_) => 0,
        Mixed::Int(_) | Mixed::Float(_) | Mixed::Double(_) | Mixed::Decimal(_) => 1,
        Mixed::String(_) => 2,
        Mixed::Binary(_) => 3,
        Mixed::Timestamp(_) => 4,
        Mixed::ObjectId(_) => 5,
        Mixed::Uuid(_) => 6,
        Mixed::TypedLink(_) => 7,
        Mixed::Link(_) | Mixed::TypeOfValue(_) => 8,
        Mixed::List(_) => 9,
        Mixed::Set(_) => 10,
        Mixed::Dictionary(_) => 11,
    }
}

/// Null sorts first. Numbers compare by value, and other types that differ by rank.
pub(crate) fn cmp(a: &Mixed, b: &Mixed) -> Ordering {
    use Mixed::*;
    match (*a, *b) {
        (Null, _) | (_, Null) => b.is_null().cmp(&a.is_null()),
        (Bool(a), Bool(b)) => a.cmp(&b),
        (Int(a), Int(b)) | (Link(a), Link(b)) => a.cmp(&b),
        (Int(a), Float(_) | Double(_)) => compare_long_to_double(a, b.to_f64()),
        (Float(_) | Double(_), Int(b)) => compare_long_to_double(b, a.to_f64()).reverse(),
        (Float(a), Float(b)) => compare_float(a, b, f32::to_bits),
        (Float(_) | Double(_), Float(_) | Double(_)) => compare_f64(a.to_f64(), b.to_f64()),
        (Decimal(_), Int(_) | Float(_) | Double(_) | Decimal(_)) | (Int(_) | Float(_) | Double(_), Decimal(_)) => {
            a.to_decimal().cxx_cmp(&b.to_decimal())
        }
        (String(a), String(b)) | (Binary(a), Binary(b)) => a.cmp(b),
        (Timestamp(a), Timestamp(b)) => a.cmp(&b),
        (ObjectId(a), ObjectId(b)) => a.cmp(&b),
        (Uuid(a), Uuid(b)) => a.cmp(&b),
        (TypedLink(a), TypedLink(b)) => (a.table, a.key).cmp(&(b.table, b.key)),
        (TypeOfValue(a), TypeOfValue(b)) if type_of_value(a) & type_of_value(b) != 0 => Ordering::Equal,
        (TypeOfValue(a), TypeOfValue(b)) => a.cmp(&b),
        (List(_) | Dictionary(_) | Set(_), _) => a.data_type().cmp(&b.data_type()),
        (TypeOfValue(_), _) => unsupported(c"Assertion failed: false && \"Compare not supported for this column type\"", 342),
        // The REALM_ASSERT on distinct ranks is compiled out.
        _ if sorting_rank(a) > sorting_rank(b) => Ordering::Greater,
        _ => Ordering::Less,
    }
}

// --- arithmetic ---------------------------------------------------------------

/// The operation for each type that both operands can become.
struct Arith {
    int: fn(i64, i64) -> i64,
    float: fn(f32, f32) -> f32,
    double: fn(f64, f64) -> f64,
    decimal: fn(Decimal128, Decimal128) -> Decimal128,
}

impl Arith {
    /// Null unless both are numbers. The common type is the one with the higher `DataType`.
    fn apply(&self, a: &Mixed, b: &Mixed) -> Mixed<'static> {
        if a.is_null() || b.is_null() {
            return Mixed::NULL;
        }
        match a.data_type().max(b.data_type()) {
            data_type::INT => Mixed::Int((self.int)(a.int_val(), b.int_val())),
            data_type::FLOAT => mixed_float((self.float)(a.to_f32(), b.to_f32())),
            data_type::DOUBLE => mixed_double((self.double)(a.to_f64(), b.to_f64())),
            data_type::DECIMAL => mixed_decimal(&(self.decimal)(a.to_decimal(), b.to_decimal())),
            _ => Mixed::NULL,
        }
    }
}

/// A zero divisor saturates.
fn int_div(dividend: i64, divisor: i64) -> i64 {
    if divisor == 0 {
        return if dividend < 0 { i64::MIN } else { i64::MAX };
    }
    dividend / divisor
}

/// SSE arithmetic, which defines the bits of a NaN result: those of the first operand that is a
/// NaN, made quiet, else those of the default NaN. The order of the operands is therefore
/// visible. GCC commuted `+` and `*` in the oracle, and kept `-` and `/`.
trait Sse: Copy {
    fn op(self, rhs: Self, op: fn(Self, Self) -> Self) -> Self;
}

macro_rules! sse {
    ($type:ty, $quiet:literal, $default_nan:literal) => {
        impl Sse for $type {
            fn op(self, rhs: Self, op: fn(Self, Self) -> Self) -> Self {
                let nan = |v: Self| v.is_nan().then(|| Self::from_bits(v.to_bits() | $quiet));
                let default_nan = || op(self, rhs).is_nan().then(|| Self::from_bits($default_nan));
                nan(self).or_else(|| nan(rhs)).or_else(default_nan).unwrap_or_else(|| op(self, rhs))
            }
        }
    };
}
sse!(f32, 0x0040_0000, 0xffc0_0000);
sse!(f64, 0x0008_0000_0000_0000, 0xfff8_0000_0000_0000);

pub fn add(this: &Mixed, rhs: &Mixed) -> Mixed<'static> {
    let decimal = |mut a, b| *dec::add_assign(&mut a, b);
    Arith { int: i64::wrapping_add, float: |a, b| b.op(a, |b, a| a + b), double: |a, b| b.op(a, |b, a| a + b), decimal }
        .apply(this, rhs)
}
pub fn sub(this: &Mixed, rhs: &Mixed) -> Mixed<'static> {
    let decimal = |mut a, b| *dec::sub_assign(&mut a, b);
    Arith { int: i64::wrapping_sub, float: |a, b| a.op(b, |a, b| a - b), double: |a, b| a.op(b, |a, b| a - b), decimal }
        .apply(this, rhs)
}
pub fn mul(this: &Mixed, rhs: &Mixed) -> Mixed<'static> {
    let decimal = |a, b| dec::mul_dec(&a, b);
    Arith { int: i64::wrapping_mul, float: |a, b| b.op(a, |b, a| a * b), double: |a, b| b.op(a, |b, a| a * b), decimal }
        .apply(this, rhs)
}
pub fn div(this: &Mixed, rhs: &Mixed) -> Mixed<'static> {
    let decimal = |a, b| dec::div_dec(&a, b);
    Arith { int: int_div, float: |a, b| a.op(b, |a, b| a / b), double: |a, b| a.op(b, |a, b| a / b), decimal }
        .apply(this, rhs)
}

// --- hash and index data ----------------------------------------------------------

/// `value` if it is a whole number that fits.
fn exact_i32(value: f64) -> Option<i32> {
    let int = value as i32;
    (f64::from(int) == value).then_some(int)
}

/// `StringData Mixed::get_index_data(std::array<char, 16>&) const noexcept`: the bytes that the
/// string index has for the value. They are in `buffer`, unless the value has a string or a
/// binary. A number has the same bytes in each type that can represent it.
pub fn get_index_data<'a>(this: &Mixed<'a>, buffer: &'a mut [u8; 16]) -> Option<&'a [u8]> {
    fn put<'a>(buffer: &'a mut [u8; 16], bytes: &[u8]) -> Option<&'a [u8]> {
        let (data, _) = buffer.split_at_mut(bytes.len());
        data.copy_from_slice(bytes);
        Some(data)
    }
    let whole = match *this {
        Mixed::Int(value) => Some(value),
        Mixed::Bool(value) => Some(value.into()),
        Mixed::Float(_) | Mixed::Double(_) => exact_i32(this.to_f64()).map(i64::from),
        Mixed::Decimal(value) => value.to_int(),
        _ => None,
    };
    if let Some(whole) = whole {
        return put(buffer, &whole.to_le_bytes());
    }
    match *this {
        Mixed::Null => None,
        Mixed::Float(value) => put(buffer, &value.to_le_bytes()),
        Mixed::Double(value) => put(buffer, &value.to_le_bytes()),
        Mixed::String(data) | Mixed::Binary(data) => Some(data),
        Mixed::Timestamp(value) => {
            put(buffer, &[&value.seconds.to_le_bytes()[..], &value.nanoseconds.to_le_bytes()].concat())
        }
        Mixed::ObjectId(id) => put(buffer, &id.0),
        Mixed::Uuid(id) => put(buffer, &id.0),
        Mixed::Decimal(value) => put(buffer, value.w.map(u64::to_le_bytes).as_flattened()),
        Mixed::TypedLink(link) => put(buffer, &[&link.table.to_le_bytes()[..], &link.key.to_le_bytes()].concat()),
        Mixed::Dictionary(_) => Some(b"__Dictionary__"),
        Mixed::List(_) => Some(b"__List__"),
        _ => unsupported(c"Assertion failed: false && \"Index not supported for this column type\"", 753),
    }
}

// --- operator<< and to_string -----------------------------------------------------

/// `out << m`
fn print_mixed(out: &mut OStream, m: &Mixed) {
    let text = match *m {
        Mixed::Null => b"null".to_vec(),
        Mixed::Int(value) => value.to_string().into_bytes(),
        Mixed::Bool(value) => print_value_bool(value).to_vec(),
        Mixed::Float(_) | Mixed::Double(_) => {
            out.double(m.to_f64());
            return;
        }
        Mixed::String(text) => print_value_string(Some(text)),
        Mixed::Binary(data) => print_value_binary(Some(data)),
        Mixed::Timestamp(value) => print_value_timestamp(value),
        Mixed::Decimal(value) => value.to_text().into(),
        Mixed::ObjectId(id) => print_value_object_id(&id),
        Mixed::Link(key) => print_value_obj_key(key),
        Mixed::TypedLink(link) => format!("{{TableKey({}),ObjKey({})}}", link.table, link.key).into_bytes(),
        Mixed::Uuid(id) => print_value_uuid(&id),
        Mixed::List(_) => b"list".to_vec(),
        Mixed::Set(_) => b"set".to_vec(),
        Mixed::Dictionary(_) => b"dictionary".to_vec(),
        Mixed::TypeOfValue(_) => return,
    };
    out.write(&text);
}

impl Print for Mixed<'_> {
    fn print(&self, out: &mut OStream) {
        print_mixed(out, self) // Throws
    }
}

/// A binary as `"01 02 ... "`, with 3 characters for each byte, and at most `max_size` of those.
fn print_hex(out: &mut OStream, data: &[u8], max_size: usize) {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let shown = &data[..data.len().min(max_size / 3)];
    out.put(b'"'); // Throws
    for &byte in shown {
        out.put(DIGITS[usize::from(byte >> 4)]).put(DIGITS[usize::from(byte & 0xf)]).put(b' '); // Throws
    }
    if shown.len() < data.len() {
        out.write(b"..."); // Throws
    }
    out.put(b'"'); // Throws
}

/// `to_string(max_size)`: the value for a line of the log.
pub(crate) fn to_log_text(value: &Mixed, max_size: usize) -> Vec<u8> {
    match *value {
        Mixed::String(text) => {
            let more: &[u8] = if text.len() > max_size { b" ..." } else { b"" };
            [b"\"", &text[..text.len().min(max_size)], more, b"\""].concat()
        }
        Mixed::Binary(data) => OStream::text_of(|out| print_hex(out, data, max_size)),
        Mixed::Timestamp(value) => timestamp_text(&value, &mut [0; 32]).to_bytes().to_vec(),
        _ => OStream::text_of(|out| value.print(out)),
    }
}
