//! `FieldValues`: the initial values for a new object, sorted by the index of their column.

use crate::cluster_tree::handle::FieldValue;
use crate::libstdcxx::StdVec;
use crate::std_sort::sort;
use crate::table::col_index;
use crate::types::Mixed;

/// `FieldValues(std::initializer_list<FieldValue>)`
///
/// # Safety
/// `this` must be writable, and `values` point to `len` values.
#[export_name = "_ZN5realm11FieldValuesC2ESt16initializer_listINS_10FieldValueEE"]
pub unsafe extern "C-unwind" fn field_values_c2(this: *mut StdVec<FieldValue>, values: *const FieldValue, len: usize) {
    let mut copy = StdVec::EMPTY;
    if len != 0 {
        copy.reserve(len); // Throws
        // SAFETY: same contract. A pointer to at least one value is not null.
        let values = unsafe { core::slice::from_raw_parts(values, len) };
        values.iter().for_each(|value| copy.push(*value));
        sort(copy.as_mut_slice(), |a, b| col_index(a.col_key) < col_index(b.col_key));
    }
    // SAFETY: same contract.
    unsafe { this.write(copy) }
}
/// # Safety
/// As for [`field_values_c2`].
#[export_name = "_ZN5realm11FieldValuesC1ESt16initializer_listINS_10FieldValueEE"]
pub unsafe extern "C-unwind" fn field_values_c1(this: *mut StdVec<FieldValue>, values: *const FieldValue, len: usize) {
    // SAFETY: same contract.
    unsafe { field_values_c2(this, values, len) } // Throws
}

/// `std::vector<FieldValue>::~vector()`: only frees the buffer. Other C++ files use it from here.
#[export_name = "_ZNSt6vectorIN5realm10FieldValueESaIS1_EED2Ev"]
pub extern "C" fn field_values_d2(this: &mut StdVec<FieldValue>) {
    this.free()
}
#[export_name = "_ZNSt6vectorIN5realm10FieldValueESaIS1_EED1Ev"]
pub extern "C" fn field_values_d1(this: &mut StdVec<FieldValue>) {
    this.free()
}

/// `void FieldValues::insert(ColKey, Mixed, bool is_default)`
#[export_name = "_ZN5realm11FieldValues6insertENS_6ColKeyENS_5MixedEb"]
pub extern "C-unwind" fn field_values_insert(
    this: &mut StdVec<FieldValue>,
    col_key: i64,
    value: Mixed,
    is_default: u32,
) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default = is_default as u8 != 0;
    let ndx = this.as_slice().partition_point(|other| col_index(other.col_key) < col_index(col_key));
    this.insert(ndx, FieldValue { col_key, value, is_default }); // Throws
}
