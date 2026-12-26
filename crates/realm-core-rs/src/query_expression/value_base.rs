//! `ValueBase` and `QueryValue` in their C++ layout.
//!
//! A `ValueBase` holds eight inline values, a pointer to the values in use
//! (the inline cache or a `new QueryValue[n]` array) and their count. It
//! points into itself, so it is never moved: Rust only reaches it through
//! pointers to C++ objects (a `Value<T>`'s base, an evaluation destination)
//! or to a pinned local.
//!
//! The raw-pointer functions keep the signatures their callers use; each
//! turns the pointer into a reference once and works on the struct.
//!
//! ## Pointer terms
//!
//! A *constructed* `ValueBase` is one that `ValueBase()` (here
//! [`vb_default`], or the C++ constructor) built and that is not destroyed;
//! it is 8-byte aligned and nothing else accesses it during the call.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::{MT_INT, MT_LINK, MT_NULL, NULL_KEY};
use crate::abi::layout as L;
use core::mem::{offset_of, size_of, MaybeUninit};
use core::ptr::null_mut;

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_Znam"]
    fn operator_new_array(n: usize) -> *mut u8;
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
    #[link_name = "__cxa_throw_bad_array_new_length"]
    fn throw_bad_array_new_length() -> !;
}

/// `QueryValue` (a `Mixed`): the type, then a payload that only the
/// constructor of a non-null value writes. `QueryValue()` sets the type
/// alone, so the payload stays uninitialized.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub(crate) struct QueryValue {
    m_type: u32,
    payload: MaybeUninit<[u32; 5]>,
}
pub(crate) const QV_SIZE: usize = size_of::<QueryValue>();
const _: () = assert!(QV_SIZE == L::QueryValue_SIZE && L::Mixed_SIZE == QV_SIZE);

impl QueryValue {
    const NULL: QueryValue = QueryValue { m_type: MT_NULL, payload: MaybeUninit::uninit() };
}

/// Values kept inline before an array is allocated.
pub(crate) const VB_PREALLOC: usize = 8;

/// `realm::ValueBase`
#[repr(C)]
pub(crate) struct ValueBase {
    from_list: bool,
    cache: [QueryValue; VB_PREALLOC],
    first: *mut QueryValue,
    size: usize,
    sorted: bool,
}
const _: () = assert!(size_of::<ValueBase>() == L::ValueBase_SIZE);
const _: () = assert!(offset_of!(ValueBase, from_list) == L::ValueBase_m_from_list);
const _: () = assert!(offset_of!(ValueBase, cache) == L::ValueBase_m_cache);
const _: () = assert!(offset_of!(ValueBase, first) == L::ValueBase_m_first);
const _: () = assert!(offset_of!(ValueBase, size) == L::ValueBase_m_size);
const _: () = assert!(offset_of!(ValueBase, sorted) == L::ValueBase_m_sorted);

// Byte offsets for the callers that still address fields directly.
pub(crate) const VB_CACHE: usize = offset_of!(ValueBase, cache);
pub(crate) const VB_FIRST: usize = offset_of!(ValueBase, first);
pub(crate) const VB_SIZE: usize = offset_of!(ValueBase, size);
pub(crate) const VB_SORTED: usize = offset_of!(ValueBase, sorted);
pub(crate) const VB_BYTES: usize = size_of::<ValueBase>();

impl ValueBase {
    fn first(&self) -> *mut QueryValue {
        self.first
    }
    /// The address of value `i`, computed without a check (as the C++).
    fn at(&self, i: usize) -> *mut QueryValue {
        self.first.wrapping_add(i)
    }
    /// `m_first[i] = QueryValue()`: the type only.
    fn set_null(&mut self, i: usize) {
        assert!(i < self.size && !self.first.is_null());
        // SAFETY: as in `set`.
        unsafe { (*self.first.add(i)).m_type = MT_NULL }
    }
    /// `m_first[i] = v`
    fn set(&mut self, i: usize, v: QueryValue) {
        assert!(i < self.size && !self.first.is_null());
        // SAFETY: a constructed `ValueBase` with a non-null `first` points
        // to `size` values (its cache or its array), and it is borrowed
        // mutably, so no one else accesses them.
        unsafe { self.first.add(i).write(v) }
    }
    /// `ValueBase::dealloc()` (also the destructor).
    fn dealloc(&mut self) {
        if !self.first.is_null() {
            if self.size > VB_PREALLOC {
                // SAFETY: more than `VB_PREALLOC` values live in the array
                // that `resize` allocated with `new QueryValue[size]`.
                unsafe { operator_delete_array(self.first.cast()) };
            }
            self.first = null_mut();
        }
    }
    /// `void ValueBase::resize(size_t size)`
    fn resize(&mut self, size: usize) {
        if size == self.size {
            return;
        }
        self.dealloc();
        self.size = size;
        if size > 0 {
            if size > VB_PREALLOC {
                if size > usize::MAX / 2 / QV_SIZE {
                    // SAFETY: throws `std::bad_array_new_length`.
                    unsafe { throw_bad_array_new_length() };
                }
                // `new QueryValue[size]`: no cookie, each value made null.
                // SAFETY: `operator new[]` returns `size` values' worth of
                // suitably aligned storage (or throws).
                let p = unsafe { operator_new_array(size * QV_SIZE) }.cast::<QueryValue>();
                for i in 0..size {
                    // SAFETY: `i < size` values of fresh storage.
                    unsafe { p.add(i).write(QueryValue::NULL) };
                }
                self.first = p;
            } else {
                self.first = self.cache.as_mut_ptr();
            }
        }
    }
    /// `ValueBase::init(from_link_list, nb_values)`
    fn init(&mut self, from_list: bool, n: usize) {
        self.from_list = from_list;
        self.sorted = false;
        self.resize(n);
    }
}

/// The `ValueBase` at `vb`.
///
/// # Safety
///
/// `vb` points to a constructed `ValueBase` that outlives `'a`.
#[inline]
unsafe fn vb_ref<'a>(vb: *const u8) -> &'a ValueBase {
    debug_assert!(vb.cast::<ValueBase>().is_aligned());
    // SAFETY: the caller guarantees a constructed, aligned `ValueBase`.
    unsafe { &*vb.cast::<ValueBase>() }
}
/// [`vb_ref`], mutably.
///
/// # Safety
///
/// As [`vb_ref`], and nothing else accesses the `ValueBase` meanwhile.
#[inline]
unsafe fn vb_mut<'a>(vb: *mut u8) -> &'a mut ValueBase {
    debug_assert!(vb.cast::<ValueBase>().is_aligned());
    // SAFETY: the caller guarantees exclusive access to a constructed,
    // aligned `ValueBase`.
    unsafe { &mut *vb.cast::<ValueBase>() }
}

/// `m_first`
///
/// # Safety
///
/// `vb` points to a constructed `ValueBase`.
#[inline]
pub(crate) unsafe fn vb_first(vb: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees `vb`.
    unsafe { vb_ref(vb) }.first().cast()
}
/// `m_size`
///
/// # Safety
///
/// `vb` points to a constructed `ValueBase`.
#[inline]
pub(crate) unsafe fn vb_size(vb: *const u8) -> usize {
    // SAFETY: the caller guarantees `vb`.
    unsafe { vb_ref(vb) }.size
}
/// `m_from_list`
///
/// # Safety
///
/// `vb` points to a constructed `ValueBase`.
#[inline]
pub(crate) unsafe fn vb_from_list(vb: *const u8) -> bool {
    // SAFETY: the caller guarantees `vb`.
    unsafe { vb_ref(vb) }.from_list
}
/// The address of value `i`.
///
/// # Safety
///
/// `vb` points to a constructed `ValueBase`.
#[inline]
pub(crate) unsafe fn vb_at(vb: *const u8, i: usize) -> *mut u8 {
    // SAFETY: the caller guarantees `vb`.
    unsafe { vb_ref(vb) }.at(i).cast()
}

/// `ValueBase()`: eight null values, `m_first` on the cache, one value.
///
/// # Safety
///
/// `vb` is writable, 8-byte aligned `ValueBase` storage holding nothing to
/// destroy, which is not moved while the value is used.
pub(crate) unsafe fn vb_default(vb: *mut u8) {
    let vb = vb.cast::<ValueBase>();
    // SAFETY: the caller guarantees writable storage; every field is
    // written, and `first` points at the cache of this storage.
    unsafe {
        vb.write(ValueBase {
            from_list: false,
            cache: [QueryValue::NULL; VB_PREALLOC],
            first: null_mut(),
            size: 1,
            sorted: false,
        });
        (*vb).first = (*vb).cache.as_mut_ptr();
    }
}

/// `ValueBase::dealloc()` (also the destructor).
///
/// # Safety
///
/// `vb` points to a constructed `ValueBase`, accessed by nothing else.
pub(crate) unsafe fn vb_dealloc(vb: *mut u8) {
    // SAFETY: the caller guarantees `vb`.
    unsafe { vb_mut(vb) }.dealloc()
}

/// `void ValueBase::resize(size_t size)`
///
/// # Safety
///
/// `vb` points to a constructed `ValueBase`, accessed by nothing else.
#[export_name = "_ZN5realm9ValueBase6resizeEm"]
pub unsafe extern "C-unwind" fn value_base_resize(vb: *mut u8, size: usize) {
    // SAFETY: the caller guarantees `vb`.
    unsafe { vb_mut(vb) }.resize(size)
}

/// `ValueBase::init(from_link_list, nb_values)`
///
/// # Safety
///
/// `vb` points to a constructed `ValueBase`, accessed by nothing else.
pub(crate) unsafe fn vb_init(vb: *mut u8, from_list: bool, n: usize) {
    // SAFETY: the caller guarantees `vb`.
    unsafe { vb_mut(vb) }.init(from_list, n)
}

/// `void ValueBase::init_for_links(bool only_unary_links, size_t size)`
///
/// # Safety
///
/// `vb` points to a constructed `ValueBase`, accessed by nothing else.
#[export_name = "_ZN5realm9ValueBase14init_for_linksEbm"]
pub unsafe extern "C-unwind" fn value_base_init_for_links(vb: *mut u8, only_unary_links: u32, size: usize) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let only_unary_links: bool = only_unary_links as u8 != 0;
    // SAFETY: the caller guarantees `vb`.
    let vb = unsafe { vb_mut(vb) };
    if only_unary_links {
        vb.init(false, 1);
        vb.set_null(0);
    } else {
        vb.init(true, size);
    }
}

/// `set_null(ndx)`: `m_first[ndx] = QueryValue()` stores the type only.
///
/// # Safety
///
/// `vb` points to a constructed `ValueBase`, accessed by nothing else.
#[inline]
pub(crate) unsafe fn vb_set_null(vb: *mut u8, i: usize) {
    // SAFETY: the caller guarantees `vb`.
    unsafe { vb_mut(vb) }.set_null(i)
}
/// `set(ndx, int64_t)`
///
/// # Safety
///
/// `vb` points to a constructed `ValueBase`, accessed by nothing else.
#[inline]
pub(crate) unsafe fn vb_set_int(vb: *mut u8, i: usize, v: i64) {
    // SAFETY: the caller guarantees `vb`.
    unsafe { vb_set_words(vb, i, MT_INT, v) }
}
/// `set(ndx, ObjKey)`: a `Link` value (the key, then a null table key).
///
/// # Safety
///
/// `vb` points to a constructed `ValueBase`, accessed by nothing else.
#[inline]
pub(crate) unsafe fn vb_set_obj_key(vb: *mut u8, i: usize, key: i64) {
    let t = if key == NULL_KEY { MT_NULL } else { MT_LINK };
    // SAFETY: the caller guarantees `vb`.
    unsafe { vb_set_words(vb, i, t, key) }
}
/// Writes the type and the first payload word of value `i`, leaving the
/// rest of the value as it was (as the C++ assignments do).
///
/// # Safety
///
/// `vb` points to a constructed `ValueBase`, accessed by nothing else.
unsafe fn vb_set_words(vb: *mut u8, i: usize, t: u32, w: i64) {
    // SAFETY: the caller guarantees `vb`.
    let vb = unsafe { vb_mut(vb) };
    assert!(i < vb.size && !vb.first.is_null());
    // SAFETY: value `i` is in `[first, first + size)` (see `ValueBase::set`);
    // the payload word at offset 8 is 8-byte aligned.
    unsafe {
        let p = vb.first.add(i);
        (*p).m_type = t;
        p.cast::<u8>().add(8).cast::<i64>().write(w);
    }
}
/// `set(ndx, Mixed)` / `set(ndx, QueryValue)`: the whole value.
///
/// # Safety
///
/// `vb` points to a constructed `ValueBase`, accessed by nothing else, and
/// `m` to a readable 24-byte value.
#[inline]
pub(crate) unsafe fn vb_set_mixed(vb: *mut u8, i: usize, m: *const u8) {
    // SAFETY: the caller guarantees both; a `QueryValue` may hold any bytes
    // in its payload, and is read unaligned.
    unsafe { vb_mut(vb).set(i, m.cast::<QueryValue>().read_unaligned()) }
}

/// `ValueBase::operator=(const ValueBase&)`: init, then copy every value.
///
/// # Safety
///
/// `dst` and `src` point to distinct constructed `ValueBase`s; nothing else
/// accesses `dst`.
pub(crate) unsafe fn vb_assign(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees both, and that they are distinct.
    let (dst, src) = unsafe { (vb_mut(dst), vb_ref(src)) };
    dst.init(src.from_list, src.size);
    for i in 0..src.size {
        // SAFETY: `i < size` values of `src` (see `ValueBase::set`).
        dst.set(i, unsafe { src.first.add(i).read() });
    }
}

/// `QueryValue::get_int()` of value `i` (the payload as stored).
///
/// # Safety
///
/// `vb` points to a constructed `ValueBase`, and value `i` holds a payload
/// (it is not a default-constructed null).
#[inline]
pub(crate) unsafe fn vb_get_int(vb: *const u8, i: usize) -> i64 {
    // SAFETY: the caller guarantees `vb`.
    let vb = unsafe { vb_ref(vb) };
    assert!(i < vb.size && !vb.first.is_null());
    // SAFETY: value `i` is in range, and the caller guarantees its payload
    // is initialized; the word at offset 8 is aligned.
    unsafe { vb.first.add(i).cast::<u8>().add(8).cast::<i64>().read() }
}
