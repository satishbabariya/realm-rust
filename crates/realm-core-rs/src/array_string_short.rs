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

use crate::abi::array::{memmove, ArrayPtr, HEADER_SIZE};
use crate::abi::layout as L;
use crate::array_blobs_big::integer_column_add;

const _: () = assert!(L::ArrayStringShort_SIZE == 0x70 && L::ArrayStringShort_m_nullable == 108);

const NPOS: usize = usize::MAX;

/// `realm::StringData` — `{const char*, size_t}`, passed and returned in two
/// registers. `data == null` is `realm::null()`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StringData {
    pub data: *const u8,
    pub size: usize,
}
const _: () = assert!(core::mem::size_of::<StringData>() == L::StringData_SIZE);

/// The literal `""` the C++ returns for a non-nullable empty value.
static EMPTY: [u8; 1] = [0];

impl StringData {
    pub const NULL: StringData = StringData { data: core::ptr::null(), size: 0 };
    #[inline]
    fn empty() -> StringData {
        StringData { data: EMPTY.as_ptr(), size: 0 }
    }
    #[inline]
    pub fn is_null(self) -> bool {
        self.data.is_null()
    }
    /// `operator==(StringData, StringData)`: size, nullness, then bytes.
    pub unsafe fn eq(self, b: StringData) -> bool {
        self.size == b.size
            && self.is_null() == b.is_null()
            && (self.size == 0 || core::slice::from_raw_parts(self.data, self.size) == core::slice::from_raw_parts(b.data, b.size))
    }
}

#[inline]
unsafe fn nullable(this: *const u8) -> bool {
    *this.add(L::ArrayStringShort_m_nullable) != 0
}
#[inline]
unsafe fn width(a: ArrayPtr) -> usize {
    a.width() as usize
}

/// Round up to the nearest block length: 0, 1, 2, 4, 8, 16, 32, 64, 128, 256.
fn round_up(mut size: usize) -> usize {
    if size <= 2 {
        return size;
    }
    size -= 1;
    size |= size >> 1;
    size |= size >> 2;
    size |= size >> 4;
    size += 1;
    size
}

/// `(m_width - 1) - data[m_width - 1]`: `uint8_t` and (signed) `char` promote
/// to `int`; the result converts to `size_t`, so a null (last byte == width)
/// gives `size_t(-1)`.
#[inline]
unsafe fn block_size(data: *const u8, w: usize) -> usize {
    ((w as i32 - 1) - (*data.add(w - 1) as i8 as i32)) as isize as usize
}

/// `StringData ArrayStringShort::get(size_t) const noexcept` (inline)
pub(crate) unsafe fn get(this: *const u8, ndx: usize) -> StringData {
    let a = ArrayPtr(this.cast_mut());
    let w = width(a);
    if w == 0 {
        return if nullable(this) { StringData::NULL } else { StringData::empty() };
    }
    let data = a.data().add(ndx * w);
    let array_size = block_size(data, w);
    if array_size == usize::MAX {
        return if nullable(this) { StringData::NULL } else { StringData::empty() };
    }
    StringData { data, size: array_size }
}

/// `bool ArrayStringShort::is_null(size_t) const`
#[export_name = "_ZNK5realm16ArrayStringShort7is_nullEm"]
pub unsafe extern "C" fn is_null(this: *const u8, ndx: usize) -> bool {
    get(this, ndx).is_null()
}

/// `void ArrayStringShort::set_null(size_t)`
#[export_name = "_ZN5realm16ArrayStringShort8set_nullEm"]
pub unsafe extern "C-unwind" fn set_null(this: *mut u8, ndx: usize) {
    set(this, ndx, StringData::NULL);
}

/// `void ArrayStringShort::set(size_t, StringData)`
#[export_name = "_ZN5realm16ArrayStringShort3setEmNS_10StringDataE"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: StringData) {
    let a = ArrayPtr(this);

    // m_width == 0: every element is already null (nullable) or "" (not).
    let matches_zero_width = if nullable(this) { value.is_null() } else { value.size == 0 };
    if matches_zero_width && width(a) == 0 {
        return;
    }

    // Make room for the new value plus a zero-termination
    if width(a) <= value.size {
        let new_width = round_up(value.size + 1);
        let old_width = width(a);
        let size = a.size();
        a.alloc(size, new_width); // Throws

        let base = a.data();
        let mut new_end = base.add(size * new_width);

        if old_width > 0 {
            // Expand the old values in reverse order
            let mut old_end = base.add(size * old_width) as *const u8;
            while new_end != base {
                new_end = new_end.sub(1);
                old_end = old_end.sub(1);
                // char(*old_end + (new_width - old_width)): int arithmetic, truncated
                *new_end = ((*old_end as i8 as i64) + (new_width - old_width) as i64) as u8;
                // extend 0-padding
                let new_begin = new_end.sub(new_width - old_width);
                core::ptr::write_bytes(new_begin, 0, new_width - old_width);
                new_end = new_begin;
                // copy string payload. `old_end - old_begin` is old_width - 1,
                // always < old_width, so the payload is always copied (nulls too).
                let old_begin = old_end.sub(old_width - 1);
                if ((old_end as usize) - (old_begin as usize)) < old_width {
                    let n = old_width - 1;
                    // std::copy_backward: memmove semantics for dest past src
                    memmove(new_end.sub(n), old_begin, n);
                    new_end = new_end.sub(n);
                }
                old_end = old_begin;
            }
        } else {
            // old_width == 0. Expand to new width.
            while new_end != base {
                new_end = new_end.sub(1);
                *new_end = new_width as u8;
                let new_begin = new_end.sub(new_width - 1);
                core::ptr::write_bytes(new_begin, 0, new_width - 1);
                new_end = new_begin;
            }
        }
    } else if a.is_read_only() {
        if get(this, ndx).eq(value) {
            return;
        }
        a.copy_on_write();
    }

    // Set the value
    let w = width(a);
    let mut begin = a.data().add(ndx * w);
    let end = begin.add(w - 1);
    if value.size != 0 {
        core::ptr::copy_nonoverlapping(value.data, begin, value.size);
    }
    begin = begin.add(value.size);
    core::ptr::write_bytes(begin, 0, end as usize - begin as usize); // Pad with zero bytes

    if value.is_null() {
        *end = w as u8;
    } else {
        *end = (end as usize - begin as usize) as u8;
    }
}

/// `void ArrayStringShort::insert(size_t, StringData)`
#[export_name = "_ZN5realm16ArrayStringShort6insertEmNS_10StringDataE"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: StringData) {
    let a = ArrayPtr(this);
    let old_size = a.size();
    let w = width(a);
    a.alloc(old_size + 1, w); // Throws

    // Make gap for new value
    let d = a.data();
    memmove(d.add(w * (ndx + 1)), d.add(w * ndx), w * (old_size - ndx));

    set(this, ndx, value);
}

/// `void ArrayStringShort::erase(size_t)`
#[export_name = "_ZN5realm16ArrayStringShort5eraseEm"]
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    let a = ArrayPtr(this);
    a.copy_on_write(); // Throws

    let size = a.size();
    if ndx < size - 1 {
        let w = width(a);
        let new_begin = a.data().add(ndx * w);
        let old_begin = new_begin.add(w);
        let old_end = a.data().add(size * w);
        // safe_copy_n: a forward copy onto a lower address
        memmove(new_begin, old_begin, old_end as usize - old_begin as usize);
    }

    a.set_size_field(size - 1);
    a.set_header_size(size - 1);
}

/// `size_t ArrayStringShort::calc_byte_len(size_t, size_t) const` — no rounding.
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
#[export_name = "_ZNK5realm16ArrayStringShort5countENS_10StringDataEmm"]
pub unsafe extern "C" fn count(this: *const u8, value: StringData, begin: usize, end: usize) -> usize {
    let mut num_matches = 0;
    let mut begin_2 = begin;
    loop {
        let ndx = find_first(this, value, begin_2, end);
        if ndx == NPOS {
            break;
        }
        num_matches += 1;
        begin_2 = ndx + 1;
    }
    num_matches
}

/// `size_t ArrayStringShort::find_first(StringData, size_t, size_t) const noexcept`
#[export_name = "_ZNK5realm16ArrayStringShort10find_firstENS_10StringDataEmm"]
pub unsafe extern "C" fn find_first(this: *const u8, value: StringData, begin: usize, mut end: usize) -> usize {
    let a = ArrayPtr(this.cast_mut());
    let size = a.size();
    if end == usize::MAX {
        end = size;
    }
    let w = width(a);
    let nl = nullable(this);

    if w == 0 {
        let hit = if nl { value.is_null() } else { value.size == 0 };
        return if hit && begin < size { begin } else { NPOS };
    }

    let value_size = value.size;
    // A string can never be wider than the column width
    if w <= value_size {
        return NPOS;
    }

    if if nl { value.is_null() } else { value_size == 0 } {
        for i in begin..end {
            let hit = if nl { is_null(this, i) } else { get(this, i).size == 0 };
            if hit {
                return i;
            }
        }
    } else if value_size == 0 {
        let data = a.data().add(w - 1);
        for i in begin..end {
            let data_i_size = ((w - 1) as isize - (*data.add(i * w) as i8 as isize)) as usize;
            if data_i_size == 0 {
                return i;
            }
        }
    } else {
        let needle = core::slice::from_raw_parts(value.data, value_size);
        for i in begin..end {
            let data = a.data().add(i * w);
            if core::slice::from_raw_parts(data, value_size) == needle {
                let data_size = block_size(data, w);
                if data_size == value_size {
                    return i;
                }
            }
        }
    }
    NPOS
}

/// `void ArrayStringShort::find_all(IntegerColumn&, StringData, size_t add_offset,
/// size_t begin, size_t end)`
#[export_name = "_ZN5realm16ArrayStringShort8find_allERNS_13IntegerColumnENS_10StringDataEmmm"]
pub unsafe extern "C-unwind" fn find_all(
    this: *mut u8,
    result: *mut u8,
    value: StringData,
    add_offset: usize,
    begin: usize,
    end: usize,
) {
    let mut begin_2 = begin;
    loop {
        let ndx = find_first(this, value, begin_2, end);
        if ndx == NPOS {
            break;
        }
        integer_column_add(result, (add_offset + ndx) as i64); // Throws
        begin_2 = ndx + 1;
    }
}

/// `bool ArrayStringShort::compare_string(const ArrayStringShort&) const noexcept`
#[export_name = "_ZNK5realm16ArrayStringShort14compare_stringERKS0_"]
pub unsafe extern "C" fn compare_string(this: *const u8, c: *const u8) -> bool {
    let n = ArrayPtr(this.cast_mut()).size();
    if ArrayPtr(c.cast_mut()).size() != n {
        return false;
    }
    for i in 0..n {
        if !get(this, i).eq(get(c, i)) {
            return false;
        }
    }
    true
}

// --- RTTI, vtable, destructors (sole definitions: this object) ---------------

pub mod rtti {
    use crate::abi::layout as L;

    #[repr(transparent)]
    pub struct Slot(*const u8);
    unsafe impl Sync for Slot {}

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
    #[export_name = "_ZN5realm16ArrayStringShortD0Ev"]
    pub unsafe extern "C" fn dtor_d0(this: *mut u8) {
        operator_delete_sized(this, L::ArrayStringShort_SIZE);
    }
    #[export_name = "_ZThn56_N5realm16ArrayStringShortD1Ev"]
    pub extern "C" fn thunk56_d1(_this: *mut u8) {}
    #[export_name = "_ZThn56_N5realm16ArrayStringShortD0Ev"]
    pub unsafe extern "C" fn thunk56_d0(this: *mut u8) {
        dtor_d0(this.sub(L::Array_ARRAYPARENT_BASE));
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
