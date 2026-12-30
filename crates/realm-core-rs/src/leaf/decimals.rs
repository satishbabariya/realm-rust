//! `ArrayDecimal128`: decimals of 4, 8 or 16 bytes, which can be null.

use core::ops::Range;

use super::child::Accessor;
use crate::abi::array::Array;
use crate::abi::decimal::{bid32_eq, Decimal128};
use crate::abi::layout as L;

/// The width of the array is that of an element in bytes. At width 0 every element is zero if the context flag is set, and null
/// if it is not.
pub(crate) struct Decimals(Array);

impl Decimals {
    /// # Safety
    /// As for [`Array::new`].
    pub(crate) unsafe fn new(alloc: *const u8) -> Self {
        // SAFETY: same contract.
        Decimals(unsafe { Array::new(alloc) })
    }

    pub(crate) fn create(&mut self) {
        self.0.create_empty(L::NodeHeader_wtype_Multiply) // Throws
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn get(&self, ndx: usize) -> Decimal128 {
        assert!(ndx < self.len());
        match self.0.width() {
            0 => self.default_value(),
            width => decode(element(self.0.payload(), width, ndx)),
        }
    }

    /// What all elements are at width 0.
    fn default_value(&self) -> Decimal128 {
        if self.0.context_flag() { Decimal128::new() } else { Decimal128::null() }
    }

    pub(crate) fn set(&mut self, ndx: usize, value: Decimal128) {
        assert!(ndx < self.len());
        self.0.copy_on_write(); // Throws
        self.widen(min_width(&value, self.0.context_flag())); // Throws
        let width = self.0.width();
        encode(&value, element_mut(self.0.payload_mut(), width, ndx));
    }

    pub(crate) fn insert(&mut self, ndx: usize, value: Decimal128) {
        let len = self.len();
        assert!(ndx <= len);
        if len == 0 && value.cxx_eq(&Decimal128::new()) {
            self.0.copy_on_write(); // Throws
            self.0.set_context_flag(true);
        }
        self.widen(min_width(&value, self.0.context_flag())); // Throws
        let width = self.0.width();
        if width == 0 {
            return self.0.set_len(len + 1); // Throws
        }
        self.alloc(len + 1, width); // Throws
        let payload = self.0.payload_mut();
        payload.copy_within(ndx * width..len * width, (ndx + 1) * width);
        encode(&value, element_mut(payload, width, ndx));
    }

    pub(crate) fn remove(&mut self, ndx: usize) {
        let (len, width) = (self.len(), self.0.width());
        assert!(ndx < len);
        self.0.payload_mut().copy_within((ndx + 1) * width..len * width, ndx * width); // Throws
        self.0.set_len(len - 1);
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        self.0.truncate(len) // Throws
    }

    pub(crate) fn move_to(&mut self, dst: &mut Self, ndx: usize) {
        let (len, width) = (self.len(), self.0.width());
        if ndx < len {
            if width >= dst.0.width() {
                dst.widen(width); // Throws
                let dst_len = dst.len();
                dst.alloc(dst_len + len - ndx, width); // Throws
                let moved = &self.0.payload()[ndx * width..len * width];
                dst.0.payload_mut()[dst_len * width..][..moved.len()].copy_from_slice(moved);
            } else {
                for i in ndx..len {
                    dst.insert(dst.len(), self.get(i)); // Throws
                }
            }
        }
        self.truncate(ndx); // Throws
    }

    /// The first element of `range` that is `value`. At width 0 this is element 0, also if `range` does not have it, as in C++.
    pub(crate) fn find(&self, value: Decimal128, mut range: Range<usize>) -> Option<usize> {
        let (width, zero_is_default) = (self.0.width(), self.0.context_flag());
        if width == 0 {
            let is_default = if zero_is_default { value.cxx_eq(&Decimal128::new()) } else { value.is_null() };
            return is_default.then_some(0);
        }
        if min_width(&value, zero_is_default) > width {
            return None; // The value would have made the elements wider
        }
        let payload = self.0.payload();
        if width == 4 {
            let value = value.to_bid32().unwrap_or(0);
            let bits = |ndx| u32::from_le_bytes(element(payload, width, ndx).try_into().expect("there are 4 bytes"));
            range.find(|&ndx| bid32_eq(bits(ndx), value))
        } else {
            range.find(|&ndx| decode(element(payload, width, ndx)).cxx_eq(&value))
        }
    }

    /// As in C++, the node gets room for elements of 16 bytes, also if they are smaller now. The size of all new nodes decides
    /// what the next commit moves in the file.
    fn alloc(&mut self, len: usize, width: usize) {
        self.0.alloc_payload(len * size_of::<Decimal128>(), len, width) // Throws
    }

    /// Makes the elements `width` bytes wide, if they are not as wide already.
    fn widen(&mut self, width: usize) {
        let old_width = self.0.width();
        if width <= old_width {
            return;
        }
        let default_value = self.default_value();
        self.alloc(self.len(), width); // Throws
        let len = self.len();
        let payload = self.0.payload_mut();
        // From the last to the first, because the wider elements overlap the others.
        for ndx in (0..len).rev() {
            let value = if old_width == 0 { default_value } else { decode(element(payload, old_width, ndx)) };
            encode(&value, element_mut(payload, width, ndx));
        }
    }
}

fn element(payload: &[u8], width: usize, ndx: usize) -> &[u8] {
    &payload[ndx * width..][..width]
}

fn element_mut(payload: &mut [u8], width: usize, ndx: usize) -> &mut [u8] {
    &mut payload[ndx * width..][..width]
}

/// The width that an element needs for `value`.
fn min_width(value: &Decimal128, zero_is_default: bool) -> usize {
    if value.is_null() {
        return if zero_is_default { 4 } else { 0 };
    }
    let (coefficient, exponent, _sign) = value.unpack();
    let [low, high] = coefficient.w;
    match low {
        _ if high != 0 => 16,
        0 if exponent == 0 => if zero_is_default { 0 } else { 4 },
        _ if low < 1 << 23 && exponent.abs() < 91 => 4,
        _ if low < 1 << 53 && exponent.abs() < 370 => 8,
        _ => 16,
    }
}

/// The value of an element of 4, 8 or 16 bytes.
fn decode(bytes: &[u8]) -> Decimal128 {
    if let Ok(bytes) = bytes.try_into() {
        Decimal128::from_bid32(u32::from_le_bytes(bytes))
    } else if let Ok(bytes) = bytes.try_into() {
        Decimal128::from_bid64(u64::from_le_bytes(bytes))
    } else {
        let value = u128::from_le_bytes(bytes.try_into().expect("an element has 4, 8 or 16 bytes"));
        Decimal128 { w: [value as u64, (value >> 64) as u64] }
    }
}

/// Writes `value`, which must fit, to an element of 0, 4, 8 or 16 bytes.
fn encode(value: &Decimal128, bytes: &mut [u8]) {
    let [low, high] = value.w;
    match bytes.len() {
        0 => {}
        4 => bytes.copy_from_slice(&value.to_bid32().unwrap_or(0).to_le_bytes()),
        8 => bytes.copy_from_slice(&value.to_bid64().unwrap_or(0).to_le_bytes()),
        _ => bytes.copy_from_slice(&(u128::from(high) << 64 | u128::from(low)).to_le_bytes()),
    }
}

// SAFETY: this is what the array asks for.
unsafe impl Accessor for Decimals {
    fn root(&self) -> &Array {
        &self.0
    }
    fn root_mut(&mut self) -> &mut Array {
        &mut self.0
    }
    unsafe fn init_from_ref(&mut self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { self.0.init_from_ref(r#ref) }
    }
}
