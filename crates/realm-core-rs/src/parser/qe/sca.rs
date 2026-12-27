//! `SubColumns<T>` and `SubColumnAggregate<T, Op>` (query_expression.hpp)
//! for the element types driver.o instantiates: int64_t, float, double,
//! Decimal128, Timestamp and Mixed.
//!
//! `SubColumns<T>`: the `Subexpr` vptr, the `SubColumnBase` vptr at 8, the
//! `Columns<T>` at 0x10 and the `LinkMap` after it.
//! `SubColumnAggregate<T, Op>`: the vptr, the `Columns<T>` at 8 and the
//! `LinkMap` after it.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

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
    /// A fresh accumulator.
    ///
    /// # Safety
    ///
    /// `op` is one this accumulator supports.
    unsafe fn new(op: AggOp) -> Self;
    /// `op.accumulate(value[0].get<T>())` of a non-null value.
    ///
    /// # Safety
    ///
    /// `v` is a valid, non-null `Mixed` of the accumulated type.
    unsafe fn add(&mut self, v: &Mixed);
    fn null(&self) -> bool;
    /// The result.
    ///
    /// # Safety
    ///
    /// The accumulator is not [`null`](Self::null).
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
        // SAFETY: the trait's contract, forwarded.
        unsafe {
            Accum::new(op)
        }
    }
    unsafe fn add(&mut self, v: &Mixed) {
        // SAFETY: the trait's contract, forwarded.
        unsafe {
            self.accumulate(v)
        }
    }
    fn null(&self) -> bool {
        self.is_null()
    }
    unsafe fn get(&self) -> Mixed {
        // SAFETY: the trait's contract, forwarded.
        unsafe {
            self.result()
        }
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
    /// `~Columns<T>()`.
    ///
    /// # Safety
    ///
    /// `p` is a constructed `Columns<T>`, not used again.
    unsafe fn col_d1(p: *mut u8);
    /// `Columns<T>::set_base_table(t)`.
    ///
    /// # Safety
    ///
    /// `p` is a live `Columns<T>` and `t` a valid table.
    unsafe fn col_set_base_table(p: *mut u8, t: TableRef);
    /// `Columns<T>::description(state)`.
    ///
    /// # Safety
    ///
    /// `ret` is writable string storage, `p` a live `Columns<T>` and `state` a
    /// live `SerialisationState`.
    unsafe fn col_description(ret: *mut u8, p: *const u8, state: *mut u8);
    /// `Columns<T>::evaluate(ObjKey key, ValueBase&)`: `value[0]`.
    ///
    /// # Safety
    ///
    /// `p` is a live `Columns<T>` with a base table and `key` an object of its
    /// target table.
    unsafe fn value(p: *const u8, key: i64) -> Mixed;
}

/// # Safety
///
/// `p` is a live `Columns<T>`.
#[inline]
unsafe fn col_key(p: *const u8) -> i64 {
    // SAFETY: the caller's contract; the column key is at `OP_COL`.
    unsafe {
        rd(p, OP_COL)
    }
}
/// `&m_link_map` (address arithmetic only).
#[inline]
fn col_lm(p: *const u8) -> *mut u8 {
    p.wrapping_add(OP_LM).cast_mut()
}
/// `m_link_map.get_target_table().unchecked_ptr()->get_object(key)`
///
/// # Safety
///
/// `p` is a live `Columns<T>` with a base table and `key` an object of its
/// target table.
#[inline]
unsafe fn unchecked_obj(p: *const u8, key: i64) -> LocalObj {
    // SAFETY: the caller's contract; the target table outlives the object.
    unsafe {
        let t = lm_target_table(col_lm(p));
        LocalObj::get(t.table, key)
    }
}
/// `m_link_map.get_target_table()->get_object(key)`
///
/// # Safety
///
/// As [`unchecked_obj`].
#[inline]
unsafe fn checked_obj(p: *const u8, key: i64) -> LocalObj {
    // SAFETY: the same contract.
    unsafe {
        let t = lm_target_table(col_lm(p));
        LocalObj::get(arrow(&t), key)
    }
}
#[inline]
fn optr(o: &LocalObj) -> *const Obj {
    o.ptr().cast()
}

macro_rules! var_sca {
    ($e:ty, $ty:expr, |$p:ident, $k:ident| $val:expr) => {
        impl ScaCol for $e {
            const TYPE: i32 = $ty;
            type A = Num<$e>;
            unsafe fn col_d1(p: *mut u8) {
                // SAFETY: the trait's contract, forwarded.
                unsafe {
                    op::col_d1::<$e>(p)
                }
            }
            unsafe fn col_set_base_table(p: *mut u8, t: TableRef) {
                // SAFETY: the trait's contract, forwarded.
                unsafe {
                    op::set_base_table(p, t)
                }
            }
            unsafe fn col_description(ret: *mut u8, p: *const u8, state: *mut u8) {
                // SAFETY: the trait's contract, forwarded.
                unsafe {
                    op::description(ret, p, state);
                }
            }
            unsafe fn value($p: *const u8, $k: i64) -> Mixed {
                // SAFETY: the trait's contract, forwarded.
                unsafe {
                    $val
                }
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
        // SAFETY: the trait's contract, forwarded.
        unsafe {
            op::sqs_d1::<EDecimal>(p)
        }
    }
    unsafe fn col_set_base_table(p: *mut u8, t: TableRef) {
        // SAFETY: the trait's contract, forwarded.
        unsafe {
            op::set_base_table(p, t)
        }
    }
    unsafe fn col_description(ret: *mut u8, p: *const u8, state: *mut u8) {
        // SAFETY: the trait's contract, forwarded.
        unsafe {
            op::description(ret, p, state);
        }
    }
    unsafe fn value(p: *const u8, key: i64) -> Mixed {
        // SAFETY: the trait's contract, forwarded.
        unsafe {
            let o = checked_obj(p, key);
            let d = obj::get_t_decimal(optr(&o), col_key(p));
            mixed_decimal(d.w)
        }
    }
}
impl ScaCol for ETimestamp {
    const TYPE: i32 = 8;
    type A = Ts;
    unsafe fn col_d1(p: *mut u8) {
        // SAFETY: the trait's contract, forwarded.
        unsafe {
            op::sqs_d1::<ETimestamp>(p)
        }
    }
    unsafe fn col_set_base_table(p: *mut u8, t: TableRef) {
        // SAFETY: the trait's contract, forwarded.
        unsafe {
            op::set_base_table(p, t)
        }
    }
    unsafe fn col_description(ret: *mut u8, p: *const u8, state: *mut u8) {
        // SAFETY: the trait's contract, forwarded.
        unsafe {
            op::description(ret, p, state);
        }
    }
    unsafe fn value(p: *const u8, key: i64) -> Mixed {
        // SAFETY: the trait's contract, forwarded.
        unsafe {
            let o = checked_obj(p, key);
            let t = obj::get_t_timestamp(optr(&o), col_key(p));
            if t.is_null {
                mixed_null()
            } else {
                Mixed { m_type: MT_TIMESTAMP, _pad: 0, w: [t.seconds as u64, t.nanoseconds as u32 as u64] }
            }
        }
    }
}
impl ScaCol for EMixed {
    const TYPE: i32 = 6;
    type A = Accum;
    unsafe fn col_d1(p: *mut u8) {
        // SAFETY: the trait's contract, forwarded.
        unsafe {
            op::cm_d1(p)
        }
    }
    unsafe fn col_set_base_table(p: *mut u8, t: TableRef) {
        // SAFETY: the trait's contract, forwarded.
        unsafe {
            op::cm_set_base_table(p, t)
        }
    }
    unsafe fn col_description(ret: *mut u8, p: *const u8, state: *mut u8) {
        // SAFETY: the trait's contract, forwarded.
        unsafe {
            op::cm_description(ret, p, state);
        }
    }
    unsafe fn value(p: *const u8, key: i64) -> Mixed {
        // SAFETY: the trait's contract, forwarded.
        unsafe {
            let o = checked_obj(p, key);
            let mut m = mixed_null();
            obj::get_t_mixed(&mut m, optr(&o), col_key(p));
            m
        }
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
        // SAFETY: the guard is made right after what it destroys exists.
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
/// `&m_link_map` (address arithmetic only).
#[inline]
fn sca_lm<C: ScaCol>(this: *const u8) -> *mut u8 {
    this.wrapping_add(sca_lm_off::<C>()).cast_mut()
}

/// `SubColumnAggregate(const Columns<T>& column, const LinkMap& link_map)`
/// into fresh storage `p`; `vp` is its vptr, `cvt` that of `Columns<T>`.
///
/// # Safety
///
/// `p` is writable `SubColumnAggregate<T, Op>` storage, `column` a live
/// `Columns<T>`, `link_map` a live `LinkMap`, and `vp`/`cvt` the vptrs of the
/// aggregate and of `Columns<T>`.
unsafe fn sca_construct<C: ScaCol>(p: *mut u8, column: *const u8, link_map: *const u8, vp: *const u8, cvt: *const u8) {
    // SAFETY: the column is copied first and guarded while the link map is copied;
    // the vptr is written last, as in C++.
    unsafe {
        op::copy_construct::<C>(p.add(SCA_COL), column, cvt);
        let g = ColGuard::<C>(p.add(SCA_COL), core::marker::PhantomData);
        link_map_copy_c1(p.add(sca_lm_off::<C>()), link_map);
        core::mem::forget(g);
        wr::<*const u8>(p, 0, vp);
    }
}
/// `~SubColumnAggregate()`: the link map, then the column.
///
/// # Safety
///
/// `this` is a constructed `SubColumnAggregate<T, Op>`, not used again.
unsafe fn sca_destroy<C: ScaCol>(this: *mut u8) {
    // SAFETY: the caller's contract: the link map, then the column.
    unsafe {
        link_map_destroy(sca_lm::<C>(this));
        C::col_d1(this.add(SCA_COL));
    }
}

/// # Safety
///
/// `ret` is writable, `this` a live `SubColumnAggregate<T, Op>` and `vp`/`cvt`
/// the vptrs of the aggregate and of `Columns<T>`.
pub(crate) unsafe fn sca_clone<C: ScaCol>(ret: *mut *mut u8, this: *const u8, vp: *const u8, cvt: *const u8) -> *mut *mut u8 {
    // SAFETY: the copy is built in a fresh block that the guard frees if it throws;
    // `ret` is written once it is complete.
    unsafe {
        let g = NewGuard::new(sca_size::<C>());
        sca_construct::<C>(g.p, this.add(SCA_COL), sca_lm::<C>(this), vp, cvt);
        *ret = g.release();
        ret
    }
}
/// # Safety
///
/// `this` is a live `SubColumnAggregate<T, Op>`.
pub(crate) unsafe fn sca_get_base_table<C: ScaCol>(this: *const u8) -> TableRef {
    // SAFETY: the caller's contract.
    unsafe {
        lm_base_table(sca_lm::<C>(this))
    }
}
/// `m_link_map.set_base_table(table);
/// m_column.set_base_table(m_link_map.get_target_table());`
///
/// # Safety
///
/// `this` is a live `SubColumnAggregate<T, Op>` and `table` a valid table.
pub(crate) unsafe fn sca_set_base_table<C: ScaCol>(this: *mut u8, table: TableRef) {
    // SAFETY: the caller's contract.
    unsafe {
        let lm = sca_lm::<C>(this);
        link_map_set_base_table(lm, table);
        C::col_set_base_table(this.add(SCA_COL), lm_target_table(lm));
    }
}
/// # Safety
///
/// `this` is a live `SubColumnAggregate<T, Op>` and `cluster` a cluster of
/// its table.
pub(crate) unsafe fn sca_set_cluster<C: ScaCol>(this: *mut u8, cluster: *const u8) {
    // SAFETY: the caller's contract.
    unsafe {
        link_map_set_cluster(sca_lm::<C>(this), cluster)
    }
}
/// # Safety
///
/// `this` is a live `SubColumnAggregate<T, Op>` and `tables` a live vector.
pub(crate) unsafe fn sca_collect_dependencies<C: ScaCol>(this: *const u8, tables: *mut CxxVec<4>) {
    // SAFETY: the caller's contract.
    unsafe {
        link_map_collect_dependencies(sca_lm::<C>(this), tables)
    }
}
/// `void SubColumnAggregate<T, Op>::evaluate(Subexpr::Index&, ValueBase&)`
///
/// # Safety
///
/// `this` is a live `SubColumnAggregate<T, Op>` with its cluster set, `index` a
/// live `Subexpr::Index` and `dest` a constructed `ValueBase` with one value.
pub(crate) unsafe fn sca_evaluate<C: ScaCol>(op: AggOp, this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract; `keys` owns `n` 8-byte keys, sorted in place,
    // and each one is an object of the target table.
    unsafe {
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
}

/// `std::vector<std::string>` destructor of a local `SerialisationState`.
pub(crate) struct StateGuard(pub(crate) [u64; L::SerialisationState_SIZE / 8]);
impl Drop for StateGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is made right after what it destroys exists.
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

/// `state.describe_columns(m_link_map, ColKey()) + "." +
/// Operation::description() + "." + m_column.description(empty_state)`; GCC evaluates the column's
/// description (the rightmost operand) first.
///
/// # Safety
///
/// `ret` is writable string storage, `this` a live `SubColumnAggregate<T, Op>`
/// and `state` a live `SerialisationState`.
pub(crate) unsafe fn sca_description<C: ScaCol>(op: AggOp, ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the empty state is a zeroed local (its vector is empty) dropped last;
    // each local string is guarded until `s_plus_rr` takes both.
    unsafe {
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
}
/// # Safety
///
/// As [`sca_destroy`].
pub(crate) unsafe fn sca_d1<C: ScaCol>(this: *mut u8) {
    // SAFETY: the same contract.
    unsafe {
        sca_destroy::<C>(this)
    }
}
/// # Safety
///
/// `this` is a heap `SubColumnAggregate<T, Op>`, not used again.
pub(crate) unsafe fn sca_d0<C: ScaCol>(this: *mut u8) {
    // SAFETY: the caller's contract: the members are destroyed, then the block freed.
    unsafe {
        sca_destroy::<C>(this);
        operator_delete(this, sca_size::<C>());
    }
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
/// `&m_link_map` (address arithmetic only).
#[inline]
fn sc_lm<C: ScaCol>(this: *const u8) -> *mut u8 {
    this.wrapping_add(sc_lm_off::<C>()).cast_mut()
}

/// # Safety
///
/// None: it is `unsafe` only to match the other entry points.
pub(crate) unsafe fn sc_get_type<C: ScaCol>() -> i32 {
    C::TYPE
}
/// `make_subexpr<SubColumns<T>>(*this)`
///
/// # Safety
///
/// `ret` is writable, `this` a live `SubColumns<T>` and `vp`/`cvt` the vptrs
/// of `SubColumns<T>` and of `Columns<T>`.
pub(crate) unsafe fn sc_clone<C: ScaCol>(ret: *mut *mut u8, this: *const u8, vp: *const u8, cvt: *const u8) -> *mut *mut u8 {
    // SAFETY: the copy is built member by member in a fresh block; the column is
    // guarded while the link map is copied, and `ret` is written last.
    unsafe {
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
}
/// # Safety
///
/// `this` is a live `SubColumns<T>`.
pub(crate) unsafe fn sc_get_base_table<C: ScaCol>(this: *const u8) -> TableRef {
    // SAFETY: the caller's contract.
    unsafe {
        lm_base_table(sc_lm::<C>(this))
    }
}
/// # Safety
///
/// `this` is a live `SubColumns<T>` and `table` a valid table.
pub(crate) unsafe fn sc_set_base_table<C: ScaCol>(this: *mut u8, table: TableRef) {
    // SAFETY: the caller's contract.
    unsafe {
        let lm = sc_lm::<C>(this);
        link_map_set_base_table(lm, table);
        C::col_set_base_table(this.add(SC_COL), lm_target_table(lm));
    }
}
/// # Safety
///
/// `this` is a live `SubColumns<T>` and `tables` a live vector.
pub(crate) unsafe fn sc_collect_dependencies<C: ScaCol>(this: *const u8, tables: *mut CxxVec<4>) {
    // SAFETY: the caller's contract.
    unsafe {
        link_map_collect_dependencies(sc_lm::<C>(this), tables)
    }
}
/// `return "";`
///
/// # Safety
///
/// `ret` is writable string storage.
pub(crate) unsafe fn sc_description(ret: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract.
    unsafe {
        crate::query_engine::std_string_from_bytes(ret, b"");
        ret
    }
}
/// `max().clone()` etc.: a `SubColumnAggregate` temporary copied from the
/// column and link map, then cloned; `vp` is the aggregate's vptr.
///
/// # Safety
///
/// `ret` is writable, `this` a live `SubColumns<T>` and `vp`/`cvt` the vptrs
/// of the aggregate and of `Columns<T>`.
pub(crate) unsafe fn sc_aggregate<C: ScaCol>(ret: *mut *mut u8, this: *const u8, vp: *const u8, cvt: *const u8) -> *mut *mut u8 {
    // SAFETY: the temporary is built in local storage large enough for any
    // `SubColumnAggregate` (asserted) and destroyed by its guard after the clone.
    unsafe {
        #[repr(C, align(16))]
        struct Buf([u8; 0x650]);
        let mut b = Buf([0; 0x650]);
        let tmp = b.0.as_mut_ptr();
        assert!(sca_size::<C>() <= 0x650);
        sca_construct::<C>(tmp, this.add(SC_COL), sc_lm::<C>(this), vp, cvt);
        struct TmpGuard<C: ScaCol>(*mut u8, core::marker::PhantomData<C>);
        impl<C: ScaCol> Drop for TmpGuard<C> {
            fn drop(&mut self) {
                // SAFETY: the guard is made right after what it destroys exists.
                unsafe { sca_destroy::<C>(self.0) }
            }
        }
        let _g = TmpGuard::<C>(tmp, core::marker::PhantomData);
        sca_clone::<C>(ret, tmp, vp, cvt)
    }
}
/// # Safety
///
/// `this` is a constructed `SubColumns<T>`, not used again.
pub(crate) unsafe fn sc_d1<C: ScaCol>(this: *mut u8) {
    // SAFETY: the caller's contract: the link map, then the column.
    unsafe {
        link_map_destroy(sc_lm::<C>(this));
        C::col_d1(this.add(SC_COL));
    }
}
/// # Safety
///
/// `this` is a heap `SubColumns<T>`, not used again.
pub(crate) unsafe fn sc_d0<C: ScaCol>(this: *mut u8) {
    // SAFETY: the caller's contract: the members are destroyed, then the block freed.
    unsafe {
        sc_d1::<C>(this);
        operator_delete(this, sc_size::<C>());
    }
}
