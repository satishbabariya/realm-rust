//! Ports of `upstream/src/realm/object-store/`.

pub mod class;
pub mod collection_change_builder;
pub mod collection_notifications;
pub mod external_commit_helper;
pub(crate) mod hashtable;
pub mod object;
pub mod object_changeset;
pub mod scheduler;
pub mod object_schema;
pub mod schema;
pub mod uuid;
pub mod index_set;
pub mod object_notifier;
pub mod list_notifier;
pub mod collection;
pub mod list;
pub mod dictionary;
pub mod results;
pub mod results_notifier;
pub mod set;
pub mod collection_notifier;
pub mod deep_change_checker;
#[allow(clippy::module_inception)]
pub mod object_store;
pub mod sectioned_results;
pub mod weak_realm_notifier;
pub mod transact_log_handler;
pub mod shared_realm;
pub mod thread_safe_reference;
