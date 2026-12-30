//! libstdc++'s `std::string` and `std::vector<T>` as typed Rust structs.
//!
//! Both live in C++-owned memory, so they have no `Drop`: whoever owns one
//! destroys it with the C++-matching helper (`unicode::std_string_dispose`,
//! `operator_delete` of the vector's buffer) at the point the C++ would.
//!
//! A shared reference to either type is a promise that the object is
//! constructed: its pointers describe live storage. Every way to get one
//! from a raw pointer is `unsafe` and carries that obligation, so reading
//! through a reference is safe.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::ffi::CStr;
use core::mem::{align_of, offset_of, size_of, ManuallyDrop, MaybeUninit};
use core::ops::{Deref, DerefMut};
use core::ptr::{null_mut, NonNull};

use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new};

extern "C-unwind" {
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
}

/// libstdc++'s `std::__cxx11::basic_string<char>`: the data pointer, the
/// length, then 16 bytes that hold either the local (SSO) buffer or the heap
/// capacity. The data is NUL-terminated.
#[repr(C)]
pub struct StdString {
    ptr: *mut u8,
    len: usize,
    /// The local buffer or the heap capacity: only some bytes are written
    /// (a short string's characters and NUL, or the capacity word).
    buf: core::mem::MaybeUninit<[u64; 2]>,
}
const _: () = assert!(size_of::<StdString>() == L::StdString_SIZE);
const _: () = assert!(offset_of!(StdString, ptr) == L::StdString_ptr);
const _: () = assert!(offset_of!(StdString, len) == L::StdString_len);
const _: () = assert!(offset_of!(StdString, buf) == L::StdString_local_buf);

impl StdString {
    /// The string's bytes, without the terminating NUL.
    pub(crate) fn as_bytes(&self) -> &[u8] {
        // SAFETY: `self` is a constructed string (the type's invariant), so
        // `ptr` points to `len` initialized bytes that live as long as it.
        unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
    }

    /// The string's bytes, without the terminating NUL.
    pub(crate) fn as_bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `as_bytes`; `&mut self` makes the access unique.
        unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    /// `c_str()`: ends at the first NUL.
    pub(crate) fn c_str(&self) -> &CStr {
        // SAFETY: a NUL follows the bytes, and `self` borrows them.
        unsafe { CStr::from_ptr(self.ptr.cast()) }
    }

    /// `data()`: the bytes and the NUL after them.
    pub(crate) fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr
    }

    /// The local buffer, which has room for 15 characters and the NUL.
    ///
    /// # Safety
    /// `this` must be writable.
    unsafe fn local_buf(this: *mut Self) -> *mut u8 {
        // SAFETY: same contract.
        unsafe { (&raw mut (*this).buf).cast() }
    }

    /// Constructs a string of `len` bytes, all zero. If they do not fit in the
    /// string, they go in a new block with room for `heap_capacity`.
    ///
    /// # Safety
    /// `this` must be writable, and `heap_capacity` not less than `len`.
    unsafe fn construct(this: *mut Self, len: usize, heap_capacity: usize) -> *mut u8 {
        // SAFETY: same contract, so either buffer has room for the NUL too.
        unsafe {
            let ptr = if len <= L::StdString_local_capacity {
                Self::local_buf(this)
            } else {
                let block = operator_new(heap_capacity + 1); // Throws
                (&raw mut (*this).buf).cast::<usize>().write(heap_capacity);
                block
            };
            ptr.write_bytes(0, len + 1);
            (&raw mut (*this).ptr).write(ptr);
            (&raw mut (*this).len).write(len);
            ptr
        }
    }

    /// `std::string(const char*, size_t)`: a heap buffer has no spare capacity.
    ///
    /// # Safety
    /// `this` must be writable. The string must stay in place.
    pub(crate) unsafe fn construct_from(this: *mut Self, bytes: &[u8]) {
        // SAFETY: same contract. The new buffer has room for `bytes`.
        unsafe {
            let ptr = Self::construct(this, bytes.len(), bytes.len()); // Throws
            ptr.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
        }
    }

    /// `lhs + rhs` (GCC 13 `__str_concat`): reserves the sum, then appends both.
    ///
    /// # Safety
    /// `this` must be writable. The string must stay in place.
    pub(crate) unsafe fn construct_concat(this: *mut Self, lhs: &[u8], rhs: &[u8]) {
        // SAFETY: same contract. An empty string needs no memory, so it also needs no
        // destructor if the reservation throws.
        unsafe {
            Self::construct_from(this, b"");
            (*this).reserve(lhs.len() + rhs.len()); // Throws
            (*this).append(lhs);
            (*this).append(rhs);
        }
    }

    /// `std::string s; s.resize(len);`: a heap buffer has at least double the
    /// capacity of the local one.
    ///
    /// # Safety
    /// `this` must be writable. The string must stay in place.
    pub(crate) unsafe fn construct_resized<'a>(this: *mut Self, len: usize) -> &'a mut [u8] {
        let capacity = len.max(2 * L::StdString_local_capacity);
        // SAFETY: same contract. The buffer has `len` initialized bytes.
        unsafe { core::slice::from_raw_parts_mut(Self::construct(this, len, capacity), len) } // Throws
    }

    /// `basic_string(basic_string&&)`: takes a heap buffer, or copies a local one. `src`
    /// is left empty.
    ///
    /// # Safety
    /// `this` must be writable, and `src` constructed. Both must stay in place.
    pub(crate) unsafe fn move_construct(this: *mut Self, src: *mut Self) {
        // SAFETY: same contract. A local buffer has room for the NUL too.
        unsafe {
            let (src_local, len) = (Self::local_buf(src), (*src).len);
            if (*src).ptr == src_local {
                let local = Self::local_buf(this);
                local.copy_from_nonoverlapping(src_local, len + 1);
                (&raw mut (*this).ptr).write(local);
            } else {
                (&raw mut (*this).ptr).write((*src).ptr);
                let capacity = (&raw const (*src).buf).cast::<usize>().read();
                (&raw mut (*this).buf).cast::<usize>().write(capacity);
            }
            (&raw mut (*this).len).write(len);
            (*src).ptr = src_local;
            (*src).len = 0;
            src_local.write(0);
        }
    }

    /// `~basic_string()`.
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract. The capacity is set when the buffer is not local.
        unsafe {
            let ptr = (*this).ptr;
            if ptr != Self::local_buf(this) {
                operator_delete(ptr, (&raw const (*this).buf).cast::<usize>().read() + 1);
            }
        }
    }
}

/// The members that change a string grow it as libstdc++ does, because the sequence of
/// allocations can reach the file. A string must stay in place.
impl StdString {
    fn is_local(&self) -> bool {
        self.ptr.cast_const() == (&raw const self.buf).cast()
    }

    /// `capacity()`.
    pub(crate) fn capacity(&self) -> usize {
        if self.is_local() {
            L::StdString_local_capacity
        } else {
            // SAFETY: the word is set when the buffer is not local.
            unsafe { (&raw const self.buf).cast::<usize>().read() }
        }
    }

    /// Makes the string `len` bytes long.
    ///
    /// # Safety
    /// They must fit in the buffer and be initialized.
    pub(crate) unsafe fn set_len(&mut self, len: usize) {
        self.len = len;
        // SAFETY: a buffer has room for the NUL after its capacity.
        unsafe { self.ptr.add(len).write(0) };
    }

    /// `_M_create`: a new buffer for `len` bytes. If the string grows, the new capacity is at
    /// least double the old one.
    fn create(&self, len: usize) -> (*mut u8, usize) {
        let old = self.capacity();
        let capacity = if len > old { len.max(2 * old) } else { len };
        // SAFETY: any size can be asked for.
        (unsafe { operator_new(capacity + 1) }, capacity) // Throws
    }

    /// Frees the buffer and takes the new one.
    ///
    /// # Safety
    /// `new` must be from [`Self::create`]. The caller then sets the length.
    unsafe fn replace_buffer(&mut self, new: (*mut u8, usize)) {
        // SAFETY: the string is constructed. The new buffer is not local, so its capacity is
        // stored.
        unsafe {
            Self::destroy(self);
            self.ptr = new.0;
            (&raw mut self.buf).cast::<usize>().write(new.1);
        }
    }

    /// `_M_replace(pos, removed, src)`: puts `src` where `removed` bytes were. Panics if there
    /// are fewer bytes.
    fn replace(&mut self, pos: usize, removed: usize, src: &[u8]) {
        let tail = self.as_bytes()[pos..][removed..].len();
        let len = pos + src.len() + tail;
        // SAFETY: both parts fit in the buffer that is written, which has room for `len` bytes.
        // `src` is not part of the string, which is borrowed mutably.
        unsafe {
            if len <= self.capacity() {
                self.ptr.add(pos + src.len()).copy_from(self.ptr.add(pos + removed), tail);
                self.ptr.add(pos).copy_from(src.as_ptr(), src.len());
            } else {
                let new = self.create(len); // Throws
                new.0.copy_from_nonoverlapping(self.ptr, pos);
                new.0.add(pos).copy_from_nonoverlapping(src.as_ptr(), src.len());
                new.0.add(pos + src.len()).copy_from_nonoverlapping(self.ptr.add(pos + removed), tail);
                self.replace_buffer(new);
            }
            self.set_len(len);
        }
    }

    /// `append(src)`.
    pub(crate) fn append(&mut self, src: &[u8]) {
        self.replace(self.len, 0, src); // Throws
    }

    /// `push_back(c)`.
    pub(crate) fn push(&mut self, c: u8) {
        self.append(&[c]); // Throws
    }

    /// `insert(0, src)`.
    pub(crate) fn prepend(&mut self, src: &[u8]) {
        self.replace(0, 0, src); // Throws
    }

    /// `assign(src)` or `= string_view`.
    pub(crate) fn assign(&mut self, src: &[u8]) {
        self.replace(0, self.len, src); // Throws
    }

    /// `= src`.
    pub(crate) fn copy_assign(&mut self, src: &StdString) {
        self.assign(src.as_bytes()); // Throws
    }

    /// `clear()`: keeps the buffer.
    pub(crate) fn clear(&mut self) {
        // SAFETY: no byte is needed.
        unsafe { self.set_len(0) }
    }

    /// `reserve(capacity)`.
    pub(crate) fn reserve(&mut self, capacity: usize) {
        if capacity > self.capacity() {
            let new = self.create(capacity); // Throws
            // SAFETY: the new buffer has room for the bytes.
            unsafe {
                new.0.copy_from_nonoverlapping(self.ptr, self.len);
                self.replace_buffer(new);
                self.set_len(self.len);
            }
        }
    }

    /// `resize(len, c)`.
    pub(crate) fn resize(&mut self, len: usize, c: u8) {
        let old_len = self.len;
        self.reserve(len); // Throws
        // SAFETY: the buffer has room for `len` bytes, and the new ones are written.
        unsafe {
            if len > old_len {
                self.ptr.add(old_len).write_bytes(c, len - old_len);
            }
            self.set_len(len);
        }
    }

    /// `= std::move(src)`: takes a heap buffer, and gives `src` the old one if that is on the
    /// heap too. A local buffer is copied. `src` is left empty.
    pub(crate) fn move_assign(&mut self, src: &mut StdString) {
        if src.is_local() {
            self.assign(src.as_bytes());
        } else if self.is_local() {
            // SAFETY: the local buffer needs no destructor.
            unsafe { Self::move_construct(self, src) }
        } else {
            // Neither string points to itself.
            core::mem::swap(self, src);
        }
        src.clear();
    }
}

/// libstdc++'s `std::vector<T>`: begin, end and end-of-storage pointers.
/// An empty vector that never allocated holds three nulls.
#[repr(C)]
pub struct StdVec<T> {
    pub(crate) begin: *mut T,
    pub(crate) end: *mut T,
    pub(crate) cap: *mut T,
}
const _: () = assert!(size_of::<StdVec<u8>>() == L::StdVector_SIZE);
const _: () = assert!(offset_of!(StdVec<u8>, begin) == L::StdVector_start);
const _: () = assert!(offset_of!(StdVec<u8>, end) == L::StdVector_finish);
const _: () = assert!(offset_of!(StdVec<u8>, cap) == L::StdVector_end_of_storage);

impl<T> StdVec<T> {
    /// The value-initialized vector: no buffer.
    pub(crate) const EMPTY: Self = StdVec { begin: null_mut(), end: null_mut(), cap: null_mut() };

    /// A vector over `[begin, cap)` with `[begin, end)` constructed.
    ///
    /// # Safety
    ///
    /// `begin`, `end` and `cap` are all null, or `begin <= end <= cap` lie in
    /// one `operator new` block of `cap - begin` elements whose first
    /// `end - begin` elements are constructed and owned by the new vector.
    pub(crate) const unsafe fn from_raw_parts(begin: *mut T, end: *mut T, cap: *mut T) -> Self {
        StdVec { begin, end, cap }
    }
    pub(crate) fn begin(&self) -> *mut T {
        self.begin
    }
    pub(crate) fn end(&self) -> *mut T {
        self.end
    }
    pub(crate) fn len(&self) -> usize {
        (self.end as usize - self.begin as usize) / size_of::<T>()
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.begin == self.end
    }
    /// Whether `end == cap`, so the next insertion reallocates.
    pub(crate) fn is_full(&self) -> bool {
        self.end == self.cap
    }
    /// The buffer's size in bytes (`cap - begin`), as `_M_deallocate` frees it.
    pub(crate) fn capacity_bytes(&self) -> usize {
        self.cap as usize - self.begin as usize
    }
    pub(crate) fn as_slice(&self) -> &[T] {
        if self.begin.is_null() {
            return &[];
        }
        // SAFETY: the type's invariant: `[begin, end)` are constructed
        // elements of this vector's live buffer.
        unsafe { core::slice::from_raw_parts(self.begin, self.len()) }
    }
    pub(crate) fn as_mut_slice(&mut self) -> &mut [T] {
        if self.begin.is_null() {
            return &mut [];
        }
        // SAFETY: as in `as_slice`; `&mut self` makes the access unique.
        unsafe { core::slice::from_raw_parts_mut(self.begin, self.len()) }
    }
    /// Marks one more element, already constructed at `end`, as part of the
    /// vector.
    ///
    /// # Safety
    ///
    /// `end < cap`, and an element was constructed at `end`.
    pub(crate) unsafe fn grow_by_one(&mut self) {
        // SAFETY: the caller guarantees `end < cap`, so `end + 1` stays in
        // (or one past) the buffer.
        self.end = unsafe { self.end.add(1) };
    }
}

/// A type whose values can move in memory, as Rust moves them. A [`StdString`] can't,
/// because it can point to itself.
///
/// # Safety
/// No part of a value may point to another part of it.
pub(crate) unsafe trait Movable {}
// SAFETY: a copy of a value is a value.
unsafe impl<T: Copy> Movable for T {}

/// The members that allocate do it as libstdc++ does, because the sequence of allocations
/// can reach the file. None of them destroys an element.
impl<T: Movable> StdVec<T> {
    pub(crate) fn capacity(&self) -> usize {
        self.capacity_bytes() / size_of::<T>()
    }

    /// An empty vector with a buffer for `capacity` elements.
    fn with_capacity(capacity: usize) -> Self {
        const { assert!(align_of::<T>() <= 16) };
        // SAFETY: `operator new` aligns the buffer for the elements.
        unsafe {
            let begin = operator_new(capacity * size_of::<T>()).cast::<T>(); // Throws
            StdVec::from_raw_parts(begin, begin, begin.add(capacity))
        }
    }

    /// A copy of `values`, in a buffer of that size.
    pub(crate) fn copy_of(values: &[T]) -> Self
    where
        T: Copy,
    {
        if values.is_empty() {
            return Self::EMPTY;
        }
        let mut copy = Self::with_capacity(values.len()); // Throws
        // SAFETY: the new buffer has room for the values.
        unsafe { copy.begin.copy_from_nonoverlapping(values.as_ptr(), values.len()) };
        copy.end = copy.cap;
        copy
    }

    /// Moves the elements to the buffer of `grown`, which is empty, then frees the old one.
    fn move_to(&mut self, mut grown: Self) {
        let len = self.len();
        assert!(len <= grown.capacity());
        if len != 0 {
            // SAFETY: the new buffer has room for the elements, which can move.
            unsafe { grown.begin.copy_from_nonoverlapping(self.begin, len) };
        }
        grown.end = grown.begin.wrapping_add(len);
        self.free();
        *self = grown;
    }

    /// Frees the buffer. The vector is then empty.
    pub(crate) fn free(&mut self) {
        let old = core::mem::replace(self, Self::EMPTY);
        if !old.begin.is_null() {
            // SAFETY: the buffer is from `operator new`, with this size.
            unsafe { operator_delete(old.begin.cast(), old.capacity_bytes()) }
        }
    }

    /// `push_back`: a full vector gets a new buffer of double the size.
    pub(crate) fn push(&mut self, value: T) {
        self.emplace_back(|| value); // Throws
    }

    /// `emplace_back`: a new buffer is allocated before `make` makes the element.
    pub(crate) fn emplace_back(&mut self, make: impl FnOnce() -> T) -> &mut T {
        if self.is_full() {
            let len = self.len();
            let grown = LocalVec(Self::with_capacity(len + len.max(1))); // Throws
            // SAFETY: the new buffer has room for one more element than there are.
            unsafe { grown.0.begin.add(len).write(make()) }; // Throws
            self.move_to(grown.into_inner());
        } else {
            // SAFETY: the vector is not full, so there is room for one more at its end.
            unsafe { self.end.write(make()) }; // Throws
        }
        // SAFETY: the new element is at the end, where the vector has room for it.
        unsafe {
            self.grow_by_one();
            &mut *self.end.sub(1)
        }
    }

    /// Gives a full vector the buffer that [`Self::push`] would give it. The next `push` then
    /// allocates nothing.
    pub(crate) fn reserve_one(&mut self) {
        if self.is_full() {
            let len = self.len();
            self.move_to(Self::with_capacity(len + len.max(1))); // Throws
        }
    }

    /// `insert(begin() + ndx, value)`: a full vector gets a new buffer of double the size.
    pub(crate) fn insert(&mut self, ndx: usize, value: T) {
        let last = self.len();
        assert!(ndx <= last);
        self.push(value); // Throws
        self.as_mut_slice()[ndx..].rotate_right(1);
    }

    /// `pop_back`, which here returns the element.
    pub(crate) fn pop(&mut self) -> Option<T> {
        if self.is_empty() {
            return None;
        }
        self.end = self.end.wrapping_sub(1);
        // SAFETY: this was the last element. The vector does not use it again.
        Some(unsafe { self.end.read() })
    }

    /// `reserve`: a new buffer has room for exactly `capacity` elements.
    pub(crate) fn reserve(&mut self, capacity: usize) {
        if capacity > isize::MAX as usize / size_of::<T>() {
            // SAFETY: the message is a C string.
            unsafe { throw_length_error(c"vector::reserve".as_ptr().cast()) }
        }
        if self.capacity() < capacity {
            self.move_to(Self::with_capacity(capacity)); // Throws
        }
    }

    /// `erase(begin() + len, end())`. Panics if there are fewer elements.
    pub(crate) fn truncate(&mut self, len: usize) {
        assert!(len <= self.len());
        self.end = self.begin.wrapping_add(len);
    }

    /// `clear()`: keeps the buffer.
    pub(crate) fn clear(&mut self) {
        self.end = self.begin;
    }

    /// `resize`: the new elements are copies of `value`. If they don't fit, the new buffer
    /// has room for double the elements, or for `len` if that is more.
    pub(crate) fn resize(&mut self, len: usize, value: T)
    where
        T: Copy,
    {
        let old_len = self.len();
        if len <= old_len {
            self.truncate(len);
            return;
        }
        if len > self.capacity() {
            self.move_to(Self::with_capacity(len.max(2 * old_len))); // Throws
        }
        self.fill_to(len, value);
    }

    /// `assign`: the elements are `len` copies of `value`. A new buffer has room for exactly
    /// those.
    pub(crate) fn assign(&mut self, len: usize, value: T)
    where
        T: Copy,
    {
        self.clear();
        if len > self.capacity() {
            self.move_to(Self::with_capacity(len)); // Throws
        }
        self.fill_to(len, value);
    }

    /// Adds copies of `value` until there are `len` elements. The buffer must have room.
    fn fill_to(&mut self, len: usize, value: T)
    where
        T: Copy,
    {
        assert!(len <= self.capacity());
        for i in self.len()..len {
            // SAFETY: the buffer has room for `len` elements.
            unsafe { self.begin.add(i).write(value) };
        }
        self.end = self.begin.wrapping_add(len);
    }

    /// `erase(remove_if(begin(), end(), !keep), end())`
    pub(crate) fn retain(&mut self, keep: impl Fn(&T) -> bool)
    where
        T: Copy,
    {
        let values = self.as_mut_slice();
        let mut kept = 0;
        for ndx in 0..values.len() {
            if keep(&values[ndx]) {
                values[kept] = values[ndx];
                kept += 1;
            }
        }
        self.truncate(kept);
    }

    /// `erase(begin() + ndx)`. Panics if there is no such element.
    pub(crate) fn erase(&mut self, ndx: usize)
    where
        T: Copy,
    {
        self.as_mut_slice().copy_within(ndx + 1.., ndx);
        self.end = self.end.wrapping_sub(1);
    }
}

/// A [`StdVec`] in a C++ object that other pointers reach while a shared reference to it exists.
/// It makes the promises of [`StdVec`]. No method returns a reference into the vector, so it can
/// change between any two calls.
#[repr(transparent)]
pub struct VecCell<T>(UnsafeCell<StdVec<T>>);

impl<T: Copy> VecCell<T> {
    pub(crate) const fn new() -> Self {
        VecCell(UnsafeCell::new(StdVec::EMPTY))
    }

    fn vec(&self) -> &StdVec<T> {
        // SAFETY: the vector is constructed. The callers copy from it, which changes nothing.
        unsafe { &*self.0.get() }
    }

    /// Runs `change`. Changing a vector of values that are `Copy` runs no other code that could
    /// reach it.
    fn change<R>(&self, change: impl FnOnce(&mut StdVec<T>) -> R) -> R {
        // SAFETY: the vector is constructed, and used in no other way until `change` returns.
        change(unsafe { &mut *self.0.get() })
    }

    pub(crate) fn len(&self) -> usize {
        self.vec().len()
    }

    /// The element at `ndx`, which must exist.
    pub(crate) fn at(&self, ndx: usize) -> T {
        self.vec().as_slice()[ndx]
    }

    pub(crate) fn get(&self, ndx: usize) -> Option<T> {
        self.vec().as_slice().get(ndx).copied()
    }

    /// Copies of the elements. It ends at the length at the time of each step.
    pub(crate) fn iter(&self) -> impl Iterator<Item = T> + '_ {
        (0..).map_while(|ndx| self.get(ndx))
    }

    pub(crate) fn set(&self, ndx: usize, value: T) {
        self.replace(ndx, value);
    }

    /// `push_back`
    pub(crate) fn push(&self, value: T) {
        self.change(|vec| vec.push(value)); // Throws
    }

    /// `pop_back`, which here returns the element.
    pub(crate) fn pop(&self) -> Option<T> {
        self.change(StdVec::pop)
    }

    pub(crate) fn capacity(&self) -> usize {
        self.vec().capacity()
    }

    pub(crate) fn reserve(&self, capacity: usize) {
        self.change(|vec| vec.reserve(capacity)) // Throws
    }

    /// Sets the element at `ndx` and returns the old one.
    pub(crate) fn replace(&self, ndx: usize, value: T) -> T {
        self.change(|vec| core::mem::replace(&mut vec.as_mut_slice()[ndx], value))
    }

    pub(crate) fn clear(&self) {
        self.change(StdVec::clear)
    }

    /// `erase(begin() + ndx)`. Panics if there is no such element.
    pub(crate) fn erase(&self, ndx: usize) {
        self.change(|vec| vec.erase(ndx))
    }

    pub(crate) fn resize(&self, len: usize, value: T) {
        self.change(|vec| vec.resize(len, value)) // Throws
    }

    /// Makes a vector without a buffer a copy of `other`. The new buffer has no spare room.
    pub(crate) fn copy_from(&self, other: &Self) {
        assert!(self.vec().capacity() == 0);
        // Throws
        self.change(|vec| {
            vec.reserve(other.len());
            other.iter().for_each(|value| vec.push(value));
        });
    }

    /// `~vector()`. The vector is then empty.
    pub(crate) fn free(&self) {
        self.change(StdVec::free)
    }

    /// Moves the vector out. This is then empty.
    pub(crate) fn take(&self) -> LocalVec<T> {
        self.change(|vec| LocalVec(core::mem::replace(vec, StdVec::EMPTY)))
    }

    /// The move assignment: frees the buffer of this and takes that of `other`.
    pub(crate) fn move_from(&self, other: LocalVec<T>) {
        let old = self.change(|vec| LocalVec(core::mem::replace(vec, other.into_inner())));
        drop(old);
    }

    pub(crate) fn as_ptr(&self) -> *mut StdVec<T> {
        self.0.get()
    }
}

/// libstdc++'s `std::vector<bool>`, which stores bits in words. All words of the buffer are
/// initialized, unlike in C++.
#[repr(C)]
pub struct BitVec {
    begin: *mut u64,
    /// Always 0.
    begin_bit: u32,
    /// The word after the last whole one, and the number of bits in that.
    end: *mut u64,
    end_bit: u32,
    cap: *mut u64,
}
const _: () = assert!(size_of::<BitVec>() == L::StdVectorBool_SIZE);

impl BitVec {
    pub(crate) const EMPTY: Self =
        BitVec { begin: null_mut(), begin_bit: 0, end: null_mut(), end_bit: 0, cap: null_mut() };

    pub(crate) fn len(&self) -> usize {
        (self.end.addr() - self.begin.addr()) * 8 + self.end_bit as usize
    }

    /// All words of the buffer.
    fn words(&mut self) -> &mut [u64] {
        if self.begin.is_null() {
            return &mut [];
        }
        // SAFETY: the buffer has these words, which are initialized.
        unsafe { core::slice::from_raw_parts_mut(self.begin, (self.cap.addr() - self.begin.addr()) / 8) }
    }

    fn set_len(&mut self, len: usize) {
        self.end = self.begin.wrapping_add(len / 64);
        self.end_bit = (len % 64) as u32;
    }

    /// The bit at `ndx`. Panics if the buffer has no such bit, but not if it is after the end.
    pub(crate) fn get(&mut self, ndx: usize) -> bool {
        self.words()[ndx / 64] >> (ndx % 64) & 1 != 0
    }

    /// `v[0]`
    ///
    /// # Safety
    /// The vector must have a bit. Its other words can be uninitialized.
    pub(crate) unsafe fn first(&self) -> bool {
        // SAFETY: same contract.
        unsafe { *self.begin & 1 != 0 }
    }

    /// Sets the bit at `ndx`, and panics as [`Self::get`] does.
    pub(crate) fn set(&mut self, ndx: usize, value: bool) {
        let word = &mut self.words()[ndx / 64];
        *word = *word & !(1 << (ndx % 64)) | u64::from(value) << (ndx % 64);
    }

    /// `clear()`: keeps the buffer.
    pub(crate) fn clear(&mut self) {
        self.set_len(0);
    }

    /// `assign(size(), false)`: libstdc++ clears the whole buffer.
    pub(crate) fn fill_false(&mut self) {
        self.words().fill(0);
    }

    /// `resize(len)`: the new bits are 0. If they don't fit, the new buffer has room for double
    /// the bits, or for `len` if that is more.
    pub(crate) fn resize(&mut self, len: usize) {
        let old_len = self.len();
        let capacity = (self.cap.addr() - self.begin.addr()) * 8;
        if len > capacity {
            let words = len.max(2 * old_len).div_ceil(64);
            let mut buffer = StdVec::<u64>::with_capacity(words); // Throws
            buffer.fill_to(words, 0);
            buffer.as_mut_slice()[..capacity / 64].copy_from_slice(self.words());
            self.free();
            (self.begin, self.cap) = (buffer.begin, buffer.cap);
        }
        for ndx in old_len..len {
            self.set(ndx, false);
        }
        self.set_len(len);
    }

    /// `~vector()`. The vector is then empty.
    pub(crate) fn free(&mut self) {
        let old = core::mem::replace(self, Self::EMPTY);
        StdVec { begin: old.begin, end: old.begin, cap: old.cap }.free();
    }
}

/// A `std::vector<T>` that Rust owns: it frees its buffer when dropped. The elements
/// are not destroyed.
#[repr(transparent)]
pub(crate) struct LocalVec<T: Movable>(pub(crate) StdVec<T>);

// SAFETY: a vector has pointers only to its buffer.
unsafe impl<T: Movable> Movable for LocalVec<T> {}

impl<T: Movable> LocalVec<T> {
    pub(crate) const fn new() -> Self {
        LocalVec(StdVec::EMPTY)
    }

    /// `push_back`.
    pub(crate) fn push(&mut self, value: T) {
        self.0.push(value); // Throws
    }

    /// `emplace_back`, as [`StdVec::emplace_back`].
    pub(crate) fn emplace_back(&mut self, make: impl FnOnce() -> T) -> &mut T {
        self.0.emplace_back(make) // Throws
    }

    pub(crate) fn reserve(&mut self, capacity: usize) {
        self.0.reserve(capacity); // Throws
    }

    /// `clear()`: keeps the buffer.
    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    pub(crate) fn pop(&mut self) -> Option<T> {
        self.0.pop()
    }

    /// Gives up the ownership of the buffer.
    pub(crate) fn into_inner(mut self) -> StdVec<T> {
        core::mem::replace(&mut self.0, StdVec::EMPTY)
    }
}

impl<T: Movable> Deref for LocalVec<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        self.0.as_slice()
    }
}

impl<T: Movable> DerefMut for LocalVec<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        self.0.as_mut_slice()
    }
}

impl<T: Movable> Drop for LocalVec<T> {
    fn drop(&mut self) {
        self.0.free();
    }
}

/// A `std::vector<T>` that destroys its elements, from the first to the last, and then frees its
/// buffer.
#[repr(transparent)]
pub(crate) struct OwnedVec<T: Movable>(StdVec<T>);

impl<T: Movable> OwnedVec<T> {
    pub(crate) const fn new() -> Self {
        OwnedVec(StdVec::EMPTY)
    }

    /// `clear()`: destroys the elements, from the first to the last, and keeps the buffer.
    pub(crate) fn clear(&mut self) {
        self.shrink(0);
    }

    /// `erase(begin() + len, end())`
    fn shrink(&mut self, len: usize) {
        let removed: *mut [T] = &raw mut self.0.as_mut_slice()[len..];
        self.0.truncate(len);
        // SAFETY: the elements are constructed, and the vector does not have them anymore.
        unsafe { core::ptr::drop_in_place(removed) };
    }

    /// `erase(remove_if(begin(), end(), !keep), end())`: destroys those that are removed from the
    /// first to the last.
    pub(crate) fn retain(&mut self, keep: impl Fn(&T) -> bool) {
        let (first, len) = (self.0.begin, self.0.len());
        // If anything unwinds, the vector is empty, and the elements are leaked.
        self.0.truncate(0);
        let mut kept = 0;
        for ndx in 0..len {
            // SAFETY: each element is constructed, and is either moved to a place before it, which has no
            // element anymore, or destroyed.
            unsafe {
                let value = first.add(ndx);
                if keep(&*value) {
                    first.add(kept).copy_from(value, 1);
                    kept += 1;
                } else {
                    value.drop_in_place();
                }
            }
        }
        self.0.end = first.wrapping_add(kept);
    }
}

impl<T: Movable> Deref for OwnedVec<T> {
    type Target = StdVec<T>;
    fn deref(&self) -> &StdVec<T> {
        &self.0
    }
}

impl<T: Movable> DerefMut for OwnedVec<T> {
    fn deref_mut(&mut self) -> &mut StdVec<T> {
        &mut self.0
    }
}

impl<T: Movable> Drop for OwnedVec<T> {
    fn drop(&mut self) {
        // SAFETY: the elements are constructed, and not used again.
        unsafe { core::ptr::drop_in_place(self.0.as_mut_slice()) };
        self.0.free();
    }
}

/// A `std::string` that Rust owns, so it is destroyed when dropped. It must be constructed
/// where it stays, as part of a [`CxxBox`] for example.
#[repr(transparent)]
pub struct OwnedString(StdString);

impl OwnedString {
    /// `std::string(const char*, size_t)`.
    ///
    /// # Safety
    /// `this` must be writable. The string must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self, bytes: &[u8]) {
        // SAFETY: same contract.
        unsafe { StdString::construct_from(this.cast(), bytes) } // Throws
    }
}

impl Deref for OwnedString {
    type Target = StdString;
    fn deref(&self) -> &StdString {
        &self.0
    }
}

impl Drop for OwnedString {
    fn drop(&mut self) {
        // SAFETY: the string is constructed, and this is its only destruction.
        unsafe { StdString::destroy(&mut self.0) }
    }
}

/// An object from a C++ `new T`: its block has the size of `T`. Like a `Box`, it owns the
/// object, which never moves.
pub struct CxxBox<T>(NonNull<T>);

// SAFETY: a box is only the address of its object, which stays in place.
unsafe impl<T> Movable for CxxBox<T> {}

impl<T> CxxBox<T> {
    /// `new T(..)`, with `init` as the constructor.
    ///
    /// # Safety
    /// `init` must construct a `T` at its argument.
    pub(crate) unsafe fn construct(init: impl FnOnce(*mut T)) -> Self {
        const { assert!(align_of::<T>() <= 16 && size_of::<T>() != 0) };
        // SAFETY: `operator new` does not return null. The block is freed if `init` unwinds,
        // and has a `T` when it returns.
        unsafe {
            let block = operator_new(size_of::<T>()).cast::<MaybeUninit<T>>(); // Throws
            let block = CxxBox(NonNull::new_unchecked(block));
            init(block.0.as_ptr().cast()); // Throws
            CxxBox(ManuallyDrop::new(block).0.cast())
        }
    }

    /// The object at an address, or `None` for null.
    ///
    /// # Safety
    /// `object` must be null or a `T` from `new`, which this owns from now on.
    pub(crate) unsafe fn from_raw(object: *mut T) -> Option<Self> {
        NonNull::new(object).map(CxxBox)
    }

    /// The object, for a caller that deletes it.
    pub(crate) fn into_raw(self) -> *mut T {
        ManuallyDrop::new(self).0.as_ptr()
    }
}

impl<T: Movable> CxxBox<T> {
    pub(crate) fn new(value: T) -> Self {
        // SAFETY: this constructs the `T`, which can move.
        unsafe { Self::construct(|this| this.write(value)) } // Throws
    }
}

impl<T> Deref for CxxBox<T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the box owns a constructed object.
        unsafe { self.0.as_ref() }
    }
}

impl<T> DerefMut for CxxBox<T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as in `deref`. `&mut self` makes the access unique.
        unsafe { self.0.as_mut() }
    }
}

impl<T> Drop for CxxBox<T> {
    fn drop(&mut self) {
        // SAFETY: the box owns the object and its block, and is not used again.
        unsafe {
            self.0.drop_in_place();
            operator_delete(self.0.as_ptr().cast(), size_of::<T>());
        }
    }
}

/// `std::hash<std::string>()(data)`
pub(crate) fn std_hash(data: &[u8]) -> usize {
    extern "C" {
        #[link_name = "_ZSt11_Hash_bytesPKvmm"]
        fn hash_bytes(p: *const u8, len: usize, seed: usize) -> usize;
    }
    // SAFETY: the data has this length.
    unsafe { hash_bytes(data.as_ptr(), data.len(), 0xc70f6907) }
}
