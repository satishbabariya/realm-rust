//! `SubColumns<T>` and `SubColumnAggregate<T, Op>` (query_expression.hpp)
//! for the element types driver.o instantiates: int64_t, float, double,
//! Decimal128, Timestamp and Mixed.
//!
//! `SubColumns<T>`: the `Subexpr` vptr, the `SubColumnBase` vptr at 8, the
//! `Columns<T>` at 0x10 and the `LinkMap` after it.
//! `SubColumnAggregate<T, Op>`: the vptr, the `Columns<T>` at 8 and the
//! `LinkMap` after it.

use super::agg::{Acc, AggT};
use super::elem::*;
use super::obj_prop::{self as op, Col, OP_COL, OP_LM};
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::cxx::operator_delete;
use crate::obj::{self, Obj};
use crate::query_engine::strings::{link_map_destroy, LM_SIZE};
use crate::query_engine::{rd, wr, CxxVec, LocalString, TableRef};
use crate::query_expression::columns::{
    arrow, get_links, idx_row, key_at, mixed_decimal, mixed_null, vb_set_value, Accum,
};
use crate::query_expression::{
    describe_columns, link_map_collect_dependencies, link_map_copy_c1, link_map_set_base_table, link_map_set_cluster,
    lm_base_table, lm_target_table, vb_set_null, AggOp, LocalObj, NewGuard, VALUE_SEPARATOR,
};

// ---------------------------------------------------------------------------
// Per element type
// ---------------------------------------------------------------------------

/// One `Operation op;` of `SubColumnAggregate<T, Op>::evaluate`.
pub(crate) trait ScaAcc {
    unsafe fn new(op: AggOp) -> Self;
    /// `op.accumulate(value[0].get<T>())` of a non-null value.
    unsafe fn add(&mut self, v: &Mixed);
    fn null(&self) -> bool;
    unsafe fn get(&self) -> Mixed;
}
pub(crate) struct Num<T: AggT>(Acc<T>);
impl<T: AggT> ScaAcc for Num<T> {
    unsafe fn new(op: AggOp) -> Self {
        Num(Acc::new(op))
    }
    unsafe fn add(&mut self, v: &Mixed) {
        self.0.accumulate(T::from_mixed(v))
    }
    fn null(&self) -> bool {
        self.0.is_null()
    }
    unsafe fn get(&self) -> Mixed {
        self.0.result()
    }
}
impl ScaAcc for Accum {
    unsafe fn new(op: AggOp) -> Self {
        Accum::new(op)
    }
    unsafe fn add(&mut self, v: &Mixed) {
        self.accumulate(v)
    }
    fn null(&self) -> bool {
        self.is_null()
    }
    unsafe fn get(&self) -> Mixed {
        self.result()
    }
}
/// `Minimum<Timestamp>` / `Maximum<Timestamp>`; values reaching it are not
/// null, so `valid_for_agg` holds and `operator<` / `operator>` compare
/// seconds, then nanoseconds.
pub(crate) struct Ts {
    op: AggOp,
    best: Option<(i64, i32)>,
}
impl ScaAcc for Ts {
    unsafe fn new(op: AggOp) -> Self {
        Ts { op, best: None }
    }
    unsafe fn add(&mut self, v: &Mixed) {
        let t = (v.w[0] as i64, v.w[1] as u32 as i32);
        let better = match self.best {
            None => true,
            Some(b) => {
                if self.op == AggOp::Min {
                    t < b
                } else {
                    t > b
                }
            }
        };
        if better {
            self.best = Some(t);
        }
    }
    fn null(&self) -> bool {
        self.best.is_none()
    }
    unsafe fn get(&self) -> Mixed {
        let (s, ns) = self.best.unwrap();
        Mixed { m_type: MT_TIMESTAMP, _pad: 0, w: [s as u64, ns as u32 as u64] }
    }
}

const MT_INT: u32 = 1;
const MT_TIMESTAMP: u32 = 9;
const MT_FLOAT: u32 = 10;
const MT_DOUBLE: u32 = 11;

/// What `SubColumns<T>` and `SubColumnAggregate<T, Op>` need of `Columns<T>`.
pub(crate) trait ScaCol: Col {
    /// `ColumnTypeTraits<T>::id`
    const TYPE: i32;
    type A: ScaAcc;
    unsafe fn col_d1(p: *mut u8);
    unsafe fn col_set_base_table(p: *mut u8, t: TableRef);
    unsafe fn col_description(ret: *mut u8, p: *const u8, state: *mut u8);
    /// `Columns<T>::evaluate(ObjKey key, ValueBase&)`: `value[0]`.
    unsafe fn value(p: *const u8, key: i64) -> Mixed;
}

#[inline]
unsafe fn col_key(p: *const u8) -> i64 {
    rd(p, OP_COL)
}
#[inline]
unsafe fn col_lm(p: *const u8) -> *mut u8 {
    p.add(OP_LM) as *mut u8
}
/// `m_link_map.get_target_table().unchecked_ptr()->get_object(key)`
#[inline]
unsafe fn unchecked_obj(p: *const u8, key: i64) -> LocalObj {
    let t = lm_target_table(col_lm(p));
    LocalObj::get(t.ptr, key)
}
/// `m_link_map.get_target_table()->get_object(key)`
#[inline]
unsafe fn checked_obj(p: *const u8, key: i64) -> LocalObj {
    let t = lm_target_table(col_lm(p));
    LocalObj::get(arrow(&t), key)
}
#[inline]
unsafe fn optr(o: &LocalObj) -> *const Obj {
    o.ptr().cast()
}

macro_rules! var_sca {
    ($e:ty, $ty:expr, |$p:ident, $k:ident| $val:expr) => {
        impl ScaCol for $e {
            const TYPE: i32 = $ty;
            type A = Num<$e>;
            unsafe fn col_d1(p: *mut u8) {
                op::col_d1::<$e>(p)
            }
            unsafe fn col_set_base_table(p: *mut u8, t: TableRef) {
                op::set_base_table(p, t)
            }
            unsafe fn col_description(ret: *mut u8, p: *const u8, state: *mut u8) {
                op::description(ret, p, state);
            }
            unsafe fn value($p: *const u8, $k: i64) -> Mixed {
                $val
            }
        }
    };
}
var_sca!(EInt, 0, |p, key| {
    let o = unchecked_obj(p, key);
    if (col_key(p) >> 26) & 1 != 0 {
        let v = obj::get_t_opt_int(optr(&o), col_key(p));
        if v.engaged {
            Mixed { m_type: MT_INT, _pad: 0, w: [v.v as u64, 0] }
        } else {
            mixed_null()
        }
    } else {
        Mixed { m_type: MT_INT, _pad: 0, w: [obj::get_t_int(optr(&o), col_key(p)) as u64, 0] }
    }
});
var_sca!(EFloat, 9, |p, key| {
    let o = unchecked_obj(p, key);
    let v = obj::get_t_float(optr(&o), col_key(p)).to_bits();
    if obj::is_null_float_bits(v) {
        mixed_null()
    } else {
        Mixed { m_type: MT_FLOAT, _pad: 0, w: [v as u64, 0] }
    }
});
var_sca!(EDouble, 10, |p, key| {
    let o = unchecked_obj(p, key);
    let v = obj::get_t_double(optr(&o), col_key(p)).to_bits();
    if obj::is_null_double_bits(v) {
        mixed_null()
    } else {
        Mixed { m_type: MT_DOUBLE, _pad: 0, w: [v, 0] }
    }
});

impl ScaCol for EDecimal {
    const TYPE: i32 = 11;
    type A = Num<EDecimal>;
    unsafe fn col_d1(p: *mut u8) {
        op::sqs_d1::<EDecimal>(p)
    }
    unsafe fn col_set_base_table(p: *mut u8, t: TableRef) {
        op::set_base_table(p, t)
    }
    unsafe fn col_description(ret: *mut u8, p: *const u8, state: *mut u8) {
        op::description(ret, p, state);
    }
    unsafe fn value(p: *const u8, key: i64) -> Mixed {
        let o = checked_obj(p, key);
        let d = obj::get_t_decimal(optr(&o), col_key(p));
        mixed_decimal([d.lo, d.hi])
    }
}
impl ScaCol for ETimestamp {
    const TYPE: i32 = 8;
    type A = Ts;
    unsafe fn col_d1(p: *mut u8) {
        op::sqs_d1::<ETimestamp>(p)
    }
    unsafe fn col_set_base_table(p: *mut u8, t: TableRef) {
        op::set_base_table(p, t)
    }
    unsafe fn col_description(ret: *mut u8, p: *const u8, state: *mut u8) {
        op::description(ret, p, state);
    }
    unsafe fn value(p: *const u8, key: i64) -> Mixed {
        let o = checked_obj(p, key);
        let t = obj::get_t_timestamp(optr(&o), col_key(p));
        if t.is_null {
            mixed_null()
        } else {
            Mixed { m_type: MT_TIMESTAMP, _pad: 0, w: [t.seconds as u64, t.nanoseconds as u32 as u64] }
        }
    }
}
impl ScaCol for EMixed {
    const TYPE: i32 = 6;
    type A = Accum;
    unsafe fn col_d1(p: *mut u8) {
        op::cm_d1(p)
    }
    unsafe fn col_set_base_table(p: *mut u8, t: TableRef) {
        op::cm_set_base_table(p, t)
    }
    unsafe fn col_description(ret: *mut u8, p: *const u8, state: *mut u8) {
        op::cm_description(ret, p, state);
    }
    unsafe fn value(p: *const u8, key: i64) -> Mixed {
        let o = checked_obj(p, key);
        let mut m = mixed_null();
        obj::get_t_mixed(&mut m, optr(&o), col_key(p));
        m
    }
}

const _: () = assert!(<EInt as Col>::SIZE == 0x170 && <EFloat as Col>::SIZE == 0x138);
const _: () = assert!(<EDouble as Col>::SIZE == 0x138 && <EDecimal as Col>::SIZE == 0x170);
const _: () = assert!(<ETimestamp as Col>::SIZE == 0x260 && <EMixed as Col>::SIZE == 0x578);
const _: () = assert!(LM_SIZE == 0xd0);

/// Unwind guard: destroys a constructed `Columns<T>`.
struct ColGuard<C: ScaCol>(*mut u8, core::marker::PhantomData<C>);
impl<C: ScaCol> Drop for ColGuard<C> {
    fn drop(&mut self) {
        unsafe { C::col_d1(self.0) }
    }
}

// ---------------------------------------------------------------------------
// SubColumnAggregate<T, Op>
// ---------------------------------------------------------------------------

const SCA_COL: usize = 8;
#[inline]
const fn sca_lm_off<C: ScaCol>() -> usize {
    SCA_COL + C::SIZE
}
#[inline]
const fn sca_size<C: ScaCol>() -> usize {
    sca_lm_off::<C>() + LM_SIZE
}
const _: () = assert!(sca_size::<EInt>() == 0x248 && sca_size::<EFloat>() == 0x210);
const _: () = assert!(sca_size::<EMixed>() == 0x650 && sca_size::<ETimestamp>() == 0x338);
#[inline]
unsafe fn sca_lm<C: ScaCol>(this: *const u8) -> *mut u8 {
    this.add(sca_lm_off::<C>()) as *mut u8
}

/// `SubColumnAggregate(const Columns<T>& column, const LinkMap& link_map)`
/// into fresh storage `p`; `vp` is its vptr, `cvt` that of `Columns<T>`.
unsafe fn sca_construct<C: ScaCol>(p: *mut u8, column: *const u8, link_map: *const u8, vp: *const u8, cvt: *const u8) {
    op::copy_construct::<C>(p.add(SCA_COL), column, cvt);
    let g = ColGuard::<C>(p.add(SCA_COL), core::marker::PhantomData);
    link_map_copy_c1(p.add(sca_lm_off::<C>()), link_map);
    core::mem::forget(g);
    wr::<*const u8>(p, 0, vp);
}
/// `~SubColumnAggregate()`: the link map, then the column.
unsafe fn sca_destroy<C: ScaCol>(this: *mut u8) {
    link_map_destroy(sca_lm::<C>(this));
    C::col_d1(this.add(SCA_COL));
}

pub(crate) unsafe fn sca_clone<C: ScaCol>(ret: *mut *mut u8, this: *const u8, vp: *const u8, cvt: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(sca_size::<C>());
    sca_construct::<C>(g.p, this.add(SCA_COL), sca_lm::<C>(this), vp, cvt);
    *ret = g.release();
    ret
}
pub(crate) unsafe fn sca_get_base_table<C: ScaCol>(this: *const u8) -> TableRef {
    lm_base_table(sca_lm::<C>(this))
}
/// `m_link_map.set_base_table(table);
/// m_column.set_base_table(m_link_map.get_target_table());`
pub(crate) unsafe fn sca_set_base_table<C: ScaCol>(this: *mut u8, table: TableRef) {
    let lm = sca_lm::<C>(this);
    link_map_set_base_table(lm, table);
    C::col_set_base_table(this.add(SCA_COL), lm_target_table(lm));
}
pub(crate) unsafe fn sca_set_cluster<C: ScaCol>(this: *mut u8, cluster: *const u8) {
    link_map_set_cluster(sca_lm::<C>(this), cluster)
}
pub(crate) unsafe fn sca_collect_dependencies<C: ScaCol>(this: *const u8, tables: *mut CxxVec<4>) {
    link_map_collect_dependencies(sca_lm::<C>(this), tables)
}
/// `void SubColumnAggregate<T, Op>::evaluate(Subexpr::Index&, ValueBase&)`
pub(crate) unsafe fn sca_evaluate<C: ScaCol>(op: AggOp, this: *mut u8, index: *mut u8, dest: *mut u8) {
    let keys = get_links(sca_lm::<C>(this), idx_row(index));
    let n = keys.0.len();
    if n != 0 {
        core::slice::from_raw_parts_mut(keys.0.begin as *mut i64, n).sort_unstable();
    }
    let column = this.add(SCA_COL);
    let mut acc = C::A::new(op);
    for i in 0..n {
        let v = C::value(column, key_at(&keys, i));
        if v.m_type != 0 {
            acc.add(&v);
        }
    }
    if acc.null() {
        vb_set_null(dest, 0);
    } else {
        let m = acc.get();
        vb_set_value(dest, 0, &m);
    }
}

/// `std::vector<std::string>` destructor of a local `SerialisationState`.
pub(crate) struct StateGuard(pub(crate) [u64; L::SerialisationState_SIZE / 8]);
impl Drop for StateGuard {
    fn drop(&mut self) {
        unsafe {
            let v = &mut *(self.0.as_mut_ptr().cast::<u8>().add(L::SerialisationState_subquery_prefix_list)
                as *mut CxxVec<32>);
            let mut p = v.begin;
            while p != v.end {
                crate::query_engine::std_string_dispose(p);
                p = p.add(32);
            }
            v.free_storage();
        }
    }
}

/// `state.describe_columns(m_link_map, ColKey()) + "." + Operation::description()
/// + "." + m_column.description(empty_state)`; GCC evaluates the column's
/// description (the rightmost operand) first.
pub(crate) unsafe fn sca_description<C: ScaCol>(op: AggOp, ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    let mut empty = StateGuard([0; L::SerialisationState_SIZE / 8]);
    let ep = empty.0.as_mut_ptr().cast::<u8>();
    wr::<*mut u8>(ep, L::SerialisationState_group, rd(state, L::SerialisationState_group));
    let mut d = LocalString::new();
    C::col_description(d.ptr(), this.add(SCA_COL), ep);
    let gd = crate::query_engine::StringGuard(d.ptr());
    let mut s = LocalString::new();
    describe_columns(s.ptr(), state, sca_lm::<C>(this), L::ColKey_null_value);
    let name: &[u8] = match op {
        AggOp::Min => b"@min",
        AggOp::Max => b"@max",
        AggOp::Sum => b"@sum",
        AggOp::Avg => b"@avg",
    };
    // `... + "." + name + "."` appends into `s`; the last `+` is
    // `operator+(string&&, string&&)`.
    let gs = crate::query_engine::StringGuard(s.ptr());
    crate::query_engine::s_append(s.ptr(), VALUE_SEPARATOR);
    crate::query_engine::s_append(s.ptr(), name);
    crate::query_engine::s_append(s.ptr(), VALUE_SEPARATOR);
    crate::query_expression::s_plus_rr(ret, s.ptr(), d.ptr());
    drop(gs);
    drop(gd);
    drop(empty);
    ret
}
pub(crate) unsafe fn sca_d1<C: ScaCol>(this: *mut u8) {
    sca_destroy::<C>(this)
}
pub(crate) unsafe fn sca_d0<C: ScaCol>(this: *mut u8) {
    sca_destroy::<C>(this);
    operator_delete(this, sca_size::<C>());
}

// ---------------------------------------------------------------------------
// SubColumns<T>
// ---------------------------------------------------------------------------

pub(crate) const SC_COL: usize = 0x10;
#[inline]
pub(crate) const fn sc_lm_off<C: ScaCol>() -> usize {
    SC_COL + C::SIZE
}
#[inline]
const fn sc_size<C: ScaCol>() -> usize {
    sc_lm_off::<C>() + LM_SIZE
}
const _: () = assert!(sc_size::<EInt>() == 0x250 && sc_size::<ETimestamp>() == 0x340 && sc_size::<EMixed>() == 0x658);
/// The `SubColumnBase` vptr's offset from the primary one in the vtable.
pub(crate) const SC_SECONDARY: usize = 0xc8;
#[inline]
unsafe fn sc_lm<C: ScaCol>(this: *const u8) -> *mut u8 {
    this.add(sc_lm_off::<C>()) as *mut u8
}

pub(crate) unsafe fn sc_get_type<C: ScaCol>() -> i32 {
    C::TYPE
}
/// `make_subexpr<SubColumns<T>>(*this)`
pub(crate) unsafe fn sc_clone<C: ScaCol>(ret: *mut *mut u8, this: *const u8, vp: *const u8, cvt: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(sc_size::<C>());
    let p = g.p;
    op::copy_construct::<C>(p.add(SC_COL), this.add(SC_COL), cvt);
    let cg = ColGuard::<C>(p.add(SC_COL), core::marker::PhantomData);
    link_map_copy_c1(p.add(sc_lm_off::<C>()), sc_lm::<C>(this));
    core::mem::forget(cg);
    wr::<*const u8>(p, 0, vp);
    wr::<*const u8>(p, 8, vp.add(SC_SECONDARY));
    *ret = g.release();
    ret
}
pub(crate) unsafe fn sc_get_base_table<C: ScaCol>(this: *const u8) -> TableRef {
    lm_base_table(sc_lm::<C>(this))
}
pub(crate) unsafe fn sc_set_base_table<C: ScaCol>(this: *mut u8, table: TableRef) {
    let lm = sc_lm::<C>(this);
    link_map_set_base_table(lm, table);
    C::col_set_base_table(this.add(SC_COL), lm_target_table(lm));
}
pub(crate) unsafe fn sc_collect_dependencies<C: ScaCol>(this: *const u8, tables: *mut CxxVec<4>) {
    link_map_collect_dependencies(sc_lm::<C>(this), tables)
}
/// `return "";`
pub(crate) unsafe fn sc_description(ret: *mut u8) -> *mut u8 {
    crate::query_engine::std_string_from_bytes(ret, b"");
    ret
}
/// `max().clone()` etc.: a `SubColumnAggregate` temporary copied from the
/// column and link map, then cloned; `vp` is the aggregate's vptr.
pub(crate) unsafe fn sc_aggregate<C: ScaCol>(ret: *mut *mut u8, this: *const u8, vp: *const u8, cvt: *const u8) -> *mut *mut u8 {
    #[repr(C, align(16))]
    struct Buf([u8; 0x650]);
    let mut b = Buf([0; 0x650]);
    let tmp = b.0.as_mut_ptr();
    assert!(sca_size::<C>() <= 0x650);
    sca_construct::<C>(tmp, this.add(SC_COL), sc_lm::<C>(this), vp, cvt);
    struct TmpGuard<C: ScaCol>(*mut u8, core::marker::PhantomData<C>);
    impl<C: ScaCol> Drop for TmpGuard<C> {
        fn drop(&mut self) {
            unsafe { sca_destroy::<C>(self.0) }
        }
    }
    let _g = TmpGuard::<C>(tmp, core::marker::PhantomData);
    sca_clone::<C>(ret, tmp, vp, cvt)
}
pub(crate) unsafe fn sc_d1<C: ScaCol>(this: *mut u8) {
    link_map_destroy(sc_lm::<C>(this));
    C::col_d1(this.add(SC_COL));
}
pub(crate) unsafe fn sc_d0<C: ScaCol>(this: *mut u8) {
    sc_d1::<C>(this);
    operator_delete(this, sc_size::<C>());
}
