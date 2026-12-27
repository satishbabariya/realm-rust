//! Parse-tree node destructors and small virtual members.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::*;

// --- layouts -----------------------------------------------------------------

// ConstantNode (0x80)
pub(crate) const CN_TYPE: usize = 0x08;
pub(crate) const CN_TEXT: usize = 0x10;
pub(crate) const CN_DECODE: usize = 0x30;
pub(crate) const CN_COMP: usize = 0x50;
pub(crate) const CN_TARGET: usize = 0x58;
pub(crate) const CN_TARGET_ENGAGED: usize = 0x78;
// ListNode (0x28)
pub(crate) const LN_ELEMS: usize = 0x08;
pub(crate) const LN_COMP: usize = 0x20;
// PathNode (0x70)
pub(crate) const PN_ELEMS: usize = 0x08;
pub(crate) const PN_CUR: usize = 0x20;
pub(crate) const PN_ARG: usize = 0x28;
// backlink_str 0x48 and backlink 0x68 are only read by the bison actions.
// PropertyNode (0x80)
pub(crate) const PR_PATH: usize = 0x08;
pub(crate) const PR_COMP: usize = 0x10;
pub(crate) const PR_POST_OP: usize = 0x18;
pub(crate) const PR_LINK_CHAIN: usize = 0x20;
pub(crate) const PR_IDENTIFIER: usize = 0x60;
// SubqueryNode (0x38)
pub(crate) const SQ_PROP: usize = 0x08;
pub(crate) const SQ_VAR: usize = 0x10;
pub(crate) const SQ_QUERY: usize = 0x30;
// OperationNode (0x20)
pub(crate) const OP_LEFT: usize = 0x08;
pub(crate) const OP_RIGHT: usize = 0x10;
pub(crate) const OP_OP: usize = 0x18;
// Equality/Relational/StringOps (0x28)
pub(crate) const CMP_VALUES: usize = 0x08;
pub(crate) const CMP_OP: usize = 0x20;
pub(crate) const CMP_CASE: usize = 0x21;
// BetweenNode (0x18)
pub(crate) const BT_PROP: usize = 0x08;
pub(crate) const BT_LIMITS: usize = 0x10;
// GeoWithinNode (0x38)
pub(crate) const GW_PROP: usize = 0x08;
pub(crate) const GW_GEO: usize = 0x10;
pub(crate) const GW_ARG: usize = 0x18;
// PostOpNode (0x30)
pub(crate) const PO_TYPE: usize = 0x08;
pub(crate) const PO_NAME: usize = 0x10;
// DescriptorNode (0x58)
pub(crate) const DN_COLUMNS: usize = 0x08;
pub(crate) const DN_ASC: usize = 0x20;
pub(crate) const DN_ASC_END_OF_STORAGE: usize = 0x40;
pub(crate) const DN_LIMIT: usize = 0x48;
pub(crate) const DN_TYPE: usize = 0x50;
// DescriptorOrderingNode (0x20)
pub(crate) const DO_ORDERINGS: usize = 0x08;
// TrueOrFalseNode (0x10)
pub(crate) const TF_VALUE: usize = 0x08;
// LogicalNode (0x20), NotNode (0x10)
pub(crate) const LG_CHILDREN: usize = 0x08;
pub(crate) const NOT_QUERY: usize = 0x08;
// LinkAggrNode (0x38), ListAggrNode (0x18)
pub(crate) const LA_PROP: usize = 0x08;
pub(crate) const LA_TYPE: usize = 0x10;
pub(crate) const LA_NAME: usize = 0x18;
// GeospatialNode (0x60)
pub(crate) const GN_POINTS: usize = 0x08;
pub(crate) const GN_GEO: usize = 0x20;

extern "C" {
    #[link_name = "_ZTVN5realm12query_parser12ConstantNodeE"]
    static VT_CONSTANT: [*const u8; 2];
    #[link_name = "_ZTVN5realm12query_parser14GeospatialNodeE"]
    static VT_GEOSPATIAL: [*const u8; 2];
    #[link_name = "_ZTVN5realm12query_parser8ListNodeE"]
    static VT_LIST: [*const u8; 2];
    #[link_name = "_ZTVN5realm12query_parser12PropertyNodeE"]
    static VT_PROPERTY: [*const u8; 2];
    #[link_name = "_ZTVN5realm12query_parser12LinkAggrNodeE"]
    static VT_LINK_AGGR: [*const u8; 2];
    #[link_name = "_ZTVN5realm12query_parser12SubqueryNodeE"]
    static VT_SUBQUERY: [*const u8; 2];
    #[link_name = "_ZTVN5realm12query_parser12EqualityNodeE"]
    static VT_EQUALITY: [*const u8; 2];
    #[link_name = "_ZTVN5realm12query_parser14RelationalNodeE"]
    static VT_RELATIONAL: [*const u8; 2];
    #[link_name = "_ZTVN5realm12query_parser13StringOpsNodeE"]
    static VT_STRING_OPS: [*const u8; 2];
    #[link_name = "_ZTVN5realm12query_parser13GeoWithinNodeE"]
    static VT_GEO_WITHIN: [*const u8; 2];
    #[link_name = "_ZTVN5realm12query_parser14DescriptorNodeE"]
    static VT_DESCRIPTOR: [*const u8; 2];
    #[link_name = "_ZTVN5realm12query_parser22DescriptorOrderingNodeE"]
    static VT_DESC_ORDERING: [*const u8; 2];
    #[link_name = "_ZTVN5realm12query_parser11LogicalNodeE"]
    static VT_LOGICAL: [*const u8; 2];
}

/// # Safety
///
/// `this` is writable storage for a node, aligned to 8; `vt` is a vtable.
#[inline]
unsafe fn set_vptr(this: *mut u8, vt: *const [*const u8; 2]) {
    // SAFETY: the caller's contract.
    unsafe {
        wr(this, 0, (vt as *const u8).add(16));
    }
}

/// `~std::string` at `this + off`.
///
/// # Safety
///
/// `this + off` is a live `std::string` that is not used afterwards.
#[inline]
unsafe fn s_dtor(this: *mut u8, off: usize) {
    // SAFETY: the caller's contract.
    unsafe {
        std_string_dispose(this.add(off))
    }
}
/// `~std::vector<T>` of trivially destructible `T` at `this + off`.
///
/// # Safety
///
/// `this + off` is a live `std::vector` of trivially destructible elements
/// that is not used afterwards.
#[inline]
unsafe fn v_dtor(this: *mut u8, off: usize) {
    // SAFETY: the caller's contract.
    unsafe {
        (*(this.add(off) as *mut CxxVec<8>)).free_storage()
    }
}

/// `~std::vector<std::string>`
///
/// # Safety
///
/// `v` points to a live `std::vector<std::string>` that is not used
/// afterwards.
pub(crate) unsafe fn string_vec_destroy(v: *mut u8) {
    // SAFETY: the caller's contract; the elements are the 32-byte strings in `[begin, end)`.
    unsafe {
        let v = &mut *(v as *mut CxxVec<32>);
        let mut p = v.begin;
        while p != v.end {
            std_string_dispose(p);
            p = p.add(32);
        }
        v.free_storage();
    }
}

/// `~std::vector<PathElement>`
///
/// # Safety
///
/// `v` points to a live `std::vector<PathElement>` that is not used
/// afterwards.
pub(crate) unsafe fn path_vec_destroy(v: *mut u8) {
    // SAFETY: the caller's contract; a key element holds a string at its start.
    unsafe {
        let v = &mut *(v as *mut CxxVec<{ L::PathElement_SIZE }>);
        let mut p = v.begin;
        while p != v.end {
            if rd::<i32>(p, L::PathElement_m_type) == L::PathElement_Type_key {
                std_string_dispose(p);
            }
            p = p.add(L::PathElement_SIZE);
        }
        v.free_storage();
    }
}

/// `~std::vector<ExtendedColumnKey>`
///
/// # Safety
///
/// `v` points to a live `std::vector<ExtendedColumnKey>` that is not used
/// afterwards.
pub(crate) unsafe fn eck_vec_destroy(v: *mut u8) {
    // SAFETY: the caller's contract; a key index holds a string at its start.
    unsafe {
        let v = &mut *(v as *mut CxxVec<{ L::ExtendedColumnKey_SIZE }>);
        let mut p = v.begin;
        while p != v.end {
            let pe = p.add(L::ExtendedColumnKey_m_index);
            if rd::<i32>(pe, L::PathElement_m_type) == L::PathElement_Type_key {
                std_string_dispose(pe);
            }
            p = p.add(L::ExtendedColumnKey_SIZE);
        }
        v.free_storage();
    }
}

/// The complete-object destructor (D1) of a node and its deleting
/// destructor (D0).
macro_rules! node_dtor {
    ($d1:literal, $d0:literal, $name:ident, $size:expr, |$this:ident| $body:block) => {
        /// # Safety
        ///
        /// The argument points to a live node of this type that is not used
        /// afterwards.
        #[export_name = $d1]
        pub unsafe extern "C" fn $name($this: *mut u8) {
            // SAFETY: the caller's contract; the offsets are this node's.
            unsafe { $body }
        }
        const _: () = {
            /// # Safety
            ///
            /// As for the complete-object destructor, and the node was
            /// allocated by `new`.
            #[export_name = $d0]
            pub unsafe extern "C" fn d0(this: *mut u8) {
                // SAFETY: the caller's contract.
                unsafe {
                    $name(this);
                    operator_delete(this, $size);
                }
            }
        };
    };
}
/// As [`node_dtor`], for a node with nothing to destroy: its D1 is safe.
macro_rules! trivial_node_dtor {
    ($d1:literal, $d0:literal, $name:ident, $size:expr) => {
        #[export_name = $d1]
        pub extern "C" fn $name(_this: *mut u8) {}
        const _: () = {
            /// # Safety
            ///
            /// The argument points to a live node of this type, allocated by
            /// `new`, that is not used afterwards.
            #[export_name = $d0]
            pub unsafe extern "C" fn d0(this: *mut u8) {
                // SAFETY: the caller's contract.
                unsafe { operator_delete(this, $size) }
            }
        };
    };
}

trivial_node_dtor!("_ZN5realm12query_parser10ParserNodeD1Ev", "_ZN5realm12query_parser10ParserNodeD0Ev", parser_node_d1, 8);
trivial_node_dtor!("_ZN5realm12query_parser9QueryNodeD1Ev", "_ZN5realm12query_parser9QueryNodeD0Ev", query_node_d1, 8);
trivial_node_dtor!("_ZN5realm12query_parser11BetweenNodeD1Ev", "_ZN5realm12query_parser11BetweenNodeD0Ev", between_node_d1, 0x18);
trivial_node_dtor!("_ZN5realm12query_parser12ListAggrNodeD1Ev", "_ZN5realm12query_parser12ListAggrNodeD0Ev", list_aggr_node_d1, 0x18);
trivial_node_dtor!("_ZN5realm12query_parser13OperationNodeD1Ev", "_ZN5realm12query_parser13OperationNodeD0Ev", operation_node_d1, 0x20);
trivial_node_dtor!("_ZN5realm12query_parser15TrueOrFalseNodeD1Ev", "_ZN5realm12query_parser15TrueOrFalseNodeD0Ev", true_or_false_node_d1, 0x10);
trivial_node_dtor!("_ZN5realm12query_parser7NotNodeD1Ev", "_ZN5realm12query_parser7NotNodeD0Ev", not_node_d1, 0x10);

node_dtor!("_ZN5realm12query_parser12EqualityNodeD1Ev", "_ZN5realm12query_parser12EqualityNodeD0Ev", equality_node_d1, 0x28, |t| {
    set_vptr(t, &raw const VT_EQUALITY);
    v_dtor(t, CMP_VALUES);
});
node_dtor!("_ZN5realm12query_parser14RelationalNodeD1Ev", "_ZN5realm12query_parser14RelationalNodeD0Ev", relational_node_d1, 0x28, |t| {
    set_vptr(t, &raw const VT_RELATIONAL);
    v_dtor(t, CMP_VALUES);
});
node_dtor!("_ZN5realm12query_parser13StringOpsNodeD1Ev", "_ZN5realm12query_parser13StringOpsNodeD0Ev", string_ops_node_d1, 0x28, |t| {
    set_vptr(t, &raw const VT_STRING_OPS);
    v_dtor(t, CMP_VALUES);
});
node_dtor!("_ZN5realm12query_parser8ListNodeD1Ev", "_ZN5realm12query_parser8ListNodeD0Ev", list_node_d1, 0x28, |t| {
    set_vptr(t, &raw const VT_LIST);
    v_dtor(t, LN_ELEMS);
});
node_dtor!("_ZN5realm12query_parser7AndNodeD1Ev", "_ZN5realm12query_parser7AndNodeD0Ev", and_node_d1, 0x20, |t| {
    set_vptr(t, &raw const VT_LOGICAL);
    v_dtor(t, LG_CHILDREN);
});
node_dtor!("_ZN5realm12query_parser6OrNodeD1Ev", "_ZN5realm12query_parser6OrNodeD0Ev", or_node_d1, 0x20, |t| {
    set_vptr(t, &raw const VT_LOGICAL);
    v_dtor(t, LG_CHILDREN);
});
node_dtor!("_ZN5realm12query_parser22DescriptorOrderingNodeD1Ev", "_ZN5realm12query_parser22DescriptorOrderingNodeD0Ev", desc_ordering_node_d1, 0x20, |t| {
    set_vptr(t, &raw const VT_DESC_ORDERING);
    v_dtor(t, DO_ORDERINGS);
});
node_dtor!("_ZN5realm12query_parser12LinkAggrNodeD1Ev", "_ZN5realm12query_parser12LinkAggrNodeD0Ev", link_aggr_node_d1, 0x38, |t| {
    set_vptr(t, &raw const VT_LINK_AGGR);
    s_dtor(t, LA_NAME);
});
node_dtor!("_ZN5realm12query_parser13GeoWithinNodeD1Ev", "_ZN5realm12query_parser13GeoWithinNodeD0Ev", geo_within_node_d1, 0x38, |t| {
    set_vptr(t, &raw const VT_GEO_WITHIN);
    s_dtor(t, GW_ARG);
});
node_dtor!("_ZN5realm12query_parser12SubqueryNodeD1Ev", "_ZN5realm12query_parser12SubqueryNodeD0Ev", subquery_node_d1, 0x38, |t| {
    set_vptr(t, &raw const VT_SUBQUERY);
    s_dtor(t, SQ_VAR);
});
node_dtor!("_ZN5realm12query_parser12ConstantNodeD1Ev", "_ZN5realm12query_parser12ConstantNodeD0Ev", constant_node_d1, 0x80, |t| {
    set_vptr(t, &raw const VT_CONSTANT);
    if rd::<u8>(t, CN_TARGET_ENGAGED) != 0 {
        wr::<u8>(t, CN_TARGET_ENGAGED, 0);
        s_dtor(t, CN_TARGET);
    }
    s_dtor(t, CN_DECODE);
    s_dtor(t, CN_TEXT);
});
node_dtor!("_ZN5realm12query_parser12PropertyNodeD1Ev", "_ZN5realm12query_parser12PropertyNodeD0Ev", property_node_d1, 0x80, |t| {
    set_vptr(t, &raw const VT_PROPERTY);
    s_dtor(t, PR_IDENTIFIER);
    eck_vec_destroy(t.add(PR_LINK_CHAIN));
});
node_dtor!("_ZN5realm12query_parser14DescriptorNodeD1Ev", "_ZN5realm12query_parser14DescriptorNodeD0Ev", descriptor_node_d1, 0x58, |t| {
    set_vptr(t, &raw const VT_DESCRIPTOR);
    // `std::vector<bool>`: the storage words, `[begin, end_of_storage)`.
    let words: *mut u8 = rd(t, DN_ASC);
    if !words.is_null() {
        operator_delete(words, rd::<usize>(t, DN_ASC_END_OF_STORAGE) - words as usize);
    }
    let v = &mut *(t.add(DN_COLUMNS) as *mut CxxVec<24>);
    let mut p = v.begin;
    while p != v.end {
        path_vec_destroy(p);
        p = p.add(24);
    }
    v.free_storage();
});
node_dtor!("_ZN5realm12query_parser14GeospatialNodeD1Ev", "_ZN5realm12query_parser14GeospatialNodeD0Ev", geospatial_node_d1, 0x60, |t| {
    set_vptr(t, &raw const VT_GEOSPATIAL);
    crate::geospatial::geospatial_destroy(t.add(GN_GEO));
    let v = &mut *(t.add(GN_POINTS) as *mut CxxVec<24>);
    let mut p = v.begin;
    while p != v.end {
        (*(p as *mut CxxVec<24>)).free_storage();
        p = p.add(24);
    }
    v.free_storage();
});

// --- small virtual members ---------------------------------------------------

#[export_name = "_ZN5realm12query_parser14ExpressionNode11is_constantEv"]
pub extern "C" fn expression_node_is_constant(_this: *mut u8) -> bool {
    false
}
#[export_name = "_ZN5realm12query_parser14ExpressionNode7is_listEv"]
pub extern "C" fn expression_node_is_list(_this: *mut u8) -> bool {
    false
}
#[export_name = "_ZN5realm12query_parser12ConstantNode11is_constantEv"]
pub extern "C" fn constant_node_is_constant(_this: *mut u8) -> bool {
    true
}
#[export_name = "_ZN5realm12query_parser14GeospatialNode11is_constantEv"]
pub extern "C" fn geospatial_node_is_constant(_this: *mut u8) -> bool {
    true
}
#[export_name = "_ZN5realm12query_parser8ListNode11is_constantEv"]
pub extern "C" fn list_node_is_constant(_this: *mut u8) -> bool {
    true
}
#[export_name = "_ZN5realm12query_parser8ListNode7is_listEv"]
pub extern "C" fn list_node_is_list(_this: *mut u8) -> bool {
    true
}

/// # Safety
///
/// `e` points to a live `ExpressionNode`.
pub(crate) unsafe fn is_constant(e: *mut u8) -> bool {
    // SAFETY: the caller's contract; slot `VS_IS_CONSTANT` is `is_constant`.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8) -> bool>(e, VS_IS_CONSTANT)(e)
    }
}
/// # Safety
///
/// `e` points to a live `ExpressionNode`.
pub(crate) unsafe fn is_list(e: *mut u8) -> bool {
    // SAFETY: the caller's contract; slot `VS_IS_LIST` is `is_list`.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8) -> bool>(e, VS_IS_LIST)(e)
    }
}
/// `e->visit(drv, type)` into a `unique_ptr<Subexpr>` slot.
///
/// # Safety
///
/// `ret` is writable, `e` points to a live `ExpressionNode` and `drv` to a
/// live `ParserDriver` with its base table set.
pub(crate) unsafe fn expr_visit(ret: *mut *mut u8, e: *mut u8, drv: *mut u8, t: i32) {
    // SAFETY: the caller's contract; slot `VS_EXPR_VISIT` is `visit`.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut *mut u8, *mut u8, *mut u8, i32) -> *mut *mut u8>(e, VS_EXPR_VISIT)(ret, e, drv, t);
    }
}

/// # Safety
///
/// `this` points to a live `OperationNode`.
#[export_name = "_ZN5realm12query_parser13OperationNode11is_constantEv"]
pub unsafe extern "C-unwind" fn operation_node_is_constant(this: *mut u8) -> bool {
    // SAFETY: the caller's contract; both operands are live expression nodes.
    unsafe {
        is_constant(rd(this, OP_LEFT)) && is_constant(rd(this, OP_RIGHT))
    }
}
/// # Safety
///
/// `this` points to a live `OperationNode`.
#[export_name = "_ZN5realm12query_parser13OperationNode7is_listEv"]
pub unsafe extern "C-unwind" fn operation_node_is_list(this: *mut u8) -> bool {
    // SAFETY: the caller's contract; both operands are live expression nodes.
    unsafe {
        is_list(rd(this, OP_LEFT)) || is_list(rd(this, OP_RIGHT))
    }
}

#[export_name = "_ZN5realm12query_parser9QueryNode12canonicalizeEv"]
pub extern "C" fn query_node_canonicalize(_this: *mut u8) {}

/// # Safety
///
/// `ret` is storage for the returned `std::string`.
#[export_name = "_ZNK5realm12query_parser7AndNode12get_operatorB5cxx11Ev"]
pub unsafe extern "C-unwind" fn and_node_get_operator(ret: *mut u8, _this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract.
    unsafe {
        std_string_from_bytes(ret, b" && ");
        ret
    }
}
/// # Safety
///
/// `ret` is storage for the returned `std::string`.
#[export_name = "_ZNK5realm12query_parser6OrNode12get_operatorB5cxx11Ev"]
pub unsafe extern "C-unwind" fn or_node_get_operator(ret: *mut u8, _this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract.
    unsafe {
        std_string_from_bytes(ret, b" || ");
        ret
    }
}

// The base-object destructors that driver.cpp emits out of line.
#[export_name = "_ZN5realm12query_parser10ParserNodeD2Ev"]
pub extern "C" fn parser_node_d2(t: *mut u8) {
    parser_node_d1(t)
}
#[export_name = "_ZN5realm12query_parser9QueryNodeD2Ev"]
pub extern "C" fn query_node_d2(t: *mut u8) {
    query_node_d1(t)
}
#[export_name = "_ZN5realm12query_parser14DescriptorNodeD2Ev"]
/// # Safety
///
/// As for [`descriptor_node_d1`].
pub unsafe extern "C" fn descriptor_node_d2(t: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { descriptor_node_d1(t) }
}
#[export_name = "_ZN5realm12query_parser22DescriptorOrderingNodeD2Ev"]
/// # Safety
///
/// As for [`desc_ordering_node_d1`].
pub unsafe extern "C" fn desc_ordering_node_d2(t: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { desc_ordering_node_d1(t) }
}
