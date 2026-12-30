//! Port of `realm/table_view.cpp`: `TableView`, the result set of a query, or of the backlinks or the
//! collection of an object.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;

use crate::abi::layout as L;
use crate::abi::vtable::{address_point, name_bytes, si_class_type_info, Slot};
use crate::array::{
    query_state_base_dyncast, query_state_base_match_pattern, query_state_find_all_vec_match,
    query_state_find_all_vec_match_mixed, with_find_all_state,
};
use crate::cxx::operator_delete;
use crate::libstdcxx::{LocalVec, VecCell};
use crate::obj::Obj;
use crate::obj_list::ObjList;
use crate::query::q::Query;
use crate::query::q_exec::do_find_all;
use crate::race_detector::RaceDetector;
use crate::table::columns::get_opposite_column;
use crate::table::objects::batch_erase_objects;
use crate::table::{Table, TableVersion, TableVersions};
use crate::table_ref::const_table_ref_bool;
use crate::transaction::import::{import_obj, import_obj_list, import_table};
use crate::transaction::Transaction;
use crate::types::TableRef;

mod aggregate;
mod ordering;

pub(crate) use aggregate::{avg, max, min, sum};
pub(crate) use ordering::DescriptorOrdering;

const NULL_KEY: i64 = L::ObjKey_null_value;
const NULL_COL: i64 = L::ColKey_null_value;

/// `PayloadPolicy`
mod policy {
    pub(super) use crate::abi::layout::{
        PayloadPolicy_Copy as COPY, PayloadPolicy_Move as MOVE, PayloadPolicy_Stay as STAY,
    };
}

/// `TableView`. A reference to one is a promise that its tables, its objects and its source are alive for as long as their
/// refs say so.
#[derive(Clone)]
pub(crate) struct TableView {
    table: TableRef,
    /// The column with the links to `linked_obj`, if this is a view of backlinks.
    source_column: i64,
    linked_obj: Obj,
    /// The collection, if this is a view of one.
    collection: Option<ListBox>,
    ordering: DescriptorOrdering,
    query: Option<Query>,
    limit: usize,
    /// The versions of the tables that this depends on, when it was brought up to date.
    seen_versions: VecCell<TableVersion>,
    keys: VecCell<i64>,
    is_attached: Cell<bool>,
    race_detector: RaceDetector,
}

/// The collection of a view.
struct ListBox(Box<dyn ObjList>);

impl Clone for ListBox {
    fn clone(&self) -> Self {
        ListBox(self.0.clone_list()) // Throws
    }
}

/// `TableView()`: a view with no table, and no keys until it is attached.
impl Default for TableView {
    fn default() -> Self {
        TableView { is_attached: Cell::new(false), ..Self::new() }
    }
}

impl TableView {
    /// A view without a table, a source or keys.
    fn new() -> Self {
        TableView {
            table: TableRef::NULL,
            source_column: NULL_COL,
            linked_obj: Obj::null(),
            collection: None,
            ordering: DescriptorOrdering::new(),
            query: None,
            limit: usize::MAX,
            seen_versions: VecCell::new(),
            keys: VecCell::new(),
            is_attached: Cell::new(true),
            race_detector: RaceDetector::new(),
        }
    }

    /// `TableView(query, limit)`: a view that is empty until `do_sync()`.
    pub(crate) fn of_query(query: &Query, limit: usize) -> Self {
        TableView { table: query.table, limit, query: Some(query.clone()), ..Self::new() } // Throws
    }

    /// `TableView(parent)`: an empty view of the table, which depends on its version.
    pub(crate) fn of_table(table: TableRef) -> Self {
        let view = TableView { table, ..Self::new() };
        if view.has_table() {
            let table = view.table();
            view.seen_versions.push(TableVersion { table: table.key(), content_version: table.content_version() }); // Throws
        }
        view
    }

    /// `TableView(source_table, source_column, linked_obj)`: the backlinks to an object from this column.
    pub(crate) fn of_backlinks(source_table: TableRef, source_column: i64, linked_obj: Obj) -> Self {
        let view = TableView { table: source_table, source_column, linked_obj, ..Self::new() };
        if view.has_table() {
            for table in [view.table(), view.linked_obj.table()] {
                view.seen_versions.push(TableVersion { table: table.key(), content_version: table.content_version() }); // Throws
            }
        }
        view.do_sync(); // Throws
        view
    }

    /// `TableView(source, transaction, policy)`: a view of the same objects in another transaction. `MOVE` takes the keys out of
    /// the source.
    pub(crate) fn import(source: &TableView, transaction: &Transaction, policy: i32) -> Self {
        let mut view = TableView { source_column: source.source_column, ..Self::new() };
        let was_in_sync = source.is_in_sync(); // Throws
        view.query = source.query.as_ref().map(|query| Query::import(query, transaction, policy)); // Throws
        view.table = import_table(transaction.group(), source.table()); // Throws

        let source_group = source.table().parent_group().expect("the view is of a table in a group"); // Throws
        // SAFETY: only a view of a transaction can be handed over.
        let source_transaction = unsafe { Transaction::from_ptr(source_group.as_ptr()) };
        let is_same_version = source_transaction.version() == transaction.version();
        // SAFETY: the collection is as this type says.
        let collection = unsafe { import_obj_list(transaction.group(), source.list()) }; // Throws
        view.collection = collection.map(ListBox);
        if source.source_column != NULL_COL {
            // SAFETY: the object is as this type says.
            let imported = unsafe { import_obj(transaction.group(), &source.linked_obj) }; // Throws
            view.linked_obj = imported.unwrap_or(Obj::null());
        }
        if was_in_sync && policy != policy::STAY && is_same_version {
            view.remember_versions(); // Throws
        }

        if source.is_attached.get() {
            match policy {
                policy::COPY => view.keys.copy_from(&source.keys), // Throws
                policy::MOVE => view.keys.move_from(source.keys.take()),
                _ => {}
            }
        }
        if policy == policy::MOVE {
            source.seen_versions.clear();
        }
        view.ordering.assign(&source.ordering); // Throws
        view.limit = source.limit;
        view
    }

    /// `m_table`
    pub(crate) fn table_ref(&self) -> TableRef {
        self.table
    }

    /// `m_query`, if the view has one.
    pub(crate) fn query(&self) -> Option<&Query> {
        self.query.as_ref()
    }

    fn list(&self) -> Option<&dyn ObjList> {
        self.collection.as_ref().map(|list| &*list.0)
    }

    /// `size()`
    pub(crate) fn len(&self) -> usize {
        self.keys.len()
    }

    /// `get_key(ndx)`. Panics if there is no such key.
    pub(crate) fn key(&self, ndx: usize) -> i64 {
        self.keys.at(ndx)
    }

    /// Whether the table ref is not null or stale.
    fn has_table(&self) -> bool {
        // SAFETY: the ref is as this type says.
        unsafe { const_table_ref_bool(&self.table) }
    }

    /// `*m_table`. Throws if the ref is null or stale.
    pub(crate) fn table(&self) -> &Table {
        // SAFETY: the group keeps the accessor for as long as this can be used.
        unsafe { Table::from_ref(&self.table) } // Throws
    }

    /// `m_table->try_get_object(key)`
    fn find(&self, key: i64) -> Option<Obj> {
        self.table().clusters.find(key) // Throws
    }

    /// `m_table->is_valid(key)`
    fn has_object(&self, key: i64) -> bool {
        let clusters = &self.table().clusters; // Throws
        key != NULL_KEY && clusters.contains(key)
    }

    // --- Being up to date ---------------------------------------------------------------------------------

    /// `get_dependencies(versions)`: adds the versions of the tables that this depends on.
    pub(crate) fn add_dependencies(&self, versions: &mut TableVersions) {
        let mut add = |table: &Table| {
            let content_version = table.content_version();
            versions.push(TableVersion { table: table.key(), content_version }); // Throws
        };
        let table = self.has_table().then(|| self.table());
        if self.source_column != NULL_COL && self.linked_obj.table_ref() != TableRef::NULL {
            // SAFETY: the ref is as `Obj` says.
            if unsafe { const_table_ref_bool(&self.linked_obj.table_ref()) } {
                add(self.linked_obj.table()); // Throws
            }
        } else if let Some(query) = &self.query {
            query.add_versions(versions); // Throws
        } else {
            add(table.expect("a view of a collection has a table")); // Throws
        }
        // The tables that this is sorted by.
        if let Some(table) = table {
            self.ordering.add_versions(table.parent_group(), versions); // Throws
        }
    }

    /// `get_dependency_versions()`
    fn dependencies(&self) -> LocalVec<TableVersion> {
        let mut versions = LocalVec::new();
        self.add_dependencies(&mut versions.0); // Throws
        versions
    }

    /// `m_last_seen_versions == get_dependency_versions()`
    fn has_seen_versions(&self) -> bool {
        let current = self.dependencies(); // Throws
        // This only reads the view, because more than one thread can ask if it is in sync.
        let seen = self.seen_versions.iter().map(|table| table.content_version);
        seen.eq(current.0.as_slice().iter().map(|table| table.content_version))
    }

    /// `get_dependencies(m_last_seen_versions)`, which is empty. Its buffer is used again.
    fn remember_versions(&self) {
        let mut versions = self.seen_versions.take();
        self.add_dependencies(&mut versions.0); // Throws
        self.seen_versions.move_from(versions);
    }

    /// `is_in_sync()`
    pub(crate) fn is_in_sync(&self) -> bool {
        self.has_table() && self.has_seen_versions() // Throws
    }

    /// `sync_if_needed()`
    pub(crate) fn sync_if_needed(&self) {
        // Throws
        if !self.is_in_sync() {
            self.do_sync();
        }
    }

    /// `do_sync()`: finds the objects again.
    pub(crate) fn do_sync(&self) {
        let _section = self.race_detector.enter(); // Throws
        self.seen_versions.clear();
        // Throws
        if let Some(collection) = self.list() {
            self.keys.clear();
            for ndx in 0..collection.len() {
                self.keys.push(collection.key(ndx));
            }
        } else if self.source_column != NULL_COL {
            self.keys.clear();
            // The view is empty if the column was removed.
            if self.has_table() && self.linked_obj.is_valid() && self.table().has_column(self.source_column) {
                let backlink_column = get_opposite_column(self.table(), self.source_column);
                let backlinks = self.linked_obj.all_backlinks(backlink_column);
                backlinks.iter().for_each(|key| self.keys.push(*key));
            }
        } else {
            self.run_query();
        }
        self.apply_descriptors(&self.ordering); // Throws
        self.remember_versions(); // Throws
    }

    /// The part of `do_sync()` for a view of a query.
    fn run_query(&self) {
        // Without a query this throws, as it does without a table.
        // SAFETY: the table is as this type says.
        unsafe { Table::from_ref(&self.query.as_ref().map_or(TableRef::NULL, |query| query.table)) }; // Throws
        let query = self.query.as_ref().expect("there is a table");
        if self.is_attached.replace(true) {
            self.keys.clear();
        }
        if let Some(list) = query.list() {
            list.sync_if_needed(); // Throws
        }
        let first_limit = self.ordering.get(0).and_then(|descriptor| descriptor.as_limit());
        let limit = first_limit.map_or(self.limit, |limit| limit.min(self.limit));
        let vtable = address_point(&QUERY_STATE_FIND_ALL_VEC_VTABLE);
        // `do_find_all(QueryStateFindAll(keys, limit))`: adds the keys of the objects that match.
        // SAFETY: this is a query. It adds to the keys only through the state.
        unsafe { with_find_all_state(vtable, limit, self.keys.as_ptr(), |state| do_find_all(query.as_ptr(), state)) } // Throws
    }

    /// `apply_descriptor_ordering(ordering)`
    pub(crate) fn set_ordering(&self, ordering: &DescriptorOrdering) {
        self.ordering.assign(ordering); // Throws
        self.collect_dependencies(); // Throws
        self.do_sync(); // Throws
    }

    // --- The rest -----------------------------------------------------------------------------------------

    /// `is_in_table_order()`
    pub(crate) fn is_in_table_order(&self) -> bool {
        if !self.has_table() || self.collection.is_some() || self.source_column != NULL_COL {
            return false;
        }
        let Some(query) = &self.query else { return false };
        query.table(); // Throws
        query.list().is_none() && !self.ordering.will_apply_sort()
    }

    /// `clear()`: removes the objects of the view from their table.
    pub(crate) fn clear(&self) {
        self.table(); // Throws

        // If only one object of each value is in the view, then others with this value can take the place of
        // those that are removed, so the view is not up to date.
        let stays_in_sync = self.has_seen_versions() && !self.ordering.will_apply_distinct(); // Throws

        // SAFETY: only this has a reference to the keys. The table does not know the view.
        let keys = unsafe { &mut *self.keys.as_ptr() };
        let mut num_valid = 0;
        for ndx in 0..keys.len() {
            let key = keys.as_slice()[ndx];
            // Throws
            if self.has_object(key) {
                keys.as_mut_slice()[num_valid] = key;
                num_valid += 1;
            }
        }
        keys.truncate(num_valid);
        batch_erase_objects(self.table(), keys); // Throws

        if stays_in_sync {
            self.seen_versions.move_from(self.dependencies()); // Throws
        }
    }
}

impl ObjList for TableView {
    fn len(&self) -> usize {
        self.len()
    }

    fn key(&self, ndx: usize) -> i64 {
        self.key(ndx)
    }

    fn object(&self, ndx: usize) -> Obj {
        self.find(self.key(ndx)).unwrap_or(Obj::null()) // Throws
    }

    fn sync_if_needed(&self) {
        self.sync_if_needed() // Throws
    }

    fn add_dependencies(&self, versions: &mut TableVersions) {
        self.add_dependencies(versions) // Throws
    }

    fn clone_list(&self) -> Box<dyn ObjList> {
        Box::new(self.clone()) // Throws
    }
}

// --- `QueryStateFindAll<std::vector<ObjKey>>` -------------------------------------------------------------

pub extern "C" fn query_state_find_all_vec_d1(_this: *mut u8) {}
/// # Safety
/// `this` must be a `QueryStateFindAll<std::vector<ObjKey>>` from `operator new` that is not used again.
pub unsafe extern "C" fn query_state_find_all_vec_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { operator_delete(this, L::QueryStateFindAllVec_SIZE) };
}

extern "C" {
    #[link_name = "_ZTIN5realm14QueryStateBaseE"]
    static TI_QUERY_STATE_BASE: u8;
}

pub static TS_QUERY_STATE_FIND_ALL_VEC: [u8; 59] =
    name_bytes("N5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEEE\0");
pub static TI_QUERY_STATE_FIND_ALL_VEC: [Slot; 3] =
    si_class_type_info(&TS_QUERY_STATE_FIND_ALL_VEC, &raw const TI_QUERY_STATE_BASE);

/// Offset-to-top, typeinfo, D1, D0, match(size_t, Mixed), match(size_t), match_pattern, dyncast.
pub static QUERY_STATE_FIND_ALL_VEC_VTABLE: [Slot; 8] = [
    Slot::new(core::ptr::null()),
    Slot::new(TI_QUERY_STATE_FIND_ALL_VEC.as_ptr().cast()),
    Slot::new(query_state_find_all_vec_d1 as *const u8),
    Slot::new(query_state_find_all_vec_d0 as *const u8),
    Slot::new(query_state_find_all_vec_match_mixed as *const u8),
    Slot::new(query_state_find_all_vec_match as *const u8),
    Slot::new(query_state_base_match_pattern as *const u8),
    Slot::new(query_state_base_dyncast as *const u8),
];
