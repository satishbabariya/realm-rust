//! Schema changes: adding, removing and renaming columns, `init`, the column
//! mapping, cascades, and the other side of links.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;

use super::index::refresh_index_accessors;
use super::objects::do_set_primary_key_column;
use super::*;
use crate::abi::array::{create_static, destroy_deep_ref, LocalArray};
use crate::group::handle::group_ptr;
use crate::libstdcxx::LocalVec;
use crate::obj::CascadeState;
use crate::throw::{throw, Class};
use crate::types::ObjectKeys;

// `CollectionType`
pub(crate) const COLL_LIST: u32 = 19;
pub(crate) const COLL_SET: u32 = 20;
pub(crate) const COLL_DICTIONARY: u32 = 21;

// `Table::Type`
pub(crate) const TYPE_TOP_LEVEL: u8 = 0;
pub(crate) const TYPE_EMBEDDED: u8 = 1;
pub(crate) const TYPE_TOP_LEVEL_ASYMMETRIC: u8 = 2;

static TABLE_CPP: &[u8] = concat!(env!("REALM_UPSTREAM_SRC"), "/table.cpp\0").as_bytes();

/// `util::terminate(message, __FILE__, line)` in table.cpp.
#[cold]
pub(super) fn terminate(message: &CStr, line: i64) -> ! {
    let mut no_values = [0; 2];
    // SAFETY: both strings end with a zero, and the list of values is empty.
    unsafe { crate::terminate::terminate(message.as_ptr().cast(), TABLE_CPP.as_ptr(), line, &mut no_values) }
}

/// `throw IllegalOperation(message)`
#[cold]
pub(super) fn throw_illegal(message: &[u8]) -> ! {
    throw(Class::IllegalOperation, crate::error_codes::code::IllegalOperation, message)
}

/// `ColKey(Idx, ColumnType, ColumnAttrMask, tag)`
fn make_colkey(ndx: usize, column_type: i32, attrs: u32, tag: u32) -> i64 {
    let bits = |value: u64, mask: u64, shift: u32| (value & mask) << shift;
    (bits(ndx as u64, 0xffff, 0)
        | bits(column_type as u64, 0x3f, 16)
        | bits(attrs.into(), 0xff, 22)
        | bits(tag.into(), 0xffff_ffff, 30)) as i64
}

/// `Group* Table::get_parent_group() const noexcept`
#[export_name = "_ZNK5realm5Table16get_parent_groupEv"]
pub extern "C" fn get_parent_group(t: &Table) -> *mut u8 {
    group_ptr(t.parent_group())
}

impl Table {
    /// `m_index_accessors.resize(len)`
    pub(super) fn resize_index_accessors(&self, len: usize) {
        for col_ndx in len..self.index_accessors.len() {
            // SAFETY: null is always valid. The column no longer exists.
            unsafe { self.set_index(col_ndx, null_mut()) }
        }
        self.index_accessors.resize(len, null_mut()); // Throws
    }
}

// ---------------------------------------------------------------------------
// Adding columns
// ---------------------------------------------------------------------------

/// `ColKey Table::generate_col_key(ColumnType, ColumnAttrMask)`
#[export_name = "_ZN5realm5Table16generate_col_keyENS_10ColumnTypeENS_14ColumnAttrMaskE"]
pub extern "C-unwind" fn generate_col_key(t: &Table, column_type: i32, attr: u32) -> i64 {
    let sequence_number = t.top.get_tagged(TOP_COLUMN_KEY).unwrap_or_default();
    let tag = sequence_number as u32 ^ t.key();
    // The first free index.
    let ndx = t.leaf_ndx2colkey.iter().position(|col_key| col_key == COLKEY_NULL);
    make_colkey(ndx.unwrap_or(t.leaf_ndx2colkey.len()), column_type, attr, tag)
}

/// `void Table::build_column_mapping()`
#[export_name = "_ZN5realm5Table20build_column_mappingEv"]
pub extern "C-unwind" fn build_column_mapping(t: &Table) {
    t.spec_ndx2leaf_ndx.clear();
    t.leaf_ndx2spec_ndx.clear();
    t.leaf_ndx2colkey.clear();
    let num_spec_cols = t.with_spec(|spec| spec.column_count());
    t.spec_ndx2leaf_ndx.resize(num_spec_cols, 0); // Throws
    for spec_ndx in 0..num_spec_cols {
        let col_key = t.with_spec(|spec| crate::spec::get_key(spec, spec_ndx));
        let leaf_ndx = col_index(col_key);
        if leaf_ndx >= t.leaf_ndx2colkey.len() {
            t.leaf_ndx2colkey.resize(leaf_ndx + 1, COLKEY_NULL); // Throws
            t.leaf_ndx2spec_ndx.resize(leaf_ndx + 1, usize::MAX); // Throws
        }
        t.spec_ndx2leaf_ndx.set(spec_ndx, leaf_ndx as u32);
        t.leaf_ndx2spec_ndx.set(leaf_ndx, spec_ndx);
        t.leaf_ndx2colkey.set(leaf_ndx, col_key);
    }
}

/// The value of a `std::optional<CollectionType>`: the type, then whether there is one.
fn collection_type(optional: u64) -> Option<u32> {
    ((optional >> 32) as u8 != 0).then_some(optional as u32)
}

/// `ColKey Table::add_column(DataType, StringData, bool, std::optional<CollectionType>, DataType)`
#[export_name = "_ZN5realm5Table10add_columnENS_8DataTypeENS_10StringDataEbSt8optionalINS_14CollectionTypeEES1_"]
pub extern "C-unwind" fn add_column(
    t: &Table,
    data_type: i32,
    name: StringData,
    nullable: u32,
    collection: u64,
    key_type: i32,
) -> i64 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let nullable = nullable as u8 != 0;
    if data_type == COL_TYPE_TYPEDLINK {
        throw_illegal(b"TypedLink properties not yet supported");
    }
    let mut attr = match collection_type(collection) {
        Some(COLL_LIST) => ATTR_LIST,
        Some(COLL_SET) => ATTR_SET,
        Some(COLL_DICTIONARY) => ATTR_DICTIONARY,
        _ => 0,
    };
    if nullable || data_type == COL_TYPE_MIXED {
        attr |= ATTR_NULLABLE;
    }
    let col_key = generate_col_key(t, data_type, attr);
    do_insert_column(t, col_key, data_type, name, None, key_type) // Throws
}

/// `ColKey Table::add_column(Table& target, StringData, std::optional<CollectionType>, DataType)`
#[export_name = "_ZN5realm5Table10add_columnERS0_NS_10StringDataESt8optionalINS_14CollectionTypeEENS_8DataTypeE"]
pub extern "C-unwind" fn add_link_column(
    t: &Table,
    target: &Table,
    name: StringData,
    collection: u64,
    key_type: i32,
) -> i64 {
    let origin_group = get_parent_group(t);
    let target_group = get_parent_group(target);
    if origin_group.is_null() || target_group.is_null() {
        terminate(c"Assertion failed: origin_group && target_group", 426);
    }
    if origin_group != target_group {
        terminate(c"Assertion failed: origin_group == target_group", 427);
    }
    if target.table_type() == TYPE_TOP_LEVEL_ASYMMETRIC {
        throw_illegal(b"Ephemeral objects not supported");
    }
    t.reset_has_any_embedded_objects();
    let attr = match collection_type(collection) {
        None => ATTR_NULLABLE,
        Some(COLL_LIST) => ATTR_LIST,
        Some(COLL_SET) if target.table_type() == TYPE_EMBEDDED => {
            throw_illegal(b"Set of embedded objects not supported")
        }
        Some(COLL_SET) => ATTR_SET,
        Some(COLL_DICTIONARY) => ATTR_DICTIONARY | ATTR_NULLABLE,
        Some(_) => 0,
    };
    let col_key = generate_col_key(t, COL_TYPE_LINK, attr);
    do_insert_column(t, col_key, COL_TYPE_LINK, name, Some(target), key_type) // Throws
}

/// `void Table::set_opposite_column(ColKey, TableKey, ColKey)`
#[export_name = "_ZN5realm5Table19set_opposite_columnENS_6ColKeyENS_8TableKeyES1_"]
pub extern "C-unwind" fn set_opposite_column(t: &Table, col_key: i64, opposite_table: u32, opposite_column: i64) {
    t.opposite_table.set(col_index(col_key), table_key_to_int(opposite_table)); // Throws
    t.opposite_column.set(col_index(col_key), opposite_column); // Throws
}

/// The `int32_t` value of a `TableKey`, as an array has it.
fn table_key_to_int(key: u32) -> i64 {
    (key as i32).into()
}

/// `ColKey Table::do_insert_column(ColKey, DataType, StringData, Table*, DataType)`
#[export_name = "_ZN5realm5Table16do_insert_columnENS_6ColKeyENS_8DataTypeENS_10StringDataEPS0_S2_"]
pub extern "C-unwind" fn do_insert_column(
    t: &Table,
    col_key: i64,
    data_type: i32,
    name: StringData,
    target_table: Option<&Table>,
    key_type: i32,
) -> i64 {
    let col_key = do_insert_root_column(t, col_key, data_type, name, key_type); // Throws
    if let Some(target) = target_table {
        let backlink_col_key = do_insert_root_column(target, COLKEY_NULL, COL_TYPE_BACKLINK, EMPTY_NAME, 0); // Throws
        target.check_column(backlink_col_key); // Throws
        set_opposite_column(t, col_key, target.key(), backlink_col_key); // Throws
        set_opposite_column(target, backlink_col_key, t.key(), col_key); // Throws
    }
    if let Some(repl) = t.repl() {
        repl.insert_column(t, col_key, data_type, name, target_table); // Throws
    }
    col_key
}

/// `ColKey Table::do_insert_root_column(ColKey, ColumnType, StringData, DataType)`
#[export_name = "_ZN5realm5Table21do_insert_root_columnENS_6ColKeyENS_10ColumnTypeENS_10StringDataENS_8DataTypeE"]
pub extern "C-unwind" fn do_insert_root_column(
    t: &Table,
    col_key: i64,
    column_type: i32,
    name: StringData,
    key_type: i32,
) -> i64 {
    // The columns for backlinks are after the others.
    let is_backlink = column_type == COL_TYPE_BACKLINK;
    let spec_ndx = t.with_spec(|spec| if is_backlink { spec.column_count() } else { spec.public_column_count() });
    let col_key = if col_key == COLKEY_NULL { generate_col_key(t, column_type, 0) } else { col_key };
    let attrs = col_attrs(col_key);
    t.with_spec(|spec| {
        crate::spec::insert_column(spec, spec_ndx, col_key, column_type, name, attrs as i32); // Throws
        if attrs & ATTR_DICTIONARY != 0 {
            spec.set_dictionary_key_type(spec_ndx, key_type); // Throws
        }
    });
    let col_ndx = col_index(col_key);
    build_column_mapping(t); // Throws

    // The slot of a removed column is used again.
    let init_slot = |array: &ArrayCell, value| {
        if col_ndx == array.len() { array.insert(col_ndx, value) } else { array.set(col_ndx, value) } // Throws
    };
    init_slot(&t.index_refs, 0);
    init_slot(&t.opposite_table, TABLEKEY_NULL.into());
    init_slot(&t.opposite_column, COLKEY_NULL);
    refresh_index_accessors(t); // Throws
    t.clusters.insert_column(col_key); // Throws
    if let Some(tombstones) = t.tombstones() {
        tombstones.insert_column(col_key); // Throws
    }
    t.bump_storage_version();
    col_key
}

// ---------------------------------------------------------------------------
// Removing and renaming columns
// ---------------------------------------------------------------------------

/// `void Table::do_erase_root_column(ColKey)`
#[export_name = "_ZN5realm5Table20do_erase_root_columnENS_6ColKeyE"]
pub extern "C-unwind" fn do_erase_root_column(t: &Table, col_key: i64) {
    let col_ndx = col_index(col_key);
    let index_ref = t.index_refs.get_ref(col_ndx);
    if index_ref != 0 {
        // SAFETY: the array owns the nodes of the index, and does not have it after this.
        unsafe { destroy_deep_ref(index_ref, t.index_refs.allocator()) }
        t.index_refs.set(col_ndx, 0); // Throws
        // SAFETY: null is always valid. The nodes of the old index are gone.
        unsafe { t.set_index(col_ndx, null_mut()) }
    }
    t.opposite_table.set(col_ndx, TABLEKEY_NULL.into()); // Throws
    t.opposite_column.set(col_ndx, COLKEY_NULL); // Throws
    t.clusters.remove_column(col_key); // Throws
    if let Some(tombstones) = t.tombstones() {
        tombstones.remove_column(col_key); // Throws
    }
    let spec_ndx = t.colkey2spec_ndx(col_key);
    t.with_spec(|spec| crate::spec::erase_column(spec, spec_ndx)); // Throws
    let sequence_number = t.top.get_tagged(TOP_COLUMN_KEY).unwrap_or_default();
    t.top.set_tagged(TOP_COLUMN_KEY, sequence_number + 1); // Throws
    build_column_mapping(t); // Throws
    if t.index_accessors.len() > t.leaf_ndx2colkey.len() {
        t.resize_index_accessors(t.leaf_ndx2colkey.len());
    }
    t.bump_content_version();
    t.bump_storage_version();
}

/// `void Table::erase_root_column(ColKey)`
#[export_name = "_ZN5realm5Table17erase_root_columnENS_6ColKeyE"]
pub extern "C-unwind" fn erase_root_column(t: &Table, col_key: i64) {
    if col_type(col_key) == COL_TYPE_LINK {
        let target_table = get_opposite_table(t, col_key); // Throws
        let target_column = get_opposite_column(t, col_key);
        // SAFETY: the group owns the table.
        let target_table = unsafe { Table::from_ref(&target_table) }; // Throws
        do_erase_root_column(target_table, target_column); // Throws
    }
    do_erase_root_column(t, col_key); // Throws
}

/// `void Table::remove_columns()`
#[export_name = "_ZN5realm5Table14remove_columnsEv"]
pub extern "C-unwind" fn remove_columns(t: &Table) {
    for spec_ndx in (0..t.public_column_count()).rev() {
        remove_column(t, t.spec_ndx2colkey(spec_ndx)); // Throws
    }
}

/// `void Table::remove_column(ColKey)`
#[export_name = "_ZN5realm5Table13remove_columnENS_6ColKeyE"]
pub extern "C-unwind" fn remove_column(t: &Table, col_key: i64) {
    t.check_column(col_key); // Throws
    if let Some(repl) = t.repl() {
        repl.erase_column(t, col_key); // Throws
    }
    let primary_key_col = t.primary_key_col();
    if col_key == primary_key_col {
        do_set_primary_key_column(t, COLKEY_NULL); // Throws
    } else if col_index(primary_key_col) == col_index(col_key) {
        terminate(c"Assertion failed: m_primary_key_col.get_index().val != col_key.get_index().val", 533);
    }
    erase_root_column(t, col_key); // Throws
    t.reset_has_any_embedded_objects();
}

/// `void Table::rename_column(ColKey, StringData)`
#[export_name = "_ZN5realm5Table13rename_columnENS_6ColKeyENS_10StringDataE"]
pub extern "C-unwind" fn rename_column(t: &Table, col_key: i64, name: StringData) {
    t.check_column(col_key); // Throws
    let spec_ndx = t.colkey2spec_ndx(col_key);
    t.with_spec(|spec| spec.rename_column(spec_ndx, name)); // Throws
    t.bump_content_version();
    t.bump_storage_version();
    if let Some(repl) = t.repl() {
        repl.rename_column(t, col_key, name); // Throws
    }
}

/// `CollectionType Table::get_collection_type(ColKey) const`
#[export_name = "_ZNK5realm5Table19get_collection_typeENS_6ColKeyE"]
pub extern "C" fn get_collection_type(_t: *const u8, col_key: i64) -> u32 {
    let attrs = col_attrs(col_key);
    if attrs & ATTR_LIST != 0 {
        COLL_LIST
    } else if attrs & ATTR_SET != 0 {
        COLL_SET
    } else {
        COLL_DICTIONARY
    }
}

// ---------------------------------------------------------------------------
// Attaching the table
// ---------------------------------------------------------------------------

/// `TableKey Table::get_key_direct(Allocator&, ref_type)`
///
/// # Safety
/// `alloc` must be a valid allocator, and `top_ref` the ref of the top array of a table in it.
#[export_name = "_ZN5realm5Table14get_key_directERNS_9AllocatorEm"]
pub unsafe extern "C-unwind" fn get_key_direct(alloc: *mut u8, top_ref: usize) -> u32 {
    // SAFETY: same contract.
    let top = unsafe {
        let top = LocalArray::new(alloc);
        top.as_ptr().init_from_ref(top_ref);
        top
    };
    // A table in an old file has no key.
    if top.len() > TOP_KEY { (top.get(TOP_KEY) as u64 >> 1) as u32 } else { TABLEKEY_NULL }
}

/// `void Table::init(ref_type, ArrayParent*, size_t, bool is_writable, bool is_frozen)`
///
/// # Safety
/// `top_ref` must be the ref of the top array of a table, in the allocator of `t`. `parent` must
/// be null, or a group that outlives the table and has that ref at `ndx_in_parent`.
#[export_name = "_ZN5realm5Table4initEmPNS_11ArrayParentEmbb"]
pub unsafe extern "C-unwind" fn init(
    t: &Table,
    top_ref: usize,
    parent: *mut u8,
    ndx_in_parent: usize,
    is_writable: u32,
    is_frozen: u32,
) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_writable = is_writable as u8 != 0;
    t.is_frozen.set(is_frozen as u8 != 0);
    t.alloc.set_read_only(!is_writable);
    let top = &t.top;
    // SAFETY: same contract.
    unsafe {
        top.as_ptr().set_parent(parent, ndx_in_parent);
        top.as_ptr().init_from_ref(top_ref);
    }
    t.init_spec_from_parent();
    // A table in an old file has a shorter top array, and a zero for what it does not have.
    while top.len() <= TOP_PK_COL {
        top.push(0); // Throws
    }
    if top.get_ref(TOP_CLUSTER_TREE) == 0 {
        // SAFETY: the allocator is that of the table.
        let mem = unsafe { crate::cluster::create_empty_cluster(top.allocator()) }; // Throws
        top.set(TOP_CLUSTER_TREE, mem.r#ref as i64); // Throws
    }
    t.clusters.init_from_parent(); // Throws

    let key = top.get_tagged(TOP_KEY).unwrap_or_else(|| {
        let key = ndx_in_parent as u64;
        top.set_tagged(TOP_KEY, key); // Throws
        key
    });
    t.key.set(key as u32);

    build_column_mapping(t); // Throws
    if top.get_ref(TOP_SEARCH_INDEXES) == 0 {
        t.create_column_arrays(); // Throws
    } else {
        t.init_column_arrays_from_parent();
        t.resize_index_accessors(t.index_refs.len()); // Throws
    }
    if top.get_tagged(TOP_COLUMN_KEY).is_none() {
        top.set_tagged(TOP_COLUMN_KEY, 0); // Throws
    }
    let version = top.get_tagged(TOP_VERSION).unwrap_or_else(|| {
        top.set_tagged(TOP_VERSION, 0); // Throws
        0
    });
    t.in_file_version.set(version);
    t.read_primary_key_col();
    t.read_table_type();
    t.reset_has_any_embedded_objects();
    t.init_tombstones_from_parent(); // Throws
    t.cookie.store(COOKIE_INITIALIZED, Ordering::Relaxed);
}

impl Table {
    /// Creates the arrays with a slot for each column, for a table that has no index.
    fn create_column_arrays(&self) {
        let num_columns = self.with_spec(|spec| spec.column_count());
        for (array, node_type, value) in [
            (&self.index_refs, L::NodeHeader_type_HasRefs, 0),
            (&self.opposite_table, L::NodeHeader_type_Normal, TABLEKEY_NULL.into()),
            (&self.opposite_column, L::NodeHeader_type_Normal, COLKEY_NULL),
        ] {
            let width_type = L::NodeHeader_wtype_Bits;
            // SAFETY: the allocator is that of the table, and the node is new.
            unsafe {
                let mem = create_static(node_type, false, width_type, num_columns, value, self.allocator()); // Throws
                array.as_ptr().init_from_mem(mem);
            }
            array.update_parent(); // Throws
        }
    }
}

// ---------------------------------------------------------------------------
// Cascades
// ---------------------------------------------------------------------------

/// `Group::CascadeNotification::link`
#[repr(C)]
#[derive(Clone, Copy)]
struct NotificationLink {
    origin_table: u32,
    origin_col_key: i64,
    origin_key: i64,
    old_target_key: i64,
}

/// `Group::CascadeNotification`
#[repr(C)]
struct CascadeNotification {
    rows: LocalVec<ObjectKeys>,
    links: LocalVec<NotificationLink>,
}
const _: () = {
    assert!(size_of::<NotificationLink>() == 32);
    assert!(size_of::<CascadeNotification>() == 48);
};

/// `CascadeState::send_notifications()`
fn send_notifications(state: &CascadeState) {
    let Some(group) = state.group().filter(|group| group.has_cascade_handler()) else { return };
    let mut notification = CascadeNotification { rows: LocalVec::new(), links: LocalVec::new() };
    for keys in state.to_be_deleted.as_slice() {
        notification.rows.push(*keys); // Throws
    }
    for link in state.to_be_nullified.as_slice() {
        // Throws
        notification.links.push(NotificationLink {
            origin_table: link.origin_table,
            origin_col_key: link.origin_col_key,
            origin_key: link.origin_key,
            old_target_key: link.old_target_link.key,
        });
    }
    // SAFETY: the struct has the layout of the C++ one.
    unsafe { group.call_cascade_handler((&raw const notification).cast()) } // Throws
    // The members are destroyed in the reverse order.
    let CascadeNotification { rows, links } = notification;
    drop(links);
    drop(rows);
}

/// `void Table::remove_recursive(CascadeState&)`
#[export_name = "_ZN5realm5Table16remove_recursiveERNS_12CascadeStateE"]
pub extern "C-unwind" fn remove_recursive(t: &Table, state: &mut CascadeState) {
    state.group = get_parent_group(t);
    loop {
        send_notifications(state); // Throws

        for link in state.to_be_nullified.as_slice() {
            let origin_table = t.group().table(link.origin_table); // Throws
            if let Some(mut obj) = origin_table.clusters.find(link.origin_key) {
                // SAFETY: the object is valid.
                unsafe {
                    crate::obj::backlinks::nullify_link(&mut obj, link.origin_col_key, link.old_target_link) // Throws
                }
            }
        }
        state.to_be_nullified.clear();

        let to_delete = LocalVec(core::mem::replace(&mut state.to_be_deleted, StdVec::EMPTY));
        for keys in to_delete.iter() {
            t.this_or_other(keys.table).clusters.erase(keys.object, state); // Throws
        }
        nullify_links(t, state); // Throws
        drop(to_delete);
        if state.to_be_deleted.is_empty() && state.to_be_nullified.is_empty() {
            break;
        }
    }
}

/// `void Table::nullify_links(CascadeState&)`
#[export_name = "_ZN5realm5Table13nullify_linksERNS_12CascadeStateE"]
pub extern "C-unwind" fn nullify_links(t: &Table, state: &mut CascadeState) {
    // Each step can add objects.
    let mut ndx = 0;
    while let Some(&keys) = state.to_be_deleted.as_slice().get(ndx) {
        let table = t.this_or_other(keys.table); // Throws
        if table.table_type() != TYPE_TOP_LEVEL_ASYMMETRIC {
            table.clusters.nullify_incoming_links(keys.object, state); // Throws
        }
        ndx += 1;
    }
}

impl Table {
    /// The table of the group with this key, which can be this one.
    fn this_or_other(&self, key: u32) -> &Table {
        if key == self.key() { self } else { self.group().table(key) } // Throws
    }
}

// ---------------------------------------------------------------------------
// Opposite tables and columns
// ---------------------------------------------------------------------------

/// `TableKey Table::get_opposite_table_key(ColKey) const`
#[export_name = "_ZNK5realm5Table22get_opposite_table_keyENS_6ColKeyE"]
pub extern "C" fn get_opposite_table_key(t: &Table, col_key: i64) -> u32 {
    // The object converter asks this for the null key when the target realm lacks a column.
    // C++ reads past the array then, and throws `NoSuchTable` for what it finds. This gives a key
    // that no table has.
    t.opposite_table.try_get(col_index(col_key)).map_or(u32::MAX, |key| key as u32)
}

/// `bool Table::links_to_self(ColKey) const`
#[export_name = "_ZNK5realm5Table13links_to_selfENS_6ColKeyE"]
pub extern "C" fn links_to_self(t: &Table, col_key: i64) -> bool {
    get_opposite_table_key(t, col_key) == t.key()
}

/// `TableRef Table::get_opposite_table(ColKey) const`
#[export_name = "_ZNK5realm5Table18get_opposite_tableENS_6ColKeyE"]
pub extern "C-unwind" fn get_opposite_table(t: &Table, col_key: i64) -> TableRef {
    match get_opposite_table_key(t, col_key) {
        TABLEKEY_NULL => TableRef::NULL,
        key => t.group().table_ref(key), // Throws
    }
}

/// `ColKey Table::get_opposite_column(ColKey) const`
#[export_name = "_ZNK5realm5Table19get_opposite_columnENS_6ColKeyE"]
pub extern "C" fn get_opposite_column(t: &Table, col_key: i64) -> i64 {
    t.opposite_column.try_get(col_index(col_key)).unwrap_or(COLKEY_NULL)
}

/// `TableRef Table::get_link_target(ColKey) noexcept`
#[export_name = "_ZN5realm5Table15get_link_targetENS_6ColKeyE"]
pub extern "C-unwind" fn get_link_target(t: &Table, col_key: i64) -> TableRef {
    get_opposite_table(t, col_key) // Throws
}

/// `ColKey Table::find_backlink_column(ColKey, TableKey) const`
#[export_name = "_ZNK5realm5Table20find_backlink_columnENS_6ColKeyENS_8TableKeyE"]
pub extern "C" fn find_backlink_column(t: &Table, origin_col_key: i64, origin_table: u32) -> i64 {
    let is_opposite = |ndx: &usize| {
        t.opposite_column.get(*ndx) == origin_col_key && t.opposite_table.get(*ndx) == table_key_to_int(origin_table)
    };
    (0..t.opposite_column.len()).find(is_opposite).map_or(COLKEY_NULL, |ndx| {
        let spec_ndx = t.leaf_ndx2spec_ndx(ndx);
        t.with_spec(|spec| crate::spec::get_key(spec, spec_ndx))
    })
}

/// `ColKey Table::find_or_add_backlink_column(ColKey, TableKey)`
#[export_name = "_ZN5realm5Table27find_or_add_backlink_columnENS_6ColKeyENS_8TableKeyE"]
pub extern "C-unwind" fn find_or_add_backlink_column(t: &Table, origin_col_key: i64, origin_table: u32) -> i64 {
    let found = find_backlink_column(t, origin_col_key, origin_table);
    if found != COLKEY_NULL {
        return found;
    }
    let backlink_col_key = do_insert_root_column(t, COLKEY_NULL, COL_TYPE_BACKLINK, EMPTY_NAME, 0); // Throws
    set_opposite_column(t, backlink_col_key, origin_table, origin_col_key); // Throws
    if let Some(repl) = t.repl() {
        repl.typed_link_change(t.group().table(origin_table), origin_col_key, t.key()); // Throws
    }
    backlink_col_key
}

/// `TableRef _impl::TableFriend::get_opposite_link_table(const Table&, ColKey)`
#[export_name = "_ZN5realm5_impl11TableFriend23get_opposite_link_tableERKNS_5TableENS_6ColKeyE"]
pub extern "C-unwind" fn get_opposite_link_table(t: &Table, col_key: i64) -> TableRef {
    if col_key == COLKEY_NULL {
        return TableRef::NULL;
    }
    get_opposite_table(t, col_key) // Throws
}
