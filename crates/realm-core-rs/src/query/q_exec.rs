//! Runs a `Query`: finds, counts and adds up what matches, and describes the query (`query.cpp`).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use std::sync::MutexGuard;
use std::time::Instant;

use super::nodes::{All, Description};
use super::q::Query;
use super::state::{Collect, QueryState};
use crate::cluster_tree::iterator::TreeIterator;
use crate::cluster_tree::Step;
use crate::error::{catch, noexcept, Class};
use crate::libstdcxx::LocalVec;
use crate::logger::{level, LogCategory, Logger};
use crate::obj::Obj;
use crate::printable::Printable;
use crate::serializer::SerialisationState;
use crate::table::aggregates::{self as agg, AggLeaf, Extreme};
use crate::cluster::leaf::Leaf;
use crate::table::misc::get_logger;
use crate::table::{Table, TableVersion, TableVersions};
use crate::table_view::{DescriptorOrdering, TableView};
use crate::types::{Mixed, OptMixed};

const NULL_KEY: i64 = -1;

// --- Messages -------------------------------------------------------------------------------------------

/// Logs messages about a run of a query, if someone wants them.
struct RunLogger<'a> {
    logger: Option<&'a Logger>,
    start: Instant,
}

impl<'a> RunLogger<'a> {
    fn new(query: &'a Query) -> Self {
        let logs = |logger: &&Logger| logger.would_log(LogCategory::Query, level::DEBUG);
        RunLogger { logger: get_logger(query.table()).filter(logs), start: Instant::now() } // Throws
    }

    fn log(&self, format: &CStr, values: &[Printable]) {
        if let Some(logger) = self.logger {
            logger.log_format(LogCategory::Query, level::DEBUG, format, values); // Throws
        }
    }

    /// The run starts. The first value is the description of the query.
    fn start(&mut self, query: &Query, format: &CStr, limit: usize) {
        if self.logger.is_some() {
            self.log(format, &[Printable::bytes(&query.description_safe()), Printable::int(limit as i64)]); // Throws
            self.start = Instant::now();
        }
    }

    /// The run ends. The values are its result and how many microseconds it took.
    fn end(&self, format: &CStr, result: Printable) {
        if self.logger.is_some() {
            self.log(format, &[result, Printable::int(self.start.elapsed().as_micros() as i64)]); // Throws
        }
    }
}

// --- Runs -----------------------------------------------------------------------------------------------

impl Query {
    /// `init()`: a run starts, which has the conditions for itself until it ends.
    pub(crate) fn init(&self) -> MutexGuard<'_, All> {
        self.table(); // Throws
        let mut conditions = self.conditions();
        conditions.init(self.list().is_none()); // Throws
        conditions
    }

    /// `eval_object(object)`, after `init`.
    pub(crate) fn matches(&self, object: &Obj) -> bool {
        self.conditions().matches_object(object) // Throws
    }

    /// Gives the state the objects that match, with their values in a column that has arrays of this type.
    fn run(&self, state: &mut QueryState, values: Option<(i64, AggLeaf)>) {
        let conditions = &mut *self.init(); // Throws
        let clusters = &self.table().clusters;
        let value = |object: &Obj| values.map_or(Mixed::NULL, |(column, _)| object.value(column));
        if let Some(list) = self.list() {
            for ndx in 0..list.len() {
                let object = list.object(ndx); // Throws
                let is_match = (values.is_none() || object.is_valid()) && conditions.matches_object(&object); // Throws
                if is_match && !state.match_object(object.key, value(&object)) {
                    break;
                }
            }
        } else if let Some(found) = conditions.take_indexed() {
            for ndx in 0..conditions.indexed_len(found) {
                let key = conditions.indexed_key(found, ndx);
                let goes_on = if values.is_none() && conditions.active() == 0 {
                    state.match_object(key, Mixed::NULL)
                } else {
                    let object = clusters.get(key); // Throws
                    !conditions.matches_object(&object) || state.match_object(key, value(&object)) // Throws
                };
                if !goes_on {
                    break;
                }
            }
        } else {
            let mut traverse = |leaf: Option<Leaf<'_>>| {
                // Throws
                clusters.traverse(|cluster| {
                    // SAFETY: nothing changes the cluster during the run. The leaf is of the type of the column, and has the
                    // values of these rows.
                    unsafe {
                        conditions.set_cluster(cluster); // Throws
                        if let (Some(leaf), Some((column, _))) = (leaf, values) {
                            cluster.init_leaf(column, leaf); // Throws
                        }
                        state.set_rows(cluster, leaf.as_ref());
                        conditions.aggregate(cluster, state); // Throws
                    }
                    if state.is_full() { Step::Stop } else { Step::Next }
                });
            };
            match values {
                Some((_, kind)) => agg::with_leaf(self.table(), kind, |leaf| traverse(Some(leaf))),
                None => traverse(None),
            }
        }
    }

    // --- Aggregates --------------------------------------------------------------------------------------

    /// `aggregate<T>(state, column)`
    fn aggregate(&self, state: &mut QueryState, column: i64, kind: AggLeaf) {
        if self.list().is_none() && !self.has_conditions() {
            agg::aggregate(self.table(), state, column, kind); // Throws
        } else {
            self.run(state, Some((column, kind))); // Throws
        }
    }

    /// `sum(column)`
    pub(crate) fn sum(&self, column: i64) -> OptMixed {
        agg::helper_sum(self.table(), column, |state, kind| self.aggregate(state, column, kind)) // Throws
    }

    /// `avg(column)`
    pub(crate) fn avg(&self, column: i64) -> OptMixed {
        agg::helper_avg(self.table(), column, None, |state, kind| self.aggregate(state, column, kind)) // Throws
    }

    /// `min(column)` or `max(column)`
    pub(crate) fn extreme(&self, column: i64, extreme: Extreme) -> OptMixed {
        agg::helper_minmax(self.table(), column, None, extreme, |state, kind| self.aggregate(state, column, kind)) // Throws
    }

    // --- Finding -----------------------------------------------------------------------------------------

    /// `find()`: the key of the first object, or the null key.
    pub(crate) fn find(&self) -> i64 {
        if !self.has_table() {
            return NULL_KEY;
        }
        let mut logger = RunLogger::new(self); // Throws
        logger.start(self, c"Query find first: '%1'", 0); // Throws
        let key = self.find_unlogged(); // Throws
        logger.end(c"Query first found: %1, Duration: %2 us", Printable::ObjKey(key)); // Throws
        key
    }

    fn find_unlogged(&self) -> i64 {
        let mut conditions = self.init(); // Throws
        if self.ordering.as_ref().is_some_and(|ordering| ordering.will_apply_sort() || ordering.will_apply_distinct()) {
            drop(conditions);
            let view = self.find_all(usize::MAX); // Throws
            return if view.len() > 0 { view.key(0) } else { NULL_KEY };
        }
        let clusters = &self.table().clusters;
        match self.list() {
            Some(list) if conditions.is_empty() => {
                if list.len() > 0 { list.key(0) } else { NULL_KEY }
            }
            Some(list) => {
                let mut objects = (0..list.len()).map(|ndx| list.object(ndx)); // Throws
                objects.find(|object| conditions.matches_object(object)).map_or(NULL_KEY, |object| object.key) // Throws
            }
            None if conditions.is_empty() => {
                if clusters.len() == 0 { NULL_KEY } else { TreeIterator::with(clusters, 0, |first| first.object().key) }
            }
            None => {
                let mut key = NULL_KEY;
                // Throws
                clusters.traverse(|cluster| {
                    // SAFETY: nothing changes the cluster during the run.
                    unsafe { conditions.set_cluster(cluster) }; // Throws
                    let Some(row) = conditions.find_first(cluster, 0..cluster.len()) else { return Step::Next };
                    key = cluster.key(row);
                    Step::Stop
                });
                key
            }
        }
    }

    /// `do_find_all(state)`
    pub(crate) fn do_find_all(&self, state: &mut QueryState) {
        let mut logger = RunLogger::new(self); // Throws
        if state.limit() == 0 {
            logger.log(c"Query find all: limit = 0 -> result: 0", &[]); // Throws
            return;
        }
        logger.start(self, c"Query find all: '%1', limit = %2", state.limit()); // Throws
        self.run(state, None); // Throws
        logger.end(c"Query found: %1, Duration: %2 us", Printable::uint(state.match_count() as u64)); // Throws
    }

    /// `find_all(limit)`
    pub(crate) fn find_all(&self, limit: usize) -> TableView {
        let view = TableView::of_query(self, limit); // Throws
        match &self.ordering {
            Some(ordering) => view.set_ordering(ordering), // Throws
            None => view.do_sync(),                        // Throws
        }
        view
    }

    /// `find_all(ordering)`
    pub(crate) fn find_all_ordered(&self, ordering: &DescriptorOrdering) -> TableView {
        if ordering.is_empty() {
            return self.find_all(usize::MAX); // Throws
        }
        let limits: Option<Vec<usize>> =
            ordering.with_descriptors(|descriptors| descriptors.iter().map(|descriptor| descriptor.as_limit()).collect());
        if let Some(limits) = limits {
            return self.find_all(limits.into_iter().min().unwrap_or(usize::MAX)); // Throws
        }
        self.find_all_and_apply(ordering) // Throws
    }

    fn find_all_and_apply(&self, ordering: &DescriptorOrdering) -> TableView {
        let view = TableView::of_query(self, usize::MAX); // Throws
        view.set_ordering(ordering); // Throws
        view
    }

    /// `count(ordering)`
    pub(crate) fn count(&self, ordering: &DescriptorOrdering) -> usize {
        if !self.has_table() {
            return 0;
        }
        let limit = ordering.min_limit();
        if limit == Some(0) {
            return 0;
        }
        // No `FilterDescriptor` is made in this port.
        if ordering.will_apply_distinct() {
            self.find_all_and_apply(ordering).len() // Throws
        } else {
            self.do_count(limit.unwrap_or(usize::MAX)) // Throws
        }
    }

    /// `do_count(limit)`
    fn do_count(&self, limit: usize) -> usize {
        let mut logger = RunLogger::new(self); // Throws
        if limit == 0 {
            logger.log(c"Query count: limit = 0 -> result: 0", &[]); // Throws
            return 0;
        }
        if !self.has_conditions() {
            let count = self.list().map_or_else(|| self.table().clusters.len(), |list| list.len()).min(limit);
            let values = [Printable::int(limit as i64), Printable::uint(count as u64)];
            logger.log(c"Query count (no condition): limit = %1 -> result: %2", &values); // Throws
            return count;
        }
        logger.start(self, c"Query count: '%1', limit = %2", limit); // Throws
        let count = self.count_matches(limit); // Throws
        logger.end(c"Query matches: %1, Duration: %2 us", Printable::uint(count as u64)); // Throws
        count
    }

    fn count_matches(&self, limit: usize) -> usize {
        // C++ does not look at the limit if there is a list.
        let mut state = QueryState::new(if self.list().is_some() { usize::MAX } else { limit }, Collect::Count);
        self.run(&mut state, None); // Throws
        state.match_count()
    }

    // --- Descriptions ------------------------------------------------------------------------------------

    /// `get_description(state)`
    pub(crate) fn describe(&self, state: &mut SerialisationState) -> Vec<u8> {
        let mut out = Description::new(state);
        self.conditions().describe(&mut out); // Throws
        let mut text = out.into_text();
        if let Some(list) = self.list() {
            text.extend_from_slice(format!(" VIEW {{ {} element(s) }}", list.len()).as_bytes());
        }
        if text.is_empty() {
            text.extend_from_slice(b"TRUEPREDICATE");
        }
        if let Some(ordering) = &self.ordering {
            text.push(b' ');
            text.extend_from_slice(&ordering.description(self.table())); // Throws
        }
        text
    }

    /// `get_description()`
    pub(crate) fn description(&self) -> Vec<u8> {
        self.describe(&mut SerialisationState::new(self.table().parent_group())) // Throws
    }

    /// `get_description_safe()`: ends the process if the table is gone.
    pub(crate) fn description_safe(&self) -> Vec<u8> {
        noexcept(|| {
            catch(Class::Exception, || self.description()).unwrap_or_else(|error| {
                if let Some(logger) = get_logger(self.table()) {
                    let values = [Printable::bytes(error.what())];
                    logger.log_format(logger.category(), level::WARN, c"Query::get_description() failed: '%1'", &values);
                }
                b"Unknown Query".to_vec()
            })
        })
    }

    // --- Versions ----------------------------------------------------------------------------------------

    /// `get_outside_versions(versions)`: adds the versions of the tables that this depends on.
    pub(crate) fn add_versions(&self, versions: &mut TableVersions) {
        if !self.has_table() {
            return;
        }
        let table = self.table();
        let mut add = |table: &Table| versions.push(TableVersion { table: table.key(), content_version: table.content_version() }); // Throws
        add(table);
        let keys = self.table_keys.get_or_init(|| {
            // The conditions add the tables that are not there yet.
            let mut keys = vec![table.key()];
            self.conditions().collect_dependencies(&mut keys); // Throws
            keys.split_off(1)
        });
        if let Some(group) = table.parent_group() {
            keys.iter().for_each(|key| {
                // SAFETY: the group has the table, and keeps its accessor.
                add(unsafe { Table::from_ref(&group.table_ref(*key)) }) // Throws
            });
        }
        if let Some(list) = self.list() {
            list.add_dependencies(versions); // Throws
        }
    }

    /// `sync_view_if_needed()`: the versions of the tables that this depends on.
    pub(crate) fn sync_view_if_needed(&self) -> LocalVec<TableVersion> {
        if let Some(list) = self.list() {
            list.sync_if_needed(); // Throws
        }
        let mut versions = LocalVec::new();
        self.add_versions(&mut versions.0); // Throws
        versions
    }
}
