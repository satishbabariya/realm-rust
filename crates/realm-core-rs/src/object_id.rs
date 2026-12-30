//! `ObjectId` (`realm/object_id.cpp`).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

/// `ObjectId`
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ObjectId(pub [u8; 12]);

impl ObjectId {
    /// The digits of `to_string()`.
    pub(crate) fn format(&self) -> [u8; 24] {
        let mut digits = [0; 24];
        for (digits, &byte) in digits.as_chunks_mut::<2>().0.iter_mut().zip(&self.0) {
            digits.copy_from_slice(&hex_digits(byte));
        }
        digits
    }

    /// `ObjectId(text)`, where a digit that is not valid counts as 0.
    pub(crate) fn from_hex(hex: &[u8; 24]) -> ObjectId {
        let value = |digit| parse_hex_digit(digit).unwrap_or(0);
        let mut bytes = [0; 12];
        for (byte, &[high, low]) in bytes.iter_mut().zip(hex.as_chunks::<2>().0) {
            *byte = value(high) << 4 | value(low);
        }
        ObjectId(bytes)
    }
}

/// The two lower case hex digits of `byte`.
pub(crate) fn hex_digits(byte: u8) -> [u8; 2] {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    [byte >> 4, byte & 0xf].map(|digit| DIGITS[usize::from(digit)])
}

/// The value of a hex digit.
pub(crate) fn parse_hex_digit(digit: u8) -> Option<u8> {
    char::from(digit).to_digit(16).map(|value| value as u8)
}
