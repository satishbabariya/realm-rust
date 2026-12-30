//! `RealmConfig`: how to open a realm. This is an ordinary Rust type.
//!
//! It leaves out what nothing can set through the C API: a buffer with the data of the realm, the configurations of the
//! sync client and of the audit, and `clear_on_invalid_file`. A backup is always made before the file format changes.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use std::sync::Arc;

use super::{throw_invalid_encryption_key, RealmRef, MODE_AUTOMATIC, NOT_VERSIONED};
use crate::cxx::with_string;
use crate::db::open::db_needs_file_format_upgrade;
use crate::object_store::object_schema::Name;
use crate::object_store::scheduler::Scheduler;
use crate::object_store::schema::{Schema, SubsetMode};

/// Gets the realm as it was before the migration, the realm that is being migrated, and its schema. Can throw.
pub(crate) type MigrationFunction = Arc<dyn Fn(&RealmRef, &RealmRef, &Arc<Schema>) + Send + Sync>;
/// Gets a realm whose file is new. Can throw.
pub(crate) type InitializationFunction = Arc<dyn Fn(&RealmRef) + Send + Sync>;
/// Gets the size of the file and the size of the data in it. Can throw.
pub(crate) type ShouldCompactFunction = Arc<dyn Fn(usize, usize) -> bool + Send + Sync>;

/// `realm::RealmConfig`
#[derive(Clone)]
pub(crate) struct RealmConfig {
    pub(crate) path: Name,
    /// Empty if the file is not encrypted.
    pub(crate) encryption_key: Vec<u8>,
    /// The directory for named pipes, if the file system of the realm cannot have them.
    pub(crate) fifo_files_fallback_path: Name,
    pub(crate) in_memory: bool,
    /// A `SchemaMode`.
    pub(crate) schema_mode: u8,
    pub(crate) schema_subset_mode: SubsetMode,
    pub(crate) schema: Option<Schema>,
    pub(crate) schema_version: u64,
    pub(crate) migration_function: Option<MigrationFunction>,
    pub(crate) initialization_function: Option<InitializationFunction>,
    pub(crate) should_compact_on_launch_function: Option<ShouldCompactFunction>,
    pub(crate) cache: bool,
    pub(crate) disable_format_upgrade: bool,
    /// `None` for the default one.
    pub(crate) scheduler: Option<Arc<dyn Scheduler>>,
    pub(crate) force_sync_history: bool,
    pub(crate) max_number_of_active_versions: u64,
    pub(crate) automatically_handle_backlinks_in_migrations: bool,
    pub(crate) automatic_change_notifications: bool,
}

impl Default for RealmConfig {
    fn default() -> Self {
        RealmConfig {
            path: Name::default(),
            encryption_key: Vec::new(),
            fifo_files_fallback_path: Name::default(),
            in_memory: false,
            schema_mode: MODE_AUTOMATIC,
            schema_subset_mode: SubsetMode(0),
            schema: None,
            schema_version: NOT_VERSIONED,
            migration_function: None,
            initialization_function: None,
            should_compact_on_launch_function: None,
            cache: false,
            disable_format_upgrade: false,
            scheduler: None,
            force_sync_history: false,
            max_number_of_active_versions: u64::MAX,
            automatically_handle_backlinks_in_migrations: false,
            automatic_change_notifications: true,
        }
    }
}

impl RealmConfig {
    /// `needs_file_format_upgrade()`
    pub(crate) fn needs_file_format_upgrade(&self) -> bool {
        let key = &self.encryption_key;
        // SAFETY: the key has this length.
        with_string(&self.path, |path| unsafe { db_needs_file_format_upgrade(path, key.as_ptr(), key.len()) }) // Throws
    }

    /// The key as the storage wants it. Throws if it has another length.
    pub(super) fn encryption_key(&self) -> Option<&[u8; 64]> {
        if self.encryption_key.is_empty() {
            return None;
        }
        Some(self.encryption_key.as_slice().try_into().unwrap_or_else(|_| throw_invalid_encryption_key())) // Throws
    }
}
