//! `util::RaceDetector`: finds out that two threads are in a section of code that only one may be in.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::sync::atomic::{AtomicBool, Ordering};

use crate::abi::layout as L;
use crate::cxx::PendingException;

#[repr(transparent)]
pub(crate) struct RaceDetector(AtomicBool);

/// `util::CriticalSection`: it ends when this is dropped, also while an exception unwinds.
pub(crate) struct CriticalSection<'a>(&'a AtomicBool);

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
    extern "C-unwind" {
        #[link_name = "_ZNSt13runtime_errorC1EPKc"]
        fn runtime_error_c1(this: *mut u8, what: *const u8);
    }
    extern "C" {
        #[link_name = "_ZNSt13runtime_errorD1Ev"]
        fn runtime_error_d1(this: *mut u8);
        #[link_name = "_ZTISt13runtime_error"]
        static RUNTIME_ERROR_TYPE_INFO: u8;
    }
    // SAFETY: the storage has the size of the exception that is constructed in it. The type info and the
    // destructor are those of its class.
    unsafe {
        let exception = PendingException::new(L::StdRuntimeError_SIZE);
        runtime_error_c1(exception.ptr(), c"Race detected - critical section busy on entry".as_ptr().cast()); // Throws
        exception.throw(&raw const RUNTIME_ERROR_TYPE_INFO, runtime_error_d1)
    }
}
