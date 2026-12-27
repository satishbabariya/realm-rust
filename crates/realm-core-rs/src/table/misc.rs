//! Table lifecycle and refresh (detach, create_empty_table,
//! update_from_parent, refresh_accessor_tree), the table type, equality and
//! `LinkChain::add`.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use core::mem::offset_of;

use super::index::{refresh_index_accessors, search_index_type};
use super::objects::{get_class_name, get_object_with_primary_key, remove_object};
use super::*;
use crate::abi::array::{create_static, DestroyDeepGuard, LocalArray, MemRef, OwnedNode};
use crate::cluster::create_empty_cluster;
use crate::cluster::leaf::{Kind, LeafBuf};
use crate::cluster_tree::handle::{Cluster, Step};
use crate::error_codes::code::{IllegalOperation, MigrationFailed};
use crate::libstdcxx::LocalVec;
use crate::path_element::PathElement;
use crate::throw::{throw_format, Class};
use crate::types::Printable;

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

/// `void Table::detach(LifeCycleCookie) noexcept`
#[export_name = "_ZN5realm5Table6detachENS0_15LifeCycleCookieE"]
pub extern "C" fn detach(t: &Table, cookie: u32) {
    t.cookie.store(cookie, Ordering::Relaxed);
    t.alloc.bump_instance_version();
}

/// `void Table::fully_detach() noexcept`
#[export_name = "_ZN5realm5Table12fully_detachEv"]
pub extern "C" fn fully_detach(t: &Table) {
    t.with_spec(|spec| crate::spec::spec_detach(spec));
    t.top.detach();
    t.index_refs.detach();
    t.opposite_table.detach();
    t.opposite_column.detach();
    // m_index_accessors.clear()
    for index in t.index_accessors.iter() {
        // SAFETY: the table owns the index, and no longer has it after this.
        unsafe { Index::delete(index) }
    }
    t.index_accessors.clear();
}

/// `static ref_type Table::create_empty_table(Allocator&, TableKey)`
///
/// # Safety
/// `alloc` must be a valid allocator.
#[export_name = "_ZN5realm5Table18create_empty_tableERNS_9AllocatorENS_8TableKeyE"]
pub unsafe extern "C-unwind" fn create_empty_table(alloc: *const u8, key: u32) -> usize {
    // SAFETY: same contract. If this unwinds, no one uses the new nodes.
    unsafe {
        let top = LocalArray::new(alloc);
        let guard = DestroyDeepGuard::new(&top);
        top.as_ptr().create(L::NodeHeader_type_HasRefs, false); // Throws

        let push_node = |mem: MemRef| OwnedNode::new(mem.r#ref, alloc).push_to(&top); // Throws
        let empty = |r#type| create_static(r#type, false, L::NodeHeader_wtype_Bits, 0, 0, alloc); // Throws
        let push_tagged = |value: u64| top.push(((value << 1) | 1) as i64); // Throws

        push_node(crate::spec::create_empty_spec(alloc));
        top.push(0); // Old position for columns
        push_node(create_empty_cluster(alloc));
        push_tagged(key.into());
        push_node(empty(L::NodeHeader_type_HasRefs)); // Search indexes
        push_tagged(0); // Column key
        push_tagged(0); // Version
        guard.release();
        push_node(empty(L::NodeHeader_type_Normal)); // Opposite tables
        push_node(empty(L::NodeHeader_type_Normal)); // Opposite columns
        top.push(0); // Sequence number
        top.push(0); // Collision map
        top.push(0); // Primary key column
        top.push(0); // Flags
        top.push(0); // Tombstones
        top.node_ref()
    }
}

/// `util::Logger* Table::get_logger() const noexcept`
#[export_name = "_ZNK5realm5Table10get_loggerEv"]
pub extern "C" fn get_logger(t: &Table) -> *mut u8 {
    t.repl().map_or(null_mut(), Replication::logger)
}

impl Table {
    /// The integer in a slot of the top array, which can be too short to have it.
    fn top_tagged(&self, ndx: usize) -> Option<u64> {
        if ndx < self.top.len() { self.top.get_tagged(ndx) } else { None }
    }

    /// Sets the type to that in the flags of the top array, or else `TopLevel`.
    pub(super) fn read_table_type(&self) {
        let flags = self.top_tagged(TOP_FLAGS).unwrap_or_default();
        self.table_type.set((flags & TABLE_TYPE_MASK) as u8);
    }

    /// Sets the column of the primary key to that in the top array.
    pub(super) fn read_primary_key_col(&self) {
        self.primary_key_col.set(self.top_tagged(TOP_PK_COL).map_or(COLKEY_NULL, |col_key| col_key as i64));
    }

    /// Creates or deletes the tree of tombstones, as the top array has one or not.
    pub(super) fn init_tombstones_from_parent(&self) {
        if self.top.len() > TOP_TOMBSTONES && self.top.get_ref(TOP_TOMBSTONES) != 0 {
            if self.tombstones.get().is_null() {
                // SAFETY: the table owns the tree.
                self.tombstones.set(unsafe { ClusterTree::new(self.as_ptr().cast(), TOP_TOMBSTONES) }); // Throws
            }
            self.tombstones().unwrap().init_from_parent(); // Throws
        } else {
            let old = self.tombstones.replace(null_mut());
            if !old.is_null() {
                // SAFETY: the table owned the tree, and no longer has it.
                unsafe { ClusterTree::delete(old) }
            }
        }
    }
}

/// `void Table::update_from_parent() noexcept`
#[export_name = "_ZN5realm5Table18update_from_parentEv"]
pub extern "C" fn update_from_parent(t: &Table) {
    if t.top.is_attached() {
        // SAFETY: the group has the ref of the table.
        unsafe { t.top.as_ptr().init_from_parent() }
        t.init_spec_from_parent();
        t.clusters.update_from_parent();
        t.init_column_arrays_from_parent();
        for index in t.indexes() {
            index.update_from_parent();
        }
        t.read_table_type();
        if let Some(tombstones) = t.tombstones() {
            tombstones.update_from_parent();
        }
        refresh_content_version(t);
        t.reset_has_any_embedded_objects();
    }
    t.bump_storage_version();
}

/// `void Table::flush_for_commit()`
#[export_name = "_ZN5realm5Table16flush_for_commitEv"]
pub extern "C-unwind" fn flush_for_commit(t: &Table) {
    // SAFETY: the array is valid.
    let read_only = || unsafe { t.top.as_ptr().is_read_only() };
    if t.top.is_attached() && t.top.len() > TOP_VERSION && !read_only() {
        let version = t.in_file_version.get() + 1;
        t.in_file_version.set(version);
        t.top.set_tagged(TOP_VERSION, version); // Throws
    }
}

/// `void Table::refresh_content_version()`
#[export_name = "_ZN5realm5Table23refresh_content_versionEv"]
pub extern "C" fn refresh_content_version(t: &Table) {
    // The top array of a table in an old file can be too short to have a version. The counter
    // then has to change each time.
    let version = t.top_tagged(TOP_VERSION);
    if version != Some(t.in_file_version.get()) {
        if let Some(version) = version {
            t.in_file_version.set(version);
        }
        t.bump_content_version();
    }
}

/// `void Table::refresh_accessor_tree()`
#[export_name = "_ZN5realm5Table21refresh_accessor_treeEv"]
pub extern "C-unwind" fn refresh_accessor_tree(t: &Table) {
    // SAFETY: the group has the ref of the table.
    unsafe { t.top.as_ptr().init_from_parent() }
    t.init_spec_from_parent();
    t.clusters.init_from_parent(); // Throws
    t.init_column_arrays_from_parent();
    t.read_primary_key_col();
    t.read_table_type();
    t.init_tombstones_from_parent(); // Throws
    refresh_content_version(t);
    t.bump_storage_version();
    columns::build_column_mapping(t); // Throws
    refresh_index_accessors(t); // Throws
}

/// `bool Table::is_cross_table_link_target() const noexcept`
#[export_name = "_ZNK5realm5Table26is_cross_table_link_targetEv"]
pub extern "C" fn is_cross_table_link_target(t: &Table) -> bool {
    t.backlink_columns()
        .any(|col_key| col_type(col_key) == COL_TYPE_BACKLINK && !columns::links_to_self(t, col_key))
}

/// `void Table::migrate_col_keys()`
#[export_name = "_ZN5realm5Table16migrate_col_keysEv"]
pub extern "C-unwind" fn migrate_col_keys(t: &Table) {
    if t.with_spec(|spec| crate::spec::migrate_column_keys(spec)) {
        columns::build_column_mapping(t); // Throws
    }
    const COL_TYPE_LINK_LIST: i32 = 13;
    for ndx in 0..t.opposite_column.len() {
        let col_key = t.opposite_column.get(ndx);
        if col_type(col_key) == COL_TYPE_LINK_LIST {
            let new_key = (col_key & !(0x3f << 16)) | (i64::from(COL_TYPE_LINK) << 16);
            t.opposite_column.set(ndx, new_key); // Throws
        }
    }
}

// ---------------------------------------------------------------------------
// Table type
// ---------------------------------------------------------------------------

/// `void Table::do_set_table_type(Type)`
#[export_name = "_ZN5realm5Table17do_set_table_typeENS0_4TypeE"]
pub extern "C-unwind" fn do_set_table_type(t: &Table, table_type: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let table_type = table_type as u8;
    while t.top.len() <= TOP_FLAGS {
        t.top.push(0); // Throws
    }
    let flags = t.top_tagged(TOP_FLAGS).unwrap_or_default();
    t.top.set_tagged(TOP_FLAGS, (flags & !TABLE_TYPE_MASK) | u64::from(table_type)); // Throws
    t.table_type.set(table_type);
}

/// `Printable(StringData)`
pub(super) fn text(s: StringData) -> Printable {
    Printable::str(s.data, s.size)
}

/// `throw IllegalOperation(util::format(fmt, names...))`
#[cold]
pub(super) fn throw_illegal_operation(fmt: &CStr, names: &[Printable]) -> ! {
    throw_format(Class::IllegalOperation, IllegalOperation, fmt, names)
}

/// `void Table::set_table_type(Type, bool)`
#[export_name = "_ZN5realm5Table14set_table_typeENS0_4TypeEb"]
pub extern "C-unwind" fn set_table_type(t: &Table, table_type: u32, handle_backlinks: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let table_type = table_type as u8;
    let old_type = t.table_type.get();
    if table_type == old_type {
        return;
    }
    if old_type == TYPE_TOP_LEVEL_ASYMMETRIC || table_type == TYPE_TOP_LEVEL_ASYMMETRIC {
        /// # Safety
        /// `os` must be a constructed stream, and `table_type` readable.
        unsafe extern "C-unwind" fn print_table_type(os: *mut Ostream, table_type: *const u8) {
            // SAFETY: same contract.
            unsafe { table_type_out(os, (*table_type).into()) }; // Throws
        }
        let types = [&old_type, &table_type].map(|t| Printable::callback(t, print_table_type));
        let args = [text(get_class_name(t)), types[0], types[1]];
        throw_format(Class::LogicError, MigrationFailed, c"Cannot change '%1' from %2 to %3", &args);
    }
    set_embedded(t, (table_type == TYPE_EMBEDDED).into(), handle_backlinks); // Throws
}

/// How many links an object has to it.
#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
enum LinkCount {
    None,
    One,
    Multiple,
}

/// Counts the links to the objects of a cluster in `counts`. `leaf` is an unattached `ArrayInteger`.
fn count_incoming_links(t: &Table, cluster: Cluster, leaf: &ArrayCell, counts: &mut [LinkCount]) {
    for col_key in t.backlink_columns() {
        // SAFETY: the `ArrayPayload` of the leaf follows its `Array`. An array of backlinks has
        // refs and tagged integers.
        unsafe { cluster.init_leaf(col_key, leaf.as_ptr().0.add(L::Array_SIZE)) }; // Throws
        // SAFETY: the array is attached.
        if unsafe { leaf.as_ptr().width() } == 0 {
            continue; // No links from this column
        }
        for ndx in 0..leaf.len() {
            // 0 for no link, a tagged integer for one, and a ref for more.
            let count = match leaf.get(ndx) {
                0 => continue,
                value if value & 1 == 0 => LinkCount::Multiple,
                _ if counts[ndx] == LinkCount::None => LinkCount::One,
                _ => LinkCount::Multiple,
            };
            counts[ndx] = count;

            let source_col = columns::get_opposite_column(t, col_key);
            if col_type(source_col) == COL_TYPE_MIXED {
                let source = columns::get_opposite_table(t, col_key); // Throws
                // SAFETY: the ref is that of a table of the same group.
                let source = unsafe { Table::from_ptr(source.table) };
                // GCC evaluates the arguments right to left.
                let source_name = source.column_name(source_col);
                let source_class = get_class_name(source);
                throw_illegal_operation(
                    c"Cannot convert '%1' to embedded: there is an incoming link from the Mixed property '%2.%3', which does not support linking to embedded objects.",
                    &[text(get_class_name(t)), text(source_class), text(source_name)],
                );
            }
        }
    }
}

/// `void Table::set_embedded(bool, bool)`
#[export_name = "_ZN5realm5Table12set_embeddedEbb"]
pub extern "C-unwind" fn set_embedded(t: &Table, embedded: u32, handle_backlinks: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let handle_backlinks = handle_backlinks as u8 != 0;
    if embedded as u8 == 0 {
        return do_set_table_type(t, TYPE_TOP_LEVEL.into()); // Throws
    }
    let fail = |fmt| throw_illegal_operation(fmt, &[text(get_class_name(t))]);
    if t.primary_key_col.get() != COLKEY_NULL {
        fail(c"Cannot change '%1' to embedded when using a primary key.");
    }
    if t.clusters.len() == 0 {
        return do_set_table_type(t, TYPE_EMBEDDED.into()); // Throws
    }

    let mut buf = LeafBuf::new();
    // SAFETY: the leaf stays in place, and starts with its `Array`.
    let leaf = unsafe { &*buf.construct(Kind::Int, t.allocator()).as_ptr().cast::<ArrayCell>() };
    let mut counts = LocalVec::new();
    // The objects that cannot be embedded as they are.
    let mut orphans = LocalVec::new();
    let mut multiple = LocalVec::new();
    t.clusters.traverse(|cluster| {
        counts.0.assign(cluster.len(), LinkCount::None); // Throws
        count_incoming_links(t, cluster, leaf, &mut counts); // Throws
        for (ndx, count) in counts.iter().enumerate() {
            match count {
                LinkCount::One => {}
                LinkCount::None if handle_backlinks => orphans.push(cluster.key(ndx)), // Throws
                LinkCount::Multiple if handle_backlinks => multiple.push(cluster.key(ndx)), // Throws
                LinkCount::None => fail(
                    c"Cannot convert '%1' to embedded: at least one object has no incoming links and would be deleted.",
                ),
                LinkCount::Multiple => {
                    fail(c"Cannot convert '%1' to embedded: at least one object has more than one incoming link.")
                }
            }
        }
        Step::Next
    }); // Throws

    // An embedded object must have exactly one link to it.
    for key in orphans.iter() {
        remove_object(t, *key); // Throws
    }
    for key in multiple.iter() {
        let mut obj = t.clusters.get(*key); // Throws
        // SAFETY: the object is valid.
        unsafe {
            crate::obj::backlinks::handle_multiple_backlinks_during_schema_migration(&mut obj); // Throws
            crate::obj::remove(&mut obj); // Throws
        }
    }
    do_set_table_type(t, TYPE_EMBEDDED.into()); // Throws
}

// ---------------------------------------------------------------------------
// Equality, LinkChain
// ---------------------------------------------------------------------------

/// Whether the tables have the same columns, except for their type.
fn has_same_columns(t: &Table, other: &Table) -> bool {
    (0..t.public_column_count()).all(|spec_ndx| {
        let col_key = t.spec_ndx2colkey(spec_ndx);
        let name = t.column_name(col_key);
        // get_column_key(name)
        let other_ndx = other.with_spec(|spec| spec.column_ndx(name));
        let Some(other_col) = other_ndx.map(|spec_ndx| other.spec_ndx2colkey(spec_ndx)) else {
            return false;
        };
        search_index_type(t, col_key) == search_index_type(other, other_col)
            && col_attrs(col_key) == col_attrs(other_col)
    })
}

/// `bool Table::operator==(const Table&) const`
#[export_name = "_ZNK5realm5TableeqERKS0_"]
pub extern "C-unwind" fn table_eq(t: &Table, other: &Table) -> bool {
    if t.clusters.len() != other.clusters.len() || !has_same_columns(t, other) {
        return false;
    }
    let pk_col = t.primary_key_col.get();
    let mut equal = true;
    t.clusters.for_each_object(|obj| {
        let other_obj = if pk_col != COLKEY_NULL {
            get_object_with_primary_key(other, obj.value(pk_col)) // Throws
        } else {
            other.clusters.get(obj.key) // Throws
        };
        // SAFETY: both objects are valid.
        equal = other_obj.truthy() && unsafe { crate::obj::compare::obj_eq(obj, &other_obj) }; // Throws
        if equal { Step::Next } else { Step::Stop }
    }); // Throws
    equal
}

/// `ExtendedColumnKey`: a column, and an index in its collections. It is only used by reference,
/// because the index can be a string, which must stay in place.
#[repr(C)]
struct ExtendedColumnKey {
    col_key: i64,
    index: PathElement,
}
const _: () = {
    assert!(size_of::<ExtendedColumnKey>() == L::ExtendedColumnKey_SIZE);
    assert!(offset_of!(ExtendedColumnKey, index) == L::ExtendedColumnKey_m_index);
};

/// `LinkChain`: columns to follow from a table. There is more after these fields.
#[repr(C)]
pub struct LinkChain {
    link_cols: StdVec<ExtendedColumnKey>,
    current_table: TableRef,
}

/// `bool LinkChain::add(ColKey)`: whether the column is one with links.
///
/// # Safety
/// `this` must be constructed, and its current table one that has the column.
#[export_name = "_ZN5realm9LinkChain3addENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn link_chain_add(this: &mut LinkChain, col_key: i64) -> bool {
    if !matches!(col_type(col_key), COL_TYPE_LINK | COL_TYPE_BACKLINK) {
        return false;
    }
    // SAFETY: same contract.
    let table = unsafe { Table::from_ptr(crate::table_ref::const_table_ref_arrow(&this.current_table)) }; // Throws
    this.current_table = columns::get_opposite_table(table, col_key); // Throws

    // m_link_cols.push_back(ExtendedColumnKey(col_key))
    let mut link = ExtendedColumnKey { col_key, index: PathElement::ALL };
    let link_cols = &mut this.link_cols;
    // SAFETY: the vector is constructed. An element that is not a key can be moved.
    unsafe {
        if link_cols.is_full() {
            let end = link_cols.end();
            let link = (&raw mut link).cast();
            crate::sort_descriptor::veck_realloc_insert((&raw mut *link_cols).cast(), end.cast(), link); // Throws
        } else {
            link_cols.end().write(link);
            link_cols.grow_by_one();
        }
    }
    true
}
