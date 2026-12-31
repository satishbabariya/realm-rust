//! The on-disk array format: the 8-byte node header and the packed elements
//! that follow it. Everything here is safe Rust over byte slices.
//!
//! This is the one place that decides which bits of a `.realm` file an array
//! element occupies:
//! - an element takes 0, 1, 2, 4, 8, 16, 32 or 64 bits; the width is stored in
//!   the header as a 3-bit exponent;
//! - widths below 8 are unsigned and packed from the low bits of each byte up;
//! - widths of 8 and more are signed little-endian integers.
//!
//! The module has no dependency on C++, so `cargo test` covers it directly.
//! Code that holds a raw C++ `Array*` turns it into a slice once, in
//! `abi/array.rs`, and calls in here. An index outside the slice panics, which
//! aborts the process (`panic_abort.rs`) instead of touching foreign memory.

#![forbid(unsafe_code)]

use core::ops::Range;

/// `NodeHeader::header_size`
pub const HEADER_SIZE: usize = 8;

const WTYPE_BITS: u8 = 0;
const WTYPE_MULTIPLY: u8 = 1;
const WTYPE_IGNORE: u8 = 2;

/// `realm::NodeHeader`: bytes 0..3 capacity / 8 (or, once written to a file, the
/// checksum `"AAAA"` in 0..4), byte 4 flags, width type and width, bytes 5..8
/// the element count. Multi-byte fields are big-endian.
#[repr(transparent)]
pub struct Header([u8; HEADER_SIZE]);

impl Header {
    /// The header of a node with no elements. `wtype` is a `NodeHeader::WidthType`.
    pub fn new(wtype: i32, width: usize) -> Self {
        let mut header = Header([0; HEADER_SIZE]);
        header.0[4] = (wtype as u8 & 0x03) << 3;
        header.set_width(width);
        header
    }

    /// Allocated bytes, header included. Meaningful only for a writable node:
    /// a node in the file holds a checksum here.
    #[inline]
    pub fn capacity(&self) -> usize {
        ((self.0[0] as usize) << 19) + ((self.0[1] as usize) << 11) + ((self.0[2] as usize) << 3)
    }
    /// Set the allocated bytes, a multiple of 8.
    #[inline]
    pub fn set_capacity(&mut self, capacity: usize) {
        self.0[0] = (capacity >> 19) as u8;
        self.0[1] = (capacity >> 11) as u8;
        self.0[2] = (capacity >> 3) as u8;
    }
    /// Bits per element (bytes per element for the "multiply" width type).
    #[inline]
    pub fn width(&self) -> usize {
        (1usize << (self.0[4] & 0x07)) >> 1
    }
    #[inline]
    fn wtype(&self) -> u8 {
        (self.0[4] & 0x18) >> 3
    }
    /// Whether `width` counts bytes, not bits.
    #[inline]
    pub fn is_multiply(&self) -> bool {
        self.wtype() == WTYPE_MULTIPLY
    }
    #[inline]
    pub fn size(&self) -> usize {
        ((self.0[5] as usize) << 16) + ((self.0[6] as usize) << 8) + self.0[7] as usize
    }
    #[inline]
    pub fn is_inner_bptree_node(&self) -> bool {
        self.0[4] & 0x80 != 0
    }
    #[inline]
    pub fn has_refs(&self) -> bool {
        self.0[4] & 0x40 != 0
    }
    #[inline]
    pub fn context_flag(&self) -> bool {
        self.0[4] & 0x20 != 0
    }

    /// Set the element count. Only the low 24 bits are stored, as in C++.
    #[inline]
    pub fn set_size(&mut self, size: usize) {
        self.0[5] = (size >> 16) as u8;
        self.0[6] = (size >> 8) as u8;
        self.0[7] = size as u8;
    }
    /// Mark the node as width 0: every element is zero and takes no space.
    #[inline]
    pub fn clear_width(&mut self) {
        self.0[4] &= !0x07;
    }
    /// Set the width, in bits per element: 0 or a power of two up to 64.
    #[inline]
    pub fn set_width(&mut self, width: usize) {
        self.0[4] = (self.0[4] & !0x07) | (usize::BITS - width.leading_zeros()) as u8;
    }
    #[inline]
    pub fn set_type_flags(&mut self, is_inner_bptree_node: bool, has_refs: bool) {
        self.0[4] = (self.0[4] & !0xC0) | ((is_inner_bptree_node as u8) << 7) | ((has_refs as u8) << 6);
    }
    #[inline]
    pub fn set_context_flag(&mut self, value: bool) {
        self.0[4] = (self.0[4] & !0x20) | ((value as u8) << 5);
    }

    /// Payload bytes that `size` elements of `width` occupy, rounded up to 8.
    #[inline]
    pub fn payload_len(&self, size: usize, width: usize) -> usize {
        let bytes = match self.wtype() {
            WTYPE_BITS => (size * width + 7) >> 3,
            WTYPE_MULTIPLY => size * width,
            WTYPE_IGNORE => size,
            _ => 0,
        };
        (bytes + 7) & !7
    }

    /// Bytes that the node takes up with its current size, header included.
    #[inline]
    pub fn byte_size(&self) -> usize {
        HEADER_SIZE + self.payload_len(self.size(), self.width())
    }
}

/// `static size_t Array::bit_width(int64_t)`: the narrowest width that holds `v`.
#[inline]
pub fn bit_width(v: i64) -> usize {
    if (v as u64) >> 4 == 0 {
        const BITS: [usize; 16] = [0, 1, 2, 2, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4];
        return BITS[v as usize];
    }
    // Flip all bits if bit 63 is set (it is then always zero).
    let v = if v < 0 { !v } else { v } as u64;
    if v >> 31 != 0 {
        64
    } else if v >> 15 != 0 {
        32
    } else if v >> 7 != 0 {
        16
    } else {
        8
    }
}

/// `Array::lbound_for_width` / `ubound_for_width`
#[inline]
pub const fn bounds_for_width(width: usize) -> (i64, i64) {
    match width {
        0 => (0, 0),
        1 => (0, 1),
        2 => (0, 3),
        4 => (0, 15),
        8 => (-0x80, 0x7F),
        16 => (-0x8000, 0x7FFF),
        32 => (-0x8000_0000, 0x7FFF_FFFF),
        _ => (i64::MIN, i64::MAX),
    }
}

/// Where one element is stored: the byte offset and byte count that hold it, and
/// the element's index within those bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Location {
    pub offset: usize,
    pub len: usize,
    pub index: usize,
}

/// The smallest run of payload bytes that contains element `ndx` at width `W`.
#[inline(always)]
pub fn locate<const W: usize>(ndx: usize) -> Location {
    match W {
        0 => Location { offset: 0, len: 0, index: ndx },
        1 | 2 | 4 => {
            let per_byte = 8 / W;
            Location { offset: ndx / per_byte, len: 1, index: ndx % per_byte }
        }
        _ => Location { offset: ndx * (W / 8), len: W / 8, index: 0 },
    }
}

/// `N` payload bytes starting at element `ndx`, for elements of `N` bytes.
#[inline(always)]
fn chunk<const N: usize>(payload: &[u8], ndx: usize) -> [u8; N] {
    let mut bytes = [0; N];
    bytes.copy_from_slice(&payload[ndx * N..][..N]);
    bytes
}

/// `get_direct<W>(data, ndx)`
#[inline(always)]
pub fn get<const W: usize>(payload: &[u8], ndx: usize) -> i64 {
    match W {
        0 => 0,
        1 => ((payload[ndx >> 3] >> (ndx & 7)) & 0x01) as i64,
        2 => ((payload[ndx >> 2] >> ((ndx & 3) << 1)) & 0x03) as i64,
        4 => ((payload[ndx >> 1] >> ((ndx & 1) << 2)) & 0x0F) as i64,
        8 => payload[ndx] as i8 as i64,
        16 => i16::from_le_bytes(chunk(payload, ndx)) as i64,
        32 => i32::from_le_bytes(chunk(payload, ndx)) as i64,
        _ => i64::from_le_bytes(chunk(payload, ndx)),
    }
}

/// Store the low `W` bits of `value`, with `W` below 8, leaving the other
/// elements in the byte alone.
#[inline(always)]
fn set_sub_byte<const W: usize>(payload: &mut [u8], ndx: usize, value: i64) {
    let per_byte = 8 / W;
    let mask = (1u8 << W) - 1;
    let shift = ndx % per_byte * W;
    let byte = &mut payload[ndx / per_byte];
    *byte = (*byte & !(mask << shift)) | ((value as u8 & mask) << shift);
}

/// `set_direct<W>(data, ndx, value)`
#[inline(always)]
pub fn set<const W: usize>(payload: &mut [u8], ndx: usize, value: i64) {
    match W {
        0 => {}
        1 => set_sub_byte::<1>(payload, ndx, value),
        2 => set_sub_byte::<2>(payload, ndx, value),
        4 => set_sub_byte::<4>(payload, ndx, value),
        8 => payload[ndx] = value as u8,
        16 => payload[ndx * 2..][..2].copy_from_slice(&(value as i16).to_le_bytes()),
        32 => payload[ndx * 4..][..4].copy_from_slice(&(value as i32).to_le_bytes()),
        _ => payload[ndx * 8..][..8].copy_from_slice(&value.to_le_bytes()),
    }
}

/// Evaluate `$body` with `$W` bound to the constant equal to `$width`
/// (`REALM_TEMPEX`). Widths read from a header are always one of these eight.
macro_rules! with_width {
    ($width:expr, $W:ident => $body:expr) => {
        match $width {
            0 => { const $W: usize = 0; $body }
            1 => { const $W: usize = 1; $body }
            2 => { const $W: usize = 2; $body }
            4 => { const $W: usize = 4; $body }
            8 => { const $W: usize = 8; $body }
            16 => { const $W: usize = 16; $body }
            32 => { const $W: usize = 32; $body }
            _ => { const $W: usize = 64; $body }
        }
    };
}
#[cfg_attr(test, allow(unused_imports))]
pub(crate) use with_width;

/// `get_direct(data, width, ndx)`
#[inline]
pub fn get_w(payload: &[u8], width: usize, ndx: usize) -> i64 {
    with_width!(width, W => get::<W>(payload, ndx))
}

/// `set_direct(data, width, ndx, value)`
#[inline]
pub fn set_w(payload: &mut [u8], width: usize, ndx: usize, value: i64) {
    with_width!(width, W => set::<W>(payload, ndx, value))
}

/// Move the elements in `range` up by `shift` places while changing their width
/// from `old_width` to `new_width`, which must not be smaller. Works from the
/// last element down, so no element is overwritten before it is read.
pub fn widen(payload: &mut [u8], old_width: usize, new_width: usize, range: Range<usize>, shift: usize) {
    debug_assert!(new_width >= old_width);
    with_width!(old_width, OLD => with_width!(new_width, NEW => {
        for i in range.rev() {
            let v = get::<OLD>(payload, i);
            set::<NEW>(payload, i + shift, v);
        }
    }))
}

/// Copy `elements` to `to`, where they have `width` and start at `dest`.
pub fn copy_to(elements: Elements, range: Range<usize>, to: &mut [u8], width: usize, dest: usize) {
    with_width!(elements.width, FROM => with_width!(width, TO => {
        for (i, dest) in range.zip(dest..) {
            set::<TO>(to, dest, get::<FROM>(elements.payload, i));
        }
    }))
}

/// Copy the elements in `range` to `dest`, lowest first (`Array::move` for
/// widths below 8). `dest` must not be above `range.start` if the two overlap.
pub fn copy_down(payload: &mut [u8], width: usize, range: Range<usize>, dest: usize) {
    for (i, to) in range.zip(dest..) {
        let v = get_w(payload, width, i);
        set_w(payload, width, to, v);
    }
}

/// The first element in `range` with these bits, which are below 8. It looks at the elements in 8 bytes at a time.
fn find_bits<const W: usize>(payload: &[u8], value: i64, range: Range<usize>) -> Option<usize> {
    let per_word = 64 / W;
    /// A 1 in each element.
    const fn ones(width: usize) -> u64 {
        u64::MAX / ((1 << width) - 1)
    }
    let by_one = |mut range: Range<usize>| range.find(|&i| get::<W>(payload, i) == value);
    let first_word = range.start.next_multiple_of(per_word).min(range.end);
    if let Some(found) = by_one(range.start..first_word) {
        return Some(found);
    }
    let pattern = ones(W).wrapping_mul(value as u64);
    let words = (range.end - first_word) / per_word;
    let start = first_word * W / 8;
    for (ndx, word) in payload[start..start + words * 8].as_chunks::<8>().0.iter().enumerate() {
        // An element of this is 0 if it is the value. The lowest bit of `zeros` is that of the first such element.
        let differences = u64::from_le_bytes(*word) ^ pattern;
        let zeros = differences.wrapping_sub(ones(W)) & !differences & (ones(W) << (W - 1));
        if zeros != 0 {
            return Some(first_word + ndx * per_word + zeros.trailing_zeros() as usize / W);
        }
    }
    by_one(first_word + words * per_word..range.end)
}

/// The first element in `range` with these `N` bytes. The compiler makes vector instructions of the inner loop.
fn find_bytes<const N: usize, T: PartialEq + Copy>(
    payload: &[u8],
    value: [u8; N],
    read: fn([u8; N]) -> T,
    range: Range<usize>,
) -> Option<usize> {
    const AT_A_TIME: usize = 32;
    let value = read(value);
    let elements = payload[range.start * N..range.end * N].as_chunks::<N>().0;
    let (blocks, _) = elements.as_chunks::<AT_A_TIME>();
    let is_in = |block: &&[[u8; N]; AT_A_TIME]| block.iter().fold(false, |found, bytes| found | (read(*bytes) == value));
    let skipped = blocks.iter().take_while(|block| !is_in(block)).count() * AT_A_TIME;
    let found = elements[skipped..].iter().position(|bytes| read(*bytes) == value)?;
    Some(range.start + skipped + found)
}

/// A read-only view of an array's elements.
#[derive(Clone, Copy)]
pub struct Elements<'a> {
    payload: &'a [u8],
    width: usize,
    size: usize,
}

impl<'a> Elements<'a> {
    /// `payload` must hold at least `size` elements of `width` bits; an access
    /// beyond it panics.
    #[inline]
    pub fn new(payload: &'a [u8], width: usize, size: usize) -> Self {
        Elements { payload, width, size }
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.size
    }
    #[inline]
    pub fn get(&self, ndx: usize) -> i64 {
        get_w(self.payload, self.width, ndx)
    }
    #[inline]
    pub fn iter(self) -> impl Iterator<Item = i64> + 'a {
        (0..self.size).map(move |i| self.get(i))
    }

    /// `Array::sum`: wraps on overflow, as the C++ does.
    pub fn sum(&self, range: Range<usize>) -> i64 {
        with_width!(self.width, W => range.fold(0i64, |s, i| s.wrapping_add(get::<W>(self.payload, i))))
    }

    /// The first element in `range` that is `value`. An empty range can start anywhere.
    pub fn find_first(&self, value: i64, range: Range<usize>) -> Option<usize> {
        let (lbound, ubound) = bounds_for_width(self.width);
        if value < lbound || value > ubound || range.is_empty() {
            return None;
        }
        let payload = self.payload;
        match self.width {
            0 => Some(range.start),
            1 => find_bits::<1>(payload, value, range),
            2 => find_bits::<2>(payload, value, range),
            4 => find_bits::<4>(payload, value, range),
            8 => find_bytes(payload, (value as i8).to_le_bytes(), i8::from_le_bytes, range),
            16 => find_bytes(payload, (value as i16).to_le_bytes(), i16::from_le_bytes, range),
            32 => find_bytes(payload, (value as i32).to_le_bytes(), i32::from_le_bytes, range),
            _ => find_bytes(payload, value.to_le_bytes(), i64::from_le_bytes, range),
        }
    }

    /// Calls `visit` with the index and the value of each element in `range` until it returns false. Returns whether it never did.
    #[inline]
    pub fn try_each(&self, mut range: Range<usize>, mut visit: impl FnMut(usize, i64) -> bool) -> bool {
        with_width!(self.width, W => range.all(|i| visit(i, get::<W>(self.payload, i))))
    }

    /// The first element for which `go_up` is false (`lower_bound` /
    /// `upper_bound` in array_direct.hpp). The range shrinks the same way
    /// whatever the comparisons return, so on unsorted data the probe sequence,
    /// and with it the result, matches the C++.
    #[inline]
    pub fn partition_point(&self, go_up: impl Fn(i64) -> bool) -> usize {
        with_width!(self.width, W => {
            let mut size = self.size;
            let mut low = 0;
            while size > 0 {
                let half = size / 2;
                // No branch: the processor cannot predict it.
                low += (size - half) * usize::from(go_up(get::<W>(self.payload, low + half)));
                size = half;
            }
            low
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTHS: [usize; 8] = [0, 1, 2, 4, 8, 16, 32, 64];

    /// Values that sit on the edges of `width`.
    fn samples(width: usize) -> Vec<i64> {
        let (lo, hi) = bounds_for_width(width);
        vec![lo, hi, 0, hi / 2, lo / 2, hi, lo]
    }

    #[test]
    fn known_bytes() {
        let mut p = [0u8; 8];
        for (i, v) in [1, 0, 1, 1].into_iter().enumerate() {
            set_w(&mut p, 1, i, v);
        }
        assert_eq!(p[0], 0b1101);
        let mut p = [0u8; 8];
        set_w(&mut p, 4, 0, 0x3);
        set_w(&mut p, 4, 1, 0xA);
        assert_eq!(p[0], 0xA3);
        let mut p = [0u8; 8];
        set_w(&mut p, 16, 1, -2);
        assert_eq!(p[..4], [0, 0, 0xFE, 0xFF]);
    }

    #[test]
    fn round_trip_keeps_neighbours() {
        for w in WIDTHS {
            let vals = samples(w);
            let mut p = vec![0xFFu8; 64];
            for (i, &v) in vals.iter().enumerate() {
                set_w(&mut p, w, i, v);
            }
            let e = Elements::new(&p, w, vals.len());
            assert_eq!(e.iter().collect::<Vec<_>>(), vals, "width {w}");
        }
    }

    #[test]
    fn locate_agrees_with_get() {
        let p: Vec<u8> = (0..64u32).map(|i| (i * 37 + 11) as u8).collect();
        for w in WIDTHS {
            for i in 0..8 {
                let l = with_width!(w, W => locate::<W>(i));
                assert_eq!(get_w(&p[l.offset..][..l.len], w, l.index), get_w(&p, w, i), "width {w} index {i}");
            }
        }
    }

    #[test]
    fn bit_width_is_the_narrowest_that_fits() {
        for v in [0, 1, 2, 3, 4, 15, 16, 127, 128, -1, -128, -129, 32767, 32768, -32768, -32769]
            .into_iter()
            .chain([i32::MAX as i64, i32::MAX as i64 + 1, i32::MIN as i64, i32::MIN as i64 - 1, i64::MAX, i64::MIN])
        {
            let fits = |w: usize| (bounds_for_width(w).0..=bounds_for_width(w).1).contains(&v);
            assert_eq!(bit_width(v), WIDTHS.into_iter().find(|&w| fits(w)).unwrap(), "value {v}");
        }
    }

    #[test]
    fn widen_in_place_every_pair() {
        for (n, &old) in WIDTHS.iter().enumerate() {
            for &new in &WIDTHS[n..] {
                for shift in [0, 1] {
                    let vals = samples(old);
                    let mut p = vec![0u8; 80];
                    for (i, &v) in vals.iter().enumerate() {
                        set_w(&mut p, old, i, v);
                    }
                    widen(&mut p, old, new, 0..vals.len(), shift);
                    let got: Vec<i64> = (0..vals.len()).map(|i| get_w(&p, new, i + shift)).collect();
                    assert_eq!(got, vals, "{old} -> {new} shift {shift}");
                }
            }
        }
    }

    #[test]
    fn copy_down_closes_a_gap() {
        let mut p = [0u8; 8];
        for i in 0..6 {
            set_w(&mut p, 4, i, i as i64);
        }
        copy_down(&mut p, 4, 3..6, 2);
        assert_eq!((0..5).map(|i| get_w(&p, 4, i)).collect::<Vec<_>>(), [0, 1, 3, 4, 5]);
    }

    #[test]
    fn header_fields() {
        // Capacity 128, HasRefs + context flag, width 16, 0x010203 elements.
        let mut h = Header([0, 0, 16, 0, 0x65, 1, 2, 3]);
        assert_eq!((h.capacity(), h.width(), h.size()), (128, 16, 0x010203));
        assert!(h.has_refs() && h.context_flag() && !h.is_inner_bptree_node() && !h.is_multiply());
        h.set_type_flags(true, false);
        h.set_context_flag(false);
        h.set_size(5);
        assert_eq!(h.0, [0, 0, 16, 0, 0x85, 0, 0, 5]);
        assert_eq!(h.payload_len(5, 16), 16);
        h.clear_width();
        assert_eq!((h.width(), h.payload_len(5, 0)), (0, 0));
    }

    #[test]
    fn find_first_agrees_with_a_simple_search() {
        for width in WIDTHS {
            let (least, greatest) = bounds_for_width(width);
            let len = 200;
            let mut payload = vec![0; (len * width).div_ceil(64) * 8];
            for i in 0..len {
                // Most elements are the least value, and a few are others.
                let value = if i % 71 == 70 { greatest } else if i % 90 == 89 { greatest / 2 } else { least };
                set_w(&mut payload, width, i, value);
            }
            let elements = Elements::new(&payload, width, len);
            for value in [least, greatest, greatest / 2, 1, 0, -1, i64::MAX] {
                for start in (0..len).step_by(3) {
                    for end in [start, start + 1, start + 33, start + 70, len] {
                        let range = start..end.min(len);
                        let expected = range.clone().find(|&i| elements.get(i) == value);
                        assert_eq!(elements.find_first(value, range.clone()), expected, "width {width}, {value} in {range:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn searches_and_aggregates() {
        let mut p = [0u8; 16];
        for (i, v) in [-5i64, -5, 0, 7, 7, 7, 100].into_iter().enumerate() {
            set_w(&mut p, 8, i, v);
        }
        let e = Elements::new(&p, 8, 7);
        assert_eq!(e.partition_point(|v| v < 7), 3);
        assert_eq!(e.partition_point(|v| 7 >= v), 6);
        assert_eq!(e.partition_point(|v| v < -100), 0);
        assert_eq!(e.partition_point(|_| true), 7);
        assert_eq!((e.sum(0..7), e.sum(2..4)), (111, 7));
    }
}
