//! `Table` (table.cpp): the table accessor.
//!
//! A [`Table`] is built in place by `Group` (group.rs) through the
//! `Table(Replication* const*, Allocator&)` constructor:
//!
//! Every member function the hybrid reaches is here, in the oracle's order of
//! out-of-line calls and allocations. The submodules split the class by
//! concern: columns.rs (schema changes), index.rs (search indexes),
//! objects.rs (object creation and removal, primary keys, hashing), agg.rs
//! (aggregates), nullability.rs (`set_nullability` / `convert_column`),
//! migrate.rs (file format upgrades), json.rs (`schema_to_json`) and
//! misc.rs (the small accessors).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, UnsafeCell};
use core::mem::offset_of;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::abi::array::{Array, ArrayCell};
use crate::abi::layout as L;
use crate::alloc::WrappedAllocator;
use crate::array_string_short::StringData;
use crate::cluster_tree::ClusterTree;
use crate::cxx::OnDrop;
use crate::group::Group;
use crate::index_string::handle::Index;
use crate::index_string::StringIndex;
use crate::libstdcxx::{StdVec, VecCell};
use crate::replication::handle::Replication;
use crate::spec::Spec;
use crate::to_string::{ostream_insert, Ostream};
pub(crate) use crate::parser::qe::exports::x1401 as allocator_get_instance_version;
use crate::types::TableRef;

pub(crate) mod aggregates;
pub(crate) mod columns;
pub(crate) mod index;
pub(crate) mod json;
mod leaf;
pub(crate) mod migrations;
pub(crate) mod misc;
pub(crate) mod nullability;
pub(crate) mod objects;
pub(crate) mod queries;
mod tree;

core::arch::global_asm!(include_str!("table/rtti.s"), options(att_syntax));

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

/// A C++ `Table`, which a group owns.
///
/// A reference to one is a promise that it is constructed and stays alive, and if it is attached
/// (its `top` is), that so are its group, its trees and its other arrays. The methods panic or
/// throw if it is not. C++ reaches a table through many pointers at once, so all of its fields are
/// cells, and nothing here keeps a reference to what is in one of them while other code runs.
///
/// Only one thread at a time uses a table, except for a frozen one, which does not change.
#[repr(C)]
pub struct Table {
    alloc: WrappedAllocator,
    pub(crate) top: ArrayCell,
    spec: UnsafeCell<Spec>,
    pub(crate) clusters: ClusterTree,
    /// Null if the table never had a tombstone. The table owns the tree.
    tombstones: Cell<*mut ClusterTree>,
    key: Cell<u32>,
    /// The refs of the search indexes. The slots of this array and the next two are those of the
    /// columns, by the index in their key.
    index_refs: ArrayCell,
    opposite_table: ArrayCell,
    opposite_column: ArrayCell,
    /// The accessors of `index_refs`, null for a column without index. The table owns them.
    index_accessors: VecCell<*mut StringIndex>,
    primary_key_col: Cell<i64>,
    repl: Cell<*const *mut u8>,
    is_frozen: Cell<bool>,
    /// `std::optional<bool>`: the value, then whether there is one.
    has_any_embedded_objects: [Cell<bool>; 2],
    own_ref: Cell<TableRef>,
    leaf_ndx2colkey: VecCell<i64>,
    spec_ndx2leaf_ndx: VecCell<u32>,
    leaf_ndx2spec_ndx: VecCell<usize>,
    table_type: Cell<u8>,
    in_file_version: Cell<u64>,
    cookie: AtomicU32,
}
const _: () = {
    assert!(size_of::<Table>() == L::Table_SIZE);
    assert!(offset_of!(Table, alloc) == L::Table_m_alloc);
    assert!(offset_of!(Table, top) == L::Table_m_top);
    assert!(offset_of!(Table, spec) == L::Table_m_spec);
    assert!(offset_of!(Table, clusters) == L::Table_m_clusters);
    assert!(offset_of!(Table, tombstones) == L::Table_m_tombstones);
    assert!(offset_of!(Table, key) == L::Table_m_key);
    assert!(offset_of!(Table, index_refs) == L::Table_m_index_refs);
    assert!(offset_of!(Table, opposite_table) == L::Table_m_opposite_table);
    assert!(offset_of!(Table, opposite_column) == L::Table_m_opposite_column);
    assert!(offset_of!(Table, index_accessors) == L::Table_m_index_accessors);
    assert!(offset_of!(Table, primary_key_col) == L::Table_m_primary_key_col);
    assert!(offset_of!(Table, repl) == L::Table_m_repl);
    assert!(offset_of!(Table, is_frozen) == L::Table_m_is_frozen);
    assert!(offset_of!(Table, has_any_embedded_objects) == L::Table_m_has_any_embedded_objects);
    assert!(offset_of!(Table, own_ref) == L::Table_m_own_ref);
    assert!(offset_of!(Table, leaf_ndx2colkey) == L::Table_m_leaf_ndx2colkey);
    assert!(offset_of!(Table, spec_ndx2leaf_ndx) == L::Table_m_spec_ndx2leaf_ndx);
    assert!(offset_of!(Table, leaf_ndx2spec_ndx) == L::Table_m_leaf_ndx2spec_ndx);
    assert!(offset_of!(Table, table_type) == L::Table_m_table_type);
    assert!(offset_of!(Table, in_file_version) == L::Table_m_in_file_version_at_transaction_boundary);
    assert!(offset_of!(Table, cookie) == L::Table_m_cookie);
};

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
pub(crate) const COOKIE_DELETED: u32 = 0xdead;
const _: () = assert!(L::Table_cookie_removed == COOKIE_REMOVED as u64 && L::Table_cookie_transaction_ended == COOKIE_TRANSACTION_ENDED as u64);

// `ColKey` bits.
pub(crate) const COLKEY_NULL: i64 = 0x7fff_ffff_ffff_ffff;
pub(crate) const TABLEKEY_NULL: u32 = 0x7fff_ffff;

#[inline]
pub(crate) fn col_index(ck: i64) -> usize {
    (ck as u64 & 0xffff) as usize
}
#[inline]
pub(crate) fn col_type(ck: i64) -> i32 {
    ((ck as u64 >> 16) & 0x3f) as i32
}
#[inline]
pub(crate) fn col_attrs(ck: i64) -> u32 {
    ((ck as u64 >> 22) & 0xff) as u32
}
pub(crate) const ATTR_INDEXED: u32 = 1;
pub(crate) const ATTR_NULLABLE: u32 = 16;
pub(crate) const ATTR_LIST: u32 = 32;
pub(crate) const ATTR_DICTIONARY: u32 = 64;
pub(crate) const ATTR_SET: u32 = 128;
pub(crate) const ATTR_FULLTEXT_INDEXED: u32 = 256;
pub(crate) const ATTR_COLLECTION: u32 = ATTR_LIST | ATTR_DICTIONARY | ATTR_SET;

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

/// `StringData("")`
pub(crate) const EMPTY_NAME: StringData = StringData { data: c"".as_ptr().cast(), size: 0 };

impl Table {
    /// # Safety
    /// `this` must be a table that keeps the promises of [`Table`] during `'a`.
    #[inline]
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Table {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    /// `*table_ref`. Throws if the table is not the one that the ref was for.
    ///
    /// # Safety
    /// If it is, it must stay alive during `'a`.
    pub(crate) unsafe fn from_ref<'a>(table: &TableRef) -> &'a Table {
        // SAFETY: same contract.
        unsafe { Self::from_ptr(crate::table_ref::const_table_ref_arrow(table)) } // Throws
    }

    #[inline]
    pub(crate) fn as_ptr(&self) -> *mut u8 {
        (&raw const *self).cast_mut().cast()
    }

    /// `m_alloc`, which is at the start of the table.
    pub(crate) fn allocator(&self) -> *const u8 {
        (&raw const self.alloc).cast()
    }

    /// `get_repl()`: the replication of the group, if there is one.
    pub(crate) fn repl(&self) -> Option<&Replication> {
        // SAFETY: the pointer is to a member of the group, or to `g_dummy_replication`.
        unsafe { Replication::from_ptr(*self.repl.get()) }
    }

    /// `get_parent_group()`: `None` if this is not attached, or not in a group.
    pub(crate) fn parent_group(&self) -> Option<&Group> {
        if !self.top.is_attached() {
            return None;
        }
        // SAFETY: a parent of the top array of a table is a group, at its start.
        unsafe { Group::from_ptr(self.top.parent()) }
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
        TableRef { table: self.as_ptr(), version: self.instance_version() }
    }

    /// `update_allocator_wrapper(writable)`: takes over the state of the allocator of the group.
    pub(crate) fn update_allocator_wrapper(&self, writable: bool) {
        self.alloc.update_from_wrapped(writable);
    }

    /// `revive(repl, alloc, writable)`: makes this ready for `init`, after `fully_detach`.
    ///
    /// # Safety
    /// As for [`table_c1`].
    pub(crate) unsafe fn revive(&self, repl: *const *mut u8, alloc: *mut u8, writable: bool) {
        // SAFETY: same contract.
        unsafe { self.alloc.wrap(alloc) };
        self.alloc.update_from_wrapped(writable);
        self.repl.set(repl);
        self.own_ref.set(self.new_ref());
        self.bump_content_version();
        self.bump_storage_version();
    }

    /// Runs `f` while the table has no replication, as with a `DisableReplication`.
    pub(crate) fn without_replication<R>(&self, f: impl FnOnce() -> R) -> R {
        let repl = self.repl.replace((&raw const G_DUMMY_REPLICATION).cast());
        let _restore = OnDrop::new(|| self.repl.set(repl));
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
        // SAFETY: the table owns the tree.
        unsafe { self.tombstones.get().as_ref() }
    }

    /// The search index of the column with this index in its key.
    pub(crate) fn index(&self, col_ndx: usize) -> Option<Index<'_>> {
        // SAFETY: the table owns the index.
        unsafe { Index::from_ptr(self.index_accessors.at(col_ndx)) }
    }

    /// The search indexes of all columns.
    fn indexes(&self) -> impl Iterator<Item = Index<'_>> {
        // SAFETY: as in `index`.
        self.index_accessors.iter().filter_map(|index| unsafe { Index::from_ptr(index) })
    }

    /// Replaces the search index of a column, and deletes the old one.
    ///
    /// # Safety
    /// `index` must be null or a new index of this table, which then owns it. The old one is not
    /// used again.
    unsafe fn set_index(&self, col_ndx: usize, index: *mut StringIndex) {
        let old = self.index_accessors.replace(col_ndx, index);
        // SAFETY: the table owned the index, and no longer has it.
        unsafe { Index::delete(old) }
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
    pub(crate) fn column_name(&self, col_key: i64) -> StringData {
        let spec_ndx = self.colkey2spec_ndx(col_key);
        self.with_spec(|spec| spec.column_name(spec_ndx))
    }

    /// `get_column_key(name)`, or [`COLKEY_NULL`] if there is no such column.
    pub(crate) fn column_key(&self, name: StringData) -> i64 {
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
        // SAFETY: the table is valid.
        unsafe { crate::query::inline::table_check_column(self.as_ptr(), col_key) } // Throws
    }

    /// `get_storage_version()`: it changes when a node of the table can be at another place.
    #[inline]
    pub(crate) fn storage_version(&self) -> u64 {
        self.alloc.storage_version()
    }

    /// `m_alloc.is_read_only(ref)`: whether the node is in the file.
    pub(crate) fn is_read_only_ref(&self, r#ref: usize) -> bool {
        self.alloc.is_read_only_ref(r#ref)
    }

    /// `is_string_enum_type`: whether the strings of the column are indexes of the unique ones.
    pub(crate) fn is_string_enum(&self, spec_ndx: usize) -> bool {
        self.with_spec(|spec| crate::spec::is_string_enum_type(spec, spec_ndx))
    }

    /// `&m_spec`
    pub(crate) fn spec_ptr(&self) -> *mut u8 {
        self.spec.get().cast()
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
        self.has_any_embedded_objects[1].set(false);
    }

    /// Attaches the spec to what the top array has.
    fn init_spec_from_parent(&self) {
        // SAFETY: the top array is attached and has the ref of the spec.
        self.with_spec(|spec| unsafe { spec.init_from_parent() })
    }

    /// Attaches the arrays with a slot for each column to what the top array has.
    fn init_column_arrays_from_parent(&self) {
        for array in [&self.index_refs, &self.opposite_table, &self.opposite_column] {
            // SAFETY: the top array is attached and has the ref of the array.
            unsafe { array.as_ptr().init_from_parent() }
        }
    }
}

// ---------------------------------------------------------------------------
// Statics, free functions
// ---------------------------------------------------------------------------

/// `Replication* Table::g_dummy_replication`
#[export_name = "_ZN5realm5Table19g_dummy_replicationE"]
pub static mut G_DUMMY_REPLICATION: *mut u8 = core::ptr::null_mut();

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
#[export_name = "_ZNK5realm13TableVersionseqERKS0_"]
pub extern "C" fn table_versions_eq(this: &TableVersions, other: &TableVersions) -> bool {
    let (this, other) = (this.as_slice(), other.as_slice());
    this.iter().map(|table| table.content_version).eq(other.iter().map(|table| table.content_version))
}

/// `const char* get_data_type_name(DataType) noexcept`
#[export_name = "_ZN5realm18get_data_type_nameENS_8DataTypeE"]
pub extern "C" fn get_data_type_name(t: i32) -> *const u8 {
    let s: &'static [u8] = match t {
        0 => b"int\0",
        1 => b"bool\0",
        9 => b"float\0",
        10 => b"double\0",
        2 => b"string\0",
        4 => b"binary\0",
        8 => b"timestamp\0",
        15 => b"objectId\0",
        11 => b"decimal128\0",
        17 => b"uuid\0",
        6 => b"mixed\0",
        12 => b"link\0",
        16 => b"typedLink\0",
        18 => b"@type\0",
        22 => b"geospatial\0",
        -1 => b"null\0",
        _ => b"unknown\0",
    };
    s.as_ptr()
}

/// `std::ostream& operator<<(std::ostream&, Table::Type)`
///
/// # Safety
/// `o` must be a constructed `std::ostream`.
#[export_name = "_ZN5realmlsERSoNS_5Table4TypeE"]
pub unsafe extern "C-unwind" fn table_type_out(o: *mut Ostream, t: u32) -> *mut Ostream {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let t = t as u8;
    // SAFETY: same contract. The lengths are those of the strings.
    let insert = |s: &[u8]| unsafe { ostream_insert(o, s.as_ptr(), s.len() as _) }; // Throws
    match t {
        0 => insert(b"TopLevel"),
        1 => insert(b"Embedded"),
        2 => insert(b"TopLevelAsymmetric"),
        _ => {
            insert(b"Invalid table type: ");
            // `operator<<(ostream&, unsigned char)`: one character.
            insert(&[t])
        }
    }
}

// ---------------------------------------------------------------------------
// Construction and destruction
// ---------------------------------------------------------------------------

/// `Table::Table(Replication* const* repl, Allocator& alloc)`
///
/// # Safety
/// `t` must be writable for a table, which must stay in place. `repl` and `alloc` must outlive it.
#[export_name = "_ZN5realm5TableC1EPKPNS_11ReplicationERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn table_c1(t: *mut Table, repl: *const *mut u8, alloc: *mut u8) {
    // SAFETY: same contract. The allocator of the members is the one at the start of the table,
    // and the parent of the arrays its top array.
    unsafe {
        (&raw mut (*t).alloc).write(WrappedAllocator::new(alloc));
        let own_alloc = (&raw const (*t).alloc).cast::<u8>();
        Array::construct((&raw mut (*t).top).cast(), own_alloc);
        Spec::construct((&raw mut (*t).spec).cast(), own_alloc);
        ClusterTree::construct(&raw mut (*t).clusters, t, t.cast(), TOP_CLUSTER_TREE);
        (&raw mut (*t).tombstones).write(Cell::new(null_mut()));
        (&raw mut (*t).key).write(Cell::new(TABLEKEY_NULL));

        let parent = (*t).top.as_array_parent();
        (*(*t).spec.get()).set_parent(parent, TOP_SPEC);
        for (array, ndx) in [
            (&raw mut (*t).index_refs, TOP_SEARCH_INDEXES),
            (&raw mut (*t).opposite_table, TOP_OPPOSITE_TABLE),
            (&raw mut (*t).opposite_column, TOP_OPPOSITE_COLUMN),
        ] {
            Array::construct(array.cast(), own_alloc);
            (*array).as_ptr().set_parent(parent, ndx);
        }

        (&raw mut (*t).index_accessors).write(VecCell::new());
        (&raw mut (*t).primary_key_col).write(Cell::new(COLKEY_NULL));
        (&raw mut (*t).repl).write(Cell::new(repl));
        (&raw mut (*t).is_frozen).write(Cell::new(false));
        (&raw mut (*t).has_any_embedded_objects).write([const { Cell::new(false) }; 2]);
        let own_ref = TableRef { table: t.cast(), version: allocator_get_instance_version(alloc) };
        (&raw mut (*t).own_ref).write(Cell::new(own_ref));
        (&raw mut (*t).leaf_ndx2colkey).write(VecCell::new());
        (&raw mut (*t).spec_ndx2leaf_ndx).write(VecCell::new());
        (&raw mut (*t).leaf_ndx2spec_ndx).write(VecCell::new());
        (&raw mut (*t).table_type).write(Cell::new(TYPE_TOP_LEVEL));
        (&raw mut (*t).in_file_version).write(Cell::new(0));
        (&raw mut (*t).cookie).write(AtomicU32::new(COOKIE_CREATED));
    }
}

/// The base object constructor, which is the same.
///
/// # Safety
/// As for [`table_c1`].
#[export_name = "_ZN5realm5TableC2EPKPNS_11ReplicationERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn table_c2(t: *mut Table, repl: *const *mut u8, alloc: *mut u8) {
    // SAFETY: same contract.
    unsafe { table_c1(t, repl, alloc) }
}

/// `Table::~Table()`
///
/// # Safety
/// `t` must be constructed, and is not used again.
#[export_name = "_ZN5realm5TableD1Ev"]
pub unsafe extern "C-unwind" fn table_d1(t: *mut Table) {
    // SAFETY: same contract.
    let table = unsafe { &*t };
    if table.top.is_attached() {
        // A table that is not in a group owns its memory.
        if table.top.parent().is_null() {
            // SAFETY: the array is attached, and is detached below.
            unsafe { table.top.as_ptr().destroy_deep() }
        }
        misc::fully_detach(table);
    }
    table.cookie.store(COOKIE_DELETED, Ordering::Relaxed);
    // SAFETY: same contract.
    unsafe { destroy_members(table) }
}

/// The base object destructor, which is the same.
///
/// # Safety
/// As for [`table_d1`].
#[export_name = "_ZN5realm5TableD2Ev"]
pub unsafe extern "C-unwind" fn table_d2(t: *mut Table) {
    // SAFETY: same contract.
    unsafe { table_d1(t) }
}

/// The destructors of the members that have something to do.
///
/// # Safety
/// The table is not used again.
unsafe fn destroy_members(table: &Table) {
    table.leaf_ndx2spec_ndx.free();
    table.spec_ndx2leaf_ndx.free();
    table.leaf_ndx2colkey.free();
    for index in table.index_accessors.iter() {
        // SAFETY: the table owns the index.
        unsafe { Index::delete(index) }
    }
    table.index_accessors.free();
    let tombstones = table.tombstones.get();
    // SAFETY: the table owns both trees.
    unsafe {
        if !tombstones.is_null() {
            ClusterTree::delete(tombstones);
        }
        ClusterTree::destroy((&raw const table.clusters).cast_mut());
    }
}

/// `Table::Table(Allocator&)`: a table that is in no group, with its own empty top array.
///
/// # Safety
/// `t` must be writable for a table, which must stay in place. `alloc` must outlive it.
#[export_name = "_ZN5realm5TableC1ERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn table_alloc_c1(t: *mut Table, alloc: *mut u8) {
    struct DestroyMembers<'a>(&'a Table);
    impl Drop for DestroyMembers<'_> {
        fn drop(&mut self) {
            // SAFETY: the construction of the table failed.
            unsafe { destroy_members(self.0) }
        }
    }
    // SAFETY: same contract. The table is then constructed, and gets a new top array.
    unsafe {
        table_c1(t, (&raw const G_DUMMY_REPLICATION).cast(), alloc);
        let table = &*t;
        table.cookie.store(0, Ordering::Relaxed);
        let guard = DestroyMembers(table);
        let top_ref = misc::create_empty_table(table.allocator(), TABLEKEY_NULL); // Throws
        columns::init(table, top_ref, null_mut(), 0, 1, 0); // Throws
        core::mem::forget(guard);
    }
}

/// The base object constructor, which is the same.
///
/// # Safety
/// As for [`table_alloc_c1`].
#[export_name = "_ZN5realm5TableC2ERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn table_alloc_c2(t: *mut Table, alloc: *mut u8) {
    // SAFETY: same contract.
    unsafe { table_alloc_c1(t, alloc) }
}

/// `REALM_UNREACHABLE()` in table.cpp.
#[cold]
pub(crate) fn unreachable_code(line: i64) -> ! {
    columns::terminate(c"Unreachable code", line)
}

pub(crate) use columns::{TYPE_EMBEDDED, TYPE_TOP_LEVEL, TYPE_TOP_LEVEL_ASYMMETRIC};
