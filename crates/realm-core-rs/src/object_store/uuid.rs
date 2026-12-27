//! Port of `object-store/util/uuid.cpp`: `realm::util::uuid_string()`.
//!
//! The function seeds a function-local `std::mt19937` once from
//! `std::random_device` through a `std::seed_seq` (the P0205R0 recipe), then
//! draws 16 bytes with `std::uniform_int_distribution<unsigned>(0, 255)`.
//! Everything that GCC inlines is mirrored here:
//!
//! - `random_device` itself stays in libstdc++ (`_M_init`, `_M_getval`,
//!   `_M_fini` are called out of line, as the oracle does).
//! - `seed_seq(begin, end)` reserves exactly `end - begin` words (one
//!   allocation of 4992 bytes) and `seed_seq::generate` is the libstdc++
//!   algorithm.
//! - `mersenne_twister_engine<uint_fast32_t, ...>`: `uint_fast32_t` is 64 bits
//!   on x86-64 Linux, so `state_size * sizeof(result_type)` is 4992 bytes and the
//!   seed array holds 1248 `random_device` words.
//! - The distribution takes libstdc++'s Lemire path for a 32-bit engine: the
//!   byte is `(x * 256) >> 32`, and the rejection threshold `-256 % 256` is 0.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU8, Ordering};

use crate::cxx::{operator_delete, operator_new};

const N: usize = 624;
const M: usize = 397;
/// `random_device` words needed to fill the engine state (see the module doc).
const SEED_WORDS: usize = N * 8 / 4;

#[allow(improper_ctypes)]
extern "C-unwind" {
    #[link_name = "_ZNSt13random_device7_M_initERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn random_device_init(rd: *mut u8, token: *const u8);
    #[link_name = "_ZNSt13random_device9_M_getvalEv"]
    fn random_device_getval(rd: *mut u8) -> u32;
    #[link_name = "_ZNSt13random_device7_M_finiEv"]
    fn random_device_fini(rd: *mut u8);
}
extern "C" {
    fn __cxa_guard_acquire(g: *mut u64) -> i32;
    fn __cxa_guard_release(g: *mut u64);
    fn __cxa_guard_abort(g: *mut u64);
}

/// `std::mt19937` with libstdc++'s layout: 624 words of state, then `_M_p`.
#[repr(C)]
struct Mt {
    x: [u64; N],
    p: usize,
}
const _: () = assert!(core::mem::size_of::<Mt>() == 0x1388);

impl Mt {
    /// `mersenne_twister_engine::_M_gen_rand()`.
    fn gen_rand(&mut self) {
        const UPPER: u64 = !0u64 << 31;
        const LOWER: u64 = !UPPER;
        const A: u64 = 0x9908_b0df;
        for k in 0..N - M {
            let y = (self.x[k] & UPPER) | (self.x[k + 1] & LOWER);
            self.x[k] = self.x[k + M] ^ (y >> 1) ^ (if y & 1 != 0 { A } else { 0 });
        }
        for k in N - M..N - 1 {
            let y = (self.x[k] & UPPER) | (self.x[k + 1] & LOWER);
            self.x[k] = self.x[k + M - N] ^ (y >> 1) ^ (if y & 1 != 0 { A } else { 0 });
        }
        let y = (self.x[N - 1] & UPPER) | (self.x[0] & LOWER);
        self.x[N - 1] = self.x[M - 1] ^ (y >> 1) ^ (if y & 1 != 0 { A } else { 0 });
        self.p = 0;
    }

    /// `mersenne_twister_engine::operator()()`.
    fn next(&mut self) -> u64 {
        if self.p >= N {
            self.gen_rand();
        }
        let mut z = self.x[self.p];
        self.p += 1;
        z ^= (z >> 11) & 0xffff_ffff;
        z ^= (z << 7) & 0x9d2c_5680;
        z ^= (z << 15) & 0xefc6_0000;
        z ^= z >> 18;
        z
    }

    /// `mersenne_twister_engine::seed(seed_seq&)` (after the default
    /// constructor's seed, which this overwrites completely).
    fn seed(&mut self, v: &[u32]) {
        let mut arr = [0u32; N];
        seed_seq_generate(v, &mut arr);
        let mut zero = true;
        for i in 0..N {
            self.x[i] = arr[i] as u64 & 0xffff_ffff;
            if zero {
                if i == 0 {
                    if self.x[0] & (!0u64 << 31) & 0xffff_ffff != 0 {
                        zero = false;
                    }
                } else if self.x[i] != 0 {
                    zero = false;
                }
            }
        }
        if zero {
            self.x[0] = 1u64 << 31;
        }
        self.p = N;
    }
}

/// `std::seed_seq::generate(begin, end)` from libstdc++ (`random.tcc`).
fn seed_seq_generate(v: &[u32], out: &mut [u32]) {
    let n = out.len();
    if n == 0 {
        return;
    }
    out.fill(0x8b8b_8b8b);
    let s = v.len();
    let t = if n >= 623 {
        11
    } else if n >= 68 {
        7
    } else if n >= 39 {
        5
    } else if n >= 7 {
        3
    } else {
        (n - 1) / 2
    };
    let p = (n - t) / 2;
    let q = p + t;
    let m = (s + 1).max(n);
    for k in 0..m {
        let arg = out[k % n] ^ out[(k + p) % n] ^ out[k.wrapping_sub(1) % n];
        let r1 = (arg ^ (arg >> 27)).wrapping_mul(1_664_525);
        let mut r2 = r1;
        if k == 0 {
            r2 = r2.wrapping_add(s as u32);
        } else if k <= s {
            r2 = r2.wrapping_add((k % n) as u32).wrapping_add(v[k - 1]);
        } else {
            r2 = r2.wrapping_add((k % n) as u32);
        }
        out[(k + p) % n] = out[(k + p) % n].wrapping_add(r1);
        out[(k + q) % n] = out[(k + q) % n].wrapping_add(r2);
        out[k % n] = r2;
    }
    for k in m..m + n {
        let arg = out[k % n].wrapping_add(out[(k + p) % n]).wrapping_add(out[(k - 1) % n]);
        let r3 = (arg ^ (arg >> 27)).wrapping_mul(1_566_083_941);
        let r4 = r3.wrapping_sub((k % n) as u32);
        out[(k + p) % n] ^= r3;
        out[(k + q) % n] ^= r4;
        out[k % n] = r4;
    }
}

/// `std::random_device` storage (5000 bytes in GCC 13). `_M_fini` runs when
/// it goes out of scope, on unwind too.
struct RandomDevice(*mut u8);
impl Drop for RandomDevice {
    fn drop(&mut self) {
        // SAFETY: `self.0` is the `random_device` `_M_init` set up.
        unsafe { random_device_fini(self.0) }
    }
}

/// The `seed_seq`'s `std::vector<uint_least32_t>`: one exact reservation.
struct SeedVec(*mut u32);
impl Drop for SeedVec {
    fn drop(&mut self) {
        // SAFETY: `self.0` is the one SEED_WORDS * 4 byte reservation.
        unsafe { operator_delete(self.0 as *mut u8, SEED_WORDS * 4) }
    }
}

/// `create_and_seed_engine<std::mt19937>()`, written straight into `engine`.
///
/// # Safety
///
/// `engine` is writable storage for an `Mt`.
unsafe fn create_and_seed_engine(engine: *mut Mt) {
    // SAFETY: the caller guarantees `engine`; the `random_device` is built in place and never moved.
    unsafe {
        // `std::random_device rd;` = `_M_init(std::string("default"))`. The token
        // fits the SSO buffer, so the temporary never allocates.
        let mut token = [0u64; 4];
        let t = token.as_mut_ptr() as *mut u8;
        crate::unicode::std_string_from_bytes(t, b"default");
        let mut raw = [0u64; 625];
        random_device_init(raw.as_mut_ptr() as *mut u8, t);
        // Built in place and never moved: `_M_init` may keep pointers into it.
        let rdp = raw.as_mut_ptr() as *mut u8;
        let rd = RandomDevice(rdp);

        let mut state = [0u32; SEED_WORDS];
        for w in state.iter_mut() {
            *w = random_device_getval(rdp);
        }

        // `std::seed_seq seeds(begin(state), end(state));`
        let seeds = SeedVec(operator_new(SEED_WORDS * 4) as *mut u32);
        core::ptr::copy_nonoverlapping(state.as_ptr(), seeds.0, SEED_WORDS);

        // `T engine; engine.seed(seeds);` then NRVO into the static.
        (*engine).seed(core::slice::from_raw_parts(seeds.0, SEED_WORDS));
        drop(seeds);
        drop(rd);
    }
}

#[repr(C, align(8))]
struct Engine(UnsafeCell<core::mem::MaybeUninit<Mt>>);
// SAFETY: written only under the `GUARD` static-init guard; afterwards
// used as the oracle uses its function-local engine.
unsafe impl Sync for Engine {}
static ENGINE: Engine = Engine(UnsafeCell::new(core::mem::MaybeUninit::uninit()));

#[repr(C)]
struct Guard(UnsafeCell<u64>);
// SAFETY: accessed only through the `__cxa_guard_*` protocol.
unsafe impl Sync for Guard {}
static GUARD: Guard = Guard(UnsafeCell::new(0));

/// Aborts the guard if seeding unwinds, as the oracle's landing pad does.
struct GuardAbort(*mut u64);
impl Drop for GuardAbort {
    fn drop(&mut self) {
        // SAFETY: the guard was acquired and not released.
        unsafe { __cxa_guard_abort(self.0) }
    }
}

/// `std::string realm::util::uuid_string()`.
///
/// # Safety
///
/// `ret` is writable storage for a `std::string`. As in the oracle, concurrent calls share the engine unsynchronized after seeding.
#[export_name = "_ZN5realm4util11uuid_stringB5cxx11Ev"]
pub unsafe extern "C-unwind" fn uuid_string(ret: *mut u8) -> *mut u8 {
    // SAFETY: the static engine is seeded under its guard before use; the caller guarantees `ret`.
    unsafe {
        let engine = ENGINE.0.get() as *mut Mt;
        let g = GUARD.0.get();
        if AtomicU8::from_ptr(g as *mut u8).load(Ordering::Acquire) == 0 && __cxa_guard_acquire(g) != 0 {
            let abort = GuardAbort(g);
            create_and_seed_engine(engine);
            core::mem::forget(abort);
            __cxa_guard_release(g);
        }

        let mut bytes = [0u8; 16];
        for b in bytes.iter_mut() {
            let x = (*engine).next();
            // `_S_nd<uint64_t>(urng, 256)`: the threshold is 0, so no rejection.
            *b = ((x.wrapping_mul(256)) >> 32) as u8;
        }
        // Version 4 UUID, IETF variant.
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;

        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut text = [0u8; 36];
        let mut o = 0;
        for (i, b) in bytes.iter().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                text[o] = b'-';
                o += 1;
            }
            text[o] = HEX[(b >> 4) as usize];
            text[o + 1] = HEX[(b & 15) as usize];
            o += 2;
        }
        crate::unicode::std_string_from_bytes(ret, &text);
        ret
    }
}
