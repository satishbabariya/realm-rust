//! `Obj` (obj.cpp): object accessors.
//!
//! An `Obj` is 64 trivially copyable bytes: `TableRef m_table` {ptr, instance
//! version}, `ObjKey m_key`, `MemRef m_mem` {addr, ref}, `size_t m_row_ndx`,
//! `uint64_t m_storage_version`, `uint32_t m_version_counter`, `bool m_valid`.
//! Every member but the key is `mutable`: `const` member functions refresh the
//! accessor, so the Rust side always works through `*mut Obj`.
//!
//! Leaf accessors are built on the Rust stack exactly as the oracle builds
//! them (cluster/leaf.rs); the oracle's out-of-line calls (`TableRef::operator->`,
//! `Table::check_column`, `Table::get_search_index`, the leaf members, the
//! replication and search index virtuals) are made in the oracle's order, and
//! everything it inlines is mirrored here.
//!
//! The submodules hold the setters (set.rs), the backlink and link-nullifying
//! machinery (backlinks.rs), the collection accessors (collections.rs), the
//! path functions (path.rs) and the value comparisons (compare.rs). The local
//! classes' vtables (`LinkNullifier`, `LinkReplacer`, `BacklinkTraverser`,
//! `EmbeddedObjectLinkMigrator`) are in rtti.rs.

#![allow(clippy::missing_safety_doc)]

use core::sync::atomic::{AtomicU64, Ordering};

use crate::abi::array::{ArrayPtr, MemRef};
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::array_blob::BinaryData;
use crate::array_mixed::Mixed;
use crate::array_string_short::StringData;
use crate::array_timestamp::Timestamp;
use crate::cluster::leaf::{Kind, LeafBuf};
use crate::cxx::PendingException;
use crate::db::{p_bytes, LocalString, Printable};

pub(crate) mod backlinks;
pub(crate) mod collections;
pub(crate) mod compare;
pub(crate) mod path;
pub(crate) mod rtti;
pub(crate) mod set;

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

/// `TableRef` / `ConstTableRef`: {Table*, instance version}.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct TRef {
    pub(crate) ptr: *mut u8,
    pub(crate) ver: u64,
}
const _: () = assert!(core::mem::size_of::<TRef>() == L::TableRef_SIZE);
impl TRef {
    pub(crate) const NULL: TRef = TRef { ptr: core::ptr::null_mut(), ver: 0 };
}

/// `class Obj`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Obj {
    pub(crate) table: TRef,
    pub(crate) key: i64,
    pub(crate) mem_addr: *mut u8,
    pub(crate) mem_ref: usize,
    pub(crate) row: usize,
    pub(crate) storage_version: u64,
    pub(crate) version_counter: u32,
    pub(crate) valid: bool,
    _pad: [u8; 3],
}
const _: () = assert!(core::mem::size_of::<Obj>() == L::Obj_SIZE);
const _: () = assert!(L::Obj_m_table == 0 && L::Obj_m_key == 16);

impl Obj {
    /// `Obj()`: null table, `m_key` null, `m_row_ndx` and `m_storage_version`
    /// all ones, `m_valid` false.
    pub(crate) const fn null() -> Obj {
        Obj {
            table: TRef::NULL,
            key: NULL_KEY,
            mem_addr: core::ptr::null_mut(),
            mem_ref: 0,
            row: usize::MAX,
            storage_version: u64::MAX,
            version_counter: 0,
            valid: false,
            _pad: [0; 3],
        }
    }
    pub(crate) fn mem(&self) -> MemRef {
        MemRef { addr: self.mem_addr, r#ref: self.mem_ref }
    }
    /// `explicit operator bool()`: `m_table != nullptr`.
    pub(crate) fn truthy(&self) -> bool {
        !self.table.ptr.is_null()
    }
    /// `ObjLink(m_table->get_key(), m_key)` (`get_link()`).
    pub(crate) unsafe fn link(&self) -> ObjLink {
        ObjLink { key: self.key, table: table_key(tref_arrow(&self.table)) as u64 }
    }
}

/// `ObjLink` {ObjKey, TableKey}: 16 bytes in rax:rdx.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObjLink {
    pub(crate) key: i64,
    pub(crate) table: u64,
}
const _: () = assert!(core::mem::size_of::<ObjLink>() == 16);
/// `ObjLink::operator==`: the key and the 32-bit `TableKey`. The upper half
/// of the ABI table word is padding (unspecified when it comes from C++).
impl PartialEq for ObjLink {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key && self.table_key() == other.table_key()
    }
}
impl Eq for ObjLink {}
impl ObjLink {
    pub(crate) fn table_key(&self) -> u32 {
        self.table as u32
    }
    /// `explicit operator bool()`: both keys non-null.
    pub(crate) fn truthy(&self) -> bool {
        self.table_key() != TABLE_KEY_NULL && self.key != NULL_KEY
    }
    pub(crate) fn null() -> ObjLink {
        ObjLink { key: NULL_KEY, table: TABLE_KEY_NULL as u64 }
    }
}

pub(crate) const NULL_KEY: i64 = -1;
pub(crate) const TABLE_KEY_NULL: u32 = 0x7fff_ffff;
pub(crate) const COL_NULL: i64 = L::ColKey_null_value;

/// `ObjKey::is_unresolved()`: `value <= -2`.
#[inline]
pub(crate) fn key_unresolved(k: i64) -> bool {
    k < -1
}

// ColKey bits: index 0..16, type 16..22, attributes from 22.
pub(crate) const CT_INT: u64 = 0;
pub(crate) const CT_BOOL: u64 = 1;
pub(crate) const CT_STRING: u64 = 2;
pub(crate) const CT_BINARY: u64 = 4;
pub(crate) const CT_MIXED: u64 = 6;
pub(crate) const CT_TIMESTAMP: u64 = 8;
pub(crate) const CT_FLOAT: u64 = 9;
pub(crate) const CT_DOUBLE: u64 = 10;
pub(crate) const CT_DECIMAL: u64 = 11;
pub(crate) const CT_LINK: u64 = 12;
pub(crate) const CT_BACKLINK: u64 = 14;
pub(crate) const CT_OBJECTID: u64 = 15;
pub(crate) const CT_TYPEDLINK: u64 = 16;
pub(crate) const CT_UUID: u64 = 17;

pub(crate) const ATTR_NULLABLE: u64 = 1 << 26;
pub(crate) const ATTR_LIST: u64 = 1 << 27;
pub(crate) const ATTR_DICTIONARY: u64 = 1 << 28;
pub(crate) const ATTR_SET: u64 = 1 << 29;
pub(crate) const ATTR_COLLECTION: u64 = ATTR_LIST | ATTR_DICTIONARY | ATTR_SET;
const _: () = assert!(ATTR_COLLECTION == L::ColKey_collection_mask);

#[inline]
pub(crate) fn col_idx(c: i64) -> u32 {
    (c as u64 & 0xffff) as u32
}
#[inline]
pub(crate) fn col_type(c: i64) -> u64 {
    (c as u64 >> 16) & 0x3f
}
#[inline]
pub(crate) fn col_has(c: i64, attr: u64) -> bool {
    c as u64 & attr != 0
}

// Mixed::m_type is DataType + 1 (0 is null).
pub(crate) const MT_NULL: u32 = 0;
pub(crate) const MT_INT: u32 = 1;
pub(crate) const MT_BOOL: u32 = 2;
pub(crate) const MT_STRING: u32 = 3;
pub(crate) const MT_BINARY: u32 = 5;
pub(crate) const MT_TIMESTAMP: u32 = 9;
pub(crate) const MT_FLOAT: u32 = 10;
pub(crate) const MT_DOUBLE: u32 = 11;
pub(crate) const MT_DECIMAL: u32 = 12;
pub(crate) const MT_LINK: u32 = 13;
pub(crate) const MT_OBJECTID: u32 = 16;
pub(crate) const MT_TYPEDLINK: u32 = 17;
pub(crate) const MT_UUID: u32 = 18;
pub(crate) const MT_LIST: u32 = 20;
pub(crate) const MT_SET: u32 = 21;
pub(crate) const MT_DICTIONARY: u32 = 22;
const _: () = assert!(MT_TYPEDLINK == L::Mixed_TYPE_TYPEDLINK && MT_LINK == L::Mixed_TYPE_LINK);
const _: () = assert!(MT_OBJECTID == L::Mixed_TYPE_OBJECTID && MT_UUID == L::Mixed_TYPE_UUID);

/// `CollectionType`: List 19, Set 20, Dictionary 21 (the DataType values).
pub(crate) const COLL_LIST: i32 = 19;
pub(crate) const COLL_SET: i32 = 20;
pub(crate) const COLL_DICTIONARY: i32 = 21;

pub(crate) const fn mixed_null() -> Mixed {
    Mixed { m_type: MT_NULL, _pad: 0, w: [0; 2] }
}
pub(crate) fn mixed_int(v: i64) -> Mixed {
    Mixed { m_type: MT_INT, _pad: 0, w: [v as u64, 0] }
}
pub(crate) fn mixed_key(k: i64) -> Mixed {
    // Mixed(ObjKey): null for a null key.
    if k == NULL_KEY {
        mixed_null()
    } else {
        Mixed { m_type: MT_LINK, _pad: 0, w: [k as u64, 0] }
    }
}
pub(crate) fn mixed_link(l: ObjLink) -> Mixed {
    // Mixed(ObjLink): null when the link is null.
    if !l.truthy() {
        mixed_null()
    } else {
        Mixed { m_type: MT_TYPEDLINK, _pad: 0, w: [l.key as u64, l.table] }
    }
}
/// `Mixed(ref, CollectionType)`
pub(crate) fn mixed_ref(r: usize, t: i32) -> Mixed {
    Mixed { m_type: t as u32 + 1, _pad: 0, w: [r as u64, 0] }
}
#[inline]
pub(crate) fn m_is(m: &Mixed, mt: u32) -> bool {
    m.m_type == mt
}
pub(crate) fn m_link(m: &Mixed) -> ObjLink {
    ObjLink { key: m.w[0] as i64, table: m.w[1] }
}
/// `Mixed::is_unresolved_link()`
pub(crate) fn m_is_unresolved_link(m: &Mixed) -> bool {
    match m.m_type {
        MT_TYPEDLINK | MT_LINK => key_unresolved(m.w[0] as i64),
        _ => false,
    }
}
/// `Mixed::get_link()` of a `Link` value is not defined; `get<ObjKey>()`.
pub(crate) fn m_key(m: &Mixed) -> i64 {
    m.w[0] as i64
}

// ---------------------------------------------------------------------------
// Table and allocator helpers
// ---------------------------------------------------------------------------

#[inline]
pub(crate) unsafe fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.add(off) as *mut T
}

/// `Allocator::get_storage_version()`
#[inline]
pub(crate) unsafe fn storage_version(alloc: *const u8) -> u64 {
    (*fld::<AtomicU64>(alloc, L::Allocator_m_storage_versioning_counter)).load(Ordering::Acquire)
}
/// `Allocator::bump_content_version()`
#[inline]
pub(crate) unsafe fn bump_content_version(alloc: *const u8) {
    (*fld::<AtomicU64>(alloc, L::Allocator_m_content_versioning_counter)).fetch_add(1, Ordering::AcqRel);
}
/// `Allocator::is_read_only(ref)`: `ref < m_baseline`.
#[inline]
pub(crate) unsafe fn is_read_only(alloc: *const u8, r: usize) -> bool {
    r < (*fld::<AtomicU64>(alloc, L::Allocator_m_baseline)).load(Ordering::Relaxed) as usize
}

#[inline]
pub(crate) unsafe fn table_key(t: *const u8) -> u32 {
    *fld::<u32>(t, L::Table_m_key)
}
#[inline]
pub(crate) unsafe fn table_is_embedded(t: *const u8) -> bool {
    *fld::<u8>(t, L::Table_m_table_type) == L::Table_Type_Embedded
}
#[inline]
pub(crate) unsafe fn table_is_asymmetric(t: *const u8) -> bool {
    *fld::<u8>(t, L::Table_m_table_type) == 2
}
/// `Table::get_repl()`: `*m_repl`
#[inline]
pub(crate) unsafe fn table_repl(t: *const u8) -> *mut u8 {
    **fld::<*const *mut u8>(t, L::Table_m_repl)
}
/// `table->m_tombstones.get()`
#[inline]
pub(crate) unsafe fn table_tombstones(t: *const u8) -> *mut u8 {
    *fld::<*mut u8>(t, L::Table_m_tombstones)
}
#[inline]
pub(crate) unsafe fn table_clusters(t: *const u8) -> *mut u8 {
    t.add(L::Table_m_clusters) as *mut u8
}
#[inline]
pub(crate) unsafe fn table_spec(t: *const u8) -> *mut u8 {
    t.add(L::Table_m_spec) as *mut u8
}
/// `m_leaf_ndx2spec_ndx[idx]`
#[inline]
pub(crate) unsafe fn leaf_ndx2spec_ndx(t: *const u8, idx: u32) -> usize {
    let v = *fld::<*const usize>(t, L::Table_m_leaf_ndx2spec_ndx);
    *v.add(idx as usize)
}
/// `Table::get_column_name(ColKey)` (inline).
pub(crate) unsafe fn table_column_name(t: *const u8, col: i64) -> StringData {
    let spec_ndx = leaf_ndx2spec_ndx(t, col_idx(col));
    crate::array_string_short::get(t.add(L::Table_m_spec + L::Spec_m_names), spec_ndx)
}
/// `Group::table_name_to_class_name(name)`: strip a leading `"class_"`.
pub(crate) unsafe fn table_name_to_class_name(name: StringData) -> StringData {
    const PREFIX: &[u8] = b"class_";
    if name.size >= PREFIX.len() && core::slice::from_raw_parts(name.data, PREFIX.len()) == PREFIX {
        return StringData { data: name.data.add(PREFIX.len()), size: name.size - PREFIX.len() };
    }
    name
}
/// `Table::for_each_backlink_column(f)` (inline): over `m_leaf_ndx2colkey`,
/// skipping null keys and non-backlink columns, until `f` says stop (true).
/// Returns true if stopped.
pub(crate) unsafe fn for_each_backlink_column(t: *const u8, mut f: impl FnMut(i64) -> bool) -> bool {
    let v = fld::<[*const i64; 3]>(t, L::Table_m_leaf_ndx2colkey);
    let (mut p, end) = ((*v)[0], (*v)[1]);
    while p != end {
        let ck = *p;
        p = p.add(1);
        if ck == COL_NULL || col_type(ck) != CT_BACKLINK {
            continue;
        }
        if f(ck) {
            return true;
        }
    }
    false
}

/// `Table::get_object(key)`: `m_clusters.get(key)`.
pub(crate) unsafe fn table_get_object(t: *const u8, key: i64) -> Obj {
    tree_get(table_clusters(t), key)
}
/// `ClusterTree::get(ObjKey)` (inline): throws `KeyNotFound`.
pub(crate) unsafe fn tree_get(tree: *const u8, key: i64) -> Obj {
    let mut st = State::new();
    cluster_node_get(*fld::<*const u8>(tree, L::ClusterTree_m_root), key, &mut st);
    let t = cluster_tree_get_table_ref(tree);
    obj_new(t, st.mem(), key, st.index)
}
/// `ClusterTree::try_get_obj(ObjKey)` (inline).
pub(crate) unsafe fn tree_try_get_obj(tree: *const u8, key: i64) -> Obj {
    let mut st = State::new();
    cluster_tree_try_get(&mut st, tree, key);
    if st.index != usize::MAX {
        let t = cluster_tree_get_table_ref(tree);
        return obj_new(t, st.mem(), key, st.index);
    }
    Obj::null()
}

/// `ClusterNode::State` (32 bytes).
#[repr(C)]
pub(crate) struct State {
    pub(crate) split_key: i64,
    pub(crate) mem_addr: *mut u8,
    pub(crate) mem_ref: usize,
    pub(crate) index: usize,
}
const _: () = assert!(core::mem::size_of::<State>() == L::ClusterNodeState_SIZE);
const _: () = assert!(L::ClusterNodeState_mem == 8 && L::ClusterNodeState_index == 24);
impl State {
    pub(crate) fn new() -> State {
        State { split_key: 0, mem_addr: core::ptr::null_mut(), mem_ref: 0, index: usize::MAX }
    }
    pub(crate) fn mem(&self) -> MemRef {
        MemRef { addr: self.mem_addr, r#ref: self.mem_ref }
    }
}

/// `CascadeState` (64 bytes): mode, two vectors, `Group*`.
#[repr(C)]
pub(crate) struct CascadeState {
    pub(crate) mode: i32,
    _pad: u32,
    pub(crate) to_be_deleted: [usize; 3],
    pub(crate) to_be_nullified: [usize; 3],
    pub(crate) group: *mut u8,
}
const _: () = assert!(core::mem::size_of::<CascadeState>() == L::CascadeState_SIZE);
const _: () = assert!(L::CascadeState_m_to_be_deleted == 8 && L::CascadeState_m_to_be_nullified == 32);
pub(crate) const MODE_ALL: i32 = L::CascadeState_Mode_All;
pub(crate) const MODE_STRONG: i32 = L::CascadeState_Mode_Strong;
impl CascadeState {
    pub(crate) fn new(mode: i32) -> CascadeState {
        CascadeState { mode, _pad: 0, to_be_deleted: [0; 3], to_be_nullified: [0; 3], group: core::ptr::null_mut() }
    }
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        (self as *mut CascadeState).cast()
    }
}
impl Drop for CascadeState {
    fn drop(&mut self) {
        // ~vector<Link>, then ~vector<pair<TableKey, ObjKey>>.
        unsafe {
            for v in [&self.to_be_nullified, &self.to_be_deleted] {
                if v[0] != 0 {
                    crate::cxx::operator_delete(v[0] as *mut u8, v[2] - v[0]);
                }
            }
        }
    }
}

// ABI-identical redeclarations of symbols other modules declare with other
// pointee types.
#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZN5realm5Array3getEPKcm"]
    pub(crate) fn array_get_from_header(header: *const u8, ndx: usize) -> i64;
    #[link_name = "_ZNK5realm9Allocator9translateEm"]
    pub(crate) fn allocator_translate(alloc: *const u8, r: usize) -> *mut u8;
    #[link_name = "_ZNK5realm4Spec7get_keyEm"]
    pub(crate) fn spec_get_key(spec: *const u8, ndx: usize) -> i64;
    #[link_name = "_ZNK5realm13ConstTableRefcvbEv"]
    pub(crate) fn tref_bool(t: *const TRef) -> bool;
}

// ABI-identical redeclarations of symbols other modules declare with other
// pointee types.
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm8TableRefptEv"]
    pub(crate) fn tref_arrow(t: *const TRef) -> *mut u8;
    #[link_name = "_ZNK5realm13ConstTableRef5checkEv"]
    fn tref_check(t: *const TRef);
    #[link_name = "_ZNK5realm11ClusterNode3getENS_6ObjKeyERNS0_5StateE"]
    fn cluster_node_get(node: *const u8, key: i64, st: *mut State);
    #[link_name = "_ZNK5realm11ClusterTree13get_table_refEv"]
    pub(crate) fn cluster_tree_get_table_ref(tree: *const u8) -> TRef;
    #[link_name = "_ZNK5realm11ClusterTree7try_getENS_6ObjKeyE"]
    fn cluster_tree_try_get(ret: *mut State, tree: *const u8, key: i64) -> *mut State;
    #[link_name = "_ZNK5realm11ClusterTree8is_validENS_6ObjKeyE"]
    pub(crate) fn cluster_tree_is_valid(tree: *const u8, key: i64) -> bool;
    #[link_name = "_ZN5realm11ClusterTree5eraseENS_6ObjKeyERNS_12CascadeStateE"]
    pub(crate) fn cluster_tree_erase(tree: *mut u8, key: i64, state: *mut u8);

    #[link_name = "_ZNK5realm5Table12check_columnENS_6ColKeyE"]
    pub(crate) fn table_check_column(t: *const u8, col: i64);
    #[link_name = "_ZNK5realm5Table16get_search_indexENS_6ColKeyE"]
    pub(crate) fn table_get_search_index(t: *const u8, col: i64) -> *mut u8;
    #[link_name = "_ZNK5realm5Table8get_nameEv"]
    pub(crate) fn table_get_name(t: *const u8) -> StringData;
    #[link_name = "_ZNK5realm5Table22get_primary_key_columnEv"]
    pub(crate) fn table_get_primary_key_column(t: *const u8) -> i64;
    #[link_name = "_ZNK5realm5Table16get_parent_groupEv"]
    pub(crate) fn table_get_parent_group(t: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm5Table18get_opposite_tableENS_6ColKeyE"]
    pub(crate) fn table_get_opposite_table(t: *const u8, col: i64) -> TRef;
    #[link_name = "_ZNK5realm5Table19get_opposite_columnENS_6ColKeyE"]
    pub(crate) fn table_get_opposite_column(t: *const u8, col: i64) -> i64;
    #[link_name = "_ZNK5realm5Table20find_backlink_columnENS_6ColKeyENS_8TableKeyE"]
    pub(crate) fn table_find_backlink_column(t: *const u8, col: i64, tk: u32) -> i64;
    #[link_name = "_ZN5realm5Table27find_or_add_backlink_columnENS_6ColKeyENS_8TableKeyE"]
    pub(crate) fn table_find_or_add_backlink_column(t: *mut u8, col: i64, tk: u32) -> i64;
    #[link_name = "_ZNK5realm5Table19get_collection_typeENS_6ColKeyE"]
    pub(crate) fn table_get_collection_type(t: *const u8, col: i64) -> i32;
    #[link_name = "_ZN5realm5Table13remove_objectENS_6ObjKeyE"]
    fn table_remove_object(t: *mut u8, key: i64);
    #[link_name = "_ZN5realm5Table17invalidate_objectENS_6ObjKeyE"]
    fn table_invalidate_object(t: *mut u8, key: i64) -> i64;
    #[link_name = "_ZN5realm5Table16remove_recursiveERNS_12CascadeStateE"]
    pub(crate) fn table_remove_recursive(t: *mut u8, state: *mut u8);
    #[link_name = "_ZN5realm5Table20create_linked_objectEv"]
    pub(crate) fn table_create_linked_object(ret: *mut Obj, t: *mut u8) -> *mut Obj;
    #[link_name = "_ZN5realm5Table13create_objectENS_6ObjKeyERKNS_11FieldValuesE"]
    pub(crate) fn table_create_object(ret: *mut Obj, t: *mut u8, key: i64, values: *const u8) -> *mut Obj;
    #[link_name = "_ZNK5realm5Table14get_class_nameEv"]
    pub(crate) fn table_get_class_name(t: *const u8) -> StringData;
    #[link_name = "_ZNK5realm5Table15get_primary_keyENS_6ObjKeyE"]
    pub(crate) fn table_get_primary_key(ret: *mut Mixed, t: *const u8, key: i64) -> *mut Mixed;
    #[link_name = "_ZN5realm5_impl11TableFriend23get_opposite_link_tableERKNS_5TableENS_6ColKeyE"]
    fn table_friend_get_opposite_link_table(t: *const u8, col: i64) -> TRef;
    #[link_name = "_ZNK5realm5Table14get_column_keyENS_10StringDataE"]
    pub(crate) fn table_get_column_key(t: *const u8, name: StringData) -> i64;

    #[link_name = "_ZNK5realm5Group9get_tableENS_8TableKeyE"]
    pub(crate) fn group_get_table(g: *const u8, tk: u32) -> TRef;
    #[link_name = "_ZN5realm5Group10get_objectENS_7ObjLinkE"]
    pub(crate) fn group_get_object(ret: *mut Obj, g: *mut u8, key: i64, table: u64) -> *mut Obj;
    #[link_name = "_ZNK5realm5Group8validateENS_7ObjLinkE"]
    pub(crate) fn group_validate(g: *const u8, key: i64, table: u64);

    #[link_name = "_ZNK5realm4Spec19is_string_enum_typeEm"]
    fn spec_is_string_enum_type(spec: *const u8, ndx: usize) -> bool;
    #[link_name = "_ZN5realm4util9PrintableC1ENS_10StringDataE"]
    fn printable_c1_string_data(this: *mut Printable, s: StringData);
}

/// `m_table.unchecked_ptr()`
#[inline]
pub(crate) unsafe fn tp(o: *const Obj) -> *mut u8 {
    (*o).table.ptr
}
/// `m_table->` (the checked `TableRef::operator->`).
#[inline]
pub(crate) unsafe fn tarrow(o: *const Obj) -> *mut u8 {
    tref_arrow(&raw const (*o).table)
}
/// `get_table()->` on a copy of `m_table`.
#[inline]
pub(crate) unsafe fn get_table_arrow(o: *const Obj) -> *mut u8 {
    let t = (*o).table;
    tref_arrow(&t)
}

/// `Obj::get_tree_top()`
#[inline]
pub(crate) unsafe fn tree_top(o: *const Obj) -> *mut u8 {
    if key_unresolved((*o).key) {
        table_tombstones(tp(o))
    } else {
        table_clusters(tp(o))
    }
}

/// `Obj(TableRef, MemRef, ObjKey, size_t)`; `m_storage_version` from
/// `get_alloc()` (the checked `TableRef::operator->`).
pub(crate) unsafe fn obj_new(t: TRef, mem: MemRef, key: i64, row: usize) -> Obj {
    let mut o = Obj {
        table: t,
        key,
        mem_addr: mem.addr,
        mem_ref: mem.r#ref,
        row,
        storage_version: u64::MAX,
        version_counter: 0,
        valid: true,
        _pad: [0; 3],
    };
    o.storage_version = storage_version(tref_arrow(&o.table));
    o
}

// ---------------------------------------------------------------------------
// Exceptions
// ---------------------------------------------------------------------------

pub(crate) unsafe fn throw_logic_like(code: i32, msg: &[u8], vtable: *const u8, ti: *const u8, d1: unsafe extern "C" fn(*mut u8), ia: bool) -> ! {
    let pe = PendingException::new(L::Exception_SIZE);
    let e = pe.ptr();
    if ia {
        crate::exceptions::invalid_argument_c1(e, code, msg.len(), msg.as_ptr());
    } else {
        crate::exceptions::logic_error_c1(e, code, msg.len(), msg.as_ptr());
    }
    *(e as *mut *const u8) = vtable.wrapping_add(16);
    pe.throw(ti, d1)
}

/// `throw InvalidArgument(code, msg)`
#[cold]
pub(crate) unsafe fn throw_invalid_argument(code: i32, msg: &[u8]) -> ! {
    use crate::exceptions::InvalidArgument as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    throw_logic_like(code, msg, T::VTABLE.as_ptr().cast(), T::TI.as_ptr().cast(), d1, true)
}
/// `throw InvalidArgument(code, util::format(fmt, args...))`
#[cold]
pub(crate) unsafe fn throw_invalid_argument_fmt(code: i32, fmt: &core::ffi::CStr, args: &[Printable]) -> ! {
    use crate::exceptions::InvalidArgument as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let pe = PendingException::new(L::Exception_SIZE);
    let mut msg = LocalString::format(fmt, args);
    let e = pe.ptr();
    {
        let m = msg.bytes();
        crate::exceptions::invalid_argument_c1(e, code, m.len(), m.as_ptr());
    }
    msg.destroy();
    *(e as *mut *const u8) = (T::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(T::TI.as_ptr().cast(), d1)
}
/// `throw IllegalOperation(msg)`
#[cold]
pub(crate) unsafe fn throw_illegal_operation(msg: &[u8]) -> ! {
    use crate::exceptions::IllegalOperation as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    throw_logic_like(crate::error_codes::code::IllegalOperation, msg, T::VTABLE.as_ptr().cast(), T::TI.as_ptr().cast(), d1, false)
}
/// `throw IllegalOperation(util::format(fmt, args...))`
#[cold]
pub(crate) unsafe fn throw_illegal_operation_fmt(fmt: &core::ffi::CStr, args: &[Printable]) -> ! {
    use crate::exceptions::IllegalOperation as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let pe = PendingException::new(L::Exception_SIZE);
    let mut msg = LocalString::format(fmt, args);
    let e = pe.ptr();
    {
        let m = msg.bytes();
        crate::exceptions::logic_error_c1(e, crate::error_codes::code::IllegalOperation, m.len(), m.as_ptr());
    }
    msg.destroy();
    *(e as *mut *const u8) = (T::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(T::TI.as_ptr().cast(), d1)
}
/// `throw LogicError(code, msg)`
#[cold]
pub(crate) unsafe fn throw_logic_error(code: i32, msg: &[u8]) -> ! {
    use crate::exceptions::LogicError as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    throw_logic_like(code, msg, T::VTABLE.as_ptr().cast(), T::TI.as_ptr().cast(), d1, false)
}
/// `throw StaleAccessor(msg)`
#[cold]
pub(crate) unsafe fn throw_stale_accessor(msg: &[u8]) -> ! {
    use crate::exceptions::StaleAccessor as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    throw_logic_like(crate::error_codes::code::StaleAccessor, msg, T::VTABLE.as_ptr().cast(), T::TI.as_ptr().cast(), d1, false)
}
/// `throw NotNullable(Group::table_name_to_class_name(m_table->get_name()),
/// m_table->get_column_name(col_key))`. GCC evaluates the arguments right to
/// left.
#[cold]
pub(crate) unsafe fn throw_not_nullable(o: *const Obj, col: i64) -> ! {
    use crate::exceptions::NotNullable as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let pe = PendingException::new(L::Exception_SIZE);
    let prop = table_column_name(tarrow(o), col);
    let class = table_name_to_class_name(table_get_name(tarrow(o)));
    not_nullable_c1(pe.ptr(), &class, &prop);
    pe.throw(T::TI.as_ptr().cast(), d1)
}

/// `template <> NotNullable::NotNullable(const StringData&, const StringData&)`
/// (first emitted by obj.o).
#[export_name = "_ZN5realm11NotNullableC1INS_10StringDataES2_EERKT_RKT0_"]
pub unsafe extern "C-unwind" fn not_nullable_c1(this: *mut u8, object_type: *const StringData, property: *const StringData) {
    let mut args = [core::mem::zeroed::<Printable>(); 2];
    printable_c1_string_data(&mut args[0], *object_type);
    printable_c1_string_data(&mut args[1], *property);
    let mut msg = LocalString::format(c"Invalid null value for non-nullable property '%1.%2'.", &args);
    {
        let m = msg.bytes();
        crate::exceptions::invalid_argument_c2(this, crate::error_codes::code::PropertyNotNullable, m.len(), m.as_ptr());
    }
    *(this as *mut *const u8) = (crate::exceptions::NotNullable::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    msg.destroy();
}

/// `REALM_UNREACHABLE()` in obj.cpp.
#[cold]
pub(crate) unsafe fn unreachable_code(line: i64) -> ! {
    let mut empty = [0usize; 2];
    crate::terminate::terminate(b"Unreachable code\0".as_ptr(), OBJ_CPP.as_ptr(), line, &mut empty)
}
const OBJ_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/obj.cpp\0");

// ---------------------------------------------------------------------------
// Construction, allocator, refresh
// ---------------------------------------------------------------------------

/// `Obj::Obj(TableRef table, MemRef mem, ObjKey key, size_t row_ndx)`
#[export_name = "_ZN5realm3ObjC2ENS_8TableRefENS_6MemRefENS_6ObjKeyEm"]
pub unsafe extern "C-unwind" fn ctor_c2(this: *mut Obj, t_ptr: *mut u8, t_ver: u64, mem_addr: *mut u8, mem_ref: usize, key: i64, row: usize) {
    ctor_c1(this, t_ptr, t_ver, mem_addr, mem_ref, key, row)
}
#[export_name = "_ZN5realm3ObjC1ENS_8TableRefENS_6MemRefENS_6ObjKeyEm"]
pub unsafe extern "C-unwind" fn ctor_c1(this: *mut Obj, t_ptr: *mut u8, t_ver: u64, mem_addr: *mut u8, mem_ref: usize, key: i64, row: usize) {
    let o = &mut *this;
    o.table = TRef { ptr: t_ptr, ver: t_ver };
    o.key = key;
    o.mem_addr = mem_addr;
    o.mem_ref = mem_ref;
    o.row = row;
    o.storage_version = u64::MAX;
    o.version_counter = 0;
    o.valid = true;
    o.storage_version = storage_version(tref_arrow(&raw const o.table));
}

/// `Allocator& Obj::get_alloc() const`: the checked `m_table->m_alloc`.
#[export_name = "_ZNK5realm3Obj9get_allocEv"]
pub unsafe extern "C-unwind" fn get_alloc(this: *const Obj) -> *mut u8 {
    tarrow(this)
}
/// `Allocator& Obj::_get_alloc() const noexcept`
#[export_name = "_ZNK5realm3Obj10_get_allocEv"]
pub unsafe extern "C" fn _get_alloc(this: *const Obj) -> *mut u8 {
    tp(this)
}
/// `const Spec& Obj::get_spec() const`
#[export_name = "_ZNK5realm3Obj8get_specEv"]
pub unsafe extern "C" fn get_spec(this: *const Obj) -> *mut u8 {
    table_spec(tp(this))
}
/// `const ClusterTree* Obj::get_tree_top() const`
#[export_name = "_ZNK5realm3Obj12get_tree_topEv"]
pub unsafe extern "C" fn get_tree_top(this: *const Obj) -> *mut u8 {
    tree_top(this)
}
/// `Replication* Obj::get_replication() const`
#[export_name = "_ZNK5realm3Obj15get_replicationEv"]
pub unsafe extern "C-unwind" fn get_replication(this: *const Obj) -> *mut u8 {
    table_repl(tarrow(this))
}

/// `bool Obj::update() const`
#[export_name = "_ZNK5realm3Obj6updateEv"]
pub unsafe extern "C-unwind" fn update(this: *const Obj) -> bool {
    let o = this as *mut Obj;
    let new_obj = tree_get(tree_top(o), (*o).key);
    let changes = (*o).mem_addr != new_obj.mem_addr || (*o).row != new_obj.row;
    if changes {
        (*o).mem_addr = new_obj.mem_addr;
        (*o).mem_ref = new_obj.mem_ref;
        (*o).row = new_obj.row;
        (*o).version_counter = (*o).version_counter.wrapping_add(1);
    }
    (*o).storage_version = new_obj.storage_version;
    (*o).table = new_obj.table;
    changes
}

/// `Obj::_update_if_needed()` (inline)
#[inline]
pub(crate) unsafe fn _update_if_needed(o: *const Obj) -> bool {
    if storage_version(tp(o)) != (*o).storage_version {
        return update(o);
    }
    false
}

const UPDATE_STATUS_DETACHED: i32 = 0;
const UPDATE_STATUS_UPDATED: i32 = 1;
const UPDATE_STATUS_NO_CHANGE: i32 = 2;

/// `UpdateStatus Obj::update_if_needed() const`
#[export_name = "_ZNK5realm3Obj16update_if_neededEv"]
pub unsafe extern "C-unwind" fn update_if_needed(this: *const Obj) -> i32 {
    let o = this as *mut Obj;
    if !tref_bool(&raw const (*o).table) {
        return UPDATE_STATUS_DETACHED;
    }
    let current = storage_version(tp(o));
    if current != (*o).storage_version {
        let mut st = State::new();
        cluster_tree_try_get(&mut st, tree_top(o), (*o).key);
        if st.index == usize::MAX {
            return UPDATE_STATUS_DETACHED;
        }
        (*o).storage_version = current;
        if (*o).mem_addr != st.mem_addr || (*o).row != st.index {
            (*o).mem_addr = st.mem_addr;
            (*o).mem_ref = st.mem_ref;
            (*o).row = st.index;
            (*o).version_counter = (*o).version_counter.wrapping_add(1);
            return UPDATE_STATUS_UPDATED;
        }
    }
    UPDATE_STATUS_NO_CHANGE
}

/// `void Obj::checked_update_if_needed() const`
#[export_name = "_ZNK5realm3Obj24checked_update_if_neededEv"]
pub unsafe extern "C-unwind" fn checked_update_if_needed(this: *const Obj) {
    if update_if_needed(this) == UPDATE_STATUS_DETACHED {
        tref_check(&raw const (*this).table);
        // get_tree_top()->get(m_key): should always throw. The inlined
        // ClusterTree::get still builds the Obj, whose constructor reads the
        // storage version through the checked TableRef::operator->.
        let _ = tree_get(tree_top(this), (*this).key);
    }
}

/// `bool Obj::is_valid() const noexcept`
#[export_name = "_ZNK5realm3Obj8is_validEv"]
pub unsafe extern "C" fn is_valid(this: *const Obj) -> bool {
    let o = this as *mut Obj;
    if (*o).valid {
        (*o).valid = tref_bool(&raw const (*o).table)
            && (storage_version(tp(o)) == (*o).storage_version || cluster_tree_is_valid(tree_top_valid(o), (*o).key));
    }
    (*o).valid
}
/// `Table::is_valid(ObjKey)` picks the tree by the key, as `get_tree_top`.
#[inline]
unsafe fn tree_top_valid(o: *const Obj) -> *mut u8 {
    tree_top(o)
}

/// `void Obj::remove()`
#[export_name = "_ZN5realm3Obj6removeEv"]
pub unsafe extern "C-unwind" fn remove(this: *mut Obj) {
    table_remove_object(tarrow(this), (*this).key);
}
/// `void Obj::invalidate()`
#[export_name = "_ZN5realm3Obj10invalidateEv"]
pub unsafe extern "C-unwind" fn invalidate(this: *mut Obj) {
    (*this).key = table_invalidate_object(tarrow(this), (*this).key);
}

/// `ColKey Obj::get_column_key(StringData) const`
#[export_name = "_ZNK5realm3Obj14get_column_keyENS_10StringDataE"]
pub unsafe extern "C-unwind" fn get_column_key(this: *const Obj, name: StringData) -> i64 {
    table_get_column_key(get_table_arrow(this), name)
}
/// `TableKey Obj::get_table_key() const`
#[export_name = "_ZNK5realm3Obj13get_table_keyEv"]
pub unsafe extern "C-unwind" fn get_table_key(this: *const Obj) -> u32 {
    table_key(get_table_arrow(this))
}
/// `ObjLink Obj::get_link() const`
#[export_name = "_ZNK5realm3Obj8get_linkEv"]
pub unsafe extern "C-unwind" fn get_link(this: *const Obj) -> ObjLink {
    (*this).link()
}
/// `TableRef Obj::get_target_table(ColKey) const`
#[export_name = "_ZNK5realm3Obj16get_target_tableENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_target_table(this: *const Obj, col: i64) -> TRef {
    if tref_bool(&raw const (*this).table) {
        table_friend_get_opposite_link_table(tp(this), col)
    } else {
        TRef::NULL
    }
}
/// `TableRef Obj::get_target_table(ObjLink) const`
#[export_name = "_ZNK5realm3Obj16get_target_tableENS_7ObjLinkE"]
pub unsafe extern "C-unwind" fn get_target_table_link(this: *const Obj, key: i64, table: u64) -> TRef {
    let _ = key;
    if tref_bool(&raw const (*this).table) {
        group_get_table(table_get_parent_group(tp(this)), table as u32)
    } else {
        TRef::NULL
    }
}
/// `ColKey Obj::get_primary_key_column() const`
#[export_name = "_ZNK5realm3Obj22get_primary_key_columnEv"]
pub unsafe extern "C-unwind" fn get_primary_key_column(this: *const Obj) -> i64 {
    table_get_primary_key_column(tarrow(this))
}
/// `ColKey Obj::spec_ndx2colkey(size_t)`
#[export_name = "_ZN5realm3Obj15spec_ndx2colkeyEm"]
pub unsafe extern "C-unwind" fn spec_ndx2colkey(this: *mut Obj, ndx: usize) -> i64 {
    // Table::spec_ndx2colkey (inline): m_spec.get_key(ndx)
    spec_get_key(table_spec(get_table_arrow(this)), ndx)
}
/// `size_t Obj::colkey2spec_ndx(ColKey)`
#[export_name = "_ZN5realm3Obj15colkey2spec_ndxENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn colkey2spec_ndx(this: *mut Obj, col: i64) -> usize {
    leaf_ndx2spec_ndx(get_table_arrow(this), col_idx(col))
}

/// `StableIndex` (8 bytes): is_column, is_collection, i16 col_index, i32 salt.
#[inline]
pub(crate) fn stable_index(col: i64, salt: i64) -> u64 {
    let is_coll = col_has(col, ATTR_COLLECTION) as u64;
    1 | (is_coll << 8) | (((col_idx(col) as u16) as u64) << 16) | (((salt as i32) as u32 as u64) << 32)
}
#[inline]
pub(crate) fn si_is_collection(si: u64) -> bool {
    (si >> 8) as u8 != 0
}
/// `StableIndex::get_index()`: `unsigned(m_col_index)` of an `int16_t`.
#[inline]
pub(crate) fn si_index(si: u64) -> u32 {
    ((si >> 16) as u16 as i16) as i32 as u32
}
#[inline]
pub(crate) fn si_salt(si: u64) -> i64 {
    (si >> 32) as u32 as i32 as i64
}

/// `ArrayMixed values(_get_alloc()); values.init_from_ref(col ref);
/// values.get_key(m_row_ndx)`
unsafe fn mixed_key_at(o: *const Obj, idx: u32) -> i64 {
    let mut buf = LeafBuf::new();
    let leaf = buf.construct(Kind::Mixed, tp(o));
    let r = array_get_from_header((*o).mem_addr, idx as usize + 1) as usize;
    leaf.init_from_ref(r);
    crate::array_mixed::get_key(leaf.p, (*o).row)
}

/// `StableIndex Obj::build_index(ColKey) const`
#[export_name = "_ZNK5realm3Obj11build_indexENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn build_index(this: *const Obj, col: i64) -> u64 {
    if col_has(col, ATTR_COLLECTION) {
        return stable_index(col, 0);
    }
    _update_if_needed(this);
    let key = mixed_key_at(this, col_idx(col));
    stable_index(col, key)
}

/// `bool Obj::check_index(StableIndex) const`
#[export_name = "_ZNK5realm3Obj11check_indexENS_11StableIndexE"]
pub unsafe extern "C-unwind" fn check_index(this: *const Obj, si: u64) -> bool {
    if si_is_collection(si) {
        return true;
    }
    _update_if_needed(this);
    let key = mixed_key_at(this, si_index(si));
    key == si_salt(si)
}

/// `ref_type Obj::Internal::get_ref(const Obj&, ColKey)`
#[export_name = "_ZN5realm3Obj8Internal7get_refERKS0_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn internal_get_ref(obj: *const Obj, col: i64) -> usize {
    get_int(obj, col_idx(col)) as usize
}

// ---------------------------------------------------------------------------
// Getters
// ---------------------------------------------------------------------------

/// The column's leaf ref (`to_ref(Array::get(m_mem.get_addr(), idx + 1))`).
#[inline]
pub(crate) unsafe fn col_ref(o: *const Obj, idx: u32) -> usize {
    array_get_from_header((*o).mem_addr, idx as usize + 1) as usize
}

/// A leaf built on the stack and attached to the column's ref (`T values(alloc);
/// values.init_from_ref(ref);`).
pub(crate) unsafe fn leaf_at(buf: &mut LeafBuf, kind: Kind, alloc: *const u8, o: *const Obj, idx: u32) -> crate::cluster::leaf::Leaf {
    let leaf = buf.construct(kind, alloc);
    let r = col_ref(o, idx);
    leaf.init_from_ref(r);
    leaf
}

/// `ArrayIntNull::get(ndx)` (inline)
pub(crate) unsafe fn int_null_get(a: ArrayPtr, ndx: usize) -> Option<i64> {
    let v = a.get(ndx + 1);
    let null = a.get(0);
    if v == null {
        None
    } else {
        Some(v)
    }
}

/// `ArrayTimestamp::get(ndx)` (inline)
pub(crate) unsafe fn timestamp_get(p: *mut u8, ndx: usize) -> Timestamp {
    let secs = ArrayPtr(p.add(L::ArrayTimestamp_m_seconds));
    match int_null_get(secs, ndx) {
        None => Timestamp { seconds: 0, nanoseconds: 0, is_null: true },
        Some(s) => {
            let ns = ArrayPtr(p.add(L::ArrayTimestamp_m_nanoseconds)).get(ndx) as i32;
            Timestamp { seconds: s, nanoseconds: ns, is_null: false }
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptI64 {
    pub v: i64,
    pub engaged: bool,
}
const _: () = assert!(core::mem::size_of::<OptI64>() == 16);
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptBool {
    pub v: bool,
    pub engaged: bool,
}
const _: () = assert!(core::mem::size_of::<OptBool>() == 2);
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptF32 {
    pub v: f32,
    pub engaged: bool,
}
const _: () = assert!(core::mem::size_of::<OptF32>() == 8);
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptF64 {
    pub v: f64,
    pub engaged: bool,
}
const _: () = assert!(core::mem::size_of::<OptF64>() == 16);
/// `std::optional<ObjectId>` (13 bytes, returned in rax:rdx).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct R2 {
    pub lo: u64,
    pub hi: u64,
}
const _: () = assert!(core::mem::size_of::<R2>() == 16);
/// `Decimal128` returned in rax:rdx.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Dec {
    pub lo: u64,
    pub hi: u64,
}
const _: () = assert!(core::mem::size_of::<Dec>() == 16);

/// `template <> int64_t Obj::_get<int64_t>(ColKey::Idx) const`
#[export_name = "_ZNK5realm3Obj4_getIlEET_NS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn get_int(this: *const Obj, idx: u32) -> i64 {
    let alloc = tp(this);
    if storage_version(alloc) != (*this).storage_version {
        update(this);
    }
    let r = col_ref(this, idx);
    let header = allocator_translate(alloc, r);
    let width = crate::node::get_width_from_header(header);
    crate::array::get_direct_w(header.add(8), width, (*this).row)
}

/// `_get<util::Optional<int64_t>>`
#[export_name = "_ZNK5realm3Obj4_getISt8optionalIlEEET_NS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn get_opt_int(this: *const Obj, idx: u32) -> OptI64 {
    _update_if_needed(this);
    let mut buf = LeafBuf::new();
    let leaf = leaf_at(&mut buf, Kind::IntNull, tp(this), this, idx);
    match int_null_get(leaf.base(), (*this).row) {
        Some(v) => OptI64 { v, engaged: true },
        None => OptI64 { v: 0, engaged: false },
    }
}

/// `_get<bool>`: `ArrayBool` (an `Array`): `get(ndx) != 0`.
#[export_name = "_ZNK5realm3Obj4_getIbEET_NS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn get_bool(this: *const Obj, idx: u32) -> bool {
    _update_if_needed(this);
    let mut buf = LeafBuf::new();
    let leaf = leaf_at(&mut buf, Kind::BoolNull, tp(this), this, idx);
    leaf.base().get((*this).row) != 0
}

/// `_get<util::Optional<bool>>`: `ArrayBoolNull`, null is 3.
#[export_name = "_ZNK5realm3Obj4_getISt8optionalIbEEET_NS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn get_opt_bool(this: *const Obj, idx: u32) -> OptBool {
    _update_if_needed(this);
    let mut buf = LeafBuf::new();
    let leaf = leaf_at(&mut buf, Kind::BoolNull, tp(this), this, idx);
    let v = leaf.base().get((*this).row);
    if v == 3 {
        OptBool { v: false, engaged: false }
    } else {
        OptBool { v: v != 0, engaged: true }
    }
}

/// `BasicArray<T>` data at `ndx` (the leaf's `m_data`).
unsafe fn basic_bits(leaf: crate::cluster::leaf::Leaf, ndx: usize, w: usize) -> u64 {
    let d = leaf.base().data();
    if w == 4 {
        *d.cast::<u32>().add(ndx) as u64
    } else {
        *d.cast::<u64>().add(ndx)
    }
}
pub(crate) const NULL_FLOAT: u32 = 0x7fc0_00aa;
pub(crate) const NULL_DOUBLE: u64 = 0x7ff8_0000_0000_00aa;
/// `null::is_null_float<float>`: the exact bit pattern.
#[inline]
pub(crate) fn is_null_float_bits(b: u32) -> bool {
    b == NULL_FLOAT
}
#[inline]
pub(crate) fn is_null_double_bits(b: u64) -> bool {
    b == NULL_DOUBLE
}

/// `_get<util::Optional<float>>`
#[export_name = "_ZNK5realm3Obj4_getISt8optionalIfEEET_NS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn get_opt_float(this: *const Obj, idx: u32) -> OptF32 {
    _update_if_needed(this);
    let mut buf = LeafBuf::new();
    let leaf = leaf_at(&mut buf, Kind::Float, tp(this), this, idx);
    let b = basic_bits(leaf, (*this).row, 4) as u32;
    if is_null_float_bits(b) {
        OptF32 { v: 0.0, engaged: false }
    } else {
        OptF32 { v: f32::from_bits(b), engaged: true }
    }
}
/// `_get<util::Optional<double>>`
#[export_name = "_ZNK5realm3Obj4_getISt8optionalIdEEET_NS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn get_opt_double(this: *const Obj, idx: u32) -> OptF64 {
    _update_if_needed(this);
    let mut buf = LeafBuf::new();
    let leaf = leaf_at(&mut buf, Kind::Double, tp(this), this, idx);
    let b = basic_bits(leaf, (*this).row, 8);
    if is_null_double_bits(b) {
        OptF64 { v: 0.0, engaged: false }
    } else {
        OptF64 { v: f64::from_bits(b), engaged: true }
    }
}
/// `_get<float>` (a `BasicArray<float>`).
unsafe fn get_float(this: *const Obj, idx: u32) -> f32 {
    _update_if_needed(this);
    let mut buf = LeafBuf::new();
    let leaf = leaf_at(&mut buf, Kind::Float, tp(this), this, idx);
    f32::from_bits(basic_bits(leaf, (*this).row, 4) as u32)
}
unsafe fn get_double(this: *const Obj, idx: u32) -> f64 {
    _update_if_needed(this);
    let mut buf = LeafBuf::new();
    let leaf = leaf_at(&mut buf, Kind::Double, tp(this), this, idx);
    f64::from_bits(basic_bits(leaf, (*this).row, 8))
}

/// `template <> StringData Obj::_get<StringData>(ColKey::Idx) const`
#[export_name = "_ZNK5realm3Obj4_getINS_10StringDataEEET_NS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn get_string(this: *const Obj, idx: u32) -> StringData {
    let alloc = tp(this);
    if storage_version(alloc) != (*this).storage_version {
        update(this);
    }
    let r = col_ref(this, idx);
    let spec_ndx = leaf_ndx2spec_ndx(tarrow(this), idx);
    let spec = table_spec(tp(this));
    if spec_is_string_enum_type(spec, spec_ndx) {
        let mut buf = LeafBuf::new();
        let leaf = buf.construct(Kind::String, get_alloc(this));
        *fld::<*mut u8>(leaf.p, L::ArrayString_m_spec) = spec;
        *fld::<usize>(leaf.p, L::ArrayString_m_col_ndx) = spec_ndx;
        crate::array_string::init_from_ref(leaf.p, r);
        crate::array_string::get(leaf.p, (*this).row)
    } else {
        array_string_get_static(allocator_translate(alloc, r), (*this).row, alloc)
    }
}

/// `static StringData ArrayString::get(const char* header, size_t ndx,
/// Allocator&)` (inline).
unsafe fn array_string_get_static(header: *mut u8, ndx: usize, alloc: *mut u8) -> StringData {
    let flags = *header.add(4);
    if flags & 0x40 == 0 {
        return string_short_get_static(header, ndx);
    }
    let bin = if flags & 0x20 == 0 {
        crate::array_blobs_small::get_static(header, ndx, alloc)
    } else {
        big_blobs_get_static(header, ndx, alloc)
    };
    if bin.data.is_null() {
        StringData { data: core::ptr::null(), size: 0 }
    } else {
        StringData { data: bin.data, size: bin.size.wrapping_sub(1) }
    }
}
/// `ArrayStringShort::get(header, ndx, true)` (inline). `data[width - 1]` is a
/// (signed) `char`.
unsafe fn string_short_get_static(header: *mut u8, ndx: usize) -> StringData {
    let width = (1usize << (*header.add(4) & 7)) >> 1;
    let data = header.add(8 + ndx * width);
    if width == 0 {
        return StringData { data: core::ptr::null(), size: 0 };
    }
    let size = (width - 1).wrapping_sub(*data.add(width - 1) as i8 as isize as usize);
    if size == usize::MAX {
        return StringData { data: core::ptr::null(), size: 0 };
    }
    StringData { data, size }
}
/// `ArrayBigBlobs::get(header, ndx, alloc)` (inline).
unsafe fn big_blobs_get_static(header: *mut u8, ndx: usize, alloc: *mut u8) -> BinaryData {
    let blob_ref = array_get_from_header(header, ndx) as usize;
    if blob_ref == 0 {
        return BinaryData { data: core::ptr::null(), size: 0 };
    }
    let bh = allocator_translate(alloc, blob_ref);
    if *bh.add(4) & 0x20 == 0 {
        return BinaryData { data: bh.add(8), size: crate::abi::array::get_size_from_header(bh) };
    }
    BinaryData { data: core::ptr::null(), size: 0 }
}
/// `ArrayBinary::get(header, ndx, alloc)` (inline).
unsafe fn array_binary_get_static(header: *mut u8, ndx: usize, alloc: *mut u8) -> BinaryData {
    if *header.add(4) & 0x20 == 0 {
        crate::array_blobs_small::get_static(header, ndx, alloc)
    } else {
        big_blobs_get_static(header, ndx, alloc)
    }
}

/// `template <> BinaryData Obj::_get<BinaryData>(ColKey::Idx) const`
#[export_name = "_ZNK5realm3Obj4_getINS_10BinaryDataEEET_NS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn get_binary(this: *const Obj, idx: u32) -> BinaryData {
    let alloc = tp(this);
    if storage_version(alloc) != (*this).storage_version {
        update(this);
    }
    let r = col_ref(this, idx);
    array_binary_get_static(allocator_translate(alloc, r), (*this).row, alloc)
}

/// `_get<Timestamp>`
#[export_name = "_ZNK5realm3Obj4_getINS_9TimestampEEET_NS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn get_timestamp(this: *const Obj, idx: u32) -> Timestamp {
    _update_if_needed(this);
    let mut buf = LeafBuf::new();
    let leaf = leaf_at(&mut buf, Kind::Timestamp, tp(this), this, idx);
    timestamp_get(leaf.p, (*this).row)
}

/// `_get<Decimal128>`
#[export_name = "_ZNK5realm3Obj4_getINS_10Decimal128EEET_NS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn get_decimal(this: *const Obj, idx: u32) -> Dec {
    _update_if_needed(this);
    let mut buf = LeafBuf::new();
    let leaf = leaf_at(&mut buf, Kind::Decimal, tp(this), this, idx);
    let d: Decimal128 = crate::array_decimal128::get(leaf.p, (*this).row);
    core::mem::transmute::<Decimal128, Dec>(d)
}

/// `_get<util::Optional<ObjectId>>`
#[export_name = "_ZNK5realm3Obj4_getISt8optionalINS_8ObjectIdEEEET_NS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn get_opt_object_id(this: *const Obj, idx: u32) -> R2 {
    _update_if_needed(this);
    let mut buf = LeafBuf::new();
    let leaf = leaf_at(&mut buf, Kind::ObjectIdNull, tp(this), this, idx);
    let r = crate::array_fixed_bytes::object_id::null_get(leaf.p, (*this).row);
    R2 { lo: r.lo, hi: r.hi }
}

/// `_get<util::Optional<UUID>>` (17 bytes through sret).
#[export_name = "_ZNK5realm3Obj4_getISt8optionalINS_4UUIDEEEET_NS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn get_opt_uuid(ret: *mut u8, this: *const Obj, idx: u32) -> *mut u8 {
    _update_if_needed(this);
    let mut buf = LeafBuf::new();
    let leaf = leaf_at(&mut buf, Kind::UuidNull, tp(this), this, idx);
    crate::array_fixed_bytes::uuid::null_get(ret, leaf.p, (*this).row);
    ret
}

/// `Mixed Obj::get_unfiltered_mixed(ColKey::Idx) const`
#[export_name = "_ZNK5realm3Obj20get_unfiltered_mixedENS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn get_unfiltered_mixed(ret: *mut Mixed, this: *const Obj, idx: u32) -> *mut Mixed {
    let mut buf = LeafBuf::new();
    let leaf = leaf_at(&mut buf, Kind::Mixed, get_alloc(this), this, idx);
    crate::array_mixed::get(ret, leaf.p, (*this).row);
    ret
}
pub(crate) unsafe fn unfiltered_mixed(o: *const Obj, idx: u32) -> Mixed {
    let mut m = mixed_null();
    get_unfiltered_mixed(&mut m, o, idx);
    m
}

/// `template <> Mixed Obj::_get<Mixed>(ColKey::Idx) const`
#[export_name = "_ZNK5realm3Obj4_getINS_5MixedEEET_NS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn get_mixed(ret: *mut Mixed, this: *const Obj, idx: u32) -> *mut Mixed {
    _update_if_needed(this);
    let m = unfiltered_mixed(this, idx);
    *ret = if m_is_unresolved_link(&m) { mixed_null() } else { m };
    ret
}
pub(crate) unsafe fn mixed_at(o: *const Obj, idx: u32) -> Mixed {
    let mut m = mixed_null();
    get_mixed(&mut m, o, idx);
    m
}

/// `ArrayKey::get(ndx)`: stored value − 1.
unsafe fn key_leaf_get(leaf: crate::cluster::leaf::Leaf, ndx: usize) -> i64 {
    leaf.base().get(ndx).wrapping_sub(1)
}

/// `template <> ObjKey Obj::_get<ObjKey>(ColKey::Idx) const`
#[export_name = "_ZNK5realm3Obj4_getINS_6ObjKeyEEET_NS_6ColKey3IdxE"]
pub unsafe extern "C-unwind" fn get_key(this: *const Obj, idx: u32) -> i64 {
    _update_if_needed(this);
    let mut buf = LeafBuf::new();
    let leaf = leaf_at(&mut buf, Kind::Key, tp(this), this, idx);
    let k = key_leaf_get(leaf, (*this).row);
    if key_unresolved(k) {
        NULL_KEY
    } else {
        k
    }
}

/// `ObjKey Obj::get_unfiltered_link(ColKey) const`
#[export_name = "_ZNK5realm3Obj19get_unfiltered_linkENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_unfiltered_link(this: *const Obj, col: i64) -> i64 {
    let mut buf = LeafBuf::new();
    let leaf = leaf_at(&mut buf, Kind::Key, get_alloc(this), this, col_idx(col));
    key_leaf_get(leaf, (*this).row)
}

/// `bool Obj::is_unresolved(ColKey) const`
#[export_name = "_ZNK5realm3Obj13is_unresolvedENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn is_unresolved(this: *const Obj, col: i64) -> bool {
    table_check_column(tarrow(this), col);
    _update_if_needed(this);
    key_unresolved(get_unfiltered_link(this, col))
}

/// `ArrayTypedLink::get(ndx)` (inline): two slots per row.
pub(crate) unsafe fn typed_link_get(a: ArrayPtr, ndx: usize) -> ObjLink {
    let n = ndx << 1;
    let tk = a.get(n);
    if tk == 0 {
        return ObjLink::null();
    }
    let k = a.get(n + 1);
    ObjLink { key: k.wrapping_sub(1), table: (tk.wrapping_sub(1) as u32 & 0x7fff_ffff) as u64 }
}

/// `get<T>` common prologue: `m_table->check_column(col_key)`.
#[inline]
unsafe fn check(this: *const Obj, col: i64) {
    table_check_column(tarrow(this), col);
}

/// `template <> int64_t Obj::get<int64_t>(ColKey) const`
#[export_name = "_ZNK5realm3Obj3getIlEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_int(this: *const Obj, col: i64) -> i64 {
    check(this, col);
    if col_has(col, ATTR_NULLABLE) {
        let v = get_opt_int(this, col_idx(col));
        if !v.engaged {
            throw_illegal_operation(b"Obj::get<int64_t> cannot return null");
        }
        v.v
    } else {
        get_int(this, col_idx(col))
    }
}
/// `template <> bool Obj::get<bool>(ColKey) const`
#[export_name = "_ZNK5realm3Obj3getIbEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_bool(this: *const Obj, col: i64) -> bool {
    check(this, col);
    if col_has(col, ATTR_NULLABLE) {
        let v = get_opt_bool(this, col_idx(col));
        if !v.engaged {
            throw_illegal_operation(b"Obj::get<int64_t> cannot return null");
        }
        v.v
    } else {
        get_bool(this, col_idx(col))
    }
}
#[export_name = "_ZNK5realm3Obj3getISt8optionalIlEEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_opt_int(this: *const Obj, col: i64) -> OptI64 {
    check(this, col);
    get_opt_int(this, col_idx(col))
}
#[export_name = "_ZNK5realm3Obj3getISt8optionalIbEEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_opt_bool(this: *const Obj, col: i64) -> OptBool {
    check(this, col);
    get_opt_bool(this, col_idx(col))
}
#[export_name = "_ZNK5realm3Obj3getIfEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_float(this: *const Obj, col: i64) -> f32 {
    check(this, col);
    get_float(this, col_idx(col))
}
#[export_name = "_ZNK5realm3Obj3getISt8optionalIfEEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_opt_float(this: *const Obj, col: i64) -> OptF32 {
    check(this, col);
    get_opt_float(this, col_idx(col))
}
#[export_name = "_ZNK5realm3Obj3getIdEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_double(this: *const Obj, col: i64) -> f64 {
    check(this, col);
    get_double(this, col_idx(col))
}
#[export_name = "_ZNK5realm3Obj3getISt8optionalIdEEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_opt_double(this: *const Obj, col: i64) -> OptF64 {
    check(this, col);
    get_opt_double(this, col_idx(col))
}
#[export_name = "_ZNK5realm3Obj3getINS_10StringDataEEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_string(this: *const Obj, col: i64) -> StringData {
    check(this, col);
    get_string(this, col_idx(col))
}
#[export_name = "_ZNK5realm3Obj3getINS_10BinaryDataEEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_binary(this: *const Obj, col: i64) -> BinaryData {
    check(this, col);
    get_binary(this, col_idx(col))
}
#[export_name = "_ZNK5realm3Obj3getINS_9TimestampEEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_timestamp(this: *const Obj, col: i64) -> Timestamp {
    check(this, col);
    get_timestamp(this, col_idx(col))
}
#[export_name = "_ZNK5realm3Obj3getINS_10Decimal128EEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_decimal(this: *const Obj, col: i64) -> Dec {
    check(this, col);
    get_decimal(this, col_idx(col))
}
/// `get<ObjectId>`: `ArrayObjectId` (non-null leaf): the 12 bytes.
#[export_name = "_ZNK5realm3Obj3getINS_8ObjectIdEEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_object_id(this: *const Obj, col: i64) -> R2 {
    check(this, col);
    let r = get_opt_object_id(this, col_idx(col));
    R2 { lo: r.lo, hi: r.hi & 0xffff_ffff }
}
#[export_name = "_ZNK5realm3Obj3getISt8optionalINS_8ObjectIdEEEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_opt_object_id(this: *const Obj, col: i64) -> R2 {
    check(this, col);
    get_opt_object_id(this, col_idx(col))
}
#[export_name = "_ZNK5realm3Obj3getISt8optionalINS_4UUIDEEEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_opt_uuid(ret: *mut u8, this: *const Obj, col: i64) -> *mut u8 {
    check(this, col);
    get_opt_uuid(ret, this, col_idx(col))
}
/// `get<UUID>` (16 bytes in rax:rdx).
#[export_name = "_ZNK5realm3Obj3getINS_4UUIDEEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_uuid(this: *const Obj, col: i64) -> R2 {
    check(this, col);
    let mut o = [0u8; 17];
    get_opt_uuid(o.as_mut_ptr(), this, col_idx(col));
    core::ptr::read_unaligned(o.as_ptr().cast::<R2>())
}
#[export_name = "_ZNK5realm3Obj3getINS_6ObjKeyEEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_key(this: *const Obj, col: i64) -> i64 {
    check(this, col);
    get_key(this, col_idx(col))
}
#[export_name = "_ZNK5realm3Obj3getINS_5MixedEEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_mixed(ret: *mut Mixed, this: *const Obj, col: i64) -> *mut Mixed {
    check(this, col);
    get_mixed(ret, this, col_idx(col))
}
/// `_get<ObjLink>` (generic): `ArrayTypedLink` leaf.
unsafe fn get_obj_link(this: *const Obj, idx: u32) -> ObjLink {
    _update_if_needed(this);
    let mut buf = LeafBuf::new();
    let leaf = leaf_at(&mut buf, Kind::TypedLink, tp(this), this, idx);
    typed_link_get(leaf.base(), (*this).row)
}
#[export_name = "_ZNK5realm3Obj3getINS_7ObjLinkEEET_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_t_obj_link(this: *const Obj, col: i64) -> ObjLink {
    check(this, col);
    get_obj_link(this, col_idx(col))
}

/// `Mixed Obj::get_any(ColKey) const`
#[export_name = "_ZNK5realm3Obj7get_anyENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_any(ret: *mut Mixed, this: *const Obj, col: i64) -> *mut Mixed {
    check(this, col);
    let idx = col_idx(col);
    if col_has(col, ATTR_COLLECTION) {
        let r = get_int(this, idx) as usize;
        let t = table_get_collection_type(get_table_arrow(this), col);
        *ret = mixed_ref(r, t);
        return ret;
    }
    *ret = match col_type(col) {
        CT_INT => {
            if col_has(col, ATTR_NULLABLE) {
                let v = get_opt_int(this, idx);
                if v.engaged {
                    mixed_int(v.v)
                } else {
                    mixed_null()
                }
            } else {
                mixed_int(get_int(this, idx))
            }
        }
        CT_BOOL => {
            let v = get_opt_bool(this, idx);
            if v.engaged {
                Mixed { m_type: MT_BOOL, _pad: 0, w: [v.v as u64, 0] }
            } else {
                mixed_null()
            }
        }
        CT_FLOAT => {
            let v = get_opt_float(this, idx);
            mixed_float_opt(v)
        }
        CT_DOUBLE => {
            let v = get_opt_double(this, idx);
            mixed_double_opt(v)
        }
        CT_STRING => mixed_string(get_string(this, idx)),
        CT_BINARY => {
            let b = get_binary(this, idx);
            if b.data.is_null() {
                mixed_null()
            } else {
                Mixed { m_type: MT_BINARY, _pad: 0, w: [b.data as u64, b.size as u64] }
            }
        }
        CT_MIXED => mixed_at(this, idx),
        CT_TIMESTAMP => mixed_timestamp(get_timestamp(this, idx)),
        CT_DECIMAL => mixed_decimal(get_decimal(this, idx)),
        CT_OBJECTID => {
            let r = get_opt_object_id(this, idx);
            if (r.hi >> 32) & 0xff != 0 {
                Mixed { m_type: MT_OBJECTID, _pad: 0, w: [r.lo, r.hi & 0xffff_ffff] }
            } else {
                mixed_null()
            }
        }
        CT_UUID => {
            let mut o = [0u8; 17];
            get_opt_uuid(o.as_mut_ptr(), this, idx);
            if o[16] != 0 {
                let r = core::ptr::read_unaligned(o.as_ptr().cast::<R2>());
                Mixed { m_type: MT_UUID, _pad: 0, w: [r.lo, r.hi] }
            } else {
                mixed_null()
            }
        }
        CT_LINK => mixed_key(get_key(this, idx)),
        _ => unreachable_code(651),
    };
    ret
}
pub(crate) unsafe fn any_at(o: *const Obj, col: i64) -> Mixed {
    let mut m = mixed_null();
    get_any(&mut m, o, col);
    m
}

/// `Mixed(util::Optional<float>)`: null if disengaged or the null pattern.
pub(crate) fn mixed_float_opt(v: OptF32) -> Mixed {
    if v.engaged && !is_null_float_bits(v.v.to_bits()) {
        Mixed { m_type: MT_FLOAT, _pad: 0, w: [v.v.to_bits() as u64, 0] }
    } else {
        mixed_null()
    }
}
pub(crate) fn mixed_double_opt(v: OptF64) -> Mixed {
    if v.engaged && !is_null_double_bits(v.v.to_bits()) {
        Mixed { m_type: MT_DOUBLE, _pad: 0, w: [v.v.to_bits(), 0] }
    } else {
        mixed_null()
    }
}
/// `Mixed(StringData)`: null for a null string.
pub(crate) fn mixed_string(s: StringData) -> Mixed {
    if s.data.is_null() {
        mixed_null()
    } else {
        Mixed { m_type: MT_STRING, _pad: 0, w: [s.data as u64, s.size as u64] }
    }
}
pub(crate) fn mixed_timestamp(t: Timestamp) -> Mixed {
    if t.is_null {
        mixed_null()
    } else {
        let mut m = Mixed { m_type: MT_TIMESTAMP, _pad: 0, w: [0; 2] };
        unsafe { core::ptr::write(m.w.as_mut_ptr().cast::<Timestamp>(), t) };
        m
    }
}
/// `Mixed(Decimal128)`: null for the null decimal.
pub(crate) unsafe fn mixed_decimal(d: Dec) -> Mixed {
    let dd: Decimal128 = core::mem::transmute(d);
    if crate::decimal128::is_null(&raw const dd) {
        mixed_null()
    } else {
        Mixed { m_type: MT_DECIMAL, _pad: 0, w: [d.lo, d.hi] }
    }
}

/// `Mixed Obj::get_primary_key() const`
#[export_name = "_ZNK5realm3Obj15get_primary_keyEv"]
pub unsafe extern "C-unwind" fn get_primary_key(ret: *mut Mixed, this: *const Obj) -> *mut Mixed {
    let col = table_get_primary_key_column(tarrow(this));
    if col != COL_NULL {
        get_any(ret, this, col)
    } else {
        *ret = mixed_key((*this).key);
        ret
    }
}

/// `Obj Obj::_get_linked_object(ColKey, Mixed) const`
#[export_name = "_ZNK5realm3Obj18_get_linked_objectENS_6ColKeyENS_5MixedE"]
pub unsafe extern "C-unwind" fn _get_linked_object(ret: *mut Obj, this: *const Obj, col: i64, link: Mixed) -> *mut Obj {
    *ret = linked_object(this, col, &link);
    ret
}
pub(crate) unsafe fn linked_object(this: *const Obj, col: i64, link: &Mixed) -> Obj {
    if link.m_type == MT_NULL {
        return Obj::null();
    }
    let target = if m_is(link, MT_TYPEDLINK) {
        group_get_table(table_get_parent_group(tarrow(this)), m_link(link).table_key())
    } else {
        get_target_table(this, col)
    };
    table_get_object(tref_arrow(&target), m_key(link))
}

/// `Obj Obj::get_parent_object() const`
#[export_name = "_ZNK5realm3Obj17get_parent_objectEv"]
pub unsafe extern "C-unwind" fn get_parent_object(ret: *mut Obj, this: *const Obj) -> *mut Obj {
    let mut obj = Obj::null();
    checked_update_if_needed(this);
    if !table_is_embedded(tarrow(this)) {
        throw_logic_error(crate::error_codes::code::TopLevelObject, b"Object is not embedded");
    }
    for_each_backlink_column(tarrow(this), |bl_col| {
        if backlinks::get_backlink_cnt(this, bl_col) == 1 {
            let k = backlinks::get_backlink(this, bl_col, 0);
            let t = table_get_opposite_table(tarrow(this), bl_col);
            obj = table_get_object(tref_arrow(&t), k);
            return true;
        }
        false
    });
    *ret = obj;
    ret
}

// ---------------------------------------------------------------------------
// is_null
// ---------------------------------------------------------------------------

unsafe fn do_is_null(this: *const Obj, kind: Kind, idx: u32) -> bool {
    let row = (*this).row;
    let mut buf = LeafBuf::new();
    let leaf = buf.construct(kind, get_alloc(this));
    let r = col_ref(this, idx);
    if kind == Kind::String {
        let spec_ndx = leaf_ndx2spec_ndx(tarrow(this), idx);
        *fld::<*mut u8>(leaf.p, L::ArrayString_m_spec) = table_spec(tp(this));
        *fld::<usize>(leaf.p, L::ArrayString_m_col_ndx) = spec_ndx;
    }
    leaf.init_from_ref(r);
    match kind {
        Kind::IntNull => int_null_get(leaf.base(), row).is_none(),
        Kind::BoolNull => leaf.base().get(row) == 3,
        Kind::Float => is_null_float_bits(basic_bits(leaf, row, 4) as u32),
        Kind::Double => is_null_double_bits(basic_bits(leaf, row, 8)),
        Kind::String => crate::array_string::is_null(leaf.p, row),
        Kind::Binary => crate::array_binary::is_null(leaf.p, row),
        Kind::Mixed => {
            let mut m = mixed_null();
            crate::array_mixed::get(&mut m, leaf.p, row);
            m.m_type == MT_NULL
        }
        Kind::Timestamp => int_null_get(ArrayPtr(leaf.p.add(L::ArrayTimestamp_m_seconds)), row).is_none(),
        Kind::Key => {
            // ArrayKey::is_null: `!key || key.is_unresolved()` (null is -1,
            // unresolved keys are <= -2)
            let k = key_leaf_get(leaf, row);
            k == NULL_KEY || k <= -2
        }
        Kind::ObjectIdNull => crate::array_fixed_bytes::object_id::is_null(leaf.p, row),
        Kind::Decimal => {
            let d = crate::array_decimal128::get(leaf.p, row);
            crate::decimal128::is_null(&raw const d)
        }
        Kind::UuidNull => crate::array_fixed_bytes::uuid::is_null(leaf.p, row),
        _ => false,
    }
}

macro_rules! do_is_null_export {
    ($name:ident, $sym:literal, $kind:expr) => {
        #[export_name = $sym]
        pub unsafe extern "C-unwind" fn $name(this: *const Obj, idx: u32) -> bool {
            do_is_null(this, $kind, idx)
        }
    };
}
do_is_null_export!(do_is_null_mixed, "_ZNK5realm3Obj10do_is_nullINS_10ArrayMixedEEEbNS_6ColKey3IdxE", Kind::Mixed);
do_is_null_export!(do_is_null_binary, "_ZNK5realm3Obj10do_is_nullINS_11ArrayBinaryEEEbNS_6ColKey3IdxE", Kind::Binary);
do_is_null_export!(do_is_null_string, "_ZNK5realm3Obj10do_is_nullINS_11ArrayStringEEEbNS_6ColKey3IdxE", Kind::String);
do_is_null_export!(do_is_null_timestamp, "_ZNK5realm3Obj10do_is_nullINS_14ArrayTimestampEEEbNS_6ColKey3IdxE", Kind::Timestamp);

/// `bool Obj::is_null(ColKey) const`
#[export_name = "_ZNK5realm3Obj7is_nullENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn is_null(this: *const Obj, col: i64) -> bool {
    checked_update_if_needed(this);
    let idx = col_idx(col);
    if col_has(col, ATTR_NULLABLE) && !col_has(col, ATTR_COLLECTION) {
        let kind = match col_type(col) {
            CT_INT => Kind::IntNull,
            CT_BOOL => Kind::BoolNull,
            CT_FLOAT => Kind::Float,
            CT_DOUBLE => Kind::Double,
            CT_STRING => Kind::String,
            CT_BINARY => Kind::Binary,
            CT_MIXED => Kind::Mixed,
            CT_TIMESTAMP => Kind::Timestamp,
            CT_LINK => Kind::Key,
            CT_OBJECTID => Kind::ObjectIdNull,
            CT_DECIMAL => Kind::Decimal,
            CT_UUID => Kind::UuidNull,
            _ => unreachable_code(785),
        };
        return do_is_null(this, kind, idx);
    }
    false
}

// ---------------------------------------------------------------------------
// Writes: field accessor and sync
// ---------------------------------------------------------------------------

/// `Array& ClusterTree::get_fields_accessor(Array& fallback, MemRef mem) const`
/// (first emitted by obj.o).
#[export_name = "_ZNK5realm11ClusterTree19get_fields_accessorERNS_5ArrayENS_6MemRefE"]
pub unsafe extern "C-unwind" fn get_fields_accessor(this: *const u8, fallback: *mut u8, mem_addr: *mut u8, mem_ref: usize) -> *mut u8 {
    let root = *fld::<*mut u8>(this, L::ClusterTree_m_root);
    let vt = *(root as *const *const usize);
    let is_leaf = *vt.add(0x38 / 8);
    if is_leaf == cluster_is_leaf as *const () as usize {
        return root;
    }
    let f: unsafe extern "C-unwind" fn(*const u8) -> bool = core::mem::transmute(is_leaf);
    if f(root) {
        return *fld::<*mut u8>(this, L::ClusterTree_m_root);
    }
    ArrayPtr(fallback).init_from_mem(MemRef { addr: mem_addr, r#ref: mem_ref });
    fallback
}
extern "C" {
    #[link_name = "_ZNK5realm7Cluster7is_leafEv"]
    fn cluster_is_leaf(this: *const u8) -> bool;
}

/// The `Array fallback(alloc); Array& fields = get_tree_top()->get_fields_accessor(
/// fallback, m_mem);` pair every setter opens with.
pub(crate) struct Fields {
    fallback: crate::abi::array::StackArray,
    pub(crate) fields: *mut u8,
}
impl Fields {
    /// Build `fallback` in place (`self` must not move afterwards).
    pub(crate) unsafe fn new(alloc: *const u8) -> Fields {
        Fields { fallback: crate::abi::array::stack_array(alloc), fields: core::ptr::null_mut() }
    }
    pub(crate) unsafe fn get(&mut self, o: *const Obj) -> *mut u8 {
        let fb = self.fallback.ptr().0;
        self.fields = get_fields_accessor(tree_top(o), fb, (*o).mem_addr, (*o).mem_ref);
        self.fields
    }
}

/// `Obj::sync(Node& arr)` (force-inlined)
pub(crate) unsafe fn sync(o: *mut Obj, arr: *mut u8) {
    let a = ArrayPtr(arr);
    let r = a.r#ref();
    if *fld::<bool>(arr, L::Array_m_missing_parent_update) {
        // ClusterTree::update_ref_in_parent(key, ref): m_root->update_ref_in_parent
        let root = *fld::<*mut u8>(tree_top(o), L::ClusterTree_m_root);
        let f: unsafe extern "C-unwind" fn(*mut u8, i64, usize) = core::mem::transmute(*(*(root as *const *const usize)).add(0x78 / 8));
        f(root, (*o).key, r);
    }
    if (*o).mem_ref != r {
        let m = a.get_mem();
        (*o).mem_addr = m.addr;
        (*o).mem_ref = m.r#ref;
        (*o).storage_version = storage_version(a.alloc_ptr());
    }
}

/// `bool Obj::ensure_writeable()`
#[export_name = "_ZN5realm3Obj16ensure_writeableEv"]
pub unsafe extern "C-unwind" fn ensure_writeable(this: *mut Obj) -> bool {
    let alloc = get_alloc(this);
    if is_read_only(alloc, (*this).mem_ref) {
        // ClusterTree::ensure_writeable(k): m_root->ensure_writeable(k) (vslot 0x70)
        let root = *fld::<*mut u8>(tree_top(this), L::ClusterTree_m_root);
        let f: unsafe extern "C-unwind" fn(*mut u8, i64) -> MemRef = core::mem::transmute(*(*(root as *const *const usize)).add(0x70 / 8));
        let m = f(root, (*this).key);
        (*this).mem_addr = m.addr;
        (*this).mem_ref = m.r#ref;
        (*this).storage_version = storage_version(alloc);
        return true;
    }
    false
}

/// `SearchIndex::set(ObjKey, const Mixed&)` (vslot 0x18)
pub(crate) unsafe fn index_set(index: *mut u8, key: i64, value: &Mixed) {
    let f: unsafe extern "C-unwind" fn(*mut u8, i64, *const Mixed) = core::mem::transmute(*(*(index as *const *const usize)).add(0x18 / 8));
    f(index, key, value)
}

/// `Replication::set(const Table*, ColKey, ObjKey, Mixed, _impl::Instruction)`
/// (vslot 0x50); `instr_Set` 13, `instr_SetDefault` 14.
pub(crate) unsafe fn repl_set(repl: *mut u8, t: *const u8, col: i64, key: i64, value: Mixed, is_default: bool) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i64, i64, Mixed, i32) =
        core::mem::transmute(*(*(repl as *const *const usize)).add(0x50 / 8));
    f(repl, t, col, key, value, 13 + is_default as i32)
}

/// `p_bytes` re-export for the submodules.
pub(crate) fn pb(s: &[u8]) -> Printable {
    p_bytes(s)
}
