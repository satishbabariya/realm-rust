//! The aggregate helpers (`MinHelper` / `MaxHelper` / `SumHelper` /
//! `AverageHelper` over `bptree_min_max` / `bptree_sum` / `bptree_average`)
//! and the sorting helpers of list.cpp (`do_sort`, `min_unique`).
//!
//! The aggregates walk the tree leaf by leaf (`BPlusTree::traverse`), as the
//! header templates do; a null tree pointer stands for a detached accessor
//! (the `not_found` branch).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cmp::Ordering;

use crate::abi::decimal::Decimal128;
use crate::bpt::{Bpt, Tree};
use crate::collection_parent::elem::{Agg, SumKind};
use crate::collection_parent::{OptM, M};
use crate::decimal128;
use crate::libstdcxx::StdVec;

impl From<Option<M>> for OptM {
    fn from(value: Option<M>) -> Self {
        OptM { m: value.unwrap_or(M::NULL), e: value.is_some(), _pad: [0; 7] }
    }
}

/// Sets the output parameter `out`, which can be missing.
fn set_out(out: &mut Option<&mut usize>, value: usize) {
    if let Some(out) = out {
        **out = value;
    }
}

/// `bptree_min_max<Minimum|Maximum>`: the first value that beats the result
/// so far wins; the index is only written for an improving value (or
/// `not_found` for an empty tree).
///
/// # Safety
/// `tree` must be a valid `BPlusTree<T>`.
unsafe fn bptree_min_max<E: Bpt>(tree: *mut u8, mut ret_ndx: Option<&mut usize>, max: bool) -> Option<Agg> {
    // SAFETY: same contract.
    if unsafe { Tree::<E>::from_ptr(tree) }.len() == 0 {
        set_out(&mut ret_ndx, usize::MAX);
        return None;
    }
    let order = if max { Ordering::Greater } else { Ordering::Less };
    let mut best: Option<Agg> = None;
    let visit = |value, ndx| {
        let Some(value) = E::agg(&value) else { return };
        let better = match &best {
            None => true,
            // SAFETY: the data of both is in the tree, which does not change.
            Some(best) => unsafe { value.compare(best) == Some(order) },
        };
        if better {
            best = Some(value);
            set_out(&mut ret_ndx, ndx);
        }
    };
    // SAFETY: same contract.
    unsafe { Tree::<E>::from_ptr(tree).for_each(visit) }; // Throws
    best
}

/// `MinHelper<T>` / `MaxHelper<T>`: `eval` on an attached tree, else
/// `not_found`.
///
/// # Safety
/// `tree` must be null or a valid `BPlusTree<T>`.
pub(crate) unsafe fn min_max<E: Bpt>(tree: *mut u8, mut ret_ndx: Option<&mut usize>, max: bool) -> OptM {
    if !E::MINMAX {
        return None.into();
    }
    if tree.is_null() {
        set_out(&mut ret_ndx, usize::MAX);
        return Some(M::NULL).into();
    }
    // SAFETY: same contract; the tree is not null.
    let best = unsafe { bptree_min_max::<E>(tree, ret_ndx, max) }; // Throws
    Some(best.map_or(M::NULL, Agg::to_mixed)).into()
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
            // SAFETY: both pointers are to valid objects.
            Total::Decimal(sum) => unsafe { crate::mixed::accumulate_numeric_to(value, sum) },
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
///
/// # Safety
/// `tree` must be a valid `BPlusTree<T>`.
unsafe fn bptree_sum<E: Bpt>(tree: *mut u8, kind: SumKind) -> (Total, usize) {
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
    // SAFETY: same contract.
    unsafe { Tree::<E>::from_ptr(tree).for_each(visit) }; // Throws
    (total, count)
}

/// `SumHelper<T>`
///
/// # Safety
/// `tree` must be null or a valid `BPlusTree<T>`.
pub(crate) unsafe fn sum<E: Bpt>(tree: *mut u8, mut ret_cnt: Option<&mut usize>) -> OptM {
    let Some(kind) = E::SUM else {
        // The fallback helper: eval() zeroes the count, not_found() does not.
        if !tree.is_null() {
            set_out(&mut ret_cnt, 0);
        }
        return None.into();
    };
    let (total, count) = if tree.is_null() {
        (Total::zero(kind), 0)
    } else {
        // SAFETY: same contract; the tree is not null.
        unsafe { bptree_sum::<E>(tree, kind) } // Throws
    };
    set_out(&mut ret_cnt, count);
    Some(total.to_mixed()).into()
}

/// `AverageHelper<T>`
///
/// # Safety
/// `tree` must be null or a valid `BPlusTree<T>`.
pub(crate) unsafe fn avg<E: Bpt>(tree: *mut u8, mut ret_cnt: Option<&mut usize>) -> OptM {
    let Some(kind) = E::SUM else {
        if !tree.is_null() {
            set_out(&mut ret_cnt, 0);
        }
        return None.into();
    };
    if tree.is_null() {
        set_out(&mut ret_cnt, 0);
        return Some(M::NULL).into();
    }
    // SAFETY: same contract; the tree is not null.
    let (total, count) = unsafe { bptree_sum::<E>(tree, kind) }; // Throws
    set_out(&mut ret_cnt, count);
    // `count == 0 ? util::none : result` has type Mixed: util::none converts
    // to a null Mixed, so the optional is always engaged.
    Some(if count == 0 { M::NULL } else { total.average(count) }).into()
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
