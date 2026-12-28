//! The vtables, type information and destructors of `ClusterNodeInner` and `ClusterTree`.

use super::inner::Inner;
use super::ClusterTree;
use crate::cxx::operator_delete;

extern "C" {
    #[link_name = "_ZTVN5realm16ClusterNodeInnerE"]
    static INNER_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm11ClusterTreeE"]
    static CLUSTER_TREE_VTABLE: [*const u8; 0];
}

/// The vtable of `ClusterNodeInner`.
pub(super) fn inner_vtable() -> *const u8 {
    (&raw const INNER_VTABLE).cast()
}

/// The vptr of a `ClusterTree`.
pub(super) fn cluster_tree_vptr() -> *const u8 {
    (&raw const CLUSTER_TREE_VTABLE).cast::<u8>().wrapping_add(0x10)
}

core::arch::global_asm!(
    ".pushsection .data.rel.ro,\"aw\"",
    ".p2align 3",
    ".globl _ZTVN5realm16ClusterNodeInnerE",
    "_ZTVN5realm16ClusterNodeInnerE:",
    ".quad 0",
    ".quad _ZTIN5realm16ClusterNodeInnerE",
    ".quad _ZN5realm16ClusterNodeInnerD1Ev",
    ".quad _ZN5realm16ClusterNodeInnerD0Ev",
    ".quad _ZNK5realm4Node13calc_byte_lenEmm",
    ".quad _ZNK5realm4Node15calc_item_countEmm",
    ".quad _ZN5realm5Array16update_child_refEmm",
    ".quad _ZNK5realm5Array13get_child_refEm",
    ".quad _ZN5realm16ClusterNodeInner18update_from_parentEv",
    ".quad _ZNK5realm16ClusterNodeInner7is_leafEv",
    ".quad _ZNK5realm16ClusterNodeInner18get_sub_tree_depthEv",
    ".quad _ZNK5realm16ClusterNodeInner9node_sizeEv",
    ".quad _ZNK5realm16ClusterNodeInner13get_tree_sizeEv",
    ".quad _ZNK5realm16ClusterNodeInner18get_last_key_valueEv",
    ".quad _ZN5realm16ClusterNodeInner19ensure_general_formEv",
    ".quad _ZN5realm16ClusterNodeInner4initENS_6MemRefE",
    ".quad _ZN5realm16ClusterNodeInner16ensure_writeableENS_11ClusterNode6RowKeyE",
    ".quad _ZN5realm16ClusterNodeInner20update_ref_in_parentENS_11ClusterNode6RowKeyEm",
    ".quad _ZN5realm16ClusterNodeInner13insert_columnENS_6ColKeyE",
    ".quad _ZN5realm16ClusterNodeInner13remove_columnENS_6ColKeyE",
    ".quad _ZNK5realm16ClusterNodeInner10nb_columnsEv",
    ".quad _ZN5realm16ClusterNodeInner6insertENS_11ClusterNode6RowKeyERKNS_11FieldValuesERNS1_5StateE",
    ".quad _ZNK5realm16ClusterNodeInner7try_getENS_11ClusterNode6RowKeyERNS1_5StateE",
    ".quad _ZNK5realm16ClusterNodeInner3getEmRNS_11ClusterNode5StateE",
    ".quad _ZNK5realm16ClusterNodeInner7get_ndxENS_11ClusterNode6RowKeyEm",
    ".quad _ZN5realm16ClusterNodeInner5eraseENS_11ClusterNode6RowKeyERNS_12CascadeStateE",
    ".quad _ZN5realm16ClusterNodeInner22nullify_incoming_linksENS_11ClusterNode6RowKeyERNS_12CascadeStateE",
    ".quad _ZN5realm16ClusterNodeInner4moveEmPNS_11ClusterNodeEl",
    ".quad _ZNK5realm16ClusterNodeInner12dump_objectsElNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE",
    ".quad -56",
    ".quad _ZTIN5realm16ClusterNodeInnerE",
    ".quad _ZThn56_N5realm16ClusterNodeInnerD1Ev",
    ".quad _ZThn56_N5realm16ClusterNodeInnerD0Ev",
    ".quad _ZThn56_NK5realm5Array13get_child_refEm",
    ".quad _ZThn56_N5realm5Array16update_child_refEmm",
    ".globl _ZTIN5realm16ClusterNodeInnerE",
    "_ZTIN5realm16ClusterNodeInnerE:",
    ".quad _ZTVN10__cxxabiv120__si_class_type_infoE+16",
    ".quad _ZTSN5realm16ClusterNodeInnerE",
    ".quad _ZTIN5realm11ClusterNodeE",
    ".globl _ZTVN5realm11ClusterTreeE",
    "_ZTVN5realm11ClusterTreeE:",
    ".quad 0",
    ".quad _ZTIN5realm11ClusterTreeE",
    ".quad _ZN5realm11ClusterTreeD1Ev",
    ".quad _ZN5realm11ClusterTreeD0Ev",
    ".quad _ZN5realm11ClusterTree20get_root_from_parentEv",
    ".globl _ZTIN5realm11ClusterTreeE",
    "_ZTIN5realm11ClusterTreeE:",
    ".quad _ZTVN10__cxxabiv117__class_type_infoE+16",
    ".quad _ZTSN5realm11ClusterTreeE",
    ".popsection",
    ".pushsection .rodata,\"a\"",
    ".globl _ZTSN5realm16ClusterNodeInnerE",
    "_ZTSN5realm16ClusterNodeInnerE: .asciz \"N5realm16ClusterNodeInnerE\"",
    ".globl _ZTSN5realm11ClusterTreeE",
    "_ZTSN5realm11ClusterTreeE: .asciz \"N5realm11ClusterTreeE\"",
    ".popsection",
    // Non-virtual thunks (this -= 56).
    ".pushsection .text.realm_rs_cluster_tree_thunks,\"ax\",@progbits",
    ".globl _ZThn56_N5realm16ClusterNodeInnerD1Ev",
    "_ZThn56_N5realm16ClusterNodeInnerD1Ev:",
    "    ret",
    ".globl _ZThn56_N5realm16ClusterNodeInnerD0Ev",
    "_ZThn56_N5realm16ClusterNodeInnerD0Ev:",
    "    subq $56, %rdi",
    "    jmp _ZN5realm16ClusterNodeInnerD0Ev",
    ".popsection",
    options(att_syntax)
);

/// `~ClusterNodeInner()`, which does nothing.
#[export_name = "_ZN5realm16ClusterNodeInnerD1Ev"]
pub extern "C" fn inner_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm16ClusterNodeInnerD2Ev"]
pub extern "C" fn inner_d2(_this: *mut u8) {}
/// `delete this`
///
/// # Safety
/// `this` must be from `new ClusterNodeInner`, and is not used again.
#[export_name = "_ZN5realm16ClusterNodeInnerD0Ev"]
pub unsafe extern "C" fn inner_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { operator_delete(this, size_of::<Inner>()) }
}

/// `~ClusterTree()`: deletes the root accessor.
///
/// # Safety
/// `this` must be a tree that is not used again.
#[export_name = "_ZN5realm11ClusterTreeD1Ev"]
pub unsafe extern "C" fn tree_d1(this: *mut ClusterTree) {
    // SAFETY: same contract.
    unsafe { ClusterTree::destroy(this) }
}
/// # Safety
/// As for [`tree_d1`].
#[export_name = "_ZN5realm11ClusterTreeD2Ev"]
pub unsafe extern "C" fn tree_d2(this: *mut ClusterTree) {
    // SAFETY: same contract.
    unsafe { ClusterTree::destroy(this) }
}
/// `delete this`
///
/// # Safety
/// As for [`ClusterTree::delete`].
#[export_name = "_ZN5realm11ClusterTreeD0Ev"]
pub unsafe extern "C" fn tree_d0(this: *mut ClusterTree) {
    // SAFETY: same contract.
    unsafe { ClusterTree::delete(this) }
}
