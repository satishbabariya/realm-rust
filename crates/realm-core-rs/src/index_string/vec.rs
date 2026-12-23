//! `std::vector<T>` (trivially copyable `T`) operations as libstdc++ performs
//! them: growth by `_M_realloc_insert` (double, at least one), `reserve`
//! allocating exactly the request, and sized `operator delete`.

use crate::abi::layout as L;
use crate::cxx::operator_new;
use core::ptr::null_mut;

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete_sized(p: *mut u8, n: usize);
}
extern "C-unwind" {
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(msg: *const u8) -> !;
}

/// The three pointers of a libstdc++ `std::vector<T>`.
#[repr(C)]
pub(crate) struct CVec<T: Copy> {
    pub(crate) begin: *mut T,
    pub(crate) end: *mut T,
    pub(crate) cap: *mut T,
}
const _: () = assert!(core::mem::size_of::<CVec<u64>>() == L::StdVector_SIZE);

impl<T: Copy> CVec<T> {
    pub(crate) const fn new() -> Self {
        CVec { begin: null_mut(), end: null_mut(), cap: null_mut() }
    }

    const MAX: usize = isize::MAX as usize / core::mem::size_of::<T>();

    #[inline]
    pub(crate) unsafe fn len(&self) -> usize {
        if self.begin.is_null() {
            0
        } else {
            self.end.offset_from(self.begin) as usize
        }
    }

    #[inline]
    pub(crate) unsafe fn capacity(&self) -> usize {
        if self.begin.is_null() {
            0
        } else {
            self.cap.offset_from(self.begin) as usize
        }
    }

    #[inline]
    pub(crate) unsafe fn is_empty(&self) -> bool {
        self.begin == self.end
    }

    pub(crate) unsafe fn as_mut_slice<'a>(&mut self) -> &'a mut [T] {
        if self.begin.is_null() {
            &mut []
        } else {
            core::slice::from_raw_parts_mut(self.begin, self.len())
        }
    }

    #[inline]
    pub(crate) unsafe fn at(&self, i: usize) -> T {
        *self.begin.add(i)
    }

    pub(crate) unsafe fn free_storage(&mut self) {
        if !self.begin.is_null() {
            operator_delete_sized(self.begin.cast(), self.capacity() * core::mem::size_of::<T>());
        }
    }

    /// `push_back` / `emplace_back`
    pub(crate) unsafe fn push(&mut self, v: T) {
        if self.end != self.cap {
            self.end.write(v);
            self.end = self.end.add(1);
            return;
        }
        let sz = core::mem::size_of::<T>();
        let len = self.len();
        if len == Self::MAX {
            throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
        }
        let mut new_len = len + len.max(1);
        if new_len < len || new_len > Self::MAX {
            new_len = Self::MAX;
        }
        let p = if new_len != 0 { operator_new(new_len * sz) as *mut T } else { null_mut() };
        p.add(len).write(v);
        if len != 0 {
            core::ptr::copy_nonoverlapping(self.begin, p, len);
        }
        self.free_storage();
        self.begin = p;
        self.end = p.add(len + 1);
        self.cap = p.add(new_len);
    }

    /// `reserve(n)`
    pub(crate) unsafe fn reserve(&mut self, n: usize) {
        if n > Self::MAX {
            throw_length_error(c"vector::reserve".as_ptr().cast());
        }
        if self.capacity() >= n {
            return;
        }
        let len = self.len();
        let p = operator_new(n * core::mem::size_of::<T>()) as *mut T;
        if len != 0 {
            core::ptr::copy_nonoverlapping(self.begin, p, len);
        }
        self.free_storage();
        self.begin = p;
        self.end = p.add(len);
        self.cap = p.add(n);
    }

    /// `clear()`
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.end = self.begin;
    }

    /// `erase(begin() + from, end())`
    #[inline]
    pub(crate) unsafe fn truncate(&mut self, from: usize) {
        self.end = self.begin.add(from);
    }

    /// `erase(begin() + i)`
    pub(crate) unsafe fn erase_at(&mut self, i: usize) {
        let len = self.len();
        if i + 1 != len {
            core::ptr::copy(self.begin.add(i + 1), self.begin.add(i), len - i - 1);
        }
        self.end = self.end.sub(1);
    }

    /// `*this = std::move(other)`: the old storage is freed.
    pub(crate) unsafe fn move_assign(&mut self, other: &mut CVec<T>) {
        let old = CVec { begin: self.begin, end: self.end, cap: self.cap };
        self.begin = other.begin;
        self.end = other.end;
        self.cap = other.cap;
        other.begin = null_mut();
        other.end = null_mut();
        other.cap = null_mut();
        let mut old = old;
        old.free_storage();
        core::mem::forget(old);
    }
}

/// A vector local: storage freed at scope end and on unwind.
pub(crate) struct LocalVec<T: Copy>(pub(crate) CVec<T>);

impl<T: Copy> Drop for LocalVec<T> {
    fn drop(&mut self) {
        unsafe { self.0.free_storage() }
    }
}
