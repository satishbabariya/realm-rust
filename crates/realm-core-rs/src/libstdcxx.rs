//! What realm-core takes from libstdc++ that reaches a file: the hash of a string.

#![forbid(unsafe_code)]

/// `std::hash<std::string>()(data)`: libstdc++'s `_Hash_bytes` for a 64-bit `size_t` (a MurmurHash64A variant),
/// with its default seed. File names of named pipes depend on it.
pub(crate) fn std_hash(data: &[u8]) -> usize {
    const SEED: u64 = 0xc70f_6907;
    const MUL: u64 = (0xc6a4_a793 << 32) + 0x5bd1_e995;
    let shift_mix = |v: u64| v ^ (v >> 47);
    let mut hash = SEED ^ (data.len() as u64).wrapping_mul(MUL);
    let mut words = data.chunks_exact(8);
    for word in &mut words {
        let word = u64::from_ne_bytes(word.try_into().expect("8 bytes"));
        hash ^= shift_mix(word.wrapping_mul(MUL)).wrapping_mul(MUL);
        hash = hash.wrapping_mul(MUL);
    }
    let tail = words.remainder();
    if !tail.is_empty() {
        // `load_bytes`: the last byte is the most significant.
        hash ^= tail.iter().rev().fold(0u64, |value, &byte| (value << 8) + u64::from(byte));
        hash = hash.wrapping_mul(MUL);
    }
    shift_mix(shift_mix(hash).wrapping_mul(MUL)) as usize
}
