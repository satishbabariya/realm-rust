//! Port of `object-store/impl/results_notifier.cpp`: finds the changes in the objects of a query, or in the elements of
//! a sorted or distinct collection. The worker also does the query or the sort, so that the `Results` can take what it
//! found.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{replace, MaybeUninit};
use core::ptr::null_mut;
use std::sync::{Arc, Mutex};

use super::change_info::TransactionChangeInfo;
use super::collection_change_builder::CollectionChangeBuilder;
use super::collection_notifier::{lock, NewSource, Notifier, Required, Run, Source, State};
use super::object_changeset::ObjectChangeSet;
use super::results::access::results_is_in_table_order;
use super::results::helpers::table_view_from_query;
use super::results::ops::results_get_query;
use super::results::rp;
use super::shared_realm::RealmRef;
use crate::abi::layout as L;
use crate::collection::base::CollectionPtr;
use crate::db::txn::TransactionRef;
use crate::libstdcxx::{CxxBox, LocalVec};
use crate::abi::array::vtable_fn;
use crate::obj::{table_get_class_name, Obj, NULL_KEY};
use crate::query::q::{has_conditions, qp, query_d1, table, table_valid};
use crate::query::q_exec::{get_description_safe, sync_view_if_needed};
use crate::sort_descriptor::ordering_copy_c1;
use crate::transaction::import::import_collection;
use crate::table::{table_versions_eq, Table, TableVersion};
use crate::table_view::{table_view_import_c1, DescriptorOrdering, TableView};
use crate::to_string::with_built_string;
use crate::transaction::import::import_copy_of_query;
use crate::transaction::{Stage, Transaction};
use crate::types::TableRef;

/// `PayloadPolicy::Move`
const PAYLOAD_MOVE: i32 = 2;

// ---------------------------------------------------------------------------
// C++ objects
// ---------------------------------------------------------------------------

type QueryStorage = MaybeUninit<[u64; L::Query_SIZE / 8]>;

/// A `std::unique_ptr<Query>` that is not null. The transaction of the query must be there when it is used.
pub(super) struct QueryBox(CxxBox<QueryStorage>);

impl QueryBox {
    /// `std::make_unique<Query>(results.get_query())`
    ///
    /// # Safety
    /// `results` must be a `Results`.
    pub(super) unsafe fn of_results(results: *mut u8) -> Self {
        // SAFETY: same contract. This constructs the query where it stays.
        QueryBox(unsafe {
            CxxBox::construct(|this: *mut QueryStorage| _ = results_get_query(this.cast(), results)) // Throws
        })
    }

    pub(super) fn as_ptr(&self) -> *mut u8 {
        (&raw const *self.0).cast_mut().cast()
    }

    /// `transaction.import_copy_of(*this, policy)`
    pub(super) fn import(&self, transaction: &Transaction, policy: i32) -> Self {
        let mut copy = null_mut();
        // SAFETY: this is a query, and so is the copy.
        unsafe {
            import_copy_of_query(&mut copy, transaction.as_ptr(), self.as_ptr(), policy); // Throws
            QueryBox(CxxBox::from_raw(copy.cast()).expect("the copy is a query"))
        }
    }

    fn table_ref(&self) -> TableRef {
        // SAFETY: this is a query.
        unsafe { table(self.as_ptr()) }
    }

    /// The table, if it was not removed.
    fn table(&self) -> Option<&Table> {
        // SAFETY: this is a query. The memory of a table accessor is kept as long as its group.
        unsafe { table_valid(self.as_ptr()).then(|| Table::from_ref(&self.table_ref())) }
    }

    /// `get_description_safe()`, if the query has conditions.
    fn conditions(&self) -> Option<Vec<u8>> {
        // SAFETY: this is a query. This constructs the string.
        unsafe {
            has_conditions(self.as_ptr()).then(|| {
                with_built_string(|text| _ = get_description_safe(text.cast(), self.as_ptr()), <[u8]>::to_vec)
            })
        }
    }

    /// `view_owner_obj_key()`: the key of the object that has the collection to which the query is restricted, or the null
    /// key.
    pub(super) fn view_owner_key(&self) -> i64 {
        type GetOwningObj = unsafe extern "C-unwind" fn(*mut Obj, *const u8) -> *mut Obj;
        let mut obj = MaybeUninit::<Obj>::uninit();
        // SAFETY: this is a query. Its view is null or an `ObjList`, whose virtual function has this signature, and writes
        // an `Obj`.
        unsafe {
            let view: *const u8 = (*qp(self.as_ptr())).view;
            if view.is_null() {
                return NULL_KEY;
            }
            vtable_fn::<GetOwningObj>(view.cast_mut(), L::ObjList_get_owning_obj_VSLOT)(obj.as_mut_ptr(), view);
            obj.assume_init().key
        }
    }

    /// `sync_view_if_needed()`: the versions of the tables that this uses.
    fn sync_view_if_needed(&self) -> LocalVec<TableVersion> {
        let mut versions = LocalVec::new();
        // SAFETY: this is a query. The vector has no buffer that this replaces.
        unsafe { sync_view_if_needed((&raw mut versions).cast(), self.as_ptr()) }; // Throws
        versions
    }
}

impl Drop for QueryBox {
    fn drop(&mut self) {
        // SAFETY: the query is constructed, and not used again.
        unsafe { query_d1(self.as_ptr()) }
    }
}

/// A `std::unique_ptr<TableView>` that is not null. The transaction of the view must be there when it is used.
pub(super) struct ViewBox(CxxBox<MaybeUninit<TableView>>);

impl ViewBox {
    /// `TableView(query, size_t(-1))`
    fn of_query(query: &QueryBox) -> Self {
        // SAFETY: this constructs a view of the query.
        ViewBox(unsafe {
            CxxBox::construct(|this: *mut MaybeUninit<TableView>| {
                table_view_from_query(this.cast(), query.as_ptr(), usize::MAX) // Throws
            })
        })
    }

    /// `transaction.import_copy_of(*this, PayloadPolicy::Move)`, which takes the keys out of this.
    pub(super) fn import(&self, transaction: &Transaction) -> Self {
        // SAFETY: this constructs a view.
        ViewBox(unsafe {
            CxxBox::construct(|copy: *mut MaybeUninit<TableView>| {
                table_view_import_c1(copy.cast(), self, transaction, PAYLOAD_MOVE) // Throws
            })
        })
    }

    fn keys(&self) -> impl Iterator<Item = i64> + '_ {
        (0..self.len()).map(|ndx| self.key(ndx))
    }
}

impl core::ops::Deref for ViewBox {
    type Target = TableView;
    fn deref(&self) -> &TableView {
        // SAFETY: the view is constructed.
        unsafe { self.0.assume_init_ref() }
    }
}

impl Drop for ViewBox {
    fn drop(&mut self) {
        // SAFETY: the view is constructed, and not used again.
        unsafe { TableView::destroy(self.0.as_mut_ptr()) }
    }
}

/// A `DescriptorOrdering`, with its descriptors.
pub(super) struct Ordering(Box<MaybeUninit<DescriptorOrdering>>);

impl Ordering {
    pub(super) fn copy_of(ordering: &DescriptorOrdering) -> Self {
        let mut copy = Box::new(MaybeUninit::<DescriptorOrdering>::uninit());
        // SAFETY: this constructs a copy.
        unsafe { ordering_copy_c1(copy.as_mut_ptr().cast(), ordering.as_ptr()) }; // Throws
        Ordering(copy)
    }

    pub(super) fn as_mut_ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}

impl core::ops::Deref for Ordering {
    type Target = DescriptorOrdering;
    fn deref(&self) -> &DescriptorOrdering {
        // SAFETY: the ordering is constructed.
        unsafe { self.0.assume_init_ref() }
    }
}

impl Drop for Ordering {
    fn drop(&mut self) {
        // SAFETY: the ordering is constructed, and not used again.
        unsafe { crate::query::inline::ordering_d1(self.0.as_mut_ptr().cast()) }
    }
}

// ---------------------------------------------------------------------------
// Delivery
// ---------------------------------------------------------------------------

/// The results that the worker gives to the thread of the realm.
///
/// The worker changes only `handover`, and the other thread moves that to `delivered` when the realm advances to that
/// version.
pub(super) struct Delivery(Mutex<Results>);

enum Results {
    /// The source has no results.
    Nothing,
    View(ViewDelivery),
    Indices(IndexDelivery),
}

/// A view with its transaction.
#[derive(Default)]
struct ViewInTransaction {
    view: Option<ViewBox>,
    /// It is dropped after the view. It stays when the view is taken.
    transaction: Option<TransactionRef>,
}

impl ViewInTransaction {
    /// Advances the transaction to this version, if there is one.
    fn advance_to(&self, target: &Transaction) {
        if let Some(transaction) = &self.transaction {
            transaction.advance_read(None, target.version_id()); // Throws
        }
    }

    /// Imports a view of `target`, which has the same version.
    fn set_view(&mut self, view: &ViewBox, target: &Transaction) {
        let transaction = self.transaction.get_or_insert_with(|| target.duplicate()); // Throws
        self.view = Some(view.import(transaction)); // Throws
    }
}

struct ViewDelivery {
    handover: ViewInTransaction,
    delivered: ViewInTransaction,
    /// Whether the `Results` used the last ones. Otherwise there is no need for new ones, unless there are callbacks.
    were_used: bool,
}

struct IndexDelivery {
    handover: Option<(LocalVec<usize>, u64)>,
    delivered: Option<(LocalVec<usize>, u64)>,
    were_used: bool,
}

impl Delivery {
    pub(super) fn nothing() -> Self {
        Delivery(Mutex::new(Results::Nothing))
    }

    fn of_view() -> Self {
        let (handover, delivered) = Default::default();
        Delivery(Mutex::new(Results::View(ViewDelivery { handover, delivered, were_used: true })))
    }

    fn of_indices() -> Self {
        Delivery(Mutex::new(Results::Indices(IndexDelivery { handover: None, delivered: None, were_used: true })))
    }

    pub(super) fn clear(&self) {
        *lock(&self.0) = Results::Nothing;
    }

    fn were_used(&self) -> bool {
        match &*lock(&self.0) {
            Results::Nothing => false,
            Results::View(delivery) => delivery.were_used,
            Results::Indices(delivery) => delivery.were_used,
        }
    }

    /// `do_prepare_handover(transaction)` for a view, which is in this transaction.
    fn hand_over_view(&self, view: Option<ViewBox>, transaction: &Transaction) {
        let Results::View(ViewDelivery { handover, .. }) = &mut *lock(&self.0) else { return };
        handover.view = None;
        handover.advance_to(transaction); // Throws
        if let Some(view) = view {
            handover.set_view(&view, transaction); // Throws
        }
    }

    /// `do_prepare_handover(transaction)` for the indices of a collection.
    fn hand_over_indices(&self, indices: Option<LocalVec<usize>>, transaction: &Transaction) {
        let Results::Indices(IndexDelivery { handover, .. }) = &mut *lock(&self.0) else { return };
        *handover = indices.map(|indices| (indices, transaction.version()));
    }

    /// `prepare_to_deliver()`: false if nothing can be delivered. `realm` is that of the notifier, if it is in use.
    pub(super) fn prepare_to_deliver(&self, realm: Option<&RealmRef>, is_alive: bool) -> bool {
        match &mut *lock(&self.0) {
            Results::Nothing => true,
            Results::View(delivery) => {
                let ViewDelivery { handover, delivered, were_used } = delivery;
                let Some(realm) = realm else {
                    (handover.view, delivered.view) = (None, None);
                    return false;
                };
                let Some(view) = handover.view.take() else {
                    let version = realm.has_transaction().then(|| realm.read_transaction_version().version); // Throws
                    let is_old = |transaction: &TransactionRef| version.is_none_or(|version| transaction.version() < version);
                    if delivered.transaction.as_ref().is_some_and(is_old) {
                        *delivered = ViewInTransaction::default();
                    }
                    return true;
                };
                *were_used = delivered.view.take().is_none();
                let transaction = handover.transaction.as_ref().expect("the view is of a transaction");
                delivered.advance_to(transaction); // Throws
                delivered.set_view(&view, transaction); // Throws
                true
            }
            Results::Indices(delivery) if is_alive => {
                if let Some(indices) = delivery.handover.take() {
                    delivery.were_used = delivery.delivered.replace(indices).is_none();
                }
                true
            }
            Results::Indices(_) => false,
        }
    }
}

impl Notifier {
    /// `get_tableview(out)`: the view that the worker made, if it is for this version of the realm.
    pub(super) fn take_table_view(&self) -> Option<ViewBox> {
        let (delivery, transaction) = self.delivery();
        let Results::View(ViewDelivery { delivered, .. }) = &mut *lock(&delivery.0) else { return None };
        let (view, transaction) = (delivered.view.as_ref()?, transaction?);
        let version = delivered.transaction.as_ref()?.version();
        if transaction.stage() != Stage::Reading || version != transaction.version() {
            return None;
        }
        let result = view.import(&transaction); // Throws
        delivered.view = None;
        Some(result)
    }

    /// `get_list_indices(out)`: the indices that the worker made, if they are for this version of the realm.
    pub(super) fn take_list_indices(&self) -> Option<LocalVec<usize>> {
        let (delivery, transaction) = self.delivery();
        let Results::Indices(IndexDelivery { delivered, .. }) = &mut *lock(&delivery.0) else { return None };
        let version = transaction?.version();
        delivered.take_if(|(_, delivered)| *delivered == version).map(|(indices, _)| indices)
    }
}

// ---------------------------------------------------------------------------
// ResultsNotifier
// ---------------------------------------------------------------------------

/// `ResultsNotifier`
struct QuerySource {
    /// The query and the ordering together with the rest.
    query: QueryBox,
    ordering: Ordering,
    target_is_in_table_order: bool,
    /// The view that the query found, until it is handed over.
    view: Option<ViewBox>,
    /// The table versions of the last run of the query.
    last_seen_versions: LocalVec<TableVersion>,
    /// The objects of the last view, to compare them with those of the next.
    previous_objs: Vec<i64>,
}

/// The realm and the ordering of a `Results`.
///
/// # Safety
/// `results` must be a `Results`, during `'a`, whose realm is not closed.
unsafe fn realm_and_ordering<'a>(results: *const u8) -> (&'a RealmRef, &'a DescriptorOrdering) {
    // SAFETY: same contract.
    unsafe { (RealmRef::of(&(*rp(results)).realm), &(*rp(results)).ordering) }
}

/// `std::make_shared<ResultsNotifier>(results)`
///
/// # Safety
/// `results` must be a `Results` with objects, whose realm is not closed.
pub(super) unsafe fn results_notifier(results: *mut u8) -> Arc<Notifier> {
    // SAFETY: same contract.
    let (realm, ordering) = unsafe { realm_and_ordering(results) };
    // SAFETY: same contract.
    let query = unsafe { QueryBox::of_results(results) }; // Throws
    let describe = || {
        let mut text = b"'".to_vec();
        text.extend(class_name(query.table()?)); // Throws
        text.push(b'\'');
        if let Some(conditions) = query.conditions() {
            text.extend([b" where \"", &conditions[..], b"\""].concat());
        }
        Some(text)
    };
    let create = |transaction: &Transaction| {
        let source = QuerySource {
            query: query.import(transaction, PAYLOAD_MOVE), // Throws
            ordering: Ordering::copy_of(ordering), // Throws
            // SAFETY: same contract.
            target_is_in_table_order: unsafe { results_is_in_table_order(results) }, // Throws
            view: None,
            last_seen_versions: LocalVec::new(),
            previous_objs: Vec::new(),
        };
        NewSource { source: Box::new(source), delivery: Delivery::of_view() }
    };
    Notifier::new(realm, create, |_| describe(), c"Creating ResultsNotifier for %1") // Throws
}

fn class_name(table: &Table) -> Vec<u8> {
    // SAFETY: the name is in the group until that changes.
    unsafe { table_get_class_name(table).as_bytes() }.unwrap_or_default().to_vec() // Throws
}

impl QuerySource {
    /// `calculate_changes()`
    fn calculate_changes(&mut self, run: &mut Run<'_>, view: &ViewBox) {
        let previous = replace(&mut self.previous_objs, view.keys().collect());
        let Some(table) = self.query.table() else { return };
        if !run.state.has_run || !run.state.has_callbacks {
            return;
        }
        let changes = run.objects.info.and_then(|info| info.table(table.key()));
        let is_deleted = |obj| changes.is_some_and(|changes: &ObjectChangeSet| changes.is_deleted(obj));
        let previous = previous.into_iter().map(|obj| if is_deleted(obj) { NULL_KEY } else { obj });
        let mut objects = run.objects.checker(table); // Throws
        *run.changes = CollectionChangeBuilder::calculate(
            previous,
            self.previous_objs.iter().copied(),
            |obj| objects.is_changed(obj), // Throws
            self.target_is_in_table_order,
        );
    }
}

impl Source for QuerySource {
    fn reattach(&mut self, transaction: &Transaction) {
        if self.query.table().is_some() {
            self.query = self.query.import(transaction, PAYLOAD_MOVE); // Throws
        }
    }

    fn require<'a>(&'a self, _: &'a Transaction, _: &mut TransactionChangeInfo, state: State) -> Required<'a> {
        let root_table = self.query.table();
        let needs_objects = root_table.is_some() && state.has_run && state.has_callbacks;
        Required { slot: None, root_table, needs_objects }
    }

    fn run(&mut self, _: &Transaction, mut run: Run<'_>) {
        let _logger = run.log_duration(c"ResultsNotifier");
        let Some(table) = self.query.table() else {
            // The table was removed, so report all objects as deleted
            *run.changes = CollectionChangeBuilder::default();
            run.changes.deletions.set(self.previous_objs.len());
            self.previous_objs.clear();
            return;
        };
        // Don't run the query if the results aren't actually going to be used
        if !run.has_realm() || (!run.state.has_callbacks && !run.delivery.were_used()) {
            return;
        }

        let mut new_versions = self.query.sync_view_if_needed(); // Throws
        // SAFETY: the table is alive.
        unsafe { self.ordering.collect_dependencies(self.query.table_ref()) }; // Throws
        self.ordering.add_versions(table.parent_group(), &mut new_versions.0); // Throws
        if run.state.has_run && table_versions_eq(&new_versions.0, &self.last_seen_versions.0) {
            // We've run previously and none of the tables involved in the query changed so we don't need to rerun the
            // query, but we still need to check each object in the results to see if it was modified
            if !run.objects.has_any() {
                return;
            }
            let mut objects = run.objects.checker(table); // Throws
            for (index, obj) in self.previous_objs.iter().enumerate() {
                if objects.is_changed(*obj) {
                    run.changes.modifications.add(index); // Throws
                }
            }
            return;
        }

        let view = ViewBox::of_query(&self.query); // Throws
        // Syncing will be done here
        view.set_ordering(&self.ordering); // Throws
        self.last_seen_versions = new_versions;
        self.calculate_changes(&mut run, &view); // Throws
        self.view = Some(view);
    }

    fn prepare_handover(&mut self, transaction: &Transaction, delivery: &Delivery) {
        delivery.hand_over_view(self.view.take(), transaction); // Throws
    }
}

// ---------------------------------------------------------------------------
// ListResultsNotifier
// ---------------------------------------------------------------------------

/// `ListResultsNotifier`
struct ListResultsSource {
    list: Option<CollectionPtr>,
    /// True is ascending.
    sort_order: Option<bool>,
    distinct: bool,
    /// The indices of the results in the collection, until they are handed over.
    indices: Option<LocalVec<usize>>,
    /// Those of the last run.
    previous_indices: Vec<usize>,
}

/// `std::make_shared<ListResultsNotifier>(results)`
///
/// # Safety
/// `results` must be a `Results` of a collection of plain values, whose realm is not closed.
pub(super) unsafe fn list_results_notifier(results: *mut u8) -> Arc<Notifier> {
    // SAFETY: same contract.
    let (realm, ordering) = unsafe { realm_and_ordering(results) };
    // SAFETY: same contract.
    let list = unsafe { (*rp(results)).collection.clone() };
    let (sort_order, distinct) = ordering.sort_and_distinct();
    let suffix = match sort_order {
        Some(true) => " sorted ascending",
        Some(false) => " sorted descending",
        None => "",
    };
    Notifier::new(
        realm,
        |_| {
            let (indices, previous_indices) = Default::default();
            let source = ListResultsSource { list: list.clone(), sort_order, distinct, indices, previous_indices };
            NewSource { source: Box::new(source), delivery: Delivery::of_indices() }
        },
        |_| list.as_ref().map(|list| list.describe(suffix)), // Throws
        c"Creating ListResultsNotifier for %1",
    )
}

impl ListResultsSource {
    /// `calculate_changes()`
    fn calculate_changes(&mut self, run: &mut Run<'_>, indices: &[usize]) {
        let previous = replace(&mut self.previous_indices, indices.to_vec());
        // Unsorted lists can just forward the changeset directly from the transaction log parsing, but sorted lists need
        // to perform diffing
        let is_ordered = self.sort_order.is_some() || self.distinct;
        if !run.state.has_run || !run.state.has_callbacks || !is_ordered {
            return;
        }
        let changes = core::mem::take(run.changes);
        let CollectionChangeBuilder { insertions, deletions, modifications, .. } = &changes;
        // An element that was deleted is not in the new results.
        const DELETED: i64 = -1;
        let previous = previous.into_iter().map(|index| match deletions.contains(index) {
            true => DELETED,
            false => insertions.shift(deletions.unshift(index)) as i64,
        });
        *run.changes = CollectionChangeBuilder::calculate(
            previous,
            indices.iter().map(|index| *index as i64),
            |index| modifications.contains(index as usize),
            false,
        );
    }
}

impl Source for ListResultsSource {
    fn reattach(&mut self, transaction: &Transaction) {
        if let Some(list) = self.list.as_ref().filter(|list| list.is_attached()) {
            // SAFETY: the object of the list is one of the transaction that it was found in, which is alive.
            self.list = unsafe { import_collection(transaction.group(), &**list) }; // Throws
        }
    }

    fn require<'a>(&'a self, _: &'a Transaction, info: &mut TransactionChangeInfo, _: State) -> Required<'a> {
        // The origin object may have been deleted after the notification was added.
        let list = self.list.as_ref().filter(|list| list.is_attached());
        Required { slot: list.map(|list| list.observe(info)), ..Required::default() } // Throws
    }

    fn run(&mut self, _: &Transaction, mut run: Run<'_>) {
        let Some(list) = self.list.as_ref().filter(|list| list.is_attached()) else {
            // The list was deleted, so report all of the rows being removed
            *run.changes = CollectionChangeBuilder::default();
            run.changes.deletions.set(self.previous_indices.len());
            self.previous_indices.clear();
            run.report_deletion();
            return;
        };
        // `need_to_run()`: don't run the query if the results aren't actually going to be used
        let is_used = run.state.is_alive && (run.state.has_callbacks || run.delivery.were_used());
        if !is_used || (run.state.has_run && !list.has_changed()) {
            return;
        }
        let _logger = run.log_duration(c"ListResultsNotifier");

        let mut indices = LocalVec::new();
        match (self.distinct, self.sort_order) {
            (true, order) => list.distinct(&mut indices.0, order),            // Throws
            (false, Some(ascending)) => list.sort(&mut indices.0, ascending), // Throws
            (false, None) => (0..list.len()).for_each(|index| indices.push(index)),
        }
        list.add_nested_modifications(run.changes); // Throws
        self.calculate_changes(&mut run, &indices);
        self.indices = Some(indices);
    }

    fn prepare_handover(&mut self, transaction: &Transaction, delivery: &Delivery) {
        delivery.hand_over_indices(self.indices.take(), transaction);
    }
}
