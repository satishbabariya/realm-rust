//! Port of `realm/util/base64.cpp`: `base64_encode`, `base64_decode` and
//! `base64_decode_to_vector`.
//!
//! The RQL parser decodes `B64"..."` literals with `base64_decode`, and the
//! harness judges that through query stdout (trace `queries_bin`).
//!
//! ABI: `Span<T>` is `{T* data, size_t size}`, passed in two registers. The
//! `std::optional<size_t>` result (16 bytes, trivially copyable) comes back in
//! RAX:RDX. `std::optional<std::vector<char>>` goes through sret as
//! `{begin, end, end_of_storage, engaged}`.
//!
//! Pure except for `base64_decode_to_vector`'s `operator new`/`delete`, so the
//! module is also compiled into `cargo test`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

static ENCODING_CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// `g_base64_chars`: 0-63 are values ('-' and '_' decode like '+' and '/'),
/// 64 is '=', 65 is whitespace and 66 is invalid.
#[rustfmt::skip]
static BASE64_CHARS: [u8; 256] = [
    66, 66, 66, 66, 66, 66, 66, 66, 66, 65, 65, 66, 66, 66, 66, 66,
    66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66,
    65, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 62, 66, 62, 66, 63,
    52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 66, 66, 66, 64, 66, 66,
    66,  0,  1,  2,  3,  4,  5,  6,  7,  8,  9, 10, 11, 12, 13, 14,
    15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 66, 66, 66, 66, 63,
    66, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40,
    41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 66, 66, 66, 66, 66,
    66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66,
    66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66,
    66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66,
    66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66,
    66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66,
    66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66,
    66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66,
    66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66, 66,
];

const EQUALS: u32 = 64;
const WHITESPACE: u32 = 65;
const INVALID: u32 = 66;

/// `std::optional<size_t>`
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct OptionalSize {
    pub value: usize,
    pub engaged: bool,
}

/// Writes the encoded form of `input`, which has `base64_encoded_size` characters, and
/// returns that size.
pub(crate) fn encode(input: &[u8], out: &mut [u8]) -> usize {
    let size = 4 * input.len().div_ceil(3);
    for (chunk, out) in input.chunks(3).zip(out[..size].chunks_exact_mut(4)) {
        let octet = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let triple = (octet(0) << 16) | (octet(1) << 8) | octet(2);
        for (i, c) in out.iter_mut().enumerate() {
            // Characters that stand for no input are padding.
            *c = if i <= chunk.len() { ENCODING_CHARS[(triple >> (18 - 6 * i)) as usize & 0x3f] } else { b'=' };
        }
    }
    size
}

/// Writes the bytes that `input` stands for, and returns how many, or `None` if it is
/// not valid.
///
/// A '=' after complete groups counts as two zero bytes, so the count can be one more
/// than `base64_decoded_size` (for "=" or "Zm9v="). C++ then writes that zero after the
/// end of its buffer; here it is left out.
pub(crate) fn decode(input: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut written = 0;
    let mut put = |bytes: &[u8]| {
        for &b in bytes {
            if let Some(o) = out.get_mut(written) {
                *o = b;
            }
            written += 1;
        }
    };
    let mut num_trailing_equals = 0;
    let mut buffer: u32 = 0;
    let mut buffer_size = 0;
    for &c in input {
        let x = u32::from(BASE64_CHARS[usize::from(c)]);
        match x {
            EQUALS => {
                num_trailing_equals += 1;
                continue;
            }
            WHITESPACE => continue,
            INVALID => return None,
            _ => {}
        }
        if num_trailing_equals > 0 {
            return None; // data after the end-padding
        }
        buffer = (buffer << 6) | x;
        buffer_size += 1;
        if buffer_size == 4 {
            put(&buffer.to_be_bytes()[1..]);
            buffer = 0;
            buffer_size = 0;
        }
    }
    // no padding
    let extra = input.len() % 4;
    if num_trailing_equals == 0 && extra > 1 {
        num_trailing_equals = 4 - extra;
    }
    // trailing bytes
    match num_trailing_equals {
        0 if buffer_size != 0 => return None, // input was not sufficiently padded
        0 => {}
        1 => put(&[(buffer >> 10) as u8, (buffer >> 2) as u8]),
        2 => put(&[(buffer >> 4) as u8]),
        _ => return None,
    }
    Some(written)
}

/// The bytes of a `Span<const char>`.
///
/// # Safety
/// `data` must be readable for `size` bytes, and not modified, during `'a`. It may be
/// null if `size` is 0.
unsafe fn span<'a>(data: *const u8, size: usize) -> &'a [u8] {
    // SAFETY: the pointer is not null; the rest is the caller's guarantee.
    if data.is_null() { &[] } else { unsafe { core::slice::from_raw_parts(data, size) } }
}

/// The bytes of a `Span<char>`.
///
/// # Safety
/// As for [`span`], but `data` must be writable and only used through the result.
unsafe fn span_mut<'a>(data: *mut u8, size: usize) -> &'a mut [u8] {
    // SAFETY: as in `span`.
    if data.is_null() { &mut [] } else { unsafe { core::slice::from_raw_parts_mut(data, size) } }
}

/// `size_t util::base64_encode(Span<const char> in_buffer, Span<char> out_buffer) noexcept`
///
/// # Safety
/// The spans must be valid and must not overlap. The second must have room for
/// `base64_encoded_size(in_len)` characters.
#[export_name = "_ZN5realm4util13base64_encodeENS0_4SpanIKcLm18446744073709551615EEENS1_IcLm18446744073709551615EEE"]
pub unsafe extern "C" fn base64_encode(in_ptr: *const u8, in_len: usize, out_ptr: *mut u8, out_len: usize) -> usize {
    // SAFETY: same contract.
    unsafe { encode(span(in_ptr, in_len), span_mut(out_ptr, out_len)) }
}

/// `std::optional<size_t> util::base64_decode(Span<const char> input, Span<char> out_buffer) noexcept`
///
/// # Safety
/// The spans must be valid and must not overlap.
#[export_name = "_ZN5realm4util13base64_decodeENS0_4SpanIKcLm18446744073709551615EEENS1_IcLm18446744073709551615EEE"]
pub unsafe extern "C" fn base64_decode(
    in_ptr: *const u8,
    in_len: usize,
    out_ptr: *mut u8,
    out_len: usize,
) -> OptionalSize {
    // SAFETY: same contract.
    match unsafe { decode(span(in_ptr, in_len), span_mut(out_ptr, out_len)) } {
        Some(value) => OptionalSize { value, engaged: true },
        None => OptionalSize { value: 0, engaged: false },
    }
}

#[cfg(not(test))]
pub use to_vector::base64_decode_to_vector;

#[cfg(not(test))]
mod to_vector {
    use super::{decode, span, span_mut};
    use crate::abi::layout as L;
    use crate::cxx::{operator_delete, operator_new};

    /// `std::optional<std::vector<char>>`
    #[repr(C)]
    pub struct OptionalVector {
        begin: *mut u8,
        end: *mut u8,
        end_of_storage: *mut u8,
        engaged: bool,
    }
    const _: () = assert!(size_of::<OptionalVector>() == L::OptionalVectorChar_SIZE);
    const _: () = assert!(core::mem::offset_of!(OptionalVector, engaged) == L::OptionalVectorChar_engaged);
    const _: () = assert!(L::VectorChar_begin_end_cap);

    /// An array of zeros from `operator new`.
    fn zeroed(size: usize) -> *mut u8 {
        // SAFETY: the array has `size` bytes.
        unsafe {
            let p = operator_new(size);
            p.write_bytes(0, size);
            p
        }
    }

    /// `std::optional<std::vector<char>> util::base64_decode_to_vector(Span<const char> encoded)` (sret).
    /// `std::vector<char> decoded(max_size)` allocates `max_size` zeroed bytes
    /// (nothing for 0). A failed decode frees them. `resize` to a smaller size
    /// moves only `end`; to a larger one (see [`decode`]) it moves to a new array.
    ///
    /// # Safety
    /// The span must be valid, and `out` writable.
    #[export_name = "_ZN5realm4util23base64_decode_to_vectorENS0_4SpanIKcLm18446744073709551615EEE"]
    pub unsafe extern "C" fn base64_decode_to_vector(
        out: *mut OptionalVector,
        in_ptr: *const u8,
        in_len: usize,
    ) -> *mut OptionalVector {
        let mut capacity = (in_len * 3).div_ceil(4); // base64_decoded_size
        let mut begin = if capacity == 0 { core::ptr::null_mut() } else { zeroed(capacity) };
        // SAFETY: the arrays have the sizes that they are used with here. If nothing was
        // decoded, only the flag of the optional is set, as in C++.
        unsafe {
            match decode(span(in_ptr, in_len), span_mut(begin, capacity)) {
                Some(size) => {
                    if size > capacity {
                        let new = zeroed(2 * capacity);
                        new.copy_from_nonoverlapping(begin, capacity);
                        operator_delete(begin, capacity);
                        begin = new;
                        capacity *= 2;
                    }
                    out.write(OptionalVector {
                        begin,
                        end: begin.wrapping_add(size),
                        end_of_storage: begin.wrapping_add(capacity),
                        engaged: true,
                    });
                }
                None => {
                    if !begin.is_null() {
                        operator_delete(begin, capacity);
                    }
                    (*out).engaged = false;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(s: &[u8]) -> Vec<u8> {
        let mut out = vec![0; 4 * s.len().div_ceil(3)];
        assert_eq!(encode(s, &mut out), out.len());
        out
    }
    fn dec(s: &[u8]) -> Option<Vec<u8>> {
        let mut out = vec![0; (s.len() * 3).div_ceil(4)];
        let n = decode(s, &mut out)?;
        out.resize(n, 0);
        Some(out)
    }

    #[test]
    fn roundtrip() {
        assert_eq!(enc(b"f"), b"Zg==");
        assert_eq!(enc(b"fo"), b"Zm8=");
        assert_eq!(enc(b"foo"), b"Zm9v");
        assert_eq!(dec(b"Zm9v").unwrap(), b"foo");
        assert_eq!(dec(b"Zm8").unwrap(), b"fo"); // unpadded
        assert_eq!(dec(b"Zm 8=").unwrap(), b"fo"); // whitespace
        assert_eq!(dec(b"Z-_v").unwrap(), dec(b"Z+/v").unwrap()); // url-safe
        assert!(dec(b"Zm=8").is_none()); // data after padding
        assert!(dec(b"Zm9v!").is_none());
        assert_eq!(dec(b"Zm9v=").unwrap(), b"foo\0\0"); // as in C++
        assert_eq!(dec(b"=").unwrap(), b"\0\0");
        assert_eq!(dec(b"").unwrap(), b"");
    }
}
