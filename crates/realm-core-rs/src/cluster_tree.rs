//! Port of `realm/cluster_tree.cpp`: `ClusterNodeInner` (the inner B+-tree node
//! of an object cluster tree, a class private to that file), `ClusterTree`
//! (the per-table tree accessor) and `ClusterTree::Iterator`.
//!
//! ## Format decisions made here
//!
//! - An inner node is an `InnerBptreeNode` array: `[keys ref or 0, depth (tagged),
//!   subtree size (tagged), child refs...]`. It is created with three slots
//!   (`create(depth)`): `0`, `depth << 1 | 1`, `1`.
//! - Compact form: while every child `i` starts at key `i << shift`
//!   (`shift = depth * 8`), the key array is absent. `add`/`insert` switch to
//!   general form only when a split key breaks that rule. The general-form key
//!   array is an `ArrayUnsigned` created with `ubound = (size - 1) << shift`,
//!   which fixes its first width.
//! - A full node (256 children) splits: if the new child goes last it starts the
//!   new sibling alone; otherwise every child after it moves to the sibling,
//!   which is in general form.
//! - Erase merges a child with its right sibling when the child has fewer than
//!   128 entries and both together fewer than 192; a child that becomes empty is
//!   destroyed, and the first child's key offset is kept at 0 by pushing it
//!   down (`adjust_keys_first_child`). A root with one child is replaced by it.
//!
//! ## Linking
//!
//! cluster_tree.o is the first archive member to emit the `ClusterNodeInner`
//! and `ClusterTree` class objects (vtable, typeinfo, name) and the inline
//! `ClusterNodeInner` virtuals; all are defined here. Everything else it emits
//! weakly (Array/BPlusTree class objects, FunctionRef thunks for its own
//! lambdas, the `shared_ptr<ClusterNode>` control block class) is either
//! emitted by an object the hybrid links anyway (cluster.o, query.o, ...) or is
//! replaced here by Rust code with the same effect. `BPlusTree<Mixed>`'s
//! destructor is reached through collection.rs's weak thunk (collection.o is
//! its first definer).
//!
//! Release build: `REALM_ASSERT` compiles to nothing; `verify()` is empty.
//! `dump_objects` is the debug printer (LCOV-excluded upstream).

#![allow(clippy::missing_safety_doc)]

use crate::abi::array::{translate, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array_unsigned as au;
use crate::cxx::{operator_new, PendingException};
use core::sync::atomic::{AtomicU64, Ordering};

#[inline(always)]
unsafe fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.add(off).cast_mut().cast()
}

/// Function pointer in `obj`'s vtable at byte offset `off` from the address point.
#[inline(always)]
unsafe fn vf(obj: *const u8, off: usize) -> *const () {
    *((*(obj as *const *const u8)).add(off) as *const *const ())
}

// --- ClusterNode / ClusterNodeInner layout (oracle disassembly) -------------
const CLUSTER_SIZE: usize = 192;
const INNER_SIZE: usize = 200;
const PARENT_BASE: usize = L::Cluster_ARRAYPARENT_BASE; // ArrayParent subobject
const M_TREE_TOP: usize = 0x70;
const M_KEYS: usize = L::ClusterNode_m_keys;
const M_OFFSET: usize = L::ClusterNode_m_offset;
const M_SUB_TREE_DEPTH: usize = 0xc0;
const M_SHIFT_FACTOR: usize = 0xc4;
const _: () = assert!(M_KEYS == 0x78 && M_OFFSET == 0xb8 && PARENT_BASE == 0x38);
const _: () = assert!(L::Array_SIZE == M_TREE_TOP && M_KEYS + L::ArrayUnsigned_SIZE == M_OFFSET);

const S_KEY_REF_INDEX: usize = 0;
const S_SUB_TREE_DEPTH_INDEX: usize = 1;
const S_SUB_TREE_SIZE: usize = 2;
const S_FIRST_NODE_INDEX: usize = 3;
const NODE_SHIFT_FACTOR: i32 = 8;
const CLUSTER_NODE_SIZE: usize = 1 << NODE_SHIFT_FACTOR;

// ClusterNode virtual slots (byte offsets from the primary address point).
const VS_D0: usize = 0x08;
const VS_IS_LEAF: usize = 0x38;
const VS_GET_SUB_TREE_DEPTH: usize = 0x40;
const VS_NODE_SIZE: usize = 0x48;
const VS_GET_TREE_SIZE: usize = 0x50;
const VS_ENSURE_GENERAL_FORM: usize = 0x60;
const VS_INIT: usize = 0x68;
const VS_ENSURE_WRITEABLE: usize = 0x70;
const VS_INSERT_COLUMN: usize = 0x80;
const VS_REMOVE_COLUMN: usize = 0x88;
const VS_INSERT: usize = 0x98;
const VS_TRY_GET: usize = 0xa0;
const VS_GET: usize = 0xa8;
const VS_GET_NDX: usize = 0xb0;
const VS_ERASE: usize = 0xb8;
const VS_NULLIFY_INCOMING_LINKS: usize = 0xc0;
const VS_MOVE: usize = 0xc8;
const VS_DUMP_OBJECTS: usize = 0xd0;
const VS_UPDATE_FROM_PARENT: usize = 0x30;
// ArrayParent slots (from the ArrayParent address point).
const VS_AP_GET_CHILD_REF: usize = 0x10;

// --- ClusterTree layout ------------------------------------------------------
const CT_SIZE: usize = 0x30;
const CT_M_ALLOC: usize = 0x08;
const CT_M_OWNER: usize = 0x10;
const CT_M_TOP_POSITION: usize = 0x18;
const CT_M_ROOT: usize = L::ClusterTree_m_root;
const CT_M_SIZE: usize = 0x28;
const _: () = assert!(CT_M_ROOT == 0x20);
// ClusterTree virtual slot.
const VS_CT_GET_ROOT_FROM_PARENT: usize = 0x10;

// --- Table / Allocator / Replication ------------------------------------------
const TABLE_M_TOP_PARENT: usize = 0x80; // &m_top as ArrayParent*
const TABLE_M_SPEC: usize = L::Table_m_spec;
const TABLE_M_REPL: usize = L::Table_m_repl;
const TABLE_M_OWN_REF: usize = L::Table_m_own_ref;
const TABLE_M_LEAF_NDX2COLKEY: usize = L::Table_m_leaf_ndx2colkey;
const TABLE_M_LEAF_NDX2SPEC_NDX: usize = L::Table_m_leaf_ndx2spec_ndx;
const ALLOC_CONTENT_VERSION: usize = L::Allocator_m_content_versioning_counter;
const ALLOC_STORAGE_VERSION: usize = L::Allocator_m_storage_versioning_counter;
const ALLOC_INSTANCE_VERSION: usize = L::Allocator_m_instance_versioning_counter;
const VS_REPL_SET: usize = 0x50;
const VS_REPL_REMOVE_OBJECT: usize = 0xc8;

// --- ClusterNode::State / IteratorState ---------------------------------------
const ST_SPLIT_KEY: usize = 0;
const _: () = assert!(L::ClusterNodeState_mem == 8 && L::ClusterNodeState_index == 24);
const IS_CURRENT_LEAF: usize = 0;
const IS_KEY_OFFSET: usize = 8;
const IS_CURRENT_INDEX: usize = 16;

// --- Iterator layout -----------------------------------------------------------
const IT_TREE: usize = 0x00;
const IT_STORAGE_VERSION: usize = 0x08;
const IT_LEAF: usize = L::ClusterTreeIterator_m_leaf;
const IT_STATE: usize = 0xd0;
const IT_INSTANCE_VERSION: usize = 0xe8;
const IT_KEY: usize = L::ClusterTreeIterator_m_key;
const IT_LEAF_INVALID: usize = 0xf8;
const IT_POSITION: usize = 0x100;
const IT_LEAF_START_POS: usize = 0x108;
const IT_OBJ: usize = L::ClusterTreeIterator_m_obj;
const _: () = assert!(IT_LEAF == 0x10 && IT_KEY == 0xf0 && IT_OBJ == 0x110 && L::ClusterTreeIterator_SIZE == 0x150);

const NPOS: usize = usize::MAX;
const NULL_KEY: i64 = -1;

// --- FieldValue (cluster.hpp) ---------------------------------------------------
const FV_SIZE: usize = 0x28;
const FV_COL_KEY: usize = 0;
const FV_VALUE: usize = 8;
const FV_IS_DEFAULT: usize = 0x20;
const INSTR_SET: i32 = 13; // _impl::instr_Set; instr_SetDefault = 14

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TRef {
    pub(crate) ptr: u64,
    pub(crate) ver: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MixedVal([u64; 3]);

/// `util::FunctionRef<...>`: `{m_obj, m_callback}`, passed in two registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FnRef {
    obj: *mut u8,
    cb: *const (),
}

extern "C" {
    #[link_name = "_ZTVN5realm7ClusterE"]
    static CLUSTER_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm16ClusterNodeInnerE"]
    static INNER_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm11ClusterTreeE"]
    static CLUSTER_TREE_VTABLE: [*const u8; 0];

    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZN5realm7ClusterD1Ev"]
    fn cluster_d1(this: *mut u8);
    #[link_name = "_ZN5realm7Cluster21node_size_from_headerERNS_9AllocatorEPKc"]
    fn cluster_node_size_from_header(alloc: *const u8, header: *const u8) -> usize;
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZNK5realm11ClusterNode16get_owning_tableEv"]
    fn cluster_node_get_owning_table(this: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm5Array3getEPKcm"]
    fn array_get_from_header(header: *const u8, ndx: usize) -> i64;
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
}

extern "C-unwind" {
    #[link_name = "_ZN5realm7Cluster4initENS_6MemRefE"]
    fn cluster_init(this: *mut u8, mem: MemRef);
    #[link_name = "_ZN5realm7Cluster6createEv"]
    fn cluster_create(this: *mut u8);
    #[link_name = "_ZN5realm7Cluster19ensure_general_formEv"]
    fn cluster_ensure_general_form(this: *mut u8);
    #[link_name = "_ZNK5realm7Cluster9init_leafENS_6ColKeyEPNS_12ArrayPayloadE"]
    fn cluster_init_leaf(this: *const u8, col: i64, leaf: *mut u8);
    #[link_name = "_ZN5realm7Cluster22upgrade_string_to_enumENS_6ColKeyERNS_11ArrayStringE"]
    fn cluster_upgrade_string_to_enum(this: *mut u8, col: i64, keys: *mut u8);
    #[link_name = "_ZN5realm7Cluster16remove_backlinksEPKNS_5TableENS_6ObjKeyENS_6ColKeyERKSt6vectorIS4_SaIS4_EERNS_12CascadeStateE"]
    fn cluster_remove_backlinks_keys(table: *const u8, origin: i64, col: i64, keys: *const u8, state: *mut u8);
    #[link_name = "_ZN5realm7Cluster16remove_backlinksEPKNS_5TableENS_6ObjKeyENS_6ColKeyERKSt6vectorINS_7ObjLinkESaIS7_EERNS_12CascadeStateE"]
    fn cluster_remove_backlinks_links(table: *const u8, origin: i64, col: i64, links: *const u8, state: *mut u8);
    #[link_name = "_ZN5realm11ClusterNode13IteratorState5clearEv"]
    fn iterator_state_clear(this: *mut u8);
    #[link_name = "_ZN5realm11ClusterNode13IteratorState4initERNS0_5StateENS_6ObjKeyE"]
    fn iterator_state_init(this: *mut u8, s: *mut u8, key: i64);
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZN5realm3ObjC1ENS_8TableRefENS_6MemRefENS_6ObjKeyEm"]
    fn obj_c1(this: *mut u8, t_ptr: u64, t_ver: u64, mem_addr: *mut u8, mem_ref: usize, key: i64, ndx: usize);

    #[link_name = "_ZN5realm5Table14update_indexesENS_6ObjKeyERKNS_11FieldValuesE"]
    fn table_update_indexes(this: *mut u8, key: i64, values: *const u8);
    #[link_name = "_ZNK5realm5Table22get_primary_key_columnEv"]
    fn table_get_primary_key_column(this: *const u8) -> i64;
    #[link_name = "_ZN5realm5Table13clear_indexesEv"]
    fn table_clear_indexes(this: *mut u8);
    #[link_name = "_ZN5realm5Table34free_local_id_after_hash_collisionENS_6ObjKeyE"]
    fn table_free_local_id_after_hash_collision(this: *mut u8, key: i64);
    #[link_name = "_ZN5realm5Table25erase_from_search_indexesENS_6ObjKeyE"]
    fn table_erase_from_search_indexes(this: *mut u8, key: i64);
    #[link_name = "_ZN5realm5Table16remove_recursiveERNS_12CascadeStateE"]
    fn table_remove_recursive(this: *mut u8, state: *mut u8);
    #[link_name = "_ZNK5realm5Table13links_to_selfENS_6ColKeyE"]
    fn table_links_to_self(this: *const u8, col: i64) -> bool;
    #[link_name = "_ZN5realm4Spec22upgrade_string_to_enumEmm"]
    fn spec_upgrade_string_to_enum(this: *mut u8, spec_ndx: usize, keys_ref: usize);
    #[link_name = "_ZNK5realm4Spec19is_string_enum_typeEm"]
    fn spec_is_string_enum_type(this: *const u8, spec_ndx: usize) -> bool;

    #[link_name = "_ZN5realm11ArrayStringC1ERNS_9AllocatorE"]
    fn array_string_c1(this: *mut u8, alloc: *const u8);
    #[link_name = "_ZN5realm11ArrayStringD1Ev"]
    fn array_string_d1(this: *mut u8);
    #[link_name = "_ZN5realm11ArrayString6createEv"]
    fn array_string_create(this: *mut u8);
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZNK5realm11ArrayString4sizeEv"]
    fn array_string_size(this: *const u8) -> usize;
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZNK5realm11ArrayString3getEm"]
    fn array_string_get(this: *const u8, ndx: usize) -> StrData;
    #[link_name = "_ZN5realm11ArrayString11lower_boundENS_10StringDataE"]
    fn array_string_lower_bound(this: *mut u8, data: *const u8, size: usize) -> usize;
    #[link_name = "_ZN5realm11ArrayString6insertEmNS_10StringDataE"]
    fn array_string_insert(this: *mut u8, ndx: usize, data: *const u8, size: usize);

    #[link_name = "_ZN5realm10ArrayMixedC1ERNS_9AllocatorE"]
    fn array_mixed_c1(this: *mut u8, alloc: *const u8);
    #[link_name = "_ZN5realm10ArrayMixedD1Ev"]
    fn array_mixed_d1(this: *mut u8);
    #[link_name = "_ZNK5realm10ArrayMixed3getEm"]
    fn array_mixed_get(ret: *mut MixedVal, this: *const u8, ndx: usize) -> *mut MixedVal;
    #[link_name = "_ZN5realm12ArrayIntegerD1Ev"]
    fn array_integer_d1(this: *mut u8);
    #[link_name = "_ZN5realm8ArrayKeyD1Ev"]
    fn array_key_d1(this: *mut u8);
    // Weak thunks in cluster.rs (cluster.o is the first archive definer).
    #[link_name = "realm_rs_cl_typed_link_d1"]
    fn array_typed_link_d1(this: *mut u8);
    #[link_name = "_ZN5realm13ArrayBacklinkD1Ev"]
    fn array_backlink_d1(this: *mut u8);
    #[link_name = "_ZN5realm13ArrayBacklink17nullify_fwd_linksEmRNS_12CascadeStateE"]
    fn array_backlink_nullify_fwd_links(this: *mut u8, ndx: usize, state: *mut u8);

    #[link_name = "_ZN5realm13BPlusTreeBase13init_from_refEm"]
    fn bptree_init_from_ref(this: *mut u8, r#ref: usize);
    #[link_name = "_ZN5realm9BPlusTreeINS_6ObjKeyEED1Ev"]
    fn bptree_objkey_d1(this: *mut u8);
    #[link_name = "realm_rs_cl_bpt_objlink_d1"]
    fn bptree_objlink_d1(this: *mut u8);
    // collection.rs weak thunks (collection.o is the first definer).
    fn realm_rs_bpt_mixed_c1(this: *mut u8, alloc: *const u8);
    fn realm_rs_bpt_mixed_d1(this: *mut u8);
    fn realm_rs_bpt_mixed_get(ret: *mut MixedVal, this: *const u8, ndx: usize) -> *mut MixedVal;

    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
}

extern "C" {
    #[link_name = "_ZTVN5realm12ArrayIntegerE"]
    static ARRAY_INTEGER_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm8ArrayKeyE"]
    static ARRAY_KEY_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm13ArrayBacklinkE"]
    static ARRAY_BACKLINK_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_6ObjKeyEEE"]
    static BPT_OBJKEY_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_6ObjKeyEE8LeafNodeE"]
    static BPT_OBJKEY_LEAF_VTABLE: [*const u8; 0];
}

#[repr(C)]
#[derive(Clone, Copy)]
struct StrData {
    data: *const u8,
    size: usize,
}

// ---------------------------------------------------------------------------
// Class objects: ClusterNodeInner and ClusterTree vtables and typeinfo.
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// Node helpers (inline ClusterNode / Cluster / ClusterKeyArray members)
// ---------------------------------------------------------------------------

#[inline]
unsafe fn arr(this: *const u8) -> ArrayPtr {
    ArrayPtr(this.cast_mut())
}
#[inline]
unsafe fn alloc_of(this: *const u8) -> *const u8 {
    *fld::<*const u8>(this, L::Array_m_alloc)
}
#[inline]
unsafe fn tree_top(this: *const u8) -> *mut u8 {
    *fld::<*mut u8>(this, M_TREE_TOP)
}
#[inline]
unsafe fn keys(this: *const u8) -> *mut u8 {
    this.add(M_KEYS).cast_mut()
}
#[inline]
unsafe fn keys_attached(this: *const u8) -> bool {
    !(*fld::<*const u8>(keys(this), L::Array_m_data)).is_null()
}
#[inline]
unsafe fn keys_size(this: *const u8) -> usize {
    *fld::<usize>(keys(this), L::Array_m_size)
}
/// `ClusterKeyArray::get`: the stored value, or `ndx` when detached.
#[inline]
unsafe fn keys_get(this: *const u8, ndx: usize) -> u64 {
    if keys_attached(this) {
        au::get(keys(this), ndx)
    } else {
        ndx as u64
    }
}
#[inline]
unsafe fn offset_of(this: *const u8) -> u64 {
    *fld::<u64>(this, M_OFFSET)
}
#[inline]
unsafe fn set_offset(this: *mut u8, offs: u64) {
    *fld::<u64>(this, M_OFFSET) = offs;
}
#[inline]
unsafe fn depth(this: *const u8) -> i32 {
    *fld::<i32>(this, M_SUB_TREE_DEPTH)
}
#[inline]
unsafe fn shift(this: *const u8) -> i32 {
    *fld::<i32>(this, M_SHIFT_FACTOR)
}
#[inline]
unsafe fn shl(v: u64, s: i32) -> u64 {
    v.wrapping_shl(s as u32)
}
#[inline]
unsafe fn is_inner_from_header(header: *const u8) -> bool {
    (*header.add(4) & 0x80) != 0
}
#[inline]
unsafe fn set_parent(node: *mut u8, parent: *mut u8, ndx: usize) {
    arr(node).set_parent(parent, ndx);
}
#[inline]
unsafe fn as_parent(node: *mut u8) -> *mut u8 {
    node.add(PARENT_BASE)
}
/// `ClusterNode::get_real_key(ndx)`
#[inline]
pub(crate) unsafe fn get_real_key(node: *const u8, ndx: usize) -> i64 {
    keys_get(node, ndx).wrapping_add(offset_of(node)) as i64
}
/// `Cluster::node_size()` (inline)
#[inline]
unsafe fn cluster_node_size(c: *const u8) -> usize {
    if !arr(c).is_attached() {
        return 0;
    }
    if keys_attached(c) {
        keys_size(c)
    } else {
        (arr(c).get(0) as usize) >> 1
    }
}
/// `Cluster::lower_bound_key(RowKey)` (inline)
#[inline]
pub(crate) unsafe fn cluster_lower_bound_key(c: *const u8, key: u64) -> usize {
    if keys_attached(c) {
        return au::lower_bound(keys(c), key);
    }
    let sz = (arr(c).get(0) as usize) >> 1;
    if key > sz as u64 {
        sz
    } else {
        key as usize
    }
}

/// `ClusterNode::get_key_value(ndx)` (query_engine.rs)
#[inline]
pub(crate) unsafe fn get_key_value(node: *const u8, ndx: usize) -> u64 {
    keys_get(node, ndx)
}
/// `ClusterNode::get_offset()`
#[inline]
pub(crate) unsafe fn cluster_offset(node: *const u8) -> u64 {
    offset_of(node)
}
/// `ClusterNode::set_offset(offs)`
#[inline]
pub(crate) unsafe fn set_cluster_offset(node: *mut u8, offs: u64) {
    set_offset(node, offs)
}

/// Placement-construct a `Cluster` or `ClusterNodeInner` (the inline
/// `ClusterNode(offset, alloc, tree_top)` constructor): both vptrs, `m_alloc`,
/// `m_tree_top`, `m_keys(alloc)` with `m_keys.set_parent(this, 0)`, `m_offset`.
unsafe fn construct_node(p: *mut u8, size: usize, vtable: *const u8, offset: u64, alloc: *const u8, tree: *const u8) {
    core::ptr::write_bytes(p, 0, size);
    *fld::<*const u8>(p, 0) = vtable.add(0x10);
    *fld::<*const u8>(p, PARENT_BASE) = vtable.add(0xf8);
    *fld::<*const u8>(p, L::Array_m_alloc) = alloc;
    *fld::<*const u8>(p, M_TREE_TOP) = tree;
    let k = keys(p);
    *fld::<*const u8>(k, 0) = crate::cluster::realm_rs_cl_vt_cluster_key_array().add(0x10);
    *fld::<*const u8>(k, L::Array_m_alloc) = alloc;
    *fld::<*mut u8>(k, L::Array_m_parent) = p.add(PARENT_BASE);
    set_offset(p, offset);
}
#[inline]
unsafe fn construct_cluster(p: *mut u8, offset: u64, alloc: *const u8, tree: *const u8) {
    construct_node(p, CLUSTER_SIZE, (&raw const CLUSTER_VTABLE).cast(), offset, alloc, tree);
}
#[inline]
unsafe fn construct_inner(p: *mut u8, alloc: *const u8, tree: *const u8) {
    construct_node(p, INNER_SIZE, (&raw const INNER_VTABLE).cast(), 0, alloc, tree);
}

/// A `Cluster` or `ClusterNodeInner` on the Rust stack. Never moved after
/// construction (the key array's parent pointer points into it). `~Cluster` runs
/// when it goes out of scope, including during unwinding; `~ClusterNodeInner`
/// does nothing.
#[repr(C, align(8))]
pub(crate) struct StackNode {
    buf: [u64; INNER_SIZE / 8],
    kind: u8,
}
impl StackNode {
    pub(crate) fn new() -> Self {
        StackNode { buf: [0; INNER_SIZE / 8], kind: 0 }
    }
    pub(crate) unsafe fn cluster(&mut self, offset: u64, alloc: *const u8, tree: *const u8) -> *mut u8 {
        let p = self.buf.as_mut_ptr().cast::<u8>();
        construct_cluster(p, offset, alloc, tree);
        self.kind = 1;
        p
    }
    unsafe fn inner(&mut self, alloc: *const u8, tree: *const u8) -> *mut u8 {
        let p = self.buf.as_mut_ptr().cast::<u8>();
        construct_inner(p, alloc, tree);
        self.kind = 2;
        p
    }
}
impl Drop for StackNode {
    fn drop(&mut self) {
        if self.kind == 1 {
            unsafe { cluster_d1(self.buf.as_mut_ptr().cast()) }
        }
    }
}

// --- virtual calls on a ClusterNode* -------------------------------------------

#[inline]
unsafe fn v_is_leaf(n: *const u8) -> bool {
    let f: unsafe extern "C" fn(*const u8) -> bool = core::mem::transmute(vf(n, VS_IS_LEAF));
    f(n)
}
#[inline]
unsafe fn v_node_size(n: *const u8) -> usize {
    let f: unsafe extern "C" fn(*const u8) -> usize = core::mem::transmute(vf(n, VS_NODE_SIZE));
    f(n)
}
#[inline]
unsafe fn v_get_tree_size(n: *const u8) -> usize {
    let f: unsafe extern "C" fn(*const u8) -> usize = core::mem::transmute(vf(n, VS_GET_TREE_SIZE));
    f(n)
}
#[inline]
unsafe fn v_init(n: *mut u8, mem: MemRef) {
    let f: unsafe extern "C-unwind" fn(*mut u8, MemRef) = core::mem::transmute(vf(n, VS_INIT));
    f(n, mem)
}
#[inline]
unsafe fn v_ensure_general_form(n: *mut u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vf(n, VS_ENSURE_GENERAL_FORM));
    f(n)
}
#[inline]
unsafe fn v_move(n: *mut u8, ndx: usize, to: *mut u8, key_adj: i64) {
    let f: unsafe extern "C-unwind" fn(*mut u8, usize, *mut u8, i64) = core::mem::transmute(vf(n, VS_MOVE));
    f(n, ndx, to, key_adj)
}
#[inline]
unsafe fn v_delete(n: *mut u8) {
    let f: unsafe extern "C" fn(*mut u8) = core::mem::transmute(vf(n, VS_D0));
    f(n)
}
/// `ClusterNode::init_from_parent()` (inline)
#[inline]
unsafe fn node_init_from_parent(n: *mut u8) {
    let r = arr(n).get_ref_from_parent();
    let header = translate(alloc_of(n), r);
    v_init(n, MemRef { addr: header, r#ref: r });
}

// ---------------------------------------------------------------------------
// ClusterNodeInner
// ---------------------------------------------------------------------------

#[inline]
unsafe fn inner_node_size(this: *const u8) -> usize {
    arr(this).size() - S_FIRST_NODE_INDEX
}
#[inline]
unsafe fn inner_get_tree_size(this: *const u8) -> usize {
    (arr(this).get(S_SUB_TREE_SIZE) as usize) >> 1
}
#[inline]
unsafe fn inner_set_tree_size(this: *mut u8, sub_tree_size: usize) {
    arr(this).set(S_SUB_TREE_SIZE, (sub_tree_size << 1 | 1) as i64);
}
#[inline]
unsafe fn get_child_ref(this: *const u8, ndx: usize) -> usize {
    arr(this).get_as_ref(ndx + S_FIRST_NODE_INDEX)
}

#[derive(Clone, Copy)]
struct ChildInfo {
    ndx: usize,
    offset: u64,
    key: u64,
    mem: MemRef,
}
impl ChildInfo {
    fn new() -> Self {
        ChildInfo { ndx: 0, offset: 0, key: 0, mem: MemRef { addr: core::ptr::null_mut(), r#ref: 0 } }
    }
}

unsafe fn find_child(this: *const u8, key: u64, ret: &mut ChildInfo) -> bool {
    if keys_attached(this) {
        let upper = au::upper_bound(keys(this), key);
        if upper == 0 {
            return false;
        }
        ret.ndx = upper - 1;
        ret.offset = keys_get(this, ret.ndx);
    } else {
        let sz = inner_node_size(this);
        let max_ndx = sz.wrapping_sub(1);
        let s = shift(this);
        ret.ndx = core::cmp::min((key.wrapping_shr(s as u32)) as usize, max_ndx);
        ret.offset = shl(ret.ndx as u64, s);
    }
    ret.key = key.wrapping_sub(ret.offset);
    let child_ref = get_child_ref(this, ret.ndx);
    let child_header = translate(alloc_of(this), child_ref);
    ret.mem = MemRef { addr: child_header, r#ref: child_ref };
    true
}

/// `recurse<T>(ChildInfo&, F)`: build an accessor for the child on the stack
/// (parent = this, offset = child offset + m_offset) and call `f` on it.
unsafe fn recurse_child<T>(this: *mut u8, ci: &mut ChildInfo, f: impl FnOnce(*mut u8, &mut ChildInfo) -> T) -> T {
    let child_is_leaf = !is_inner_from_header(ci.mem.addr);
    let alloc = alloc_of(this);
    let tree = tree_top(this);
    let mut sn = StackNode::new();
    if child_is_leaf {
        let leaf = sn.cluster(ci.offset.wrapping_add(offset_of(this)), alloc, tree);
        set_parent(leaf, as_parent(this), ci.ndx + S_FIRST_NODE_INDEX);
        cluster_init(leaf, ci.mem);
        f(leaf, ci)
    } else {
        let node = sn.inner(alloc, tree);
        set_parent(node, as_parent(this), ci.ndx + S_FIRST_NODE_INDEX);
        inner_init(node, ci.mem);
        set_offset(node, ci.offset.wrapping_add(offset_of(this)));
        f(node, ci)
    }
}

/// `recurse<T>(RowKey, F)`
unsafe fn recurse_key<T>(this: *mut u8, key: u64, f: impl FnOnce(*mut u8, &mut ChildInfo) -> T) -> T {
    let mut ci = ChildInfo::new();
    if !find_child(this, key, &mut ci) {
        throw_key_not_found(b"Child not found in recurse");
    }
    recurse_child(this, &mut ci, f)
}

/// `throw KeyNotFound(msg)`
unsafe fn throw_key_not_found(msg: &[u8]) -> ! {
    use crate::exceptions::KeyNotFound;
    let pe = PendingException::new(L::Exception_SIZE);
    let e = pe.ptr();
    crate::exceptions::logic_error_c1(e, crate::error_codes::code::KeyNotFound, msg.len(), msg.as_ptr());
    *(e as *mut *const u8) = (KeyNotFound::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(KeyNotFound::TI.as_ptr().cast(), key_not_found_d1)
}
unsafe extern "C" fn key_not_found_d1(this: *mut u8) {
    crate::exceptions::KeyNotFound::d1(this)
}

/// `throw StaleAccessor(msg)`
pub(crate) unsafe fn throw_stale_accessor(msg: &[u8]) -> ! {
    use crate::exceptions::StaleAccessor;
    let pe = PendingException::new(L::Exception_SIZE);
    let e = pe.ptr();
    crate::exceptions::logic_error_c1(e, crate::error_codes::code::StaleAccessor, msg.len(), msg.as_ptr());
    *(e as *mut *const u8) = (StaleAccessor::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(StaleAccessor::TI.as_ptr().cast(), stale_accessor_d1)
}
unsafe extern "C" fn stale_accessor_d1(this: *mut u8) {
    crate::exceptions::StaleAccessor::d1(this)
}

/// `ClusterNodeInner(Allocator&, const ClusterTree&)`
#[export_name = "_ZN5realm16ClusterNodeInnerC1ERNS_9AllocatorERKNS_11ClusterTreeE"]
pub unsafe extern "C" fn inner_c1(this: *mut u8, alloc: *const u8, tree: *const u8) {
    construct_inner(this, alloc, tree);
}
#[export_name = "_ZN5realm16ClusterNodeInnerC2ERNS_9AllocatorERKNS_11ClusterTreeE"]
pub unsafe extern "C" fn inner_c2(this: *mut u8, alloc: *const u8, tree: *const u8) {
    construct_inner(this, alloc, tree);
}
/// `~ClusterNodeInner()` — nothing to do.
#[export_name = "_ZN5realm16ClusterNodeInnerD1Ev"]
pub unsafe extern "C" fn inner_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm16ClusterNodeInnerD2Ev"]
pub unsafe extern "C" fn inner_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm16ClusterNodeInnerD0Ev"]
pub unsafe extern "C" fn inner_d0(this: *mut u8) {
    operator_delete(this, INNER_SIZE);
}

#[export_name = "_ZNK5realm16ClusterNodeInner7is_leafEv"]
pub unsafe extern "C" fn inner_is_leaf(_this: *const u8) -> bool {
    false
}
#[export_name = "_ZNK5realm16ClusterNodeInner18get_sub_tree_depthEv"]
pub unsafe extern "C" fn inner_get_sub_tree_depth(this: *const u8) -> i32 {
    depth(this)
}
#[export_name = "_ZNK5realm16ClusterNodeInner9node_sizeEv"]
pub unsafe extern "C" fn inner_node_size_v(this: *const u8) -> usize {
    inner_node_size(this)
}
#[export_name = "_ZNK5realm16ClusterNodeInner13get_tree_sizeEv"]
pub unsafe extern "C" fn inner_get_tree_size_v(this: *const u8) -> usize {
    inner_get_tree_size(this)
}

/// `void ClusterNodeInner::create(int sub_tree_depth)`
#[export_name = "_ZN5realm16ClusterNodeInner6createEi"]
pub unsafe extern "C-unwind" fn inner_create(this: *mut u8, sub_tree_depth: i32) {
    arr(this).create_sized(L::NodeHeader_type_InnerBptreeNode, false, S_FIRST_NODE_INDEX, 0);
    arr(this).set(S_KEY_REF_INDEX, 0);
    arr(this).set(S_SUB_TREE_DEPTH_INDEX, ((sub_tree_depth as i64) << 1) | 1);
    arr(this).set(S_SUB_TREE_SIZE, 1);
    *fld::<i32>(this, M_SUB_TREE_DEPTH) = sub_tree_depth;
    *fld::<i32>(this, M_SHIFT_FACTOR) = sub_tree_depth.wrapping_mul(NODE_SHIFT_FACTOR);
}

/// `void ClusterNodeInner::init(MemRef)`
#[export_name = "_ZN5realm16ClusterNodeInner4initENS_6MemRefE"]
pub unsafe extern "C" fn inner_init(this: *mut u8, mem: MemRef) {
    arr(this).init_from_mem(mem);
    arr(keys(this)).set_parent(as_parent(this), S_KEY_REF_INDEX);
    let r = arr(this).get_as_ref(S_KEY_REF_INDEX);
    if r != 0 {
        au::init_from_ref(keys(this), r);
    } else {
        arr(keys(this)).detach();
    }
    let d = (arr(this).get(S_SUB_TREE_DEPTH_INDEX) as i32) >> 1;
    *fld::<i32>(this, M_SUB_TREE_DEPTH) = d;
    *fld::<i32>(this, M_SHIFT_FACTOR) = d.wrapping_mul(NODE_SHIFT_FACTOR);
}

/// `void ClusterNodeInner::update_from_parent() noexcept`
#[export_name = "_ZN5realm16ClusterNodeInner18update_from_parentEv"]
pub unsafe extern "C" fn inner_update_from_parent(this: *mut u8) {
    arr(this).init_from_parent();
    let r = arr(this).get_as_ref(S_KEY_REF_INDEX);
    if r != 0 {
        au::update_from_parent(keys(this));
    }
    *fld::<i32>(this, M_SUB_TREE_DEPTH) = (arr(this).get(S_SUB_TREE_DEPTH_INDEX) as i32) >> 1;
}

/// `MemRef ClusterNodeInner::ensure_writeable(RowKey)`
#[export_name = "_ZN5realm16ClusterNodeInner16ensure_writeableENS_11ClusterNode6RowKeyE"]
pub unsafe extern "C-unwind" fn inner_ensure_writeable(this: *mut u8, key: u64) -> MemRef {
    recurse_key(this, key, |node, ci| {
        let f: unsafe extern "C-unwind" fn(*mut u8, u64) -> MemRef = core::mem::transmute(vf(node, VS_ENSURE_WRITEABLE));
        f(node, ci.key)
    })
}

/// `void ClusterNodeInner::update_ref_in_parent(RowKey, ref_type)`
#[export_name = "_ZN5realm16ClusterNodeInner20update_ref_in_parentENS_11ClusterNode6RowKeyEm"]
pub unsafe extern "C-unwind" fn inner_update_ref_in_parent(this: *mut u8, key: u64, r: usize) {
    let mut ci = ChildInfo::new();
    if !find_child(this, key, &mut ci) {
        throw_key_not_found(b"Child not found in update_ref_in_parent");
    }
    if depth(this) == 1 {
        arr(this).set(ci.ndx + S_FIRST_NODE_INDEX, r as i64);
    } else {
        let mut sn = StackNode::new();
        let node = sn.inner(alloc_of(this), tree_top(this));
        set_parent(node, as_parent(this), ci.ndx + S_FIRST_NODE_INDEX);
        inner_init(node, ci.mem);
        set_offset(node, ci.offset.wrapping_add(offset_of(this)));
        inner_update_ref_in_parent(node, ci.key, r);
    }
}

/// `ref_type ClusterNodeInner::insert(RowKey, const FieldValues&, State&)`
#[export_name = "_ZN5realm16ClusterNodeInner6insertENS_11ClusterNode6RowKeyERKNS_11FieldValuesERNS1_5StateE"]
pub unsafe extern "C-unwind" fn inner_insert(this: *mut u8, row_key: u64, init_values: *const u8, state: *mut u8) -> usize {
    recurse_key(this, row_key, |node, ci| {
        let f: unsafe extern "C-unwind" fn(*mut u8, u64, *const u8, *mut u8) -> usize =
            core::mem::transmute(vf(node, VS_INSERT));
        let new_sibling_ref = f(node, ci.key, init_values, state);

        inner_set_tree_size(this, inner_get_tree_size(this) + 1);

        if new_sibling_ref == 0 {
            return 0;
        }

        let new_ref_ndx = ci.ndx + 1;
        let split_key_value = (*fld::<i64>(state, ST_SPLIT_KEY)).wrapping_add(ci.offset as i64);
        let sz = inner_node_size(this) as u64;
        if sz < CLUSTER_NODE_SIZE as u64 {
            if keys_attached(this) {
                au::insert(keys(this), new_ref_ndx, split_key_value as u64);
            } else if split_key_value as u64 != shl(sz, shift(this)) {
                inner_ensure_general_form(this);
                au::insert(keys(this), new_ref_ndx, split_key_value as u64);
            }
            arr(this).insert(new_ref_ndx + S_FIRST_NODE_INDEX, new_sibling_ref as i64);
            return 0;
        }

        let mut sn = StackNode::new();
        let child = sn.inner(alloc_of(this), tree_top(this));
        inner_create(child, depth(this));
        if new_ref_ndx as u64 == sz {
            inner_add(child, new_sibling_ref, 0);
            *fld::<i64>(state, ST_SPLIT_KEY) = split_key_value;
        } else {
            let first_key_value = keys_get(this, new_ref_ndx) as i64;
            inner_ensure_general_form(child);
            inner_move(this, new_ref_ndx, child, first_key_value);
            inner_add(this, new_sibling_ref, split_key_value);
            *fld::<i64>(state, ST_SPLIT_KEY) = first_key_value;
        }

        let child_sub_tree_size = inner_update_sub_tree_size(child);
        inner_set_tree_size(this, inner_get_tree_size(this).wrapping_sub(child_sub_tree_size));

        arr(child).r#ref()
    })
}

/// `bool ClusterNodeInner::try_get(RowKey, State&) const noexcept`
#[export_name = "_ZNK5realm16ClusterNodeInner7try_getENS_11ClusterNode6RowKeyERNS1_5StateE"]
pub unsafe extern "C" fn inner_try_get(this: *const u8, key: u64, state: *mut u8) -> bool {
    let mut ci = ChildInfo::new();
    if !find_child(this, key, &mut ci) {
        return false;
    }
    recurse_child(this.cast_mut(), &mut ci, |node, info| {
        let f: unsafe extern "C" fn(*const u8, u64, *mut u8) -> bool = core::mem::transmute(vf(node, VS_TRY_GET));
        f(node, info.key, state)
    })
}

/// `ObjKey ClusterNodeInner::get(size_t ndx, State&) const`
#[export_name = "_ZNK5realm16ClusterNodeInner3getEmRNS_11ClusterNode5StateE"]
pub unsafe extern "C-unwind" fn inner_get(this: *const u8, mut ndx: usize, state: *mut u8) -> i64 {
    let sz = inner_node_size(this);
    let alloc = alloc_of(this);
    let mut child_ndx = 0usize;
    while child_ndx < sz {
        let key_offset: i64 =
            if keys_attached(this) { keys_get(this, child_ndx) as i64 } else { shl(child_ndx as u64, shift(this)) as i64 };
        let child_ref = get_child_ref(this, child_ndx);
        let child_header = translate(alloc, child_ref);
        let child_is_leaf = !is_inner_from_header(child_header);
        let sub_tree_size;
        if child_is_leaf {
            sub_tree_size = cluster_node_size_from_header(alloc, child_header);
            if ndx < sub_tree_size {
                let mut sn = StackNode::new();
                let leaf = sn.cluster((key_offset as u64).wrapping_add(offset_of(this)), alloc, tree_top(this));
                cluster_init(leaf, MemRef { addr: child_header, r#ref: child_ref });
                let f: unsafe extern "C-unwind" fn(*const u8, usize, *mut u8) -> i64 = core::mem::transmute(vf(leaf, VS_GET));
                return f(leaf, ndx, state);
            }
        } else {
            let mut sn = StackNode::new();
            let node = sn.inner(alloc, tree_top(this));
            inner_init(node, MemRef { addr: child_header, r#ref: child_ref });
            set_offset(node, (key_offset as u64).wrapping_add(offset_of(this)));
            sub_tree_size = inner_get_tree_size(node);
            if ndx < sub_tree_size {
                return inner_get(node, ndx, state);
            }
        }
        child_ndx += 1;
        ndx = ndx.wrapping_sub(sub_tree_size);
    }
    NULL_KEY
}

/// `size_t ClusterNodeInner::get_ndx(RowKey, size_t) const noexcept`
#[export_name = "_ZNK5realm16ClusterNodeInner7get_ndxENS_11ClusterNode6RowKeyEm"]
pub unsafe extern "C" fn inner_get_ndx(this: *const u8, key: u64, mut ndx: usize) -> usize {
    let mut ci = ChildInfo::new();
    if !find_child(this, key, &mut ci) {
        return NPOS;
    }
    let alloc = alloc_of(this);
    let child_is_leaf = !is_inner_from_header(ci.mem.addr);
    if child_is_leaf {
        let mut i: u32 = 0;
        while (i as usize) < ci.ndx {
            let r = get_child_ref(this, i as usize);
            let header = translate(alloc, r);
            ndx = ndx.wrapping_add(cluster_node_size_from_header(alloc, header));
            i = i.wrapping_add(1);
        }
        let mut sn = StackNode::new();
        let leaf = sn.cluster(ci.offset.wrapping_add(offset_of(this)), alloc, tree_top(this));
        cluster_init(leaf, ci.mem);
        let f: unsafe extern "C" fn(*const u8, u64, usize) -> usize = core::mem::transmute(vf(leaf, VS_GET_NDX));
        f(leaf, ci.key, ndx)
    } else {
        let mut i: u32 = 0;
        while (i as usize) < ci.ndx {
            let header = translate(alloc, get_child_ref(this, i as usize));
            ndx = ndx.wrapping_add((array_get_from_header(header, S_SUB_TREE_SIZE) as usize) >> 1);
            i = i.wrapping_add(1);
        }
        let mut sn = StackNode::new();
        let node = sn.inner(alloc, tree_top(this));
        inner_init(node, ci.mem);
        set_offset(node, ci.offset.wrapping_add(offset_of(this)));
        inner_get_ndx(node, ci.key, ndx)
    }
}

/// `void ClusterNodeInner::adjust_keys(int64_t)`
#[export_name = "_ZN5realm16ClusterNodeInner11adjust_keysEl"]
pub unsafe extern "C-unwind" fn inner_adjust_keys(this: *mut u8, adj: i64) {
    inner_ensure_general_form(this);
    au::adjust_range(keys(this), 0, keys_size(this), adj);
    inner_adjust_keys_first_child(this, adj);
}

/// `void ClusterNodeInner::adjust_keys_first_child(int64_t)`
#[export_name = "_ZN5realm16ClusterNodeInner23adjust_keys_first_childEl"]
pub unsafe extern "C-unwind" fn inner_adjust_keys_first_child(this: *mut u8, adj: i64) {
    let child_ref = get_child_ref(this, 0);
    let alloc = alloc_of(this);
    let child_header = translate(alloc, child_ref);
    let mem = MemRef { addr: child_header, r#ref: child_ref };
    if is_inner_from_header(child_header) {
        let mut sn = StackNode::new();
        let node = sn.inner(alloc, tree_top(this));
        set_parent(node, as_parent(this), S_FIRST_NODE_INDEX);
        inner_init(node, mem);
        inner_adjust_keys(node, adj);
    } else {
        let mut sn = StackNode::new();
        let node = sn.cluster(0, alloc, tree_top(this));
        set_parent(node, as_parent(this), S_FIRST_NODE_INDEX);
        cluster_init(node, mem);
        // Cluster::adjust_keys (inline)
        cluster_ensure_general_form(node);
        au::adjust_range(keys(node), 0, keys_size(node), adj);
    }
    au::set(keys(this), 0, 0);
}

/// `size_t ClusterNodeInner::erase(RowKey, CascadeState&)`
#[export_name = "_ZN5realm16ClusterNodeInner5eraseENS_11ClusterNode6RowKeyERNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn inner_erase(this: *mut u8, key: u64, state: *mut u8) -> usize {
    recurse_key(this, key, |erase_node, ci| {
        let f: unsafe extern "C-unwind" fn(*mut u8, u64, *mut u8) -> usize = core::mem::transmute(vf(erase_node, VS_ERASE));
        let erase_node_size = f(erase_node, ci.key, state);
        let is_leaf = v_is_leaf(erase_node);
        inner_set_tree_size(this, inner_get_tree_size(this).wrapping_sub(1));

        if erase_node_size == 0 {
            arr(erase_node).destroy_deep();

            inner_ensure_general_form(this);
            arr(this).erase(ci.ndx + S_FIRST_NODE_INDEX);
            au::erase(keys(this), ci.ndx);
            if ci.ndx == 0 && keys_size(this) > 0 {
                let first_offset = keys_get(this, 0) as i64;
                inner_adjust_keys_first_child(this, first_offset);
            }
        } else if erase_node_size < CLUSTER_NODE_SIZE / 2 && ci.ndx < inner_node_size(this).wrapping_sub(1) {
            let sibling_ndx = ci.ndx + 1;
            let alloc = alloc_of(this);
            let tree = tree_top(this);
            let mut l2 = StackNode::new();
            let l2p = l2.cluster(ci.offset, alloc, tree);
            let mut n2 = StackNode::new();
            let n2p = n2.inner(alloc, tree);
            let sibling_node = if is_leaf { l2p } else { n2p };
            set_parent(sibling_node, as_parent(this), sibling_ndx + S_FIRST_NODE_INDEX);
            node_init_from_parent(sibling_node);

            let combined_size = v_node_size(sibling_node).wrapping_add(erase_node_size);

            if combined_size < CLUSTER_NODE_SIZE * 3 / 4 {
                let key_adj: i64 = if keys_attached(this) {
                    keys_get(this, ci.ndx).wrapping_sub(keys_get(this, sibling_ndx)) as i64
                } else {
                    0i32.wrapping_sub(1i32.wrapping_shl(shift(this) as u32)) as i64
                };
                v_ensure_general_form(sibling_node);
                v_ensure_general_form(erase_node);
                v_move(sibling_node, 0, erase_node, key_adj);

                if !v_is_leaf(erase_node) {
                    inner_update_sub_tree_size(erase_node);
                }

                arr(sibling_node).destroy_deep();

                inner_ensure_general_form(this);
                arr(this).erase(sibling_ndx + S_FIRST_NODE_INDEX);
                au::erase(keys(this), sibling_ndx);
            }
        }

        inner_node_size(this)
    })
}

/// `void ClusterNodeInner::nullify_incoming_links(RowKey, CascadeState&)`
#[export_name = "_ZN5realm16ClusterNodeInner22nullify_incoming_linksENS_11ClusterNode6RowKeyERNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn inner_nullify_incoming_links(this: *mut u8, key: u64, state: *mut u8) {
    recurse_key(this, key, |node, ci| {
        let f: unsafe extern "C-unwind" fn(*mut u8, u64, *mut u8) = core::mem::transmute(vf(node, VS_NULLIFY_INCOMING_LINKS));
        f(node, ci.key, state)
    })
}

/// `void ClusterNodeInner::ensure_general_form()`
#[export_name = "_ZN5realm16ClusterNodeInner19ensure_general_formEv"]
pub unsafe extern "C-unwind" fn inner_ensure_general_form(this: *mut u8) {
    if !keys_attached(this) {
        let current_size = inner_node_size(this);
        let s = shift(this);
        au::create(keys(this), current_size, shl(current_size.wrapping_sub(1) as u64, s));
        arr(keys(this)).update_parent();
        for i in 0..current_size {
            au::set(keys(this), i, shl(i as u64, s));
        }
    }
}

/// `std::shared_ptr<ClusterNode> node = m_tree_top.get_node(this, i + 3);
/// node->insert_column(col)` / `remove_column(col)`. The unique_ptr converts to
/// a shared_ptr: a 24-byte `_Sp_counted_deleter` control block is allocated
/// after the node, and on release the node is deleted before the block.
unsafe fn for_each_child_shared(this: *mut u8, col: i64, slot: usize) {
    let sz = inner_node_size(this);
    for i in 0..sz {
        let mut up: *mut u8 = core::ptr::null_mut();
        tree_get_node(&mut up, tree_top(this), as_parent(this), i + S_FIRST_NODE_INDEX);
        let node = up;
        let guard = SharedNode { node, block: core::ptr::null_mut() };
        let mut guard = guard;
        if !node.is_null() {
            guard.block = operator_new(0x18);
        }
        let f: unsafe extern "C-unwind" fn(*mut u8, i64) = core::mem::transmute(vf(node, slot));
        f(node, col);
        drop(guard);
    }
}

/// Mirrors the shared_ptr release: delete the node (`_M_dispose`), then the
/// control block (`_M_destroy`).
struct SharedNode {
    node: *mut u8,
    block: *mut u8,
}
impl Drop for SharedNode {
    fn drop(&mut self) {
        unsafe {
            // shared_ptr(T*) deletes the pointer even when allocating the
            // control block throws (block still null).
            if !self.node.is_null() {
                v_delete(self.node);
            }
            if !self.block.is_null() {
                operator_delete(self.block, 0x18);
            }
        }
    }
}

#[export_name = "_ZN5realm16ClusterNodeInner13insert_columnENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn inner_insert_column(this: *mut u8, col: i64) {
    for_each_child_shared(this, col, VS_INSERT_COLUMN);
}

#[export_name = "_ZN5realm16ClusterNodeInner13remove_columnENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn inner_remove_column(this: *mut u8, col: i64) {
    for_each_child_shared(this, col, VS_REMOVE_COLUMN);
}

/// `size_t ClusterNodeInner::nb_columns() const`
#[export_name = "_ZNK5realm16ClusterNodeInner10nb_columnsEv"]
pub unsafe extern "C-unwind" fn inner_nb_columns(this: *const u8) -> usize {
    let r = get_child_ref(this, 0);
    let alloc = alloc_of(this);
    let header = translate(alloc, r);
    let child_is_leaf = !is_inner_from_header(header);
    let mem = MemRef { addr: header, r#ref: r };
    let mut sn = StackNode::new();
    if child_is_leaf {
        let leaf = sn.cluster(0, alloc, tree_top(this));
        cluster_init(leaf, mem);
        arr(leaf).size().wrapping_sub(1)
    } else {
        let node = sn.inner(alloc, tree_top(this));
        inner_init(node, mem);
        inner_nb_columns(node)
    }
}

/// `void ClusterNodeInner::add(ref_type, int64_t key_value = 0)`
#[export_name = "_ZN5realm16ClusterNodeInner3addEml"]
pub unsafe extern "C-unwind" fn inner_add(this: *mut u8, r: usize, key_value: i64) {
    if keys_attached(this) {
        au::add(keys(this), key_value as u64);
    } else if key_value as u64 != shl(inner_node_size(this) as u64, shift(this)) {
        inner_ensure_general_form(this);
        au::add(keys(this), key_value as u64);
    }
    arr(this).add(r as i64);
}

/// `bool ClusterNodeInner::get_leaf(RowKey, IteratorState&) const noexcept`
#[export_name = "_ZNK5realm16ClusterNodeInner8get_leafENS_11ClusterNode6RowKeyERNS1_13IteratorStateE"]
pub unsafe extern "C" fn inner_get_leaf(this: *const u8, key: u64, state: *mut u8) -> bool {
    let mut child_ndx;
    let s = shift(this);
    if keys_attached(this) {
        child_ndx = au::upper_bound(keys(this), key);
        if child_ndx > 0 {
            child_ndx -= 1;
        }
    } else {
        let max_ndx = inner_node_size(this).wrapping_sub(1);
        child_ndx = core::cmp::min(key.wrapping_shr(s as u32) as usize, max_ndx);
    }

    let sz = inner_node_size(this);
    let alloc = alloc_of(this);
    let leaf = *fld::<*mut u8>(state, IS_CURRENT_LEAF);
    while child_ndx < sz {
        let key_offset: u64 = if keys_attached(this) { keys_get(this, child_ndx) } else { shl(child_ndx as u64, s) };
        let new_key: u64 = if key_offset < key { key - key_offset } else { 0 };
        let ko = fld::<i64>(state, IS_KEY_OFFSET);
        *ko = (*ko).wrapping_add(key_offset as i64);

        let child_ref = get_child_ref(this, child_ndx);
        let child_header = translate(alloc, child_ref);
        let child_is_leaf = !is_inner_from_header(child_header);
        if child_is_leaf {
            cluster_init(leaf, MemRef { addr: child_header, r#ref: child_ref });
            set_offset(leaf, *ko as u64);
            let idx = cluster_lower_bound_key(leaf, new_key);
            *fld::<usize>(state, IS_CURRENT_INDEX) = idx;
            if idx < cluster_node_size(leaf) {
                return true;
            }
        } else {
            let mut sn = StackNode::new();
            let node = sn.inner(alloc, tree_top(this));
            inner_init(node, MemRef { addr: child_header, r#ref: child_ref });
            if inner_get_leaf(node, new_key, state) {
                return true;
            }
        }
        *ko = (*ko).wrapping_sub(key_offset as i64);
        child_ndx += 1;
    }
    false
}

/// `void ClusterNodeInner::move(size_t ndx, ClusterNode* new_node, int64_t key_adj)`
#[export_name = "_ZN5realm16ClusterNodeInner4moveEmPNS_11ClusterNodeEl"]
pub unsafe extern "C-unwind" fn inner_move(this: *mut u8, ndx: usize, new_node: *mut u8, key_adj: i64) {
    let mut i = ndx;
    while i < inner_node_size(this) {
        arr(new_node).add(get_child_ref(this, i) as i64);
        i += 1;
    }
    let mut i = ndx;
    while i < keys_size(this) {
        au::add(keys(new_node), keys_get(this, i).wrapping_sub(key_adj as u64));
        i += 1;
    }
    arr(this).truncate(ndx + S_FIRST_NODE_INDEX);
    if keys_attached(this) {
        au::truncate(keys(this), ndx);
    }
}

/// `size_t ClusterNodeInner::update_sub_tree_size()`
#[export_name = "_ZN5realm16ClusterNodeInner20update_sub_tree_sizeEv"]
pub unsafe extern "C-unwind" fn inner_update_sub_tree_size(this: *mut u8) -> usize {
    let mut sub_tree_size: usize = 0;
    let sz = inner_node_size(this);
    let alloc = alloc_of(this);
    let mut i: u32 = 0;
    while (i as usize) < sz {
        let r = get_child_ref(this, i as usize);
        let header = translate(alloc, r);
        if !is_inner_from_header(header) {
            sub_tree_size = sub_tree_size.wrapping_add(cluster_node_size_from_header(alloc, header));
        } else {
            sub_tree_size = sub_tree_size.wrapping_add((array_get_from_header(header, S_SUB_TREE_SIZE) as usize) >> 1);
        }
        i = i.wrapping_add(1);
    }
    inner_set_tree_size(this, sub_tree_size);
    sub_tree_size
}

/// `bool ClusterNodeInner::traverse(TraverseFunction, int64_t) const`
#[export_name = "_ZNK5realm16ClusterNodeInner8traverseENS_4util11FunctionRefIFNS_15IteratorControlEPKNS_7ClusterEEEEl"]
pub unsafe extern "C-unwind" fn inner_traverse(this: *const u8, fobj: *mut u8, fcb: *const (), key_offset: i64) -> bool {
    let sz = inner_node_size(this);
    let alloc = alloc_of(this);
    let mut i: u32 = 0;
    while (i as usize) < sz {
        let r = get_child_ref(this, i as usize);
        let header = translate(alloc, r);
        let mem = MemRef { addr: header, r#ref: r };
        let base: u64 = if keys_attached(this) { keys_get(this, i as usize) } else { shl(i as u64, shift(this)) };
        let offs = (base as i64).wrapping_add(key_offset);
        let mut sn = StackNode::new();
        if !is_inner_from_header(header) {
            let leaf = sn.cluster(offs as u64, alloc, tree_top(this));
            cluster_init(leaf, mem);
            let cb: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> i32 = core::mem::transmute(fcb);
            if cb(fobj, leaf) == 1 {
                return true;
            }
        } else {
            let node = sn.inner(alloc, tree_top(this));
            inner_init(node, mem);
            if inner_traverse(node, fobj, fcb, offs) {
                return true;
            }
        }
        i = i.wrapping_add(1);
    }
    false
}

/// `void ClusterNodeInner::update(UpdateFunction, int64_t)`
#[export_name = "_ZN5realm16ClusterNodeInner6updateENS_4util11FunctionRefIFvPNS_7ClusterEEEEl"]
pub unsafe extern "C-unwind" fn inner_update(this: *mut u8, fobj: *mut u8, fcb: *const (), key_offset: i64) {
    let sz = inner_node_size(this);
    let alloc = alloc_of(this);
    let mut i: u32 = 0;
    while (i as usize) < sz {
        let r = get_child_ref(this, i as usize);
        let header = translate(alloc, r);
        let mem = MemRef { addr: header, r#ref: r };
        let base: u64 = if keys_attached(this) { keys_get(this, i as usize) } else { shl(i as u64, shift(this)) };
        let offs = (base as i64).wrapping_add(key_offset);
        let mut sn = StackNode::new();
        if !is_inner_from_header(header) {
            let leaf = sn.cluster(offs as u64, alloc, tree_top(this));
            cluster_init(leaf, mem);
            set_parent(leaf, as_parent(this), i as usize + S_FIRST_NODE_INDEX);
            let cb: unsafe extern "C-unwind" fn(*mut u8, *mut u8) = core::mem::transmute(fcb);
            cb(fobj, leaf);
        } else {
            let node = sn.inner(alloc, tree_top(this));
            inner_init(node, mem);
            set_parent(node, as_parent(this), i as usize + S_FIRST_NODE_INDEX);
            inner_update(node, fobj, fcb, offs);
        }
        i = i.wrapping_add(1);
    }
}

/// `int64_t ClusterNodeInner::get_last_key_value() const`
#[export_name = "_ZNK5realm16ClusterNodeInner18get_last_key_valueEv"]
pub unsafe extern "C-unwind" fn inner_get_last_key_value(this: *const u8) -> i64 {
    let last_ndx = inner_node_size(this).wrapping_sub(1);
    let r = get_child_ref(this, last_ndx);
    let alloc = alloc_of(this);
    let header = translate(alloc, r);
    let mem = MemRef { addr: header, r#ref: r };
    let offset: i64 = if keys_attached(this) { keys_get(this, last_ndx) as i64 } else { shl(last_ndx as u64, shift(this)) as i64 };
    let mut sn = StackNode::new();
    if !is_inner_from_header(header) {
        let leaf = sn.cluster(offset as u64, alloc, tree_top(this));
        cluster_init(leaf, mem);
        // Cluster::get_last_key_value (inline)
        let lsz = cluster_node_size(leaf);
        let last = if lsz != 0 { keys_get(leaf, lsz - 1) as i64 } else { -1 };
        offset.wrapping_add(last)
    } else {
        let node = sn.inner(alloc, tree_top(this));
        inner_init(node, mem);
        offset.wrapping_add(inner_get_last_key_value(node))
    }
}

/// `void ClusterNodeInner::dump_objects(int64_t, std::string) const` — the
/// debug printer: writes the tree layout to `std::cout`.
#[export_name = "_ZNK5realm16ClusterNodeInner12dump_objectsElNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn inner_dump_objects(this: *const u8, key_offset: i64, lead: *mut u8) {
    dump::dump_inner(this, key_offset, lead);
}

// ---------------------------------------------------------------------------
// ClusterTree
// ---------------------------------------------------------------------------

#[inline]
unsafe fn ct_alloc(this: *const u8) -> *mut u8 {
    *fld::<*mut u8>(this, CT_M_ALLOC)
}
#[inline]
unsafe fn ct_owner(this: *const u8) -> *mut u8 {
    *fld::<*mut u8>(this, CT_M_OWNER)
}
#[inline]
unsafe fn ct_root(this: *const u8) -> *mut u8 {
    *fld::<*mut u8>(this, CT_M_ROOT)
}
#[inline]
unsafe fn ct_size(this: *const u8) -> usize {
    *fld::<usize>(this, CT_M_SIZE)
}
#[inline]
unsafe fn bump_content_version(this: *const u8) {
    (*fld::<AtomicU64>(ct_alloc(this), ALLOC_CONTENT_VERSION)).fetch_add(1, Ordering::AcqRel);
}
#[inline]
unsafe fn bump_storage_version(this: *const u8) {
    (*fld::<AtomicU64>(ct_alloc(this), ALLOC_STORAGE_VERSION)).fetch_add(1, Ordering::AcqRel);
}
#[inline]
unsafe fn get_instance_version(this: *const u8) -> u64 {
    (*fld::<AtomicU64>(ct_alloc(this), ALLOC_INSTANCE_VERSION)).load(Ordering::Relaxed)
}
/// `Allocator::get_storage_version(uint64_t instance_version)` (inline)
#[inline]
unsafe fn get_storage_version(this: *const u8, inst: u64) -> u64 {
    let a = ct_alloc(this);
    if inst != (*fld::<AtomicU64>(a, ALLOC_INSTANCE_VERSION)).load(Ordering::SeqCst) {
        throw_stale_accessor(b"Stale accessor version");
    }
    (*fld::<AtomicU64>(a, ALLOC_STORAGE_VERSION)).load(Ordering::Acquire)
}
/// `Table::get_repl()` (inline): `*m_repl`
#[inline]
unsafe fn table_get_repl(t: *const u8) -> *mut u8 {
    **fld::<*const *mut u8>(t, TABLE_M_REPL)
}
/// `Table::m_leaf_ndx2spec_ndx[idx]`
#[inline]
unsafe fn leaf_ndx2spec_ndx(t: *const u8, idx: u32) -> usize {
    let v = *fld::<*const usize>(t, TABLE_M_LEAF_NDX2SPEC_NDX);
    *v.add(idx as usize)
}
#[inline]
unsafe fn repl_remove_object(repl: *mut u8, table: *const u8, key: i64) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i64) = core::mem::transmute(vf(repl, VS_REPL_REMOVE_OBJECT));
    f(repl, table, key)
}

/// `ClusterTree(Table* owner, Allocator& alloc, size_t top_position_for_cluster_tree)`
#[export_name = "_ZN5realm11ClusterTreeC1EPNS_5TableERNS_9AllocatorEm"]
pub unsafe extern "C" fn tree_c1(this: *mut u8, owner: *mut u8, alloc: *mut u8, top_pos: usize) {
    *fld::<*const u8>(this, 0) = (&raw const CLUSTER_TREE_VTABLE).cast::<u8>().add(0x10);
    *fld::<*mut u8>(this, CT_M_ALLOC) = alloc;
    *fld::<*mut u8>(this, CT_M_OWNER) = owner;
    *fld::<usize>(this, CT_M_TOP_POSITION) = top_pos;
    *fld::<*mut u8>(this, CT_M_ROOT) = core::ptr::null_mut();
    *fld::<usize>(this, CT_M_SIZE) = 0;
}
#[export_name = "_ZN5realm11ClusterTreeC2EPNS_5TableERNS_9AllocatorEm"]
pub unsafe extern "C" fn tree_c2(this: *mut u8, owner: *mut u8, alloc: *mut u8, top_pos: usize) {
    tree_c1(this, owner, alloc, top_pos)
}

/// `~ClusterTree()`: the `m_root` unique_ptr deletes the root accessor.
#[export_name = "_ZN5realm11ClusterTreeD1Ev"]
pub unsafe extern "C" fn tree_d1(this: *mut u8) {
    *fld::<*const u8>(this, 0) = (&raw const CLUSTER_TREE_VTABLE).cast::<u8>().add(0x10);
    let root = ct_root(this);
    if !root.is_null() {
        v_delete(root);
    }
}
#[export_name = "_ZN5realm11ClusterTreeD2Ev"]
pub unsafe extern "C" fn tree_d2(this: *mut u8) {
    tree_d1(this)
}
#[export_name = "_ZN5realm11ClusterTreeD0Ev"]
pub unsafe extern "C" fn tree_d0(this: *mut u8) {
    tree_d1(this);
    operator_delete(this, CT_SIZE);
}

/// `parent->get_child_ref(ndx)` on an `ArrayParent*`.
#[inline]
unsafe fn parent_get_child_ref(parent: *mut u8, ndx: usize) -> usize {
    let f: unsafe extern "C" fn(*mut u8, usize) -> usize = core::mem::transmute(vf(parent, VS_AP_GET_CHILD_REF));
    f(parent, ndx)
}

/// `std::make_unique<Cluster>(0, m_alloc, *this)` / `<ClusterNodeInner>(m_alloc, *this)`
unsafe fn make_node(tree: *mut u8, leaf: bool) -> *mut u8 {
    if leaf {
        let p = operator_new(CLUSTER_SIZE);
        construct_cluster(p, 0, ct_alloc(tree), tree);
        p
    } else {
        let p = operator_new(INNER_SIZE);
        construct_inner(p, ct_alloc(tree), tree);
        p
    }
}

/// Deletes the node held by a local `unique_ptr<ClusterNode>` on unwind.
struct UniqueNode(*mut u8);
impl Drop for UniqueNode {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { v_delete(self.0) }
        }
    }
}
impl UniqueNode {
    fn release(&mut self) -> *mut u8 {
        core::mem::replace(&mut self.0, core::ptr::null_mut())
    }
}

/// `std::unique_ptr<ClusterNode> ClusterTree::create_root_from_parent(ArrayParent*, size_t)`
#[export_name = "_ZN5realm11ClusterTree23create_root_from_parentEPNS_11ArrayParentEm"]
pub unsafe extern "C-unwind" fn tree_create_root_from_parent(
    ret: *mut *mut u8,
    this: *mut u8,
    parent: *mut u8,
    ndx_in_parent: usize,
) -> *mut *mut u8 {
    let r = parent_get_child_ref(parent, ndx_in_parent);
    if r == 0 {
        *ret = core::ptr::null_mut();
        return ret;
    }
    let mem = MemRef { addr: translate(ct_alloc(this), r), r#ref: r };
    let is_leaf = !is_inner_from_header(mem.addr);

    let root = ct_root(this);
    let can_reuse_root_accessor = !root.is_null() && v_is_leaf(root) == is_leaf;
    if can_reuse_root_accessor {
        v_init(root, mem);
        *fld::<*mut u8>(this, CT_M_ROOT) = core::ptr::null_mut();
        *ret = root;
        return ret;
    }

    let mut new_root = UniqueNode(make_node(this, is_leaf));
    v_init(new_root.0, mem);
    set_parent(new_root.0, parent, ndx_in_parent);
    *ret = new_root.release();
    ret
}

/// `std::unique_ptr<ClusterNode> ClusterTree::get_node(ArrayParent*, size_t) const`
#[export_name = "_ZNK5realm11ClusterTree8get_nodeEPNS_11ArrayParentEm"]
pub unsafe extern "C-unwind" fn tree_get_node(
    ret: *mut *mut u8,
    this: *mut u8,
    parent: *mut u8,
    ndx_in_parent: usize,
) -> *mut *mut u8 {
    let r = parent_get_child_ref(parent, ndx_in_parent);
    let child_header = translate(ct_alloc(this), r);
    let child_is_leaf = !is_inner_from_header(child_header);
    let mut node = UniqueNode(make_node(this, child_is_leaf));
    v_init(node.0, MemRef { addr: child_header, r#ref: r });
    set_parent(node.0, parent, ndx_in_parent);
    *ret = node.release();
    ret
}

/// `void ClusterTree::replace_root(std::unique_ptr<ClusterNode>)` — the
/// argument is the caller's unique_ptr temporary (passed by address).
#[export_name = "_ZN5realm11ClusterTree12replace_rootESt10unique_ptrINS_11ClusterNodeESt14default_deleteIS2_EE"]
pub unsafe extern "C-unwind" fn tree_replace_root(this: *mut u8, new_root: *mut *mut u8) {
    let nr = *new_root;
    let root = ct_root(this);
    if nr != root {
        set_parent(nr, arr(root).parent(), arr(root).ndx_in_parent());
        arr(nr).update_parent();
        *new_root = core::ptr::null_mut();
        *fld::<*mut u8>(this, CT_M_ROOT) = nr;
        if !root.is_null() {
            v_delete(root);
        }
    }
}

/// Calls `replace_root(std::move(node))` and destroys the temporary.
unsafe fn replace_root_with(this: *mut u8, node: *mut u8) {
    let mut tmp = UniqueNode(node);
    tree_replace_root(this, &mut tmp.0);
}

/// `std::unique_ptr<ClusterNode> ClusterTree::get_root_from_parent()` (virtual)
#[export_name = "_ZN5realm11ClusterTree20get_root_from_parentEv"]
pub unsafe extern "C-unwind" fn tree_get_root_from_parent(ret: *mut *mut u8, this: *mut u8) -> *mut *mut u8 {
    let owner = ct_owner(this);
    tree_create_root_from_parent(ret, this, owner.add(TABLE_M_TOP_PARENT), *fld::<usize>(this, CT_M_TOP_POSITION))
}

/// `m_root = <unique_ptr temporary>` (move assignment: the old root is deleted).
unsafe fn assign_root(this: *mut u8, mut tmp: UniqueNode) {
    let new = tmp.release();
    let old = ct_root(this);
    *fld::<*mut u8>(this, CT_M_ROOT) = new;
    if !old.is_null() {
        v_delete(old);
    }
}

/// `bool ClusterTree::init_from_parent()`
#[export_name = "_ZN5realm11ClusterTree16init_from_parentEv"]
pub unsafe extern "C-unwind" fn tree_init_from_parent(this: *mut u8) -> bool {
    let mut up: *mut u8 = core::ptr::null_mut();
    let f: unsafe extern "C-unwind" fn(*mut *mut u8, *mut u8) -> *mut *mut u8 =
        core::mem::transmute(vf(this, VS_CT_GET_ROOT_FROM_PARENT));
    f(&mut up, this);
    assign_root(this, UniqueNode(up));
    let root = ct_root(this);
    if !root.is_null() {
        *fld::<usize>(this, CT_M_SIZE) = v_get_tree_size(root);
        return true;
    }
    *fld::<usize>(this, CT_M_SIZE) = 0;
    false
}

/// `void ClusterTree::update_from_parent() noexcept`
#[export_name = "_ZN5realm11ClusterTree18update_from_parentEv"]
pub unsafe extern "C" fn tree_update_from_parent(this: *mut u8) {
    let root = ct_root(this);
    let f: unsafe extern "C" fn(*mut u8) = core::mem::transmute(vf(root, VS_UPDATE_FROM_PARENT));
    f(root);
    *fld::<usize>(this, CT_M_SIZE) = v_get_tree_size(root);
}

/// `void ClusterTree::insert_fast(ObjKey, const FieldValues&, ClusterNode::State&)`
#[export_name = "_ZN5realm11ClusterTree11insert_fastENS_6ObjKeyERKNS_11FieldValuesERNS_11ClusterNode5StateE"]
pub unsafe extern "C-unwind" fn tree_insert_fast(this: *mut u8, k: i64, init_values: *const u8, state: *mut u8) {
    let root = ct_root(this);
    let f: unsafe extern "C-unwind" fn(*mut u8, u64, *const u8, *mut u8) -> usize = core::mem::transmute(vf(root, VS_INSERT));
    let new_sibling_ref = f(root, k as u64, init_values, state);
    if new_sibling_ref != 0 {
        let mut new_root = UniqueNode(operator_new(INNER_SIZE));
        construct_inner(new_root.0, alloc_of(root), this);
        let dfn: unsafe extern "C" fn(*const u8) -> i32 = core::mem::transmute(vf(root, VS_GET_SUB_TREE_DEPTH));
        inner_create(new_root.0, dfn(root).wrapping_add(1));
        inner_add(new_root.0, arr(root).r#ref(), 0);
        inner_add(new_root.0, new_sibling_ref, *fld::<i64>(state, ST_SPLIT_KEY));
        inner_update_sub_tree_size(new_root.0);
        replace_root_with(this, new_root.release());
    }
    *fld::<usize>(this, CT_M_SIZE) += 1;
}

/// `Obj ClusterTree::insert(ObjKey, const FieldValues&)`
#[export_name = "_ZN5realm11ClusterTree6insertENS_6ObjKeyERKNS_11FieldValuesE"]
pub unsafe extern "C-unwind" fn tree_insert(ret: *mut u8, this: *mut u8, k: i64, init_values: *const u8) -> *mut u8 {
    // ClusterNode::State state;  (split_key indeterminate, mem {0,0}, index npos)
    let mut state = [0u64, 0, 0, NPOS as u64];
    let sp = state.as_mut_ptr().cast::<u8>();
    tree_insert_fast(this, k, init_values, sp);
    let owner = ct_owner(this);
    table_update_indexes(owner, k, init_values);

    bump_content_version(this);
    bump_storage_version(this);

    let repl = table_get_repl(owner);
    if !repl.is_null() {
        let pk_col = table_get_primary_key_column(owner);
        let begin = *fld::<*const u8>(init_values, 0);
        let end = *fld::<*const u8>(init_values, 8);
        let mut v = begin;
        while v != end {
            let col = *fld::<i64>(v, FV_COL_KEY);
            if col != pk_col {
                let value = *fld::<MixedVal>(v, FV_VALUE);
                let is_default = *fld::<u8>(v, FV_IS_DEFAULT) as i32;
                let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i64, i64, MixedVal, i32) =
                    core::mem::transmute(vf(repl, VS_REPL_SET));
                f(repl, owner, col, k, value, is_default + INSTR_SET);
            }
            v = v.add(FV_SIZE);
        }
    }

    let tr = tree_get_table_ref(this);
    obj_c1(ret, tr.ptr, tr.ver, state[1] as *mut u8, state[2] as usize, k, state[3] as usize);
    ret
}

/// `bool ClusterTree::is_valid(ObjKey) const noexcept`
#[export_name = "_ZNK5realm11ClusterTree8is_validENS_6ObjKeyE"]
pub unsafe extern "C" fn tree_is_valid(this: *const u8, k: i64) -> bool {
    if ct_size(this) == 0 {
        return false;
    }
    let mut state = [0u64, 0, 0, NPOS as u64];
    let root = ct_root(this);
    let f: unsafe extern "C" fn(*const u8, u64, *mut u8) -> bool = core::mem::transmute(vf(root, VS_TRY_GET));
    f(root, k as u64, state.as_mut_ptr().cast())
}

/// `ClusterNode::State ClusterTree::try_get(ObjKey) const noexcept`
#[export_name = "_ZNK5realm11ClusterTree7try_getENS_6ObjKeyE"]
pub unsafe extern "C" fn tree_try_get(ret: *mut u8, this: *const u8, k: i64) -> *mut u8 {
    let st = ret.cast::<u64>();
    *st.add(1) = 0;
    *st.add(2) = 0;
    *st.add(3) = NPOS as u64;
    let found = if k != NULL_KEY {
        let root = ct_root(this);
        let f: unsafe extern "C" fn(*const u8, u64, *mut u8) -> bool = core::mem::transmute(vf(root, VS_TRY_GET));
        f(root, k as u64, ret)
    } else {
        false
    };
    if !found {
        *st.add(3) = NPOS as u64;
    }
    ret
}

/// `ClusterNode::State ClusterTree::get(size_t ndx, ObjKey& k) const`
#[export_name = "_ZNK5realm11ClusterTree3getEmRNS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn tree_get(ret: *mut u8, this: *const u8, ndx: usize, k: *mut i64) -> *mut u8 {
    if ndx >= ct_size(this) {
        throw_invalidated_object();
    }
    let st = ret.cast::<u64>();
    *st.add(1) = 0;
    *st.add(2) = 0;
    *st.add(3) = NPOS as u64;
    let root = ct_root(this);
    let f: unsafe extern "C-unwind" fn(*const u8, usize, *mut u8) -> i64 = core::mem::transmute(vf(root, VS_GET));
    *k = f(root, ndx, ret);
    ret
}

/// `throw Exception(ErrorCodes::InvalidatedObject, "Object was deleted")`
unsafe fn throw_invalidated_object() -> ! {
    use crate::exceptions::Exception;
    let msg = b"Object was deleted";
    let pe = PendingException::new(L::Exception_SIZE);
    crate::exceptions::exception_c1(pe.ptr(), crate::error_codes::code::InvalidatedObject, msg.len(), msg.as_ptr());
    pe.throw(Exception::TI.as_ptr().cast(), exception_d1)
}
unsafe extern "C" fn exception_d1(this: *mut u8) {
    crate::exceptions::Exception::d1(this)
}

/// `size_t ClusterTree::get_ndx(ObjKey) const noexcept`
#[export_name = "_ZNK5realm11ClusterTree7get_ndxENS_6ObjKeyE"]
pub unsafe extern "C" fn tree_get_ndx(this: *const u8, k: i64) -> usize {
    let root = ct_root(this);
    let f: unsafe extern "C" fn(*const u8, u64, usize) -> usize = core::mem::transmute(vf(root, VS_GET_NDX));
    f(root, k as u64, 0)
}

/// `void ClusterTree::erase(ObjKey, CascadeState&)`
#[export_name = "_ZN5realm11ClusterTree5eraseENS_6ObjKeyERNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn tree_erase(this: *mut u8, k: i64, state: *mut u8) {
    let owner = ct_owner(this);
    if k > -2 && !owner.is_null() {
        let repl = table_get_repl(owner);
        if !repl.is_null() {
            repl_remove_object(repl, owner, k);
        }
    }
    table_free_local_id_after_hash_collision(owner, k);
    table_erase_from_search_indexes(owner, k);

    let root = ct_root(this);
    let f: unsafe extern "C-unwind" fn(*mut u8, u64, *mut u8) -> usize = core::mem::transmute(vf(root, VS_ERASE));
    let mut root_size = f(root, k as u64, state);

    bump_content_version(this);
    bump_storage_version(this);
    *fld::<usize>(this, CT_M_SIZE) = ct_size(this).wrapping_sub(1);
    loop {
        let node = ct_root(this);
        if v_is_leaf(node) || root_size != 1 {
            break;
        }
        // node->return_and_clear_first_child()
        let mut up: *mut u8 = core::ptr::null_mut();
        tree_get_node(&mut up, tree_top(node), as_parent(node), S_FIRST_NODE_INDEX);
        let mut new_root = UniqueNode(up);
        arr(node).set(S_FIRST_NODE_INDEX, 0);
        arr(node).destroy_deep();

        replace_root_with(this, new_root.release());
        root_size = v_node_size(ct_root(this));
    }
}

/// `bool ClusterTree::get_leaf(ObjKey, ClusterNode::IteratorState&) const noexcept`
#[export_name = "_ZNK5realm11ClusterTree8get_leafENS_6ObjKeyERNS_11ClusterNode13IteratorStateE"]
pub unsafe extern "C" fn tree_get_leaf(this: *const u8, key: i64, state: *mut u8) -> bool {
    iterator_state_clear(state);
    let root = ct_root(this);
    if v_is_leaf(root) {
        let leaf = *fld::<*mut u8>(state, IS_CURRENT_LEAF);
        *fld::<i64>(state, IS_KEY_OFFSET) = 0;
        cluster_init(leaf, arr(root).get_mem());
        set_offset(leaf, 0);
        let idx = cluster_lower_bound_key(root, key as u64);
        *fld::<usize>(state, IS_CURRENT_INDEX) = idx;
        idx < cluster_node_size(leaf)
    } else {
        inner_get_leaf(root, key as u64, state)
    }
}

/// `bool ClusterTree::traverse(TraverseFunction) const`
#[export_name = "_ZNK5realm11ClusterTree8traverseENS_4util11FunctionRefIFNS_15IteratorControlEPKNS_7ClusterEEEE"]
pub unsafe extern "C-unwind" fn tree_traverse(this: *const u8, fobj: *mut u8, fcb: *const ()) -> bool {
    let root = ct_root(this);
    if v_is_leaf(root) {
        let cb: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> i32 = core::mem::transmute(fcb);
        cb(fobj, root) == 1
    } else {
        inner_traverse(root, fobj, fcb, 0)
    }
}

/// `void ClusterTree::update(UpdateFunction)`
#[export_name = "_ZN5realm11ClusterTree6updateENS_4util11FunctionRefIFvPNS_7ClusterEEEE"]
pub unsafe extern "C-unwind" fn tree_update(this: *mut u8, fobj: *mut u8, fcb: *const ()) {
    let root = ct_root(this);
    if v_is_leaf(root) {
        let cb: unsafe extern "C-unwind" fn(*mut u8, *mut u8) = core::mem::transmute(fcb);
        cb(fobj, root);
    } else {
        inner_update(root, fobj, fcb, 0);
    }
}

/// `void ClusterTree::set_spec(ArrayPayload&, ColKey::Idx) const`
#[export_name = "_ZNK5realm11ClusterTree8set_specERNS_12ArrayPayloadENS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn tree_set_spec(this: *const u8, arr_payload: *mut u8, col_ndx: u32) {
    let owner = ct_owner(this);
    if !owner.is_null() {
        let spec_ndx = leaf_ndx2spec_ndx(owner, col_ndx);
        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize) = core::mem::transmute(vf(arr_payload, 0x30));
        f(arr_payload, owner.add(TABLE_M_SPEC), spec_ndx);
    }
}

/// `TableRef ClusterTree::get_table_ref() const`: `m_owner->m_own_ref`
#[export_name = "_ZNK5realm11ClusterTree13get_table_refEv"]
pub unsafe extern "C" fn tree_get_table_ref(this: *const u8) -> TRef {
    *fld::<TRef>(ct_owner(this), TABLE_M_OWN_REF)
}

/// `void ClusterTree::verify() const` — empty without `REALM_DEBUG`.
#[export_name = "_ZNK5realm11ClusterTree6verifyEv"]
pub unsafe extern "C" fn tree_verify(_this: *const u8) {}

/// `void ClusterTree::nullify_incoming_links(ObjKey, CascadeState&)`
#[export_name = "_ZN5realm11ClusterTree22nullify_incoming_linksENS_6ObjKeyERNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn tree_nullify_incoming_links(this: *mut u8, key: i64, state: *mut u8) {
    let root = ct_root(this);
    let f: unsafe extern "C-unwind" fn(*mut u8, u64, *mut u8) = core::mem::transmute(vf(root, VS_NULLIFY_INCOMING_LINKS));
    f(root, key as u64, state)
}

/// `bool ClusterTree::is_string_enum_type(ColKey::Idx) const`
#[export_name = "_ZNK5realm11ClusterTree19is_string_enum_typeENS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn tree_is_string_enum_type(this: *const u8, col_ndx: u32) -> bool {
    let owner = ct_owner(this);
    let spec_ndx = leaf_ndx2spec_ndx(owner, col_ndx);
    spec_is_string_enum_type(owner.add(TABLE_M_SPEC), spec_ndx)
}

/// `void ClusterTree::clear(CascadeState&)`
#[export_name = "_ZN5realm11ClusterTree5clearERNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn tree_clear(this: *mut u8, state: *mut u8) {
    let owner = ct_owner(this);
    table_clear_indexes(owner);

    if !(*fld::<*const u8>(state, L::CascadeState_m_group)).is_null() {
        tree_remove_all_links(this, state);
    }

    let repl = table_get_repl(owner);
    if !repl.is_null() {
        struct Ctx {
            repl: *mut u8,
            tree: *mut u8,
        }
        unsafe extern "C-unwind" fn cb(obj: *mut u8, cluster: *const u8) -> i32 {
            let ctx = &*(obj as *const Ctx);
            let sz = cluster_node_size(cluster);
            for i in 0..sz {
                repl_remove_object(ctx.repl, ct_owner(ctx.tree), get_real_key(cluster, i));
            }
            0
        }
        let mut ctx = Ctx { repl, tree: this };
        tree_traverse(this, (&raw mut ctx).cast(), cb as *const ());
    }

    let root = ct_root(this);
    arr(root).destroy_deep();

    let mut leaf = UniqueNode(operator_new(CLUSTER_SIZE));
    construct_cluster(leaf.0, 0, alloc_of(root), this);
    cluster_create(leaf.0);
    replace_root_with(this, leaf.release());

    bump_content_version(this);
    bump_storage_version(this);

    *fld::<usize>(this, CT_M_SIZE) = 0;
}

/// Destroys a stack C++ object through its out-of-line destructor when it goes
/// out of scope (including on unwind).
struct Dtor {
    p: *mut u8,
    d: unsafe extern "C-unwind" fn(*mut u8),
}
impl Drop for Dtor {
    fn drop(&mut self) {
        unsafe { (self.d)(self.p) }
    }
}

/// `void ClusterTree::enumerate_string_column(ColKey)`
#[export_name = "_ZN5realm11ClusterTree23enumerate_string_columnENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn tree_enumerate_string_column(this: *mut u8, col_key: i64) {
    let alloc = ct_alloc(this);

    let mut keys_buf = [0u64; L::ArrayString_SIZE / 8];
    let mut leaf_buf = [0u64; L::ArrayString_SIZE / 8];
    let keys_p = keys_buf.as_mut_ptr().cast::<u8>();
    let leaf_p = leaf_buf.as_mut_ptr().cast::<u8>();
    array_string_c1(keys_p, alloc);
    let _kd = Dtor { p: keys_p, d: array_string_d1 };
    array_string_c1(leaf_p, alloc);
    let _ld = Dtor { p: leaf_p, d: array_string_d1 };
    array_string_create(keys_p);

    struct Collect {
        col_key: i64,
        leaf: *mut u8,
        keys: *mut u8,
    }
    unsafe extern "C-unwind" fn collect_strings(obj: *mut u8, cluster: *const u8) -> i32 {
        let c = &*(obj as *const Collect);
        cluster_init_leaf(cluster, c.col_key, c.leaf);
        let sz = array_string_size(c.leaf);
        let mut key_size = array_string_size(c.keys);
        for i in 0..sz {
            let v = array_string_get(c.leaf, i);
            let pos = array_string_lower_bound(c.keys, v.data, v.size);
            if pos == key_size || !string_data_eq(array_string_get(c.keys, pos), v) {
                array_string_insert(c.keys, pos, v.data, v.size);
                key_size += 1;
            }
        }
        0
    }
    struct Upgrade {
        col_key: i64,
        keys: *mut u8,
    }
    unsafe extern "C-unwind" fn upgrade(obj: *mut u8, cluster: *mut u8) {
        let u = &*(obj as *const Upgrade);
        cluster_upgrade_string_to_enum(cluster, u.col_key, u.keys);
    }

    let mut collect = Collect { col_key, leaf: leaf_p, keys: keys_p };
    let mut upg = Upgrade { col_key, keys: keys_p };

    tree_traverse(this, (&raw mut collect).cast(), collect_strings as *const ());

    let owner = ct_owner(this);
    let spec_ndx = leaf_ndx2spec_ndx(owner, (col_key as u64 & 0xffff) as u32);
    let keys_arr = *fld::<*const u8>(keys_p, L::ArrayString_m_arr);
    spec_upgrade_string_to_enum(owner.add(TABLE_M_SPEC), spec_ndx, *fld::<usize>(keys_arr, L::Array_m_ref));

    tree_update(this, (&raw mut upg).cast(), upgrade as *const ());
}

/// `StringData::operator==` (inline): sizes equal, both null or both non-null,
/// then the bytes.
#[inline]
unsafe fn string_data_eq(a: StrData, b: StrData) -> bool {
    a.size == b.size
        && a.data.is_null() == b.data.is_null()
        && (a.size == 0 || core::slice::from_raw_parts(a.data, a.size) == core::slice::from_raw_parts(b.data, b.size))
}

// ---------------------------------------------------------------------------
// remove_all_links
// ---------------------------------------------------------------------------

pub(crate) mod links;
pub use links::tree_remove_all_links;

// ---------------------------------------------------------------------------
// ClusterTree::Iterator
// ---------------------------------------------------------------------------

#[inline]
unsafe fn it_tree(it: *const u8) -> *mut u8 {
    *fld::<*mut u8>(it, IT_TREE)
}
#[inline]
unsafe fn it_leaf(it: *const u8) -> *mut u8 {
    it.add(IT_LEAF).cast_mut()
}
#[inline]
unsafe fn it_state(it: *const u8) -> *mut u8 {
    it.add(IT_STATE).cast_mut()
}
#[inline]
unsafe fn it_current_index(it: *const u8) -> *mut usize {
    fld::<usize>(it, IT_STATE + IS_CURRENT_INDEX)
}

/// The member initialisers shared by both constructors (everything but
/// `m_key`, `m_leaf_invalid` and `m_position`).
unsafe fn iterator_init_members(it: *mut u8, tree: *mut u8) {
    *fld::<*mut u8>(it, IT_TREE) = tree;
    *fld::<u64>(it, IT_STORAGE_VERSION) = u64::MAX;
    construct_cluster(it_leaf(it), 0, ct_alloc(tree), tree);
    *fld::<*mut u8>(it, IT_STATE + IS_CURRENT_LEAF) = it_leaf(it);
    *fld::<i64>(it, IT_STATE + IS_KEY_OFFSET) = 0;
    *it_current_index(it) = 0;
    *fld::<u64>(it, IT_INSTANCE_VERSION) = get_instance_version(tree);
    *fld::<i64>(it, IT_KEY) = NULL_KEY;
    *fld::<usize>(it, IT_LEAF_START_POS) = usize::MAX;
    // Obj m_obj; (default constructed)
    let o = it.add(IT_OBJ);
    *fld::<u64>(o, 0x00) = 0;
    *fld::<u64>(o, 0x08) = 0;
    *fld::<i64>(o, 0x10) = NULL_KEY;
    *fld::<u64>(o, 0x18) = 0;
    *fld::<u64>(o, 0x20) = 0;
    *fld::<u64>(o, 0x28) = u64::MAX;
    *fld::<u64>(o, 0x30) = u64::MAX;
    *fld::<u32>(o, 0x38) = 0;
    *fld::<u8>(o, 0x3c) = 0;
}

/// `ClusterTree::Iterator::Iterator(const ClusterTree&, size_t ndx)`
#[export_name = "_ZN5realm11ClusterTree8IteratorC1ERKS0_m"]
pub unsafe extern "C-unwind" fn iterator_c1(it: *mut u8, t: *mut u8, ndx: usize) {
    iterator_init_members(it, t);
    *fld::<u8>(it, IT_LEAF_INVALID) = 0;
    *fld::<usize>(it, IT_POSITION) = ndx;
    let sz = ct_size(t);
    if ndx >= sz {
        *fld::<usize>(it, IT_POSITION) = sz;
        *fld::<u8>(it, IT_LEAF_INVALID) = 1;
    } else if ndx == 0 {
        let k = iterator_load_leaf(it, 0);
        *fld::<i64>(it, IT_KEY) = k;
        *fld::<usize>(it, IT_LEAF_START_POS) = 0;
    } else {
        let mut s = [0u64; 4];
        tree_get(s.as_mut_ptr().cast(), t, ndx, fld::<i64>(it, IT_KEY));
        iterator_state_init(it_state(it), s.as_mut_ptr().cast(), *fld::<i64>(it, IT_KEY));
        *fld::<usize>(it, IT_LEAF_START_POS) = ndx.wrapping_sub(*it_current_index(it));
    }
}
#[export_name = "_ZN5realm11ClusterTree8IteratorC2ERKS0_m"]
pub unsafe extern "C-unwind" fn iterator_c2(it: *mut u8, t: *mut u8, ndx: usize) {
    iterator_c1(it, t, ndx)
}

/// `ClusterTree::Iterator::Iterator(const Iterator&)`
#[export_name = "_ZN5realm11ClusterTree8IteratorC1ERKS1_"]
pub unsafe extern "C" fn iterator_copy_c1(it: *mut u8, other: *const u8) {
    iterator_init_members(it, it_tree(other));
    *fld::<i64>(it, IT_KEY) = *fld::<i64>(other, IT_KEY);
    *fld::<u8>(it, IT_LEAF_INVALID) = *fld::<u8>(other, IT_LEAF_INVALID);
    let pos = *fld::<usize>(other, IT_POSITION);
    *fld::<usize>(it, IT_POSITION) = pos;
    *fld::<usize>(it, IT_LEAF_START_POS) = pos.wrapping_sub(*it_current_index(it));
}
#[export_name = "_ZN5realm11ClusterTree8IteratorC2ERKS1_"]
pub unsafe extern "C" fn iterator_copy_c2(it: *mut u8, other: *const u8) {
    iterator_copy_c1(it, other)
}

/// `size_t ClusterTree::Iterator::get_position()`
#[export_name = "_ZN5realm11ClusterTree8Iterator12get_positionEv"]
pub unsafe extern "C-unwind" fn iterator_get_position(it: *mut u8) -> usize {
    let ndx = tree_get_ndx(it_tree(it), *fld::<i64>(it, IT_KEY));
    if ndx == NPOS {
        throw_stale_accessor(b"Stale iterator");
    }
    ndx
}

/// `ObjKey ClusterTree::Iterator::load_leaf(ObjKey) const`
#[export_name = "_ZNK5realm11ClusterTree8Iterator9load_leafENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn iterator_load_leaf(it: *const u8, key: i64) -> i64 {
    let tree = it_tree(it);
    *fld::<u64>(it, IT_STORAGE_VERSION) = get_storage_version(tree, *fld::<u64>(it, IT_INSTANCE_VERSION));
    if tree_get_leaf(tree, key, it_state(it)) {
        *fld::<usize>(it, IT_LEAF_START_POS) = (*fld::<usize>(it, IT_POSITION)).wrapping_sub(*it_current_index(it));
        get_real_key(it_leaf(it), *it_current_index(it))
    } else {
        NULL_KEY
    }
}

/// `m_storage_version != m_tree.get_storage_version(m_instance_version)`
#[inline]
unsafe fn it_storage_changed(it: *const u8) -> bool {
    *fld::<u64>(it, IT_STORAGE_VERSION) != get_storage_version(it_tree(it), *fld::<u64>(it, IT_INSTANCE_VERSION))
}

/// `void ClusterTree::Iterator::go(size_t abs_pos)`
#[export_name = "_ZN5realm11ClusterTree8Iterator2goEm"]
pub unsafe extern "C-unwind" fn iterator_go(it: *mut u8, abs_pos: usize) {
    let tree = it_tree(it);
    let sz = ct_size(tree);
    if abs_pos >= sz {
        throw_out_of_bounds(b"go() on Iterator", abs_pos, sz);
    }

    *fld::<usize>(it, IT_POSITION) = abs_pos;

    if *fld::<u8>(it, IT_LEAF_INVALID) == 0 && !it_storage_changed(it) {
        let start = *fld::<usize>(it, IT_LEAF_START_POS);
        if abs_pos >= start && abs_pos < start.wrapping_add(cluster_node_size(it_leaf(it))) {
            *it_current_index(it) = abs_pos - start;
            *fld::<i64>(it, IT_KEY) = get_real_key(it_leaf(it), *it_current_index(it));
            return;
        }
    }

    let mut s = [0u64; 4];
    tree_get(s.as_mut_ptr().cast(), tree, abs_pos, fld::<i64>(it, IT_KEY));
    iterator_state_init(it_state(it), s.as_mut_ptr().cast(), *fld::<i64>(it, IT_KEY));
    *fld::<usize>(it, IT_LEAF_START_POS) = abs_pos.wrapping_sub(s[3] as usize);
    *fld::<u8>(it, IT_LEAF_INVALID) = 0;
}

/// `throw OutOfBounds(msg, index, size)`
pub(crate) unsafe fn throw_out_of_bounds(msg: &[u8], index: usize, size: usize) -> ! {
    use crate::exceptions::OutOfBounds;
    let pe = PendingException::new(L::OutOfBounds_SIZE);
    crate::exceptions::out_of_bounds_c1(pe.ptr(), msg.len(), msg.as_ptr(), index, size);
    pe.throw(OutOfBounds::TI.as_ptr().cast(), out_of_bounds_d1)
}
unsafe extern "C" fn out_of_bounds_d1(this: *mut u8) {
    crate::exceptions::OutOfBounds::d1(this)
}

/// `bool ClusterTree::Iterator::update() const`
#[export_name = "_ZNK5realm11ClusterTree8Iterator6updateEv"]
pub unsafe extern "C-unwind" fn iterator_update(it: *const u8) -> bool {
    if *fld::<u8>(it, IT_LEAF_INVALID) != 0 || it_storage_changed(it) {
        let key = *fld::<i64>(it, IT_KEY);
        let k = iterator_load_leaf(it, key);
        let invalid = k == NULL_KEY || k != key;
        *fld::<u8>(it, IT_LEAF_INVALID) = invalid as u8;
        if invalid {
            throw_stale_accessor(b"Stale iterator");
        }
        return true;
    }
    false
}

/// `Iterator& ClusterTree::Iterator::operator++()`
#[export_name = "_ZN5realm11ClusterTree8IteratorppEv"]
pub unsafe extern "C-unwind" fn iterator_inc(it: *mut u8) -> *mut u8 {
    if *fld::<u8>(it, IT_LEAF_INVALID) != 0 || it_storage_changed(it) {
        let key = *fld::<i64>(it, IT_KEY);
        let k = iterator_load_leaf(it, key);
        if k != key {
            *fld::<i64>(it, IT_KEY) = k;
            *fld::<u8>(it, IT_LEAF_INVALID) = (k == NULL_KEY) as u8;
            return it;
        }
    }

    *it_current_index(it) = (*it_current_index(it)).wrapping_add(1);
    *fld::<usize>(it, IT_POSITION) = (*fld::<usize>(it, IT_POSITION)).wrapping_add(1);
    if *it_current_index(it) == cluster_node_size(it_leaf(it)) {
        let next = (*fld::<i64>(it, IT_KEY)).wrapping_add(1);
        let k = iterator_load_leaf(it, next);
        *fld::<i64>(it, IT_KEY) = k;
        *fld::<u8>(it, IT_LEAF_INVALID) = (k == NULL_KEY) as u8;
    } else {
        *fld::<i64>(it, IT_KEY) = get_real_key(it_leaf(it), *it_current_index(it));
    }
    it
}

/// `Iterator& ClusterTree::Iterator::operator+=(ptrdiff_t)`
#[export_name = "_ZN5realm11ClusterTree8IteratorpLEl"]
pub unsafe extern "C-unwind" fn iterator_add_assign(it: *mut u8, adj: isize) -> *mut u8 {
    if adj == 0 {
        return it;
    }
    let tree = it_tree(it);
    let mut n = adj as usize;
    if *fld::<u8>(it, IT_LEAF_INVALID) != 0 || it_storage_changed(it) {
        let key = *fld::<i64>(it, IT_KEY);
        let k = iterator_load_leaf(it, key);
        if k != key {
            *fld::<i64>(it, IT_KEY) = k;
            *fld::<usize>(it, IT_POSITION) = if k != NULL_KEY { tree_get_ndx(tree, k) } else { ct_size(tree) };
            n = n.wrapping_sub(1);
        }
    }
    if n > 0 {
        let pos = (*fld::<usize>(it, IT_POSITION)).wrapping_add(n);
        *fld::<usize>(it, IT_POSITION) = pos;
        let left_in_leaf = cluster_node_size(it_leaf(it)).wrapping_sub(*it_current_index(it));
        if n < left_in_leaf {
            *it_current_index(it) = (*it_current_index(it)).wrapping_add(n);
            *fld::<i64>(it, IT_KEY) = get_real_key(it_leaf(it), *it_current_index(it));
        } else if pos < ct_size(tree) {
            let mut s = [0u64; 4];
            tree_get(s.as_mut_ptr().cast(), tree, pos, fld::<i64>(it, IT_KEY));
            iterator_state_init(it_state(it), s.as_mut_ptr().cast(), *fld::<i64>(it, IT_KEY));
            *fld::<usize>(it, IT_LEAF_START_POS) = pos.wrapping_sub(*it_current_index(it));
        } else {
            *fld::<i64>(it, IT_KEY) = NULL_KEY;
            *fld::<usize>(it, IT_POSITION) = ct_size(tree);
        }
    }
    *fld::<u8>(it, IT_LEAF_INVALID) = (*fld::<i64>(it, IT_KEY) == NULL_KEY) as u8;
    it
}

/// `Obj* ClusterTree::Iterator::operator->() const`
#[export_name = "_ZNK5realm11ClusterTree8IteratorptEv"]
pub unsafe extern "C-unwind" fn iterator_arrow(it: *const u8) -> *mut u8 {
    let obj = it.add(IT_OBJ).cast_mut();
    if iterator_update(it) || *fld::<i64>(it, IT_KEY) != *fld::<i64>(obj, L::Obj_m_key) {
        let tr = tree_get_table_ref(it_tree(it));
        let mem = arr(it_leaf(it)).get_mem();
        obj_c1(obj, tr.ptr, tr.ver, mem.addr, mem.r#ref, *fld::<i64>(it, IT_KEY), *it_current_index(it));
    }
    obj
}

// ---------------------------------------------------------------------------
// dump_objects (debug printer)
// ---------------------------------------------------------------------------

mod dump;
