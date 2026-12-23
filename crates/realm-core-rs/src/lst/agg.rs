//! The aggregate helpers (`MinHelper` / `MaxHelper` / `SumHelper` /
//! `AverageHelper` over `bptree_min_max` / `bptree_sum` / `bptree_average`)
//! and the sorting helpers of list.cpp (`do_sort`, `min_unique`).
//!
//! The aggregates walk the tree leaf by leaf (`BPlusTree::traverse`), as the
//! header templates do; a null tree pointer stands for a detached accessor
//! (the `not_found` branch). `Set<T>` uses the same functions.

use crate::abi::decimal::Decimal128;
use crate::bpt::{self, Bpt};
use crate::collection_parent::elem::{Agg, SumKind, MT_INT};
use crate::collection_parent::{rd, wr, OptM, M};
use crate::cxx::{operator_delete, operator_new};
use core::mem::MaybeUninit;

unsafe fn put(ret: *mut OptM, v: Option<M>) -> *mut OptM {
    ret.write(match v {
        Some(m) => OptM { m, e: true, _pad: [0; 7] },
        None => OptM { m: M::NULL, e: false, _pad: [0; 7] },
    });
    ret
}

/// `bptree_min_max<Minimum|Maximum>`: the first value that beats the result
/// so far wins; the index is only written for an improving value (or
/// `not_found` for an empty tree).
unsafe fn bptree_min_max<E: Bpt>(t: *mut u8, ret_ndx: *mut usize, max: bool) -> Option<Agg> {
    if super::tree_size(t) == 0 {
        if !ret_ndx.is_null() {
            *ret_ndx = usize::MAX;
        }
        return None;
    }
    let mut best: Option<Agg> = None;
    bpt::for_each::<E>(t, &mut |v, i| {
        if let Some(a) = E::agg(&v) {
            let better = match &best {
                None => true,
                Some(b) => {
                    if max {
                        a.greater(b)
                    } else {
                        a.less(b)
                    }
                }
            };
            if better {
                best = Some(a);
                if !ret_ndx.is_null() {
                    *ret_ndx = i;
                }
            }
        }
    });
    best
}

/// `MinHelper<T>` / `MaxHelper<T>`: `eval` on an attached tree, else
/// `not_found`.
pub(crate) unsafe fn min_max<E: Bpt>(ret: *mut OptM, t: *mut u8, ret_ndx: *mut usize, is_max: bool) -> *mut OptM {
    if !E::MINMAX {
        return put(ret, None);
    }
    if !t.is_null() {
        let r = bptree_min_max::<E>(t, ret_ndx, is_max);
        return put(ret, Some(r.map(|a| a.to_mixed()).unwrap_or(M::NULL)));
    }
    if !ret_ndx.is_null() {
        *ret_ndx = usize::MAX;
    }
    put(ret, Some(M::NULL))
}

enum SumAcc {
    I(i64),
    D(f64),
    Dec(Decimal128),
}

/// `Decimal128()`
fn dec_zero() -> Decimal128 {
    let mut d = MaybeUninit::<Decimal128>::uninit();
    unsafe {
        crate::decimal128::ctor_default(d.as_mut_ptr());
        d.assume_init()
    }
}

fn zero(kind: SumKind) -> SumAcc {
    match kind {
        SumKind::Int => SumAcc::I(0),
        SumKind::Double => SumAcc::D(0.0),
        SumKind::Decimal | SumKind::Mixed => SumAcc::Dec(dec_zero()),
    }
}

/// `bptree_sum<T>`: the result and the number of values accumulated.
unsafe fn bptree_sum<E: Bpt>(t: *mut u8, kind: SumKind) -> (SumAcc, usize) {
    let mut acc = zero(kind);
    let mut cnt = 0usize;
    bpt::for_each::<E>(t, &mut |v, _| {
        if kind == SumKind::Mixed {
            // Sum<Mixed>: every value accumulate_numeric_to accepts.
            let m = E::to_mixed(v);
            if let SumAcc::Dec(d) = &mut acc {
                if crate::mixed::accumulate_numeric_to((&raw const m).cast(), (d as *mut Decimal128).cast()) {
                    cnt += 1;
                }
            }
            return;
        }
        if let Some(a) = E::agg(&v) {
            match (&mut acc, a) {
                // m_result = make_unsigned_t<T>(m_result) + value
                (SumAcc::I(s), Agg::I(x)) => *s = (*s as u64).wrapping_add(x as u64) as i64,
                (SumAcc::D(s), Agg::F(x)) => *s += x as f64,
                (SumAcc::D(s), Agg::D(x)) => *s += x,
                (SumAcc::Dec(s), Agg::Dec(x)) => {
                    crate::decimal128::add_assign(s, x);
                }
                _ => return,
            }
            cnt += 1;
        }
    });
    (acc, cnt)
}

fn acc_mixed(a: SumAcc) -> M {
    match a {
        SumAcc::I(v) => M::with(MT_INT, v),
        SumAcc::D(v) => M::double(v),
        SumAcc::Dec(v) => M::dec(v),
    }
}

/// `SumHelper<T>`
pub(crate) unsafe fn sum<E: Bpt>(ret: *mut OptM, t: *mut u8, ret_cnt: *mut usize) -> *mut OptM {
    let Some(kind) = E::SUM else {
        // The fallback helper: eval() zeroes the count, not_found() does not.
        if !t.is_null() && !ret_cnt.is_null() {
            *ret_cnt = 0;
        }
        return put(ret, None);
    };
    if !t.is_null() {
        let (acc, cnt) = bptree_sum::<E>(t, kind);
        if !ret_cnt.is_null() {
            *ret_cnt = cnt;
        }
        return put(ret, Some(acc_mixed(acc)));
    }
    if !ret_cnt.is_null() {
        *ret_cnt = 0;
    }
    put(ret, Some(acc_mixed(zero(kind))))
}

/// `AverageHelper<T>`
pub(crate) unsafe fn avg<E: Bpt>(ret: *mut OptM, t: *mut u8, ret_cnt: *mut usize) -> *mut OptM {
    let Some(kind) = E::SUM else {
        if !t.is_null() && !ret_cnt.is_null() {
            *ret_cnt = 0;
        }
        return put(ret, None);
    };
    if t.is_null() {
        if !ret_cnt.is_null() {
            *ret_cnt = 0;
        }
        return put(ret, Some(M::NULL));
    }
    // bptree_average: ColumnAverageType<T>(sum) / cnt when cnt != 0.
    let (acc, cnt) = bptree_sum::<E>(t, kind);
    let result = match acc {
        SumAcc::I(s) => M::double(if cnt != 0 { s as f64 / cnt as f64 } else { 0.0 }),
        SumAcc::D(s) => M::double(if cnt != 0 { s / cnt as f64 } else { 0.0 }),
        SumAcc::Dec(s) => {
            let avg = if cnt != 0 { crate::decimal128::div_usize(&s, cnt) } else { dec_zero() };
            M::dec(avg)
        }
    };
    if !ret_cnt.is_null() {
        *ret_cnt = cnt;
    }
    // `count == 0 ? util::none : result` has type Mixed: util::none converts
    // to a null Mixed, so the optional is always engaged.
    put(ret, Some(if cnt == 0 { M::NULL } else { result }))
}

// ---------------------------------------------------------------------------
// Sorting

const VEC_MAX: usize = 0x0fff_ffff_ffff_ffff;

/// `std::vector<size_t>::reserve(n)`
unsafe fn vec_reserve(v: *mut u8, n: usize) {
    if n > VEC_MAX {
        crate::query_engine::throw_length_error(c"vector::reserve".as_ptr().cast());
    }
    let start: *mut usize = rd(v, 0);
    let finish: *mut usize = rd(v, 8);
    let eos: *mut usize = rd(v, 16);
    if (eos.offset_from(start) as usize) < n {
        let len = finish.offset_from(start) as usize;
        let nb = operator_new(n * 8) as *mut usize;
        if len > 0 {
            core::ptr::copy_nonoverlapping(start, nb, len);
        }
        if !start.is_null() {
            operator_delete(start.cast(), eos as usize - start as usize);
        }
        wr(v, 0, nb);
        wr(v, 8, nb.add(len));
        wr(v, 16, nb.add(n));
    }
}

/// list.cpp's `do_sort(indices, size, comp)`: the indices `[old_size,
/// size)` are appended (the vector was reserved, so `push_back` never
/// reallocates), then `std::sort` with `comp`.
pub(crate) unsafe fn do_sort(indices: *mut u8, size: usize, comp: &mut dyn FnMut(usize, usize) -> bool) {
    let start: *mut usize = rd(indices, 0);
    let finish: *mut usize = rd(indices, 8);
    let mut old_size = finish.offset_from(start) as usize;
    vec_reserve(indices, size);
    if size < old_size {
        wr::<*mut usize>(indices, 8, rd(indices, 0));
        old_size = 0;
    }
    let start: *mut usize = rd(indices, 0);
    for i in old_size..size {
        let finish: *mut usize = rd(indices, 8);
        finish.write(i);
        wr(indices, 8, finish.add(1));
    }
    let _ = start;
    let b: *mut usize = rd(indices, 0);
    let e: *mut usize = rd(indices, 8);
    crate::set::cxx_sort(b, e, &mut |x: &usize, y: &usize| comp(*x, *y));
}

/// The rest of `distinct` after the sort: `min_unique`, `erase`, and the
/// index-order sort when no order was asked for.
pub(crate) unsafe fn distinct_tail(indices: *mut u8, has_order: bool, eq: &mut dyn FnMut(usize, usize) -> bool) {
    let first: *mut usize = rd(indices, 0);
    let last: *mut usize = rd(indices, 8);
    if first == last {
        return;
    }
    // min_unique(first, last, pred)
    let mut result = first;
    let mut it = first;
    loop {
        it = it.add(1);
        if it == last {
            break;
        }
        let equal = eq(*result, *it);
        if (equal && *result > *it) || (!equal && {
            result = result.add(1);
            result != it
        }) {
            *result = *it;
        }
    }
    let dups = result.add(1);
    // indices.erase(dups, end())
    wr(indices, 8, dups);
    if !has_order {
        let b: *mut usize = rd(indices, 0);
        let e: *mut usize = rd(indices, 8);
        crate::set::cxx_sort(b, e, &mut |x: &usize, y: &usize| x < y);
    }
}
