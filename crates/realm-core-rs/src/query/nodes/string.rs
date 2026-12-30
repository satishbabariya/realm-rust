//! The conditions about texts: `StringNode`.

use core::any::Any;
use core::ops::Range;

use super::column::{Reader, Strings};
use super::text::{compare, Pattern};
use super::{Base, Condition, Description, Evaluator, Node, Op};
use crate::cluster::Cluster;
use crate::needles::{Needles, Text};
use crate::table::index::is_enumerated;
use crate::throw::{throw_format, throw_invalid_argument, Class};
use crate::types::{data_type, Mixed, Printable};
use crate::unicode::Folded;

const CLASS: &str = "10StringNodeINS_";
const TIME: f64 = 10.0;
const ERROR_INVALID_QUERY: i32 = 1009;
const ERROR_INVALID_ARGUMENT: i32 = 3000;

pub(super) fn throw_malformed(class: Class, text: &[u8]) -> ! {
    let code = match class {
        Class::InvalidQueryError => ERROR_INVALID_QUERY,
        _ => ERROR_INVALID_ARGUMENT,
    };
    throw_format(class, code, c"Malformed UTF-8: %1", &[Printable::bytes(text)])
}

/// The time for an operator that can use an index: the texts of an enumerated column are fast to compare too.
fn init_time(base: &mut Base, is_enumerated: bool, has_index: bool) {
    base.time = match (is_enumerated, has_index) {
        (true, _) => 1.0,
        (_, true) => 0.0,
        _ => TIME,
    };
}

pub(crate) fn string(op: Op, text: Option<&[u8]>, column: i64) -> Node {
    let some_text = text.unwrap_or_default();
    let folded = match op {
        Op::Equal => return OneOf::node(text, Needles::default(), column),
        Op::Greater | Op::Less | Op::GreaterEqual | Op::LessEqual | Op::Contains => None,
        Op::EqualIns | Op::ContainsIns => {
            Some(Folded::new(some_text).unwrap_or_else(|| throw_malformed(Class::InvalidQueryError, some_text)))
        }
        _ => {
            let folded = Folded::new(some_text).unwrap_or_else(|| throw_malformed(Class::InvalidArgument, some_text));
            // C++ gets this pattern as a C string.
            Some(if op == Op::LikeIns { folded.as_c_strings() } else { folded })
        }
    };
    let pattern = Pattern::new(op, text, folded);
    if op == Op::EqualIns {
        let condition = EqualIgnoringCase { pattern, is_enumerated: false, evaluator: None, leaf: Reader::default() };
        return Node::new(column, TIME, condition);
    }
    let time = match op {
        Op::Contains if !some_text.is_empty() => 50.0,
        Op::ContainsIns if !some_text.is_empty() => 75.0,
        _ => TIME,
    };
    Node::new(column, time, Compare { pattern, leaf: Reader::default() })
}

/// The values that are not texts or null do not count. Throws if there are no others.
///
/// # Safety
/// The data of a text in `values` must be readable.
pub(crate) unsafe fn string_in(values: &[Mixed], column: i64) -> Node {
    let mut needles = Needles::default();
    for value in values {
        if value.is_null() || value.is_type(data_type::STRING) {
            // SAFETY: same contract.
            needles.insert(Text::new(unsafe { value.get_string().as_bytes() }));
        }
    }
    if needles.is_empty() {
        throw_invalid_argument(b"No string arguments in query");
    }
    OneOf::node(None, needles, column)
}

fn describe(pattern: &Pattern, base: &Base, out: &mut Description) {
    out.condition(base, pattern.op(), |out| out.string(pattern.text())); // Throws
}

// --- One text ---------------------------------------------------------------------------------------------

struct Compare {
    pattern: Pattern,
    leaf: Reader<Strings>,
}

impl Condition for Compare {
    fn clone_box(&self) -> Box<dyn Condition> {
        Box::new(Compare { pattern: self.pattern.clone(), leaf: Reader::default() })
    }

    unsafe fn set_cluster(&mut self, base: &Base, cluster: &Cluster) {
        // SAFETY: same contract. The column has this type.
        unsafe { self.leaf.attach(cluster, base.column) } // Throws
    }

    fn find_first(&mut self, _base: &Base, _cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        let (op, text) = (self.pattern.op(), self.pattern.text());
        if op.is_comparison() {
            return self.leaf.find(rows, |value| compare(op, value, text));
        }
        // Everything contains null, and null too, in a condition about a column of texts.
        let has_all = op == Op::ContainsIns && text.is_none();
        self.leaf.find(rows, |value| has_all || self.pattern.matches(value))
    }

    fn describe(&self, base: &Base, out: &mut Description) {
        describe(&self.pattern, base, out); // Throws
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        (CLASS, self.pattern.op().class_name())
    }
}

// --- One text, whatever its case -----------------------------------------------------------------------------

struct EqualIgnoringCase {
    pattern: Pattern,
    is_enumerated: bool,
    evaluator: Option<Evaluator>,
    leaf: Reader<Strings>,
}

impl Condition for EqualIgnoringCase {
    fn clone_box(&self) -> Box<dyn Condition> {
        let (evaluator, leaf) = Default::default();
        Box::new(Self { pattern: self.pattern.clone(), is_enumerated: self.is_enumerated, evaluator, leaf })
    }

    fn set_table(&mut self, base: &Base) {
        self.is_enumerated = is_enumerated(base.table(), base.column); // Throws
    }

    fn init(&mut self, base: &mut Base, _will_query_ranges: bool) {
        let has_index = base.has_index(); // Throws
        init_time(base, self.is_enumerated, has_index);
        self.evaluator = has_index.then(|| Evaluator::of_keys(base.keys_ignoring_case(self.pattern.text()))); // Throws
    }

    unsafe fn set_cluster(&mut self, base: &Base, cluster: &Cluster) {
        if self.evaluator.is_none() {
            // SAFETY: same contract. The column has this type.
            unsafe { self.leaf.attach(cluster, base.column) } // Throws
        }
    }

    fn find_first(&mut self, _base: &Base, cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        match &mut self.evaluator {
            Some(evaluator) => evaluator.search(cluster, rows),
            None => self.leaf.find(rows, |value| self.pattern.matches(value)),
        }
    }

    fn matches_by_index(&self) -> Option<&Evaluator> {
        self.evaluator.as_ref()
    }

    fn has_search_index(&self, base: &Base) -> bool {
        base.has_index() // Throws
    }

    fn describe(&self, base: &Base, out: &mut Description) {
        describe(&self.pattern, base, out); // Throws
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        (CLASS, Op::EqualIns.class_name())
    }
}

// --- One of several texts --------------------------------------------------------------------------------------

/// `<column> == <text>` or `<column> IN {<text>, ..}`
struct OneOf {
    text: Option<Box<[u8]>>,
    /// If there are any, they are the texts instead.
    needles: Needles<Text>,
    is_enumerated: bool,
    evaluator: Option<Evaluator>,
    leaf: Reader<Strings>,
}

impl OneOf {
    fn node(text: Option<&[u8]>, needles: Needles<Text>, column: i64) -> Node {
        let (evaluator, leaf) = Default::default();
        Node::new(column, TIME, OneOf { text: text.map(Box::from), needles, is_enumerated: false, evaluator, leaf })
    }
}

impl Condition for OneOf {
    fn clone_box(&self) -> Box<dyn Condition> {
        let (evaluator, leaf) = Default::default();
        let (text, needles) = (self.text.clone(), self.needles.reinserted());
        Box::new(OneOf { text, needles, is_enumerated: self.is_enumerated, evaluator, leaf })
    }

    fn set_table(&mut self, base: &Base) {
        self.is_enumerated = is_enumerated(base.table(), base.column); // Throws
    }

    fn init(&mut self, base: &mut Base, _will_query_ranges: bool) {
        let has_index = base.has_index(); // Throws
        init_time(base, self.is_enumerated, has_index);
        self.evaluator = None;
        if has_index && self.needles.is_empty() {
            // SAFETY: the text is there.
            self.evaluator = unsafe { Evaluator::of_value(base, Mixed::of_text(self.text.as_deref())) }; // Throws
        }
    }

    unsafe fn set_cluster(&mut self, base: &Base, cluster: &Cluster) {
        if self.evaluator.is_none() {
            // SAFETY: same contract. The column has this type.
            unsafe { self.leaf.attach(cluster, base.column) } // Throws
        }
    }

    fn find_first(&mut self, _base: &Base, cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        if let Some(evaluator) = &mut self.evaluator {
            evaluator.search(cluster, rows)
        } else if self.needles.is_empty() {
            self.leaf.find_equal(rows, self.text.as_deref())
        } else {
            self.leaf.find(rows, |value| self.needles.contains_text(value))
        }
    }

    fn matches_by_index(&self) -> Option<&Evaluator> {
        self.evaluator.as_ref()
    }

    fn has_search_index(&self, base: &Base) -> bool {
        base.has_index() // Throws
    }

    fn describe(&self, base: &Base, out: &mut Description) {
        if self.needles.is_empty() {
            out.condition(base, Op::Equal, |out| out.string(self.text.as_deref())); // Throws
        } else {
            out.one_of(base, self.needles.iter(), |out, text| out.string(text.0.as_deref())); // Throws
        }
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        (CLASS, Op::Equal.class_name())
    }

    fn consume(&mut self, other: &dyn Condition) -> bool {
        let other: &dyn Any = other;
        let Some(other) = other.downcast_ref::<Self>() else { return false };
        self.evaluator = None;
        if self.needles.is_empty() {
            self.needles.insert(Text(self.text.clone()));
        }
        if other.needles.is_empty() {
            self.needles.insert(Text(other.text.clone()));
        } else {
            other.needles.iter().for_each(|text| self.needles.insert(text.clone()));
        }
        true
    }
}
