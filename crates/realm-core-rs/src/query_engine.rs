//! `std::vector` of C++ layout, which the state of a description still has.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::cxx::operator_delete;

// ---------------------------------------------------------------------------
// Raw access
// ---------------------------------------------------------------------------

/// `ConstTableRef`: `{Table*, instance_version}`, passed in two registers.
pub(crate) use crate::types::TableRef;
const _: () = assert!(core::mem::size_of::<TableRef>() == L::ConstTableRef_SIZE);

// ---------------------------------------------------------------------------
// Small libstdc++ containers
// ---------------------------------------------------------------------------

/// A `std::vector<T>` of trivially copyable `T` (`ES` bytes) in C++ memory.
#[repr(C)]
pub struct CxxVec<const ES: usize> {
    pub(crate) begin: *mut u8,
    pub(crate) end: *mut u8,
    pub(crate) cap: *mut u8,
}
const _: () = assert!(core::mem::size_of::<CxxVec<8>>() == L::StdVector_SIZE);

impl<const ES: usize> CxxVec<ES> {
    pub(crate) fn len(&self) -> usize {
        (self.end as usize - self.begin as usize) / ES
    }

    /// # Safety
    ///
    /// The vector is valid: `begin` is null or an `operator new` block of `ES`-byte elements up to `cap`, with `[begin, end)` built.
    /// The buffer is freed: reset the vector or let it die afterwards.
    pub(crate) unsafe fn free_storage(&mut self) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            if !self.begin.is_null() {
                operator_delete(self.begin, self.cap as usize - self.begin as usize);
            }
        }
    }
}
