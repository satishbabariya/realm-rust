//! Times as the C library has them: `util::gmtime` (`realm/util/time.cpp`) and `platform_timegm`
//! (`realm/utilities.cpp`).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::MaybeUninit;

use libc::tm;

use crate::throw::{throw_foreign, Class};

/// `util::gmtime(time)`: throws if there is no such time.
fn gmtime(time: i64) -> tm {
    let mut tm = MaybeUninit::uninit();
    // SAFETY: the function writes the time, unless it returns null.
    unsafe {
        if libc::gmtime_r(&time, tm.as_mut_ptr()).is_null() {
            throw_foreign(Class::StdInvalidArgument, b"gmtime_r() failed");
        }
        tm.assume_init()
    }
}

/// The time as `%c` of `strftime`.
pub(crate) fn time_text(time: i64) -> Vec<u8> {
    let mut text = [0u8; 100];
    let tm = gmtime(time); // Throws
    // SAFETY: the buffer has this size.
    let len = unsafe { libc::strftime(text.as_mut_ptr().cast(), text.len(), c"%c".as_ptr(), &tm) };
    text[..len].to_vec()
}

/// `platform_timegm(tm)` for a UTC time. The months start at 0, and the years at 1900.
///
/// As in C++, the result is cut to 32 bits.
pub(crate) fn seconds_since_epoch([year, month, day, hour, minute, second]: [i32; 6]) -> i64 {
    // SAFETY: a `tm` with only zeros is valid.
    let mut tm: tm = unsafe { core::mem::zeroed() };
    (tm.tm_year, tm.tm_mon, tm.tm_mday) = (year, month, day);
    (tm.tm_hour, tm.tm_min, tm.tm_sec) = (hour, minute, second);
    // SAFETY: the function only uses `tm`.
    unsafe { libc::timegm(&mut tm) as i32 }.into()
}
