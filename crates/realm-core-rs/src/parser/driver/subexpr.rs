//! [`Subexpr`]: an expression of a query, which the driver makes and asks about.

use super::*;
use crate::expr::collection::Collection;
use crate::expr::columns::Columns;
use crate::expr::compare::{Compare, Condition, Constant};
use crate::expr::links::LinkColumns;
use crate::expr::operators::{Arithmetic, Operator};
use crate::expr::{self, Class, ColumnsOf, Comparison};
use crate::parser::syntax::{CompareOp, Quantifier};
use crate::types::Mixed;

/// An expression, which this owns.
pub(super) struct Subexpr(pub(super) Box<dyn expr::Subexpr>);

/// The quantifier as the expressions have it.
pub(super) fn comparison_type(quantifier: Option<Quantifier>) -> Option<Comparison> {
    quantifier.map(|quantifier| match quantifier {
        Quantifier::Any => Comparison::Any,
        Quantifier::All => Comparison::All,
        Quantifier::None => Comparison::None,
    })
}

/// The property of an expression of the class `ObjPropertyBase`.
pub(super) struct ObjProperty {
    pub(super) column: Option<i64>,
    /// Whether it is a property of linked objects.
    pub(super) has_links: bool,
    /// Whether it is an element in the property.
    pub(super) has_path: bool,
}

impl Subexpr {
    pub(super) fn new(expression: impl expr::Subexpr) -> Self {
        Subexpr(Box::new(expression))
    }

    pub(super) fn into_box(self) -> Box<dyn expr::Subexpr> {
        self.0
    }

    // --- The functions of a `Subexpr` ---

    /// `get_type()`
    pub(super) fn data_type(&self) -> i32 {
        self.0.get_type()
    }

    /// `get_mixed()`. A text in it is in the expression.
    pub(super) fn value(&self) -> Mixed {
        if self.values().is_some_and(<[_]>::is_empty) {
            // C++ reads the first value of a list that has none.
            return Mixed::NULL;
        }
        self.0.get_mixed()
    }

    pub(super) fn has_single_value(&self) -> bool {
        self.0.has_single_value()
    }

    pub(super) fn has_multiple_values(&self) -> bool {
        self.0.has_multiple_values()
    }

    pub(super) fn has_constant_evaluation(&self) -> bool {
        self.0.has_constant_evaluation()
    }

    /// `get_comparison_type()`
    pub(super) fn quantifier(&self) -> Option<Quantifier> {
        self.0.get_comparison_type().map(|comparison| match comparison {
            Comparison::Any => Quantifier::Any,
            Comparison::All => Quantifier::All,
            Comparison::None => Quantifier::None,
        })
    }

    /// `description(state)`
    pub(super) fn description(&self) -> Vec<u8> {
        expr::text::with_empty_state(core::ptr::null_mut(), |state| self.0.description(state)) // Throws
    }

    // --- Classes ---

    /// `dynamic_cast<ColumnListBase*>`: a list, set or dictionary.
    pub(super) fn is_column_list(&self) -> bool {
        self.0.as_column_list().is_some()
    }

    /// `dynamic_cast<Value<TypeOfValue>*>`
    pub(super) fn is_type_of_value(&self) -> bool {
        self.0.class() == Class::ValueOfType
    }

    /// `dynamic_cast<ConstantMixedList*>`
    pub(super) fn is_constant_mixed_list(&self) -> bool {
        self.0.class() == Class::ConstantMixedList
    }

    /// `dynamic_cast<Columns<T>*>`, for the `T` of `of`.
    pub(super) fn is_columns(&self, of: ColumnsOf) -> bool {
        self.0.class() == Class::Columns(of)
    }

    /// `dynamic_cast<ColumnsCollection<Mixed>*>`, which `Columns<Lst<Mixed>>` and `Columns<Dictionary>` also are.
    pub(super) fn is_collection_of_mixed(&self) -> bool {
        matches!(
            self.0.class(),
            Class::ColumnsCollectionMixed | Class::Columns(ColumnsOf::ListMixed | ColumnsOf::Dictionary)
        )
    }

    /// `dynamic_cast<const ObjPropertyBase*>(this)`
    pub(super) fn obj_property(&self) -> Option<ObjProperty> {
        let property = self.0.as_property()?;
        let column = property.column_key();
        Some(ObjProperty {
            column: (column != crate::table::COLKEY_NULL).then_some(column),
            has_links: property.link_map().has_links(),
            has_path: property.has_path(),
        })
    }

    /// The values of a constant, or `None` if this is something else.
    pub(super) fn values(&self) -> Option<&[Mixed]> {
        self.0.as_values().map(expr::Values::as_slice)
    }

    pub(super) fn columns_mut(&mut self) -> Option<&mut Columns> {
        self.0.downcast_mut()
    }

    pub(super) fn collection_mut(&mut self) -> Option<&mut Collection> {
        self.0.downcast_mut()
    }

    /// `dynamic_cast<Columns<Link>*>`
    pub(super) fn link_column(&self) -> Option<&LinkColumns> {
        self.0.downcast_ref()
    }
}

// --- Expressions of others ---------------------------------------------------

/// `Query(std::make_unique<Compare<Condition>>(left, right))`, with the condition for the operator. Without case, only
/// these operators have one: `==`, `!=`, `IN` and those for text.
pub(super) fn compare(op: CompareOp, case_sensitive: bool, left: Subexpr, right: Subexpr) -> Query {
    let condition = match (op, case_sensitive) {
        (CompareOp::Equal | CompareOp::In, true) => Condition::Equal,
        (CompareOp::NotEqual, true) => Condition::NotEqual,
        (CompareOp::Equal | CompareOp::In, false) => Condition::EqualIns,
        (CompareOp::NotEqual, false) => Condition::NotEqualIns,
        (CompareOp::Greater, _) => Condition::Greater,
        (CompareOp::Less, _) => Condition::Less,
        (CompareOp::GreaterEqual, _) => Condition::GreaterEqual,
        (CompareOp::LessEqual, _) => Condition::LessEqual,
        (CompareOp::BeginsWith, true) => Condition::BeginsWith,
        (CompareOp::EndsWith, true) => Condition::EndsWith,
        (CompareOp::Contains, true) => Condition::Contains,
        (CompareOp::Like, true) => Condition::Like,
        (CompareOp::BeginsWith, false) => Condition::BeginsWithIns,
        (CompareOp::EndsWith, false) => Condition::EndsWithIns,
        (CompareOp::Contains, false) => Condition::ContainsIns,
        (CompareOp::Like, false) => Condition::LikeIns,
        // C++ returns `Query()`.
        (CompareOp::Text, _) => return Query::default(),
    };
    Query::of_expression(Box::new(Compare::new(condition, left.into_box(), right.into_box()))) // Throws
}

/// `std::make_unique<Operator<Op>>(left, right)`
pub(super) fn operation(op: u8, left: Subexpr, right: Subexpr) -> Subexpr {
    let op = match op {
        b'+' => Arithmetic::Plus,
        b'-' => Arithmetic::Minus,
        b'*' => Arithmetic::Mul,
        b'/' => Arithmetic::Div,
        _ => unreachable!("the grammar has no other operator"),
    };
    Subexpr::new(Operator::new(op, left.into_box(), right.into_box())) // Throws
}

/// `TrueExpression` or `FalseExpression`
pub(super) fn true_or_false(value: bool) -> Query {
    Query::of_expression(Box::new(Constant::new(value))) // Throws
}
