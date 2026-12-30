//! `util::Backtrace`: the calls that led to a place, as text.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, c_void, CStr};
use core::ptr::null_mut;

use crate::abi::layout as L;

/// The most frames that `capture` records.
const MAX_FRAMES: usize = 128;

extern "C" {
    fn backtrace(buf: *mut *mut c_void, size: i32) -> i32;
    fn backtrace_symbols(buf: *const *mut c_void, size: i32) -> *mut *mut c_char;
    fn free(p: *mut c_void);
}

extern "C-unwind" {
}

// --- util::Backtrace ------------------------------------------------------------

/// The one string of a backtrace that could not be made.
struct ErrorText([*const c_char; 1]);
// SAFETY: it points to a constant string.
unsafe impl Sync for ErrorText {}

static CALCULATE_ERROR: ErrorText = ErrorText([c"<error calculating backtrace>".as_ptr()]);
static SYMBOLICATE_ERROR: ErrorText = ErrorText([c"<error symbolicating backtrace>".as_ptr()]);

/// A C++ `util::Backtrace`.
///
/// `strs` points to `len` C strings, which live as long as `memory` or are static.
/// `memory` is null or from `malloc`, and this frees it.
#[repr(C)]
pub struct Backtrace {
    memory: *mut u8,
    strs: *const *const c_char,
    len: usize,
}
const _: () = assert!(size_of::<Backtrace>() == L::Backtrace_SIZE);

impl Drop for Backtrace {
    fn drop(&mut self) {
        // SAFETY: `memory` is null or from `malloc`, and nothing uses it after this.
        unsafe { free(self.memory.cast()) }
    }
}

impl Backtrace {
    fn error(text: &'static ErrorText) -> Self {
        Backtrace { memory: null_mut(), strs: text.0.as_ptr(), len: 1 }
    }

    fn strings(&self) -> &[*const c_char] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: the type's invariant.
        unsafe { core::slice::from_raw_parts(self.strs, self.len) }
    }

    /// The calls, one on each line.
    pub(crate) fn text(&self) -> Vec<u8> {
        // SAFETY: the type's invariant.
        let lines: Vec<_> = self.strings().iter().map(|&line| unsafe { CStr::from_ptr(line) }.to_bytes()).collect();
        lines.join(&b'\n')
    }
}

/// `static Backtrace Backtrace::capture() noexcept`. The result leaves out the
/// frame of this function, so it is not inlined.
#[inline(never)]
pub extern "C" fn capture() -> Backtrace {
    let mut frames = [null_mut(); MAX_FRAMES];
    // SAFETY: `frames` has room for this many.
    let count = unsafe { backtrace(frames.as_mut_ptr(), MAX_FRAMES as i32) };
    let callers = frames.get(1..count as usize).unwrap_or(&[]);
    if callers.is_empty() {
        return Backtrace::error(&CALCULATE_ERROR);
    }
    // SAFETY: `callers` are return addresses from `backtrace`.
    let strs = unsafe { backtrace_symbols(callers.as_ptr(), callers.len() as i32) };
    if strs.is_null() {
        return Backtrace::error(&SYMBOLICATE_ERROR);
    }
    Backtrace { memory: strs.cast(), strs: strs.cast_const().cast(), len: callers.len() }
}
