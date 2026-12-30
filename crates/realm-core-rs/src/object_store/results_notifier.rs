//! Port of `object-store/impl/results_notifier.cpp`: finds the changes in the objects of a query, or in the elements of
//! a sorted or distinct collection. The worker also does the query or the sort, so that the `Results` can take what it
//! found.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::replace;
use std::sync::{Arc, Mutex};

use super::change_info::TransactionChangeInfo;
use super::collection_change_builder::CollectionChangeBuilder;
use super::collection_notifier::{lock, NewSource, Notifier, Required, Run, Source, State};
use super::object_changeset::ObjectChangeSet;
use super::shared_realm::RealmRef;
use crate::collection::base::CollectionPtr;
use crate::db::txn::TransactionRef;
use crate::libstdcxx::LocalVec;
use crate::obj::{table_get_class_name, NULL_KEY};
use crate::query::q::Query;
use crate::query::q_exec::get_description_safe;
use crate::transaction::import::import_collection;
use crate::table::{table_versions_eq, Table, TableVersion};
use crate::table_view::{DescriptorOrdering, TableView};
use crate::to_string::with_built_string;
use crate::transaction::{Stage, Transaction};

/// `PayloadPolicy::Move`
const PAYLOAD_MOVE: i32 = 2;

// ---------------------------------------------------------------------------
// The query
// ---------------------------------------------------------------------------

impl Query {
    /// The table, if it was not removed.
    fn live_table(&self) -> Option<&Table> {
        self.has_table().then(|| self.table())
    }

    /// `get_description_safe()`, if the query has conditions.
    fn conditions(&self) -> Option<Vec<u8>> {
        // SAFETY: this is a query. The function constructs the string.
        let describe = || unsafe {
            with_built_string(|text| _ = get_description_safe(text.cast(), self.as_ptr()), <[u8]>::to_vec)
        };
        self.has_conditions().then(describe)
    }

    /// `view_owner_obj_key()`: the key of the object that has the collection to which the query is restricted, or the null
    /// key.
    pub(super) fn view_owner_key(&self) -> i64 {
        self.list().map_or(NULL_KEY, |list| list.owning_obj().key)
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
    view: Option<TableView>,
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
    fn set_view(&mut self, view: &TableView, target: &Transaction) {
        let transaction = self.transaction.get_or_insert_with(|| target.duplicate()); // Throws
        self.view = Some(TableView::import(view, transaction, PAYLOAD_MOVE)); // Throws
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
    fn hand_over_view(&self, view: Option<TableView>, transaction: &Transaction) {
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
    pub(super) fn take_table_view(&self) -> Option<TableView> {
        let (delivery, transaction) = self.delivery();
        let Results::View(ViewDelivery { delivered, .. }) = &mut *lock(&delivery.0) else { return None };
        let (view, transaction) = (delivered.view.as_ref()?, transaction?);
        let version = delivered.transaction.as_ref()?.version();
        if transaction.stage() != Stage::Reading || version != transaction.version() {
            return None;
        }
        let result = TableView::import(view, &transaction, PAYLOAD_MOVE); // Throws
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
    query: Query,
    ordering: DescriptorOrdering,
    target_is_in_table_order: bool,
    /// The view that the query found, until it is handed over.
    view: Option<TableView>,
    /// The table versions of the last run of the query.
    last_seen_versions: LocalVec<TableVersion>,
    /// The objects of the last view, to compare them with those of the next.
    previous_objs: Vec<i64>,
}

/// `std::make_shared<ResultsNotifier>(results)`: for results with objects, whose realm is not closed.
pub(super) fn results_notifier(
    realm: &RealmRef,
    query: &Query,
    ordering: &DescriptorOrdering,
    is_in_table_order: bool,
) -> Arc<Notifier> {
    let describe = || {
        let mut text = b"'".to_vec();
        text.extend(class_name(query.live_table()?)); // Throws
        text.push(b'\'');
        if let Some(conditions) = query.conditions() {
            text.extend([b" where \"", &conditions[..], b"\""].concat());
        }
        Some(text)
    };
    let create = |transaction: &Transaction| {
        let source = QuerySource {
            query: Query::import(query, transaction, PAYLOAD_MOVE), // Throws
            ordering: ordering.clone(), // Throws
            target_is_in_table_order: is_in_table_order,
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
    fn calculate_changes(&mut self, run: &mut Run<'_>, view: &TableView) {
        let previous = replace(&mut self.previous_objs, (0..view.len()).map(|ndx| view.key(ndx)).collect());
        let Some(table) = self.query.live_table() else { return };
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
        if self.query.live_table().is_some() {
            self.query = Query::import(&self.query, transaction, PAYLOAD_MOVE); // Throws
        }
    }

    fn require<'a>(&'a self, _: &'a Transaction, _: &mut TransactionChangeInfo, state: State) -> Required<'a> {
        let root_table = self.query.live_table();
        let needs_objects = root_table.is_some() && state.has_run && state.has_callbacks;
        Required { slot: None, root_table, needs_objects }
    }

    fn run(&mut self, _: &Transaction, mut run: Run<'_>) {
        let _logger = run.log_duration(c"ResultsNotifier");
        let Some(table) = self.query.live_table() else {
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
        self.ordering.collect_dependencies(table); // Throws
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

        let view = TableView::of_query(&self.query, usize::MAX); // Throws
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
    /// The indices of the results in the collection, until they are handed over.
    indices: Option<LocalVec<usize>>,
    /// How many there were in the last run.
    previous_len: usize,
}

/// `std::make_shared<ListResultsNotifier>(results)`: for results with the plain values of a collection, whose realm is not
/// closed.
pub(super) fn list_results_notifier(realm: &RealmRef, list: Option<CollectionPtr>) -> Arc<Notifier> {
    Notifier::new(
        realm,
        |_| {
            let source = ListResultsSource { list: list.clone(), indices: None, previous_len: 0 };
            NewSource { source: Box::new(source), delivery: Delivery::of_indices() }
        },
        |_| list.as_ref().map(|list| list.describe()), // Throws
        c"Creating ListResultsNotifier for %1",
    )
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
            run.changes.deletions.set(replace(&mut self.previous_len, 0));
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
        // Values that are not objects cannot be sorted or made distinct: see `ensure_collection`.
        (0..list.len()).for_each(|index| indices.push(index));
        list.add_nested_modifications(run.changes); // Throws
        self.previous_len = indices.len();
        self.indices = Some(indices);
    }

    fn prepare_handover(&mut self, transaction: &Transaction, delivery: &Delivery) {
        delivery.hand_over_indices(self.indices.take(), transaction);
    }
}
