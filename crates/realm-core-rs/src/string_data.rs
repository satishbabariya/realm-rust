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
//! Only `operator new` / `delete` are referenced (the matcher's two
//! `std::vector<size_t>`); under `cargo test` they fall back to `malloc`.

/// `realm::StringData` as passed by const reference: `{const char* m_data; size_t m_size}`.
#[repr(C)]
pub struct StringData {
    pub data: *const u8,
    pub size: usize,
}

impl StringData {
    #[inline(always)]
    unsafe fn at(&self, i: usize) -> u8 {
        *self.data.add(i)
    }
}

#[cfg(not(test))]
unsafe fn op_new(n: usize) -> *mut usize {
    crate::cxx::operator_new(n).cast()
}
#[cfg(not(test))]
unsafe fn op_delete(p: *mut usize, n: usize) {
    crate::cxx::operator_delete(p.cast(), n)
}
#[cfg(test)]
unsafe fn op_new(n: usize) -> *mut usize {
    extern "C" {
        fn malloc(n: usize) -> *mut u8;
    }
    malloc(n).cast()
}
#[cfg(test)]
unsafe fn op_delete(p: *mut usize, _: usize) {
    extern "C" {
        fn free(p: *mut u8);
    }
    free(p.cast())
}

/// `std::vector<size_t>` as libstdc++ grows it: `push_back` on a full vector
/// allocates `size + max(size, 1)` slots, copies, then frees the old block;
/// `pop_back` keeps the block; the destructor frees it.
struct PosVec {
    begin: *mut usize,
    end: *mut usize,
    cap: *mut usize,
}
impl PosVec {
    const fn new() -> Self {
        PosVec { begin: core::ptr::null_mut(), end: core::ptr::null_mut(), cap: core::ptr::null_mut() }
    }
    fn len(&self) -> usize {
        (self.end as usize - self.begin as usize) / 8
    }
    fn is_empty(&self) -> bool {
        self.begin == self.end
    }
    unsafe fn push(&mut self, v: usize) {
        if self.end != self.cap {
            *self.end = v;
            self.end = self.end.add(1);
            return;
        }
        let size = self.len();
        let len = size + size.max(1);
        let nb = op_new(len * 8);
        *nb.add(size) = v;
        if size > 0 {
            core::ptr::copy_nonoverlapping(self.begin, nb, size);
        }
        if !self.begin.is_null() {
            op_delete(self.begin, self.cap as usize - self.begin as usize);
        }
        self.begin = nb;
        self.end = nb.add(size + 1);
        self.cap = nb.add(len);
    }
    unsafe fn pop(&mut self) {
        self.end = self.end.sub(1);
    }
    unsafe fn last(&mut self) -> *mut usize {
        self.end.sub(1)
    }
}
impl Drop for PosVec {
    fn drop(&mut self) {
        if !self.begin.is_null() {
            unsafe { op_delete(self.begin, self.cap as usize - self.begin as usize) }
        }
    }
}

/// `matchlike<has_alternate_pattern>` from the anonymous namespace. Mirrors the
/// C++ control flow (including the `goto no_match` structure) step for step.
#[inline(always)]
unsafe fn matchlike_impl(text: &StringData, pattern: &StringData, alternate: Option<&StringData>) -> bool {
    // Declared in the C++ order: textpos, then patternpos (destroyed in reverse).
    let mut textpos = PosVec::new();
    let mut patternpos = PosVec::new();
    let mut p1: usize = 0; // position in text (haystack)
    let mut p2: usize = 0; // position in pattern (needle)

    loop {
        // `matched == true` means "continue the loop"; false means fall into no_match.
        let matched: bool = 'step: {
            if p1 == text.size {
                if p2 == pattern.size {
                    return true;
                }
                // size_t arithmetic: pattern.size() - 1 wraps for an empty pattern,
                // but then p2 == pattern.size() already returned above.
                if p2 == pattern.size.wrapping_sub(1) && pattern.at(p2) == b'*' {
                    return true;
                }
                break 'step false;
            }

            if p2 == pattern.size {
                break 'step false;
            }

            let pc = pattern.at(p2);
            if pc == b'*' {
                textpos.push(p1);
                p2 += 1;
                patternpos.push(p2);
                break 'step true;
            }

            if pc == b'?' {
                // utf-8 encoded characters may take up multiple bytes
                if (text.at(p1) & 0x80) == 0 {
                    p1 += 1;
                    p2 += 1;
                    break 'step true;
                } else {
                    let mut p: usize = 1;
                    while p1 + p != text.size && (text.at(p1 + p) & 0xc0) == 0x80 {
                        p += 1;
                    }
                    p1 += p;
                    p2 += 1;
                    break 'step true;
                }
            }

            if pc == text.at(p1) {
                p1 += 1;
                p2 += 1;
                break 'step true;
            }

            if let Some(alt) = alternate {
                if alt.at(p2) == text.at(p1) {
                    p1 += 1;
                    p2 += 1;
                    break 'step true;
                }
            }

            false
        };
        if matched {
            continue;
        }

        // no_match:
        if textpos.is_empty() {
            return false;
        }
        if p1 == text.size {
            textpos.pop();
            patternpos.pop();
        }
        if textpos.is_empty() {
            return false;
        }
        let back = textpos.last();
        *back += 1;
        p1 = *back;
        p2 = *patternpos.last();
    }
}

/// `bool StringData::matchlike(const StringData& text, const StringData& pattern) noexcept`
#[export_name = "_ZN5realm10StringData9matchlikeERKS0_S2_"]
pub unsafe extern "C" fn matchlike(text: &StringData, pattern: &StringData) -> bool {
    matchlike_impl(text, pattern, None)
}

/// `bool StringData::matchlike_ins(const StringData& text, const StringData& pattern_upper,
///                                 const StringData& pattern_lower) noexcept`
#[export_name = "_ZN5realm10StringData13matchlike_insERKS0_S2_S2_"]
pub unsafe extern "C" fn matchlike_ins(
    text: &StringData,
    pattern_upper: &StringData,
    pattern_lower: &StringData,
) -> bool {
    matchlike_impl(text, pattern_upper, Some(pattern_lower))
}

#[inline(always)]
unsafe fn load4(data: *const u8) -> u32 {
    u32::from_ne_bytes(core::ptr::read_unaligned(data as *const [u8; 4]))
}

#[inline(always)]
unsafe fn load8(data: *const u8) -> u64 {
    // std::memcpy into a native integer: native (little-endian on every target we build).
    u64::from_ne_bytes(core::ptr::read_unaligned(data as *const [u8; 8]))
}

/// `size_t realm::murmur2_or_cityhash(const unsigned char* data, size_t len) noexcept`
/// — `Murmur2OrCityHash<sizeof(void*)>`, i.e. CityHash64 on 64-bit targets.
#[export_name = "_ZN5realm19murmur2_or_cityhashEPKhm"]
pub unsafe extern "C" fn murmur2_or_cityhash(data: *const u8, len: usize) -> usize {
    #[cfg(target_pointer_width = "64")]
    {
        cityhash_64(data, len) as usize
    }
    #[cfg(not(target_pointer_width = "64"))]
    {
        murmur2_32(data, len) as usize
    }
}

/// `uint_least32_t realm::murmur2_32(const unsigned char* data, size_t len) noexcept`
/// (the libc++ implementation).
#[export_name = "_ZN5realm10murmur2_32EPKhm"]
pub unsafe extern "C" fn murmur2_32(mut data: *const u8, mut len: usize) -> u32 {
    const M: u32 = 0x5bd1e995;
    const R: u32 = 24;
    let mut h: u32 = len as u32;

    while len >= 4 {
        let mut k = load4(data);
        k = k.wrapping_mul(M);
        k ^= k >> R;
        k = k.wrapping_mul(M);
        h = h.wrapping_mul(M);
        h ^= k;
        data = data.add(4);
        len -= 4;
    }

    // switch with fallthrough
    if len == 3 {
        h ^= (*data.add(2) as u32) << 16;
    }
    if len >= 2 {
        h ^= (*data.add(1) as u32) << 8;
    }
    if len >= 1 {
        h ^= *data as u32;
        h = h.wrapping_mul(M);
    }
    h ^= h >> 13;
    h = h.wrapping_mul(M);
    h ^= h >> 15;
    h
}

const K0: u64 = 0xc3a5c85c97cb3127;
const K1: u64 = 0xb492b66fbe98f273;
const K2: u64 = 0x9ae16a3b2f90404f;
const K3: u64 = 0xc949d7c7509e6557;

#[inline(always)]
fn rotate(val: u64, shift: u32) -> u64 {
    if shift == 0 {
        val
    } else {
        rotate_by_at_least_1(val, shift)
    }
}

#[inline(always)]
fn rotate_by_at_least_1(val: u64, shift: u32) -> u64 {
    (val >> shift) | (val << (64 - shift))
}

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
fn weak_hash_len_32_with_seeds_raw(w: u64, x: u64, y: u64, z: u64, mut a: u64, mut b: u64) -> (u64, u64) {
    a = a.wrapping_add(w);
    b = rotate(b.wrapping_add(a).wrapping_add(z), 21);
    let c = a;
    a = a.wrapping_add(x);
    a = a.wrapping_add(y);
    b = b.wrapping_add(rotate(a, 44));
    (a.wrapping_add(z), b.wrapping_add(c))
}

#[inline(always)]
unsafe fn weak_hash_len_32_with_seeds(data: *const u8, a: u64, b: u64) -> (u64, u64) {
    weak_hash_len_32_with_seeds_raw(load8(data), load8(data.add(8)), load8(data.add(16)), load8(data.add(24)), a, b)
}

unsafe fn hash_len_0_to_16(data: *const u8, len: usize) -> u64 {
    if len > 8 {
        let a = load8(data);
        let b = load8(data.add(len - 8));
        return hash_len_16(a, rotate_by_at_least_1(b.wrapping_add(len as u64), len as u32)) ^ b;
    }
    if len >= 4 {
        let a = load4(data);
        let b = load4(data.add(len - 4));
        // `a << 3` is evaluated in uint_least32_t and truncates before widening.
        return hash_len_16((len as u64).wrapping_add((a << 3) as u64), b as u64);
    }
    if len > 0 {
        let a = *data;
        let b = *data.add(len >> 1);
        let c = *data.add(len - 1);
        let y: u32 = (a as u32).wrapping_add((b as u32) << 8);
        let z: u32 = (len as u32).wrapping_add((c as u32) << 2);
        return shift_mix((y as u64).wrapping_mul(K2) ^ (z as u64).wrapping_mul(K3)).wrapping_mul(K2);
    }
    K2
}

unsafe fn hash_len_17_to_32(data: *const u8, len: usize) -> u64 {
    let len = len as u64;
    let a = load8(data).wrapping_mul(K1);
    let b = load8(data.add(8));
    let c = load8(data.add(len as usize - 8)).wrapping_mul(K2);
    let d = load8(data.add(len as usize - 16)).wrapping_mul(K0);
    hash_len_16(
        rotate(a.wrapping_sub(b), 43).wrapping_add(rotate(c, 30)).wrapping_add(d),
        a.wrapping_add(rotate(b ^ K3, 20)).wrapping_sub(c).wrapping_add(len),
    )
}

unsafe fn hash_len_33_to_64(data: *const u8, len: usize) -> u64 {
    let l = len as u64;
    let mut z = load8(data.add(24));
    let mut a = load8(data).wrapping_add(l.wrapping_add(load8(data.add(len - 16))).wrapping_mul(K0));
    let mut b = rotate(a.wrapping_add(z), 52);
    let mut c = rotate(a, 37);
    a = a.wrapping_add(load8(data.add(8)));
    c = c.wrapping_add(rotate(a, 7));
    a = a.wrapping_add(load8(data.add(16)));
    let vf = a.wrapping_add(z);
    let vs = b.wrapping_add(rotate(a, 31)).wrapping_add(c);
    a = load8(data.add(16)).wrapping_add(load8(data.add(len - 32)));
    z = z.wrapping_add(load8(data.add(len - 8)));
    b = rotate(a.wrapping_add(z), 52);
    c = rotate(a, 37);
    a = a.wrapping_add(load8(data.add(len - 24)));
    c = c.wrapping_add(rotate(a, 7));
    a = a.wrapping_add(load8(data.add(len - 16)));
    let wf = a.wrapping_add(z);
    let ws = b.wrapping_add(rotate(a, 31)).wrapping_add(c);
    let r = shift_mix(
        vf.wrapping_add(ws)
            .wrapping_mul(K2)
            .wrapping_add(wf.wrapping_add(vs).wrapping_mul(K0)),
    );
    shift_mix(r.wrapping_mul(K0).wrapping_add(vs)).wrapping_mul(K2)
}

/// `uint_least64_t realm::cityhash_64(const unsigned char* data, size_t len) noexcept`
/// (the libc++ CityHash64).
#[export_name = "_ZN5realm11cityhash_64EPKhm"]
pub unsafe extern "C" fn cityhash_64(mut data: *const u8, mut len: usize) -> u64 {
    if len <= 32 {
        if len <= 16 {
            return hash_len_0_to_16(data, len);
        } else {
            return hash_len_17_to_32(data, len);
        }
    } else if len <= 64 {
        return hash_len_33_to_64(data, len);
    }
    let l = len as u64;
    let mut x = load8(data.add(len - 40));
    let mut y = load8(data.add(len - 16)).wrapping_add(load8(data.add(len - 56)));
    let mut z = hash_len_16(load8(data.add(len - 48)).wrapping_add(l), load8(data.add(len - 24)));
    let mut v = weak_hash_len_32_with_seeds(data.add(len - 64), l, z);
    let mut w = weak_hash_len_32_with_seeds(data.add(len - 32), y.wrapping_add(K1), x);
    x = x.wrapping_mul(K1).wrapping_add(load8(data));

    // Decrease len to the nearest multiple of 64, and operate on 64-byte chunks.
    len = (len - 1) & !63usize;
    loop {
        x = rotate(
            x.wrapping_add(y).wrapping_add(v.0).wrapping_add(load8(data.add(8))),
            37,
        )
        .wrapping_mul(K1);
        y = rotate(y.wrapping_add(v.1).wrapping_add(load8(data.add(48))), 42).wrapping_mul(K1);
        x ^= w.1;
        y = y.wrapping_add(v.0.wrapping_add(load8(data.add(40))));
        z = rotate(z.wrapping_add(w.0), 33).wrapping_mul(K1);
        v = weak_hash_len_32_with_seeds(data, v.1.wrapping_mul(K1), x.wrapping_add(w.0));
        w = weak_hash_len_32_with_seeds(
            data.add(32),
            z.wrapping_add(w.1),
            y.wrapping_add(load8(data.add(16))),
        );
        core::mem::swap(&mut z, &mut x);
        data = data.add(64);
        len -= 64;
        if len == 0 {
            break;
        }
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

    fn sd(s: &str) -> StringData {
        StringData { data: s.as_ptr(), size: s.len() }
    }

    fn like(t: &str, p: &str) -> bool {
        unsafe { matchlike(&sd(t), &sd(p)) }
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
        unsafe {
            assert!(matchlike_ins(&sd("aBc"), &sd("ABC"), &sd("abc")));
            assert!(!matchlike_ins(&sd("aBd"), &sd("ABC"), &sd("abc")));
        }
    }

    #[test]
    fn cityhash_known_lengths_differ() {
        // Exercise every length class; values are checked against C++ by diff-test.
        let buf: Vec<u8> = (0..200u32).map(|i| (i * 7 + 3) as u8).collect();
        let mut seen = std::collections::HashSet::new();
        for len in [0usize, 1, 3, 4, 8, 9, 16, 17, 32, 33, 64, 65, 128, 200] {
            assert!(seen.insert(unsafe { cityhash_64(buf.as_ptr(), len) }));
        }
        assert_eq!(unsafe { cityhash_64(buf.as_ptr(), 0) }, K2);
    }
}
