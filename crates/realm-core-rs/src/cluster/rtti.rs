//! The vtables, type information and destructors of `Cluster`, `ClusterNode` and
//! `ClusterNode::ClusterKeyArray`.

use super::Cluster;
use crate::abi::layout as L;
use crate::cxx::operator_delete;

extern "C" {
    #[link_name = "_ZTVN5realm7ClusterE"]
    static CLUSTER_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm11ClusterNode15ClusterKeyArrayE"]
    static KEY_ARRAY_VTABLE: [*const u8; 6];
}

/// The vtable of `Cluster`.
pub(super) fn cluster_vtable() -> *const u8 {
    (&raw const CLUSTER_VTABLE).cast()
}

/// The vptr of a `ClusterKeyArray`.
pub(crate) fn key_array_vptr() -> *const u8 {
    // SAFETY: the address point is at 0x10.
    unsafe { (&raw const KEY_ARRAY_VTABLE).cast::<u8>().add(0x10) }
}

core::arch::global_asm!(
    ".pushsection .text.realm_rs_cluster_thunks,\"ax\",@progbits",
    ".weak _ZTVN5realm14ArrayTypedLinkE",
    ".hidden realm_rs_cl_vt_typed_link",
    ".globl realm_rs_cl_vt_typed_link",
    "realm_rs_cl_vt_typed_link:",
    "    movq _ZTVN5realm14ArrayTypedLinkE@GOTPCREL(%rip), %rax",
    "    testq %rax, %rax",
    "    jz realm_rs_cl_vt_missing",
    "    ret",
    ".popsection",
    options(att_syntax)
);
extern "C" {
    fn realm_rs_cl_vt_typed_link() -> *const u8;
}

/// Ends the program, because it has no vtable of `ArrayTypedLink`.
#[no_mangle]
pub extern "C" fn realm_rs_cl_vt_missing() -> ! {
    eprintln!("realm-core-rs: the vtable of ArrayTypedLink is not linked");
    std::process::abort()
}

/// The vtable of `ArrayTypedLink`. Only C++ files that are not ported yet define it, so the
/// reference is weak: it does not pull another file into the program.
pub(super) fn typed_link_vtable() -> *const u8 {
    // SAFETY: the function above has this signature, and ends the program if there is no vtable.
    unsafe { realm_rs_cl_vt_typed_link() }
}

/// `~Cluster()`, which does nothing.
#[export_name = "_ZN5realm7ClusterD2Ev"]
pub extern "C" fn cluster_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm7ClusterD1Ev"]
pub extern "C" fn cluster_d1(_this: *mut u8) {}
/// `delete this`
///
/// # Safety
/// `this` must be from `new Cluster`, and is not used again.
#[export_name = "_ZN5realm7ClusterD0Ev"]
pub unsafe extern "C" fn cluster_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { operator_delete(this, size_of::<Cluster>()) }
}
#[export_name = "_ZThn56_N5realm7ClusterD1Ev"]
pub extern "C" fn cluster_thunk_d1(_this: *mut u8) {}
/// # Safety
/// `parent` must be the `ArrayParent` in a cluster that is as [`cluster_d0`] says.
#[export_name = "_ZThn56_N5realm7ClusterD0Ev"]
pub unsafe extern "C" fn cluster_thunk_d0(parent: *mut u8) {
    // SAFETY: same contract.
    unsafe { cluster_d0(parent.sub(L::Cluster_ARRAYPARENT_BASE)) }
}

core::arch::global_asm!(
    ".pushsection .rodata._ZTSN5realm7ClusterE,\"a\"",
    ".globl _ZTSN5realm7ClusterE",
    "_ZTSN5realm7ClusterE:",
    ".asciz \"N5realm7ClusterE\"",
    ".popsection",
    ".pushsection .rodata._ZTSN5realm11ClusterNodeE,\"a\"",
    ".globl _ZTSN5realm11ClusterNodeE",
    "_ZTSN5realm11ClusterNodeE:",
    ".asciz \"N5realm11ClusterNodeE\"",
    ".popsection",
    ".pushsection .data.rel.ro._ZTIN5realm11ClusterNodeE,\"aw\"",
    ".p2align 3",
    ".globl _ZTIN5realm11ClusterNodeE",
    "_ZTIN5realm11ClusterNodeE:",
    ".quad _ZTVN10__cxxabiv120__si_class_type_infoE+16",
    ".quad _ZTSN5realm11ClusterNodeE",
    ".quad _ZTIN5realm5ArrayE",
    ".popsection",
    ".pushsection .data.rel.ro._ZTIN5realm7ClusterE,\"aw\"",
    ".p2align 3",
    ".globl _ZTIN5realm7ClusterE",
    "_ZTIN5realm7ClusterE:",
    ".quad _ZTVN10__cxxabiv120__si_class_type_infoE+16",
    ".quad _ZTSN5realm7ClusterE",
    ".quad _ZTIN5realm11ClusterNodeE",
    ".popsection",
    ".pushsection .data.rel.ro._ZTVN5realm7ClusterE,\"aw\"",
    ".p2align 3",
    ".globl _ZTVN5realm7ClusterE",
    "_ZTVN5realm7ClusterE:",
    ".quad 0",
    ".quad _ZTIN5realm7ClusterE",
    ".quad _ZN5realm7ClusterD1Ev",
    ".quad _ZN5realm7ClusterD0Ev",
    ".quad _ZNK5realm4Node13calc_byte_lenEmm",
    ".quad _ZNK5realm4Node15calc_item_countEmm",
    ".quad _ZN5realm5Array16update_child_refEmm",
    ".quad _ZNK5realm5Array13get_child_refEm",
    ".quad _ZN5realm7Cluster18update_from_parentEv",
    ".quad _ZNK5realm7Cluster7is_leafEv",
    ".quad _ZNK5realm7Cluster18get_sub_tree_depthEv",
    ".quad _ZNK5realm7Cluster9node_sizeEv",
    ".quad _ZNK5realm7Cluster13get_tree_sizeEv",
    ".quad _ZNK5realm7Cluster18get_last_key_valueEv",
    ".quad _ZN5realm7Cluster19ensure_general_formEv",
    ".quad _ZN5realm7Cluster4initENS_6MemRefE",
    ".quad _ZN5realm7Cluster16ensure_writeableENS_11ClusterNode6RowKeyE",
    ".quad _ZN5realm7Cluster20update_ref_in_parentENS_11ClusterNode6RowKeyEm",
    ".quad _ZN5realm7Cluster13insert_columnENS_6ColKeyE",
    ".quad _ZN5realm7Cluster13remove_columnENS_6ColKeyE",
    ".quad _ZNK5realm7Cluster10nb_columnsEv",
    ".quad _ZN5realm7Cluster6insertENS_11ClusterNode6RowKeyERKNS_11FieldValuesERNS1_5StateE",
    ".quad _ZNK5realm7Cluster7try_getENS_11ClusterNode6RowKeyERNS1_5StateE",
    ".quad _ZNK5realm7Cluster3getEmRNS_11ClusterNode5StateE",
    ".quad _ZNK5realm7Cluster7get_ndxENS_11ClusterNode6RowKeyEm",
    ".quad _ZN5realm7Cluster5eraseENS_11ClusterNode6RowKeyERNS_12CascadeStateE",
    ".quad _ZN5realm7Cluster22nullify_incoming_linksENS_11ClusterNode6RowKeyERNS_12CascadeStateE",
    ".quad _ZN5realm7Cluster4moveEmPNS_11ClusterNodeEl",
    ".quad _ZNK5realm7Cluster12dump_objectsElNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE",
    ".quad -56",
    ".quad _ZTIN5realm7ClusterE",
    ".quad _ZThn56_N5realm7ClusterD1Ev",
    ".quad _ZThn56_N5realm7ClusterD0Ev",
    ".quad _ZThn56_NK5realm5Array13get_child_refEm",
    ".quad _ZThn56_N5realm5Array16update_child_refEmm",
    ".size _ZTVN5realm7ClusterE, 0x118",
    ".popsection",
    options(att_syntax)
);

core::arch::global_asm!(
    ".pushsection .data.rel.ro._ZTVN5realm11ClusterNode15ClusterKeyArrayE,\"aw\"",
    ".p2align 3",
    ".globl _ZTVN5realm11ClusterNode15ClusterKeyArrayE",
    ".type _ZTVN5realm11ClusterNode15ClusterKeyArrayE,@object",
    "_ZTVN5realm11ClusterNode15ClusterKeyArrayE:",
    ".quad 0",
    ".quad _ZTIN5realm11ClusterNode15ClusterKeyArrayE",
    ".quad _ZN5realm11ClusterNode15ClusterKeyArrayD1Ev",
    ".quad _ZN5realm11ClusterNode15ClusterKeyArrayD0Ev",
    ".quad _ZNK5realm4Node13calc_byte_lenEmm",
    ".quad _ZNK5realm4Node15calc_item_countEmm",
    ".size _ZTVN5realm11ClusterNode15ClusterKeyArrayE, 0x30",
    ".popsection",
    ".pushsection .data.rel.ro._ZTIN5realm11ClusterNode15ClusterKeyArrayE,\"aw\"",
    ".p2align 3",
    ".globl _ZTIN5realm11ClusterNode15ClusterKeyArrayE",
    ".type _ZTIN5realm11ClusterNode15ClusterKeyArrayE,@object",
    "_ZTIN5realm11ClusterNode15ClusterKeyArrayE:",
    ".quad _ZTVN10__cxxabiv120__si_class_type_infoE+16",
    ".quad _ZTSN5realm11ClusterNode15ClusterKeyArrayE",
    ".quad _ZTIN5realm13ArrayUnsignedE",
    ".size _ZTIN5realm11ClusterNode15ClusterKeyArrayE, 0x18",
    ".popsection",
    ".pushsection .rodata._ZTSN5realm11ClusterNode15ClusterKeyArrayE,\"a\"",
    ".globl _ZTSN5realm11ClusterNode15ClusterKeyArrayE",
    ".type _ZTSN5realm11ClusterNode15ClusterKeyArrayE,@object",
    "_ZTSN5realm11ClusterNode15ClusterKeyArrayE:",
    ".asciz \"N5realm11ClusterNode15ClusterKeyArrayE\"",
    ".popsection",
    options(att_syntax)
);

/// `~ClusterKeyArray()`, which does nothing.
#[export_name = "_ZN5realm11ClusterNode15ClusterKeyArrayD2Ev"]
pub extern "C" fn cluster_key_array_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm11ClusterNode15ClusterKeyArrayD1Ev"]
pub extern "C" fn cluster_key_array_d1(_this: *mut u8) {}
/// `delete this`
///
/// # Safety
/// `this` must be from `new ClusterKeyArray`, and is not used again.
#[export_name = "_ZN5realm11ClusterNode15ClusterKeyArrayD0Ev"]
pub unsafe extern "C" fn cluster_key_array_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { operator_delete(this, L::ArrayUnsigned_SIZE) }
}
