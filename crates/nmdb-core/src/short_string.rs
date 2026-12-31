//! The element format of `ArrayStringShort`: fixed-width blocks of bytes.
//!
//! A block of `w` bytes holds the string, zero padding, and a last byte with the
//! number of padding zeros. A last byte equal to `w` marks a null.
//!
//! Everything here is safe code over slices, so it can be tested on its own.

/// Round up to the nearest block width: 0, 1, 2, 4, 8, 16, 32, 64.
pub fn block_width(size: usize) -> usize {
    if size == 0 {
        0
    } else {
        size.next_power_of_two()
    }
}

/// The string in `block`, or `None` for a null. `block` must not be empty.
pub fn decode(block: &[u8]) -> Option<&[u8]> {
    let last = block.len() - 1;
    let size = last.checked_sub(usize::from(block[last]))?;
    Some(&block[..size])
}

/// Write `value` to `block`, which must be longer than the value.
pub fn encode(block: &mut [u8], value: Option<&[u8]>) {
    let last = block.len() - 1;
    let bytes = value.unwrap_or_default();
    block[..bytes.len()].copy_from_slice(bytes);
    block[bytes.len()..last].fill(0);
    let marker = if value.is_some() { last - bytes.len() } else { block.len() };
    block[last] = marker as u8;
}

/// Widen the `data.len() / new_width` blocks at the start of `data` from
/// `old_width` to `new_width` bytes, in place. Blocks of width 0 are nulls.
pub fn widen(data: &mut [u8], old_width: usize, new_width: usize) {
    debug_assert!(old_width < new_width && data.len().is_multiple_of(new_width));
    if old_width == 0 {
        for block in data.chunks_exact_mut(new_width) {
            encode(block, None);
        }
        return;
    }
    // Back to front, so no block is overwritten before it has moved.
    let text = old_width - 1;
    for i in (0..data.len() / new_width).rev() {
        let (old, new) = (i * old_width, i * new_width);
        let marker = data[old + text] as usize + (new_width - old_width);
        data.copy_within(old..old + text, new);
        data[new + text..new + new_width - 1].fill(0);
        data[new + new_width - 1] = marker as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths() {
        let got: Vec<_> = [0, 1, 2, 3, 4, 5, 8, 9, 16, 17, 33, 64].map(block_width).into();
        assert_eq!(got, [0, 1, 2, 4, 4, 8, 8, 16, 16, 32, 64, 64]);
    }

    #[test]
    fn bytes_on_disk() {
        let mut block = [0xAA; 4];
        encode(&mut block, Some(b"ab"));
        assert_eq!(block, [b'a', b'b', 0, 1]);
        encode(&mut block, Some(b"abc"));
        assert_eq!(block, [b'a', b'b', b'c', 0]);
        encode(&mut block, Some(b""));
        assert_eq!(block, [0, 0, 0, 3]);
        encode(&mut block, None);
        assert_eq!(block, [0, 0, 0, 4]);
    }

    #[test]
    fn widening_gives_the_same_bytes_as_encoding_at_the_new_width() {
        let widths = [0usize, 1, 2, 4, 8, 16, 32, 64];
        for (n, &old) in widths.iter().enumerate() {
            for &new in &widths[n + 1..] {
                let mut values: Vec<Option<Vec<u8>>> = vec![None];
                values.extend((0..old).map(|len| Some((0..len).map(|b| b as u8 + 1).collect())));
                values.push(None);
                let encoded = |width: usize| {
                    let mut data = vec![0u8; values.len() * width];
                    for (block, v) in data.chunks_exact_mut(width.max(1)).zip(&values) {
                        encode(block, v.as_deref());
                    }
                    data
                };
                let mut data = encoded(old);
                data.resize(values.len() * new, 0xAA);
                widen(&mut data, old, new);
                assert_eq!(data, encoded(new), "{old} -> {new}");
                let decoded: Vec<_> = data.chunks_exact(new).map(decode).collect();
                assert_eq!(decoded, values.iter().map(|v| v.as_deref()).collect::<Vec<_>>());
            }
        }
    }
}
