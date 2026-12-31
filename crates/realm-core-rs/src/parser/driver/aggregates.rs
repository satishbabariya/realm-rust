//! `.@size`, `.@type` and the aggregates like `.@max`.

use super::columns::link_count;
use super::subexpr::Subexpr;
use super::*;
use crate::expr::operators::{SizeOf, SizeOperator, TypeOfValueOperator};
use crate::expr::ColumnsOf;
use crate::parser::syntax::{AggregateOp, PostOp, Property};

/// `TypeOfValue::ObjectLink`
const OBJECT_LINK: i64 = 0x0800;

impl PostOp {
    /// `PostOpNode::visit`
    pub(super) fn apply(&self, property: Subexpr) -> Result<Subexpr> {
        let data_type = property.data_type();
        let result = if self.is_size { size_of(property) } else { type_of(property) }; // Throws
        result.ok_or_else(|| {
            let fmt = c"Operation '%1' is not supported on property of type '%2'";
            error_fmt(QueryError::Query, fmt, &[Printable::bytes(&self.name), type_name(data_type)])
        })
    }
}

fn size_of(property: Subexpr) -> Option<Subexpr> {
    if let Some(links) = property.link_column() {
        return Some(link_count(links)); // Throws
    }
    if let Some(list) = property.0.as_column_list() {
        return Some(Subexpr(list.size())); // Throws
    }
    let of = if property.is_columns(ColumnsOf::String) || property.is_columns(ColumnsOf::Binary) {
        SizeOf::Data
    } else if property.is_columns(ColumnsOf::Mixed) {
        SizeOf::Mixed
    } else {
        return None;
    };
    Some(Subexpr::new(SizeOperator::new(of, property.into_box())))
}

fn type_of(property: Subexpr) -> Option<Subexpr> {
    if property.is_columns(ColumnsOf::Mixed) || property.is_collection_of_mixed() {
        return Some(Subexpr::new(TypeOfValueOperator::new(property.into_box())));
    }
    if let Some(property) = property.obj_property() {
        let column = property.column.unwrap_or(crate::table::COLKEY_NULL);
        return Some(Subexpr::of_type(crate::query_value::from_col_key(column))); // Throws
    }
    property.is_columns(ColumnsOf::Link).then(|| Subexpr::of_type(OBJECT_LINK))
}

/// `AggrNode::aggregate(property)`
pub(super) fn aggregate(op: AggregateOp, property: &Subexpr) -> Result<Subexpr> {
    let result = if let Some(list) = property.0.as_column_list() {
        match op {
            AggregateOp::Max => list.max_of(),
            AggregateOp::Min => list.min_of(),
            AggregateOp::Sum => list.sum_of(),
            AggregateOp::Avg => list.avg_of(),
        }
    } else if let Some(sub) = property.0.as_sub_columns() {
        match op {
            AggregateOp::Max => sub.max_of(),
            AggregateOp::Min => sub.min_of(),
            AggregateOp::Sum => sub.sum_of(),
            AggregateOp::Avg => sub.avg_of(),
        }
    } else {
        None
    }; // Throws
    result.map(Subexpr).ok_or_else(|| {
        let fmt = c"Cannot use aggregate '%1' for this type of property";
        error_fmt(QueryError::Query, fmt, &[Printable::bytes(op.text())])
    })
}

impl Driver<'_> {
    /// `LinkAggrNode::visit`: the aggregate of a property of the linked objects.
    pub(super) fn link_aggregate(&self, property: &mut Property, op: AggregateOp, name: &[u8]) -> Result<Subexpr> {
        let (links, chain) = self.property(property)?;
        let Some(links) = links.link_column() else {
            let fmt = c"Operation '%1' cannot apply to property '%2' because it is not a list";
            return Err(error_fmt(
                QueryError::Query,
                fmt,
                &[Printable::bytes(op.text()), Printable::bytes(&property.identifier)],
            ));
        };
        let name = self.mapping.translate(chain.current_table, name)?;
        let column = column_key(chain.current_table, &name).unwrap_or(crate::table::COLKEY_NULL);
        let Some(values) = links.sub_column(column) else {
            let fmt = c"collection aggregate not supported for type '%1'";
            return Err(error_fmt(QueryError::Query, fmt, &[type_name(crate::col_key::col_type(column))]));
        };
        aggregate(op, &values)
    }
}
