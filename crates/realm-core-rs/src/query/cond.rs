//! The condition functors of `query_conditions.hpp` (`Equal`, `NotEqual`,
//! `Greater`, ..., `LikeIns`) in the forms the query.cpp node templates call:
//!
//! - `t`: the `template <class T> operator()(v1, v2, v1null, v2null)` over an
//!   ordered value type ([`Cmp`]).
//! - `bin`: the two-argument `BinaryData` form (`BinaryNode`: needle first).
//! - `slow`: the two-argument `StringData` "slow" form, which case-maps the
//!   needle into two `std::string`s on every call (the heap traffic is part of
//!   the oracle's behaviour).
//! - `str4`: the `StringData` form with precomputed upper/lower needles
//!   (`StringNode<C>`).
//! - `mixed`: the `QueryValue` form.
//!
//! A form a functor does not have is `REALM_ASSERT(false)` in C++; release
//! builds compile the assert out and return false, mirrored here.

use crate::array_mixed::Mixed;
use crate::array_string_short::StringData;
use crate::abi::layout as L;
use crate::unicode::StringDataV;

#[inline]
pub(crate) fn sdv(s: StringData) -> StringDataV {
    StringDataV { data: s.data, size: s.size }
}
#[inline]
pub(crate) fn is_null(s: StringData) -> bool {
    s.data.is_null()
}
#[inline]
unsafe fn bytes<'a>(s: StringData) -> &'a [u8] {
    if s.size == 0 {
        &[]
    } else {
        core::slice::from_raw_parts(s.data, s.size)
    }
}

/// `StringData operator==` / `BinaryData operator==`.
pub(crate) unsafe fn sd_eq(a: StringData, b: StringData) -> bool {
    a.size == b.size && is_null(a) == is_null(b) && bytes(a) == bytes(b)
}
/// `StringData operator<` / `BinaryData operator<`: null sorts first.
pub(crate) unsafe fn sd_lt(a: StringData, b: StringData) -> bool {
    if is_null(a) || is_null(b) {
        return (!is_null(a) as u8) < (!is_null(b) as u8);
    }
    let n = a.size.min(b.size);
    match bytes(a)[..n].cmp(&bytes(b)[..n]) {
        core::cmp::Ordering::Equal => a.size < b.size,
        o => o == core::cmp::Ordering::Less,
    }
}
/// `v.begins_with(d)`
pub(crate) unsafe fn begins_with(v: StringData, d: StringData) -> bool {
    if is_null(v) && !is_null(d) {
        return false;
    }
    d.size <= v.size && bytes(v)[..d.size] == *bytes(d)
}
/// `v.ends_with(d)`
pub(crate) unsafe fn ends_with(v: StringData, d: StringData) -> bool {
    if is_null(v) && !is_null(d) {
        return false;
    }
    d.size <= v.size && bytes(v)[v.size - d.size..] == *bytes(d)
}
/// `v.contains(d)` (`std::search`)
pub(crate) unsafe fn contains(v: StringData, d: StringData) -> bool {
    if is_null(v) && !is_null(d) {
        return false;
    }
    d.size == 0 || bytes(v).windows(d.size).any(|w| w == bytes(d))
}
/// `v.contains(d, charmap)` (Boyer-Moore-Horspool over the precomputed jumps).
pub(crate) unsafe fn contains_charmap(v: StringData, d: StringData, charmap: &[u8; 256]) -> bool {
    if is_null(v) && !is_null(d) {
        return false;
    }
    let needle_size = d.size;
    if needle_size == 0 {
        return true;
    }
    let last_char_pos = needle_size - 1;
    let last_char = *d.data.add(last_char_pos);
    let mut p = last_char_pos;
    while p < v.size {
        let c = *v.data.add(p);
        if c == last_char {
            let cand = StringData { data: v.data.add(p + 1 - needle_size), size: needle_size };
            if sd_eq(cand, d) {
                return true;
            }
        }
        if charmap[c as usize] == 0 {
            p += needle_size;
        } else {
            p += charmap[c as usize] as usize;
        }
    }
    false
}
/// `v.like(d)`
pub(crate) unsafe fn like(v: StringData, d: StringData) -> bool {
    if is_null(v) || is_null(d) {
        return is_null(v) && is_null(d);
    }
    let t = crate::string_data::StringData { data: v.data, size: v.size };
    let p = crate::string_data::StringData { data: d.data, size: d.size };
    crate::string_data::matchlike(&t, &p)
}

/// `case_map(v, upper, IgnoreErrors)` into a local `std::string`.
/// A `std::string` built by `case_map`. It is returned by value, so an SSO
/// string's data pointer would point at the old location: `local` records
/// that, and the accessors use the buffer where the value lives now.
pub(crate) struct CaseMapped {
    s: [u64; 4],
    local: bool,
}
impl CaseMapped {
    pub(crate) unsafe fn new(v: StringData, upper: bool) -> Self {
        let mut s = [0u64; 4];
        let p: *mut u8 = s.as_mut_ptr().cast();
        crate::unicode::case_map_ignore_errors(p, sdv(v), upper as i32, 0);
        let local = crate::serializer::s_ptr(p) == p.add(L::StdString_local_buf);
        CaseMapped { s, local }
    }
    pub(crate) unsafe fn c_str(&self) -> *const u8 {
        let p = self.s.as_ptr().cast::<u8>();
        if self.local {
            p.add(L::StdString_local_buf)
        } else {
            crate::serializer::s_ptr(p)
        }
    }
    pub(crate) unsafe fn sd(&self) -> StringData {
        StringData { data: self.c_str(), size: crate::serializer::s_len(self.s.as_ptr().cast()) }
    }
}
impl Drop for CaseMapped {
    fn drop(&mut self) {
        // ~basic_string: an SSO string owns no heap block.
        if !self.local {
            unsafe { crate::unicode::std_string_dispose(self.s.as_mut_ptr().cast()) }
        }
    }
}

extern "C" {
    fn strlen(s: *const core::ffi::c_char) -> usize;
}
/// `StringData(const char*)`: `strlen`.
unsafe fn cstr(p: *const u8) -> StringData {
    StringData { data: p, size: strlen(p.cast()) }
}
unsafe fn equal_case_fold(h: StringData, up: *const u8, lo: *const u8) -> bool {
    crate::unicode::equal_case_fold(sdv(h), up, lo)
}
unsafe fn search_case_fold(h: StringData, up: *const u8, lo: *const u8, n: usize) -> usize {
    crate::unicode::search_case_fold(sdv(h), up, lo, n)
}
/// `string_like_ins(text, upper, lower)` (callers pass the lower case
/// needle as `upper`, as the C++ does).
unsafe fn string_like_ins(text: StringData, upper: StringData, lower: StringData) -> bool {
    crate::unicode::string_like_ins3(sdv(text), sdv(upper), sdv(lower))
}
unsafe fn prefix(v: StringData, n: usize) -> StringData {
    StringData { data: v.data, size: n }
}
unsafe fn suffix(v: StringData, n: usize) -> StringData {
    StringData { data: v.data.wrapping_add(v.size - n), size: n }
}

/// A value type with the C++ comparison operators the functors use.
pub(crate) trait Cmp {
    fn eq(&self, o: &Self) -> bool;
    fn lt(&self, o: &Self) -> bool;
    fn ne(&self, o: &Self) -> bool {
        !self.eq(o)
    }
    fn gt(&self, o: &Self) -> bool {
        o.lt(self)
    }
    fn le(&self, o: &Self) -> bool {
        !o.lt(self)
    }
    fn ge(&self, o: &Self) -> bool {
        !self.lt(o)
    }
}
macro_rules! cmp_prim {
    ($($t:ty),*) => {$(
        impl Cmp for $t {
            fn eq(&self, o: &Self) -> bool { *self == *o }
            fn lt(&self, o: &Self) -> bool { *self < *o }
            fn ne(&self, o: &Self) -> bool { *self != *o }
            fn gt(&self, o: &Self) -> bool { *self > *o }
            fn le(&self, o: &Self) -> bool { *self <= *o }
            fn ge(&self, o: &Self) -> bool { *self >= *o }
        }
    )*};
}
cmp_prim!(i64, f32, f64, bool);
impl Cmp for crate::abi::decimal::Decimal128 {
    fn eq(&self, o: &Self) -> bool {
        unsafe { crate::decimal128::eq(self, o) }
    }
    fn ne(&self, o: &Self) -> bool {
        unsafe { crate::decimal128::ne(self, o) }
    }
    fn lt(&self, o: &Self) -> bool {
        unsafe { crate::decimal128::lt(self, o) }
    }
    fn gt(&self, o: &Self) -> bool {
        unsafe { crate::decimal128::gt(self, o) }
    }
    fn le(&self, o: &Self) -> bool {
        unsafe { crate::decimal128::le(self, o) }
    }
    fn ge(&self, o: &Self) -> bool {
        unsafe { crate::decimal128::ge(self, o) }
    }
}
/// `ObjectId` (12 bytes) and `UUID` (16 bytes): `memcmp` order.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Fixed<const N: usize>(pub(crate) [u8; N]);
impl<const N: usize> Cmp for Fixed<N> {
    fn eq(&self, o: &Self) -> bool {
        self.0 == o.0
    }
    fn lt(&self, o: &Self) -> bool {
        self.0 < o.0
    }
}
/// `StringData` / `BinaryData` as values of the template form.
impl Cmp for StringData {
    fn eq(&self, o: &Self) -> bool {
        unsafe { sd_eq(*self, *o) }
    }
    fn lt(&self, o: &Self) -> bool {
        unsafe { sd_lt(*self, *o) }
    }
}

pub(crate) trait Cond {
    /// `TConditionFunction::description()`
    const DESC: &'static [u8];
    /// `cond(v1, v2, v1null, v2null)` (template form)
    fn t<T: Cmp>(a: &T, b: &T, an: bool, bn: bool) -> bool;
    /// `cond(BinaryData v1, BinaryData v2)`
    unsafe fn bin(v1: StringData, v2: StringData) -> bool;
    /// `cond(StringData v1, const char* upper, const char* lower, StringData v2)`
    unsafe fn str4(v1: StringData, up: *const u8, lo: *const u8, v2: StringData) -> bool;
    /// `cond(const QueryValue& m1, const QueryValue& m2)`
    unsafe fn mixed(m1: &Mixed, m2: &Mixed) -> bool;
}

// --- Mixed helpers ---------------------------------------------------------

#[inline]
fn m_null(m: &Mixed) -> bool {
    m.m_type == 0
}
#[inline]
fn m_is(m: &Mixed, t: i32) -> bool {
    m.m_type == (t + 1) as u32
}
#[inline]
fn m_sd(m: &Mixed) -> StringData {
    StringData { data: m.w[0] as *const u8, size: m.w[1] as usize }
}
unsafe fn m_tc(a: &Mixed, b: &Mixed) -> bool {
    crate::mixed::types_are_comparable(a, b)
}
unsafe fn m_cmp(a: &Mixed, b: &Mixed) -> i32 {
    crate::mixed::compare(a, b)
}
const T_STRING: i32 = L::DataType_String;
const T_BINARY: i32 = L::DataType_Binary;
/// The string/binary dispatch most `QueryValue` forms share: string pair →
/// `f(string)`, binary pair → `f(binary)`, otherwise `other`.
unsafe fn m_bytes(m1: &Mixed, m2: &Mixed, f: unsafe fn(StringData, StringData) -> bool, other: bool) -> bool {
    if (m_is(m1, T_STRING) && m_is(m2, T_STRING)) || (m_is(m1, T_BINARY) && m_is(m2, T_BINARY)) {
        return f(m_sd(m1), m_sd(m2));
    }
    other
}

// --- the functors ----------------------------------------------------------

macro_rules! cond {
    ($name:ident, $desc:literal) => {
        #[derive(Clone, Copy)]
        pub(crate) struct $name;
        impl $name {
            pub(crate) const D: &'static [u8] = $desc;
        }
    };
}
cond!(Equal, b"==");
cond!(NotEqual, b"!=");
cond!(Greater, b">");
cond!(Less, b"<");
cond!(GreaterEqual, b">=");
cond!(LessEqual, b"<=");
cond!(Contains, b"CONTAINS");
cond!(Like, b"LIKE");
cond!(BeginsWith, b"BEGINSWITH");
cond!(EndsWith, b"ENDSWITH");
cond!(ContainsIns, b"CONTAINS[c]");
cond!(LikeIns, b"LIKE[c]");
cond!(BeginsWithIns, b"BEGINSWITH[c]");
cond!(EndsWithIns, b"ENDSWITH[c]");
cond!(EqualIns, b"==[c]");
cond!(NotEqualIns, b"!=[c]");

impl Cond for Equal {
    const DESC: &'static [u8] = Self::D;
    fn t<T: Cmp>(a: &T, b: &T, an: bool, bn: bool) -> bool {
        (an && bn) || (!an && !bn && a.eq(b))
    }
    unsafe fn bin(v1: StringData, v2: StringData) -> bool {
        sd_eq(v1, v2)
    }
    unsafe fn str4(v1: StringData, _: *const u8, _: *const u8, v2: StringData) -> bool {
        sd_eq(v1, v2)
    }
    unsafe fn mixed(m1: &Mixed, m2: &Mixed) -> bool {
        (m_null(m1) && m_null(m2)) || (m_tc(m1, m2) && m_cmp(m1, m2) == 0)
    }
}
impl Cond for NotEqual {
    const DESC: &'static [u8] = Self::D;
    fn t<T: Cmp>(a: &T, b: &T, an: bool, bn: bool) -> bool {
        if !an && !bn {
            return a.ne(b);
        }
        !(an && bn)
    }
    unsafe fn bin(v1: StringData, v2: StringData) -> bool {
        Self::t(&v1, &v2, false, false)
    }
    unsafe fn str4(v1: StringData, _: *const u8, _: *const u8, v2: StringData) -> bool {
        !sd_eq(v1, v2)
    }
    unsafe fn mixed(m1: &Mixed, m2: &Mixed) -> bool {
        !Equal::mixed(m1, m2)
    }
}
macro_rules! ordered {
    ($name:ident, $op:ident, $nulls:expr, $m:expr) => {
        impl Cond for $name {
            const DESC: &'static [u8] = Self::D;
            fn t<T: Cmp>(a: &T, b: &T, an: bool, bn: bool) -> bool {
                let nulls: fn(bool, bool) -> Option<bool> = $nulls;
                if let Some(r) = nulls(an, bn) {
                    return r;
                }
                a.$op(b)
            }
            unsafe fn bin(v1: StringData, v2: StringData) -> bool {
                Self::t(&v1, &v2, false, false)
            }
            unsafe fn str4(_: StringData, _: *const u8, _: *const u8, _: StringData) -> bool {
                false
            }
            unsafe fn mixed(m1: &Mixed, m2: &Mixed) -> bool {
                let f: unsafe fn(&Mixed, &Mixed) -> bool = $m;
                f(m1, m2)
            }
        }
    };
}
ordered!(Greater, gt, |an, bn| if an || bn { Some(false) } else { None }, |a, b| m_tc(a, b) && m_cmp(a, b) > 0);
ordered!(Less, lt, |an, bn| if an || bn { Some(false) } else { None }, |a, b| m_tc(a, b) && m_cmp(a, b) < 0);
ordered!(
    LessEqual,
    le,
    |an, bn| if an && bn { Some(true) } else if an || bn { Some(false) } else { None },
    |a, b| (m_null(a) && m_null(b)) || (m_tc(a, b) && m_cmp(a, b) <= 0)
);
ordered!(
    GreaterEqual,
    ge,
    |an, bn| if an && bn { Some(true) } else if an || bn { Some(false) } else { None },
    |a, b| (m_null(a) && m_null(b)) || (m_tc(a, b) && m_cmp(a, b) >= 0)
);

/// Functors with no template form (`REALM_ASSERT(false)` in C++).
macro_rules! no_t {
    () => {
        fn t<T: Cmp>(_: &T, _: &T, _: bool, _: bool) -> bool {
            false
        }
    };
}
impl Cond for Contains {
    const DESC: &'static [u8] = Self::D;
    no_t!();
    unsafe fn bin(v1: StringData, v2: StringData) -> bool {
        contains(v2, v1)
    }
    unsafe fn str4(v1: StringData, _: *const u8, _: *const u8, v2: StringData) -> bool {
        contains(v2, v1)
    }
    unsafe fn mixed(m1: &Mixed, m2: &Mixed) -> bool {
        if m_null(m1) {
            return !m_null(m2);
        }
        m_bytes(m1, m2, |a, b| contains(b, a), false)
    }
}
impl Cond for Like {
    const DESC: &'static [u8] = Self::D;
    no_t!();
    unsafe fn bin(v1: StringData, v2: StringData) -> bool {
        like(v2, v1)
    }
    unsafe fn str4(v1: StringData, _: *const u8, _: *const u8, v2: StringData) -> bool {
        like(v2, v1)
    }
    unsafe fn mixed(m1: &Mixed, m2: &Mixed) -> bool {
        if m_null(m1) && m_null(m2) {
            return true;
        }
        m_bytes(m1, m2, |a, b| like(b, a), false)
    }
}
impl Cond for BeginsWith {
    const DESC: &'static [u8] = Self::D;
    no_t!();
    unsafe fn bin(v1: StringData, v2: StringData) -> bool {
        begins_with(v2, v1)
    }
    unsafe fn str4(v1: StringData, _: *const u8, _: *const u8, v2: StringData) -> bool {
        begins_with(v2, v1)
    }
    unsafe fn mixed(m1: &Mixed, m2: &Mixed) -> bool {
        m_bytes(m1, m2, |a, b| begins_with(b, a), false)
    }
}
impl Cond for EndsWith {
    const DESC: &'static [u8] = Self::D;
    no_t!();
    unsafe fn bin(v1: StringData, v2: StringData) -> bool {
        ends_with(v2, v1)
    }
    unsafe fn str4(v1: StringData, _: *const u8, _: *const u8, v2: StringData) -> bool {
        ends_with(v2, v1)
    }
    unsafe fn mixed(m1: &Mixed, m2: &Mixed) -> bool {
        m_bytes(m1, m2, |a, b| ends_with(b, a), false)
    }
}

// Case-insensitive functors: `str4` uses the precomputed needles, `slow`
// case-maps the needle (upper first, then lower) on every call.
impl ContainsIns {
    pub(crate) unsafe fn slow(v1: StringData, v2: StringData) -> bool {
        if is_null(v2) && !is_null(v1) {
            return false;
        }
        if v1.size == 0 && !is_null(v2) {
            return true;
        }
        let up = CaseMapped::new(v1, true);
        let lo = CaseMapped::new(v1, false);
        search_case_fold(v2, up.c_str(), lo.c_str(), v1.size) != v2.size
    }
    /// The Boyer-Moore form `StringNode<ContainsIns>` uses.
    pub(crate) unsafe fn charmap(v1: StringData, up: *const u8, lo: *const u8, cm: &[u8; 256], v2: StringData) -> bool {
        if is_null(v2) && !is_null(v1) {
            return false;
        }
        if v1.size == 0 && !is_null(v2) {
            return true;
        }
        crate::unicode::contains_ins(sdv(v2), up, lo, v1.size, cm)
    }
}
impl Cond for ContainsIns {
    const DESC: &'static [u8] = Self::D;
    no_t!();
    unsafe fn bin(v1: StringData, v2: StringData) -> bool {
        Self::slow(v1, v2)
    }
    unsafe fn str4(v1: StringData, up: *const u8, lo: *const u8, v2: StringData) -> bool {
        if is_null(v2) && !is_null(v1) {
            return false;
        }
        if v1.size == 0 && !is_null(v2) {
            return true;
        }
        search_case_fold(v2, up, lo, v1.size) != v2.size
    }
    unsafe fn mixed(m1: &Mixed, m2: &Mixed) -> bool {
        if m_null(m1) {
            return !m_null(m2);
        }
        m_bytes(m1, m2, Self::slow, false)
    }
}
impl LikeIns {
    pub(crate) unsafe fn slow(v1: StringData, v2: StringData) -> bool {
        if is_null(v2) || is_null(v1) {
            return is_null(v2) && is_null(v1);
        }
        let up = CaseMapped::new(v1, true);
        let lo = CaseMapped::new(v1, false);
        string_like_ins(v2, lo.sd(), up.sd())
    }
}
impl Cond for LikeIns {
    const DESC: &'static [u8] = Self::D;
    no_t!();
    unsafe fn bin(v1: StringData, v2: StringData) -> bool {
        Self::slow(v1, v2)
    }
    unsafe fn str4(v1: StringData, up: *const u8, lo: *const u8, v2: StringData) -> bool {
        if is_null(v2) || is_null(v1) {
            return is_null(v2) && is_null(v1);
        }
        string_like_ins(v2, cstr(lo), cstr(up))
    }
    unsafe fn mixed(m1: &Mixed, m2: &Mixed) -> bool {
        if m_null(m1) && m_null(m2) {
            return true;
        }
        m_bytes(m1, m2, Self::slow, false)
    }
}
macro_rules! affix_ins {
    ($name:ident, $cut:ident) => {
        impl $name {
            pub(crate) unsafe fn slow(v1: StringData, v2: StringData) -> bool {
                if is_null(v2) && !is_null(v1) {
                    return false;
                }
                if v1.size > v2.size {
                    return false;
                }
                let up = CaseMapped::new(v1, true);
                let lo = CaseMapped::new(v1, false);
                equal_case_fold($cut(v2, v1.size), up.c_str(), lo.c_str())
            }
        }
        impl Cond for $name {
            const DESC: &'static [u8] = Self::D;
            no_t!();
            unsafe fn bin(v1: StringData, v2: StringData) -> bool {
                Self::slow(v1, v2)
            }
            unsafe fn str4(v1: StringData, up: *const u8, lo: *const u8, v2: StringData) -> bool {
                if is_null(v2) && !is_null(v1) {
                    return false;
                }
                v1.size <= v2.size && equal_case_fold($cut(v2, v1.size), up, lo)
            }
            unsafe fn mixed(m1: &Mixed, m2: &Mixed) -> bool {
                m_bytes(m1, m2, Self::slow, false)
            }
        }
    };
}
affix_ins!(BeginsWithIns, prefix);
affix_ins!(EndsWithIns, suffix);
impl EqualIns {
    pub(crate) unsafe fn slow(v1: StringData, v2: StringData) -> bool {
        if is_null(v1) != is_null(v2) {
            return false;
        }
        if v1.size != v2.size {
            return false;
        }
        let up = CaseMapped::new(v1, true);
        let lo = CaseMapped::new(v1, false);
        equal_case_fold(v2, up.c_str(), lo.c_str())
    }
}
impl Cond for EqualIns {
    const DESC: &'static [u8] = Self::D;
    no_t!();
    unsafe fn bin(v1: StringData, v2: StringData) -> bool {
        Self::slow(v1, v2)
    }
    unsafe fn str4(v1: StringData, up: *const u8, lo: *const u8, v2: StringData) -> bool {
        if is_null(v1) != is_null(v2) {
            return false;
        }
        v1.size == v2.size && equal_case_fold(v2, up, lo)
    }
    unsafe fn mixed(m1: &Mixed, m2: &Mixed) -> bool {
        if m_null(m1) && m_null(m2) {
            return true;
        }
        if m_tc(m1, m2) {
            if m_is(m1, T_STRING) && m_is(m2, T_STRING) || m_is(m1, T_BINARY) && m_is(m2, T_BINARY) {
                return Self::slow(m_sd(m1), m_sd(m2));
            }
            return m_cmp(m1, m2) == 0;
        }
        false
    }
}
impl NotEqualIns {
    pub(crate) unsafe fn slow(v1: StringData, v2: StringData) -> bool {
        if is_null(v1) != is_null(v2) {
            return true;
        }
        if v1.size != v2.size {
            return true;
        }
        let up = CaseMapped::new(v1, true);
        let lo = CaseMapped::new(v1, false);
        !equal_case_fold(v2, up.c_str(), lo.c_str())
    }
}
impl Cond for NotEqualIns {
    const DESC: &'static [u8] = Self::D;
    no_t!();
    unsafe fn bin(v1: StringData, v2: StringData) -> bool {
        Self::slow(v1, v2)
    }
    unsafe fn str4(v1: StringData, up: *const u8, lo: *const u8, v2: StringData) -> bool {
        if is_null(v1) != is_null(v2) {
            return true;
        }
        v1.size != v2.size || !equal_case_fold(v2, up, lo)
    }
    unsafe fn mixed(m1: &Mixed, m2: &Mixed) -> bool {
        !EqualIns::mixed(m1, m2)
    }
}
