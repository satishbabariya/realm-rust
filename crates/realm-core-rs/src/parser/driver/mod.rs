//! `realm/parser/driver.cpp`: makes a `Query` of the syntax tree of a query string.
//!
//! The expressions of a query are still objects of C++ layout (`parser/qe`). [`subexpr`], [`columns`] and [`values`]
//! make and read them, and the other modules only use the safe functions of those.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;

use super::grammar::{self, GrammarArguments};
use super::keypath_mapping::KeyPathMapping;
use super::syntax::{PathItem, Tree};
use crate::group::Group;
use crate::query::q::Query;
use crate::query::query_box::SharedOrdering;
use crate::table::columns::get_parent_group;
use crate::table::objects::get_class_name;
use crate::table::Table;
use crate::throw::{format, throw, throw_foreign, Class};
use crate::types::{Printable, StringData};

mod aggregates;
mod args;
mod columns;
mod condition;
mod constant;
mod geo;
pub(crate) mod linkage;
mod link_chain;
mod ordering;
mod property;
mod subexpr;
mod values;

pub(crate) use args::{Arguments, QueryArg};

/// `ParserDriver`: what the parts of a query need to become one.
struct Driver<'a> {
    /// The table of the conditions. In a subquery, it is the one that its links lead to.
    base_table: &'a Table,
    args: &'a Arguments<'a>,
    mapping: KeyPathMapping,
    tree: Tree,
}

impl<'a> Driver<'a> {
    fn group(&self) -> &'a Group {
        // SAFETY: the table of a query is in a group, which lives as long as the table.
        unsafe { Group::at(get_parent_group(self.base_table)) }
    }
}

/// `Table::query(text, args, mapping)`
pub(crate) fn table_query(table: &Table, text: &[u8], args: &Arguments, mapping: KeyPathMapping) -> Query {
    let parsed = parse(text, args); // Throws
    let mut driver = Driver { base_table: table, args, mapping, tree: parsed.tree };
    driver.tree.canonicalize(parsed.condition);
    let mut query = driver.condition(parsed.condition); // Throws
    query.ordering = driver.ordering(&parsed.clauses).map(SharedOrdering::new); // Throws
    // C++ copies the query here, and the number of copies can be seen in the order of what a query finds.
    query.clone() // Throws
}

/// `ParserDriver::parse(text)`
fn parse(text: &[u8], args: &Arguments) -> grammar::ParsedQuery {
    grammar::parse(text, args).unwrap_or_else(|error| {
        let values = [Printable::bytes(text), Printable::bytes(&error.0)];
        throw_fmt(QueryError::Syntax, c"Invalid predicate: '%1': %2", &values)
    })
}

// --- Errors ------------------------------------------------------------------

#[derive(Clone, Copy)]
enum QueryError {
    /// `SyntaxError`
    Syntax,
    /// `InvalidQueryError`
    Query,
    /// `InvalidQueryArgError`
    Argument,
}

fn throw_text(error: QueryError, message: &[u8]) -> ! {
    let (class, code) = match error {
        QueryError::Syntax => (Class::SyntaxError, 3008),
        QueryError::Query => (Class::InvalidQueryError, 1009),
        QueryError::Argument => (Class::InvalidQueryArgError, 3015),
    };
    throw(class, code, message)
}

fn throw_fmt(error: QueryError, fmt: &CStr, values: &[Printable]) -> ! {
    throw_text(error, &format(fmt, values))
}

/// `Printable(get_data_type_name(type))`
fn type_name(data_type: i32) -> Printable<'static> {
    Printable::bytes(crate::table::data_type_name(data_type).to_bytes())
}

/// The name of the class of a table, for a message.
fn class_name(table: &Table) -> Printable<'_> {
    // SAFETY: the name is in the table's group, which does not change while the table is borrowed.
    Printable::bytes(unsafe { get_class_name(table).as_bytes() }.unwrap_or_default())
}

/// `REALM_ASSERT` in `driver.cpp`.
const DRIVER_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/parser/driver.cpp");

/// `item.get_key()`. Throws if the item is not a name.
fn key_of(item: &PathItem) -> &[u8] {
    let PathItem::Key(key) = item else {
        // C++ makes a string of the index as if it was an address. This is what it does for the index 0.
        throw_foreign(Class::StdLogicError, b"basic_string: construction from null is not valid")
    };
    key
}

/// `table.get_column_key(name)`
fn column_key(table: &Table, name: &[u8]) -> Option<i64> {
    let column = table.column_key(StringData::of(name));
    (column != crate::table::COLKEY_NULL).then_some(column)
}

// --- Column keys -------------------------------------------------------------

use crate::col_key::{col_attrs, ATTR_COLLECTION, ATTR_DICTIONARY, ATTR_LIST, ATTR_SET};

fn is_list(column: i64) -> bool {
    col_attrs(column) & ATTR_LIST != 0
}
fn is_set(column: i64) -> bool {
    col_attrs(column) & ATTR_SET != 0
}
fn is_dictionary(column: i64) -> bool {
    col_attrs(column) & ATTR_DICTIONARY != 0
}
fn is_collection(column: i64) -> bool {
    col_attrs(column) & ATTR_COLLECTION != 0
}
/// The `ColumnType` of a column of backlinks. The others are in [`data_type`](crate::types::data_type).
const TYPE_BACKLINK: i32 = 14;
/// `type_Mixed`
const TYPE_MIXED: i32 = 6;
/// `type_TypeOfValue`
const TYPE_OF_VALUE: i32 = 18;

impl GrammarArguments for Arguments<'_> {
    fn coordinate(&self, argument: &[u8]) -> f64 {
        self.get_coordinate(argument) // Throws
    }

    fn path_item(&self, argument: &[u8]) -> PathItem {
        self.get_path_item(argument) // Throws
    }
}
