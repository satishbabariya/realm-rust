//! Port of `realm/history.cpp`: `make_in_realm_history()` and the two
//! classes of its anonymous namespace, `InRealmHistoryImpl` (a
//! `Replication`) and `InRealmHistory` (an `_impl::History`).
//!
//! This is the history every trace writes: each commit stores its changeset
//! (the transaction log the `Replication` encoder produced) as one entry of a
//! `BinaryColumn` B+-tree whose root is slot `s_hist_ref_ndx` (8) of the
//! group's top array. Old entries are trimmed with
//! `set_oldest_bound_version`. The column, its leaves and every byte stored in
//! it are produced by already-ported code (`bplustree.rs`, `array_binary.rs`);
//! this unit decides *when* the column is created, attached and parented, and
//! which history type/schema version `Group::prepare_top_for_history` records
//! (`hist_InRealm` = 2, schema version 1, file ident 0).
//!
//! Object layout (from `objdump` of the oracle object, sizes checked against
//! the layout probe):
//!
//! ```text
//! InRealmHistoryImpl (0xd0) = Replication (0x98) + InRealmHistory m_history
//! InRealmHistory (0x38)     = _impl::History (0x18: vptr, m_group, m_updated)
//!                             + m_alloc, m_base_version, m_size, m_changesets
//! ```
//!
//! The `Replication` constructor and destructor are inline, so their bodies
//! (zero-filled object, encoder pointing at `m_stream`, null `ObjKey`/
//! `TableKey` in the selection state; free the two vectors and the stream
//! buffer) live here too. So does the inline `BinaryColumn` constructor; the
//! `BinaryColumn` destructors, vtable and RTTI are defined here because
//! `history.cpp.o` is the first archive member that emits them, and naming them
//! from Rust would otherwise pull that member in (JOURNAL: weak symbols).
//! For the same reason the header-inline `Replication::rename_column` and
//! `Replication::typed_link_change` (slots of our vtable) and
//! `_impl::History`'s RTTI are defined here.
//!
//! Deviations (unobservable): the `BPlusTree<BinaryData>::insert` lambda that
//! `add_changeset` passes to `bptree_insert` is a Rust trampoline doing the
//! same `ArrayBinary::insert` + `ArrayBinary::size`; GCC's speculative
//! devirtualisations (`LeafNode::bp_set_parent`, `LeafNode::get_tree_size`,
//! `BPlusTree<BinaryData>::erase`) are plain virtual calls.

use crate::abi::array::ArrayPtr;
use crate::abi::layout as L;
use crate::array_blob::BinaryData;
use crate::bplustree::FRef;
use crate::transact_log::{encode_i64, TransactLogEncoder, MAX_ENC_BYTES_PER_INT};

// --- layout ---------------------------------------------------------------------

const REPL_SIZE: usize = L::Replication_SIZE;
/// `InRealmHistoryImpl::m_history`
const M_HISTORY: usize = REPL_SIZE;

// InRealmHistory fields (relative to the History object).
const H_GROUP: usize = L::History_m_group;
const H_UPDATED: usize = L::History_m_updated;
const H_ALLOC: usize = L::History_SIZE;
const H_BASE_VERSION: usize = H_ALLOC + 8;
const H_SIZE: usize = H_BASE_VERSION + 8;
const H_CHANGESETS: usize = H_SIZE + 8;
const HIST_SIZE: usize = H_CHANGESETS + 8;
const IMPL_SIZE: usize = REPL_SIZE + HIST_SIZE;
const _: () = assert!(HIST_SIZE == 0x38 && IMPL_SIZE == 0xd0 && H_GROUP == 8 && H_UPDATED == 0x10);

// Replication fields.
const R_STREAM: usize = L::Replication_m_stream;
const R_STREAM_DATA: usize = R_STREAM + L::TransactLogBufferStream_m_buffer + L::CharBuffer_m_data;
const R_ENCODER: usize = L::Replication_m_encoder;
const R_SELECTED_TABLE: usize = L::Replication_m_selected_table;
const R_SELECTED_OBJ: usize = L::Replication_m_selected_obj;
const R_SEL_COLL_TABLE: usize = L::Replication_m_selected_collection + L::CollectionId_table_key;
const R_SEL_COLL_OBJ: usize = L::Replication_m_selected_collection + L::CollectionId_object_key;
const R_SEL_COLL_PATH: usize = L::Replication_m_selected_collection + L::CollectionId_path;
const R_RECENT: usize = L::Replication_m_most_recently_created_object;
const _: () = assert!(
    R_STREAM == 8 && R_STREAM_DATA == 0x10 && R_ENCODER == 0x20 && R_SELECTED_TABLE == 0x40 && R_SELECTED_OBJ == 0x48
);
const _: () = assert!(R_SEL_COLL_TABLE == 0x58 && R_SEL_COLL_OBJ == 0x60 && R_SEL_COLL_PATH == 0x68 && R_RECENT == 0x80);

// BinaryColumn = BPlusTree<BinaryData>: BPlusTreeBase + LeafNode m_leaf_cache.
const COL_SIZE: usize = L::BinaryColumn_SIZE;
const C_ROOT: usize = L::BPlusTreeBase_m_root;
const C_ALLOC: usize = L::BPlusTreeBase_m_alloc;
const C_PARENT: usize = L::BPlusTreeBase_m_parent;
const C_NDX: usize = L::BPlusTreeBase_m_ndx_in_parent;
const C_SIZE: usize = L::BPlusTreeBase_m_size;
const C_BEGIN: usize = L::BPlusTreeBase_m_cached_leaf_begin;
const C_END: usize = L::BPlusTreeBase_m_cached_leaf_end;
const C_LEAF: usize = L::BPlusTreeBinary_m_leaf_cache;
const C_LEAF_TREE: usize = C_LEAF + L::BPlusTreeNode_m_tree;
const C_LEAF_ARRAY: usize = C_LEAF + L::BPlusTreeBinary_LeafNode_ARRAY_BASE;
const LEAF_ARRAY: usize = L::BPlusTreeBinary_LeafNode_ARRAY_BASE;
const _: () = assert!(COL_SIZE == 0x230 && C_LEAF == 0x40 && C_LEAF_TREE == 0x48 && C_LEAF_ARRAY == 0x50);
const _: () = assert!(C_SIZE == 0x28 && C_BEGIN == 0x30 && C_END == 0x38);
/// Offset, within `vtable for BPlusTree<BinaryData>::LeafNode`, of the address
/// point of its ArrayBinary-in-LeafNode secondary vtable (`objdump`: `+0x90`
/// past the primary address point).
const LEAF_VT_ARRAY: usize = 16 + 0x90;

/// `Group::m_top` as the history root's `ArrayParent`.
const GROUP_TOP_PARENT: usize = L::Group_m_top + L::Array_ARRAYPARENT_BASE;
const _: () = assert!(GROUP_TOP_PARENT == 0x58);

// BPlusTreeNode / BPlusTreeBase virtual slots (byte offsets in the vtable).
const V_D0: usize = 0x08;
const V_BP_SET_PARENT: usize = L::BPlusTreeNode_bp_set_parent_VSLOT;
const V_GET_TREE_SIZE: usize = 0x48;
/// `BPlusTree<BinaryData>::erase(size_t)`: first slot after the destructors.
const VB_ERASE: usize = 0x10;

const NPOS: usize = usize::MAX;
const G_HISTORY_SCHEMA_VERSION: i32 = 1;

// --- externs --------------------------------------------------------------------

extern "C" {
    #[link_name = "_Znwm"]
    fn operator_new(n: usize) -> *mut u8;
    #[link_name = "_ZdlPvm"]
    fn operator_delete_sized(p: *mut u8, n: usize);
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);

    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];

    #[link_name = "_ZTIN5realm11ReplicationE"]
    static TYPEINFO_REPLICATION: u8;
    #[link_name = "_ZTVN5realm11ReplicationE"]
    static VTABLE_REPLICATION: [*const u8; 0];
    #[link_name = "_ZTVN5realm5_impl23TransactLogBufferStreamE"]
    static VTABLE_TRANSACT_LOG_BUFFER_STREAM: [*const u8; 0];

    #[link_name = "_ZTIN5realm9BPlusTreeINS_10BinaryDataEEE"]
    static TYPEINFO_BPTREE_BINARY: u8;
    #[link_name = "_ZTVN5realm9BPlusTreeINS_10BinaryDataEEE"]
    static VTABLE_BPTREE_BINARY: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_10BinaryDataEE8LeafNodeE"]
    static VTABLE_BPTREE_BINARY_LEAF: [*const u8; 0];
    #[link_name = "_ZTVN5realm13BPlusTreeLeafE"]
    static VTABLE_BPTREE_LEAF: [*const u8; 0];
}

extern "C-unwind" {
    #[link_name = "_ZN5realm11Replication10initializeERNS_2DBE"]
    fn replication_initialize(this: *mut u8, db: *mut u8);
    #[link_name = "_ZN5realm11Replication15do_select_tableEPKNS_5TableE"]
    fn replication_do_select_table(this: *mut u8, table: *const u8);
    #[link_name = "_ZN5realm5Group23prepare_top_for_historyEiim"]
    fn group_prepare_top_for_history(group: *mut u8, history_type: i32, schema_version: i32, file_ident: u64);
    #[link_name = "_ZN5realm13BPlusTreeNodeD2Ev"]
    fn bptree_node_d2(this: *mut u8);
}

// Slots of the vtables below that stay C++.
extern "C" {
    #[link_name = "_ZN5realm11Replication9add_classENS_8TableKeyENS_10StringDataENS_5Table4TypeE"]
    fn r_add_class();
    #[link_name = "_ZN5realm11Replication26add_class_with_primary_keyENS_8TableKeyENS_10StringDataENS_8DataTypeES2_bNS_5Table4TypeE"]
    fn r_add_class_with_primary_key();
    #[link_name = "_ZN5realm11Replication11erase_classENS_8TableKeyENS_10StringDataEm"]
    fn r_erase_class();
    #[link_name = "_ZN5realm11Replication12rename_classENS_8TableKeyENS_10StringDataE"]
    fn r_rename_class();
    #[link_name = "_ZN5realm11Replication13insert_columnEPKNS_5TableENS_6ColKeyENS_8DataTypeENS_10StringDataEPS1_"]
    fn r_insert_column();
    #[link_name = "_ZN5realm11Replication12erase_columnEPKNS_5TableENS_6ColKeyE"]
    fn r_erase_column();
    #[link_name = "_ZN5realm11Replication7add_intEPKNS_5TableENS_6ColKeyENS_6ObjKeyEl"]
    fn r_add_int();
    #[link_name = "_ZN5realm11Replication3setEPKNS_5TableENS_6ColKeyENS_6ObjKeyENS_5MixedENS_5_impl11InstructionE"]
    fn r_set();
    #[link_name = "_ZN5realm11Replication8list_setERKNS_14CollectionBaseEmNS_5MixedE"]
    fn r_list_set();
    #[link_name = "_ZN5realm11Replication11list_insertERKNS_14CollectionBaseEmNS_5MixedEm"]
    fn r_list_insert();
    #[link_name = "_ZN5realm11Replication9list_moveERKNS_14CollectionBaseEmm"]
    fn r_list_move();
    #[link_name = "_ZN5realm11Replication10list_eraseERKNS_14CollectionBaseEm"]
    fn r_list_erase();
    #[link_name = "_ZN5realm11Replication10list_clearERKNS_14CollectionBaseE"]
    fn r_list_clear();
    #[link_name = "_ZN5realm11Replication10set_insertERKNS_14CollectionBaseEmNS_5MixedE"]
    fn r_set_insert();
    #[link_name = "_ZN5realm11Replication9set_eraseERKNS_14CollectionBaseEmNS_5MixedE"]
    fn r_set_erase();
    #[link_name = "_ZN5realm11Replication9set_clearERKNS_14CollectionBaseE"]
    fn r_set_clear();
    #[link_name = "_ZN5realm11Replication17dictionary_insertERKNS_14CollectionBaseEmNS_5MixedES4_"]
    fn r_dictionary_insert();
    #[link_name = "_ZN5realm11Replication14dictionary_setERKNS_14CollectionBaseEmNS_5MixedES4_"]
    fn r_dictionary_set();
    #[link_name = "_ZN5realm11Replication16dictionary_eraseERKNS_14CollectionBaseEmNS_5MixedE"]
    fn r_dictionary_erase();
    #[link_name = "_ZN5realm11Replication16dictionary_clearERKNS_14CollectionBaseE"]
    fn r_dictionary_clear();
    #[link_name = "_ZN5realm11Replication13create_objectEPKNS_5TableENS_9GlobalKeyE"]
    fn r_create_object();
    #[link_name = "_ZN5realm11Replication30create_object_with_primary_keyEPKNS_5TableENS_6ObjKeyENS_5MixedE"]
    fn r_create_object_with_primary_key();
    #[link_name = "_ZN5realm11Replication13remove_objectEPKNS_5TableENS_6ObjKeyE"]
    fn r_remove_object();
    #[link_name = "_ZN5realm11Replication12nullify_linkEPKNS_5TableENS_6ColKeyENS_6ObjKeyE"]
    fn r_nullify_link();
    #[link_name = "_ZN5realm11Replication17link_list_nullifyERKNS_3LstINS_6ObjKeyEEEm"]
    fn r_link_list_nullify();
    #[link_name = "_ZN5realm11Replication20do_initiate_transactERNS_5GroupEmb"]
    fn r_do_initiate_transact();
    #[link_name = "_ZN5realm11Replication18finalize_changesetEv"]
    fn r_finalize_changeset();
    #[link_name = "_ZNK5realm5_impl7History24no_pending_local_changesEm"]
    fn h_no_pending_local_changes();

    #[link_name = "_ZN5realm9BPlusTreeINS_10BinaryDataEE5eraseEm"]
    fn bt_erase();
    #[link_name = "_ZN5realm9BPlusTreeINS_10BinaryDataEE5clearEv"]
    fn bt_clear();
    #[link_name = "_ZN5realm9BPlusTreeINS_10BinaryDataEE4swapEmm"]
    fn bt_swap();
    #[link_name = "_ZN5realm9BPlusTreeINS_10BinaryDataEE16create_leaf_nodeEv"]
    fn bt_create_leaf_node();
    #[link_name = "_ZN5realm9BPlusTreeINS_10BinaryDataEE14init_leaf_nodeEm"]
    fn bt_init_leaf_node();
    #[link_name = "_ZN5realm9BPlusTreeINS_10BinaryDataEE10cache_leafENS_6MemRefE"]
    fn bt_cache_leaf();
    #[link_name = "_ZN5realm9BPlusTreeINS_10BinaryDataEE12replace_rootESt10unique_ptrINS_13BPlusTreeNodeESt14default_deleteIS4_EE"]
    fn bt_replace_root();
}

// --- small helpers --------------------------------------------------------------

#[inline]
unsafe fn fld<T>(base: *mut u8, off: usize) -> *mut T {
    base.add(off) as *mut T
}

#[inline]
unsafe fn vslot(obj: *const u8, slot: usize) -> *const u8 {
    let vt = *(obj as *const *const u8);
    *(vt.add(slot) as *const *const u8)
}

/// `delete obj` through the virtual deleting destructor.
#[inline]
unsafe fn vdelete(obj: *mut u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vslot(obj, V_D0));
    f(obj)
}

#[inline]
unsafe fn node_bp_set_parent(node: *mut u8, parent: *mut u8, ndx: usize) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) = core::mem::transmute(vslot(node, V_BP_SET_PARENT));
    f(node, parent, ndx)
}

#[inline]
unsafe fn node_get_tree_size(node: *mut u8) -> usize {
    let f: unsafe extern "C-unwind" fn(*mut u8) -> usize = core::mem::transmute(vslot(node, V_GET_TREE_SIZE));
    f(node)
}

#[inline]
fn vt_point(vtable: *const [*const u8; 0], off: usize) -> *const u8 {
    vtable.cast::<u8>().wrapping_add(off)
}

// --- BinaryColumn ---------------------------------------------------------------

/// `std::make_unique<BinaryColumn>(alloc)` (the inline constructor chain
/// BPlusTreeBase -> BPlusTree<BinaryData> (with its LeafNode m_leaf_cache) ->
/// BinaryColumn, as GCC emitted it). `ArrayBinary(Allocator&)` cannot throw.
unsafe fn new_binary_column(alloc: *const u8) -> *mut u8 {
    let p = operator_new(COL_SIZE);
    *fld::<*mut u8>(p, C_ROOT) = core::ptr::null_mut();
    *fld::<*const u8>(p, C_ALLOC) = alloc;
    *fld::<*mut u8>(p, C_PARENT) = core::ptr::null_mut();
    *fld::<usize>(p, C_NDX) = 0;
    *fld::<usize>(p, C_SIZE) = 0;
    *fld::<usize>(p, C_BEGIN) = NPOS;
    *fld::<usize>(p, C_END) = NPOS;
    *fld::<*const u8>(p, 0) = vt_point(&raw const VTABLE_BPTREE_BINARY, 16);
    *fld::<*const u8>(p, C_LEAF) = vt_point(&raw const VTABLE_BPTREE_LEAF, 16);
    *fld::<*mut u8>(p, C_LEAF_TREE) = p;
    crate::array_binary::ctor_c2(p.add(C_LEAF_ARRAY), alloc);
    *fld::<*const u8>(p, C_LEAF) = vt_point(&raw const VTABLE_BPTREE_BINARY_LEAF, 16);
    *fld::<*const u8>(p, C_LEAF_ARRAY) = vt_point(&raw const VTABLE_BPTREE_BINARY_LEAF, LEAF_VT_ARRAY);
    *fld::<*const u8>(p, 0) = BINARY_COLUMN_VTABLE.as_ptr().cast::<u8>().wrapping_add(16);
    p
}

/// `BPlusTreeBase::set_parent(ArrayParent*, size_t)` (inline).
unsafe fn column_set_parent(col: *mut u8, parent: *mut u8, ndx: usize) {
    *fld::<*mut u8>(col, C_PARENT) = parent;
    *fld::<usize>(col, C_NDX) = ndx;
    let root = *fld::<*mut u8>(col, C_ROOT);
    if !root.is_null() {
        node_bp_set_parent(root, parent, ndx);
    }
}

/// `GroupFriend::set_history_parent(group, column)`: `set_parent(&m_top, 8)`.
unsafe fn set_history_parent(group: *mut u8, col: *mut u8) {
    column_set_parent(col, group.add(GROUP_TOP_PARENT), L::Group_s_hist_ref_ndx);
}

/// `BPlusTreeBase::init_from_ref(ref_type)` (inline).
unsafe fn column_init_from_ref(col: *mut u8, r: usize) {
    let mut new_root: *mut u8 = core::ptr::null_mut();
    crate::bplustree::base_create_root_from_ref(&mut new_root, col, r);
    // unique_ptr guard: a throwing bp_set_parent deletes the new root.
    struct Guard(*mut u8);
    impl Drop for Guard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { vdelete(self.0) }
            }
        }
    }
    let mut guard = Guard(new_root);
    node_bp_set_parent(new_root, *fld::<*mut u8>(col, C_PARENT), *fld::<usize>(col, C_NDX));
    guard.0 = core::ptr::null_mut();
    // m_root = std::move(new_root)
    let old = *fld::<*mut u8>(col, C_ROOT);
    *fld::<*mut u8>(col, C_ROOT) = new_root;
    if !old.is_null() {
        vdelete(old);
    }
    *fld::<usize>(col, C_BEGIN) = NPOS;
    *fld::<usize>(col, C_END) = NPOS;
    *fld::<usize>(col, C_SIZE) = node_get_tree_size(new_root);
}

/// The lambda of `BPlusTree<BinaryData>::insert(size_t, BinaryData)`:
/// `leaf->insert(ndx, value); return leaf->size();`.
unsafe extern "C-unwind" fn insert_cb(value: *mut u8, node: *mut u8, ndx: usize) -> usize {
    let v = &*(value as *const BinaryData);
    let arr = node.add(LEAF_ARRAY);
    crate::array_binary::insert(arr, ndx, BinaryData { data: v.data, size: v.size });
    crate::array_binary::size(arr)
}

/// `BinaryColumn::~BinaryColumn()` (D1 = D2).
#[export_name = "_ZN5realm12BinaryColumnD2Ev"]
pub unsafe extern "C-unwind" fn binary_column_d2(this: *mut u8) {
    *fld::<*const u8>(this, 0) = vt_point(&raw const VTABLE_BPTREE_BINARY, 16);
    *fld::<*const u8>(this, C_LEAF) = vt_point(&raw const VTABLE_BPTREE_BINARY_LEAF, 16);
    // ~ArrayBinary (stores its own vptr, then ~ArrayPayload)
    crate::array_binary::blob_classes::dtor_d2(this.add(C_LEAF_ARRAY));
    *fld::<*const u8>(this, C_LEAF) = vt_point(&raw const VTABLE_BPTREE_LEAF, 16);
    bptree_node_d2(this.add(C_LEAF));
    crate::bplustree::base_d2(this);
}
#[export_name = "_ZN5realm12BinaryColumnD1Ev"]
pub unsafe extern "C-unwind" fn binary_column_d1(this: *mut u8) {
    binary_column_d2(this)
}
#[export_name = "_ZN5realm12BinaryColumnD0Ev"]
pub unsafe extern "C-unwind" fn binary_column_d0(this: *mut u8) {
    binary_column_d2(this);
    operator_delete_sized(this, COL_SIZE);
}

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

const fn fp(f: unsafe extern "C" fn()) -> Slot {
    Slot(f as *const u8)
}

#[export_name = "_ZTSN5realm12BinaryColumnE"]
pub static BINARY_COLUMN_TYPEINFO_NAME: [u8; 23] = *b"N5realm12BinaryColumnE\0";

#[export_name = "_ZTIN5realm12BinaryColumnE"]
pub static BINARY_COLUMN_TYPEINFO: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(BINARY_COLUMN_TYPEINFO_NAME.as_ptr()),
    Slot(&raw const TYPEINFO_BPTREE_BINARY),
];

#[export_name = "_ZTVN5realm12BinaryColumnE"]
pub static BINARY_COLUMN_VTABLE: [Slot; 11] = [
    Slot(core::ptr::null()),
    Slot(BINARY_COLUMN_TYPEINFO.as_ptr().cast()),
    Slot(binary_column_d1 as *const u8),
    Slot(binary_column_d0 as *const u8),
    fp(bt_erase),
    fp(bt_clear),
    fp(bt_swap),
    fp(bt_create_leaf_node),
    fp(bt_init_leaf_node),
    fp(bt_cache_leaf),
    fp(bt_replace_root),
];

// --- _impl::History RTTI --------------------------------------------------------

#[export_name = "_ZTSN5realm5_impl7HistoryE"]
pub static HISTORY_TYPEINFO_NAME: [u8; 23] = *b"N5realm5_impl7HistoryE\0";

#[export_name = "_ZTIN5realm5_impl7HistoryE"]
pub static HISTORY_TYPEINFO: [Slot; 2] = [
    Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(HISTORY_TYPEINFO_NAME.as_ptr()),
];

// --- Replication inline members (first emitted by history.cpp.o) ----------------

#[inline]
unsafe fn select_table(this: *mut u8, table: *const u8) {
    if table != *fld::<*const u8>(this, R_SELECTED_TABLE) {
        replication_do_select_table(this, table);
    }
}

/// `void Replication::rename_column(const Table*, ColKey, StringData)`:
/// `select_table(t); m_encoder.rename_column(col_key);` =
/// `append_simple_instr(instr_RenameColumn, col_key)`.
#[export_name = "_ZN5realm11Replication13rename_columnEPKNS_5TableENS_6ColKeyENS_10StringDataE"]
pub unsafe extern "C-unwind" fn replication_rename_column(
    this: *mut u8,
    table: *const u8,
    col_key: i64,
    _name_data: *const u8,
    _name_size: usize,
) {
    select_table(this, table);
    let enc = &mut *fld::<TransactLogEncoder>(this, R_ENCODER);
    // max_size_list(Instruction, ColKey) = 1 + 10
    let ptr = enc.reserve(1 + MAX_ENC_BYTES_PER_INT);
    let ptr = encode_i64(ptr, L::Instruction_RenameColumn);
    let ptr = encode_i64(ptr, col_key);
    enc.m_transact_log_free_begin = ptr;
}

/// `void Replication::typed_link_change(const Table*, ColKey, TableKey)`:
/// `append_simple_instr(instr_TypedLinkChange, col, dest_table)`; a TableKey
/// is encoded as `encode_int<int64_t>(key.value)` (its `uint32_t`, zero-extended).
#[export_name = "_ZN5realm11Replication17typed_link_changeEPKNS_5TableENS_6ColKeyENS_8TableKeyE"]
pub unsafe extern "C-unwind" fn replication_typed_link_change(
    this: *mut u8,
    table: *const u8,
    col: i64,
    dest_table: u32,
) {
    select_table(this, table);
    let enc = &mut *fld::<TransactLogEncoder>(this, R_ENCODER);
    // max_size_list(Instruction, ColKey, TableKey) = 1 + 10 + 10
    let ptr = enc.reserve(1 + 2 * MAX_ENC_BYTES_PER_INT);
    let ptr = encode_i64(ptr, L::Instruction_TypedLinkChange);
    let ptr = encode_i64(ptr, col);
    let ptr = encode_i64(ptr, dest_table as i64);
    enc.m_transact_log_free_begin = ptr;
}

// --- InRealmHistory -------------------------------------------------------------

#[inline]
unsafe fn h_changesets(h: *mut u8) -> *mut u8 {
    *fld::<*mut u8>(h, H_CHANGESETS)
}

/// `m_changesets = nullptr` (unique_ptr reset: store, then delete the old one).
unsafe fn h_reset_changesets(h: *mut u8) {
    let old = h_changesets(h);
    *fld::<*mut u8>(h, H_CHANGESETS) = core::ptr::null_mut();
    if !old.is_null() {
        vdelete(old);
    }
}

/// `void InRealmHistory::initialize(Allocator*)`
unsafe fn h_initialize(h: *mut u8, alloc: *mut u8) {
    *fld::<*mut u8>(h, H_ALLOC) = alloc;
    *fld::<u64>(h, H_BASE_VERSION) = 0;
    *fld::<usize>(h, H_SIZE) = 0;
    h_reset_changesets(h);
}

/// `InRealmHistory::~InRealmHistory()` (D1): `~unique_ptr<BinaryColumn>`.
unsafe extern "C-unwind" fn h_d1(this: *mut u8) {
    *fld::<*const u8>(this, 0) = IN_REALM_HISTORY_VTABLE.as_ptr().cast::<u8>().wrapping_add(16);
    let col = h_changesets(this);
    if !col.is_null() {
        vdelete(col);
    }
}
unsafe extern "C-unwind" fn h_d0(this: *mut u8) {
    h_d1(this);
    operator_delete_sized(this, HIST_SIZE);
}

/// `void InRealmHistory::update_from_ref_and_version(ref_type, version_type)`
unsafe extern "C-unwind" fn h_update_from_ref_and_version(this: *mut u8, r: usize, version: u64) {
    if r == 0 {
        // No history
        *fld::<u64>(this, H_BASE_VERSION) = version;
        *fld::<usize>(this, H_SIZE) = 0;
        h_reset_changesets(this);
        return;
    }
    if h_changesets(this).is_null() {
        let col = new_binary_column(*fld::<*const u8>(this, H_ALLOC));
        // m_changesets = std::move(col) (the old pointer is null)
        *fld::<*mut u8>(this, H_CHANGESETS) = col;
        let group = *fld::<*mut u8>(this, H_GROUP);
        if !group.is_null() {
            set_history_parent(group, col);
        }
    }
    let col = h_changesets(this);
    column_init_from_ref(col, r);
    let size = *fld::<usize>(col, C_SIZE);
    *fld::<usize>(this, H_SIZE) = size;
    *fld::<u64>(this, H_BASE_VERSION) = version.wrapping_sub(size as u64);
}

/// `void InRealmHistory::update_from_parent(version_type)`:
/// `update_from_ref_and_version(GroupFriend::get_history_ref(*m_group), version)`.
unsafe extern "C-unwind" fn h_update_from_parent(this: *mut u8, version: u64) {
    let group = *fld::<*mut u8>(this, H_GROUP);
    let top = ArrayPtr(group.add(L::Group_m_top));
    // Group::get_history_ref(const Array&): attached and size > s_hist_type_ndx
    let attached = !(*fld::<*mut u8>(top.0, L::Array_m_data)).is_null();
    let r = if attached && top.size() > L::Group_s_hist_type_ndx {
        top.get(L::Group_s_hist_ref_ndx) as usize
    } else {
        0
    };
    h_update_from_ref_and_version(this, r, version);
}

/// `void InRealmHistory::get_changesets(version_type, version_type, BinaryIterator*) const noexcept`
/// (the `REALM_ASSERT_EX` checks compile to nothing in this build).
unsafe extern "C" fn h_get_changesets(this: *mut u8, begin: u64, end: u64, buffer: *mut u8) {
    let base = *fld::<u64>(this, H_BASE_VERSION);
    let n = end.wrapping_sub(begin) as usize;
    let offset = begin.wrapping_sub(base) as usize;
    let col = h_changesets(this);
    for i in 0..n {
        // buffer[i] = BinaryIterator(m_changesets.get(), offset + i)
        let it = buffer.add(i * L::BinaryIterator_SIZE);
        *fld::<bool>(it, L::BinaryIterator_m_end_of_data) = false;
        *fld::<*mut u8>(it, L::BinaryIterator_m_binary_col) = col;
        *fld::<usize>(it, L::BinaryIterator_m_ndx) = offset.wrapping_add(i);
        *fld::<usize>(it, L::BinaryIterator_m_pos) = 0;
        *fld::<*const u8>(it, L::BinaryIterator_m_binary) = core::ptr::null();
        *fld::<usize>(it, L::BinaryIterator_m_binary + 8) = 0;
    }
}

/// `void InRealmHistory::set_oldest_bound_version(version_type)` (asserts
/// compiled out).
unsafe extern "C-unwind" fn h_set_oldest_bound_version(this: *mut u8, version: u64) {
    let base = *fld::<u64>(this, H_BASE_VERSION);
    if version > base {
        let num_entries_to_erase = (version - base) as usize;
        for _ in 0..num_entries_to_erase {
            // m_changesets->erase(0) (virtual)
            let col = h_changesets(this);
            let f: unsafe extern "C-unwind" fn(*mut u8, usize) = core::mem::transmute(vslot(col, VB_ERASE));
            f(col, 0);
        }
        *fld::<u64>(this, H_BASE_VERSION) = base.wrapping_add(num_entries_to_erase as u64);
        let size = fld::<usize>(this, H_SIZE);
        *size = (*size).wrapping_sub(num_entries_to_erase);
    }
}

/// `void InRealmHistory::verify() const` — empty without `REALM_DEBUG`.
unsafe extern "C" fn h_verify(_this: *mut u8) {}

/// `void InRealmHistory::set_group(Group*, bool)`
unsafe extern "C-unwind" fn h_set_group(this: *mut u8, group: *mut u8, updated: i32) {
    // _impl::History::set_group
    *fld::<*mut u8>(this, H_GROUP) = group;
    *fld::<u8>(this, H_UPDATED) = updated as u8;
    let col = h_changesets(this);
    if !col.is_null() {
        set_history_parent(group, col);
    }
}

/// `version_type InRealmHistory::add_changeset(BinaryData)` (with the inline
/// `prepare_for_write()`).
unsafe fn h_add_changeset(h: *mut u8, data: *const u8, size: usize) -> u64 {
    if h_changesets(h).is_null() {
        let col = new_binary_column(*fld::<*const u8>(h, H_ALLOC));
        *fld::<*mut u8>(h, H_CHANGESETS) = col;
        let group = *fld::<*mut u8>(h, H_GROUP);
        // GroupFriend::prepare_history_parent(group, col, hist_InRealm, 1, 0)
        group_prepare_top_for_history(group, L::Replication_hist_InRealm, G_HISTORY_SCHEMA_VERSION, 0);
        set_history_parent(group, col);
        crate::bplustree::base_create(col);
    }
    let col = h_changesets(h);
    // BinaryColumn::add(changeset) = insert(npos, value); a null changeset is
    // stored as BinaryData("", 0).
    let mut value = if data.is_null() {
        BinaryData { data: b"\0".as_ptr(), size: 0 }
    } else {
        BinaryData { data, size }
    };
    crate::bplustree::base_bptree_insert(
        col,
        NPOS,
        FRef::new((&raw mut value).cast(), insert_cb as *const u8),
    );
    *fld::<usize>(col, C_SIZE) += 1;
    let sz = fld::<usize>(h, H_SIZE);
    *sz += 1;
    (*fld::<u64>(h, H_BASE_VERSION)).wrapping_add(*sz as u64)
}

const IN_REALM_HISTORY_TYPEINFO_NAME: &[u8] = b"*N12_GLOBAL__N_114InRealmHistoryE\0";

static IN_REALM_HISTORY_TYPEINFO: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(IN_REALM_HISTORY_TYPEINFO_NAME.as_ptr()),
    Slot(HISTORY_TYPEINFO.as_ptr().cast()),
];

/// `vtable for (anonymous namespace)::InRealmHistory` (slot order from
/// `objdump -r` of the oracle's `.data.rel.ro.local`).
static IN_REALM_HISTORY_VTABLE: [Slot; 11] = [
    Slot(core::ptr::null()),
    Slot(IN_REALM_HISTORY_TYPEINFO.as_ptr().cast()),
    Slot(h_d1 as *const u8),
    Slot(h_d0 as *const u8),
    Slot(h_update_from_ref_and_version as *const u8),
    Slot(h_update_from_parent as *const u8),
    Slot(h_get_changesets as *const u8),
    Slot(h_set_oldest_bound_version as *const u8),
    Slot(h_verify as *const u8),
    fp(h_no_pending_local_changes),
    Slot(h_set_group as *const u8),
];

// --- InRealmHistoryImpl ---------------------------------------------------------

#[inline]
unsafe fn m_history(this: *mut u8) -> *mut u8 {
    this.add(M_HISTORY)
}

/// `~InRealmHistoryImpl()` (D1): `~InRealmHistory`, then the inline
/// `~Replication` (members in reverse order: the two vectors, the stream's
/// `util::Buffer<char>`).
unsafe extern "C-unwind" fn impl_d1(this: *mut u8) {
    *fld::<*const u8>(this, 0) = IMPL_VTABLE.as_ptr().cast::<u8>().wrapping_add(16);
    h_d1(m_history(this));
    *fld::<*const u8>(this, 0) = vt_point(&raw const VTABLE_REPLICATION, 16);
    for v in [R_RECENT, R_SEL_COLL_PATH] {
        let begin = *fld::<*mut u8>(this, v);
        if !begin.is_null() {
            let cap_end = *fld::<*mut u8>(this, v + 16);
            operator_delete_sized(begin, cap_end as usize - begin as usize);
        }
    }
    *fld::<*const u8>(this, R_STREAM) = vt_point(&raw const VTABLE_TRANSACT_LOG_BUFFER_STREAM, 16);
    let data = *fld::<*mut u8>(this, R_STREAM_DATA);
    if !data.is_null() {
        operator_delete_array(data);
    }
}
unsafe extern "C-unwind" fn impl_d0(this: *mut u8) {
    impl_d1(this);
    operator_delete_sized(this, IMPL_SIZE);
}

/// `void InRealmHistoryImpl::initialize(DB&)`
unsafe extern "C-unwind" fn impl_initialize(this: *mut u8, db: *mut u8) {
    replication_initialize(this, db);
    h_initialize(m_history(this), db.add(L::DB_m_alloc));
}

unsafe extern "C" fn impl_get_history_type(_this: *mut u8) -> i32 {
    L::Replication_hist_InRealm
}
unsafe extern "C" fn impl_get_history_schema_version(_this: *mut u8) -> i32 {
    G_HISTORY_SCHEMA_VERSION
}
unsafe extern "C" fn impl_is_upgradable_history_schema(_this: *mut u8, _stored: i32) -> bool {
    true
}
unsafe extern "C" fn impl_upgrade_history_schema(_this: *mut u8, _stored: i32) {}

/// `_impl::History* InRealmHistoryImpl::_get_history_write()`
unsafe extern "C" fn impl_get_history_write(this: *mut u8) -> *mut u8 {
    m_history(this)
}

/// `std::unique_ptr<_impl::History> InRealmHistoryImpl::_create_history_read()` (sret)
unsafe extern "C-unwind" fn impl_create_history_read(ret: *mut *mut u8, this: *mut u8) -> *mut *mut u8 {
    let h = operator_new(HIST_SIZE);
    core::ptr::write_bytes(h, 0, HIST_SIZE);
    *fld::<*const u8>(h, 0) = IN_REALM_HISTORY_VTABLE.as_ptr().cast::<u8>().wrapping_add(16);
    // hist->initialize(m_history.get_alloc()) on a fresh (all-zero) object
    *fld::<*mut u8>(h, H_ALLOC) = *fld::<*mut u8>(m_history(this), H_ALLOC);
    *ret = h;
    ret
}

/// `version_type InRealmHistoryImpl::prepare_changeset(const char*, size_t, version_type)`
unsafe extern "C-unwind" fn impl_prepare_changeset(this: *mut u8, data: *const u8, size: usize, orig_version: u64) -> u64 {
    let h = m_history(this);
    // m_history.ensure_updated(orig_version)
    if *fld::<u8>(h, H_UPDATED) == 0 {
        h_update_from_parent(h, orig_version);
        *fld::<u8>(h, H_UPDATED) = 1;
    }
    h_add_changeset(h, data, size)
}

const IMPL_TYPEINFO_NAME: &[u8] = b"*N12_GLOBAL__N_118InRealmHistoryImplE\0";

static IMPL_TYPEINFO: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(IMPL_TYPEINFO_NAME.as_ptr()),
    Slot(&raw const TYPEINFO_REPLICATION),
];

/// `vtable for (anonymous namespace)::InRealmHistoryImpl` (41 slots, order
/// from `objdump -r` of the oracle's `.data.rel.ro`).
static IMPL_VTABLE: [Slot; 41] = [
    Slot(core::ptr::null()),
    Slot(IMPL_TYPEINFO.as_ptr().cast()),
    Slot(impl_d1 as *const u8),
    Slot(impl_d0 as *const u8),
    fp(r_add_class),
    fp(r_add_class_with_primary_key),
    fp(r_erase_class),
    fp(r_rename_class),
    fp(r_insert_column),
    fp(r_erase_column),
    Slot(replication_rename_column as *const u8),
    fp(r_add_int),
    fp(r_set),
    fp(r_list_set),
    fp(r_list_insert),
    fp(r_list_move),
    fp(r_list_erase),
    fp(r_list_clear),
    fp(r_set_insert),
    fp(r_set_erase),
    fp(r_set_clear),
    fp(r_dictionary_insert),
    fp(r_dictionary_set),
    fp(r_dictionary_erase),
    fp(r_dictionary_clear),
    fp(r_create_object),
    fp(r_create_object_with_primary_key),
    fp(r_remove_object),
    Slot(replication_typed_link_change as *const u8),
    fp(r_nullify_link),
    fp(r_link_list_nullify),
    Slot(impl_initialize as *const u8),
    Slot(impl_get_history_type as *const u8),
    Slot(impl_get_history_schema_version as *const u8),
    Slot(impl_is_upgradable_history_schema as *const u8),
    Slot(impl_upgrade_history_schema as *const u8),
    Slot(impl_get_history_write as *const u8),
    Slot(impl_create_history_read as *const u8),
    fp(r_do_initiate_transact),
    Slot(impl_prepare_changeset as *const u8),
    fp(r_finalize_changeset),
];

/// `std::unique_ptr<Replication> realm::make_in_realm_history()` (sret):
/// `new InRealmHistoryImpl()` with the inline `Replication()` constructor.
#[export_name = "_ZN5realm21make_in_realm_historyEv"]
pub unsafe extern "C-unwind" fn make_in_realm_history(ret: *mut *mut u8) -> *mut *mut u8 {
    let p = operator_new(IMPL_SIZE);
    core::ptr::write_bytes(p, 0, IMPL_SIZE);
    *ret = p;
    *fld::<*const u8>(p, 0) = IMPL_VTABLE.as_ptr().cast::<u8>().wrapping_add(16);
    *fld::<*const u8>(p, R_STREAM) = vt_point(&raw const VTABLE_TRANSACT_LOG_BUFFER_STREAM, 16);
    // m_encoder{m_stream}
    *fld::<*mut u8>(p, R_ENCODER + L::TransactLogEncoder_m_stream) = p.add(R_STREAM);
    *fld::<i64>(p, R_SELECTED_OBJ) = L::ObjKey_null_value;
    *fld::<u32>(p, R_SEL_COLL_TABLE) = L::TableKey_null_value;
    *fld::<i64>(p, R_SEL_COLL_OBJ) = L::ObjKey_null_value;
    *fld::<*const u8>(p, M_HISTORY) = IN_REALM_HISTORY_VTABLE.as_ptr().cast::<u8>().wrapping_add(16);
    ret
}
