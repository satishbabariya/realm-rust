//! Port of `upstream/src/realm/array_integer.cpp`.
//!
//! `ArrayInteger` and `ArrayIntNull` are both `: public Array, public
//! ArrayPayload` (120 bytes; the ArrayPayload vptr sits at 112, after Array's
//! fields). `ArrayInteger` adds nothing to the format. `ArrayIntNull` does: slot
//! 0 holds the value that stands for null, and the elements live in slots 1...
//!
//! Format decisions in this unit:
//! - `create_array` makes `size + 1` zeros, so a new leaf's null is 0.
//! - `avoid_null_collision`: before a value is stored, if it falls outside
//!   the current width's `[lbound, ubound)`, the null becomes the upper bound of
//!   the width the value needs. If the value *is* that bound, the null moves up
//!   one more width step. Every stored null is then rewritten
//!   (`replace_nulls_with`), which widens the array. At width 64 the null is
//!   "random" (derived from a stack address) — upstream nondeterminism that
//!   traces must avoid (nullable ints >= 2^31; see JOURNAL).
//!
//! The query paths (`find*`, `get_chunk`) do not write, but they are this
//! object's sole definitions, so they are here too.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::array::{create_static, translate, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array::find_first as array_find_first;
use crate::format::{bit_width, bounds_for_width};
pub use crate::types::OptI64;

/// Offset of the `ArrayPayload` subobject (after Array's 112 bytes).
const PAYLOAD_BASE: usize = 112;
const _: () = assert!(PAYLOAD_BASE == L::Array_SIZE);
const _: () = assert!(L::ArrayInteger_SIZE == 120 && L::ArrayIntNull_SIZE == 120);

const NPOS: usize = usize::MAX;

#[inline]
fn arr(this: *const u8) -> ArrayPtr {
    ArrayPtr(this.cast_mut())
}

// --- ArrayInteger -------------------------------------------------------------------

/// `size_t ArrayInteger::find_first_in_range(int64_t, int64_t, size_t, size_t) const`
///
/// # Safety
/// `this` must be an attached `ArrayInteger` with at least `end` elements.
pub unsafe extern "C" fn int_find_first_in_range(this: *const u8, from: i64, to: i64, start: usize, end: usize) -> usize {
    let a = arr(this);
    // SAFETY: every index is below the array's size.
    unsafe {
        let (lbound, ubound) = a.bounds();
        if ubound < from || lbound > to {
            return NPOS;
        }
        (start..end).find(|&i| (from..=to).contains(&a.get(i))).unwrap_or(NPOS)
    }
}

// --- ArrayIntNull -------------------------------------------------------------------

/// A C++ `ArrayIntNull`. It is **attached** when its array is; the array then has
/// at least one element, the value that stands for null.
#[derive(Clone, Copy)]
pub(crate) struct NullableInts(pub(crate) ArrayPtr);

impl NullableInts {
    pub(crate) fn new(this: *const u8) -> Self {
        NullableInts(arr(this))
    }

    /// `ArrayIntNull::null_value()`
    ///
    /// # Safety
    /// Needs an attached array.
    #[inline]
    pub(crate) unsafe fn null(self) -> i64 {
        // SAFETY: element 0 always exists.
        unsafe { self.0.get(0) }
    }

    /// `ArrayIntNull::size()`
    ///
    /// # Safety
    /// Needs an attached array.
    #[inline]
    pub(crate) unsafe fn size(self) -> usize {
        // SAFETY: same contract.
        unsafe { self.0.size() - 1 }
    }

    /// `ArrayIntNull::get(size_t)`
    ///
    /// # Safety
    /// Needs an attached array with more than `ndx` elements, not counting the
    /// null value.
    #[inline]
    pub(crate) unsafe fn get(self, ndx: usize) -> Option<i64> {
        // SAFETY: same contract; the elements start at 1.
        unsafe {
            let value = self.0.get(ndx + 1);
            (value != self.null()).then_some(value)
        }
    }

    /// What to store for `value`. The null value changes if it is equal to that.
    ///
    /// # Safety
    /// As for [`avoid_null_collision`].
    unsafe fn encode(self, value: Option<i64>) -> i64 {
        // SAFETY: same contract.
        unsafe {
            match value {
                Some(value) => {
                    avoid_null_collision(self.0 .0, value); // Throws
                    value
                }
                None => self.null(),
            }
        }
    }

    /// `ArrayIntNull::set(size_t, util::Optional<int64_t>)`
    ///
    /// # Safety
    /// Needs an attached array with more than `ndx` elements, not counting the null value, and a
    /// valid or null parent.
    pub(crate) unsafe fn set(self, ndx: usize, value: Option<i64>) {
        // SAFETY: same contract.
        unsafe { self.0.set(ndx + 1, self.encode(value)) } // Throws
    }

    /// `ArrayIntNull::insert(size_t, util::Optional<int64_t>)`
    ///
    /// # Safety
    /// Needs an attached array with at least `ndx` elements, not counting the null value, and a
    /// valid or null parent.
    pub(crate) unsafe fn insert(self, ndx: usize, value: Option<i64>) {
        // SAFETY: same contract.
        unsafe { self.0.insert(ndx + 1, self.encode(value)) } // Throws
    }
}

/// `static MemRef ArrayIntNull::create_array(Type, bool, size_t, Allocator&)`:
/// the null value (0) goes first.
///
/// # Safety
/// `alloc` must be a valid allocator.
pub unsafe extern "C-unwind" fn create_array(r#type: i32, context_flag: u32, size: usize, alloc: *const u8) -> MemRef {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let context_flag: bool = context_flag as u8 != 0;
    // SAFETY: same contract.
    unsafe { create_static(r#type, context_flag, L::NodeHeader_wtype_Bits, size + 1, 0, alloc) } // Throws
}

/// `void ArrayIntNull::init_from_mem(MemRef) noexcept` → `Array::init_from_mem`
///
/// # Safety
/// `this` must be a constructed `ArrayIntNull`, and `mem` a nullable integer leaf
/// in its allocator.
pub unsafe extern "C" fn init_from_mem(this: *mut u8, mem: MemRef) {
    // SAFETY: same contract.
    unsafe { arr(this).init_from_mem(mem) };
}

/// `void ArrayIntNull::init_from_ref(ref_type) noexcept override`
///
/// # Safety
/// As for [`init_from_mem`], with the leaf's ref.
pub unsafe extern "C" fn init_from_ref(this: *mut u8, r#ref: usize) {
    // SAFETY: same contract.
    unsafe {
        let addr = translate(arr(this).alloc_ptr(), r#ref);
        init_from_mem(this, MemRef { addr, r#ref });
    }
}

/// `void ArrayIntNull::init_from_parent() noexcept`
///
/// # Safety
/// As for [`init_from_mem`]; the parent must hold the leaf's ref.
pub unsafe extern "C" fn init_from_parent(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { init_from_ref(this, arr(this).get_ref_from_parent()) };
}

/// `next_null_candidate`: step by a prime (0xfffffffb), wrapping.
#[inline]
fn next_null_candidate(previous: i64) -> i64 {
    previous.wrapping_add(0xffff_fffb)
}

/// `int_fast64_t ArrayIntNull::choose_random_null(int64_t incoming) const`.
/// Seeded from the address of a local, exactly as upstream (nondeterministic).
///
/// # Safety
/// `this` must be an attached `ArrayIntNull`.
pub unsafe extern "C" fn choose_random_null(this: *const u8, incoming: i64) -> i64 {
    let local = 0i64;
    let mut candidate = (&raw const local).addr() as i64;
    loop {
        candidate = next_null_candidate(candidate);
        // SAFETY: same contract.
        if candidate != incoming && unsafe { can_use_as_null(this, candidate) } {
            return candidate;
        }
    }
}

/// `bool ArrayIntNull::can_use_as_null(int64_t) const` → `find_first(candidate) == npos`
///
/// # Safety
/// `this` must be an attached `ArrayIntNull`.
pub unsafe extern "C" fn can_use_as_null(this: *const u8, candidate: i64) -> bool {
    // SAFETY: same contract.
    unsafe { find_first(this, OptI64::some(candidate), 0, NPOS) == NPOS }
}

/// `void ArrayIntNull::replace_nulls_with(int64_t)`
///
/// # Safety
/// `this` must be an attached `ArrayIntNull` with a valid or null parent.
pub unsafe fn replace_nulls_with(this: *mut u8, new_null: i64) {
    let a = arr(this);
    // SAFETY: element 0 exists, and every other index comes from a search. The
    // size does not change.
    unsafe {
        let old_null = a.get(0);
        a.set(0, new_null);
        let mut i = 1;
        loop {
            let found = array_find_first(this, old_null, i, NPOS);
            if found >= a.size() {
                break;
            }
            a.set(found, new_null);
            i = found + 1;
        }
    }
}

/// The null to use before a value outside the bounds of the current width is
/// stored: the upper bound of the width that the value needs, or of the next one
/// if the value is that bound. `None` for width 64, where any unused value will do.
fn null_for_new_width(value: i64) -> Option<i64> {
    let mut width = bit_width(value);
    if width < 64 && value == bounds_for_width(width).1 {
        width = if width == 0 { 1 } else { width * 2 };
    }
    (width < 64).then(|| bounds_for_width(width).1)
}

/// `void ArrayIntNull::avoid_null_collision(int64_t)`
///
/// # Safety
/// `this` must be an attached `ArrayIntNull` with a valid or null parent.
pub unsafe fn avoid_null_collision(this: *mut u8, value: i64) {
    let a = NullableInts::new(this);
    // SAFETY: same contract.
    unsafe {
        let (lbound, ubound) = a.0.bounds();
        let new_null = if a.0.width() == 64 {
            if value != a.null() {
                return;
            }
            None
        } else if (lbound..ubound).contains(&value) {
            return;
        } else {
            null_for_new_width(value)
        };
        let new_null = match new_null {
            Some(null) => null,
            None => choose_random_null(this, value),
        };
        replace_nulls_with(this, new_null); // Expands array
    }
}

/// `size_t ArrayIntNull::find_first(value_type, size_t begin, size_t end) const`
/// → `find_first<Equal>`
///
/// # Safety
/// `this` must be an attached `ArrayIntNull`. `end` must be `usize::MAX` or at most
/// its size.
pub unsafe extern "C" fn find_first(this: *const u8, value: OptI64, start: usize, end: usize) -> usize {
    let a = NullableInts::new(this);
    let value = value.get();
    // SAFETY: every index is below the array's size.
    unsafe {
        let null = a.null();
        let end = if end == NPOS { a.size() } else { end };
        if value == Some(null) || start >= end {
            // The null value itself cannot be an element.
            return NPOS;
        }
        match array_find_first(this, value.unwrap_or(null), start + 1, end + 1) {
            NPOS => NPOS,
            ndx => ndx - 1,
        }
    }
}

/// `size_t ArrayIntNull::find_first_in_range(int64_t, int64_t, size_t, size_t) const`
///
/// # Safety
/// `this` must be an attached `ArrayIntNull` with at least `end` elements.
pub unsafe extern "C" fn find_first_in_range(this: *const u8, from: i64, to: i64, start: usize, end: usize) -> usize {
    let a = NullableInts::new(this);
    // SAFETY: every index is below the array's size.
    unsafe {
        let (lbound, ubound) = a.0.bounds();
        if ubound < from || lbound > to {
            return NPOS;
        }
        (start..end).find(|&i| a.get(i).is_some_and(|v| (from..=to).contains(&v))).unwrap_or(NPOS)
    }
}

/// `void ArrayIntNull::move(ArrayIntNull& dst, size_t ndx)`
///
/// # Safety
/// `this` and `dst` must be attached and different `ArrayIntNull`s with valid or
/// null parents, and `this` must have at least `ndx` elements.
pub unsafe extern "C-unwind" fn r#move(this: *mut u8, dst: *mut u8, ndx: usize) {
    let (src, to) = (NullableInts::new(this), NullableInts::new(dst));
    // SAFETY: every index is below the size, and the elements are copied before
    // they are removed. The null value of `dst` can change with each one.
    unsafe {
        for i in ndx..src.size() {
            // `ArrayIntNull::add(value_type)` (inline)
            match src.get(i) {
                Some(v) => {
                    avoid_null_collision(dst, v);
                    to.0.add(v);
                }
                None => to.0.add(to.null()),
            }
        }
        src.0.truncate(ndx + 1);
    }
}
