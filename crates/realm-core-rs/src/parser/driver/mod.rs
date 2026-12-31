//! `realm/parser/driver.cpp`: makes a `Query` of the syntax tree of a query string.
//!
//! The expressions of a query are the types of [`crate::expr`]. [`subexpr`], [`columns`] and [`values`] make them, and
//! the other modules use those.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use std::sync::Arc;
use core::ffi::CStr;

use super::grammar::{self, GrammarArguments, ParseError};
use super::keypath_mapping::KeyPathMapping;
use super::syntax::{PathItem, Tree};
use crate::error::Error;
use crate::group::Group;
use crate::query::q::Query;
use crate::table::objects::get_class_name;
use crate::table::Table;
use crate::throw::{format, Class};
use crate::types::{Printable};

mod aggregates;
mod args;
mod columns;
mod condition;
mod constant;
mod geo;
mod link_chain;
mod ordering;
mod property;
mod subexpr;
mod values;

pub(crate) use args::{Arguments, QueryArg};

type Result<T, E = Error> = core::result::Result<T, E>;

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
        self.base_table.group()
    }
}

/// `Table::query(text, args, mapping)`
pub(crate) fn table_query(table: &Table, text: &[u8], args: &Arguments, mapping: KeyPathMapping) -> Result<Query> {
    let parsed = parse(text, args)?;
    let mut driver = Driver { base_table: table, args, mapping, tree: parsed.tree };
    driver.tree.canonicalize(parsed.condition);
    let mut query = driver.condition(parsed.condition)?;
    query.ordering = driver.ordering(&parsed.clauses)?.map(Arc::new);
    // C++ copies the query here, and the number of copies can be seen in the order of what a query finds.
    Ok(query.clone()) // Throws
}

/// `ParserDriver::parse(text)`
fn parse(text: &[u8], args: &Arguments) -> Result<grammar::ParsedQuery> {
    grammar::parse(text, args).map_err(|error| match error {
        ParseError::Syntax(error) => {
            let values = [Printable::bytes(text), Printable::bytes(&error.0)];
            error_fmt(QueryError::Syntax, c"Invalid predicate: '%1': %2", &values)
        }
        ParseError::Argument(error) => error,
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

fn error_text(error: QueryError, message: &[u8]) -> Error {
    let (class, code) = match error {
        QueryError::Syntax => (Class::SyntaxError, 3008),
        QueryError::Query => (Class::InvalidQueryError, 1009),
        QueryError::Argument => (Class::InvalidQueryArgError, 3015),
    };
    Error::new(class, code, message)
}

fn error_fmt(error: QueryError, fmt: &CStr, values: &[Printable]) -> Error {
    error_text(error, &format(fmt, values))
}

/// `Printable(get_data_type_name(type))`
fn type_name(data_type: i32) -> Printable<'static> {
    Printable::bytes(crate::table::data_type_name(data_type).to_bytes())
}

/// The name of the class of a table, for a message.
fn class_name(table: &Table) -> Printable<'_> {
    Printable::bytes(get_class_name(table))
}

/// `REALM_ASSERT` in `driver.cpp`.
const DRIVER_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/parser/driver.cpp");

/// `item.get_key()`. An error if the item is not a name.
fn key_of(item: &PathItem) -> Result<&[u8]> {
    let PathItem::Key(key) = item else {
        // C++ makes a string of the index as if it was an address. This is what it does for the index 0.
        let message = b"basic_string: construction from null is not valid";
        return Err(Error::foreign(Class::StdLogicError, message));
    };
    Ok(key)
}

/// `table.get_column_key(name)`
fn column_key(table: &Table, name: &[u8]) -> Option<i64> {
    let column = table.column_key(name);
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
    fn coordinate(&self, argument: &[u8]) -> Result<f64> {
        self.get_coordinate(argument)
    }

    fn path_item(&self, argument: &[u8]) -> Result<PathItem> {
        self.get_path_item(argument)
    }
}
