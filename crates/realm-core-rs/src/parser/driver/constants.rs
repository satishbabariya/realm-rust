//! Constants: `ConstantNode` (`decode_b64`, `get_value`, `visit`,
//! `copy_list_of_args`) and `ListNode::visit`.


use crate::table::Table;
use super::cmp::*;
use super::nodes::*;
use super::*;
use crate::abi::decimal::Decimal128;
use crate::db::p_callback;
use crate::obj::{mixed_key, mixed_link, mixed_null, mixed_string, mixed_timestamp, ObjLink};
use crate::parser::qe::misc::{cbv_new, cml_new, cml_set, csv_construct, CSV_SIZE_PUB};
use crate::parser::qe::sub::s_description;
use crate::query_expression::{vb_default, vb_init, vb_set_mixed, vb_size, NewGuard, VAL_BASE, VAL_CMP, VAL_SIZE};
use crate::table::aggregates::{mixed_double, mixed_float};
use super::args::mixed_dec;
use crate::utilities::Tm;
use crate::serializer::s_len;
use core::arch::x86_64::{_mm_cvttsd_si64, _mm_cvttss_si64, _mm_set_sd, _mm_set_ss};
use crate::query_value::ctor_tags_c1 as type_of_value_from_tags;
use crate::terminate::terminate_with_info;

core::arch::global_asm!(include_str!("catch.s"), options(att_syntax));

// ConstantNode::Type
const NUMBER: i32 = 0;
const INFINITY_VAL: i32 = 1;
const NAN_VAL: i32 = 2;
const FLOAT: i32 = 3;
const STRING: i32 = 4;
const STRING_BASE64: i32 = 5;
const BINARY_STR: i32 = 6;
const BINARY_BASE64: i32 = 7;
const TIMESTAMP: i32 = 8;
const UUID_T: i32 = 9;
const OID: i32 = 10;
const LINK: i32 = 11;
const TYPED_LINK: i32 = 12;
const NULL_VAL: i32 = 13;
const TRUE: i32 = 14;
const FALSE: i32 = 15;
const ARG: i32 = 16;

/// `std::istringstream` (libstdc++): 384 bytes; the `basic_ios` virtual
/// base at 120, its stream state at +32.
const ISS_SIZE: usize = 384;
const ISS_IOS: usize = 120;
const IOS_STATE: usize = 32;
const IOS_IN: u32 = 8;

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZTVN5realm5ValueIlEE"]
    static VT_VALUE_INT: [*const u8; 0];
    #[link_name = "_ZTVN5realm5ValueIfEE"]
    static VT_VALUE_FLOAT: [*const u8; 0];
    #[link_name = "_ZTVN5realm5ValueIdEE"]
    static VT_VALUE_DOUBLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm5ValueINS_10Decimal128EEE"]
    static VT_VALUE_DECIMAL: [*const u8; 0];
    #[link_name = "_ZTVN5realm5ValueINS_9TimestampEEE"]
    static VT_VALUE_TIMESTAMP: [*const u8; 0];
    #[link_name = "_ZTVN5realm5ValueINS_4UUIDEEE"]
    static VT_VALUE_UUID: [*const u8; 0];
    #[link_name = "_ZTVN5realm5ValueINS_8ObjectIdEEE"]
    static VT_VALUE_OBJECT_ID: [*const u8; 0];
    #[link_name = "_ZTVN5realm5ValueINS_6ObjKeyEEE"]
    static VT_VALUE_OBJ_KEY: [*const u8; 0];
    #[link_name = "_ZTVN5realm5ValueINS_7ObjLinkEEE"]
    static VT_VALUE_OBJ_LINK: [*const u8; 0];
    #[link_name = "_ZTVN5realm5ValueIbEE"]
    static VT_VALUE_BOOL: [*const u8; 0];
    #[link_name = "_ZTVN5realm5ValueINS_10BinaryDataEEE"]
    static VT_VALUE_BINARY: [*const u8; 0];
    #[link_name = "_ZTVN5realm5ValueINS_4nullEEE"]
    static VT_VALUE_NULL: [*const u8; 0];
    #[link_name = "_ZTVN5realm5ValueINS_11TypeOfValueEEE"]
    static VT_VALUE_TYPE_OF_VALUE: [*const u8; 0];
    #[link_name = "_ZTVN5realm19ConstantStringValueE"]
    static VT_CONSTANT_STRING_VALUE: [*const u8; 0];
    #[link_name = "_ZTVN5realm19ConstantBinaryValueE"]
    static VT_CONSTANT_BINARY_VALUE: [*const u8; 0];
    #[link_name = "_ZTVN5realm17ConstantMixedListE"]
    static VT_CONSTANT_MIXED_LIST: [*const u8; 0];

    fn __isoc23_strtol(s: *const u8, end: *mut *mut u8, base: i32) -> i64;
    fn __isoc23_strtoll(s: *const u8, end: *mut *mut u8, base: i32) -> i64;
    fn __isoc23_sscanf(s: *const u8, fmt: *const u8, ...) -> i32;
    fn strtof(s: *const u8, end: *mut *mut u8) -> f32;
    fn strtod(s: *const u8, end: *mut *mut u8) -> f64;

    fn realm_rs_drv_catch_runtime_error(
        f: unsafe extern "C-unwind" fn(*mut u8),
        h: unsafe extern "C-unwind" fn(*mut u8, *const u8),
        d: *mut u8,
    ) -> bool;
}
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNSt7__cxx1119basic_istringstreamIcSt11char_traitsIcESaIcEEC1ERKNS_12basic_stringIcS2_S3_EESt13_Ios_Openmode"]
    fn istringstream_c1(this: *mut u8, s: *const u8, mode: u32);
    #[link_name = "_ZNSt7__cxx1119basic_istringstreamIcSt11char_traitsIcESaIcEED1Ev"]
    fn istringstream_d1(this: *mut u8);
    #[link_name = "_ZNSt6locale7classicEv"]
    fn locale_classic() -> *const u8;
    #[link_name = "_ZNSt6localeD1Ev"]
    fn locale_d1(this: *mut u8);
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE5imbueERKSt6locale"]
    fn ios_imbue(ret: *mut u8, this: *mut u8, loc: *const u8) -> *mut u8;
    #[link_name = "_ZNSi10_M_extractIlEERSiRT_"]
    fn istream_extract_long(this: *mut u8, v: *mut i64) -> *mut u8;
    #[link_name = "_ZNSi10_M_extractIfEERSiRT_"]
    fn istream_extract_float(this: *mut u8, v: *mut f32) -> *mut u8;
    #[link_name = "_ZNSi10_M_extractIdEERSiRT_"]
    fn istream_extract_double(this: *mut u8, v: *mut f64) -> *mut u8;
}

const DRIVER_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/parser/driver.cpp\0");

// --- Mixed construction ------------------------------------------------------

fn mixed_bool(b: bool) -> Mixed {
    Mixed { m_type: (T_BOOL + 1) as u32, _pad: 0, w: [b as u64, 0] }
}
fn mixed_int(v: i64) -> Mixed {
    Mixed { m_type: (T_INT + 1) as u32, _pad: 0, w: [v as u64, 0] }
}
fn mixed_binary(data: *const u8, n: usize) -> Mixed {
    if data.is_null() {
        mixed_null()
    } else {
        Mixed { m_type: (T_BINARY + 1) as u32, _pad: 0, w: [data as u64, n as u64] }
    }
}
fn mixed_sd(data: *const u8, n: usize) -> Mixed {
    mixed_string(crate::array_string_short::StringData { data, size: n })
}

// --- small std::string helpers ---------------------------------------------------

/// `std::string::resize(n)` (growing appends NULs).
///
/// # Safety
///
/// `s` points to a live `std::string`.
unsafe fn s_resize(s: *mut u8, n: usize) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let len = s_len(s);
        if n > len {
            crate::serializer::string_reserve(s, n);
            core::ptr::write_bytes(s_ptr(s).add(len), 0, n - len);
        }
        crate::serializer::s_set_len(s, n);
    }
}

/// A NUL-terminated local `std::string` copy (`substr(...).c_str()`).
/// Never moved once filled (the bytes may live in its local buffer): build
/// it with `tmp!`.
struct Tmp(LocalString, bool);
macro_rules! tmp {
    ($name:ident, $b:expr) => {
        let mut $name = Tmp(LocalString::new(), false);
        // SAFETY: the `Tmp` is new and stays in this binding until it drops.
        // (Some callers already sit inside an unsafe block.)
        #[allow(unused_unsafe)]
        unsafe {
            $name.fill($b)
        };
    };
}
impl Tmp {
    /// Frees the string once filled.
    fn dispose(&mut self) {
        if core::mem::replace(&mut self.1, false) {
            // SAFETY: the flag is set only while the buffer holds a live string.
            unsafe { std_string_dispose(self.0.ptr()) }
        }
    }
    /// Builds the string from `b`.
    ///
    /// # Safety
    ///
    /// The `Tmp` is empty, and is not moved afterwards (the string may point
    /// into its own buffer).
    unsafe fn fill(&mut self, b: &[u8]) {
        // SAFETY: the buffer holds no live string (the caller's contract).
        unsafe { std_string_from_bytes(self.0.ptr(), b) };
        self.1 = true;
    }
    /// `c_str()`: the data pointer, null when the string was never filled.
    fn c(&mut self) -> *const u8 {
        // SAFETY: reads the data-pointer word of the local `std::string` buffer.
        unsafe { s_ptr(self.0.ptr()) }
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        self.dispose()
    }
}

/// `std::string::substr(pos, n)` bounds (pos <= size is checked by the callers).
fn substr(b: &[u8], pos: usize, n: usize) -> &[u8] {
    let pos = pos.min(b.len());
    let end = pos + n.min(b.len() - pos);
    &b[pos..end]
}
fn find(b: &[u8], c: u8) -> usize {
    b.iter().position(|&x| x == c).unwrap_or(usize::MAX)
}

/// `std::string::substr(pos)` with the out-of-range check.
fn substr_checked(b: &[u8], pos: usize) -> &[u8] {
    if pos > b.len() {
        // SAFETY: the format takes a C string and two `size_t`s, as passed.
        unsafe {
            crate::query_engine::throw_out_of_range_fmt(
                c"%s: __pos (which is %zu) > this->size() (which is %zu)".as_ptr().cast(),
                c"basic_string::substr".as_ptr().cast::<u8>(),
                pos,
                b.len(),
            )
        };
    }
    &b[pos..]
}

// --- string_to<T> ------------------------------------------------------------

/// `std::istringstream iss(s); iss.imbue(std::locale::classic()); iss >> value;`
/// Returns whether the stream failed.
///
/// # Safety
///
/// `s` points to a live `std::string`, and `extract` is the libstdc++
/// `operator>>` for `T`, writing to `value`.
unsafe fn iss_extract<T>(s: *const u8, value: *mut T, extract: unsafe extern "C-unwind" fn(*mut u8, *mut T) -> *mut u8) -> bool {
    // SAFETY: the caller's contract; the stream is destroyed by its guard on every path.
    unsafe {
        #[repr(C, align(8))]
        struct Buf([u8; ISS_SIZE]);
        let mut buf = Buf([0; ISS_SIZE]);
        let iss = buf.0.as_mut_ptr();
        istringstream_c1(iss, s, IOS_IN);
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard is made once the stream is constructed.
                unsafe { istringstream_d1(self.0) }
            }
        }
        let _g = G(iss);
        let mut old = [0u64; 1];
        ios_imbue(old.as_mut_ptr().cast(), iss.add(ISS_IOS), locale_classic());
        locale_d1(old.as_mut_ptr().cast());
        extract(iss, value);
        rd::<u32>(iss.add(ISS_IOS), IOS_STATE) & 5 != 0
    }
}

/// `try_parse_specials(std::string str, T& ret)` for float and double.
fn parse_specials(s: &[u8]) -> Option<(bool, bool)> {
    // (is_nan, negative)
    let lower: Vec<u8> = s.iter().map(|c| c.to_ascii_lowercase()).collect();
    match &lower[..] {
        b"nan" | b"+nan" => Some((true, false)),
        b"-nan" => Some((true, true)),
        b"+infinity" | b"infinity" | b"+inf" | b"inf" => Some((false, false)),
        b"-infinity" | b"-inf" => Some((false, true)),
        _ => None,
    }
}

/// `string_to<T>(std::string(str))` for the hinted type, as a `Mixed`.
fn string_to(str: &[u8], hint: i32) -> Option<Mixed> {
    tmp!(s, str);
    let sp = s.0.ptr();
    match hint {
        T_INT => {
            let mut v = 0i64;
            // SAFETY: `sp` is the filled string; the extractor reads a `long`.
            if unsafe { iss_extract(sp, &mut v, istream_extract_long) } {
                return None;
            }
            Some(mixed_int(v))
        }
        T_FLOAT => {
            let mut v = 0f32;
            // SAFETY: `sp` is the filled string; the extractor reads a `float`.
            if unsafe { iss_extract(sp, &mut v, istream_extract_float) } {
                let (nan, neg) = parse_specials(str)?;
                v = if nan { f32::from_bits(0x7fc0_0000) } else { f32::INFINITY };
                if neg {
                    v = -v;
                }
            }
            Some(mixed_float(v))
        }
        T_DOUBLE => {
            let mut v = 0f64;
            // SAFETY: `sp` is the filled string; the extractor reads a `double`.
            if unsafe { iss_extract(sp, &mut v, istream_extract_double) } {
                let (nan, neg) = parse_specials(str)?;
                v = if nan { f64::from_bits(0x7ff8_0000_0000_0000) } else { f64::INFINITY };
                if neg {
                    v = -v;
                }
            }
            Some(mixed_double(v))
        }
        _ => {
            // T_DECIMAL
            // SAFETY: the filled string is NUL-terminated.
            let d = unsafe { Decimal128::from_c_str(s.c()) };
            if crate::decimal128::is_nan(&d) {
                return None;
            }
            Some(mixed_dec(d))
        }
    }
}

// --- ConstantNode ------------------------------------------------------------

/// `void ConstantNode::decode_b64()`
///
/// # Safety
///
/// `this` points to a live `ConstantNode`. Its text has the `B64"..."` form (at least
/// 5 bytes).
#[export_name = "_ZN5realm12query_parser12ConstantNode10decode_b64Ev"]
pub unsafe extern "C-unwind" fn constant_node_decode_b64(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let text = s_bytes(this.add(CN_TEXT));
        let encoded_size = text.len().wrapping_sub(5);
        let buffer_size = (encoded_size.wrapping_mul(3).wrapping_add(3)) / 4; // base64_decoded_size
        let buf = this.add(CN_DECODE);
        s_resize(buf, buffer_size);
        let decoded = crate::base64::base64_decode(text.as_ptr().add(4), encoded_size, s_ptr(buf), s_len(buf));
        if !decoded.engaged {
            throw_lit(QErr::Syntax, b"Invalid base64 value");
        }
        s_resize(buf, decoded.value); // truncate
    }
}

/// `Timestamp get_timestamp_if_valid(int64_t seconds, int32_t nanoseconds)`
fn get_timestamp_if_valid(seconds: i64, nanoseconds: i32) -> Mixed {
    let both_non_negative = seconds >= 0 && nanoseconds >= 0;
    let both_non_positive = seconds <= 0 && nanoseconds <= 0;
    if both_non_negative || both_non_positive {
        // Timestamp(seconds, nanoseconds)
        if !(-1_000_000_000 < nanoseconds && nanoseconds < 1_000_000_000) {
            const TIMESTAMP_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/timestamp.hpp\0");
            let mut p = [crate::db::p_int(nanoseconds as i64)];
            let mut list: [usize; 2] = [p.as_mut_ptr() as usize, 1];
            // SAFETY: C strings for the message, file and names; `list` is the
            // `{data, size}` of `p`, which outlives the call.
            unsafe { terminate_with_info(
                c"Assertion failed: -nanoseconds_per_second < nanoseconds && nanoseconds < nanoseconds_per_second".as_ptr().cast(),
                TIMESTAMP_HPP.as_ptr(),
                73,
                c"(nanoseconds)".as_ptr().cast(),
                &mut list,
            ) };
        }
        return mixed_timestamp(crate::array_timestamp::Timestamp { seconds, nanoseconds, is_null: false });
    }
    throw_lit(QErr::Syntax, b"Invalid timestamp format");
}

/// `Mixed ConstantNode::get_value()`
///
/// # Safety
///
/// `this` points to a live `ConstantNode`.
#[export_name = "_ZN5realm12query_parser12ConstantNode9get_valueEv"]
pub unsafe extern "C-unwind" fn constant_node_get_value(this: *mut u8) -> Mixed {
    // SAFETY: the caller's contract; the parser builds each text in the form its type expects.
    unsafe {
        let tp = this.add(CN_TEXT);
        let text = s_bytes(tp);
        match rd::<i32>(this, CN_TYPE) {
            NUMBER => mixed_int(__isoc23_strtoll(s_ptr(tp), core::ptr::null_mut(), 0)),
            FLOAT => {
                if text[text.len() - 1] == b'f' {
                    return mixed_float(strtof(s_ptr(tp), core::ptr::null_mut()));
                }
                mixed_double(strtod(s_ptr(tp), core::ptr::null_mut()))
            }
            INFINITY_VAL => {
                let negative = text.first() == Some(&b'-');
                mixed_double(if negative { f64::NEG_INFINITY } else { f64::INFINITY })
            }
            NAN_VAL => mixed_double(f64::from_bits(0x7ff8000000000000)),
            STRING => mixed_sd(text.as_ptr().add(1), text.len().wrapping_sub(2)),
            STRING_BASE64 => {
                constant_node_decode_b64(this);
                let b = this.add(CN_DECODE);
                mixed_sd(s_ptr(b), s_len(b))
            }
            TIMESTAMP => timestamp_value(text),
            UUID_T => {
                tmp!(s, substr(text, 5, text.len().wrapping_sub(6)));
                let sp = s.0.ptr();
                let mut u = [0u8; 16];
                crate::uuid::ctor_c1((&raw mut u).cast(), crate::types::StringData { data: s_ptr(sp), size: s_len(sp) });
                let _ = s.c();
                crate::parser::driver::args::mixed_uuid(core::mem::transmute(u))
            }
            OID => {
                tmp!(s, substr(text, 4, text.len().wrapping_sub(5)));
                let c = s.c();
                let n = core::ffi::CStr::from_ptr(c.cast()).to_bytes().len();
                let mut o = [0u8; 12];
                crate::object_id::ctor_from_string_c1((&raw mut o).cast(), crate::types::StringData { data: c, size: n });
                crate::parser::driver::args::mixed_objectid(core::mem::transmute(o))
            }
            LINK => {
                tmp!(s, substr(text, 1, text.len().wrapping_sub(1)));
                mixed_key(__isoc23_strtol(s.c(), core::ptr::null_mut(), 0))
            }
            TYPED_LINK => {
                let colon_pos = find(text, b':');
                let table_key_val = {
                    tmp!(s, substr(text, 1, colon_pos.wrapping_sub(1)));
                    __isoc23_strtol(s.c(), core::ptr::null_mut(), 0) as u32
                };
                let obj_key_val = {
                    tmp!(s, substr_checked(text, colon_pos.wrapping_add(1)));
                    __isoc23_strtol(s.c(), core::ptr::null_mut(), 0)
                };
                mixed_link(ObjLink::new(obj_key_val, table_key_val))
            }
            NULL_VAL => mixed_null(),
            TRUE => mixed_bool(true),
            FALSE => mixed_bool(false),
            BINARY_STR => mixed_binary(text.as_ptr().add(1), text.len().wrapping_sub(2)),
            BINARY_BASE64 => {
                constant_node_decode_b64(this);
                let b = this.add(CN_DECODE);
                mixed_binary(s_ptr(b), s_len(b))
            }
            _ => mixed_null(), // ARG
        }
    }
}

/// The `Type::TIMESTAMP` case of `get_value()`.
fn timestamp_value(text: &[u8]) -> Mixed {
    // SAFETY: every string here is a filled `Tmp` that stays in place; the
    // `sscanf` format takes seven `int*`, all pointing to locals.
    unsafe {
        tmp!(s, text);
        let sb = s_bytes(s.0.ptr());
        let seconds: i64;
        let mut nanoseconds: i32 = 0;
        if sb[0] == b'T' {
            let colon_pos = find(sb, b':');
            tmp!(s1, substr(sb, 1, colon_pos.wrapping_sub(1)));
            tmp!(s2, substr_checked(sb, colon_pos.wrapping_add(1)));
            seconds = __isoc23_strtol(s1.c(), core::ptr::null_mut(), 0);
            nanoseconds = __isoc23_strtol(s2.c(), core::ptr::null_mut(), 0) as i32;
        } else {
            // readable format YYYY-MM-DD-HH:MM:SS:NANOS nanos optional
            let mut tmp: Tm = core::mem::zeroed();
            let sep = if find(sb, b'@') < sb.len() { b'@' } else { b'T' };
            tmp!(fmt, b"%d-%d-%d");
            crate::serializer::s_append(fmt.0.ptr(), &[sep]);
            crate::serializer::s_append(fmt.0.ptr(), b"%d:%d:%d:%d");
            let cnt = __isoc23_sscanf(
                s_ptr(s.0.ptr()),
                fmt.c(),
                &mut tmp.tm_year as *mut i32,
                &mut tmp.tm_mon as *mut i32,
                &mut tmp.tm_mday as *mut i32,
                &mut tmp.tm_hour as *mut i32,
                &mut tmp.tm_min as *mut i32,
                &mut tmp.tm_sec as *mut i32,
                &mut nanoseconds as *mut i32,
            );
            fmt.dispose();
            if cnt < 6 {
                let mut empty = [0usize; 2];
                super::cols::util_terminate(c"Assertion failed: cnt >= 6".as_ptr().cast(), DRIVER_CPP.as_ptr(), 1273, &mut empty);
            }
            tmp.tm_year -= 1900; // epoch offset (see man mktime)
            tmp.tm_mon -= 1; // converts from 1-12 to 0-11

            if tmp.tm_year < 0 {
                // platform timegm functions do not throw errors, they return -1 which is also a valid time
                throw_lit(QErr::Query, b"Conversion of dates before 1900 is not supported.");
            }

            seconds = crate::utilities::platform_timegm(tmp); // UTC time
            if cnt == 6 {
                nanoseconds = 0;
            }
            if nanoseconds < 0 {
                throw_lit(QErr::Syntax, b"The nanoseconds of a Timestamp cannot be negative.");
            }
            if seconds < 0 {
                // seconds determines the sign of the nanoseconds part
                nanoseconds = nanoseconds.wrapping_mul(-1);
            }
        }
        get_timestamp_if_valid(seconds, nanoseconds)
    }
}

/// `int64_t(d)`: cvttsd2si (0x8000000000000000 when out of range).
#[inline]
fn d2i(d: f64) -> i64 {
    // SAFETY: SSE2 is part of the x86_64 baseline.
    unsafe { _mm_cvttsd_si64(_mm_set_sd(d)) }
}
#[inline]
fn f2i(f: f32) -> i64 {
    // SAFETY: SSE is part of the x86_64 baseline.
    unsafe { _mm_cvttss_si64(_mm_set_ss(f)) }
}

/// The `convert_if_needed` lambda of `ConstantNode::visit`.
///
/// # Safety
///
/// `this` points to a live `ConstantNode`. A string `value` points to live bytes.
unsafe fn convert_if_needed(value: &mut Mixed, hint: i32, this: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        match m_type(value) {
            T_INT => {
                if hint == T_DECIMAL {
                    let d = Decimal128::from_i64(m_val::<i64>(value));
                    *value = mixed_dec(d);
                }
            }
            T_DOUBLE => {
                let double_val: f64 = m_val(value);
                if double_val.is_infinite() && (!type_is_numeric(hint) || hint == T_INT) {
                    throw_fmt(QErr::Query, c"Infinity not supported for %1", || [p_cstr(type_name(hint))]);
                }
                match hint {
                    T_FLOAT => *value = mixed_float(double_val as f32),
                    T_DECIMAL => {
                        // If not argument, try decode again to get full precision
                        let d;
                        if rd::<i32>(this, CN_TYPE) == ARG {
                            d = Decimal128::from_f64(double_val, false);
                        } else {
                            let t = s_bytes(this.add(CN_TEXT));
                            d = Decimal128::from_c_str(t.as_ptr());
                        }
                        *value = mixed_dec(d);
                    }
                    T_INT => {
                        let int_val = d2i(double_val);
                        // Only return an integer if it precisely represents val
                        if int_val as f64 == double_val {
                            *value = mixed_int(int_val);
                        }
                    }
                    _ => {}
                }
            }
            T_FLOAT => {
                if hint == T_INT {
                    let float_val: f32 = m_val(value);
                    if float_val.is_infinite() {
                        throw_fmt(QErr::Query, c"Infinity not supported for %1", || [p_cstr(type_name(hint))]);
                    }
                    if float_val.is_nan() {
                        throw_fmt(QErr::Query, c"NaN not supported for %1", || [p_cstr(type_name(hint))]);
                    }
                    let int_val = f2i(float_val);
                    if int_val as f32 == float_val {
                        *value = mixed_int(int_val);
                    }
                }
            }
            T_STRING => {
                if matches!(hint, T_INT | T_FLOAT | T_DOUBLE | T_DECIMAL) {
                    let data: *const u8 = m_val(value);
                    let size: usize = rd((value as *const Mixed).cast(), 16);
                    let str = if size == 0 { &[][..] } else { core::slice::from_raw_parts(data, size) };
                    if let Some(v) = string_to(str, hint) {
                        *value = v;
                    }
                }
            }
            _ => {}
        }
    }
}

/// # Safety
///
/// `os` points to a live `std::ostream` and `m` to a live `Mixed`.
unsafe extern "C-unwind" fn print_mixed_cb(os: *mut u8, m: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        crate::mixed::ostream_mixed(os, m.cast());
    }
}

/// `std::make_unique<Value<T>>(v)` for a value already held in a `Mixed`.
///
/// # Safety
///
/// `vt` is the `Value<T>` vtable for the type held in `m`.
unsafe fn new_value(vt: *const [*const u8; 0], m: &Mixed) -> *mut u8 {
    // SAFETY: the caller's contract; the allocation is guarded until it is filled.
    unsafe {
        let g = NewGuard::new(VAL_SIZE);
        wr(g.p, 0, vt.cast::<u8>().add(16));
        vb_default(g.p.add(VAL_BASE));
        vb_set_mixed(g.p.add(VAL_BASE), 0, (m as *const Mixed).cast());
        wr::<u16>(g.p, VAL_CMP, 0);
        g.release()
    }
}
/// `std::make_unique<ConstantStringValue>(str)`
///
/// # Safety
///
/// `data` points to `size` readable bytes, or is null for a null string.
unsafe fn new_constant_string(data: *const u8, size: usize) -> *mut u8 {
    // SAFETY: the caller's contract; the allocation is guarded until it is filled.
    unsafe {
        let g = NewGuard::new(CSV_SIZE_PUB);
        let sd = [data as usize, size];
        csv_construct(g.p, &sd, (&raw const VT_CONSTANT_STRING_VALUE).cast::<u8>().add(16));
        g.release()
    }
}

/// `std::unique_ptr<Subexpr> ConstantNode::visit(ParserDriver* drv, DataType hint)`
///
/// # Safety
///
/// `ret` is writable, `this` points to a live `ConstantNode` and `drv` to a
/// live `ParserDriver`, with its arguments and base table set.
#[export_name = "_ZN5realm12query_parser12ConstantNode5visitEPNS0_12ParserDriverENS_8DataTypeE"]
pub unsafe extern "C-unwind" fn constant_node_visit(ret: *mut *mut u8, this: *mut u8, drv: *mut u8, hint: i32) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut explain = LocalString::new();
        std_string_from_bytes(explain.ptr(), s_bytes(this.add(CN_TEXT)));
        let _eg = StringGuard(explain.ptr());
        let ep = explain.ptr();
        let mut value = mixed_null();

        if rd::<i32>(this, CN_TYPE) == ARG {
            let arg_no = {
                tmp!(s, substr_checked(s_bytes(this.add(CN_TEXT)), 1));
                strtol(s.c(), core::ptr::null_mut(), 10) as usize
            };
            let args = drv_args(drv);
            let comp: u16 = rd(this, CN_COMP);
            if (comp >> 8) & 1 != 0 && !a_is_list(args, arg_no) {
                throw_fmt(
                    QErr::Query,
                    c"ANY/ALL/NONE are only allowed on arguments which contain a list but '%1' is not a list.",
                    || [p_str(ep)],
                );
            }
            if a_is_list(args, arg_no) {
                let mut list = CxxVec::<24>::new();
                a_list(&mut list, args, arg_no);
                struct VG(CxxVec<24>);
                impl Drop for VG {
                    fn drop(&mut self) {
                        // SAFETY: the vector's elements are `Mixed`s with no destructor.
                        unsafe { self.0.free_storage() }
                    }
                }
                let mut list = VG(list);
                let n = list.0.len();
                for i in 0..n {
                    let m = &mut *(list.0.begin.add(i * 24) as *mut Mixed);
                    if !m_is_null(m) {
                        convert_if_needed(m, hint, this);
                    }
                }
                constant_node_copy_list_of_args(ret, this, (&raw mut list.0).cast());
                return ret;
            }
            if a_is_null(args, arg_no) {
                let mut t = LocalString::new();
                format_into(t.ptr(), c"argument '%1' which is NULL", &[p_str(ep)]);
                let tg = StringGuard(t.ptr());
                crate::serializer::s_move_assign(ep, t.ptr());
                drop(tg);
            } else {
                value = a_mixed(args, arg_no);
                let mut t = LocalString::new();
                if m_is_null(&value) {
                    format_into(t.ptr(), c"argument %1 of type null", &[p_str(ep)]);
                } else if m_type(&value) == T_TYPED_LINK {
                    let link: ObjLink = m_val(&value);
                    let bt = base_table(drv);
                    let g = crate::table::columns::get_parent_group(Table::from_ptr(crate::query_expression::const_table_ref_arrow((&raw const bt).cast())));
                    let mut pretty = LocalString::new();
                    print_pretty_objlink(pretty.ptr(), link, g);
                    let _pg = StringGuard(pretty.ptr());
                    format_into(t.ptr(), c"%1 which links to %2", &[p_str(ep), p_str(pretty.ptr())]);
                } else {
                    format_into(
                        t.ptr(),
                        c"argument %1 with value '%2'",
                        &[p_str(ep), p_callback((&raw const value).cast(), print_mixed_cb)],
                    );
                }
                let tg = StringGuard(t.ptr());
                crate::serializer::s_move_assign(ep, t.ptr());
                drop(tg);
            }
        } else {
            value = constant_node_get_value(this);
        }

        let has_target = rd::<u8>(this, CN_TARGET_ENGAGED) != 0;
        if has_target {
            // There is a table name set. This must be an ObjLink
            let target = this.add(CN_TARGET);
            let bt = base_table(drv);
            let g = crate::table::columns::get_parent_group(Table::from_ptr(crate::query_expression::const_table_ref_arrow((&raw const bt).cast())));
            let mut table = group_get_table(g, s_bytes(target));
            if table.table.is_null() {
                // Perhaps class prefix is missing
                let name = s_bytes(target);
                if name.len() > 57 {
                    const GROUP_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/group.hpp\0");
                    let mut empty = [0usize; 2];
                    super::cols::util_terminate(
                        c"Assertion failed: class_name.size() <= max_class_name_length".as_ptr().cast(),
                        GROUP_HPP.as_ptr(),
                        299,
                        &mut empty,
                    );
                }
                let mut buffer = [0u8; 63];
                buffer[..6].copy_from_slice(b"class_");
                let len = name.len().min(63 - 6);
                buffer[6..6 + len].copy_from_slice(&name[..len]);
                table = group_get_table(g, &buffer[..6 + len]);
            }
            if table.table.is_null() {
                throw_fmt(QErr::Query, c"Unknown object type '%1'", || [p_str(target)]);
            }
            let t = crate::query_expression::const_table_ref_arrow((&raw const table).cast());
            let obj_key = crate::table::objects::find_primary_key(Table::from_ptr(t), value);
            let table_key: u32 = rd(t, L::Table_m_key);
            value = mixed_link(ObjLink::new(obj_key, table_key));
        }

        if m_is_null(&value) {
            *ret = if hint == T_STRING {
                new_constant_string(core::ptr::null(), 0) // Null string
            } else if hint == T_BINARY {
                new_value(&raw const VT_VALUE_BINARY, &value) // Null string
            } else {
                new_value(&raw const VT_VALUE_NULL, &value)
            };
            return ret;
        }

        convert_if_needed(&mut value, hint, this);

        let vt = m_type(&value);
        if rd::<i32>(this, CN_TYPE) == ARG
            && !(has_target
                || crate::mixed::data_types_are_comparable(vt, hint)
                || (vt == T_TYPED_LINK && hint == T_LINK)
                || (vt == T_STRING && hint == T_TYPE_OF_VALUE))
        {
            throw_fmt(QErr::Arg, c"Cannot compare %1 to a %2", || [p_str(ep), p_cstr(type_name(hint))]);
        }

        let r: *mut u8 = match vt {
            T_INT => new_value(&raw const VT_VALUE_INT, &value),
            T_FLOAT => new_value(&raw const VT_VALUE_FLOAT, &value),
            T_DECIMAL => new_value(&raw const VT_VALUE_DECIMAL, &value),
            T_DOUBLE => new_value(&raw const VT_VALUE_DOUBLE, &value),
            T_STRING => {
                let data: *const u8 = m_val(&value);
                let size: usize = rd((&raw const value).cast(), 16);
                if hint == T_TYPE_OF_VALUE {
                    let mut attrs = 0i64;
                    type_of_value_from_tags((&raw mut attrs).cast(), size, data);
                    let tv = Mixed { m_type: (T_TYPE_OF_VALUE + 1) as u32, _pad: 0, w: [attrs as u64, 0] };
                    new_value(&raw const VT_VALUE_TYPE_OF_VALUE, &tv)
                } else {
                    new_constant_string(data, size)
                }
            }
            T_TIMESTAMP => new_value(&raw const VT_VALUE_TIMESTAMP, &value),
            T_UUID => new_value(&raw const VT_VALUE_UUID, &value),
            T_OBJECT_ID => new_value(&raw const VT_VALUE_OBJECT_ID, &value),
            T_LINK => new_value(&raw const VT_VALUE_OBJ_KEY, &value),
            T_TYPED_LINK => new_value(&raw const VT_VALUE_OBJ_LINK, &value),
            T_BOOL => new_value(&raw const VT_VALUE_BOOL, &value),
            T_BINARY => {
                let data: *const u8 = m_val(&value);
                let size: usize = rd((&raw const value).cast(), 16);
                cbv_new(data, size, (&raw const VT_CONSTANT_BINARY_VALUE).cast::<u8>().add(16))
            }
            _ => core::ptr::null_mut(),
        };
        if r.is_null() {
            throw_fmt(
                QErr::Query,
                c"Unsupported comparison between property of type '%1' and constant value: %2",
                || [p_cstr(type_name(hint)), p_str(ep)],
            );
        }
        *ret = r;
        ret
    }
}

/// `TableRef Group::get_table(StringData) const` (inline).
///
/// # Safety
///
/// `g` points to a live `Group`.
unsafe fn group_get_table(g: *mut u8, name: &[u8]) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if !rd::<bool>(g, L::Group_m_attached) {
            crate::serializer::throw_stale_accessor();
        }
        let t = crate::group::do_get_table_by_name(g, name.as_ptr(), name.len());
        TableRef { table: t, version: if t.is_null() { 0 } else { crate::table::allocator_get_instance_version(t) } }
    }
}

/// `std::unique_ptr<ConstantMixedList> ConstantNode::copy_list_of_args(std::vector<Mixed>&)`
///
/// # Safety
///
/// `ret` is writable, `this` points to a live `ConstantNode` and `args` to a
/// live `std::vector<Mixed>`.
#[export_name = "_ZN5realm12query_parser12ConstantNode17copy_list_of_argsERSt6vectorINS_5MixedESaIS3_EE"]
pub unsafe extern "C-unwind" fn constant_node_copy_list_of_args(ret: *mut *mut u8, this: *mut u8, args: *mut u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let v = &*(args as *const CxxVec<24>);
        let n = v.len();
        let p = cml_new(n, (&raw const VT_CONSTANT_MIXED_LIST).cast::<u8>().add(16));
        for i in 0..n {
            cml_set(p, i, v.begin.add(i * 24));
        }
        let comp: u16 = rd(this, CN_COMP);
        if (comp >> 8) & 1 != 0 {
            wr::<u16>(p, VAL_CMP, comp);
        }
        *ret = p;
        ret
    }
}

// --- ListNode ----------------------------------------------------------------

/// `std::unique_ptr<Subexpr> ListNode::visit(ParserDriver* drv, DataType hint)`
///
/// # Safety
///
/// `ret` is writable, `this` points to a live `ListNode` and `drv` to a live
/// `ParserDriver`.
#[export_name = "_ZN5realm12query_parser8ListNode5visitEPNS0_12ParserDriverENS_8DataTypeE"]
pub unsafe extern "C-unwind" fn list_node_visit(ret: *mut *mut u8, this: *mut u8, drv: *mut u8, hint: i32) -> *mut *mut u8 {
    // SAFETY: the caller's contract; each element is a live `ValueNode` the parser built.
    unsafe {
        let elems = &*(this.add(LN_ELEMS) as *const CxxVec<8>);
        let comp: u16 = rd(this, LN_COMP);
        let visit = |c: *mut u8, out: &mut UPtr| {
            vf::<unsafe extern "C-unwind" fn(*mut *mut u8, *mut u8, *mut u8, i32) -> *mut *mut u8>(c, VS_EXPR_VISIT)(
                out.slot(),
                c,
                drv,
                hint,
            );
        };
        if hint == T_TYPE_OF_VALUE {
            struct D {
                ret: *mut *mut u8,
                elems: *const CxxVec<8>,
                comp: u16,
                drv: *mut u8,
                hint: i32,
            }
            /// The `try` body for a type-of-value list.
            ///
            /// # Safety
            ///
            /// `d` points to the `D` that `list_node_visit` passes.
            unsafe extern "C-unwind" fn body(d: *mut u8) {
                // SAFETY: the caller's contract; `D` holds the visit's live arguments.
                unsafe {
                    let d = &*(d as *const D);
                    let mut r = UPtr::new(new_value(&raw const VT_VALUE_TYPE_OF_VALUE, &mixed_null()));
                    vb_init(r.0.add(VAL_BASE), true, (*d.elems).len());
                    wr::<u16>(r.0, VAL_CMP, d.comp);
                    let n = (*d.elems).len();
                    for ndx in 0..n {
                        let c: *mut u8 = rd((*d.elems).begin, ndx * 8);
                        let mut evaluated = UPtr::null();
                        vf::<unsafe extern "C-unwind" fn(*mut *mut u8, *mut u8, *mut u8, i32) -> *mut *mut u8>(c, VS_EXPR_VISIT)(
                            evaluated.slot(),
                            c,
                            d.drv,
                            d.hint,
                        );
                        let converted = dyn_cast(evaluated.0, &raw const TI_SUBEXPR, &raw const TI_VALUE_TYPE_OF_VALUE);
                        if !converted.is_null() {
                            vb_set_mixed(r.0.add(VAL_BASE), ndx, crate::query_expression::vb_at(converted.add(VAL_BASE), 0));
                        } else {
                            let mut desc = LocalString::new();
                            s_description(desc.ptr(), evaluated.0, d.drv.add(D_STATE));
                            let _dg = StringGuard(desc.ptr());
                            let dp = desc.ptr();
                            throw_fmt(QErr::Query, c"Invalid constant inside constant list: %1", || [p_str(dp)]);
                        }
                    }
                    *d.ret = r.take();
                }
            }
            /// `catch (const std::runtime_error& e)`: rethrows as an `InvalidArgument`.
            ///
            /// # Safety
            ///
            /// `e` points to a live `std::exception`.
            unsafe extern "C-unwind" fn handler(_d: *mut u8, e: *const u8) {
                // SAFETY: the caller's contract; `what()` returns a C string.
                unsafe {
                    let what = vf::<unsafe extern "C-unwind" fn(*const u8) -> *const u8>(e, 0x10)(e);
                    let msg = core::ffi::CStr::from_ptr(what.cast()).to_bytes();
                    throw_lit(QErr::Arg, msg);
                }
            }
            let mut d = D { ret, elems, comp, drv, hint };
            realm_rs_drv_catch_runtime_error(body, handler, (&raw mut d).cast());
            return ret;
        }

        let r = UPtr::new(cml_new(elems.len(), (&raw const VT_CONSTANT_MIXED_LIST).cast::<u8>().add(16)));
        let mut r = r;
        wr::<u16>(r.0, VAL_CMP, comp);
        for ndx in 0..elems.len() {
            let c: *mut u8 = rd(elems.begin, ndx * 8);
            let mut evaluated = UPtr::null();
            visit(c, &mut evaluated);
            let value = dyn_cast_hint(evaluated.0, &raw const TI_SUBEXPR, &raw const TI_VALUE_BASE, -2);
            if !value.is_null() {
                let n = vb_size(value);
                if n != 1 {
                    let mut p = [crate::db::p_uint(n as u64)];
                    let mut list: [usize; 2] = [p.as_mut_ptr() as usize, 1];
                    terminate_with_info(
                        c"Assertion failed: value->size() == 1".as_ptr().cast(),
                        DRIVER_CPP.as_ptr(),
                        1681,
                        c"(value->size())".as_ptr().cast(),
                        &mut list,
                    );
                }
                cml_set(r.0, ndx, crate::query_expression::vb_at(value, 0));
            } else {
                throw_lit(QErr::Query, b"Invalid constant inside constant list");
            }
        }
        *ret = r.take();
        ret
    }
}
