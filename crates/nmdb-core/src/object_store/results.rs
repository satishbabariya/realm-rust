//! `object-store/results.cpp`: `Results`, the objects of a table, a query, a view or a collection, or the values of a collection.
//! They are found when something asks for them.
//!
//! C++ has an `m_object_schema` cache here as well. Nothing in the port fills it, so this has no such field.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod aggregate;

use core::cell::{RefCell, RefMut};
use core::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, MutexGuard};

use super::collection::{Accessor, Collection, Kind};
use super::collection_notifier::{lock, Callback, NotificationToken, Notifier, NotifierHandle};
use super::deep_change_checker::KeyPathArray;
use super::object_schema::PropertyType;
use super::results_notifier::{list_results_notifier, results_notifier};
use super::shared_database::DatabaseRef;
use crate::cluster_tree::iterator::TreeIterator;
use crate::collection::base::{CollectionBase, CollectionPtr};
use crate::db::{p_bytes, throw_stale_accessor, throw_wrong_transaction_state};
use crate::error_codes::code;
use crate::mixed;
use crate::throw::Class;
use crate::obj::{throw_illegal_operation, throw_invalid_argument_fmt, Obj, NULL_KEY};
use crate::query::q::Query;
use crate::sort_descriptor::DescriptorOrdering;
use crate::table::objects::{clear as clear_table, get_class_name};
use crate::table::Table;
use crate::table_view::TableView;
use crate::error::{Error, OrThrow};
use crate::throw::index_error;
use crate::transaction::import::{import_collection, import_table};
use crate::types::{data_type, Mixed, ObjLink, TableRef};

/// `PayloadPolicy::Copy`
const PAYLOAD_COPY: i32 = 0;

/// The functions change the results behind a `&`. Those of a frozen database are for all threads, so they have a mutex. All
/// others are only for the thread of their database.
pub(crate) struct Results {
    state: RefCell<State>,
    mutex: Option<Mutex<()>>,
    collection: Option<CollectionPtr>,
    ordering: DescriptorOrdering,
    table: TableRef,
    /// Results that are invalid from the start have none. The last field, because dropping a database calls the user.
    database: Option<DatabaseRef>,
}

/// What changes when the results are found. The fields are dropped in this order.
struct State {
    iterator: Option<Box<TreeIterator>>,
    notifier: Option<NotifierHandle>,
    /// The indices of the values in the collection, once something asked for them.
    list_indices: Option<Vec<usize>>,
    view: TableView,
    query: Query,
    mode: Mode,
    /// `UpdatePolicy::Never`: the results do not change any more.
    is_snapshot: bool,
}

/// Where the results come from.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Empty,
    Table,
    Collection,
    /// The query was not run yet.
    Query,
    View,
}

/// `EvaluateMode`: what the results are for.
#[derive(Clone, Copy, PartialEq)]
enum Evaluate {
    Count,
    Snapshot,
    Normal,
}

/// The state, with the lock.
struct StateGuard<'a> {
    state: RefMut<'a, State>,
    _lock: Option<MutexGuard<'a, ()>>,
}

impl Deref for StateGuard<'_> {
    type Target = State;
    fn deref(&self) -> &State {
        &self.state
    }
}

impl DerefMut for StateGuard<'_> {
    fn deref_mut(&mut self) -> &mut State {
        &mut self.state
    }
}

/// `npos` for none, as in C++.
fn index_or_npos(index: Option<usize>) -> usize {
    index.unwrap_or(usize::MAX)
}

/// Whether the table ref is not null or stale.
fn is_table(table: &TableRef) -> bool {
    table.is_valid()
}

// ---------------------------------------------------------------------------
// Construction
// ---------------------------------------------------------------------------

/// `Results()`: invalid results.
impl Default for Results {
    fn default() -> Self {
        Self::new(None, TableRef::NULL, None, DescriptorOrdering::new(), Mode::Empty)
    }
}

/// `Results(const Results&)`. A copy has no notifier.
impl Clone for Results {
    fn clone(&self) -> Self {
        self.copy(&self.state()) // Throws
    }
}

impl Results {
    fn new(database: Option<DatabaseRef>, table: TableRef, collection: Option<CollectionPtr>, ordering: DescriptorOrdering, mode: Mode) -> Self {
        let state = State {
            iterator: None,
            notifier: None,
            list_indices: None,
            view: TableView::default(),
            query: Query::default(),
            mode,
            is_snapshot: false,
        };
        let is_frozen = database.as_ref().is_some_and(|database| database.is_frozen());
        Results { state: RefCell::new(state), mutex: is_frozen.then(Mutex::default), collection, ordering, table, database }
    }

    /// `Results(database, table)`
    pub(crate) fn of_table(database: &DatabaseRef, table: TableRef) -> Self {
        let mut results = Self::new(Some(database.clone()), table, None, DescriptorOrdering::new(), Mode::Table);
        results.state.get_mut().view = TableView::of_table(table); // Throws
        results
    }

    /// `Results(database, query, ordering)`
    pub(crate) fn of_query(database: &DatabaseRef, query: Query, ordering: DescriptorOrdering) -> Self {
        let table = query.table;
        let mut results = Self::new(Some(database.clone()), table, None, ordering, Mode::Query);
        let state = results.state.get_mut();
        state.view = TableView::of_table(table); // Throws
        state.query = query;
        results
    }

    /// `Results(database, view, ordering)`
    pub(crate) fn of_view(database: &DatabaseRef, view: TableView, ordering: DescriptorOrdering) -> Self {
        let mut results = Self::new(Some(database.clone()), view.table_ref(), None, ordering, Mode::View);
        results.state.get_mut().view = view;
        results
    }

    /// `Results(database, collection, ordering)`
    pub(crate) fn of_collection(database: &DatabaseRef, collection: CollectionPtr, ordering: DescriptorOrdering) -> Self {
        let table = collection.obj().target_table(collection.col_key()); // Throws
        Self::new(Some(database.clone()), table, Some(collection), ordering, Mode::Collection)
    }

    fn copy(&self, state: &State) -> Self {
        // Throws
        let copy = State {
            iterator: state.iterator.as_ref().map(|iterator| Box::new(iterator.copy())),
            notifier: None,
            list_indices: state.list_indices.as_ref().map(|indices| indices.to_vec()),
            view: state.view.clone(),
            query: state.query.clone(),
            ..*state
        };
        Results {
            state: RefCell::new(copy),
            mutex: self.mutex.as_ref().map(|_| Mutex::default()),
            collection: self.collection.clone(),
            ordering: self.ordering.clone(),
            table: self.table,
            database: self.database.clone(),
        }
    }

    // -----------------------------------------------------------------------
    // Validation
    // -----------------------------------------------------------------------

    fn state(&self) -> StateGuard<'_> {
        let _lock = self.mutex.as_ref().map(lock);
        StateGuard { state: self.state.borrow_mut(), _lock }
    }

    /// The database. Invalid results can have none.
    pub(crate) fn database(&self) -> Option<&DatabaseRef> {
        self.database.as_ref()
    }

    fn expect_database(&self) -> &DatabaseRef {
        self.database.as_ref().expect("valid results have a database")
    }

    pub(crate) fn ordering(&self) -> &DescriptorOrdering {
        &self.ordering
    }

    pub(super) fn collection(&self) -> Option<&CollectionPtr> {
        self.collection.as_ref()
    }

    /// The collection of results that are in the mode for one.
    fn elements(&self) -> &dyn CollectionBase {
        self.collection.as_deref().expect("the results have a collection")
    }

    /// `*m_table`. Throws if the ref is null or stale.
    fn table_ref(&self) -> &Table {
        self.table.table() // Throws
    }

    pub(crate) fn is_valid(&self) -> bool {
        if let Some(database) = &self.database {
            database.verify_thread(); // Throws
        }
        if self.table.is_null() {
            self.collection.as_ref().is_none_or(|elements| elements.is_attached())
        } else {
            is_table(&self.table)
        }
    }

    pub(crate) fn is_frozen(&self) -> bool {
        self.database.as_ref().is_none_or(|database| database.is_frozen())
    }

    fn validate_read(&self) {
        if !self.is_valid() {
            throw_stale_accessor(b"Access to invalidated Results objects");
        }
    }

    fn validate_write(&self) {
        self.validate_read(); // Throws
        if !self.database.as_ref().is_some_and(|database| database.is_in_transaction()) {
            throw_wrong_transaction_state(b"Must be in a write transaction");
        }
    }

    /// Whether `do_get_type()` is that of objects, not of plain values.
    fn has_objects(&self, state: &State) -> bool {
        state.mode != Mode::Collection || PropertyType::of_column(self.elements().col_key()).base() == PropertyType::OBJECT
    }

    /// Whether `get_type()` is not that of objects.
    pub(crate) fn has_values(&self) -> bool {
        let state = self.state();
        self.validate_read(); // Throws
        !self.has_objects(&state)
    }

    /// `is_in_table_order()`
    fn is_in_table_order(&self, state: &State) -> bool {
        match state.mode {
            Mode::Empty | Mode::Table => true,
            Mode::Collection => false,
            Mode::Query => state.query.list().is_none() && !self.ordering.will_apply_sort(),
            Mode::View => state.view.is_in_table_order(), // Throws
        }
    }

    /// `get_table()`
    pub(crate) fn table(&self) -> TableRef {
        let state = self.state();
        self.validate_read(); // Throws
        match state.mode {
            Mode::Empty | Mode::Query => state.query.table,
            Mode::Table => self.table,
            Mode::Collection => self.elements().obj().target_table(self.elements().col_key()), // Throws
            Mode::View => state.view.table_ref(),
        }
    }

    // -----------------------------------------------------------------------
    // Finding the results
    // -----------------------------------------------------------------------

    /// `m_notifier->get_tableview(m_table_view)`: whether the notifier had a view.
    fn take_view_of_notifier(&self, state: &mut State) -> bool {
        // Throws
        let Some(view) = state.notifier().and_then(|notifier| notifier.take_table_view()) else { return false };
        state.view = view;
        true
    }

    /// `ensure_up_to_date(evaluate)`
    fn ensure_up_to_date(&self, state: &mut State, evaluate: Evaluate) {
        if state.is_snapshot {
            return;
        }
        match state.mode {
            Mode::Empty | Mode::Table => {}
            Mode::Collection => self.ensure_collection(state, evaluate), // Throws
            Mode::Query => self.ensure_query(state, evaluate),           // Throws
            Mode::View => {
                if state.notifier.is_some() {
                    self.take_view_of_notifier(state); // Throws
                } else if evaluate != Evaluate::Snapshot {
                    self.prepare_async(state, false).or_throw(); // Throws
                }
                state.view.sync_if_needed(); // Throws
            }
        }
    }

    fn ensure_collection(&self, state: &mut State, evaluate: Evaluate) {
        if self.ordering.is_empty() {
            return;
        }
        if self.has_objects(state) {
            state.query = self.do_get_query(state); // Throws
            state.mode = Mode::Query;
            self.ensure_up_to_date(state, evaluate); // Throws
            return;
        }
        if let Some(indices) = state.notifier().and_then(|notifier| notifier.take_list_indices()) {
            state.list_indices = Some(indices);
            if !self.expect_database().is_in_transaction() {
                return;
            }
        }
        let elements = self.elements();
        let has_changed = elements.has_changed(); // Throws
        if state.list_indices.is_some() && !has_changed {
            return;
        }
        let indices = state.list_indices.get_or_insert_with(Vec::new);
        if elements.len() == 0 {
            indices.clear();
        }
        // C++ sorts or deduplicates the plain values here (`m_collection->sort()` and `distinct()`). Nothing in the port
        // can ask for that: `realm_results_sort` and `realm_results_distinct` parse the ordering against the table of the
        // results, which a collection of plain values does not have, so they fail first. Only a limit gets here, and it
        // leaves the indices as they are (empty at first), as in C++.
    }

    fn ensure_query(&self, state: &mut State, evaluate: Evaluate) {
        if evaluate == Evaluate::Count && !self.ordering.will_apply_distinct() {
            state.query.sync_view_if_needed(); // Throws
            return;
        }
        if self.take_view_of_notifier(state) {
            state.mode = Mode::View;
            return;
        }
        state.query.sync_view_if_needed(); // Throws
        state.view = state.query.find_all_ordered(&self.ordering); // Throws
        state.mode = Mode::View;
        if evaluate != Evaluate::Snapshot && state.notifier.is_none() {
            self.prepare_async(state, false).or_throw(); // Throws
        }
    }

    // -----------------------------------------------------------------------
    // The elements
    // -----------------------------------------------------------------------

    fn do_len(&self, state: &mut State) -> usize {
        self.validate_read(); // Throws
        self.ensure_up_to_date(state, Evaluate::Count); // Throws
        match state.mode {
            Mode::Empty => 0,
            Mode::Table if is_table(&self.table) => self.table_ref().clusters.len(),
            Mode::Table => 0,
            Mode::Collection => state.list_indices.as_ref().map_or_else(|| self.elements().len(), |indices| indices.len()), // Throws
            Mode::Query => state.query.count(&self.ordering), // Throws
            Mode::View => state.view.len(),
        }
    }

    /// `size()`
    pub(crate) fn len(&self) -> usize {
        self.do_len(&mut self.state()) // Throws
    }

    /// `actual_index(index)`: the index in the collection.
    fn index_in_collection(&self, state: &State, index: usize) -> Option<usize> {
        let index = match &state.list_indices {
            Some(indices) => *indices.get(index)?,
            None => index,
        };
        (index < self.elements().len()).then_some(index) // Throws
    }

    /// `m_table_iterator.get(table, index)`
    fn object_in_table(&self, state: &mut State, index: usize) -> Obj {
        let clusters = &self.table_ref().clusters;
        if state.iterator.is_none() && clusters.len() <= 5 {
            return clusters.get_at(index); // Throws
        }
        let iterator = state.iterator.get_or_insert_with(|| Box::new(TreeIterator::new(clusters, 0))); // Throws
        iterator.go(clusters, index); // Throws
        iterator.object(clusters).clone() // Throws
    }

    /// `get_any(index)`
    pub(crate) fn get(&self, index: usize) -> Result<Mixed<'_>, Error> {
        let state = &mut *self.state();
        self.validate_read(); // Throws
        self.ensure_up_to_date(state, Evaluate::Normal); // Throws
        match state.mode {
            Mode::Empty => {}
            Mode::Table => {
                if !self.table.is_null() && index < self.table_ref().clusters.len() {
                    let object = self.object_in_table(state, index); // Throws
                    return Ok(Mixed::from_link(ObjLink::new(object.key, self.table_ref().key())));
                }
            }
            Mode::Collection => {
                if let Some(index) = self.index_in_collection(state, index) {
                    return self.elements().get_any(index); // Throws
                }
            }
            Mode::Query => unreachable!("the query was run"),
            Mode::View => {
                if index < state.view.len() {
                    let key = state.view.key(index);
                    // Throws
                    if state.is_snapshot && (key == NULL_KEY || !state.view.table().clusters.contains(key)) {
                        return Ok(Mixed::NULL);
                    }
                    return Ok(Mixed::from_link(ObjLink::new(key, self.table_ref().key()))); // Throws
                }
            }
        }
        Err(index_error(b"get_any() on Results", index, self.do_len(state))) // Throws
    }

    /// `try_get<Obj>(index)`
    fn find_object(&self, state: &mut State, index: usize) -> Result<Option<Obj>, Error> {
        self.validate_read(); // Throws
        self.ensure_up_to_date(state, Evaluate::Normal); // Throws
        Ok(match state.mode {
            Mode::Empty => None,
            Mode::Table if is_table(&self.table) && index < self.table_ref().clusters.len() => {
                Some(self.object_in_table(state, index)) // Throws
            }
            Mode::Table => None,
            Mode::Collection if index < self.elements().len() => {
                let value = self.elements().get_any(index)?;
                if value.is_null() {
                    Some(Obj::null())
                } else if value.is_type(data_type::LINK) {
                    Some(self.table_ref().clusters.get(value.int_val())) // Throws
                } else if value.is_type(data_type::TYPED_LINK) {
                    Some(self.table_ref().group().object(value.link())) // Throws
                } else {
                    None
                }
            }
            Mode::Collection => None,
            Mode::Query => unreachable!("the query was run"),
            Mode::View if index < state.view.len() => {
                let object = state.view.table().clusters.find(state.view.key(index)); // Throws
                Some(object.unwrap_or(Obj::null()))
            }
            Mode::View => None,
        })
    }

    /// `get<Obj>(index)`
    pub(crate) fn object(&self, index: usize) -> Result<Obj, Error> {
        let state = &mut *self.state();
        let object = self.find_object(state, index)?;
        object.ok_or_else(|| index_error(b"get() on Results", index, self.do_len(state)))
    }

    /// `get_list(index)` or `get_dictionary(index)`, for the kind of `T`: the nested collection there.
    pub(crate) fn nested<T: Accessor>(&self, index: usize) -> Result<T, Error> {
        let state = &mut *self.state();
        self.ensure_up_to_date(state, Evaluate::Normal); // Throws
        let elements = self.elements();
        let Some(index_in_collection) = self.index_in_collection(state, index) else {
            let what: &[u8] = if T::KIND == Kind::List { b"get_list() on Results" } else { b"get_dictionary() on Results" };
            return Err(index_error(what, index, elements.len()));
        };
        let mut nested = None;
        elements.with_path_element(index_in_collection, &mut |element| {
            // SAFETY: the collection is one of this database.
            nested = Some(unsafe { Collection::nested_in(self.expect_database(), elements, element) }); // Throws
        });
        Ok(nested.expect("the function is called"))
    }

    /// `index_of(value)`: `usize::MAX` if there is none.
    pub(crate) fn index_of(&self, value: &Mixed) -> usize {
        let state = &mut *self.state();
        self.validate_read(); // Throws
        self.ensure_up_to_date(state, Evaluate::Normal); // Throws
        if value.is_type(data_type::TYPED_LINK) && is_table(&self.table) && self.table_ref().key() != value.link().table {
            return usize::MAX;
        }
        match state.mode {
            Mode::Empty | Mode::Table if value.is_link() => {
                index_or_npos(self.table_ref().clusters.index_of(value.int_val())) // Throws
            }
            Mode::Query | Mode::View if value.is_link() => {
                index_or_npos((0..state.view.len()).find(|ndx| state.view.key(*ndx) == value.int_val()))
            }
            Mode::Collection => match &state.list_indices {
                Some(indices) => index_or_npos(indices.iter().position(|index| {
                    let element = self.elements().get_any(*index).or_throw(); // Throws
                    mixed::compare(value, &element) == 0
                })),
                None => self.elements().find_any(*value), // Throws
            },
            _ => usize::MAX,
        }
    }

    /// `index_of(object)`: `usize::MAX` if there is none.
    pub(crate) fn index_of_object(&self, object: &Obj) -> usize {
        if !object.is_valid() {
            throw_stale_accessor(b"Attempting to access an invalid object");
        }
        if is_table(&self.table) && !object.table_ref().same_accessor(&self.table) {
            throw_invalid_argument_fmt(
                code::ObjectTypeMismatch,
                c"Object of type '%1' does not match Results type '%2'",
                &[p_bytes(get_class_name(object.table())), p_bytes(get_class_name(self.table_ref()))],
            )
        }
        let is_null = object.key == NULL_KEY;
        self.index_of(&if is_null { Mixed::Null } else { Mixed::Link(object.key) }) // Throws
    }

    /// `clear()`: removes the elements from the database or the collection.
    pub(crate) fn clear(&self) {
        let state = &mut *self.state();
        self.validate_write(); // Throws
        self.ensure_up_to_date(state, Evaluate::Normal); // Throws
        match state.mode {
            Mode::Empty => {}
            Mode::Table => clear_table(self.table_ref()), // Throws
            // The size of a snapshot must not change.
            Mode::Query | Mode::View if state.is_snapshot => state.view.clone().clear(), // Throws
            Mode::Query | Mode::View => state.view.clear(), // Throws
            Mode::Collection => {
                let elements = self.elements();
                // Throws
                if let Some(list) = elements.as_link_list() {
                    list.remove_all_target_rows()
                } else if let Some(set) = elements.as_link_set() {
                    set.remove_all_target_rows()
                } else {
                    elements.clear()
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Other results
    // -----------------------------------------------------------------------

    /// `do_get_query()`
    fn do_get_query(&self, state: &State) -> Query {
        self.validate_read(); // Throws
        match state.mode {
            Mode::Table => Query::of_table(self.table_ref().own_ref()), // Throws
            Mode::Collection => match self.elements().clone_as_obj_list() {
                Some(list) => Query::of_list(self.table_ref().own_ref(), list), // Throws
                None => state.query.clone(), // Throws
            },
            Mode::Empty | Mode::Query | Mode::View => {
                if state.query.has_table() {
                    return state.query.clone(); // Throws
                }
                if let Some(query) = state.view.query() {
                    return query.clone(); // Throws
                }
                // The view has no query, as one of backlinks: restrict a query to it.
                if !state.is_snapshot {
                    state.view.sync_if_needed(); // Throws
                }
                Query::of_view(self.table, state.view.clone()) // Throws
            }
        }
    }

    /// `get_query()`. As in C++, the query does not keep its transaction open. The caller must keep the database for as long
    /// as it uses the query.
    pub(crate) fn query(&self) -> Query {
        self.do_get_query(&self.state()) // Throws
    }

    /// The same elements in another order, or fewer of them.
    fn with_ordering(&self, state: &State, ordering: DescriptorOrdering) -> Self {
        let database = self.expect_database();
        match &self.collection {
            Some(collection) if state.mode == Mode::Collection => Self::of_collection(database, collection.clone(), ordering), // Throws
            _ => Self::of_query(database, self.do_get_query(state), ordering), // Throws
        }
    }

    /// `limit(max_count)`
    pub(crate) fn limit(&self, max_count: usize) -> Self {
        let state = self.state();
        let ordering = self.ordering.clone(); // Throws
        ordering.append_limit(max_count);
        self.with_ordering(&state, ordering) // Throws
    }

    /// `apply_ordering(ordering)`
    pub(crate) fn apply_ordering(&self, ordering: &DescriptorOrdering) -> Self {
        let state = self.state();
        let new_ordering = self.ordering.clone(); // Throws
        new_ordering.append_copy(ordering); // Throws
        self.with_ordering(&state, new_ordering) // Throws
    }

    /// `filter(std::move(query))`: takes the conditions out of `query`.
    pub(crate) fn filter(&self, conditions: &mut Query) -> Self {
        if self.ordering.will_apply_limit() {
            throw_illegal_operation(b"Filtering a Results with a limit is not yet implemented");
        }
        let mut query = self.query(); // Throws
        query.and_query(conditions); // Throws
        // The copy matters, as in `Query::and`.
        Self::of_query(self.expect_database(), query.clone(), self.ordering.clone()) // Throws
    }

    /// `snapshot()`
    pub(crate) fn snapshot(&self) -> Self {
        self.validate_read(); // Throws
        let snapshot = self.clone(); // Throws
        let mut guard = snapshot.state();
        let state = &mut *guard;
        match state.mode {
            Mode::Empty => return Self::default(),
            Mode::Table | Mode::Collection => {
                state.query = snapshot.do_get_query(state); // Throws
                if state.query.has_table() {
                    state.mode = Mode::Query;
                }
            }
            Mode::Query | Mode::View => {}
        }
        snapshot.ensure_up_to_date(state, Evaluate::Snapshot); // Throws
        state.notifier = None;
        state.is_snapshot |= snapshot.has_objects(state);
        drop(guard);
        snapshot
    }

    /// `freeze(database)`, or `import_copy_into_database(database)`: the same results in another database.
    pub(crate) fn freeze(&self, database: &DatabaseRef) -> Self {
        let state = self.state();
        if state.mode == Mode::Empty {
            return self.copy(&state); // Throws
        }
        self.validate_read(); // Throws
        let transaction = database.transaction(); // Throws
        let import_table = || import_table(transaction.group(), self.table_ref()); // Throws
        let ordering = self.ordering.clone(); // Throws
        match state.mode {
            Mode::Empty | Mode::Table => Self::of_table(database, import_table()), // Throws
            Mode::Collection => {
                match import_collection(transaction.group(), self.elements()) {
                    Some(collection) => Self::of_collection(database, collection, ordering), // Throws
                    // The collection is gone, so there is nothing of the table.
                    None => Self::of_view(database, TableView::of_table(import_table()), DescriptorOrdering::new()), // Throws
                }
            }
            Mode::Query => Self::of_query(database, Query::import(&state.query, &transaction, PAYLOAD_COPY).clone(), ordering), // Throws
            Mode::View => {
                let view = TableView::import(&state.view, &transaction, PAYLOAD_COPY); // Throws
                let results = Self::of_view(database, view, ordering); // Throws
                // `evaluate_query_if_needed(false)`
                results.validate_read(); // Throws
                results.ensure_up_to_date(&mut results.state(), Evaluate::Snapshot); // Throws
                results
            }
        }
    }

    // -----------------------------------------------------------------------
    // Notifications
    // -----------------------------------------------------------------------

    /// `prepare_async(for_callback)`: makes a notifier, if there can be one.
    fn prepare_async(&self, state: &mut State, for_callback: bool) -> Result<(), Error> {
        if state.notifier.is_some() {
            return Ok(());
        }
        let database = self.expect_database();
        if for_callback {
            database.check_notifications_available()?;
        } else if !database.are_notifications_available() {
            return Ok(());
        }
        if state.is_snapshot {
            if for_callback {
                let message = b"Cannot create asynchronous query for snapshotted Results.";
                return Err(Error::new(Class::LogicError, code::IllegalOperation, message));
            }
            return Ok(());
        }
        // No updates in the background that nothing can deliver, or that have nothing to run.
        if !for_callback && (!database.can_deliver_notifications() || !state.query.has_table() && self.ordering.is_empty()) {
            return Ok(());
        }
        let notifier: Arc<Notifier> = if self.has_objects(state) {
            let query = self.do_get_query(state); // Throws
            results_notifier(database, &query, &self.ordering, self.is_in_table_order(state)) // Throws
        } else {
            list_results_notifier(database, self.collection.clone()) // Throws
        };
        state.notifier = Some(NotifierHandle::new(notifier.clone()));
        database.coordinator().register_notifier(notifier); // Throws
        Ok(())
    }

    pub(crate) fn add_notification_callback(&self, callback: Callback, key_paths: Option<KeyPathArray>) -> Result<NotificationToken, Error> {
        let notifier = {
            // C++ has no lock here.
            let mut state = self.state.borrow_mut();
            self.prepare_async(&mut state, true)?; // Throws
            state.notifier().expect("a callback needs a notifier").clone()
        };
        // This can call the user, who can use these results.
        Ok(notifier.add_callback(callback, key_paths)) // Throws
    }
}

impl State {
    fn notifier(&self) -> Option<&Arc<Notifier>> {
        self.notifier.as_ref().map(NotifierHandle::notifier)
    }
}
