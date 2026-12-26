//! The element format of `ArrayFixedBytes`: values of `N` bytes that can be null.
//!
//! The payload is cut into blocks of 8 elements. A block starts with a byte that has
//! one bit per element, set if the element is null, and the 8 values follow it.
//!
//! Everything here is safe code over slices, so it can be tested on its own.

use core::ops::Range;

/// The bytes in one block: the null bits and 8 values.
pub const fn block_len(n: usize) -> usize {
    n * 8 + 1
}

/// The bytes that `size` elements of `n` bytes need.
pub const fn payload_len(n: usize, size: usize) -> usize {
    size.wrapping_mul(n).wrapping_add(size.wrapping_add(7) / 8)
}

/// The number of elements of `n` bytes in a payload of `len` bytes.
pub const fn element_count(n: usize, len: usize) -> usize {
    (len - len.div_ceil(block_len(n))) / n
}

/// Where the null bits for element `ndx` are.
fn null_bits_at(n: usize, ndx: usize) -> usize {
    ndx / 8 * block_len(n)
}

fn value_at(n: usize, ndx: usize) -> Range<usize> {
    let start = null_bits_at(n, ndx) + 1 + ndx % 8 * n;
    start..start + n
}

#[inline]
pub fn is_null<const N: usize>(payload: &[u8], ndx: usize) -> bool {
    payload[null_bits_at(N, ndx)] & (1 << (ndx % 8)) != 0
}

pub fn set_null_bit<const N: usize>(payload: &mut [u8], ndx: usize, null: bool) {
    let bits = &mut payload[null_bits_at(N, ndx)];
    let bit = 1 << (ndx % 8);
    if null {
        *bits |= bit;
    } else {
        *bits &= !bit;
    }
}

/// The value bytes of element `ndx`, even if it is null.
#[inline]
pub fn value<const N: usize>(payload: &[u8], ndx: usize) -> [u8; N] {
    payload[value_at(N, ndx)].try_into().expect("a value has N bytes")
}

pub fn set_value<const N: usize>(payload: &mut [u8], ndx: usize, value: &[u8; N]) {
    payload[value_at(N, ndx)].copy_from_slice(value);
}

/// Element `ndx`, or `None` if it is null.
#[inline]
pub fn get<const N: usize>(payload: &[u8], ndx: usize) -> Option<[u8; N]> {
    (!is_null::<N>(payload, ndx)).then(|| value(payload, ndx))
}

/// Overwrite the value and the null bit of element `ndx`.
fn put<const N: usize>(payload: &mut [u8], ndx: usize, value: &[u8; N], null: bool) {
    set_value(payload, ndx, value);
    set_null_bit::<N>(payload, ndx, null);
}

/// Clear all null bits of a block if `ndx`, a new element, is the first one in it.
fn start_block<const N: usize>(payload: &mut [u8], ndx: usize) {
    if ndx.is_multiple_of(8) {
        payload[null_bits_at(N, ndx)] = 0;
    }
}

/// Insert `value` at `ndx` in the first `size` elements.
pub fn insert<const N: usize>(payload: &mut [u8], size: usize, ndx: usize, value: &[u8; N]) {
    start_block::<N>(payload, size);
    for i in (ndx..size).rev() {
        let (moved, null) = (self::value::<N>(payload, i), is_null::<N>(payload, i));
        put(payload, i + 1, &moved, null);
    }
    put(payload, ndx, value, false);
}

/// Remove element `ndx` from the first `size` elements.
pub fn erase<const N: usize>(payload: &mut [u8], size: usize, ndx: usize) {
    for i in ndx + 1..size {
        let (moved, null) = (value::<N>(payload, i), is_null::<N>(payload, i));
        put(payload, i - 1, &moved, null);
    }
}

/// Copy the elements `src_range` of `src` to `dst`, after its first `dst_size`.
pub fn append<const N: usize>(dst: &mut [u8], dst_size: usize, src: &[u8], src_range: Range<usize>) {
    for (to, from) in (dst_size..).zip(src_range) {
        start_block::<N>(dst, to);
        put(dst, to, &value::<N>(src, from), is_null::<N>(src, from));
    }
}

/// The first null in `range`.
pub fn find_null<const N: usize>(payload: &[u8], range: Range<usize>) -> Option<usize> {
    let mut ndx = range.start;
    while ndx < range.end {
        let bits = payload[null_bits_at(N, ndx)] >> (ndx % 8);
        if bits != 0 {
            ndx += bits.trailing_zeros() as usize;
            return (ndx < range.end).then_some(ndx);
        }
        ndx += 8 - ndx % 8;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const N: usize = 3;

    fn build(elements: &[Option<[u8; N]>]) -> Vec<u8> {
        // Stale bytes, as in a node that is reused.
        let mut payload = vec![0xFF; payload_len(N, elements.len())];
        for (i, e) in elements.iter().enumerate() {
            insert(&mut payload, i, i, &e.unwrap_or([9; N]));
            set_null_bit::<N>(&mut payload, i, e.is_none());
        }
        payload
    }

    fn elements(n: u8) -> Vec<Option<[u8; N]>> {
        (0..n).map(|i| (i % 3 != 1).then_some([i, i + 1, i + 2])).collect()
    }

    fn read(payload: &[u8], size: usize) -> Vec<Option<[u8; N]>> {
        (0..size).map(|i| get(payload, i)).collect()
    }

    #[test]
    fn lengths_round_trip() {
        for size in 0..40 {
            assert_eq!(element_count(12, payload_len(12, size)), size);
            assert_eq!(element_count(16, payload_len(16, size)), size);
        }
        assert_eq!(payload_len(N, 9), 1 + 8 * N + 1 + N);
    }

    #[test]
    fn insert_and_erase_match_vec() {
        for ndx in [0, 7, 8, 16] {
            let mut expected = elements(16);
            let mut payload = build(&expected);
            payload.resize(payload_len(N, 17), 0xFF);
            insert(&mut payload, 16, ndx, &[7; N]);
            expected.insert(ndx, Some([7; N]));
            assert_eq!(read(&payload, 17), expected);
            // The new block has no bits set after its only element.
            assert_eq!(payload[2 * block_len(N)] & !1, 0);

            erase::<N>(&mut payload, 17, ndx);
            expected.remove(ndx);
            assert_eq!(read(&payload, 16), expected);
        }
    }

    #[test]
    fn append_over_several_blocks() {
        for dst_size in [0, 3, 8] {
            let (mut expected, src) = (elements(dst_size), elements(30));
            let mut dst = build(&expected);
            expected.extend(&src[2..]);
            dst.resize(payload_len(N, expected.len()), 0xFF);
            append::<N>(&mut dst, usize::from(dst_size), &build(&src), 2..30);
            assert_eq!(dst, build(&expected));
        }
    }

    #[test]
    fn find_null_matches_a_scan() {
        let mut elements = vec![Some([1; N]); 20];
        elements[13] = None;
        elements[19] = None;
        let payload = build(&elements);
        for start in 0..=20 {
            for end in start..=20 {
                let expected = (start..end).find(|&i| elements[i].is_none());
                assert_eq!(find_null::<N>(&payload, start..end), expected);
            }
        }
    }
}
