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
//! `m_most_recently_created_object` is a `std::vector<ObjKey>` grown with
//! `reserve(index * 2)` then `resize(index + 1)` (new slots are null keys,
//! `memset` 0xff); the allocation sizes follow libstdc++ exactly, because the
//! heap history before compaction can reach the file (JOURNAL: oracle heap
//! leak).
//!
//! Every log message is built the way `Logger::log` does it: first the
//! arguments, then the check of the object category's threshold, then the
//! string, then the virtual `do_log`.
//!
//! `vtable for Replication` and its RTTI are defined here (this object was
//! their only definer), with the header-inline virtuals that only this object
//! emitted (`rename_class`, the history hooks, `prepare_changeset`,
//! `finalize_changeset`, the destructors). `rename_column` and
//! `typed_link_change` are in `replication/base.rs`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) mod base;
pub(crate) mod handle;

use core::ffi::{c_char, CStr};

use base::{CollectionId, ReplicationBase};

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::abi::vtable::{class_type_info, name_bytes, Slot};
use crate::collection::base::CollectionBase;
use crate::collection_parent::ostream_path;
use crate::cxx::operator_delete;
use crate::global_key::GlobalKey;
use crate::logger::{Logger, CAT_OBJECT};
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
use crate::to_string::{string_printable, with_built_string, with_format, Ostream};
use crate::transact_log::{
    select_collection as encode_select_collection, select_table as encode_select_table, Arg,
};
use crate::types::{data_type, Mixed, Printable, StringData, TableRef};

const NULL_OBJ_KEY: i64 = L::ObjKey_null_value;
const TRACE: i32 = L::Logger_Level_trace;
const DEBUG: i32 = L::Logger_Level_debug;

// --- logging --------------------------------------------------------------------

/// `logger->log(LogCategory::object, level, fmt, args...)`
fn log(logger: &Logger, level: i32, fmt: &CStr, args: &[Printable]) {
    logger.log_format(CAT_OBJECT.get(), level, fmt, args); // Throws
}

/// `Printable(const Path&)`
fn print_path(path: &Path) -> Printable {
    /// # Safety
    /// `out` must be a constructed stream, and `path` a constructed `Path`.
    unsafe extern "C-unwind" fn print(out: *mut Ostream, path: *const u8) {
        // SAFETY: same contract.
        unsafe { ostream_path(out.cast(), path) }; // Throws
    }
    Printable::callback(core::ptr::from_ref(path).cast(), print)
}

/// `Printable(const Table::Type&)`
fn print_table_type(table_type: &u8) -> Printable {
    /// # Safety
    /// `out` must be a constructed stream, and `table_type` readable.
    unsafe extern "C-unwind" fn print(out: *mut Ostream, table_type: *const u8) {
        // SAFETY: same contract.
        unsafe { table_type_out(out, u32::from(*table_type)) }; // Throws
    }
    Printable::callback(table_type, print)
}

fn print_cstr(text: &CStr) -> Printable {
    Printable::bytes(text.to_bytes())
}

/// `DataType::operator util::Printable()`: the name of the type.
fn print_data_type(data_type: i32) -> Printable {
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

fn print_class(table: &Table) -> Printable {
    string_printable(get_class_name(table))
}

fn print_column(table: &Table, col_key: i64) -> Printable {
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
fn named_path(collection: &CollectionBase) -> Path {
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

// --- selection state ------------------------------------------------------------

impl ReplicationBase {
    /// `unselect_all()`
    fn unselect_all(&self) {
        self.selected_table.set(core::ptr::null());
        self.selected_collection.set(CollectionId::NULL);
        self.selected_obj_is_newly_created.set(false);
    }

    fn is_selected(&self, table: &Table) -> bool {
        core::ptr::eq(table, self.selected_table.get())
    }

    /// `select_table(table)`
    fn select_table(&self, table: &Table) {
        if !self.is_selected(table) {
            do_select_table(self, table); // Throws
        }
    }

    /// `select_obj(key, table)`: whether changes of the object need an instruction. They don't if this
    /// transaction has created it.
    fn select_obj(&self, key: i64, table: &Table) -> bool {
        if key != self.selected_obj.get() || !self.is_selected(table) {
            return !do_select_obj(self, key, table); // Throws
        }
        !self.selected_obj_is_newly_created.get()
    }

    /// `select_collection(coll)`: as [`select_obj`](Self::select_obj).
    fn select_collection(&self, collection: &CollectionBase) -> bool {
        let newly_created =
            check_for_newly_created_object(self, collection.owner_key(), collection.unchecked_table());
        if !self.is_selected_collection(&CollectionId::of(collection)) {
            do_select_collection(self, collection); // Throws
        }
        !newly_created
    }

    fn is_selected_collection(&self, id: &CollectionId) -> bool {
        let selected = self.selected_collection.replace(CollectionId::NULL);
        let is_same = *id == selected;
        self.selected_collection.set(selected);
        is_same
    }

    /// `select_collection(coll)`, then an instruction with a position in the collection.
    fn append_at(&self, collection: &CollectionBase, instr: i64, ndx: impl FnOnce() -> usize) {
        if self.select_collection(collection) {
            self.append(instr, &[Arg::U(ndx() as u64)]); // Throws
        }
    }
}

// --- exported members -------------------------------------------------------------

/// `static const char* Replication::history_type_name(int)`
#[export_name = "_ZN5realm11Replication17history_type_nameEi"]
pub extern "C" fn history_type_name(history_type: i32) -> *const c_char {
    history_name(history_type).as_ptr()
}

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

/// `void Replication::initialize(DB&)`: nothing.
#[export_name = "_ZN5realm11Replication10initializeERNS_2DBE"]
pub extern "C" fn initialize(_this: *mut u8, _db: *mut u8) {}

/// `void Replication::do_initiate_transact(Group&, version_type, bool)`
#[export_name = "_ZN5realm11Replication20do_initiate_transactERNS_5GroupEmb"]
pub extern "C" fn do_initiate_transact(this: &ReplicationBase, _group: *mut u8, _version: u64, _updated: i32) {
    this.reset_encoder();
    this.most_recently_created_object.clear();
}

/// `version_type Replication::prepare_commit(version_type)`: the virtual
/// `prepare_changeset(data, size, orig_version)`.
#[export_name = "_ZN5realm11Replication14prepare_commitEm"]
pub extern "C-unwind" fn prepare_commit(this: &ReplicationBase, orig_version: u64) -> u64 {
    type PrepareChangeset = unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, u64) -> u64;
    let changes = this.uncommitted_changes();
    // SAFETY: the slot has this signature.
    unsafe {
        let prepare = vtable_fn::<PrepareChangeset>(this.as_ptr(), V_PREPARE_CHANGESET);
        prepare(this.as_ptr(), changes.data, changes.size, orig_version) // Throws
    }
}

/// `void Replication::add_class(TableKey, StringData, Table::Type)`
///
/// # Safety
/// The name must be readable.
#[export_name = "_ZN5realm11Replication9add_classENS_8TableKeyENS_10StringDataENS_5Table4TypeE"]
pub unsafe extern "C-unwind" fn add_class(this: &ReplicationBase, key: u32, name: StringData, table_type: i32) {
    let table_type = table_type as u8;
    if let Some(logger) = this.would_log(DEBUG) {
        let name = string_printable(name);
        // Throws
        if table_type == L::Table_Type_Embedded {
            log(logger, DEBUG, c"Add %1 class '%2'", &[print_table_type(&table_type), name]);
        } else {
            log(logger, DEBUG, c"Add class '%1'", &[name]);
        }
    }
    this.unselect_all();
    this.append(L::Instruction_InsertGroupLevelTable, &[Arg::I(key.into())]); // Throws
}

/// `void Replication::add_class_with_primary_key(TableKey, StringData, DataType, StringData, bool,
/// Table::Type)`. The second name has two words with one integer register left, so it is in memory,
/// as a C++ `StringData` is. `nullable` still gets that register.
///
/// # Safety
/// The names must be readable.
#[export_name = "_ZN5realm11Replication26add_class_with_primary_keyENS_8TableKeyENS_10StringDataENS_8DataTypeES2_bNS_5Table4TypeE"]
pub unsafe extern "C-unwind" fn add_class_with_primary_key(
    this: &ReplicationBase,
    key: u32,
    name: StringData,
    pk_type: i32,
    pk_name: StringData,
    _nullable: i32,
    table_type: i32,
) {
    let table_type = table_type as u8;
    if let Some(logger) = this.would_log(DEBUG) {
        // SAFETY: same contract.
        let class_name = unsafe { class_name_of(name) };
        log(logger, DEBUG, c"Add %1 class '%2' with primary key property '%3' of %4", &[
            print_table_type(&table_type),
            string_printable(class_name),
            string_printable(pk_name),
            print_data_type(pk_type),
        ]); // Throws
    }
    this.unselect_all();
    this.append(L::Instruction_InsertGroupLevelTable, &[Arg::I(key.into())]); // Throws
}

/// `void Replication::erase_class(TableKey, StringData, size_t)`
///
/// # Safety
/// The name must be readable.
#[export_name = "_ZN5realm11Replication11erase_classENS_8TableKeyENS_10StringDataEm"]
pub unsafe extern "C-unwind" fn erase_class(this: &ReplicationBase, key: u32, name: StringData, _num_tables: usize) {
    if let Some(logger) = this.would_log(DEBUG) {
        // SAFETY: same contract.
        let class_name = unsafe { class_name_of(name) };
        log(logger, DEBUG, c"Remove class '%1'", &[string_printable(class_name)]); // Throws
    }
    this.unselect_all();
    this.append(L::Instruction_EraseGroupLevelTable, &[Arg::I(key.into())]); // Throws
}

/// `void Replication::rename_class(TableKey, StringData)` (header-inline)
#[export_name = "_ZN5realm11Replication12rename_classENS_8TableKeyENS_10StringDataE"]
pub extern "C-unwind" fn rename_class(this: &ReplicationBase, key: u32, _name: StringData) {
    this.unselect_all();
    this.append(L::Instruction_RenameGroupLevelTable, &[Arg::I(key.into())]); // Throws
}

/// `void Replication::insert_column(const Table*, ColKey, DataType, StringData, Table*)`. A column that
/// is not a link has no target.
///
/// # Safety
/// The name must be readable.
#[export_name = "_ZN5realm11Replication13insert_columnEPKNS_5TableENS_6ColKeyENS_8DataTypeENS_10StringDataEPS1_"]
pub unsafe extern "C-unwind" fn insert_column(
    this: &ReplicationBase,
    table: &Table,
    col_key: i64,
    data_type: i32,
    name: StringData,
    target: Option<&Table>,
) {
    if let Some(logger) = this.would_log(DEBUG) {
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
    this.select_table(table); // Throws
    this.append(L::Instruction_InsertColumn, &[Arg::I(col_key)]); // Throws
}

/// `void Replication::erase_column(const Table*, ColKey)`
#[export_name = "_ZN5realm11Replication12erase_columnEPKNS_5TableENS_6ColKeyE"]
pub extern "C-unwind" fn erase_column(this: &ReplicationBase, table: &Table, col_key: i64) {
    if let Some(logger) = this.would_log(DEBUG) {
        let args = [print_class(table), print_column(table, col_key)];
        log(logger, DEBUG, c"On class '%1': Remove property '%2'", &args); // Throws
    }
    this.select_table(table); // Throws
    this.append(L::Instruction_EraseColumn, &[Arg::I(col_key)]); // Throws
}

/// `void Replication::track_new_object(const Table*, ObjKey)`
#[export_name = "_ZN5realm11Replication16track_new_objectEPKNS_5TableENS_6ObjKeyE"]
pub extern "C-unwind" fn track_new_object(this: &ReplicationBase, table: &Table, key: i64) {
    if this.is_selected(table) {
        this.selected_obj.set(key);
        this.selected_obj_is_newly_created.set(true);
    }
    let table_index = get_index_in_group(table);
    let objects = &this.most_recently_created_object;
    if table_index >= objects.len() {
        if table_index >= objects.capacity() {
            objects.reserve(table_index.wrapping_mul(2)); // Throws
        }
        objects.resize(table_index + 1, NULL_OBJ_KEY); // Throws
    }
    objects.set(table_index, key);
}

/// `void Replication::create_object(const Table*, GlobalKey)`
#[export_name = "_ZN5realm11Replication13create_objectEPKNS_5TableENS_9GlobalKeyE"]
pub extern "C-unwind" fn create_object(this: &ReplicationBase, table: &Table, id: GlobalKey) {
    if let Some(logger) = this.would_log(DEBUG) {
        log(logger, DEBUG, c"Create object '%1'", &[print_class(table)]); // Throws
    }
    append_create_object(this, table, id.local_key(0)); // Throws
}

fn append_create_object(this: &ReplicationBase, table: &Table, key: i64) {
    this.select_table(table); // Throws
    this.append(L::Instruction_CreateObject, &[Arg::I(key)]); // Throws
    track_new_object(this, table, key); // Throws
}

/// `void Replication::create_object_with_primary_key(const Table*, ObjKey, Mixed)`
///
/// # Safety
/// The data of a string in the primary key must be readable.
#[export_name = "_ZN5realm11Replication30create_object_with_primary_keyEPKNS_5TableENS_6ObjKeyENS_5MixedE"]
pub unsafe extern "C-unwind" fn create_object_with_primary_key(
    this: &ReplicationBase,
    table: &Table,
    key: i64,
    primary_key: Mixed,
) {
    if let Some(logger) = this.would_log(DEBUG) {
        let args = [print_class(table), print_mixed(&primary_key)];
        log(logger, DEBUG, c"Create object '%1' with primary key %2", &args); // Throws
    }
    append_create_object(this, table, key); // Throws
}

/// `void Replication::create_linked_object(const Table*, ObjKey)`
#[export_name = "_ZN5realm11Replication20create_linked_objectEPKNS_5TableENS_6ObjKeyE"]
pub extern "C-unwind" fn create_linked_object(this: &ReplicationBase, table: &Table, key: i64) {
    track_new_object(this, table, key); // Throws
}

/// `void Replication::remove_object(const Table*, ObjKey)`
#[export_name = "_ZN5realm11Replication13remove_objectEPKNS_5TableENS_6ObjKeyE"]
pub extern "C-unwind" fn remove_object(this: &ReplicationBase, table: &Table, key: i64) {
    if let Some(logger) = this.would_log(DEBUG) {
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
    this.select_table(table); // Throws
    this.append(L::Instruction_RemoveObject, &[Arg::I(key)]); // Throws
}

/// `void Replication::do_select_table(const Table*)`
#[export_name = "_ZN5realm11Replication15do_select_tableEPKNS_5TableE"]
pub extern "C-unwind" fn do_select_table(this: &ReplicationBase, table: &Table) {
    this.encode(|encoder| encode_select_table(encoder, table.key())); // Throws
    this.selected_table.set(table);
    this.selected_collection.set(CollectionId::NULL);
    this.selected_obj.set(NULL_OBJ_KEY);
    this.selected_obj_is_newly_created.set(false);
}

/// `bool Replication::check_for_newly_created_object(ObjKey, const Table*)`
#[export_name = "_ZN5realm11Replication30check_for_newly_created_objectENS_6ObjKeyEPKNS_5TableE"]
pub extern "C-unwind" fn check_for_newly_created_object(this: &ReplicationBase, key: i64, table: &Table) -> bool {
    this.most_recently_created_object.get(get_index_in_group(table)) == Some(key)
}

/// `bool Replication::do_select_obj(ObjKey, const Table*)`
#[export_name = "_ZN5realm11Replication13do_select_objENS_6ObjKeyEPKNS_5TableE"]
pub extern "C-unwind" fn do_select_obj(this: &ReplicationBase, key: i64, table: &Table) -> bool {
    let newly_created = check_for_newly_created_object(this, key, table);
    if !newly_created {
        this.select_table(table); // Throws
        this.selected_obj.set(key);
        this.selected_obj_is_newly_created.set(false);
        this.selected_collection.set(CollectionId::NULL);
    }
    if let Some(logger) = this.would_log(DEBUG) {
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
#[export_name = "_ZN5realm11Replication20do_select_collectionERKNS_14CollectionBaseE"]
pub extern "C-unwind" fn do_select_collection(this: &ReplicationBase, collection: &CollectionBase) {
    if this.select_obj(collection.owner_key(), collection.unchecked_table()) {
        {
            let path = collection.stable_path(); // Throws
            let (col_key, key) = (collection.col_key(), collection.owner_key());
            this.encode(|encoder| encode_select_collection(encoder, col_key, key, &path.0)); // Throws
        }
        this.selected_collection.set(CollectionId::of(collection)); // Throws
    }
}

/// `void Replication::do_set(const Table*, ColKey, ObjKey, _impl::Instruction)`
#[export_name = "_ZN5realm11Replication6do_setEPKNS_5TableENS_6ColKeyENS_6ObjKeyENS_5_impl11InstructionE"]
pub extern "C-unwind" fn do_set(this: &ReplicationBase, table: &Table, col_key: i64, key: i64, variant: i32) {
    if i64::from(variant) != L::Instruction_SetDefault && this.select_obj(key, table) {
        this.append(L::Instruction_Set, &[Arg::I(col_key), Arg::I(key)]); // Throws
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

/// `void Replication::set(const Table*, ColKey, ObjKey, Mixed, _impl::Instruction)`
///
/// # Safety
/// The data of a string or binary in `value` must be readable.
#[export_name = "_ZN5realm11Replication3setEPKNS_5TableENS_6ColKeyENS_6ObjKeyENS_5MixedENS_5_impl11InstructionE"]
pub unsafe extern "C-unwind" fn set(
    this: &ReplicationBase,
    table: &Table,
    col_key: i64,
    key: i64,
    value: Mixed,
    variant: i32,
) {
    do_set(this, table, col_key, key, variant); // Throws
    let Some(logger) = this.would_log(TRACE) else { return };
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
            // As in C++, this is the key of the object with the link.
            log(logger, TRACE, c"   Linking object '%1'[%2] from '%3'", &[class_name, print_obj_key(&key), column]);
        }
    });
}

/// `void Replication::nullify_link(const Table*, ColKey, ObjKey)`
#[export_name = "_ZN5realm11Replication12nullify_linkEPKNS_5TableENS_6ColKeyENS_6ObjKeyE"]
pub extern "C-unwind" fn nullify_link(this: &ReplicationBase, table: &Table, col_key: i64, key: i64) {
    do_set(this, table, col_key, key, L::Instruction_Set as i32); // Throws
    if let Some(logger) = this.would_log(TRACE) {
        log(logger, TRACE, c"   Nullify '%1'", &[print_column(table, col_key)]); // Throws
    }
}

/// `void Replication::add_int(const Table*, ColKey, ObjKey, int_fast64_t)`:
/// logs through `get_logger()`, so only the category threshold is checked.
#[export_name = "_ZN5realm11Replication7add_intEPKNS_5TableENS_6ColKeyENS_6ObjKeyEl"]
pub extern "C-unwind" fn add_int(this: &ReplicationBase, table: &Table, col_key: i64, key: i64, value: i64) {
    do_set(this, table, col_key, key, L::Instruction_Set as i32); // Throws
    if let Some(logger) = this.logger() {
        let args = [Printable::int(value), print_column(table, col_key)];
        log(logger, TRACE, c"   Adding %1 to '%2'", &args); // Throws
    }
}

/// `Path Replication::get_prop_name(ConstTableRef, Path&&) const`:
/// `path[0]` (a column) becomes the column's name; the path is moved out.
///
/// # Safety
/// `table` must be null, or from an accessor that its group still has.
#[export_name = "_ZNK5realm11Replication13get_prop_nameENS_13ConstTableRefEOSt6vectorINS_11PathElementESaIS3_EE"]
pub unsafe extern "C-unwind" fn get_prop_name(_this: &ReplicationBase, table: TableRef, path: &mut Path) -> Path {
    // SAFETY: same contract.
    name_first_element(path, unsafe { Table::from_ref(&table) }); // Throws
    core::mem::replace(path, Path::EMPTY)
}

/// `void Replication::log_collection_operation(const char*, const CollectionBase&,
/// Mixed value, Mixed index) const`
///
/// # Safety
/// `operation` must be a C string. The data of strings and binaries in the values must be readable.
#[export_name = "_ZNK5realm11Replication24log_collection_operationEPKcRKNS_14CollectionBaseENS_5MixedES6_"]
pub unsafe extern "C-unwind" fn log_collection_operation(
    this: &ReplicationBase,
    operation: *const c_char,
    collection: &CollectionBase,
    value: Mixed,
    index: Mixed,
) {
    // SAFETY: same contract.
    unsafe { log_operation(this, CStr::from_ptr(operation), collection, &value, &index) } // Throws
}

/// # Safety
/// As for [`log_collection_operation`].
unsafe fn log_operation(
    this: &ReplicationBase,
    operation: &CStr,
    collection: &CollectionBase,
    value: &Mixed,
    index: &Mixed,
) {
    let Some(logger) = this.would_log(TRACE) else { return };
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
#[export_name = "_ZN5realm11Replication11list_insertERKNS_14CollectionBaseEmNS_5MixedEm"]
pub unsafe extern "C-unwind" fn list_insert(
    this: &ReplicationBase,
    list: &CollectionBase,
    ndx: usize,
    value: Mixed,
    _prior_size: usize,
) {
    this.append_at(list, L::Instruction_CollectionInsert, || list.translate_index(ndx)); // Throws
    // SAFETY: same contract.
    unsafe { log_operation(this, c"Insert", list, &value, &Mixed::from_int(ndx as i64)) } // Throws
}

/// `void Replication::list_set(const CollectionBase&, size_t, Mixed)`
///
/// # Safety
/// As for [`list_insert`].
#[export_name = "_ZN5realm11Replication8list_setERKNS_14CollectionBaseEmNS_5MixedE"]
pub unsafe extern "C-unwind" fn list_set(this: &ReplicationBase, list: &CollectionBase, ndx: usize, value: Mixed) {
    this.append_at(list, L::Instruction_CollectionSet, || list.translate_index(ndx)); // Throws
    // SAFETY: same contract.
    unsafe { log_operation(this, c"Set", list, &value, &Mixed::from_int(ndx as i64)) } // Throws
}

/// `void Replication::list_erase(const CollectionBase&, size_t)`
#[export_name = "_ZN5realm11Replication10list_eraseERKNS_14CollectionBaseEm"]
pub extern "C-unwind" fn list_erase(this: &ReplicationBase, list: &CollectionBase, ndx: usize) {
    this.append_at(list, L::Instruction_CollectionErase, || list.translate_index(ndx)); // Throws
    if let Some(logger) = this.would_log(TRACE) {
        let path = named_path(list); // Throws
        let args = [print_path(&path), Printable::uint(ndx as u64)];
        log(logger, TRACE, c"   Erase '%1' at position %2", &args); // Throws
    }
}

/// `void Replication::list_move(const CollectionBase&, size_t, size_t)`: no instruction if both
/// positions are the same.
#[export_name = "_ZN5realm11Replication9list_moveERKNS_14CollectionBaseEmm"]
pub extern "C-unwind" fn list_move(this: &ReplicationBase, list: &CollectionBase, from: usize, to: usize) {
    if this.select_collection(list) {
        let stored_to = list.translate_index(to); // Throws
        let stored_from = list.translate_index(from); // Throws
        if stored_from != stored_to {
            let args = [Arg::U(stored_from as u64), Arg::U(stored_to as u64)];
            this.append(L::Instruction_CollectionMove, &args); // Throws
        }
    }
    if let Some(logger) = this.would_log(TRACE) {
        let path = named_path(list); // Throws
        let args = [Printable::uint(from as u64), Printable::uint(to as u64), print_path(&path)];
        log(logger, TRACE, c"   Move %1 to %2 in '%3'", &args); // Throws
    }
}

/// `void Replication::set_insert(const CollectionBase&, size_t, Mixed)`
///
/// # Safety
/// As for [`list_insert`].
#[export_name = "_ZN5realm11Replication10set_insertERKNS_14CollectionBaseEmNS_5MixedE"]
pub unsafe extern "C-unwind" fn set_insert(this: &ReplicationBase, set: &CollectionBase, ndx: usize, value: Mixed) {
    // SAFETY: same contract.
    unsafe { list_insert(this, set, ndx, value, 0) } // Throws
}

/// `void Replication::set_erase(const CollectionBase&, size_t, Mixed)`
#[export_name = "_ZN5realm11Replication9set_eraseERKNS_14CollectionBaseEmNS_5MixedE"]
pub extern "C-unwind" fn set_erase(this: &ReplicationBase, set: &CollectionBase, ndx: usize, _value: Mixed) {
    list_erase(this, set, ndx); // Throws
}

/// `void Replication::set_clear(const CollectionBase&)`
#[export_name = "_ZN5realm11Replication9set_clearERKNS_14CollectionBaseE"]
pub extern "C-unwind" fn set_clear(this: &ReplicationBase, set: &CollectionBase) {
    list_clear(this, set); // Throws
}

/// `void Replication::list_clear(const CollectionBase&)`
#[export_name = "_ZN5realm11Replication10list_clearERKNS_14CollectionBaseE"]
pub extern "C-unwind" fn list_clear(this: &ReplicationBase, list: &CollectionBase) {
    this.append_at(list, L::Instruction_CollectionClear, || list.len()); // Throws
    if let Some(logger) = this.would_log(TRACE) {
        log(logger, TRACE, c"   Clear '%1'", &[print_path(&named_path(list))]); // Throws
    }
}

/// `void Replication::dictionary_clear(const CollectionBase&)`: the same
/// code as `list_clear` (the oracle folds the two).
#[export_name = "_ZN5realm11Replication16dictionary_clearERKNS_14CollectionBaseE"]
pub extern "C-unwind" fn dictionary_clear(this: &ReplicationBase, dictionary: &CollectionBase) {
    list_clear(this, dictionary); // Throws
}

/// `void Replication::link_list_nullify(const Lst<ObjKey>&, size_t)`. The base of a list is at its
/// start.
#[export_name = "_ZN5realm11Replication17link_list_nullifyERKNS_3LstINS_6ObjKeyEEEm"]
pub extern "C-unwind" fn link_list_nullify(this: &ReplicationBase, list: &CollectionBase, ndx: usize) {
    this.append_at(list, L::Instruction_CollectionErase, || ndx); // Throws
    if let Some(logger) = this.would_log(TRACE) {
        let args = [print_column(list.table(), list.col_key()), Printable::uint(ndx as u64)];
        log(logger, TRACE, c"   Nullify '%1' position %2", &args); // Throws
    }
}
const _: () = assert!(L::LstObjKey_COLLECTION_BASE == 0);

/// `void Replication::dictionary_insert(const CollectionBase&, size_t, Mixed, Mixed)`
///
/// # Safety
/// The data of strings and binaries in `key` and `value` must be readable.
#[export_name = "_ZN5realm11Replication17dictionary_insertERKNS_14CollectionBaseEmNS_5MixedES4_"]
pub unsafe extern "C-unwind" fn dictionary_insert(
    this: &ReplicationBase,
    dictionary: &CollectionBase,
    ndx: usize,
    key: Mixed,
    value: Mixed,
) {
    this.append_at(dictionary, L::Instruction_CollectionInsert, || ndx); // Throws
    // SAFETY: same contract.
    unsafe { log_operation(this, c"Insert", dictionary, &value, &key) } // Throws
}

/// `void Replication::dictionary_set(const CollectionBase&, size_t, Mixed, Mixed)`
///
/// # Safety
/// As for [`dictionary_insert`].
#[export_name = "_ZN5realm11Replication14dictionary_setERKNS_14CollectionBaseEmNS_5MixedES4_"]
pub unsafe extern "C-unwind" fn dictionary_set(
    this: &ReplicationBase,
    dictionary: &CollectionBase,
    ndx: usize,
    key: Mixed,
    value: Mixed,
) {
    this.append_at(dictionary, L::Instruction_CollectionSet, || ndx); // Throws
    // SAFETY: same contract.
    unsafe { log_operation(this, c"Set", dictionary, &value, &key) } // Throws
}

/// `void Replication::dictionary_erase(const CollectionBase&, size_t, Mixed)`
///
/// # Safety
/// The data of a string in `key` must be readable.
#[export_name = "_ZN5realm11Replication16dictionary_eraseERKNS_14CollectionBaseEmNS_5MixedE"]
pub unsafe extern "C-unwind" fn dictionary_erase(
    this: &ReplicationBase,
    dictionary: &CollectionBase,
    ndx: usize,
    key: Mixed,
) {
    this.append_at(dictionary, L::Instruction_CollectionErase, || ndx); // Throws
    if let Some(logger) = this.would_log(TRACE) {
        let path = named_path(dictionary); // Throws
        let args = [print_mixed(&key), print_path(&path)];
        log(logger, TRACE, c"   Erase %1 from '%2'", &args); // Throws
    }
}

// --- header-inline virtuals, destructors, vtable, RTTI ------------------------------

#[export_name = "_ZNK5realm11Replication16get_history_typeEv"]
pub extern "C" fn get_history_type(_this: *const u8) -> i32 {
    L::Replication_hist_None
}
#[export_name = "_ZNK5realm11Replication26get_history_schema_versionEv"]
pub extern "C" fn get_history_schema_version(_this: *const u8) -> i32 {
    0
}
#[export_name = "_ZNK5realm11Replication28is_upgradable_history_schemaEi"]
pub extern "C" fn is_upgradable_history_schema(_this: *const u8, _stored: i32) -> bool {
    false
}
#[export_name = "_ZN5realm11Replication22upgrade_history_schemaEi"]
pub extern "C" fn upgrade_history_schema(_this: *mut u8, _stored: i32) {}
#[export_name = "_ZN5realm11Replication18_get_history_writeEv"]
pub extern "C" fn get_history_write(_this: *mut u8) -> *mut u8 {
    core::ptr::null_mut()
}

/// `std::unique_ptr<_impl::History> _create_history_read()`: null.
///
/// # Safety
/// `ret` must be writable for a pointer.
#[export_name = "_ZN5realm11Replication20_create_history_readEv"]
pub unsafe extern "C" fn create_history_read(ret: *mut *mut u8, _this: *mut u8) -> *mut *mut u8 {
    // SAFETY: same contract.
    unsafe { ret.write(core::ptr::null_mut()) };
    ret
}
#[export_name = "_ZN5realm11Replication17prepare_changesetEPKcmm"]
pub extern "C" fn prepare_changeset(_this: *mut u8, _data: *const u8, _size: usize, orig_version: u64) -> u64 {
    orig_version.wrapping_add(1)
}
#[export_name = "_ZN5realm11Replication18finalize_changesetEv"]
pub extern "C" fn finalize_changeset(_this: *mut u8) {}

/// `Replication::~Replication()`, as the base of another object.
///
/// # Safety
/// `this` must be a constructed `Replication` that is not used again.
#[export_name = "_ZN5realm11ReplicationD2Ev"]
pub unsafe extern "C" fn replication_d2(this: *mut ReplicationBase) {
    // SAFETY: same contract.
    unsafe { ReplicationBase::destroy(this) }
}

/// `Replication::~Replication()`
///
/// # Safety
/// As for [`replication_d2`].
#[export_name = "_ZN5realm11ReplicationD1Ev"]
pub unsafe extern "C" fn replication_d1(this: *mut ReplicationBase) {
    // SAFETY: same contract.
    unsafe { replication_d2(this) }
}

/// The destructor of `delete`.
///
/// # Safety
/// As for [`replication_d2`]. It must be from `operator new`.
#[export_name = "_ZN5realm11ReplicationD0Ev"]
pub unsafe extern "C" fn replication_d0(this: *mut ReplicationBase) {
    // SAFETY: same contract.
    unsafe {
        replication_d2(this);
        operator_delete(this.cast(), size_of::<ReplicationBase>());
    }
}

#[export_name = "_ZTSN5realm11ReplicationE"]
pub static REPLICATION_TYPEINFO_NAME: [u8; 22] = name_bytes("N5realm11ReplicationE\0");

#[export_name = "_ZTIN5realm11ReplicationE"]
pub static REPLICATION_TYPEINFO: [Slot; 2] = class_type_info(&REPLICATION_TYPEINFO_NAME);

/// Byte offset (from the address point) of `prepare_changeset`.
const V_PREPARE_CHANGESET: usize = 0x128;
const _: () = assert!(V_PREPARE_CHANGESET == (39 - 2) * 8);

/// `vtable for Replication` (order from `objdump -r` of the oracle object).
#[export_name = "_ZTVN5realm11ReplicationE"]
pub static REPLICATION_VTABLE: [Slot; 41] = [
    Slot::new(core::ptr::null()),
    Slot::new(REPLICATION_TYPEINFO.as_ptr().cast()),
    Slot::new(replication_d1 as *const u8),
    Slot::new(replication_d0 as *const u8),
    Slot::new(add_class as *const u8),
    Slot::new(add_class_with_primary_key as *const u8),
    Slot::new(erase_class as *const u8),
    Slot::new(rename_class as *const u8),
    Slot::new(insert_column as *const u8),
    Slot::new(erase_column as *const u8),
    Slot::new(base::rename_column as *const u8),
    Slot::new(add_int as *const u8),
    Slot::new(set as *const u8),
    Slot::new(list_set as *const u8),
    Slot::new(list_insert as *const u8),
    Slot::new(list_move as *const u8),
    Slot::new(list_erase as *const u8),
    Slot::new(list_clear as *const u8),
    Slot::new(set_insert as *const u8),
    Slot::new(set_erase as *const u8),
    Slot::new(set_clear as *const u8),
    Slot::new(dictionary_insert as *const u8),
    Slot::new(dictionary_set as *const u8),
    Slot::new(dictionary_erase as *const u8),
    Slot::new(dictionary_clear as *const u8),
    Slot::new(create_object as *const u8),
    Slot::new(create_object_with_primary_key as *const u8),
    Slot::new(remove_object as *const u8),
    Slot::new(base::typed_link_change as *const u8),
    Slot::new(nullify_link as *const u8),
    Slot::new(link_list_nullify as *const u8),
    Slot::new(initialize as *const u8),
    Slot::new(get_history_type as *const u8),
    Slot::new(get_history_schema_version as *const u8),
    Slot::new(is_upgradable_history_schema as *const u8),
    Slot::new(upgrade_history_schema as *const u8),
    Slot::new(get_history_write as *const u8),
    Slot::new(create_history_read as *const u8),
    Slot::new(do_initiate_transact as *const u8),
    Slot::new(prepare_changeset as *const u8),
    Slot::new(finalize_changeset as *const u8),
];
