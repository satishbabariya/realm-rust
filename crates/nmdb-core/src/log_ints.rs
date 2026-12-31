//! The integers of a transaction log. Each byte has seven bits, the lowest first, and the high bit
//! if there are more. The last byte has six bits, and the sign in bit 6. A negative number `v` is
//! stored as `-(v + 1)`, which is `!v`.

/// The most bytes that an integer has.
pub(crate) const MAX_BYTES: usize = 10;

/// The bytes of an integer.
pub(crate) struct Encoded {
    bytes: [u8; MAX_BYTES],
    len: usize,
}

impl AsRef<[u8]> for Encoded {
    fn as_ref(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// `encode_int`
pub(crate) fn encode_i64(value: i64) -> Encoded {
    if value < 0 {
        encode(!value as u64, 0x40)
    } else {
        encode(value as u64, 0)
    }
}

/// `encode_int` for an unsigned type.
pub(crate) fn encode_u64(value: u64) -> Encoded {
    encode(value, 0)
}

fn encode(mut magnitude: u64, sign: u8) -> Encoded {
    let mut bytes = [0; MAX_BYTES];
    let mut last = 0;
    while magnitude >> 6 != 0 {
        bytes[last] = 0x80 | (magnitude & 0x7f) as u8;
        magnitude >>= 7;
        last += 1;
    }
    bytes[last] = sign | magnitude as u8;
    Encoded { bytes, len: last + 1 }
}

/// An integer type in a log.
pub(crate) trait Int: Sized {
    /// `std::numeric_limits<T>::digits`
    const DIGITS: u32;
    /// `-magnitude - 1`, unless C++ detects an overflow. The magnitude has at most the digits of
    /// the type.
    fn negative(magnitude: u64) -> Option<Self>;
    fn positive(magnitude: u64) -> Self;
}

macro_rules! int {
    ($signed:ty, $unsigned:ty) => {
        impl Int for $signed {
            const DIGITS: u32 = <$signed>::BITS - 1;
            fn negative(magnitude: u64) -> Option<Self> {
                Some(!(magnitude as $signed))
            }
            fn positive(magnitude: u64) -> Self {
                magnitude as $signed
            }
        }
        impl Int for $unsigned {
            const DIGITS: u32 = <$unsigned>::BITS;
            fn negative(magnitude: u64) -> Option<Self> {
                // C++ negates the value, which wraps, and then checks the subtraction of one.
                (magnitude as $unsigned).wrapping_neg().checked_sub(1)
            }
            fn positive(magnitude: u64) -> Self {
                magnitude as $unsigned
            }
        }
    };
}
int!(i32, u32);
int!(i64, u64);

/// `read_int<T>()`: `None` if the log ends or the integer is too big for the type.
pub(crate) fn decode<T: Int>(mut next_byte: impl FnMut() -> Option<u8>) -> Option<T> {
    let max = u64::MAX >> (64 - T::DIGITS);
    let mut magnitude = 0;
    for shift in (0..(T::DIGITS + 7) / 7).map(|ndx| ndx * 7) {
        let byte = next_byte()?;
        if byte & 0x80 != 0 {
            magnitude |= u64::from(byte & 0x7f) << shift;
            continue;
        }
        let bits = u64::from(byte & 0x3f);
        if max >> shift < bits {
            return None;
        }
        magnitude |= bits << shift;
        return if byte & 0x40 != 0 { T::negative(magnitude) } else { Some(T::positive(magnitude)) };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read<T: Int>(bytes: &[u8]) -> Option<T> {
        let mut bytes = bytes.iter().copied();
        let value = decode(|| bytes.next());
        assert!(value.is_none() || bytes.next().is_none());
        value
    }

    #[test]
    fn round_trip() {
        for shift in 0..64 {
            let bit = 1i64 << shift;
            for value in [bit, bit.wrapping_sub(1), !bit, bit.wrapping_neg()] {
                assert_eq!(read(encode_i64(value).as_ref()), Some(value));
                assert_eq!(read(encode_u64(value as u64).as_ref()), Some(value as u64));
                if let Ok(value) = i32::try_from(value) {
                    assert_eq!(read(encode_i64(value.into()).as_ref()), Some(value));
                }
                if let Ok(value) = u32::try_from(value) {
                    assert_eq!(read(encode_i64(value.into()).as_ref()), Some(value));
                }
            }
        }
    }

    #[test]
    fn known_bytes() {
        assert_eq!(encode_i64(0).as_ref(), [0]);
        assert_eq!(encode_i64(63).as_ref(), [0x3f]);
        assert_eq!(encode_i64(64).as_ref(), [0xc0, 0]);
        assert_eq!(encode_i64(-1).as_ref(), [0x40]);
        assert_eq!(encode_i64(-256).as_ref(), [0xff, 0x41]);
    }

    #[test]
    fn invalid() {
        assert_eq!(read::<i64>(&[]), None);
        assert_eq!(read::<i64>(&[0x80]), None);
        assert_eq!(read::<i64>(&[0xff; 10]), None);
        assert_eq!(read::<u32>(&[0x80, 0x80, 0x80, 0x80, 0x10]), None);
        assert_eq!(read::<u32>(&[0x40]), None);
    }
}
