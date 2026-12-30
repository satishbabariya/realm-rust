//! What the expressions of the query parser use for memory with the layout of C++: raw reads and writes, and copies of
//! `std::vector` and `std::string`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new};
use crate::types::Mixed;

pub(crate) mod strings;

// ---------------------------------------------------------------------------
// Raw access
// ---------------------------------------------------------------------------

/// # Safety
///
/// `p + off` is valid for a read of `T` (no alignment needed), and its bytes
/// are a valid `T`.
#[inline(always)]
pub(crate) unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (p.add(off) as *const T).read_unaligned()
    }
}
/// # Safety
///
/// `p + off` is valid for a write of `T` (no alignment needed).
#[inline(always)]
pub(crate) unsafe fn wr<T>(p: *mut u8, off: usize, v: T) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (p.add(off) as *mut T).write_unaligned(v)
    }
}

/// `ConstTableRef`: `{Table*, instance_version}`, passed in two registers.
pub use crate::types::TableRef;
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
    pub(crate) const fn new() -> Self {
        CxxVec { begin: core::ptr::null_mut(), end: core::ptr::null_mut(), cap: core::ptr::null_mut() }
    }
    pub(crate) fn len(&self) -> usize {
        (self.end as usize - self.begin as usize) / ES
    }
    pub(crate) fn capacity(&self) -> usize {
        (self.cap as usize - self.begin as usize) / ES
    }
    const MAX: usize = (isize::MAX as usize) / ES;

    /// `_M_check_len(1, what)`: double, at least 1, capped at `max_size()`.
    fn grow_len(&self, what: &core::ffi::CStr) -> usize {
        let size = self.len();
        if Self::MAX - size < 1 {
            // SAFETY: `what` is a C string.
            crate::throw::throw_length_error(what.to_bytes());
        }
        let len = size + core::cmp::max(size, 1);
        if len < size || len > Self::MAX {
            Self::MAX
        } else {
            len
        }
    }

    /// `_M_realloc_insert(pos, v)` / `_M_realloc_append(v)`.
    ///
    /// # Safety
    ///
    /// The vector is valid: `begin` is null or an `operator new` block of `ES`-byte elements up to `cap`, with `[begin, end)` built.
    /// `pos <= len()`, and `v` does not alias the vector.
    pub(crate) unsafe fn realloc_insert(&mut self, pos: usize, v: &[u8; ES]) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let len = self.grow_len(c"vector::_M_realloc_insert");
            let size = self.len();
            let new_start = operator_new(len * ES);
            core::ptr::copy_nonoverlapping(v.as_ptr(), new_start.add(pos * ES), ES);
            if pos != 0 {
                core::ptr::copy_nonoverlapping(self.begin, new_start, pos * ES);
            }
            if size - pos != 0 {
                core::ptr::copy_nonoverlapping(self.begin.add(pos * ES), new_start.add((pos + 1) * ES), (size - pos) * ES);
            }
            self.free_storage();
            self.begin = new_start;
            self.end = new_start.add((size + 1) * ES);
            self.cap = new_start.add(len * ES);
        }
    }

    /// `push_back(v)`
    ///
    /// # Safety
    ///
    /// The vector is valid: `begin` is null or an `operator new` block of `ES`-byte elements up to `cap`, with `[begin, end)` built.
    /// `v` does not alias the vector.
    pub(crate) unsafe fn push(&mut self, v: &[u8; ES]) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            if self.end == self.cap {
                self.realloc_insert(self.len(), v);
            } else {
                core::ptr::copy_nonoverlapping(v.as_ptr(), self.end, ES);
                self.end = self.end.add(ES);
            }
        }
    }

    /// `insert(end(), first, last)` (`_M_range_insert` of a forward range
    /// that does not alias the vector): in place when it fits, else
    /// `size + max(size, n)` capped at `max_size()`.
    ///
    /// # Safety
    ///
    /// The vector is valid: `begin` is null or an `operator new` block of `ES`-byte elements up to `cap`, with `[begin, end)` built.
    /// `[first, last)` is a range of `ES`-byte elements outside the vector.
    pub(crate) unsafe fn append_range(&mut self, first: *const u8, last: *const u8) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            if first == last {
                return;
            }
            let n = (last as usize - first as usize) / ES;
            if (self.cap as usize - self.end as usize) / ES >= n {
                core::ptr::copy_nonoverlapping(first, self.end, n * ES);
                self.end = self.end.add(n * ES);
                return;
            }
            let size = self.len();
            if Self::MAX - size < n {
                crate::throw::throw_length_error(b"vector::_M_range_insert");
            }
            let mut len = size + core::cmp::max(size, n);
            if len < size || len > Self::MAX {
                len = Self::MAX;
            }
            let new_start = operator_new(len * ES);
            if size != 0 {
                core::ptr::copy_nonoverlapping(self.begin, new_start, size * ES);
            }
            core::ptr::copy_nonoverlapping(first, new_start.add(size * ES), n * ES);
            self.free_storage();
            self.begin = new_start;
            self.end = new_start.add((size + n) * ES);
            self.cap = new_start.add(len * ES);
        }
    }

    /// Copy assignment `*this = other` (`vector::operator=`).
    ///
    /// # Safety
    ///
    /// The vector is valid: `begin` is null or an `operator new` block of `ES`-byte elements up to `cap`, with `[begin, end)` built.
    /// So is `other`.
    pub(crate) unsafe fn copy_assign(&mut self, other: &CxxVec<ES>) {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let n = other.len();
            let bytes = n * ES;
            if n > self.capacity() {
                // `_M_allocate_and_copy`, then release the old block.
                let p = if n != 0 { operator_new(bytes) } else { core::ptr::null_mut() };
                if bytes != 0 {
                    core::ptr::copy_nonoverlapping(other.begin, p, bytes);
                }
                self.free_storage();
                self.begin = p;
                self.cap = p.add(bytes);
            } else if bytes != 0 {
                core::ptr::copy(other.begin, self.begin, bytes);
            }
            self.end = self.begin.add(bytes);
        }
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

/// `std::string` helpers.
pub(crate) use crate::serializer::{s_append, s_bytes};
pub(crate) use crate::unicode::{std_string_dispose, std_string_from_bytes};

/// A `std::string` temporary owned by Rust (destroyed on unwind).
pub(crate) struct LocalString(pub(crate) [u64; 4]);
impl LocalString {
    pub(crate) fn new() -> Self {
        LocalString([0; 4])
    }
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}

/// Unwind guard for a partially constructed node: runs the given base
/// destructor unless disarmed.
pub(crate) struct CtorGuard {
    pub(crate) this: *mut u8,
    pub(crate) dtor: unsafe fn(*mut u8),
}
impl Drop for CtorGuard {
    fn drop(&mut self) {
        // SAFETY: a `CtorGuard` is made once the part `dtor` destroys is built.
        unsafe { (self.dtor)(self.this) }
    }
}
impl CtorGuard {
    pub(crate) fn disarm(self) {
        core::mem::forget(self)
    }
}

/// Destroys a `std::string` on scope exit.
pub(crate) struct StringGuard(pub(crate) *mut u8);
impl Drop for StringGuard {
    fn drop(&mut self) {
        // SAFETY: a `StringGuard` is made only over a built `std::string`.
        unsafe { std_string_dispose(self.0) }
    }
}

// ---------------------------------------------------------------------------
// TwoColumnsNodeBase::update_cached_leaf_pointers_for_column
// ---------------------------------------------------------------------------
