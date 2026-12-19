//! `realm::Decimal128` as seen from Rust.
//!
//! The out-of-line operations are those of `decimal128.rs` (the port of
//! `decimal128.cpp`), called directly; the BID arithmetic underneath stays in
//! Intel's library. Only the header-inline pieces are mirrored here.

use super::layout as L;

/// `realm::Decimal128` — `Bid128 m_value`, two little-endian words. Trivially
/// copyable, so it travels in two integer registers, as this `repr(C)` does.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decimal128 {
    pub w: [u64; 2],
}
const _: () = assert!(core::mem::size_of::<Decimal128>() == L::Decimal128_SIZE);

/// `Decimal128::Bid128`
pub type Bid128 = Decimal128;

/// `std::optional<Decimal128::Bid32>`: value at 0, engaged flag at 4. 8 bytes,
/// trivially copyable, returned in `rax`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptBid32 {
    pub u: u32,
    pub engaged: bool,
}
const _: () = assert!(core::mem::size_of::<OptBid32>() == L::OPTIONAL_BID32_SIZE);

/// `std::optional<Decimal128::Bid64>`: value at 0, engaged flag at 8. 16 bytes,
/// returned in `rax:rdx`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptBid64 {
    pub w: u64,
    pub engaged: bool,
}
const _: () = assert!(core::mem::size_of::<OptBid64>() == L::OPTIONAL_BID64_SIZE);

use crate::decimal128::{
    bid32_eq as bid32_eq_, ctor_bid32, ctor_bid64, ctor_default, ctor_int, eq as eq_, is_null as is_null_,
    to_bid32 as to_bid32_, to_bid64 as to_bid64_, unpack as unpack_,
};

impl Decimal128 {
    /// `Decimal128()` — which is `Decimal128(0)`.
    pub fn new() -> Self {
        let mut d = Decimal128 { w: [0; 2] };
        unsafe { ctor_default(&mut d) };
        d
    }
    /// `explicit Decimal128(int)`
    pub fn from_int(v: i32) -> Self {
        let mut d = Decimal128 { w: [0; 2] };
        unsafe { ctor_int(&mut d, v) };
        d
    }
    /// `Decimal128(null)` — out-of-line, but its whole body is these two stores
    /// (decimal128.cpp:1482). An empty-class by-value parameter is not worth an
    /// ABI question; mirrored.
    pub const fn null() -> Self {
        Decimal128 { w: [0xaa, 0x7c00_0000_0000_0000] }
    }
    pub fn from_bid32(v: u32) -> Self {
        let mut d = Decimal128 { w: [0; 2] };
        unsafe { ctor_bid32(&mut d, v) };
        d
    }
    pub fn from_bid64(v: u64) -> Self {
        let mut d = Decimal128 { w: [0; 2] };
        unsafe { ctor_bid64(&mut d, v) };
        d
    }
    pub fn is_null(&self) -> bool {
        unsafe { is_null_(self) }
    }
    pub fn unpack(&self) -> (Bid128, i32, bool) {
        let mut c = Decimal128 { w: [0; 2] };
        let mut e = 0i32;
        let mut s = false;
        unsafe { unpack_(self, &mut c, &mut e, &mut s) };
        (c, e, s)
    }
    /// `*value.to_bid32()`. Release builds do not check `has_value()`; neither
    /// does this — it reads the payload either way, as the C++ does.
    pub fn to_bid32_unchecked(&self) -> u32 {
        unsafe { to_bid32_(self) }.u
    }
    /// `*value.to_bid64()`, unchecked for the same reason.
    pub fn to_bid64_unchecked(&self) -> u64 {
        unsafe { to_bid64_(self) }.w
    }
    /// `Decimal128::operator==`
    pub fn cxx_eq(&self, rhs: &Decimal128) -> bool {
        unsafe { eq_(self, rhs) }
    }
    /// `const Bid128* raw() const` — the stored words.
    pub fn raw(&self) -> Bid128 {
        *self
    }
}

/// `bool realm::operator==(Decimal128::Bid32, Decimal128::Bid32)`
pub fn bid32_eq(lhs: u32, rhs: u32) -> bool {
    bid32_eq_(lhs, rhs)
}
