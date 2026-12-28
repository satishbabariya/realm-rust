//! `object-store/index_set.cpp`: `_impl::ChunkedRangeVector` and `IndexSet`.
//!
//! `ChunkedRangeVector` is `std::vector<Chunk>` with
//! `Chunk { std::vector<std::pair<size_t, size_t>> data; size_t begin, end, count; }`
//! (48 bytes). Release build: `max_size` is 4096 / 16 = 256, `verify()` is
//! empty and the `REALM_ASSERT`s are compiled out. Every `std::vector`
//! operation is inlined in the oracle, so the libstdc++ rules are mirrored
//! here for heap fidelity: `_M_realloc_insert` growth (size + max(size, 1)),
//! exact-size `reserve`/`_M_default_append`/copy construction, buffers freed
//! by move assignment, and element-wise destruction order.
//!
//! The iterator (`MutableChunkedRangeVectorIterator`) is `{outer, end, inner}`
//! (24 bytes, trivially copyable), so it is passed and returned in memory.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::cxx::{operator_delete, operator_new};

const MAX_SIZE: usize = 4096 / 16;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Pair {
    first: usize,
    second: usize,
}
const _: () = assert!(core::mem::size_of::<Pair>() == 16);

/// The three words of a libstdc++ `std::vector<T>`.
#[repr(C)]
pub struct RawVec<T> {
    pub(crate) b: *mut T,
    pub(crate) e: *mut T,
    pub(crate) c: *mut T,
}
const _: () = assert!(core::mem::size_of::<RawVec<Pair>>() == 24);

#[repr(C)]
pub struct Chunk {
    data: RawVec<Pair>,
    begin: usize,
    end: usize,
    count: usize,
}
const _: () = assert!(core::mem::size_of::<Chunk>() == 48);

/// `MutableChunkedRangeVectorIterator<vector<Chunk>::iterator>`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Iter {
    outer: *mut Chunk,
    end: *mut Chunk,
    inner: *mut Pair,
}
const _: () = assert!(core::mem::size_of::<Iter>() == 24);

/// `IndexSet` / `ChunkedRangeVector`: just `m_data`.
pub type Set = RawVec<Chunk>;

use crate::query_engine::throw_length_error;

// ---- std::vector<T> mechanics -------------------------------------------------

impl<T> RawVec<T> {
    pub(crate) const fn null() -> Self {
        RawVec { b: core::ptr::null_mut(), e: core::ptr::null_mut(), c: core::ptr::null_mut() }
    }
    #[inline]
    pub(crate) fn len(&self) -> usize {
        (self.e as usize - self.b as usize) / core::mem::size_of::<T>()
    }
    #[inline]
    fn cap_bytes(&self) -> usize {
        self.c as usize - self.b as usize
    }
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.b == self.e
    }
    /// `max_size()`: `PTRDIFF_MAX / sizeof(T)`.
    const MAX: usize = isize::MAX as usize / core::mem::size_of::<T>();

    /// `_M_check_len(1, msg)`: the grown length for one more element.
    ///
    /// # Safety
    ///
    /// `self` is a valid vector: null, or an `operator_new` buffer with `b <= e <= c`. `msg` is NUL-terminated.
    unsafe fn grow_len(&self, msg: &'static [u8]) -> usize {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let size = self.len();
            if size == Self::MAX {
                throw_length_error(msg.as_ptr());
            }
            match size.checked_add(size.max(1)) {
                Some(n) if n <= Self::MAX => n,
                _ => Self::MAX,
            }
        }
    }
    /// Frees the buffer (`_M_deallocate`).
    ///
    /// # Safety
    ///
    /// `self` is a valid vector: null, or an `operator_new` buffer with `b <= e <= c`. The buffer is not used again.
    pub(crate) unsafe fn dealloc(&mut self) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            if !self.b.is_null() {
                operator_delete(self.b.cast(), self.cap_bytes());
            }
        }
    }
    /// `_M_realloc_insert(pos, v)`: new storage, `v` at `pos`, the old
    /// elements relocated around it, the old buffer freed. Returns the new
    /// element.
    ///
    /// # Safety
    ///
    /// `self` is a valid vector: null, or an `operator_new` buffer with `b <= e <= c`. `pos <= len()`.
    unsafe fn realloc_insert(&mut self, pos: usize, v: T) -> *mut T {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let len = self.grow_len(b"vector::_M_realloc_insert\0");
            let old = self.len();
            let nb = operator_new(len * core::mem::size_of::<T>()) as *mut T;
            nb.add(pos).write(v);
            core::ptr::copy_nonoverlapping(self.b, nb, pos);
            core::ptr::copy_nonoverlapping(self.b.add(pos), nb.add(pos + 1), old - pos);
            self.dealloc();
            self.b = nb;
            self.e = nb.add(old + 1);
            self.c = nb.add(len);
            nb.add(pos)
        }
    }
    /// `push_back` / `emplace_back` of a moved or trivially copied value.
    ///
    /// # Safety
    ///
    /// `self` is a valid vector (or a builder made by `Builder::new`).
    pub(crate) unsafe fn push(&mut self, v: T) -> *mut T {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            if self.e != self.c {
                self.e.write(v);
                self.e = self.e.add(1);
                self.e.sub(1)
            } else {
                let n = self.len();
                self.realloc_insert(n, v)
            }
        }
    }
    /// `insert(begin() + pos, v)` for a trivially relocatable value: shift the
    /// tail up in place, or reallocate. Returns the new element.
    ///
    /// # Safety
    ///
    /// `self` is a valid vector: null, or an `operator_new` buffer with `b <= e <= c`. `pos <= len()`.
    unsafe fn insert(&mut self, pos: usize, v: T) -> *mut T {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let n = self.len();
            if self.e != self.c {
                let p = self.b.add(pos);
                core::ptr::copy(p, p.add(1), n - pos);
                p.write(v);
                self.e = self.e.add(1);
                p
            } else {
                self.realloc_insert(pos, v)
            }
        }
    }
    /// `reserve(n)` on a vector that holds no elements.
    ///
    /// # Safety
    ///
    /// `self` is a valid vector: null, or an `operator_new` buffer with `b <= e <= c`. It is empty.
    pub(crate) unsafe fn reserve_empty(&mut self, n: usize) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            if n > Self::MAX {
                throw_length_error(b"vector::reserve\0".as_ptr());
            }
            if n * core::mem::size_of::<T>() > self.cap_bytes() {
                let nb = operator_new(n * core::mem::size_of::<T>()) as *mut T;
                self.dealloc();
                self.b = nb;
                self.e = nb;
                self.c = nb.add(n);
            }
        }
    }
}

/// `for (auto i : set.as_indexes()) f(i)`: every index of every range of
/// every chunk, in order.
///
/// # Safety
///
/// `set` points to a valid `IndexSet` that `f` does not change.
pub(crate) unsafe fn for_each_index(set: *const Set, mut f: impl FnMut(usize)) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut c = (*set).b as *const Chunk;
        while c != (*set).e as *const Chunk {
            let mut r = (*c).data.b as *const Pair;
            while r != (*c).data.e as *const Pair {
                for i in (*r).first..(*r).second {
                    f(i);
                }
                r = r.add(1);
            }
            c = c.add(1);
        }
    }
}

/// `for (auto [from, to] : set) if (!f(from, to)) break;`: every range of
/// every chunk, in order, until `f` returns false.
///
/// # Safety
/// `set` points at a valid `IndexSet`: its chunk vector and each chunk's
/// range vector are valid `[begin, end)` arrays. They stay valid for the
/// whole traversal; `f` must not modify or free the set.
pub(crate) unsafe fn for_each_range(set: *const Set, mut f: impl FnMut(usize, usize) -> bool) {
    // SAFETY: `set` is valid (caller contract).
    let (mut c, chunks_end) = unsafe { ((*set).b as *const Chunk, (*set).e as *const Chunk) };
    while !core::ptr::eq(c, chunks_end) {
        // SAFETY: `c` lies in `[begin, end)` of the chunk vector.
        let (mut r, ranges_end) = unsafe { ((*c).data.b as *const Pair, (*c).data.e as *const Pair) };
        while !core::ptr::eq(r, ranges_end) {
            // SAFETY: `r` lies in `[begin, end)` of this chunk's ranges.
            let (from, to) = unsafe { ((*r).first, (*r).second) };
            if !f(from, to) {
                return;
            }
            // SAFETY: `r` is below the end, so one step stays within the
            // array or reaches its end.
            r = unsafe { r.add(1) };
        }
        // SAFETY: as above, for the chunk vector.
        c = unsafe { c.add(1) };
    }
}

impl RawVec<Pair> {
    /// `erase(begin() + pos)`
    ///
    /// # Safety
    ///
    /// `self` is a valid vector: null, or an `operator_new` buffer with `b <= e <= c`. `pos < len()`.
    unsafe fn erase(&mut self, pos: usize) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let p = self.b.add(pos);
            core::ptr::copy(p.add(1), p, self.len() - pos - 1);
            self.e = self.e.sub(1);
        }
    }
    /// `std::vector<pair>(initializer_list{v})`: an exact one-element buffer.
    ///
    /// # Safety
    ///
    /// None beyond `operator_new` being callable (it may throw).
    unsafe fn one(v: Pair) -> Self {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let b = operator_new(16) as *mut Pair;
            b.write(v);
            RawVec { b, e: b.add(1), c: b.add(1) }
        }
    }
    /// The copy constructor: an exact-size buffer (none when empty).
    ///
    /// # Safety
    ///
    /// `self` is a valid vector: null, or an `operator_new` buffer with `b <= e <= c`.
    unsafe fn clone_exact(&self) -> Self {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let n = self.len();
            if n == 0 {
                return RawVec::null();
            }
            let b = operator_new(n * 16) as *mut Pair;
            core::ptr::copy_nonoverlapping(self.b, b, n);
            RawVec { b, e: b.add(n), c: b.add(n) }
        }
    }
    /// # Safety
    ///
    /// `self` is a valid vector: null, or an `operator_new` buffer with `b <= e <= c`. It is not empty.
    #[inline]
    unsafe fn back(&self) -> *mut Pair {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            self.e.sub(1)
        }
    }
}

impl Chunk {
    const fn zeroed() -> Self {
        Chunk { data: RawVec::null(), begin: 0, end: 0, count: 0 }
    }
}

/// `_Destroy(first, last)` over chunks: each chunk's buffer, in order.
///
/// # Safety
///
/// `p..e` is a range of constructed chunks, not used again.
unsafe fn destroy_chunks(mut p: *mut Chunk, e: *mut Chunk) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        while p != e {
            (*p).data.dealloc();
            p = p.add(1);
        }
    }
}

/// Drops a chunk vector (`~vector<Chunk>`) when a builder unwinds.
struct ChunkVecGuard(Set);
impl Drop for ChunkVecGuard {
    fn drop(&mut self) {
        // SAFETY: the guard owns what it releases until it is disarmed.
        unsafe {
            destroy_chunks(self.0.b, self.0.e);
            self.0.dealloc();
        }
    }
}

impl Set {
    /// `m_data.erase(it)`: the erased chunk's buffer is freed (by the move
    /// assignment over it, or by its destruction when it is last), the tail
    /// moves down. Returns the iterator at the same position.
    ///
    /// # Safety
    ///
    /// `self` is a valid `IndexSet`; `it` points to one of its chunks.
    unsafe fn erase_chunk(&mut self, it: *mut Chunk) -> *mut Chunk {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            (*it).data.dealloc();
            let tail = self.e.offset_from(it) as usize - 1;
            core::ptr::copy(it.add(1), it, tail);
            self.e = self.e.sub(1);
            it
        }
    }
    /// `m_data = std::move(other)`: the old chunks are destroyed and the old
    /// buffer freed after the swap.
    ///
    /// # Safety
    ///
    /// `self` and `other` are valid `IndexSet`s; `other` is not dropped by the caller.
    unsafe fn move_assign(&mut self, other: Set) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let mut old = core::mem::replace(self, other);
            destroy_chunks(old.b, old.e);
            old.dealloc();
        }
    }
    /// `push_back(Chunk{{v}, begin, end, count})`: the one-element vector is
    /// built first; it is freed if the outer reallocation throws.
    ///
    /// # Safety
    ///
    /// `self` is a valid `IndexSet`.
    unsafe fn push_new_chunk(&mut self, v: Pair, begin: usize, end: usize, count: usize) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            struct Tmp(RawVec<Pair>);
            impl Drop for Tmp {
                fn drop(&mut self) {
                    // SAFETY: the guard owns what it releases until it is disarmed.
                    unsafe { self.0.dealloc() }
                }
            }
            let tmp = Tmp(RawVec::<Pair>::one(v));
            let data = core::ptr::read(&tmp.0);
            let chunk = Chunk { data, begin, end, count };
            // On unwind from the reallocation, `tmp` frees the buffer; `chunk`
            // owns nothing Rust drops.
            self.push(chunk);
            core::mem::forget(tmp);
        }
    }
}

// ---- iterators ----------------------------------------------------------------

/// # Safety
///
/// `s` points to a valid `IndexSet` that outlives the iterator.
#[inline]
unsafe fn it_begin(s: *const Set) -> Iter {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s = &*s;
        if s.is_empty() {
            it_end(s)
        } else {
            Iter { outer: s.b, end: s.e, inner: (*s.b).data.b }
        }
    }
}
/// # Safety
///
/// `s` points to a valid `IndexSet` that outlives the iterator.
#[inline]
unsafe fn it_end(s: *const Set) -> Iter {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        Iter { outer: (*s).e, end: (*s).e, inner: core::ptr::null_mut() }
    }
}
#[inline]
fn it_eq(a: &Iter, b: &Iter) -> bool {
    a.outer == b.outer && a.inner == b.inner
}
/// # Safety
///
/// `it` points into a valid `IndexSet`, at a range (not at the end).
#[inline]
unsafe fn offset(it: &Iter) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        it.inner.offset_from((*it.outer).data.b) as usize
    }
}
/// # Safety
///
/// `it` points into a valid `IndexSet`, at a range (not at the end).
#[inline]
unsafe fn next_chunk(it: &mut Iter) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        it.outer = it.outer.add(1);
        it.inner = if it.outer != it.end { (*it.outer).data.b } else { core::ptr::null_mut() };
    }
}
/// # Safety
///
/// The iterator points into a valid `IndexSet`, at a range (not at the end).
#[inline]
unsafe fn inc(it: &mut Iter) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        it.inner = it.inner.add(1);
        if offset(it) == (*it.outer).data.len() {
            next_chunk(it);
        }
    }
}
/// # Safety
///
/// `it` points into a valid `IndexSet`, after its first range.
#[inline]
unsafe fn dec(it: &mut Iter) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if it.inner.is_null() || it.inner == (*it.outer).data.b {
            it.outer = it.outer.sub(1);
            it.inner = (*it.outer).data.back();
        } else {
            it.inner = it.inner.sub(1);
        }
    }
}
/// # Safety
///
/// `it` points into a valid `IndexSet`, at a range (not at the end).
#[inline]
unsafe fn next(mut it: Iter) -> Iter {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        inc(&mut it);
        it
    }
}
/// # Safety
///
/// `it` points into a valid `IndexSet`, after its first range.
#[inline]
unsafe fn prev(mut it: Iter) -> Iter {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dec(&mut it);
        it
    }
}
/// # Safety
///
/// The iterator points into a valid `IndexSet`, at a range (not at the end).
#[inline]
unsafe fn first(it: &Iter) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (*it.inner).first
    }
}
/// # Safety
///
/// The iterator points into a valid `IndexSet`, at a range (not at the end).
#[inline]
unsafe fn second(it: &Iter) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (*it.inner).second
    }
}
/// # Safety
///
/// `it` points into a valid `IndexSet`, at a range (not at the end).
#[inline]
unsafe fn is_last_in_chunk(it: &Iter) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        it.inner == (*it.outer).data.back()
    }
}

/// `MutableChunkedRangeVectorIterator::set(front, back)`
///
/// # Safety
///
/// `it` points into a valid `IndexSet`, at a range (not at the end). `front <= back`, and the set stays sorted.
unsafe fn it_set(it: &Iter, front: usize, back: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let o = &mut *it.outer;
        o.count = o.count.wrapping_sub(second(it).wrapping_sub(first(it)));
        if offset(it) == 0 {
            o.begin = front;
        }
        if is_last_in_chunk(it) {
            o.end = back;
        }
        o.count = o.count.wrapping_add(back.wrapping_sub(front));
        (*it.inner).first = front;
        (*it.inner).second = back;
    }
}
/// `adjust(front, back)` (ptrdiff_t deltas, wrapping as size_t)
///
/// # Safety
///
/// `it` points into a valid `IndexSet`, at a range (not at the end). The adjusted range stays non-empty and sorted.
unsafe fn it_adjust(it: &Iter, front: isize, back: isize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let o = &mut *it.outer;
        if offset(it) == 0 {
            o.begin = o.begin.wrapping_add_signed(front);
        }
        if is_last_in_chunk(it) {
            o.end = o.end.wrapping_add_signed(back);
        }
        o.count = o.count.wrapping_add_signed(back.wrapping_sub(front));
        (*it.inner).first = (*it.inner).first.wrapping_add_signed(front);
        (*it.inner).second = (*it.inner).second.wrapping_add_signed(back);
    }
}
/// `shift(distance)`
///
/// # Safety
///
/// `it` points into a valid `IndexSet`, at a range (not at the end). The shifted ranges stay sorted.
unsafe fn it_shift(it: &Iter, d: isize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let o = &mut *it.outer;
        if offset(it) == 0 {
            o.begin = o.begin.wrapping_add_signed(d);
        }
        if is_last_in_chunk(it) {
            o.end = o.end.wrapping_add_signed(d);
        }
        (*it.inner).first = (*it.inner).first.wrapping_add_signed(d);
        (*it.inner).second = (*it.inner).second.wrapping_add_signed(d);
    }
}

/// `IndexSet::IndexIterator`: a const iterator plus an offset into its range.
#[derive(Clone, Copy)]
struct IndexIt {
    it: Iter,
    off: usize,
}
impl IndexIt {
    /// # Safety
    ///
    /// `s` points to a valid `IndexSet` that outlives the iterator.
    unsafe fn begin(s: *const Set) -> Self {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            IndexIt { it: it_begin(s), off: 0 }
        }
    }
    /// # Safety
    ///
    /// `s` points to a valid `IndexSet` that outlives the iterator.
    unsafe fn end(s: *const Set) -> Self {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            IndexIt { it: it_end(s), off: 0 }
        }
    }
    /// # Safety
    ///
    /// The iterator points into a valid `IndexSet`, at a range (not at the end).
    #[inline]
    unsafe fn get(&self) -> usize {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            first(&self.it).wrapping_add(self.off)
        }
    }
    /// # Safety
    ///
    /// The iterator points into a valid `IndexSet`, at a range (not at the end).
    #[inline]
    unsafe fn inc(&mut self) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            self.off += 1;
            if first(&self.it).wrapping_add(self.off) == second(&self.it) {
                inc(&mut self.it);
                self.off = 0;
            }
        }
    }
    #[inline]
    fn eq(&self, o: &IndexIt) -> bool {
        it_eq(&self.it, &o.it)
    }
}

// ---- ChunkedRangeVector -------------------------------------------------------

/// `ChunkedRangeVector::push_back(value_type)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid).
#[export_name = "_ZN5realm5_impl18ChunkedRangeVector9push_backESt4pairImmE"]
pub unsafe extern "C-unwind" fn crv_push_back(this: *mut Set, value: Pair) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s = &mut *this;
        if !s.is_empty() && (*s.e.sub(1)).data.len() < MAX_SIZE {
            let range = &mut *s.e.sub(1);
            range.data.push(value);
            range.count = range.count.wrapping_add(value.second.wrapping_sub(value.first));
            range.end = value.second;
        } else {
            s.push_new_chunk(value, value.first, value.second, value.second.wrapping_sub(value.first));
        }
    }
}

/// `ChunkedRangeVector::insert(iterator pos, value_type value)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid). `pos` is one of its iterators.
#[export_name = "_ZN5realm5_impl18ChunkedRangeVector6insertENS0_33MutableChunkedRangeVectorIteratorIN9__gnu_cxx17__normal_iteratorIPNS1_5ChunkESt6vectorIS5_SaIS5_EEEEEESt4pairImmE"]
pub unsafe extern "C-unwind" fn crv_insert(this: *mut Set, pos: Iter, value: Pair) -> Iter {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if pos.outer == (*this).e {
            crv_push_back(this, value);
            return prev(it_end(this));
        }
        let mut pos = crv_ensure_space(this, pos);
        let chunk = &mut *pos.outer;
        let off = offset(&pos);
        pos.inner = chunk.data.insert(off, value);
        chunk.count = chunk.count.wrapping_add(value.second.wrapping_sub(value.first));
        chunk.begin = chunk.begin.min(value.first);
        chunk.end = chunk.end.max(value.second);
        pos
    }
}

/// `ChunkedRangeVector::ensure_space(iterator pos)`: split a full chunk in
/// half.
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid). `pos` is one of its iterators.
#[export_name = "_ZN5realm5_impl18ChunkedRangeVector12ensure_spaceENS0_33MutableChunkedRangeVectorIteratorIN9__gnu_cxx17__normal_iteratorIPNS1_5ChunkESt6vectorIS5_SaIS5_EEEEEE"]
pub unsafe extern "C-unwind" fn crv_ensure_space(this: *mut Set, mut pos: Iter) -> Iter {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if (*pos.outer).data.len() + 1 <= MAX_SIZE {
            return pos;
        }
        let s = &mut *this;
        let mut off = offset(&pos);
        let idx = pos.outer.offset_from(s.b) as usize + 1;
        // m_data.insert(pos.m_outer + 1, Chunk{})
        let new_pos = s.insert(idx, Chunk::zeroed());
        let prev_c = new_pos.sub(1);
        let to_move = MAX_SIZE / 2;
        (*new_pos).data.reserve_empty(to_move);
        // assign(prev->data.end() - to_move, prev->data.end()): fits the reserve
        let src = (*prev_c).data.e.sub(to_move);
        core::ptr::copy_nonoverlapping(src, (*new_pos).data.b, to_move);
        (*new_pos).data.e = (*new_pos).data.b.add(to_move);
        (*prev_c).data.e = src;

        let mut moved_count = 0usize;
        let mut p = (*new_pos).data.b;
        while p != (*new_pos).data.e {
            moved_count = moved_count.wrapping_add((*p).second.wrapping_sub((*p).first));
            p = p.add(1);
        }
        (*prev_c).end = (*(*prev_c).data.back()).second;
        (*prev_c).count = (*prev_c).count.wrapping_sub(moved_count);
        (*new_pos).begin = (*(*new_pos).data.b).first;
        (*new_pos).end = (*(*new_pos).data.back()).second;
        (*new_pos).count = moved_count;

        if off >= to_move {
            pos.outer = new_pos;
            off -= to_move;
        } else {
            pos.outer = prev_c;
        }
        pos.end = s.e;
        pos.inner = (*pos.outer).data.b.add(off);
        pos
    }
}

/// `ChunkedRangeVector::erase(iterator pos)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid). `pos` points at one of its ranges.
#[export_name = "_ZN5realm5_impl18ChunkedRangeVector5eraseENS0_33MutableChunkedRangeVectorIteratorIN9__gnu_cxx17__normal_iteratorIPNS1_5ChunkESt6vectorIS5_SaIS5_EEEEEE"]
pub unsafe extern "C" fn crv_erase(this: *mut Set, mut pos: Iter) -> Iter {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s = &mut *this;
        let off = offset(&pos);
        let chunk = &mut *pos.outer;
        chunk.count = chunk.count.wrapping_sub(second(&pos).wrapping_sub(first(&pos)));
        chunk.data.erase(off);

        if chunk.data.len() == 0 {
            pos.outer = s.erase_chunk(pos.outer);
            pos.end = s.e;
            pos.inner = if pos.outer == s.e { core::ptr::null_mut() } else { (*pos.outer).data.b };
            return pos;
        }

        chunk.begin = (*chunk.data.b).first;
        chunk.end = (*chunk.data.back()).second;
        if off < chunk.data.len() {
            pos.inner = chunk.data.b.add(off);
        } else {
            pos.outer = pos.outer.add(1);
            pos.inner = if pos.outer == pos.end { core::ptr::null_mut() } else { (*pos.outer).data.b };
        }
        pos
    }
}

/// `ChunkedRangeVector::verify() const`: empty in release builds.
#[export_name = "_ZNK5realm5_impl18ChunkedRangeVector6verifyEv"]
pub extern "C" fn crv_verify(_this: *const Set) {}

// ---- ChunkedRangeVectorBuilder (anonymous namespace) --------------------------

struct Builder {
    data: ChunkVecGuard,
    outer_pos: usize,
}

impl Builder {
    /// `ChunkedRangeVectorBuilder(expected)`: `resize(size / max_size + 1)`
    /// (`_M_default_append` on an empty vector: exact size), then every chunk
    /// but the last reserves `max_size`.
    ///
    /// # Safety
    ///
    /// `expected` points to a valid `IndexSet`.
    unsafe fn new(expected: *const Set) -> Self {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let ex = &*expected;
            let mut size = 0usize;
            let mut p = ex.b;
            while p != ex.e {
                size += (*p).data.len();
                p = p.add(1);
            }
            let n = size / MAX_SIZE + 1;
            if n > Set::MAX {
                throw_length_error(b"vector::_M_default_append\0".as_ptr());
            }
            let b = operator_new(n * 48) as *mut Chunk;
            for i in 0..n {
                b.add(i).write(Chunk::zeroed());
            }
            let bld = Builder { data: ChunkVecGuard(RawVec { b, e: b.add(n), c: b.add(n) }), outer_pos: 0 };
            for i in 0..n - 1 {
                (*bld.data.0.b.add(i)).data.reserve_empty(MAX_SIZE);
            }
            bld
        }
    }

    /// # Safety
    ///
    /// `self` was made by `Builder::new`; indexes come in increasing order.
    unsafe fn push_index(&mut self, index: usize) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            self.push(Pair { first: index, second: index.wrapping_add(1) });
        }
    }

    /// # Safety
    ///
    /// `self` is a valid vector (or a builder made by `Builder::new`).
    unsafe fn push(&mut self, range: Pair) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let chunk = &mut *self.data.0.b.add(self.outer_pos);
            if chunk.data.is_empty() {
                chunk.data.push(range);
                chunk.count = range.second.wrapping_sub(range.first);
                chunk.begin = range.first;
            } else if range.first == (*chunk.data.back()).second {
                (*chunk.data.back()).second = range.second;
                chunk.count = chunk.count.wrapping_add(range.second.wrapping_sub(range.first));
            } else if chunk.data.len() < MAX_SIZE {
                chunk.data.push(range);
                chunk.count = chunk.count.wrapping_add(range.second.wrapping_sub(range.first));
            } else {
                chunk.end = (*chunk.data.back()).second;
                self.outer_pos += 1;
                if self.outer_pos >= self.data.0.len() {
                    // m_data.push_back({{range}, range.first, 0, 1}) (sic)
                    self.data.0.push_new_chunk(range, range.first, 0, 1);
                } else {
                    let chunk = &mut *self.data.0.b.add(self.outer_pos);
                    chunk.data.push(range);
                    chunk.begin = range.first;
                    chunk.count = range.second.wrapping_sub(range.first);
                }
            }
        }
    }

    /// `finalize()`: drop unused chunks (in order), pop an empty last chunk,
    /// close the last chunk's `end`, and move the vector out.
    ///
    /// # Safety
    ///
    /// `self` was made by `Builder::new`.
    unsafe fn finalize(mut self) -> Set {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let v = &mut self.data.0;
            if !v.is_empty() {
                let keep = v.b.add(self.outer_pos + 1);
                if keep < v.e {
                    destroy_chunks(keep, v.e);
                    v.e = keep;
                }
                let last = v.e.sub(1);
                if (*last).data.is_empty() {
                    (*last).data.dealloc();
                    v.e = last;
                } else {
                    (*last).end = (*(*last).data.back()).second;
                }
            }
            let out = core::ptr::read(v);
            core::ptr::write(v, RawVec::null());
            out
        }
    }
}

// ---- IndexSet -----------------------------------------------------------------

#[export_name = "_ZN5realm8IndexSet4nposE"]
pub static INDEX_SET_NPOS: usize = usize::MAX;

/// `IndexSet(std::initializer_list<size_t>)`
///
/// # Safety
///
/// `this` is storage for an `IndexSet`; `values` points to `len` readable `usize`s.
#[export_name = "_ZN5realm8IndexSetC2ESt16initializer_listImE"]
pub unsafe extern "C-unwind" fn index_set_ctor2(this: *mut Set, values: *const usize, len: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        this.write(RawVec::null());
        struct G(*mut Set);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard owns what it releases until it is disarmed.
                unsafe {
                    destroy_chunks((*self.0).b, (*self.0).e);
                    (*self.0).dealloc();
                }
            }
        }
        let g = G(this);
        for i in 0..len {
            index_set_add(this, *values.add(i));
        }
        core::mem::forget(g);
    }
}
/// # Safety
///
/// `this` is storage for an `IndexSet`; `values` points to `len` readable `usize`s.
#[export_name = "_ZN5realm8IndexSetC1ESt16initializer_listImE"]
pub unsafe extern "C-unwind" fn index_set_ctor1(this: *mut Set, values: *const usize, len: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        index_set_ctor2(this, values, len)
    }
}

/// `contains(index) const`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid).
#[export_name = "_ZNK5realm8IndexSet8containsEm"]
pub unsafe extern "C" fn index_set_contains(this: *const Set, index: usize) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let it = index_set_find(this as *mut Set, index);
        !it_eq(&it, &it_end(this)) && first(&it) <= index
    }
}

/// `count(start_index, end_index) const`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid).
#[export_name = "_ZNK5realm8IndexSet5countEmm"]
pub unsafe extern "C" fn index_set_count(this: *const Set, start_index: usize, end_index: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut it = index_set_find(this as *mut Set, start_index);
        let end = it_end(this);
        if it_eq(&it, &end) || first(&it) >= end_index {
            return 0;
        }
        if second(&it) >= end_index {
            return second(&it).min(end_index).wrapping_sub(first(&it).max(start_index));
        }

        let mut ret = 0usize;
        if start_index > first(&it) || offset(&it) != 0 {
            ret = second(&it).wrapping_sub(first(&it).max(start_index));
            inc(&mut it);
            while !it_eq(&it, &end) && second(&it) < end_index && offset(&it) != 0 {
                ret = ret.wrapping_add(second(&it).wrapping_sub(first(&it)));
                inc(&mut it);
            }
            if !it_eq(&it, &end) && first(&it) < end_index && offset(&it) != 0 {
                ret = ret.wrapping_add(end_index.wrapping_sub(first(&it)));
            }
            if it_eq(&it, &end) || second(&it) >= end_index {
                return ret;
            }
        }

        while !it_eq(&it, &end) && (*it.outer).end <= end_index {
            ret = ret.wrapping_add((*it.outer).count);
            next_chunk(&mut it);
        }
        while !it_eq(&it, &end) && second(&it) <= end_index {
            ret = ret.wrapping_add(second(&it).wrapping_sub(first(&it)));
            inc(&mut it);
        }
        if !it_eq(&it, &end) && first(&it) < end_index {
            ret = ret.wrapping_add(end_index.wrapping_sub(first(&it)));
        }
        ret
    }
}

/// `find(index)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid).
#[export_name = "_ZN5realm8IndexSet4findEm"]
pub unsafe extern "C" fn index_set_find(this: *mut Set, index: usize) -> Iter {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        index_set_find_from(this, index, it_begin(this))
    }
}

/// `find(index, iterator begin)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid). `begin` is one of its iterators.
#[export_name = "_ZN5realm8IndexSet4findEmNS_5_impl33MutableChunkedRangeVectorIteratorIN9__gnu_cxx17__normal_iteratorIPNS1_18ChunkedRangeVector5ChunkESt6vectorIS6_SaIS6_EEEEEE"]
pub unsafe extern "C" fn index_set_find_from(this: *mut Set, index: usize, begin: Iter) -> Iter {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s = &*this;
        let mut it = begin.outer;
        while it != s.e && !((*it).end > index) {
            it = it.add(1);
        }
        if it == s.e {
            return it_end(this);
        }
        if index < (*it).begin {
            return Iter { outer: it, end: s.e, inner: (*it).data.b };
        }
        let mut lo = (*it).data.b;
        if it == begin.outer {
            lo = lo.add(offset(&begin));
        }
        // std::lower_bound with `lft.second <= index`
        let mut len = (*it).data.e.offset_from(lo) as usize;
        while len > 0 {
            let half = len >> 1;
            let mid = lo.add(half);
            if (*mid).second <= index {
                lo = mid.add(1);
                len = len - half - 1;
            } else {
                len = half;
            }
        }
        Iter { outer: it, end: s.e, inner: lo }
    }
}

/// `add(index)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid).
#[export_name = "_ZN5realm8IndexSet3addEm"]
pub unsafe extern "C-unwind" fn index_set_add(this: *mut Set, index: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        index_set_do_add(this, index_set_find(this, index), index);
    }
}

/// `add(IndexSet const&)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid). `other` points to another valid `IndexSet`.
#[export_name = "_ZN5realm8IndexSet3addERKS0_"]
pub unsafe extern "C-unwind" fn index_set_add_set(this: *mut Set, other: *const Set) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut it = it_begin(this);
        let mut i = IndexIt::begin(other);
        let e = IndexIt::end(other);
        while !i.eq(&e) {
            let index = i.get();
            it = index_set_do_add(this, index_set_find_from(this, index, it), index);
            i.inc();
        }
    }
}

/// `add_shifted(index)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid).
#[export_name = "_ZN5realm8IndexSet11add_shiftedEm"]
pub unsafe extern "C-unwind" fn index_set_add_shifted(this: *mut Set, mut index: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut it = it_begin(this);
        let end = it_end(this);
        while !it_eq(&it, &end) && (*it.outer).end <= index {
            index = index.wrapping_add((*it.outer).count);
            next_chunk(&mut it);
        }
        while !it_eq(&it, &end) && first(&it) <= index {
            index = index.wrapping_add(second(&it).wrapping_sub(first(&it)));
            inc(&mut it);
        }
        index_set_do_add(this, it, index);
        index
    }
}

/// `add_shifted_by(shifted_by, values)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid). `shifted_by` and `values` point to valid `IndexSet`s.
#[export_name = "_ZN5realm8IndexSet14add_shifted_byERKS0_S2_"]
pub unsafe extern "C-unwind" fn index_set_add_shifted_by(this: *mut Set, shifted_by: *const Set, values: *const Set) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if (*values).is_empty() {
            return;
        }
        let mut builder = Builder::new(this);

        let mut old_it = it_begin(this);
        let old_end = it_end(this);
        let mut shift_it = it_begin(shifted_by);
        let shift_end = it_end(shifted_by);

        let mut skip_until = 0usize;
        let mut old_shift = 0usize;
        let mut new_shift = 0usize;
        let mut vi = IndexIt::begin(values);
        let ve = IndexIt::end(values);
        while !vi.eq(&ve) {
            let index = vi.get();
            while !it_eq(&shift_it, &shift_end) && first(&shift_it) <= index {
                new_shift = new_shift.wrapping_add(second(&shift_it).wrapping_sub(first(&shift_it)));
                skip_until = second(&shift_it);
                inc(&mut shift_it);
            }
            if index < skip_until {
                vi.inc();
                continue;
            }
            while !it_eq(&old_it, &old_end) && first(&old_it) <= index.wrapping_sub(new_shift).wrapping_add(old_shift) {
                let mut i = first(&old_it);
                while i < second(&old_it) {
                    builder.push_index(i);
                    i += 1;
                }
                old_shift = old_shift.wrapping_add(second(&old_it).wrapping_sub(first(&old_it)));
                inc(&mut old_it);
            }
            builder.push_index(index.wrapping_sub(new_shift).wrapping_add(old_shift));
            vi.inc();
        }
        while !it_eq(&old_it, &old_end) {
            builder.push(*old_it.inner);
            inc(&mut old_it);
        }
        let v = builder.finalize();
        (*this).move_assign(v);
    }
}

/// `set(len)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid).
#[export_name = "_ZN5realm8IndexSet3setEm"]
pub unsafe extern "C-unwind" fn index_set_set(this: *mut Set, len: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        index_set_clear(this);
        if len != 0 {
            crv_push_back(this, Pair { first: 0, second: len });
        }
    }
}

/// `insert_at(index, count)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid).
#[export_name = "_ZN5realm8IndexSet9insert_atEmm"]
pub unsafe extern "C-unwind" fn index_set_insert_at(this: *mut Set, index: usize, count: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut pos = index_set_find(this, index);
        let end = it_end(this);
        let mut in_existing = false;
        if !it_eq(&pos, &end) {
            if first(&pos) <= index {
                in_existing = true;
                it_adjust(&pos, 0, count as isize);
            } else {
                it_shift(&pos, count as isize);
            }
            let mut it = next(pos);
            while !it_eq(&it, &end) {
                it_shift(&it, count as isize);
                inc(&mut it);
            }
        }
        if !in_existing {
            for i in 0..count {
                pos = next(index_set_do_add(this, pos, index.wrapping_add(i)));
            }
        }
    }
}

/// `*this = positions` on an empty set (`vector<Chunk>::operator=` with
/// `size() == 0`): new storage only if the capacity is too small, then each
/// chunk copy-constructed in order.
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid). It is empty; `other` points to a valid `IndexSet`.
unsafe fn copy_assign_into_empty(this: *mut Set, other: *const Set) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        /// `__uninitialized_copy_a`'s rollback: destroys the chunks built so far
        /// and, for `_M_allocate_and_copy`, frees the new buffer.
        struct Part {
            b: *mut Chunk,
            built: usize,
            cap: usize,
        }
        impl Drop for Part {
            fn drop(&mut self) {
                // SAFETY: the guard owns what it releases until it is disarmed.
                unsafe {
                    destroy_chunks(self.b, self.b.add(self.built));
                    if self.cap != 0 {
                        operator_delete(self.b.cast(), self.cap * 48);
                    }
                }
            }
        }
        let s = &mut *this;
        let o = &*other;
        let n = o.len();
        let fresh = n * 48 > s.cap_bytes();
        let dst = if fresh { operator_new(n * 48) as *mut Chunk } else { s.b };
        let mut g = Part { b: dst, built: 0, cap: if fresh { n } else { 0 } };
        for i in 0..n {
            let src = &*o.b.add(i);
            dst.add(i).write(Chunk { data: src.data.clone_exact(), begin: src.begin, end: src.end, count: src.count });
            g.built += 1;
        }
        core::mem::forget(g);
        if fresh {
            s.dealloc();
            s.b = dst;
            s.c = dst.add(n);
        }
        s.e = dst.add(n);
    }
}

/// `vector<pair<size_t, size_t>>::operator=(const vector&)` for a chunk's
/// ranges: new exact-size storage when the capacity is too small, otherwise
/// the values are copied in place.
///
/// # Safety
///
/// `d` and `o` are valid vectors.
unsafe fn ranges_copy_assign(d: &mut RawVec<Pair>, o: &RawVec<Pair>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = o.len();
        if n * 16 > d.cap_bytes() {
            let nb = operator_new(n * 16) as *mut Pair;
            core::ptr::copy_nonoverlapping(o.b, nb, n);
            d.dealloc();
            d.b = nb;
            d.c = nb.add(n);
        } else if n != 0 {
            core::ptr::copy(o.b, d.b, n);
        }
        d.e = d.b.add(n);
    }
}

/// `IndexSet& operator=(const IndexSet&)`, i.e. `vector<Chunk>::operator=`:
/// with too little capacity, new storage with every chunk copy-constructed,
/// then the old chunks destroyed and their storage freed; otherwise the
/// common prefix is copy-assigned chunk by chunk, and the rest either
/// destroyed (shrinking) or copy-constructed (growing).
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid). `other` points to a valid `IndexSet`.
pub(crate) unsafe fn index_set_copy_assign(this: *mut Set, other: *const Set) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if this as *const Set == other {
            return;
        }
        let s = &mut *this;
        let o = &*other;
        let n = o.len();
        if n * 48 > s.cap_bytes() {
            let mut fresh = Set::null();
            copy_assign_into_empty(&mut fresh, other);
            let mut old = core::mem::replace(s, fresh);
            destroy_chunks(old.b, old.e);
            old.dealloc();
            return;
        }
        let len = s.len();
        let common = len.min(n);
        for i in 0..common {
            let (d, src) = (&mut *s.b.add(i), &*o.b.add(i));
            ranges_copy_assign(&mut d.data, &src.data);
            d.begin = src.begin;
            d.end = src.end;
            d.count = src.count;
        }
        if len >= n {
            destroy_chunks(s.b.add(n), s.e);
        } else {
            for i in len..n {
                let src = &*o.b.add(i);
                s.b.add(i).write(Chunk { data: src.data.clone_exact(), begin: src.begin, end: src.end, count: src.count });
                // On a throwing copy the chunks built so far stay owned by the set
                // (libstdc++ destroys them at once); only an allocation failure
                // reaches this.
                s.e = s.b.add(i + 1);
            }
        }
        s.e = s.b.add(n);
    }
}

/// `insert_at(IndexSet const& positions)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid). `positions` points to a valid `IndexSet`.
#[export_name = "_ZN5realm8IndexSet9insert_atERKS0_"]
pub unsafe extern "C-unwind" fn index_set_insert_at_set(this: *mut Set, positions: *const Set) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if (*positions).is_empty() {
            return;
        }
        if (*this).is_empty() {
            copy_assign_into_empty(this, positions);
            return;
        }
        let mut b1 = IndexIt::begin(this);
        let mut b2 = IndexIt::begin(positions);
        let e1 = IndexIt::end(this);
        let e2 = IndexIt::end(positions);

        let mut builder = Builder::new(this);
        let mut shift = 0usize;
        while !b1.eq(&e1) && !b2.eq(&e2) {
            if b1.get().wrapping_add(shift) < b2.get() {
                let v = b1.get().wrapping_add(shift);
                b1.inc();
                builder.push_index(v);
            } else {
                shift += 1;
                let v = b2.get();
                b2.inc();
                builder.push_index(v);
            }
        }
        while !b1.eq(&e1) {
            builder.push_index(b1.get().wrapping_add(shift));
            b1.inc();
        }
        while !b2.eq(&e2) {
            builder.push_index(b2.get());
            b2.inc();
        }
        let v = builder.finalize();
        (*this).move_assign(v);
    }
}

/// `shift_for_insert_at(index, count)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid).
#[export_name = "_ZN5realm8IndexSet19shift_for_insert_atEmm"]
pub unsafe extern "C-unwind" fn index_set_shift_for_insert_at(this: *mut Set, index: usize, count: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let it = index_set_find(this, index);
        if it_eq(&it, &it_end(this)) {
            return;
        }
        let mut pos = it;
        let end = it_end(this);
        while !it_eq(&pos, &end) {
            it_shift(&pos, count as isize);
            inc(&mut pos);
        }
        if first(&it) < index.wrapping_add(count) {
            let old_second = second(&it);
            it_set(&it, first(&it).wrapping_sub(count), index);
            crv_insert(this, next(it), Pair { first: index.wrapping_add(count), second: old_second });
        }
    }
}

/// `shift_for_insert_at(IndexSet const& values)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid). `values` points to a valid `IndexSet`.
#[export_name = "_ZN5realm8IndexSet19shift_for_insert_atERKS0_"]
pub unsafe extern "C-unwind" fn index_set_shift_for_insert_at_set(this: *mut Set, values: *const Set) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if (*this).is_empty() || (*values).is_empty() {
            return;
        }
        if (*(*values).b).begin >= (*(*this).e.sub(1)).end {
            return;
        }
        let mut b1 = IndexIt::begin(this);
        let mut b2 = IndexIt::begin(values);
        let e1 = IndexIt::end(this);
        let e2 = IndexIt::end(values);

        let mut builder = Builder::new(this);
        let mut shift = 0usize;
        while !b1.eq(&e1) && !b2.eq(&e2) {
            if b1.get().wrapping_add(shift) < b2.get() {
                let v = b1.get().wrapping_add(shift);
                b1.inc();
                builder.push_index(v);
            } else {
                shift += 1;
                b2.inc();
            }
        }
        while !b1.eq(&e1) {
            builder.push_index(b1.get().wrapping_add(shift));
            b1.inc();
        }
        let v = builder.finalize();
        (*this).move_assign(v);
    }
}

/// `erase_at(index)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid).
#[export_name = "_ZN5realm8IndexSet8erase_atEm"]
pub unsafe extern "C" fn index_set_erase_at(this: *mut Set, index: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let it = index_set_find(this, index);
        if !it_eq(&it, &it_end(this)) {
            index_set_do_erase(this, it, index);
        }
    }
}

/// `erase_at(IndexSet const& positions)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid). `positions` points to a valid `IndexSet`.
#[export_name = "_ZN5realm8IndexSet8erase_atERKS0_"]
pub unsafe extern "C-unwind" fn index_set_erase_at_set(this: *mut Set, positions: *const Set) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if (*this).is_empty() || (*positions).is_empty() {
            return;
        }
        let mut builder = Builder::new(this);
        let mut b1 = IndexIt::begin(this);
        let mut b2 = IndexIt::begin(positions);
        let e1 = IndexIt::end(this);
        let e2 = IndexIt::end(positions);

        let mut shift = 0usize;
        while !b1.eq(&e1) && !b2.eq(&e2) {
            if b1.get() < b2.get() {
                let v = b1.get().wrapping_sub(shift);
                b1.inc();
                builder.push_index(v);
            } else if b1.get() == b2.get() {
                shift += 1;
                b1.inc();
                b2.inc();
            } else {
                shift += 1;
                b2.inc();
            }
        }
        while !b1.eq(&e1) {
            builder.push_index(b1.get().wrapping_sub(shift));
            b1.inc();
        }
        let v = builder.finalize();
        (*this).move_assign(v);
    }
}

/// `erase_or_unshift(index)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid).
#[export_name = "_ZN5realm8IndexSet16erase_or_unshiftEm"]
pub unsafe extern "C" fn index_set_erase_or_unshift(this: *mut Set, index: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut shifted = index;
        let mut it = it_begin(this);
        let end = it_end(this);
        while !it_eq(&it, &end) && (*it.outer).end <= index {
            shifted = shifted.wrapping_sub((*it.outer).count);
            next_chunk(&mut it);
        }
        while !it_eq(&it, &end) && second(&it) <= index {
            shifted = shifted.wrapping_sub(second(&it).wrapping_sub(first(&it)));
            inc(&mut it);
        }
        if it_eq(&it, &end) {
            return shifted;
        }
        if first(&it) <= index {
            shifted = usize::MAX;
        }
        index_set_do_erase(this, it, index);
        shifted
    }
}

/// `do_erase(iterator it, size_t index)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid). `it` is one of its iterators.
#[export_name = "_ZN5realm8IndexSet8do_eraseENS_5_impl33MutableChunkedRangeVectorIteratorIN9__gnu_cxx17__normal_iteratorIPNS1_18ChunkedRangeVector5ChunkESt6vectorIS6_SaIS6_EEEEEEm"]
pub unsafe extern "C" fn index_set_do_erase(this: *mut Set, mut it: Iter, index: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if first(&it) <= index {
            if first(&it).wrapping_add(1) == second(&it) {
                it = crv_erase(this, it);
            } else {
                it_adjust(&it, 0, -1);
                inc(&mut it);
            }
        } else if !it_eq(&it, &it_begin(this)) && second(&prev(it)).wrapping_add(1) == first(&it) {
            let p = prev(it);
            it_adjust(&p, 0, second(&it).wrapping_sub(first(&it)) as isize);
            it = crv_erase(this, it);
        }
        while !it_eq(&it, &it_end(this)) {
            it_shift(&it, -1);
            inc(&mut it);
        }
    }
}

/// `do_remove(iterator it, size_t begin, size_t end)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid). `it` is one of its iterators.
#[export_name = "_ZN5realm8IndexSet9do_removeENS_5_impl33MutableChunkedRangeVectorIteratorIN9__gnu_cxx17__normal_iteratorIPNS1_18ChunkedRangeVector5ChunkESt6vectorIS6_SaIS6_EEEEEEmm"]
pub unsafe extern "C-unwind" fn index_set_do_remove(this: *mut Set, it: Iter, mut begin: usize, end: usize) -> Iter {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut it = index_set_find_from(this, begin, it);
        while !it_eq(&it, &it_end(this)) && first(&it) < end {
            begin = first(&it).max(begin);
            if first(&it) < begin && second(&it) > end {
                let old_second = second(&it);
                it_set(&it, first(&it), begin);
                it = prev(crv_insert(this, next(it), Pair { first: end, second: old_second }));
            } else if begin == first(&it) && end >= second(&it) {
                it = crv_erase(this, it);
            } else if begin == first(&it) {
                it_set(&it, end, second(&it));
            } else {
                it_set(&it, first(&it), begin);
            }
            it = index_set_find_from(this, begin, it);
        }
        it
    }
}

/// `remove(index, count)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid).
#[export_name = "_ZN5realm8IndexSet6removeEmm"]
pub unsafe extern "C-unwind" fn index_set_remove(this: *mut Set, index: usize, count: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        index_set_do_remove(this, index_set_find(this, index), index, index.wrapping_add(count));
    }
}

/// `remove(IndexSet const& values)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid). `values` points to a valid `IndexSet`.
#[export_name = "_ZN5realm8IndexSet6removeERKS0_"]
pub unsafe extern "C-unwind" fn index_set_remove_set(this: *mut Set, values: *const Set) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut it = it_begin(this);
        let mut r = it_begin(values);
        let re = it_end(values);
        while !it_eq(&r, &re) {
            let range = *r.inner;
            it = index_set_do_remove(this, it, range.first, range.second);
            if it_eq(&it, &it_end(this)) {
                return;
            }
            inc(&mut r);
        }
    }
}

/// `shift(index) const`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid).
#[export_name = "_ZNK5realm8IndexSet5shiftEm"]
pub unsafe extern "C" fn index_set_shift(this: *const Set, mut index: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut it = it_begin(this);
        let end = it_end(this);
        while !it_eq(&it, &end) {
            let range = *it.inner;
            if range.first > index {
                break;
            }
            index = index.wrapping_add(range.second.wrapping_sub(range.first));
            inc(&mut it);
        }
        index
    }
}

/// `unshift(index) const`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid).
#[export_name = "_ZNK5realm8IndexSet7unshiftEm"]
pub unsafe extern "C" fn index_set_unshift(this: *const Set, index: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        index.wrapping_sub(index_set_count(this, 0, index))
    }
}

/// `clear()`: destroy every chunk, keep the capacity.
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid).
#[export_name = "_ZN5realm8IndexSet5clearEv"]
pub unsafe extern "C" fn index_set_clear(this: *mut Set) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s = &mut *this;
        destroy_chunks(s.b, s.e);
        s.e = s.b;
    }
}

/// `do_add(iterator it, size_t index)`
///
/// # Safety
///
/// `this` points to a valid `IndexSet` (every chunk and range vector valid). `it` is one of its iterators.
#[export_name = "_ZN5realm8IndexSet6do_addENS_5_impl33MutableChunkedRangeVectorIteratorIN9__gnu_cxx17__normal_iteratorIPNS1_18ChunkedRangeVector5ChunkESt6vectorIS6_SaIS6_EEEEEEm"]
pub unsafe extern "C-unwind" fn index_set_do_add(this: *mut Set, it: Iter, index: usize) -> Iter {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let more_before = !it_eq(&it, &it_begin(this));
        let valid = !it_eq(&it, &it_end(this));
        if valid && first(&it) <= index && second(&it) > index {
            return it;
        }
        if more_before && second(&prev(it)) == index {
            let p = prev(it);
            it_adjust(&p, 0, 1);
            if valid && second(&p) == first(&it) {
                it_adjust(&p, 0, second(&it).wrapping_sub(first(&it)) as isize);
                return prev(crv_erase(this, it));
            }
            return p;
        }
        if valid && first(&it) == index.wrapping_add(1) {
            it_adjust(&it, -1, 0);
            return it;
        }
        crv_insert(this, it, Pair { first: index, second: index.wrapping_add(1) })
    }
}

// --- Whole-set operations other object-store units inline --------------------

/// `IndexSet(const IndexSet&)` into uninitialized storage: the chunk vector
/// gets exactly `size()` chunks, each chunk's ranges exactly their count.
///
/// # Safety
///
/// `dst` is storage for an `IndexSet`; `src` points to a valid one.
pub(crate) unsafe fn index_set_copy_construct(dst: *mut Set, src: *const Set) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dst.write(Set::null());
        copy_assign_into_empty(dst, src);
    }
}

/// `IndexSet(IndexSet&&)` into uninitialized storage; `src` is left empty.
///
/// # Safety
///
/// `dst` is storage for an `IndexSet`; `src` points to a valid one, left empty.
pub(crate) unsafe fn index_set_move_construct(dst: *mut Set, src: *mut Set) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dst.write(core::mem::replace(&mut *src, Set::null()));
    }
}

/// `*dst = std::move(*src)`: the old chunks and buffer are freed after the
/// swap; `src` is left empty.
///
/// # Safety
///
/// `dst` and `src` point to valid `IndexSet`s; `src` is left empty.
pub(crate) unsafe fn index_set_move_assign(dst: *mut Set, src: *mut Set) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if dst == src {
            return;
        }
        let v = core::mem::replace(&mut *src, Set::null());
        (*dst).move_assign(v);
    }
}

/// `IndexSet::const_iterator` over the ranges, for code outside this module.
#[derive(Clone, Copy)]
pub(crate) struct Ranges {
    it: Iter,
    end: Iter,
}
impl Ranges {
    /// `begin()`, with `end()` kept for `at_end`.
    ///
    /// # Safety
    ///
    /// `s` points to a valid `IndexSet` that outlives the iterator.
    pub(crate) unsafe fn begin(s: *const Set) -> Self {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            Ranges { it: it_begin(s), end: it_end(s) }
        }
    }
    /// `it == end`
    pub(crate) fn at_end(&self) -> bool {
        it_eq(&self.it, &self.end)
    }
    /// `it->first`
    ///
    /// # Safety
    ///
    /// The iterator points into a valid `IndexSet`, at a range (not at the end).
    pub(crate) unsafe fn first(&self) -> usize {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            first(&self.it)
        }
    }
    /// `it->second`
    ///
    /// # Safety
    ///
    /// The iterator points into a valid `IndexSet`, at a range (not at the end).
    pub(crate) unsafe fn second(&self) -> usize {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            second(&self.it)
        }
    }
    /// `++it`
    ///
    /// # Safety
    ///
    /// The iterator points into a valid `IndexSet`, at a range (not at the end).
    pub(crate) unsafe fn inc(&mut self) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            inc(&mut self.it)
        }
    }
    /// `std::prev(end())->second`
    ///
    /// # Safety
    ///
    /// `s` points to a valid, non-empty `IndexSet`.
    pub(crate) unsafe fn last_second(s: *const Set) -> usize {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let mut e = it_end(s);
            dec(&mut e);
            second(&e)
        }
    }
}

/// `~IndexSet()`: each chunk's buffer in order, then the chunk buffer.
///
/// # Safety
///
/// `s` points to a valid `IndexSet`, not used again.
pub(crate) unsafe fn index_set_destroy(s: *mut Set) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        destroy_chunks((*s).b, (*s).e);
        (*s).dealloc();
    }
}

/// `IndexSet::empty()`
///
/// # Safety
///
/// `s` points to a valid `IndexSet`.
pub(crate) unsafe fn index_set_is_empty(s: *const Set) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (*s).is_empty()
    }
}

/// Calls `f(first, second)` for every range, in order (`for (auto range : s)`).
///
/// # Safety
///
/// `s` points to a valid `IndexSet` that `f` does not change.
pub(crate) unsafe fn index_set_for_each_range(s: *const Set, mut f: impl FnMut(usize, usize)) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut c = (*s).b;
        while c != (*s).e {
            let d = &(*c).data;
            let mut p = d.b;
            while p != d.e {
                f((*p).first, (*p).second);
                p = p.add(1);
            }
            c = c.add(1);
        }
    }
}

/// `set.as_indexes()` walked lazily, one index at a time, as
/// `IndexSet::IndexIterator` does (for algorithms such as
/// `std::set_intersection` over two sets).
pub(crate) struct Indexes {
    c: *const Chunk,
    ce: *const Chunk,
    p: *const Pair,
    v: usize,
    end: usize,
}
impl Indexes {
    /// # Safety
    ///
    /// `set` points to a valid `IndexSet` that is unchanged while the
    /// iterator lives.
    pub(crate) unsafe fn new(set: *const Set) -> Self {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            Indexes { c: (*set).b, ce: (*set).e, p: core::ptr::null(), v: 0, end: 0 }
        }
    }
}
impl Iterator for Indexes {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        // SAFETY: `Indexes::new`'s contract keeps the set and its range
        // vectors valid while the iterator lives; the cursors stay in bounds.
        unsafe {
            loop {
                if self.v < self.end {
                    let r = self.v;
                    self.v += 1;
                    return Some(r);
                }
                if self.c == self.ce {
                    return None;
                }
                self.p = if self.p.is_null() { (*self.c).data.b } else { self.p.add(1) };
                if self.p == (*self.c).data.e as *const Pair {
                    self.c = self.c.add(1);
                    self.p = core::ptr::null();
                    continue;
                }
                self.v = (*self.p).first;
                self.end = (*self.p).second;
            }
        }
    }
}
