//! The callbacks that tell the user about changes of a realm: `BindingContext`, with the registries of the
//! `CBindingContext` of the C API. The other functions of a `BindingContext` do nothing there, so they are not here.

#![forbid(unsafe_code)]

use std::rc::Rc;
use std::sync::Arc;

use super::schema::Schema;
use crate::callback_registry::{Notify, Registry};

/// The callbacks of a realm. The fields are in the order in which C++ drops them.
#[derive(Default)]
pub(crate) struct BindingContext {
    pub(crate) schema_changed: Registry<Rc<dyn Fn(&Arc<Schema>)>>,
    /// Callbacks for the first time that the realm has this version or a later one.
    pub(crate) refreshed: Registry<(u64, Notify)>,
    pub(crate) realm_changed: Registry<Notify>,
}

impl BindingContext {
    /// `did_change(...)`, for a realm that reads this version, if it reads any.
    pub(crate) fn did_change(&self, version: Option<u64>) {
        if let Some(version) = version {
            self.refreshed.run_until(version); // Throws
        }
        self.realm_changed.for_each(|_, callback| callback()); // Throws
    }

    /// `schema_did_change(schema)`
    pub(crate) fn schema_did_change(&self, schema: &Arc<Schema>) {
        self.schema_changed.for_each(|_, callback| callback(schema)); // Throws
    }
}
