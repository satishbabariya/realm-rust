//! The conditions about binaries: `BinaryNode`.

use core::ops::Range;

use super::column::{Binaries, Reader};
use super::text::{compare, Pattern};
use super::{Base, Condition, Description, Node, Op};
use crate::cluster::Cluster;
use crate::unicode::Folded;

struct Compare {
    pattern: Pattern,
    leaf: Reader<Binaries>,
}

pub(crate) fn binary(op: Op, data: Option<&[u8]>, column: i64) -> Node {
    let folded = op.ignores_case().then(|| Folded::lossy(data.unwrap_or_default()));
    Node::new(column, 100.0, Compare { pattern: Pattern::new(op, data, folded), leaf: Reader::default() })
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
        let (op, data) = (self.pattern.op(), self.pattern.text());
        if op.is_comparison() {
            // As in C++, `>` is true if the value of the condition is the greater one.
            return self.leaf.find(rows, |value| compare(op, data, value));
        }
        self.leaf.find(rows, |value| self.pattern.matches(value))
    }

    fn describe(&self, base: &Base, out: &mut Description) {
        out.condition(base, self.pattern.op(), |out| out.binary(self.pattern.text())); // Throws
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        ("10BinaryNodeINS_", self.pattern.op().class_name())
    }
}
