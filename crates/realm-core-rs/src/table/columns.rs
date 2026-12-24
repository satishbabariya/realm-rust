//! Schema changes: adding, removing and renaming columns, `init`, the column
//! mapping, cascades.

use super::vec::OwnedVec;
use super::*;
use crate::cluster_tree::{tree_erase, tree_get_table_ref, tree_init_from_parent, tree_nullify_incoming_links, tree_try_get};
use crate::group::{do_get_table, group_key2ndx_checked};
use crate::obj::State;
use crate::spec;

// ClusterNode vtable slots (cluster_tree.rs).
const VS_NODE_INSERT_COLUMN: usize = 0x80;
const VS_NODE_REMOVE_COLUMN: usize = 0x88;
const CT_M_ROOT: usize = L::ClusterTree_m_root;

// Replication vtable slots.
pub(crate) const VS_REPL_INSERT_COLUMN: usize = 0x30;
pub(crate) const VS_REPL_ERASE_COLUMN: usize = 0x38;
pub(crate) const VS_REPL_RENAME_COLUMN: usize = 0x40;
pub(crate) const VS_REPL_TYPED_LINK_CHANGE: usize = 0xd0;

pub(crate) const COLL_LIST: u32 = 19;
pub(crate) const COLL_SET: u32 = 20;
pub(crate) const COLL_DICTIONARY: u32 = 21;

#[allow(improper_ctypes)]
extern "C-unwind" {
    #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
    fn util_terminate(msg: *const u8, file: *const u8, line: i64, list: *mut [usize; 2]) -> !;
}
pub(crate) static TABLE_CPP: &[u8] = concat!(env!("REALM_UPSTREAM_SRC"), "/table.cpp\0").as_bytes();

/// `REALM_ASSERT_RELEASE(cond)` failing: `util::terminate("Assertion failed: " #cond, __FILE__, __LINE__)`.
#[cold]
pub(crate) unsafe fn assert_release_failed(msg: &'static [u8], line: i64) -> ! {
    let mut list = [0usize; 2];
    util_terminate(msg.as_ptr(), TABLE_CPP.as_ptr(), line, &mut list)
}

/// A virtual member function pointer at `slot` bytes past the vptr.
#[inline]
pub(crate) unsafe fn vslot<F: Copy>(obj: *const u8, slot: usize) -> F {
    let p = *((*(obj as *const *const u8)).add(slot) as *const *const u8);
    core::mem::transmute_copy(&p)
}

/// `RefOrTagged` of an array slot.
#[inline]
pub(crate) unsafe fn top_get(t: *const u8, ndx: usize) -> i64 {
    arr(t, TOP).get(ndx)
}
#[inline]
pub(crate) fn is_tagged(v: i64) -> bool {
    v & 1 != 0
}
#[inline]
pub(crate) fn tagged_int(v: i64) -> u64 {
    (v as u64) >> 1
}
#[inline]
pub(crate) fn make_tagged(v: u64) -> i64 {
    ((v << 1) | 1) as i64
}

/// `ColKey(Idx, ColumnType, ColumnAttrMask, tag)`
#[inline]
pub(crate) fn make_colkey(idx: u32, ty: i32, attrs: u32, tag: u64) -> i64 {
    ((idx as u64 & 0xffff) | ((ty as u64 & 0x3f) << 16) | ((attrs as u64 & 0xff) << 22) | ((tag & 0xffff_ffff) << 30)) as i64
}

/// `Group* Table::get_parent_group() const noexcept`
#[export_name = "_ZNK5realm5Table16get_parent_groupEv"]
pub unsafe extern "C" fn get_parent_group(t: *const u8) -> *mut u8 {
    let top = arr(t, TOP);
    if !top.is_attached() {
        return core::ptr::null_mut();
    }
    top.parent()
}

/// `Group::get_table_unchecked(TableKey)` (inline): `key2ndx_checked`, `do_get_table`.
#[inline]
pub(crate) unsafe fn get_table_unchecked(g: *mut u8, key: u32) -> *mut u8 {
    let ndx = group_key2ndx_checked(g, key);
    do_get_table(g, ndx)
}

/// `Replication::insert_column(const Table*, ColKey, DataType, StringData, Table*)`
pub(crate) unsafe fn repl_insert_column(repl: *mut u8, t: *const u8, ck: i64, ty: i32, name: StringData, target: *const u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i64, i32, StringData, *const u8) = vslot(repl, VS_REPL_INSERT_COLUMN);
    f(repl, t, ck, ty, name, target)
}

/// `ColKey Table::generate_col_key(ColumnType, ColumnAttrMask)`
#[export_name = "_ZN5realm5Table16generate_col_keyENS_10ColumnTypeENS_14ColumnAttrMaskE"]
pub unsafe extern "C-unwind" fn generate_col_key(t: *mut u8, tp: i32, attr: u32) -> i64 {
    let col_seq_number = tagged_int(top_get(t, TOP_COLUMN_KEY)) as i64;
    let upper = (col_seq_number ^ key(t) as i32 as i64) as u32;
    let v = &*vec::<i64>(t, LEAF_NDX2COLKEY);
    let mut lower = v.len() as u32;
    for idx in 0..lower {
        if v.get(idx as usize) == COLKEY_NULL {
            lower = idx;
            break;
        }
    }
    make_colkey(lower, tp, attr, upper as u64)
}

/// `void Table::build_column_mapping()`
#[export_name = "_ZN5realm5Table20build_column_mappingEv"]
pub unsafe extern "C-unwind" fn build_column_mapping(t: *mut u8) {
    let s2l = &mut *vec::<u32>(t, SPEC_NDX2LEAF_NDX);
    let l2s = &mut *vec::<usize>(t, LEAF_NDX2SPEC_NDX);
    let l2c = &mut *vec::<i64>(t, LEAF_NDX2COLKEY);
    s2l.clear();
    l2s.clear();
    l2c.clear();
    let num_spec_cols = spec_column_count(t);
    s2l.resize(num_spec_cols, 0);
    for spec_ndx in 0..num_spec_cols {
        let col_key = spec::get_key(t.add(SPEC), spec_ndx);
        let leaf_ndx = col_index(col_key);
        if leaf_ndx >= l2c.len() {
            l2c.resize(leaf_ndx + 1, COLKEY_NULL);
            l2s.resize(leaf_ndx + 1, usize::MAX);
        }
        s2l.set(spec_ndx, leaf_ndx as u32);
        l2s.set(leaf_ndx, spec_ndx);
        l2c.set(leaf_ndx, col_key);
    }
}

/// `ColKey Table::add_column(DataType, StringData, bool, std::optional<CollectionType>, DataType)`
#[export_name = "_ZN5realm5Table10add_columnENS_8DataTypeENS_10StringDataEbSt8optionalINS_14CollectionTypeEES1_"]
pub unsafe extern "C-unwind" fn add_column(t: *mut u8, ty: i32, name: StringData, nullable: u32, coll: u64, key_type: i32) -> i64 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let nullable: bool = nullable as u8 != 0;
    if ty == COL_TYPE_TYPEDLINK {
        throw_illegal_operation(b"TypedLink properties not yet supported");
    }
    let mut attr = 0u32;
    if (coll >> 32) as u8 != 0 {
        attr |= match coll as u32 {
            COLL_LIST => ATTR_LIST,
            COLL_SET => ATTR_SET,
            COLL_DICTIONARY => ATTR_DICTIONARY,
            _ => 0,
        };
    }
    if nullable || ty == COL_TYPE_MIXED {
        attr |= ATTR_NULLABLE;
    }
    let col_key = generate_col_key(t, ty, attr);
    do_insert_column(t, col_key, ty, name, core::ptr::null_mut(), key_type)
}

/// `ColKey Table::add_column(Table& target, StringData, std::optional<CollectionType>, DataType)`
#[export_name = "_ZN5realm5Table10add_columnERS0_NS_10StringDataESt8optionalINS_14CollectionTypeEENS_8DataTypeE"]
pub unsafe extern "C-unwind" fn add_link_column(t: *mut u8, target: *mut u8, name: StringData, coll: u64, key_type: i32) -> i64 {
    let origin_group = get_parent_group(t);
    let target_group = get_parent_group(target);
    if origin_group.is_null() || target_group.is_null() {
        assert_release_failed(b"Assertion failed: origin_group && target_group\0", 426);
    }
    if origin_group != target_group {
        assert_release_failed(b"Assertion failed: origin_group == target_group\0", 427);
    }
    if rd::<u8>(target, TABLE_TYPE) == TYPE_TOP_LEVEL_ASYMMETRIC {
        throw_illegal_operation(b"Ephemeral objects not supported");
    }
    // m_has_any_embedded_objects.reset()
    wr::<u8>(t, HAS_ANY_EMBEDDED + 1, 0);
    let mut attr = 0u32;
    if (coll >> 32) as u8 != 0 {
        match coll as u32 {
            COLL_LIST => attr |= ATTR_LIST,
            COLL_SET => {
                if rd::<u8>(target, TABLE_TYPE) == TYPE_EMBEDDED {
                    throw_illegal_operation(b"Set of embedded objects not supported");
                }
                attr |= ATTR_SET;
            }
            COLL_DICTIONARY => attr |= ATTR_DICTIONARY | ATTR_NULLABLE,
            _ => {}
        }
    } else {
        attr |= ATTR_NULLABLE;
    }
    let col_key = generate_col_key(t, COL_TYPE_LINK, attr);
    do_insert_column(t, col_key, COL_TYPE_LINK, name, target, key_type)
}

pub(crate) const TYPE_TOP_LEVEL: u8 = 0;
pub(crate) const TYPE_EMBEDDED: u8 = 1;
pub(crate) const TYPE_TOP_LEVEL_ASYMMETRIC: u8 = 2;

/// `void Table::set_opposite_column(ColKey, TableKey, ColKey)`
#[export_name = "_ZN5realm5Table19set_opposite_columnENS_6ColKeyENS_8TableKeyES1_"]
pub unsafe extern "C-unwind" fn set_opposite_column(t: *mut u8, ck: i64, opposite_table: u32, opposite_column: i64) {
    arr(t, OPPOSITE_TABLE).set(col_index(ck), opposite_table as i32 as i64);
    arr(t, OPPOSITE_COLUMN).set(col_index(ck), opposite_column);
}

/// `ColKey Table::do_insert_column(ColKey, DataType, StringData, Table*, DataType)`
#[export_name = "_ZN5realm5Table16do_insert_columnENS_6ColKeyENS_8DataTypeENS_10StringDataEPS0_S2_"]
pub unsafe extern "C-unwind" fn do_insert_column(
    t: *mut u8,
    col_key: i64,
    ty: i32,
    name: StringData,
    target_table: *mut u8,
    key_type: i32,
) -> i64 {
    let col_key = do_insert_root_column(t, col_key, ty, name, key_type);
    if !target_table.is_null() {
        let empty = StringData { data: b"\0".as_ptr(), size: 0 };
        let backlink_col_key = do_insert_root_column(target_table, COLKEY_NULL, COL_TYPE_BACKLINK, empty, 0);
        check_column(target_table, backlink_col_key);
        set_opposite_column(t, col_key, key(target_table), backlink_col_key);
        set_opposite_column(target_table, backlink_col_key, key(t), col_key);
    }
    let repl = get_repl(t);
    if !repl.is_null() {
        repl_insert_column(repl, t, col_key, ty, name, target_table);
    }
    col_key
}

/// `ColKey Table::do_insert_root_column(ColKey, ColumnType, StringData, DataType)`
#[export_name = "_ZN5realm5Table21do_insert_root_columnENS_6ColKeyENS_10ColumnTypeENS_10StringDataENS_8DataTypeE"]
pub unsafe extern "C-unwind" fn do_insert_root_column(t: *mut u8, mut col_key: i64, ty: i32, name: StringData, key_type: i32) -> i64 {
    let spec_ndx = if ty == COL_TYPE_BACKLINK { spec_column_count(t) } else { public_column_count(t) };
    if col_key == COLKEY_NULL {
        col_key = generate_col_key(t, ty, 0);
    }
    spec::insert_column(t.add(SPEC), spec_ndx, col_key, ty, name, col_attrs(col_key) as i32);
    if col_attrs(col_key) & ATTR_DICTIONARY != 0 {
        // Spec::set_dictionary_key_type
        let types = arr(t, SPEC_TYPES);
        let tv = types.get(spec_ndx);
        types.set(spec_ndx, (tv & 0xffff) + ((key_type as i64) << 16));
    }
    let col_ndx = col_index(col_key);
    build_column_mapping(t);
    let ir = arr(t, INDEX_REFS);
    if col_ndx == ir.size() {
        ir.insert(col_ndx, 0);
    } else {
        ir.set(col_ndx, 0);
    }
    let ot = arr(t, OPPOSITE_TABLE);
    let oc = arr(t, OPPOSITE_COLUMN);
    if col_ndx == ot.size() {
        ot.insert(col_ndx, TABLEKEY_NULL);
        oc.insert(col_ndx, COLKEY_NULL);
    } else {
        ot.set(col_ndx, TABLEKEY_NULL);
        oc.set(col_ndx, COLKEY_NULL);
    }
    super::index::refresh_index_accessors(t);
    tree_insert_column(t.add(CLUSTERS), col_key);
    let tomb: *mut u8 = rd(t, TOMBSTONES);
    if !tomb.is_null() {
        tree_insert_column(tomb, col_key);
    }
    bump_storage_version(t);
    col_key
}

/// `ClusterTree::insert_column(ColKey)` (inline): `m_root->insert_column(col)`.
pub(crate) unsafe fn tree_insert_column(ct: *mut u8, ck: i64) {
    let root: *mut u8 = rd(ct, CT_M_ROOT);
    let f: unsafe extern "C-unwind" fn(*mut u8, i64) = vslot(root, VS_NODE_INSERT_COLUMN);
    f(root, ck)
}
/// `ClusterTree::remove_column(ColKey)` (inline): `m_root->remove_column(col)`.
pub(crate) unsafe fn tree_remove_column(ct: *mut u8, ck: i64) {
    let root: *mut u8 = rd(ct, CT_M_ROOT);
    let f: unsafe extern "C-unwind" fn(*mut u8, i64) = vslot(root, VS_NODE_REMOVE_COLUMN);
    f(root, ck)
}

/// `void Table::do_erase_root_column(ColKey)`
#[export_name = "_ZN5realm5Table20do_erase_root_columnENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn do_erase_root_column(t: *mut u8, col_key: i64) {
    let col_ndx = col_index(col_key);
    let ir = arr(t, INDEX_REFS);
    let index_ref = ir.get_as_ref(col_ndx);
    let acc = &mut *vec::<*mut u8>(t, INDEX_ACCESSORS);
    if index_ref != 0 {
        crate::abi::array::destroy_deep_ref(index_ref, ir.alloc_ptr());
        ir.set(col_ndx, 0);
        let p = acc.get(col_ndx);
        acc.set(col_ndx, core::ptr::null_mut());
        if !p.is_null() {
            virtual_d0(p);
        }
    }
    arr(t, OPPOSITE_TABLE).set(col_ndx, TABLEKEY_NULL);
    arr(t, OPPOSITE_COLUMN).set(col_ndx, COLKEY_NULL);
    let p = acc.get(col_ndx);
    acc.set(col_ndx, core::ptr::null_mut());
    if !p.is_null() {
        virtual_d0(p);
    }
    tree_remove_column(t.add(CLUSTERS), col_key);
    let tomb: *mut u8 = rd(t, TOMBSTONES);
    if !tomb.is_null() {
        tree_remove_column(tomb, col_key);
    }
    let spec_ndx = colkey2spec_ndx(t, col_key);
    spec::erase_column(t.add(SPEC), spec_ndx);
    let top = arr(t, TOP);
    top.set(TOP_COLUMN_KEY, top.get(TOP_COLUMN_KEY) + 2);
    build_column_mapping(t);
    let ncols = (*vec::<i64>(t, LEAF_NDX2COLKEY)).len();
    while acc.len() > ncols {
        // REALM_ASSERT(back == nullptr) is compiled out; pop_back destroys.
        let p = acc.back();
        acc.pop_back();
        if !p.is_null() {
            virtual_d0(p);
        }
    }
    bump_content_version(t);
    bump_storage_version(t);
}

/// `void Table::erase_root_column(ColKey)`
#[export_name = "_ZN5realm5Table17erase_root_columnENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn erase_root_column(t: *mut u8, col_key: i64) {
    let ty = col_type(col_key);
    if ty == COL_TYPE_LINK {
        let target_table = get_opposite_table(t, col_key);
        let target_column = get_opposite_column(t, col_key);
        do_erase_root_column(crate::table_ref::table_ref_arrow((&raw const target_table).cast()), target_column);
    }
    do_erase_root_column(t, col_key);
}

/// `Replication::erase_column(const Table*, ColKey)`
unsafe fn repl_erase_column(repl: *mut u8, t: *const u8, ck: i64) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i64) = vslot(repl, VS_REPL_ERASE_COLUMN);
    f(repl, t, ck)
}

/// `remove_column` after `check_column`.
unsafe fn remove_column_checked(t: *mut u8, col_key: i64) {
    let repl = get_repl(t);
    if !repl.is_null() {
        repl_erase_column(repl, t, col_key);
    }
    let pk: i64 = rd(t, PRIMARY_KEY_COL);
    if col_key == pk {
        super::objects::do_set_primary_key_column(t, COLKEY_NULL);
    } else if col_index(pk) == col_index(col_key) {
        assert_release_failed(b"Assertion failed: m_primary_key_col.get_index().val != col_key.get_index().val\0", 533);
    }
    erase_root_column(t, col_key);
    wr::<u8>(t, HAS_ANY_EMBEDDED + 1, 0);
}

/// `void Table::remove_columns()`
#[export_name = "_ZN5realm5Table14remove_columnsEv"]
pub unsafe extern "C-unwind" fn remove_columns(t: *mut u8) {
    let mut i = public_column_count(t);
    while i > 0 {
        let col_key = spec_ndx2colkey(t, i - 1);
        // The inlined remove_column keeps its check_column.
        check_column(t, col_key);
        remove_column_checked(t, col_key);
        i -= 1;
    }
}

/// `void Table::remove_column(ColKey)`
#[export_name = "_ZN5realm5Table13remove_columnENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn remove_column(t: *mut u8, col_key: i64) {
    check_column(t, col_key);
    remove_column_checked(t, col_key);
}

/// `void Table::rename_column(ColKey, StringData)`
#[export_name = "_ZN5realm5Table13rename_columnENS_6ColKeyENS_10StringDataE"]
pub unsafe extern "C-unwind" fn rename_column(t: *mut u8, col_key: i64, name: StringData) {
    check_column(t, col_key);
    let col_ndx = colkey2spec_ndx(t, col_key);
    array_string_short_set(t.add(SPEC_NAMES), col_ndx, name);
    bump_content_version(t);
    bump_storage_version(t);
    let repl = get_repl(t);
    if !repl.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i64, StringData) = vslot(repl, VS_REPL_RENAME_COLUMN);
        f(repl, t, col_key, name);
    }
}

/// `CollectionType Table::get_collection_type(ColKey) const`
#[export_name = "_ZNK5realm5Table19get_collection_typeENS_6ColKeyE"]
pub extern "C" fn get_collection_type(_t: *const u8, col_key: i64) -> u32 {
    let a = col_attrs(col_key);
    if a & ATTR_LIST != 0 {
        COLL_LIST
    } else if a & ATTR_SET != 0 {
        COLL_SET
    } else {
        COLL_DICTIONARY
    }
}

/// `TableKey Table::get_key_direct(Allocator&, ref_type)`
#[export_name = "_ZN5realm5Table14get_key_directERNS_9AllocatorEm"]
pub unsafe extern "C-unwind" fn get_key_direct(alloc: *mut u8, top_ref: usize) -> u32 {
    let mut a = crate::abi::array::StackArray::new(
        (&raw const ARRAY_VTABLE).cast::<u8>().add(0x10),
        (&raw const ARRAY_VTABLE).cast::<u8>().add(0x50),
        alloc,
    );
    let top = a.ptr();
    top.init_from_ref(top_ref);
    if top.size() > 3 {
        let rot = top.get(TOP_KEY);
        tagged_int(rot) as u32
    } else {
        TABLEKEY_NULL as u32
    }
}

/// `std::vector<std::unique_ptr<SearchIndex>>::resize(n)`
pub(crate) unsafe fn index_accessors_resize(t: *mut u8, n: usize) {
    let acc = &mut *vec::<*mut u8>(t, INDEX_ACCESSORS);
    let size = acc.len();
    if n > size {
        acc.resize(n, core::ptr::null_mut());
    } else if n < size {
        for i in n..size {
            let p = acc.get(i);
            if !p.is_null() {
                virtual_d0(p);
            }
        }
        acc.e = acc.b.add(n);
    }
}

/// `void Table::init(ref_type, ArrayParent*, size_t, bool is_writable, bool is_frozen)`
#[export_name = "_ZN5realm5Table4initEmPNS_11ArrayParentEmbb"]
pub unsafe extern "C-unwind" fn init(t: *mut u8, top_ref: usize, parent: *mut u8, ndx_in_parent: usize, is_writable: u32, is_frzn: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_writable: bool = is_writable as u8 != 0;
    let is_frzn: bool = is_frzn as u8 != 0;
    wr::<u8>(t, IS_FROZEN, is_frzn as u8);
    wr::<u8>(t, L::Allocator_m_is_read_only, !is_writable as u8);
    let top = arr(t, TOP);
    top.set_parent(parent, ndx_in_parent);
    top.init_from_ref(top_ref);
    // m_spec.init_from_parent()
    spec::spec_init_ref(t.add(SPEC), arr(t, SPEC_TOP).get_ref_from_parent());
    while top.size() <= TOP_PK_COL {
        top.add(0);
    }
    if top.get_as_ref(TOP_CLUSTER_TREE) == 0 {
        let mem = crate::cluster::create_empty_cluster(top.alloc_ptr());
        top.set_as_ref(TOP_CLUSTER_TREE, mem.r#ref);
    }
    tree_init_from_parent(t.add(CLUSTERS));

    let mut rot = top.get(TOP_KEY);
    if !is_tagged(rot) {
        rot = make_tagged(ndx_in_parent as u64);
        top.set(TOP_KEY, rot);
    }
    wr::<u32>(t, KEY, tagged_int(rot) as u32);

    build_column_mapping(t);
    if top.get_as_ref(TOP_SEARCH_INDEXES) == 0 {
        let nb_columns = spec_column_count(t);
        let a = top.alloc_ptr();
        let mem = crate::abi::array::create_static(L::NodeHeader_type_HasRefs, false, L::NodeHeader_wtype_Bits, nb_columns, 0, a);
        arr(t, INDEX_REFS).init_from_mem(mem);
        arr(t, INDEX_REFS).update_parent();
        let mem = crate::abi::array::create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Bits, nb_columns, TABLEKEY_NULL, a);
        arr(t, OPPOSITE_TABLE).init_from_mem(mem);
        arr(t, OPPOSITE_TABLE).update_parent();
        let mem = crate::abi::array::create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Bits, nb_columns, COLKEY_NULL, a);
        arr(t, OPPOSITE_COLUMN).init_from_mem(mem);
        arr(t, OPPOSITE_COLUMN).update_parent();
    } else {
        arr(t, OPPOSITE_TABLE).init_from_parent();
        arr(t, OPPOSITE_COLUMN).init_from_parent();
        arr(t, INDEX_REFS).init_from_parent();
        index_accessors_resize(t, arr(t, INDEX_REFS).size());
    }
    if !is_tagged(top.get(TOP_COLUMN_KEY)) {
        top.set(TOP_COLUMN_KEY, make_tagged(0));
    }
    let rot_version = top.get(TOP_VERSION);
    if !is_tagged(rot_version) {
        top.set(TOP_VERSION, make_tagged(0));
        wr::<u64>(t, IN_FILE_VERSION, 0);
    } else {
        wr::<u64>(t, IN_FILE_VERSION, tagged_int(rot_version));
    }
    let rot_pk_key = top.get(TOP_PK_COL);
    wr::<i64>(t, PRIMARY_KEY_COL, if is_tagged(rot_pk_key) { tagged_int(rot_pk_key) as i64 } else { COLKEY_NULL });

    if top.size() <= TOP_FLAGS {
        wr::<u8>(t, TABLE_TYPE, TYPE_TOP_LEVEL);
    } else {
        let flags = tagged_int(top.get(TOP_FLAGS));
        wr::<u8>(t, TABLE_TYPE, (flags & TABLE_TYPE_MASK) as u8);
    }
    wr::<u8>(t, HAS_ANY_EMBEDDED + 1, 0);

    if top.size() > TOP_TOMBSTONES && top.get_as_ref(TOP_TOMBSTONES) != 0 {
        let mut tomb: *mut u8 = rd(t, TOMBSTONES);
        if tomb.is_null() {
            tomb = operator_new(CLUSTER_TREE_SIZE);
            let g = DeleteGuard::new(tomb, CLUSTER_TREE_SIZE);
            cluster_tree_c1(tomb, t, t, TOP_TOMBSTONES);
            g.release();
            wr(t, TOMBSTONES, tomb);
        }
        tree_init_from_parent(tomb);
    } else {
        let tomb: *mut u8 = rd(t, TOMBSTONES);
        wr::<*mut u8>(t, TOMBSTONES, core::ptr::null_mut());
        if !tomb.is_null() {
            virtual_d0(tomb);
        }
    }
    wr::<u32>(t, COOKIE, COOKIE_INITIALIZED);
}

pub(crate) const CLUSTER_TREE_SIZE: usize = TOMBSTONES - CLUSTERS;

// ---------------------------------------------------------------------------
// Cascades
// ---------------------------------------------------------------------------

/// `CascadeState::Link` (40 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CsLink {
    origin_table: u32,
    _pad: u32,
    origin_col_key: i64,
    origin_key: i64,
    old_target_key: i64,
    old_target_table: u64,
}
const _: () = assert!(core::mem::size_of::<CsLink>() == 40);

/// `{TableKey, ObjKey}` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct KeyPair {
    pub(crate) table: u32,
    pub(crate) _pad: u32,
    pub(crate) key: i64,
}
const _: () = assert!(core::mem::size_of::<KeyPair>() == 16);

/// `Group::CascadeNotification::link` (32 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
struct NotifLink {
    origin_table: u32,
    _pad: u32,
    origin_col_key: i64,
    origin_key: i64,
    old_target_key: i64,
}
const _: () = assert!(core::mem::size_of::<NotifLink>() == 32);

#[inline]
unsafe fn cs_deleted(cs: *mut u8) -> *mut Vec3<KeyPair> {
    cs.add(L::CascadeState_m_to_be_deleted).cast()
}
#[inline]
unsafe fn cs_nullified(cs: *mut u8) -> *mut Vec3<CsLink> {
    cs.add(L::CascadeState_m_to_be_nullified).cast()
}

/// `CascadeState::send_notifications()` (inline)
unsafe fn send_notifications(cs: *mut u8) {
    let g: *mut u8 = rd(cs, L::CascadeState_m_group);
    if g.is_null() {
        return;
    }
    let handler: *mut u8 = rd(g, L::Group_m_notify_handler_impl);
    if handler.is_null() {
        return;
    }
    // CascadeNotification { vector<row> rows; vector<link> links; }
    #[repr(C)]
    struct Notif {
        rows: OwnedVec<KeyPair>,
        links: OwnedVec<NotifLink>,
    }
    const _: () = assert!(core::mem::size_of::<Notif>() == 48);
    let mut n = Notif { rows: OwnedVec::new(), links: OwnedVec::new() };
    let del = &*cs_deleted(cs);
    for i in 0..del.len() {
        let o = del.get(i);
        n.rows.0.push(KeyPair { table: o.table, _pad: 0, key: o.key });
    }
    let nul = &*cs_nullified(cs);
    for i in 0..nul.len() {
        let l = nul.get(i);
        n.links.0.push(NotifLink {
            origin_table: l.origin_table,
            _pad: 0,
            origin_col_key: l.origin_col_key,
            origin_key: l.origin_key,
            old_target_key: l.old_target_key,
        });
    }
    // m_notify_handler(notification): the UniqueFunction's call slot.
    let handler: *mut u8 = rd(g, L::Group_m_notify_handler_impl);
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) = vslot(handler, 0x10);
    // The notification is laid out as the two vectors back to back.
    f(handler, (&raw const n).cast());
    // ~links, ~rows (declaration order reversed).
    let Notif { rows, links } = n;
    drop(links);
    drop(rows);
}

/// `void Table::remove_recursive(CascadeState&)`
#[export_name = "_ZN5realm5Table16remove_recursiveERNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn remove_recursive(t: *mut u8, cs: *mut u8) {
    let group = get_parent_group(t);
    wr(cs, L::CascadeState_m_group, group);
    loop {
        send_notifications(cs);

        let nul = &mut *cs_nullified(cs);
        for i in 0..nul.len() {
            let l = nul.get(i);
            let ot = get_table_unchecked(group, l.origin_table);
            let mut st = State::new();
            tree_try_get((&raw mut st).cast(), ot.add(CLUSTERS), l.origin_key);
            let mut obj = Obj::null();
            if st.index != usize::MAX {
                let tr = tree_get_table_ref(ot.add(CLUSTERS));
                crate::obj::ctor_c1(&mut obj, tr.ptr as *mut u8, tr.ver, st.mem_addr, st.mem_ref, l.origin_key, st.index);
            }
            if obj.truthy() {
                crate::obj::backlinks::nullify_link(&mut obj, l.origin_col_key, l.old_target_key, l.old_target_table);
            }
        }
        nul.clear();

        let to_delete = OwnedVec(core::mem::replace(&mut *cs_deleted(cs), Vec3::EMPTY));
        for i in 0..to_delete.0.len() {
            let o = to_delete.0.get(i);
            let table = if o.table == key(t) { t } else { get_table_unchecked(group, o.table) };
            tree_erase(table.add(CLUSTERS), o.key, cs);
        }
        nullify_links(t, cs);
        drop(to_delete);
        if (*cs_deleted(cs)).is_empty() && (*cs_nullified(cs)).is_empty() {
            break;
        }
    }
}

/// `void Table::nullify_links(CascadeState&)`
#[export_name = "_ZN5realm5Table13nullify_linksERNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn nullify_links(t: *mut u8, cs: *mut u8) {
    let group = get_parent_group(t);
    let del = &*cs_deleted(cs);
    let mut p = del.b;
    while p != (*cs_deleted(cs)).e {
        let o = *p;
        let table = if o.table == key(t) { t } else { get_table_unchecked(group, o.table) };
        if rd::<u8>(table, TABLE_TYPE) != TYPE_TOP_LEVEL_ASYMMETRIC {
            tree_nullify_incoming_links(table.add(CLUSTERS), o.key, cs);
        }
        p = p.add(1);
    }
}

// ---------------------------------------------------------------------------
// Opposite tables and columns
// ---------------------------------------------------------------------------

/// `TableKey Table::get_opposite_table_key(ColKey) const`
#[export_name = "_ZNK5realm5Table22get_opposite_table_keyENS_6ColKeyE"]
pub unsafe extern "C" fn get_opposite_table_key(t: *const u8, col_key: i64) -> u32 {
    arr(t, OPPOSITE_TABLE).get(col_index(col_key)) as u32
}

/// `bool Table::links_to_self(ColKey) const`
#[export_name = "_ZNK5realm5Table13links_to_selfENS_6ColKeyE"]
pub unsafe extern "C" fn links_to_self(t: *const u8, col_key: i64) -> bool {
    get_opposite_table_key(t, col_key) == key(t)
}

/// `TableRef Table::get_opposite_table(ColKey) const`
#[export_name = "_ZNK5realm5Table18get_opposite_tableENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_opposite_table(t: *const u8, col_key: i64) -> TRef {
    let k = get_opposite_table_key(t, col_key);
    if k != TABLEKEY_NULL as u32 {
        let r = crate::transaction::group_get_table(get_parent_group(t), k);
        return TRef { ptr: r.table, ver: r.version };
    }
    TRef::NULL
}

/// `ColKey Table::get_opposite_column(ColKey) const`
#[export_name = "_ZNK5realm5Table19get_opposite_columnENS_6ColKeyE"]
pub unsafe extern "C" fn get_opposite_column(t: *const u8, col_key: i64) -> i64 {
    arr(t, OPPOSITE_COLUMN).get(col_index(col_key))
}

/// `TableRef Table::get_link_target(ColKey) noexcept`
#[export_name = "_ZN5realm5Table15get_link_targetENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_link_target(t: *mut u8, col_key: i64) -> TRef {
    get_opposite_table(t, col_key)
}

/// `ColKey Table::find_backlink_column(ColKey, TableKey) const`
#[export_name = "_ZNK5realm5Table20find_backlink_columnENS_6ColKeyENS_8TableKeyE"]
pub unsafe extern "C" fn find_backlink_column(t: *const u8, origin_col_key: i64, origin_table: u32) -> i64 {
    let oc = arr(t, OPPOSITE_COLUMN);
    let ot = arr(t, OPPOSITE_TABLE);
    for i in 0..oc.size() {
        if oc.get(i) == origin_col_key && ot.get(i) == origin_table as i32 as i64 {
            return spec::get_key(t.add(SPEC), leaf_ndx2spec_ndx(t, i));
        }
    }
    COLKEY_NULL
}

/// `ColKey Table::find_or_add_backlink_column(ColKey, TableKey)`
#[export_name = "_ZN5realm5Table27find_or_add_backlink_columnENS_6ColKeyENS_8TableKeyE"]
pub unsafe extern "C-unwind" fn find_or_add_backlink_column(t: *mut u8, origin_col_key: i64, origin_table: u32) -> i64 {
    let mut backlink_col_key = find_backlink_column(t, origin_col_key, origin_table);
    if backlink_col_key == COLKEY_NULL {
        let empty = StringData { data: b"\0".as_ptr(), size: 0 };
        backlink_col_key = do_insert_root_column(t, COLKEY_NULL, COL_TYPE_BACKLINK, empty, 0);
        set_opposite_column(t, backlink_col_key, origin_table, origin_col_key);
        let repl = get_repl(t);
        if !repl.is_null() {
            let ot = get_table_unchecked(get_parent_group(t), origin_table);
            let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i64, u32) = vslot(repl, VS_REPL_TYPED_LINK_CHANGE);
            f(repl, ot, origin_col_key, key(t));
        }
    }
    backlink_col_key
}

/// `TableRef _impl::TableFriend::get_opposite_link_table(const Table&, ColKey)`
#[export_name = "_ZN5realm5_impl11TableFriend23get_opposite_link_tableERKNS_5TableENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_opposite_link_table(t: *const u8, col_key: i64) -> TRef {
    if col_key == COLKEY_NULL {
        return TRef::NULL;
    }
    get_opposite_table(t, col_key)
}
