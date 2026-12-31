//! `util::RaceDetector`: finds out that two threads are in a section of code that only one may be in.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::throw::throw_runtime_error;
use core::sync::atomic::{AtomicBool, Ordering};


#[repr(transparent)]
pub(crate) struct RaceDetector(AtomicBool);

/// `util::CriticalSection`: it ends when this is dropped, also while an exception unwinds.
pub(crate) struct CriticalSection<'a>(&'a AtomicBool);

/// A copy is not in a critical section.
impl Clone for RaceDetector {
    fn clone(&self) -> Self {
        Self::new()
    }
}

impl RaceDetector {
    pub(crate) const fn new() -> Self {
        RaceDetector(AtomicBool::new(false))
    }

    /// Starts the section. Throws `std::runtime_error` if another one has not ended.
    pub(crate) fn enter(&self) -> CriticalSection<'_> {
        if self.0.swap(true, Ordering::AcqRel) {
            throw_race_detected();
        }
        CriticalSection(&self.0)
    }
}

impl Drop for CriticalSection<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cold]
fn throw_race_detected() -> ! {
    throw_runtime_error(b"Race detected - critical section busy on entry")
}
