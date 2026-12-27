//! Vtables, typeinfo and typeinfo names of the classes query_engine.o was the
//! only linked definer of (`ParentNode`, `StringNodeEqualBase`,
//! `StringNode<Equal|EqualIns>`, `StringNodeFulltext`, `ExpressionNode`,
//! `NotNode`, `MixedNode<Equal|EqualIns>` and the `_Sp_counted_ptr` that owns
//! an `IntegerColumn`), plus the `_Sp_counted_ptr` members.
//!
//! `rtti.s` is generated from the oracle object's relocations, slot for slot
//! (`gen_qe_rtti.py`, JOURNAL unit 95).
//!
//! The other vtables the port writes into objects it builds are defined by
//! members that stay in the link (obj.o, list.o, table.o, collection_parent.o,
//! bplustree.o, ...), so they are plain references. The one exception is
//! `IntegerColumn`: its only other definer is index_string.o, which is ported,
//! so the evaluator's `IntegerColumn` carries the `BPlusTree<int64_t>` vtable
//! instead. The two differ only in typeinfo and in the destructor entries,
//! which run the same code (`IntegerColumn` adds no members, so the deleting
//! destructor frees the same 0xc8 bytes). index_string.rs does the same.

use super::*;

core::arch::global_asm!(include_str!("rtti.s"), options(att_syntax));

extern "C" {
    #[link_name = "_ZTVN5realm10ParentNodeE"]
    static PARENT_NODE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm19StringNodeEqualBaseE"]
    static STRING_NODE_EQUAL_BASE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm10StringNodeINS_5EqualEEE"]
    static STRING_NODE_EQUAL_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm10StringNodeINS_8EqualInsEEE"]
    static STRING_NODE_EQUAL_INS_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm18StringNodeFulltextE"]
    static STRING_NODE_FULLTEXT_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm14ExpressionNodeE"]
    static EXPRESSION_NODE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm7NotNodeE"]
    static NOT_NODE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm9MixedNodeINS_5EqualEEE"]
    static MIXED_NODE_EQUAL_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm9MixedNodeINS_8EqualInsEEE"]
    static MIXED_NODE_EQUAL_INS_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVSt15_Sp_counted_ptrIPN5realm13IntegerColumnELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_COUNTED_PTR_INTEGER_COLUMN_VTABLE: [*const u8; 0];

    // Defined by members that stay linked.
    #[link_name = "_ZTVN5realm9BPlusTreeIlEE"]
    static BPT_INT: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeIlE8LeafNodeE"]
    static BPT_INT_LEAF: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeISt8optionalIlEEE"]
    static BPT_OPT_INT: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeIbEE"]
    static BPT_BOOL: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_10StringDataEEE"]
    static BPT_STRING: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_10BinaryDataEEE"]
    static BPT_BINARY: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_9TimestampEEE"]
    static BPT_TIMESTAMP: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeIfEE"]
    static BPT_FLOAT: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeIdEE"]
    static BPT_DOUBLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_10Decimal128EEE"]
    static BPT_DECIMAL: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_8ObjectIdEEE"]
    static BPT_OBJECT_ID: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_4UUIDEEE"]
    static BPT_UUID: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_5MixedEEE"]
    static BPT_MIXED: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_6ObjKeyEEE"]
    static BPT_OBJKEY: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_7ObjLinkEEE"]
    static BPT_OBJLINK: [*const u8; 0];
}

// `BasicArrayNull<float|double>`'s vtables: cluster.o (ported) is their first
// archive definer and obj.o the next, so they are read through the GOT of a
// `.weak` reference (a weak undefined symbol never extracts a member).
core::arch::global_asm!(
    r#"
    .text
    .globl realm_rs_qe_got_basic_array_null_float
    .hidden realm_rs_qe_got_basic_array_null_float
    .type realm_rs_qe_got_basic_array_null_float,@function
    .p2align 4
realm_rs_qe_got_basic_array_null_float:
    movq _ZTVN5realm14BasicArrayNullIfEE@GOTPCREL(%rip), %rax
    ret
    .globl realm_rs_qe_got_basic_array_null_double
    .hidden realm_rs_qe_got_basic_array_null_double
    .type realm_rs_qe_got_basic_array_null_double,@function
    .p2align 4
realm_rs_qe_got_basic_array_null_double:
    movq _ZTVN5realm14BasicArrayNullIdEE@GOTPCREL(%rip), %rax
    ret
    "#,
    options(att_syntax)
);
extern "C" {
    fn realm_rs_qe_got_basic_array_null_float() -> *const u8;
    fn realm_rs_qe_got_basic_array_null_double() -> *const u8;
}

/// Address point (`vtable + 0x10`) of a vtable.
#[inline]
fn ap(vt: *const [*const u8; 0]) -> *const u8 {
    vt.cast::<u8>().wrapping_add(0x10)
}

pub(crate) fn parent_vptr() -> *const u8 {
    ap(&raw const PARENT_NODE_VTABLE)
}
pub(crate) fn string_node_equal_base_vptr() -> *const u8 {
    ap(&raw const STRING_NODE_EQUAL_BASE_VTABLE)
}
pub(crate) fn string_node_equal_vptr() -> *const u8 {
    ap(&raw const STRING_NODE_EQUAL_VTABLE)
}
pub(crate) fn string_node_equal_ins_vptr() -> *const u8 {
    ap(&raw const STRING_NODE_EQUAL_INS_VTABLE)
}
pub(crate) fn string_node_fulltext_vptr() -> *const u8 {
    ap(&raw const STRING_NODE_FULLTEXT_VTABLE)
}
pub(crate) fn expression_node_vptr() -> *const u8 {
    ap(&raw const EXPRESSION_NODE_VTABLE)
}
pub(crate) fn not_node_vptr() -> *const u8 {
    ap(&raw const NOT_NODE_VTABLE)
}
pub(crate) fn mixed_node_equal_vptr() -> *const u8 {
    ap(&raw const MIXED_NODE_EQUAL_VTABLE)
}
pub(crate) fn mixed_node_equal_ins_vptr() -> *const u8 {
    ap(&raw const MIXED_NODE_EQUAL_INS_VTABLE)
}
pub(crate) fn sp_counted_ptr_integer_column_vptr() -> *const u8 {
    ap(&raw const SP_COUNTED_PTR_INTEGER_COLUMN_VTABLE)
}

// The vtable getters query_engine.rs uses (whole vtables, not address points).
#[no_mangle]
extern "C" fn realm_rs_qe_vt_integer_column() -> *const u8 {
    (&raw const BPT_INT).cast()
}
#[no_mangle]
extern "C" fn realm_rs_qe_vt_bpt_int_leaf() -> *const u8 {
    (&raw const BPT_INT_LEAF).cast()
}
#[no_mangle]
extern "C" fn realm_rs_qe_vt_basic_array_null(double: u32) -> *const u8 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let double: bool = double as u8 != 0;
    // SAFETY: the two GOT loaders take no argument and return null or the vtable.
    let vt = unsafe {
        if double {
            realm_rs_qe_got_basic_array_null_double()
        } else {
            realm_rs_qe_got_basic_array_null_float()
        }
    };
    if vt.is_null() {
        // Neither cluster.o nor obj.o is linked: nothing defines the vtable.
        std::process::abort();
    }
    vt
}
/// The `BPlusTree<T>` vtable `size_of_list_from_ref` builds for a column type.
#[no_mangle]
extern "C" fn realm_rs_qe_vt_bpt(c: i64, nullable_int: u32) -> *const u8 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let nullable_int: bool = nullable_int as u8 != 0;
    let vt: *const [*const u8; 0] = match c {
        ct::INT if nullable_int => &raw const BPT_OPT_INT,
        ct::INT => &raw const BPT_INT,
        ct::BOOL => &raw const BPT_BOOL,
        ct::STRING => &raw const BPT_STRING,
        ct::BINARY => &raw const BPT_BINARY,
        ct::TIMESTAMP => &raw const BPT_TIMESTAMP,
        ct::FLOAT => &raw const BPT_FLOAT,
        ct::DOUBLE => &raw const BPT_DOUBLE,
        ct::DECIMAL => &raw const BPT_DECIMAL,
        ct::OBJECT_ID => &raw const BPT_OBJECT_ID,
        ct::UUID => &raw const BPT_UUID,
        ct::MIXED => &raw const BPT_MIXED,
        ct::LINK => &raw const BPT_OBJKEY,
        _ => &raw const BPT_OBJLINK,
    };
    vt.cast()
}

// ---------------------------------------------------------------------------
// std::_Sp_counted_ptr<IntegerColumn*, _S_atomic>
// ---------------------------------------------------------------------------

/// `~_Sp_counted_ptr()` (D2 and D1): trivial.
#[export_name = "_ZNSt15_Sp_counted_ptrIPN5realm13IntegerColumnELN9__gnu_cxx12_Lock_policyE2EED2Ev"]
pub extern "C" fn sp_counted_ptr_integer_column_d2(_this: *mut u8) {}
#[export_name = "_ZNSt15_Sp_counted_ptrIPN5realm13IntegerColumnELN9__gnu_cxx12_Lock_policyE2EED1Ev"]
pub extern "C" fn sp_counted_ptr_integer_column_d1(_this: *mut u8) {}
/// # Safety
///
/// `this` points to a heap-allocated control block, which is freed.
#[export_name = "_ZNSt15_Sp_counted_ptrIPN5realm13IntegerColumnELN9__gnu_cxx12_Lock_policyE2EED0Ev"]
pub unsafe extern "C" fn sp_counted_ptr_integer_column_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        operator_delete(this, SP_COUNTED_PTR_SIZE);
    }
}
/// `_M_dispose()`: `delete _M_ptr` (the column's virtual deleting destructor).
///
/// # Safety
///
/// `this` points to a live control block whose pointer is null or an owned
/// `IntegerColumn`.
#[export_name = "_ZNSt15_Sp_counted_ptrIPN5realm13IntegerColumnELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv"]
pub unsafe extern "C-unwind" fn sp_counted_ptr_integer_column_dispose(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let col: *mut u8 = rd(this, 0x10);
        if !col.is_null() {
            v_delete(col);
        }
    }
}
/// `_M_destroy()`: `delete this`.
///
/// # Safety
///
/// `this` points to a heap-allocated control block, which is freed.
#[export_name = "_ZNSt15_Sp_counted_ptrIPN5realm13IntegerColumnELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv"]
pub unsafe extern "C" fn sp_counted_ptr_integer_column_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        operator_delete(this, SP_COUNTED_PTR_SIZE);
    }
}
#[export_name = "_ZNSt15_Sp_counted_ptrIPN5realm13IntegerColumnELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info"]
pub extern "C" fn sp_counted_ptr_integer_column_get_deleter(_this: *mut u8, _ti: *const u8) -> *mut u8 {
    core::ptr::null_mut()
}
