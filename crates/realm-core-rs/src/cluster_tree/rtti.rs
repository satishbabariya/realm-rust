//! The vtable, type information and destructors of `ClusterTree`.

use super::ClusterTree;

extern "C" {
    #[link_name = "_ZTVN5realm11ClusterTreeE"]
    static CLUSTER_TREE_VTABLE: [*const u8; 0];
}

/// The vptr of a `ClusterTree`.
pub(super) fn cluster_tree_vptr() -> *const u8 {
    (&raw const CLUSTER_TREE_VTABLE).cast::<u8>().wrapping_add(0x10)
}

core::arch::global_asm!(
    ".pushsection .data.rel.ro,\"aw\"",
    ".p2align 3",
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
    ".globl _ZTSN5realm11ClusterTreeE",
    "_ZTSN5realm11ClusterTreeE: .asciz \"N5realm11ClusterTreeE\"",
    ".popsection",
    options(att_syntax)
);

/// `~ClusterTree()`: deletes the root accessor.
///
/// # Safety
/// `this` must be a tree that is not used again.
#[export_name = "_ZN5realm11ClusterTreeD1Ev"]
pub unsafe extern "C" fn tree_d1(this: *mut ClusterTree) {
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
