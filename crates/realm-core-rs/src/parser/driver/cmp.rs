//! The comparison nodes: `ParserDriver::cmp`, `verify_conditions`,
//! `OperationNode`, `EqualityNode`, `RelationalNode`, `StringOpsNode` and
//! `BetweenNode`.


use crate::table::Table;
use super::logical::*;
use super::nodes::*;
use super::*;
use crate::abi::decimal::Decimal128;
use crate::array_string_short::StringData;
use crate::array_timestamp::Timestamp;
use crate::parser::qe::compare::{compare_base_c1, C_SIZE};
use crate::parser::qe::ops::{operator_construct, OPR_SIZE};
use crate::parser::qe::sub::*;
use crate::query::q;
use crate::query::q_build as b;
use crate::query_expression::{vb_at, vb_default, vb_init, vb_set_mixed, vb_set_obj_key, vb_size, NewGuard, VAL_BASE, VAL_CMP, VAL_SIZE};

extern "C" {
    #[link_name = "_ZTIN5realm7SubexprE"]
    pub(crate) static TI_SUBEXPR: u8;
    #[link_name = "_ZTIN5realm15ObjPropertyBaseE"]
    static TI_OBJ_PROPERTY_BASE: u8;
    #[link_name = "_ZTIN5realm14ColumnListBaseE"]
    pub(crate) static TI_COLUMN_LIST_BASE: u8;
    #[link_name = "_ZTIN5realm5ValueINS_11TypeOfValueEEE"]
    pub(crate) static TI_VALUE_TYPE_OF_VALUE: u8;
    #[link_name = "_ZTIN5realm7ColumnsINS_4LinkEEE"]
    pub(crate) static TI_COLUMNS_LINK: u8;
    #[link_name = "_ZTIN5realm9ValueBaseE"]
    pub(crate) static TI_VALUE_BASE: u8;
    #[link_name = "_ZTIN5realm17ConstantMixedListE"]
    static TI_CONSTANT_MIXED_LIST: u8;
    #[link_name = "_ZTIN5realm7ColumnsINS_10StringDataEEE"]
    static TI_COLUMNS_STRING: u8;
    #[link_name = "_ZTIN5realm12query_parser9ValueNodeE"]
    pub(crate) static TI_VALUE_NODE: u8;
    #[link_name = "_ZTIN5realm12query_parser12PropertyNodeE"]
    pub(crate) static TI_PROPERTY_NODE: u8;

    #[link_name = "_ZTVN5realm5ValueINS_5MixedEEE"]
    static VT_VALUE_MIXED: [*const u8; 0];
    #[link_name = "_ZTVN5realm5ValueINS_6ObjKeyEEE"]
    static VT_VALUE_OBJ_KEY: [*const u8; 0];
    #[link_name = "_ZTVN5realm12query_parser14RelationalNodeE"]
    static VT_RELATIONAL_NODE: [*const u8; 0];

    #[link_name = "_ZTVN5realm8OperatorINS_4PlusEEE"]
    static VT_OP_PLUS: [*const u8; 0];
    #[link_name = "_ZTVN5realm8OperatorINS_5MinusEEE"]
    static VT_OP_MINUS: [*const u8; 0];
    #[link_name = "_ZTVN5realm8OperatorINS_3MulEEE"]
    static VT_OP_MUL: [*const u8; 0];
    #[link_name = "_ZTVN5realm8OperatorINS_3DivEEE"]
    static VT_OP_DIV: [*const u8; 0];

    #[link_name = "_ZTVN5realm7CompareINS_5EqualEEE"]
    static VT_EQUAL: [*const u8; 0];
    #[link_name = "_ZTVN5realm7CompareINS_8NotEqualEEE"]
    static VT_NOT_EQUAL: [*const u8; 0];
    #[link_name = "_ZTVN5realm7CompareINS_8EqualInsEEE"]
    static VT_EQUAL_INS: [*const u8; 0];
    #[link_name = "_ZTVN5realm7CompareINS_11NotEqualInsEEE"]
    static VT_NOT_EQUAL_INS: [*const u8; 0];
    #[link_name = "_ZTVN5realm7CompareINS_7GreaterEEE"]
    static VT_GREATER: [*const u8; 0];
    #[link_name = "_ZTVN5realm7CompareINS_4LessEEE"]
    static VT_LESS: [*const u8; 0];
    #[link_name = "_ZTVN5realm7CompareINS_12GreaterEqualEEE"]
    static VT_GREATER_EQUAL: [*const u8; 0];
    #[link_name = "_ZTVN5realm7CompareINS_9LessEqualEEE"]
    static VT_LESS_EQUAL: [*const u8; 0];
    #[link_name = "_ZTVN5realm7CompareINS_10BeginsWithEEE"]
    static VT_BEGINS_WITH: [*const u8; 0];
    #[link_name = "_ZTVN5realm7CompareINS_8EndsWithEEE"]
    static VT_ENDS_WITH: [*const u8; 0];
    #[link_name = "_ZTVN5realm7CompareINS_8ContainsEEE"]
    static VT_CONTAINS: [*const u8; 0];
    #[link_name = "_ZTVN5realm7CompareINS_4LikeEEE"]
    static VT_LIKE: [*const u8; 0];
    #[link_name = "_ZTVN5realm7CompareINS_13BeginsWithInsEEE"]
    static VT_BEGINS_WITH_INS: [*const u8; 0];
    #[link_name = "_ZTVN5realm7CompareINS_11EndsWithInsEEE"]
    static VT_ENDS_WITH_INS: [*const u8; 0];
    #[link_name = "_ZTVN5realm7CompareINS_11ContainsInsEEE"]
    static VT_CONTAINS_INS: [*const u8; 0];
    #[link_name = "_ZTVN5realm7CompareINS_7LikeInsEEE"]
    static VT_LIKE_INS: [*const u8; 0];
}

// --- data types --------------------------------------------------------------

pub(crate) const T_INT: i32 = 0;
pub(crate) const T_BOOL: i32 = 1;
pub(crate) const T_STRING: i32 = 2;
pub(crate) const T_BINARY: i32 = 4;
pub(crate) const T_MIXED: i32 = 6;
pub(crate) const T_TIMESTAMP: i32 = 8;
pub(crate) const T_FLOAT: i32 = 9;
pub(crate) const T_DOUBLE: i32 = 10;
pub(crate) const T_DECIMAL: i32 = 11;
pub(crate) const T_LINK: i32 = 12;
pub(crate) const T_OBJECT_ID: i32 = 15;
pub(crate) const T_TYPED_LINK: i32 = 16;
pub(crate) const T_UUID: i32 = 17;
pub(crate) const T_TYPE_OF_VALUE: i32 = 18;

/// `DataType::is_valid()`
pub(crate) fn type_is_valid(t: i32) -> bool {
    matches!(t, 0 | 1 | 2 | 4 | 6 | 8 | 9 | 10 | 11 | 12 | 15 | 16 | 17)
}
/// `Mixed::is_numeric(t)`
pub(crate) fn type_is_numeric(t: i32) -> bool {
    matches!(t, T_INT | T_FLOAT | T_DOUBLE | T_DECIMAL | T_MIXED)
}
fn types_comparable(l: i32, r: i32) -> bool {
    crate::mixed::data_types_are_comparable(l, r)
}

/// `ExpressionComparisonType` of an `optional` returned in `ax` (value in
/// the low byte, engaged flag in the high byte), `value_or(Any)`.
pub(crate) fn ect_or_any(v: u16) -> u8 {
    if (v >> 8) as u8 & 1 != 0 { v as u8 } else { 0 }
}
pub(crate) const ECT_ALL: u8 = 1;

// --- Mixed accessors ---------------------------------------------------------

#[inline]
pub(crate) fn m_is_null(m: &Mixed) -> bool {
    m.m_type == 0
}
/// `get<T>()`: the payload at offset 8.
///
/// # Safety
///
/// The `Mixed` holds a `T` payload at offset 8 (its type tag says so).
#[inline]
pub(crate) unsafe fn m_val<T: Copy>(m: &Mixed) -> T {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd::<T>((m as *const Mixed).cast(), 8)
    }
}
#[inline]
pub(crate) fn m_type(m: &Mixed) -> i32 {
    m.m_type as i32 - 1
}

// --- ObjPropertyBase ---------------------------------------------------------

/// `dynamic_cast<const ObjPropertyBase*>(e)`
///
/// # Safety
///
/// `e` points to a live `Subexpr`.
pub(crate) unsafe fn obj_prop(e: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        dyn_cast_hint(e, &raw const TI_SUBEXPR, &raw const TI_OBJ_PROPERTY_BASE, -2)
    }
}
/// `links_exist()`: the link map's column keys are not empty.
///
/// # Safety
///
/// `p` points to a live `ObjPropertyBase`.
pub(crate) unsafe fn opb_links_exist(p: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd::<usize>(p, 8) != rd::<usize>(p, 0x10)
    }
}
/// # Safety
///
/// `p` points to a live `ObjPropertyBase`.
pub(crate) unsafe fn opb_column_key(p: *const u8) -> i64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(p, 0xd8)
    }
}
/// `virtual bool has_path() const noexcept` (slot 0 of the base's vtable).
///
/// # Safety
///
/// `p` points to a live `ObjPropertyBase`.
pub(crate) unsafe fn opb_has_path(p: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*const u8) -> bool>(p, 0)(p)
    }
}

// --- Columns<Link> -----------------------------------------------------------

const CL_LINK_MAP: usize = 8;

/// # Safety
///
/// `e` points to a live `Subexpr`.
unsafe fn columns_link(e: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        dyn_cast_hint(e, &raw const TI_SUBEXPR, &raw const TI_COLUMNS_LINK, 0)
    }
}

// --- building results --------------------------------------------------------

use super::cols::vt16;

/// `Query(std::unique_ptr<Expression>(new Compare<Cond>(std::move(left),
/// std::move(right))))` into `ret`.
///
/// # Safety
///
/// `ret` is storage for a `Query`, `vt` is a `Compare<Cond>` vtable and both
/// operands hold live `Subexpr`s.
pub(crate) unsafe fn compare_query(ret: *mut u8, vt: *const [*const u8; 0], left: &mut UPtr, right: &mut UPtr) -> *mut u8 {
    // SAFETY: the caller's contract; the new expression is guarded until the query owns it.
    unsafe {
        let g = NewGuard::new(C_SIZE);
        compare_base_c1(g.p, left.slot(), right.slot());
        wr(g.p, 0, vt16(vt));
        let mut e = UPtr::new(g.release());
        q::query_c1_expr(ret, e.slot());
        drop(e);
        ret
    }
}

/// `new Value<Mixed>(m)`
///
/// # Safety
///
/// A string or binary `m` refers to bytes that outlive the new value.
pub(crate) unsafe fn new_value_mixed(m: &Mixed) -> *mut u8 {
    // SAFETY: the guarded allocation is `VAL_SIZE` bytes and is filled before it is released.
    unsafe {
        let g = NewGuard::new(VAL_SIZE);
        wr(g.p, 0, vt16(&raw const VT_VALUE_MIXED));
        vb_default(g.p.add(VAL_BASE));
        vb_set_mixed(g.p.add(VAL_BASE), 0, (m as *const Mixed).cast());
        wr::<u16>(g.p, VAL_CMP, 0);
        g.release()
    }
}

/// `new Value<ObjKey>()`
fn new_value_obj_key() -> *mut u8 {
    // SAFETY: the guarded allocation is `VAL_SIZE` bytes, the size of a
    // `Value<ObjKey>`, and is filled before it is released.
    unsafe {
        let g = NewGuard::new(VAL_SIZE);
        wr(g.p, 0, vt16(&raw const VT_VALUE_OBJ_KEY));
        vb_default(g.p.add(VAL_BASE));
        wr::<u16>(g.p, VAL_CMP, 0);
        g.release()
    }
}

/// `Query()` into `ret`.
///
/// # Safety
///
/// `ret` is storage for a `Query`.
unsafe fn empty_query(ret: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        q::query_c1(ret);
        ret
    }
}

/// Local `std::string`s holding subexpression descriptions.
struct Descs<const N: usize> {
    s: [LocalString; N],
    n: usize,
}
impl<const N: usize> Drop for Descs<N> {
    fn drop(&mut self) {
        for i in 0..self.n {
            // SAFETY: the first `n` strings are built.
            unsafe { std_string_dispose(self.s[i].ptr()) }
        }
    }
}

/// `throw E(util::format(fmt, ..., e->description(state)...))`: the
/// exception is allocated first, then the descriptions are built left to
/// right, then `values` makes the format arguments from them.
///
/// # Safety
///
/// Each of `exprs` points to a live `Subexpr` and `state` to a live
/// `SerialisationState`.
pub(crate) unsafe fn throw_descs<const N: usize, const M: usize>(
    kind: QErr,
    fmt: &core::ffi::CStr,
    exprs: [*const u8; N],
    state: *mut u8,
    values: impl FnOnce([*const u8; N]) -> [Printable; M],
) -> ! {
    // SAFETY: the caller's contract; the descriptions are guarded until the throw.
    unsafe {
        let pe = PendingException::new(L::Exception_SIZE);
        let mut ds: Descs<N> = Descs { s: core::array::from_fn(|_| LocalString::new()), n: 0 };
        let mut ptrs = [core::ptr::null::<u8>(); N];
        for i in 0..N {
            s_description(ds.s[i].ptr(), exprs[i], state);
            ds.n = i + 1;
            ptrs[i] = ds.s[i].ptr();
        }
        let vals = values(ptrs);
        let mut msg = LocalString::new();
        format_into(msg.ptr(), fmt, &vals);
        let g = StringGuard(msg.ptr());
        let bytes = s_bytes(msg.ptr());
        throw_with_guard(pe, kind, bytes, g)
    }
}

/// `Printable(StringData)`.
///
/// # Safety
///
/// `s` is null or refers to `size` bytes that are live until the
/// `Printable` is used.
unsafe fn p_sd(s: StringData) -> Printable {
    if s.data.is_null() {
        p_sv(b"")
    } else {
        // SAFETY: the caller's contract.
        p_sv(unsafe { core::slice::from_raw_parts(s.data, s.size) })
    }
}

// --- verify_conditions / cmp -------------------------------------------------

/// `static void verify_conditions(Subexpr* left, Subexpr* right, SerialisationState& state)`
///
/// # Safety
///
/// `left` and `right` point to live `Subexpr`s and `state` to a live
/// `SerialisationState`.
unsafe fn verify_conditions(left: *mut u8, right: *mut u8, state: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let clb = &raw const TI_COLUMN_LIST_BASE;
        let sub = &raw const TI_SUBEXPR;
        if !dyn_cast_hint(left, sub, clb, -2).is_null() && !dyn_cast_hint(right, sub, clb, -2).is_null() {
            throw_descs(
                QErr::Query,
                c"Ordered comparison between two primitive lists is not implemented yet ('%1' and '%2')",
                [left, right],
                state,
                |d| [p_str(d[0]), p_str(d[1])],
            );
        }
        let tov = &raw const TI_VALUE_TYPE_OF_VALUE;
        if !dyn_cast_hint(left, sub, tov, 0).is_null() && !dyn_cast_hint(right, sub, tov, 0).is_null() {
            throw_descs(
                QErr::Query,
                c"Comparison between two constants is not supported ('%1' and '%2')",
                [left, right],
                state,
                |d| [p_str(d[0]), p_str(d[1])],
            );
        }
        if !columns_link(left).is_null()
            && s_has_multiple_values(left)
            && s_has_single_value(right)
            && m_is_null(&s_get_mixed(right))
        {
            throw_descs(QErr::Query, c"Cannot compare linklist ('%1') with NULL", [left], state, |d| [p_str(d[0])]);
        }
    }
}

/// `ParserDriver::cmp(values)`: the visited operands, the constant one
/// visited second with the other's type as its hint.
///
/// # Safety
///
/// `drv` points to a live `ParserDriver` and `values` to a vector of two live
/// `ExpressionNode`s.
pub(crate) unsafe fn cmp_pair(drv: *mut u8, values: *const CxxVec<8>) -> (UPtr, UPtr) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut left = UPtr::null();
        let mut right = UPtr::null();
        let v0: *mut u8 = rd((*values).begin, 0);
        let v1: *mut u8 = rd((*values).begin, 8);
        let left_is_constant = is_constant(v0);
        let right_is_constant = is_constant(v1);
        if left_is_constant && right_is_constant {
            throw_lit(QErr::Query, b"Cannot compare two constants");
        }
        if right_is_constant {
            expr_visit(left.slot(), v0, drv, T_INT);
            let t = s_get_type(left.0);
            expr_visit(right.slot(), v1, drv, t);
            verify_conditions(left.0, right.0, drv.add(D_STATE));
        } else {
            expr_visit(right.slot(), v1, drv, T_INT);
            if left_is_constant {
                let t = s_get_type(right.0);
                expr_visit(left.slot(), v0, drv, t);
            } else {
                expr_visit(left.slot(), v0, drv, T_INT);
            }
            verify_conditions(right.0, left.0, drv.add(D_STATE));
        }
        (left, right)
    }
}

/// # Safety
///
/// `ret` is writable; `this` and `values` as for [`cmp_pair`].
#[export_name = "_ZN5realm12query_parser12ParserDriver3cmpERKSt6vectorIPNS0_14ExpressionNodeESaIS4_EE"]
pub unsafe extern "C-unwind" fn parser_driver_cmp(ret: *mut [*mut u8; 2], this: *mut u8, values: *const CxxVec<8>) -> *mut [*mut u8; 2] {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let (mut left, mut right) = cmp_pair(this, values);
        (*ret)[0] = left.take();
        (*ret)[1] = right.take();
        ret
    }
}

/// `static void verify_only_string_types(DataType type, std::string_view op_string)`
fn verify_only_string_types(t: i32, op: &[u8]) {
    if t != T_STRING && t != T_BINARY && t != T_MIXED {
        // SAFETY: `op` and the static type name outlive the message.
        unsafe {
            throw_fmt(
                QErr::Query,
                c"Unsupported comparison operator '%1' against type '%2', right side must be a string or binary type",
                || [p_sv(op), p_cstr(type_name(t))],
            )
        };
    }
}

// --- OperationNode -------------------------------------------------------------

/// `std::unique_ptr<Subexpr> OperationNode::visit(ParserDriver*, DataType)`
///
/// # Safety
///
/// `ret` is writable, `this` points to a live `OperationNode` and `drv` to a
/// live `ParserDriver`.
#[export_name = "_ZN5realm12query_parser13OperationNode5visitEPNS0_12ParserDriverENS_8DataTypeE"]
pub unsafe extern "C-unwind" fn operation_node_visit(ret: *mut *mut u8, this: *mut u8, drv: *mut u8, t: i32) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut left = UPtr::null();
        let mut right = UPtr::null();
        let ml: *mut u8 = rd(this, OP_LEFT);
        let mr: *mut u8 = rd(this, OP_RIGHT);
        let op: u8 = rd(this, OP_OP);

        let left_is_constant = is_constant(ml);
        let right_is_constant = is_constant(mr);
        let produces_multiple_values = is_list(ml) || is_list(mr);

        if left_is_constant && right_is_constant && !produces_multiple_values {
            expr_visit(right.slot(), mr, drv, t);
            expr_visit(left.slot(), ml, drv, t);
            let v_left = s_get_mixed(left.0);
            let v_right = s_get_mixed(right.0);
            let mut result = crate::obj::mixed_null();
            match op {
                b'+' => {
                    crate::mixed::add(&mut result, &v_left, &v_right);
                }
                b'-' => {
                    crate::mixed::sub(&mut result, &v_left, &v_right);
                }
                b'*' => {
                    crate::mixed::mul(&mut result, &v_left, &v_right);
                }
                b'/' => {
                    crate::mixed::div(&mut result, &v_left, &v_right);
                }
                _ => {}
            }
            *ret = new_value_mixed(&result);
            return ret;
        }

        if right_is_constant {
            // Take left first - it cannot be a constant
            expr_visit(left.slot(), ml, drv, T_INT);
            let lt = s_get_type(left.0);
            expr_visit(right.slot(), mr, drv, lt);
        } else {
            expr_visit(right.slot(), mr, drv, T_INT);
            if left_is_constant {
                let rt = s_get_type(right.0);
                expr_visit(left.slot(), ml, drv, rt);
            } else {
                expr_visit(left.slot(), ml, drv, T_INT);
            }
        }
        let lt = s_get_type(left.0);
        let rt = s_get_type(right.0);
        if !(type_is_numeric(lt) && type_is_numeric(rt)) {
            let mut _state = crate::parser::qe::sca::StateGuard([0; L::SerialisationState_SIZE / 8]);
            let sp = _state.0.as_mut_ptr().cast::<u8>();
            let mut ops = LocalString::new();
            std_string_from_bytes(ops.ptr(), core::slice::from_ref(&op));
            let _og = StringGuard(ops.ptr());
            let opp = ops.ptr();
            throw_descs(
                QErr::Arg,
                c"Cannot perform '%1' operation on '%2' and '%3'",
                [left.0, right.0],
                sp,
                |d| [p_str(opp), p_str(d[0]), p_str(d[1])],
            );
        }

        let vt: *const [*const u8; 0] = match op {
            b'+' => &raw const VT_OP_PLUS,
            b'-' => &raw const VT_OP_MINUS,
            b'*' => &raw const VT_OP_MUL,
            b'/' => &raw const VT_OP_DIV,
            _ => {
                *ret = core::ptr::null_mut();
                return ret;
            }
        };
        let g = NewGuard::new(OPR_SIZE);
        operator_construct(g.p, vt16(vt), left.take(), right.take());
        *ret = g.release();
        ret
    }
}

// --- EqualityNode --------------------------------------------------------------

/// `print_pretty_objlink(const ObjLink&, const Group*)`
///
/// # Safety
///
/// `ret` is storage for a `std::string` and `g` points to a live `Group`.
pub(crate) unsafe fn print_pretty_objlink(ret: *mut u8, link: crate::obj::ObjLink, g: *mut u8) {
    // SAFETY: the caller's contract; a throw inside the lookup is caught, as the C++ `catch (...)` does.
    unsafe {
        if !link.truthy() {
            std_string_from_bytes(ret, b"NULL");
            return;
        }
        let mut done = false;
        let caught = crate::cxx::try_catch_all(|| {
            let table = crate::transaction::group_get_table(g, link.table);
            if !crate::table_ref::const_table_ref_bool((&raw const table).cast()) {
                std_string_from_bytes(ret, b"link to an invalid table");
                done = true;
                return;
            }
            let t = crate::query_expression::const_table_ref_arrow((&raw const table).cast());
            let mut obj = [0u64; L::Obj_SIZE / 8];
            crate::cluster::cluster_tree_get(obj.as_mut_ptr().cast(), t.add(L::Table_m_clusters), link.key);
            let mut pk = crate::obj::mixed_null();
            crate::obj::get_primary_key(&mut pk, obj.as_ptr().cast());
            let mut pv = LocalString::new();
            crate::query::node::print_value_mixed(pv.ptr(), &pk);
            let pg = StringGuard(pv.ptr());
            let t = crate::query_expression::const_table_ref_arrow((&raw const table).cast());
            let name = crate::table::objects::get_class_name(Table::from_ptr(t));
            format_into(ret, c"'%1' with primary key '%2'", &[p_sd(name), p_str(pv.ptr())]);
            done = true;
            drop(pg);
        });
        if caught || !done {
            std_string_from_bytes(ret, b"invalid link");
        }
    }
}

/// The `handle_typed_links` lambda: every `TypedLink` (or `Link`) value of
/// `expr` becomes an `ObjKey` into the link column's target table.
///
/// # Safety
///
/// `drv` points to a live `ParserDriver`; `list` and `expr` hold live
/// `Subexpr`s.
unsafe fn handle_typed_links(drv: *mut u8, list: &mut UPtr, expr: &mut UPtr, t: &mut i32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let link_column = columns_link(list.0);
        if link_column.is_null() {
            return;
        }
        let lm = link_column.add(CL_LINK_MAP);
        let value = dyn_cast_hint(expr.0, &raw const TI_SUBEXPR, &raw const TI_VALUE_BASE, -2);
        let target = crate::query_expression::link_map::lm_target_table(lm);
        let left_dest_table_key: u32 = rd(crate::query_expression::const_table_ref_arrow((&raw const target).cast()), L::Table_m_key);
        let sz = vb_size(value);
        let mut obj_keys = UPtr::new(new_value_obj_key());
        let multi = s_has_multiple_values(expr.0);
        vb_init(obj_keys.0.add(VAL_BASE), multi, sz);
        let ct = s_get_comparison_type(expr.0);
        wr::<u16>(obj_keys.0, VAL_CMP, ct);
        for i in 0..sz {
            let val = *(vb_at(value, i) as *const Mixed);
            if m_is_null(&val) {
                continue;
            }
            let (right_table_key, right_obj_key): (u32, i64) = if val.m_type as i32 == T_LINK + 1 {
                (left_dest_table_key, m_val::<i64>(&val))
            } else if val.m_type as i32 == T_TYPED_LINK + 1 {
                let l: crate::obj::ObjLink = m_val(&val);
                (l.table, l.key)
            } else {
                let target_type = type_name(m_type(&val));
                let pe = PendingException::new(L::Exception_SIZE);
                let mut d = LocalString::new();
                crate::query_expression::link_map::link_map_description(d.ptr(), lm, drv.add(D_STATE));
                let dg = StringGuard(d.ptr());
                let mut msg = LocalString::new();
                format_into(
                    msg.ptr(),
                    c"Unsupported comparison between '%1' and type '%2'",
                    &[p_str(d.ptr()), p_cstr(target_type)],
                );
                let g = StringGuard(msg.ptr());
                let bytes = s_bytes(msg.ptr());
                drop(dg);
                throw_with_guard(pe, QErr::Query, bytes, g);
            };
            if left_dest_table_key == right_table_key {
                vb_set_obj_key(obj_keys.0.add(VAL_BASE), i, right_obj_key);
            } else {
                let bt = base_table(drv);
                let grp = crate::table::columns::get_parent_group(Table::from_ptr(crate::query_expression::const_table_ref_arrow((&raw const bt).cast())));
                let pe = PendingException::new(L::Exception_SIZE);
                let mut d = LocalString::new();
                crate::query_expression::link_map::link_map_description(d.ptr(), lm, drv.add(D_STATE));
                let dg = StringGuard(d.ptr());
                let target = crate::query_expression::link_map::lm_target_table(lm);
                let name = crate::table::objects::get_class_name(Table::from_ptr(crate::query_expression::const_table_ref_arrow((&raw const target).cast())));
                let mut pp = LocalString::new();
                print_pretty_objlink(
                    pp.ptr(),
                    crate::obj::ObjLink::new(right_obj_key, right_table_key),
                    grp,
                );
                let pg = StringGuard(pp.ptr());
                let mut msg = LocalString::new();
                format_into(
                    msg.ptr(),
                    c"The relationship '%1' which links to type '%2' cannot be compared to an argument of type %3",
                    &[p_str(d.ptr()), p_sd(name), p_str(pp.ptr())],
                );
                let g = StringGuard(msg.ptr());
                let bytes = s_bytes(msg.ptr());
                drop(pg);
                drop(dg);
                throw_with_guard(pe, QErr::Arg, bytes, g);
            }
        }
        // expr = std::move(obj_keys)
        let old = core::mem::replace(&mut expr.0, obj_keys.take());
        if !old.is_null() {
            vdelete(old);
        }
        *t = T_LINK;
    }
}

/// The `std::vector<ObjKey>` of a `links_to` query.
struct KeyVec(CxxVec<8>);
impl Drop for KeyVec {
    fn drop(&mut self) {
        // SAFETY: `ObjKey`s have no destructor; the buffer is owned here.
        unsafe { self.0.free_storage() }
    }
}

/// `Query EqualityNode::visit(ParserDriver* drv)`
///
/// # Safety
///
/// `ret` is storage for the returned `Query`, `this` points to a live `EqualityNode` and
/// `drv` to a live `ParserDriver` with its base table set.
#[export_name = "_ZN5realm12query_parser12EqualityNode5visitEPNS0_12ParserDriverE"]
pub unsafe extern "C-unwind" fn equality_node_visit(ret: *mut u8, this: *mut u8, drv: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let (mut left, mut right) = cmp_pair(drv, this.add(CMP_VALUES).cast());
        let op: u8 = rd(this, CMP_OP);
        let case_sensitive = rd::<u8>(this, CMP_CASE) != 0;

        let mut left_type = s_get_type(left.0);
        let mut right_type = s_get_type(right.0);

        if left_type == T_LINK && s_has_constant_evaluation(right.0) {
            handle_typed_links(drv, &mut left, &mut right, &mut right_type);
        }
        if right_type == T_LINK && s_has_constant_evaluation(left.0) {
            handle_typed_links(drv, &mut right, &mut left, &mut left_type);
        }

        if type_is_valid(left_type) && type_is_valid(right_type) && !types_comparable(left_type, right_type) {
            throw_fmt(QErr::Query, c"Unsupported comparison between type '%1' and type '%2'", || {
                [p_cstr(type_name(left_type)), p_cstr(type_name(right_type))]
            });
        }
        if (left_type == T_TYPE_OF_VALUE || right_type == T_TYPE_OF_VALUE) && left_type != right_type {
            throw_fmt(QErr::Arg, c"Unsupported comparison between @type and raw value: '%1' and '%2'", || {
                [p_cstr(type_name(left_type)), p_cstr(type_name(right_type))]
            });
        }

        if op == OP_IN && !s_has_multiple_values(right.0) {
            throw_descs(
                QErr::Arg,
                c"The keypath following 'IN' must contain a list. Found '%1'",
                [right.0],
                drv.add(D_STATE),
                |d| [p_str(d[0])],
            );
        }

        if op == OP_IN || op == OP_EQUAL {
            let mixed_list = dyn_cast_hint(right.0, &raw const TI_SUBEXPR, &raw const TI_CONSTANT_MIXED_LIST, 0);
            if !mixed_list.is_null()
                && vb_size(mixed_list.add(VAL_BASE)) != 0
                && ect_or_any(s_get_comparison_type(mixed_list)) == 0
            {
                let lhs = obj_prop(left.0);
                if !lhs.is_null() {
                    let ck = opb_column_key(lhs);
                    if ck != L::ColKey_null_value
                        && ck & crate::query_expression::ATTR_COLLECTION == 0
                        && !opb_links_exist(lhs)
                        && crate::query_expression::col_type(ck) != 6
                    {
                        let vb = mixed_list.add(VAL_BASE);
                        let begin = vb_at(vb, 0) as *const Mixed;
                        let end = vb_at(vb, vb_size(vb)) as *const Mixed;
                        return where_then(ret, drv, |qp| b::query_in(qp, ck, begin, end));
                    }
                }
            }
        }

        if left_type == T_LINK && left_type == right_type && s_has_constant_evaluation(right.0) {
            let link_column = columns_link(left.0);
            if !link_column.is_null() {
                let lm = link_column.add(CL_LINK_MAP);
                if crate::query_expression::link_map::lm_nb_hops(lm) == 1
                    && ect_or_any(s_get_comparison_type(left.0)) == 0
                {
                    let vb = right.0.add(VAL_BASE);
                    let n = vb_size(vb);
                    let mut values = KeyVec(CxxVec::new());
                    values.0.assign_from(n, |_| {});
                    for i in 0..n {
                        let val = *(vb_at(vb, i) as *const Mixed);
                        let k: i64 = if m_is_null(&val) { crate::query_expression::NULL_KEY } else { m_val(&val) };
                        wr::<i64>(values.0.begin, i * 8, k);
                    }
                    let col = crate::query_expression::link_map::lm_col(lm, 0);
                    if op == OP_EQUAL {
                        let r = where_then(ret, drv, |qp| b::links_to(qp, col, &values.0));
                        drop(values);
                        return r;
                    } else if op == OP_NOT_EQUAL {
                        let r = where_then(ret, drv, |qp| b::not_links_to(qp, col, &values.0));
                        drop(values);
                        return r;
                    }
                }
            }
        } else if s_has_single_value(right.0) && (left_type == right_type || left_type == T_MIXED) {
            let val = s_get_mixed(right.0);
            let prop = obj_prop(left.0);
            if !prop.is_null() && !opb_links_exist(prop) && !opb_has_path(prop) {
                let col = opb_column_key(prop);
                if m_is_null(&val) {
                    match op {
                        OP_EQUAL | OP_IN => return where_then(ret, drv, |qp| b::equal_null(qp, col)),
                        OP_NOT_EQUAL => return where_then(ret, drv, |qp| b::not_equal_null(qp, col)),
                        _ => {}
                    }
                }
                let cs = case_sensitive as u32;
                let opu = op as u32;
                match s_get_type(left.0) {
                    T_INT => return simple_query_long(ret, drv, opu, col, m_val(&val)),
                    T_BOOL => return simple_query_bool(ret, drv, opu, col, m_val::<u8>(&val) as u32),
                    T_STRING => return simple_query_str_cs(ret, drv, opu, col, m_val(&val), cs),
                    T_BINARY => return simple_query_bin_cs(ret, drv, opu, col, m_val(&val), cs),
                    T_TIMESTAMP => return simple_query_ts(ret, drv, opu, col, m_val(&val)),
                    T_FLOAT => return simple_query_float(ret, drv, opu, col, m_val(&val)),
                    T_DOUBLE => return simple_query_double(ret, drv, opu, col, m_val(&val)),
                    T_DECIMAL => return simple_query_dec(ret, drv, opu, col, m_val(&val)),
                    T_OBJECT_ID => return simple_query_oid(ret, drv, opu, col, m_val(&val)),
                    T_UUID => return simple_query_uuid(ret, drv, opu, col, m_val(&val)),
                    T_MIXED => return simple_query_mixed_cs(ret, drv, opu, col, val, cs),
                    _ => {}
                }
            }
        }
        if case_sensitive {
            match op {
                OP_EQUAL | OP_IN => compare_query(ret, &raw const VT_EQUAL, &mut left, &mut right),
                OP_NOT_EQUAL => compare_query(ret, &raw const VT_NOT_EQUAL, &mut left, &mut right),
                _ => empty_query(ret),
            }
        } else {
            {
                let mut s = LocalString::new();
                let sv = string_for_op(op as u32);
                format_into(
                    s.ptr(),
                    c"%1%2",
                    &[p_sv(core::slice::from_raw_parts(sv.data, sv.len)), p_sv(b"[c]")],
                );
                let g = StringGuard(s.ptr());
                verify_only_string_types(right_type, s_bytes(s.ptr()));
                drop(g);
            }
            match op {
                OP_EQUAL | OP_IN => compare_query(ret, &raw const VT_EQUAL_INS, &mut left, &mut right),
                OP_NOT_EQUAL => compare_query(ret, &raw const VT_NOT_EQUAL_INS, &mut left, &mut right),
                _ => empty_query(ret),
            }
        }
    }
}

// --- RelationalNode ----------------------------------------------------------

/// `Query RelationalNode::visit(ParserDriver* drv)`
///
/// # Safety
///
/// `ret` is storage for the returned `Query`, `this` points to a live `RelationalNode` and
/// `drv` to a live `ParserDriver` with its base table set.
#[export_name = "_ZN5realm12query_parser14RelationalNode5visitEPNS0_12ParserDriverE"]
pub unsafe extern "C-unwind" fn relational_node_visit(ret: *mut u8, this: *mut u8, drv: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let (mut left, mut right) = cmp_pair(drv, this.add(CMP_VALUES).cast());
        let op: u8 = rd(this, CMP_OP);

        let left_type = s_get_type(left.0);
        let right_type = s_get_type(right.0);
        let right_type_is_null = s_has_single_value(right.0) && m_is_null(&s_get_mixed(right.0));
        let left_type_is_null = s_has_single_value(left.0) && m_is_null(&s_get_mixed(left.0));

        if left_type == T_LINK || left_type == T_TYPE_OF_VALUE {
            let sv = string_for_op(op as u32);
            throw_fmt(
                QErr::Query,
                c"Unsupported operator %1 in query. Only equal (==) and not equal (!=) are supported for this type.",
                || [p_sv(core::slice::from_raw_parts(sv.data, sv.len))],
            );
        }

        if !(left_type_is_null || right_type_is_null)
            && (!type_is_valid(left_type) || !type_is_valid(right_type) || !types_comparable(left_type, right_type))
        {
            throw_fmt(QErr::Query, c"Unsupported comparison between type '%1' and type '%2'", || {
                [p_cstr(type_name(left_type)), p_cstr(type_name(right_type))]
            });
        }

        let prop = obj_prop(left.0);
        if !prop.is_null()
            && !opb_links_exist(prop)
            && !opb_has_path(prop)
            && s_has_single_value(right.0)
            && (left_type == right_type || left_type == T_MIXED)
        {
            let col = opb_column_key(prop);
            let opu = op as u32;
            match s_get_type(left.0) {
                T_INT => return simple_query_long(ret, drv, opu, col, m_val(&s_get_mixed(right.0))),
                T_STRING => return simple_query_str(ret, drv, opu, col, m_val(&s_get_mixed(right.0))),
                T_TIMESTAMP => return simple_query_ts(ret, drv, opu, col, m_val(&s_get_mixed(right.0))),
                T_FLOAT => return simple_query_float(ret, drv, opu, col, m_val(&s_get_mixed(right.0))),
                T_DOUBLE => return simple_query_double(ret, drv, opu, col, m_val(&s_get_mixed(right.0))),
                T_DECIMAL => return simple_query_dec(ret, drv, opu, col, m_val::<Decimal128>(&s_get_mixed(right.0))),
                T_OBJECT_ID => return simple_query_oid(ret, drv, opu, col, m_val(&s_get_mixed(right.0))),
                T_UUID => return simple_query_uuid(ret, drv, opu, col, m_val(&s_get_mixed(right.0))),
                T_MIXED => return simple_query_mixed(ret, drv, opu, col, s_get_mixed(right.0)),
                _ => {}
            }
        }
        match op {
            OP_GREATER => compare_query(ret, &raw const VT_GREATER, &mut left, &mut right),
            OP_LESS => compare_query(ret, &raw const VT_LESS, &mut left, &mut right),
            OP_GREATER_EQUAL => compare_query(ret, &raw const VT_GREATER_EQUAL, &mut left, &mut right),
            OP_LESS_EQUAL => compare_query(ret, &raw const VT_LESS_EQUAL, &mut left, &mut right),
            _ => empty_query(ret),
        }
    }
}

// --- StringOpsNode -----------------------------------------------------------

/// `Query StringOpsNode::visit(ParserDriver* drv)`
///
/// # Safety
///
/// `ret` is storage for the returned `Query`, `this` points to a live `StringOpsNode` and
/// `drv` to a live `ParserDriver` with its base table set.
#[export_name = "_ZN5realm12query_parser13StringOpsNode5visitEPNS0_12ParserDriverE"]
pub unsafe extern "C-unwind" fn string_ops_node_visit(ret: *mut u8, this: *mut u8, drv: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let (mut left, mut right) = cmp_pair(drv, this.add(CMP_VALUES).cast());
        let op: u8 = rd(this, CMP_OP);
        let case_sensitive = rd::<u8>(this, CMP_CASE) != 0;

        let left_type = s_get_type(left.0);
        let right_type = s_get_type(right.0);
        let prop = obj_prop(left.0);

        let sv = string_for_op(op as u32);
        verify_only_string_types(right_type, core::slice::from_raw_parts(sv.data, sv.len));

        if !prop.is_null()
            && !opb_links_exist(prop)
            && !opb_has_path(prop)
            && s_has_single_value(right.0)
            && (left_type == right_type || left_type == T_MIXED)
        {
            let col = opb_column_key(prop);
            let cs = case_sensitive as u32;
            if right_type == T_STRING {
                let val: StringData = m_val(&s_get_mixed(right.0));
                match op {
                    OP_BEGINSWITH => return where_then(ret, drv, |qp| b::begins_with_str(qp, col, val, cs)),
                    OP_ENDSWITH => return where_then(ret, drv, |qp| b::ends_with_str(qp, col, val, cs)),
                    OP_CONTAINS => return where_then(ret, drv, |qp| b::contains_str(qp, col, val, cs)),
                    OP_LIKE => return where_then(ret, drv, |qp| b::like_str(qp, col, val, cs)),
                    OP_TEXT => return where_then(ret, drv, |qp| b::fulltext(qp, col, val)),
                    _ => {}
                }
            } else if right_type == T_BINARY {
                let val: StringData = m_val(&s_get_mixed(right.0));
                match op {
                    OP_BEGINSWITH => return where_then(ret, drv, |qp| b::begins_with_bin(qp, col, val, cs)),
                    OP_ENDSWITH => return where_then(ret, drv, |qp| b::ends_with_bin(qp, col, val, cs)),
                    OP_CONTAINS => return where_then(ret, drv, |qp| b::contains_bin(qp, col, val, cs)),
                    OP_LIKE => return where_then(ret, drv, |qp| b::like_bin(qp, col, val, cs)),
                    _ => {}
                }
            }
        }

        // Note the operand order: the pattern is the left operand of the condition.
        if case_sensitive {
            match op {
                OP_BEGINSWITH => compare_query(ret, &raw const VT_BEGINS_WITH, &mut right, &mut left),
                OP_ENDSWITH => compare_query(ret, &raw const VT_ENDS_WITH, &mut right, &mut left),
                OP_CONTAINS => compare_query(ret, &raw const VT_CONTAINS, &mut right, &mut left),
                OP_LIKE => compare_query(ret, &raw const VT_LIKE, &mut right, &mut left),
                OP_TEXT => {
                    let val: StringData = m_val(&s_get_mixed(right.0));
                    let string_prop = dyn_cast_hint(left.0, &raw const TI_SUBEXPR, &raw const TI_COLUMNS_STRING, 0);
                    crate::query_expression::columns::columns_string_fulltext(ret, string_prop, val.data, val.size)
                }
                _ => empty_query(ret),
            }
        } else {
            match op {
                OP_BEGINSWITH => compare_query(ret, &raw const VT_BEGINS_WITH_INS, &mut right, &mut left),
                OP_ENDSWITH => compare_query(ret, &raw const VT_ENDS_WITH_INS, &mut right, &mut left),
                OP_CONTAINS => compare_query(ret, &raw const VT_CONTAINS_INS, &mut right, &mut left),
                OP_LIKE => compare_query(ret, &raw const VT_LIKE_INS, &mut right, &mut left),
                _ => empty_query(ret),
            }
        }
    }
}

// --- BetweenNode -------------------------------------------------------------

/// A stack `RelationalNode(left, op, right)`.
struct LocalRelational([u64; 5]);
impl LocalRelational {
    /// `RelationalNode(left, op, right)` in place.
    ///
    /// # Safety
    ///
    /// The node is not built yet (its vector would leak), and is dropped
    /// only after `new` returns.
    unsafe fn new(&mut self, left: *mut u8, op: u8, right: *mut u8) {
        // SAFETY: the caller's contract; the 40-byte buffer has room for a `RelationalNode`.
        unsafe {
            let p = self.0.as_mut_ptr().cast::<u8>();
            wr(p, 0, vt16(&raw const VT_RELATIONAL_NODE));
            let v = &mut *(p.add(CMP_VALUES) as *mut CxxVec<8>);
            *v = CxxVec::new();
            wr::<u8>(p, CMP_OP, op);
            wr::<u8>(p, CMP_CASE, 1);
            v.push(&(left as usize).to_ne_bytes());
            v.push(&(right as usize).to_ne_bytes());
        }
    }
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for LocalRelational {
    fn drop(&mut self) {
        // SAFETY: `new` built the node; its operand vector holds plain pointers
        // the caller owns.
        unsafe { (*(self.p().add(CMP_VALUES) as *mut CxxVec<8>)).free_storage() }
    }
}

/// `Query BetweenNode::visit(ParserDriver* drv)`
///
/// # Safety
///
/// `ret` is storage for the returned `Query`, `this` points to a live `BetweenNode` and
/// `drv` to a live `ParserDriver` with its base table set.
#[export_name = "_ZN5realm12query_parser11BetweenNode5visitEPNS0_12ParserDriverE"]
pub unsafe extern "C-unwind" fn between_node_visit(ret: *mut u8, this: *mut u8, drv: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let prop: *mut u8 = rd(this, BT_PROP);
        let limits: *mut u8 = rd(this, BT_LIMITS);
        let elems = &*(limits.add(LN_ELEMS) as *const CxxVec<8>);
        if elems.len() != 2 {
            throw_lit(QErr::Query, b"Operator 'BETWEEN' requires list with 2 elements.");
        }

        {
            let mut tmp = UPtr::null();
            expr_visit(tmp.slot(), prop, drv, T_INT);
            let is_list = !dyn_cast_hint(tmp.0, &raw const TI_SUBEXPR, &raw const TI_COLUMN_LIST_BASE, -2).is_null();
            drop(tmp);
            if is_list {
                // It's a list!
                let pn = dyn_cast(prop, &raw const TI_VALUE_NODE, &raw const TI_PROPERTY_NODE);
                let cmp_type: u16 = rd(pn, PR_COMP);
                if ect_or_any(cmp_type) != ECT_ALL {
                    throw_lit(QErr::Query, b"Only 'ALL' supported for operator 'BETWEEN' when applied to lists.");
                }
            }
        }

        let min: *mut u8 = rd(elems.at(0), 0);
        let max: *mut u8 = rd(elems.at(1), 0);
        query_of_base(ret, drv);
        let rq = RetQuery::new(ret);

        let mut tmp = UPtr::null();
        expr_visit(tmp.slot(), prop, drv, T_INT);
        let obj_prop = obj_prop(tmp.0);
        if !obj_prop.is_null() && !opb_links_exist(obj_prop) {
            if s_get_type(tmp.0) == T_INT {
                let mut min_val = UPtr::null();
                expr_visit(min_val.slot(), min, drv, T_INT);
                let mut max_val = UPtr::null();
                expr_visit(max_val.slot(), max, drv, T_INT);
                let hi: i64 = m_val(&s_get_mixed(max_val.0));
                let lo: i64 = m_val(&s_get_mixed(min_val.0));
                b::between_long(ret, opb_column_key(obj_prop), lo, hi);
                drop(max_val);
                drop(min_val);
                drop(tmp);
                return rq.done();
            }
            if s_get_type(tmp.0) == T_TIMESTAMP {
                let mut min_val = UPtr::null();
                expr_visit(min_val.slot(), min, drv, T_TIMESTAMP);
                let mut max_val = UPtr::null();
                expr_visit(max_val.slot(), max, drv, T_TIMESTAMP);
                let hi: Timestamp = m_val(&s_get_mixed(max_val.0));
                let lo: Timestamp = m_val(&s_get_mixed(min_val.0));
                b::between_ts(ret, opb_column_key(obj_prop), lo, hi);
                drop(max_val);
                drop(min_val);
                drop(tmp);
                return rq.done();
            }
        }

        let mut cmp1 = LocalRelational([0; 5]);
        cmp1.new(prop, OP_GREATER_EQUAL, min);
        let mut cmp2 = LocalRelational([0; 5]);
        cmp2.new(prop, OP_LESS_EQUAL, max);

        for c in [&mut cmp1, &mut cmp2] {
            let mut t = QueryObj::new();
            relational_node_visit(t.p(), c.p(), drv);
            t.arm();
            q::query_and_query_move(ret, t.p());
            t.destroy();
        }
        drop(cmp2);
        drop(cmp1);
        drop(tmp);
        rq.done()
    }
}
