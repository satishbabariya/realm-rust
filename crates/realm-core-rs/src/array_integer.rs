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

use crate::abi::array::{create_static, translate, vtable_fn, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array::find_first as array_find_first;
use crate::array_blobs_big::integer_column_add;
use crate::array_with_find::find_equal as array_with_find_equal;
use crate::format::{bit_width, bounds_for_width};
pub use crate::types::OptI64;
use crate::types::Mixed;

/// Offset of the `ArrayPayload` subobject (after Array's 112 bytes).
const PAYLOAD_BASE: usize = 112;
const _: () = assert!(PAYLOAD_BASE == L::Array_SIZE);
const _: () = assert!(L::ArrayInteger_SIZE == 120 && L::ArrayIntNull_SIZE == 120);

const NPOS: usize = usize::MAX;

/// `type_Int` (0) + 1, the `Mixed::m_type` of an int.
const MIXED_TYPE_INT: u32 = 1;

/// `enum { cond_Equal, cond_NotEqual, cond_Greater, cond_Less,
/// cond_VTABLE_FINDER_COUNT, cond_None, cond_LeftNotNull }`
const COND_EQUAL: i32 = 0;
const COND_NOT_EQUAL: i32 = 1;
const COND_GREATER: i32 = 2;
const COND_LESS: i32 = 3;
const COND_NONE: i32 = 5;
const COND_LEFT_NOT_NULL: i32 = 6;

#[inline]
fn arr(this: *const u8) -> ArrayPtr {
    ArrayPtr(this.cast_mut())
}

/// `new (ret) Mixed(value)`. As in C++, a null sets only the type, and the unused
/// bytes are never written.
///
/// # Safety
/// `ret` must be writable.
#[inline]
unsafe fn write_mixed(ret: *mut Mixed, value: Option<i64>) {
    // SAFETY: same contract.
    unsafe {
        match value {
            Some(v) => {
                (*ret).m_type = MIXED_TYPE_INT;
                (*ret).w[0] = v as u64;
            }
            None => (*ret).m_type = 0,
        }
    }
}

// --- ArrayInteger -------------------------------------------------------------------

/// `Mixed ArrayInteger::get_any(size_t) const override` → `Mixed(get(ndx))`
///
/// # Safety
/// `this` must be an attached `ArrayInteger` with more than `ndx` elements, and
/// `ret` writable.
#[export_name = "_ZNK5realm12ArrayInteger7get_anyEm"]
pub unsafe extern "C" fn int_get_any(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
    // SAFETY: same contract.
    unsafe { write_mixed(ret, Some(arr(this).get(ndx))) };
    ret
}

/// # Safety
/// As for [`int_get_any`], with `this` at the `ArrayPayload` subobject.
#[export_name = "_ZThn112_NK5realm12ArrayInteger7get_anyEm"]
pub unsafe extern "C" fn int_get_any_thunk(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
    // SAFETY: the subobject is this far into the object.
    unsafe { int_get_any(ret, this.sub(PAYLOAD_BASE), ndx) }
}

/// `size_t ArrayInteger::find_first_in_range(int64_t, int64_t, size_t, size_t) const`
///
/// # Safety
/// `this` must be an attached `ArrayInteger` with at least `end` elements.
#[export_name = "_ZNK5realm12ArrayInteger19find_first_in_rangeEllmm"]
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

/// `void ArrayInteger::init_from_ref(ref_type) noexcept override` →
/// `Array::init_from_ref(ref)` (inline; only this object emits it).
///
/// # Safety
/// `this` must be a constructed `ArrayInteger`, and `ref` a node in its allocator.
#[export_name = "_ZN5realm12ArrayInteger13init_from_refEm"]
pub unsafe extern "C" fn int_init_from_ref(this: *mut u8, r#ref: usize) {
    // SAFETY: same contract.
    unsafe { arr(this).init_from_ref(r#ref) };
}

/// # Safety
/// As for [`int_init_from_ref`], with `this` at the `ArrayPayload` subobject.
#[export_name = "_ZThn112_N5realm12ArrayInteger13init_from_refEm"]
pub unsafe extern "C" fn int_init_from_ref_thunk(this: *mut u8, r#ref: usize) {
    // SAFETY: the subobject is this far into the object.
    unsafe { int_init_from_ref(this.sub(PAYLOAD_BASE), r#ref) };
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
#[export_name = "_ZN5realm12ArrayIntNull12create_arrayENS_10NodeHeader4TypeEbmRNS_9AllocatorE"]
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
#[export_name = "_ZN5realm12ArrayIntNull13init_from_memENS_6MemRefE"]
pub unsafe extern "C" fn init_from_mem(this: *mut u8, mem: MemRef) {
    // SAFETY: same contract.
    unsafe { arr(this).init_from_mem(mem) };
}

/// `void ArrayIntNull::init_from_ref(ref_type) noexcept override`
///
/// # Safety
/// As for [`init_from_mem`], with the leaf's ref.
#[export_name = "_ZN5realm12ArrayIntNull13init_from_refEm"]
pub unsafe extern "C" fn init_from_ref(this: *mut u8, r#ref: usize) {
    // SAFETY: same contract.
    unsafe {
        let addr = translate(arr(this).alloc_ptr(), r#ref);
        init_from_mem(this, MemRef { addr, r#ref });
    }
}

/// # Safety
/// As for [`init_from_ref`], with `this` at the `ArrayPayload` subobject.
#[export_name = "_ZThn112_N5realm12ArrayIntNull13init_from_refEm"]
pub unsafe extern "C" fn init_from_ref_thunk(this: *mut u8, r#ref: usize) {
    // SAFETY: the subobject is this far into the object.
    unsafe { init_from_ref(this.sub(PAYLOAD_BASE), r#ref) };
}

/// `void ArrayIntNull::init_from_parent() noexcept`
///
/// # Safety
/// As for [`init_from_mem`]; the parent must hold the leaf's ref.
#[export_name = "_ZN5realm12ArrayIntNull16init_from_parentEv"]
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
#[export_name = "_ZNK5realm12ArrayIntNull18choose_random_nullEl"]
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
#[export_name = "_ZNK5realm12ArrayIntNull15can_use_as_nullEl"]
pub unsafe extern "C" fn can_use_as_null(this: *const u8, candidate: i64) -> bool {
    // SAFETY: same contract.
    unsafe { find_first(this, OptI64::some(candidate), 0, NPOS) == NPOS }
}

/// `void ArrayIntNull::replace_nulls_with(int64_t)`
///
/// # Safety
/// `this` must be an attached `ArrayIntNull` with a valid or null parent.
#[export_name = "_ZN5realm12ArrayIntNull18replace_nulls_withEl"]
pub unsafe extern "C-unwind" fn replace_nulls_with(this: *mut u8, new_null: i64) {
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
#[export_name = "_ZN5realm12ArrayIntNull20avoid_null_collisionEl"]
pub unsafe extern "C-unwind" fn avoid_null_collision(this: *mut u8, value: i64) {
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

/// `void ArrayIntNull::find_all(IntegerColumn*, value_type, size_t col_offset,
/// size_t begin, size_t end) const`
///
/// # Safety
/// `this` must be an attached `ArrayIntNull`. `end` must be `usize::MAX` or at most
/// its size. `result` must be an attached `IntegerColumn` that does not hold this
/// leaf.
#[export_name = "_ZNK5realm12ArrayIntNull8find_allEPNS_13IntegerColumnESt8optionalIlEmmm"]
pub unsafe extern "C-unwind" fn find_all(
    this: *const u8,
    result: *mut u8,
    value: OptI64,
    col_offset: usize,
    begin: usize,
    end: usize,
) {
    let a = NullableInts::new(this);
    let value = value.get();
    // SAFETY: every index is below the array's size.
    unsafe {
        let end = if end == NPOS { a.size() } else { end };
        for i in begin..end {
            if a.get(i) == value {
                integer_column_add(result, (col_offset + i) as i64);
            }
        }
    }
}

/// `bool ArrayIntNull::find(int cond, value_type, size_t, size_t, QueryStateBase*) const`
/// → `find_impl<cond>`: report each match to the state until it says to stop.
///
/// # Safety
/// `this` must be an attached `ArrayIntNull`. `end` must be `usize::MAX` or at most
/// its size. `state` must be a live `QueryStateBase`.
#[export_name = "_ZNK5realm12ArrayIntNull4findEiSt8optionalIlEmmPNS_14QueryStateBaseE"]
pub unsafe extern "C" fn find(this: *const u8, cond: i32, value: OptI64, start: usize, end: usize, state: *mut u8) -> bool {
    type Match = unsafe extern "C" fn(*mut u8, usize) -> bool;
    let a = NullableInts::new(this);
    let value = value.get();
    // SAFETY: every index is below the array's size, and the state's slot has this
    // type in every `QueryStateBase`.
    unsafe {
        let end = if end == NPOS { a.size() } else { end };
        let null = a.null();
        if cond == COND_EQUAL {
            if value == Some(null) {
                // The value equals the null value: it cannot be in the array.
                return true;
            }
            // Fall back to plain Array find, whose indexes are one higher. An
            // `ArrayWithFind` is a pointer to the array.
            return array_with_find_equal(&this, value.unwrap_or(null), start + 1, end + 1, usize::MAX, state);
        }
        for i in start..end {
            let v = a.get(i);
            let hit = match cond {
                COND_NOT_EQUAL => v != value,
                // An ordering never matches a null on either side.
                COND_GREATER => value.is_some() && v > value,
                COND_LESS => v.is_some() && v < value,
                COND_NONE => true,
                COND_LEFT_NOT_NULL => v.is_some(),
                _ => return false,
            };
            if hit && !vtable_fn::<Match>(state, L::QueryStateBase_match_VSLOT)(state, i) {
                return false; // tell caller to stop aggregating/search
            }
        }
        matches!(cond, COND_NOT_EQUAL | COND_GREATER | COND_LESS | COND_NONE | COND_LEFT_NOT_NULL)
    }
}

/// `size_t ArrayIntNull::find_first(value_type, size_t begin, size_t end) const`
/// → `find_first<Equal>`
///
/// # Safety
/// `this` must be an attached `ArrayIntNull`. `end` must be `usize::MAX` or at most
/// its size.
#[export_name = "_ZNK5realm12ArrayIntNull10find_firstESt8optionalIlEmm"]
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
#[export_name = "_ZNK5realm12ArrayIntNull19find_first_in_rangeEllmm"]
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

/// `void ArrayIntNull::get_chunk(size_t, value_type res[8]) const noexcept`. As in
/// C++, a null changes only the flag of its result.
///
/// # Safety
/// `this` must be an attached `ArrayIntNull` with more than `ndx` elements, and
/// `res` must point to eight optionals.
#[export_name = "_ZNK5realm12ArrayIntNull9get_chunkEmPSt8optionalIlE"]
pub unsafe extern "C" fn get_chunk(this: *const u8, ndx: usize, res: *mut OptI64) {
    let a = NullableInts::new(this);
    // SAFETY: same contract.
    unsafe {
        let null = a.null();
        for (i, v) in a.0.get_chunk(ndx + 1).into_iter().enumerate() {
            let r = res.add(i);
            if v == null {
                (*r).engaged = false;
            } else {
                *r = OptI64::some(v);
            }
        }
    }
}

/// `Mixed ArrayIntNull::get_any(size_t) const override` → `Mixed(get(ndx))`
///
/// # Safety
/// `this` must be an attached `ArrayIntNull` with more than `ndx` elements, and
/// `ret` writable.
#[export_name = "_ZNK5realm12ArrayIntNull7get_anyEm"]
pub unsafe extern "C" fn get_any(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
    // SAFETY: same contract.
    unsafe { write_mixed(ret, NullableInts::new(this).get(ndx)) };
    ret
}

/// # Safety
/// As for [`get_any`], with `this` at the `ArrayPayload` subobject.
#[export_name = "_ZThn112_NK5realm12ArrayIntNull7get_anyEm"]
pub unsafe extern "C" fn get_any_thunk(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
    // SAFETY: the subobject is this far into the object.
    unsafe { get_any(ret, this.sub(PAYLOAD_BASE), ndx) }
}

/// `void ArrayIntNull::move(ArrayIntNull& dst, size_t ndx)`
///
/// # Safety
/// `this` and `dst` must be attached and different `ArrayIntNull`s with valid or
/// null parents, and `this` must have at least `ndx` elements.
#[export_name = "_ZN5realm12ArrayIntNull4moveERS0_m"]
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

// --- ArrayInteger RTTI, vtable, destructors ------------------------------------------

pub mod rtti {
    use super::PAYLOAD_BASE;
    use crate::abi::layout as L;

    pub use crate::abi::vtable::Slot;

    use crate::node::array_payload_d2;

    extern "C" {
        #[link_name = "_ZdlPvm"]
        fn operator_delete_sized(p: *mut u8, size: usize);
        #[link_name = "_ZTVN10__cxxabiv121__vmi_class_type_infoE"]
        static VMI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "_ZTIN5realm5ArrayE"]
        static TYPEINFO_ARRAY: u8;
        #[link_name = "_ZTIN5realm12ArrayPayloadE"]
        static TYPEINFO_ARRAY_PAYLOAD: u8;
        #[link_name = "_ZNK5realm4Node13calc_byte_lenEmm"]
        fn node_calc_byte_len_();
        #[link_name = "_ZNK5realm4Node15calc_item_countEmm"]
        fn node_calc_item_count_();
        #[link_name = "_ZN5realm5Array16update_child_refEmm"]
        fn array_update_child_ref_();
        #[link_name = "_ZNK5realm5Array13get_child_refEm"]
        fn array_get_child_ref_();
        #[link_name = "_ZThn56_NK5realm5Array13get_child_refEm"]
        fn thunk56_get_child_ref_();
        #[link_name = "_ZThn56_N5realm5Array16update_child_refEmm"]
        fn thunk56_update_child_ref_();
        #[link_name = "_ZN5realm12ArrayInteger10set_parentEPNS_11ArrayParentEm"]
        fn set_parent_();
        #[link_name = "_ZThn112_N5realm12ArrayInteger10set_parentEPNS_11ArrayParentEm"]
        fn thunk112_set_parent_();
        #[link_name = "_ZNK5realm12ArrayPayload9need_specEv"]
        fn need_spec_();
        #[link_name = "_ZNK5realm12ArrayPayload8set_specEPNS_4SpecEm"]
        fn set_spec_();
    }

    const fn fp(f: unsafe extern "C" fn()) -> Slot {
        Slot(f as *const u8)
    }
    const fn word(v: i64) -> Slot {
        Slot(v as usize as *const u8)
    }

    /// `~ArrayInteger()`: store the three vptrs of ArrayInteger, then
    /// `~ArrayPayload` on the payload subobject (what GCC emitted).
    ///
    /// # Safety
    /// `this` must be a constructed `ArrayInteger` that is not used again.
    #[export_name = "_ZN5realm12ArrayIntegerD2Ev"]
    pub unsafe extern "C" fn dtor_d2(this: *mut u8) {
        let vt = VTABLE.as_ptr().cast::<u8>();
        // SAFETY: each subobject starts with its vptr.
        unsafe {
            this.cast::<*const u8>().write(vt.wrapping_add(L::ArrayInteger_VT_NODE));
            let parent = this.add(L::Array_ARRAYPARENT_BASE).cast::<*const u8>();
            parent.write(vt.wrapping_add(L::ArrayInteger_VT_PARENT));
            let payload = this.add(PAYLOAD_BASE);
            payload.cast::<*const u8>().write(vt.wrapping_add(L::ArrayInteger_VT_PAYLOAD));
            array_payload_d2(payload);
        }
    }
    /// # Safety
    /// As for [`dtor_d2`].
    #[export_name = "_ZN5realm12ArrayIntegerD1Ev"]
    pub unsafe extern "C" fn dtor_d1(this: *mut u8) {
        // SAFETY: same contract.
        unsafe { dtor_d2(this) };
    }
    /// # Safety
    /// As for [`dtor_d2`], and `this` must come from `operator new`.
    #[export_name = "_ZN5realm12ArrayIntegerD0Ev"]
    pub unsafe extern "C" fn dtor_d0(this: *mut u8) {
        // SAFETY: same contract.
        unsafe {
            dtor_d2(this);
            operator_delete_sized(this, L::ArrayInteger_SIZE);
        }
    }
    /// # Safety
    /// As for [`dtor_d1`], with `this` at the `ArrayParent` subobject.
    #[export_name = "_ZThn56_N5realm12ArrayIntegerD1Ev"]
    pub unsafe extern "C" fn thunk56_d1(this: *mut u8) {
        // SAFETY: the subobject is this far into the object.
        unsafe { dtor_d1(this.sub(L::Array_ARRAYPARENT_BASE)) };
    }
    /// # Safety
    /// As for [`dtor_d0`], with `this` at the `ArrayParent` subobject.
    #[export_name = "_ZThn56_N5realm12ArrayIntegerD0Ev"]
    pub unsafe extern "C" fn thunk56_d0(this: *mut u8) {
        // SAFETY: the subobject is this far into the object.
        unsafe { dtor_d0(this.sub(L::Array_ARRAYPARENT_BASE)) };
    }
    /// # Safety
    /// As for [`dtor_d1`], with `this` at the `ArrayPayload` subobject.
    #[export_name = "_ZThn112_N5realm12ArrayIntegerD1Ev"]
    pub unsafe extern "C" fn thunk112_d1(this: *mut u8) {
        // SAFETY: the subobject is this far into the object.
        unsafe { dtor_d1(this.sub(PAYLOAD_BASE)) };
    }
    /// # Safety
    /// As for [`dtor_d0`], with `this` at the `ArrayPayload` subobject.
    #[export_name = "_ZThn112_N5realm12ArrayIntegerD0Ev"]
    pub unsafe extern "C" fn thunk112_d0(this: *mut u8) {
        // SAFETY: the subobject is this far into the object.
        unsafe { dtor_d0(this.sub(PAYLOAD_BASE)) };
    }

    #[export_name = "_ZTSN5realm12ArrayIntegerE"]
    pub static TYPEINFO_NAME: [u8; 23] = *b"N5realm12ArrayIntegerE\0";

    /// `__vmi_class_type_info`: flags 0, 2 bases — Array public at 0 (0x2),
    /// ArrayPayload public at 112 (`112 << 8 | 0x2`).
    #[export_name = "_ZTIN5realm12ArrayIntegerE"]
    pub static TYPEINFO: [Slot; 7] = [
        Slot((&raw const VMI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TYPEINFO_NAME.as_ptr()),
        word(2 << 32), // __flags = 0, __base_count = 2
        Slot(&raw const TYPEINFO_ARRAY),
        word(0x2),
        Slot(&raw const TYPEINFO_ARRAY_PAYLOAD),
        word(((PAYLOAD_BASE as i64) << 8) | 0x2),
    ];

    #[export_name = "_ZTVN5realm12ArrayIntegerE"]
    pub static VTABLE: [Slot; 26] = [
        // primary: ArrayInteger / Array / Node
        word(0),
        Slot(TYPEINFO.as_ptr().cast()),
        Slot(dtor_d1 as *const u8),
        Slot(dtor_d0 as *const u8),
        fp(node_calc_byte_len_),
        fp(node_calc_item_count_),
        fp(array_update_child_ref_),
        fp(array_get_child_ref_),
        Slot(super::int_init_from_ref as *const u8),
        fp(set_parent_),
        Slot(super::int_get_any as *const u8),
        // ArrayParent in Array, at 56
        word(-(L::Array_ARRAYPARENT_BASE as i64)),
        Slot(TYPEINFO.as_ptr().cast()),
        Slot(thunk56_d1 as *const u8),
        Slot(thunk56_d0 as *const u8),
        fp(thunk56_get_child_ref_),
        fp(thunk56_update_child_ref_),
        // ArrayPayload, at 112
        word(-(PAYLOAD_BASE as i64)),
        Slot(TYPEINFO.as_ptr().cast()),
        Slot(thunk112_d1 as *const u8),
        Slot(thunk112_d0 as *const u8),
        Slot(super::int_init_from_ref_thunk as *const u8),
        fp(thunk112_set_parent_),
        Slot(super::int_get_any_thunk as *const u8),
        fp(need_spec_),
        fp(set_spec_),
    ];
    const _: () = assert!(
        L::ArrayInteger_VT_NODE == 16 && L::ArrayInteger_VT_PARENT == 104 && L::ArrayInteger_VT_PAYLOAD == 152
    );
}
