//! `util::gmtime` (`realm/util/time.cpp`).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::MaybeUninit;

use crate::abi::layout as L;
use crate::throw::{throw_foreign, Class};
use crate::utilities::Tm;

extern "C" {
    fn gmtime_r(t: &i64, out: *mut Tm) -> *mut Tm;
}

const _: () = assert!(L::StdTm_SIZE == size_of::<Tm>());

/// `util::gmtime(time)`: throws if there is no such time.
pub(crate) fn gmtime(time: i64) -> Tm {
    let mut tm = MaybeUninit::uninit();
    // SAFETY: the function writes the time, unless it returns null.
    unsafe {
        if gmtime_r(&time, tm.as_mut_ptr()).is_null() {
            throw_foreign(Class::StdInvalidArgument, b"gmtime_r() failed");
        }
        tm.assume_init()
    }
}
