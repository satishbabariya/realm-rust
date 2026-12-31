//! The values of the C API, and what `object-store/c_api/conversion.hpp` and `c_api/util.hpp` do with them:
//! `from_capi(realm_value_t)`, `to_capi(Mixed)`, `schema_for_table`,
//! `type_mismatch` and `check_value_assignable`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
use crate::abi::decimal::Decimal128;
use crate::db::p_bytes;
use crate::object_id::ObjectId;
use crate::object_store::collection::Collection;
use crate::object_store::object_schema::ObjectSchema;
use crate::object_store::shared_realm::Realm;
use crate::terminate::terminate;
use crate::error_codes::code;
use crate::error::Error;
use crate::throw::{error_format, Class};
use crate::table::aggregates::{mixed_decimal, mixed_double, mixed_float};
use crate::table::columns::get_link_target as table_get_link_target;
use crate::types::{bytes_at, Mixed, ObjLink, Timestamp};
use crate::uuid::Uuid;

/// `realm_string_t` or `realm_binary_t`
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RealmBytes {
    pub(crate) data: *const u8,
    pub(crate) size: usize,
}

impl RealmBytes {
    fn new(bytes: &[u8]) -> Self {
        RealmBytes { data: bytes.as_ptr(), size: bytes.len() }
    }
}

/// `realm_timestamp_t`
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RealmTimestamp {
    seconds: i64,
    nanoseconds: i32,
}

/// `realm_link_t`
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RealmLink {
    pub(crate) target_table: u32,
    pub(crate) target: i64,
}

impl From<ObjLink> for RealmLink {
    fn from(link: ObjLink) -> Self {
        RealmLink { target_table: link.table, target: link.key }
    }
}

/// The union in a `realm_value_t`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union Payload {
    integer: i64,
    boolean: u8,
    /// A string or a binary.
    pub(crate) bytes: RealmBytes,
    timestamp: RealmTimestamp,
    fnum: f32,
    dnum: f64,
    decimal128: [u64; 2],
    object_id: [u8; 12],
    uuid: [u8; 16],
    pub(crate) link: RealmLink,
}

/// `realm_value_t`. The caller sets only the part of the union for the type.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RealmValue {
    pub(crate) value: Payload,
    pub(crate) ty: u32,
}
const _: () = assert!(size_of::<RealmValue>() == 24 && core::mem::offset_of!(RealmValue, ty) == 0x10);

// realm_value_type_e
pub(crate) const RLM_TYPE_NULL: u32 = 0;
pub(crate) const RLM_TYPE_INT: u32 = 1;
pub(crate) const RLM_TYPE_BOOL: u32 = 2;
pub(crate) const RLM_TYPE_STRING: u32 = 3;
pub(crate) const RLM_TYPE_BINARY: u32 = 4;
pub(crate) const RLM_TYPE_TIMESTAMP: u32 = 5;
pub(crate) const RLM_TYPE_FLOAT: u32 = 6;
pub(crate) const RLM_TYPE_DOUBLE: u32 = 7;
pub(crate) const RLM_TYPE_DECIMAL128: u32 = 8;
pub(crate) const RLM_TYPE_OBJECT_ID: u32 = 9;
pub(crate) const RLM_TYPE_LINK: u32 = 10;
pub(crate) const RLM_TYPE_UUID: u32 = 11;
pub(crate) const RLM_TYPE_LIST: u32 = 12;
pub(crate) const RLM_TYPE_DICTIONARY: u32 = 13;

/// `ColKey`: nullable attribute bit, and the column type field.
const COL_ATTR_NULLABLE: i64 = 0x0400_0000;
const COL_TYPE_SHIFT: u32 = 16;
const COL_TYPE_MASK: i64 = 0x3f;
const COL_TYPE_MIXED: i32 = 6;
const COL_TYPE_LINK: i32 = 12;

const CONVERSION_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/conversion.hpp");

/// `REALM_TERMINATE(msg)` at `conversion.hpp:line`.
#[cold]
pub(crate) fn conversion_terminate(msg: &core::ffi::CStr, line: i64) -> ! {
    terminate(msg, CONVERSION_HPP, line)
}

/// `from_capi(realm_value_t)`. A string or a binary without an address, the floats and decimals that stand for null, and a link
/// without a table or an object give null.
///
/// # Safety
/// The part of the union for the type must have a value. The bytes of a string or a binary must be readable, and not
/// change, during `'a`.
pub(crate) unsafe fn from_capi<'a>(value: RealmValue) -> Mixed<'a> {
    let RealmValue { value, ty } = value;
    // SAFETY: same contract.
    unsafe {
        match ty {
            RLM_TYPE_NULL => Mixed::Null,
            RLM_TYPE_INT => Mixed::Int(value.integer),
            RLM_TYPE_BOOL => Mixed::Bool(value.boolean != 0),
            RLM_TYPE_STRING => Mixed::text(bytes_at(value.bytes.data, value.bytes.size)),
            RLM_TYPE_BINARY => Mixed::binary(bytes_at(value.bytes.data, value.bytes.size)),
            RLM_TYPE_TIMESTAMP => {
                let RealmTimestamp { seconds, nanoseconds } = value.timestamp;
                Mixed::Timestamp(Timestamp { seconds, nanoseconds })
            }
            RLM_TYPE_FLOAT => mixed_float(value.fnum),
            RLM_TYPE_DOUBLE => mixed_double(value.dnum),
            RLM_TYPE_DECIMAL128 => mixed_decimal(&Decimal128 { w: value.decimal128 }),
            RLM_TYPE_OBJECT_ID => Mixed::ObjectId(ObjectId(value.object_id)),
            RLM_TYPE_LINK => Mixed::from_link(ObjLink::new(value.link.target, value.link.target_table)),
            RLM_TYPE_UUID => Mixed::Uuid(Uuid(value.uuid)),
            RLM_TYPE_LIST => Mixed::List(None),
            RLM_TYPE_DICTIONARY => Mixed::Dictionary(None),
            _ => conversion_terminate(c"Invalid realm_value_t", 152),
        }
    }
}

/// `to_capi(Mixed)`. A set, which C++ gives no type, is null.
pub(crate) fn to_capi(value: &Mixed) -> RealmValue {
    let (value, ty) = match *value {
        Mixed::Null | Mixed::Set(_) | Mixed::TypeOfValue(_) => (Payload { decimal128: [0; 2] }, RLM_TYPE_NULL),
        Mixed::Int(integer) => (Payload { integer }, RLM_TYPE_INT),
        Mixed::Bool(value) => (Payload { boolean: value.into() }, RLM_TYPE_BOOL),
        Mixed::String(text) => (Payload { bytes: RealmBytes::new(text) }, RLM_TYPE_STRING),
        Mixed::Binary(data) => (Payload { bytes: RealmBytes::new(data) }, RLM_TYPE_BINARY),
        Mixed::Timestamp(Timestamp { seconds, nanoseconds }) => {
            (Payload { timestamp: RealmTimestamp { seconds, nanoseconds } }, RLM_TYPE_TIMESTAMP)
        }
        Mixed::Float(fnum) => (Payload { fnum }, RLM_TYPE_FLOAT),
        Mixed::Double(dnum) => (Payload { dnum }, RLM_TYPE_DOUBLE),
        Mixed::Decimal(value) => (Payload { decimal128: value.w }, RLM_TYPE_DECIMAL128),
        Mixed::Link(_) => conversion_terminate(c"Not implemented yet", 205),
        Mixed::ObjectId(id) => (Payload { object_id: id.0 }, RLM_TYPE_OBJECT_ID),
        Mixed::TypedLink(link) => (Payload { link: link.into() }, RLM_TYPE_LINK),
        Mixed::Uuid(id) => (Payload { uuid: id.0 }, RLM_TYPE_UUID),
        Mixed::List(_) => (Payload { decimal128: [0; 2] }, RLM_TYPE_LIST),
        Mixed::Dictionary(_) => (Payload { decimal128: [0; 2] }, RLM_TYPE_DICTIONARY),
    };
    RealmValue { value, ty }
}

/// `schema_for_table(realm, key)`: calls `read` with the class of this table. Fails if there is none.
pub(crate) fn with_class<R>(realm: &Realm, key: u32, read: impl FnOnce(&ObjectSchema) -> R) -> Result<R, Error> {
    let _ = realm.transaction().group().table_ref(key); // Throws
    let schema = realm.schema();
    schema.find_table(key).map(read).ok_or_else(crate::group::no_such_table)
}

/// An error about a property. The format has the names of the class and the property.
fn property_error(realm: &Realm, table: &Table, col: i64, code: i32, format: &core::ffi::CStr) -> Error {
    let class = match with_class(realm, table.key(), |class| class.name.to_vec()) {
        Ok(name) => name,
        Err(error) => return error,
    };
    let column = table.column_name(col); // Throws
    error_format(Class::InvalidArgument, code, format, &[p_bytes(&class), p_bytes(column)])
}

/// `void report_type_mismatch(const SharedRealm&, const Table&, ColKey)` (util.hpp:48)
#[cold]
pub(crate) fn type_mismatch(realm: &Realm, table: &Table, col: i64) -> Error {
    property_error(realm, table, col, code::TypeMismatch, c"Type mismatch for property '%1.%2'.")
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
            let target = table_get_link_target(table, col).table(); // Throws
            target.key() == link.table
        }
        _ => val.is_type(col_type),
    };
    (!is_type_ok).then_some(Mismatch::Type)
}

/// `check_value_assignable(const SharedRealm&, const Table&, ColKey, Mixed)` (util.hpp:57): fails if the column cannot
/// have the value.
pub(crate) fn check_value_assignable_in(realm: &Realm, table: &Table, col: i64, val: &Mixed) -> Result<(), Error> {
    match find_mismatch(table, col, val) {
        None => Ok(()),
        Some(Mismatch::Type) => Err(type_mismatch(realm, table, col)), // Throws
        Some(Mismatch::NotNullable) => {
            let format = c"Invalid null value for non-nullable property '%1.%2'.";
            Err(property_error(realm, table, col, code::PropertyNotNullable, format)) // Throws
        }
    }
}

/// Calls the function with the realm, the table and the column of a collection.
fn with_column<R>(collection: &Collection, f: impl FnOnce(&Realm, &Table, i64) -> R) -> R {
    let table = collection.parent_table_key(); // Throws
    let realm = collection.realm();
    let table = realm.transaction().group().table_ref(table); // Throws
    let table = table.table();
    f(realm, table, collection.parent_column_key()) // Throws
}

/// `check_value_assignable(const object_store::Collection&, Mixed)`: fails if the collection cannot have this value.
pub(crate) fn check_value_assignable(collection: &Collection, val: &Mixed) -> Result<(), Error> {
    with_column(collection, |realm, table, col| check_value_assignable_in(realm, table, col, val))
}

/// Whether the collection can have this value.
pub(crate) fn is_value_assignable(collection: &Collection, val: &Mixed) -> Result<bool, Error> {
    with_column(collection, |realm, table, col| {
        let is_assignable = find_mismatch(table, col, val).is_none(); // Throws
        if !is_assignable {
            with_class(realm, collection.parent_table_key(), |_| ())?; // Fails if the schema does not have the class
        }
        Ok(is_assignable)
    })
}
