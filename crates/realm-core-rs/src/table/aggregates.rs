//! `Table::aggregate<T>` and `AggregateHelper<Table>` (sum, avg, min, max).

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::leaf::Leaf;
use super::*;
use crate::abi::decimal::Decimal128;
use crate::cluster::leaf::Kind;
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

/// The values that an aggregate goes over: gives each to the state, from arrays of this type.
pub(crate) trait Pass: FnOnce(&mut QueryState, AggLeaf) {}
impl<F: FnOnce(&mut QueryState, AggLeaf)> Pass for F {}

// ---------------------------------------------------------------------------
// aggregate<T>
// ---------------------------------------------------------------------------

/// The `cluster_leaf_type` of each `aggregate<T>` instantiation.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum AggLeaf {
    Int,
    IntNull,
    Float,
    Double,
    Decimal,
    Mixed,
    Timestamp,
}

impl AggLeaf {
    fn kind(self) -> Kind {
        match self {
            AggLeaf::Int => Kind::Int,
            AggLeaf::IntNull => Kind::IntNull,
            AggLeaf::Float => Kind::Float,
            AggLeaf::Double => Kind::Double,
            AggLeaf::Decimal => Kind::Decimal,
            AggLeaf::Mixed => Kind::Mixed,
            AggLeaf::Timestamp => Kind::Timestamp,
        }
    }
}

/// `LeafType leaf(table->get_alloc())`: runs `f` with it.
pub(crate) fn with_leaf(t: &Table, kind: AggLeaf, f: impl FnOnce(Leaf<'_>)) {
    leaf::with_leaf(t, kind.kind(), f) // Throws
}

/// `Table::aggregate<T>(state, col_key)`, where `kind` is the type of the arrays of the column.
pub(crate) fn aggregate(t: &Table, state: &mut QueryState, col_key: i64, kind: AggLeaf) {
    with_leaf(t, kind, |leaf| {
        // Throws
        t.clusters.traverse(|cluster| {
            // SAFETY: the leaf is of the type of the column. It has the values of these rows, and both stay as they are here.
            unsafe {
                cluster.init_leaf(col_key, leaf); // Throws
                state.set_rows(cluster, Some(&leaf));
                _ = (0..leaf.len()).all(|ndx| state.match_row(ndx));
            }
            Step::Next
        });
    })
}

// ---------------------------------------------------------------------------
// AggregateHelper
// ---------------------------------------------------------------------------

fn is_nullable(col_key: i64) -> bool {
    col_attrs(col_key) & ATTR_NULLABLE != 0
}

/// Whether the column has a value for each object. Throws if the table does not have the column.
pub(crate) fn is_scalar(t: &Table, col_key: i64) -> bool {
    t.check_column(col_key); // Throws
    col_attrs(col_key) & ATTR_COLLECTION == 0
}

/// The type of the arrays of a column that has aggregates.
fn agg_leaf(col_key: i64) -> Option<AggLeaf> {
    Some(match col_type(col_key) {
        COL_TYPE_INT if is_nullable(col_key) => AggLeaf::IntNull,
        COL_TYPE_INT => AggLeaf::Int,
        COL_TYPE_FLOAT => AggLeaf::Float,
        COL_TYPE_DOUBLE => AggLeaf::Double,
        COL_TYPE_DECIMAL => AggLeaf::Decimal,
        COL_TYPE_MIXED => AggLeaf::Mixed,
        COL_TYPE_TIMESTAMP => AggLeaf::Timestamp,
        _ => return None,
    })
}

/// The sum and the number of values in it, if the column is of a type that has a sum.
fn run_sum(col_key: i64, pass: impl Pass) -> Option<(Total, usize)> {
    let leaf = agg_leaf(col_key)?;
    let zero = match leaf {
        AggLeaf::Int | AggLeaf::IntNull => Total::Int(0),
        AggLeaf::Float | AggLeaf::Double => Total::Double(0.0),
        AggLeaf::Decimal | AggLeaf::Mixed => Total::Decimal(Decimal128::new()),
        AggLeaf::Timestamp => return None,
    };
    let mut state = QueryState::new(usize::MAX, Collect::Sum(zero));
    pass(&mut state, leaf); // Throws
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
    let sum = run_sum(col_key, pass).map(|(total, _)| match total {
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
    let average = run_sum(col_key, pass).map(|(total, count)| {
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
    let Some(leaf) = agg_leaf(col_key) else { return None.into() };
    let skips_nan = matches!(leaf, AggLeaf::Float | AggLeaf::Double);
    let mut state = QueryState::new(usize::MAX, Collect::Best(Best::new(extreme, skips_nan)));
    pass(&mut state, leaf); // Throws
    let (Collect::Best(best), _) = state.into_collected() else { unreachable!("the state is of an extreme") };
    if let Some(return_ndx) = return_ndx {
        *return_ndx = best.key;
    }
    Some(best.value.unwrap_or(Mixed::NULL)).into()
}

/// A pass over the objects of a table.
fn over_table(t: &Table, col_key: i64) -> impl Pass + '_ {
    move |state: &mut QueryState, leaf| aggregate(t, state, col_key, leaf) // Throws
}

/// `std::optional<Mixed> Table::sum(ColKey) const`
pub extern "C-unwind" fn sum(t: &Table, col_key: i64) -> OptMixed {
    helper_sum(t, col_key, over_table(t, col_key)) // Throws
}

/// `std::optional<Mixed> Table::avg(ColKey, size_t*) const`
pub extern "C-unwind" fn avg(t: &Table, col_key: i64, value_count: Option<&mut usize>) -> OptMixed {
    helper_avg(t, col_key, value_count, over_table(t, col_key)) // Throws
}

/// `std::optional<Mixed> AggregateHelper<Table>::minmax<QueryStateMin>(...)`. The target is the
/// table.
pub fn minmax_min(
    t: &Table,
    _target: &Table,
    col_key: i64,
    return_ndx: Option<&mut i64>,
) -> OptMixed {
    helper_minmax(t, col_key, return_ndx, Extreme::Min, over_table(t, col_key)) // Throws
}

/// `std::optional<Mixed> AggregateHelper<Table>::minmax<QueryStateMax>(...)`
pub fn minmax_max(
    t: &Table,
    _target: &Table,
    col_key: i64,
    return_ndx: Option<&mut i64>,
) -> OptMixed {
    helper_minmax(t, col_key, return_ndx, Extreme::Max, over_table(t, col_key)) // Throws
}

/// `std::optional<Mixed> Table::min(ColKey, ObjKey*) const`
pub extern "C-unwind" fn min(t: &Table, col_key: i64, return_ndx: Option<&mut i64>) -> OptMixed {
    minmax_min(t, t, col_key, return_ndx) // Throws
}

/// `std::optional<Mixed> Table::max(ColKey, ObjKey*) const`
pub extern "C-unwind" fn max(t: &Table, col_key: i64, return_ndx: Option<&mut i64>) -> OptMixed {
    minmax_max(t, t, col_key, return_ndx) // Throws
}
