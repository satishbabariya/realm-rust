//! `FieldValues`: the initial values for a new object, sorted by the index of their column.

use crate::cluster_tree::FieldValue;
use crate::libstdcxx::StdVec;
use crate::table::col_index;
use crate::types::Mixed;

/// `void FieldValues::insert(ColKey, Mixed, bool is_default)`
pub fn field_values_insert<'a>(
    this: &mut StdVec<FieldValue<'a>>,
    col_key: i64,
    value: Mixed<'a>,
    is_default: u32,
) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_default = is_default as u8 != 0;
    let ndx = this.as_slice().partition_point(|other| col_index(other.col_key) < col_index(col_key));
    this.insert(ndx, FieldValue { col_key, value, is_default }); // Throws
}
