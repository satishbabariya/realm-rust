//! Port of `realm/utilities.cpp`: CPU feature detection (`sse_support`,
//! `avx_support`, `cpuid_init`), the table-driven popcount, the Xorshift
//! random generators, `millisleep` and `platform_timegm`.
//!
//! Nothing here writes to the file. `cpuid_init` runs when a Group is
//! constructed, and the flags it sets choose between the SSE and scalar paths
//! in `ArrayWithFind`, which give the same answers. `platform_timegm` converts
//! timestamp literals in RQL, and the harness judges it by query stdout
//! (trace `queries_ts`).

use core::sync::atomic::{AtomicU64, Ordering};

/// `signed char realm::sse_support = -1;` (written by `cpuid_init`, read inline
/// by `sseavx<N>()` in C++ headers).
#[export_name = "_ZN5realm11sse_supportE"]
pub static mut SSE_SUPPORT: i8 = -1;

/// `signed char realm::avx_support = -1;`
#[export_name = "_ZN5realm11avx_supportE"]
pub static mut AVX_SUPPORT: i8 = -1;

#[inline(always)]
unsafe fn cpuid1_ecx() -> u32 {
    core::arch::x86_64::__cpuid(1).ecx
}

/// The `_xgetbv` helper from the anonymous namespace (GCC inline asm `xgetbv`).
#[inline(always)]
unsafe fn xgetbv(index: u32) -> u64 {
    let eax: u32;
    let edx: u32;
    core::arch::asm!("xgetbv", in("ecx") index, out("eax") eax, out("edx") edx, options(nomem, nostack));
    ((edx as u64) << 32) | eax as u64
}

/// `void realm::cpuid_init()`. The oracle is built with GCC, so the
/// `!defined __clang__ && defined __GNUC__` AVX branch is compiled in.
#[export_name = "_ZN5realm10cpuid_initEv"]
pub unsafe extern "C" fn cpuid_init() {
    let cret = cpuid1_ecx() as i32;

    // Byte is atomic. Race can/will occur but that's fine (as in the C++).
    if cret & 0x100000 != 0 {
        // SSE 4.2
        SSE_SUPPORT = 1;
    } else if cret & 0x1 != 0 {
        // SSE 3
        SSE_SUPPORT = 0;
    } else {
        SSE_SUPPORT = -2;
    }

    let mut avx_supported = false;
    let os_uses_xsave_xrstore = cret & (1 << 27) != 0;
    let cpu_avx_support = cret & (1 << 28) != 0;
    if os_uses_xsave_xrstore && cpu_avx_support {
        // Check if the OS will save the YMM registers
        let xcr_feature_mask = xgetbv(0); // _XCR_XFEATURE_ENABLED_MASK
        avx_supported = (xcr_feature_mask & 0x6) != 0;
    }

    AVX_SUPPORT = if avx_supported { 0 } else { -1 };
    // 1 is reserved for AVX2
}

static A_POPCOUNT_BITS: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = (i as u32).count_ones() as u8;
        i += 1;
    }
    t
};

/// `int realm::fast_popcount32(int32_t x)`. The C++ `255 & x >> 8` parses as
/// `255 & (x >> 8)` (arithmetic shift). Masking to 8 bits makes the sign
/// irrelevant.
#[export_name = "_ZN5realm15fast_popcount32Ei"]
pub extern "C" fn fast_popcount32(x: i32) -> i32 {
    A_POPCOUNT_BITS[(255 & x) as usize] as i32
        + A_POPCOUNT_BITS[(255 & (x >> 8)) as usize] as i32
        + A_POPCOUNT_BITS[(255 & (x >> 16)) as usize] as i32
        + A_POPCOUNT_BITS[(255 & (x >> 24)) as usize] as i32
}

/// `int realm::fast_popcount64(int64_t x)`
#[export_name = "_ZN5realm15fast_popcount64El"]
pub extern "C" fn fast_popcount64(x: i64) -> i32 {
    fast_popcount32(x as i32) + fast_popcount32((x >> 32) as i32)
}

const XORSHIFT_MUL: u64 = 2685821657736338717;

#[inline(always)]
fn xorshift(mut x: u64) -> u64 {
    x ^= x >> 12; // a
    x ^= x << 25; // b
    x ^= x >> 27; // c
    x
}

#[inline(always)]
fn scale(x: u64, max: u64) -> u64 {
    let m = max.wrapping_add(1);
    x.wrapping_mul(XORSHIFT_MUL) % (if m == 0 { 0xffff_ffff_ffff_ffff } else { m })
}

/// `fastrand_mutex` (a `util::Mutex` in the C++, built by the static initializer).
static FASTRAND_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// `static std::atomic<uint64_t> state(1);` inside `fastrand`.
static FASTRAND_STATE: AtomicU64 = AtomicU64::new(1);

/// `uint64_t realm::fastrand(uint64_t max, bool is_seed)`
#[export_name = "_ZN5realm8fastrandEmb"]
pub extern "C" fn fastrand(max: u64, is_seed: i32) -> u64 {
    let _lg = FASTRAND_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
    FASTRAND_STATE.fetch_add(1, Ordering::Release);
    let x = if is_seed as u8 != 0 { max } else { FASTRAND_STATE.load(Ordering::Acquire) };
    let x = xorshift(x);
    FASTRAND_STATE.store(x, Ordering::Release);
    scale(x, max)
}

/// `realm::FastRand` — `{ uint64_t m_state; }`
#[repr(C)]
pub struct FastRand {
    pub m_state: u64,
}

/// `uint64_t realm::FastRand::operator()(uint64_t max)`
#[export_name = "_ZN5realm8FastRandclEm"]
pub unsafe extern "C" fn fast_rand_call(this: *mut FastRand, max: u64) -> u64 {
    let x = xorshift((*this).m_state);
    (*this).m_state = x;
    scale(x, max)
}

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

/// glibc `struct tm` (56 bytes on x86-64).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Tm {
    pub tm_sec: i32,
    pub tm_min: i32,
    pub tm_hour: i32,
    pub tm_mday: i32,
    pub tm_mon: i32,
    pub tm_year: i32,
    pub tm_wday: i32,
    pub tm_yday: i32,
    pub tm_isdst: i32,
    pub tm_gmtoff: i64,
    pub tm_zone: *const u8,
}
const _: () = assert!(core::mem::size_of::<Tm>() == 56);

extern "C" {
    fn nanosleep(req: *const Timespec, rem: *mut Timespec) -> i32;
    fn timegm(tm: *mut Tm) -> i64;
}

/// `void realm::millisleep(unsigned long milliseconds)`
#[export_name = "_ZN5realm10millisleepEm"]
pub unsafe extern "C" fn millisleep(milliseconds: u64) {
    let secs = milliseconds / 1000;
    let ms = milliseconds % 1000;
    let ts = Timespec { tv_sec: secs as i64, tv_nsec: (ms * 1000 * 1000) as i64 };
    nanosleep(&ts, core::ptr::null_mut());
}

/// `int64_t realm::platform_timegm(tm time)`. `tm` is 56 bytes, so it is passed
/// in memory (the same as `byval` in the SysV ABI). Note the C++ truncation to
/// `int32_t` ("unix_time comes as a int32_t"), mirrored here.
#[export_name = "_ZN5realm15platform_timegmE2tm"]
pub unsafe extern "C" fn platform_timegm(mut time: Tm) -> i64 {
    let unix_time = timegm(&mut time);
    unix_time as i32 as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popcount() {
        assert_eq!(fast_popcount32(-1), 32);
        assert_eq!(fast_popcount64(-1), 64);
        assert_eq!(fast_popcount64(0x8000_0000_0000_0001u64 as i64), 2);
    }

    #[test]
    fn fastrand_scale_full_range() {
        let mut r = FastRand { m_state: 1 };
        let a = unsafe { fast_rand_call(&mut r, u64::MAX) };
        assert_eq!(a, xorshift(1).wrapping_mul(XORSHIFT_MUL) % u64::MAX);
    }
}
