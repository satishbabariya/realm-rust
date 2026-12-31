//! `min`, `max`, `sum` and `average` of `Results`.

use super::{is_table, Evaluate, Mode, PropertyType, Results, State};
use crate::collection::base::Aggregate;
use crate::db::p_bytes;
use crate::error::Error;
use crate::error_codes::code;
use crate::table::aggregates::{self as table, Extreme};
use crate::table::objects::get_class_name;
use crate::table::Table;
use crate::table_view as view;
use crate::throw::{error_format, Class};
use crate::types::Mixed;

const COLLECTION_MASK: i64 = 0x3800_0000;
const NULLABLE: i64 = 0x400_0000;

impl Results {
    pub(crate) fn min(&self, column: i64) -> Result<Option<Mixed<'_>>, Error> {
        self.aggregate(column, Aggregate::Min) // Throws
    }

    pub(crate) fn max(&self, column: i64) -> Result<Option<Mixed<'_>>, Error> {
        self.aggregate(column, Aggregate::Max) // Throws
    }

    pub(crate) fn sum(&self, column: i64) -> Result<Option<Mixed<'_>>, Error> {
        self.aggregate(column, Aggregate::Sum) // Throws
    }

    pub(crate) fn average(&self, column: i64) -> Result<Option<Mixed<'_>>, Error> {
        self.aggregate(column, Aggregate::Avg) // Throws
    }

    /// `None` if there is nothing to aggregate.
    fn aggregate(&self, column: i64, aggregate: Aggregate) -> Result<Option<Mixed<'_>>, Error> {
        let state = &mut *self.state();
        self.validate_read(); // Throws
        if !is_table(&self.table) && self.collection.is_none() {
            return Ok(None);
        }
        self.ensure_up_to_date(state, Evaluate::Normal); // Throws
        let has_values = !self.has_objects(state);
        let result = match state.mode {
            Mode::Empty | Mode::View => match aggregate {
                Aggregate::Min => view::min(&state.view, column, None), // Throws
                Aggregate::Max => view::max(&state.view, column, None), // Throws
                Aggregate::Sum => view::sum(&state.view, column),       // Throws
                Aggregate::Avg => view::avg(&state.view, column, None), // Throws
            },
            Mode::Table => match aggregate {
                Aggregate::Min => table::min(self.table_ref(), column, None), // Throws
                Aggregate::Max => table::max(self.table_ref(), column, None), // Throws
                Aggregate::Sum => table::sum(self.table_ref(), column),       // Throws
                Aggregate::Avg => table::avg(self.table_ref(), column, None), // Throws
            },
            Mode::Collection if has_values => self.elements().aggregate(aggregate), // Throws
            Mode::Collection | Mode::Query => self.aggregate_query(state, column, aggregate), // Throws
        };
        if let Some(result) = result {
            // SAFETY: the data is in the file, and not in the state, which this has locked. It stays there until the next change.
            return Ok((!result.is_null()).then_some(unsafe { result.outliving() }));
        }
        // Name the column and the table that this used: those of the collection, unless it is one of links.
        if has_values {
            let elements = self.elements();
            Err(unsupported(elements.col_key(), elements.table(), aggregate))
        } else {
            Err(unsupported(column, self.table_ref(), aggregate))
        }
    }

    fn aggregate_query<'s>(&self, state: &'s State, column: i64, aggregate: Aggregate) -> Option<Mixed<'s>> {
        let query_of_list;
        let query = if state.mode == Mode::Query {
            &state.query
        } else {
            query_of_list = self.do_get_query(state); // Throws
            &query_of_list
        };
        let result = match aggregate {
            Aggregate::Min => query.extreme(column, Extreme::Min), // Throws
            Aggregate::Max => query.extreme(column, Extreme::Max), // Throws
            Aggregate::Sum => query.sum(column),                   // Throws
            Aggregate::Avg => query.avg(column),                   // Throws
        };
        // SAFETY: the data of a value is in the file, not in the query.
        result.map(|value| unsafe { value.outliving() })
    }
}

/// `unsupported_operation(column, table, operation)`
#[cold]
fn unsupported(column: i64, table: &Table, aggregate: Aggregate) -> Error {
    let ty = PropertyType::of_column(column);
    let operation: &[u8] = match aggregate {
        Aggregate::Min => b"min",
        Aggregate::Max => b"max",
        Aggregate::Sum => b"sum",
        Aggregate::Avg => b"average",
    };
    let collection: &[u8] = if column & COLLECTION_MASK == 0 {
        b"property"
    } else if ty.is_array() {
        b"list"
    } else if ty.is_set() {
        b"set"
    } else {
        b"dictionary"
    };
    let nullable: &[u8] = if column & NULLABLE != 0 { b"?" } else { b"" };
    let (class_name, column_name) = (get_class_name(table), table.column_name(column));
    error_format(
        Class::IllegalOperation,
        code::IllegalOperation,
        c"Operation '%1' not supported for %2%3 %4 '%5.%6'",
        &[
            p_bytes(operation),
            p_bytes(PropertyType(ty.0 & !PropertyType::COLLECTION).name().as_bytes()),
            p_bytes(nullable),
            p_bytes(collection),
            p_bytes(class_name),
            p_bytes(column_name),
        ],
    )
}
