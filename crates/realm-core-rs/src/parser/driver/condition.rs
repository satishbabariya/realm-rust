//! The conditions of a query: `QueryNode::visit` for all of its classes.

use super::aggregates::aggregate;
use super::subexpr::{compare, operation, true_or_false, ExprClass, Subexpr};
use super::values::ValueKind;
use super::*;
use crate::col_key::col_type;
use crate::error::attempt;
use crate::mixed::data_types_are_comparable;
use crate::obj::{mixed_key, NULL_KEY};
use crate::parser::syntax::{CompareOp, Comparison, Condition, ConditionId, Expr, ExprId, Quantifier};
use crate::query::q_build::{self, C, V};
use crate::query_engine::CxxVec;
use crate::types::{data_type, Mixed, ObjLink, TableRef};

const INT: i32 = data_type::INT;

/// `DataType::is_valid()`
fn is_valid_type(data_type: i32) -> bool {
    matches!(data_type, INT | data_type::BOOL | TYPE_MIXED | data_type::LINK)
        || matches!(data_type, data_type::STRING | data_type::BINARY | data_type::TIMESTAMP)
        || matches!(data_type, data_type::FLOAT | data_type::DOUBLE | data_type::DECIMAL)
        || matches!(data_type, data_type::OBJECT_ID | data_type::TYPED_LINK | data_type::UUID)
}

/// `Mixed::is_numeric(type)`
pub(super) fn is_numeric(data_type: i32) -> bool {
    matches!(data_type, INT | data_type::FLOAT | data_type::DOUBLE | data_type::DECIMAL | TYPE_MIXED)
}

fn are_not_comparable(left: i32, right: i32) -> bool {
    !is_valid_type(left) || !is_valid_type(right) || !data_types_are_comparable(left, right)
}

fn throw_not_comparable(left: i32, right: i32) -> ! {
    let fmt = c"Unsupported comparison between type '%1' and type '%2'";
    throw_fmt(QueryError::Query, fmt, &[type_name(left), type_name(right)])
}

/// A limit of BETWEEN for a property with integers or timestamps.
///
/// C++ takes the bits of the value for one of that type. This does so for numbers too, but the bits of a text are an address,
/// and those of null are what was in the memory before.
fn limit(limit: &Subexpr, property_type: i32) -> Mixed {
    let value = limit.value();
    if value.is_null() {
        crate::throw::throw_invalid_argument(b"'from' or 'to' must not be null");
    }
    let value_type = value.data_type();
    if matches!(value_type, data_type::STRING | data_type::BINARY) {
        throw_not_comparable(property_type, value_type);
    }
    value
}

fn verify_only_string_types(data_type: i32, op: &[u8]) {
    if !matches!(data_type, data_type::STRING | data_type::BINARY | TYPE_MIXED) {
        let fmt = c"Unsupported comparison operator '%1' against type '%2', right side must be a string or binary type";
        throw_fmt(QueryError::Query, fmt, &[Printable::bytes(op), type_name(data_type)]);
    }
}

/// Throws an error with the descriptions of the expressions.
fn throw_for<const N: usize>(error: QueryError, fmt: &CStr, expressions: [&Subexpr; N]) -> ! {
    let descriptions = expressions.map(Subexpr::description); // Throws
    throw_fmt(error, fmt, &descriptions.each_ref().map(|text| Printable::bytes(text)))
}

fn verify_conditions(left: &Subexpr, right: &Subexpr) {
    if left.is(ExprClass::ColumnListBase) && right.is(ExprClass::ColumnListBase) {
        let fmt = c"Ordered comparison between two primitive lists is not implemented yet ('%1' and '%2')";
        throw_for(QueryError::Query, fmt, [left, right]);
    }
    if left.is(ExprClass::ValueOfType) && right.is(ExprClass::ValueOfType) {
        let fmt = c"Comparison between two constants is not supported ('%1' and '%2')";
        throw_for(QueryError::Query, fmt, [left, right]);
    }
    if left.is(ExprClass::ColumnsLink) && left.has_multiple_values() && is_null(right) {
        throw_for(QueryError::Query, c"Cannot compare linklist ('%1') with NULL", [left]);
    }
}

fn is_null(expression: &Subexpr) -> bool {
    expression.has_single_value() && expression.value().is_null()
}

/// Whether the comparison is for any of the values, or for the only one.
fn is_any(quantifier: Option<Quantifier>) -> bool {
    quantifier.is_none_or(|quantifier| quantifier == Quantifier::Any)
}

/// The column, if the condition `left op right` can be one for a property of the table and a value of this type.
fn simple_column(left: &Subexpr, right: &Subexpr) -> Option<i64> {
    let left_type = left.data_type();
    if !right.has_single_value() || left_type != right.data_type() && left_type != TYPE_MIXED {
        return None;
    }
    let property = left.obj_property()?;
    property.column.filter(|_| !property.has_links && !property.has_path)
}

/// The name of an object for a message: `print_pretty_objlink(link, group)`
pub(super) fn describe_link(link: ObjLink, group: &crate::group::Group) -> Vec<u8> {
    if !link.truthy() {
        return b"NULL".to_vec();
    }
    let describe = || {
        let table = group.table_ref(link.table); // Throws
        if table == TableRef::NULL {
            return b"link to an invalid table".to_vec();
        }
        // SAFETY: the table is in the group.
        let table = unsafe { Table::from_ref(&table) };
        let object = table.clusters.get(link.key); // Throws
        let mut primary_key = Mixed::NULL;
        // SAFETY: the object is in the table.
        unsafe { crate::obj::get_primary_key(&mut primary_key, &object) }; // Throws
        format(c"'%1' with primary key '%2'", &[class_name(table), Printable::Value(&primary_key)])
    };
    attempt(describe).unwrap_or_else(|_| b"invalid link".to_vec())
}

impl Driver<'_> {
    /// `QueryNode::visit`
    pub(super) fn condition(&mut self, id: ConditionId) -> Query {
        let mut condition = self.tree.take_condition(id);
        let query = match &mut condition {
            Condition::Taken => unreachable!("a condition is not in itself"),
            Condition::TrueOrFalse(value) => {
                let mut query = self.query();
                query.and_query(&mut true_or_false(*value)); // Throws
                query
            }
            Condition::Not(child) => {
                let mut query = self.query();
                query.not();
                query.and_query(&mut self.condition(*child)); // Throws
                query.clone() // Throws
            }
            Condition::And(children) => {
                let mut query = self.query();
                for &mut child in children {
                    query.and_query(&mut self.condition(child)); // Throws
                }
                query
            }
            Condition::Or(children) => {
                let mut query = self.query();
                query.group();
                for &mut child in children {
                    query.or();
                    query.and_query(&mut self.condition(child)); // Throws
                }
                query.end_group();
                query
            }
            Condition::Equality(comparison) => self.equality(comparison), // Throws
            Condition::Relational(comparison) => self.relational(comparison), // Throws
            Condition::StringOp(comparison) => self.string_op(comparison), // Throws
            Condition::Between { property, limits } => self.between(*property, *limits), // Throws
            Condition::GeoWithin { property, area } => self.geo_within(property, area), // Throws
        };
        self.tree.put_condition(id, condition);
        query
    }

    /// `m_base_table->where()`
    fn query(&self) -> Query {
        Query::of_table(self.base_table.own_ref()) // Throws
    }

    /// A query with what `add` does. C++ returns a copy of it.
    fn with(&self, add: impl FnOnce(*mut u8)) -> Query {
        let mut query = self.query();
        add((&raw mut query).cast()); // Throws
        query.clone() // Throws
    }

    /// `column op value`
    ///
    /// # Safety
    /// A text in the value must be readable.
    unsafe fn simple(&self, column: i64, condition: C, value: V) -> Query {
        self.with(|query| {
            let (condition, value) = match (condition, value) {
                // The integers have only these two conditions.
                (C::GreaterEqual, V::Int(i64::MIN)) | (C::LessEqual, V::Int(i64::MAX)) => return,
                (C::GreaterEqual, V::Int(value)) => (C::Greater, V::Int(value - 1)),
                (C::LessEqual, V::Int(value)) => (C::Less, V::Int(value + 1)),
                other => other,
            };
            // SAFETY: same contract. The query has a table.
            unsafe { q_build::add_condition(query, column, condition, value) }; // Throws
        })
    }

    // --- Expressions ---

    /// `ExpressionNode::visit(driver, hint)`: the expression for a value. A constant gets the type `hint`, if it can.
    fn expr(&mut self, id: ExprId, hint: i32) -> Subexpr {
        let mut expr = self.tree.take_expr(id);
        let expression = match &mut expr {
            Expr::Taken => unreachable!("an expression is not in itself"),
            Expr::Constant(constant) => self.constant(constant, hint), // Throws
            Expr::List(list) => self.list(list, hint), // Throws
            Expr::Property(property) => self.property(property).0, // Throws
            Expr::ListAggregate { property, op } => aggregate(*op, &self.property(property).0), // Throws
            Expr::LinkAggregate { property, op, name } => self.link_aggregate(property, *op, name), // Throws
            Expr::Subquery { property, variable, condition } => self.subquery(property, variable, *condition), // Throws
            Expr::Operation { op, left, right } => self.operation(*op, *left, *right, hint), // Throws
        };
        self.tree.put_expr(id, expr);
        expression
    }

    /// The two expressions. If one of them is constant, it gets the type of the other one.
    fn exprs(&mut self, left: ExprId, right: ExprId) -> (Subexpr, Subexpr) {
        if self.tree.is_constant(right) {
            let left = self.expr(left, INT); // Throws
            let right = self.expr(right, left.data_type()); // Throws
            (left, right)
        } else {
            let hint = self.tree.is_constant(left);
            let right = self.expr(right, INT); // Throws
            let left = self.expr(left, if hint { right.data_type() } else { INT }); // Throws
            (left, right)
        }
    }

    /// `OperationNode::visit`
    fn operation(&mut self, op: u8, left: ExprId, right: ExprId, hint: i32) -> Subexpr {
        let tree = &self.tree;
        let are_constant = tree.is_constant(left) && tree.is_constant(right);
        if are_constant && !tree.is_list(left) && !tree.is_list(right) {
            let right = self.expr(right, hint); // Throws
            let left = self.expr(left, hint); // Throws
            let compute = match op {
                b'+' => crate::mixed::add,
                b'-' => crate::mixed::sub,
                b'*' => crate::mixed::mul,
                _ => crate::mixed::div,
            };
            let result = compute(&left.value(), &right.value());
            return Subexpr::of_values(ValueKind::Mixed, false, &[result], None); // Throws
        }
        let (left, right) = self.exprs(left, right); // Throws
        if !is_numeric(left.data_type()) || !is_numeric(right.data_type()) {
            let (left, right) = (left.description(), right.description()); // Throws
            let values = [Printable::bytes(core::slice::from_ref(&op)), Printable::bytes(&left), Printable::bytes(&right)];
            throw_fmt(QueryError::Argument, c"Cannot perform '%1' operation on '%2' and '%3'", &values);
        }
        operation(op, left, right) // Throws
    }

    // --- Comparisons ---

    /// `ParserDriver::cmp(values)`
    fn sides(&mut self, comparison: &Comparison) -> (Subexpr, Subexpr) {
        let &Comparison { left, right, .. } = comparison;
        let is_right_constant = self.tree.is_constant(right);
        if is_right_constant && self.tree.is_constant(left) {
            throw_text(QueryError::Query, b"Cannot compare two constants");
        }
        let (left, right) = self.exprs(left, right); // Throws
        if is_right_constant {
            verify_conditions(&left, &right); // Throws
        } else {
            verify_conditions(&right, &left); // Throws
        }
        (left, right)
    }

    /// If `links` are links, makes keys of the table that they lead to out of all links in `values`.
    fn with_keys(&self, links: &Subexpr, values: Subexpr) -> Subexpr {
        let (Some(links), Some(constants)) = (links.link_column(), values.values()) else { return values };
        let target = links.target_table(); // Throws
        let key_of = |value: &Mixed| {
            let link = match value.data_type() {
                _ if value.is_null() => return Mixed::NULL,
                data_type::LINK => return *value,
                data_type::TYPED_LINK => value.link(),
                other => {
                    let fmt = c"Unsupported comparison between '%1' and type '%2'";
                    throw_fmt(QueryError::Query, fmt, &[Printable::bytes(&links.description()), type_name(other)])
                }
            };
            if link.table != target.key() {
                let (links, object) = (links.description(), describe_link(link, self.group())); // Throws
                let fmt = c"The relationship '%1' which links to type '%2' cannot be compared to an argument of type %3";
                let values = [Printable::bytes(&links), class_name(target), Printable::bytes(&object)];
                throw_fmt(QueryError::Argument, fmt, &values)
            }
            mixed_key(link.key)
        };
        let keys: Vec<Mixed> = constants.iter().map(key_of).collect(); // Throws
        Subexpr::of_values(ValueKind::ObjKey, values.has_multiple_values(), &keys, values.quantifier()) // Throws
    }

    /// `EqualityNode::visit`
    fn equality(&mut self, comparison: &Comparison) -> Query {
        let &Comparison { op, case_sensitive, .. } = comparison;
        let (mut left, mut right) = self.sides(comparison); // Throws
        if left.data_type() == data_type::LINK && right.has_constant_evaluation() {
            right = self.with_keys(&left, right); // Throws
        }
        if right.data_type() == data_type::LINK && left.has_constant_evaluation() {
            left = self.with_keys(&right, left); // Throws
        }
        let (left_type, right_type) = (left.data_type(), right.data_type());

        if is_valid_type(left_type) && is_valid_type(right_type) && are_not_comparable(left_type, right_type) {
            throw_not_comparable(left_type, right_type);
        }
        if (left_type == TYPE_OF_VALUE) != (right_type == TYPE_OF_VALUE) {
            let fmt = c"Unsupported comparison between @type and raw value: '%1' and '%2'";
            throw_fmt(QueryError::Argument, fmt, &[type_name(left_type), type_name(right_type)]);
        }
        if op == CompareOp::In && !right.has_multiple_values() {
            let fmt = c"The keypath following 'IN' must contain a list. Found '%1'";
            throw_for(QueryError::Argument, fmt, [&right]);
        }
        if let Some(query) = self.in_list(op, &left, &right) {
            return query;
        }
        if left_type == data_type::LINK && left_type == right_type && right.has_constant_evaluation() {
            if let Some(query) = self.links_to(op, &left, &right) {
                return query;
            }
        } else if let Some(column) = simple_column(&left, &right) {
            let value = right.value();
            let is_text = matches!(left_type, data_type::STRING | data_type::BINARY | TYPE_MIXED);
            let condition = match (op == CompareOp::NotEqual, is_text && !case_sensitive && !value.is_null()) {
                (false, false) => C::Equal,
                (false, true) => C::EqualIns,
                (true, false) => C::NotEqual,
                (true, true) => C::NotEqualIns,
            };
            let value = if value.is_null() { Some(V::Null) } else { V::of_mixed(left_type, &value) };
            if let Some(value) = value {
                // SAFETY: a text is in the expression.
                return unsafe { self.simple(column, condition, value) }; // Throws
            }
        }
        if !case_sensitive {
            verify_only_string_types(right_type, &[op.text(), b"[c]"].concat()); // Throws
        }
        compare(op, case_sensitive, left, right) // Throws
    }

    /// `property IN list`, for a property of the table.
    fn in_list(&self, op: CompareOp, left: &Subexpr, right: &Subexpr) -> Option<Query> {
        let is_list = right.is(ExprClass::ConstantMixedList) && is_any(right.quantifier());
        if op == CompareOp::NotEqual || !is_list {
            return None;
        }
        let values = right.values().filter(|values| !values.is_empty())?;
        let property = left.obj_property().filter(|property| !property.has_links)?;
        let column = property.column.filter(|&column| !is_collection(column) && col_type(column) != TYPE_MIXED)?;
        let range = values.as_ptr_range();
        // SAFETY: the query has a table. The values are alive, and so is their text, which is in the expression.
        Some(self.with(|query| unsafe { _ = q_build::query_in(query, column, range.start, range.end) })) // Throws
    }

    /// `link == key` and `link != key`, for a link of the table.
    fn links_to(&self, op: CompareOp, left: &Subexpr, right: &Subexpr) -> Option<Query> {
        let column = left.link_column()?.single_link().filter(|_| is_any(left.quantifier()))?;
        let add = match op {
            CompareOp::Equal => q_build::links_to,
            CompareOp::NotEqual => q_build::not_links_to,
            _ => return None,
        };
        let key_of = |value: &Mixed| if value.is_null() { NULL_KEY } else { value.int_val() };
        let mut keys: Vec<i64> = right.values()?.iter().map(key_of).collect();
        if op == CompareOp::NotEqual && keys.is_empty() {
            // C++ reads the first key.
            return None;
        }
        let range = keys.as_mut_ptr_range();
        let (begin, end) = (range.start.cast(), range.end.cast());
        let keys = CxxVec::<8> { begin, end, cap: end };
        // SAFETY: the query has a table, and copies the keys.
        Some(self.with(|query| unsafe { _ = add(query, column, &keys) })) // Throws
    }

    /// `RelationalNode::visit`
    fn relational(&mut self, comparison: &Comparison) -> Query {
        let op = comparison.op;
        let (left, right) = self.sides(comparison); // Throws
        let (left_type, right_type) = (left.data_type(), right.data_type());
        if left_type == data_type::LINK || left_type == TYPE_OF_VALUE {
            let fmt = c"Unsupported operator %1 in query. Only equal (==) and not equal (!=) are supported for this type.";
            throw_fmt(QueryError::Query, fmt, &[Printable::bytes(op.text())]);
        }
        if !is_null(&left) && !is_null(&right) && are_not_comparable(left_type, right_type) {
            throw_not_comparable(left_type, right_type);
        }
        let is_simple = !matches!(left_type, data_type::BOOL | data_type::BINARY);
        if let Some(column) = simple_column(&left, &right).filter(|_| is_simple) {
            let condition = match op {
                CompareOp::Greater => C::Greater,
                CompareOp::Less => C::Less,
                CompareOp::GreaterEqual => C::GreaterEqual,
                _ => C::LessEqual,
            };
            if let Some(value) = V::of_mixed(left_type, &right.value()) {
                // SAFETY: a text is in the expression.
                return unsafe { self.simple(column, condition, value) }; // Throws
            }
        }
        compare(op, true, left, right) // Throws
    }

    /// `StringOpsNode::visit`
    fn string_op(&mut self, comparison: &Comparison) -> Query {
        let &Comparison { op, case_sensitive, .. } = comparison;
        let (left, right) = self.sides(comparison); // Throws
        let right_type = right.data_type();
        verify_only_string_types(right_type, op.text()); // Throws

        if let Some(column) = simple_column(&left, &right) {
            let text = right.value().get_string();
            let value = match right_type {
                data_type::STRING => Some(V::Str(text)),
                data_type::BINARY => Some(V::Bin(text)),
                _ => None,
            };
            let condition = match (op, case_sensitive) {
                (CompareOp::BeginsWith, true) => Some(C::BeginsWith),
                (CompareOp::BeginsWith, false) => Some(C::BeginsWithIns),
                (CompareOp::EndsWith, true) => Some(C::EndsWith),
                (CompareOp::EndsWith, false) => Some(C::EndsWithIns),
                (CompareOp::Contains, true) => Some(C::Contains),
                (CompareOp::Contains, false) => Some(C::ContainsIns),
                (CompareOp::Like, true) => Some(C::Like),
                (CompareOp::Like, false) => Some(C::LikeIns),
                _ => None,
            };
            if let (Some(condition), Some(value)) = (condition, value) {
                // SAFETY: the text is in the expression.
                return unsafe { self.simple(column, condition, value) }; // Throws
            }
            if op == CompareOp::Text && right_type == data_type::STRING {
                // SAFETY: the query has a table, and the text is in the expression.
                return self.with(|query| unsafe { _ = q_build::fulltext(query, column, text) }); // Throws
            }
        }
        if op == CompareOp::Text && case_sensitive {
            return left.fulltext(&right); // Throws
        }
        // The pattern is the left operand of these conditions.
        compare(op, case_sensitive, right, left) // Throws
    }

    /// `BetweenNode::visit`
    ///
    /// As in C++, this visits the property up to four times.
    fn between(&mut self, property: ExprId, limits: Option<[ExprId; 2]>) -> Query {
        let Some([min, max]) = limits else {
            throw_text(QueryError::Query, b"Operator 'BETWEEN' requires list with 2 elements.")
        };
        let is_list = self.expr(property, INT).is(ExprClass::ColumnListBase); // Throws
        if is_list && self.tree.quantifier(property) != Some(Quantifier::All) {
            let message = b"Only 'ALL' supported for operator 'BETWEEN' when applied to lists.";
            throw_text(QueryError::Query, message);
        }

        let mut query = self.query(); // Throws
        let expression = self.expr(property, INT); // Throws
        let data_type = expression.data_type();
        if let Some(property) = expression.obj_property().filter(|property| !property.has_links) {
            let column = property.column.unwrap_or(crate::table::COLKEY_NULL);
            if matches!(data_type, INT | data_type::TIMESTAMP) {
                let (min, max) = (self.expr(min, data_type), self.expr(max, data_type)); // Throws
                let (min, max) = (limit(&min, data_type), limit(&max, data_type)); // Throws
                let query_ptr = (&raw mut query).cast();
                // SAFETY: the query has a table with the column.
                unsafe {
                    if data_type == INT {
                        q_build::between_long(query_ptr, column, min.int_val(), max.int_val()); // Throws
                    } else {
                        let (min, max) = (q_build::mixed_ts(&min), q_build::mixed_ts(&max));
                        q_build::between_ts(query_ptr, column, min, max); // Throws
                    }
                }
                return query;
            }
        }
        for (op, right) in [(CompareOp::GreaterEqual, min), (CompareOp::LessEqual, max)] {
            let comparison = Comparison { left: property, op, right, case_sensitive: true };
            query.and_query(&mut self.relational(&comparison)); // Throws
        }
        query
    }
}
