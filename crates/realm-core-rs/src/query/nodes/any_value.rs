//! The conditions about values of any type: `MixedNode`.

use core::ops::Range;

use super::column::{AnyValues, Reader};
use super::string::throw_malformed;
use super::text::Pattern;
use super::{Base, Condition, Description, Evaluator, Node, Op};
use crate::cluster::Cluster;
use crate::mixed::{compare, types_are_comparable};
use crate::throw::Class;
use crate::types::{data_type, Mixed};
use crate::unicode::Folded;

const TIME: f64 = 10.0;

/// The bytes of a value that has some.
///
/// # Safety
/// The data of a string or binary must be readable, and not change, during `'a`.
unsafe fn bytes_of<'a>(value: &Mixed) -> Option<&'a [u8]> {
    // SAFETY: same contract.
    has_bytes(value).then(|| unsafe { value.get_string().as_bytes() }).flatten()
}

fn has_bytes(value: &Mixed) -> bool {
    value.is_type(data_type::STRING) || value.is_type(data_type::BINARY)
}

/// `<column> <operator> <value>`
struct Compare {
    /// If this is a string or binary, its bytes are those of the pattern.
    value: Mixed,
    pattern: Pattern,
    is_indexed: bool,
    evaluator: Option<Evaluator>,
    leaf: Reader<AnyValues>,
}

/// # Safety
/// The data of a string or binary `value` must be readable.
pub(crate) unsafe fn any_value(op: Op, value: Mixed, column: i64) -> Node {
    // SAFETY: same contract.
    let bytes = unsafe { bytes_of(&value) };
    let value = if has_bytes(&value) && bytes.is_none() { Mixed::NULL } else { value };
    let folded = op.ignores_case().then(|| Folded::lossy(bytes.unwrap_or_default()));
    let (evaluator, leaf) = Default::default();
    Node::new(column, 1.0, Compare { value, pattern: Pattern::new(op, bytes, folded), is_indexed: false, evaluator, leaf })
}

impl Compare {
    fn op(&self) -> Op {
        self.pattern.op()
    }

    fn can_use_index(&self) -> bool {
        matches!(self.op(), Op::Equal | Op::EqualIns)
    }

    /// The value, which points to the bytes of the pattern.
    fn value(&self) -> Mixed {
        let mut value = self.value;
        if let Some(bytes) = self.pattern.text() {
            value.w = [bytes.as_ptr() as u64, bytes.len() as u64];
        }
        value
    }

    /// Whether the condition is true for a value of the leaf, which has its data as long as this looks at it.
    fn matches(&self, other: Mixed) -> bool {
        let value = self.value();
        let is_comparable = || types_are_comparable(&other, &value);
        // SAFETY: both have their data.
        let order = || unsafe { compare(&other, &value) };
        let are_null = other.is_null() && value.is_null();
        // SAFETY: as above.
        let matches_text = || other.m_type == value.m_type && has_bytes(&value) && self.pattern.matches(unsafe { bytes_of(&other) });
        match self.op() {
            Op::Equal => are_null || is_comparable() && order() == 0,
            Op::NotEqual => !are_null && !(is_comparable() && order() == 0),
            Op::Greater => is_comparable() && order() > 0,
            Op::Less => is_comparable() && order() < 0,
            Op::GreaterEqual => are_null || is_comparable() && order() >= 0,
            Op::LessEqual => are_null || is_comparable() && order() <= 0,
            Op::EqualIns | Op::NotEqualIns if has_bytes(&value) => {
                if other.m_type == value.m_type { matches_text() } else { self.op() == Op::NotEqualIns }
            }
            Op::EqualIns => are_null || is_comparable() && order() == 0,
            Op::NotEqualIns => !are_null && !(is_comparable() && order() == 0),
            Op::Contains | Op::ContainsIns if value.is_null() => !other.is_null(),
            Op::Like | Op::LikeIns => are_null || matches_text(),
            _ => matches_text(),
        }
    }

    /// The objects with this text, whatever its case, that have it as a value of the same type.
    fn keys_ignoring_case(&self, base: &Base) -> Vec<i64> {
        let mut keys = base.keys_ignoring_case(self.pattern.text()); // Throws
        let table = base.table();
        keys.retain(|&key| types_are_comparable(&table.clusters.get(key).value(base.column), &self.value)); // Throws
        keys
    }
}

impl Condition for Compare {
    fn clone_box(&self) -> Box<dyn Condition> {
        let (evaluator, leaf) = Default::default();
        Box::new(Compare { value: self.value, pattern: self.pattern.clone(), is_indexed: self.is_indexed, evaluator, leaf })
    }

    fn set_table(&mut self, base: &Base) {
        self.is_indexed = self.can_use_index() && base.has_index(); // Throws
    }

    fn init(&mut self, base: &mut Base, _will_query_ranges: bool) {
        if !self.can_use_index() {
            return;
        }
        let text = self.pattern.text().filter(|_| self.op() == Op::EqualIns);
        self.evaluator = None;
        if self.is_indexed {
            self.evaluator = match text {
                Some(_) => Some(Evaluator::of_keys(self.keys_ignoring_case(base))), // Throws
                // SAFETY: the value has its data.
                None => unsafe { Evaluator::of_value(base, self.value()) }, // Throws
            };
            base.time = 0.0;
        } else {
            base.time = TIME;
            if let Some(text) = text.filter(|text| Folded::new(text).is_none()) {
                throw_malformed(Class::InvalidQueryError, text);
            }
        }
    }

    unsafe fn set_cluster(&mut self, base: &Base, cluster: &Cluster) {
        if !self.is_indexed {
            // SAFETY: same contract. The column has this type.
            unsafe { self.leaf.attach(cluster, base.column) } // Throws
        }
    }

    fn find_first(&mut self, _base: &Base, cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        if let Some(evaluator) = &mut self.evaluator {
            return evaluator.search(cluster, rows);
        }
        if self.op() == Op::Equal {
            // SAFETY: the value has its data.
            return unsafe { self.leaf.find_equal(rows, self.value()) };
        }
        self.leaf.find(rows, |value| self.matches(value))
    }

    fn matches_by_index(&self) -> Option<&Evaluator> {
        self.evaluator.as_ref()
    }

    fn has_search_index(&self, _base: &Base) -> bool {
        self.is_indexed
    }

    fn describe(&self, base: &Base, out: &mut Description) {
        let value = self.value();
        out.condition(base, self.op(), |out| match value.is_type(data_type::TYPED_LINK) {
            true => out.link(value.link().key, value.link().table), // Throws
            false => out.mixed(&value),                             // Throws
        }); // Throws
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        ("9MixedNodeINS_", self.op().class_name())
    }
}
