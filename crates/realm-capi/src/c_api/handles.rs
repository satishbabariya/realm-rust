//! The handles of realms, queries and results. Those of collections are in `collection.rs`, and those of objects in
//! `object.rs`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::sort_descriptor::DescriptorOrdering;
use std::sync::Arc;
use core::cell::RefCell;
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use super::handle::{AnyHandle, Content, Handle, OwnedHandle};
use crate::object_store::results::Results;
use crate::object_store::shared_database::{DatabaseRef, WeakDatabaseRef};
use crate::object_store::thread_safe_reference::{DatabaseReference, ResultsReference};
use crate::query::q::Query;

/// `realm_t`
pub(crate) type RealmHandle = Handle<DatabaseRef>;

impl Handle<DatabaseRef> {
    pub(super) fn database(&self) -> &DatabaseRef {
        &self.value
    }
}

impl Content for DatabaseRef {
    fn clone_handle(&self) -> OwnedHandle {
        Handle::new(self.clone()).into()
    }

    fn is_frozen(&self) -> bool {
        (**self).is_frozen()
    }

    fn is_same_as(&self, other: AnyHandle) -> bool {
        other.get().is_some_and(|other: &Self| core::ptr::eq(&**self, &**other))
    }

    fn reference(&self) -> OwnedHandle {
        Handle::new(DatabaseReference::new(self)).into()
    }
}

impl Content for DatabaseReference {}

/// `realm_query_t`
pub(crate) type QueryHandle = Handle<QueryContent>;

pub(crate) struct QueryContent {
    /// `realm_query_find_first` changes the ordering in it, and `realm_results_filter` takes its conditions. A query of a
    /// frozen realm is for all threads.
    query: RwLock<Query>,
    pub(super) realm: WeakDatabaseRef,
    pub(super) ordering: Option<Arc<DescriptorOrdering>>,
    /// What `realm_query_get_description()` returned last. It ends with a NUL.
    pub(super) description: RefCell<Vec<u8>>,
}

impl QueryContent {
    pub(super) fn new(query: Query, ordering: Option<Arc<DescriptorOrdering>>, realm: WeakDatabaseRef) -> Self {
        QueryContent { query: RwLock::new(query), realm, ordering, description: RefCell::default() }
    }

    pub(super) fn query(&self) -> RwLockReadGuard<'_, Query> {
        self.query.read().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn query_mut(&self) -> RwLockWriteGuard<'_, Query> {
        self.query.write().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Content for QueryContent {
    fn clone_handle(&self) -> OwnedHandle {
        let copy = QueryContent {
            query: RwLock::new(self.query().clone()), // Throws
            realm: self.realm.clone(),
            ordering: self.ordering.clone(),
            description: self.description.clone(),
        };
        Handle::new(copy).into()
    }
}

/// `realm_results_t`
pub(crate) type ResultsHandle = Handle<Results>;

impl Content for Results {
    fn clone_handle(&self) -> OwnedHandle {
        Handle::new(self.clone()).into() // Throws
    }

    fn is_frozen(&self) -> bool {
        Results::is_frozen(self)
    }

    fn reference(&self) -> OwnedHandle {
        Handle::new(ResultsReference::new(self)).into() // Throws
    }
}

impl Content for ResultsReference {}
