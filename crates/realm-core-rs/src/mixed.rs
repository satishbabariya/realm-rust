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
//! * `to_string` on Binary indexes `hex_chars[c >> 4]` with a signed `char`,
//!   so a byte >= 0x80 reads one of the 8 bytes before the array. In the
//!   oracle those are the zero bytes that precede `hex_chars` in mixed.o's
//!   `.rodata` (checked), so a NUL is written; that is reproduced here.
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
use core::mem::MaybeUninit;

use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::cxx::{with_string, StdStringObj};
use crate::decimal128 as dec;
use crate::libstdcxx::StdString;
use crate::obj::Obj;
use crate::object_id::ObjectIdV;
use crate::query_value::{ctor_attributes_c1 as type_of_value_ctor, TypeOfValue};
use crate::serializer::{
    print_value_binary, print_value_obj_key, print_value_object_id, print_value_string, print_value_timestamp,
    print_value_uuid, timestamp_text,
};
use crate::string_data::hash_bytes;
use crate::table::aggregates::{mixed_decimal, mixed_double, mixed_float};
use crate::terminate::terminate as util_terminate;
use crate::to_string::{ostringstream_str_of, stringstream_str_of, OStream, Ostream};
use crate::types::{data_type, Mixed, OptBool, OptF32, OptF64, OptI64, StringData, Timestamp};
use crate::uuid::UuidV;

const MIXED: i32 = L::DataType_Mixed;
const TYPE_OF_VALUE: i32 = L::DataType_TypeOfValue;
const _: () = assert!(data_type::SET == L::DataType_Set && L::Mixed_SIZE == size_of::<Mixed>());

/// Indexed by `m_type` (so entry 0 is null). "Changing these values breaks the
/// file format for Set<Mixed>."
const SORTING_RANK: [i32; 23] = [-1, 1, 0, 2, -1, 3, -1, -1, -1, 4, 1, 1, 1, 8, -1, -1, 5, 7, 6, 8, 9, 10, 11];

/// `REALM_ASSERT_RELEASE(false && message)`
#[cold]
fn unsupported(msg: &'static CStr, line: i64) -> ! {
    /// `__FILE__` of mixed.cpp as the oracle was compiled.
    const MIXED_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/mixed.cpp\0");
    // SAFETY: both are C strings, and the list of values is empty.
    unsafe { util_terminate(msg.as_ptr().cast(), MIXED_CPP.as_ptr(), line, &mut [0, 0]) }
}

// --- the value ------------------------------------------------------------------

/// The payload as each type has it. The caller checks the type first.
impl Mixed {
    fn bool_val(&self) -> bool {
        self.w[0] as u8 != 0
    }
    fn float_val(&self) -> f32 {
        f32::from_bits(self.w[0] as u32)
    }
    fn double_val(&self) -> f64 {
        f64::from_bits(self.w[0])
    }
    pub(crate) fn decimal_val(&self) -> Decimal128 {
        Decimal128 { w: self.w }
    }
    /// The seconds and nanoseconds of a timestamp.
    fn timestamp_val(&self) -> (i64, i32) {
        (self.int_val(), self.w[1] as i32)
    }
    /// The first `N` bytes.
    fn bytes_val<const N: usize>(&self) -> [u8; N] {
        core::array::from_fn(|i| self.payload_bytes()[i])
    }
    /// A string or a binary, or `None` if it points to nothing.
    ///
    /// # Safety
    /// If this is a string or a binary, its data must be readable, and not change, during `'a`.
    unsafe fn data_val<'a>(&self) -> Option<&'a [u8]> {
        debug_assert!(self.is_type(data_type::STRING) || self.is_type(data_type::BINARY));
        // SAFETY: same contract.
        unsafe { self.get_string().as_bytes() }
    }

    /// `export_to_type<float>()`: zero for a type that is not converted.
    fn to_f32(self) -> f32 {
        match self.data_type() {
            data_type::INT => self.int_val() as f32,
            data_type::FLOAT => self.float_val(),
            _ => 0.0,
        }
    }
    /// `export_to_type<double>()`
    pub(crate) fn to_f64(self) -> f64 {
        match self.data_type() {
            data_type::INT => self.int_val() as f64,
            data_type::FLOAT => f64::from(self.float_val()),
            data_type::DOUBLE => self.double_val(),
            _ => 0.0,
        }
    }
    /// `export_to_type<Decimal128>()`. A float keeps 7 digits and a double 15.
    fn to_decimal(self) -> Decimal128 {
        match self.data_type() {
            data_type::INT => Decimal128::from_i64(self.int_val()),
            data_type::FLOAT => Decimal128::from_f64(f64::from(self.float_val()), true),
            data_type::DOUBLE => Decimal128::from_f64(self.double_val(), false),
            data_type::DECIMAL => self.decimal_val(),
            _ => Decimal128::new(),
        }
    }
}

/// `Mixed(const Obj&)`: a link to the object. It aborts if the table is stale.
///
/// # Safety
/// `this` must be writable.
#[export_name = "_ZN5realm5MixedC1ERKNS_3ObjE"]
pub unsafe extern "C" fn ctor_obj_c1(this: *mut Mixed, obj: &Obj) {
    // SAFETY: same contract.
    unsafe { this.write(Mixed::from_link(obj.link())) }
}

/// The base object constructor, which is the same.
///
/// # Safety
/// As for [`ctor_obj_c1`].
#[export_name = "_ZN5realm5MixedC2ERKNS_3ObjE"]
pub unsafe extern "C" fn ctor_obj_c2(this: *mut Mixed, obj: &Obj) {
    // SAFETY: same contract.
    unsafe { ctor_obj_c1(this, obj) }
}

// --- comparability ----------------------------------------------------------

fn is_numeric(t: i32) -> bool {
    matches!(t, data_type::INT | data_type::FLOAT | data_type::DOUBLE | data_type::DECIMAL | MIXED)
}

/// `static bool Mixed::data_types_are_comparable(DataType, DataType)`
#[export_name = "_ZN5realm5Mixed25data_types_are_comparableENS_8DataTypeES1_"]
pub extern "C" fn data_types_are_comparable(l_type: i32, r_type: i32) -> bool {
    l_type == r_type || (is_numeric(l_type) && is_numeric(r_type)) || l_type == MIXED || r_type == MIXED
}

/// `static bool Mixed::types_are_comparable(const Mixed&, const Mixed&)`: false if either is null.
#[export_name = "_ZN5realm5Mixed20types_are_comparableERKS0_S2_"]
pub extern "C" fn types_are_comparable(lhs: &Mixed, rhs: &Mixed) -> bool {
    !lhs.is_null() && !rhs.is_null() && data_types_are_comparable(lhs.data_type(), rhs.data_type())
}

/// `bool Mixed::accumulate_numeric_to(Decimal128&) const noexcept`: adds the value, if it is a
/// number.
#[export_name = "_ZNK5realm5Mixed21accumulate_numeric_toERNS_10Decimal128E"]
pub extern "C" fn accumulate_numeric_to(this: &Mixed, destination: &mut Decimal128) -> bool {
    let is_number = match this.data_type() {
        data_type::INT | data_type::DOUBLE | data_type::FLOAT => true,
        data_type::DECIMAL => !this.decimal_val().is_nan(),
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

/// `TypeOfValue(int64_t)`: the attributes, which must not be 0. Throws if they are.
fn type_of_value(attributes: i64) -> i64 {
    let mut value = MaybeUninit::<TypeOfValue>::uninit();
    // SAFETY: the constructor initializes the value.
    unsafe {
        type_of_value_ctor(value.as_mut_ptr(), attributes); // Throws
        value.assume_init().m_attributes
    }
}

/// `int Mixed::compare(const Mixed&) const noexcept`
///
/// # Safety
/// The data of a string or a binary must be readable.
#[export_name = "_ZNK5realm5Mixed7compareERKS0_"]
pub unsafe extern "C" fn compare(this: &Mixed, other: &Mixed) -> i32 {
    // SAFETY: same contract.
    unsafe { cmp(this, other) as i32 }
}

/// Null sorts first. Numbers compare by value, and other types that differ by rank.
///
/// # Safety
/// As for [`compare`].
pub(crate) unsafe fn cmp(a: &Mixed, b: &Mixed) -> Ordering {
    use data_type::*;
    if a.is_null() || b.is_null() {
        return b.is_null().cmp(&a.is_null());
    }
    match (a.data_type(), b.data_type()) {
        (BOOL, BOOL) => a.bool_val().cmp(&b.bool_val()),
        (INT, INT) | (LINK, LINK) => a.int_val().cmp(&b.int_val()),
        (INT, FLOAT | DOUBLE) => compare_long_to_double(a.int_val(), b.to_f64()),
        (FLOAT | DOUBLE, INT) => compare_long_to_double(b.int_val(), a.to_f64()).reverse(),
        (FLOAT, FLOAT) => compare_float(a.float_val(), b.float_val(), f32::to_bits),
        (FLOAT | DOUBLE, FLOAT | DOUBLE) => compare_f64(a.to_f64(), b.to_f64()),
        (DECIMAL, INT | FLOAT | DOUBLE | DECIMAL) | (INT | FLOAT | DOUBLE, DECIMAL) => {
            a.to_decimal().cxx_cmp(&b.to_decimal())
        }
        // SAFETY: same contract. `None` comes before every string.
        (STRING, STRING) => unsafe { a.data_val().cmp(&b.data_val()) },
        // SAFETY: same contract.
        (BINARY, BINARY) => unsafe { a.data_val().unwrap_or_default().cmp(b.data_val().unwrap_or_default()) },
        (TIMESTAMP, TIMESTAMP) => a.timestamp_val().cmp(&b.timestamp_val()),
        (OBJECT_ID, OBJECT_ID) => a.bytes_val::<12>().cmp(&b.bytes_val::<12>()),
        (UUID, UUID) => a.bytes_val::<16>().cmp(&b.bytes_val::<16>()),
        (TYPED_LINK, TYPED_LINK) => {
            let keys = |m: &Mixed| (m.link().table, m.link().key);
            keys(a).cmp(&keys(b))
        }
        (TYPE_OF_VALUE, TYPE_OF_VALUE) => {
            if type_of_value(a.int_val()) & type_of_value(b.int_val()) != 0 {
                Ordering::Equal
            } else {
                a.int_val().cmp(&b.int_val())
            }
        }
        (LIST | DICTIONARY | SET, _) => a.m_type.cmp(&b.m_type),
        (
            BOOL | INT | STRING | BINARY | FLOAT | DOUBLE | TIMESTAMP | OBJECT_ID | DECIMAL | LINK | TYPED_LINK | UUID,
            _,
        ) => {
            // The REALM_ASSERT on distinct ranks is compiled out.
            let rank = |m: &Mixed| SORTING_RANK[m.m_type as usize];
            if rank(a) > rank(b) {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
        _ => unsupported(c"Assertion failed: false && \"Compare not supported for this column type\"", 342),
    }
}

// --- export_to_type<T> --------------------------------------------------------

/// `int64_t export_to_type() const` (the assert on Int is compiled out).
#[export_name = "_ZNK5realm5Mixed14export_to_typeIlEET_v"]
pub extern "C" fn export_to_long(this: &Mixed) -> i64 {
    this.int_val()
}

#[export_name = "_ZNK5realm5Mixed14export_to_typeIfEET_v"]
pub extern "C" fn export_to_float(this: &Mixed) -> f32 {
    this.to_f32()
}

#[export_name = "_ZNK5realm5Mixed14export_to_typeIdEET_v"]
pub extern "C" fn export_to_double(this: &Mixed) -> f64 {
    this.to_f64()
}

#[export_name = "_ZNK5realm5Mixed14export_to_typeINS_10Decimal128EEET_v"]
pub extern "C" fn export_to_decimal(this: &Mixed) -> Decimal128 {
    this.to_decimal()
}

/// The data of a string or a binary, else null. It borrows from the value.
#[export_name = "_ZNK5realm5Mixed14export_to_typeINS_10StringDataEEET_v"]
pub extern "C" fn export_to_string(this: &Mixed) -> StringData {
    if this.is_type(data_type::STRING) || this.is_type(data_type::BINARY) {
        this.get_string()
    } else {
        StringData::NULL
    }
}

/// As [`export_to_string`]. A `BinaryData` has the same layout.
#[export_name = "_ZNK5realm5Mixed14export_to_typeINS_10BinaryDataEEET_v"]
pub extern "C" fn export_to_binary(this: &Mixed) -> StringData {
    export_to_string(this)
}

// --- get<std::optional<T>> ----------------------------------------------------
// std::optional<T> is `{T payload; bool engaged}`, trivially copyable here; the
// repr(C) types get the same SysV classification as the C++ ones.

/// `std::optional<ObjectId>`
#[repr(C)]
pub struct OptObjectId {
    v: ObjectIdV,
    engaged: bool,
}
/// `std::optional<UUID>`
#[repr(C)]
pub struct OptUuid {
    v: UuidV,
    engaged: bool,
}
const _: () = assert!(size_of::<OptUuid>() == L::OPTIONAL_UUID_SIZE && size_of::<OptObjectId>() == 13);

#[export_name = "_ZNK5realm5Mixed3getISt8optionalIlEEET_v"]
pub extern "C" fn get_opt_i64(this: &Mixed) -> OptI64 {
    let engaged = !this.is_null();
    OptI64 { v: if engaged { this.int_val() } else { 0 }, engaged }
}
#[export_name = "_ZNK5realm5Mixed3getISt8optionalIbEEET_v"]
pub extern "C" fn get_opt_bool(this: &Mixed) -> OptBool {
    let engaged = !this.is_null();
    OptBool { v: u8::from(engaged && this.bool_val()), engaged }
}
#[export_name = "_ZNK5realm5Mixed3getISt8optionalIfEEET_v"]
pub extern "C" fn get_opt_f32(this: &Mixed) -> OptF32 {
    let engaged = !this.is_null();
    OptF32 { v: if engaged { this.float_val() } else { 0.0 }, engaged }
}
#[export_name = "_ZNK5realm5Mixed3getISt8optionalIdEEET_v"]
pub extern "C" fn get_opt_f64(this: &Mixed) -> OptF64 {
    let engaged = !this.is_null();
    OptF64 { v: if engaged { this.double_val() } else { 0.0 }, engaged }
}
#[export_name = "_ZNK5realm5Mixed3getISt8optionalINS_8ObjectIdEEEET_v"]
pub extern "C" fn get_opt_object_id(this: &Mixed) -> OptObjectId {
    let engaged = !this.is_null();
    OptObjectId { v: ObjectIdV { bytes: if engaged { this.bytes_val() } else { [0; 12] } }, engaged }
}
#[export_name = "_ZNK5realm5Mixed3getISt8optionalINS_4UUIDEEEET_v"]
pub extern "C" fn get_opt_uuid(this: &Mixed) -> OptUuid {
    let engaged = !this.is_null();
    OptUuid { v: UuidV { bytes: if engaged { this.bytes_val() } else { [0; 16] } }, engaged }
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
    fn apply(&self, a: &Mixed, b: &Mixed) -> Mixed {
        if a.is_null() || b.is_null() {
            return Mixed::NULL;
        }
        match a.data_type().max(b.data_type()) {
            data_type::INT => Mixed::from_int((self.int)(a.int_val(), b.int_val())),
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

#[export_name = "_ZNK5realm5MixedplERKS0_"]
pub extern "C" fn add(this: &Mixed, rhs: &Mixed) -> Mixed {
    let decimal = |mut a, b| *dec::add_assign(&mut a, b);
    Arith { int: i64::wrapping_add, float: |a, b| b.op(a, |b, a| a + b), double: |a, b| b.op(a, |b, a| a + b), decimal }
        .apply(this, rhs)
}
#[export_name = "_ZNK5realm5MixedmiERKS0_"]
pub extern "C" fn sub(this: &Mixed, rhs: &Mixed) -> Mixed {
    let decimal = |mut a, b| *dec::sub_assign(&mut a, b);
    Arith { int: i64::wrapping_sub, float: |a, b| a.op(b, |a, b| a - b), double: |a, b| a.op(b, |a, b| a - b), decimal }
        .apply(this, rhs)
}
#[export_name = "_ZNK5realm5MixedmlERKS0_"]
pub extern "C" fn mul(this: &Mixed, rhs: &Mixed) -> Mixed {
    let decimal = |a, b| dec::mul_dec(&a, b);
    Arith { int: i64::wrapping_mul, float: |a, b| b.op(a, |b, a| a * b), double: |a, b| b.op(a, |b, a| a * b), decimal }
        .apply(this, rhs)
}
#[export_name = "_ZNK5realm5MixeddvERKS0_"]
pub extern "C" fn div(this: &Mixed, rhs: &Mixed) -> Mixed {
    let decimal = |a, b| dec::div_dec(&a, b);
    Arith { int: int_div, float: |a, b| a.op(b, |a, b| a / b), double: |a, b| a.op(b, |a, b| a / b), decimal }
        .apply(this, rhs)
}

// --- hash and index data ----------------------------------------------------------

/// `size_t Mixed::hash() const`
///
/// # Safety
/// As for [`compare`].
#[export_name = "_ZNK5realm5Mixed4hashEv"]
pub unsafe extern "C" fn hash(this: &Mixed) -> usize {
    let payload = this.payload_bytes();
    match this.data_type() {
        data_type::INT => this.int_val() as usize,
        data_type::BOOL => {
            if this.bool_val() {
                0xdead_beef
            } else {
                0xcafe_babe
            }
        }
        data_type::FLOAT => hash_bytes(&payload[..4]),
        data_type::DOUBLE => hash_bytes(&payload[..8]),
        // SAFETY: same contract.
        data_type::STRING | data_type::BINARY => unsafe { this.data_val() }.map_or(0, hash_bytes),
        data_type::TIMESTAMP => {
            let (seconds, nanoseconds) = this.timestamp_val();
            seconds as usize ^ nanoseconds as usize
        }
        data_type::OBJECT_ID | data_type::TYPED_LINK => hash_bytes(&payload[..12]),
        data_type::UUID | data_type::DECIMAL => hash_bytes(&payload),
        MIXED | data_type::LINK => {
            unsupported(c"Assertion failed: false && \"Hash not supported for this column type\"", 649)
        }
        _ => 0,
    }
}

/// `value` if it is a whole number that fits.
fn exact_i32(value: f64) -> Option<i32> {
    let int = value as i32;
    (f64::from(int) == value).then_some(int)
}

/// `StringData Mixed::get_index_data(std::array<char, 16>&) const noexcept`: the bytes that the
/// string index has for the value. They are in `buffer`, unless the value has a string or a
/// binary. A number has the same bytes in each type that can represent it.
#[export_name = "_ZNK5realm5Mixed14get_index_dataERSt5arrayIcLm16EE"]
pub extern "C" fn get_index_data(this: &Mixed, buffer: &mut [u8; 16]) -> StringData {
    let mut put = |bytes: &[u8]| {
        buffer[..bytes.len()].copy_from_slice(bytes);
        StringData { data: buffer.as_ptr(), size: bytes.len() }
    };
    let payload = this.payload_bytes();
    let whole = match this.data_type() {
        data_type::INT => Some(this.int_val()),
        data_type::BOOL => Some(i64::from(this.bool_val())),
        data_type::FLOAT | data_type::DOUBLE => exact_i32(this.to_f64()).map(i64::from),
        data_type::DECIMAL => this.decimal_val().to_int(),
        _ => None,
    };
    if let Some(whole) = whole {
        return put(&whole.to_ne_bytes());
    }
    let constant = |text: &'static [u8]| StringData { data: text.as_ptr(), size: text.len() };
    match this.data_type() {
        -1 => StringData::NULL,
        data_type::FLOAT => put(&payload[..4]),
        data_type::DOUBLE => put(&payload[..8]),
        data_type::STRING | data_type::BINARY => this.get_string(),
        data_type::TIMESTAMP | data_type::OBJECT_ID => put(&payload[..12]),
        data_type::DECIMAL | data_type::UUID => put(&payload),
        data_type::TYPED_LINK => {
            // The table comes first.
            let mut keys = [0; 12];
            keys[..4].copy_from_slice(&payload[8..12]);
            keys[4..].copy_from_slice(&payload[..8]);
            put(&keys)
        }
        data_type::DICTIONARY => constant(b"__Dictionary__"),
        data_type::LIST => constant(b"__List__"),
        _ => unsupported(c"Assertion failed: false && \"Index not supported for this column type\"", 753),
    }
}

/// `void Mixed::use_buffer(std::string&) noexcept`: copies a string or a binary to `buf`, and
/// points to that.
///
/// # Safety
/// As for [`compare`]. The data must not be in `buf`.
#[export_name = "_ZN5realm5Mixed10use_bufferERNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C" fn use_buffer(this: &mut Mixed, buf: &mut StdString) {
    if this.is_type(data_type::STRING) || this.is_type(data_type::BINARY) {
        // SAFETY: same contract.
        let data = unsafe { this.data_val() }.unwrap_or_default();
        with_string(data, |copy| buf.move_assign(copy));
        this.w = [buf.as_bytes().as_ptr() as u64, buf.as_bytes().len() as u64];
    }
}

// --- operator<< and to_string -----------------------------------------------------

/// `print_value<ObjLink>` (the generic template).
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
unsafe fn print_value_obj_link(ret: *mut u8, m: &Mixed) {
    let link = m.link();
    let print = |out: &mut OStream| {
        out.put(b'{').write(b"TableKey(").ulong(u64::from(link.table)).write(b")").put(b',');
        out.write(b"ObjKey(").long(link.key).write(b")").put(b'}');
    };
    // SAFETY: same contract.
    unsafe { stringstream_str_of(ret.cast(), print) } // Throws
}

/// `out << m`
///
/// # Safety
/// As for [`compare`].
unsafe fn print_mixed(out: &mut OStream, m: &Mixed) {
    let [a, b] = m.w;
    // `print_value` of the types that have it, which returns a string.
    // SAFETY: same contract. Each of these constructs a string at `ret`, from the payload of the
    // type that it is for.
    let print_value = |ret: *mut u8| unsafe {
        match m.data_type() {
            data_type::STRING => {
                print_value_string(ret, a as *const u8, b as usize); // Throws
            }
            data_type::BINARY => {
                print_value_binary(ret, a as *const u8, b as usize); // Throws
            }
            data_type::TIMESTAMP => {
                print_value_timestamp(ret, a, b); // Throws
            }
            data_type::DECIMAL => {
                dec::to_string(ret, &m.decimal_val()); // Throws
            }
            data_type::OBJECT_ID => {
                print_value_object_id(ret, a, b); // Throws
            }
            data_type::LINK => {
                print_value_obj_key(ret, m.int_val()); // Throws
            }
            data_type::TYPED_LINK => print_value_obj_link(ret, m), // Throws
            data_type::UUID => {
                print_value_uuid(ret, a, b); // Throws
            }
            _ => StdString::construct_from(ret.cast(), b""),
        }
    };
    let text: &[u8] = match m.data_type() {
        -1 => b"null",
        data_type::INT => {
            out.long(m.int_val()); // Throws
            return;
        }
        data_type::BOOL if m.bool_val() => b"true",
        data_type::BOOL => b"false",
        data_type::FLOAT | data_type::DOUBLE => {
            out.double(m.to_f64()); // Throws
            return;
        }
        data_type::LIST => b"list",
        data_type::SET => b"set",
        data_type::DICTIONARY => b"dictionary",
        MIXED | TYPE_OF_VALUE => return,
        _ => {
            let mut text = StdStringObj::new();
            // SAFETY: the guard has room for the string, and stays in place.
            unsafe { text.construct(print_value) }; // Throws
            out.write(text.string().as_bytes()); // Throws
            return;
        }
    };
    out.write(text); // Throws
}

/// `std::ostream& operator<<(std::ostream&, const Mixed&)`
///
/// # Safety
/// `out` must be a constructed `std::ostream`, and `m` readable. Else as for [`compare`].
#[export_name = "_ZN5realmlsERSoRKNS_5MixedE"]
pub unsafe extern "C-unwind" fn ostream_mixed(out: *mut Ostream, m: *const Mixed) -> *mut Ostream {
    // SAFETY: same contract.
    unsafe { print_mixed(OStream::from_raw(out), &*m) }; // Throws
    out
}

/// A binary as `"01 02 ... "`, with 3 characters for each byte, and at most `max_size` of those.
fn print_hex(out: &mut OStream, data: &[u8], max_size: usize) {
    let digit = |c: i8| match u8::try_from(c) {
        Ok(c) => b"0123456789ABCDEF"[usize::from(c)],
        // The C++ reads one of the zero bytes before its array.
        Err(_) => 0,
    };
    let shown = &data[..data.len().min(max_size / 3)];
    out.put(b'"'); // Throws
    for &byte in shown {
        out.put(digit(byte as i8 >> 4)).put(digit((byte & 0xf) as i8)).put(b' '); // Throws
    }
    if shown.len() < data.len() {
        out.write(b"..."); // Throws
    }
    out.put(b'"'); // Throws
}

/// `std::string Mixed::to_string(size_t max_size) const noexcept`
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place. Else as for [`compare`].
#[export_name = "_ZNK5realm5Mixed9to_stringB5cxx11Em"]
pub unsafe extern "C" fn to_string(ret: *mut u8, this: &Mixed, max_size: usize) -> *mut u8 {
    let string = ret.cast::<StdString>();
    // SAFETY: same contract.
    unsafe {
        match this.data_type() {
            data_type::STRING => {
                let data = this.data_val().unwrap_or_default();
                StdString::construct_from(string, b"\"");
                with_string(&data[..data.len().min(max_size)], |text| {
                    if data.len() > max_size {
                        text.append(b" ...");
                    }
                    (*string).append(text.as_bytes());
                });
                (*string).append(b"\"");
            }
            data_type::BINARY => {
                let data = this.data_val().unwrap_or_default();
                ostringstream_str_of(string, |out| print_hex(out, data, max_size));
            }
            data_type::TIMESTAMP => {
                let (seconds, nanoseconds) = this.timestamp_val();
                let value = Timestamp { seconds, nanoseconds, is_null: false };
                StdString::construct_from(string, timestamp_text(&value, &mut [0; 32]).to_bytes());
            }
            _ => ostringstream_str_of(string, |out| print_mixed(out, this)),
        }
    }
    ret
}
