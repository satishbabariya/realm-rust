//! The operators of the conditions (`query_conditions.hpp`).

use crate::query::cond::Cmp;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Op {
    Equal,
    NotEqual,
    Greater,
    Less,
    GreaterEqual,
    LessEqual,
    EqualIns,
    NotEqualIns,
    BeginsWith,
    BeginsWithIns,
    EndsWith,
    EndsWithIns,
    Contains,
    ContainsIns,
    Like,
    LikeIns,
}

impl Op {
    /// `description()`
    pub(crate) fn text(self) -> &'static [u8] {
        match self {
            Op::Equal => b"==",
            Op::NotEqual => b"!=",
            Op::Greater => b">",
            Op::Less => b"<",
            Op::GreaterEqual => b">=",
            Op::LessEqual => b"<=",
            Op::EqualIns => b"==[c]",
            Op::NotEqualIns => b"!=[c]",
            Op::BeginsWith => b"BEGINSWITH",
            Op::BeginsWithIns => b"BEGINSWITH[c]",
            Op::EndsWith => b"ENDSWITH",
            Op::EndsWithIns => b"ENDSWITH[c]",
            Op::Contains => b"CONTAINS",
            Op::ContainsIns => b"CONTAINS[c]",
            Op::Like => b"LIKE",
            Op::LikeIns => b"LIKE[c]",
        }
    }

    /// The end of the name of a C++ class with this operator as its argument.
    pub(super) fn class_name(self) -> &'static str {
        match self {
            Op::Equal => "5EqualE",
            Op::NotEqual => "8NotEqualE",
            Op::Greater => "7GreaterE",
            Op::Less => "4LessE",
            Op::GreaterEqual => "12GreaterEqualE",
            Op::LessEqual => "9LessEqualE",
            Op::EqualIns => "8EqualInsE",
            Op::NotEqualIns => "11NotEqualInsE",
            Op::BeginsWith => "10BeginsWithE",
            Op::BeginsWithIns => "13BeginsWithInsE",
            Op::EndsWith => "8EndsWithE",
            Op::EndsWithIns => "11EndsWithInsE",
            Op::Contains => "8ContainsE",
            Op::ContainsIns => "11ContainsInsE",
            Op::Like => "4LikeE",
            Op::LikeIns => "7LikeInsE",
        }
    }

    pub(super) fn ignores_case(self) -> bool {
        matches!(self, Op::EqualIns | Op::NotEqualIns | Op::BeginsWithIns | Op::EndsWithIns | Op::ContainsIns | Op::LikeIns)
    }

    /// Whether the operator compares the order of two values.
    pub(crate) fn is_comparison(self) -> bool {
        matches!(self, Op::Equal | Op::NotEqual | Op::Greater | Op::Less | Op::GreaterEqual | Op::LessEqual)
    }
}

pub(super) fn equal<T: Cmp>(a: &Option<T>, b: &Option<T>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.eq(b),
        (None, None) => true,
        _ => false,
    }
}

pub(super) fn not_equal<T: Cmp>(a: &Option<T>, b: &Option<T>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.ne(b),
        (None, None) => false,
        _ => true,
    }
}

pub(super) fn greater<T: Cmp>(a: &Option<T>, b: &Option<T>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a.gt(b))
}

pub(super) fn less<T: Cmp>(a: &Option<T>, b: &Option<T>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a.lt(b))
}

pub(super) fn greater_equal<T: Cmp>(a: &Option<T>, b: &Option<T>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.ge(b),
        (None, None) => true,
        _ => false,
    }
}

pub(super) fn less_equal<T: Cmp>(a: &Option<T>, b: &Option<T>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.le(b),
        (None, None) => true,
        _ => false,
    }
}

/// Evaluates an expression with the function that compares two optional values with this operator. The expression is there once
/// for each operator, so the loop in it does not look at the operator. The other operators are never true for such values.
macro_rules! with_comparison {
    ($op:expr, $compare:ident => $found:expr, else $none:expr) => {
        match $op {
            Op::Equal => { let $compare = $crate::query::nodes::op::equal; $found }
            Op::NotEqual => { let $compare = $crate::query::nodes::op::not_equal; $found }
            Op::Greater => { let $compare = $crate::query::nodes::op::greater; $found }
            Op::Less => { let $compare = $crate::query::nodes::op::less; $found }
            Op::GreaterEqual => { let $compare = $crate::query::nodes::op::greater_equal; $found }
            Op::LessEqual => { let $compare = $crate::query::nodes::op::less_equal; $found }
            _ => $none,
        }
    };
}
pub(super) use with_comparison;
