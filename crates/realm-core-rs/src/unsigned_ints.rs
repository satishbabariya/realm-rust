//! The element format of `ArrayUnsigned`: unsigned integers of 8, 16, 32 or 64
//! bits. Everything here is safe code over slices, so it can be tested on its own.

use crate::format;

/// The width for `value`: unsigned, in whole bytes, never below 8.
pub fn bit_width(value: u64) -> u8 {
    match value {
        0..0x100 => 8,
        0x100..0x1_0000 => 16,
        0x1_0000..0x1_0000_0000 => 32,
        _ => 64,
    }
}

/// The largest value of `width` bits. Width 0 gives `u64::MAX`, as the shift by 64
/// does on x86 in the C++ code.
pub fn max_value(width: u8) -> u64 {
    u64::MAX.wrapping_shr(64u32.wrapping_sub(u32::from(width)))
}

fn bytes<const N: usize>(payload: &[u8], ndx: usize) -> [u8; N] {
    payload[ndx * N..][..N].try_into().expect("the slice has N bytes")
}

/// Element `ndx`. `ArrayUnsigned` never makes an array of less than 8 bits, but it
/// can read one.
#[inline]
pub fn get(payload: &[u8], width: u8, ndx: usize) -> u64 {
    match width {
        8 => u64::from(payload[ndx]),
        16 => u64::from(u16::from_le_bytes(bytes(payload, ndx))),
        32 => u64::from(u32::from_le_bytes(bytes(payload, ndx))),
        64 => u64::from_le_bytes(bytes(payload, ndx)),
        _ => format::get_w(payload, usize::from(width), ndx) as u64,
    }
}

/// Overwrite element `ndx`. As in C++, a width below 8 stores 64 bits.
#[inline]
pub fn set(payload: &mut [u8], width: u8, ndx: usize, value: u64) {
    let len = if width < 8 { 8 } else { usize::from(width / 8) };
    payload[ndx * len..][..len].copy_from_slice(&value.to_le_bytes()[..len]);
}

/// Re-encode the first `size` elements from `old_width` to `new_width`, in place,
/// and leave a gap at `gap` if there is one.
pub fn widen(payload: &mut [u8], old_width: u8, new_width: u8, size: usize, gap: Option<usize>) {
    // Back to front, so no element is overwritten before it has moved.
    for i in (0..size).rev() {
        let value = get(payload, old_width, i);
        let shift = usize::from(gap.is_some_and(|gap| i >= gap));
        set(payload, new_width, i + shift, value);
    }
}

/// A read-only view of an array's elements.
#[derive(Clone, Copy)]
pub struct Elements<'a> {
    payload: &'a [u8],
    width: u8,
    len: usize,
}

impl<'a> Elements<'a> {
    /// `payload` must hold at least `len` elements of `width` bits; an access beyond it panics.
    #[inline]
    pub fn new(payload: &'a [u8], width: u8, len: usize) -> Self {
        Elements { payload, width, len }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn get(&self, ndx: usize) -> u64 {
        assert!(ndx < self.len);
        get(self.payload, self.width, ndx)
    }

    /// The first element for which `go_right` is false. It gets each element and
    /// `value`, as signed integers if the width is below 8, as C++ compares them.
    #[inline]
    fn bound(&self, value: u64, unsigned: fn(u64, u64) -> bool, signed: fn(i64, i64) -> bool) -> usize {
        let Elements { payload, width, len } = *self;
        match width {
            8 => partition_point(len, |i| unsigned(get(payload, 8, i), value)),
            16 => partition_point(len, |i| unsigned(get(payload, 16, i), value)),
            32 => partition_point(len, |i| unsigned(get(payload, 32, i), value)),
            64 => partition_point(len, |i| unsigned(get(payload, 64, i), value)),
            _ => partition_point(len, |i| signed(get(payload, width, i) as i64, value as i64)),
        }
    }

    /// The index of the first element that is not below `value`. The array must be sorted.
    pub fn lower_bound(&self, value: u64) -> usize {
        self.bound(value, |v, value| v < value, |v, value| v < value)
    }

    /// The index of the first element above `value`. The array must be sorted.
    pub fn upper_bound(&self, value: u64) -> usize {
        self.bound(value, |v, value| v <= value, |v, value| v <= value)
    }
}

/// The first index of a sorted array of `size` elements that `go_right` rejects.
#[inline]
pub fn partition_point(size: usize, go_right: impl Fn(usize) -> bool) -> usize {
    let (mut first, mut len) = (0, size);
    while len > 0 {
        let half = len / 2;
        let goes_right = go_right(first + half);
        // No branches: the processor cannot predict them.
        first += (half + 1) * usize::from(goes_right);
        len = (len - 1 - half) * usize::from(goes_right) + half * usize::from(!goes_right);
    }
    first
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_and_limits() {
        for (value, width) in [(0, 8), (255, 8), (256, 16), (65535, 16), (65536, 32), (1 << 32, 64), (u64::MAX, 64)] {
            assert_eq!(bit_width(value), width);
            assert!(value <= max_value(width));
        }
        assert_eq!(max_value(8), 255);
        assert_eq!(max_value(0), u64::MAX);
    }

    #[test]
    fn widening_keeps_every_value() {
        let widths = [8u8, 16, 32, 64];
        for (n, &old) in widths.iter().enumerate() {
            for &new in &widths[n + 1..] {
                for gap in [None, Some(0), Some(2), Some(5)] {
                    let values: Vec<u64> = (0..5).map(|i| max_value(old) - i).collect();
                    let mut payload = vec![0xAA; 48];
                    for (i, &v) in values.iter().enumerate() {
                        set(&mut payload, old, i, v);
                    }
                    widen(&mut payload, old, new, values.len(), gap);
                    for (i, &v) in values.iter().enumerate() {
                        let shift = usize::from(gap.is_some_and(|gap| i >= gap));
                        assert_eq!(get(&payload, new, i + shift), v, "{old} -> {new}, gap {gap:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn partition_point_matches_std() {
        let values = [1, 3, 3, 3, 7, 9];
        for v in 0..11 {
            assert_eq!(partition_point(values.len(), |i| values[i] < v), values.partition_point(|&x| x < v));
            assert_eq!(partition_point(values.len(), |i| values[i] <= v), values.partition_point(|&x| x <= v));
        }
    }
}
