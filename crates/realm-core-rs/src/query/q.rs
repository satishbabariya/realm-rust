//! `Query`: the conditions of a query in groups, and what it searches (`query.cpp`).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use super::nodes::{self, All, Node};
use super::query_box::SharedOrdering;
use crate::abi::layout as L;
use crate::obj_list::ObjList;
use crate::table::Table;
use crate::table_ref::const_table_ref_bool;
use crate::table_view::TableView;
use crate::transaction::import::{import_obj_list, import_table};
use crate::transaction::Transaction;
use crate::types::TableRef;

/// `Query`. A reference to one is a promise that its table and its objects are alive for as long as their refs say so.
pub(crate) struct Query {
    /// There is always at least one, except while this is constructed and after it was moved from.
    groups: Vec<QueryGroup>,
    /// The tables that the conditions depend on, once something asked for them.
    pub(super) table_keys: OnceLock<Vec<u32>>,
    pub(crate) table: TableRef,
    /// The collection or the view that this searches instead of the table.
    collection: Option<Box<dyn ObjList>>,
    table_view: Option<Box<TableView>>,
    /// Which one it searches if it has both.
    is_collection_first: bool,
    pub(crate) ordering: Option<SharedOrdering>,
}
// The expression for a subquery has a query in memory of this size.
const _: () = assert!(size_of::<Query>() <= L::Query_SIZE && align_of::<Query>() == 8);

/// `QueryGroup`
#[derive(Default)]
struct QueryGroup {
    /// They change as the query runs. C++ copies the query before that, except where it runs in one thread at a time.
    conditions: Mutex<All>,
    pending_not: bool,
    state: State,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum State {
    #[default]
    Default,
    /// The next condition is an alternative. The conditions are only an `OR`.
    OrCondition,
    /// The next condition belongs to the last alternative.
    OrConditionChildren,
}

const TABLE_TYPE_ASYMMETRIC: u8 = 2;
/// `Expression::get_base_table()`: between `collect_dependencies` and `description`.
const VS_EXPR_GET_BASE_TABLE: usize = L::Expression_collect_dependencies_VSLOT + 8;
const _: () = assert!(VS_EXPR_GET_BASE_TABLE + 8 == L::Expression_description_VSLOT);

/// The `Query` at this address.
#[inline]
pub(crate) fn qp(q: *const u8) -> *mut Query {
    q.cast_mut().cast()
}

impl QueryGroup {
    /// The conditions. What a run of the query has left in them does not matter for the next one.
    fn lock(&self) -> MutexGuard<'_, All> {
        self.conditions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn conditions(&mut self) -> &mut All {
        self.conditions.get_mut().unwrap_or_else(PoisonError::into_inner)
    }

    fn alternatives(&mut self) -> &mut Vec<All> {
        self.conditions().alternatives().expect("the conditions are an `OR`")
    }
}

impl Clone for QueryGroup {
    fn clone(&self) -> Self {
        let conditions = Mutex::new(self.lock().clone()); // Throws
        QueryGroup { conditions, pending_not: self.pending_not, state: self.state }
    }
}

/// Throws if there can be no query on this table.
fn check_table(table: &TableRef) {
    // SAFETY: the ref is as `Query` says.
    unsafe {
        if Table::from_ref(table).table_type() == TABLE_TYPE_ASYMMETRIC {
            crate::obj::throw_illegal_operation(b"Query on ephemeral objects not allowed");
        }
    }
}

// --- Construction ---------------------------------------------------------------------------------------

/// `Query()`
impl Default for Query {
    fn default() -> Self {
        Self::of_table(TableRef::NULL)
    }
}

/// `Query(const Query&)`. A copy has no collection if it has a view.
impl Clone for Query {
    fn clone(&self) -> Self {
        // Throws
        let table_view = self.table_view.clone();
        let collection = if table_view.is_some() { None } else { self.collection.as_ref().map(|list| list.clone_list()) };
        Query {
            groups: self.groups.clone(),
            table_keys: OnceLock::new(),
            table: self.table,
            collection,
            table_view,
            is_collection_first: false,
            ordering: self.ordering.clone(),
        }
    }
}

impl Query {
    fn new(table: TableRef, collection: Option<Box<dyn ObjList>>, table_view: Option<Box<TableView>>) -> Self {
        let (table_keys, is_collection_first, ordering) = Default::default();
        let query = Query { groups: Vec::new(), table_keys, table, collection, table_view, is_collection_first, ordering };
        query.create() // Throws
    }

    /// `create()`
    fn create(mut self) -> Self {
        if self.has_table() {
            check_table(&self.table); // Throws
        }
        self.group();
        self
    }

    /// `Query(table)`
    pub(crate) fn of_table(table: TableRef) -> Self {
        Self::new(table, None, None) // Throws
    }

    /// `Query(table, view)`
    pub(crate) fn of_view(table: TableRef, view: TableView) -> Self {
        Self::new(table, None, Some(Box::new(view))) // Throws
    }

    /// `Query(table, collection)`
    pub(crate) fn of_list(table: TableRef, list: Box<dyn ObjList>) -> Self {
        Self::new(table, Some(list), None) // Throws
    }

    /// `Query(source, transaction, policy)`: the same query in another transaction.
    pub(crate) fn import(source: &Query, transaction: &Transaction, policy: i32) -> Self {
        let table_view = source.table_view.as_ref().map(|view| Box::new(TableView::import(view, transaction, policy))); // Throws
        // SAFETY: the objects are as this type says.
        let collection = unsafe { import_obj_list(transaction.group(), source.collection.as_deref()) }; // Throws
        let mut query = Query {
            groups: source.groups.clone(), // Throws
            table_keys: OnceLock::new(),
            table: TableRef::NULL,
            is_collection_first: collection.is_some(),
            collection,
            table_view,
            ordering: None,
        };
        if source.has_table() {
            query.set_table(import_table(transaction.group(), source.table())); // Throws
        }
        query
    }

    /// `Query(std::unique_ptr<Expression>)`
    ///
    /// # Safety
    /// `expression` must have an `Expression`, which this takes.
    pub(crate) unsafe fn of_expression(expression: *mut *mut u8) -> Self {
        type GetBaseTable = unsafe extern "C-unwind" fn(*const u8) -> TableRef;
        let mut query = Self::default();
        // SAFETY: same contract. The slot has this signature.
        unsafe {
            let base_table = crate::abi::array::vtable_fn::<GetBaseTable>(*expression, VS_EXPR_GET_BASE_TABLE)(*expression);
            if const_table_ref_bool(&base_table) {
                query.set_table(base_table); // Throws
            }
            query.add_node(nodes::expression(expression.replace(core::ptr::null_mut()))); // Throws
        }
        query
    }

    // --- What it searches ------------------------------------------------------------------------------

    /// Whether the table ref is not null or stale.
    pub(crate) fn has_table(&self) -> bool {
        // SAFETY: the ref is as this type says.
        unsafe { const_table_ref_bool(&self.table) }
    }

    /// `*m_table`. Throws if the ref is null or stale.
    pub(crate) fn table(&self) -> &Table {
        // SAFETY: the group keeps the accessor for as long as this can be used.
        unsafe { Table::from_ref(&self.table) } // Throws
    }

    /// `m_view`: the list that the query searches, if it is not the whole table.
    pub(crate) fn list(&self) -> Option<&dyn ObjList> {
        let collection = self.collection.as_deref();
        match &self.table_view {
            Some(view) if !(self.is_collection_first && collection.is_some()) => Some(&**view),
            _ => collection,
        }
    }

    /// `set_table(table)`
    pub(crate) fn set_table(&mut self, table: TableRef) {
        if table == self.table {
            return;
        }
        check_table(&table); // Throws
        self.table = table;
        if self.has_table() {
            if let Some(group) = self.groups.first_mut() {
                group.conditions().set_table(table); // Throws
            }
        }
    }

    // --- Conditions ------------------------------------------------------------------------------------

    /// The conditions, for a run of the query.
    pub(super) fn conditions(&self) -> MutexGuard<'_, All> {
        self.groups[0].lock()
    }

    /// `has_conditions()`
    pub(crate) fn has_conditions(&self) -> bool {
        self.groups.first().is_some_and(|group| !group.lock().is_empty())
    }

    fn last_group(&mut self) -> &mut QueryGroup {
        self.groups.last_mut().expect("a query has a group")
    }

    /// `add_node(node)`
    pub(crate) fn add_node(&mut self, node: Node) {
        self.add_all(node.into()); // Throws
    }

    /// Adds conditions that must all be true.
    fn add_all(&mut self, mut conditions: All) {
        if self.has_table() {
            conditions.set_table(self.table); // Throws
        }
        let group = self.last_group();
        match group.state {
            State::Default => group.conditions().and(conditions),
            State::OrCondition => {
                group.alternatives().push(conditions);
                group.state = State::OrConditionChildren;
            }
            State::OrConditionChildren => {
                group.alternatives().last_mut().expect("the `OR` has an alternative").and(conditions);
            }
        }
        self.handle_pending_not(); // Throws
    }

    /// `group()`
    pub(crate) fn group(&mut self) {
        self.groups.push(QueryGroup::default());
    }

    /// `end_group()`. C++ remembers an error if there is no group to end, but nothing shows it.
    pub(crate) fn end_group(&mut self) {
        if self.groups.len() < 2 {
            return;
        }
        let mut ended = self.groups.pop().expect("there are two groups");
        let conditions = core::mem::take(ended.conditions());
        if !conditions.is_empty() {
            self.add_all(conditions); // Throws
        }
        self.handle_pending_not(); // Throws
    }

    /// `Not()`
    pub(crate) fn not(&mut self) {
        self.group();
        self.last_group().pending_not = true;
    }

    /// `handle_pending_not()`
    fn handle_pending_not(&mut self) {
        if self.groups.len() < 2 || !self.last_group().pending_not {
            return;
        }
        let group = self.last_group();
        group.pending_not = false;
        let conditions = core::mem::take(group.conditions());
        if !conditions.is_empty() {
            self.add_node(nodes::not(conditions)); // Throws
        }
        self.end_group(); // Throws
    }

    /// `Or()`
    pub(crate) fn or(&mut self) {
        let ndx = self.groups.len() - 1;
        match self.groups[ndx].state {
            State::Default => {
                let conditions = core::mem::take(self.groups[ndx].conditions());
                let alternatives = if conditions.is_empty() { Vec::new() } else { vec![conditions] };
                self.add_node(nodes::or(alternatives)); // Throws
            }
            // The last alternative has no conditions. C++ uses a null pointer then.
            State::OrCondition => self.groups[ndx].alternatives().push(All::default()),
            State::OrConditionChildren => {}
        }
        // The group is gone if it was for a `Not()`.
        if let Some(group) = self.groups.get_mut(ndx) {
            group.state = State::OrCondition;
        }
    }

    /// `and_query(std::move(other))`
    pub(crate) fn and_query(&mut self, other: &mut Query) {
        let conditions = core::mem::take(other.groups[0].conditions());
        if conditions.is_empty() {
            return;
        }
        self.add_all(conditions); // Throws
        if let Some(collection) = other.collection.take() {
            self.collection = Some(collection);
            self.is_collection_first = true;
        }
    }
}

// --- For code that has a query in C++ memory ------------------------------------------------------------

/// `~Query()`
///
/// # Safety
/// `q` must be a query, which is not used again.
pub(crate) unsafe fn query_d1(q: *mut u8) {
    // SAFETY: same contract.
    unsafe { core::ptr::drop_in_place(qp(q)) }
}

/// `Query(const Query&)`
///
/// # Safety
/// `q` must be writable for a query, and `source` a query.
pub(crate) unsafe fn query_copy_c1(q: *mut u8, source: *const u8) {
    // SAFETY: same contract.
    unsafe { qp(q).write((*qp(source)).clone()) } // Throws
}

/// `Query(std::unique_ptr<Expression>)`
///
/// # Safety
/// `q` must be writable for a query. `expression` must have an `Expression`, which this takes.
pub(crate) unsafe fn query_c1_expr(q: *mut u8, expression: *mut *mut u8) {
    // SAFETY: same contract.
    unsafe { qp(q).write(Query::of_expression(expression)) } // Throws
}
