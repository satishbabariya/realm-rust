//! `min`, `max`, `sum` and `average` of `Results`.

use super::{is_table, Evaluate, Mode, PropertyType, Results, State};
use crate::collection::base::Aggregate;
use crate::db::p_bytes;
use crate::obj::throw_illegal_operation_fmt;
use crate::query::q_exec;
use crate::table::aggregates as table;
use crate::table::objects::get_class_name;
use crate::table::Table;
use crate::table_view as view;
use crate::types::{Mixed, OptMixed};

const COLLECTION_MASK: i64 = 0x3800_0000;
const NULLABLE: i64 = 0x400_0000;

impl Results {
    pub(crate) fn min(&self, column: i64) -> Option<Mixed> {
        self.aggregate(column, Aggregate::Min) // Throws
    }

    pub(crate) fn max(&self, column: i64) -> Option<Mixed> {
        self.aggregate(column, Aggregate::Max) // Throws
    }

    pub(crate) fn sum(&self, column: i64) -> Option<Mixed> {
        self.aggregate(column, Aggregate::Sum) // Throws
    }

    pub(crate) fn average(&self, column: i64) -> Option<Mixed> {
        self.aggregate(column, Aggregate::Avg) // Throws
    }

    /// `None` if there is nothing to aggregate.
    fn aggregate(&self, column: i64, aggregate: Aggregate) -> Option<Mixed> {
        let state = &mut *self.state();
        self.validate_read(); // Throws
        if !is_table(&self.table) && self.collection.is_none() {
            return None;
        }
        self.ensure_up_to_date(state, Evaluate::Normal); // Throws
        let has_values = !self.has_objects(state);
        let result: OptMixed = match state.mode {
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
            Mode::Collection if has_values => self.elements().aggregate(aggregate).into(), // Throws
            Mode::Collection | Mode::Query => self.aggregate_query(state, column, aggregate), // Throws
        };
        if result.engaged {
            return (!result.v.is_null()).then_some(result.v);
        }
        // Name the column and the table that this used: those of the collection, unless it is one of links.
        if has_values {
            let elements = self.elements();
            throw_unsupported(elements.col_key(), elements.table(), aggregate)
        } else {
            throw_unsupported(column, self.table_ref(), aggregate)
        }
    }

    fn aggregate_query(&self, state: &State, column: i64, aggregate: Aggregate) -> OptMixed {
        let query_of_list;
        let query = if state.mode == Mode::Query {
            &state.query
        } else {
            query_of_list = self.do_get_query(state); // Throws
            &query_of_list
        };
        let query = query.as_ptr();
        // SAFETY: this is a query, whose table has the column.
        unsafe {
            match aggregate {
                Aggregate::Min => q_exec::min(query, column, None), // Throws
                Aggregate::Max => q_exec::max(query, column, None), // Throws
                Aggregate::Sum => q_exec::sum(query, column),       // Throws
                Aggregate::Avg => q_exec::avg(query, column, None), // Throws
            }
        }
    }
}

/// `unsupported_operation(column, table, operation)`
#[cold]
fn throw_unsupported(column: i64, table: &Table, aggregate: Aggregate) -> ! {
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
    // SAFETY: the names are in the group until that changes.
    let [class_name, column_name] =
        [get_class_name(table), table.column_name(column)].map(|name| unsafe { name.as_bytes() }.unwrap_or_default());
    throw_illegal_operation_fmt(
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
