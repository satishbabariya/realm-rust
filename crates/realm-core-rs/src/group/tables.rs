//! The tables of a group: finding, adding, removing and renaming them.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::offset_of;

use super::Group;
use crate::abi::array::destroy_deep_ref;
use crate::abi::layout as L;
use crate::array_string_short::ArrayStringShort;
use crate::cluster_tree::ClusterTree;
use crate::error_codes::code;
use crate::libstdcxx::LocalVec;
use crate::obj::Obj;
use crate::rb_tree::RbTree;
use crate::table::columns::{do_insert_root_column, generate_col_key, remove_columns};
use crate::table::misc::{
    create_empty_table, detach as table_detach, do_set_table_type, is_cross_table_link_target,
};
use crate::table::objects::{do_set_primary_key_column, get_name, validate_primary_column};
use crate::table::{Table, ATTR_NULLABLE, COOKIE_REMOVED, TABLEKEY_NULL};
use crate::throw::{throw, throw_format, Class};
use crate::to_string::string_printable;
use crate::types::{ObjLink, StringData, TableRef};

/// `throw NoSuchTable()`
#[cold]
pub(crate) fn throw_no_such_table() -> ! {
    throw(Class::NoSuchTable, code::NoSuchTable, b"No such table exists")
}

/// `throw TableNameInUse()`
#[cold]
fn throw_table_name_in_use() -> ! {
    throw(Class::TableNameInUse, code::TableNameInUse, b"The specified table name is already in use")
}

/// `key2ndx(key)`: the index of the table in the arrays of the group. The rest of the key is a tag, which is
/// different for each table that had this index.
fn key_ndx(key: u32) -> usize {
    (key & 0xffff) as usize
}

// ---------------------------------------------------------------------------
// Finding tables
// ---------------------------------------------------------------------------

impl Group {
    /// The ref of the table at an index, or `None` if the slot is free.
    pub(super) fn table_node(&self, ndx: usize) -> Option<usize> {
        // A free slot has the tag for the next key that uses it, as a tagged integer.
        self.tables.try_get(ndx).filter(|value| value & 1 == 0 && *value != 0).map(|value| value as usize)
    }

    /// Runs `f`, which must not use the names in another way.
    fn with_names<R>(&self, f: impl FnOnce(&mut ArrayStringShort) -> R) -> R {
        // SAFETY: the array is constructed, and used in no other way until `f` returns. A change also
        // changes its parent, which is another array.
        f(unsafe { &mut *self.table_names.get() }) // Throws
    }

    /// `find_table_index(name)`: the index of the table with this name.
    fn find_table_ndx(&self, name: StringData) -> Option<usize> {
        // A group for an empty file is attached, but has no arrays.
        if self.table_names().is_attached() { self.with_names(|names| names.find_first(name)) } else { None }
    }

    /// `check_table_name_uniqueness(name)`
    fn check_table_name_uniqueness(&self, name: StringData) {
        if self.find_table_ndx(name).is_some() {
            throw_table_name_in_use();
        }
    }

    /// `key2ndx_checked(TableKey)`. Throws if there is no such table.
    pub(crate) fn table_ndx(&self, key: u32) -> usize {
        let ndx = key_ndx(key);
        if self.accessors.get(ndx).is_some_and(|table| table.key() == key) {
            return ndx;
        }
        // An accessor can have the key of an earlier table, after another version was attached.
        if self.tables.is_attached() && self.stored_key_at(ndx) == Some(key) { ndx } else { throw_no_such_table() }
    }

    /// `size()`: the number of tables.
    pub(crate) fn table_count(&self) -> usize {
        self.num_tables.get() as usize
    }

    /// `set_size()`: counts the tables.
    pub(super) fn count_tables(&self) {
        let is_attached = self.is_attached() && self.table_names().is_attached();
        let len = if is_attached { self.tables.len() } else { 0 };
        self.num_tables.set((0..len).filter(|ndx| self.table_node(*ndx).is_some()).count() as i32);
    }

    /// `get_table_unchecked(TableKey)`. Throws if there is no such table.
    pub(crate) fn table(&self, key: u32) -> &Table {
        self.table_at(self.table_ndx(key)) // Throws
    }

    /// `*get_table(TableKey)`. Throws if the group is not attached or there is no such table.
    pub(crate) fn attached_table(&self, key: u32) -> &Table {
        self.check_attached(); // Throws
        self.table(key) // Throws
    }

    /// `get_table(TableKey)`. Throws as [`attached_table`](Self::attached_table).
    pub(crate) fn table_ref(&self, key: u32) -> TableRef {
        self.attached_table(key).new_ref() // Throws
    }

    /// `do_get_table(StringData)`
    pub(crate) fn find_table(&self, name: StringData) -> Option<&Table> {
        self.find_table_ndx(name).map(|ndx| self.table_at(ndx)) // Throws
    }

    /// `get_table(StringData)`: null if there is no such table. Throws if the group is not attached.
    pub(crate) fn table_ref_by_name(&self, name: StringData) -> TableRef {
        self.check_attached(); // Throws
        self.find_table(name).map_or(TableRef::NULL, Table::new_ref) // Throws
    }

    /// `get_table_name(TableKey)`, which can be read until the group changes. Throws if there is no such
    /// table.
    pub(crate) fn table_name(&self, key: u32) -> StringData {
        let ndx = self.table_ndx(key); // Throws
        self.with_names(|names| names.get(ndx).map_or(StringData::NULL, StringData::of))
    }

    /// `get_table_keys()`. No tables must be added or removed while it is used.
    pub(crate) fn iter_table_keys(&self) -> impl Iterator<Item = u32> + '_ {
        let mut iterator = TableKeyIterator::new(self);
        (0..self.table_count()).map(move |_| {
            let key = iterator.key();
            iterator.advance();
            key
        })
    }

    /// Calls `f` with the key of each table. `f` must not add or remove tables.
    pub(crate) fn for_each_table_key(&self, f: impl FnMut(u32)) {
        self.iter_table_keys().for_each(f) // Throws
    }

    /// The keys of the tables that `filter` accepts by their names.
    pub(crate) fn table_keys(&self, filter: impl Fn(StringData) -> bool) -> LocalVec<u32> {
        let mut keys = LocalVec::new();
        self.for_each_table_key(|key| {
            if filter(self.table_name(key)) {
                keys.push(key); // Throws
            }
        });
        keys
    }

    /// `m_tables_to_clear.insert(key)`
    pub(crate) fn add_table_to_clear(&self, key: u32) {
        // SAFETY: the set is constructed, and stays in place.
        unsafe {
            RbTree::emplace(self.tables_to_clear.get(), |other| other.cmp(&key), |place| place.write(key)); // Throws
        }
    }

    /// Calls `f` with the keys in `m_tables_to_clear`, and then clears that. `f` must not add keys.
    pub(crate) fn drain_tables_to_clear(&self, mut f: impl FnMut(u32)) {
        // SAFETY: the set is constructed, and `f` does not change it.
        unsafe {
            (*self.tables_to_clear.get()).iter().for_each(|key| f(*key)); // Throws
            RbTree::clear(self.tables_to_clear.get(), |_| ());
        }
    }
}

// ---------------------------------------------------------------------------
// Keys in order
// ---------------------------------------------------------------------------

/// `TableKeyIterator`. C++ also has a `TableKeys`, which is only one of these.
#[repr(C)]
pub struct TableKeyIterator<'a> {
    group: &'a Group,
    pos: usize,
    index_in_group: usize,
    /// The key of the table at `index_in_group`, or null if it was not looked up.
    key: u32,
}
const _: () = {
    assert!(size_of::<TableKeyIterator>() == L::TableKeyIterator_SIZE);
    assert!(offset_of!(TableKeyIterator, group) == L::TableKeyIterator_m_group);
    assert!(offset_of!(TableKeyIterator, pos) == L::TableKeyIterator_m_pos);
    assert!(offset_of!(TableKeyIterator, index_in_group) == L::TableKeyIterator_m_index_in_group);
    assert!(offset_of!(TableKeyIterator, key) == L::TableKeyIterator_m_table_key);
    assert!(TABLEKEY_NULL == L::TableKey_null_value);
};

impl<'a> TableKeyIterator<'a> {
    fn new(group: &'a Group) -> Self {
        TableKeyIterator { group, pos: 0, index_in_group: 0, key: TABLEKEY_NULL }
    }

    /// `load_key()`: goes on to the next index that has a table, and gets its key.
    fn load_key(&mut self) {
        while self.index_in_group < self.group.table_names().len() {
            if let Some(key) = self.group.key_at(self.index_in_group) {
                self.key = key;
                return;
            }
            self.index_in_group += 1;
        }
        self.key = TABLEKEY_NULL;
    }

    /// `operator++`
    fn advance(&mut self) {
        self.pos += 1;
        self.index_in_group += 1;
        self.load_key();
    }

    /// `operator*`
    fn key(&mut self) -> u32 {
        if self.key == TABLEKEY_NULL {
            self.load_key();
        }
        self.key
    }

}

// ---------------------------------------------------------------------------
// Adding, removing and renaming tables
// ---------------------------------------------------------------------------

impl Group {
    fn check_writable(&self) {
        if !self.is_writable() {
            throw(Class::LogicError, code::ReadOnlyDB, b"Database not writable");
        }
    }

    /// `add_table(name, type)`. Throws if there is a table with this name.
    pub(crate) fn add_table(&self, name: StringData, table_type: u8) -> &Table {
        self.check_attached(); // Throws
        self.check_table_name_uniqueness(name); // Throws
        self.do_add_table(name, table_type, true) // Throws
    }

    /// `get_or_add_table(name, type)`. Throws if the group is not attached.
    pub(crate) fn get_or_add_table(&self, name: StringData, table_type: u8) -> &Table {
        self.check_attached(); // Throws
        self.find_table(name).unwrap_or_else(|| self.do_add_table(name, table_type, true)) // Throws
    }

    /// `add_table_with_primary_key(name, pk_type, pk_name, nullable, type)`. Throws as
    /// [`add_table`](Self::add_table).
    pub(crate) fn add_table_with_primary_key(
        &self,
        name: StringData,
        pk_type: i32,
        pk_name: StringData,
        nullable: bool,
        table_type: u8,
    ) -> &Table {
        self.check_attached(); // Throws
        self.check_table_name_uniqueness(name); // Throws
        let table = self.do_add_table(name, table_type, false); // Throws
        let pk_col = generate_col_key(table, pk_type, if nullable { ATTR_NULLABLE } else { 0 });
        do_insert_root_column(table, pk_col, pk_type, pk_name, 0); // Throws
        do_set_primary_key_column(table, pk_col); // Throws
        if let Some(repl) = self.repl() {
            repl.add_class_with_primary_key(table.key(), name, pk_type, pk_name, nullable, table_type); // Throws
        }
        table
    }

    /// `do_add_table(name, type, do_repl)`. The caller checked that there is no table with this name.
    fn do_add_table(&self, name: StringData, table_type: u8, do_repl: bool) -> &Table {
        self.check_writable(); // Throws

        // The first free slot, or a new one. A free slot has the tag for the key.
        let len = self.tables.len();
        let free = (0..len).find_map(|ndx| Some((ndx, self.tables.get_tagged(ndx)?)));
        let (ndx, tag) = free.unwrap_or((len, 0));
        let key = (tag as u32) << 16 | ndx as u32;
        if name.size > L::Group_max_table_name_length {
            throw_format(
                Class::InvalidArgument,
                code::InvalidName,
                c"Name too long: %1",
                &[string_printable(name)],
            );
        }

        // SAFETY: the allocator is that of the group.
        let table_ref = unsafe { create_empty_table(self.slab_alloc().as_ptr(), key) } as i64; // Throws
        if ndx == len {
            self.tables.push(table_ref); // Throws
            self.with_names(|names| names.insert(names.len(), name)); // Throws
            self.accessors.push_empty(); // Throws
        } else {
            self.tables.set(ndx, table_ref); // Throws
            self.with_names(|names| names.set(ndx, name)); // Throws
        }
        if do_repl {
            if let Some(repl) = self.repl() {
                repl.add_class(key, name, table_type); // Throws
            }
        }
        self.num_tables.set(self.num_tables.get() + 1);

        let table = self.create_table_accessor(ndx); // Throws
        do_set_table_type(table, table_type.into()); // Throws
        table
    }

    /// `remove_table(key)`. Throws as [`remove_table_by_name`](Self::remove_table_by_name).
    pub(crate) fn remove_table(&self, key: u32) {
        self.check_attached(); // Throws
        self.remove_table_at(self.table_ndx(key), key); // Throws
    }

    /// `remove_table(ndx, key)`
    fn remove_table_at(&self, ndx: usize, key: u32) {
        self.check_writable(); // Throws
        let table = self.attached_table(key); // Throws
        if is_cross_table_link_target(table) {
            throw_format(
                Class::CrossTableLinkTarget,
                code::CrossTableLinkTarget,
                c"Cannot remove %1 that is target of outside links",
                &[string_printable(get_name(table))],
            );
        }
        // The columns are not removed one by one in the log. This also removes the backlink columns in the
        // tables that this one links to.
        table.without_replication(|| remove_columns(table)); // Throws

        if let Some(repl) = self.repl() {
            repl.erase_class(key, get_name(table), self.tables.len()); // Throws
        }

        let table_ref = self.tables.get(ndx) as usize;
        // The next table with this index gets another key.
        let tag = (1 + (key >> 16)) & 0x7fff;
        self.tables.set_tagged(ndx, tag.into()); // Throws
        self.with_names(|names| names.set(ndx, StringData::NULL)); // Throws
        self.accessors.set(ndx, None);
        self.num_tables.set(self.num_tables.get() - 1);

        table_detach(table, COOKIE_REMOVED);
        // SAFETY: nothing has the ref of the table any more.
        unsafe { destroy_deep_ref(table_ref, self.slab_alloc().as_ptr()) };
        Self::recycle(table); // Throws
    }

}

// ---------------------------------------------------------------------------
// Objects by link
// ---------------------------------------------------------------------------

/// The tree that has an object with this key, if it exists: that of the tombstones for an unresolved key.
fn tree_for(table: &Table, link: ObjLink) -> Option<&ClusterTree> {
    if link.is_unresolved() { table.tombstones() } else { Some(&table.clusters) }
}

impl Group {
    /// `get_object(ObjLink)`. Throws if there is no such table or object.
    pub(crate) fn object(&self, link: ObjLink) -> Obj {
        let table = self.attached_table(link.table); // Throws
        tree_for(table, link).expect("a table with an unresolved object has a tree for it").get(link.key) // Throws
    }

    /// `validate(ObjLink)`. Throws if nothing can link to the object. A link to no table is valid.
    pub(crate) fn validate(&self, link: ObjLink) {
        if link.table == TABLEKEY_NULL {
            return;
        }
        let table = self.attached_table(link.table); // Throws
        if !tree_for(table, link).is_some_and(|tree| tree.contains(link.key)) {
            throw(Class::InvalidArgument, code::KeyNotFound, b"Target object not found");
        }
        if table.is_embedded() {
            throw(Class::IllegalOperation, code::IllegalOperation, b"Cannot link to embedded object");
        }
        if table.is_asymmetric() {
            throw(Class::IllegalOperation, code::IllegalOperation, b"Cannot link to ephemeral object");
        }
    }
}

// ---------------------------------------------------------------------------
// All tables
// ---------------------------------------------------------------------------

impl Group {
    /// `validate_primary_columns()`
    pub(crate) fn validate_primary_columns(&self) {
        self.for_each_table_key(|key| validate_primary_column(self.attached_table(key))) // Throws
    }

}

// ---------------------------------------------------------------------------
// C++ names
// ---------------------------------------------------------------------------

/// `size_t Group::size() const noexcept`
#[export_name = "_ZNK5realm5Group4sizeEv"]
pub extern "C" fn group_size(this: &Group) -> usize {
    this.table_count()
}
