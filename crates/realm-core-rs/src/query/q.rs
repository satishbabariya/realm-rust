//! `Query`: the conditions of a query in groups, and what it searches (`query.cpp`).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ptr::null_mut;
use std::sync::OnceLock;

use super::inline::wr;
use super::or_node::{orn, or_construct, OR_SIZE};
use super::query_box::SharedOrdering;
use crate::abi::layout as L;
use crate::cxx::operator_new;
use crate::obj_list::ObjList;
use crate::query_engine::{
    expression_node_c1, notn, parent_default_construct, pn, set_table as node_set_table, v_clone, v_delete, HeapGuard, NOT_SIZE,
};
use crate::table::Table;
use crate::table_ref::{const_table_ref_bool, table_ref_arrow};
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
#[derive(Clone, Default)]
struct QueryGroup {
    root_node: NodeSlot,
    pending_not: bool,
    state: State,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum State {
    #[default]
    Default,
    /// The next condition is an alternative.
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

/// `std::unique_ptr<ParentNode>`
pub(crate) struct NodeSlot(pub(crate) *mut u8);

impl NodeSlot {
    pub(crate) fn slot(&mut self) -> *mut *mut u8 {
        &mut self.0
    }

    pub(crate) fn is_null(&self) -> bool {
        self.0.is_null()
    }

    pub(crate) fn take(&mut self) -> NodeSlot {
        core::mem::take(self)
    }

    /// `node->add_child(std::move(child))`
    fn add_child(&self, mut child: NodeSlot) {
        // SAFETY: this has a node, which takes the child.
        unsafe { super::node::parent_node_add_child(self.0, child.slot()) } // Throws
    }
}

impl Default for NodeSlot {
    fn default() -> Self {
        NodeSlot(null_mut())
    }
}

impl Clone for NodeSlot {
    fn clone(&self) -> Self {
        // SAFETY: the slot has null or a node.
        NodeSlot(if self.is_null() { null_mut() } else { unsafe { v_clone(self.0) } }) // Throws
    }
}

impl Drop for NodeSlot {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the slot has a node that it alone owns.
            unsafe { v_delete(self.0) }
        }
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
    unsafe fn of_expression(expression: *mut *mut u8) -> Self {
        type GetBaseTable = unsafe extern "C-unwind" fn(*const u8) -> TableRef;
        let mut query = Self::default();
        // SAFETY: same contract. The slot has this signature.
        unsafe {
            let base_table = crate::abi::array::vtable_fn::<GetBaseTable>(*expression, VS_EXPR_GET_BASE_TABLE)(*expression);
            if const_table_ref_bool(&base_table) {
                query.set_table(base_table); // Throws
            }
            query.add_expression_node(expression); // Throws
        }
        query
    }

    /// # Safety
    /// `init` must construct a `Query` at its argument.
    pub(crate) unsafe fn construct(init: impl FnOnce(*mut u8)) -> Self {
        let mut query = core::mem::MaybeUninit::<Query>::uninit();
        init(query.as_mut_ptr().cast()); // Throws
        // SAFETY: same contract.
        unsafe { query.assume_init() }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        (&raw const *self).cast_mut().cast()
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
        if self.has_table() && self.has_conditions() {
            // SAFETY: there is a condition.
            unsafe { node_set_table(self.root_node(), table) } // Throws
        }
    }

    // --- Conditions ------------------------------------------------------------------------------------

    /// The node of the first condition, or null.
    pub(crate) fn root_node(&self) -> *mut u8 {
        self.groups[0].root_node.0
    }

    /// `has_conditions()`
    pub(crate) fn has_conditions(&self) -> bool {
        self.groups.first().is_some_and(|group| !group.root_node.is_null())
    }

    fn last_group(&mut self) -> &mut QueryGroup {
        self.groups.last_mut().expect("a query has a group")
    }

    /// `add_node(node)`. The slot must have a node.
    pub(crate) fn add_node(&mut self, node: NodeSlot) {
        if self.has_table() {
            // SAFETY: the slot has a node.
            unsafe { node_set_table(node.0, self.table) }; // Throws
        }
        let group = self.last_group();
        match group.state {
            State::Default if group.root_node.is_null() => group.root_node = node,
            State::Default => group.root_node.add_child(node), // Throws
            State::OrCondition => {
                let node = core::mem::ManuallyDrop::new(node).0;
                // SAFETY: the root is an `OrNode`, which takes this node.
                unsafe { (*orn(group.root_node.0)).conditions.push(&node.expose_provenance().to_ne_bytes()) }; // Throws
                group.state = State::OrConditionChildren;
            }
            State::OrConditionChildren => {
                // SAFETY: the root is an `OrNode` that has a condition.
                let last = unsafe { (*orn(group.root_node.0)).conditions.end.cast::<*mut u8>().sub(1).read() };
                let last = core::mem::ManuallyDrop::new(NodeSlot(last));
                last.add_child(node); // Throws
            }
        }
        self.handle_pending_not(); // Throws
    }

    /// `add_expression_node(expression)`
    ///
    /// # Safety
    /// `expression` must have an `Expression`, which this takes.
    pub(crate) unsafe fn add_expression_node(&mut self, expression: *mut *mut u8) {
        // SAFETY: same contract. The constructor does not throw.
        let node = unsafe {
            let node = operator_new(L::ExpressionNode_SIZE);
            expression_node_c1(node, expression);
            NodeSlot(node)
        };
        self.add_node(node); // Throws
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
        let ended = self.groups.pop().expect("there are two groups");
        if !ended.root_node.is_null() {
            self.add_node(ended.root_node); // Throws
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
        let condition = group.root_node.take();
        if !condition.is_null() {
            self.add_node(new_not_node(condition)); // Throws
        }
        self.end_group(); // Throws
    }

    /// `Or()`
    pub(crate) fn or(&mut self) {
        let ndx = self.groups.len() - 1;
        if self.groups[ndx].state != State::OrConditionChildren {
            let mut condition = self.groups[ndx].root_node.take();
            // SAFETY: the memory is for an `OrNode`, which takes the condition.
            let node = unsafe {
                let node = operator_new(OR_SIZE);
                let guard = HeapGuard(node, OR_SIZE);
                or_construct(node, condition.slot()); // Throws
                core::mem::forget(guard);
                NodeSlot(node)
            };
            self.add_node(node); // Throws
        }
        // The group is gone if it was for a `Not()`.
        if let Some(group) = self.groups.get_mut(ndx) {
            group.state = State::OrCondition;
        }
    }

    /// `and_query(std::move(other))`
    pub(crate) fn and_query(&mut self, other: &mut Query) {
        let condition = other.groups[0].root_node.take();
        if condition.is_null() {
            return;
        }
        self.add_node(condition); // Throws
        if let Some(collection) = other.collection.take() {
            self.collection = Some(collection);
            self.is_collection_first = true;
        }
    }
}

/// `NotNode(condition)`
fn new_not_node(condition: NodeSlot) -> NodeSlot {
    // SAFETY: the memory is for a `NotNode`, which takes the condition. Nothing here throws once it has the memory.
    unsafe {
        let node = operator_new(NOT_SIZE);
        parent_default_construct(node);
        (*pn(node)).dt = 50.0;
        (*notn(node)).condition = core::mem::ManuallyDrop::new(condition).0;
        wr(node, 0, crate::query_engine::rtti::not_node_vptr());
        NodeSlot(node)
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

/// `and_query(std::move(other))`
///
/// # Safety
/// Both must be queries, and not the same one.
pub(crate) unsafe fn query_and_query_move(this: *mut u8, other: *mut u8) {
    // SAFETY: same contract.
    unsafe { (*qp(this)).and_query(&mut *qp(other)) } // Throws
}

/// `add_node(std::move(node))`
///
/// # Safety
/// `q` must be a query, and the slot have a node.
pub(crate) unsafe fn add_node(q: *mut u8, node: *mut *mut u8) {
    // SAFETY: same contract. The slot is empty after this.
    unsafe { (*qp(q)).add_node(NodeSlot(node.replace(null_mut()))) } // Throws
}

/// `bool(m_table)`
///
/// # Safety
/// `q` must be a query.
#[inline]
pub(crate) unsafe fn table_valid(q: *const u8) -> bool {
    // SAFETY: same contract.
    unsafe { (*qp(q)).has_table() }
}

/// `m_table->`, which throws if the ref is null or stale.
///
/// # Safety
/// `q` must be a query.
#[inline]
pub(crate) unsafe fn table_arrow(q: *const u8) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { table_ref_arrow(&(*qp(q)).table) } // Throws
}

/// `m_table.unchecked_ptr()`
///
/// # Safety
/// `q` must be a query.
#[inline]
pub(crate) unsafe fn table_ptr(q: *const u8) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { (*qp(q)).table.table }
}

/// # Safety
/// `q` must be a query with a group.
#[inline]
pub(crate) unsafe fn root_node(q: *const u8) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { (*qp(q)).root_node() }
}

/// # Safety
/// `q` must be a query.
#[inline]
pub(crate) unsafe fn has_conditions(q: *const u8) -> bool {
    // SAFETY: same contract.
    unsafe { (*qp(q)).has_conditions() }
}
