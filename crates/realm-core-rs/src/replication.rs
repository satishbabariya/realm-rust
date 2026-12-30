//! Port of `realm/replication.cpp`: the `Replication` base class, which turns
//! every mutation of a write transaction into an instruction of the
//! transaction log (`_impl::TransactLogEncoder`), and logs the mutation at
//! debug/trace level when the DB has a logger that wants it.
//!
//! With in-realm history the transaction log is stored in the file (one
//! `BinaryColumn` entry per commit, `history.rs`), so the encoded bytes are
//! format: which instruction is emitted, with which operands, and when a
//! `SelectTable` / `SelectCollection` is (re)emitted is decided here by the
//! selection state (`m_selected_table`, `m_selected_obj`,
//! `m_selected_obj_is_newly_created`, `m_selected_collection`,
//! `m_most_recently_created_object`). Objects created in the current
//! transaction are not re-selected for `Set` / collection instructions (the
//! "newly created" shortcut), so `track_new_object` and
//! `check_for_newly_created_object` decide whether those instructions appear
//! at all.
//!
//! Every log message is built the way `Logger::log` does it: first the
//! arguments, then the check of the object category's threshold, then the
//! string, then the virtual `do_log`.
//!
//! C++ has a virtual class with two derived ones. Here [`Replication`] is the one with the history in the file, which every
//! database has. The other one, for a copy to another realm, is `CopyReplication`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, RefCell, OnceCell};
use core::ffi::CStr;

use std::sync::Arc;
use crate::abi::layout as L;
use crate::collection::base::CollectionBase;
use crate::collection_parent::ostream_path;
use crate::db::Db;
use crate::group::Group;
use crate::history::History;
use crate::libstdcxx::LocalVec;
use crate::global_key::GlobalKey;
use crate::logger::{level, LogCategory, Logger};
use crate::obj::path::get_id;
use crate::obj::Obj;
use crate::path_element::Path;
use crate::table::columns::get_opposite_table;
use crate::table::objects::{
    class_name_of, get_class_name, get_index_in_group, get_primary_key, print_mixed, print_obj_key,
};
use crate::table::{
    col_attrs, col_type, table_type_out, Table, ATTR_COLLECTION, ATTR_DICTIONARY, ATTR_LIST, COLKEY_NULL,
};
use crate::to_string::{string_printable, with_built_string, with_format};
use crate::transact_log::{Arg, StableIndex, TransactLog};
use crate::types::{data_type, Mixed, Printable, StringData};

const NULL_OBJ_KEY: i64 = L::ObjKey_null_value;
const TRACE: i32 = level::TRACE;
const DEBUG: i32 = level::DEBUG;

// --- logging --------------------------------------------------------------------

/// `logger->log(LogCategory::object, level, fmt, args...)`
fn log(logger: &Logger, level: i32, fmt: &CStr, args: &[Printable]) {
    logger.log_format(LogCategory::Object, level, fmt, args); // Throws
}

/// `Printable(const Path&)`
pub(crate) fn print_path(path: &Path) -> Printable<'_> {
    // SAFETY: the stream and the path are constructed.
    Printable::with(path, |out, path| unsafe {
        ostream_path(out.as_mut_ptr().cast(), core::ptr::from_ref(path).cast()); // Throws
    })
}

/// `Printable(const Table::Type&)`
pub(crate) fn print_table_type(table_type: &u8) -> Printable<'_> {
    // SAFETY: the stream is constructed.
    Printable::with(table_type, |out, table_type| unsafe {
        table_type_out(out.as_mut_ptr(), u32::from(*table_type)); // Throws
    })
}

fn print_cstr(text: &CStr) -> Printable<'_> {
    Printable::bytes(text.to_bytes())
}

/// `DataType::operator util::Printable()`: the name of the type.
fn print_data_type(data_type: i32) -> Printable<'static> {
    print_cstr(match data_type {
        0 => c"type_Int",
        1 => c"type_Bool",
        2 => c"type_String",
        4 => c"type_Binary",
        5 => c"type_OldTable",
        6 => c"type_Mixed",
        7 => c"type_OldDateTime",
        8 => c"type_Timestamp",
        9 => c"type_Float",
        10 => c"type_Double",
        11 => c"type_Decimal",
        12 => c"type_Link",
        15 => c"type_ObjectId",
        16 => c"type_TypedLink",
        17 => c"type_UUID",
        18 => c"type_TypeOfValue",
        19 => c"type_List",
        20 => c"type_Set",
        21 => c"type_Dictionary",
        22 => c"type_Geospatial",
        _ => c"type_UNKNOWN",
    })
}

fn print_class(table: &Table) -> Printable<'_> {
    string_printable(get_class_name(table))
}

fn print_column(table: &Table, col_key: i64) -> Printable<'_> {
    string_printable(table.column_name(col_key))
}

/// Calls `f` with `value.to_string(max_width_of_value)`.
///
/// # Safety
/// The data of a string or binary in `value` must be readable.
unsafe fn with_value_text(value: &Mixed, f: impl FnOnce(&[u8])) {
    // SAFETY: same contract. The function constructs the string.
    unsafe {
        with_built_string(
            |text| {
                crate::mixed::to_string(text.cast(), value, L::Logger_max_width_of_value);
            },
            f,
        ) // Throws
    }
}

/// `coll.get_short_path()` with the name of the column in place of its key.
fn named_path(collection: &dyn CollectionBase) -> Path {
    let mut path = collection.short_path(); // Throws
    name_first_element(&mut path, collection.table()); // Throws
    path
}

/// `path[0] = PathElement(table->get_column_name(path[0].get_col_key()))`
fn name_first_element(path: &mut Path, table: &Table) {
    let name = table.column_name(first_column(path));
    // SAFETY: the name is in the table, which does not change.
    path.set_first_key(unsafe { name.as_bytes() }.unwrap_or_default()); // Throws
}

/// `path[0].get_col_key()`
fn first_column(path: &Path) -> i64 {
    path.as_slice()[0].as_column().expect("a path starts with a column")
}

// --- the class -------------------------------------------------------------------

/// `Replication::CollectionId`: a collection of an object.
struct CollectionId {
    table_key: u32,
    object_key: i64,
    path: LocalVec<StableIndex>,
}

impl CollectionId {
    /// `CollectionId()`: no collection.
    const NULL: Self =
        CollectionId { table_key: L::TableKey_null_value, object_key: NULL_OBJ_KEY, path: LocalVec::new() };

    /// `CollectionId(collection)`
    fn of(collection: &dyn CollectionBase) -> Self {
        CollectionId {
            table_key: collection.table().key(), // Throws
            object_key: collection.owner_key(),
            path: collection.stable_path(), // Throws
        }
    }
}

impl PartialEq for CollectionId {
    fn eq(&self, other: &Self) -> bool {
        self.object_key == other.object_key && self.table_key == other.table_key && self.path[..] == other.path[..]
    }
}

/// `Replication`, with its history: it writes the changes of a write transaction to a log, and a commit adds that to
/// the history in the file.
pub(crate) struct Replication {
    log: RefCell<TransactLog>,
    /// The logger of the database.
    logger: OnceCell<Arc<Logger>>,
    /// Only for comparison: the table can be gone.
    selected_table: Cell<*const Table>,
    selected_obj: Cell<i64>,
    selected_obj_is_newly_created: Cell<bool>,
    selected_collection: RefCell<CollectionId>,
    /// For each table of the group, the object that was created last, or the null key.
    most_recently_created_object: RefCell<Vec<i64>>,
    /// The history for write transactions.
    history: History,
}

impl Replication {
    /// `make_in_realm_history()`
    pub(crate) fn new() -> Self {
        Replication {
            log: RefCell::default(),
            logger: OnceCell::new(),
            selected_table: Cell::new(core::ptr::null()),
            selected_obj: Cell::new(NULL_OBJ_KEY),
            selected_obj_is_newly_created: Cell::new(false),
            selected_collection: RefCell::new(CollectionId::NULL),
            most_recently_created_object: RefCell::default(),
            history: History::new(),
        }
    }

    /// # Safety
    /// `this` must be null or a `Replication` that stays alive during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> Option<&'a Replication> {
        // SAFETY: same contract.
        unsafe { this.cast::<Replication>().as_ref() }
    }

    /// `initialize(db)`
    pub(crate) fn initialize(&self, db: &Db) {
        self.history.initialize(db);
    }

    /// `get_history_type()`
    pub(crate) fn history_type(&self) -> i32 {
        L::Replication_hist_InRealm
    }

    /// `get_history_schema_version()`
    pub(crate) fn history_schema_version(&self) -> i32 {
        crate::history::SCHEMA_VERSION
    }

    /// `_get_history_write()`: the history for write transactions.
    pub(crate) fn history_write(&self) -> &History {
        &self.history
    }

    /// `_create_history_read()`: a new history for a read transaction.
    pub(crate) fn create_history_read(&self) -> Box<History> {
        Box::new(self.history.new_for_reading())
    }

    /// `initiate_transact(group, current_version, history_updated)`
    ///
    /// # Safety
    /// `group` must be in a write transaction, and exist until the end of that.
    pub(crate) unsafe fn initiate_transact(&self, group: &Group, history_updated: bool) {
        // SAFETY: same contract.
        unsafe { self.history.set_group(group, history_updated) };
        self.log.borrow_mut().clear();
        self.most_recently_created_object.borrow_mut().clear();
        self.unselect_all();
    }

    /// `prepare_commit(orig_version)`: adds the changes to the history. Returns the new version.
    ///
    /// # Safety
    /// The group of the history must be in a write transaction, and be at this version.
    pub(crate) unsafe fn prepare_commit(&self, orig_version: u64) -> u64 {
        // SAFETY: same contract.
        unsafe { self.history.add_changeset(self.log.borrow().as_bytes(), orig_version) } // Throws
    }

    /// Sets the logger, when the database is opened.
    pub(crate) fn set_logger(&self, logger: Option<Arc<Logger>>) {
        if let Some(logger) = logger {
            // A history is used by one database, so it has no other logger.
            let _ = self.logger.set(logger);
        }
    }

    /// `get_logger()`
    pub(crate) fn logger(&self) -> Option<&Logger> {
        self.logger.get().map(|logger| &**logger)
    }

    /// `would_log(level)`: the logger, if its own category has messages of this level.
    fn would_log(&self, level: i32) -> Option<&Logger> {
        self.logger().filter(|logger| logger.would_log(logger.category(), level))
    }

    /// `if (auto logger = would_log(debug)) logger->log(LogCategory::object, debug, fmt, args...)`.
    /// The format may use no more than the `args`.
    pub(crate) fn log_object<'a, const N: usize>(&self, fmt: &CStr, args: impl FnOnce() -> [Printable<'a>; N]) {
        // `would_log` asks about the category of the logger, and `log` about that of the message.
        if let Some(logger) = self.would_log(DEBUG).filter(|logger| logger.would_log(LogCategory::Object, DEBUG)) {
            log(logger, DEBUG, fmt, &args()); // Throws
        }
    }

    /// `m_encoder.append_simple_instr(instr, args...)`
    fn append(&self, instr: i64, args: &[Arg]) {
        self.log.borrow_mut().append(instr, args);
    }
}

// --- selection state ------------------------------------------------------------

impl Replication {
    /// `unselect_all()`
    fn unselect_all(&self) {
        self.selected_table.set(core::ptr::null());
        self.selected_collection.replace(CollectionId::NULL);
        self.selected_obj_is_newly_created.set(false);
    }

    fn is_selected(&self, table: &Table) -> bool {
        core::ptr::eq(table, self.selected_table.get())
    }

    /// `select_table(table)`
    fn select_table(&self, table: &Table) {
        if !self.is_selected(table) {
            self.do_select_table(table); // Throws
        }
    }

    /// `select_obj(key, table)`: whether changes of the object need an instruction. They don't if this
    /// transaction has created it.
    fn select_obj(&self, key: i64, table: &Table) -> bool {
        if key != self.selected_obj.get() || !self.is_selected(table) {
            return !self.do_select_obj(key, table); // Throws
        }
        !self.selected_obj_is_newly_created.get()
    }

    /// `select_collection(coll)`: as [`select_obj`](Self::select_obj).
    fn select_collection(&self, collection: &dyn CollectionBase) -> bool {
        let newly_created =
            self.check_for_newly_created_object(collection.owner_key(), collection.unchecked_table());
        if !self.is_selected_collection(&CollectionId::of(collection)) {
            self.do_select_collection(collection); // Throws
        }
        !newly_created
    }

    fn is_selected_collection(&self, id: &CollectionId) -> bool {
        *id == *self.selected_collection.borrow()
    }

    /// `select_collection(coll)`, then an instruction with a position in the collection.
    fn append_at(&self, collection: &dyn CollectionBase, instr: i64, ndx: impl FnOnce() -> usize) {
        if self.select_collection(collection) {
            self.append(instr, &[Arg::U(ndx() as u64)]); // Throws
        }
    }
}

// --- exported members -------------------------------------------------------------

pub(crate) fn history_name(history_type: i32) -> &'static CStr {
    match history_type {
        L::Replication_hist_None => c"None",
        L::Replication_hist_OutOfRealm => c"Local out of Realm",
        L::Replication_hist_InRealm => c"Local in-Realm",
        L::Replication_hist_SyncClient => c"SyncClient",
        L::Replication_hist_SyncServer => c"SyncServer",
        _ => c"Unknown",
    }
}

/// The key of the object that `value` links to, if the column has links that are not typed.
fn link_target(col_key: i64, value: &Mixed) -> Option<i64> {
    let is_link = col_type(col_key) == data_type::LINK && value.is_type(data_type::LINK);
    is_link.then(|| value.int_val())
}

/// Calls `f` with the table that the links of the column are to.
fn with_target_table(table: &Table, col_key: i64, f: impl FnOnce(&Table)) {
    let target = get_opposite_table(table, col_key); // Throws
    // SAFETY: the group keeps the accessor of the table.
    f(unsafe { Table::from_ref(&target) }) // Throws
}

impl Replication {
    /// `void Replication::add_class(TableKey, StringData, Table::Type)`
    pub(crate) fn add_class(&self, key: u32, name: StringData, table_type: u8) {
        if let Some(logger) = self.would_log(DEBUG) {
            let name = string_printable(name);
            // Throws
            if table_type == L::Table_Type_Embedded {
                log(logger, DEBUG, c"Add %1 class '%2'", &[print_table_type(&table_type), name]);
            } else {
                log(logger, DEBUG, c"Add class '%1'", &[name]);
            }
        }
        self.unselect_all();
        self.append(L::Instruction_InsertGroupLevelTable, &[Arg::I(key.into())]); // Throws
    }

    /// `void Replication::add_class_with_primary_key(TableKey, StringData, DataType, StringData, bool,
    /// Table::Type)`
    pub(crate) fn add_class_with_primary_key(
        &self,
        key: u32,
        name: StringData,
        pk_type: i32,
        pk_name: StringData,
        table_type: u8,
    ) {
        if let Some(logger) = self.would_log(DEBUG) {
            // SAFETY: the name of a class is readable.
            let class_name = unsafe { class_name_of(name) };
            log(logger, DEBUG, c"Add %1 class '%2' with primary key property '%3' of %4", &[
                print_table_type(&table_type),
                string_printable(class_name),
                string_printable(pk_name),
                print_data_type(pk_type),
            ]); // Throws
        }
        self.unselect_all();
        self.append(L::Instruction_InsertGroupLevelTable, &[Arg::I(key.into())]); // Throws
    }

    /// `void Replication::erase_class(TableKey, StringData, size_t)`
    pub(crate) fn erase_class(&self, key: u32, name: StringData) {
        if let Some(logger) = self.would_log(DEBUG) {
            // SAFETY: the name of a class is readable.
            let class_name = unsafe { class_name_of(name) };
            log(logger, DEBUG, c"Remove class '%1'", &[string_printable(class_name)]); // Throws
        }
        self.unselect_all();
        self.append(L::Instruction_EraseGroupLevelTable, &[Arg::I(key.into())]); // Throws
    }

    /// `void Replication::insert_column(const Table*, ColKey, DataType, StringData, Table*)`. A column that
    /// is not a link has no target.
    pub(crate) fn insert_column(
        &self,
        table: &Table,
        col_key: i64,
        data_type: i32,
        name: StringData,
        target: Option<&Table>,
    ) {
        if let Some(logger) = self.would_log(DEBUG) {
            let collection_type = print_cstr(match col_attrs(col_key) {
                attrs if attrs & ATTR_COLLECTION == 0 => c"",
                attrs if attrs & ATTR_LIST != 0 => c"list ",
                attrs if attrs & ATTR_DICTIONARY != 0 => c"dictionary ",
                _ => c"set ",
            });
            let (class_name, name) = (print_class(table), string_printable(name));
            // Throws
            if let Some(target) = target {
                log(logger, DEBUG, c"On class '%1': Add property '%2' %3linking '%4'", &[
                    class_name,
                    name,
                    collection_type,
                    print_class(target),
                ]);
            } else {
                log(logger, DEBUG, c"On class '%1': Add property '%2' %3of %4", &[
                    class_name,
                    name,
                    collection_type,
                    print_data_type(data_type),
                ]);
            }
        }
        self.select_table(table); // Throws
        self.append(L::Instruction_InsertColumn, &[Arg::I(col_key)]); // Throws
    }

    /// `void Replication::erase_column(const Table*, ColKey)`
    pub(crate) fn erase_column(&self, table: &Table, col_key: i64) {
        if let Some(logger) = self.would_log(DEBUG) {
            let args = [print_class(table), print_column(table, col_key)];
            log(logger, DEBUG, c"On class '%1': Remove property '%2'", &args); // Throws
        }
        self.select_table(table); // Throws
        self.append(L::Instruction_EraseColumn, &[Arg::I(col_key)]); // Throws
    }

    /// `void Replication::track_new_object(const Table*, ObjKey)`
    fn track_new_object(&self, table: &Table, key: i64) {
        if self.is_selected(table) {
            self.selected_obj.set(key);
            self.selected_obj_is_newly_created.set(true);
        }
        let table_index = get_index_in_group(table);
        let mut objects = self.most_recently_created_object.borrow_mut();
        if table_index >= objects.len() {
            objects.resize(table_index + 1, NULL_OBJ_KEY);
        }
        objects[table_index] = key;
    }

    /// `void Replication::create_object(const Table*, GlobalKey)`
    pub(crate) fn create_object(&self, table: &Table, id: GlobalKey) {
        if let Some(logger) = self.would_log(DEBUG) {
            log(logger, DEBUG, c"Create object '%1'", &[print_class(table)]); // Throws
        }
        self.append_create_object(table, id.local_key(0)); // Throws
    }

    fn append_create_object(&self, table: &Table, key: i64) {
        self.select_table(table); // Throws
        self.append(L::Instruction_CreateObject, &[Arg::I(key)]); // Throws
        self.track_new_object(table, key); // Throws
    }

    /// `void Replication::create_object_with_primary_key(const Table*, ObjKey, Mixed)`
    pub(crate) fn create_object_with_primary_key(
        &self,
        table: &Table,
        key: i64,
        primary_key: Mixed,
    ) {
        if let Some(logger) = self.would_log(DEBUG) {
            let args = [print_class(table), print_mixed(&primary_key)];
            log(logger, DEBUG, c"Create object '%1' with primary key %2", &args); // Throws
        }
        self.append_create_object(table, key); // Throws
    }

    /// `void Replication::create_linked_object(const Table*, ObjKey)`
    pub(crate) fn create_linked_object(&self, table: &Table, key: i64) {
        self.track_new_object(table, key); // Throws
    }

    /// `void Replication::remove_object(const Table*, ObjKey)`
    pub(crate) fn remove_object(&self, table: &Table, key: i64) {
        if let Some(logger) = self.would_log(DEBUG) {
            let class_name = print_class(table);
            // Throws
            if table.is_embedded() {
                log(logger, DEBUG, c"Remove embedded object '%1'", &[class_name]);
            } else if table.primary_key_col() != COLKEY_NULL {
                let primary_key = get_primary_key(table, key);
                log(logger, DEBUG, c"Remove object '%1' with primary key %2", &[class_name, print_mixed(&primary_key)]);
            } else {
                log(logger, DEBUG, c"Remove object '%1'[%2]", &[class_name, print_obj_key(&key)]);
            }
        }
        self.select_table(table); // Throws
        self.append(L::Instruction_RemoveObject, &[Arg::I(key)]); // Throws
    }

    /// `void Replication::do_select_table(const Table*)`
    fn do_select_table(&self, table: &Table) {
        self.log.borrow_mut().select_table(table.key()); // Throws
        self.selected_table.set(table);
        self.selected_collection.replace(CollectionId::NULL);
        self.selected_obj.set(NULL_OBJ_KEY);
        self.selected_obj_is_newly_created.set(false);
    }

    /// `bool Replication::check_for_newly_created_object(ObjKey, const Table*)`
    fn check_for_newly_created_object(&self, key: i64, table: &Table) -> bool {
        self.most_recently_created_object.borrow().get(get_index_in_group(table)) == Some(&key)
    }

    /// `bool Replication::do_select_obj(ObjKey, const Table*)`
    fn do_select_obj(&self, key: i64, table: &Table) -> bool {
        let newly_created = self.check_for_newly_created_object(key, table);
        if !newly_created {
            self.select_table(table); // Throws
            self.selected_obj.set(key);
            self.selected_obj_is_newly_created.set(false);
            self.selected_collection.replace(CollectionId::NULL);
        }
        if let Some(logger) = self.would_log(DEBUG) {
            let class_name = print_class(table);
            // Throws
            if table.primary_key_col() != COLKEY_NULL {
                let primary_key = get_primary_key(table, key);
                let args = [class_name, print_mixed(&primary_key)];
                log(logger, DEBUG, c"Mutating object '%1' with primary key %2", &args);
            } else if table.is_embedded() {
                let object: Obj = table.clusters.get(key);
                let log_id = |id: &[u8]| {
                    log(logger, DEBUG, c"Mutating object '%1' with path '%2'", &[class_name, Printable::bytes(id)]);
                };
                // SAFETY: the object is alive. The first function constructs the string.
                unsafe {
                    with_built_string(
                        |id| {
                            get_id(id.cast(), &object);
                        },
                        log_id,
                    );
                }
            } else {
                log(logger, DEBUG, c"Mutating anonymous object '%1'[%2]", &[class_name, print_obj_key(&key)]);
            }
        }
        newly_created
    }

    /// `void Replication::do_select_collection(const CollectionBase&)`
    fn do_select_collection(&self, collection: &dyn CollectionBase) {
        if self.select_obj(collection.owner_key(), collection.unchecked_table()) {
            {
                let path = collection.stable_path(); // Throws
                let (col_key, key) = (collection.col_key(), collection.owner_key());
                self.log.borrow_mut().select_collection(col_key, key, &path); // Throws
            }
            self.selected_collection.replace(CollectionId::of(collection)); // Throws
        }
    }

    /// `void Replication::do_set(const Table*, ColKey, ObjKey, _impl::Instruction)`
    fn do_set(&self, table: &Table, col_key: i64, key: i64) {
        if self.select_obj(key, table) {
            self.append(L::Instruction_Set, &[Arg::I(col_key), Arg::I(key)]); // Throws
        }
    }

    /// `void Replication::set(const Table*, ColKey, ObjKey, Mixed, _impl::Instruction)`
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn set(
        &self,
        table: &Table,
        col_key: i64,
        key: i64,
        value: Mixed,
        is_default: bool,
    ) {
        if !is_default {
            self.do_set(table, col_key, key); // Throws
        }
        let Some(logger) = self.would_log(TRACE) else { return };
        let Some(link) = link_target(col_key, &value) else {
            // SAFETY: same contract.
            unsafe {
                with_value_text(&value, |text| {
                    log(logger, TRACE, c"   Set '%1' to %2", &[print_column(table, col_key), Printable::bytes(text)]);
                }); // Throws
            }
            return;
        };
        // Throws
        with_target_table(table, col_key, |target| {
            let (class_name, column) = (print_class(target), print_column(table, col_key));
            if target.is_embedded() {
                log(logger, TRACE, c"   Creating embedded object '%1' in '%2'", &[class_name, column]);
            } else if target.primary_key_col() != COLKEY_NULL {
                let primary_key = get_primary_key(target, link);
                let args = [class_name, print_mixed(&primary_key), column];
                log(logger, TRACE, c"   Linking object '%1' with primary key %2 from '%3'", &args);
            } else {
                // As in C++, self is the key of the object with the link.
                log(logger, TRACE, c"   Linking object '%1'[%2] from '%3'", &[class_name, print_obj_key(&key), column]);
            }
        });
    }

    /// `void Replication::nullify_link(const Table*, ColKey, ObjKey)`
    pub(crate) fn nullify_link(&self, table: &Table, col_key: i64, key: i64) {
        self.do_set(table, col_key, key); // Throws
        if let Some(logger) = self.would_log(TRACE) {
            log(logger, TRACE, c"   Nullify '%1'", &[print_column(table, col_key)]); // Throws
        }
    }

    /// `void Replication::add_int(const Table*, ColKey, ObjKey, int_fast64_t)`:
    /// logs through `get_logger()`, so only the category threshold is checked.
    pub(crate) fn add_int(&self, table: &Table, col_key: i64, key: i64, value: i64) {
        self.do_set(table, col_key, key); // Throws
        if let Some(logger) = self.logger() {
            let args = [Printable::int(value), print_column(table, col_key)];
            log(logger, TRACE, c"   Adding %1 to '%2'", &args); // Throws
        }
    }

    /// # Safety
    /// `operation` must be a C string. The data of strings and binaries in the values must be readable.
    unsafe fn log_operation(
        &self,
        operation: &CStr,
        collection: &dyn CollectionBase,
        value: &Mixed,
        index: &Mixed,
    ) {
        let Some(logger) = self.would_log(TRACE) else { return };
        let mut path = collection.short_path(); // Throws
        let col_key = first_column(&path);
        let table = collection.table(); // Throws
        name_first_element(&mut path, table); // Throws
        let (operation, path) = (print_cstr(operation), print_path(&path));

        let log_at = |position: &[u8]| {
            let position = Printable::bytes(position);
            let Some(link) = link_target(col_key, value) else {
                // SAFETY: same contract.
                return unsafe {
                    with_value_text(value, |text| {
                        log(logger, TRACE, c"   %1 %2 in %3%4", &[operation, Printable::bytes(text), path, position]);
                    }) // Throws
                };
            };
            with_target_table(table, col_key, |target| {
                let class_name = print_class(target);
                if target.is_embedded() {
                    let args = [operation, class_name, path, position];
                    log(logger, TRACE, c"   %1 embedded object '%2' in %3%4 ", &args);
                } else if target.primary_key_col() != COLKEY_NULL {
                    let primary_key = get_primary_key(target, link);
                    let args = [operation, class_name, print_mixed(&primary_key), path, position];
                    log(logger, TRACE, c"   %1 object '%2' with primary key %3 in %4%5", &args);
                } else {
                    let args = [operation, class_name, print_obj_key(&link), path, position];
                    log(logger, TRACE, c"   %1 object '%2'[%3] in %4%5", &args);
                }
            }); // Throws
        };
        // Throws
        if index.is_null() {
            log_at(b"");
        } else {
            with_format(c" at position %1", &[print_mixed(index)], log_at);
        }
    }

    /// `void Replication::list_insert(const CollectionBase&, size_t, Mixed, size_t)`
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn list_insert(
        &self,
        list: &dyn CollectionBase,
        ndx: usize,
        value: Mixed,
    ) {
        self.append_at(list, L::Instruction_CollectionInsert, || list.translate_index(ndx)); // Throws
        // SAFETY: same contract.
        unsafe { self.log_operation(c"Insert", list, &value, &Mixed::from_int(ndx as i64)) } // Throws
    }

    /// `void Replication::list_set(const CollectionBase&, size_t, Mixed)`
    ///
    /// # Safety
    /// As for [`Self::list_insert`].
    pub(crate) unsafe fn list_set(&self, list: &dyn CollectionBase, ndx: usize, value: Mixed) {
        self.append_at(list, L::Instruction_CollectionSet, || list.translate_index(ndx)); // Throws
        // SAFETY: same contract.
        unsafe { self.log_operation(c"Set", list, &value, &Mixed::from_int(ndx as i64)) } // Throws
    }

    /// `void Replication::list_erase(const CollectionBase&, size_t)`
    pub(crate) fn list_erase(&self, list: &dyn CollectionBase, ndx: usize) {
        self.append_at(list, L::Instruction_CollectionErase, || list.translate_index(ndx)); // Throws
        if let Some(logger) = self.would_log(TRACE) {
            let path = named_path(list); // Throws
            let args = [print_path(&path), Printable::uint(ndx as u64)];
            log(logger, TRACE, c"   Erase '%1' at position %2", &args); // Throws
        }
    }

    /// `void Replication::list_move(const CollectionBase&, size_t, size_t)`: no instruction if both
    /// positions are the same.
    pub(crate) fn list_move(&self, list: &dyn CollectionBase, from: usize, to: usize) {
        if self.select_collection(list) {
            let stored_to = list.translate_index(to); // Throws
            let stored_from = list.translate_index(from); // Throws
            if stored_from != stored_to {
                let args = [Arg::U(stored_from as u64), Arg::U(stored_to as u64)];
                self.append(L::Instruction_CollectionMove, &args); // Throws
            }
        }
        if let Some(logger) = self.would_log(TRACE) {
            let path = named_path(list); // Throws
            let args = [Printable::uint(from as u64), Printable::uint(to as u64), print_path(&path)];
            log(logger, TRACE, c"   Move %1 to %2 in '%3'", &args); // Throws
        }
    }

    /// `void Replication::set_insert(const CollectionBase&, size_t, Mixed)`
    ///
    /// # Safety
    /// As for [`Self::list_insert`].
    pub(crate) unsafe fn set_insert(&self, set: &dyn CollectionBase, ndx: usize, value: Mixed) {
        // SAFETY: same contract.
        unsafe { self.list_insert(set, ndx, value) } // Throws
    }

    /// `void Replication::set_erase(const CollectionBase&, size_t, Mixed)`
    pub(crate) fn set_erase(&self, set: &dyn CollectionBase, ndx: usize) {
        self.list_erase(set, ndx); // Throws
    }

    /// `void Replication::set_clear(const CollectionBase&)`
    pub(crate) fn set_clear(&self, set: &dyn CollectionBase) {
        self.list_clear(set); // Throws
    }

    /// `void Replication::list_clear(const CollectionBase&)`
    pub(crate) fn list_clear(&self, list: &dyn CollectionBase) {
        self.append_at(list, L::Instruction_CollectionClear, || list.len()); // Throws
        if let Some(logger) = self.would_log(TRACE) {
            log(logger, TRACE, c"   Clear '%1'", &[print_path(&named_path(list))]); // Throws
        }
    }

    /// `void Replication::dictionary_clear(const CollectionBase&)`: the same
    /// code as `list_clear` (the oracle folds the two).
    pub(crate) fn dictionary_clear(&self, dictionary: &dyn CollectionBase) {
        self.list_clear(dictionary); // Throws
    }

    /// `void Replication::link_list_nullify(const Lst<ObjKey>&, size_t)`. The base of a list is at its
    /// start.
    pub(crate) fn link_list_nullify(&self, list: &dyn CollectionBase, ndx: usize) {
        self.append_at(list, L::Instruction_CollectionErase, || ndx); // Throws
        if let Some(logger) = self.would_log(TRACE) {
            let args = [print_column(list.table(), list.col_key()), Printable::uint(ndx as u64)];
            log(logger, TRACE, c"   Nullify '%1' position %2", &args); // Throws
        }
    }

    /// `void Replication::dictionary_insert(const CollectionBase&, size_t, Mixed, Mixed)`
    ///
    /// # Safety
    /// The data of strings and binaries in `key` and `value` must be readable.
    pub(crate) unsafe fn dictionary_insert(
        &self,
        dictionary: &dyn CollectionBase,
        ndx: usize,
        key: Mixed,
        value: Mixed,
    ) {
        self.append_at(dictionary, L::Instruction_CollectionInsert, || ndx); // Throws
        // SAFETY: same contract.
        unsafe { self.log_operation(c"Insert", dictionary, &value, &key) } // Throws
    }

    /// `void Replication::dictionary_set(const CollectionBase&, size_t, Mixed, Mixed)`
    ///
    /// # Safety
    /// As for [`Self::dictionary_insert`].
    pub(crate) unsafe fn dictionary_set(
        &self,
        dictionary: &dyn CollectionBase,
        ndx: usize,
        key: Mixed,
        value: Mixed,
    ) {
        self.append_at(dictionary, L::Instruction_CollectionSet, || ndx); // Throws
        // SAFETY: same contract.
        unsafe { self.log_operation(c"Set", dictionary, &value, &key) } // Throws
    }

    /// `void Replication::dictionary_erase(const CollectionBase&, size_t, Mixed)`
    ///
    /// # Safety
    /// The data of a string in `key` must be readable.
    pub(crate) unsafe fn dictionary_erase(
        &self,
        dictionary: &dyn CollectionBase,
        ndx: usize,
        key: Mixed,
    ) {
        self.append_at(dictionary, L::Instruction_CollectionErase, || ndx); // Throws
        if let Some(logger) = self.would_log(TRACE) {
            let path = named_path(dictionary); // Throws
            let args = [print_mixed(&key), print_path(&path)];
            log(logger, TRACE, c"   Erase %1 from '%2'", &args); // Throws
        }
    }

    /// `void Replication::rename_column(const Table*, ColKey, StringData)`
    pub(crate) fn rename_column(&self, table: &Table, col_key: i64) {
        self.select_table(table); // Throws
        self.append(L::Instruction_RenameColumn, &[Arg::I(col_key)]);
    }

    /// `void Replication::typed_link_change(const Table*, ColKey, TableKey)`: the key is encoded as an `int64_t`.
    pub(crate) fn typed_link_change(&self, table: &Table, col_key: i64, destination: u32) {
        self.select_table(table); // Throws
        self.append(L::Instruction_TypedLinkChange, &[Arg::I(col_key), Arg::I(i64::from(destination))]);
    }
}
