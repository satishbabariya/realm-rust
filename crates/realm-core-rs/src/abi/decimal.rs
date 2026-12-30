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

pub use crate::decimal128::bid32_eq;
