//! The aggregates of the values, and the functions that sort indices. Nothing here changes the file.

use super::Dictionary;
use crate::collection_parent::elem::{Elem, MixE, SumKind, F32, F64};
use crate::collection_parent::set_t::OptBoolArg;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::lst::agg::{min_max, Total};
use crate::std_sort::sort;
use crate::table::COL_TYPE_MIXED;
use crate::types::{data_type, Mixed};

/// Sets an output parameter, which can be missing.
fn set_out(out: Option<&mut usize>, value: usize) {
    if let Some(out) = out {
        *out = value;
    }
}

/// The order of the values at two indices.
fn compare_at(values: &[Mixed], compare: unsafe fn(&Mixed, &Mixed) -> bool, left: usize, right: usize) -> bool {
    // SAFETY: the data of both is in the dictionary, which does not change here.
    unsafe { compare(&values[left], &values[right]) }
}

impl Dictionary {
    /// `do_min(ndx)` or `do_max(ndx)`: the index is `npos` if there is no result, which is then null.
    pub(crate) fn min_max_attached(&self, mut ndx: Option<&mut usize>, max: bool) -> Option<Mixed> {
        set_out(ndx.as_deref_mut(), usize::MAX);
        // SAFETY: this is the tree of values.
        let result = unsafe { min_max::<MixE>(self.values().as_ptr(), ndx, max) }; // Throws
        Some(result.m)
    }

    /// `min(ndx)` or `max(ndx)`: `None` if the type has no order.
    pub(crate) fn min_max(&self, ndx: Option<&mut usize>, max: bool) -> Option<Mixed> {
        use data_type::{DECIMAL, DOUBLE, FLOAT, INT, TIMESTAMP};
        if !matches!(self.value_type(), INT | FLOAT | DOUBLE | DECIMAL | TIMESTAMP | COL_TYPE_MIXED) {
            return None;
        }
        // Throws
        if self.update() {
            self.min_max_attached(ndx, max) // Throws
        } else {
            set_out(ndx, usize::MAX);
            Some(Mixed::NULL)
        }
    }

    /// Adds the values that are numbers, and counts those. `int` is the type for integers.
    fn total(&self, int: SumKind) -> (Total, usize) {
        let value_type = self.value_type();
        let mut total = Total::zero(match value_type {
            data_type::INT => int,
            data_type::FLOAT | data_type::DOUBLE => SumKind::Double,
            _ => SumKind::Mixed,
        });
        let mut count = 0;
        let visit = |value: Mixed, _| {
            let number = match value_type {
                data_type::INT | data_type::FLOAT | data_type::DOUBLE if value.is_null() => None,
                data_type::INT if int == SumKind::Double => F64::agg(&(value.int_val() as f64)),
                data_type::INT => crate::collection_parent::elem::I64::agg(&value.int_val()),
                data_type::FLOAT => F32::agg(&F32::from_mixed(&value)),
                data_type::DOUBLE => F64::agg(&F64::from_mixed(&value)),
                _ => {
                    count += usize::from(total.add_mixed(&value));
                    None
                }
            };
            count += usize::from(number.is_some_and(|number| total.add(number)));
        };
        // SAFETY: the function does not change the tree.
        unsafe { self.values().for_each(visit) }; // Throws
        (total, count)
    }

    /// `do_sum(count)`
    pub(crate) fn sum_attached(&self, count: Option<&mut usize>) -> Option<Mixed> {
        let (total, counted) = self.total(SumKind::Int); // Throws
        set_out(count, counted);
        Some(total.to_mixed())
    }

    /// `do_avg(count)`: null if there are no numbers.
    pub(crate) fn avg_attached(&self, count: Option<&mut usize>) -> Option<Mixed> {
        let (total, counted) = self.total(SumKind::Double); // Throws
        set_out(count, counted);
        Some(if counted == 0 { Mixed::NULL } else { total.average(counted) })
    }

    fn has_numbers(&self) -> bool {
        use data_type::{DECIMAL, DOUBLE, FLOAT, INT};
        matches!(self.value_type(), INT | FLOAT | DOUBLE | DECIMAL | COL_TYPE_MIXED)
    }

    /// `sum(count)`: `None` if the values are not numbers.
    pub(crate) fn sum(&self, count: Option<&mut usize>) -> Option<Mixed> {
        if !self.has_numbers() {
            return None;
        }
        // Throws
        if self.update() {
            self.sum_attached(count) // Throws
        } else {
            set_out(count, 0);
            Some(Mixed::from_int(0))
        }
    }

    /// `avg(count)`: `None` if the values are not numbers.
    pub(crate) fn avg(&self, count: Option<&mut usize>) -> Option<Mixed> {
        if !self.has_numbers() {
            return None;
        }
        // Throws
        if self.update() {
            self.avg_attached(count) // Throws
        } else {
            set_out(count, 0);
            Some(Mixed::NULL)
        }
    }

    /// `align_indices(indices)`: makes it as long as the dictionary. Indices that are there stay.
    pub(crate) fn align_indices(&self, indices: &mut StdVec<usize>) {
        let len = self.len(); // Throws
        indices.reserve(len); // Throws
        if len < indices.len() {
            indices.clear();
        }
        for ndx in indices.len()..len {
            indices.push(ndx);
        }
    }

    /// `m_values->get_all()`
    fn all_values(&self) -> LocalVec<Mixed> {
        let mut all = LocalVec::new();
        all.reserve(self.values().len()); // Throws
        // SAFETY: the function does not change the tree.
        unsafe { self.values().for_each(|value, _| all.push(value)) }; // Throws
        all
    }

    /// Sorts the indices by value, and gives the values.
    fn sort_values(&self, indices: &mut StdVec<usize>, ascending: bool) -> LocalVec<Mixed> {
        self.align_indices(indices); // Throws
        let values = self.all_values(); // Throws
        let all = &values;
        sort(indices.as_mut_slice(), |&a, &b| {
            let (left, right) = if ascending { (a, b) } else { (b, a) };
            compare_at(all, MixE::lt, left, right)
        });
        values
    }

    /// `sort(indices, ascending)`: the indices in the order of their values.
    pub(crate) fn sort(&self, indices: &mut StdVec<usize>, ascending: bool) {
        self.sort_values(indices, ascending); // Throws
    }

    /// `distinct(indices, sort_order)`: one index for each value, in the order of the indices if there
    /// is no other one.
    pub(crate) fn distinct(&self, indices: &mut StdVec<usize>, order: OptBoolArg) {
        let values = self.sort_values(indices, !order.e || order.v != 0); // Throws
        // `std::unique`
        let entries = indices.as_mut_slice();
        let mut kept = 0;
        for ndx in 0..entries.len() {
            if kept == 0 || !compare_at(&values, MixE::eq, entries[kept - 1], entries[ndx]) {
                entries[kept] = entries[ndx];
                kept += 1;
            }
        }
        indices.truncate(kept);
        if !order.e {
            sort(indices.as_mut_slice(), |a, b| a < b);
        }
    }

    /// `sort_keys(indices, ascending)`: the keys are in order.
    pub(crate) fn sort_keys(&self, indices: &mut StdVec<usize>, ascending: bool) {
        self.align_indices(indices); // Throws
        if ascending {
            sort(indices.as_mut_slice(), |a, b| a < b);
        } else {
            sort(indices.as_mut_slice(), |a, b| a > b);
        }
    }
}
