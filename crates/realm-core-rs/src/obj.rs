//! `Obj` (obj.cpp): object accessors.
//!
//! `const` member functions refresh the accessor, so all fields but the key are cells.
//!
//! Leaf accessors are built on the Rust stack exactly as the oracle builds them (cluster/leaf.rs),
//! and the calls that the oracle makes out of line are made in its order.
//!
//! The submodules have the getters (get.rs), the C++ names (exports.rs), the setters (set.rs), the
//! backlinks (backlinks.rs), the collections (collections.rs), the paths (path.rs) and the
//! comparison of values (compare.rs). The vtables of the local classes are in rtti.rs.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use core::mem::offset_of;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::abi::array::MemRef;
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::cluster::leaf::{Kind, LeafBuf};
use crate::cluster_tree::handle::ClusterTree;
use crate::cxx::PendingException;
use crate::db::{p_bytes, LocalString, Printable};
use crate::error_codes::code;
use crate::group::handle::Group;
use crate::libstdcxx::StdVec;
use crate::table::Table;
use crate::throw::{throw, throw_format, Class};
use crate::types::{data_type, BinaryData, CascadeLink, Mixed, ObjectKeys, StringData, Timestamp};
pub(crate) use crate::cluster_tree::{
    tree_erase as cluster_tree_erase, tree_is_valid as cluster_tree_is_valid,
};
pub(crate) use crate::geospatial::table_get_column_key;
pub(crate) use crate::query::inline::table_check_column;
pub(crate) use crate::spec::get_key as spec_get_key;
pub(crate) use crate::table::columns::{
    find_backlink_column as table_find_backlink_column,
    find_or_add_backlink_column as table_find_or_add_backlink_column,
    get_opposite_column as table_get_opposite_column, get_parent_group as table_get_parent_group,
    remove_recursive as table_remove_recursive,
};
pub(crate) use crate::table::index::get_search_index as table_get_search_index;
pub(crate) use crate::table::objects::{
    create_linked_object as table_create_linked_object, create_object as table_create_object,
    get_primary_key as table_get_primary_key,
    get_primary_key_column as table_get_primary_key_column,
};
use crate::table::objects::{
    invalidate_object as table_invalidate_object, remove_object as table_remove_object,
};
pub(crate) use crate::table_ref::{const_table_ref_bool as tref_bool, table_ref_arrow as tref_arrow};
pub use crate::types::{ObjLink, OptBool, OptF32, OptF64, OptI64, TableRef};
pub use crate::types::TableRef as TRef;
pub(crate) use crate::cluster_tree::tree_get_table_ref as cluster_tree_get_table_ref;
pub(crate) use crate::transaction::group_get_table_const_export as group_get_table;
pub(crate) use crate::group::{get_object as group_get_object, validate as group_validate};
pub(crate) use crate::table::columns::{
    get_collection_type as table_get_collection_type,
    get_opposite_table as table_get_opposite_table,
};
use crate::table::columns::get_opposite_link_table as table_friend_get_opposite_link_table;
pub(crate) use crate::table::objects::{
    get_class_name as table_get_class_name,
};

pub(crate) mod backlinks;
pub(crate) mod collections;
pub(crate) mod compare;
mod exports;
mod get;
pub(crate) mod path;
mod raw;
pub(crate) mod rtti;
pub(crate) mod set;

pub(crate) use exports::*;
pub(crate) use raw::*;

/// `class Obj`: an object of a table.
///
/// Whoever makes one promises that its table ref is null, or of a table accessor that the group
/// still holds, even if the accessor is detached. The memory and the row are those of the object as
/// long as the storage version is that of the table. The methods throw if the ref is stale.
#[repr(C)]
#[derive(Clone)]
pub struct Obj {
    pub(crate) table: Cell<TableRef>,
    pub(crate) key: i64,
    /// The cluster that has the object, and the row in it.
    mem: Cell<MemRef>,
    row: Cell<usize>,
    storage_version: Cell<u64>,
    /// It changes when the object is at another place.
    pub(crate) version_counter: Cell<u32>,
    valid: Cell<bool>,
}
const _: () = {
    assert!(size_of::<Obj>() == L::Obj_SIZE);
    assert!(offset_of!(Obj, table) == L::Obj_m_table && offset_of!(Obj, key) == L::Obj_m_key);
    assert!(offset_of!(Obj, mem) == L::Obj_m_mem && offset_of!(Obj, row) == L::Obj_m_row_ndx);
    assert!(offset_of!(Obj, storage_version) == L::Obj_m_storage_version);
    assert!(offset_of!(Obj, version_counter) == L::Obj_m_version_counter);
    assert!(offset_of!(Obj, valid) == L::Obj_m_valid);
};

/// `UpdateStatus`
#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdateStatus {
    /// The object does not exist any more.
    Detached = 0,
    /// It was at another place.
    Updated = 1,
    NoChange = 2,
}

impl Obj {
    /// `Obj()`: an object of no table.
    pub(crate) const fn null() -> Obj {
        Obj {
            table: Cell::new(TableRef::NULL),
            key: NULL_KEY,
            mem: Cell::new(MemRef { addr: core::ptr::null_mut(), r#ref: 0 }),
            row: Cell::new(usize::MAX),
            storage_version: Cell::new(u64::MAX),
            version_counter: Cell::new(0),
            valid: Cell::new(false),
        }
    }

    /// `Obj(table, mem, key, row)`. Throws if the ref is stale.
    ///
    /// # Safety
    /// `table` must be as this type says. `mem` must be the cluster of the table that has the object
    /// in `row`, or the object must not be read.
    pub(crate) unsafe fn new(table: TableRef, mem: MemRef, key: i64, row: usize) -> Obj {
        let obj = Obj {
            table: Cell::new(table),
            key,
            mem: Cell::new(mem),
            row: Cell::new(row),
            storage_version: Cell::new(u64::MAX),
            version_counter: Cell::new(0),
            valid: Cell::new(true),
        };
        obj.storage_version.set(obj.table().storage_version()); // Throws
        obj
    }

    /// `explicit operator bool()`: whether there is a table.
    pub(crate) fn truthy(&self) -> bool {
        !self.table.get().table.is_null()
    }

    /// `m_table`
    pub(crate) fn table_ref(&self) -> TableRef {
        self.table.get()
    }

    /// Whether the table ref is not stale.
    fn has_table(&self) -> bool {
        // SAFETY: the ref is as this type says.
        unsafe { tref_bool(&self.table.get()) }
    }

    /// `*m_table`. Throws if the ref is null or stale.
    pub(crate) fn table(&self) -> &Table {
        // SAFETY: the group keeps the accessor for as long as this can be used.
        unsafe { Table::from_ref(&self.table.get()) } // Throws
    }

    /// `m_table.unchecked_ptr()`: the table, even if it is detached.
    fn unchecked_table(&self) -> &Table {
        assert!(self.truthy());
        // SAFETY: as in `table`.
        unsafe { Table::from_ptr(self.table.get().table) }
    }

    /// `get_tree_top()`: the tree that has the object.
    fn tree(&self) -> &ClusterTree {
        self.tree_if_any().expect("a table with a tombstone has a tree for them")
    }

    /// As `tree`, but `None` for a tombstone of a table that has no tree for them.
    fn tree_if_any(&self) -> Option<&ClusterTree> {
        let table = self.unchecked_table();
        if key_unresolved(self.key) { table.tombstones() } else { Some(&table.clusters) }
    }

    /// `update()`: finds the object again. Returns whether it was at another place, and throws if
    /// it does not exist any more.
    fn update(&self) -> bool {
        let found = self.tree().get(self.key); // Throws
        let moved = self.move_to(found.mem.get(), found.row.get());
        self.storage_version.set(found.storage_version.get());
        self.table.set(found.table.get());
        moved
    }

    /// Changes the place of the object. Returns whether it is another one.
    fn move_to(&self, mem: MemRef, row: usize) -> bool {
        let moved = self.mem.get().addr != mem.addr || self.row.get() != row;
        if moved {
            self.mem.set(mem);
            self.row.set(row);
            self.version_counter.set(self.version_counter.get().wrapping_add(1));
        }
        moved
    }

    /// `_update_if_needed()`
    fn refresh(&self) -> bool {
        self.unchecked_table().storage_version() != self.storage_version.get() && self.update() // Throws
    }

    /// `update_if_needed()`: as `update`, but it does not throw.
    pub(crate) fn try_refresh(&self) -> UpdateStatus {
        if !self.has_table() {
            return UpdateStatus::Detached;
        }
        let current = self.unchecked_table().storage_version();
        if current != self.storage_version.get() {
            let Some(state) = self.tree().state(self.key) else { return UpdateStatus::Detached };
            self.storage_version.set(current);
            if self.move_to(state.mem(), state.index) {
                return UpdateStatus::Updated;
            }
        }
        UpdateStatus::NoChange
    }

    /// `checked_update_if_needed()`. Throws if the object does not exist any more.
    fn checked_refresh(&self) {
        if self.try_refresh() == UpdateStatus::Detached {
            self.table(); // Throws
            self.tree().get(self.key); // Throws
        }
    }

    /// `is_valid()`
    pub(crate) fn is_valid(&self) -> bool {
        if self.valid.get() {
            self.valid.set(
                self.has_table()
                    && (self.unchecked_table().storage_version() == self.storage_version.get()
                        || self.tree_if_any().is_some_and(|tree| tree.contains(self.key))),
            );
        }
        self.valid.get()
    }

    /// `ensure_writeable()`: copies the cluster of the object if it is in the file. Returns whether
    /// it was.
    fn ensure_writeable(&self) -> bool {
        let table = self.table(); // Throws
        if !table.is_read_only_ref(self.mem.get().r#ref) {
            return false;
        }
        self.mem.set(self.tree().ensure_writeable(self.key)); // Throws
        self.storage_version.set(table.storage_version());
        true
    }

    /// `remove()`
    pub(crate) fn remove(&mut self) {
        table_remove_object(self.table(), self.key); // Throws
    }

    /// `invalidate()`: makes the object a tombstone if there are links to it, and else removes it.
    fn invalidate(&mut self) {
        self.key = table_invalidate_object(self.table(), self.key); // Throws
    }

    /// `set_any(ColKey, Mixed, bool)`
    pub(crate) fn set_value(&mut self, col: i64, value: Mixed, is_default: bool) {
        // SAFETY: this is an object of its table, which it checks.
        unsafe { set::set_any(self, col, value, is_default.into()) }; // Throws
    }

    /// `create_and_set_linked_object(ColKey)`
    pub(crate) fn create_and_set_linked(&mut self, col: i64) -> Obj {
        let mut created = Obj::null();
        // SAFETY: as in `set_value`.
        unsafe { set::create_and_set_linked_object(&mut created, self, col, 0) }; // Throws
        created
    }

    /// `has_backlinks(false)`
    pub(crate) fn has_backlinks(&self) -> bool {
        // SAFETY: as in `set_value`.
        unsafe { backlinks::has_backlinks(self, 0) } // Throws
    }

    /// `assign_pk_and_backlinks(Obj&)`: takes the primary key and the backlinks of `other`.
    pub(crate) fn assign_pk_and_backlinks(&mut self, other: &mut Obj) {
        // SAFETY: as in `set_value`.
        unsafe { backlinks::assign_pk_and_backlinks(self, other) } // Throws
    }

    /// `get_link()`
    pub(crate) fn link(&self) -> ObjLink {
        ObjLink::new(self.key, self.table().key()) // Throws
    }

    /// `get_primary_key()`: the key of the object if the table has no column for it.
    pub(crate) fn primary_key(&self) -> Mixed {
        match self.table().primary_key_col() {
            COL_NULL => mixed_key(self.key),
            col => self.value(col), // Throws
        }
    }

    /// `get_target_table(ColKey)`: the table that the links in a column go to.
    pub(crate) fn target_table(&self, col: i64) -> TableRef {
        if self.has_table() {
            table_friend_get_opposite_link_table(self.unchecked_table(), col) // Throws
        } else {
            TableRef::NULL
        }
    }

    /// `get_target_table(ObjLink)`
    fn target_table_of(&self, link: ObjLink) -> TableRef {
        if self.has_table() {
            self.group_table(link.table) // Throws
        } else {
            TableRef::NULL
        }
    }

    /// A table of the same group.
    fn group_table(&self, key: u32) -> TableRef {
        self.table().parent_group().expect("the table is in a group").table_ref(key) // Throws
    }

    /// `_get_linked_object(ColKey, Mixed)`: an object without a table for a null link. Throws if
    /// there is no such object.
    pub(crate) fn linked_by(&self, col: i64, link: &Mixed) -> Obj {
        if link.is_null() {
            return Obj::null();
        }
        // For a value that is not a link, this throws because its column has no target.
        let target = if link.is_type(data_type::TYPED_LINK) {
            self.group_table(link.link().table) // Throws
        } else {
            self.target_table(col) // Throws
        };
        // SAFETY: the table is one of the group.
        unsafe { Table::from_ref(&target) }.clusters.get(link.int_val()) // Throws
    }

    /// `get_linked_object(ColKey)`: an object without a table if there is no link.
    pub(crate) fn linked(&self, col: i64) -> Obj {
        self.linked_by(col, &self.value(col)) // Throws
    }

    /// `get_parent_object()`: the object that an embedded object is in, or one without a table.
    pub(crate) fn parent_object(&self) -> Obj {
        self.checked_refresh(); // Throws
        let table = self.table(); // Throws
        if !table.is_embedded() {
            throw(Class::LogicError, code::TopLevelObject, b"Object is not embedded");
        }
        for col in table.backlink_columns_by_leaf() {
            // SAFETY: this is an object of the table, which has the column. The origin table is one
            // of the group.
            unsafe {
                if backlinks::get_backlink_cnt(self, col) == 1 {
                    let key = backlinks::get_backlink(self, col, 0); // Throws
                    let origin = table_get_opposite_table(table, col); // Throws
                    return Table::from_ref(&origin).clusters.get(key); // Throws
                }
            }
        }
        Obj::null()
    }

    /// The key that a value in a column of `Mixed` has. It is 0 if the value has none.
    ///
    /// # Safety
    /// The table must have a column with this index that has values of any type.
    unsafe fn collection_key(&self, idx: u32) -> i64 {
        self.refresh(); // Throws
        // SAFETY: same contract. The accessor is up to date now.
        unsafe {
            self.with_leaf(Kind::Mixed, idx, |leaf, row| crate::array_mixed::get_key(leaf.as_ptr(), row)) // Throws
        }
    }

    /// `build_index(ColKey)`: a [`stable_index`] for the collection in a column.
    ///
    /// # Safety
    /// The column must be one of the table, with collections or with values of any type.
    unsafe fn build_index(&self, col: i64) -> u64 {
        if col_has(col, ATTR_COLLECTION) {
            return stable_index(col, 0);
        }
        // SAFETY: same contract.
        stable_index(col, unsafe { self.collection_key(col_idx(col)) }) // Throws
    }

    /// `check_index(StableIndex)`: whether the collection of the index still exists.
    ///
    /// # Safety
    /// The index must be from [`build_index`](Self::build_index), for an object of this table.
    unsafe fn check_index(&self, index: u64) -> bool {
        // SAFETY: same contract.
        si_is_collection(index) || unsafe { self.collection_key(si_index(index)) } == si_salt(index) // Throws
    }

    /// `throw NotNullable(class_name, column_name)`
    #[cold]
    pub(crate) fn throw_not_nullable(&self, col: i64) -> ! {
        use crate::exceptions::NotNullable;
        // SAFETY: the storage has the size of the exception. The names can be read. The type info and
        // the destructor are those of the class.
        unsafe {
            let exception = PendingException::new(L::Exception_SIZE); // Throws
            let table = self.table(); // Throws
            let property = table.column_name(col);
            not_nullable_c1(exception.ptr(), &table_get_class_name(table), &property); // Throws
            exception.throw(NotNullable::TI.as_ptr().cast(), NotNullable::d1)
        }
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
pub(crate) const MT_BINARY: u32 = 5;
pub(crate) const MT_FLOAT: u32 = 10;
pub(crate) const MT_DOUBLE: u32 = 11;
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

/// `Mixed()`
pub(crate) const fn mixed_null() -> Mixed {
    Mixed::NULL
}
pub(crate) fn mixed_int(v: i64) -> Mixed {
    Mixed::from_int(v)
}
/// `Mixed(ObjKey)`: null for a null key.
pub(crate) fn mixed_key(k: i64) -> Mixed {
    if k == NULL_KEY { Mixed::NULL } else { Mixed::new(data_type::LINK, [k as u64, 0]) }
}
/// `Mixed(ObjLink)`: null for a null link.
pub(crate) fn mixed_link(l: ObjLink) -> Mixed {
    Mixed::from_link(l)
}
/// `Mixed(ref, CollectionType)`
pub(crate) fn mixed_ref(r: usize, t: i32) -> Mixed {
    Mixed::new(t, [r as u64, 0])
}
/// `Mixed(StringData)`: null for a null string.
pub(crate) fn mixed_string(s: StringData) -> Mixed {
    s.into()
}
/// `Mixed(Timestamp)`: null for a null timestamp.
pub(crate) fn mixed_timestamp(t: Timestamp) -> Mixed {
    if t.is_null {
        return Mixed::NULL;
    }
    Mixed::new(data_type::TIMESTAMP, [t.seconds as u64, (t.nanoseconds as u32).into()])
}
/// `Mixed(Decimal128)`: null for the null decimal.
pub(crate) fn mixed_decimal(d: Decimal128) -> Mixed {
    if d.is_null() { Mixed::NULL } else { Mixed::new(data_type::DECIMAL, d.w) }
}
#[inline]
pub(crate) fn m_is(m: &Mixed, mt: u32) -> bool {
    m.m_type == mt
}
pub(crate) fn m_link(m: &Mixed) -> ObjLink {
    m.link()
}

/// The bits of a null in a column of floats.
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

/// `StableIndex` (8 bytes): is_column, is_collection, i16 col_index, i32 salt.
#[inline]
pub(crate) fn stable_index(col: i64, salt: i64) -> u64 {
    let is_coll = col_has(col, ATTR_COLLECTION) as u64;
    1 | (is_coll << 8) | (((col_idx(col) as u16) as u64) << 16) | ((salt as u32 as u64) << 32)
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

/// `ClusterNode::State` (32 bytes).
#[repr(C)]
pub(crate) struct State {
    pub(crate) split_key: i64,
    pub(crate) mem_addr: *mut u8,
    pub(crate) mem_ref: usize,
    pub(crate) index: usize,
}
const _: () = assert!(size_of::<State>() == L::ClusterNodeState_SIZE);
const _: () = assert!(L::ClusterNodeState_mem == 8 && L::ClusterNodeState_index == 24);
impl State {
    pub(crate) fn new() -> State {
        State { split_key: 0, mem_addr: core::ptr::null_mut(), mem_ref: 0, index: usize::MAX }
    }
    pub(crate) fn mem(&self) -> MemRef {
        MemRef { addr: self.mem_addr, r#ref: self.mem_ref }
    }
}

/// `CascadeState`: the objects to remove and the links to nullify in a cascade.
#[repr(C)]
pub struct CascadeState {
    pub(crate) mode: i32,
    pub(crate) to_be_deleted: StdVec<ObjectKeys>,
    pub(crate) to_be_nullified: StdVec<CascadeLink>,
    /// Null, or a live `Group`.
    pub(crate) group: *mut u8,
}
const _: () = {
    assert!(size_of::<CascadeState>() == L::CascadeState_SIZE);
    assert!(offset_of!(CascadeState, mode) == L::CascadeState_m_mode);
    assert!(offset_of!(CascadeState, to_be_deleted) == L::CascadeState_m_to_be_deleted);
    assert!(offset_of!(CascadeState, to_be_nullified) == L::CascadeState_m_to_be_nullified);
    assert!(offset_of!(CascadeState, group) == L::CascadeState_m_group);
};
pub(crate) const MODE_ALL: i32 = L::CascadeState_Mode_All;
pub(crate) const MODE_STRONG: i32 = L::CascadeState_Mode_Strong;
/// `Mode::None`
pub(crate) const MODE_NONE: i32 = 2;
impl CascadeState {
    pub(crate) fn new(mode: i32) -> CascadeState {
        Self::with_group(mode, None)
    }
    pub(crate) fn with_group(mode: i32, group: Option<&Group>) -> CascadeState {
        CascadeState {
            mode,
            to_be_deleted: StdVec::EMPTY,
            to_be_nullified: StdVec::EMPTY,
            group: crate::group::handle::group_ptr(group),
        }
    }
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        (self as *mut CascadeState).cast()
    }
    /// `m_group`
    pub(crate) fn group(&self) -> Option<&Group> {
        // SAFETY: the group is live if there is one.
        unsafe { Group::from_ptr(self.group) }
    }
}
impl Drop for CascadeState {
    fn drop(&mut self) {
        self.to_be_nullified.free();
        self.to_be_deleted.free();
    }
}

// ---------------------------------------------------------------------------
// Exceptions
// ---------------------------------------------------------------------------

/// `throw E(code, msg)` for a class with this vtable, type info and destructor, whose base is
/// `InvalidArgument` or `LogicError`.
///
/// # Safety
/// The parts must be those of one class that adds no fields.
pub(crate) unsafe fn throw_logic_like(
    code: i32,
    msg: &[u8],
    vtable: *const u8,
    ti: *const u8,
    d1: unsafe extern "C" fn(*mut u8),
    is_invalid_argument: bool,
) -> ! {
    // SAFETY: same contract. The storage has the size of the class.
    unsafe {
        let pe = PendingException::new(L::Exception_SIZE); // Throws
        let base = if is_invalid_argument {
            crate::exceptions::invalid_argument_c1
        } else {
            crate::exceptions::logic_error_c1
        };
        base(pe.ptr(), code, msg.len(), msg.as_ptr()); // Throws
        pe.ptr().cast::<*const u8>().write(vtable.wrapping_add(16));
        pe.throw(ti, d1)
    }
}

/// `throw InvalidArgument(code, msg)`
#[cold]
pub(crate) fn throw_invalid_argument(code: i32, msg: &[u8]) -> ! {
    throw(Class::InvalidArgument, code, msg)
}
/// `throw InvalidArgument(code, util::format(fmt, args...))`
#[cold]
pub(crate) fn throw_invalid_argument_fmt(code: i32, fmt: &core::ffi::CStr, args: &[Printable]) -> ! {
    throw_format(Class::InvalidArgument, code, fmt, args)
}
/// `throw IllegalOperation(msg)`
#[cold]
pub(crate) fn throw_illegal_operation(msg: &[u8]) -> ! {
    throw(Class::IllegalOperation, code::IllegalOperation, msg)
}
/// `throw IllegalOperation(util::format(fmt, args...))`
#[cold]
pub(crate) fn throw_illegal_operation_fmt(fmt: &core::ffi::CStr, args: &[Printable]) -> ! {
    throw_format(Class::IllegalOperation, code::IllegalOperation, fmt, args)
}
/// `throw LogicError(code, msg)`
#[cold]
pub(crate) fn throw_logic_error(code: i32, msg: &[u8]) -> ! {
    throw(Class::LogicError, code, msg)
}
/// `throw StaleAccessor(msg)`
#[cold]
pub(crate) fn throw_stale_accessor(msg: &[u8]) -> ! {
    throw(Class::StaleAccessor, code::StaleAccessor, msg)
}

/// `REALM_UNREACHABLE()` in obj.cpp.
#[cold]
pub(crate) fn unreachable_code(line: i64) -> ! {
    const OBJ_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/obj.cpp\0");
    let mut empty = [0usize; 2];
    // SAFETY: both strings end with a zero.
    unsafe { crate::terminate::terminate(c"Unreachable code".as_ptr().cast(), OBJ_CPP.as_ptr(), line, &mut empty) }
}

/// `p_bytes` re-export for the submodules.
pub(crate) fn pb(s: &[u8]) -> Printable {
    p_bytes(s)
}
