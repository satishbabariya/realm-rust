//! Port of `upstream/src/realm/mixed.cpp`: the out-of-line members of
//! `realm::Mixed` and `operator<<(std::ostream&, const Mixed&)`.
//!
//! Format relevance: `compare` orders `Set<Mixed>` and the string index, and
//! `get_index_data` produces the bytes the string index stores. Both are
//! reached from every trace that writes an indexed or Mixed column.
//!
//! `Mixed` is `uint32_t m_type` (0 = null, else `DataType + 1`) and a 16-byte
//! union at 8 (24 bytes, trivially copyable, returned through a hidden
//! pointer). A null `Mixed` built here writes only `m_type`, as `Mixed()` does.
//!
//! Notes on matching the compiled C++:
//! * `REALM_ASSERT` is compiled out in this build; `REALM_ASSERT_RELEASE`
//!   failures go to `util::terminate` with the oracle's message, file and line.
//! * `int(float)`/`int(double)` in `get_index_data` are `cvttss2si` /
//!   `cvttsd2si` (INT_MIN when out of range), done here with the same
//!   instructions. Int `/` is `idiv` (SIGFPE on `INT64_MIN / -1`), also kept.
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

use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::cxx::{CxxObj, StdStringObj};
use crate::decimal128 as dec;
use crate::object_id::{hash as object_id_hash, ObjectIdV};
use crate::string_data::murmur2_or_cityhash;
use crate::to_string::{
    destroy_ostringstream, destroy_stringstream, release_ostringstream_buf, release_stringstream_buf, insert_char, insert_cstr, ostream_insert, ostream_insert_double,
    ostream_insert_long, ostream_insert_ulong, ostringstream_ctor, ostringstream_str, stringstream_ctor,
    stringstream_str, Ostream, OSTRINGSTREAM_WORDS, STRINGSTREAM_WORDS,
};
use crate::serializer::{s_append, s_bytes};
use crate::unicode::{std_string_dispose, std_string_from_bytes, StringDataV};

const _: () = assert!(L::Mixed_SIZE == 24 && L::Mixed_m_type == 0 && L::Mixed_int_val == 8);
const _: () = assert!(L::Obj_m_table == 0 && L::ConstTableRef_m_table == 0 && L::ConstTableRef_m_instance_version == 8);
const _: () = assert!(L::TypeOfValue_SIZE == 8 && L::UUID_SIZE == 16 && L::ObjectId_SIZE == 12);

const T_INT: i32 = L::DataType_Int;
const T_BOOL: i32 = L::DataType_Bool;
const T_STRING: i32 = L::DataType_String;
const T_BINARY: i32 = L::DataType_Binary;
const T_MIXED: i32 = L::DataType_Mixed;
const T_TIMESTAMP: i32 = L::DataType_Timestamp;
const T_FLOAT: i32 = L::DataType_Float;
const T_DOUBLE: i32 = L::DataType_Double;
const T_DECIMAL: i32 = L::DataType_Decimal;
const T_LINK: i32 = L::DataType_Link;
const T_OBJECTID: i32 = L::DataType_ObjectId;
const T_TYPEDLINK: i32 = L::DataType_TypedLink;
const T_UUID: i32 = L::DataType_UUID;
const T_TYPEOFVALUE: i32 = L::DataType_TypeOfValue;
const T_LIST: i32 = L::DataType_List;
const T_SET: i32 = L::DataType_Set;
const T_DICTIONARY: i32 = L::DataType_Dictionary;

/// `Decimal128::RoundTo`
const DIGITS7: i32 = 0;
const DIGITS15: i32 = 1;

/// `null::get_null_float<T>()` bit patterns.
const NULL_FLOAT_BITS: u32 = 0x7fc0_00aa;
const NULL_DOUBLE_BITS: u64 = 0x7ff8_0000_0000_00aa;

/// Indexed by `m_type` (so entry 0 is null). "Changing these values breaks the
/// file format for Set<Mixed>."
const SORTING_RANK: [i32; 23] = [-1, 1, 0, 2, -1, 3, -1, -1, -1, 4, 1, 1, 1, 8, -1, -1, 5, 7, 6, 8, 9, 10, 11];

/// `hex_chars` with the 8 zero bytes that precede it in the oracle's .rodata.
static HEX_CHARS_WITH_PREFIX: [u8; 25] = *b"\0\0\0\0\0\0\0\00123456789ABCDEF\0";

extern "C" {
    #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
    fn util_terminate(msg: *const u8, file: *const u8, line: i64, values: *mut [usize; 2]) -> !;
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZNK5realm8TableRefptEv"]
    fn table_ref_arrow(this: *const u8) -> *const u8;
    #[link_name = "_ZNK5realm9Timestamp9to_stringERSt5arrayIcLm32EE"]
    fn timestamp_to_string(this: *const u8, buffer: *mut [u8; 32]) -> *const u8;
    fn strlen(s: *const u8) -> usize;
}
extern "C-unwind" {
    #[link_name = "_ZN5realm11TypeOfValueC1El"]
    fn type_of_value_ctor(this: *mut i64, attributes: i64);
    #[link_name = "_ZSt19__throw_logic_errorPKc"]
    fn throw_logic_error(msg: *const u8) -> !;

    // util::serializer::print_value<T>(T) -> std::string (sret). Every T here is
    // trivially copyable and at most 16 bytes, so it travels in rsi[:rdx].
    #[link_name = "_ZN5realm4util10serializer11print_valueINS_10StringDataEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
    fn print_value_string(ret: *mut u8, data: *const u8, size: usize);
    #[link_name = "_ZN5realm4util10serializer11print_valueINS_10BinaryDataEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
    fn print_value_binary(ret: *mut u8, data: *const u8, size: usize);
    #[link_name = "_ZN5realm4util10serializer11print_valueINS_9TimestampEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
    fn print_value_timestamp(ret: *mut u8, w0: u64, w1: u64);
    #[link_name = "_ZN5realm4util10serializer11print_valueINS_8ObjectIdEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
    fn print_value_object_id(ret: *mut u8, w0: u64, w1: u64);
    #[link_name = "_ZN5realm4util10serializer11print_valueINS_6ObjKeyEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
    fn print_value_obj_key(ret: *mut u8, key: i64);
    #[link_name = "_ZN5realm4util10serializer11print_valueINS_4UUIDEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
    fn print_value_uuid(ret: *mut u8, w0: u64, w1: u64);
}

/// `__FILE__` of mixed.cpp as the oracle was compiled.
const MIXED_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/mixed.cpp\0");

#[cold]
unsafe fn assert_release_failed(msg: &'static [u8], line: i64) -> ! {
    let mut empty: [usize; 2] = [0, 0];
    util_terminate(msg.as_ptr(), MIXED_CPP.as_ptr(), line, &mut empty)
}

// --- field access ------------------------------------------------------------

#[inline]
fn m_type(m: &Mixed) -> u32 {
    m.m_type
}
#[inline]
fn is_null(m: &Mixed) -> bool {
    m.m_type == 0
}
/// `DataType(m_type - 1)` (the assert on null is compiled out).
#[inline]
fn get_type(m: &Mixed) -> i32 {
    m.m_type.wrapping_sub(1) as i32
}
#[inline]
fn is_type(m: &Mixed, t: i32) -> bool {
    m.m_type == (t + 1) as u32
}
#[inline]
fn val(m: &Mixed) -> *const u8 {
    (m as *const Mixed).cast::<u8>().wrapping_add(L::Mixed_int_val)
}
#[inline]
fn int_val(m: &Mixed) -> i64 {
    m.w[0] as i64
}
#[inline]
fn bool_val(m: &Mixed) -> bool {
    unsafe { *val(m) != 0 }
}
#[inline]
fn float_val(m: &Mixed) -> f32 {
    f32::from_bits(m.w[0] as u32)
}
#[inline]
fn double_val(m: &Mixed) -> f64 {
    f64::from_bits(m.w[0])
}
#[inline]
fn decimal_val(m: &Mixed) -> Decimal128 {
    Decimal128 { w: m.w }
}
/// `string_val` / `binary_val`: `{data, size}`.
#[inline]
fn data_val(m: &Mixed) -> (*const u8, usize) {
    (m.w[0] as *const u8, m.w[1] as usize)
}
#[inline]
fn bytes_val<const N: usize>(m: &Mixed) -> [u8; N] {
    let mut b = [0u8; N];
    unsafe { core::ptr::copy_nonoverlapping(val(m), b.as_mut_ptr(), N) };
    b
}
/// `date_val`: `{int64_t seconds; int32_t nanoseconds; bool is_null}`.
#[inline]
fn timestamp(m: &Mixed) -> (i64, i32) {
    (m.w[0] as i64, m.w[1] as u32 as i32)
}
/// `link_val`: `{ObjKey m_obj_key; TableKey m_table_key}`.
#[inline]
fn link(m: &Mixed) -> (i64, u32) {
    (m.w[0] as i64, m.w[1] as u32)
}

// --- constructors (header-inline in the C++) ----------------------------------

#[inline]
unsafe fn set_null(out: *mut Mixed) {
    (*out).m_type = 0;
}
#[inline]
unsafe fn set_int(out: *mut Mixed, v: i64) {
    (*out).m_type = (T_INT + 1) as u32;
    (*out).w[0] = v as u64;
}
/// `Mixed(float)`: null when the value is Realm's null-float NaN.
#[inline]
unsafe fn set_float(out: *mut Mixed, v: f32) {
    if v.to_bits() == NULL_FLOAT_BITS {
        set_null(out);
    } else {
        (*out).m_type = (T_FLOAT + 1) as u32;
        *((out as *mut u8).add(L::Mixed_float_val) as *mut f32) = v;
    }
}
#[inline]
unsafe fn set_double(out: *mut Mixed, v: f64) {
    if v.to_bits() == NULL_DOUBLE_BITS {
        set_null(out);
    } else {
        (*out).m_type = (T_DOUBLE + 1) as u32;
        (*out).w[0] = v.to_bits();
    }
}
#[inline]
unsafe fn set_decimal(out: *mut Mixed, v: Decimal128) {
    if dec::is_null(&v) {
        set_null(out);
    } else {
        (*out).m_type = (T_DECIMAL + 1) as u32;
        (*out).w = v.w;
    }
}

unsafe fn decimal_from_i64(v: i64) -> Decimal128 {
    let mut d = Decimal128 { w: [0; 2] };
    dec::ctor_i64(&mut d, v);
    d
}
unsafe fn decimal_from_double(v: f64, round: i32) -> Decimal128 {
    let mut d = Decimal128 { w: [0; 2] };
    dec::ctor_double(&mut d, v, round);
    d
}
/// `Decimal128(float)`: `Decimal128(double(val), RoundTo::Digits7)`.
unsafe fn decimal_from_float(v: f32) -> Decimal128 {
    decimal_from_double(v as f64, DIGITS7)
}

/// `cvttss2si` / `cvttsd2si` with a 32-bit destination.
#[inline]
fn cvtt_f32_i32(v: f32) -> i32 {
    use core::arch::x86_64::{_mm_cvttss_si32, _mm_set_ss};
    unsafe { _mm_cvttss_si32(_mm_set_ss(v)) }
}
#[inline]
fn cvtt_f64_i32(v: f64) -> i32 {
    use core::arch::x86_64::{_mm_cvttsd_si32, _mm_set_sd};
    unsafe { _mm_cvttsd_si32(_mm_set_sd(v)) }
}

// --- Mixed(const Obj&) ------------------------------------------------------------

/// `Mixed(const Obj&)`: `Mixed(ObjLink(obj.get_table()->get_key(), obj.get_key()))`.
unsafe fn ctor_obj(this: *mut Mixed, obj: *const u8) {
    // get_table() copies the TableRef; operator-> may throw (noexcept: terminate).
    let table_ref: [u64; 2] = *(obj.add(L::Obj_m_table) as *const [u64; 2]);
    let obj_key = *(obj.add(L::Obj_m_key) as *const i64);
    let table = table_ref_arrow(table_ref.as_ptr().cast());
    let table_key = *(table.add(L::Table_m_key) as *const u32);
    // ObjLink's operator bool: both keys non-null.
    if table_key != L::TableKey_null_value && obj_key != L::ObjKey_null_value {
        (*this).m_type = (T_TYPEDLINK + 1) as u32;
        let v = (this as *mut u8).add(L::Mixed_link_val);
        *(v.add(L::ObjLink_m_obj_key) as *mut i64) = obj_key;
        *(v.add(L::ObjLink_m_table_key) as *mut u32) = table_key;
    } else {
        set_null(this);
    }
}

#[export_name = "_ZN5realm5MixedC1ERKNS_3ObjE"]
pub unsafe extern "C" fn ctor_obj_c1(this: *mut Mixed, obj: *const u8) {
    ctor_obj(this, obj)
}
#[export_name = "_ZN5realm5MixedC2ERKNS_3ObjE"]
pub unsafe extern "C" fn ctor_obj_c2(this: *mut Mixed, obj: *const u8) {
    ctor_obj(this, obj)
}

// --- comparability ----------------------------------------------------------

fn is_numeric(t: i32) -> bool {
    t == T_INT || t == T_FLOAT || t == T_DOUBLE || t == T_DECIMAL || t == T_MIXED
}

/// `static bool Mixed::data_types_are_comparable(DataType, DataType)`
#[export_name = "_ZN5realm5Mixed25data_types_are_comparableENS_8DataTypeES1_"]
pub extern "C" fn data_types_are_comparable(l_type: i32, r_type: i32) -> bool {
    if l_type == r_type {
        return true;
    }
    if is_numeric(l_type) && is_numeric(r_type) {
        return true;
    }
    l_type == T_MIXED || r_type == T_MIXED
}

/// `static bool Mixed::types_are_comparable(const Mixed&, const Mixed&)`
#[export_name = "_ZN5realm5Mixed20types_are_comparableERKS0_S2_"]
pub unsafe extern "C" fn types_are_comparable(lhs: *const Mixed, rhs: *const Mixed) -> bool {
    let (l, r) = (&*lhs, &*rhs);
    if m_type(l) == m_type(r) {
        return m_type(l) != 0;
    }
    if is_null(l) || is_null(r) {
        return false;
    }
    data_types_are_comparable(get_type(l), get_type(r))
}

// --- accumulate_numeric_to --------------------------------------------------

/// `bool Mixed::accumulate_numeric_to(Decimal128&) const noexcept`
#[export_name = "_ZNK5realm5Mixed21accumulate_numeric_toERNS_10Decimal128E"]
pub unsafe extern "C" fn accumulate_numeric_to(this: *const Mixed, destination: *mut Decimal128) -> bool {
    let m = &*this;
    if is_null(m) {
        return false;
    }
    match get_type(m) {
        T_INT => {
            dec::add_assign(destination, decimal_from_i64(int_val(m)));
            true
        }
        T_DOUBLE => {
            dec::add_assign(destination, decimal_from_double(double_val(m), DIGITS15));
            true
        }
        T_FLOAT => {
            dec::add_assign(destination, decimal_from_float(float_val(m)));
            true
        }
        T_DECIMAL => {
            let v = decimal_val(m);
            if !dec::is_nan(&v) {
                dec::add_assign(destination, v);
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

// --- compare ----------------------------------------------------------------

#[inline]
fn compare_generic<T: PartialOrd>(lhs: T, rhs: T) -> i32 {
    if lhs == rhs {
        0
    } else if lhs < rhs {
        -1
    } else {
        1
    }
}

/// `compare_string`: equal, else `StringData::operator<` (a lexicographic
/// unsigned byte compare; the shorter prefix sorts first).
unsafe fn compare_bytes(a: (*const u8, usize), b: (*const u8, usize)) -> i32 {
    let (an, bn) = (a.0.is_null(), b.0.is_null());
    // operator==: same size, same nullness, same bytes.
    if a.1 == b.1 && an == bn && slice(a.0, a.1) == slice(b.0, b.1) {
        return 0;
    }
    // operator<: a null string sorts before every non-null one.
    let less = if an || bn {
        !an < !bn
    } else {
        let cmp = memcmp(a.0, b.0, a.1.min(b.1));
        cmp < 0 || (cmp == 0 && a.1 < b.1)
    };
    if less {
        -1
    } else {
        1
    }
}

/// `compare_binary`: `memcmp` over the common prefix, then the sizes.
unsafe fn compare_binary(a: (*const u8, usize), b: (*const u8, usize)) -> i32 {
    let min = a.1.min(b.1);
    let ret = memcmp(a.0, b.0, min);
    if ret == 0 {
        if a.1 > b.1 {
            return 1;
        } else if a.1 < b.1 {
            return -1;
        }
    }
    ret
}

extern "C" {
    fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32;
}

unsafe fn slice<'a>(p: *const u8, n: usize) -> &'a [u8] {
    if n == 0 {
        &[]
    } else {
        core::slice::from_raw_parts(p, n)
    }
}

fn compare_f32(a: f32, b: f32) -> i32 {
    let (an, bn) = (a.is_nan(), b.is_nan());
    if !an && !bn {
        return if a == b { 0 } else if a < b { -1 } else { 1 };
    }
    if an && bn {
        return compare_generic(a.to_bits(), b.to_bits());
    }
    if an {
        -1
    } else {
        1
    }
}

fn compare_f64(a: f64, b: f64) -> i32 {
    let (an, bn) = (a.is_nan(), b.is_nan());
    if !an && !bn {
        return if a == b { 0 } else if a < b { -1 } else { 1 };
    }
    if an && bn {
        return compare_generic(a.to_bits(), b.to_bits());
    }
    if an {
        -1
    } else {
        1
    }
}

fn compare_long_to_double(lhs: i64, rhs: f64) -> i32 {
    if rhs.is_nan() {
        return 1;
    }
    const END_OF_PRECISE_DOUBLES: i64 = 1 << 53;
    if (-END_OF_PRECISE_DOUBLES..=END_OF_PRECISE_DOUBLES).contains(&lhs) {
        return compare_f64(lhs as f64, rhs);
    }
    const BOUND_OF_LONG_RANGE: f64 = 9223372036854775808.0; // 2**63
    if rhs >= BOUND_OF_LONG_RANGE {
        return -1;
    }
    if rhs < -BOUND_OF_LONG_RANGE {
        return 1;
    }
    compare_generic(lhs, rhs as i64)
}

/// `TypeOfValue(int64_t)`: throws on 0 (out-of-line, in query_value).
unsafe fn type_of_value(attributes: i64) -> i64 {
    let mut t: i64 = 0;
    type_of_value_ctor(&mut t, attributes);
    t
}

/// `int Mixed::compare(const Mixed&) const noexcept`
#[export_name = "_ZNK5realm5Mixed7compareERKS0_"]
pub unsafe extern "C" fn compare(this: *const Mixed, other: *const Mixed) -> i32 {
    let (a, b) = (&*this, &*other);
    if is_null(a) {
        return if is_null(b) { 0 } else { -1 };
    }
    if is_null(b) {
        return 1;
    }
    let ty = get_type(a);
    let bt = get_type(b);
    match ty {
        T_BOOL => {
            if bt == T_BOOL {
                return compare_generic(bool_val(a), bool_val(b));
            }
        }
        T_INT => match bt {
            T_INT => return compare_generic(int_val(a), int_val(b)),
            T_FLOAT => return compare_long_to_double(int_val(a), float_val(b) as f64),
            T_DOUBLE => return compare_long_to_double(int_val(a), double_val(b)),
            T_DECIMAL => return dec::compare(&decimal_from_i64(int_val(a)), &decimal_val(b)),
            _ => {}
        },
        T_STRING => {
            if bt == T_STRING {
                return compare_bytes(data_val(a), data_val(b));
            }
        }
        T_BINARY => {
            if bt == T_BINARY {
                return compare_binary(data_val(a), data_val(b));
            }
        }
        T_FLOAT => match bt {
            T_INT => return -compare_long_to_double(int_val(b), float_val(a) as f64),
            T_FLOAT => return compare_f32(float_val(a), float_val(b)),
            T_DOUBLE => return compare_f64(float_val(a) as f64, double_val(b)),
            T_DECIMAL => return dec::compare(&decimal_from_float(float_val(a)), &decimal_val(b)),
            _ => {}
        },
        T_DOUBLE => match bt {
            T_INT => return -compare_long_to_double(int_val(b), double_val(a)),
            T_FLOAT => return compare_f64(double_val(a), float_val(b) as f64),
            T_DOUBLE => return compare_f64(double_val(a), double_val(b)),
            T_DECIMAL => return dec::compare(&decimal_from_double(double_val(a), DIGITS15), &decimal_val(b)),
            _ => {}
        },
        T_TIMESTAMP => {
            if bt == T_TIMESTAMP {
                // Both non-null: Timestamp ==/< reduce to (seconds, nanoseconds).
                return compare_generic(timestamp(a), timestamp(b));
            }
        }
        T_OBJECTID => {
            if bt == T_OBJECTID {
                return compare_generic(bytes_val::<12>(a), bytes_val::<12>(b));
            }
        }
        T_DECIMAL => match bt {
            T_INT => return dec::compare(&decimal_val(a), &decimal_from_i64(int_val(b))),
            T_FLOAT => return dec::compare(&decimal_val(a), &decimal_from_float(float_val(b))),
            T_DOUBLE => return dec::compare(&decimal_val(a), &decimal_from_double(double_val(b), DIGITS15)),
            T_DECIMAL => return dec::compare(&decimal_val(a), &decimal_val(b)),
            _ => {}
        },
        T_LINK => {
            if bt == T_LINK {
                return compare_generic(int_val(a), int_val(b));
            }
        }
        T_TYPEDLINK => {
            if is_type(b, T_TYPEDLINK) {
                // ObjLink::operator<: table key first, then object key.
                let (ak, at) = link(a);
                let (bk, bt2) = link(b);
                return compare_generic((at, ak), (bt2, bk));
            }
        }
        T_UUID => {
            if bt == T_UUID {
                return compare_generic(bytes_val::<16>(a), bytes_val::<16>(b));
            }
        }
        _ => {
            if ty == T_TYPEOFVALUE && bt == T_TYPEOFVALUE {
                let ta = type_of_value(int_val(a));
                let tb = type_of_value(int_val(b));
                return if ta & tb != 0 { 0 } else { compare_generic(int_val(a), int_val(b)) };
            }
            if ty == T_LIST || ty == T_DICTIONARY || ty == T_SET {
                return compare_generic(m_type(a), m_type(b));
            }
            assert_release_failed(b"Assertion failed: false && \"Compare not supported for this column type\"\0", 342);
        }
    }
    // Rank of types as a fallback (the REALM_ASSERT on distinct ranks is compiled out).
    if SORTING_RANK[m_type(a) as usize] > SORTING_RANK[m_type(b) as usize] {
        1
    } else {
        -1
    }
}

// --- export_to_type<T> --------------------------------------------------------

/// `int64_t export_to_type() const` (the assert on Int is compiled out).
#[export_name = "_ZNK5realm5Mixed14export_to_typeIlEET_v"]
pub unsafe extern "C" fn export_to_long(this: *const Mixed) -> i64 {
    int_val(&*this)
}

#[export_name = "_ZNK5realm5Mixed14export_to_typeIfEET_v"]
pub unsafe extern "C" fn export_to_float(this: *const Mixed) -> f32 {
    let m = &*this;
    match get_type(m) {
        T_INT => int_val(m) as f32,
        T_FLOAT => float_val(m),
        _ => 0.0,
    }
}

#[export_name = "_ZNK5realm5Mixed14export_to_typeIdEET_v"]
pub unsafe extern "C" fn export_to_double(this: *const Mixed) -> f64 {
    let m = &*this;
    match get_type(m) {
        T_INT => int_val(m) as f64,
        T_FLOAT => float_val(m) as f64,
        T_DOUBLE => double_val(m),
        _ => 0.0,
    }
}

#[export_name = "_ZNK5realm5Mixed14export_to_typeINS_10Decimal128EEET_v"]
pub unsafe extern "C" fn export_to_decimal(this: *const Mixed) -> Decimal128 {
    let m = &*this;
    match get_type(m) {
        T_INT => decimal_from_i64(int_val(m)),
        T_FLOAT => decimal_from_float(float_val(m)),
        T_DOUBLE => decimal_from_double(double_val(m), DIGITS15),
        T_DECIMAL => decimal_val(m),
        _ => {
            let mut d = Decimal128 { w: [0; 2] };
            dec::ctor_default(&mut d);
            d
        }
    }
}

/// String or Binary as `{data, size}`, else a null `StringData`/`BinaryData`.
#[export_name = "_ZNK5realm5Mixed14export_to_typeINS_10StringDataEEET_v"]
pub unsafe extern "C" fn export_to_string(this: *const Mixed) -> StringDataV {
    export_to_data(&*this)
}
#[export_name = "_ZNK5realm5Mixed14export_to_typeINS_10BinaryDataEEET_v"]
pub unsafe extern "C" fn export_to_binary(this: *const Mixed) -> StringDataV {
    export_to_data(&*this)
}
fn export_to_data(m: &Mixed) -> StringDataV {
    if is_type(m, T_STRING) || is_type(m, T_BINARY) {
        let (data, size) = data_val(m);
        return StringDataV { data, size };
    }
    StringDataV { data: core::ptr::null(), size: 0 }
}

// --- get<std::optional<T>> ----------------------------------------------------
// std::optional<T> is `{T payload; bool engaged}`, trivially copyable here; the
// repr(C) mirrors below get the same SysV classification as the C++ type.

#[repr(C)]
pub struct OptI64 {
    v: i64,
    engaged: bool,
}
#[repr(C)]
pub struct OptBool {
    v: bool,
    engaged: bool,
}
#[repr(C)]
pub struct OptF32 {
    v: f32,
    engaged: bool,
}
#[repr(C)]
pub struct OptF64 {
    v: f64,
    engaged: bool,
}
#[repr(C)]
pub struct OptObjectId {
    v: [u8; 12],
    engaged: bool,
}
#[repr(C)]
pub struct OptUuid {
    v: [u8; 16],
    engaged: bool,
}
const _: () = assert!(core::mem::size_of::<OptUuid>() == L::OPTIONAL_UUID_SIZE);

#[export_name = "_ZNK5realm5Mixed3getISt8optionalIlEEET_v"]
pub unsafe extern "C" fn get_opt_i64(this: *const Mixed) -> OptI64 {
    let m = &*this;
    OptI64 { v: if is_null(m) { 0 } else { int_val(m) }, engaged: !is_null(m) }
}
#[export_name = "_ZNK5realm5Mixed3getISt8optionalIbEEET_v"]
pub unsafe extern "C" fn get_opt_bool(this: *const Mixed) -> OptBool {
    let m = &*this;
    OptBool { v: !is_null(m) && bool_val(m), engaged: !is_null(m) }
}
#[export_name = "_ZNK5realm5Mixed3getISt8optionalIfEEET_v"]
pub unsafe extern "C" fn get_opt_f32(this: *const Mixed) -> OptF32 {
    let m = &*this;
    OptF32 { v: if is_null(m) { 0.0 } else { float_val(m) }, engaged: !is_null(m) }
}
#[export_name = "_ZNK5realm5Mixed3getISt8optionalIdEEET_v"]
pub unsafe extern "C" fn get_opt_f64(this: *const Mixed) -> OptF64 {
    let m = &*this;
    OptF64 { v: if is_null(m) { 0.0 } else { double_val(m) }, engaged: !is_null(m) }
}
#[export_name = "_ZNK5realm5Mixed3getISt8optionalINS_8ObjectIdEEEET_v"]
pub unsafe extern "C" fn get_opt_object_id(this: *const Mixed) -> OptObjectId {
    let m = &*this;
    OptObjectId { v: if is_null(m) { [0; 12] } else { bytes_val::<12>(m) }, engaged: !is_null(m) }
}
#[export_name = "_ZNK5realm5Mixed3getISt8optionalINS_4UUIDEEEET_v"]
pub unsafe extern "C" fn get_opt_uuid(ret: *mut OptUuid, this: *const Mixed) -> *mut OptUuid {
    let m = &*this;
    if is_null(m) {
        (*ret).engaged = false;
    } else {
        (*ret).v = bytes_val::<16>(m);
        (*ret).engaged = true;
    }
    ret
}

// --- arithmetic ---------------------------------------------------------------

/// `get_common_type`: `std::max(t1, t2)`.
#[inline]
fn common_type(a: &Mixed, b: &Mixed) -> i32 {
    get_type(a).max(get_type(b))
}

unsafe fn arith(
    ret: *mut Mixed,
    this: *const Mixed,
    rhs: *const Mixed,
    int_op: unsafe fn(i64, i64) -> i64,
    float_op: fn(f32, f32) -> f32,
    double_op: fn(f64, f64) -> f64,
    dec_op: unsafe fn(Decimal128, Decimal128) -> Decimal128,
) -> *mut Mixed {
    let (a, b) = (&*this, &*rhs);
    if !is_null(a) && !is_null(b) {
        match common_type(a, b) {
            T_INT => {
                set_int(ret, int_op(export_to_long(a), export_to_long(b)));
                return ret;
            }
            T_FLOAT => {
                set_float(ret, float_op(export_to_float(a), export_to_float(b)));
                return ret;
            }
            T_DOUBLE => {
                set_double(ret, double_op(export_to_double(a), export_to_double(b)));
                return ret;
            }
            T_DECIMAL => {
                set_decimal(ret, dec_op(export_to_decimal(a), export_to_decimal(b)));
                return ret;
            }
            _ => {}
        }
    }
    set_null(ret);
    ret
}

/// `Decimal128 operator+(Decimal128 rhs) const`: copy, then `+=`.
unsafe fn dec_add(mut a: Decimal128, b: Decimal128) -> Decimal128 {
    dec::add_assign(&mut a, b);
    a
}
unsafe fn dec_sub(mut a: Decimal128, b: Decimal128) -> Decimal128 {
    dec::sub_assign(&mut a, b);
    a
}
unsafe fn dec_mul(a: Decimal128, b: Decimal128) -> Decimal128 {
    dec::mul_dec(&a, b)
}
unsafe fn dec_div(a: Decimal128, b: Decimal128) -> Decimal128 {
    dec::div_dec(&a, b)
}

/// Int `/`: a zero divisor saturates; otherwise `idiv`, which traps on
/// `INT64_MIN / -1` exactly as the C++ does.
unsafe fn int_div(dividend: i64, divisor: i64) -> i64 {
    if divisor == 0 {
        return if dividend < 0 { i64::MIN } else { i64::MAX };
    }
    let quotient: i64;
    core::arch::asm!(
        "cqo",
        "idiv {d}",
        d = in(reg) divisor,
        inout("rax") dividend => quotient,
        out("rdx") _,
        options(nomem, nostack),
    );
    quotient
}

// SSE arithmetic with the oracle's operand order. When both inputs are NaN the
// result carries the destination operand's payload, so the order is visible.
// GCC commuted `+` and `*` (destination = rhs) and kept `-` and `/` (= this).
macro_rules! sse_op {
    ($name:ident, $t:ty, $insn:literal) => {
        #[inline]
        fn $name(dst: $t, src: $t) -> $t {
            let mut d = dst;
            unsafe {
                core::arch::asm!(concat!($insn, " {d}, {s}"), d = inout(xmm_reg) d, s = in(xmm_reg) src,
                                 options(pure, nomem, nostack));
            }
            d
        }
    };
}
sse_op!(addss, f32, "addss");
sse_op!(subss, f32, "subss");
sse_op!(mulss, f32, "mulss");
sse_op!(divss, f32, "divss");
sse_op!(addsd, f64, "addsd");
sse_op!(subsd, f64, "subsd");
sse_op!(mulsd, f64, "mulsd");
sse_op!(divsd, f64, "divsd");

#[export_name = "_ZNK5realm5MixedplERKS0_"]
pub unsafe extern "C" fn add(ret: *mut Mixed, this: *const Mixed, rhs: *const Mixed) -> *mut Mixed {
    arith(ret, this, rhs, |a, b| a.wrapping_add(b), |a, b| addss(b, a), |a, b| addsd(b, a), dec_add)
}
#[export_name = "_ZNK5realm5MixedmiERKS0_"]
pub unsafe extern "C" fn sub(ret: *mut Mixed, this: *const Mixed, rhs: *const Mixed) -> *mut Mixed {
    arith(ret, this, rhs, |a, b| a.wrapping_sub(b), subss, subsd, dec_sub)
}
#[export_name = "_ZNK5realm5MixedmlERKS0_"]
pub unsafe extern "C" fn mul(ret: *mut Mixed, this: *const Mixed, rhs: *const Mixed) -> *mut Mixed {
    arith(ret, this, rhs, |a, b| a.wrapping_mul(b), |a, b| mulss(b, a), |a, b| mulsd(b, a), dec_mul)
}
#[export_name = "_ZNK5realm5MixeddvERKS0_"]
pub unsafe extern "C" fn div(ret: *mut Mixed, this: *const Mixed, rhs: *const Mixed) -> *mut Mixed {
    arith(ret, this, rhs, int_div, divss, divsd, dec_div)
}

// --- hash -----------------------------------------------------------------------

/// `size_t Mixed::hash() const`
#[export_name = "_ZNK5realm5Mixed4hashEv"]
pub unsafe extern "C" fn hash(this: *const Mixed) -> usize {
    let m = &*this;
    if is_null(m) {
        return 0;
    }
    match get_type(m) {
        T_INT => int_val(m) as usize,
        T_BOOL => {
            if bool_val(m) {
                0xdead_beef
            } else {
                0xcafe_babe
            }
        }
        T_FLOAT => murmur2_or_cityhash(val(m), 4),
        T_DOUBLE => murmur2_or_cityhash(val(m), 8),
        // StringData::hash(): 0 for a null pointer.
        T_STRING | T_BINARY => {
            let (data, size) = data_val(m);
            if data.is_null() {
                0
            } else {
                murmur2_or_cityhash(data, size)
            }
        }
        T_TIMESTAMP => {
            let (s, ns) = timestamp(m);
            (s as usize) ^ (ns as isize as usize)
        }
        T_OBJECTID => object_id_hash(val(m) as *const ObjectIdV),
        T_UUID => murmur2_or_cityhash(val(m), 16),
        T_TYPEDLINK => murmur2_or_cityhash(val(m), 12),
        T_DECIMAL => murmur2_or_cityhash(val(m), 16),
        T_MIXED | T_LINK => {
            assert_release_failed(b"Assertion failed: false && \"Hash not supported for this column type\"\0", 649)
        }
        _ => 0,
    }
}

// --- get_index_data -------------------------------------------------------------

unsafe fn index_int(buffer: *mut [u8; 16], i: i64) -> StringDataV {
    let b = buffer as *mut u8;
    core::ptr::copy_nonoverlapping(i.to_ne_bytes().as_ptr(), b, 8);
    StringDataV { data: b, size: 8 }
}

/// `StringData Mixed::get_index_data(std::array<char, 16>&) const noexcept`
#[export_name = "_ZNK5realm5Mixed14get_index_dataERSt5arrayIcLm16EE"]
pub unsafe extern "C" fn get_index_data(this: *const Mixed, buffer: *mut [u8; 16]) -> StringDataV {
    let m = &*this;
    if is_null(m) {
        return StringDataV { data: core::ptr::null(), size: 0 };
    }
    let b = buffer as *mut u8;
    let ty = get_type(m);
    match ty {
        T_INT => return index_int(buffer, int_val(m)),
        T_BOOL => return index_int(buffer, bool_val(m) as i64),
        T_FLOAT => {
            let v = float_val(m);
            let i = cvtt_f32_i32(v);
            if i as f32 == v {
                return index_int(buffer, i as i64);
            }
            core::ptr::copy_nonoverlapping(val(m), b, 4);
            return StringDataV { data: b, size: 4 };
        }
        T_DOUBLE => {
            let v = double_val(m);
            let i = cvtt_f64_i32(v);
            if i as f64 == v {
                return index_int(buffer, i as i64);
            }
            core::ptr::copy_nonoverlapping(val(m), b, 8);
            return StringDataV { data: b, size: 8 };
        }
        T_STRING | T_BINARY => {
            let (data, size) = data_val(m);
            return StringDataV { data, size };
        }
        T_TIMESTAMP => {
            let (s, ns) = timestamp(m);
            core::ptr::copy_nonoverlapping(s.to_ne_bytes().as_ptr(), b, 8);
            core::ptr::copy_nonoverlapping(ns.to_ne_bytes().as_ptr(), b.add(8), 4);
            return StringDataV { data: b, size: 12 };
        }
        T_OBJECTID => {
            core::ptr::copy_nonoverlapping(val(m), b, 12);
            return StringDataV { data: b, size: 12 };
        }
        T_DECIMAL => {
            let v = decimal_val(m);
            let mut i: i64 = 0;
            if dec::to_int(&v, &mut i) {
                return index_int(buffer, i);
            }
            core::ptr::copy_nonoverlapping(val(m), b, 16);
            return StringDataV { data: b, size: 16 };
        }
        T_UUID => {
            core::ptr::copy_nonoverlapping(val(m), b, 16);
            return StringDataV { data: b, size: 16 };
        }
        T_TYPEDLINK => {
            let (k2, k1) = link(m);
            core::ptr::copy_nonoverlapping(k1.to_ne_bytes().as_ptr(), b, 4);
            core::ptr::copy_nonoverlapping(k2.to_ne_bytes().as_ptr(), b.add(4), 8);
            return StringDataV { data: b, size: 12 };
        }
        T_MIXED | T_LINK => {}
        _ => {
            if ty == T_DICTIONARY {
                return StringDataV { data: b"__Dictionary__\0".as_ptr(), size: 14 };
            }
            if ty == T_LIST {
                return StringDataV { data: b"__List__\0".as_ptr(), size: 8 };
            }
        }
    }
    assert_release_failed(b"Assertion failed: false && \"Index not supported for this column type\"\0", 753)
}

// --- use_buffer -------------------------------------------------------------------

/// `buf = std::string(data, size)`: libstdc++ builds the temporary (heap
/// buffer of exactly `size + 1` past 15 chars), then move-assigns it. A short
/// temporary is copied into `buf`'s current buffer; a heap one is stolen, and
/// `buf`'s old heap buffer (if any) is freed with the temporary.
unsafe fn assign_from_bytes(buf: *mut u8, data: *const u8, size: usize) {
    if data.is_null() && size != 0 {
        throw_logic_error(b"basic_string: construction from null is not valid\0".as_ptr());
    }
    let mut tmp = StdStringObj::new();
    std_string_from_bytes(tmp.ptr(), slice(data, size));
    tmp.constructed(std_string_dispose);
    let t = tmp.ptr();
    let t_local = t.add(L::StdString_local_buf);
    let t_ptr = *(t.add(L::StdString_ptr) as *const *mut u8);
    let b_local = buf.add(L::StdString_local_buf);
    let b_ptr = *(buf.add(L::StdString_ptr) as *const *mut u8);
    if t_ptr == t_local {
        // Short source: copy into whatever buffer `buf` has now.
        core::ptr::copy_nonoverlapping(t_local, b_ptr, size);
        *b_ptr.add(size) = 0;
        *(buf.add(L::StdString_len) as *mut usize) = size;
        tmp.destroy();
        return;
    }
    let t_cap = *(t.add(L::StdString_heap_capacity) as *const usize);
    *(buf.add(L::StdString_ptr) as *mut *mut u8) = t_ptr;
    *(buf.add(L::StdString_len) as *mut usize) = size;
    if b_ptr != b_local {
        // The temporary takes buf's old heap buffer and frees it.
        let b_cap = *(buf.add(L::StdString_heap_capacity) as *const usize);
        *(buf.add(L::StdString_heap_capacity) as *mut usize) = t_cap;
        *(t.add(L::StdString_ptr) as *mut *mut u8) = b_ptr;
        *(t.add(L::StdString_heap_capacity) as *mut usize) = b_cap;
    } else {
        *(buf.add(L::StdString_heap_capacity) as *mut usize) = t_cap;
        *(t.add(L::StdString_ptr) as *mut *mut u8) = t_local;
    }
    *(t.add(L::StdString_len) as *mut usize) = 0;
    let p = *(t.add(L::StdString_ptr) as *const *mut u8);
    *p = 0;
    tmp.destroy();
}

/// `void Mixed::use_buffer(std::string&) noexcept`
#[export_name = "_ZN5realm5Mixed10use_bufferERNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C" fn use_buffer(this: *mut Mixed, buf: *mut u8) {
    let m = &*this;
    if is_null(m) {
        return;
    }
    let ty = get_type(m);
    if ty != T_STRING && ty != T_BINARY {
        return;
    }
    let (data, size) = data_val(m);
    assign_from_bytes(buf, data, size);
    (*this).w[0] = *(buf.add(L::StdString_ptr) as *const u64);
    (*this).w[1] = *(buf.add(L::StdString_len) as *const u64);
}

// --- operator<< and to_string -----------------------------------------------------

/// `out << std::string(tmp)` then destroy `tmp`: the string in `tmp` was
/// returned by one of the `print_value` overloads.
unsafe fn insert_string_obj(out: *mut Ostream, tmp: &mut StdStringObj) {
    let t = tmp.ptr();
    let p = *(t.add(L::StdString_ptr) as *const *const u8);
    let n = *(t.add(L::StdString_len) as *const usize);
    ostream_insert(out, p, n as isize);
    tmp.destroy();
}

/// `print_value<ObjLink>` (the generic template): a `std::stringstream` gets
/// `'{' << "TableKey(" << key << ")" << ',' << "ObjKey(" << key << ")" << '}'`.
unsafe fn print_value_obj_link(ret: *mut u8, obj_key: i64, table_key: u32) {
    let mut ss = CxxObj::<STRINGSTREAM_WORDS>::new();
    stringstream_ctor(ss.ptr());
    ss.constructed(destroy_stringstream);
    let o = ss.ptr().add(L::StdStringstream_ostream);
    insert_char(o, b'{');
    insert_cstr(o, c"TableKey(");
    ostream_insert_ulong(o, table_key as u64);
    insert_cstr(o, c")");
    insert_char(o, b',');
    insert_cstr(o, c"ObjKey(");
    ostream_insert_long(o, obj_key);
    insert_cstr(o, c")");
    insert_char(o, b'}');
    stringstream_str(ret, ss.ptr());
    release_stringstream_buf(ss.ptr());
    ss.destroy();
}

unsafe fn print_mixed(out: *mut Ostream, m: &Mixed) -> *mut Ostream {
    if is_null(m) {
        insert_cstr(out, c"null");
        return out;
    }
    let mut tmp = StdStringObj::new();
    match get_type(m) {
        T_INT => {
            ostream_insert_long(out, int_val(m));
        }
        T_BOOL => {
            insert_cstr(out, if bool_val(m) { c"true" } else { c"false" });
        }
        T_FLOAT => {
            ostream_insert_double(out, float_val(m) as f64);
        }
        T_DOUBLE => {
            ostream_insert_double(out, double_val(m));
        }
        T_STRING => {
            let (data, size) = data_val(m);
            print_value_string(tmp.ptr(), data, size);
            tmp.constructed(std_string_dispose);
            insert_string_obj(out, &mut tmp);
        }
        T_BINARY => {
            let (data, size) = data_val(m);
            print_value_binary(tmp.ptr(), data, size);
            tmp.constructed(std_string_dispose);
            insert_string_obj(out, &mut tmp);
        }
        T_TIMESTAMP => {
            print_value_timestamp(tmp.ptr(), m.w[0], m.w[1]);
            tmp.constructed(std_string_dispose);
            insert_string_obj(out, &mut tmp);
        }
        T_DECIMAL => {
            let d = decimal_val(m);
            dec::to_string(tmp.ptr(), &d);
            tmp.constructed(std_string_dispose);
            insert_string_obj(out, &mut tmp);
        }
        T_OBJECTID => {
            print_value_object_id(tmp.ptr(), m.w[0], m.w[1]);
            tmp.constructed(std_string_dispose);
            insert_string_obj(out, &mut tmp);
        }
        T_LINK => {
            print_value_obj_key(tmp.ptr(), int_val(m));
            tmp.constructed(std_string_dispose);
            insert_string_obj(out, &mut tmp);
        }
        T_TYPEDLINK => {
            let (k, t) = link(m);
            print_value_obj_link(tmp.ptr(), k, t);
            tmp.constructed(std_string_dispose);
            insert_string_obj(out, &mut tmp);
        }
        T_UUID => {
            print_value_uuid(tmp.ptr(), m.w[0], m.w[1]);
            tmp.constructed(std_string_dispose);
            insert_string_obj(out, &mut tmp);
        }
        _ => {
            if is_type(m, T_LIST) {
                insert_cstr(out, c"list");
            } else if is_type(m, T_SET) {
                insert_cstr(out, c"set");
            } else if is_type(m, T_DICTIONARY) {
                insert_cstr(out, c"dictionary");
            }
        }
    }
    out
}

/// `std::ostream& operator<<(std::ostream&, const Mixed&)`
#[export_name = "_ZN5realmlsERSoRKNS_5MixedE"]
pub unsafe extern "C-unwind" fn ostream_mixed(out: *mut Ostream, m: *const Mixed) -> *mut Ostream {
    print_mixed(out, &*m)
}

/// `std::string Mixed::to_string(size_t max_size) const noexcept`
#[export_name = "_ZNK5realm5Mixed9to_stringB5cxx11Em"]
pub unsafe extern "C" fn to_string(ret: *mut u8, this: *const Mixed, max_size: usize) -> *mut u8 {
    let m = &*this;
    if is_type(m, T_STRING) {
        // std::string ret = "\""; ret += std::string(string_val) (or the
        // first max_size bytes + " ..."); ret += "\"";
        let (data, size) = data_val(m);
        let s = slice(data, size);
        std_string_from_bytes(ret, b"\"");
        let mut tg = StdStringObj::new();
        if size <= max_size {
            std_string_from_bytes(tg.ptr(), s);
            tg.constructed(std_string_dispose);
        } else {
            std_string_from_bytes(tg.ptr(), &s[..max_size]);
            tg.constructed(std_string_dispose);
            s_append(tg.ptr(), b" ...");
        }
        s_append(ret, s_bytes(tg.ptr()));
        tg.destroy();
        s_append(ret, b"\"");
        return ret;
    }
    if is_type(m, T_BINARY) {
        const SIZE_ONE_HEX_OUT: usize = 3;
        let (data, size) = data_val(m);
        let s = slice(data, size);
        let hex = &HEX_CHARS_WITH_PREFIX[8..];
        let mut ostr = CxxObj::<OSTRINGSTREAM_WORDS>::new();
        ostringstream_ctor(ostr.ptr());
        ostr.constructed(destroy_ostringstream);
        let o = ostr.ptr().add(L::StdOstringstream_ostream);
        insert_char(o, b'"');
        let mut out_size = 0usize;
        let mut capped = false;
        for &byte in s {
            out_size += SIZE_ONE_HEX_OUT;
            if out_size > max_size {
                capped = true;
                break;
            }
            let c = byte as i8;
            // hex_chars[c >> 4] with a signed char: index -8..-1 reads the
            // zero bytes in front of the array.
            insert_char(o, HEX_CHARS_WITH_PREFIX[(8 + (c >> 4) as isize) as usize]);
            insert_char(o, hex[(c & 0xF) as usize]);
            insert_char(o, b' ');
        }
        if capped {
            insert_cstr(o, c"...");
        }
        insert_char(o, b'"');
        ostringstream_str(ret, ostr.ptr());
        release_ostringstream_buf(ostr.ptr());
        ostr.destroy();
        return ret;
    }
    if is_type(m, T_TIMESTAMP) {
        let mut buffer = [0u8; 32];
        let p = timestamp_to_string(val(m), &mut buffer);
        std_string_from_bytes(ret, slice(p, strlen(p)));
        return ret;
    }
    let mut ostr = CxxObj::<OSTRINGSTREAM_WORDS>::new();
    ostringstream_ctor(ostr.ptr());
    ostr.constructed(destroy_ostringstream);
    print_mixed(ostr.ptr().add(L::StdOstringstream_ostream), m);
    ostringstream_str(ret, ostr.ptr());
    release_ostringstream_buf(ostr.ptr());
    ostr.destroy();
    ret
}
