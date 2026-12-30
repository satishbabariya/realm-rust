//! The conditions that the query parser makes: `ExpressionNode`.

use core::ops::Range;

use super::{Base, Condition, Description, Node};
use crate::cluster::Cluster;
use crate::col_key::COLKEY_NULL;

const TIME: f64 = 50.0;
const CLASS: (&str, &str) = ("14ExpressionNodeE", "");

/// An `Expression` of the query parser.
struct Expression(Box<dyn crate::expr::Expression>);

/// The node for an expression.
pub(crate) fn expression(expression: Box<dyn crate::expr::Expression>) -> Node {
    Node::new(COLKEY_NULL, TIME, Expression(expression))
}

impl Condition for Expression {
    fn clone_box(&self) -> Box<dyn Condition> {
        Box::new(Expression(self.0.clone_box())) // Throws
    }

    fn set_table(&mut self, base: &Base) {
        self.0.set_base_table(base.table); // Throws
    }

    fn init(&mut self, base: &mut Base, _will_query_ranges: bool) {
        base.time = self.0.init(); // Throws
    }

    unsafe fn set_cluster(&mut self, _base: &Base, cluster: &Cluster) {
        self.0.set_cluster(cluster); // Throws
    }

    fn find_first(&mut self, _base: &Base, _cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        let row = self.0.find_first(rows.start, rows.end); // Throws
        (row != usize::MAX).then_some(row)
    }

    fn describe(&self, _base: &Base, out: &mut Description) {
        let text = out.with_state(|state| self.0.description(state)); // Throws
        out.write(&text);
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        let mut keys = Vec::new();
        self.0.collect_dependencies(&mut keys); // Throws
        for key in keys {
            if !tables.contains(&key) {
                tables.push(key);
            }
        }
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        CLASS
    }
}

/// `FalseExpression`
struct Never;

/// A condition that is never true.
pub(crate) fn never() -> Node {
    Node::new(COLKEY_NULL, TIME, Never)
}

impl Condition for Never {
    fn clone_box(&self) -> Box<dyn Condition> {
        Box::new(Never)
    }

    unsafe fn set_cluster(&mut self, _base: &Base, _cluster: &Cluster) {}

    fn find_first(&mut self, _base: &Base, _cluster: &Cluster, _rows: Range<usize>) -> Option<usize> {
        None
    }

    fn describe(&self, _base: &Base, out: &mut Description) {
        out.write(b"FALSEPREDICATE");
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        CLASS
    }
}
