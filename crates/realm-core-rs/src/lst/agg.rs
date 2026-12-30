//! The aggregates of the values in a tree, and the sorting helpers of list.cpp (`do_sort`,
//! `min_unique`).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cmp::Ordering;

use crate::abi::decimal::Decimal128;
use crate::bpt::{Bpt, Tree};
use crate::collection::base::Aggregate;
use crate::collection_parent::elem::{Agg, SumKind};
use crate::collection_parent::M;
use crate::decimal128;
use crate::libstdcxx::StdVec;

/// `bptree_min_max<Minimum|Maximum>`: the first value that beats the result so far wins.
fn min_max<E: Bpt>(tree: Tree<'_, E>, max: bool) -> Option<Agg> {
    let order = if max { Ordering::Greater } else { Ordering::Less };
    let mut best: Option<Agg> = None;
    let visit = |value, _| {
        let Some(value) = E::agg(&value) else { return };
        let better = match &best {
            None => true,
            // SAFETY: the data of both is in the tree, which does not change.
            Some(best) => unsafe { value.compare(best) == Some(order) },
        };
        if better {
            best = Some(value);
        }
    };
    // SAFETY: the function does not change the tree.
    unsafe { tree.for_each(visit) }; // Throws
    best
}

/// `min()`, `max()`, `sum()` or `avg()` of the values in a tree, which is `None` if the collection is
/// detached. The result is `None` if the type does not have that, and null if there are no values.
pub(crate) fn aggregate<E: Bpt>(tree: Option<Tree<'_, E>>, kind: Aggregate) -> Option<M> {
    if matches!(kind, Aggregate::Min | Aggregate::Max) {
        let best = |tree| min_max::<E>(tree, kind == Aggregate::Max); // Throws
        return E::MINMAX.then(|| tree.and_then(best).map_or(M::NULL, Agg::to_mixed));
    }
    let sum_kind = E::SUM?;
    let (total, count) = tree.map_or((Total::zero(sum_kind), 0), |tree| bptree_sum::<E>(tree, sum_kind)); // Throws
    Some(match kind {
        Aggregate::Sum => total.to_mixed(),
        _ if count == 0 => M::NULL,
        _ => total.average(count),
    })
}

/// A sum: `ResultType` of `Sum<T>`.
pub(crate) enum Total {
    Int(i64),
    Double(f64),
    Decimal(Decimal128),
}

impl Total {
    pub(crate) fn zero(kind: SumKind) -> Self {
        match kind {
            SumKind::Int => Total::Int(0),
            SumKind::Double => Total::Double(0.0),
            SumKind::Decimal | SumKind::Mixed => Total::Decimal(Decimal128::new()),
        }
    }

    /// Adds a value, and returns whether it counts.
    pub(crate) fn add(&mut self, value: Agg) -> bool {
        match (self, value) {
            (Total::Int(sum), Agg::I(x)) => *sum = sum.wrapping_add(x),
            (Total::Double(sum), Agg::F(x)) => *sum += f64::from(x),
            (Total::Double(sum), Agg::D(x)) => *sum += x,
            (Total::Decimal(sum), Agg::Dec(x)) => {
                decimal128::add_assign(sum, x);
            }
            _ => return false,
        }
        true
    }

    /// Adds a `Mixed` that is a number, and returns whether it is one.
    pub(crate) fn add_mixed(&mut self, value: &M) -> bool {
        match self {
            Total::Decimal(sum) => crate::mixed::accumulate_numeric_to(value, sum),
            _ => false,
        }
    }

    pub(crate) fn to_mixed(&self) -> M {
        match self {
            Total::Int(sum) => M::from_int(*sum),
            Total::Double(sum) => Agg::D(*sum).to_mixed(),
            Total::Decimal(sum) => Agg::Dec(*sum).to_mixed(),
        }
    }

    /// The sum divided by `count`, or zero.
    pub(crate) fn average(&self, count: usize) -> M {
        match self {
            Total::Int(_) | Total::Double(_) if count == 0 => Agg::D(0.0).to_mixed(),
            Total::Int(sum) => Agg::D(*sum as f64 / count as f64).to_mixed(),
            Total::Double(sum) => Agg::D(*sum / count as f64).to_mixed(),
            Total::Decimal(_) if count == 0 => Agg::Dec(Decimal128::new()).to_mixed(),
            Total::Decimal(sum) => Agg::Dec(decimal128::div_usize(sum, count)).to_mixed(),
        }
    }
}

/// `bptree_sum<T>`: the result and the number of values accumulated.
fn bptree_sum<E: Bpt>(tree: Tree<'_, E>, kind: SumKind) -> (Total, usize) {
    let mut total = Total::zero(kind);
    let mut count = 0;
    let visit = |value, _| {
        let counts = if kind == SumKind::Mixed {
            total.add_mixed(&E::to_mixed(value))
        } else {
            E::agg(&value).is_some_and(|value| total.add(value))
        };
        count += usize::from(counts);
    };
    // SAFETY: the function does not change the tree.
    unsafe { tree.for_each(visit) }; // Throws
    (total, count)
}

// ---------------------------------------------------------------------------
// Sorting

/// list.cpp's `do_sort(indices, size, comp)`: the indices `[old_size,
/// size)` are appended (the vector was reserved, so `push_back` never
/// reallocates), then `std::sort` with `less`.
pub(crate) fn do_sort(indices: &mut StdVec<usize>, size: usize, less: impl Fn(usize, usize) -> bool) {
    indices.reserve(size); // Throws
    if size < indices.len() {
        indices.clear();
    }
    for ndx in indices.len()..size {
        indices.push(ndx);
    }
    crate::std_sort::sort(indices.as_mut_slice(), |&x, &y| less(x, y)); // Throws
}

/// The rest of `distinct` after the sort: `min_unique`, `erase`, and the
/// index-order sort when no order was asked for.
pub(crate) fn distinct_tail(indices: &mut StdVec<usize>, has_order: bool, eq: impl Fn(usize, usize) -> bool) {
    if indices.is_empty() {
        return;
    }
    // min_unique(first, last, pred)
    let entries = indices.as_mut_slice();
    let mut result = 0;
    for it in 1..entries.len() {
        if !eq(entries[result], entries[it]) {
            result += 1;
            entries[result] = entries[it];
        } else if entries[result] > entries[it] {
            entries[result] = entries[it];
        }
    }
    // indices.erase(dups, end())
    indices.truncate(result + 1);
    if !has_order {
        crate::std_sort::sort(indices.as_mut_slice(), |x, y| x < y);
    }
}
