//! Adds conditions to a query: what `Query::add_condition` and its relatives do (`query.cpp`).
//!
//! C++ picks the class of a condition by overload resolution on `MakeConditionNode<Node>::make(ColKey, T)`. The types that
//! do not fit exactly get to a template that throws.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::cond::Fixed;
use super::nodes::{self, Node, Op, Path};
use super::q::Query;
use crate::abi::decimal::Decimal128;
use crate::col_key::{col_type, is_nullable};
use crate::error::{catch, Class};
use crate::obj::{NULL_DOUBLE, NULL_FLOAT};
use crate::table::aggregates::{mixed_decimal, mixed_double, mixed_float, mixed_timestamp};
use crate::table::columns::get_opposite_table;
use crate::table::Table;
use crate::throw::throw;
use crate::types::{data_type, Mixed, StringData, Timestamp};

const ERROR_TYPE_MISMATCH: i32 = 3001;
/// The type of a column with values of any type.
const TYPE_MIXED: i32 = 6;
const NULL_KEY: i64 = -1;

/// The value that a condition compares with.
#[derive(Clone, Copy)]
pub(crate) enum Value {
    Int(i64),
    Bool(bool),
    Float(f32),
    Double(f64),
    Text(StringData),
    Binary(StringData),
    Timestamp(Timestamp),
    Decimal(Decimal128),
    ObjectId(Fixed<12>),
    Uuid(Fixed<16>),
    Any(Mixed),
    Null,
}

impl Value {
    /// The value, which is not null, for a condition about this type. Returns `None` if there are no such conditions.
    pub(crate) fn of_mixed(data_type: i32, value: &Mixed) -> Option<Value> {
        let [first, _] = value.w;
        Some(match data_type {
            data_type::INT => Value::Int(value.int_val()),
            data_type::BOOL => Value::Bool(first as u8 != 0),
            data_type::STRING => Value::Text(value.get_string()),
            data_type::BINARY => Value::Binary(value.get_string()),
            data_type::TIMESTAMP => Value::Timestamp(timestamp_of(value)),
            data_type::FLOAT => Value::Float(f32::from_bits(first as u32)),
            data_type::DOUBLE => Value::Double(f64::from_bits(first)),
            data_type::DECIMAL => Value::Decimal(value.decimal_val()),
            data_type::OBJECT_ID => Value::ObjectId(Fixed::of_mixed(value)),
            data_type::UUID => Value::Uuid(Fixed::of_mixed(value)),
            TYPE_MIXED => Value::Any(*value),
            _ => return None,
        })
    }

    /// `Mixed(value)`
    fn into_mixed(self) -> Mixed {
        match self {
            Value::Int(value) => Mixed::from_int(value),
            Value::Bool(value) => Mixed::from_bool(value),
            Value::Float(value) => mixed_float(value),
            Value::Double(value) => mixed_double(value),
            Value::Text(text) => text.into(),
            Value::Binary(data) if data.is_null() => Mixed::NULL,
            Value::Binary(data) => Mixed::new(data_type::BINARY, [data.data as u64, data.size as u64]),
            Value::Timestamp(value) => mixed_timestamp(&value),
            Value::Decimal(value) => mixed_decimal(&value),
            Value::ObjectId(value) => value.into_mixed(data_type::OBJECT_ID),
            Value::Uuid(value) => value.into_mixed(data_type::UUID),
            Value::Any(value) => value,
            Value::Null => Mixed::NULL,
        }
    }
}

/// The payload of a timestamp.
pub(crate) fn timestamp_of(value: &Mixed) -> Timestamp {
    Timestamp { seconds: value.int_val(), nanoseconds: value.w[1] as i32, is_null: false }
}

#[cold]
fn throw_type_mismatch() -> ! {
    throw(Class::LogicError, ERROR_TYPE_MISMATCH, b"Could not build query")
}

/// The condition `<link> == <key>`, where the value is null or a link.
fn link_node(table: &Table, op: Op, value: Mixed, column: i64) -> Node {
    let key = match value.data_type() {
        data_type::LINK => value.int_val(),
        data_type::TYPED_LINK => {
            let target = get_opposite_table(table, column); // Throws
            // SAFETY: the group has the table.
            if unsafe { Table::from_ref(&target) }.key() != value.link().table {
                return nodes::never();
            }
            value.int_val()
        }
        _ => NULL_KEY,
    };
    nodes::links_to(op, vec![key], column)
}

/// `make_condition_node<Op>(table, column, value)`
///
/// # Safety
/// The data of a text or binary, also in a `Mixed`, must be readable.
unsafe fn make_node(table: &Table, column: i64, op: Op, value: Value) -> Node {
    table.check_column(column); // Throws
    let is_simple = op.is_comparison() || matches!(op, Op::EqualIns | Op::NotEqualIns);
    // SAFETY: same contract.
    let bytes = |data: StringData| unsafe { data.as_bytes() };
    match (col_type(column), value) {
        (data_type::INT, value) if !is_nullable(column) => match (op, value) {
            (Op::Equal | Op::NotEqual | Op::Greater | Op::Less, Value::Int(value)) => nodes::int(op, Some(value), column),
            _ => throw_type_mismatch(),
        },
        (data_type::INT, Value::Int(value)) if is_simple => nodes::int(op, Some(value), column),
        (data_type::INT, Value::Any(value)) if is_simple => {
            nodes::int(op, (!value.is_null()).then_some(value.int_val()), column)
        }
        (data_type::INT, Value::Null) if is_simple => nodes::int(op, None, column),

        (data_type::BOOL, Value::Bool(value)) if is_simple => nodes::bool(op, Some(value), column),
        (data_type::BOOL, Value::Any(value)) if is_simple => nodes::bool(op, Some(value.w[0] as u8 != 0), column),
        (data_type::BOOL, Value::Null) if is_simple => nodes::bool(op, None, column),

        (data_type::FLOAT, Value::Float(value)) if is_simple => nodes::float(op, value, column),
        (data_type::FLOAT, Value::Any(value)) if is_simple => nodes::float(op, f32::from_bits(value.w[0] as u32), column),
        (data_type::FLOAT, Value::Null) if is_simple => nodes::float(op, f32::from_bits(NULL_FLOAT), column),

        (data_type::DOUBLE, Value::Double(value)) if is_simple => nodes::double(op, value, column),
        (data_type::DOUBLE, Value::Any(value)) if is_simple => nodes::double(op, f64::from_bits(value.w[0]), column),
        (data_type::DOUBLE, Value::Null) if is_simple => nodes::double(op, f64::from_bits(NULL_DOUBLE), column),

        (data_type::STRING, Value::Text(text)) => nodes::string(op, bytes(text), column), // Throws
        (data_type::STRING, Value::Null) => nodes::string(op, None, column),

        (data_type::BINARY, Value::Binary(data)) => nodes::binary(op, bytes(data), column),
        (data_type::BINARY, Value::Any(value)) => nodes::binary(op, bytes(value.get_string()), column),
        (data_type::BINARY, Value::Null) => nodes::binary(op, None, column),

        (data_type::TIMESTAMP, Value::Timestamp(value)) if op.is_comparison() => nodes::timestamp(op, value, column),
        (data_type::TIMESTAMP, Value::Any(value)) if op.is_comparison() => nodes::timestamp(op, timestamp_of(&value), column),
        (data_type::TIMESTAMP, Value::Null) if op.is_comparison() => {
            nodes::timestamp(op, Timestamp { seconds: 0, nanoseconds: 0, is_null: true }, column)
        }

        (data_type::DECIMAL, Value::Decimal(value)) if is_simple => nodes::decimal(op, value, column),
        (data_type::DECIMAL, Value::Any(value)) if is_simple => nodes::decimal(op, value.decimal_val(), column),
        (data_type::DECIMAL, Value::Null) if is_simple => nodes::decimal(op, Decimal128::null(), column),

        (data_type::OBJECT_ID, Value::ObjectId(value)) if is_simple => nodes::object_id(op, Some(value), column),
        (data_type::OBJECT_ID, Value::Any(value)) if is_simple => nodes::object_id(op, Some(Fixed::of_mixed(&value)), column),
        (data_type::OBJECT_ID, Value::Null) if is_simple => nodes::object_id(op, None, column),

        (data_type::UUID, Value::Uuid(value)) if is_simple => nodes::uuid(op, Some(value), column),
        (data_type::UUID, Value::Any(value)) if is_simple => nodes::uuid(op, Some(Fixed::of_mixed(&value)), column),
        (data_type::UUID, Value::Null) if is_simple => nodes::uuid(op, None, column),

        // SAFETY: same contract.
        (TYPE_MIXED, value) => unsafe { nodes::any_value(op, value.into_mixed(), column) },
        (data_type::LINK, Value::Any(value)) if matches!(op, Op::Equal | Op::NotEqual) => link_node(table, op, value, column),
        _ => throw_type_mismatch(),
    }
}

/// Throws if the column has no full-text index.
fn check_fulltext(table: &Table, column: i64) {
    if !table.has_fulltext_index(column) {
        crate::obj::throw_illegal_operation(b"Column has no fulltext index");
    }
}

impl Query {
    /// `add_condition<Op>(column, value)`
    ///
    /// # Safety
    /// The data of a text or binary, also in a `Mixed`, must be readable.
    pub(crate) unsafe fn add_condition(&mut self, column: i64, op: Op, value: Value) {
        // SAFETY: same contract.
        let node = unsafe { make_node(self.table(), column, op, value) }; // Throws
        self.add_node(node); // Throws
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
    pub(crate) fn fulltext(&mut self, column: i64, text: Option<&[u8]>) {
        check_fulltext(self.table(), column); // Throws
        self.add_node(nodes::fulltext(text, column, Path::new())); // Throws
    }

    /// `fulltext(column, text, link_map)`: the column is in the table at the end of the path, which must have a table.
    pub(crate) fn fulltext_by_path(&mut self, column: i64, text: Option<&[u8]>, path: Path) {
        check_fulltext(path.target(), column); // Throws
        self.add_node(nodes::fulltext(text, column, path)); // Throws
    }

    /// `in(column, begin, end)`
    ///
    /// # Safety
    /// The data of a text or binary must be readable.
    pub(crate) unsafe fn is_one_of(&mut self, column: i64, values: &[Mixed]) {
        let column_type = col_type(column);
        let make = || match column_type {
            _ if values.is_empty() => nodes::never(),
            data_type::UUID => nodes::uuid_in(values, column), // Throws
            data_type::OBJECT_ID => nodes::object_id_in(values, column), // Throws
            // SAFETY: same contract.
            data_type::STRING => unsafe { nodes::string_in(values, column) }, // Throws
            _ => nodes::int_in(values, column),
        };
        if values.is_empty() || matches!(column_type, data_type::UUID | data_type::OBJECT_ID | data_type::STRING | data_type::INT) {
            let node = catch(Class::InvalidArgument, make).unwrap_or_else(|_| nodes::never());
            self.add_node(node); // Throws
            return;
        }
        let add_others = || {
            let mut query = Query::of_table(self.table().own_ref()); // Throws
            for value in values {
                let value = match value.data_type() {
                    _ if column_type == TYPE_MIXED => Value::Any(*value),
                    data_type if data_type == column_type => Value::Any(*value),
                    _ if value.is_null() && is_nullable(column) => Value::Null,
                    _ => continue,
                };
                // SAFETY: same contract.
                unsafe { query.add_condition(column, Op::Equal, value) }; // Throws
                query.or(); // Throws
            }
            query.clone() // Throws
        };
        match catch(Class::InvalidArgument, add_others) {
            Ok(mut query) => self.and_query(&mut query), // Throws
            Err(_) => self.add_node(nodes::never()), // Throws
        }
    }
}
