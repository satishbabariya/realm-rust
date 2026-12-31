//! Adds conditions to a query: what `Query::add_condition` and its relatives do (`query.cpp`).
//!
//! C++ picks the class of a condition by overload resolution on `MakeConditionNode<Node>::make(ColKey, T)`. The types that
//! do not fit exactly get to a template that throws.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::nodes::{self, Node, Op, Path};
use super::q::Query;
use crate::abi::decimal::Decimal128;
use crate::col_key::{col_type, is_nullable};
use crate::error::{Class, Error};
use crate::error_codes::code;
use crate::obj::{NULL_DOUBLE, NULL_FLOAT};
use crate::object_id::ObjectId;
use crate::table::aggregates::{mixed_decimal, mixed_double, mixed_float};
use crate::table::columns::get_opposite_table;
use crate::table::Table;
use crate::types::{data_type, Mixed, Timestamp};
use crate::uuid::Uuid;

const ERROR_TYPE_MISMATCH: i32 = 3001;
/// The type of a column with values of any type.
const TYPE_MIXED: i32 = 6;
const NULL_KEY: i64 = -1;

/// The value that a condition compares with.
#[derive(Clone, Copy)]
pub(crate) enum Value<'a> {
    Int(i64),
    Bool(bool),
    Float(f32),
    Double(f64),
    Text(Option<&'a [u8]>),
    Binary(Option<&'a [u8]>),
    Timestamp(Timestamp),
    Decimal(Decimal128),
    ObjectId(ObjectId),
    Uuid(Uuid),
    Any(Mixed<'a>),
    Null,
}

impl<'a> Value<'a> {
    /// The value, which is of this type or null, for a condition about this type. Returns `None` if there are no such
    /// conditions. As in C++, a null that is not a text counts as zero.
    pub(crate) fn of_mixed(data_type: i32, value: &Mixed<'a>) -> Option<Self> {
        if data_type == TYPE_MIXED {
            return Some(Value::Any(*value));
        }
        let value = match data_type {
            data_type::STRING => return Some(Value::Text(value.bytes())),
            data_type::BINARY => return Some(Value::Binary(value.bytes())),
            _ if value.is_null() => Mixed::zero(data_type),
            _ => *value,
        };
        Some(match value {
            Mixed::Int(value) => Value::Int(value),
            Mixed::Bool(value) => Value::Bool(value),
            Mixed::Timestamp(value) => Value::Timestamp(value),
            Mixed::Float(value) => Value::Float(value),
            Mixed::Double(value) => Value::Double(value),
            Mixed::Decimal(value) => Value::Decimal(value),
            Mixed::ObjectId(value) => Value::ObjectId(value),
            Mixed::Uuid(value) => Value::Uuid(value),
            _ => return None,
        })
    }

    /// `Mixed(value)`
    fn into_mixed(self) -> Mixed<'a> {
        match self {
            Value::Int(value) => Mixed::from_int(value),
            Value::Bool(value) => Mixed::from_bool(value),
            Value::Float(value) => mixed_float(value),
            Value::Double(value) => mixed_double(value),
            Value::Text(text) => Mixed::text(text),
            Value::Binary(data) => Mixed::binary(data),
            Value::Timestamp(value) => Mixed::Timestamp(value),
            Value::Decimal(value) => mixed_decimal(&value),
            Value::ObjectId(value) => Mixed::ObjectId(value),
            Value::Uuid(value) => Mixed::Uuid(value),
            Value::Any(value) => value,
            Value::Null => Mixed::NULL,
        }
    }
}

fn type_mismatch() -> Error {
    Error::new(Class::LogicError, ERROR_TYPE_MISMATCH, b"Could not build query")
}

/// The condition `<link> == <key>`, where the value is null or a link.
fn link_node(table: &Table, op: Op, value: Mixed, column: i64) -> Node {
    let key = match value {
        Mixed::Link(key) => key,
        Mixed::TypedLink(link) => {
            let target = get_opposite_table(table, column); // Throws
            if target.table().key() != link.table {
                return nodes::never();
            }
            link.key
        }
        _ => NULL_KEY,
    };
    nodes::links_to(op, vec![key], column)
}

/// `make_condition_node<Op>(table, column, value)`
fn make_node(table: &Table, column: i64, op: Op, value: Value) -> Result<Node, Error> {
    table.check_column(column); // Throws
    let is_simple = op.is_comparison() || matches!(op, Op::EqualIns | Op::NotEqualIns);
    Ok(match (col_type(column), value) {
        (data_type::INT, value) if !is_nullable(column) => match (op, value) {
            (Op::Equal | Op::NotEqual | Op::Greater | Op::Less, Value::Int(value)) => nodes::int(op, Some(value), column),
            _ => return Err(type_mismatch()),
        },
        (data_type::INT, Value::Int(value)) if is_simple => nodes::int(op, Some(value), column),
        (data_type::INT, Value::Any(value)) if is_simple => {
            nodes::int(op, value.as_int(), column)
        }
        (data_type::INT, Value::Null) if is_simple => nodes::int(op, None, column),

        (data_type::BOOL, Value::Bool(value)) if is_simple => nodes::bool(op, Some(value), column),
        (data_type::BOOL, Value::Any(value)) if is_simple => nodes::bool(op, value.as_bool(), column),
        (data_type::BOOL, Value::Null) if is_simple => nodes::bool(op, None, column),

        (data_type::FLOAT, Value::Float(value)) if is_simple => nodes::float(op, value, column),
        (data_type::FLOAT, Value::Any(value)) if is_simple => nodes::float(op, value.as_float().unwrap_or(f32::from_bits(NULL_FLOAT)), column),
        (data_type::FLOAT, Value::Null) if is_simple => nodes::float(op, f32::from_bits(NULL_FLOAT), column),

        (data_type::DOUBLE, Value::Double(value)) if is_simple => nodes::double(op, value, column),
        (data_type::DOUBLE, Value::Any(value)) if is_simple => nodes::double(op, value.as_double().unwrap_or(f64::from_bits(NULL_DOUBLE)), column),
        (data_type::DOUBLE, Value::Null) if is_simple => nodes::double(op, f64::from_bits(NULL_DOUBLE), column),

        (data_type::STRING, Value::Text(text)) => nodes::string(op, text, column)?,
        (data_type::STRING, Value::Null) => nodes::string(op, None, column)?,

        (data_type::BINARY, Value::Binary(data)) => nodes::binary(op, data, column),
        (data_type::BINARY, Value::Any(value)) => nodes::binary(op, value.bytes(), column),
        (data_type::BINARY, Value::Null) => nodes::binary(op, None, column),

        (data_type::TIMESTAMP, Value::Timestamp(value)) if op.is_comparison() => nodes::timestamp(op, Some(value), column),
        (data_type::TIMESTAMP, Value::Any(value)) if op.is_comparison() => nodes::timestamp(op, value.as_timestamp(), column),
        (data_type::TIMESTAMP, Value::Null) if op.is_comparison() => nodes::timestamp(op, None, column),

        (data_type::DECIMAL, Value::Decimal(value)) if is_simple => nodes::decimal(op, value, column),
        (data_type::DECIMAL, Value::Any(value)) if is_simple => nodes::decimal(op, value.as_decimal().unwrap_or(Decimal128::null()), column),
        (data_type::DECIMAL, Value::Null) if is_simple => nodes::decimal(op, Decimal128::null(), column),

        (data_type::OBJECT_ID, Value::ObjectId(value)) if is_simple => nodes::object_id(op, Some(value), column),
        (data_type::OBJECT_ID, Value::Any(value)) if is_simple => nodes::object_id(op, value.as_object_id(), column),
        (data_type::OBJECT_ID, Value::Null) if is_simple => nodes::object_id(op, None, column),

        (data_type::UUID, Value::Uuid(value)) if is_simple => nodes::uuid(op, Some(value), column),
        (data_type::UUID, Value::Any(value)) if is_simple => nodes::uuid(op, value.as_uuid(), column),
        (data_type::UUID, Value::Null) if is_simple => nodes::uuid(op, None, column),

        (TYPE_MIXED, value) => nodes::any_value(op, value.into_mixed(), column),
        (data_type::LINK, Value::Any(value)) if matches!(op, Op::Equal | Op::NotEqual) => link_node(table, op, value, column),
        _ => return Err(type_mismatch()),
    })
}

/// An error if the column has no full-text index.
fn check_fulltext(table: &Table, column: i64) -> Result<(), Error> {
    if table.has_fulltext_index(column) {
        return Ok(());
    }
    Err(no_fulltext_index())
}

pub(crate) fn no_fulltext_index() -> Error {
    Error::new(Class::IllegalOperation, code::IllegalOperation, b"Column has no fulltext index")
}

impl Query {
    /// `add_condition<Op>(column, value)`
    pub(crate) fn add_condition(&mut self, column: i64, op: Op, value: Value) -> Result<(), Error> {
        let node = make_node(self.table(), column, op, value)?;
        self.add_node(node); // Throws
        Ok(())
    }

    /// `between(column, from, to)`
    pub(crate) fn between_ints(&mut self, column: i64, from: i64, to: i64) {
        self.add_node(nodes::int_between(from, to, column)); // Throws
    }

    /// `between(column, from, to)`
    pub(crate) fn between_timestamps(&mut self, column: i64, from: Timestamp, to: Timestamp) {
        self.add_node(nodes::timestamp_between(from, to, column)); // Throws
    }

    /// `links_to(column, keys)` for `Equal`, and `not_links_to(column, keys)` for `NotEqual`. There must be a key.
    pub(crate) fn links_to(&mut self, op: Op, column: i64, keys: Vec<i64>) {
        self.add_node(nodes::links_to(op, keys, column)); // Throws
    }

    /// `fulltext(column, text)`
    pub(crate) fn fulltext(&mut self, column: i64, text: Option<&[u8]>) -> Result<(), Error> {
        check_fulltext(self.table(), column)?;
        self.add_node(nodes::fulltext(text, column, Path::new())); // Throws
        Ok(())
    }

    /// `fulltext(column, text, link_map)`: the column is in the table at the end of the path, which must have a table.
    pub(crate) fn fulltext_by_path(&mut self, column: i64, text: Option<&[u8]>, path: Path) -> Result<(), Error> {
        check_fulltext(path.target(), column)?;
        self.add_node(nodes::fulltext(text, column, path)); // Throws
        Ok(())
    }

    /// `in(column, begin, end)`
    pub(crate) fn is_one_of(&mut self, column: i64, values: &[Mixed]) -> Result<(), Error> {
        let column_type = col_type(column);
        if values.is_empty() || matches!(column_type, data_type::UUID | data_type::OBJECT_ID | data_type::STRING | data_type::INT) {
            let node = match column_type {
                _ if values.is_empty() => None,
                data_type::UUID => nodes::uuid_in(values, column), // Throws
                data_type::OBJECT_ID => nodes::object_id_in(values, column), // Throws
                data_type::STRING => nodes::string_in(values, column), // Throws
                _ => Some(nodes::int_in(values, column)),
            };
            self.add_node(node.unwrap_or_else(nodes::never)); // Throws
            return Ok(());
        }
        let add_others = || -> Result<Query, Error> {
            let mut query = Query::of_table(self.table().own_ref()); // Throws
            for value in values {
                let value = match value.data_type() {
                    _ if column_type == TYPE_MIXED => Value::Any(*value),
                    data_type if data_type == column_type => Value::Any(*value),
                    _ if value.is_null() && is_nullable(column) => Value::Null,
                    _ => continue,
                };
                query.add_condition(column, Op::Equal, value)?; // Throws
                query.or(); // Throws
            }
            Ok(query.clone()) // Throws
        };
        match add_others() {
            Ok(mut query) => self.and_query(&mut query), // Throws
            Err(error) if error.is_a(Class::InvalidArgument) => self.add_node(nodes::never()), // Throws
            Err(error) => return Err(error),
        }
        Ok(())
    }
}
