//! The logical query nodes, `TrueOrFalseNode`, canonicalization and
//! `ParserDriver::simple_query<T>`.
//!
//! In the `# Safety` sections, "the driver" is a live `ParserDriver` whose
//! base table is set, and a node is a live parse node it owns.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::nodes::*;
use super::*;
use crate::query::q;

extern "C" {
    #[link_name = "_ZTVN5realm14TrueExpressionE"]
    static VT_TRUE_EXPRESSION: [*const u8; 2];
    #[link_name = "_ZTVN5realm15FalseExpressionE"]
    static VT_FALSE_EXPRESSION: [*const u8; 2];
    #[link_name = "_ZTIN5realm12query_parser9QueryNodeE"]
    static TI_QUERY_NODE: u8;
    #[link_name = "_ZTIN5realm12query_parser11LogicalNodeE"]
    static TI_LOGICAL_NODE: u8;
}

/// `child->visit(drv)` into `out` (uninitialized), armed.
///
/// # Safety
///
/// `out` is unconstructed, `node` is a query node and `drv` the driver.
unsafe fn query_visit(out: &mut QueryObj, node: *mut u8, drv: *mut u8) {
    // SAFETY: the caller's contract; slot `VS_QUERY_VISIT` is `QueryNode::visit`.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8>(node, VS_QUERY_VISIT)(out.p(), node, drv);
        out.arm();
    }
}

/// `q.and_query(child->visit(drv))`
///
/// # Safety
///
/// `qp` points to a live `Query` of the driver's base table, `node` is a
/// query node and `drv` the driver.
unsafe fn and_visit(qp: *mut u8, node: *mut u8, drv: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut t = QueryObj::new();
        query_visit(&mut t, node, drv);
        q::query_and_query_move(qp, t.p());
        t.destroy();
    }
}

/// Destroys the `Query` being returned in place if a later step throws.
pub(crate) struct RetQuery(*mut u8);
impl RetQuery {
    /// # Safety
    ///
    /// `ret` points to a constructed `Query` that nothing else destroys
    /// unless [`RetQuery::done`] is called.
    pub(crate) unsafe fn new(ret: *mut u8) -> Self {
        RetQuery(ret)
    }
    pub(crate) fn done(self) -> *mut u8 {
        let p = self.0;
        core::mem::forget(self);
        p
    }
}
impl Drop for RetQuery {
    fn drop(&mut self) {
        // SAFETY: `RetQuery::new`'s contract: a constructed, unshared query.
        unsafe { q::query_d1(self.0) }
    }
}

/// `Query NotNode::visit(ParserDriver* drv)`
///
/// # Safety
///
/// `ret` is storage for the returned `Query`, `this` points to a node of this type and `drv` to the driver.
#[export_name = "_ZN5realm12query_parser7NotNode5visitEPNS0_12ParserDriverE"]
pub unsafe extern "C-unwind" fn not_node_visit(ret: *mut u8, this: *mut u8, drv: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut qo = QueryObj::new();
        where_(qo.p(), drv);
        qo.arm();
        q::query_not(qo.p());
        and_visit(qo.p(), rd(this, NOT_QUERY), drv);
        q::query_copy_c1(ret, qo.p());
        qo.destroy();
        ret
    }
}

/// `Query OrNode::visit(ParserDriver* drv)`
///
/// # Safety
///
/// `ret` is storage for the returned `Query`, `this` points to a node of this type and `drv` to the driver.
#[export_name = "_ZN5realm12query_parser6OrNode5visitEPNS0_12ParserDriverE"]
pub unsafe extern "C-unwind" fn or_node_visit(ret: *mut u8, this: *mut u8, drv: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        query_of_base(ret, drv);
        let g = RetQuery::new(ret);
        q::query_group(ret);
        let v = &*(this.add(LG_CHILDREN) as *const CxxVec<8>);
        let mut p = v.begin;
        while p != v.end {
            q::query_or(ret);
            and_visit(ret, rd(p, 0), drv);
            p = p.add(8);
        }
        q::query_end_group(ret);
        g.done()
    }
}

/// `Query AndNode::visit(ParserDriver* drv)`
///
/// # Safety
///
/// `ret` is storage for the returned `Query`, `this` points to a node of this type and `drv` to the driver.
#[export_name = "_ZN5realm12query_parser7AndNode5visitEPNS0_12ParserDriverE"]
pub unsafe extern "C-unwind" fn and_node_visit(ret: *mut u8, this: *mut u8, drv: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        query_of_base(ret, drv);
        let g = RetQuery::new(ret);
        let v = &*(this.add(LG_CHILDREN) as *const CxxVec<8>);
        let mut p = v.begin;
        while p != v.end {
            and_visit(ret, rd(p, 0), drv);
            p = p.add(8);
        }
        g.done()
    }
}

/// `Query TrueOrFalseNode::visit(ParserDriver* drv)`
///
/// # Safety
///
/// `ret` is storage for the returned `Query`, `this` points to a node of this type and `drv` to the driver.
#[export_name = "_ZN5realm12query_parser15TrueOrFalseNode5visitEPNS0_12ParserDriverE"]
pub unsafe extern "C-unwind" fn true_or_false_node_visit(ret: *mut u8, this: *mut u8, drv: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract; the fresh 8-byte block gets the expression's vptr.
    unsafe {
        where_(ret, drv);
        let g = RetQuery::new(ret);
        let vt = if rd::<u8>(this, TF_VALUE) != 0 { &raw const VT_TRUE_EXPRESSION } else { &raw const VT_FALSE_EXPRESSION };
        let e = crate::cxx::operator_new(8);
        wr(e, 0, (vt as *const u8).add(16));
        let mut up = UPtr::new(e);
        let mut t = QueryObj::new();
        q::query_c1_expr(t.p(), up.slot());
        t.arm();
        q::query_and_query_move(ret, t.p());
        t.destroy();
        drop(up);
        g.done()
    }
}

// --- canonicalize ------------------------------------------------------------

/// `void LogicalNode::canonicalize()`
///
/// # Safety
///
/// `this` points to a `LogicalNode` whose children are live nodes.
#[export_name = "_ZN5realm12query_parser11LogicalNode12canonicalizeEv"]
pub unsafe extern "C-unwind" fn logical_node_canonicalize(this: *mut u8) {
    // SAFETY: the caller's contract; `todo` only holds logical nodes of that tree.
    unsafe {
        let mut todo = CxxVec::<8>::new();
        struct G(*mut CxxVec<8>);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard holds the local `todo` vector, which outlives it.
                unsafe { (*self.0).free_storage() }
            }
        }
        let g = G(&raw mut todo);
        logical_node_do_canonicalize(this, &raw mut todo);
        while todo.len() != 0 {
            todo.end = todo.end.sub(8);
            let cur: *mut u8 = rd(todo.end, 0);
            logical_node_do_canonicalize(cur, &raw mut todo);
        }
        drop(g);
    }
}

/// `void LogicalNode::do_canonicalize(std::vector<LogicalNode*>& todo)`
///
/// # Safety
///
/// `this` points to a `LogicalNode` whose children are live nodes and
/// `todo` to a live `std::vector<LogicalNode*>`.
#[export_name = "_ZN5realm12query_parser11LogicalNode15do_canonicalizeERSt6vectorIPS1_SaIS3_EE"]
pub unsafe extern "C-unwind" fn logical_node_do_canonicalize(this: *mut u8, todo: *mut CxxVec<8>) {
    // SAFETY: the caller's contract; a child of the same type is a `LogicalNode` with two children.
    unsafe {
        let my_type = type_name_of(this);
        let children = &mut *(this.add(LG_CHILDREN) as *mut CxxVec<8>);
        let mut index = 0usize;
        while index < children.len() {
            let child: *mut u8 = rd(children.begin, index * 8);
            let child_type = type_name_of(child);
            if type_names_eq(child_type, my_type) {
                let lc = &*(child.add(LG_CHILDREN) as *const CxxVec<8>);
                let c0: *mut u8 = rd(lc.begin, 0);
                children.push(&(c0 as usize).to_ne_bytes());
                let c1: *mut u8 = rd(lc.begin, 8);
                children.push(&(c1 as usize).to_ne_bytes());
                // `children.erase(children.begin() + index)`
                let pos = children.begin.add(index * 8);
                let next = pos.add(8);
                let tail = children.end as usize - next as usize;
                if tail != 0 {
                    core::ptr::copy(next, pos, tail);
                }
                children.end = children.end.sub(8);
                continue;
            }
            let ln = dyn_cast(child, &raw const TI_QUERY_NODE, &raw const TI_LOGICAL_NODE);
            if !ln.is_null() {
                (*todo).push(&(ln as usize).to_ne_bytes());
            } else {
                vf::<unsafe extern "C-unwind" fn(*mut u8)>(child, VS_CANONICALIZE)(child);
            }
            index += 1;
        }
    }
}

// --- simple_query<T> ---------------------------------------------------------

pub(crate) const OP_EQUAL: u8 = 0;
pub(crate) const OP_NOT_EQUAL: u8 = 1;
pub(crate) const OP_GREATER: u8 = 2;
pub(crate) const OP_LESS: u8 = 3;
pub(crate) const OP_GREATER_EQUAL: u8 = 4;
pub(crate) const OP_LESS_EQUAL: u8 = 5;
pub(crate) const OP_BEGINSWITH: u8 = 6;
pub(crate) const OP_ENDSWITH: u8 = 7;
pub(crate) const OP_CONTAINS: u8 = 8;
pub(crate) const OP_LIKE: u8 = 9;
pub(crate) const OP_IN: u8 = 10;
pub(crate) const OP_TEXT: u8 = 11;

/// `m_base_table->where().<method>(...)`, copied into `ret`.
///
/// # Safety
///
/// `ret` is storage for the returned `Query` and `drv` points to the driver;
/// `f` gets the live `where()` query and returns a live query.
pub(crate) unsafe fn where_then(ret: *mut u8, drv: *mut u8, f: impl FnOnce(*mut u8) -> *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut t = QueryObj::new();
        where_(t.p(), drv);
        t.arm();
        let r = f(t.p());
        q::query_copy_c1(ret, r);
        t.destroy();
        ret
    }
}

macro_rules! simple_query {
    ($sym:literal, $name:ident, $ty:ty, $eq:path, $ne:path, $gt:path, $lt:path, $ge:path, $le:path) => {
        /// # Safety
        ///
        /// `ret` is storage for the returned `Query`, `drv` points to the
        /// driver, `col` is a column of its base table and `val` a valid
        /// value of the column's type.
        #[export_name = $sym]
        pub unsafe extern "C-unwind" fn $name(
            ret: *mut u8,
            drv: *mut u8,
            op: u32,
            col: i64,
            val: <$ty as crate::abi_narrow::Narrow>::Reg,
        ) -> *mut u8 {
            // SAFETY: the caller's contract; each builder gets the fresh
            // `where()` query.
            unsafe {
                match op as u8 {
                    OP_IN | OP_EQUAL => where_then(ret, drv, |q| $eq(q, col, val)),
                    OP_NOT_EQUAL => where_then(ret, drv, |q| $ne(q, col, val)),
                    OP_GREATER => where_then(ret, drv, |q| $gt(q, col, val)),
                    OP_LESS => where_then(ret, drv, |q| $lt(q, col, val)),
                    OP_GREATER_EQUAL => where_then(ret, drv, |q| $ge(q, col, val)),
                    OP_LESS_EQUAL => where_then(ret, drv, |q| $le(q, col, val)),
                    _ => {
                        where_(ret, drv);
                        ret
                    }
                }
            }
        }
    };
}

macro_rules! simple_query_cs {
    ($sym:literal, $name:ident, $ty:ty, $eq:path, $ne:path) => {
        /// # Safety
        ///
        /// As for the other `simple_query<T>` instantiations.
        #[export_name = $sym]
        pub unsafe extern "C-unwind" fn $name(
            ret: *mut u8,
            drv: *mut u8,
            op: u32,
            col: i64,
            val: <$ty as crate::abi_narrow::Narrow>::Reg,
            cs: u32,
        ) -> *mut u8 {
            // SAFETY: the caller's contract; each builder gets the fresh
            // `where()` query.
            unsafe {
                match op as u8 {
                    OP_IN | OP_EQUAL => where_then(ret, drv, |q| $eq(q, col, val, cs)),
                    OP_NOT_EQUAL => where_then(ret, drv, |q| $ne(q, col, val, cs)),
                    _ => {
                        where_(ret, drv);
                        ret
                    }
                }
            }
        }
    };
}

use crate::query::q_build as b;

/// The `(col, val)` builders with the default `case_sensitive = true`.
macro_rules! cs_true {
    ($name:ident, $f:path, $ty:ty) => {
        /// # Safety
        ///
        /// `q` points to a live `Query`, `col` is a column of its table and
        /// `v` a valid value of the column's type.
        unsafe fn $name(q: *mut u8, col: i64, v: <$ty as crate::abi_narrow::Narrow>::Reg) -> *mut u8 {
            // SAFETY: the caller's contract.
            unsafe { $f(q, col, v, 1) }
        }
    };
}
cs_true!(equal_str_t, b::equal_str, crate::array_string_short::StringData);
cs_true!(not_equal_str_t, b::not_equal_str, crate::array_string_short::StringData);
cs_true!(equal_mixed_t, b::equal_mixed, Mixed);
cs_true!(not_equal_mixed_t, b::not_equal_mixed, Mixed);

simple_query!("_ZN5realm12query_parser12ParserDriver12simple_queryIlEENS_5QueryENS0_11CompareTypeENS_6ColKeyET_", simple_query_long, i64,
    b::equal_long, b::not_equal_long, b::greater_long, b::less_long, b::greater_equal_long, b::less_equal_long);
simple_query!("_ZN5realm12query_parser12ParserDriver12simple_queryIfEENS_5QueryENS0_11CompareTypeENS_6ColKeyET_", simple_query_float, f32,
    b::equal_float, b::not_equal_float, b::greater_float, b::less_float, b::greater_equal_float, b::less_equal_float);
simple_query!("_ZN5realm12query_parser12ParserDriver12simple_queryIdEENS_5QueryENS0_11CompareTypeENS_6ColKeyET_", simple_query_double, f64,
    b::equal_double, b::not_equal_double, b::greater_double, b::less_double, b::greater_equal_double, b::less_equal_double);
simple_query!("_ZN5realm12query_parser12ParserDriver12simple_queryINS_9TimestampEEENS_5QueryENS0_11CompareTypeENS_6ColKeyET_", simple_query_ts, crate::array_timestamp::Timestamp,
    b::equal_ts, b::not_equal_ts, b::greater_ts, b::less_ts, b::greater_equal_ts, b::less_equal_ts);
simple_query!("_ZN5realm12query_parser12ParserDriver12simple_queryINS_8ObjectIdEEENS_5QueryENS0_11CompareTypeENS_6ColKeyET_", simple_query_oid, b::ObjectIdArg,
    b::equal_oid, b::not_equal_oid, b::greater_oid, b::less_oid, b::greater_equal_oid, b::less_equal_oid);
simple_query!("_ZN5realm12query_parser12ParserDriver12simple_queryINS_4UUIDEEENS_5QueryENS0_11CompareTypeENS_6ColKeyET_", simple_query_uuid, b::UuidArg,
    b::equal_uuid, b::not_equal_uuid, b::greater_uuid, b::less_uuid, b::greater_equal_uuid, b::less_equal_uuid);
simple_query!("_ZN5realm12query_parser12ParserDriver12simple_queryINS_10Decimal128EEENS_5QueryENS0_11CompareTypeENS_6ColKeyET_", simple_query_dec, crate::abi::decimal::Decimal128,
    b::equal_dec, b::not_equal_dec, b::greater_dec, b::less_dec, b::greater_equal_dec, b::less_equal_dec);
simple_query!("_ZN5realm12query_parser12ParserDriver12simple_queryINS_10StringDataEEENS_5QueryENS0_11CompareTypeENS_6ColKeyET_", simple_query_str, crate::array_string_short::StringData,
    equal_str_t, not_equal_str_t, b::greater_str, b::less_str, b::greater_equal_str, b::less_equal_str);
simple_query!("_ZN5realm12query_parser12ParserDriver12simple_queryINS_5MixedEEENS_5QueryENS0_11CompareTypeENS_6ColKeyET_", simple_query_mixed, Mixed,
    equal_mixed_t, not_equal_mixed_t, b::greater_mixed, b::less_mixed, b::greater_equal_mixed, b::less_equal_mixed);
simple_query_cs!("_ZN5realm12query_parser12ParserDriver12simple_queryINS_10StringDataEEENS_5QueryENS0_11CompareTypeENS_6ColKeyET_b", simple_query_str_cs, crate::array_string_short::StringData,
    b::equal_str, b::not_equal_str);
simple_query_cs!("_ZN5realm12query_parser12ParserDriver12simple_queryINS_10BinaryDataEEENS_5QueryENS0_11CompareTypeENS_6ColKeyET_b", simple_query_bin_cs, crate::array_string_short::StringData,
    b::equal_bin, b::not_equal_bin);
simple_query_cs!("_ZN5realm12query_parser12ParserDriver12simple_queryINS_5MixedEEENS_5QueryENS0_11CompareTypeENS_6ColKeyET_b", simple_query_mixed_cs, Mixed,
    b::equal_mixed, b::not_equal_mixed);

/// `simple_query<bool>`: `Query::equal/not_equal(ColKey, bool)`; the
/// ordered comparisons promote the bool to `int`.
///
/// # Safety
///
/// `ret` is storage for the returned `Query`, `drv` points to the driver and
/// `col` is a bool column of its base table.
#[export_name = "_ZN5realm12query_parser12ParserDriver12simple_queryIbEENS_5QueryENS0_11CompareTypeENS_6ColKeyET_"]
pub unsafe extern "C-unwind" fn simple_query_bool(ret: *mut u8, drv: *mut u8, op: u32, col: i64, val: u32) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        match op as u8 {
            OP_IN | OP_EQUAL => where_then(ret, drv, |q| b::equal_bool(q, col, val)),
            OP_NOT_EQUAL => where_then(ret, drv, |q| b::not_equal_bool(q, col, val)),
            OP_GREATER => where_then(ret, drv, |q| b::greater_int(q, col, val as u8 as i32)),
            OP_LESS => where_then(ret, drv, |q| b::less_int(q, col, val as u8 as i32)),
            OP_GREATER_EQUAL => where_then(ret, drv, |q| b::greater_equal_int(q, col, val as u8 as i32)),
            OP_LESS_EQUAL => where_then(ret, drv, |q| b::less_equal_int(q, col, val as u8 as i32)),
            _ => {
                where_(ret, drv);
                ret
            }
        }
    }
}
