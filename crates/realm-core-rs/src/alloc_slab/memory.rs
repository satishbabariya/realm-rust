//! Memory for nodes.

use crate::throw::throw_bad_alloc;

/// Memory whose bytes are not initialized. It stays in place when this is moved.
pub(super) struct Memory(Vec<u64>);

impl Memory {
    /// `new char[size]`, for a size that is a multiple of 8.
    pub(super) fn new(size: usize) -> Self {
        let mut words = Vec::new();
        if words.try_reserve_exact(size.div_ceil(size_of::<u64>())).is_err() {
            throw_bad_alloc();
        }
        Memory(words)
    }

    /// Where the memory is, which stays valid until this is dropped.
    pub(super) fn as_ptr(&self) -> *mut u8 {
        self.0.as_ptr().cast_mut().cast()
    }
}
