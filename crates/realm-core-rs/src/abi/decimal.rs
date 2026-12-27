//! `realm::Decimal128` as seen from Rust.
//!
//! Its operations are in `decimal128.rs` (the port of `decimal128.cpp`); the BID
//! arithmetic underneath stays in Intel's library.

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

pub use crate::decimal128::bid32_eq;
