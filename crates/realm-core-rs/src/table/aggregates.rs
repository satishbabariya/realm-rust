//! `Table::aggregate<T>` and `AggregateHelper<Table>` (sum, avg, min, max).

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::*;
use crate::abi::decimal::Decimal128;
use crate::cluster_tree::Step;
use crate::decimal128::div_usize;
use crate::query::state::{Best, Collect, QueryState, Total};
use crate::types::{data_type, Mixed, OptMixed, Timestamp};

const NULL_FLOAT_BITS: u32 = 0x7fc0_00aa;
const NULL_DOUBLE_BITS: u64 = 0x7ff8_0000_0000_00aa;

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

/// `Mixed(double)`
pub(crate) fn mixed_double(value: f64) -> Mixed {
    if value.to_bits() == NULL_DOUBLE_BITS { Mixed::NULL } else { Mixed::from_double(value) }
}

/// `Mixed(float)`
pub(crate) fn mixed_float(value: f32) -> Mixed {
    if value.to_bits() == NULL_FLOAT_BITS {
        Mixed::NULL
    } else {
        Mixed::new(data_type::FLOAT, [value.to_bits().into(), 0])
    }
}

/// `Mixed(Decimal128)`
pub(crate) fn mixed_decimal(value: &Decimal128) -> Mixed {
    if value.is_null() { Mixed::NULL } else { Mixed::new(data_type::DECIMAL, value.w) }
}

/// `Mixed(Timestamp)`
pub(crate) fn mixed_timestamp(value: &Timestamp) -> Mixed {
    if value.is_null {
        Mixed::NULL
    } else {
        Mixed::new(data_type::TIMESTAMP, [value.seconds as u64, (value.nanoseconds as u32).into()])
    }
}

/// What gives the state the objects that an aggregate goes over.
pub(crate) trait Pass: FnOnce(&mut QueryState) {}
impl<F: FnOnce(&mut QueryState)> Pass for F {}

/// `Table::aggregate<T>(state, col_key)`: gives the state all objects of the table.
pub(crate) fn aggregate(t: &Table, state: &mut QueryState) {
    // Throws
    t.clusters.traverse(|cluster| {
        state.set_cluster(cluster); // Throws
        _ = (0..cluster.len()).all(|row| state.match_row(cluster, row));
        Step::Next
    });
}

// ---------------------------------------------------------------------------
// AggregateHelper
// ---------------------------------------------------------------------------

/// Whether the column has a value for each object. Throws if the table does not have the column.
pub(crate) fn is_scalar(t: &Table, col_key: i64) -> bool {
    t.check_column(col_key); // Throws
    col_attrs(col_key) & ATTR_COLLECTION == 0
}

/// The sum and the number of values in it, if the column is of a type that has a sum.
fn run_sum(t: &Table, col_key: i64, pass: impl Pass) -> Option<(Total, usize)> {
    let zero = match col_type(col_key) {
        COL_TYPE_INT => Total::Int(0),
        COL_TYPE_FLOAT | COL_TYPE_DOUBLE => Total::Double(0.0),
        COL_TYPE_DECIMAL | COL_TYPE_MIXED => Total::Decimal(Decimal128::new()),
        _ => return None,
    };
    let mut state = QueryState::of_values(t, col_key, Collect::Sum(zero));
    pass(&mut state); // Throws
    match state.into_collected() {
        (Collect::Sum(total), count) => Some((total, count)),
        _ => unreachable!("the state is of a sum"),
    }
}

/// `AggregateHelper<Target>::sum(table, target, column)`, where `pass` goes over the target.
pub(crate) fn helper_sum(t: &Table, col_key: i64, pass: impl Pass) -> OptMixed {
    if !is_scalar(t, col_key) {
        return None.into();
    }
    let sum = run_sum(t, col_key, pass).map(|(total, _)| match total {
        Total::Int(sum) => Mixed::from_int(sum),
        Total::Double(sum) => mixed_double(sum),
        Total::Decimal(sum) => mixed_decimal(&sum),
    });
    sum.into()
}

/// `AggregateHelper<Target>::avg(table, target, column, value_count)`
pub(crate) fn helper_avg(t: &Table, col_key: i64, value_count: Option<&mut usize>, pass: impl Pass) -> OptMixed {
    if !is_scalar(t, col_key) {
        return None.into();
    }
    let average = run_sum(t, col_key, pass).map(|(total, count)| {
        if let Some(value_count) = value_count {
            *value_count = count;
        }
        match total {
            _ if count == 0 => Mixed::NULL,
            Total::Int(sum) => mixed_double(sum as f64 / count as f64),
            Total::Double(sum) => mixed_double(sum / count as f64),
            Total::Decimal(sum) => mixed_decimal(&div_usize(&sum, count)),
        }
    });
    average.into()
}

/// Which of the values an aggregate looks for.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Extreme {
    Min,
    Max,
}

/// `AggregateHelper<Target>::minmax<QueryState>(table, target, column, return_ndx)`
pub(crate) fn helper_minmax(
    t: &Table,
    col_key: i64,
    return_ndx: Option<&mut i64>,
    extreme: Extreme,
    pass: impl Pass,
) -> OptMixed {
    if !is_scalar(t, col_key) {
        return None.into();
    }
    let skips_nan = match col_type(col_key) {
        COL_TYPE_FLOAT | COL_TYPE_DOUBLE => true,
        COL_TYPE_INT | COL_TYPE_DECIMAL | COL_TYPE_MIXED | COL_TYPE_TIMESTAMP => false,
        _ => return None.into(),
    };
    let mut state = QueryState::of_values(t, col_key, Collect::Best(Best::new(extreme, skips_nan)));
    pass(&mut state); // Throws
    let (Collect::Best(best), _) = state.into_collected() else { unreachable!("the state is of an extreme") };
    if let Some(return_ndx) = return_ndx {
        *return_ndx = best.key;
    }
    Some(best.value.unwrap_or(Mixed::NULL)).into()
}

/// `std::optional<Mixed> Table::sum(ColKey) const`
pub extern "C-unwind" fn sum(t: &Table, col_key: i64) -> OptMixed {
    helper_sum(t, col_key, |state| aggregate(t, state)) // Throws
}

/// `std::optional<Mixed> Table::avg(ColKey, size_t*) const`
pub extern "C-unwind" fn avg(t: &Table, col_key: i64, value_count: Option<&mut usize>) -> OptMixed {
    helper_avg(t, col_key, value_count, |state| aggregate(t, state)) // Throws
}

/// `std::optional<Mixed> AggregateHelper<Table>::minmax<QueryStateMin>(...)`. The target is the
/// table.
pub fn minmax_min(
    t: &Table,
    _target: &Table,
    col_key: i64,
    return_ndx: Option<&mut i64>,
) -> OptMixed {
    helper_minmax(t, col_key, return_ndx, Extreme::Min, |state| aggregate(t, state)) // Throws
}

/// `std::optional<Mixed> AggregateHelper<Table>::minmax<QueryStateMax>(...)`
pub fn minmax_max(
    t: &Table,
    _target: &Table,
    col_key: i64,
    return_ndx: Option<&mut i64>,
) -> OptMixed {
    helper_minmax(t, col_key, return_ndx, Extreme::Max, |state| aggregate(t, state)) // Throws
}

/// `std::optional<Mixed> Table::min(ColKey, ObjKey*) const`
pub extern "C-unwind" fn min(t: &Table, col_key: i64, return_ndx: Option<&mut i64>) -> OptMixed {
    minmax_min(t, t, col_key, return_ndx) // Throws
}

/// `std::optional<Mixed> Table::max(ColKey, ObjKey*) const`
pub extern "C-unwind" fn max(t: &Table, col_key: i64, return_ndx: Option<&mut i64>) -> OptMixed {
    minmax_max(t, t, col_key, return_ndx) // Throws
}
