//! The handles of realms, queries and results. Those of collections are in `collection.rs`, and those of objects in
//! `object.rs`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::RefCell;

use super::handle::{AnyHandle, Content, Handle, OwnedHandle};
use crate::object_store::results::ResultsBox;
use crate::object_store::shared_realm::{RealmRef, WeakRealmRef};
use crate::object_store::thread_safe_reference::{RealmReference, ResultsReference};
use crate::query::query_box::{QueryBox, SharedOrdering};

/// `realm_t`
pub(crate) type RealmHandle = Handle<RealmRef>;

impl Handle<RealmRef> {
    pub(super) fn realm(&self) -> &RealmRef {
        &self.value
    }
}

impl Content for RealmRef {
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
        Handle::new(RealmReference::new(self)).into()
    }
}

impl Content for RealmReference {}

/// `realm_query_t`
pub(crate) type QueryHandle = Handle<QueryContent>;

#[derive(Clone)]
pub(crate) struct QueryContent {
    pub(super) query: QueryBox,
    pub(super) realm: WeakRealmRef,
    pub(super) ordering: Option<SharedOrdering>,
    /// What `realm_query_get_description()` returned last. It ends with a NUL.
    pub(super) description: RefCell<Vec<u8>>,
}

impl Content for QueryContent {
    fn clone_handle(&self) -> OwnedHandle {
        Handle::new(self.clone()).into() // Throws
    }
}

/// `realm_results_t`
pub(crate) type ResultsHandle = Handle<ResultsBox>;

impl Content for ResultsBox {
    fn clone_handle(&self) -> OwnedHandle {
        Handle::new(self.clone()).into() // Throws
    }

    fn is_frozen(&self) -> bool {
        ResultsBox::is_frozen(self)
    }

    fn reference(&self) -> OwnedHandle {
        Handle::new(ResultsReference::new(self)).into() // Throws
    }
}

impl Content for ResultsReference {}
