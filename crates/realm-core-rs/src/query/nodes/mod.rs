//! The conditions of a query: the `ParentNode` classes of `query_engine.hpp`.
//!
//! [`All`] has the conditions that must all be true: a node and its children in C++. Each is a [`Node`], which has what the
//! scheduler needs to know, and a [`Condition`].
//!
//! A query looks at one cluster after another. The conditions have accessors of the leaves of the cluster that
//! [`All::set_cluster`] gets, until they get another one.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::any::Any;
use core::ops::Range;

use super::state::QueryState;
use crate::cluster::Cluster;
use crate::cluster_tree::node::NodeBuf;
use crate::col_key::col_index;
use crate::index_string::handle::Index;
use crate::libstdcxx::LocalVec;
use crate::obj::Obj;
use crate::table::index::search_index_type;
use crate::table::Table;
use crate::types::{Mixed, TableRef};

mod any_value;
mod binary;
mod column;
mod describe;
mod expression;
mod fulltext;
mod index;
mod links;
mod logic;
mod op;
mod scalar;
mod string;
mod text;

pub(crate) use any_value::any_value;
pub(crate) use binary::binary;
pub(crate) use describe::Description;
pub(crate) use expression::{expression, never};
pub(crate) use fulltext::{fulltext, Path};
pub(crate) use links::links_to;
pub(crate) use logic::{not, or};
pub(crate) use op::Op;
pub(crate) use scalar::*;
pub(crate) use string::{string, string_in};

/// `IndexType::General`
const INDEX_GENERAL: i32 = 1;

/// What every condition has.
pub(crate) struct Base {
    /// The column of the condition, or the null key.
    pub(crate) column: i64,
    /// `m_dD`: how far apart the matches seem to be.
    distance: f64,
    /// `m_dT`: how long it seems to take to look at an object.
    pub(crate) time: f64,
    pub(crate) table: TableRef,
}

impl Base {
    fn new(column: i64, time: f64) -> Self {
        Base { column, distance: 0.0, time, table: TableRef::NULL }
    }

    /// `m_table->`. Throws if the ref is null or stale.
    pub(crate) fn table(&self) -> &Table {
        // SAFETY: the group keeps the accessor for as long as the query can be used.
        unsafe { Table::from_ref(&self.table) } // Throws
    }

    /// Whether the column has a search index that finds values.
    fn has_index(&self) -> bool {
        search_index_type(self.table(), self.column) == INDEX_GENERAL
    }

    /// The search index of the column, if it has one.
    fn index(&self) -> Option<Index<'_>> {
        let table = self.table(); // Throws
        table.check_column(self.column); // Throws
        table.index(col_index(self.column))
    }

    /// The objects that the search index has for a text, whatever its case, or for null.
    fn keys_ignoring_case(&self, text: Option<&[u8]>) -> Vec<i64> {
        let mut keys = LocalVec::new();
        let index = self.index().expect("the column has an index"); // Throws
        // SAFETY: the text is there.
        unsafe { index.find_all(&mut keys.0, Mixed::of_text(text), true) }; // Throws
        keys.to_vec()
    }

    fn cost(&self) -> f64 {
        const BYTES_AT_A_TIME: f64 = 8.0 * 64.0;
        BYTES_AT_A_TIME / self.distance + self.time
    }
}

/// A condition, which is about one column if it is not made of others.
pub(crate) trait Condition: Any {
    /// The copy has the condition, but not what it knows about a run of the query.
    fn clone_box(&self) -> Box<dyn Condition>;

    /// `table_changed()`
    fn set_table(&mut self, _base: &Base) {}

    /// `init(will_query_ranges)`: a run of the query starts. It looks at single objects, not at clusters, if
    /// `will_query_ranges` is false.
    fn init(&mut self, _base: &mut Base, _will_query_ranges: bool) {}

    /// `cluster_changed()`
    ///
    /// # Safety
    /// The cluster must be of the table, and not change until this gets another one or the last call that looks at rows.
    unsafe fn set_cluster(&mut self, base: &Base, cluster: &Cluster);

    /// `find_first_local(rows)`: the first of these rows of the cluster that matches.
    fn find_first(&mut self, base: &Base, cluster: &Cluster, rows: Range<usize>) -> Option<usize>;

    /// `find_all_local(rows)`: gives the state all rows that match. Returns whether to go on after these.
    fn find_all(&mut self, base: &Base, cluster: &Cluster, mut rows: Range<usize>, state: &mut QueryState) -> bool {
        while let Some(row) = self.find_first(base, cluster, rows.clone()) {
            if !state.match_row(cluster, row) {
                return false;
            }
            rows.start = row + 1;
        }
        true
    }

    /// `index_based_keys()`: the objects that match, if an index knows them.
    fn matches_by_index(&self) -> Option<&Evaluator> {
        None
    }

    fn has_search_index(&self, _base: &Base) -> bool {
        false
    }

    /// `describe(state)`
    fn describe(&self, base: &Base, out: &mut Description);

    /// Adds the tables, other than its own, that the condition depends on.
    fn collect_dependencies(&self, _tables: &mut Vec<u32>) {}

    /// The name of the C++ class, in two parts. The conditions of an `OR` are sorted by it.
    fn class_name(&self) -> (&'static str, &'static str);

    /// `consume_condition(other)`: makes this condition true where `other`, which is of the same class and about the same
    /// column, is true too. Returns false if it cannot.
    fn consume(&mut self, _other: &dyn Condition) -> bool {
        false
    }

    /// The alternatives, if this is an `OR`.
    fn alternatives(&mut self) -> Option<&mut Vec<All>> {
        None
    }
}

pub(crate) use index::Evaluator;

pub(crate) struct Node {
    base: Base,
    condition: Box<dyn Condition>,
}

impl Node {
    fn new(column: i64, time: f64, condition: impl Condition) -> Self {
        Node { base: Base::new(column, time), condition: Box::new(condition) }
    }

    fn find_first(&mut self, cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        self.condition.find_first(&self.base, cluster, rows)
    }

    fn matches(&mut self, cluster: &Cluster, row: usize) -> bool {
        self.find_first(cluster, row..row + 1).is_some()
    }
}

impl Clone for Node {
    fn clone(&self) -> Self {
        let Base { column, distance, time, table } = self.base;
        Node { base: Base { column, distance, time, table }, condition: self.condition.clone_box() }
    }
}

/// Conditions that must all be true. If there are none, every object matches.
#[derive(Default)]
pub(crate) struct All {
    nodes: Vec<Node>,
    /// `m_children` of the first node: the nodes that a run of the query still looks at. It changes as the query runs.
    order: Vec<usize>,
}

impl From<Node> for All {
    fn from(node: Node) -> Self {
        All { nodes: vec![node], order: Vec::new() }
    }
}

impl Clone for All {
    fn clone(&self) -> Self {
        All { nodes: self.nodes.clone(), order: Vec::new() }
    }
}

/// A condition that finds its matches in an index.
#[derive(Clone, Copy)]
pub(crate) struct Indexed(usize);

/// The values of `aggregate_internal`.
const MATCHES_AT_A_TIME: usize = 64;
const BEST_DISTANCE: usize = 512;
const PROBE_MATCHES: usize = 4;

impl All {
    pub(crate) fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// `add_child(other)`
    pub(crate) fn and(&mut self, other: All) {
        self.nodes.extend(other.nodes);
    }

    /// The alternatives, if the first condition is an `OR`.
    pub(crate) fn alternatives(&mut self) -> Option<&mut Vec<All>> {
        self.nodes.first_mut()?.condition.alternatives()
    }

    /// `set_table(table)`
    pub(crate) fn set_table(&mut self, table: TableRef) {
        // The nodes after one that has the table have it too.
        let count = self.nodes.iter().position(|node| node.base.table.table == table.table).unwrap_or(self.nodes.len());
        self.nodes[..count].iter_mut().for_each(|node| node.base.table = table);
        for node in self.nodes[..count].iter_mut().rev() {
            node.condition.set_table(&node.base); // Throws
        }
    }

    /// `init(will_query_ranges)`
    pub(crate) fn init(&mut self, will_query_ranges: bool) {
        for node in self.nodes.iter_mut().rev() {
            node.base.distance = 100.0;
            node.condition.init(&mut node.base, will_query_ranges); // Throws
        }
        self.order.clear();
        self.order.extend(0..self.nodes.len());
    }

    /// `set_cluster(cluster)`
    ///
    /// # Safety
    /// As for [`Condition::set_cluster`].
    pub(crate) unsafe fn set_cluster(&mut self, cluster: &Cluster) {
        for node in self.nodes.iter_mut().rev() {
            // SAFETY: same contract.
            unsafe { node.condition.set_cluster(&node.base, cluster) }; // Throws
        }
    }

    /// `find_first(start, end)`: the first of these rows of the cluster for which all conditions are true.
    pub(crate) fn find_first(&mut self, cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        let count = self.order.len();
        let (mut row, mut current, mut left) = (rows.start, 0, count);
        while row < rows.end && count > 0 {
            let found = self.nodes[self.order[current]].find_first(cluster, row..rows.end)?;
            if found != row {
                left = count;
                row = found;
            }
            left -= 1;
            if left == 0 {
                return Some(row);
            }
            current = (current + 1) % count;
        }
        (count == 0 && row < rows.end).then_some(row)
    }

    /// `eval_object(object)`: whether the object matches, which needs [`init`](Self::init) first.
    pub(crate) fn matches_object(&mut self, object: &Obj) -> bool {
        self.is_empty() || (object.is_valid() && self.matches(object)) // Throws
    }

    /// `match(obj)`
    fn matches(&mut self, object: &Obj) -> bool {
        let table = object.table_ref();
        // SAFETY: the object has a table.
        let table = unsafe { Table::from_ref(&table) }; // Throws
        let mut buffer = NodeBuf::new();
        let cluster = buffer.cluster(&table.clusters, 0);
        let (mem, row) = object.place();
        // SAFETY: this is the cluster of the object, which does not change here.
        unsafe {
            cluster.init(mem);
            cluster.set_offset((object.key as u64).wrapping_sub(cluster.key_value(row)));
            self.set_cluster(cluster); // Throws
        }
        self.find_first(cluster, row..row + 1).is_some()
    }

    // --- The scheduler -----------------------------------------------------------------------------------

    /// How many conditions a run still looks at.
    pub(crate) fn active(&self) -> usize {
        self.order.len()
    }

    /// `find_best_node()`: where in the active conditions the one with the lowest cost is.
    fn best(&self) -> usize {
        let cost = |at: usize| self.nodes[self.order[at]].base.cost();
        (1..self.order.len()).fold(0, |best, at| if cost(at) < cost(best) { at } else { best })
    }

    fn active_node(&self, at: usize) -> &Node {
        &self.nodes[self.order[at]]
    }

    /// The best condition, if it finds its matches in an index. The run does not look at this condition any more.
    pub(crate) fn take_indexed(&mut self) -> Option<Indexed> {
        if self.is_empty() {
            return None;
        }
        let best = self.best();
        self.active_node(best).condition.matches_by_index()?;
        Some(Indexed(self.order.swap_remove(best)))
    }

    fn matches_by_index(&self, Indexed(node): Indexed) -> &Evaluator {
        self.nodes[node].condition.matches_by_index().expect("the condition uses an index")
    }

    /// The number of objects in the index that match the condition.
    pub(crate) fn indexed_len(&self, node: Indexed) -> usize {
        self.matches_by_index(node).len()
    }

    /// The key of one of these objects.
    pub(crate) fn indexed_key(&self, node: Indexed, ndx: usize) -> i64 {
        self.matches_by_index(node).get(ndx)
    }

    /// `aggregate_local(state, start, end, local_limit)` of an active condition: looks for its matches, and gives the state
    /// those for which the others are true too. Stops after `limit` matches of its own. Returns where to go on, or `None`
    /// if the state has enough.
    fn aggregate_by(&mut self, at: usize, cluster: &Cluster, rows: Range<usize>, limit: usize, state: &mut QueryState) -> Option<usize> {
        let main = self.order[at];
        if let [node] = &mut self.nodes[..] {
            let goes_on = node.condition.find_all(&node.base, cluster, rows.clone(), state);
            return goes_on.then_some(rows.end);
        }
        let mut matches = 0;
        let mut next = rows.start;
        let distance = |length: usize, matches: usize| length as f64 / (matches as f64 + 1.1);
        loop {
            if matches == limit {
                self.nodes[main].base.distance = distance(next - 1 - rows.start, matches);
                return Some(next);
            }
            let Some(row) = self.nodes[main].find_first(cluster, next..rows.end) else {
                self.nodes[main].base.distance = distance(next - rows.start, matches);
                return Some(rows.end);
            };
            matches += 1;
            let matches_others = (0..self.nodes.len()).all(|other| other == main || self.nodes[other].matches(cluster, row));
            if matches_others && !state.match_row(cluster, row) {
                return None;
            }
            next = row + 1;
        }
    }

    /// `Query::aggregate_internal(state, start, end)`: gives the state the rows of the cluster that match. It looks for the
    /// matches of the condition with the lowest cost, and now and then of others, to see if their cost is lower now.
    pub(crate) fn aggregate(&mut self, cluster: &Cluster, state: &mut QueryState) {
        let end = cluster.len();
        if self.is_empty() {
            _ = (0..end).all(|row| state.match_row(cluster, row));
            return;
        }
        let mut start = 0;
        while start < end {
            let best = self.best();
            let Some(next) = self.aggregate_by(best, cluster, start..end, MATCHES_AT_A_TIME, state) else { return };
            start = next;
            let cost = self.active_node(best).base.cost();
            for at in 0..self.order.len() {
                if start >= end {
                    break;
                }
                let time = self.active_node(at).base.time;
                if at == best || time >= cost {
                    continue;
                }
                let probe_end = if time == 0.0 { end } else { end.min(start + BEST_DISTANCE) };
                let Some(next) = self.aggregate_by(at, cluster, start..probe_end, PROBE_MATCHES, state) else { return };
                start = next;
            }
        }
    }

    // --- Other -------------------------------------------------------------------------------------------

    /// `describe_expression(state)`
    pub(crate) fn describe(&self, out: &mut Description) {
        for (ndx, node) in self.nodes.iter().enumerate() {
            if ndx > 0 {
                out.write(b" and ");
            }
            node.condition.describe(&node.base, out); // Throws
        }
    }

    /// `get_link_dependencies(tables)`
    pub(crate) fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        self.nodes.iter().for_each(|node| node.condition.collect_dependencies(tables)); // Throws
    }

    /// The tables that the first condition depends on. C++ forgets the others if these conditions are part of an `OR` or `NOT`.
    fn collect_first_dependencies(&self, tables: &mut Vec<u32>) {
        self.nodes.iter().take(1).for_each(|node| node.condition.collect_dependencies(tables)); // Throws
    }
}
