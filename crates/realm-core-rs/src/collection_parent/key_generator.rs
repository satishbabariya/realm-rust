//! `CollectionParent::generate_key`: random keys for nested collections.
//!
//! The files are the same as those of C++ only if the keys are. So this is `std::mt19937` with
//! its default seed.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use std::sync::{Mutex, PoisonError};

const N: usize = 624;
const M: usize = 397;

/// `std::mt19937`
#[repr(C)]
pub struct MersenneTwister {
    x: [u64; N],
    /// The index of the next number in `x`, or `N` if they are all used.
    p: usize,
}
const _: () = assert!(size_of::<MersenneTwister>() == 0x1388);

impl MersenneTwister {
    const fn new(seed: u64) -> Self {
        let mut x = [0; N];
        x[0] = seed;
        let mut i = 1;
        while i < N {
            let previous: u64 = x[i - 1];
            x[i] = (1_812_433_253_u64.wrapping_mul(previous ^ (previous >> 30)).wrapping_add(i as u64)) & 0xffff_ffff;
            i += 1;
        }
        MersenneTwister { x, p: N }
    }

    /// `_M_gen_rand()`
    fn refill(&mut self) {
        const UPPER: u64 = !0 << 31;
        for k in 0..N {
            let y = (self.x[k] & UPPER) | (self.x[(k + 1) % N] & !UPPER);
            let odd = if y & 1 != 0 { 0x9908_b0df } else { 0 };
            self.x[k] = self.x[(k + M) % N] ^ (y >> 1) ^ odd;
        }
        self.p = 0;
    }

    fn next(&mut self) -> u64 {
        if self.p >= N {
            self.refill();
        }
        let mut z = self.x[self.p];
        self.p += 1;
        z ^= (z >> 11) & 0xffff_ffff;
        z ^= (z << 7) & 0x9d2c_5680;
        z ^= (z << 15) & 0xefc6_0000;
        z ^ (z >> 18)
    }
}

/// `std::mersenne_twister_engine<uint_fast32_t, ...>::_M_gen_rand()`
#[export_name = "_ZNSt23mersenne_twister_engineImLm32ELm624ELm397ELm31ELm2567483615ELm11ELm4294967295ELm7ELm2636928640ELm15ELm4022730752ELm18ELm1812433253EE11_M_gen_randEv"]
pub extern "C" fn mt_gen_rand(this: &mut MersenneTwister) {
    this.refill();
}

/// `int64_t CollectionParent::generate_key(size_t sz)`: a key that is not 0, and is small if the
/// collection is.
#[export_name = "_ZN5realm16CollectionParent12generate_keyEm"]
pub extern "C-unwind" fn generate_key(sz: usize) -> i64 {
    static GENERATOR: Mutex<MersenneTwister> = Mutex::new(MersenneTwister::new(5489));
    let mut generator = GENERATOR.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let number = generator.next();
        let key = match sz {
            0..0x10 => i64::from(number as i8),
            0x10..0x1000 => i64::from(number as i16),
            _ => i64::from(number as i32),
        };
        if key != 0 {
            return key;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_the_numbers_of_mt19937() {
        let mut generator = MersenneTwister::new(5489);
        assert_eq!(generator.next(), 3_499_211_612);
        // The standard requires this of the 10000th number.
        for _ in 0..9_998 {
            generator.next();
        }
        assert_eq!(generator.next(), 4_123_659_995);
    }
}
