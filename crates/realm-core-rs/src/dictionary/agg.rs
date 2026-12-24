//! Aggregates (`min`/`max`/`sum`/`avg` over the value tree, leaf by leaf, as
//! `aggregate_operations` accumulates them) and the index sorts
//! (`sort`/`distinct`/`sort_keys`/`distinct_keys`, libstdc++ `std::sort`).
//! None of this writes to the file.

use super::*;
use crate::abi::decimal::Decimal128;
use crate::cxx::operator_delete;

const T_DECIMAL: i32 = L::DataType_Decimal;
const T_TIMESTAMP: i32 = L::DataType_Timestamp;
const T_MIXED: i32 = L::DataType_Mixed;
const NULL_FLOAT_BITS: u32 = 0x7fc0_00aa;
const NULL_DOUBLE_BITS: u64 = 0x7ff8_0000_0000_00aa;

/// `valid_for_agg(Mixed)`
unsafe fn valid_mixed(m: &Mixed) -> bool {
    !m_is_null(m) && (m_get_type(m) != T_DECIMAL || !crate::decimal128::is_nan(m.w.as_ptr().cast()))
}
fn valid_double(v: f64) -> bool {
    v.to_bits() != NULL_DOUBLE_BITS && !v.is_nan()
}
fn valid_float(v: f32) -> bool {
    v.to_bits() != NULL_FLOAT_BITS && !v.is_nan()
}

/// `Mixed(double)`: null for the null-float bit pattern.
fn m_double(v: f64) -> Mixed {
    if v.to_bits() == NULL_DOUBLE_BITS {
        NULL_MIXED
    } else {
        Mixed { m_type: (T_DOUBLE + 1) as u32, _pad: 0, w: [v.to_bits(), 0] }
    }
}
/// `Mixed(Decimal128)`: null for the null decimal.
unsafe fn m_decimal(d: Decimal128) -> Mixed {
    if crate::decimal128::is_null(&d) {
        NULL_MIXED
    } else {
        Mixed { m_type: (T_DECIMAL + 1) as u32, _pad: 0, w: d.w }
    }
}

unsafe fn decimal_zero() -> Decimal128 {
    let mut d = Decimal128 { w: [0; 2] };
    crate::decimal128::ctor_default(&mut d);
    d
}

/// `do_accumulate(return_ndx, agg)`: `f(value, index)` for every value in
/// tree order; `f` returns whether the value became the result.
unsafe fn accumulate(this: *mut u8, mut f: impl FnMut(Mixed) -> bool) -> usize {
    struct St<'a> {
        ndx: usize,
        f: &'a mut dyn FnMut(Mixed) -> bool,
    }
    unsafe fn each(s: &mut St, v: Mixed, i: usize) {
        if (s.f)(v) {
            s.ndx = i;
        }
    }
    let mut st = St { ndx: NPOS, f: &mut f };
    tree::mixed_for_each(values(this), &mut st, each);
    st.ndx
}

/// `Minimum<Mixed>` / `Maximum<Mixed>`
unsafe fn do_minmax(ret: *mut OptMixed, this: *mut u8, return_ndx: *mut usize, max: bool) {
    let mut result: Option<Mixed> = None;
    let ndx = accumulate(this, |v| {
        if valid_mixed(&v) {
            let better = match &result {
                None => true,
                Some(r) => {
                    let c = m_compare(&v, r);
                    if max {
                        c > 0
                    } else {
                        c < 0
                    }
                }
            };
            if better {
                result = Some(v);
                return true;
            }
        }
        false
    });
    if !return_ndx.is_null() {
        *return_ndx = ndx;
    }
    (*ret).val = result.unwrap_or(NULL_MIXED);
    (*ret).engaged = true;
}

#[export_name = "_ZNK5realm10Dictionary6do_minEPm"]
pub unsafe extern "C-unwind" fn do_min(ret: *mut OptMixed, this: *mut u8, return_ndx: *mut usize) -> *mut OptMixed {
    do_minmax(ret, this, return_ndx, false);
    ret
}
#[export_name = "_ZNK5realm10Dictionary6do_maxEPm"]
pub unsafe extern "C-unwind" fn do_max(ret: *mut OptMixed, this: *mut u8, return_ndx: *mut usize) -> *mut OptMixed {
    do_minmax(ret, this, return_ndx, true);
    ret
}

/// `Sum<T>` / `Average<T>` by value type: (result, count).
unsafe fn do_sum_avg(this: *mut u8, avg: bool) -> (Mixed, usize) {
    let mut count = 0usize;
    match get_value_data_type(this) {
        T_INT => {
            let mut isum: u64 = 0;
            let mut dsum: f64 = 0.0;
            accumulate(this, |v| {
                if m_is_null(&v) {
                    return false;
                }
                let x = m_get_int(&v);
                if avg {
                    count += 1;
                    dsum += x as f64;
                } else {
                    isum = isum.wrapping_add(x as u64);
                    count += 1;
                }
                true
            });
            if avg {
                (if count == 0 { NULL_MIXED } else { m_double(dsum / count as f64) }, count)
            } else {
                (m_int(isum as i64), count)
            }
        }
        T_DOUBLE => {
            let mut sum: f64 = 0.0;
            accumulate(this, |v| {
                if m_is_null(&v) {
                    return false;
                }
                let x = f64::from_bits(v.w[0]);
                if valid_double(x) {
                    count += 1;
                    sum += x;
                    return true;
                }
                false
            });
            if avg && count == 0 {
                (NULL_MIXED, 0)
            } else {
                (m_double(if avg { sum / count as f64 } else { sum }), count)
            }
        }
        T_FLOAT => {
            let mut sum: f64 = 0.0;
            accumulate(this, |v| {
                if m_is_null(&v) {
                    return false;
                }
                let x = f32::from_bits(v.w[0] as u32);
                if valid_float(x) {
                    count += 1;
                    sum += x as f64;
                    return true;
                }
                false
            });
            if avg && count == 0 {
                (NULL_MIXED, 0)
            } else {
                (m_double(if avg { sum / count as f64 } else { sum }), count)
            }
        }
        _ => {
            let mut sum = decimal_zero();
            accumulate(this, |v| {
                if crate::mixed::accumulate_numeric_to(&v, &mut sum) {
                    count += 1;
                    return true;
                }
                false
            });
            if avg {
                if count == 0 {
                    (NULL_MIXED, 0)
                } else {
                    (m_decimal(crate::decimal128::div_usize(&sum, count)), count)
                }
            } else {
                (m_decimal(sum), count)
            }
        }
    }
}

#[export_name = "_ZNK5realm10Dictionary6do_sumEPm"]
pub unsafe extern "C-unwind" fn do_sum(ret: *mut OptMixed, this: *mut u8, return_cnt: *mut usize) -> *mut OptMixed {
    let (r, n) = do_sum_avg(this, false);
    if !return_cnt.is_null() {
        *return_cnt = n;
    }
    (*ret).val = r;
    (*ret).engaged = true;
    ret
}
#[export_name = "_ZNK5realm10Dictionary6do_avgEPm"]
pub unsafe extern "C-unwind" fn do_avg(ret: *mut OptMixed, this: *mut u8, return_cnt: *mut usize) -> *mut OptMixed {
    let (r, n) = do_sum_avg(this, true);
    if !return_cnt.is_null() {
        *return_cnt = n;
    }
    (*ret).val = r;
    (*ret).engaged = true;
    ret
}

fn can_minmax(t: i32) -> bool {
    matches!(t, T_INT | T_FLOAT | T_DOUBLE | T_DECIMAL | T_MIXED | T_TIMESTAMP)
}
fn can_sum(t: i32) -> bool {
    matches!(t, T_INT | T_FLOAT | T_DOUBLE | T_DECIMAL | T_MIXED)
}

unsafe fn front(
    ret: *mut OptMixed,
    this: *mut u8,
    out: *mut usize,
    allowed: fn(i32) -> bool,
    empty_out: usize,
    empty: Mixed,
    f: unsafe extern "C-unwind" fn(*mut OptMixed, *mut u8, *mut usize) -> *mut OptMixed,
) -> *mut OptMixed {
    if !allowed(get_value_data_type(this)) {
        (*ret).engaged = false;
        return ret;
    }
    if update(this) {
        return f(ret, this, out);
    }
    if !out.is_null() {
        *out = empty_out;
    }
    (*ret).val = empty;
    (*ret).engaged = true;
    ret
}

#[export_name = "_ZNK5realm10Dictionary3minEPm"]
pub unsafe extern "C-unwind" fn min(ret: *mut OptMixed, this: *mut u8, return_ndx: *mut usize) -> *mut OptMixed {
    front(ret, this, return_ndx, can_minmax, NPOS, NULL_MIXED, do_min)
}
#[export_name = "_ZNK5realm10Dictionary3maxEPm"]
pub unsafe extern "C-unwind" fn max(ret: *mut OptMixed, this: *mut u8, return_ndx: *mut usize) -> *mut OptMixed {
    front(ret, this, return_ndx, can_minmax, NPOS, NULL_MIXED, do_max)
}
#[export_name = "_ZNK5realm10Dictionary3sumEPm"]
pub unsafe extern "C-unwind" fn sum(ret: *mut OptMixed, this: *mut u8, return_cnt: *mut usize) -> *mut OptMixed {
    front(ret, this, return_cnt, can_sum, 0, m_int(0), do_sum)
}
#[export_name = "_ZNK5realm10Dictionary3avgEPm"]
pub unsafe extern "C-unwind" fn avg(ret: *mut OptMixed, this: *mut u8, return_cnt: *mut usize) -> *mut OptMixed {
    front(ret, this, return_cnt, can_sum, 0, NULL_MIXED, do_avg)
}

// ---------------------------------------------------------------------------
// std::vector<size_t>
// ---------------------------------------------------------------------------

unsafe fn v_begin(v: *mut u8) -> *mut usize {
    rd(v, 0)
}
unsafe fn v_end(v: *mut u8) -> *mut usize {
    rd(v, 8)
}
unsafe fn v_cap(v: *mut u8) -> *mut usize {
    rd(v, 16)
}
unsafe fn v_len(v: *mut u8) -> usize {
    v_end(v).offset_from(v_begin(v)) as usize
}

/// `vector<size_t>::reserve(n)`
unsafe fn v_reserve(v: *mut u8, n: usize) {
    if n > (isize::MAX as usize) / 8 {
        crate::table_view::throw_length_error(b"vector::reserve\0");
    }
    let cap = v_cap(v).offset_from(v_begin(v)) as usize;
    if cap < n {
        let len = v_len(v);
        let nb = operator_new(n * 8) as *mut usize;
        let b = v_begin(v);
        if len > 0 {
            core::ptr::copy_nonoverlapping(b, nb, len);
        }
        if !b.is_null() {
            operator_delete(b.cast(), cap * 8);
        }
        wr(v, 0, nb);
        wr(v, 8, nb.add(len));
        wr(v, 16, nb.add(n));
    }
}

/// `vector<size_t>::push_back(x)`
unsafe fn v_push(v: *mut u8, x: usize) {
    let e = v_end(v);
    if e != v_cap(v) {
        e.write(x);
        wr(v, 8, e.add(1));
        return;
    }
    let n = v_len(v);
    const MAX: usize = isize::MAX as usize / 8;
    if n == MAX {
        crate::table_view::throw_length_error(b"vector::_M_realloc_append\0");
    }
    let mut len = n + core::cmp::max(n, 1);
    if len > MAX {
        len = MAX;
    }
    let nb = operator_new(len * 8) as *mut usize;
    nb.add(n).write(x);
    let b = v_begin(v);
    if n > 0 {
        core::ptr::copy_nonoverlapping(b, nb, n);
    }
    if !b.is_null() {
        operator_delete(b.cast(), v_cap(v) as usize - b as usize);
    }
    wr(v, 0, nb);
    wr(v, 8, nb.add(n + 1));
    wr(v, 16, nb.add(len));
}

/// `void Dictionary::align_indices(std::vector<size_t>& indices) const`
#[export_name = "_ZNK5realm10Dictionary13align_indicesERSt6vectorImSaImEE"]
pub unsafe extern "C-unwind" fn align_indices(this: *mut u8, indices: *mut u8) {
    let sz = size(this);
    let mut sz2 = v_len(indices);
    v_reserve(indices, sz);
    if sz < sz2 {
        wr(indices, 8, v_begin(indices));
        sz2 = 0;
    }
    for i in sz2..sz {
        v_push(indices, i);
    }
}

/// `m_values->get_all()`: a `vector<Mixed>` reserved to the size, then filled.
struct Values {
    p: *mut Mixed,
    len: usize,
    cap: usize,
}
impl Drop for Values {
    fn drop(&mut self) {
        if !self.p.is_null() {
            unsafe { operator_delete(self.p.cast(), self.cap * 24) }
        }
    }
}
unsafe fn get_all(this: *mut u8) -> Values {
    let n = tree::size(values(this));
    if n > isize::MAX as usize / 24 {
        crate::table_view::throw_length_error(b"vector::reserve\0");
    }
    let mut vals = Values { p: core::ptr::null_mut(), len: 0, cap: 0 };
    if n > 0 {
        vals.p = operator_new(n * 24) as *mut Mixed;
        vals.cap = n;
    }
    unsafe fn each(v: &mut Values, m: Mixed, _i: usize) {
        // Every value fits: the vector was reserved to the tree size.
        v.p.add(v.len).write(m);
        v.len += 1;
    }
    tree::mixed_for_each(values(this), &mut vals, each);
    vals
}

/// `do_sort(indices, ascending, values)`
unsafe fn do_sort(indices: *mut u8, ascending: bool, vals: &Values) {
    let p = vals.p;
    let mut less = |a: &usize, b: &usize| {
        if ascending {
            m_compare(&*p.add(*a), &*p.add(*b)) < 0
        } else {
            m_compare(&*p.add(*b), &*p.add(*a)) < 0
        }
    };
    crate::set::cxx_sort(v_begin(indices), v_end(indices), &mut less);
}

/// `void Dictionary::sort(std::vector<size_t>&, bool) const`
#[export_name = "_ZNK5realm10Dictionary4sortERSt6vectorImSaImEEb"]
pub unsafe extern "C-unwind" fn sort(this: *mut u8, indices: *mut u8, ascending: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let ascending: bool = ascending as u8 != 0;
    align_indices(this, indices);
    let vals = get_all(this);
    do_sort(indices, ascending, &vals);
}

/// `std::optional<bool>` by value: the flag in the low byte, engaged in the next.
#[export_name = "_ZNK5realm10Dictionary8distinctERSt6vectorImSaImEESt8optionalIbE"]
pub unsafe extern "C-unwind" fn distinct(this: *mut u8, indices: *mut u8, ascending: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let ascending: u16 = ascending as u16;
    align_indices(this, indices);
    let vals = get_all(this);
    let engaged = (ascending >> 8) & 1 != 0;
    let asc = if engaged { ascending & 1 != 0 } else { true };
    do_sort(indices, asc, &vals);
    // std::unique with values[i1] == values[i2]
    let b = v_begin(indices);
    let n = v_len(indices);
    let p = vals.p;
    let eq = |i: usize, j: usize| m_eq(&*p.add(*b.add(i)), &*p.add(*b.add(j)));
    let mut new_len = n;
    if n > 0 {
        // adjacent_find
        let mut first = 0;
        while first + 1 < n && !eq(first, first + 1) {
            first += 1;
        }
        if first + 1 < n {
            let mut dest = first;
            let mut i = first + 2;
            while i < n {
                if !eq(dest, i) {
                    dest += 1;
                    *b.add(dest) = *b.add(i);
                }
                i += 1;
            }
            new_len = dest + 1;
        }
    }
    wr(indices, 8, b.add(new_len));
    if !engaged {
        let mut less = |a: &usize, c: &usize| *a < *c;
        crate::set::cxx_sort(v_begin(indices), v_end(indices), &mut less);
    }
}

/// `void Dictionary::sort_keys(std::vector<size_t>&, bool) const`
#[export_name = "_ZNK5realm10Dictionary9sort_keysERSt6vectorImSaImEEb"]
pub unsafe extern "C-unwind" fn sort_keys(this: *mut u8, indices: *mut u8, ascending: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let ascending: bool = ascending as u8 != 0;
    align_indices(this, indices);
    if ascending {
        let mut less = |a: &usize, b: &usize| *a < *b;
        crate::set::cxx_sort(v_begin(indices), v_end(indices), &mut less);
    } else {
        let mut greater = |a: &usize, b: &usize| *a > *b;
        crate::set::cxx_sort(v_begin(indices), v_end(indices), &mut greater);
    }
}

/// `void Dictionary::distinct_keys(std::vector<size_t>&, std::optional<bool>) const`
#[export_name = "_ZNK5realm10Dictionary13distinct_keysERSt6vectorImSaImEESt8optionalIbE"]
pub unsafe extern "C-unwind" fn distinct_keys(this: *mut u8, indices: *mut u8, _ascending: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let _ascending: u16 = _ascending as u16;
    align_indices(this, indices);
}
