//! Port of `upstream/src/realm/util/time.cpp`: `util::localtime` and
//! `util::gmtime`, the thread-safe wrappers over `localtime_r` / `gmtime_r`
//! that throw `util::invalid_argument` when the conversion fails.
//!
//! Both return `std::tm` (56 bytes) through a hidden return pointer, and the
//! oracle passes that pointer straight to the `_r` function as its output, so
//! the result is written in place.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::util_exception::throw_util_invalid_argument;
use crate::utilities::Tm;

extern "C" {
    fn localtime_r(t: &i64, out: *mut Tm) -> *mut Tm;
    fn gmtime_r(t: &i64, out: *mut Tm) -> *mut Tm;
}

const _: () = assert!(L::StdTm_SIZE == size_of::<Tm>());

/// `std::tm util::localtime(std::time_t)`.
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZN5realm4util9localtimeEl"]
pub unsafe extern "C-unwind" fn util_localtime(ret: *mut Tm, time: i64) -> *mut Tm {
    // SAFETY: same contract.
    if unsafe { localtime_r(&time, ret) }.is_null() {
        throw_util_invalid_argument(c"localtime_r() failed");
    }
    ret
}

/// `std::tm util::gmtime(std::time_t)`.
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZN5realm4util6gmtimeEl"]
pub unsafe extern "C-unwind" fn util_gmtime(ret: *mut Tm, time: i64) -> *mut Tm {
    // SAFETY: same contract.
    if unsafe { gmtime_r(&time, ret) }.is_null() {
        throw_util_invalid_argument(c"gmtime_r() failed");
    }
    ret
}
