//! Port of `realm/utilities.cpp`: CPU feature detection (`sse_support`,
//! `avx_support`, `cpuid_init`) and `platform_timegm`.
//!
//! Nothing here writes to the file. `cpuid_init` runs when a Group is
//! constructed, and the flags it sets choose between the SSE and scalar paths
//! in `ArrayWithFind`, which give the same answers. `platform_timegm` converts
//! timestamp literals in RQL, and the harness judges it by query stdout
//! (trace `queries_ts`).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::sync::atomic::{AtomicI8, Ordering};

/// `signed char realm::sse_support = -1;` (written by `cpuid_init`, read inline
/// by `sseavx<N>()` in C++ headers).
pub static SSE_SUPPORT: AtomicI8 = AtomicI8::new(-1);

/// `signed char realm::avx_support = -1;`
pub static AVX_SUPPORT: AtomicI8 = AtomicI8::new(-1);

/// `void realm::cpuid_init()`. The oracle is built with GCC, so the
/// `!defined __clang__ && defined __GNUC__` AVX branch is compiled in.
pub extern "C" fn cpuid_init() {
    let has = {
        let features = core::arch::x86_64::__cpuid(1).ecx;
        move |bit: u32| features & (1 << bit) != 0
    };
    let sse = if has(20) {
        1 // SSE 4.2
    } else if has(0) {
        0 // SSE 3
    } else {
        -2
    };
    // Threads can race here, but they all store the same values.
    SSE_SUPPORT.store(sse, Ordering::Relaxed);

    let os_uses_xsave_xrstore = has(27);
    let cpu_avx_support = has(28);
    // The OS must also save the YMM registers.
    let avx = os_uses_xsave_xrstore && cpu_avx_support && {
        let mask: u32;
        // SAFETY: the OS has enabled `xgetbv`, and register 0 always exists.
        unsafe {
            core::arch::asm!("xgetbv", in("ecx") 0, out("eax") mask, out("edx") _, options(nomem, nostack));
        }
        mask & 0x6 != 0
    };
    // 1 is reserved for AVX2
    AVX_SUPPORT.store(if avx { 0 } else { -1 }, Ordering::Relaxed);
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

unsafe extern "C" {
    safe fn nanosleep(req: &Timespec, rem: Option<&mut Timespec>) -> i32;
    safe fn timegm(tm: &mut Tm) -> i64;
}

/// `void realm::millisleep(unsigned long milliseconds)`
pub extern "C" fn millisleep(milliseconds: u64) {
    let secs = milliseconds / 1000;
    let ms = milliseconds % 1000;
    let ts = Timespec { tv_sec: secs as i64, tv_nsec: (ms * 1000 * 1000) as i64 };
    nanosleep(&ts, None);
}

/// `int64_t realm::platform_timegm(tm time)`. `tm` is 56 bytes, so it is passed
/// in memory (the same as `byval` in the SysV ABI). Note the C++ truncation to
/// `int32_t` ("unix_time comes as a int32_t"), mirrored here.
pub extern "C" fn platform_timegm(mut time: Tm) -> i64 {
    let unix_time = timegm(&mut time);
    unix_time as i32 as i64
}
