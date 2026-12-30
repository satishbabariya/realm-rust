//! `Table` (table.cpp): the table accessor.
//!
//! A group makes a [`Table`] when something uses the table, and gives it back when it is detached. Another group can use it
//! then, but it is never deleted.
//!
//! The submodules split the class by concern: columns.rs (schema changes), index.rs (search indexes),
//! objects.rs (object creation and removal, primary keys, hashing), agg.rs
//! (aggregates), nullability.rs (`set_nullability` / `convert_column`),
//! migrate.rs (file format upgrades), json.rs (`schema_to_json`) and
//! misc.rs (the small accessors).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::alloc::AllocRef;
use core::cell::{Cell, UnsafeCell};
use core::mem::offset_of;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::array::ArrayCell;
use crate::abi::layout as L;
use crate::alloc::WrappedAllocator;
use crate::array::Place;
use crate::cluster::Owner;
use crate::cluster_tree::ClusterTree;
use crate::cxx::OnDrop;
use crate::group::Group;
use crate::index_string::StringIndex;
use crate::libstdcxx::{StdVec, VecCell};
use crate::replication::Replication;
use crate::spec::Spec;
use crate::table_ref::TableRef;

pub(crate) mod aggregates;
pub(crate) mod columns;
pub(crate) mod index;
pub(crate) mod migrations;
pub(crate) mod misc;
pub(crate) mod nullability;
pub(crate) mod objects;

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

/// `Table`: the accessor of a table.
///
/// It is never deleted, and stays in place. The methods panic or throw if it is not attached (its `top` is not). If it is, so
/// are its trees and its other arrays, and its group is alive. Everybody has a shared reference, so what changes is in cells,
/// and nothing here keeps a reference to what is in one of them while other code runs.
///
/// Only one thread at a time uses a table, except for a frozen one, which does not change.
pub struct Table {
    alloc: &'static WrappedAllocator,
    pub(crate) top: &'static ArrayCell,
    spec: UnsafeCell<Spec>,
    pub(crate) clusters: ClusterTree,
    /// It is only used if `has_tombstones` is set.
    tombstones: ClusterTree,
    /// Whether the table ever had a tombstone.
    has_tombstones: Cell<bool>,
    key: Cell<u32>,
    /// The refs of the search indexes. The slots of this array and the next two are those of the
    /// columns, by the index in their key.
    index_refs: &'static ArrayCell,
    opposite_table: ArrayCell,
    opposite_column: ArrayCell,
    /// The accessors of `index_refs`, null for a column without index. The table owns them.
    index_accessors: VecCell<*mut StringIndex>,
    primary_key_col: Cell<i64>,
    /// Whether changes of the table are not replicated for now.
    is_replication_disabled: Cell<bool>,
    is_frozen: Cell<bool>,
    /// `None` if it is not known.
    has_any_embedded_objects: Cell<Option<bool>>,
    own_ref: Cell<TableRef>,
    leaf_ndx2colkey: VecCell<i64>,
    spec_ndx2leaf_ndx: VecCell<u32>,
    leaf_ndx2spec_ndx: VecCell<usize>,
    table_type: Cell<u8>,
    in_file_version: Cell<u64>,
    cookie: AtomicU32,
}

// `m_top` slots.
pub(crate) const TOP_SPEC: usize = 0;
pub(crate) const TOP_CLUSTER_TREE: usize = 2;
pub(crate) const TOP_KEY: usize = 3;
pub(crate) const TOP_SEARCH_INDEXES: usize = 4;
pub(crate) const TOP_COLUMN_KEY: usize = 5;
pub(crate) const TOP_VERSION: usize = 6;
pub(crate) const TOP_OPPOSITE_TABLE: usize = 7;
pub(crate) const TOP_OPPOSITE_COLUMN: usize = 8;
pub(crate) const TOP_SEQUENCE_NUMBER: usize = 9;
pub(crate) const TOP_COLLISION_MAP: usize = 10;
pub(crate) const TOP_PK_COL: usize = 11;
pub(crate) const TOP_FLAGS: usize = 12;
pub(crate) const TOP_TOMBSTONES: usize = 13;

pub(crate) const TABLE_TYPE_MASK: u64 = 0x3;

// Cookies.
pub(crate) const COOKIE_CREATED: u32 = 0x1234;
pub(crate) const COOKIE_TRANSACTION_ENDED: u32 = 0xcafe;
pub(crate) const COOKIE_INITIALIZED: u32 = 0xbeef;
pub(crate) const COOKIE_REMOVED: u32 = 0xbabe;
pub(crate) const COOKIE_VOID: u32 = 0x5678;
const _: () = assert!(L::Table_cookie_removed == COOKIE_REMOVED as u64 && L::Table_cookie_transaction_ended == COOKIE_TRANSACTION_ENDED as u64);

pub(crate) use crate::col_key::*;

pub(crate) const COL_TYPE_INT: i32 = 0;
pub(crate) const COL_TYPE_BOOL: i32 = 1;
pub(crate) const COL_TYPE_STRING: i32 = 2;
pub(crate) const COL_TYPE_BINARY: i32 = 4;
pub(crate) const COL_TYPE_MIXED: i32 = 6;
pub(crate) const COL_TYPE_TIMESTAMP: i32 = 8;
pub(crate) const COL_TYPE_FLOAT: i32 = 9;
pub(crate) const COL_TYPE_DOUBLE: i32 = 10;
pub(crate) const COL_TYPE_DECIMAL: i32 = 11;
pub(crate) const COL_TYPE_LINK: i32 = 12;
pub(crate) const COL_TYPE_BACKLINK: i32 = 14;
pub(crate) const COL_TYPE_OBJECTID: i32 = 15;
pub(crate) const COL_TYPE_TYPEDLINK: i32 = 16;
pub(crate) const COL_TYPE_UUID: i32 = 17;

// ---------------------------------------------------------------------------
// Members
// ---------------------------------------------------------------------------

impl Table {
    /// `m_alloc`
    pub(crate) fn allocator(&self) -> AllocRef {
        AllocRef::of_wrapped(self.alloc)
    }

    /// `get_repl()`: the replication of the group, if there is one.
    pub(crate) fn repl(&self) -> Option<&Replication> {
        if self.is_replication_disabled.get() {
            return None;
        }
        self.parent_group()?.repl()
    }

    /// `get_parent_group()`: `None` if this is not attached, or not in a group.
    pub(crate) fn parent_group(&self) -> Option<&Group> {
        if !self.top.is_attached() {
            return None;
        }
        self.last_group()
    }

    /// The group that this is or was in: a detached table still knows it.
    pub(crate) fn last_group(&self) -> Option<&Group> {
        self.top.parent_group()
    }

    /// The group that this must be in.
    pub(crate) fn group(&self) -> &Group {
        self.parent_group().expect("the table is in a group")
    }

    /// `m_own_ref`
    pub(crate) fn own_ref(&self) -> TableRef {
        self.own_ref.get()
    }

    /// `TableRef(this, m_alloc.get_instance_version())`: a ref to the table as it is now.
    pub(crate) fn new_ref(&self) -> TableRef {
        TableRef::new(self.own_ref().accessor())
    }

    /// `update_allocator_wrapper(writable)`: takes over the state of the allocator of the group.
    pub(crate) fn update_allocator_wrapper(&self, writable: bool) {
        self.alloc.update_from_wrapped(writable);
    }

    /// `revive(repl, alloc, writable)`: makes this ready for `init`, after `fully_detach`.
    pub(crate) fn revive(&self, alloc: AllocRef, writable: bool) {
        self.alloc.wrap(alloc);
        self.alloc.update_from_wrapped(writable);
        self.own_ref.set(self.new_ref());
        self.bump_content_version();
        self.bump_storage_version();
    }

    /// Runs `f` while the table has no replication, as with a `DisableReplication`.
    pub(crate) fn without_replication<R>(&self, f: impl FnOnce() -> R) -> R {
        let before = self.is_replication_disabled.replace(true);
        let _restore = OnDrop::new(|| self.is_replication_disabled.set(before));
        f() // Throws
    }

    /// `get_key()`
    pub(crate) fn key(&self) -> u32 {
        self.key.get()
    }

    /// `m_table_type`
    pub(crate) fn table_type(&self) -> u8 {
        self.table_type.get()
    }

    /// The column of the primary key, or [`COLKEY_NULL`].
    pub(crate) fn primary_key_col(&self) -> i64 {
        self.primary_key_col.get()
    }

    /// Runs `f`, which must not run code that uses the spec in another way.
    fn with_spec<R>(&self, f: impl FnOnce(&mut Spec) -> R) -> R {
        // SAFETY: the spec is valid, and used in no other way until `f` returns.
        f(unsafe { &mut *self.spec.get() })
    }

    /// The tombstones, if the table ever had one.
    pub(crate) fn tombstones(&self) -> Option<&ClusterTree> {
        self.has_tombstones.get().then_some(&self.tombstones)
    }

    /// The search index of the column with this index in its key.
    pub(crate) fn index(&self, col_ndx: usize) -> Option<&StringIndex> {
        // SAFETY: the table owns the index.
        unsafe { self.index_accessors.at(col_ndx).as_ref() }
    }

    /// The search indexes of all columns.
    fn indexes(&self) -> impl Iterator<Item = &StringIndex> {
        // SAFETY: as in `index`.
        self.index_accessors.iter().filter_map(|index| unsafe { index.as_ref() })
    }

    /// Replaces the search index of a column, and deletes the old one.
    ///
    /// # Safety
    /// The old index must not be used again.
    unsafe fn set_index(&self, col_ndx: usize, index: Option<Box<StringIndex>>) {
        let old = self.index_accessors.replace(col_ndx, index.map_or(null_mut(), Box::into_raw));
        if !old.is_null() {
            // SAFETY: the table owned the index, and no longer has it.
            drop(unsafe { Box::from_raw(old) });
        }
    }

    /// Deletes all search indexes.
    ///
    /// # Safety
    /// They must not be used again.
    unsafe fn delete_indexes(&self) {
        for col_ndx in 0..self.index_accessors.len() {
            // SAFETY: same contract.
            unsafe { self.set_index(col_ndx, None) }
        }
        self.index_accessors.clear();
    }

    /// `leaf_ndx2colkey(ColKey::Idx)`
    #[inline]
    pub(crate) fn leaf_ndx2colkey(&self, ndx: usize) -> i64 {
        self.leaf_ndx2colkey.get(ndx).unwrap_or(COLKEY_NULL)
    }

    /// `leaf_ndx2spec_ndx(ColKey::Idx)`
    #[inline]
    pub(crate) fn leaf_ndx2spec_ndx(&self, ndx: usize) -> usize {
        self.leaf_ndx2spec_ndx.at(ndx)
    }

    /// `colkey2spec_ndx(ColKey)`
    #[inline]
    pub(crate) fn colkey2spec_ndx(&self, col_key: i64) -> usize {
        self.leaf_ndx2spec_ndx(col_index(col_key))
    }

    /// `spec_ndx2colkey(size_t)`
    #[inline]
    pub(crate) fn spec_ndx2colkey(&self, spec_ndx: usize) -> i64 {
        self.leaf_ndx2colkey(self.spec_ndx2leaf_ndx.at(spec_ndx) as usize)
    }

    /// `get_column_count()`: the number of columns without those for backlinks.
    #[inline]
    pub(crate) fn public_column_count(&self) -> usize {
        self.with_spec(|spec| spec.public_column_count())
    }

    /// `for_each_and_every_column`: the keys of all columns, in the order of the indexes in their keys.
    /// Columns that are added later are not among them.
    pub(crate) fn all_columns(&self) -> impl Iterator<Item = i64> + '_ {
        (0..self.leaf_ndx2colkey.len()).map(|ndx| self.leaf_ndx2colkey(ndx)).filter(|key| *key != COLKEY_NULL)
    }

    /// The keys of the columns for backlinks.
    fn backlink_columns(&self) -> impl Iterator<Item = i64> + '_ {
        let spec_ndxs = self.with_spec(|spec| spec.public_column_count()..spec.column_count());
        spec_ndxs.map(|spec_ndx| self.spec_ndx2colkey(spec_ndx))
    }

    /// [`Self::backlink_columns`], in the order of the indexes in their keys.
    pub(crate) fn backlink_columns_by_leaf(&self) -> impl Iterator<Item = i64> + '_ {
        let is_backlink = |col_key: &i64| *col_key != COLKEY_NULL && col_type(*col_key) == COL_TYPE_BACKLINK;
        self.leaf_ndx2colkey.iter().filter(is_backlink)
    }

    /// The attributes of a column in the spec, which has some that the key does not have.
    fn column_attr(&self, col_key: i64) -> u32 {
        let spec_ndx = self.colkey2spec_ndx(col_key);
        self.with_spec(|spec| spec.column_attr(spec_ndx))
    }

    /// `get_column_name(ColKey)`
    pub(crate) fn column_name(&self, col_key: i64) -> &[u8] {
        let spec_ndx = self.colkey2spec_ndx(col_key);
        self.with_spec(|spec| {
            let name: *const [u8] = spec.column_name(spec_ndx);
            // SAFETY: the name is in the file. The callers do not use it after a change of the names.
            unsafe { &*name }
        })
    }

    /// `get_column_key(name)`, or [`COLKEY_NULL`] if there is no such column.
    pub(crate) fn column_key(&self, name: &[u8]) -> i64 {
        let spec_ndx = self.with_spec(|spec| spec.column_ndx(name));
        spec_ndx.map_or(COLKEY_NULL, |spec_ndx| self.spec_ndx2colkey(spec_ndx))
    }

    /// `get_column_keys()`: the keys of the columns, without those for backlinks.
    pub(crate) fn public_columns(&self) -> impl Iterator<Item = i64> + '_ {
        (0..self.public_column_count()).map(|spec_ndx| self.spec_ndx2colkey(spec_ndx))
    }

    /// `is_embedded()`
    pub(crate) fn is_embedded(&self) -> bool {
        self.table_type() == L::Table_Type_Embedded
    }

    /// `is_asymmetric()`
    pub(crate) fn is_asymmetric(&self) -> bool {
        self.table_type() == columns::TYPE_TOP_LEVEL_ASYMMETRIC
    }

    /// `get_dictionary_key_type(ColKey)`: a string if the column has no dictionaries.
    pub(crate) fn dictionary_key_type(&self, col_key: i64) -> i32 {
        if col_attrs(col_key) & ATTR_DICTIONARY == 0 {
            return L::DataType_String;
        }
        let spec_ndx = self.colkey2spec_ndx(col_key);
        self.with_spec(|spec| spec.dictionary_key_type(spec_ndx))
    }

    /// `valid_column(ColKey)`
    pub(crate) fn has_column(&self, col_key: i64) -> bool {
        col_key != COLKEY_NULL && self.leaf_ndx2colkey(col_index(col_key)) == col_key
    }

    /// `check_column(ColKey)`: throws if the table does not have the column.
    pub(crate) fn check_column(&self, col_key: i64) {
        if !self.has_column(col_key) {
            crate::collection_parent::throw_invalid_column_key() // Throws
        }
    }

    /// `get_storage_version()`: it changes when a node of the table can be at another place.
    #[inline]
    pub(crate) fn storage_version(&self) -> u64 {
        self.alloc.storage_version()
    }

    /// `is_string_enum_type`: whether the strings of the column are indexes of the unique ones.
    pub(crate) fn is_string_enum(&self, spec_ndx: usize) -> bool {
        self.with_spec(|spec| crate::spec::is_string_enum_type(spec, spec_ndx))
    }

    /// The place of the ref of all values that an enumerated column has.
    pub(crate) fn enum_values_place(&self, spec_ndx: usize) -> Place {
        self.with_spec(|spec| spec.enum_values_place(spec_ndx))
    }

    /// `get_instance_version()`: it changes when a ref to the table becomes stale.
    pub(crate) fn instance_version(&self) -> u64 {
        self.alloc.instance_version()
    }

    /// `get_content_version()`
    #[inline]
    pub(crate) fn content_version(&self) -> u64 {
        self.alloc.content_version()
    }

    /// `bump_content_version()`
    pub(crate) fn bump_content_version(&self) {
        self.alloc.bump_content_version();
    }

    #[inline]
    pub(crate) fn bump_storage_version(&self) {
        self.alloc.bump_storage_version();
    }

    fn reset_has_any_embedded_objects(&self) {
        self.has_any_embedded_objects.set(None);
    }

    /// Attaches the spec to what the top array has.
    fn init_spec_from_parent(&self) {
        self.with_spec(|spec| spec.init_from_parent())
    }

    /// Attaches the arrays with a slot for each column to what the top array has.
    fn init_column_arrays_from_parent(&self) {
        for array in [self.index_refs, &self.opposite_table, &self.opposite_column] {
            array.init_from_parent()
        }
    }
}

// ---------------------------------------------------------------------------
// Statics, free functions
// ---------------------------------------------------------------------------

/// The version of a table at some time: `std::pair<TableKey, uint64_t>`. The rest of the first word is not
/// written, as in C++.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct TableVersion {
    pub table: u32,
    pub content_version: u64,
}
const _: () = assert!(size_of::<TableVersion>() == 16 && offset_of!(TableVersion, content_version) == 8);

/// `TableVersions`: the versions of the tables that something depends on.
pub type TableVersions = StdVec<TableVersion>;

/// `bool TableVersions::operator==(const TableVersions&) const`: a vector of
/// `{TableKey, uint64_t}`; only the versions are compared.
pub fn table_versions_eq(this: &TableVersions, other: &TableVersions) -> bool {
    let (this, other) = (this.as_slice(), other.as_slice());
    this.iter().map(|table| table.content_version).eq(other.iter().map(|table| table.content_version))
}

/// `get_data_type_name(data_type)`
pub(crate) fn data_type_name(data_type: i32) -> &'static core::ffi::CStr {
    match data_type {
        0 => c"int",
        1 => c"bool",
        9 => c"float",
        10 => c"double",
        2 => c"string",
        4 => c"binary",
        8 => c"timestamp",
        15 => c"objectId",
        11 => c"decimal128",
        17 => c"uuid",
        6 => c"mixed",
        12 => c"link",
        16 => c"typedLink",
        18 => c"@type",
        22 => c"geospatial",
        -1 => c"null",
        _ => c"unknown",
    }
}

// ---------------------------------------------------------------------------
// Construction and destruction
// ---------------------------------------------------------------------------

/// A value that is never deleted, as part of a table that is not.
fn forever<T>(value: T) -> &'static T {
    Box::leak(Box::new(value))
}

impl Table {
    /// `Table(repl, alloc)`: a table that is not attached.
    pub(crate) fn new(alloc: AllocRef) -> &'static Table {
        let own_alloc = forever(WrappedAllocator::new(alloc));
        let alloc = AllocRef::of_wrapped(own_alloc);
        let top = forever(ArrayCell::new(alloc));
        let array = |ndx| {
            let array = ArrayCell::new(alloc);
            array.set_parent(top.static_place(ndx));
            array
        };
        let mut spec = Spec::new(alloc);
        spec.set_parent(top.static_place(TOP_SPEC));
        let table = forever(Table {
            alloc: own_alloc,
            top,
            spec: UnsafeCell::new(spec),
            clusters: ClusterTree::new(Owner::without_table(alloc), TOP_CLUSTER_TREE),
            tombstones: ClusterTree::new(Owner::without_table(alloc), TOP_TOMBSTONES),
            has_tombstones: Cell::new(false),
            key: Cell::new(TABLEKEY_NULL),
            index_refs: forever(array(TOP_SEARCH_INDEXES)),
            opposite_table: array(TOP_OPPOSITE_TABLE),
            opposite_column: array(TOP_OPPOSITE_COLUMN),
            index_accessors: VecCell::new(),
            primary_key_col: Cell::new(COLKEY_NULL),
            is_replication_disabled: Cell::new(false),
            is_frozen: Cell::new(false),
            has_any_embedded_objects: Cell::new(None),
            own_ref: Cell::new(TableRef::NULL),
            leaf_ndx2colkey: VecCell::new(),
            spec_ndx2leaf_ndx: VecCell::new(),
            leaf_ndx2spec_ndx: VecCell::new(),
            table_type: Cell::new(TYPE_TOP_LEVEL),
            in_file_version: Cell::new(0),
            cookie: AtomicU32::new(COOKIE_CREATED),
        });
        table.clusters.set_table(table);
        table.tombstones.set_table(table);
        table.own_ref.set(TableRef::new(table));
        table
    }
}

/// `REALM_UNREACHABLE()` in table.cpp.
#[cold]
pub(crate) fn unreachable_code(line: i64) -> ! {
    columns::terminate(c"Unreachable code", line)
}

pub(crate) use columns::{TYPE_EMBEDDED, TYPE_TOP_LEVEL, TYPE_TOP_LEVEL_ASYMMETRIC};
