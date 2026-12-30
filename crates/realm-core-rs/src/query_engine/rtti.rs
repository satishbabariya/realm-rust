//! Vtables, typeinfo and typeinfo names of the classes query_engine.o was the
//! only linked definer of (`ParentNode`, `StringNodeEqualBase`,
//! `StringNode<Equal|EqualIns>`, `StringNodeFulltext`, `ExpressionNode`,
//! `NotNode`, `MixedNode<Equal|EqualIns>` and the `_Sp_counted_ptr` that owns
//! an `IntegerColumn`), plus the `_Sp_counted_ptr` members.
//!
//! `rtti.s` is generated from the oracle object's relocations, slot for slot
//! (`gen_qe_rtti.py`, JOURNAL unit 95).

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

// ---------------------------------------------------------------------------
// std::_Sp_counted_ptr<IntegerColumn*, _S_atomic>
// ---------------------------------------------------------------------------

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
/// `_M_dispose()`: `delete _M_ptr` .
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
            crate::bplustree::TreeRef::from_ptr(col).delete();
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
