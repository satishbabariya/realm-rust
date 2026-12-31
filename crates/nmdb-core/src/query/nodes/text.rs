//! The operators of texts and binaries.

use super::Op;
use crate::unicode::{contains_by, skip_table, Folded, SkipTable};

/// A comparison with an operator, where null comes before all others.
pub(super) fn compare(op: Op, a: Option<&[u8]>, b: Option<&[u8]>) -> bool {
    match op {
        Op::Equal => a == b,
        Op::NotEqual => a != b,
        Op::Greater => a > b,
        Op::Less => a < b,
        Op::GreaterEqual => a >= b,
        Op::LessEqual => a <= b,
        _ => false,
    }
}

fn has_at(text: &[u8], start: Option<usize>, is_match: impl FnOnce(&[u8]) -> bool, len: usize) -> bool {
    start.and_then(|start| text.get(start..start + len)).is_some_and(is_match)
}

/// What a condition looks for in a text: a text or null, and the operator.
#[derive(Clone)]
pub(super) struct Pattern {
    op: Op,
    text: Option<Box<[u8]>>,
    /// For the operators that ignore the case.
    folded: Option<Folded>,
    /// For the operators that look for the text everywhere.
    table: Option<Box<SkipTable>>,
}

impl Pattern {
    /// `folded` must be there if the operator ignores the case, and have the length of the text, or be cut off for `LikeIns`.
    pub(super) fn new(op: Op, text: Option<&[u8]>, folded: Option<Folded>) -> Self {
        let table = match (op, &folded) {
            (Op::Contains, _) => Some(skip_table(text.unwrap_or_default())),
            (Op::ContainsIns, Some(folded)) => Some(folded.skip_table()),
            _ => None,
        };
        Pattern { op, text: text.map(Box::from), folded, table: table.map(Box::new) }
    }

    pub(super) fn op(&self) -> Op {
        self.op
    }

    pub(super) fn text(&self) -> Option<&[u8]> {
        self.text.as_deref()
    }

    fn folded(&self) -> &Folded {
        self.folded.as_ref().expect("the operator ignores the case")
    }

    fn table(&self) -> &SkipTable {
        self.table.as_ref().expect("the operator looks for the text everywhere")
    }

    fn equals_ignoring_case(&self, value: Option<&[u8]>) -> bool {
        match (value, self.text()) {
            (Some(value), Some(text)) => value.len() == text.len() && self.folded().equals(value),
            (None, None) => true,
            _ => false,
        }
    }

    /// Whether the operator is true for a value of a column. It must not be one that compares the order.
    pub(super) fn matches(&self, value: Option<&[u8]>) -> bool {
        match self.op {
            Op::Equal => return value == self.text(),
            Op::NotEqual => return value != self.text(),
            Op::EqualIns => return self.equals_ignoring_case(value),
            Op::NotEqualIns => return !self.equals_ignoring_case(value),
            _ => {}
        }
        let has_null = value.is_none() || self.text.is_none();
        let (value, text) = match (value, self.text()) {
            // Only null matches a pattern that is null, and the other way around.
            _ if has_null && matches!(self.op, Op::Like | Op::LikeIns) => return value.is_none() && self.text.is_none(),
            (None, Some(_)) => return false,
            // C++ does not find null in null if it ignores the case.
            (None, None) if self.op == Op::ContainsIns => return false,
            (value, text) => (value.unwrap_or_default(), text.unwrap_or_default()),
        };
        let len = text.len();
        match self.op {
            Op::BeginsWith => value.starts_with(text),
            Op::EndsWith => value.ends_with(text),
            Op::Contains => contains_by(value, text, self.table()),
            Op::Like => crate::string_data::like(value, text, None),
            Op::BeginsWithIns => has_at(value, Some(0), |part| self.folded().equals(part), len),
            Op::EndsWithIns => has_at(value, value.len().checked_sub(len), |part| self.folded().equals(part), len),
            Op::ContainsIns => len == 0 || self.folded().is_in_by(value, self.table()),
            Op::LikeIns => self.folded().is_like(value),
            _ => false,
        }
    }
}
