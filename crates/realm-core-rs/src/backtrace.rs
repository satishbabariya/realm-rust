//! `util::Backtrace`: the calls that led to a place, as text.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use core::ptr::null_mut;

/// The most calls that the text has.
const MAX_FRAMES: usize = 128;

/// The calls that led to this place, one on each line. It leaves out this function, so this is not inlined.
#[inline(never)]
pub(crate) fn backtrace_text() -> Vec<u8> {
    let mut frames = [null_mut(); MAX_FRAMES];
    // SAFETY: `frames` has room for this many.
    let count = unsafe { libc::backtrace(frames.as_mut_ptr(), MAX_FRAMES as i32) };
    let callers = frames.get(1..count as usize).unwrap_or(&[]);
    if callers.is_empty() {
        return b"<error calculating backtrace>".to_vec();
    }
    // SAFETY: `callers` are return addresses from `backtrace`. The result is null, or a block from `malloc` with one
    // C string for each.
    unsafe {
        let lines = libc::backtrace_symbols(callers.as_ptr(), callers.len() as i32);
        if lines.is_null() {
            return b"<error symbolicating backtrace>".to_vec();
        }
        let text = (0..callers.len()).map(|ndx| CStr::from_ptr(*lines.add(ndx)).to_bytes()).collect::<Vec<_>>().join(&b'\n');
        libc::free(lines.cast());
        text
    }
}
