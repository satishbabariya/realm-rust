//! `.@size`, `.@type` and the aggregates like `.@max`.

use super::columns::{link_count, unary};
use super::subexpr::{vtable, ExprClass, Subexpr};
use super::*;
use crate::abi::array::vtable_fn;
use crate::parser::syntax::{AggregateOp, PostOp, Property};

/// `TypeOfValue::ObjectLink`
const OBJECT_LINK: i64 = 0x0800;

impl PostOp {
    /// `PostOpNode::visit`
    pub(super) fn apply(&self, property: Subexpr) -> Subexpr {
        let data_type = property.data_type();
        let result = if self.is_size { size_of(property) } else { type_of(property) }; // Throws
        result.unwrap_or_else(|| {
            let fmt = c"Operation '%1' is not supported on property of type '%2'";
            throw_fmt(QueryError::Query, fmt, &[Printable::bytes(&self.name), type_name(data_type)])
        })
    }
}

fn size_of(property: Subexpr) -> Option<Subexpr> {
    if let Some(links) = property.link_column() {
        return Some(link_count(&links)); // Throws
    }
    if let Some(list) = property.cast(ExprClass::ColumnListBase) {
        type Size = unsafe extern "C-unwind" fn(*mut [*mut u8; 2], *mut u8) -> *mut [*mut u8; 2];
        let mut size = [core::ptr::null_mut(); 2];
        // SAFETY: the object is a `ColumnListBase`. Its function returns a `SizeOperator<Int>`, which is a pointer to
        // the vtable and its operand. The new operator takes the operand.
        return Some(unsafe {
            vtable_fn::<Size>(list, 0)(&mut size, list); // Throws
            unary(vtable!("_ZTVN5realm12SizeOperatorIlEE"), Subexpr::from_raw(size[1]))
        });
    }
    let vtable = if property.is(ExprClass::ColumnsString) {
        vtable!("_ZTVN5realm12SizeOperatorINS_10StringDataEEE")
    } else if property.is(ExprClass::ColumnsBinary) {
        vtable!("_ZTVN5realm12SizeOperatorINS_10BinaryDataEEE")
    } else if property.is(ExprClass::ColumnsMixed) {
        vtable!("_ZTVN5realm12SizeOperatorINS_5MixedEEE")
    } else {
        return None;
    };
    // SAFETY: this is the operator for the operand.
    Some(unsafe { unary(vtable, property) })
}

fn type_of(property: Subexpr) -> Option<Subexpr> {
    if property.is(ExprClass::ColumnsMixed) || property.is(ExprClass::ColumnsCollectionMixed) {
        // SAFETY: this is the operator for the operand.
        return Some(unsafe { unary(vtable!("_ZTVN5realm19TypeOfValueOperatorINS_5MixedEEE"), property) });
    }
    if let Some(property) = property.obj_property() {
        let column = property.column.unwrap_or(crate::table::COLKEY_NULL);
        return Some(Subexpr::of_type(crate::query_value::from_col_key(column))); // Throws
    }
    property.is(ExprClass::ColumnsLink).then(|| Subexpr::of_type(OBJECT_LINK))
}

/// `AggrNode::aggregate(property)`
pub(super) fn aggregate(op: AggregateOp, property: &Subexpr) -> Subexpr {
    // The virtual functions for the aggregates have the order of `AggregateOp`.
    let (object, slot) = match property.cast(ExprClass::ColumnListBase) {
        Some(list) => (Some(list), 0x10),
        None => (property.cast(ExprClass::SubColumnBase), 0),
    };
    let result = object.and_then(|object| {
        // SAFETY: the object has these functions.
        unsafe { call_for_expression(object, slot + 8 * op as usize) } // Throws
    });
    result.unwrap_or_else(|| {
        let fmt = c"Cannot use aggregate '%1' for this type of property";
        throw_fmt(QueryError::Query, fmt, &[Printable::bytes(op.text())])
    })
}

/// Calls a virtual function that returns a `std::unique_ptr<Subexpr>`, which can be null.
///
/// # Safety
/// The object must have such a function in this place of its vtable.
pub(super) unsafe fn call_for_expression(object: *mut u8, slot: usize) -> Option<Subexpr> {
    type Function = unsafe extern "C-unwind" fn(*mut *mut u8, *mut u8) -> *mut *mut u8;
    let mut expression = core::ptr::null_mut();
    // SAFETY: same contract.
    unsafe {
        vtable_fn::<Function>(object, slot)(&mut expression, object); // Throws
        (!expression.is_null()).then(|| Subexpr::from_raw(expression))
    }
}

impl Driver<'_> {
    /// `LinkAggrNode::visit`: the aggregate of a property of the linked objects.
    pub(super) fn link_aggregate(&self, property: &mut Property, op: AggregateOp, name: &[u8]) -> Subexpr {
        let (links, chain) = self.property(property); // Throws
        let Some(links) = links.link_column() else {
            let fmt = c"Operation '%1' cannot apply to property '%2' because it is not a list";
            throw_fmt(QueryError::Query, fmt, &[Printable::bytes(op.text()), Printable::bytes(&property.identifier)])
        };
        let name = self.mapping.translate(chain.current_table, name); // Throws
        let column = column_key(chain.current_table, &name).unwrap_or(crate::table::COLKEY_NULL);
        let Some(values) = links.sub_column(column) else {
            let fmt = c"collection aggregate not supported for type '%1'";
            throw_fmt(QueryError::Query, fmt, &[type_name(crate::col_key::col_type(column))])
        };
        aggregate(op, &values) // Throws
    }
}
