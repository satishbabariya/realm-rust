//! `Replication` as a type, for the code that calls its virtual functions.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::ptr::null_mut;
use core::ffi::CStr;

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::db::Db;
use crate::dictionary::base::DictionaryBase;
use crate::global_key::GlobalKey;
use crate::history::handle::{HistoryRef, OwnedHistory};
use crate::logger::Logger;
use crate::lst::ListBase;
use crate::set::SetBase;
use crate::table::Table;
use crate::types::{Printable, StringData};

extern "C" {
    #[link_name = "_ZN5realm4util11LogCategory6objectE"]
    static LOG_CATEGORY_OBJECT: u8;
}

/// `Logger::Level::debug`
const LOG_DEBUG: i32 = 5;

/// A C++ `Replication`. A reference to one is a promise that it is constructed and that it
/// outlives the reference. Other pointers reach it at the same time, so all of it is a cell.
#[repr(C, align(8))]
pub struct Replication(UnsafeCell<[u8; L::Replication_SIZE]>);

/// Calls the virtual function in a slot, which has these parameters after `this`.
macro_rules! call_virtual {
    ($this:expr, $slot:expr, ($($arg:expr => $type:ty),*) $(-> $ret:ty)?) => {{
        let this = $this.as_ptr();
        vtable_fn::<unsafe extern "C-unwind" fn(*mut u8, $($type),*) $(-> $ret)?>(this, $slot)(this, $($arg),*)
    }};
}

impl Replication {
    /// # Safety
    /// `this` must be null or a constructed `Replication` that stays alive during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> Option<&'a Replication> {
        // SAFETY: same contract.
        unsafe { this.cast::<Replication>().as_ref() }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.0.get().cast()
    }

    /// `add_class(TableKey, StringData name, Table::Type)`
    pub(crate) fn add_class(&self, key: u32, name: StringData, table_type: u8) {
        let slot = L::Replication_add_class_VSLOT;
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, slot, (key => u32, name => StringData, table_type.into() => i32)) } // Throws
    }

    /// `add_class_with_primary_key(TableKey, StringData name, DataType, StringData pk_name, bool nullable,
    /// Table::Type)`
    pub(crate) fn add_class_with_primary_key(
        &self,
        key: u32,
        name: StringData,
        pk_type: i32,
        pk_name: StringData,
        nullable: bool,
        table_type: u8,
    ) {
        let slot = L::Replication_add_class_with_primary_key_VSLOT;
        // SAFETY: as in `insert_column`.
        unsafe {
            call_virtual!(self, slot, (
                key => u32, name => StringData, pk_type => i32, pk_name => StringData, nullable.into() => u32,
                table_type.into() => i32
            )) // Throws
        }
    }

    /// `insert_column(const Table*, ColKey, DataType, StringData, Table* target)`
    pub(crate) fn insert_column(
        &self,
        table: &Table,
        col_key: i64,
        data_type: i32,
        name: StringData,
        target: Option<&Table>,
    ) {
        let target = target.map_or(core::ptr::null(), |target| target.as_ptr().cast_const());
        // SAFETY: the object is valid. These are the slot and the parameters of the function.
        unsafe {
            call_virtual!(self, 0x30, (table.as_ptr() => *const u8, col_key => i64, data_type => i32, name => StringData, target => *const u8)) // Throws
        }
    }

    /// `erase_column(const Table*, ColKey)`
    pub(crate) fn erase_column(&self, table: &Table, col_key: i64) {
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0x38, (table.as_ptr() => *const u8, col_key => i64)) } // Throws
    }

    /// `rename_column(const Table*, ColKey, StringData)`
    pub(crate) fn rename_column(&self, table: &Table, col_key: i64, name: StringData) {
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0x40, (table.as_ptr() => *const u8, col_key => i64, name => StringData)) } // Throws
    }

    /// `create_object(const Table*, GlobalKey)`
    pub(crate) fn create_object(&self, table: &Table, id: GlobalKey) {
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0xb8, (table.as_ptr() => *const u8, id => GlobalKey)) } // Throws
    }

    /// `create_object_with_primary_key(const Table*, ObjKey, Mixed)`
    pub(crate) fn create_object_with_primary_key(&self, table: &Table, key: i64, primary_key: Mixed) {
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0xc0, (table.as_ptr() => *const u8, key => i64, primary_key => Mixed)) } // Throws
    }

    /// `remove_object(const Table*, ObjKey)`
    pub(crate) fn remove_object(&self, table: &Table, key: i64) {
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0xc8, (table.as_ptr() => *const u8, key => i64)) } // Throws
    }

    /// `create_linked_object(const Table*, ObjKey)`, which is not virtual.
    pub(crate) fn create_linked_object(&self, table: &Table, key: i64) {
        // SAFETY: both objects are valid.
        unsafe { super::create_linked_object(self.as_ptr(), table.as_ptr(), key) } // Throws
    }

    /// `typed_link_change(const Table* source, ColKey, TableKey destination)`
    pub(crate) fn typed_link_change(&self, table: &Table, col_key: i64, destination: u32) {
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0xd0, (table.as_ptr() => *const u8, col_key => i64, destination => u32)) } // Throws
    }

    /// `set(const Table*, ColKey, ObjKey, Mixed, instr_Set)`
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn set(&self, table: &Table, col_key: i64, key: i64, value: Mixed) {
        // SAFETY: same contract.
        unsafe { self.set_or_default(table, col_key, key, value, false) } // Throws
    }

    /// `set(const Table*, ColKey, ObjKey, Mixed, is_default ? instr_SetDefault : instr_Set)`
    ///
    /// # Safety
    /// As for [`set`](Self::set).
    pub(crate) unsafe fn set_or_default(&self, table: &Table, col_key: i64, key: i64, value: Mixed, is_default: bool) {
        let instr = if is_default { L::Instruction_SetDefault } else { L::Instruction_Set } as i32;
        // SAFETY: as in `insert_column`.
        unsafe {
            call_virtual!(
                self,
                0x50,
                (table.as_ptr() => *const u8, col_key => i64, key => i64, value => Mixed, instr => i32)
            )
            // Throws
        }
    }

    /// `add_int(const Table*, ColKey, ObjKey, int64_t)`
    pub(crate) fn add_int(&self, table: &Table, col_key: i64, key: i64, value: i64) {
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0x48, (table.as_ptr() => *const u8, col_key => i64, key => i64, value => i64)) }
        // Throws
    }

    /// `nullify_link(const Table*, ColKey, ObjKey)`
    pub(crate) fn nullify_link(&self, table: &Table, col_key: i64, key: i64) {
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0xd8, (table.as_ptr() => *const u8, col_key => i64, key => i64)) } // Throws
    }

    /// `list_set(const CollectionBase&, size_t ndx, Mixed)`
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn list_set(&self, list: &ListBase, ndx: usize, value: Mixed) {
        let list = core::ptr::from_ref(list).cast();
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0x58, (list => *const u8, ndx => usize, value => Mixed)) } // Throws
    }

    /// `list_insert(const CollectionBase&, size_t ndx, Mixed, size_t prior_size)`
    ///
    /// # Safety
    /// As for [`list_set`](Self::list_set).
    pub(crate) unsafe fn list_insert(&self, list: &ListBase, ndx: usize, value: Mixed, prior_len: usize) {
        let list = core::ptr::from_ref(list).cast();
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0x60, (list => *const u8, ndx => usize, value => Mixed, prior_len => usize)) }
        // Throws
    }

    /// `list_move(const CollectionBase&, size_t from, size_t to)`
    pub(crate) fn list_move(&self, list: &ListBase, from: usize, to: usize) {
        let list = core::ptr::from_ref(list).cast();
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0x68, (list => *const u8, from => usize, to => usize)) } // Throws
    }

    /// `list_erase(const CollectionBase&, size_t ndx)`
    pub(crate) fn list_erase(&self, list: &ListBase, ndx: usize) {
        let list = core::ptr::from_ref(list).cast();
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0x70, (list => *const u8, ndx => usize)) } // Throws
    }

    /// `link_list_nullify(const Lst<ObjKey>&, size_t ndx)`
    pub(crate) fn link_list_nullify(&self, list: &ListBase, ndx: usize) {
        let list = core::ptr::from_ref(list).cast();
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0xe0, (list => *const u8, ndx => usize)) } // Throws
    }

    /// `list_clear(const CollectionBase&)`
    pub(crate) fn list_clear(&self, list: &ListBase) {
        let list = core::ptr::from_ref(list).cast();
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0x78, (list => *const u8)) } // Throws
    }

    /// `set_insert(const CollectionBase&, size_t ndx, Mixed)`
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn set_insert(&self, set: &SetBase, ndx: usize, value: Mixed) {
        let slot = L::Replication_set_insert_VSLOT;
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, slot, (set => &SetBase, ndx => usize, value => Mixed)) } // Throws
    }

    /// `set_erase(const CollectionBase&, size_t ndx, Mixed)`
    ///
    /// # Safety
    /// As for [`set_insert`](Self::set_insert).
    pub(crate) unsafe fn set_erase(&self, set: &SetBase, ndx: usize, value: Mixed) {
        let slot = L::Replication_set_erase_VSLOT;
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, slot, (set => &SetBase, ndx => usize, value => Mixed)) } // Throws
    }

    /// `set_clear(const CollectionBase&)`
    pub(crate) fn set_clear(&self, set: &SetBase) {
        let slot = L::Replication_set_clear_VSLOT;
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, slot, (set => &SetBase)) } // Throws
    }

    /// `get_history_type()`
    pub(crate) fn history_type(&self) -> i32 {
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, L::Replication_get_history_type_VSLOT, () -> i32) } // Throws
    }

    /// `get_history_type() == hist_SyncClient`
    pub(crate) fn is_sync_client(&self) -> bool {
        self.history_type() == L::Replication_hist_SyncClient
    }

    /// `initialize(db)`
    pub(crate) fn initialize(&self, db: &Db) {
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0xe8, (db => &Db)) } // Throws
    }

    /// `get_history_schema_version()`
    pub(crate) fn history_schema_version(&self) -> i32 {
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0xf8, () -> i32) }
    }

    /// `is_upgradable_history_schema(stored_version)`
    pub(crate) fn is_upgradable_history_schema(&self, stored_version: i32) -> bool {
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0x100, (stored_version => i32) -> bool) }
    }

    /// `upgrade_history_schema(stored_version)`, in a write transaction.
    pub(crate) fn upgrade_history_schema(&self, stored_version: i32) {
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, 0x108, (stored_version => i32)) } // Throws
    }

    /// `_get_history_write()`: the history for write transactions.
    pub(crate) fn history_write(&self) -> Option<HistoryRef<'_>> {
        // SAFETY: as in `insert_column`. The replication owns the history.
        unsafe { HistoryRef::from_ptr(call_virtual!(self, 0x110, () -> *mut u8)) } // Throws
    }

    /// `_create_history_read()`: a new history for a read transaction.
    pub(crate) fn create_history_read(&self) -> Option<OwnedHistory> {
        let mut history = null_mut::<u8>();
        // SAFETY: the object is valid. The function writes a `unique_ptr`, which is null or owns a history.
        unsafe {
            type Create = unsafe extern "C-unwind" fn(*mut *mut u8, *mut u8) -> *mut *mut u8;
            vtable_fn::<Create>(self.as_ptr(), 0x118)(&mut history, self.as_ptr()); // Throws
            OwnedHistory::from_raw(history)
        }
    }

    /// `get_uncommitted_changes()`: the log of this write transaction.
    pub(crate) fn uncommitted_changes(&self) -> &[u8] {
        // SAFETY: the object is valid. The encoder has written these bytes, which stay until the next change.
        unsafe {
            let (data, size) = super::uncommitted_changes(self.as_ptr());
            if size == 0 {
                &[]
            } else {
                core::slice::from_raw_parts(data, size)
            }
        }
    }

    /// `initiate_transact(group, current_version, history_updated)`
    ///
    /// # Safety
    /// `group` must be a `Group` in a write transaction, that exists until the end of that.
    pub(crate) unsafe fn initiate_transact(&self, group: *mut u8, current_version: u64, history_updated: bool) {
        // SAFETY: same contract. The slot is that of `do_initiate_transact`.
        unsafe {
            if let Some(history) = self.history_write() {
                history.set_group(group, history_updated); // Throws
            }
            let updated = u32::from(history_updated);
            call_virtual!(self, 0x120, (group => *mut u8, current_version => u64, updated => u32)); // Throws
            super::unselect_all(self.as_ptr());
        }
    }

    /// `prepare_commit(orig_version)`: adds the changes to the history. Returns the new version.
    pub(crate) fn prepare_commit(&self, orig_version: u64) -> u64 {
        // SAFETY: the object is valid.
        unsafe { super::prepare_commit(self.as_ptr(), orig_version) } // Throws
    }

    /// `finalize_commit()`
    pub(crate) fn finalize_commit(&self) {
        // SAFETY: as in `insert_column`. The slot is that of `finalize_changeset`.
        unsafe { call_virtual!(self, 0x130, ()) }
    }

    /// `set_logger(logger)`
    ///
    /// # Safety
    /// `logger` must be null, or a `Logger` for as long as this is used.
    pub(crate) unsafe fn set_logger(&self, logger: *const Logger) {
        // SAFETY: the object is valid, and has the pointer at this offset.
        unsafe { self.as_ptr().add(L::Replication_m_logger).cast::<*const Logger>().write(logger) }
    }

    /// `get_logger()`, which can be null.
    pub(crate) fn logger(&self) -> *mut u8 {
        // SAFETY: the object is valid, and has the pointer at this offset.
        unsafe { *self.as_ptr().add(L::Replication_m_logger).cast() }
    }

    /// `dictionary_insert(const CollectionBase&, size_t ndx, Mixed key, Mixed value)`
    ///
    /// # Safety
    /// The data of a string or binary in `key` and `value` must be readable.
    pub(crate) unsafe fn dictionary_insert(&self, dictionary: &DictionaryBase, ndx: usize, key: Mixed, value: Mixed) {
        let slot = L::Replication_dictionary_insert_VSLOT;
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, slot, (dictionary => &DictionaryBase, ndx => usize, key => Mixed, value => Mixed)) }
        // Throws
    }

    /// `dictionary_set(const CollectionBase&, size_t ndx, Mixed key, Mixed value)`
    ///
    /// # Safety
    /// As for [`dictionary_insert`](Self::dictionary_insert).
    pub(crate) unsafe fn dictionary_set(&self, dictionary: &DictionaryBase, ndx: usize, key: Mixed, value: Mixed) {
        let slot = L::Replication_dictionary_set_VSLOT;
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, slot, (dictionary => &DictionaryBase, ndx => usize, key => Mixed, value => Mixed)) }
        // Throws
    }

    /// `dictionary_erase(const CollectionBase&, size_t ndx, Mixed key)`
    ///
    /// # Safety
    /// As for [`dictionary_insert`](Self::dictionary_insert).
    pub(crate) unsafe fn dictionary_erase(&self, dictionary: &DictionaryBase, ndx: usize, key: Mixed) {
        let slot = L::Replication_dictionary_erase_VSLOT;
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, slot, (dictionary => &DictionaryBase, ndx => usize, key => Mixed)) } // Throws
    }

    /// `dictionary_clear(const CollectionBase&)`
    pub(crate) fn dictionary_clear(&self, dictionary: &DictionaryBase) {
        let slot = L::Replication_dictionary_clear_VSLOT;
        // SAFETY: as in `insert_column`.
        unsafe { call_virtual!(self, slot, (dictionary => &DictionaryBase)) } // Throws
    }

    /// `if (auto logger = would_log(debug)) logger->log(LogCategory::object, debug, fmt, args...)`.
    /// The format may use no more than the `args`.
    pub(crate) fn log_object<const N: usize>(&self, fmt: &CStr, args: impl FnOnce() -> [Printable; N]) {
        use crate::db::{logger_category, logger_do_log, would_log};
        let logger = self.logger();
        if logger.is_null() {
            return;
        }
        let category = &raw const LOG_CATEGORY_OBJECT;
        // SAFETY: the logger is live, and a `Printable` borrows what it prints.
        unsafe {
            // `would_log` asks about the category of the logger, and `log` about that of the message.
            if would_log(logger, logger_category(logger), LOG_DEBUG) && would_log(logger, category, LOG_DEBUG) {
                logger_do_log(logger, category, LOG_DEBUG, fmt, &args()); // Throws
            }
        }
    }
}
