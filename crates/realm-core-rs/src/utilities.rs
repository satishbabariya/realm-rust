//! Port of `realm/utilities.cpp`: `platform_timegm` and `millisleep`.
//!
//! `platform_timegm` converts timestamp literals in RQL. The detection of CPU features is gone, because the
//! searches in arrays have only one version here.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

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
