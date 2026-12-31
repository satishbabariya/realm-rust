//! Port of `object-store/object_store.cpp`: the schema that is in a file, and how it becomes the one that the user asks
//! for.
//!
//! The changes are made in the order of the C++, because the order in which tables and columns are made is part of the
//! file.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use std::time::Instant;

use super::object_schema::{
    object_type_name, Errors, ObjectSchema, Property, PropertyType, EMBEDDED, NULL_COL_KEY, TOP_LEVEL,
};
use super::schema::{ChangeKind, IndexType, Schema, SchemaChange};
use std::sync::Arc;
use crate::db::{p_bytes, p_int, p_uint, LEVEL_DEBUG};
use crate::error::{Error, OrThrow};
use crate::error_codes::code;
use crate::group::Group;
use crate::logger::Logger;
use crate::table::columns::{add_column as table_add_column, add_link_column, get_opposite_table_key, remove_column, rename_column};
use crate::table::index::{add_search_index, remove_search_index, search_index_type};
use crate::table::misc::set_table_type;
use crate::table::nullability::set_nullability;
use crate::table::objects::{create_object, set_primary_key_column};
use crate::table::Table;
use crate::table_ref::TableRef;
use crate::throw::{format, Class};
use crate::transaction::Transaction;
use crate::types::Mixed;

/// `NotVersioned`
pub(super) const NOT_VERSIONED: u64 = u64::MAX;

const METADATA_TABLE: &[u8] = b"metadata";
const VERSION_COLUMN: &[u8] = b"version";
const CLASS_PREFIX: &[u8] = b"class_";
const DEVELOPMENT_MODE_MESSAGE: &[u8] =
    text!("\nIf your app is running in development mode, you can delete the database and restart the app to update your schema.").as_bytes();

/// The type of a key in a dictionary: `type_String`.
const KEY_TYPE: i32 = 2;

/// `SchemaMode`
const MODE_READ_ONLY: u8 = 2;
pub(super) const MODE_ADDITIVE_DISCOVERED: u8 = 5;
const MODE_ADDITIVE_EXPLICIT: u8 = 6;
const MODE_MANUAL: u8 = 7;

/// `schema_mode_to_string(mode)`
const MODE_NAMES: [&[u8]; 8] = [
    b"Automatic",
    b"Immutable",
    b"ReadOnly",
    b"SoftResetFile",
    b"HardResetFile",
    b"AdditiveDiscovered",
    b"AdditiveExplicit",
    b"Manual",
];

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

/// `object_type_for_table_name(name)`: the name of the class that a table is for, or nothing.
pub(crate) fn class_of_table_name(name: &[u8]) -> &[u8] {
    name.strip_prefix(CLASS_PREFIX).unwrap_or_default()
}

/// The name of the class that a table is for. It is empty if the table is not for a class.
pub(crate) fn class_name(group: &Group, table: u32) -> Vec<u8> {
    class_of_table_name(group.table_name(table)).into() // Throws
}

fn column_name(table: &Table, column: i64) -> Vec<u8> {
    table.column_name(column).into()
}

/// `table_name_for_object_type(object_type)`
fn table_name(class: &[u8]) -> Vec<u8> {
    [CLASS_PREFIX, class].concat()
}

/// `table_for_object_type(group, object_type)`
pub(crate) fn find_table<'a>(group: &'a Group, class: &[u8]) -> Option<&'a Table> {
    group.find_table(&table_name(class))
}

/// `*table_for_object_type(group, object_type)`. Throws `InvalidTableRef` if the class has no table.
fn table_of<'a>(group: &'a Group, class: &[u8]) -> &'a Table {
    find_table(group, class).unwrap_or_else(|| TableRef::NULL.table())
}

fn column_of(table: &Table, property: &Property) -> i64 {
    table.column_key(&property.name)
}

// ---------------------------------------------------------------------------
// The version of the schema
// ---------------------------------------------------------------------------

/// `create_metadata_tables(group)`
fn create_metadata_table(group: &Group) -> Result<(), Error> {
    let table = group.get_or_add_table(METADATA_TABLE, TOP_LEVEL)?; // Throws
    if table.public_column_count() == 0 {
        table_add_column(table, PropertyType::INT.core_type(), VERSION_COLUMN, false, None, KEY_TYPE)?; // Throws
        create_object(table, -1, &[])?; // Throws
        write_version(table, NOT_VERSIONED);
    }
    Ok(())
}

fn write_version(metadata: &Table, version: u64) {
    let object = metadata.clusters.get_at(0); // Throws
    object.set_value(metadata.column_key(VERSION_COLUMN), Mixed::from_int(version as i64), false).or_throw(); // Throws
}

/// `set_schema_version(group, version)`
fn set_schema_version(group: &Group, version: u64) -> Result<(), Error> {
    create_metadata_table(group)?; // Throws
    write_version(group.find_table(METADATA_TABLE).expect("it was made above"), version); // Throws
    Ok(())
}

/// `get_schema_version(group)`
pub(crate) fn schema_version(group: &Group) -> u64 {
    match group.find_table(METADATA_TABLE) {
        Some(table) if table.public_column_count() != 0 => {
            table.clusters.get_at(0).value(table.column_key(VERSION_COLUMN)).int_val() as u64 // Throws
        }
        _ => NOT_VERSIONED,
    }
}

// ---------------------------------------------------------------------------
// The schema of a group
// ---------------------------------------------------------------------------

/// `ObjectSchema(group, object_type, table_key)`
fn class_from_table(group: &Group, name: &[u8], table: &Table) -> ObjectSchema {
    let property = |column| {
        let property_type = PropertyType::of_column(column);
        let index_type = search_index_type(table, column);
        let mut object_type = Vec::new();
        if property_type.is(PropertyType::OBJECT) {
            object_type = class_name(group, get_opposite_table_key(table, column)); // Throws
        }
        Property {
            name: column_name(table, column).as_slice().into(),
            property_type,
            object_type: object_type.as_slice().into(),
            is_indexed: index_type == IndexType::General as i32,
            is_fulltext_indexed: index_type == IndexType::Fulltext as i32,
            column_key: column,
            ..Property::default()
        }
    };
    let mut class = ObjectSchema {
        name: name.into(),
        persisted_properties: table.public_columns().map(property).collect(), // Throws
        table_key: table.key(),
        table_type: table.table_type(),
        ..ObjectSchema::default()
    };
    let primary_key = table.primary_key_col();
    if primary_key != NULL_COL_KEY {
        class.set_primary_key(&column_name(table, primary_key));
    }
    class
}

/// `schema_from_group(group)`
pub(crate) fn schema_from_group(group: &Group) -> Schema {
    let classes = group.iter_table_keys().filter_map(|key| {
        let name = class_name(group, key); // Throws
        (!name.is_empty()).then(|| class_from_table(group, &name, group.attached_table(key))) // Throws
    });
    classes.collect::<Vec<_>>().into()
}

/// `set_schema_keys(group, schema)`
fn set_schema_keys(group: &Group, schema: &mut Schema) {
    for class in schema.classes_mut() {
        let Some(table) = find_table(group, &class.name) else { continue };
        class.table_key = table.key();
        for property in &mut class.persisted_properties {
            property.column_key = column_of(table, property);
        }
    }
}

// ---------------------------------------------------------------------------
// Checks of the changes
// ---------------------------------------------------------------------------

/// `SchemaDifferenceExplainer`: adds a message about `change`, if there is one.
fn explain(change: &SchemaChange, errors: &mut Errors) {
    let class = &*change.class.name;
    match change.kind {
        ChangeKind::AddTable => errors.add("Class '%1' has been added.", &[class]),
        ChangeKind::RemoveTable | ChangeKind::AddInitialProperties => {}
        ChangeKind::ChangeTableType { old, new } => errors
            .add("Class '%1' has been changed from %2 to %3.", &[class, &object_type_name(old), &object_type_name(new)]),
        ChangeKind::AddProperty(property) => errors.add("Property '%1.%2' has been added.", &[class, &property.name]),
        ChangeKind::RemoveProperty(property) => errors.add("Property '%1.%2' has been removed.", &[class, &property.name]),
        ChangeKind::ChangePropertyType { old, new } => errors.add(
            "Property '%1.%2' has been changed from '%3' to '%4'.",
            &[class, &new.name, &old.type_string(), &new.type_string()],
        ),
        ChangeKind::MakePropertyNullable(property) => {
            errors.add("Property '%1.%2' has been made optional.", &[class, &property.name]);
        }
        ChangeKind::MakePropertyRequired(property) => {
            errors.add("Property '%1.%2' has been made required.", &[class, &property.name]);
        }
        ChangeKind::ChangePrimaryKey(Some(property)) if !change.class.primary_key.is_empty() => errors.add(
            "Primary Key for class '%1' has changed from '%2' to '%3'.",
            &[class, &change.class.primary_key, &property.name],
        ),
        ChangeKind::ChangePrimaryKey(Some(_)) => errors.add("Primary Key for class '%1' has been added.", &[class]),
        ChangeKind::ChangePrimaryKey(None) => errors.add("Primary Key for class '%1' has been removed.", &[class]),
        ChangeKind::AddIndex(property, _) => errors.add("Property '%1.%2' has been made indexed.", &[class, &property.name]),
        ChangeKind::RemoveIndex(property) => {
            errors.add("Property '%1.%2' has been made unindexed.", &[class, &property.name]);
        }
    }
}

/// An error with the messages, if there are any.
fn check_errors(errors: &Errors, code: i32, header: &str, footer: &[u8]) -> Result<(), Error> {
    if errors.0.is_empty() {
        return Ok(());
    }
    let mut message: Vec<u8> = header.into();
    for error in &errors.0 {
        message.extend_from_slice(b"\n- ");
        message.extend_from_slice(error);
    }
    message.extend_from_slice(footer);
    Err(Error::new(Class::LogicError, code, message))
}

/// `SchemaValidationException(errors)`, if there are any.
pub(crate) fn verify_valid(errors: &Errors) -> Result<(), Error> {
    check_errors(errors, code::SchemaValidationFailed, "Schema validation failed due to the following errors:", b"")
}

/// `SchemaMismatchException(errors)`, if there are any.
fn verify_no_mismatch(errors: &Errors) -> Result<(), Error> {
    check_errors(errors, code::SchemaMismatch, "Migration is required due to the following errors:", b"")
}

/// `needs_migration(changes)`
pub(super) fn needs_migration(changes: &[SchemaChange]) -> bool {
    changes.iter().any(|change| match change.kind {
        ChangeKind::AddTable
        | ChangeKind::RemoveTable
        | ChangeKind::AddInitialProperties
        | ChangeKind::AddIndex(..)
        | ChangeKind::RemoveIndex(_) => false,
        ChangeKind::AddProperty(_)
        | ChangeKind::ChangeTableType { .. }
        | ChangeKind::ChangePrimaryKey(_)
        | ChangeKind::ChangePropertyType { .. }
        | ChangeKind::MakePropertyNullable(_)
        | ChangeKind::MakePropertyRequired(_)
        | ChangeKind::RemoveProperty(_) => true,
    })
}

/// `verify_no_changes_required(changes)`
pub(super) fn verify_no_changes_required(changes: &[SchemaChange]) -> Result<(), Error> {
    let mut errors = Errors::default();
    changes.iter().for_each(|change| explain(change, &mut errors));
    verify_no_mismatch(&errors)
}

/// `verify_valid_additive_changes(changes, update_indexes)`: whether the file has to be changed.
pub(super) fn verify_valid_additive_changes(changes: &[SchemaChange], update_indexes: bool) -> Result<bool, Error> {
    let mut errors = Errors::default();
    let (mut index_changes, mut other_changes) = (false, false);
    for change in changes {
        match change.kind {
            ChangeKind::AddTable | ChangeKind::AddInitialProperties | ChangeKind::AddProperty(_) => other_changes = true,
            ChangeKind::RemoveProperty(_) => {}
            ChangeKind::AddIndex(..) | ChangeKind::RemoveIndex(_) => index_changes = true,
            _ => explain(change, &mut errors),
        }
    }
    let header = "The following changes cannot be made in additive-only schema mode:";
    check_errors(&errors, code::InvalidSchemaChange, header, DEVELOPMENT_MODE_MESSAGE)?;
    Ok(other_changes || (index_changes && update_indexes))
}

/// `verify_valid_external_changes(changes)`
pub(super) fn verify_valid_external_changes(changes: &[SchemaChange]) -> Result<(), Error> {
    let mut errors = Errors::default();
    for change in changes {
        match change.kind {
            ChangeKind::AddTable
            | ChangeKind::AddInitialProperties
            | ChangeKind::AddProperty(_)
            | ChangeKind::AddIndex(..)
            | ChangeKind::RemoveIndex(_) => {}
            ChangeKind::RemoveTable => errors.add("Class '%1' has been removed.", &[&change.class.name]),
            _ => explain(change, &mut errors),
        }
    }
    let header = "Unsupported schema changes were made by another client or process:";
    check_errors(&errors, code::InvalidSchemaChange, header, DEVELOPMENT_MODE_MESSAGE)
}

/// `verify_compatible_for_immutable_and_readonly(changes)`
pub(super) fn verify_compatible_for_immutable_and_readonly(changes: &[SchemaChange]) -> Result<(), Error> {
    let mut errors = Errors::default();
    for change in changes {
        match change.kind {
            ChangeKind::AddTable
            | ChangeKind::AddInitialProperties
            | ChangeKind::ChangeTableType { .. }
            | ChangeKind::RemoveProperty(_)
            | ChangeKind::AddIndex(..)
            | ChangeKind::RemoveIndex(_) => {}
            _ => explain(change, &mut errors),
        }
    }
    check_errors(
        &errors,
        code::InvalidSchemaChange,
        "The following changes cannot be made in read-only schema mode:",
        b"",
    )
}

// ---------------------------------------------------------------------------
// Making the changes
// ---------------------------------------------------------------------------

/// `add_column(group, table, property)`
fn add_column(group: &Group, table: &Table, property: &Property) -> Result<(), Error> {
    if property.is_primary && column_of(table, property) != NULL_COL_KEY {
        return Ok(());
    }
    let (ty, name) = (property.property_type, &property.name);
    if ty.is(PropertyType::OBJECT) {
        let target = table_of(group, &property.object_type);
        add_link_column(table, target, name, ty.core_collection_type(), KEY_TYPE)?; // Throws
        return Ok(());
    }
    let column = table_add_column(table, ty.core_type(), name, ty.is_nullable(), ty.core_collection_type(), KEY_TYPE)?; // Throws
    if property.requires_index() {
        add_search_index(table, column, IndexType::General as i32)?; // Throws
    } else if property.is_fulltext_indexed {
        add_search_index(table, column, IndexType::Fulltext as i32)?; // Throws
    }
    Ok(())
}

/// `create_table(group, object_schema)`: without the columns, except for that of the primary key.
fn create_table(group: &Group, class: &ObjectSchema) -> Result<(), Error> {
    let name = table_name(&class.name);
    let name = &name;
    if group.find_table(name).is_some() {
        return Ok(());
    }
    if let Some(key) = class.primary_key_property() {
        let table_type = if class.table_type == EMBEDDED { TOP_LEVEL } else { class.table_type };
        let ty = key.property_type;
        group.add_table_with_primary_key(name, ty.core_type(), &key.name, ty.is_nullable(), table_type)?;
    } else if class.table_type == EMBEDDED {
        group.add_table(name, EMBEDDED)?; // Throws
    } else {
        group.get_or_add_table(name, class.table_type)?; // Throws
    }
    Ok(())
}

/// `add_initial_columns(group, object_schema)`
fn add_initial_columns(group: &Group, class: &ObjectSchema) -> Result<(), Error> {
    let table = table_of(group, &class.name);
    class.persisted_properties.iter().try_for_each(|property| add_column(group, table, property))
    // Throws
}

/// `make_property_required(group, table, property)`: the values are lost.
fn make_property_required(group: &Group, table: &Table, property: &Property) -> Result<(), Error> {
    let mut property = property.clone();
    property.property_type.0 &= !PropertyType::NULLABLE;
    remove_column(table, property.column_key); // Throws
    add_column(group, table, &property) // Throws
}

/// `set_primary_key(table, property)`
fn set_primary_key(table: &Table, property: Option<&Property>) -> Result<(), Error> {
    set_primary_key_column(table, property.map_or(NULL_COL_KEY, |property| column_of(table, property)))
}

/// `create_initial_tables(group, changes)`
fn create_initial_tables(group: &Group, changes: &[SchemaChange]) -> Result<(), Error> {
    for change in changes {
        let class = change.class;
        match change.kind {
            ChangeKind::ChangeTableType { new, .. } => set_table_type(table_of(group, &class.name), new, false)?, // Throws
            ChangeKind::RemoveProperty(property) => remove_column(table_of(group, &class.name), property.column_key), // Throws
            ChangeKind::ChangePrimaryKey(property) => set_primary_key(table_of(group, &class.name), property)?,
            _ => apply_before_migration(group, change)?,
        }
    }
    Ok(())
}

/// `apply_pre_migration_changes`, for one change.
fn apply_before_migration(group: &Group, change: &SchemaChange) -> Result<(), Error> {
    let class = change.class;
    let table = || table_of(group, &class.name);
    match change.kind {
        ChangeKind::AddTable => create_table(group, class)?,
        ChangeKind::AddInitialProperties => add_initial_columns(group, class)?,
        ChangeKind::AddProperty(property) => add_column(group, table(), property)?,
        ChangeKind::MakePropertyNullable(property) => {
            set_nullability(table(), property.column_key, true, false);
        }
        ChangeKind::MakePropertyRequired(property) => make_property_required(group, table(), property)?,
        // The new one is set after the migration.
        ChangeKind::ChangePrimaryKey(_) => set_primary_key_column(table(), NULL_COL_KEY)?,
        ChangeKind::AddIndex(property, ty) => add_search_index(table(), column_of(table(), property), ty as i32)?,
        ChangeKind::RemoveIndex(property) => remove_search_index(table(), column_of(table(), property)),
        ChangeKind::ChangePropertyType { old, new } => {
            remove_column(table(), old.column_key);
            add_column(group, table(), new)?;
        }
        ChangeKind::RemoveTable | ChangeKind::ChangeTableType { .. } | ChangeKind::RemoveProperty(_) => {}
    }
    Ok(())
}

/// `apply_additive_changes(group, changes, true)`
fn apply_additive_changes(group: &Group, changes: &[SchemaChange]) -> Result<(), Error> {
    for change in changes {
        let table = || table_of(group, &change.class.name);
        match change.kind {
            ChangeKind::AddTable => create_table(group, change.class)?,
            ChangeKind::AddInitialProperties => add_initial_columns(group, change.class)?,
            ChangeKind::AddProperty(property) => add_column(group, table(), property)?,
            ChangeKind::AddIndex(property, ty) => add_search_index(table(), column_of(table(), property), ty as i32)?,
            ChangeKind::RemoveIndex(property) => remove_search_index(table(), property.column_key),
            _ => {}
        }
    }
    Ok(())
}

/// `apply_non_migration_changes(group, changes)`: fails after it has made all others if a change needs a migration.
fn apply_non_migration_changes(group: &Group, changes: &[SchemaChange]) -> Result<(), Error> {
    let mut errors = Errors::default();
    for change in changes {
        let table = || table_of(group, &change.class.name);
        match change.kind {
            ChangeKind::AddTable => create_table(group, change.class)?,
            ChangeKind::AddInitialProperties => add_initial_columns(group, change.class)?,
            ChangeKind::AddIndex(property, ty) => add_search_index(table(), property.column_key, ty as i32)?,
            ChangeKind::RemoveIndex(property) => remove_search_index(table(), property.column_key),
            _ => explain(change, &mut errors),
        }
    }
    verify_no_mismatch(&errors)
}

/// `apply_post_migration_changes(group, changes, initial_schema, did_reread_schema, handle_backlinks_automatically)`.
/// There is an `initial_schema` if a migration function has run, and the changes are from after that.
fn apply_post_migration_changes(
    group: &Group,
    changes: &[SchemaChange],
    initial_schema: Option<&Schema>,
    handle_backlinks: bool,
) -> Result<(), Error> {
    for change in changes {
        let class = change.class;
        let table = || table_of(group, &class.name);
        match change.kind {
            ChangeKind::RemoveProperty(property) => {
                if let Some(schema) = initial_schema.filter(|schema| !schema.is_empty()) {
                    if schema.find(&class.name).and_then(|class| class.property(&property.name)).is_none() {
                        let values = [p_bytes(&class.name), p_bytes(&property.name)];
                        let message = format(c"Renamed property '%1.%2' does not exist.", &values);
                        return Err(Error::new(Class::LogicError, code::InvalidProperty, message));
                    }
                }
                remove_column(table(), property.column_key);
            }
            ChangeKind::ChangePrimaryKey(property) => set_primary_key(table(), property)?,
            ChangeKind::AddTable => create_table(group, class)?,
            ChangeKind::AddInitialProperties if initial_schema.is_some() => add_initial_columns(group, class)?,
            ChangeKind::AddIndex(property, ty) => add_search_index(table(), property.column_key, ty as i32)?,
            ChangeKind::RemoveIndex(property) => remove_search_index(table(), property.column_key),
            ChangeKind::ChangeTableType { new, .. } => set_table_type(table(), new, handle_backlinks)?,
            ChangeKind::ChangePropertyType { new, .. } if new.is_primary => set_primary_key(table(), Some(new))?,
            _ => {}
        }
    }
    Ok(())
}

/// Logs how long the migration took when it goes out of scope.
struct MigrationTimer {
    logger: MigrationLogger,
    start: Instant,
    changes: usize,
}

impl Drop for MigrationTimer {
    fn drop(&mut self) {
        let values = [p_int(self.start.elapsed().as_micros() as i64), p_uint(self.changes as u64)];
        self.logger.log(c"Migration did run in %1 us (%2 changes)", &values);
    }
}

/// The logger of the database, which it can be without. It has its own reference, because the user can close the database in the
/// migration function.
struct MigrationLogger(Option<Arc<Logger>>);

impl MigrationLogger {
    fn log(&self, format: &CStr, values: &[crate::types::Printable]) {
        if let Some(logger) = &self.0 {
            logger.log_format(logger.category(), LEVEL_DEBUG, format, values);
        }
    }
}

/// Gets the target schema.
type MigrationStep<'a> = dyn FnMut(&mut Schema) -> Result<(), Error> + 'a;

/// What a database asks for with `apply_schema_changes`.
pub(super) struct Migration<'a> {
    /// The version that the file has, or [`NOT_VERSIONED`].
    pub(super) from_version: u64,
    pub(super) to_version: u64,
    pub(super) mode: u8,
    pub(super) handle_backlinks: bool,
    /// Calls the function of the user.
    pub(super) function: Option<&'a mut MigrationStep<'a>>,
}

/// `apply_schema_changes(transaction, schema_version, target_schema, target_schema_version, mode, changes,
/// handle_automatically_backlinks, migration_function)`
pub(super) fn apply_schema_changes(
    transaction: &Transaction,
    target: &mut Schema,
    changes: &[SchemaChange],
    migration: Migration,
) -> Result<(), Error> {
    let Migration { from_version, to_version, mode, handle_backlinks, function } = migration;
    let mode_name = p_bytes(MODE_NAMES.get(usize::from(mode)).copied().unwrap_or_default());
    let start = Instant::now();
    let logger = MigrationLogger(transaction.db().shared_logger());
    if from_version == NOT_VERSIONED {
        logger.log(c"Creating schema version %1 in mode '%2'", &[p_uint(to_version), mode_name]);
    } else {
        let values = [p_uint(from_version), p_uint(to_version), mode_name];
        logger.log(c"Migrating from schema version %1 to %2 in mode '%3'", &values);
    }
    let timer = MigrationTimer { logger, start, changes: changes.len() };

    let group = transaction.group();
    create_metadata_table(group)?; // Throws

    if mode == MODE_ADDITIVE_DISCOVERED || mode == MODE_ADDITIVE_EXPLICIT {
        apply_additive_changes(group, changes)?; // Throws
        set_schema_version(group, to_version)?; // Throws
        set_schema_keys(group, target);
        return Ok(());
    }

    if from_version == NOT_VERSIONED {
        if mode != MODE_READ_ONLY {
            create_initial_tables(group, changes)?;
        }
        set_schema_version(group, to_version)?; // Throws
        set_schema_keys(group, target);
        return Ok(());
    }

    let run = |function: &mut MigrationStep, target: &mut Schema| -> Result<(), Error> {
        timer.logger.log(c"Calling migration function", &[]);
        let start = Instant::now();
        function(target)?;
        timer.logger.log(c"Migration function did run in %1 us", &[p_int(start.elapsed().as_micros() as i64)]);
        Ok(())
    };

    if mode == MODE_MANUAL {
        if let Some(function) = function {
            run(function, target)?;
        }
        verify_no_changes_required(&schema_from_group(group).compare(target, false, false))?;
        group.validate_primary_columns()?;
        set_schema_keys(group, target);
        set_schema_version(group, to_version)?; // Throws
        return Ok(());
    }

    if from_version == to_version {
        apply_non_migration_changes(group, changes)?;
        set_schema_keys(group, target);
        return Ok(());
    }

    let old_schema = schema_from_group(group); // Throws
    changes.iter().try_for_each(|change| apply_before_migration(group, change))?;
    if let Some(function) = function {
        set_schema_keys(group, target);
        run(function, target)?;

        // The migration function may have changed the schema, so read it again
        let schema = schema_from_group(group); // Throws
        let changes = schema.compare(target, false, false);
        apply_post_migration_changes(group, &changes, Some(&old_schema), handle_backlinks)?;
        group.validate_primary_columns()?;
    } else {
        apply_post_migration_changes(group, changes, None, handle_backlinks)?;
    }
    set_schema_version(group, to_version)?; // Throws
    set_schema_keys(group, target);
    Ok(())
}

/// `rename_property(group, target_schema, object_type, old_name, new_name)`
pub(crate) fn rename_property(
    group: &Group,
    target_schema: &mut Schema,
    class: &[u8],
    old_name: &[u8],
    new_name: &[u8],
) -> Result<(), Error> {
    let fail = |code, fmt, more: &[&[u8]]| {
        let values: Vec<_> = [class, old_name, new_name].iter().chain(more).map(|value| p_bytes(value)).collect();
        Err(Error::new(Class::LogicError, code, format(fmt, &values)))
    };
    let Some(table) = find_table(group, class) else {
        return fail(code::NoSuchTable, c"Cannot rename properties for type '%1' because it does not exist.", &[]);
    };
    let Some(target) = target_schema.find_mut(class) else {
        return fail(
            code::NoSuchTable,
            c_text!("Cannot rename properties for type '%1' because it has been removed from the database."),
            &[],
        );
    };
    if target.property(old_name).is_some() {
        return fail(
            code::IllegalOperation,
            c"Cannot rename property '%1.%2' to '%3' because the source property still exists.",
            &[],
        );
    }
    let existing = class_from_table(group, class, table); // Throws
    let Some(old) = existing.property(old_name) else {
        return fail(code::InvalidProperty, c"Cannot rename property '%1.%2' because it does not exist.", &[]);
    };
    let Some(new) = existing.property(new_name) else {
        // The new name is that of a version between the old one and the new one, so there is nothing more to check.
        rename_column(table, old.column_key, new_name); // Throws
        return Ok(());
    };
    let (old_type, new_type) = (old.property_type, new.property_type);
    if !new_type.is(old_type.base()) || old.object_type != new.object_type {
        return fail(
            code::IllegalOperation,
            c"Cannot rename property '%1.%2' to '%3' because it would change from type '%4' to '%5'.",
            &[&old.type_string(), &new.type_string()],
        );
    }
    if old_type.is_nullable() && !new_type.is_nullable() {
        return fail(
            code::IllegalOperation,
            c"Cannot rename property '%1.%2' to '%3' because it would change from optional to required.",
            &[],
        );
    }
    remove_column(table, new.column_key); // Throws
    rename_column(table, old.column_key, new_name); // Throws
    if let Some(property) = target.property_mut(new_name) {
        property.column_key = old.column_key;
    }
    // Update the nullability, because the old column stays
    if new_type.is_nullable() && !old_type.is_nullable() {
        set_nullability(table, old.column_key, true, false); // Throws
    }
    Ok(())
}
