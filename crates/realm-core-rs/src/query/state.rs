//! `QueryStateSum<T>` and `QueryStateMinMax<R, Minimum|Maximum>` (with the
//! `QueryStateMin<R>` / `QueryStateMax<R>` destructors): the `match`
//! overrides of `query_conditions_tpl.hpp` and `aggregate_ops.hpp`'s
//! accumulators.

use crate::abi::decimal::Decimal128;
use crate::array_mixed::Mixed;
use crate::cxx::operator_delete;
use crate::query_engine::{rd, vfn, wr};

const QS_MINMAX_KEY: usize = 8;
const QS_KEY_OFFSET: usize = 16;
const QS_KEY_VALUES: usize = 24;
const QS_MATCH_COUNT: usize = 32;
const QS_LIMIT: usize = 40;
const QS_SOURCE_COLUMN: usize = 48;
const QS_STATE: usize = 56;
const _: () = assert!(crate::abi::layout::QueryStateFindFirst_m_state == QS_STATE);
const _: () = assert!(crate::abi::layout::QueryStateFindFirst_m_source_column == QS_SOURCE_COLUMN);
/// `ArrayPayload::get_any(size_t)` (`Mixed` m_type is `DataType + 1`, 0 = null)
const VS_GET_ANY: usize = 0x20;

const T_DECIMAL: u32 = 12;

const NULL_FLOAT: u32 = 0x7fc0_00aa;
const NULL_DOUBLE: u64 = 0x7ff8_0000_0000_00aa;

/// `m_source_column->get_any(index)`
unsafe fn get_any(this: *mut u8, index: usize) -> Mixed {
    let src: *mut u8 = rd(this, QS_SOURCE_COLUMN);
    let mut m = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
    let f: unsafe extern "C-unwind" fn(*mut Mixed, *const u8, usize) -> *mut Mixed = core::mem::transmute(vfn(src, VS_GET_ANY));
    f(&mut m, src, index);
    m
}
/// The value a `match` overload sees: `match(index, value)` replaces it with
/// the source column's when there is one; `match(index)` always reads it.
unsafe fn value_of(this: *mut u8, index: usize, value: Option<Mixed>) -> Mixed {
    match value {
        Some(v) if rd::<usize>(this, QS_SOURCE_COLUMN) == 0 => v,
        _ => get_any(this, index),
    }
}
#[inline]
unsafe fn more(this: *mut u8) -> bool {
    rd::<usize>(this, QS_LIMIT) > rd::<usize>(this, QS_MATCH_COUNT)
}
#[inline]
unsafe fn bump(this: *mut u8) {
    wr(this, QS_MATCH_COUNT, rd::<usize>(this, QS_MATCH_COUNT) + 1);
}

fn float_ok(v: f32) -> bool {
    v.to_bits() != NULL_FLOAT && !v.is_nan()
}
fn double_ok(v: f64) -> bool {
    v.to_bits() != NULL_DOUBLE && !v.is_nan()
}
unsafe fn decimal_of(m: &Mixed) -> Decimal128 {
    Decimal128 { w: m.w }
}
unsafe fn decimal_ok(d: &Decimal128) -> bool {
    !crate::decimal128::is_null(d) && !crate::decimal128::is_nan(d)
}

/// An element type of the aggregates.
pub(crate) trait AggT {
    /// `QueryStateSum<T>`'s `m_state.accumulate(value.get<T>())` at `st`.
    unsafe fn sum(st: *mut u8, v: &Mixed) -> bool;
    /// `MinMaxAggregateOperator<T, less|greater>::accumulate(value.get<T>())`.
    unsafe fn minmax(st: *mut u8, v: &Mixed, max: bool) -> bool;
}
/// `Sum<T>`: `{ResultType m_result; size_t m_count}`.
unsafe fn count_up(st: *mut u8, result_size: usize) {
    wr(st, result_size, rd::<usize>(st, result_size) + 1);
}

pub(crate) struct AInt;
impl AggT for AInt {
    unsafe fn sum(st: *mut u8, v: &Mixed) -> bool {
        // m_result = uint64_t(m_result) + value
        wr(st, 0, rd::<i64>(st, 0).wrapping_add(v.w[0] as i64));
        count_up(st, 8);
        true
    }
    unsafe fn minmax(st: *mut u8, v: &Mixed, max: bool) -> bool {
        let x = v.w[0] as i64;
        let has = rd::<u8>(st, 8) != 0;
        let cur: i64 = rd(st, 0);
        if !has || (if max { x > cur } else { x < cur }) {
            wr(st, 0, x);
            wr::<u8>(st, 8, 1);
            return true;
        }
        false
    }
}
pub(crate) struct AFloat;
impl AggT for AFloat {
    unsafe fn sum(st: *mut u8, v: &Mixed) -> bool {
        let x = f32::from_bits(v.w[0] as u32);
        if float_ok(x) {
            wr(st, 0, rd::<f64>(st, 0) + x as f64);
            count_up(st, 8);
            return true;
        }
        false
    }
    unsafe fn minmax(st: *mut u8, v: &Mixed, max: bool) -> bool {
        let x = f32::from_bits(v.w[0] as u32);
        let has = rd::<u8>(st, 4) != 0;
        let cur: f32 = rd(st, 0);
        if float_ok(x) && (!has || (if max { x > cur } else { x < cur })) {
            wr(st, 0, x);
            wr::<u8>(st, 4, 1);
            return true;
        }
        false
    }
}
pub(crate) struct ADouble;
impl AggT for ADouble {
    unsafe fn sum(st: *mut u8, v: &Mixed) -> bool {
        let x = f64::from_bits(v.w[0]);
        if double_ok(x) {
            wr(st, 0, rd::<f64>(st, 0) + x);
            count_up(st, 8);
            return true;
        }
        false
    }
    unsafe fn minmax(st: *mut u8, v: &Mixed, max: bool) -> bool {
        let x = f64::from_bits(v.w[0]);
        let has = rd::<u8>(st, 8) != 0;
        let cur: f64 = rd(st, 0);
        if double_ok(x) && (!has || (if max { x > cur } else { x < cur })) {
            wr(st, 0, x);
            wr::<u8>(st, 8, 1);
            return true;
        }
        false
    }
}
pub(crate) struct ADecimal;
impl AggT for ADecimal {
    unsafe fn sum(st: *mut u8, v: &Mixed) -> bool {
        let x = decimal_of(v);
        if decimal_ok(&x) {
            crate::decimal128::add_assign(&mut *st.cast(), x);
            count_up(st, 16);
            return true;
        }
        false
    }
    unsafe fn minmax(st: *mut u8, v: &Mixed, max: bool) -> bool {
        let x = decimal_of(v);
        let has = rd::<u8>(st, 16) != 0;
        let cur = st.cast::<Decimal128>();
        if decimal_ok(&x)
            && (!has || (if max { crate::decimal128::gt(&x, &*cur) } else { crate::decimal128::lt(&x, &*cur) }))
        {
            wr(st, 0, x);
            wr::<u8>(st, 16, 1);
            return true;
        }
        false
    }
}
pub(crate) struct ATimestamp;
impl AggT for ATimestamp {
    unsafe fn sum(_: *mut u8, _: &Mixed) -> bool {
        unreachable!()
    }
    /// `Timestamp` from a non-null `Mixed`; `valid_for_agg` rejects nulls
    /// (a null `Mixed` never gets here).
    unsafe fn minmax(st: *mut u8, v: &Mixed, max: bool) -> bool {
        let (s, n) = (v.w[0] as i64, v.w[1] as u32 as i32);
        let has = rd::<u8>(st, 16) != 0;
        let (cs, cn): (i64, i32) = (rd(st, 0), rd(st, 8));
        // Timestamp::operator< / operator> on two non-null values.
        let less = s < cs || (s == cs && n < cn);
        let greater = s > cs || (s == cs && n > cn);
        if !has || (if max { greater } else { less }) {
            wr(st, 0, s);
            wr(st, 8, n);
            wr::<u8>(st, 12, 0);
            wr::<u8>(st, 16, 1);
            return true;
        }
        false
    }
}
pub(crate) struct AMixed;
impl AggT for AMixed {
    unsafe fn sum(st: *mut u8, v: &Mixed) -> bool {
        if crate::mixed::accumulate_numeric_to(v, &mut *st.cast()) {
            count_up(st, 16);
            return true;
        }
        false
    }
    unsafe fn minmax(st: *mut u8, v: &Mixed, max: bool) -> bool {
        // valid_for_agg(Mixed): non-null, and not a NaN decimal.
        if v.m_type == 0 || (v.m_type == T_DECIMAL && crate::decimal128::is_nan(&decimal_of(v))) {
            return false;
        }
        let has = rd::<u8>(st, 24) != 0;
        let cur = st.cast::<Mixed>();
        let c = if has { crate::mixed::compare(v, &*cur) } else { 0 };
        if !has || (if max { c > 0 } else { c < 0 }) {
            *cur = *v;
            wr::<u8>(st, 24, 1);
            return true;
        }
        false
    }
}

/// `QueryStateSum<T>::match`
pub(crate) unsafe fn sum_match<T: AggT>(this: *mut u8, index: usize, value: Option<Mixed>) -> bool {
    let v = value_of(this, index, value);
    if v.m_type != 0 {
        if !T::sum(this.add(QS_STATE), &v) {
            return true;
        }
        bump(this);
    }
    more(this)
}
/// `QueryStateMinMax<R, State>::match`
pub(crate) unsafe fn minmax_match<T: AggT, const MAX: bool>(this: *mut u8, index: usize, value: Option<Mixed>) -> bool {
    let v = value_of(this, index, value);
    if v.m_type != 0 {
        if !T::minmax(this.add(QS_STATE), &v, MAX) {
            return true;
        }
        bump(this);
        let kv: *mut u8 = rd(this, QS_KEY_VALUES);
        let k = if kv.is_null() { index as u64 } else { crate::array_unsigned::get(kv, index) };
        wr(this, QS_MINMAX_KEY, k.wrapping_add(rd::<u64>(this, QS_KEY_OFFSET)));
    }
    more(this)
}
pub(crate) unsafe fn qs_d1(_this: *mut u8) {}
pub(crate) unsafe fn qs_d0<const SIZE: usize>(this: *mut u8) {
    operator_delete(this, SIZE);
}

macro_rules! sum_exports {
    ($t:ty, $size:literal, $m2:literal, $m1:literal, $d1:literal, $d0:literal) => {
        const _: () = {
            #[export_name = $m2]
            pub unsafe extern "C" fn m2(this: *mut u8, index: usize, value: Mixed) -> bool {
                sum_match::<$t>(this, index, Some(value))
            }
            #[export_name = $m1]
            pub unsafe extern "C" fn m1(this: *mut u8, index: usize) -> bool {
                sum_match::<$t>(this, index, None)
            }
            #[export_name = $d1]
            pub unsafe extern "C" fn d1(this: *mut u8) {
                qs_d1(this)
            }
            #[export_name = $d0]
            pub unsafe extern "C" fn d0(this: *mut u8) {
                qs_d0::<$size>(this)
            }
        };
    };
}
sum_exports!(AInt, 0x48, "_ZN5realm13QueryStateSumIlE5matchEmNS_5MixedE", "_ZN5realm13QueryStateSumIlE5matchEm",
    "_ZN5realm13QueryStateSumIlED1Ev", "_ZN5realm13QueryStateSumIlED0Ev");
sum_exports!(AFloat, 0x48, "_ZN5realm13QueryStateSumIfE5matchEmNS_5MixedE", "_ZN5realm13QueryStateSumIfE5matchEm",
    "_ZN5realm13QueryStateSumIfED1Ev", "_ZN5realm13QueryStateSumIfED0Ev");
sum_exports!(ADouble, 0x48, "_ZN5realm13QueryStateSumIdE5matchEmNS_5MixedE", "_ZN5realm13QueryStateSumIdE5matchEm",
    "_ZN5realm13QueryStateSumIdED1Ev", "_ZN5realm13QueryStateSumIdED0Ev");
sum_exports!(ADecimal, 0x50, "_ZN5realm13QueryStateSumINS_10Decimal128EE5matchEmNS_5MixedE",
    "_ZN5realm13QueryStateSumINS_10Decimal128EE5matchEm", "_ZN5realm13QueryStateSumINS_10Decimal128EED1Ev",
    "_ZN5realm13QueryStateSumINS_10Decimal128EED0Ev");
sum_exports!(AMixed, 0x50, "_ZN5realm13QueryStateSumINS_5MixedEE5matchEmS1_", "_ZN5realm13QueryStateSumINS_5MixedEE5matchEm",
    "_ZN5realm13QueryStateSumINS_5MixedEED1Ev", "_ZN5realm13QueryStateSumINS_5MixedEED0Ev");

macro_rules! minmax_exports {
    ($t:ty, $max:literal, $m2:literal, $m1:literal) => {
        const _: () = {
            #[export_name = $m2]
            pub unsafe extern "C" fn m2(this: *mut u8, index: usize, value: Mixed) -> bool {
                minmax_match::<$t, $max>(this, index, Some(value))
            }
            #[export_name = $m1]
            pub unsafe extern "C" fn m1(this: *mut u8, index: usize) -> bool {
                minmax_match::<$t, $max>(this, index, None)
            }
        };
    };
}
macro_rules! minmax_dtors {
    ($size:literal, $d1:literal, $d0:literal) => {
        const _: () = {
            #[export_name = $d1]
            pub unsafe extern "C" fn d1(this: *mut u8) {
                qs_d1(this)
            }
            #[export_name = $d0]
            pub unsafe extern "C" fn d0(this: *mut u8) {
                qs_d0::<$size>(this)
            }
        };
    };
}
minmax_exports!(AInt, false, "_ZN5realm16QueryStateMinMaxIlNS_20aggregate_operations7MinimumEE5matchEmNS_5MixedE",
    "_ZN5realm16QueryStateMinMaxIlNS_20aggregate_operations7MinimumEE5matchEm");
minmax_exports!(AInt, true, "_ZN5realm16QueryStateMinMaxIlNS_20aggregate_operations7MaximumEE5matchEmNS_5MixedE",
    "_ZN5realm16QueryStateMinMaxIlNS_20aggregate_operations7MaximumEE5matchEm");
minmax_exports!(AFloat, false, "_ZN5realm16QueryStateMinMaxIfNS_20aggregate_operations7MinimumEE5matchEmNS_5MixedE",
    "_ZN5realm16QueryStateMinMaxIfNS_20aggregate_operations7MinimumEE5matchEm");
minmax_exports!(AFloat, true, "_ZN5realm16QueryStateMinMaxIfNS_20aggregate_operations7MaximumEE5matchEmNS_5MixedE",
    "_ZN5realm16QueryStateMinMaxIfNS_20aggregate_operations7MaximumEE5matchEm");
minmax_exports!(ADouble, false, "_ZN5realm16QueryStateMinMaxIdNS_20aggregate_operations7MinimumEE5matchEmNS_5MixedE",
    "_ZN5realm16QueryStateMinMaxIdNS_20aggregate_operations7MinimumEE5matchEm");
minmax_exports!(ADouble, true, "_ZN5realm16QueryStateMinMaxIdNS_20aggregate_operations7MaximumEE5matchEmNS_5MixedE",
    "_ZN5realm16QueryStateMinMaxIdNS_20aggregate_operations7MaximumEE5matchEm");
minmax_exports!(ADecimal, false,
    "_ZN5realm16QueryStateMinMaxINS_10Decimal128ENS_20aggregate_operations7MinimumEE5matchEmNS_5MixedE",
    "_ZN5realm16QueryStateMinMaxINS_10Decimal128ENS_20aggregate_operations7MinimumEE5matchEm");
minmax_exports!(ADecimal, true,
    "_ZN5realm16QueryStateMinMaxINS_10Decimal128ENS_20aggregate_operations7MaximumEE5matchEmNS_5MixedE",
    "_ZN5realm16QueryStateMinMaxINS_10Decimal128ENS_20aggregate_operations7MaximumEE5matchEm");
minmax_exports!(ATimestamp, false,
    "_ZN5realm16QueryStateMinMaxINS_9TimestampENS_20aggregate_operations7MinimumEE5matchEmNS_5MixedE",
    "_ZN5realm16QueryStateMinMaxINS_9TimestampENS_20aggregate_operations7MinimumEE5matchEm");
minmax_exports!(ATimestamp, true,
    "_ZN5realm16QueryStateMinMaxINS_9TimestampENS_20aggregate_operations7MaximumEE5matchEmNS_5MixedE",
    "_ZN5realm16QueryStateMinMaxINS_9TimestampENS_20aggregate_operations7MaximumEE5matchEm");
minmax_exports!(AMixed, false, "_ZN5realm16QueryStateMinMaxINS_5MixedENS_20aggregate_operations7MinimumEE5matchEmS1_",
    "_ZN5realm16QueryStateMinMaxINS_5MixedENS_20aggregate_operations7MinimumEE5matchEm");
minmax_exports!(AMixed, true, "_ZN5realm16QueryStateMinMaxINS_5MixedENS_20aggregate_operations7MaximumEE5matchEmS1_",
    "_ZN5realm16QueryStateMinMaxINS_5MixedENS_20aggregate_operations7MaximumEE5matchEm");

minmax_dtors!(0x48, "_ZN5realm13QueryStateMinIlED1Ev", "_ZN5realm13QueryStateMinIlED0Ev");
minmax_dtors!(0x48, "_ZN5realm13QueryStateMaxIlED1Ev", "_ZN5realm13QueryStateMaxIlED0Ev");
minmax_dtors!(0x40, "_ZN5realm13QueryStateMinIfED1Ev", "_ZN5realm13QueryStateMinIfED0Ev");
minmax_dtors!(0x40, "_ZN5realm13QueryStateMaxIfED1Ev", "_ZN5realm13QueryStateMaxIfED0Ev");
minmax_dtors!(0x48, "_ZN5realm13QueryStateMinIdED1Ev", "_ZN5realm13QueryStateMinIdED0Ev");
minmax_dtors!(0x48, "_ZN5realm13QueryStateMaxIdED1Ev", "_ZN5realm13QueryStateMaxIdED0Ev");
minmax_dtors!(0x50, "_ZN5realm13QueryStateMinINS_10Decimal128EED1Ev", "_ZN5realm13QueryStateMinINS_10Decimal128EED0Ev");
minmax_dtors!(0x50, "_ZN5realm13QueryStateMaxINS_10Decimal128EED1Ev", "_ZN5realm13QueryStateMaxINS_10Decimal128EED0Ev");
minmax_dtors!(0x50, "_ZN5realm13QueryStateMinINS_9TimestampEED1Ev", "_ZN5realm13QueryStateMinINS_9TimestampEED0Ev");
minmax_dtors!(0x50, "_ZN5realm13QueryStateMaxINS_9TimestampEED1Ev", "_ZN5realm13QueryStateMaxINS_9TimestampEED0Ev");
minmax_dtors!(0x58, "_ZN5realm13QueryStateMinINS_5MixedEED1Ev", "_ZN5realm13QueryStateMinINS_5MixedEED0Ev");
minmax_dtors!(0x58, "_ZN5realm13QueryStateMaxINS_5MixedEED1Ev", "_ZN5realm13QueryStateMaxINS_5MixedEED0Ev");
