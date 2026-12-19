//! `realm::Decimal128` as seen from Rust.
//!
//! Every operation that is out-of-line in `decimal128.cpp` is called, not
//! re-implemented: that unit is still C++, and the arithmetic in it (BID
//! conversions) is exactly what byte-identity depends on. Only the header-inline
//! pieces are mirrored.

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

extern "C" {
    #[link_name = "_ZN5realm10Decimal128C1Ev"]
    fn ctor_default(this: *mut Decimal128);
    #[link_name = "_ZN5realm10Decimal128C1Ei"]
    fn ctor_int(this: *mut Decimal128, v: i32);
    #[link_name = "_ZN5realm10Decimal128C1ENS0_5Bid32E"]
    fn ctor_bid32(this: *mut Decimal128, v: u32);
    #[link_name = "_ZN5realm10Decimal128C1ENS0_5Bid64E"]
    fn ctor_bid64(this: *mut Decimal128, v: u64);
    #[link_name = "_ZNK5realm10Decimal1287is_nullEv"]
    fn is_null_(this: *const Decimal128) -> bool;
    #[link_name = "_ZNK5realm10Decimal1286unpackERNS0_6Bid128ERiRb"]
    fn unpack_(this: *const Decimal128, coefficient: *mut Bid128, exponent: *mut i32, sign: *mut bool);
    #[link_name = "_ZNK5realm10Decimal1288to_bid32Ev"]
    fn to_bid32_(this: *const Decimal128) -> OptBid32;
    #[link_name = "_ZNK5realm10Decimal1288to_bid64Ev"]
    fn to_bid64_(this: *const Decimal128) -> OptBid64;
    #[link_name = "_ZNK5realm10Decimal128eqERKS0_"]
    fn eq_(this: *const Decimal128, rhs: *const Decimal128) -> bool;
    #[link_name = "_ZN5realmeqENS_10Decimal1285Bid32ES1_"]
    fn bid32_eq_(lhs: u32, rhs: u32) -> bool;
}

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
    unsafe { bid32_eq_(lhs, rhs) }
}
