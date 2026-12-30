//! `_impl::CopyReplication` (impl/copy_replication.cpp): the `Replication` that
//! `Transaction::copy_to(dest)` gives to `Transaction::replicate`. It has no transaction log. It does
//! each change that it is told about in the destination transaction:
//!
//! - A class or a column is added. If the destination has it already, it must have the same type.
//! - An object is created by its primary key.
//! - A link gets the key that the object has in the destination.
//! - An embedded object is created in its parent. Its properties come right after the link to it, so
//!   the state of the parent waits on a stack.
//!
//! The containers allocate as those of libstdc++, because the sequence of allocations can reach the
//! file: a map node before the table accessor that it is for, and a stack that doubles its size.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use core::mem::offset_of;
use core::ptr::null;

use crate::abi::layout as L;
use crate::abi::vtable::address_point;
use crate::collection::base::{CollectionBase, CollectionType};
use crate::cxx::operator_delete;
use crate::dictionary::Dictionary;
use crate::error_codes::code::TypeMismatch;
use crate::group::Group;
use crate::libstdcxx::{LocalVec, Movable, StdVec};
use crate::lst::lnk_lst::LnkLst;
use crate::obj::Obj;
use crate::rb_tree::RbTree;
use crate::replication::base::ReplicationBase;
use crate::shared_ptr::SharedPtr;
use crate::table::columns::{add_column, add_link_column, get_opposite_table};
use crate::table::index::{add_search_index, search_index_type};
use crate::table::objects::{
    create_object_with_primary_key as table_create_object_with_primary_key, get_name, get_object_with_primary_key,
    get_objkey_from_primary_key,
};
use crate::table::{
    col_attrs, col_type, Table, ATTR_DICTIONARY, ATTR_LIST, ATTR_NULLABLE, ATTR_SET, COLKEY_NULL,
};
use crate::throw::{throw_format, Class};
use crate::types::{data_type, Mixed, ObjLink, Printable, StringData, TableRef};

pub use crate::abi::vtable::Slot;

const NULL_KEY: i64 = L::ObjKey_null_value;

/// `CopyReplication::State`
#[repr(C)]
#[derive(Clone)]
struct State<'a> {
    /// The object in the source.
    table: Option<&'a Table>,
    key: i64,
    /// The same object in the destination.
    destination: Obj,
}

// SAFETY: an object does not point into itself.
unsafe impl Movable for State<'_> {}

/// An entry of `m_table_map`: a table of the source, and that of the destination once it is known.
type TableEntry<'a> = (*const Table, Option<&'a Table>);

/// A C++ `CopyReplication`. The tables of the source and the destination transaction are alive during
/// `'a`. It points into itself, so it must stay in place.
#[repr(C)]
pub struct CopyReplication<'a> {
    base: ReplicationBase,
    transaction: SharedPtr,
    current: State<'a>,
    states: StdVec<State<'a>>,
    tables: RbTree<TableEntry<'a>>,
}
const _: () = {
    type T = CopyReplication<'static>;
    assert!(size_of::<T>() == L::CopyReplication_SIZE);
    assert!(offset_of!(T, transaction) == L::CopyReplication_m_tr);
    assert!(offset_of!(T, current) == L::CopyReplication_m_tr + 16);
    assert!(offset_of!(T, states) == L::CopyReplication_m_table_map - L::StdVector_SIZE);
    assert!(offset_of!(T, tables) == L::CopyReplication_m_table_map);
    assert!(size_of::<State<'static>>() == 16 + L::Obj_SIZE && offset_of!(State<'static>, destination) == 16);
    assert!(size_of::<TableEntry<'static>>() == 16);
};

/// The value of a `std::optional<CollectionType>` for a column: the type, then whether there is one.
fn optional_collection_type(collection: Option<CollectionType>) -> u64 {
    collection.map_or(0, |collection| 1 << 32 | collection as u64)
}
const _: () = assert!(L::OptionalCollectionType_List_BITS == 1 << 32 | L::CollectionType_List as u64);

fn collection_type(col_key: i64) -> Option<CollectionType> {
    match col_attrs(col_key) {
        attrs if attrs & ATTR_LIST != 0 => Some(CollectionType::List),
        attrs if attrs & ATTR_SET != 0 => Some(CollectionType::Set),
        attrs if attrs & ATTR_DICTIONARY != 0 => Some(CollectionType::Dictionary),
        _ => None,
    }
}

/// `throw LogicError(ErrorCodes::TypeMismatch, util::format(fmt, names...))`
#[cold]
fn throw_type_mismatch(fmt: &CStr, names: &[StringData]) -> ! {
    let mut printables = [Printable::EMPTY; 2];
    for (printable, name) in printables.iter_mut().zip(names) {
        // SAFETY: a name of a class or a column is in the file.
        *printable = unsafe { Printable::text(*name) };
    }
    throw_format(Class::LogicError, TypeMismatch, fmt, &printables[..names.len()])
}

/// `StringData == StringData`: a null string is only equal to another one.
///
/// # Safety
/// The data of both must be readable.
unsafe fn string_eq(a: StringData, b: StringData) -> bool {
    // SAFETY: same contract.
    unsafe { a.as_bytes() == b.as_bytes() }
}

impl<'a> CopyReplication<'a> {
    /// `CopyReplication(transaction)`
    ///
    /// # Safety
    /// `this` must point to memory for the object, where it stays. `transaction` must have a
    /// `Transaction` that is alive during `'a`.
    pub(crate) unsafe fn construct(this: *mut Self, transaction: SharedPtr) {
        // SAFETY: same contract.
        unsafe {
            ReplicationBase::construct(&raw mut (*this).base, address_point(&COPY_REPLICATION_VTABLE));
            (&raw mut (*this).transaction).write(transaction);
            (&raw mut (*this).current).write(State { table: None, key: NULL_KEY, destination: Obj::null() });
            (&raw mut (*this).states).write(StdVec::EMPTY);
            RbTree::construct(&raw mut (*this).tables);
        }
    }

    /// `~CopyReplication()`
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        /// A table entry has nothing to destroy.
        unsafe fn nothing(_: *mut TableEntry<'_>) {}
        // SAFETY: same contract. The members are destroyed once, in the reverse order.
        unsafe {
            RbTree::destroy(&raw mut (*this).tables, nothing);
            (*this).states.free();
            (&raw mut (*this).transaction).drop_in_place();
            ReplicationBase::destroy(&raw mut (*this).base);
        }
    }

    /// The transaction that gets the copy.
    fn destination(&self) -> &'a Group {
        // SAFETY: a transaction starts with its group, and is alive during `'a`.
        let group = unsafe { Group::from_ptr(self.transaction.get()) };
        group.expect("the destination is a transaction")
    }

    /// The table of the current object in the source.
    fn source_table(&self) -> &'a Table {
        self.current.table.expect("there is a current table")
    }

    /// `get_table_in_destination_realm()`: the one with the name of the current table.
    fn destination_table(&mut self) -> &'a Table {
        let source = self.source_table();
        let key: *const Table = source;
        // SAFETY: the map is constructed, and stays in place. Nothing else uses it.
        let entry = unsafe {
            &mut *RbTree::emplace(&raw mut self.tables, |entry| entry.0.cmp(&key), |new| new.write((key, None)))
            // Throws
        };
        if let Some(table) = entry.1 {
            return table;
        }
        let table = self.find_table(get_name(source)).expect("the destination has the table"); // Throws
        // SAFETY: as above. The entry is still there, because nothing is ever removed.
        let entry = unsafe { RbTree::emplace(&raw mut self.tables, |entry| entry.0.cmp(&key), |_| unreachable!()) };
        // SAFETY: as above.
        unsafe { (*entry).1 = Some(table) };
        table
    }

    /// `m_tr->get_table(name)`
    fn find_table(&self, name: StringData) -> Option<&'a Table> {
        let table = self.destination().table_ref_by_name(name); // Throws
        // SAFETY: the table is null or one of the destination.
        unsafe { table.table.cast::<Table>().as_ref() }
    }

    /// `get_colkey_in_destination_realm(col_key)`: the key of the column with the same name.
    fn destination_column(&mut self, col_key: i64) -> i64 {
        let name = self.source_table().column_name(col_key);
        self.destination_table().column_key(name) // Throws
    }

    /// `sync(collection)`
    fn sync_collection(&mut self, collection: &CollectionBase) {
        let owner = collection.obj();
        // SAFETY: the owner is an object of the source.
        let table = unsafe { Table::from_ptr(owner.table_ref().table) };
        self.sync(table, owner.key); // Throws
    }

    /// `sync(table, key)`: makes this object of the source the current one.
    fn sync(&mut self, table: &'a Table, key: i64) {
        let is_wanted = |state: &State<'_>| state.key == key && state.table.is_some_and(|t| core::ptr::eq(t, table));
        if is_wanted(&self.current) {
            return;
        }
        // An embedded object comes right after the link to it, so its parent can be on the stack.
        while let Some(state) = self.states.pop() {
            self.current = state;
            if is_wanted(&self.current) {
                return;
            }
        }
        let object = table.clusters.get(key); // Throws
        let pk_col = table.primary_key_col();
        if pk_col != COLKEY_NULL {
            let primary_key = object.value(pk_col); // Throws
            (self.current.table, self.current.key) = (Some(table), key);
            self.current.destination = get_object_with_primary_key(self.destination_table(), primary_key); // Throws
            return;
        }
        // An embedded object: down from the top object to it.
        let mut is_top = true;
        object.traverse_parents(|parent, col_key, index| {
            if is_top {
                // SAFETY: the parent is an object of the source.
                self.sync(unsafe { Table::from_ptr(parent.table_ref().table) }, parent.key); // Throws
                is_top = false;
            }
            self.enter(parent, col_key, index); // Throws
        });
    }

    /// Makes an embedded object the current one, when its parent is that. `col_key` and `index` say
    /// where it is in `parent`, which is in the source.
    fn enter(&mut self, parent: &Obj, col_key: i64, index: Mixed) {
        let destination_col = self.destination_column(col_key); // Throws
        let destination = self.current.destination.clone();
        // The object in the source first. Throws
        let (source, destination) = match collection_type(destination_col) {
            Some(CollectionType::List) => {
                let ndx = index.int_val() as usize;
                let in_list = |owner: &Obj, col_key| LnkLst::with_owner(owner, col_key, |list| list.object(ndx));
                (in_list(parent, col_key), in_list(&destination, destination_col))
            }
            Some(CollectionType::Dictionary) => {
                let key = Mixed::from(index.get_string());
                // SAFETY: the owner is an object. The data of the key is in the source.
                let in_dictionary = |owner: &Obj, col_key| unsafe {
                    Dictionary::with_updated_owner(owner, col_key, |dictionary| dictionary.get_object(&key))
                };
                (in_dictionary(parent, col_key), in_dictionary(&destination, destination_col))
            }
            _ => (parent.linked(col_key), destination.linked(destination_col)),
        };
        // SAFETY: the table is null or one of the source.
        let table = unsafe { source.table_ref().table.cast::<Table>().as_ref() };
        self.current = State { table, key: source.key, destination };
    }

    /// `handle_link(col_key, value, create_embedded)`: the link to the same object in the destination.
    /// For an embedded object it is null: `create_embedded` creates that in the current object, and
    /// makes it the current one. It gets the table for the object.
    fn handle_link(
        &mut self,
        col_key: i64,
        value: Mixed,
        create_embedded: impl FnOnce(&mut Self, TableRef),
    ) -> Mixed {
        let destination_col = self.destination_column(col_key); // Throws
        let destination_table = self.destination_table(); // Throws
        let source_table = self.source_table();
        // SAFETY: the tables are those of the source and the destination.
        let (target, destination_target) = unsafe {
            if value.is_type(data_type::TYPED_LINK) {
                let group = source_table.parent_group().expect("the table is in a group");
                let target = Table::from_ref(&group.table_ref(value.link().table)); // Throws
                (target, self.destination().table_ref_by_name(get_name(target))) // Throws
            } else {
                let target = get_opposite_table(source_table, col_key); // Throws
                let destination_target = get_opposite_table(destination_table, destination_col); // Throws
                (Table::from_ref(&target), destination_target) // Throws
            }
        };
        let pk_col = target.primary_key_col();
        if pk_col != COLKEY_NULL {
            let primary_key = target.clusters.get(value.int_val()).value(pk_col); // Throws
            // SAFETY: as above.
            let destination_target = unsafe { Table::from_ref(&destination_target) }; // Throws
            let key = get_objkey_from_primary_key(destination_target, &primary_key); // Throws
            return Mixed::from_link(ObjLink::new(key, destination_target.key()));
        }
        // The properties of the embedded object come next.
        self.states.push(self.current.clone()); // Throws
        (self.current.key, self.current.table) = (value.int_val(), Some(target));
        create_embedded(self, destination_target); // Throws
        Mixed::NULL
    }
}

// ---------------------------------------------------------------------------
// The overrides. The data of each value that they get is readable.

/// `void add_class(TableKey, StringData name, Table::Type table_type)`
#[export_name = "_ZN5realm5_impl15CopyReplication9add_classENS_8TableKeyENS_10StringDataENS_5Table4TypeE"]
extern "C-unwind" fn add_class(this: &mut CopyReplication<'_>, _key: u32, name: StringData, table_type: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let table_type = table_type as u8;
    match this.find_table(name) {
        None => {
            this.destination().add_table(name, table_type); // Throws
        }
        Some(existing) if existing.table_type() != table_type => {
            throw_type_mismatch(c"Incompatible class: %1", &[name])
        }
        Some(_) => (),
    }
}

/// `void add_class_with_primary_key(TableKey, StringData name, DataType type, StringData pk_name,
/// bool nullable, Table::Type table_type)`
#[export_name = "_ZN5realm5_impl15CopyReplication26add_class_with_primary_keyENS_8TableKeyENS_10StringDataENS_8DataTypeES3_bNS_5Table4TypeE"]
extern "C-unwind" fn add_class_with_primary_key(
    this: &mut CopyReplication<'_>,
    _key: u32,
    name: StringData,
    pk_type: i32,
    pk_name: StringData,
    nullable: u32,
    table_type: u32,
) {
    // As in `add_class`.
    let (nullable, table_type) = (nullable as u8 != 0, table_type as u8);
    let Some(existing) = this.find_table(name) else {
        this.destination().add_table_with_primary_key(name, pk_type, pk_name, nullable, table_type); // Throws
        return;
    };
    let pk_col = existing.primary_key_col();
    // SAFETY: the name of the column is in the file. The other one is readable.
    if col_type(pk_col) != pk_type || unsafe { !string_eq(existing.column_name(pk_col), pk_name) } {
        throw_type_mismatch(c"Incompatible class: %1", &[name]);
    }
}

/// `void insert_column(const Table* t, ColKey col_key, DataType type, StringData name, Table* dest)`
#[export_name = "_ZN5realm5_impl15CopyReplication13insert_columnEPKNS_5TableENS_6ColKeyENS_8DataTypeENS_10StringDataEPS2_"]
extern "C-unwind" fn insert_column<'a>(
    this: &mut CopyReplication<'a>,
    source: &'a Table,
    col_key: i64,
    data_type: i32,
    name: StringData,
    target: Option<&Table>,
) {
    this.current.table = Some(source);
    let table = this.destination_table(); // Throws
    let existing = table.column_key(name);
    if existing != COLKEY_NULL {
        if (col_type(existing), col_attrs(existing)) != (col_type(col_key), col_attrs(col_key)) {
            throw_type_mismatch(c"Incompatible property: %1::%2", &[get_name(source), name]);
        }
        return;
    }
    let collection = collection_type(col_key);
    let optional_collection = optional_collection_type(collection);
    if let Some(target) = target {
        let target = this.destination().table_ref_by_name(get_name(target)); // Throws
        // SAFETY: the table is one of the destination.
        let target = unsafe { Table::from_ref(&target) }; // Throws
        add_link_column(table, target, name, optional_collection, data_type::STRING); // Throws
        return;
    }
    let nullable = u32::from(col_attrs(col_key) & ATTR_NULLABLE != 0);
    let key_type = source.dictionary_key_type(col_key);
    let new_col_key = add_column(table, data_type, name, nullable, optional_collection, key_type); // Throws
    if collection.is_none() {
        let index_type = search_index_type(source, col_key);
        if index_type != L::IndexType_None {
            add_search_index(table, new_col_key, index_type); // Throws
        }
    }
}

/// `void create_object_with_primary_key(const Table* t, ObjKey key, Mixed primary_key)`
#[export_name = "_ZN5realm5_impl15CopyReplication30create_object_with_primary_keyEPKNS_5TableENS_6ObjKeyENS_5MixedE"]
extern "C-unwind" fn create_object_with_primary_key<'a>(
    this: &mut CopyReplication<'a>,
    source: &'a Table,
    key: i64,
    primary_key: Mixed,
) {
    (this.current.table, this.current.key) = (Some(source), key);
    let table = this.destination_table(); // Throws
    let mut values = LocalVec::new();
    this.current.destination = table_create_object_with_primary_key(
        table,
        &primary_key,
        &mut values.0,
        L::Table_UpdateMode_all,
        None,
    ); // Throws
}

/// `void set(const Table* t, ColKey col_key, ObjKey key, Mixed value, _impl::Instruction)`
#[export_name = "_ZN5realm5_impl15CopyReplication3setEPKNS_5TableENS_6ColKeyENS_6ObjKeyENS_5MixedENS0_11InstructionE"]
extern "C-unwind" fn set<'a>(
    this: &mut CopyReplication<'a>,
    source: &'a Table,
    col_key: i64,
    key: i64,
    mut value: Mixed,
    _instruction: i32,
) {
    this.sync(source, key); // Throws
    let destination_col = this.destination_column(col_key); // Throws
    if value.is_link() {
        value = this.handle_link(col_key, value, |this, target| {
            // The object can have an embedded object already.
            let object = &mut this.current.destination;
            *object = match object.link_key(destination_col) {
                NULL_KEY => object.create_and_set_linked(destination_col, false),
                // SAFETY: the table is one of the destination.
                key => unsafe { Table::from_ref(&target) }.clusters.get(key),
            }; // Throws
        }); // Throws
        if value.is_null() {
            return;
        }
    }
    this.current.destination.set_value(destination_col, value, false); // Throws
}

/// `void list_clear(const CollectionBase& coll)`
#[export_name = "_ZN5realm5_impl15CopyReplication10list_clearERKNS_14CollectionBaseE"]
extern "C-unwind" fn list_clear(this: &mut CopyReplication<'_>, source: &CollectionBase) {
    this.sync_collection(source); // Throws
    let destination_col = this.destination_column(source.col_key()); // Throws
    this.current.destination.list(destination_col).collection().clear(); // Throws
}

/// `void list_insert(const CollectionBase& source_coll, size_t idx, Mixed value, size_t)`
#[export_name = "_ZN5realm5_impl15CopyReplication11list_insertERKNS_14CollectionBaseEmNS_5MixedEm"]
extern "C-unwind" fn list_insert(
    this: &mut CopyReplication<'_>,
    source: &CollectionBase,
    ndx: usize,
    mut value: Mixed,
    _prior_len: usize,
) {
    let col_key = source.col_key();
    this.sync_collection(source); // Throws
    let destination_col = this.destination_column(col_key); // Throws
    let mut path = source.short_path(); // Throws
    path.set_column(destination_col);
    let collection = this.current.destination.collection_at(&path); // Throws
    // SAFETY: the pointer owns this collection.
    let list = unsafe { CollectionBase::from_ptr(collection.get()) }.as_list().expect("the collection is a list");
    if value.is_link() {
        value = this.handle_link(col_key, value, |this, _| {
            // The list was cleared first, so there is no old object.
            let object = &mut this.current.destination;
            *object = LnkLst::with_owner(object, destination_col, |list| list.create_and_insert(ndx)); // Throws
        }); // Throws
        if value.is_null() {
            return;
        }
    }
    // SAFETY: the data of the value is in the source.
    unsafe { list.insert_any(ndx, value) } // Throws
}

/// `void set_insert(const CollectionBase& coll, size_t, Mixed value)`
#[export_name = "_ZN5realm5_impl15CopyReplication10set_insertERKNS_14CollectionBaseEmNS_5MixedE"]
extern "C-unwind" fn set_insert(
    this: &mut CopyReplication<'_>,
    source: &CollectionBase,
    _ndx: usize,
    mut value: Mixed,
) {
    let col_key = source.col_key();
    this.sync_collection(source); // Throws
    let destination_col = this.destination_column(col_key); // Throws
    let set = this.current.destination.set(destination_col); // Throws
    if value.is_link() {
        // There are no sets of embedded objects.
        value = this.handle_link(col_key, value, |_, _| ()); // Throws
    }
    // SAFETY: the data of the value is in the source.
    unsafe { set.insert_any(value) }; // Throws
}

/// `void dictionary_insert(const CollectionBase& source_coll, size_t, Mixed key, Mixed value)`
#[export_name = "_ZN5realm5_impl15CopyReplication17dictionary_insertERKNS_14CollectionBaseEmNS_5MixedES5_"]
extern "C-unwind" fn dictionary_insert(
    this: &mut CopyReplication<'_>,
    source: &CollectionBase,
    _ndx: usize,
    key: Mixed,
    mut value: Mixed,
) {
    let col_key = source.col_key();
    this.sync_collection(source); // Throws
    let destination_col = this.destination_column(col_key); // Throws
    let mut path = source.short_path(); // Throws
    path.set_column(destination_col);
    let collection = this.current.destination.collection_at(&path); // Throws
    // SAFETY: the pointer owns this collection.
    let collection = unsafe { CollectionBase::from_ptr(collection.get()) };
    let dictionary = collection.as_dictionary().expect("the collection is a dictionary");
    if value.is_link() {
        value = this.handle_link(col_key, value, |this, target| {
            // The key can have an embedded object already.
            // SAFETY: the data of the key is in the source. The table is one of the destination.
            this.current.destination = unsafe {
                let existing = dictionary.find_key(&key).map(|ndx| dictionary.get_any(ndx)); // Throws
                match existing {
                    Some(link) if link.is_type(data_type::LINK) => {
                        Table::from_ref(&target).clusters.get(link.int_val()) // Throws
                    }
                    _ => dictionary.create_and_insert(key), // Throws
                }
            };
        }); // Throws
        if value.is_null() {
            return;
        }
    }
    // SAFETY: the data of the key and the value is in the source.
    unsafe { dictionary.insert(key, value) }; // Throws
}

// ---------------------------------------------------------------------------
// The destructors, the vtable and the type info

/// `~CopyReplication()`
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm5_impl15CopyReplicationD2Ev"]
unsafe extern "C" fn d2(this: *mut CopyReplication<'_>) {
    // SAFETY: same contract.
    unsafe { CopyReplication::destroy(this) }
}

/// # Safety
/// As for [`d2`].
#[export_name = "_ZN5realm5_impl15CopyReplicationD1Ev"]
unsafe extern "C" fn d1(this: *mut CopyReplication<'_>) {
    // SAFETY: same contract.
    unsafe { CopyReplication::destroy(this) }
}

/// # Safety
/// As for [`d2`]. The object must be from `operator new`.
#[export_name = "_ZN5realm5_impl15CopyReplicationD0Ev"]
unsafe extern "C" fn d0(this: *mut CopyReplication<'_>) {
    // SAFETY: same contract.
    unsafe {
        CopyReplication::destroy(this);
        operator_delete(this.cast(), size_of::<CopyReplication<'_>>());
    }
}

/// `TableRef Group::get_table(StringData name)`, which is inline in C++.
#[export_name = "_ZN5realm5Group9get_tableENS_10StringDataE"]
extern "C-unwind" fn group_get_table(group: &Group, name: StringData) -> TableRef {
    group.table_ref_by_name(name) // Throws
}

extern "C" {
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm11ReplicationE"]
    static TI_REPLICATION: u8;
}

#[export_name = "_ZTSN5realm5_impl15CopyReplicationE"]
static TYPEINFO_NAME: [u8; 32] = *b"N5realm5_impl15CopyReplicationE\0";

#[export_name = "_ZTIN5realm5_impl15CopyReplicationE"]
static TYPEINFO: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TYPEINFO_NAME.as_ptr()),
    Slot(&raw const TI_REPLICATION),
];

/// The overrides, and what `Replication` has for the other functions.
#[export_name = "_ZTVN5realm5_impl15CopyReplicationE"]
static COPY_REPLICATION_VTABLE: [Slot; 41] = {
    use crate::replication as r;
    [
        Slot(null()),
        Slot(TYPEINFO.as_ptr().cast()),
        Slot(d1 as *const u8),
        Slot(d0 as *const u8),
        Slot(add_class as *const u8),
        Slot(add_class_with_primary_key as *const u8),
        Slot(r::erase_class as *const u8),
        Slot(r::rename_class as *const u8),
        Slot(insert_column as *const u8),
        Slot(r::erase_column as *const u8),
        Slot(r::base::rename_column as *const u8),
        Slot(r::add_int as *const u8),
        Slot(set as *const u8),
        Slot(r::list_set as *const u8),
        Slot(list_insert as *const u8),
        Slot(r::list_move as *const u8),
        Slot(r::list_erase as *const u8),
        Slot(list_clear as *const u8),
        Slot(set_insert as *const u8),
        Slot(r::set_erase as *const u8),
        Slot(r::set_clear as *const u8),
        Slot(dictionary_insert as *const u8),
        Slot(r::dictionary_set as *const u8),
        Slot(r::dictionary_erase as *const u8),
        Slot(r::dictionary_clear as *const u8),
        Slot(r::create_object as *const u8),
        Slot(create_object_with_primary_key as *const u8),
        Slot(r::remove_object as *const u8),
        Slot(r::base::typed_link_change as *const u8),
        Slot(r::nullify_link as *const u8),
        Slot(r::link_list_nullify as *const u8),
        Slot(r::initialize as *const u8),
        Slot(r::get_history_type as *const u8),
        Slot(r::get_history_schema_version as *const u8),
        Slot(r::is_upgradable_history_schema as *const u8),
        Slot(r::upgrade_history_schema as *const u8),
        Slot(r::get_history_write as *const u8),
        Slot(r::create_history_read as *const u8),
        Slot(r::do_initiate_transact as *const u8),
        Slot(r::prepare_changeset as *const u8),
        Slot(r::finalize_changeset as *const u8),
    ]
};
