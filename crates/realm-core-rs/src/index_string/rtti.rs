//! Vtables, typeinfo and destructors of `StringIndex`, `SearchIndex` and
//! `IndexArray`. They are weak (COMDAT) in the C++ and index_string.cpp.o is
//! the first archive member to define them, so they must be defined here or
//! the linker would pull that object back in. Slot order read from
//! `objdump -r` of the oracle object.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::{find, fulltext, StringIndex};
use crate::abi::layout as L;
use crate::abi::vtable::address_point;
use crate::cxx::operator_delete;

pub use crate::abi::vtable::Slot;

extern "C" {
    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm5ArrayE"]
    static TYPEINFO_ARRAY: u8;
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
}

const fn fp(f: unsafe extern "C" fn()) -> Slot {
    Slot(f as *const u8)
}
const fn word(v: i64) -> Slot {
    Slot(v as usize as *const u8)
}

// ---------------------------------------------------------------------------
// IndexArray : public Array
// ---------------------------------------------------------------------------

/// `~IndexArray()` — `~Array` and `~Node` are trivial.
#[export_name = "_ZN5realm10IndexArrayD2Ev"]
pub extern "C" fn index_array_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm10IndexArrayD1Ev"]
pub extern "C" fn index_array_d1(_this: *mut u8) {}
/// The deleting destructor.
///
/// # Safety
/// `this` must be from `operator new`, and is not used again.
#[export_name = "_ZN5realm10IndexArrayD0Ev"]
pub unsafe extern "C" fn index_array_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { operator_delete(this, L::IndexArray_SIZE) }
}
#[export_name = "_ZThn56_N5realm10IndexArrayD1Ev"]
pub extern "C" fn index_array_thunk56_d1(_this: *mut u8) {}
/// The deleting destructor, called on the `ArrayParent` base.
///
/// # Safety
/// `this` must be that base of an array as for [`index_array_d0`].
#[export_name = "_ZThn56_N5realm10IndexArrayD0Ev"]
pub unsafe extern "C" fn index_array_thunk56_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { index_array_d0(this.sub(L::Array_ARRAYPARENT_BASE)) }
}

#[export_name = "_ZTSN5realm10IndexArrayE"]
pub static INDEX_ARRAY_TS: [u8; 21] = *b"N5realm10IndexArrayE\0";

#[export_name = "_ZTIN5realm10IndexArrayE"]
pub static INDEX_ARRAY_TI: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(INDEX_ARRAY_TS.as_ptr()),
    Slot(&raw const TYPEINFO_ARRAY),
];

#[export_name = "_ZTVN5realm10IndexArrayE"]
pub static INDEX_ARRAY_VTABLE: [Slot; 14] = [
    word(0),
    Slot(INDEX_ARRAY_TI.as_ptr().cast()),
    Slot(index_array_d1 as *const u8),
    Slot(index_array_d0 as *const u8),
    fp(node_calc_byte_len_),
    fp(node_calc_item_count_),
    fp(array_update_child_ref_),
    fp(array_get_child_ref_),
    word(-(L::Array_ARRAYPARENT_BASE as i64)),
    Slot(INDEX_ARRAY_TI.as_ptr().cast()),
    Slot(index_array_thunk56_d1 as *const u8),
    Slot(index_array_thunk56_d0 as *const u8),
    fp(thunk56_get_child_ref_),
    fp(thunk56_update_child_ref_),
];
const _: () = assert!(L::Array_VT_NODE == 0x10 && L::Array_VT_PARENT == 0x50 && L::Array_ARRAYPARENT_BASE == 0x38);

// ---------------------------------------------------------------------------
// SearchIndex (abstract) and StringIndex : public SearchIndex
// ---------------------------------------------------------------------------

#[export_name = "_ZTSN5realm11SearchIndexE"]
pub static SEARCH_INDEX_TS: [u8; 22] = *b"N5realm11SearchIndexE\0";

#[export_name = "_ZTIN5realm11SearchIndexE"]
pub static SEARCH_INDEX_TI: [Slot; 2] = [
    Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(SEARCH_INDEX_TS.as_ptr()),
];

#[export_name = "_ZTSN5realm11StringIndexE"]
pub static STRING_INDEX_TS: [u8; 22] = *b"N5realm11StringIndexE\0";

#[export_name = "_ZTIN5realm11StringIndexE"]
pub static STRING_INDEX_TI: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(STRING_INDEX_TS.as_ptr()),
    Slot(SEARCH_INDEX_TI.as_ptr().cast()),
];

/// `~StringIndex()`: restore the vptr, delete `m_array` (virtually).
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm11StringIndexD2Ev"]
pub unsafe extern "C-unwind" fn string_index_d2(this: *mut StringIndex) {
    // SAFETY: same contract. The index owns its array.
    unsafe {
        (*this).vptr = string_index_vptr();
        super::delete_index_array((*this).array);
    }
}
/// The complete object destructor, which is the same.
///
/// # Safety
/// As for [`string_index_d2`].
#[export_name = "_ZN5realm11StringIndexD1Ev"]
pub unsafe extern "C-unwind" fn string_index_d1(this: *mut StringIndex) {
    // SAFETY: same contract.
    unsafe { string_index_d2(this) }
}
/// The deleting destructor.
///
/// # Safety
/// As for [`string_index_d2`], and `this` must be from `operator new`.
#[export_name = "_ZN5realm11StringIndexD0Ev"]
pub unsafe extern "C-unwind" fn string_index_d0(this: *mut StringIndex) {
    // SAFETY: same contract.
    unsafe {
        string_index_d2(this);
        operator_delete(this.cast(), L::StringIndex_SIZE);
    }
}

#[export_name = "_ZTVN5realm11StringIndexE"]
pub static STRING_INDEX_VTABLE: [Slot; 17] = [
    word(0),
    Slot(STRING_INDEX_TI.as_ptr().cast()),
    Slot(string_index_d1 as *const u8),
    Slot(string_index_d0 as *const u8),
    Slot(fulltext::insert as *const u8),
    Slot(fulltext::set as *const u8),
    Slot(find::si_find_first as *const u8),
    Slot(find::si_find_all as *const u8),
    Slot(find::si_find_all_no_copy as *const u8),
    Slot(find::si_count as *const u8),
    Slot(fulltext::erase as *const u8),
    Slot(super::clear as *const u8),
    Slot(super::has_duplicate_values as *const u8),
    Slot(super::is_empty as *const u8),
    Slot(fulltext::insert_bulk as *const u8),
    Slot(fulltext::insert_bulk_list as *const u8),
    Slot(super::verify as *const u8),
];

#[inline]
pub(super) fn string_index_vptr() -> *const u8 {
    address_point(&STRING_INDEX_VTABLE)
}
