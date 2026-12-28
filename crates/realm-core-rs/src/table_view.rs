//! Port of `realm/table_view.cpp`: `TableView`, the result set of a query, or of the backlinks or the
//! collection of an object.
//!
//! The traces reach `do_sync()`, `apply_descriptors()` and `apply_descriptor_ordering()` on every `query` line,
//! in a write transaction before compaction. So every heap allocation is as in C++: its size, its order, and
//! which bytes are written.
//!
//! table_view.o is the only object that emits the vtable and RTTI of `TableView` and of
//! `QueryStateFindAll<std::vector<ObjKey>>`, and the inline virtuals of `TableView`, so they are here too. The
//! copy constructor and the destructor of `TableView` are in query/inline.rs.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, UnsafeCell};
use core::marker::PhantomData;
use core::mem::{offset_of, size_of, MaybeUninit};
use core::ops::ControlFlow;

use crate::abi::layout as L;
use crate::abi::vtable::{address_point, name_bytes, si_class_type_info, Slot};
use crate::array::{
    query_state_base_dyncast, query_state_base_match_pattern, query_state_find_all_vec_match,
    query_state_find_all_vec_match_mixed, with_find_all_state,
};
use crate::bpt::export;
use crate::cxx::{operator_delete, CxxObj, OnUnwind};
use crate::libstdcxx::{CxxBox, LocalVec, VecCell};
use crate::obj::Obj;
use crate::obj_list::{obj_list_get_owning_col_key, obj_list_get_owning_obj, obj_list_matches, ObjList, ObjListBox};
use crate::query::inline::{table_view_copy, table_view_d0, table_view_d1};
use crate::query::q::{query_copy_assign, query_copy_c1, query_d1, query_import_c1, query_move_c1};
use crate::query::q_exec::{do_find_all, get_outside_versions};
use crate::race_detector::RaceDetector;
use crate::sort_descriptor::ordering_get_description;
use crate::table::columns::get_opposite_column;
use crate::table::objects::batch_erase_objects;
use crate::table::{Table, TableVersion, TableVersions};
use crate::table_ref::const_table_ref_bool;
use crate::to_json::obj_to_json;
use crate::to_string::{OStream, Ostream};
use crate::transaction::import::{import_obj, import_obj_list, import_table};
use crate::transaction::Transaction;
use crate::types::TableRef;

mod aggregate;
mod ordering;

pub(crate) use aggregate::{avg, max, min, sum};
use ordering::{Descriptor, FilterDescriptor};
pub(crate) use ordering::DescriptorOrdering;
pub(crate) use ordering::{with_sort_descriptor, with_sort_descriptor_copy};

const NULL_KEY: i64 = L::ObjKey_null_value;
const NULL_COL: i64 = L::ColKey_null_value;

/// `PayloadPolicy`
mod policy {
    pub(super) use crate::abi::layout::{
        PayloadPolicy_Copy as COPY, PayloadPolicy_Move as MOVE, PayloadPolicy_Stay as STAY,
    };
}

/// `TableView`. A reference to one is a promise that it is constructed, and that its tables, its objects and
/// its source are alive for as long as their refs say so.
///
/// It must stay in place, because its query points into itself.
#[repr(C)]
pub struct TableView {
    vtable: *const u8,
    table: Cell<TableRef>,
    /// The column with the links to `linked_obj`, if this is a view of backlinks.
    source_column: i64,
    linked_obj: Obj,
    /// The collection, if this is a view of one.
    collection: Option<ObjListBox>,
    ordering: DescriptorOrdering,
    query: OptQuery,
    limit: Cell<usize>,
    /// The versions of the tables that this depends on, when it was brought up to date.
    seen_versions: VecCell<TableVersion>,
    /// `m_key_values`, which is a vector with a flag.
    keys: VecCell<i64>,
    is_attached: WordFlag,
    race_detector: RaceDetector,
}

/// A flag that takes a whole word.
#[repr(C, align(8))]
struct WordFlag(Cell<bool>);

const _: () = {
    assert!(size_of::<TableView>() == L::TableView_SIZE);
    assert!(offset_of!(TableView, table) == L::TableView_m_table);
    assert!(offset_of!(TableView, source_column) == L::TableView_m_source_column_key);
    assert!(offset_of!(TableView, linked_obj) == L::TableView_m_linked_obj);
    assert!(offset_of!(TableView, collection) == L::TableView_m_collection_source);
    assert!(offset_of!(TableView, ordering) == L::TableView_m_descriptor_ordering);
    assert!(offset_of!(TableView, query) == L::TableView_m_query);
    assert!(offset_of!(TableView, limit) == L::TableView_m_limit);
    assert!(offset_of!(TableView, seen_versions) == L::TableView_m_last_seen_versions);
    assert!(offset_of!(TableView, keys) == L::TableView_m_key_values);
    assert!(offset_of!(TableView, is_attached) == L::TableView_m_key_values + L::KeyValues_m_attached);
    assert!(offset_of!(TableView, race_detector) == L::TableView_m_race_detector);
};

// --- The query --------------------------------------------------------------------------------------------

/// `std::optional<Query>`
#[repr(C)]
struct OptQuery {
    query: UnsafeCell<MaybeUninit<[u64; L::Query_SIZE / 8]>>,
    is_some: Cell<bool>,
}
const _: () = assert!(offset_of!(OptQuery, is_some) == L::Query_SIZE);

/// The `Query` of a view.
#[derive(Clone, Copy)]
struct Query<'a>(*mut u8, PhantomData<&'a OptQuery>);

impl OptQuery {
    const fn none() -> Self {
        OptQuery { query: UnsafeCell::new(MaybeUninit::zeroed()), is_some: Cell::new(false) }
    }

    fn get(&self) -> Option<Query<'_>> {
        self.is_some.get().then(|| Query(self.query.get().cast(), PhantomData))
    }

    /// The copy assignment.
    ///
    /// # Safety
    /// `query` must be a constructed `Query`. This must stay in place.
    unsafe fn assign(&self, query: *const u8) {
        // SAFETY: same contract. Without a query there is room for one.
        unsafe {
            if let Some(this) = self.get() {
                query_copy_assign(this.0, query); // Throws
            } else {
                query_copy_c1(self.query.get().cast(), query); // Throws
                self.is_some.set(true);
            }
        }
    }

    /// `emplace(Query(source, transaction, policy))`, if this is empty.
    ///
    /// # Safety
    /// This must stay in place.
    unsafe fn import(&self, source: Query, transaction: &Transaction, policy: i32) {
        assert!(!self.is_some.get());
        let mut imported = CxxObj::<{ L::Query_SIZE / 8 }>::new();
        // SAFETY: same contract. The queries are constructed before they are used.
        unsafe {
            query_import_c1(imported.ptr(), source.0, transaction.as_ptr(), policy); // Throws
            imported.constructed(|query| query_d1(query));
            query_move_c1(self.query.get().cast(), imported.ptr()); // Throws
        }
        self.is_some.set(true);
        imported.destroy();
    }
}

impl<'a> Query<'a> {
    /// `m_table`
    fn table_ref(self) -> TableRef {
        // SAFETY: the query is constructed, and has the ref at this offset.
        unsafe { self.0.add(L::Query_m_table).cast::<TableRef>().read() }
    }

    /// `m_view`: the list that the query searches, if it is not the whole table.
    fn list(self) -> Option<&'a ObjList> {
        // SAFETY: the query is constructed. The list is alive for as long as the query has it.
        unsafe { ObjList::from_ptr(self.0.add(L::Query_m_view).cast::<*const u8>().read()) }
    }

    /// `m_source_table_view`
    fn source_view(self) -> Option<&'a TableView> {
        // SAFETY: as in `list`.
        unsafe { self.0.add(L::Query_m_source_table_view).cast::<*const TableView>().read().as_ref() }
    }

    /// `get_outside_versions(versions)`: adds the versions of the tables that the query depends on.
    fn add_versions(self, versions: &mut TableVersions) {
        // SAFETY: the query is constructed.
        unsafe { get_outside_versions(self.0, (&raw mut *versions).cast()) } // Throws
    }

    /// `do_find_all(QueryStateFindAll(keys, limit))`: adds the keys of the objects that match.
    fn find_all(self, limit: usize, keys: &VecCell<i64>) {
        let vtable = address_point(&QUERY_STATE_FIND_ALL_VEC_VTABLE);
        // SAFETY: the query is constructed. It adds to the keys only through the state.
        unsafe { with_find_all_state(vtable, limit, keys.as_ptr(), |state| do_find_all(self.0, state)) } // Throws
    }
}

// --- TableView --------------------------------------------------------------------------------------------

impl TableView {
    /// # Safety
    /// `this` must be a constructed `TableView`, as this type says, during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a TableView {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        (&raw const *self).cast_mut().cast()
    }

    /// A view without a table, a source or keys.
    fn new() -> Self {
        TableView {
            vtable: address_point(&TABLE_VIEW_VTABLE),
            table: Cell::new(TableRef::NULL),
            source_column: NULL_COL,
            linked_obj: Obj::null(),
            collection: None,
            ordering: DescriptorOrdering::new(),
            query: OptQuery::none(),
            limit: Cell::new(usize::MAX),
            seen_versions: VecCell::new(),
            keys: VecCell::new(),
            is_attached: WordFlag(Cell::new(true)),
            race_detector: RaceDetector::new(),
        }
    }

    /// `~TableView()`
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe { table_view_d1(this.cast()) }
    }

    /// `new TableView(*this)`
    fn clone_to_box(&self) -> CxxBox<TableView> {
        // SAFETY: this constructs a view.
        unsafe { CxxBox::construct(|copy: *mut TableView| table_view_copy(copy.cast(), self.as_ptr())) } // Throws
    }

    /// `TableView(source_table, source_column, linked_obj)` or `TableView(collection)`: a view that is empty until
    /// `do_sync()`. It depends on the version of each table in `tables`.
    ///
    /// # Safety
    /// `this` must be writable. The tables must be as this type says.
    pub(crate) unsafe fn construct(
        this: *mut Self,
        source_table: TableRef,
        source_column: i64,
        linked_obj: Obj,
        collection: Option<ObjListBox>,
        tables: &[TableRef],
    ) {
        // SAFETY: same contract.
        unsafe {
            let table = Cell::new(source_table);
            this.write(TableView { table, source_column, linked_obj, collection, ..Self::new() });
            let constructed = OnUnwind::new(this, Self::destroy);
            for table in tables {
                let content_version = Table::from_ref(table).content_version(); // Throws
                let table = Table::from_ref(table).key(); // Throws
                (*this).seen_versions.push(TableVersion { table, content_version }); // Throws
            }
            constructed.disarm();
        }
    }

    /// `TableView(source, transaction, policy)`: a view of the same objects in another transaction.
    ///
    /// # Safety
    /// `this` must be writable, and stay in place.
    unsafe fn construct_imported(this: *mut Self, source: &TableView, transaction: &Transaction, policy: i32) {
        // SAFETY: same contract. The view is constructed before anything can throw.
        unsafe {
            this.write(TableView { source_column: source.source_column, ..Self::new() });
            let constructed = OnUnwind::new(this, Self::destroy);
            (*this).import(source, transaction, policy); // Throws
            constructed.disarm();
        }
    }

    /// The rest of the constructor, for a view that is empty.
    fn import(&mut self, source: &TableView, transaction: &Transaction, policy: i32) {
        let was_in_sync = source.is_in_sync(); // Throws
        if let Some(query) = source.query.get() {
            // SAFETY: a view stays in place.
            unsafe { self.query.import(query, transaction, policy) }; // Throws
        }
        // C++ does this twice.
        self.table.set(import_table(transaction.group(), source.table())); // Throws

        let source_group = source.table().parent_group().expect("the view is of a table in a group"); // Throws
        // SAFETY: only a view of a transaction can be handed over.
        let source_transaction = unsafe { Transaction::from_ptr(source_group.as_ptr()) };
        let is_same_version = source_transaction.version() == transaction.version();
        // SAFETY: the collection is as this type says.
        self.collection = unsafe { import_obj_list(transaction.group(), source.collection.as_deref()) }; // Throws
        if source.source_column != NULL_COL {
            // SAFETY: the object is as this type says.
            let imported = unsafe { import_obj(transaction.group(), &source.linked_obj) }; // Throws
            self.linked_obj = imported.unwrap_or(Obj::null());
        }
        if was_in_sync && policy != policy::STAY && is_same_version {
            self.remember_versions(); // Throws
        }

        self.is_attached.0.set(true);
        if source.is_attached.0.get() {
            match policy {
                policy::COPY => self.keys.copy_from(&source.keys), // Throws
                policy::MOVE => self.keys.move_from(source.keys.take()),
                _ => {}
            }
        }
        if policy == policy::MOVE {
            source.seen_versions.clear();
        }
        self.ordering.assign(&source.ordering); // Throws
        self.limit.set(source.limit.get());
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
        unsafe { const_table_ref_bool(&self.table.get()) }
    }

    /// `*m_table`. Throws if the ref is null or stale.
    pub(crate) fn table(&self) -> &Table {
        // SAFETY: the group keeps the accessor for as long as this can be used.
        unsafe { Table::from_ref(&self.table.get()) } // Throws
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
        } else if let Some(query) = self.query.get() {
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
        if let Some(collection) = &self.collection {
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
        let query = self.query.get();
        // SAFETY: the table is as this type says. Without a query this throws, as it does without a table.
        unsafe { Table::from_ref(&query.map_or(TableRef::NULL, Query::table_ref)) }; // Throws
        let query = query.expect("there is a table");
        if self.is_attached.0.replace(true) {
            self.keys.clear();
        }
        if let Some(list) = query.list() {
            list.sync_if_needed(); // Throws
        }
        let first_limit = self.ordering.get(0).and_then(Descriptor::as_limit);
        let limit = first_limit.map_or(self.limit.get(), |limit| limit.min(self.limit.get()));
        query.find_all(limit, &self.keys); // Throws
    }

    /// `apply_descriptor_ordering(ordering)`
    pub(crate) fn set_ordering(&self, ordering: &DescriptorOrdering) {
        self.ordering.assign(ordering); // Throws
        self.collect_dependencies(); // Throws
        self.do_sync(); // Throws
    }

    /// `update_query(query)`
    ///
    /// # Safety
    /// `query` must be a constructed `Query`.
    unsafe fn update_query(&self, query: *const u8) {
        // SAFETY: same contract. A view stays in place.
        unsafe { self.query.assign(query) }; // Throws
        self.do_sync(); // Throws
    }

    // --- The rest -----------------------------------------------------------------------------------------

    /// `is_in_table_order()`
    pub(crate) fn is_in_table_order(&self) -> bool {
        if !self.has_table() || self.collection.is_some() || self.source_column != NULL_COL {
            return false;
        }
        let Some(query) = self.query.get() else { return false };
        // SAFETY: the table is as this type says.
        unsafe { Table::from_ref(&query.table_ref()) }; // Throws
        query.list().is_none() && !self.ordering.will_apply_sort()
    }

    /// `depends_on_deleted_object()`
    fn depends_on_deleted_object(&self) -> bool {
        /// Whether this view depends on one, or else the next view to look at.
        fn step(view: &TableView) -> ControlFlow<bool, &TableView> {
            if let Some(collection) = &view.collection {
                return ControlFlow::Break(!collection.owning_obj().is_valid()); // Throws
            }
            if view.source_column != NULL_COL && !view.linked_obj.is_valid() {
                return ControlFlow::Break(true);
            }
            let source = view.query.get().and_then(Query::source_view);
            source.map_or(ControlFlow::Break(false), ControlFlow::Continue)
        }
        let mut view = self;
        loop {
            match step(view) {
                ControlFlow::Break(result) => return result,
                ControlFlow::Continue(source) => view = source,
            }
        }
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

    /// `to_json(out, mode)`: a list of the objects.
    fn to_json(&self, out: &mut OStream, mode: i32) {
        out.write(b"[");
        let mut separator: &[u8] = b"";
        for key in self.keys.iter().filter(|key| *key != NULL_KEY) {
            out.write(separator);
            separator = b",";
            let object = self.table().clusters.get(key); // Throws
            // SAFETY: the object is valid.
            unsafe { obj_to_json((&raw const object).cast(), out.as_mut_ptr(), mode) }; // Throws
        }
        out.write(b"]");
    }
}

// --- C++ names -------------------------------------------------------------------------------------------

/// `size_t TableView::size() const`
#[export_name = "_ZNK5realm9TableView4sizeEv"]
pub extern "C" fn size(this: &TableView) -> usize {
    this.len()
}

/// `ObjKey TableView::get_key(size_t) const`
#[export_name = "_ZNK5realm9TableView7get_keyEm"]
pub extern "C" fn get_key(this: &TableView, ndx: usize) -> i64 {
    this.key(ndx)
}

/// `TableRef TableView::get_target_table() const`
#[export_name = "_ZNK5realm9TableView16get_target_tableEv"]
pub extern "C" fn get_target_table(this: &TableView) -> TableRef {
    this.table.get()
}

/// `Obj TableView::get_object(size_t) const noexcept`
#[export_name = "_ZNK5realm9TableView10get_objectEm"]
pub extern "C-unwind" fn get_object(this: &TableView, ndx: usize) -> Obj {
    this.find(this.key(ndx)).unwrap_or(Obj::null()) // Throws
}

/// `LinkCollectionPtr TableView::clone_obj_list() const`
///
/// # Safety
/// `ret` must be writable. It gets a `unique_ptr`.
#[export_name = "_ZNK5realm9TableView14clone_obj_listEv"]
pub unsafe extern "C-unwind" fn clone_obj_list(ret: *mut *mut TableView, this: &TableView) -> *mut *mut TableView {
    // SAFETY: same contract. This constructs a view.
    unsafe { ret.write(this.clone_to_box().into_raw()) }; // Throws
    ret
}

/// `void TableView::get_dependencies(TableVersions&) const`
#[export_name = "_ZNK5realm9TableView16get_dependenciesERNS_13TableVersionsE"]
pub extern "C-unwind" fn get_dependencies(this: &TableView, versions: &mut TableVersions) {
    this.add_dependencies(versions) // Throws
}

/// `bool TableView::is_in_sync() const`
#[export_name = "_ZNK5realm9TableView10is_in_syncEv"]
pub extern "C-unwind" fn is_in_sync(this: &TableView) -> bool {
    this.is_in_sync() // Throws
}

/// `void TableView::sync_if_needed() const`
#[export_name = "_ZNK5realm9TableView14sync_if_neededEv"]
pub extern "C-unwind" fn sync_if_needed(this: &TableView) {
    this.sync_if_needed() // Throws
}

export!("_ZN5realm9TableView7do_syncEv", fn(this: &TableView) {
    this.do_sync() // Throws
});
export!("_ZN5realm9TableView17apply_descriptorsERKNS_18DescriptorOrderingE",
    fn(this: &TableView, ordering: &DescriptorOrdering) {
        this.apply_descriptors(ordering) // Throws
    }
);
export!("_ZN5realm9TableView25apply_descriptor_orderingERKNS_18DescriptorOrderingE",
    fn(this: &TableView, ordering: &DescriptorOrdering) {
        this.set_ordering(ordering) // Throws
    }
);
export!("_ZN5realm9TableView4sortENS_14SortDescriptorE", unsafe fn(this: &TableView, order: *mut u8) {
    // SAFETY: C++ passes a descriptor.
    unsafe { this.sort(order) } // Throws
});
export!("_ZN5realm9TableView4sortENS_6ColKeyEb", fn(this: &TableView, column: i64, ascending: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    this.sort_by(column, ascending as u8 != 0) // Throws
});
export!("_ZN5realm9TableView8distinctENS_18DistinctDescriptorE", unsafe fn(this: &TableView, columns: *mut u8) {
    // SAFETY: C++ passes a descriptor that it does not use again.
    unsafe { this.distinct(columns) } // Throws
});
export!("_ZN5realm9TableView8distinctENS_6ColKeyE", fn(this: &TableView, column: i64) {
    this.distinct_by(column) // Throws
});
export!("_ZN5realm9TableView5limitENS_15LimitDescriptorE", unsafe fn(this: &TableView, limit: *mut u8) {
    // SAFETY: C++ passes a descriptor.
    unsafe { this.limit(limit) } // Throws
});
export!("_ZN5realm9TableView6filterENS_16FilterDescriptorE", fn(this: &TableView, filter: &FilterDescriptor) {
    this.filter(filter) // Throws
});
export!("_ZN5realm9TableView12update_queryERKNS_5QueryE", unsafe fn(this: &TableView, query: *const u8) {
    // SAFETY: C++ passes a query.
    unsafe { this.update_query(query) } // Throws
});
export!("_ZNK5realm9TableView35get_descriptor_ordering_descriptionB5cxx11Ev",
    unsafe fn(ret: *mut u8, this: &TableView) -> *mut u8 {
        let TableRef { table, version } = this.table.get();
        // SAFETY: C++ passes room for the string.
        unsafe { ordering_get_description(ret, this.ordering.as_ptr(), table, version) } // Throws
    }
);
export!("_ZNK5realm9TableView17is_in_table_orderEv", fn(this: &TableView) -> bool {
    this.is_in_table_order() // Throws
});
export!("_ZNK5realm9TableView25depends_on_deleted_objectEv", fn(this: &TableView) -> bool {
    this.depends_on_deleted_object() // Throws
});
export!("_ZN5realm9TableView5clearEv", fn(this: &TableView) {
    this.clear() // Throws
});
export!("_ZNK5realm9TableView7to_jsonERSoNS_14JSONOutputModeE",
    unsafe fn(this: &TableView, out: *mut Ostream, mode: i32) {
        // SAFETY: C++ passes a stream.
        this.to_json(unsafe { OStream::from_raw(out) }, mode) // Throws
    }
);

/// `TableView::TableView(TableView& src, Transaction* tr, PayloadPolicy)`
///
/// # Safety
/// `this` must be writable, and stay in place.
#[export_name = "_ZN5realm9TableViewC1ERS0_PNS_11TransactionENS_13PayloadPolicyE"]
pub unsafe extern "C-unwind" fn table_view_import_c1(
    this: *mut TableView,
    source: &TableView,
    transaction: &Transaction,
    policy: i32,
) {
    // SAFETY: same contract.
    unsafe { TableView::construct_imported(this, source, transaction, policy) } // Throws
}

/// # Safety
/// As for [`table_view_import_c1`].
#[export_name = "_ZN5realm9TableViewC2ERS0_PNS_11TransactionENS_13PayloadPolicyE"]
pub unsafe extern "C-unwind" fn table_view_import_c2(
    this: *mut TableView,
    source: &TableView,
    transaction: &Transaction,
    policy: i32,
) {
    // SAFETY: same contract.
    unsafe { TableView::construct_imported(this, source, transaction, policy) } // Throws
}

#[export_name = "_ZN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEED1Ev"]
pub extern "C" fn query_state_find_all_vec_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEED2Ev"]
pub extern "C" fn query_state_find_all_vec_d2(_this: *mut u8) {}
/// # Safety
/// `this` must be a `QueryStateFindAll<std::vector<ObjKey>>` from `operator new` that is not used again.
#[export_name = "_ZN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEED0Ev"]
pub unsafe extern "C" fn query_state_find_all_vec_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { operator_delete(this, L::QueryStateFindAllVec_SIZE) };
}

// --- Vtables and RTTI -------------------------------------------------------------------------------------

extern "C" {
    #[link_name = "_ZTIN5realm7ObjListE"]
    static TI_OBJ_LIST: u8;
    #[link_name = "_ZTIN5realm14QueryStateBaseE"]
    static TI_QUERY_STATE_BASE: u8;
}

#[export_name = "_ZTSN5realm9TableViewE"]
pub static TS_TABLE_VIEW: [u8; 19] = name_bytes("N5realm9TableViewE\0");
#[export_name = "_ZTIN5realm9TableViewE"]
pub static TI_TABLE_VIEW: [Slot; 3] = si_class_type_info(&TS_TABLE_VIEW, &raw const TI_OBJ_LIST);

/// Offset-to-top, typeinfo, D1, D0, size, get_target_table, get_key, get_object, sync_if_needed,
/// get_dependencies, is_in_sync, clone_obj_list, then matches, get_owning_obj and get_owning_col_key of `ObjList`.
#[export_name = "_ZTVN5realm9TableViewE"]
pub static TABLE_VIEW_VTABLE: [Slot; 15] = [
    Slot::new(core::ptr::null()),
    Slot::new(TI_TABLE_VIEW.as_ptr().cast()),
    Slot::new(table_view_d1 as *const u8),
    Slot::new(table_view_d0 as *const u8),
    Slot::new(size as *const u8),
    Slot::new(get_target_table as *const u8),
    Slot::new(get_key as *const u8),
    Slot::new(get_object as *const u8),
    Slot::new(sync_if_needed as *const u8),
    Slot::new(get_dependencies as *const u8),
    Slot::new(is_in_sync as *const u8),
    Slot::new(clone_obj_list as *const u8),
    Slot::new(obj_list_matches as *const u8),
    Slot::new(obj_list_get_owning_obj as *const u8),
    Slot::new(obj_list_get_owning_col_key as *const u8),
];

#[export_name = "_ZTSN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEEE"]
pub static TS_QUERY_STATE_FIND_ALL_VEC: [u8; 59] =
    name_bytes("N5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEEE\0");
#[export_name = "_ZTIN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEEE"]
pub static TI_QUERY_STATE_FIND_ALL_VEC: [Slot; 3] =
    si_class_type_info(&TS_QUERY_STATE_FIND_ALL_VEC, &raw const TI_QUERY_STATE_BASE);

/// Offset-to-top, typeinfo, D1, D0, match(size_t, Mixed), match(size_t), match_pattern, dyncast.
#[export_name = "_ZTVN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEEE"]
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
