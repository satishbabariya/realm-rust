//! For the values that a user gives. Whether a property or a collection can have a value: `type_mismatch` and `check_value_assignable` of
//! `object-store/c_api/util.hpp`.

use core::cell::LazyCell;

use super::collection::Collection;
use super::object_schema::{ObjectSchema, PropertyType};
use super::shared_database::Database;
use crate::db::p_bytes;
use crate::error::Error;
use crate::error_codes::code;
use crate::parser::keypath_mapping::KeyPathMapping;
use crate::table::columns::get_link_target;
use crate::table::Table;
use crate::throw::{error_format, Class};
use crate::types::Mixed;

/// `ColKey`: nullable attribute bit, and the column type field.
const COL_ATTR_NULLABLE: i64 = 0x0400_0000;
const COL_TYPE_SHIFT: u32 = 16;
const COL_TYPE_MASK: i64 = 0x3f;
const COL_TYPE_MIXED: i32 = 6;
const COL_TYPE_LINK: i32 = 12;

/// `schema_for_table(database, key)`: calls `read` with the class of this table. Fails if there is none.
pub(crate) fn with_class<R>(database: &Database, key: u32, read: impl FnOnce(&ObjectSchema) -> R) -> Result<R, Error> {
    let _ = database.transaction().group().table_ref(key); // Throws
    let schema = database.schema();
    schema.find_table(key).map(read).ok_or_else(crate::group::no_such_table)
}

/// An error about a property. The format has the names of the class and the property.
fn property_error(database: &Database, table: &Table, col: i64, code: i32, format: &core::ffi::CStr) -> Error {
    let class = match with_class(database, table.key(), |class| class.name.to_vec()) {
        Ok(name) => name,
        Err(error) => return error,
    };
    let column = table.column_name(col); // Throws
    error_format(Class::InvalidArgument, code, format, &[p_bytes(&class), p_bytes(column)])
}

/// `void report_type_mismatch(const SharedDatabase&, const Table&, ColKey)` (util.hpp:48)
#[cold]
pub(crate) fn type_mismatch(database: &Database, table: &Table, col: i64) -> Error {
    property_error(database, table, col, code::TypeMismatch, c"Type mismatch for property '%1.%2'.")
}

/// Why a column cannot have a value.
#[derive(Clone, Copy)]
enum Mismatch {
    NotNullable,
    Type,
}

fn find_mismatch(table: &Table, col: i64, val: &Mixed) -> Option<Mismatch> {
    if val.is_null() {
        return (col & COL_ATTR_NULLABLE == 0).then_some(Mismatch::NotNullable);
    }
    let col_type = ((col >> COL_TYPE_SHIFT) & COL_TYPE_MASK) as i32;
    let is_type_ok = match (val, col_type) {
        (_, COL_TYPE_MIXED) => true,
        // It must link to the table of the column
        (Mixed::TypedLink(link), COL_TYPE_LINK) => {
            let target = get_link_target(table, col).table(); // Throws
            target.key() == link.table
        }
        _ => val.is_type(col_type),
    };
    (!is_type_ok).then_some(Mismatch::Type)
}

/// `check_value_assignable(const SharedDatabase&, const Table&, ColKey, Mixed)` (util.hpp:57): fails if the column cannot
/// have the value.
pub(crate) fn check_value_assignable_in(
    database: &Database,
    table: &Table,
    col: i64,
    val: &Mixed,
) -> Result<(), Error> {
    match find_mismatch(table, col, val) {
        None => Ok(()),
        Some(Mismatch::Type) => Err(type_mismatch(database, table, col)), // Throws
        Some(Mismatch::NotNullable) => {
            let format = c"Invalid null value for non-nullable property '%1.%2'.";
            Err(property_error(database, table, col, code::PropertyNotNullable, format))
            // Throws
        }
    }
}

/// Calls the function with the database, the table and the column of a collection.
fn with_column<R>(collection: &Collection, f: impl FnOnce(&Database, &Table, i64) -> R) -> R {
    let table = collection.parent_table_key(); // Throws
    let database = collection.database();
    let table = database.transaction().group().table_ref(table); // Throws
    let table = table.table();
    f(database, table, collection.parent_column_key()) // Throws
}

/// `check_value_assignable(const object_store::Collection&, Mixed)`: fails if the collection cannot have this value.
pub(crate) fn check_value_assignable(collection: &Collection, val: &Mixed) -> Result<(), Error> {
    with_column(collection, |database, table, col| check_value_assignable_in(database, table, col, val))
}

/// Whether the collection can have this value.
pub(crate) fn is_value_assignable(collection: &Collection, val: &Mixed) -> Result<bool, Error> {
    with_column(collection, |database, table, col| {
        let is_assignable = find_mismatch(table, col, val).is_none(); // Throws
        if !is_assignable {
            with_class(database, collection.parent_table_key(), |_| ())?; // Fails if the schema does not have the class
        }
        Ok(is_assignable)
    })
}

/// `populate_keypath_mapping(mapping, database)` (keypath_helpers.hpp): table
/// aliases, public property names and the `@links` names of linking-object
/// properties. Each class's table is looked up once, on first use.
pub(crate) fn keypath_mapping(database: &Database) -> KeyPathMapping {
    let mut mapping = KeyPathMapping::default();
    for class in database.schema().iter() {
        let table = LazyCell::new(|| database.transaction().group().table_ref(class.table_key).table()); // Throws
        if !class.alias.is_empty() {
            mapping.add_table(&table, &class.alias);
        }
        for property in &class.persisted_properties {
            if !property.public_name.is_empty() && property.public_name != property.name {
                mapping.add_property(&table, &property.public_name, &property.name);
            }
        }
        for property in &class.computed_properties {
            if property.property_type.is(PropertyType::LINKING_OBJECTS) {
                let native =
                    [&b"@links"[..], &property.object_type[..], &property.link_origin_property_name].join(&b'.');
                mapping.add_property(&table, &property.name, &native);
            }
        }
    }
    mapping
}
