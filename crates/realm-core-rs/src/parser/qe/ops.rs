//! The operator expressions of query_expression.hpp that driver.o
//! instantiates: `Operator<Plus|Minus|Mul|Div>`, `SizeOperator<T>` for
//! StringData, BinaryData and Mixed, `TypeOfValueOperator<Mixed>`, the
//! `Subexpr2<T>::get_type` overrides, and the inline destructors of the
//! classes whose other members are ported elsewhere (`TrueExpression`,
//! `BacklinkCount<Int>`, the `Constant*Value`s, `SubQueryCount`,
//! `GeoWithinCompare`).

use super::sub::{
    s_clone, s_delete, s_description, s_evaluate, s_get_base_table, s_get_comparison_type, s_get_mixed, s_get_type,
    s_has_single_value, s_set_base_table, s_set_cluster, LocalVb,
};
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::cxx::operator_delete;
use crate::query_engine::strings::link_map_destroy;
use crate::query_engine::{rd, s_append, std_string_dispose, std_string_from_bytes, wr, CxxVec, LocalString, StringGuard, TableRef};
use crate::query_expression::columns::append_and_move;
use crate::query_expression::{
    vb_assign, vb_at, vb_dealloc, vb_from_list, vb_init, vb_set_int, vb_set_mixed, vb_set_null, vb_size, NewGuard,
    VALUE_SEPARATOR,
};

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm13ConstTableRefcvbEv"]
    fn const_table_ref_bool(t: *const TableRef) -> bool;
    #[link_name = "_ZN5realm10DictionaryD1Ev"]
    fn dictionary_d1(this: *mut u8);
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
    #[link_name = "_ZNK5realm10Dictionary4sizeEv"]
    fn dictionary_size(this: *const u8) -> usize;
}

// ---------------------------------------------------------------------------
// Operator<oper>
// ---------------------------------------------------------------------------

const OPR_LEFT: usize = 8;
const OPR_RIGHT: usize = 0x10;
const OPR_LEFT_CONST: usize = 0x18;
const OPR_RIGHT_CONST: usize = 0x19;
const OPR_CONST: usize = 0x20;
pub(crate) const OPR_SIZE: usize = 0x38;

/// `Plus`, `Minus`, `Mul`, `Div`: `Mixed operator()(Mixed v1, Mixed v2)` and
/// `description()`.
#[derive(Clone, Copy)]
pub(crate) enum Arith {
    Plus,
    Minus,
    Mul,
    Div,
}
impl Arith {
    unsafe fn apply(self, a: &Mixed, b: &Mixed) -> Mixed {
        let mut r = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
        match self {
            Arith::Plus => crate::mixed::add(&mut r, a, b),
            Arith::Minus => crate::mixed::sub(&mut r, a, b),
            Arith::Mul => crate::mixed::mul(&mut r, a, b),
            Arith::Div => crate::mixed::div(&mut r, a, b),
        };
        r
    }
    fn description(self) -> &'static [u8] {
        match self {
            Arith::Plus => b"+",
            Arith::Minus => b"-",
            Arith::Mul => b"*",
            Arith::Div => b"/",
        }
    }
}

#[inline]
unsafe fn left(this: *const u8) -> *mut u8 {
    rd(this, OPR_LEFT)
}
#[inline]
unsafe fn right(this: *const u8) -> *mut u8 {
    rd(this, OPR_RIGHT)
}
#[inline]
unsafe fn qv(vb: *const u8, i: usize) -> Mixed {
    *(vb_at(vb, i) as *const Mixed)
}

/// `Operator(std::unique_ptr<Subexpr> left, std::unique_ptr<Subexpr> right)`
/// at `p` (the operands are owned from here on).
pub(crate) unsafe fn operator_construct(p: *mut u8, vp: *const u8, l: *mut u8, r: *mut u8) {
    wr::<*const u8>(p, 0, vp);
    wr::<*mut u8>(p, OPR_LEFT, l);
    wr::<*mut u8>(p, OPR_RIGHT, r);
    wr::<u32>(p, OPR_CONST, 0);
    let lc = s_has_single_value(l);
    wr::<u8>(p, OPR_LEFT_CONST, lc as u8);
    let rc = s_has_single_value(r);
    wr::<u8>(p, OPR_RIGHT_CONST, rc as u8);
    if lc {
        let m = s_get_mixed(l);
        wr::<Mixed>(p, OPR_CONST, m);
    } else if rc {
        let m = s_get_mixed(r);
        wr::<Mixed>(p, OPR_CONST, m);
    }
}

pub(crate) unsafe fn operator_get_type(this: *const u8) -> i32 {
    s_get_type(left(this))
}
pub(crate) unsafe fn operator_set_base_table(this: *mut u8, t: TableRef) {
    s_set_base_table(left(this), t);
    s_set_base_table(right(this), t);
}
pub(crate) unsafe fn operator_set_cluster(this: *mut u8, c: *const u8) {
    s_set_cluster(left(this), c);
    s_set_cluster(right(this), c);
}
/// `bool(l) ? l : r`
pub(crate) unsafe fn operator_get_base_table(this: *const u8) -> TableRef {
    let l = s_get_base_table(left(this));
    let r = s_get_base_table(right(this));
    if const_table_ref_bool(&l) {
        l
    } else {
        r
    }
}
pub(crate) unsafe fn operator_get_comparison_type(this: *const u8) -> u16 {
    if rd::<u8>(this, OPR_LEFT_CONST) == 0 {
        return s_get_comparison_type(left(this));
    }
    if rd::<u8>(this, OPR_RIGHT_CONST) == 0 {
        return s_get_comparison_type(right(this));
    }
    0
}

/// `destination = operator(left, right)`
pub(crate) unsafe fn operator_evaluate(op: Arith, this: *mut u8, index: *mut u8, dest: *mut u8) {
    let mut result = LocalVb::new();
    let res = result.init();
    let mut lv = LocalVb::new();
    let lvb = lv.init();
    let mut rv = LocalVb::new();
    let rvb = rv.init();
    let cv: Mixed = rd(this, OPR_CONST);
    if rd::<u8>(this, OPR_LEFT_CONST) != 0 {
        s_evaluate(right(this), index, rvb);
        // result.fun_const<oper>(m_const_value, right)
        let sz = vb_size(rvb);
        vb_init(res, vb_from_list(rvb), sz);
        for i in 0..sz {
            let m = op.apply(&cv, &qv(rvb, i));
            vb_set_mixed(res, i, (&m as *const Mixed).cast());
        }
    } else if rd::<u8>(this, OPR_RIGHT_CONST) != 0 {
        s_evaluate(left(this), index, lvb);
        let sz = vb_size(lvb);
        vb_init(res, vb_from_list(lvb), sz);
        for i in 0..sz {
            let m = op.apply(&qv(lvb, i), &cv);
            vb_set_mixed(res, i, (&m as *const Mixed).cast());
        }
    } else {
        s_evaluate(left(this), index, lvb);
        s_evaluate(right(this), index, rvb);
        // result.fun<oper>(left, right)
        let lf = vb_from_list(lvb);
        let rf = vb_from_list(rvb);
        if !lf && !rf {
            let min = vb_size(lvb).min(vb_size(rvb));
            vb_init(res, false, min);
            for i in 0..min {
                let m = op.apply(&qv(lvb, i), &qv(rvb, i));
                vb_set_mixed(res, i, (&m as *const Mixed).cast());
            }
        } else if lf && rf {
            crate::obj::throw_logic_error(
                crate::error_codes::code::InvalidQuery,
                b"Operations involving two lists are not supported",
            );
        } else if !lf && rf {
            let n = vb_size(rvb);
            vb_init(res, true, n);
            let left_value = qv(lvb, 0);
            for i in 0..vb_size(rvb) {
                let m = op.apply(&left_value, &qv(rvb, i));
                vb_set_mixed(res, i, (&m as *const Mixed).cast());
            }
        } else {
            let n = vb_size(lvb);
            vb_init(res, true, n);
            let right_value = qv(rvb, 0);
            for i in 0..vb_size(lvb) {
                let m = op.apply(&qv(lvb, i), &right_value);
                vb_set_mixed(res, i, (&m as *const Mixed).cast());
            }
        }
    }
    vb_assign(dest, res);
}

/// `"(" + left + " " + oper::description() + " " + right + ")"`, built by
/// appends into the returned string.
pub(crate) unsafe fn operator_description(op: Arith, ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    std_string_from_bytes(ret, b"(");
    let g = StringGuard(ret);
    let l = left(this);
    if !l.is_null() {
        let mut d = LocalString::new();
        s_description(d.ptr(), l, state);
        let gd = StringGuard(d.ptr());
        s_append(ret, crate::query_engine::s_bytes(d.ptr()));
        drop(gd);
    }
    let mut mid = [0u8; 3];
    mid[0] = b' ';
    mid[1] = op.description()[0];
    mid[2] = b' ';
    s_append(ret, &mid);
    let r = right(this);
    if !r.is_null() {
        let mut d = LocalString::new();
        s_description(d.ptr(), r, state);
        let gd = StringGuard(d.ptr());
        s_append(ret, crate::query_engine::s_bytes(d.ptr()));
        drop(gd);
    }
    s_append(ret, b")");
    core::mem::forget(g);
    ret
}

/// `make_subexpr<Operator>(*this)`: both operands cloned.
pub(crate) unsafe fn operator_clone(ret: *mut *mut u8, this: *const u8, vp: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(OPR_SIZE);
    let p = g.p;
    let l = s_clone(left(this));
    struct Del(*mut u8);
    impl Drop for Del {
        fn drop(&mut self) {
            unsafe { s_delete(self.0) }
        }
    }
    let gl = Del(l);
    let r = s_clone(right(this));
    core::mem::forget(gl);
    wr::<*const u8>(p, 0, vp);
    wr::<*mut u8>(p, OPR_LEFT, l);
    wr::<*mut u8>(p, OPR_RIGHT, r);
    wr::<u8>(p, OPR_LEFT_CONST, rd(this, OPR_LEFT_CONST));
    wr::<u8>(p, OPR_RIGHT_CONST, rd(this, OPR_RIGHT_CONST));
    wr::<Mixed>(p, OPR_CONST, rd(this, OPR_CONST));
    *ret = g.release();
    ret
}
/// `~Operator()`: `m_right`, then `m_left`.
pub(crate) unsafe fn operator_d1(this: *mut u8, vp: *const u8) {
    wr::<*const u8>(this, 0, vp);
    s_delete(right(this));
    s_delete(left(this));
}
pub(crate) unsafe fn operator_d0(this: *mut u8, vp: *const u8) {
    operator_d1(this, vp);
    operator_delete(this, OPR_SIZE);
}

// ---------------------------------------------------------------------------
// SizeOperator<T>, TypeOfValueOperator<Mixed>
// ---------------------------------------------------------------------------

/// Both hold only `std::unique_ptr<Subexpr> m_expr` after the vptr.
const UN_EXPR: usize = 8;
const UN_SIZE: usize = 0x10;

#[inline]
unsafe fn expr(this: *const u8) -> *mut u8 {
    rd(this, UN_EXPR)
}

/// What `SizeOperator<T>::evaluate` does with each value.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SizeOf {
    /// StringData and BinaryData: `!elem ? null : elem.size()`.
    Data,
    Mixed,
}

pub(crate) unsafe fn unary_set_base_table(this: *mut u8, t: TableRef) {
    s_set_base_table(expr(this), t)
}
pub(crate) unsafe fn unary_set_cluster(this: *mut u8, c: *const u8) {
    s_set_cluster(expr(this), c)
}
pub(crate) unsafe fn unary_get_base_table(this: *const u8) -> TableRef {
    s_get_base_table(expr(this))
}
pub(crate) unsafe fn unary_get_comparison_type(this: *const u8) -> u16 {
    s_get_comparison_type(expr(this))
}
/// `new X(*this)`: the copy clones the operand.
pub(crate) unsafe fn unary_clone(ret: *mut *mut u8, this: *const u8, vp: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(UN_SIZE);
    let p = g.p;
    let e = s_clone(expr(this));
    wr::<*const u8>(p, 0, vp);
    wr::<*mut u8>(p, UN_EXPR, e);
    *ret = g.release();
    ret
}
pub(crate) unsafe fn unary_d1(this: *mut u8, vp: *const u8) {
    wr::<*const u8>(this, 0, vp);
    s_delete(expr(this));
}
pub(crate) unsafe fn unary_d0(this: *mut u8, vp: *const u8) {
    unary_d1(this, vp);
    operator_delete(this, UN_SIZE);
}
/// `m_expr->description(state) + "." + suffix`, or `suffix`.
pub(crate) unsafe fn unary_description(ret: *mut u8, this: *const u8, state: *mut u8, suffix: &[u8]) -> *mut u8 {
    let e = expr(this);
    if !e.is_null() {
        let mut s = LocalString::new();
        s_description(s.ptr(), e, state);
        append_and_move(ret, &mut s, &[VALUE_SEPARATOR, suffix]);
    } else {
        std_string_from_bytes(ret, suffix);
    }
    ret
}

const MT_NULL: u32 = 0;
const MT_STRING: u32 = 3;
const MT_BINARY: u32 = 5;
const MT_TYPE_OF_VALUE: u32 = 19;
const MT_LIST: u32 = L::DataType_List as u32 + 1;
const MT_DICTIONARY: u32 = L::DataType_Dictionary as u32 + 1;

/// `DummyParent parent(m_expr->get_base_table().cast_away_const(), ref)`
/// and the size of the nested `Lst<Mixed>` (`list`) or `Dictionary`.
unsafe fn nested_size(e: *const u8, r: usize, list: bool) -> usize {
    let t = s_get_base_table(e);
    let mut parent = crate::dictionary::json::DummyParent::new(crate::dictionary::TableRef { table: t.ptr, version: t.ver }, r);
    if list {
        let mut l = [0u64; crate::dictionary::nested::LST_SIZE / 8];
        let lp = l.as_mut_ptr().cast::<u8>();
        crate::dictionary::nested::lst_ctor_parent(lp, parent.ptr(), 0);
        struct Lg(*mut u8);
        impl Drop for Lg {
            fn drop(&mut self) {
                unsafe { crate::dictionary::nested::lst_mixed_d1(self.0) }
            }
        }
        let g = Lg(lp);
        let n = crate::lst::mixed::size(lp);
        drop(g);
        drop(parent);
        n
    } else {
        let mut d = [0u64; crate::dictionary::SIZE / 8];
        let dp = d.as_mut_ptr().cast::<u8>();
        crate::dictionary::nested::ctor_parent(dp, parent.ptr(), 0);
        struct Dg(*mut u8);
        impl Drop for Dg {
            fn drop(&mut self) {
                unsafe { dictionary_d1(self.0) }
            }
        }
        let g = Dg(dp);
        let n = dictionary_size(dp);
        drop(g);
        drop(parent);
        n
    }
}

/// `void SizeOperator<T>::evaluate(Subexpr::Index&, ValueBase&)`
pub(crate) unsafe fn size_evaluate(kind: SizeOf, this: *mut u8, index: *mut u8, dest: *mut u8) {
    let mut v = LocalVb::new();
    let vb = v.init();
    let e = expr(this);
    s_evaluate(e, index, vb);
    let sz = vb_size(vb);
    vb_init(dest, vb_from_list(vb), sz);
    for i in 0..sz {
        let elem = qv(vb, i);
        match kind {
            SizeOf::Data => {
                // get<StringData>() / get<BinaryData>() is null for a null value.
                if elem.m_type == MT_NULL || elem.w[0] == 0 {
                    vb_set_null(dest, i);
                } else {
                    vb_set_int(dest, i, elem.w[1] as i64);
                }
            }
            SizeOf::Mixed => {
                if elem.m_type == MT_NULL {
                    vb_set_null(dest, i);
                } else if elem.m_type == MT_STRING || elem.m_type == MT_BINARY {
                    vb_set_int(dest, i, elem.w[1] as i64);
                } else if elem.m_type == MT_LIST {
                    vb_set_int(dest, i, nested_size(e, elem.w[0] as usize, true) as i64);
                } else if elem.m_type == MT_DICTIONARY {
                    vb_set_int(dest, i, nested_size(e, elem.w[0] as usize, false) as i64);
                }
            }
        }
    }
}

/// `void TypeOfValueOperator<Mixed>::evaluate(Subexpr::Index&, ValueBase&)`
pub(crate) unsafe fn type_of_value_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    let mut v = LocalVb::new();
    let vb = v.init();
    s_evaluate(expr(this), index, vb);
    let sz = vb_size(vb);
    vb_init(dest, vb_from_list(vb), sz);
    for i in 0..sz {
        let elem = qv(vb, i);
        let mut t = crate::query_value::TypeOfValue { m_attributes: 0 };
        crate::query_value::ctor_mixed_c1(&mut t, (&elem as *const Mixed).cast());
        let p = vb_at(dest, i);
        wr::<u32>(p, 0, MT_TYPE_OF_VALUE);
        wr::<i64>(p, 8, t.m_attributes);
    }
}

// ---------------------------------------------------------------------------
// Inline destructors
// ---------------------------------------------------------------------------

/// `Value<T>`'s `ValueBase` starts after the vptr.
const VAL_VB: usize = 8;

pub(crate) unsafe fn true_expression_d0(this: *mut u8) {
    operator_delete(this, 8);
}

const BLC_LM: usize = 0x10;
const BLC_SIZE: usize = 0xe0;
pub(crate) unsafe fn backlink_count_d1(this: *mut u8, vp: *const u8) {
    wr::<*const u8>(this, 0, vp);
    link_map_destroy(this.add(BLC_LM));
}
pub(crate) unsafe fn backlink_count_d0(this: *mut u8, vp: *const u8) {
    backlink_count_d1(this, vp);
    operator_delete(this, BLC_SIZE);
}

/// `ConstantStringValue`: `std::optional<std::string> m_string` after the
/// `Value<StringData>`.
const CSV_STRING: usize = 0xe8;
const CSV_ENGAGED: usize = 0x108;
const CSV_SIZE: usize = 0x110;
pub(crate) unsafe fn constant_string_d1(this: *mut u8, vp: *const u8) {
    wr::<*const u8>(this, 0, vp);
    if rd::<u8>(this, CSV_ENGAGED) != 0 {
        wr::<u8>(this, CSV_ENGAGED, 0);
        std_string_dispose(this.add(CSV_STRING));
    }
    vb_dealloc(this.add(VAL_VB));
}
pub(crate) unsafe fn constant_string_d0(this: *mut u8, vp: *const u8) {
    constant_string_d1(this, vp);
    operator_delete(this, CSV_SIZE);
}

/// `ConstantBinaryValue`: `OwnedBinaryData m_buffer` (`unique_ptr<char[]>`).
const CBV_BUF: usize = 0xe8;
const CBV_SIZE: usize = 0xf8;
pub(crate) unsafe fn constant_binary_d1(this: *mut u8, vp: *const u8) {
    wr::<*const u8>(this, 0, vp);
    let b: *mut u8 = rd(this, CBV_BUF);
    if !b.is_null() {
        operator_delete_array(b);
    }
    vb_dealloc(this.add(VAL_VB));
}
pub(crate) unsafe fn constant_binary_d0(this: *mut u8, vp: *const u8) {
    constant_binary_d1(this, vp);
    operator_delete(this, CBV_SIZE);
}

/// `ConstantMixedList`: `std::vector<std::string> m_buffer`.
const CML_BUF: usize = 0xe8;
const CML_SIZE: usize = 0x100;
pub(crate) unsafe fn constant_mixed_list_d1(this: *mut u8, vp: *const u8) {
    wr::<*const u8>(this, 0, vp);
    let v = &mut *(this.add(CML_BUF) as *mut CxxVec<32>);
    let mut p = v.begin;
    while p != v.end {
        std_string_dispose(p);
        p = p.add(32);
    }
    v.free_storage();
    vb_dealloc(this.add(VAL_VB));
}
pub(crate) unsafe fn constant_mixed_list_d0(this: *mut u8, vp: *const u8) {
    constant_mixed_list_d1(this, vp);
    operator_delete(this, CML_SIZE);
}

/// `ConstantGeospatialValue`: `Geospatial m_geospatial`.
const CGV_GEO: usize = 0xe8;
const CGV_SIZE: usize = 0x128;
pub(crate) unsafe fn constant_geospatial_d1(this: *mut u8, vp: *const u8) {
    wr::<*const u8>(this, 0, vp);
    crate::geospatial::geospatial_destroy(this.add(CGV_GEO));
    vb_dealloc(this.add(VAL_VB));
}
pub(crate) unsafe fn constant_geospatial_d0(this: *mut u8, vp: *const u8) {
    constant_geospatial_d1(this, vp);
    operator_delete(this, CGV_SIZE);
}

/// `SubQueryCount`: `Query m_query` at 8, the `LinkMap` after it.
const SQC_QUERY: usize = 8;
const SQC_LM: usize = 0x90;
const SQC_SIZE: usize = 0x168;
pub(crate) unsafe fn subquery_count_d1(this: *mut u8, vp: *const u8) {
    wr::<*const u8>(this, 0, vp);
    link_map_destroy(this.add(SQC_LM));
    crate::query::q::query_d1(this.add(SQC_QUERY));
}
pub(crate) unsafe fn subquery_count_d0(this: *mut u8, vp: *const u8) {
    subquery_count_d1(this, vp);
    operator_delete(this, SQC_SIZE);
}

/// `GeoWithinCompare`: the `LinkMap` at 8, `Geospatial m_geo_value` and
/// `GeoRegion m_region` after it.
const GWC_LM: usize = 8;
const GWC_GEO: usize = 0xd8;
const GWC_REGION: usize = 0x118;
const GWC_SIZE: usize = 0x140;
pub(crate) unsafe fn geo_within_compare_d1(this: *mut u8, vp: *const u8) {
    wr::<*const u8>(this, 0, vp);
    crate::geospatial::geo_region_d1(this.add(GWC_REGION));
    crate::geospatial::geospatial_destroy(this.add(GWC_GEO));
    link_map_destroy(this.add(GWC_LM));
}
pub(crate) unsafe fn geo_within_compare_d0(this: *mut u8, vp: *const u8) {
    geo_within_compare_d1(this, vp);
    operator_delete(this, GWC_SIZE);
}

const _: () = assert!(L::Geospatial_SIZE == 64 && CGV_GEO + 64 == CGV_SIZE && GWC_GEO + 64 == GWC_REGION);
