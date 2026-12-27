//! Port of `upstream/src/realm/array_string_short.cpp`.
//!
//! `ArrayStringShort : public Array` stores strings of up to 63 bytes as
//! fixed-width blocks of `m_width` bytes (`wtype_Multiply`, so the header's
//! width is bytes per element). Each block is the payload, zero padding, and a
//! last byte holding the number of padding zeros. A null is marked by a last
//! byte equal to `m_width`. Width 0 means every element is null (nullable) or
//! "" (not nullable).
//!
//! Widths are 0, 1, 2, 4, 8, 16, 32 or 64 (`round_up`). A wider value widens the
//! whole array in place, back to front, and the array never narrows. The block
//! bytes, the padding counts and the width are all in the file.
//!
//! ## Layout (measured): 112 bytes
//! The `Array` base, then `m_nullable` at 108 (in Array's tail padding).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::{iter, slice};

use crate::abi::array::{construct_array_at, Array, ArrayPtr, HEADER_SIZE};
use crate::abi::layout as L;
use crate::array_blobs_big::integer_column_add;
use crate::short_string::{block_width, decode, encode, widen};
pub use crate::types::StringData;
use crate::types::StringView;

const _: () = assert!(L::ArrayStringShort_SIZE == 0x70 && L::ArrayStringShort_m_nullable == 108);

const NPOS: usize = usize::MAX;

impl StringView {
    /// The view's bytes.
    ///
    /// # Safety
    /// `data` must be readable for `len` bytes, and not modified, during `'a`. It may
    /// be null if `len` is 0.
    #[inline]
    pub unsafe fn as_bytes<'a>(self) -> &'a [u8] {
        // SAFETY: the pointer is not null; the rest is the caller's guarantee.
        if self.data.is_null() { &[] } else { unsafe { slice::from_raw_parts(self.data, self.len) } }
    }
}

/// A C++ `ArrayStringShort`. A reference to one makes the promises of [`Array`], and that the
/// width is that of the class. The methods panic as those of `Array`.
#[repr(transparent)]
pub struct ArrayStringShort(pub(crate) Array);

impl ArrayStringShort {
    /// `ArrayStringShort(alloc)`: not attached, and not nullable.
    ///
    /// # Safety
    /// `this` must be writable, and `alloc` a valid allocator that outlives the array.
    pub(crate) unsafe fn construct(this: *mut Self, alloc: *const u8) {
        let vtable = rtti::VTABLE.as_ptr().cast::<u8>();
        // SAFETY: same contract. The vtable starts as that of `Array`.
        unsafe {
            construct_array_at(this.cast(), vtable.add(L::Array_VT_NODE), vtable.add(L::Array_VT_PARENT), alloc);
            *this.cast::<u8>().add(L::ArrayStringShort_m_nullable) = 0;
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    /// A string points into the array, or to a static "".
    pub(crate) fn get(&self, ndx: usize) -> Option<&[u8]> {
        assert!(ndx < self.len());
        // SAFETY: the array is attached and has this element, and is not changed while it is
        // borrowed.
        unsafe { ShortStrings(self.0.as_ptr()).get(ndx) }
    }

    /// `find_first(value)`, in the whole array.
    pub(crate) fn find_first(&self, value: StringData) -> Option<usize> {
        assert!(self.0.is_attached());
        // SAFETY: the array is attached.
        unsafe { ShortStrings(self.0.as_ptr()).find(value, 0, NPOS) }
    }

    pub(crate) fn insert(&mut self, ndx: usize, value: StringData) {
        assert!(ndx <= self.len());
        // SAFETY: the array is attached, and `ndx` is not past its end.
        unsafe { insert(self.0.as_mut_ptr().0, ndx, value) } // Throws
    }

    pub(crate) fn set(&mut self, ndx: usize, value: StringData) {
        assert!(ndx < self.len());
        // SAFETY: the array is attached and has this element.
        unsafe { set(self.0.as_mut_ptr().0, ndx, value) } // Throws
    }

    /// `erase`.
    pub(crate) fn remove(&mut self, ndx: usize) {
        assert!(ndx < self.len());
        // SAFETY: the array is attached and has this element.
        unsafe { erase(self.0.as_mut_ptr().0, ndx) } // Throws
    }

    /// `compare_string`: whether the strings are the same.
    pub(crate) fn has_same_strings(&self, other: &Self) -> bool {
        self.len() == other.len() && (0..self.len()).all(|i| self.get(i) == other.get(i))
    }
}

/// The value as the leaf sees it: if it is not nullable, a null counts as "".
fn normalize(value: Option<&[u8]>, nullable: bool) -> Option<&[u8]> {
    if nullable {
        value
    } else {
        Some(value.unwrap_or_default())
    }
}

/// A C++ `ArrayStringShort`. It is **attached** or **writable** when its array is.
/// The array's width is that of a block in bytes; at width 0, every element is the
/// default.
#[derive(Clone, Copy)]
struct ShortStrings(ArrayPtr);

impl ShortStrings {
    fn new(this: *const u8) -> Self {
        ShortStrings(ArrayPtr(this.cast_mut()))
    }

    /// # Safety
    /// Needs a constructed `ArrayStringShort`.
    unsafe fn nullable(self) -> bool {
        // SAFETY: the flag is inside the object.
        unsafe { *self.0 .0.add(L::ArrayStringShort_m_nullable) != 0 }
    }

    /// Element `ndx`. The result points into the leaf, or to a static "".
    ///
    /// # Safety
    /// Needs an attached leaf with more than `ndx` elements, which must not change
    /// during `'a`.
    unsafe fn get<'a>(self, ndx: usize) -> Option<&'a [u8]> {
        // SAFETY: the payload holds `size` blocks of `width` bytes.
        unsafe {
            let width = usize::from(self.0.width());
            let value = if width == 0 {
                None
            } else {
                decode(slice::from_raw_parts(self.0.data().add(ndx * width), width))
            };
            normalize(value, self.nullable())
        }
    }

    /// The first match in `begin..end`; `end` may be `NPOS` for the size.
    ///
    /// # Safety
    /// As for [`find_first`].
    unsafe fn find(self, value: StringData, begin: usize, end: usize) -> Option<usize> {
        // SAFETY: every index is below the leaf's size, and nothing changes the
        // leaf during the search.
        unsafe {
            let size = self.0.size();
            let nullable = self.nullable();
            let value = normalize(value.as_bytes(), nullable);
            if self.0.width() == 0 {
                // All elements are the default. As in C++, `end` is not looked at.
                return (value == normalize(None, nullable) && begin < size).then_some(begin);
            }
            (begin..if end == NPOS { size } else { end }).find(|&i| self.get(i) == value)
        }
    }
}

/// `StringData ArrayStringShort::get(size_t) const noexcept` (inline)
///
/// # Safety
/// `this` must be an attached `ArrayStringShort` with more than `ndx` elements.
pub(crate) unsafe fn get(this: *const u8, ndx: usize) -> StringData {
    // SAFETY: same contract; only the pointer and size are kept.
    match unsafe { ShortStrings::new(this).get(ndx) } {
        Some(value) => StringData { data: value.as_ptr(), size: value.len() },
        None => StringData::NULL,
    }
}

/// `bool ArrayStringShort::is_null(size_t) const`
///
/// # Safety
/// As for [`get`].
#[export_name = "_ZNK5realm16ArrayStringShort7is_nullEm"]
pub unsafe extern "C" fn is_null(this: *const u8, ndx: usize) -> bool {
    // SAFETY: same contract.
    unsafe { get(this, ndx) }.is_null()
}

/// `void ArrayStringShort::set_null(size_t)`
///
/// # Safety
/// As for [`set`].
#[export_name = "_ZN5realm16ArrayStringShort8set_nullEm"]
pub unsafe extern "C-unwind" fn set_null(this: *mut u8, ndx: usize) {
    // SAFETY: same contract.
    unsafe { set(this, ndx, StringData::NULL) };
}

/// `void ArrayStringShort::set(size_t, StringData)`
///
/// # Safety
/// `this` must be an attached `ArrayStringShort` with a valid or null parent and
/// more than `ndx` elements. `value.data` must be null or readable for
/// `value.size` bytes, which must be less than 64 and outside this leaf.
#[export_name = "_ZN5realm16ArrayStringShort3setEmNS_10StringDataE"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: StringData) {
    let leaf = ShortStrings::new(this);
    let a = leaf.0;
    // SAFETY: the leaf is attached. `alloc` and `copy_on_write` make it writable,
    // and every range is inside its `size` blocks. The payload is borrowed only
    // after they return.
    unsafe {
        let value = value.as_bytes();
        let old_width = usize::from(leaf.0.width());
        let nullable = leaf.nullable();
        if old_width == 0 && normalize(value, nullable) == normalize(None, nullable) {
            return; // every element already has this value
        }

        // Make room for the new value plus the padding count
        let len = value.map_or(0, <[u8]>::len);
        if old_width <= len {
            let new_width = block_width(len + 1);
            let size = a.size();
            a.alloc(size, new_width); // Throws
            widen(&mut a.payload_mut()[..size * new_width], old_width, new_width);
        } else if a.is_read_only() {
            if leaf.get(ndx) == value {
                return;
            }
            a.copy_on_write(); // Throws
        }

        let width = usize::from(leaf.0.width());
        encode(&mut a.payload_mut()[ndx * width..][..width], value);
    }
}

/// `void ArrayStringShort::insert(size_t, StringData)`
///
/// # Safety
/// As for [`set`], but the leaf must have at least `ndx` elements.
#[export_name = "_ZN5realm16ArrayStringShort6insertEmNS_10StringDataE"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: StringData) {
    let leaf = ShortStrings::new(this);
    // SAFETY: `alloc` makes the leaf writable with room for one more block.
    unsafe {
        let old_size = leaf.0.size();
        let width = usize::from(leaf.0.width());
        leaf.0.alloc(old_size + 1, width); // Throws

        // Make gap for new value
        leaf.0.payload_mut().copy_within(width * ndx..width * old_size, width * (ndx + 1));

        set(this, ndx, value);
    }
}

/// `void ArrayStringShort::erase(size_t)`
///
/// # Safety
/// `this` must be an attached `ArrayStringShort` with a valid or null parent and
/// more than `ndx` elements.
#[export_name = "_ZN5realm16ArrayStringShort5eraseEm"]
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    let leaf = ShortStrings::new(this);
    let a = leaf.0;
    // SAFETY: `copy_on_write` makes the leaf writable, and the blocks after `ndx`
    // are inside it.
    unsafe {
        a.copy_on_write(); // Throws

        let (size, width) = (a.size(), usize::from(leaf.0.width()));
        a.payload_mut().copy_within(width * (ndx + 1)..width * size, width * ndx);
        a.set_size_field(size - 1);
        a.set_header_size(size - 1);
    }
}

/// `size_t ArrayStringShort::calc_byte_len(size_t, size_t) const`: no rounding.
#[export_name = "_ZNK5realm16ArrayStringShort13calc_byte_lenEmm"]
pub extern "C" fn calc_byte_len(_this: *const u8, num_items: usize, width: usize) -> usize {
    HEADER_SIZE + num_items.wrapping_mul(width)
}

/// `size_t ArrayStringShort::calc_item_count(size_t, size_t) const noexcept`
#[export_name = "_ZNK5realm16ArrayStringShort15calc_item_countEmm"]
pub extern "C" fn calc_item_count(_this: *const u8, bytes: usize, width: usize) -> usize {
    if width == 0 {
        return usize::MAX; // zero-width gives infinite space
    }
    (bytes - HEADER_SIZE) / width
}

/// `size_t ArrayStringShort::count(StringData, size_t, size_t) const noexcept`
///
/// # Safety
/// As for [`find_first`].
#[export_name = "_ZNK5realm16ArrayStringShort5countENS_10StringDataEmm"]
pub unsafe extern "C" fn count(this: *const u8, value: StringData, begin: usize, end: usize) -> usize {
    // SAFETY: same contract; the search continues after each match.
    let next = |from| unsafe { ShortStrings::new(this).find(value, from, end) };
    iter::successors(next(begin), |i| next(i + 1)).count()
}

/// `size_t ArrayStringShort::find_first(StringData, size_t, size_t) const noexcept`
///
/// # Safety
/// `this` must be an attached `ArrayStringShort`. `end` must be `usize::MAX` or at
/// most its size. `value.data` must be null or readable for `value.size` bytes.
#[export_name = "_ZNK5realm16ArrayStringShort10find_firstENS_10StringDataEmm"]
pub unsafe extern "C" fn find_first(this: *const u8, value: StringData, begin: usize, end: usize) -> usize {
    // SAFETY: same contract.
    unsafe { ShortStrings::new(this).find(value, begin, end) }.unwrap_or(NPOS)
}

/// `void ArrayStringShort::find_all(IntegerColumn&, StringData, size_t add_offset,
/// size_t begin, size_t end)`
///
/// # Safety
/// As for [`find_first`]. `result` must be an attached `IntegerColumn` that does
/// not hold this leaf.
#[export_name = "_ZN5realm16ArrayStringShort8find_allERNS_13IntegerColumnENS_10StringDataEmmm"]
pub unsafe extern "C-unwind" fn find_all(
    this: *mut u8,
    result: *mut u8,
    value: StringData,
    add_offset: usize,
    mut begin: usize,
    end: usize,
) {
    // SAFETY: same contract; the search continues after each match.
    unsafe {
        while let Some(ndx) = ShortStrings::new(this).find(value, begin, end) {
            integer_column_add(result, (add_offset + ndx) as i64); // Throws
            begin = ndx + 1;
        }
    }
}

/// `bool ArrayStringShort::compare_string(const ArrayStringShort&) const noexcept`
///
/// # Safety
/// `this` and `c` must be attached `ArrayStringShort`s.
#[export_name = "_ZNK5realm16ArrayStringShort14compare_stringERKS0_"]
pub unsafe extern "C" fn compare_string(this: *const u8, c: *const u8) -> bool {
    let (a, b) = (ShortStrings::new(this), ShortStrings::new(c));
    // SAFETY: every index is below both sizes.
    unsafe {
        let n = a.0.size();
        b.0.size() == n && (0..n).all(|i| a.get(i) == b.get(i))
    }
}

// --- RTTI, vtable, destructors (sole definitions: this object) ---------------

pub mod rtti {
    use crate::abi::layout as L;

    pub use crate::abi::vtable::Slot;

    extern "C" {
        #[link_name = "_ZdlPvm"]
        fn operator_delete_sized(p: *mut u8, size: usize);
        #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
        static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "_ZTIN5realm5ArrayE"]
        static TYPEINFO_ARRAY: u8;
        #[link_name = "_ZN5realm5Array16update_child_refEmm"]
        fn array_update_child_ref_();
        #[link_name = "_ZNK5realm5Array13get_child_refEm"]
        fn array_get_child_ref_();
        #[link_name = "_ZThn56_NK5realm5Array13get_child_refEm"]
        fn thunk56_get_child_ref_();
        #[link_name = "_ZThn56_N5realm5Array16update_child_refEmm"]
        fn thunk56_update_child_ref_();
    }

    const fn fp(f: unsafe extern "C" fn()) -> Slot {
        Slot(f as *const u8)
    }
    const fn word(v: i64) -> Slot {
        Slot(v as usize as *const u8)
    }

    /// `~ArrayStringShort()` — empty; `~Array`/`~Node` are trivial.
    #[export_name = "_ZN5realm16ArrayStringShortD2Ev"]
    pub extern "C" fn dtor_d2(_this: *mut u8) {}
    #[export_name = "_ZN5realm16ArrayStringShortD1Ev"]
    pub extern "C" fn dtor_d1(_this: *mut u8) {}
    /// # Safety
    /// `this` must be an `ArrayStringShort` from `operator new`.
    #[export_name = "_ZN5realm16ArrayStringShortD0Ev"]
    pub unsafe extern "C" fn dtor_d0(this: *mut u8) {
        // SAFETY: same contract; the class has this size.
        unsafe { operator_delete_sized(this, L::ArrayStringShort_SIZE) };
    }
    #[export_name = "_ZThn56_N5realm16ArrayStringShortD1Ev"]
    pub extern "C" fn thunk56_d1(_this: *mut u8) {}
    /// # Safety
    /// As for [`dtor_d0`], with `this` at the `ArrayParent` subobject.
    #[export_name = "_ZThn56_N5realm16ArrayStringShortD0Ev"]
    pub unsafe extern "C" fn thunk56_d0(this: *mut u8) {
        // SAFETY: the subobject is this far into the object.
        unsafe { dtor_d0(this.sub(L::Array_ARRAYPARENT_BASE)) };
    }

    #[export_name = "_ZTSN5realm16ArrayStringShortE"]
    pub static TYPEINFO_NAME: [u8; 27] = *b"N5realm16ArrayStringShortE\0";

    #[export_name = "_ZTIN5realm16ArrayStringShortE"]
    pub static TYPEINFO: [Slot; 3] = [
        Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TYPEINFO_NAME.as_ptr()),
        Slot(&raw const TYPEINFO_ARRAY),
    ];

    #[export_name = "_ZTVN5realm16ArrayStringShortE"]
    pub static VTABLE: [Slot; 14] = [
        word(0),
        Slot(TYPEINFO.as_ptr().cast()),
        Slot(dtor_d1 as *const u8),
        Slot(dtor_d0 as *const u8),
        Slot(super::calc_byte_len as *const u8),
        Slot(super::calc_item_count as *const u8),
        fp(array_update_child_ref_),
        fp(array_get_child_ref_),
        word(-(L::Array_ARRAYPARENT_BASE as i64)),
        Slot(TYPEINFO.as_ptr().cast()),
        Slot(thunk56_d1 as *const u8),
        Slot(thunk56_d0 as *const u8),
        fp(thunk56_get_child_ref_),
        fp(thunk56_update_child_ref_),
    ];
}
