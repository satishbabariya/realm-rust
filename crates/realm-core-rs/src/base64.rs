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
const NONE: OptionalSize = OptionalSize { value: 0, engaged: false };

/// `size_t util::base64_encode(Span<const char> in_buffer, Span<char> out_buffer) noexcept`
#[export_name = "_ZN5realm4util13base64_encodeENS0_4SpanIKcLm18446744073709551615EEENS1_IcLm18446744073709551615EEE"]
pub unsafe extern "C" fn base64_encode(in_ptr: *const u8, in_len: usize, out_ptr: *mut u8, _out_len: usize) -> usize {
    let encoded_size = 4 * ((in_len + 2) / 3);
    let (mut i, mut j) = (0usize, 0usize);
    while i < in_len {
        let mut next = || {
            if i < in_len {
                let v = *in_ptr.add(i) as u32;
                i += 1;
                v
            } else {
                0
            }
        };
        let octet_a = next();
        let octet_b = next();
        let octet_c = next();
        let triple = (octet_a << 0x10) + (octet_b << 0x08) + octet_c;
        for shift in [18u32, 12, 6, 0] {
            *out_ptr.add(j) = ENCODING_CHARS[((triple >> shift) & 0x3F) as usize];
            j += 1;
        }
    }
    // The last zero, one or two characters must be set to '='.
    match in_len % 3 {
        1 => {
            *out_ptr.add(encoded_size - 1) = b'=';
            *out_ptr.add(encoded_size - 2) = b'=';
        }
        2 => *out_ptr.add(encoded_size - 1) = b'=',
        _ => {}
    }
    encoded_size
}

/// `std::optional<size_t> util::base64_decode(Span<const char> input, Span<char> out_buffer) noexcept`
#[export_name = "_ZN5realm4util13base64_decodeENS0_4SpanIKcLm18446744073709551615EEENS1_IcLm18446744073709551615EEE"]
pub unsafe extern "C" fn base64_decode(in_ptr: *const u8, in_len: usize, out_ptr: *mut u8, _out_len: usize) -> OptionalSize {
    let p = in_ptr;
    let mut o = out_ptr;
    let mut bytes_written: usize = 0;
    let mut num_trailing_equals: usize = 0;
    let mut buffer: u32 = 0;
    let mut buffer_size: usize = 0;
    for i in 0..in_len {
        let x = BASE64_CHARS[*p.add(i) as usize] as u32;
        match x {
            EQUALS => {
                num_trailing_equals += 1;
                continue;
            }
            WHITESPACE => continue,
            INVALID => return NONE,
            _ => {}
        }
        if num_trailing_equals > 0 {
            return NONE; // data after the end-padding
        }
        buffer = (buffer << 6) | x;
        buffer_size += 1;
        if buffer_size == 4 {
            *o = ((buffer >> 16) & 0xff) as u8;
            *o.add(1) = ((buffer >> 8) & 0xff) as u8;
            *o.add(2) = (buffer & 0xff) as u8;
            o = o.add(3);
            buffer = 0;
            buffer_size = 0;
            bytes_written += 3;
        }
    }
    // no padding
    let extra = in_len % 4;
    if num_trailing_equals == 0 && extra > 1 {
        num_trailing_equals = 4 - extra;
    }
    // trailing bytes
    if num_trailing_equals == 0 {
        if buffer_size != 0 {
            return NONE; // input was not sufficiently padded
        }
    } else if num_trailing_equals == 1 {
        *o = ((buffer >> 10) & 0xff) as u8;
        *o.add(1) = ((buffer >> 2) & 0xff) as u8;
        bytes_written += 2;
    } else if num_trailing_equals == 2 {
        *o = ((buffer >> 4) & 0xff) as u8;
        bytes_written += 1;
    } else {
        return NONE;
    }
    OptionalSize { value: bytes_written, engaged: true }
}

#[cfg(not(test))]
use crate::abi::layout as L;
#[cfg(not(test))]
const _: () = assert!(L::OptionalVectorChar_SIZE == 32 && L::VectorChar_begin_end_cap);

#[cfg(not(test))]
extern "C" {
    #[link_name = "_Znwm"]
    fn operator_new(size: usize) -> *mut u8;
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, size: usize);
}

/// `std::optional<std::vector<char>> util::base64_decode_to_vector(Span<const char> encoded)` (sret).
/// `std::vector<char> decoded(max_size)` allocates `max_size` zeroed bytes
/// (nothing for 0). A failed decode frees them. `resize` to a smaller size
/// moves only `end`.
#[cfg(not(test))]
#[export_name = "_ZN5realm4util23base64_decode_to_vectorENS0_4SpanIKcLm18446744073709551615EEE"]
pub unsafe extern "C" fn base64_decode_to_vector(out: *mut u8, in_ptr: *const u8, in_len: usize) -> *mut u8 {
    let max_size = (in_len * 3 + 3) / 4; // base64_decoded_size
    let begin: *mut u8 = if max_size == 0 {
        core::ptr::null_mut()
    } else {
        let p = operator_new(max_size);
        core::ptr::write_bytes(p, 0, max_size);
        p
    };
    let r = base64_decode(in_ptr, in_len, begin, max_size);
    let words = out as *mut *mut u8;
    if !r.engaged {
        if !begin.is_null() {
            operator_delete(begin, max_size);
        }
        *out.add(L::OptionalVectorChar_engaged) = 0;
        return out;
    }
    *words = begin;
    *words.add(1) = begin.wrapping_add(r.value);
    *words.add(2) = begin.wrapping_add(max_size);
    *out.add(L::OptionalVectorChar_engaged) = 1;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(s: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 4 * ((s.len() + 2) / 3)];
        let n = unsafe { base64_encode(s.as_ptr(), s.len(), out.as_mut_ptr(), out.len()) };
        out.truncate(n);
        out
    }
    fn dec(s: &[u8]) -> Option<Vec<u8>> {
        let mut out = vec![0u8; (s.len() * 3 + 3) / 4];
        let r = unsafe { base64_decode(s.as_ptr(), s.len(), out.as_mut_ptr(), out.len()) };
        r.engaged.then(|| {
            out.truncate(r.value);
            out
        })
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
    }
}
