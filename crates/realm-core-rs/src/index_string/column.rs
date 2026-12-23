//! `ClusterColumn`: the indexed column's values, read through the table's
//! cluster tree.

use super::vec::CVec;
use super::{fld, Mixed};
use crate::abi::layout as L;
use crate::cxx::PendingException;
use crate::table_view::ClusterState;
use core::ptr::null_mut;

/// `realm::ClusterColumn`
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ClusterColumn {
    pub(super) tree: *const u8,
    pub(super) col: i64,
    pub(super) tokenize: bool,
    pub(super) full_word: bool,
}
const _: () = assert!(core::mem::size_of::<ClusterColumn>() == L::ClusterColumn_SIZE);
const _: () = assert!(
    L::ClusterColumn_m_cluster_tree == 0
        && L::ClusterColumn_m_column_key == 8
        && L::ClusterColumn_m_tokenize == 16
        && L::ClusterColumn_m_full_word == 17
);

/// `ColKey` attribute bits (`attrs << 22`).
const COL_ATTR_LIST: i64 = 0x0800_0000;
const COL_ATTR_COLLECTION: i64 = 0x0e << 26; // List | Dictionary | Set
const COL_TYPE_SHIFT: u32 = 16;
const COL_TYPE_STRING: i64 = 2;
const COL_TYPE_MIXED: i64 = 6;

impl ClusterColumn {
    /// `ClusterColumn(const ClusterTree*, ColKey, IndexType)`;
    /// `fulltext` is `type == IndexType::Fulltext`.
    pub(super) fn new(tree: *const u8, col: i64, fulltext: bool) -> Self {
        let collection = (col as u32 as i64) & COL_ATTR_COLLECTION != 0;
        ClusterColumn { tree, col, tokenize: fulltext, full_word: fulltext | collection }
    }
}

#[inline]
fn col_type(col: i64) -> i64 {
    ((col as u32) >> COL_TYPE_SHIFT) as i64 & 0x3f
}

// ---------------------------------------------------------------------------
// Obj access
// ---------------------------------------------------------------------------

const OBJ_WORDS: usize = L::Obj_SIZE / 8;
pub(super) type Obj = [u64; OBJ_WORDS];
/// The bytes `CollectionBaseImpl::set_owner` copies into `m_obj_mem`.
const OBJ_COPY_BYTES: usize = 0x3d;

#[repr(C)]
struct TableRef {
    table: *mut u8,
    version: u64,
}

extern "C-unwind" {
    #[link_name = "_ZNK5realm11ClusterNode3getENS_6ObjKeyERNS0_5StateE"]
    fn cluster_node_get(node: *const u8, key: i64, st: *mut ClusterState);
    #[link_name = "_ZNK5realm11ClusterTree13get_table_refEv"]
    fn cluster_tree_get_table_ref(tree: *const u8) -> TableRef;
    #[link_name = "_ZN5realm3ObjC1ENS_8TableRefENS_6MemRefENS_6ObjKeyEm"]
    fn obj_c1(this: *mut u8, t: *mut u8, tv: u64, mem_addr: *mut u8, mem_ref: usize, key: i64, row: usize);
    #[link_name = "_ZNK5realm3Obj7get_anyENS_6ColKeyE"]
    fn obj_get_any(ret: *mut Mixed, obj: *const u8, col: i64);
    #[link_name = "_ZNK5realm3Obj11build_indexENS_6ColKeyE"]
    fn obj_build_index(obj: *const u8, col: i64) -> u64;
    #[link_name = "_ZNK5realm3Obj9get_allocEv"]
    fn obj_get_alloc(obj: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm15InvalidArgumentC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
    fn invalid_argument_c1(this: *mut u8, code: i32, len: usize, data: *const u8);
    #[link_name = "_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE10_M_releaseEv"]
    fn sp_release(cb: *mut u8);
    #[link_name = "_ZN5realm16CollectionParentD2Ev"]
    fn collection_parent_d2(this: *mut u8);
    #[link_name = "_ZN5realm10CollectionD2Ev"]
    fn collection_d2(this: *mut u8);
}

extern "C" {
    #[link_name = "_ZTVN5realm3LstINS_10StringDataEEE"]
    static LST_STRING_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm18CollectionBaseImplINS_7LstBaseEEE"]
    static CBI_LSTBASE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm19ObjCollectionParentE"]
    static OCP_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm14CollectionBaseE"]
    static COLLECTION_BASE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm15InvalidArgumentE"]
    static TI_INVALID_ARGUMENT: u8;
    #[link_name = "_ZN5realm15InvalidArgumentD1Ev"]
    fn invalid_argument_d1(this: *mut u8);
    #[link_name = "_ZTIN5realm16InvalidColumnKeyE"]
    static TI_INVALID_COLUMN_KEY: u8;
    #[link_name = "_ZTVN5realm16InvalidColumnKeyE"]
    static INVALID_COLUMN_KEY_VTABLE: [*const u8; 0];
    #[link_name = "_ZN5realm16InvalidColumnKeyD1Ev"]
    fn invalid_column_key_d1(this: *mut u8);
}

#[inline]
unsafe fn vt(table: *const [*const u8; 0], off: usize) -> *const u8 {
    table.cast::<u8>().add(off)
}

/// `const Obj obj{m_cluster_tree->get(key)};` as the oracle inlines it:
/// `ClusterNode::get` + `ClusterTree::get_table_ref` + `Obj(...)`.
unsafe fn tree_get(ret: *mut Obj, tree: *const u8, key: i64) {
    let mut st = ClusterState { split_key: 0, mem_addr: null_mut(), mem_ref: 0, index: usize::MAX };
    cluster_node_get(*fld::<*const u8>(tree, L::ClusterTree_m_root), key, &mut st);
    let tr = cluster_tree_get_table_ref(tree);
    obj_c1(ret.cast(), tr.table, tr.version, st.mem_addr, st.mem_ref as usize, key, st.index);
}

// ---------------------------------------------------------------------------
// Exports
// ---------------------------------------------------------------------------

/// `DataType ClusterColumn::get_data_type() const` →
/// `table->get_column_type(m_column_key)`, which is `m_column_key.get_type()`.
#[export_name = "_ZNK5realm13ClusterColumn13get_data_typeEv"]
pub unsafe extern "C" fn get_data_type(this: *const ClusterColumn) -> i32 {
    col_type((*this).col) as i32
}

/// `Mixed ClusterColumn::get_value(ObjKey) const`
#[export_name = "_ZNK5realm13ClusterColumn9get_valueENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn get_value(ret: *mut Mixed, this: *const ClusterColumn, key: i64) -> *mut Mixed {
    let mut obj: Obj = [0; OBJ_WORDS];
    tree_get(&mut obj, (*this).tree, key);
    obj_get_any(ret, obj.as_ptr().cast(), (*this).col);
    ret
}

// --- Lst<String> ------------------------------------------------------------

/// `sizeof(Lst<StringData>)`
pub(super) const LST_SIZE: usize = L::LstString_SIZE;
const LST_VT2: usize = 8;
const LST_OCP: usize = 0x10;
const LST_OBJ: usize = 0x30;
const LST_SP_CTRL: usize = 0x78;
const LST_INDEX: usize = 0x80;
const LST_COL: usize = 0x88;
const LST_NULLABLE: usize = 0xa4;
const LST_PARENT: usize = 0xa8;
const LST_ALLOC: usize = 0xb0;
const LST_TREE: usize = 0xb8;
const _: () = assert!(LST_SIZE == 0xc0);

/// `Lst<String> ClusterColumn::get_list(ObjKey) const` →
/// `obj.get_list<String>(m_column_key)`, i.e. the inline
/// `Lst<StringData>(obj, col)`: `Lst(ColKey)` (its checks), then the inline
/// `set_owner(obj, col)`.
#[export_name = "_ZNK5realm13ClusterColumn8get_listENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn get_list(ret: *mut u8, this: *const ClusterColumn, key: i64) -> *mut u8 {
    let mut obj: Obj = [0; OBJ_WORDS];
    tree_get(&mut obj, (*this).tree, key);
    let col = (*this).col;

    let p = ret;
    core::ptr::write_bytes(p, 0, LST_SIZE);
    *fld::<*const u8>(p, 0) = vt(&raw const LST_STRING_VTABLE, 0x10);
    *fld::<*const u8>(p, LST_VT2) = vt(&raw const LST_STRING_VTABLE, 0x190);
    *fld::<*const u8>(p, LST_OCP) = vt(&raw const OCP_VTABLE, 0x10);
    // m_obj_mem = Obj(): null key, then the {0, -1} pair and -1
    *fld::<i64>(p, LST_OBJ + 16) = -1;
    *fld::<u64>(p, LST_OBJ + 40) = u64::MAX;
    *fld::<u64>(p, LST_OBJ + 48) = u64::MAX;
    *fld::<i64>(p, LST_COL) = col;
    *fld::<u8>(p, LST_NULLABLE) = ((col as u64 >> 26) & 1) as u8;

    // Lst(ColKey): the list check, then check_column_type<StringData>.
    let is_list = col & COL_ATTR_LIST != 0;
    if !(is_list || col_type(col) == COL_TYPE_MIXED) {
        let e = PendingException::new(L::InvalidArgument_SIZE);
        let msg = b"Property not a list";
        invalid_argument_c1(e.ptr(), crate::error_codes::code::TypeMismatch, msg.len(), msg.as_ptr());
        e.throw(&raw const TI_INVALID_ARGUMENT, invalid_argument_d1);
    }
    if col != L::ColKey_null_value && col_type(col) != COL_TYPE_STRING {
        let e = PendingException::new(L::InvalidArgument_SIZE);
        let msg = b"Invalid column key";
        invalid_argument_c1(e.ptr(), crate::error_codes::code::InvalidProperty, msg.len(), msg.as_ptr());
        *fld::<*const u8>(e.ptr(), 0) = vt(&raw const INVALID_COLUMN_KEY_VTABLE, 0x10);
        e.throw(&raw const TI_INVALID_COLUMN_KEY, invalid_column_key_d1);
    }

    // set_owner(obj, col)
    core::ptr::copy_nonoverlapping(obj.as_ptr().cast::<u8>(), p.add(LST_OBJ), OBJ_COPY_BYTES);
    *fld::<*mut u8>(p, LST_PARENT) = p.add(LST_OCP);
    *fld::<u64>(p, LST_INDEX) = obj_build_index(obj.as_ptr().cast(), col);
    if obj[0] != 0 || obj[1] != 0 {
        *fld::<*mut u8>(p, LST_ALLOC) = obj_get_alloc(obj.as_ptr().cast());
    }
    ret
}

/// The inline `Lst<StringData>::~Lst()`.
pub(super) unsafe fn lst_destroy(p: *mut u8) {
    *fld::<*const u8>(p, 0) = vt(&raw const LST_STRING_VTABLE, 0x10);
    *fld::<*const u8>(p, LST_VT2) = vt(&raw const LST_STRING_VTABLE, 0x190);
    let tree = *fld::<*mut u8>(p, LST_TREE);
    if !tree.is_null() {
        super::delete_virtual(tree);
    }
    *fld::<*const u8>(p, 0) = vt(&raw const CBI_LSTBASE_VTABLE, 0x10);
    *fld::<*const u8>(p, LST_VT2) = vt(&raw const CBI_LSTBASE_VTABLE, 0x190);
    let cb = *fld::<*mut u8>(p, LST_SP_CTRL);
    if !cb.is_null() {
        sp_release(cb);
    }
    *fld::<*const u8>(p, LST_OCP) = vt(&raw const OCP_VTABLE, 0x10);
    collection_parent_d2(p.add(LST_OCP));
    *fld::<*const u8>(p, 0) = vt(&raw const COLLECTION_BASE_VTABLE, 0x10);
    collection_d2(p);
}

/// A `Lst<String>` temporary, destroyed with the scope.
pub(super) struct LocalLst {
    pub(super) buf: [u64; LST_SIZE / 8],
    live: bool,
}
impl LocalLst {
    pub(super) fn new() -> Self {
        LocalLst { buf: [0; LST_SIZE / 8], live: false }
    }
    pub(super) fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    pub(super) fn constructed(&mut self) {
        self.live = true;
    }
}
impl Drop for LocalLst {
    fn drop(&mut self) {
        if self.live {
            self.live = false;
            unsafe { lst_destroy(self.buf.as_mut_ptr().cast()) }
        }
    }
}

// --- get_all_keys -------------------------------------------------------------

/// `Cluster::node_size()`, called through the vtable (the oracle devirtualises
/// it only speculatively).
const NODE_SIZE_VSLOT: usize = 0x48;

/// The traverse lambda of `get_all_keys`: push every real key of the cluster.
unsafe extern "C-unwind" fn all_keys_cb(ret: *mut u8, cluster: *const u8) -> i32 {
    let v = &mut *(ret as *mut CVec<i64>);
    let node_size: unsafe extern "C-unwind" fn(*const u8) -> usize =
        core::mem::transmute(super::vfn(cluster, NODE_SIZE_VSLOT));
    let sz = node_size(cluster);
    for i in 0..sz {
        v.push(crate::cluster_tree::get_real_key(cluster, i));
    }
    0 // IteratorControl::AdvanceToNext
}

/// `std::vector<ObjKey> ClusterColumn::get_all_keys() const`
#[export_name = "_ZNK5realm13ClusterColumn12get_all_keysEv"]
pub unsafe extern "C-unwind" fn get_all_keys(ret: *mut CVec<i64>, this: *const ClusterColumn) -> *mut CVec<i64> {
    ret.write(CVec::new());
    struct Guard(*mut CVec<i64>);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { drop(super::vec::LocalVec(self.0.read())) }
        }
    }
    let g = Guard(ret);
    let tree = (*this).tree;
    (*ret).reserve(*fld::<usize>(tree, L::ClusterTree_m_size));
    crate::cluster_tree::tree_traverse(tree, ret.cast(), all_keys_cb as *const ());
    core::mem::forget(g);
    ret
}
