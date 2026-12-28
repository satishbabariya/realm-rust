//! Port of `realm/string_data.cpp`: `StringData::matchlike` / `matchlike_ins`
//! (the LIKE wildcard matcher used by queries) and the string hash functions.
//!
//! Format relevance: none in this version. `murmur2_or_cityhash` (CityHash64 on
//! 64-bit targets) feeds `Mixed::hash()`, `StringData::hash()` and
//! `ObjectId::hash()`, but those are only used by in-memory hash containers.
//! v14 dictionaries keep their keys in sorted B+ trees (`Dictionary::find_impl`
//! uses `std::lower_bound`), not under hash-derived ObjKeys. No trace reaches
//! the hashes, so they were cross-checked directly against the oracle object
//! (JOURNAL). LIKE matching affects only query results, which the harness
//! judges through the `query` verb's stdout.
//!
//! The module needs no C++, so unit tests build it.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

#[cfg(not(test))]
use crate::libstdcxx::LocalVec;
pub use crate::types::StringData;

#[cfg(test)]
type LocalVec<T> = Vec<T>;

impl StringData {
    /// The string's bytes, or `None` for null. Their order is that of
    /// `operator<(StringData, StringData)`: null first, then `memcmp`, then the
    /// shorter one.
    ///
    /// # Safety
    /// `data` must be null or readable for `size` bytes, and not modified, during
    /// `'a`.
    #[inline]
    pub unsafe fn as_bytes<'a>(self) -> Option<&'a [u8]> {
        // SAFETY: the pointer is not null; the rest is the caller's guarantee.
        (!self.is_null()).then(|| unsafe { core::slice::from_raw_parts(self.data, self.size) })
    }

    /// `operator==(StringData, StringData)`: null is not equal to "".
    ///
    /// # Safety
    /// As for [`as_bytes`](Self::as_bytes), for both strings.
    pub unsafe fn eq(self, other: StringData) -> bool {
        // SAFETY: same contract.
        unsafe { self.as_bytes() == other.as_bytes() }
    }
}

/// `matchlike<has_alternate_pattern>` from the anonymous namespace: `*` matches any
/// bytes and `?` one character. `alternate` is the pattern in the other case.
pub(crate) fn like(text: &[u8], pattern: &[u8], alternate: Option<&[u8]>) -> bool {
    // Where to go on after a mismatch: the text and the pattern after each `*`.
    let mut textpos = LocalVec::new();
    let mut patternpos = LocalVec::new();
    let mut p1 = 0; // position in text (haystack)
    let mut p2 = 0; // position in pattern (needle)
    loop {
        match (text.get(p1), pattern.get(p2)) {
            (None, None) => return true,
            (None, Some(b'*')) if p2 == pattern.len() - 1 => return true,
            (Some(_), Some(b'*')) => {
                textpos.push(p1);
                p2 += 1;
                patternpos.push(p2);
                continue;
            }
            (Some(&c), Some(b'?')) => {
                // utf-8 encoded characters may take up multiple bytes
                p1 += 1;
                if c & 0x80 != 0 {
                    p1 += text[p1..].iter().take_while(|&&b| b & 0xc0 == 0x80).count();
                }
                p2 += 1;
                continue;
            }
            (Some(c), Some(p)) if c == p || alternate.is_some_and(|alt| alt.get(p2) == Some(c)) => {
                p1 += 1;
                p2 += 1;
                continue;
            }
            _ => {}
        }

        // No match: let the last `*` take one more byte.
        if p1 == text.len() {
            textpos.pop();
            patternpos.pop();
        }
        let (Some(t), Some(&p)) = (textpos.last_mut(), patternpos.last()) else {
            return false;
        };
        *t += 1;
        p1 = *t;
        p2 = p;
    }
}

/// `bool StringData::matchlike(const StringData& text, const StringData& pattern) noexcept`
///
/// # Safety
/// The strings must be readable.
#[export_name = "_ZN5realm10StringData9matchlikeERKS0_S2_"]
pub unsafe extern "C" fn matchlike(text: &StringData, pattern: &StringData) -> bool {
    // SAFETY: same contract.
    let (text, pattern) = unsafe { (text.as_bytes(), pattern.as_bytes()) };
    like(text.unwrap_or_default(), pattern.unwrap_or_default(), None)
}

/// `bool StringData::matchlike_ins(const StringData& text, const StringData& pattern_upper,
///                                 const StringData& pattern_lower) noexcept`
///
/// # Safety
/// The strings must be readable.
#[export_name = "_ZN5realm10StringData13matchlike_insERKS0_S2_S2_"]
pub unsafe extern "C" fn matchlike_ins(
    text: &StringData,
    pattern_upper: &StringData,
    pattern_lower: &StringData,
) -> bool {
    // SAFETY: same contract.
    let (text, upper, lower) = unsafe { (text.as_bytes(), pattern_upper.as_bytes(), pattern_lower.as_bytes()) };
    like(text.unwrap_or_default(), upper.unwrap_or_default(), Some(lower.unwrap_or_default()))
}

// --- hashes ---------------------------------------------------------------------

/// The native integer at `i`.
#[inline(always)]
fn load4(data: &[u8], i: usize) -> u32 {
    let mut bytes = [0; 4];
    bytes.copy_from_slice(&data[i..i + 4]);
    u32::from_ne_bytes(bytes)
}

/// The native integer at `i`.
#[inline(always)]
fn load8(data: &[u8], i: usize) -> u64 {
    let mut bytes = [0; 8];
    bytes.copy_from_slice(&data[i..i + 8]);
    u64::from_ne_bytes(bytes)
}

/// `size_t realm::murmur2_or_cityhash(const unsigned char* data, size_t len) noexcept`
/// — `Murmur2OrCityHash<sizeof(void*)>`, i.e. CityHash64 on 64-bit targets.
///
/// # Safety
/// `data` must be readable for `len` bytes. It may be null if `len` is 0.
#[export_name = "_ZN5realm19murmur2_or_cityhashEPKhm"]
pub unsafe extern "C" fn murmur2_or_cityhash(data: *const u8, len: usize) -> usize {
    // SAFETY: same contract.
    hash_bytes(unsafe { StringData { data, size: len }.as_bytes() }.unwrap_or_default())
}

/// `uint_least32_t realm::murmur2_32(const unsigned char* data, size_t len) noexcept`.
///
/// # Safety
/// As for [`murmur2_or_cityhash`].
#[export_name = "_ZN5realm10murmur2_32EPKhm"]
pub unsafe extern "C" fn murmur2_32(data: *const u8, len: usize) -> u32 {
    // SAFETY: same contract.
    murmur(unsafe { StringData { data, size: len }.as_bytes() }.unwrap_or_default())
}

/// `uint_least64_t realm::cityhash_64(const unsigned char* data, size_t len) noexcept`.
///
/// # Safety
/// As for [`murmur2_or_cityhash`].
#[export_name = "_ZN5realm11cityhash_64EPKhm"]
pub unsafe extern "C" fn cityhash_64(data: *const u8, len: usize) -> u64 {
    // SAFETY: same contract.
    cityhash(unsafe { StringData { data, size: len }.as_bytes() }.unwrap_or_default())
}

/// `murmur2_or_cityhash` of `data`.
pub(crate) fn hash_bytes(data: &[u8]) -> usize {
    if cfg!(target_pointer_width = "64") {
        cityhash(data) as usize
    } else {
        murmur(data) as usize
    }
}

/// MurmurHash2, as libc++ implements it.
fn murmur(data: &[u8]) -> u32 {
    const M: u32 = 0x5bd1e995;
    const R: u32 = 24;
    let mut h = data.len() as u32;

    let words = data.chunks_exact(4);
    let rest = words.remainder();
    for word in words {
        let mut k = load4(word, 0).wrapping_mul(M);
        k ^= k >> R;
        h = h.wrapping_mul(M) ^ k.wrapping_mul(M);
    }
    if !rest.is_empty() {
        for (i, &b) in rest.iter().enumerate() {
            h ^= u32::from(b) << (8 * i);
        }
        h = h.wrapping_mul(M);
    }
    h ^= h >> 13;
    h = h.wrapping_mul(M);
    h ^ (h >> 15)
}

const K0: u64 = 0xc3a5c85c97cb3127;
const K1: u64 = 0xb492b66fbe98f273;
const K2: u64 = 0x9ae16a3b2f90404f;
const K3: u64 = 0xc949d7c7509e6557;

#[inline(always)]
fn shift_mix(val: u64) -> u64 {
    val ^ (val >> 47)
}

#[inline(always)]
fn hash_len_16(u: u64, v: u64) -> u64 {
    const MUL: u64 = 0x9ddfea08eb382d69;
    let mut a = (u ^ v).wrapping_mul(MUL);
    a ^= a >> 47;
    let mut b = (v ^ a).wrapping_mul(MUL);
    b ^= b >> 47;
    b.wrapping_mul(MUL)
}

#[inline(always)]
fn weak_hash_raw(w: u64, x: u64, y: u64, z: u64, mut a: u64, mut b: u64) -> (u64, u64) {
    a = a.wrapping_add(w);
    b = b.wrapping_add(a).wrapping_add(z).rotate_right(21);
    let c = a;
    a = a.wrapping_add(x);
    a = a.wrapping_add(y);
    b = b.wrapping_add(a.rotate_right(44));
    (a.wrapping_add(z), b.wrapping_add(c))
}

/// Hashes the 32 bytes at `i`.
#[inline(always)]
fn weak_hash_len_32_with_seeds(data: &[u8], i: usize, a: u64, b: u64) -> (u64, u64) {
    weak_hash_raw(load8(data, i), load8(data, i + 8), load8(data, i + 16), load8(data, i + 24), a, b)
}

fn hash_len_0_to_16(data: &[u8]) -> u64 {
    let len = data.len();
    if len > 8 {
        let a = load8(data, 0);
        let b = load8(data, len - 8);
        return hash_len_16(a, b.wrapping_add(len as u64).rotate_right(len as u32)) ^ b;
    }
    if len >= 4 {
        let a = load4(data, 0);
        let b = load4(data, len - 4);
        // `a << 3` is evaluated in uint_least32_t and truncates before widening.
        return hash_len_16((len as u64).wrapping_add(u64::from(a << 3)), u64::from(b));
    }
    if len > 0 {
        let [a, b, c] = [data[0], data[len >> 1], data[len - 1]].map(u32::from);
        let y = a.wrapping_add(b << 8);
        let z = (len as u32).wrapping_add(c << 2);
        return shift_mix(u64::from(y).wrapping_mul(K2) ^ u64::from(z).wrapping_mul(K3)).wrapping_mul(K2);
    }
    K2
}

fn hash_len_17_to_32(data: &[u8]) -> u64 {
    let len = data.len();
    let a = load8(data, 0).wrapping_mul(K1);
    let b = load8(data, 8);
    let c = load8(data, len - 8).wrapping_mul(K2);
    let d = load8(data, len - 16).wrapping_mul(K0);
    hash_len_16(
        a.wrapping_sub(b).rotate_right(43).wrapping_add(c.rotate_right(30)).wrapping_add(d),
        a.wrapping_add((b ^ K3).rotate_right(20)).wrapping_sub(c).wrapping_add(len as u64),
    )
}

fn hash_len_33_to_64(data: &[u8]) -> u64 {
    let len = data.len();
    let l = len as u64;
    let mut z = load8(data, 24);
    let mut a = load8(data, 0).wrapping_add(l.wrapping_add(load8(data, len - 16)).wrapping_mul(K0));
    let mut b = a.wrapping_add(z).rotate_right(52);
    let mut c = a.rotate_right(37);
    a = a.wrapping_add(load8(data, 8));
    c = c.wrapping_add(a.rotate_right(7));
    a = a.wrapping_add(load8(data, 16));
    let vf = a.wrapping_add(z);
    let vs = b.wrapping_add(a.rotate_right(31)).wrapping_add(c);
    a = load8(data, 16).wrapping_add(load8(data, len - 32));
    z = z.wrapping_add(load8(data, len - 8));
    b = a.wrapping_add(z).rotate_right(52);
    c = a.rotate_right(37);
    a = a.wrapping_add(load8(data, len - 24));
    c = c.wrapping_add(a.rotate_right(7));
    a = a.wrapping_add(load8(data, len - 16));
    let wf = a.wrapping_add(z);
    let ws = b.wrapping_add(a.rotate_right(31)).wrapping_add(c);
    let r = shift_mix(
        vf.wrapping_add(ws)
            .wrapping_mul(K2)
            .wrapping_add(wf.wrapping_add(vs).wrapping_mul(K0)),
    );
    shift_mix(r.wrapping_mul(K0).wrapping_add(vs)).wrapping_mul(K2)
}

/// CityHash64, as libc++ implements it.
fn cityhash(mut data: &[u8]) -> u64 {
    let len = data.len();
    match len {
        0..=16 => return hash_len_0_to_16(data),
        17..=32 => return hash_len_17_to_32(data),
        33..=64 => return hash_len_33_to_64(data),
        _ => {}
    }
    let l = len as u64;
    let mut x = load8(data, len - 40);
    let mut y = load8(data, len - 16).wrapping_add(load8(data, len - 56));
    let mut z = hash_len_16(load8(data, len - 48).wrapping_add(l), load8(data, len - 24));
    let mut v = weak_hash_len_32_with_seeds(data, len - 64, l, z);
    let mut w = weak_hash_len_32_with_seeds(data, len - 32, y.wrapping_add(K1), x);
    x = x.wrapping_mul(K1).wrapping_add(load8(data, 0));

    // 64-byte chunks, except that the last 1 to 64 bytes are hashed above.
    while data.len() > 64 {
        x = x.wrapping_add(y).wrapping_add(v.0).wrapping_add(load8(data, 8)).rotate_right(37)
        .wrapping_mul(K1);
        y = y.wrapping_add(v.1).wrapping_add(load8(data, 48)).rotate_right(42).wrapping_mul(K1);
        x ^= w.1;
        y = y.wrapping_add(v.0.wrapping_add(load8(data, 40)));
        z = z.wrapping_add(w.0).rotate_right(33).wrapping_mul(K1);
        v = weak_hash_len_32_with_seeds(data, 0, v.1.wrapping_mul(K1), x.wrapping_add(w.0));
        w = weak_hash_len_32_with_seeds(
            data,
            32,
            z.wrapping_add(w.1),
            y.wrapping_add(load8(data, 16)),
        );
        core::mem::swap(&mut z, &mut x);
        data = &data[64..];
    }
    hash_len_16(
        hash_len_16(v.0, w.0)
            .wrapping_add(shift_mix(y).wrapping_mul(K1))
            .wrapping_add(z),
        hash_len_16(v.1, w.1).wrapping_add(x),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn like(t: &str, p: &str) -> bool {
        super::like(t.as_bytes(), p.as_bytes(), None)
    }

    #[test]
    fn matchlike_basics() {
        assert!(like("", ""));
        assert!(like("", "*"));
        assert!(!like("", "?"));
        assert!(like("abc", "a*"));
        assert!(like("abc", "*c"));
        assert!(like("abc", "a?c"));
        assert!(!like("abc", "a?d"));
        assert!(like("abcabc", "*b*c"));
        assert!(like("aé", "a?"));
        assert!(!like("aé", "a??"));
        assert!(!like("abc", "ab"));
    }

    #[test]
    fn matchlike_ins_uses_alternate() {
        assert!(super::like(b"aBc", b"ABC", Some(b"abc")));
        assert!(!super::like(b"aBd", b"ABC", Some(b"abc")));
    }

    #[test]
    fn cityhash_known_lengths_differ() {
        // Exercise every length class; values are checked against C++ by diff-test.
        let buf: Vec<u8> = (0..200u32).map(|i| (i * 7 + 3) as u8).collect();
        let mut seen = std::collections::HashSet::new();
        for len in [0usize, 1, 3, 4, 8, 9, 16, 17, 32, 33, 64, 65, 128, 200] {
            assert!(seen.insert(cityhash(&buf[..len])));
        }
        assert_eq!(cityhash(&[]), K2);
    }
}
