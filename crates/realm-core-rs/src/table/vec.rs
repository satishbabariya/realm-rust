//! libstdc++ `std::vector<T>` operations on trivially copyable `T`, with the
//! oracle's growth policy and allocation order (new block, copy, free old).

use super::Vec3;
use crate::cxx::{operator_delete, operator_new};

#[allow(improper_ctypes)]
extern "C-unwind" {
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
}

const fn esz<T>() -> usize {
    core::mem::size_of::<T>()
}

impl<T: Copy> Vec3<T> {
    pub(crate) const EMPTY: Vec3<T> = Vec3 { b: core::ptr::null_mut(), e: core::ptr::null_mut(), c: core::ptr::null_mut() };

    pub(crate) fn cap(&self) -> usize {
        (self.c as usize - self.b as usize) / esz::<T>()
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.b == self.e
    }
    pub(crate) unsafe fn get(&self, i: usize) -> T {
        *self.b.add(i)
    }
    pub(crate) unsafe fn set(&self, i: usize, v: T) {
        *self.b.add(i) = v
    }
    pub(crate) fn clear(&mut self) {
        self.e = self.b;
    }
    pub(crate) unsafe fn pop_back(&mut self) {
        self.e = self.e.sub(1);
    }
    pub(crate) unsafe fn back(&self) -> T {
        *self.e.sub(1)
    }

    /// `_M_check_len(n, what)`: `size + max(size, n)`, clamped to `max_size()`.
    pub(crate) unsafe fn check_len(&self, n: usize, what: &'static [u8]) -> usize {
        let max = isize::MAX as usize / esz::<T>();
        let size = self.len();
        if max - size < n {
            throw_length_error(what.as_ptr());
        }
        let len = size + size.max(n);
        if len < size || len > max {
            max
        } else {
            len
        }
    }

    /// `_M_deallocate(b, c - b)`.
    pub(crate) unsafe fn free(&self) {
        if !self.b.is_null() {
            operator_delete(self.b.cast(), self.c as usize - self.b as usize);
        }
    }

    /// Move to a fresh block of `len` elements, `used` of them live.
    unsafe fn relocate(&mut self, p: *mut T, len: usize, used: usize) {
        let n = self.len();
        if n > 0 {
            core::ptr::copy_nonoverlapping(self.b, p, n);
        }
        self.free();
        self.b = p;
        self.e = p.add(used);
        self.c = p.add(len);
    }

    /// `resize(n)` / `resize(n, v)`: `_M_default_append` / `_M_fill_insert`
    /// at the end, or `_M_erase_at_end`.
    pub(crate) unsafe fn resize(&mut self, n: usize, v: T) {
        let size = self.len();
        if n <= size {
            self.e = self.b.add(n);
            return;
        }
        let add = n - size;
        if self.cap() - size >= add {
            for i in size..n {
                *self.b.add(i) = v;
            }
            self.e = self.b.add(n);
            return;
        }
        let len = self.check_len(add, b"vector::_M_default_append\0");
        let p = operator_new(len * esz::<T>()) as *mut T;
        for i in size..n {
            *p.add(i) = v;
        }
        self.relocate(p, len, n);
    }

    /// `push_back(v)` / `emplace_back(v)`: `_M_realloc_insert` at the end.
    pub(crate) unsafe fn push(&mut self, v: T) {
        if self.e != self.c {
            *self.e = v;
            self.e = self.e.add(1);
            return;
        }
        let size = self.len();
        let len = self.check_len(1, b"vector::_M_realloc_insert\0");
        let p = if len != 0 { operator_new(len * esz::<T>()) as *mut T } else { core::ptr::null_mut() };
        *p.add(size) = v;
        self.relocate(p, len, size + 1);
    }

    /// `assign(n, v)` (`_M_fill_assign`): a fresh block when `n` exceeds the
    /// capacity (new allocated, then the old freed), else filled in place.
    pub(crate) unsafe fn assign(&mut self, n: usize, v: T) {
        if n > self.cap() {
            if n > isize::MAX as usize / esz::<T>() {
                throw_length_error(b"cannot create std::vector larger than max_size()\0".as_ptr());
            }
            let p = if n != 0 { operator_new(n * esz::<T>()) as *mut T } else { core::ptr::null_mut() };
            for i in 0..n {
                *p.add(i) = v;
            }
            self.free();
            self.b = p;
            self.e = p.add(n);
            self.c = p.add(n);
            return;
        }
        for i in 0..n {
            *self.b.add(i) = v;
        }
        self.e = self.b.add(n);
    }

    /// `reserve(n)`.
    pub(crate) unsafe fn reserve(&mut self, n: usize) {
        if n > isize::MAX as usize / esz::<T>() {
            throw_length_error(b"vector::reserve\0".as_ptr());
        }
        if self.cap() < n {
            let size = self.len();
            let p = operator_new(n * esz::<T>()) as *mut T;
            self.relocate(p, n, size);
        }
    }
}

/// An owned `std::vector<T>` on the Rust stack, freed on drop (also on unwind).
#[repr(transparent)]
pub(crate) struct OwnedVec<T: Copy>(pub Vec3<T>);
impl<T: Copy> OwnedVec<T> {
    pub(crate) fn new() -> Self {
        OwnedVec(Vec3::EMPTY)
    }
}
impl<T: Copy> Drop for OwnedVec<T> {
    fn drop(&mut self) {
        unsafe { self.0.free() }
    }
}
