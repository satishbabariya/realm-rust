//! `DatabaseConfig`: how to open a database. This is an ordinary Rust type.
//!
//! It leaves out what nothing can set through the C API: a buffer with the data of the database, the configurations of the
//! sync client and of the audit, and `clear_on_invalid_file`. A backup is always made before the file format changes.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use std::sync::Arc;

use super::{invalid_encryption_key, DatabaseRef, MODE_AUTOMATIC, NOT_VERSIONED};
use crate::error::Error;
use crate::db::open::needs_file_format_upgrade;
use crate::object_store::object_schema::Name;
use crate::object_store::scheduler::Scheduler;
use crate::object_store::schema::{Schema, SubsetMode};

/// Gets the database as it was before the migration, the database that is being migrated, and its schema.
pub(crate) type MigrationFunction =
    Arc<dyn Fn(&DatabaseRef, &DatabaseRef, &Arc<Schema>) -> Result<(), Error> + Send + Sync>;
/// Gets a database whose file is new.
pub(crate) type InitializationFunction = Arc<dyn Fn(&DatabaseRef) -> Result<(), Error> + Send + Sync>;
/// Gets the size of the file and the size of the data in it. Can throw.
pub(crate) type ShouldCompactFunction = Arc<dyn Fn(usize, usize) -> bool + Send + Sync>;

/// `realm::RealmConfig`
#[derive(Clone)]
pub(crate) struct DatabaseConfig {
    pub(crate) path: Name,
    /// Empty if the file is not encrypted.
    pub(crate) encryption_key: Vec<u8>,
    /// The directory for named pipes, if the file system of the database cannot have them.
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

impl Default for DatabaseConfig {
    fn default() -> Self {
        DatabaseConfig {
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

impl DatabaseConfig {
    /// `needs_file_format_upgrade()`
    pub(crate) fn needs_file_format_upgrade(&self) -> Result<bool, Error> {
        needs_file_format_upgrade(&self.path, self.encryption_key()?)
    }

    /// The key as the storage wants it. An error if it has another length.
    pub(super) fn encryption_key(&self) -> Result<Option<&[u8; 64]>, Error> {
        if self.encryption_key.is_empty() {
            return Ok(None);
        }
        self.encryption_key.as_slice().try_into().map(Some).map_err(|_| invalid_encryption_key())
    }
}
