//! The aggregates of the values, and the functions that sort indices. Nothing here changes the file.

use super::Dictionary;
use crate::collection::base::Aggregate;
use crate::collection_parent::elem::{Elem, MixE, SumKind, F32, F64};
use crate::libstdcxx::{LocalVec, StdVec};
use crate::lst::agg::{aggregate, Total};
use crate::std_sort::sort;
use crate::table::COL_TYPE_MIXED;
use crate::types::{data_type, Mixed};

/// The order of the values at two indices.
fn compare_at(values: &[Mixed], compare: unsafe fn(&Mixed, &Mixed) -> bool, left: usize, right: usize) -> bool {
    // SAFETY: the data of both is in the dictionary, which does not change here.
    unsafe { compare(&values[left], &values[right]) }
}

impl Dictionary {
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

    /// `do_min()`, `do_max()`, `do_sum()` or `do_avg()`: null if there are no values for it. The
    /// dictionary must be attached.
    pub(crate) fn aggregate_attached(&self, kind: Aggregate) -> Mixed {
        // Throws
        match kind {
            Aggregate::Min | Aggregate::Max => {
                aggregate::<MixE>(Some(self.values()), kind).expect("values of any type have an order")
            }
            Aggregate::Sum => self.total(SumKind::Int).0.to_mixed(),
            Aggregate::Avg => {
                let (total, count) = self.total(SumKind::Double);
                if count == 0 { Mixed::NULL } else { total.average(count) }
            }
        }
    }

    /// `min()`, `max()`, `sum()` or `avg()`: `None` if the type of the values does not have that.
    pub(crate) fn aggregate(&self, kind: Aggregate) -> Option<Mixed> {
        use data_type::{DECIMAL, DOUBLE, FLOAT, INT, TIMESTAMP};
        let has_it = match self.value_type() {
            INT | FLOAT | DOUBLE | DECIMAL | COL_TYPE_MIXED => true,
            TIMESTAMP => matches!(kind, Aggregate::Min | Aggregate::Max),
            _ => false,
        };
        has_it.then(|| {
            // Throws
            if self.update() {
                self.aggregate_attached(kind)
            } else if kind == Aggregate::Sum {
                Mixed::from_int(0)
            } else {
                Mixed::NULL
            }
        })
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
    pub(crate) fn distinct(&self, indices: &mut StdVec<usize>, order: Option<bool>) {
        let values = self.sort_values(indices, order.unwrap_or(true)); // Throws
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
        if order.is_none() {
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
