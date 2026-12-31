//! The schema of a database: it is read from the file, changed by the user, and brought up to date when it changes elsewhere.

use super::*;
use crate::cxx::OnDrop;
use crate::object_store::object_schema::{VALIDATE_BASIC, VALIDATE_REJECT_EMBEDDED_ORPHANS};
use crate::object_store::object_store as os;
use crate::object_store::schema::SchemaChange;
use crate::throw::format;
use crate::unique_function::UniqueFunction;

/// `InvalidSchemaVersionException(old_version, new_version, must_exactly_equal)`
fn invalid_schema_version(old_version: u64, new_version: u64, must_exactly_equal: bool) -> Error {
    let fmt = if must_exactly_equal {
        c"Provided schema version %1 does not equal last set version %2."
    } else {
        c"Provided schema version %1 is less than last set version %2."
    };
    let message = format(fmt, &[p_uint(new_version), p_uint(old_version)]);
    Error::new(Class::LogicError, code::InvalidSchemaVersion, message)
}

impl Database {
    /// The changes that make `from` into `target`, for the schema mode of the database.
    fn compare<'a>(&self, from: &'a Schema, target: &'a Schema, include_removals: bool) -> Vec<SchemaChange<'a>> {
        from.compare(target, self.mode() == MODE_ADDITIVE_DISCOVERED, include_removals)
    }

    /// `notify_schema_changed()`
    fn notify_schema_changed(&self) {
        if let Some(context) = self.binding_context() {
            context.schema_did_change(&self.schema()); // Throws
        }
    }

    /// `m_schema.copy_keys_from(other, mode)`. The user can have pointers to names in the schema, which stay valid.
    fn copy_keys_from(&self, other: &Schema, mode: SubsetMode) {
        self.schema.update(|schema| Arc::make_mut(schema).copy_keys_from(other, mode));
    }

    /// `set_schema(reference, schema)`: takes the keys of the tables and columns from `reference`.
    fn set_schema(&self, reference: &Schema, mut new_schema: Schema) {
        self.dynamic_schema.set(false);
        new_schema.copy_keys_from(reference, self.subset_mode());
        self.schema.set(Arc::new(new_schema));
        self.notify_schema_changed(); // Throws
    }

    /// The version of the schema in the file, and the schema.
    fn read_schema(&self) -> (u64, Schema) {
        let transaction = self.transaction(); // Throws
        (os::schema_version(transaction.group()), os::schema_from_group(transaction.group())) // Throws
    }

    /// `read_schema_from_group_if_needed()`, for a database with a transaction.
    pub(super) fn read_schema_from_group_if_needed(&self) -> Result<(), Error> {
        let transaction = self.current_transaction().expect("the database has a transaction");
        let current_version = transaction.version();
        if self.is_immutable() {
            if self.schema().is_empty() {
                let (version, schema) = self.read_schema(); // Throws
                self.schema_version.set(version);
                self.schema.set(Arc::new(schema));
                self.schema_transaction_version.set(current_version);
            }
            return Ok(());
        }
        if self.schema_transaction_version.get() == current_version {
            return Ok(());
        }
        self.schema_transaction_version.set(current_version);
        let (version, new_schema) = self.read_schema(); // Throws
        self.schema_version.set(version);
        if let Some(coordinator) = self.coordinator.get() {
            coordinator.cache_schema(&new_schema, version, current_version);
        }

        let schema = self.schema();
        if !self.dynamic_schema.get() {
            os::verify_valid_external_changes(&self.compare(&schema, &new_schema, false))?;
            drop(schema);
            self.copy_keys_from(&new_schema, self.subset_mode());
        } else if *schema == new_schema {
            // The structure of the schema hasn't changed. Bring the table
            // column indices up to date.
            drop(schema);
            self.copy_keys_from(&new_schema, SubsetMode::STRICT);
        } else {
            // The structure of the schema has changed, so replace our copy.
            self.schema.set(Arc::new(new_schema));
        }
        self.notify_schema_changed(); // Throws
        Ok(())
    }

    /// `reset_file(schema, changes_required)`: deletes the file, and makes a new one. The result is the schema of that.
    fn reset_file(&self) -> Result<Schema, Error> {
        self.transaction.set(None);
        self.coordinator().delete_and_reopen()?;

        let (version, schema) = self.read_schema(); // Throws
        self.schema.set(Arc::new(schema.clone()));
        self.schema_version.set(version);
        self.coordinator().clear_schema_cache(version);
        Ok(schema)
    }

    /// `schema_change_needs_write_transaction(schema, changes, version)`. If this makes a new file, it sets `reset` to the
    /// schema of that, and the changes are those from there.
    fn needs_write_transaction(
        &self,
        changes: &[SchemaChange],
        version: u64,
        reset: &mut Option<Schema>,
    ) -> Result<bool, Error> {
        let current = self.schema_version.get();
        if version == current && changes.is_empty() {
            return Ok(false);
        }
        Ok(match self.mode() {
            MODE_AUTOMATIC => {
                self.verify_schema_version_not_decreasing(version)?;
                true
            }
            mode @ (MODE_IMMUTABLE | MODE_READ_ONLY) => {
                if mode == MODE_IMMUTABLE && version != current {
                    return Err(invalid_schema_version(current, version, true));
                }
                os::verify_compatible_for_immutable_and_readonly(changes)?;
                current == NOT_VERSIONED
            }
            MODE_SOFT_RESET if current == NOT_VERSIONED || (current == version && !os::needs_migration(changes)) => true,
            MODE_SOFT_RESET | MODE_HARD_RESET => {
                *reset = Some(self.reset_file()?);
                true
            }
            MODE_ADDITIVE_DISCOVERED | MODE_ADDITIVE_EXPLICIT => {
                os::verify_valid_additive_changes(changes, version > current)? || version != current
            }
            MODE_MANUAL => {
                self.verify_schema_version_not_decreasing(version)?;
                if version == current {
                    // There are changes, so this always fails
                    os::verify_no_changes_required(changes)?;
                }
                true
            }
            mode => unreachable!("schema mode {mode}"),
        })
    }

    /// `verify_schema_version_not_decreasing(version)`
    fn verify_schema_version_not_decreasing(&self, version: u64) -> Result<(), Error> {
        let current = self.schema_version.get();
        if version < current && current != NOT_VERSIONED {
            return Err(invalid_schema_version(current, version, false));
        }
        Ok(())
    }

    /// `get_full_schema()`: all classes and properties of the file.
    fn get_full_schema(&self) -> Schema {
        if !self.is_immutable() {
            self.do_refresh().or_throw(); // Throws
        }
        // If the user hasn't specified a schema previously then m_schema is
        // always the full schema if it's been read
        let schema = self.schema();
        if self.dynamic_schema.get() && !schema.is_empty() {
            return Schema::clone(&schema);
        }
        // Otherwise we may have a subset of the file's schema, so we need to get
        // the complete thing to calculate what changes to make
        match self.coordinator().cached_schema() {
            Some(cached) if cached.transaction_version == self.transaction().version() => cached.schema,
            _ => self.read_schema().1, // Throws
        }
    }

    /// Exchanges the schema and the version of the database with others.
    fn swap_schema(&self, schema: &mut Schema, version: &mut u64) {
        let new_schema = Arc::new(core::mem::take(schema));
        *schema = Arc::unwrap_or_clone(self.schema.replace(new_schema));
        *version = self.schema_version.replace(*version);
    }

    /// Calls the migration function of the user, with a database that has the version of the file before the migration.
    fn call_migration_function(&self, function: &MigrationFunction) -> Result<(), Error> {
        let config = DatabaseConfig { schema_mode: MODE_READ_ONLY, schema: None, ..self.config.get() };
        let old_database = Database::make_shared(config, None, self.coordinator()); // Throws
        // block autorefresh for the old database
        old_database.auto_refresh.set(false);
        function(&old_database, &self.to_ref(), &self.schema())
    }

    /// `update_schema(schema, version, migration_function, initialization_function, in_transaction)`
    pub(crate) fn update_schema(
        &self,
        mut target: Schema,
        version: u64,
        migration_function: Option<&MigrationFunction>,
        initialization_function: Option<&InitializationFunction>,
        in_transaction: bool,
    ) -> Result<(), Error> {
        let mode = self.mode();
        let mut validation_mode = VALIDATE_BASIC;
        if mode == MODE_ADDITIVE_EXPLICIT {
            validation_mode |= VALIDATE_REJECT_EMBEDDED_ORPHANS;
        }
        os::verify_valid(&target.validate(validation_mode))?;

        let was_in_read_transaction = self.has_transaction();
        let mut actual = self.get_full_schema(); // Throws

        // Frozen Databases never modify the schema on disk and we just need to
        // verify that the requested schema is compatible with what actually
        // exists on disk at that frozen version.
        if self.is_frozen() {
            os::verify_compatible_for_immutable_and_readonly(&self.compare(&actual, &target, true))?;
            self.set_schema(&actual, target); // Throws
            return Ok(());
        }

        // The schema of a new file, if the old one had to be deleted
        let mut reset = None;
        if !self.needs_write_transaction(&self.compare(&actual, &target, false), version, &mut reset)? {
            if !was_in_read_transaction {
                self.transaction.set(None);
            }
            self.set_schema(&actual, target); // Throws
            return Ok(());
        }
        // Either the schema version has changed or we need to do non-migration
        // changes.

        // Cancel the write transaction if we exit this function before
        // committing it (noexcept).
        let _cleanup = OnDrop::new(|| {
            noexcept(|| {
                // When in_transaction is true, caller is responsible to cancel
                // the transaction.
                if !in_transaction && self.is_in_transaction() {
                    self.cancel_transaction();
                }
                if !was_in_read_transaction {
                    self.transaction.set(None);
                }
            })
        });

        if !in_transaction {
            self.transaction().promote_to_write(None)?;

            // Beginning the write transaction may have advanced the version and
            // left us with nothing to do if someone else initialized the schema
            // on disk
            let new_schema = self.new_schema.borrow().clone();
            if let Some(new_schema) = new_schema {
                actual = new_schema;
                reset = None;
                if !self.needs_write_transaction(&self.compare(&actual, &target, false), version, &mut reset)? {
                    self.cancel_transaction(); // Throws
                    self.cache_new_schema(); // Throws
                    self.set_schema(&actual, target); // Throws
                    return Ok(());
                }
            }
            self.cache_new_schema(); // Throws
        }

        // The changes are for the schema that the user asked for, without what the subset mode adds to it
        let asked = target.clone();
        let changes = self.compare(reset.as_ref().unwrap_or(&actual), &asked, false);
        target.copy_keys_from(&actual, self.subset_mode());

        let old_schema_version = self.schema_version.get();
        let additive = matches!(mode, MODE_ADDITIVE_DISCOVERED | MODE_ADDITIVE_EXPLICIT | MODE_READ_ONLY);
        let mut run_migration = |target: &mut Schema| -> Result<(), Error> {
            // migration function needs to see the target schema on the "new" Database
            let mut other_version = version;
            self.swap_schema(target, &mut other_version);
            let _restore = OnDrop::new(|| self.swap_schema(target, &mut other_version));
            if let Some(function) = migration_function {
                self.call_migration_function(function)?;
            }
            Ok(())
        };
        let has_migration = migration_function.is_some() && !additive;
        os::apply_schema_changes(
            &self.transaction(),
            &mut target,
            &changes,
            os::Migration {
                from_version: old_schema_version,
                to_version: version,
                mode,
                handle_backlinks: self.config.with(|config| config.automatically_handle_backlinks_in_migrations),
                function: if has_migration { Some(&mut run_migration) } else { None },
            },
        )?;

        if let Some(function) = initialization_function.filter(|_| old_schema_version == NOT_VERSIONED) {
            // Initialization function needs to see the latest schema
            let mut other_version = os::schema_version(self.transaction().group());
            self.swap_schema(&mut target, &mut other_version);
            let _restore = OnDrop::new(|| self.swap_schema(&mut target, &mut other_version));
            function(&self.to_ref())?;
        }

        self.schema.set(Arc::new(target));
        let (new_version, new_schema) = self.read_schema(); // Throws
        self.new_schema.replace(Some(new_schema));
        self.schema_version.set(new_version);
        self.dynamic_schema.set(false);
        self.coordinator().clear_schema_cache(version);

        if !in_transaction {
            self.coordinator().commit_write(self, true)?;
            self.cache_new_schema(); // Throws
        }

        self.notify_schema_changed(); // Throws
        Ok(())
    }

    /// `rename_property(schema, object_type, old_name, new_name)`
    pub(crate) fn rename_property(
        &self,
        target: &mut Schema,
        class: &[u8],
        old_name: &[u8],
        new_name: &[u8],
    ) -> Result<(), Error> {
        os::rename_property(self.transaction().group(), target, class, old_name, new_name)
    }

    /// As [`rename_property`](Self::rename_property), for the schema that this database has during a migration.
    pub(crate) fn rename_property_in_migration(
        &self,
        class: &[u8],
        old_name: &[u8],
        new_name: &[u8],
    ) -> Result<(), Error> {
        let mut schema = Schema::clone(&self.schema());
        self.rename_property(&mut schema, class, old_name, new_name)?;
        self.schema.set(Arc::new(schema));
        Ok(())
    }

    // --- The changes that others make ---

    /// `add_schema_change_handler()`
    pub(super) fn add_schema_change_handler(&self, transaction: &TransactionRef) {
        if self.is_immutable() {
            return;
        }
        let database = self.to_ref().downgrade();
        transaction.group().set_schema_change_handler(UniqueFunction::new(move || {
            if let Some(database) = database.upgrade() {
                database.on_schema_change() // Throws
            }
        }));
    }

    /// Reads the schema again when the transaction advances to a version with another one.
    fn on_schema_change(&self) {
        let (version, new_schema) = self.read_schema(); // Throws
        self.schema_version.set(version);
        if self.dynamic_schema.get() {
            self.schema.set(Arc::new(new_schema.clone()));
        } else {
            self.copy_keys_from(&new_schema, self.subset_mode());
        }
        self.new_schema.replace(Some(new_schema));
        self.notify_schema_changed(); // Throws
    }

    /// `cache_new_schema()`: tells the coordinator which schema the version of the transaction has.
    pub(super) fn cache_new_schema(&self) {
        if self.is_closed() {
            return;
        }
        let new_version = self.transaction().version(); // Throws
        let new_schema = self.new_schema.take();
        let old_version = self.schema_transaction_version.replace(new_version);
        if let Some(new_schema) = new_schema {
            self.coordinator().cache_schema(&new_schema, self.schema_version.get(), new_version);
        } else {
            self.coordinator().advance_schema_cache(old_version, new_version);
        }
    }

    /// `translate_schema_error()`: an error that says which change of the schema another process has made.
    pub(super) fn translate_schema_error(&self) -> Result<(), Error> {
        // Read the new (incompatible) schema without changing our read transaction
        let new_schema = {
            let transaction = self.coordinator().begin_read(VersionId::LATEST, false); // Throws
            os::schema_from_group(transaction.group()) // Throws
        };
        // Should always fail
        os::verify_valid_external_changes(&self.compare(&self.schema(), &new_schema, true))
    }

    /// `copy_schema_from(source)`, for a database that is frozen at the version of `source`.
    pub(super) fn copy_schema_from(&self, source: &Database) {
        // This has its own copy, so that `source` can change its own in place
        self.schema.set(Arc::new(Schema::clone(&source.schema())));
        self.schema_version.set(source.schema_version.get());
        self.schema_transaction_version.set(self.frozen_version.map_or(u64::MAX, |version| version.version));
        self.dynamic_schema.set(false);
    }
}
