//! `OR` and `NOT`: `OrNode` and `NotNode`.

use core::ops::Range;

use super::{All, Base, Condition, Description, Node};
use crate::cluster::Cluster;
use crate::col_key::{col_type, COLKEY_NULL};
use crate::std_sort;
use crate::types::data_type;

const TIME: f64 = 50.0;
/// From this number of conditions on, `OR` does not use the index for the ones that it can make into one.
const MANY: usize = 100;

/// What is known about the matches of an alternative.
#[derive(Clone, Copy, Default)]
struct Known {
    /// There are none from here to `last`.
    start: usize,
    last: usize,
    /// Whether `last` is a match.
    is_match: bool,
}

struct Or {
    alternatives: Vec<All>,
    known: Vec<Known>,
}

pub(crate) fn or(alternatives: Vec<All>) -> Node {
    Node::new(COLKEY_NULL, TIME, Or { alternatives, known: Vec::new() })
}

/// The conditions that can be made into one have the same.
type Kind = (i64, &'static str, &'static str);

impl All {
    /// The column and the class of the first condition.
    fn kind(&self) -> Kind {
        self.nodes.first().map_or((0, "", ""), |node| {
            let (class, argument) = node.condition.class_name();
            (node.base.column, class, argument)
        })
    }

    /// `consume_condition(other)`: the first condition, if it is the only one, takes over that of `other`. `count` is how many
    /// there are of its kind, if there are many conditions.
    fn consume(&mut self, other: &All, ignores_indexes: bool, count: Option<usize>) -> bool {
        if self.kind() != other.kind() {
            return false;
        }
        let ([node], [other]) = (&mut self.nodes[..], &other.nodes[..]) else { return false };
        let uses_index = || {
            let is_string = col_type(node.base.column) == data_type::STRING;
            node.condition.has_search_index(&node.base) && (is_string || count.is_none_or(|count| count < MANY))
        };
        (ignores_indexes || !uses_index()) && node.condition.consume(&*other.condition)
    }
}

impl Or {
    fn forget(&mut self) {
        self.known.clear();
        self.known.resize(self.alternatives.len(), Known::default());
    }

    /// `combine_conditions(ignore_indexes)`: makes `a == 1 OR a == 2` into `a IN {1, 2}`.
    fn combine(&mut self, ignores_indexes: bool) {
        // The order of the names of the classes is that of `strcmp`.
        let kinds: Vec<Kind> = self.alternatives.iter().map(All::kind).collect();
        let mut order: Vec<usize> = (0..kinds.len()).collect();
        std_sort::sort(&mut order, |&a, &b| kinds[a] < kinds[b]);
        let has_many = kinds.len() >= MANY;
        // C++ does not count the conditions of the first column.
        let count = |kind: Kind| match kind.0 {
            0 => 0,
            _ => order.partition_point(|&ndx| kinds[ndx] <= kind) - order.partition_point(|&ndx| kinds[ndx] < kind),
        };
        let mut old: Vec<Option<All>> = self.alternatives.drain(..).map(Some).collect();
        let mut last_count = None;
        for &ndx in &order {
            let next = old[ndx].take().expect("each is there once");
            let is_consumed = self.alternatives.last_mut().is_some_and(|last| last.consume(&next, ignores_indexes, last_count)); // Throws
            if !is_consumed {
                last_count = has_many.then(|| count(kinds[ndx]));
                self.alternatives.push(next);
            }
        }
    }
}

impl Condition for Or {
    fn clone_box(&self) -> Box<dyn Condition> {
        Box::new(Or { alternatives: self.alternatives.clone(), known: Vec::new() })
    }

    fn set_table(&mut self, base: &Base) {
        self.alternatives.iter_mut().for_each(|alternative| alternative.set_table(base.table)); // Throws
    }

    fn init(&mut self, _base: &mut Base, will_query_ranges: bool) {
        self.combine(!will_query_ranges); // Throws
        self.forget();
        self.alternatives.iter_mut().for_each(|alternative| alternative.init(will_query_ranges)); // Throws
    }

    unsafe fn set_cluster(&mut self, _base: &Base, cluster: &Cluster) {
        for alternative in &mut self.alternatives {
            // SAFETY: same contract.
            unsafe { alternative.set_cluster(cluster) }; // Throws
        }
        self.forget();
    }

    fn find_first(&mut self, _base: &Base, cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        let mut first = None;
        let mut add = |row| first = Some(first.map_or(row, |first: usize| first.min(row)));
        for (alternative, known) in self.alternatives.iter_mut().zip(&mut self.known) {
            if rows.start < known.start {
                (known.last, known.is_match) = (0, false);
            } else if known.last >= rows.end {
                continue;
            } else if known.is_match && known.last >= rows.start {
                add(known.last);
                continue;
            }
            known.start = rows.start;
            let found = alternative.find_first(cluster, known.last.max(rows.start)..rows.end);
            known.is_match = found.is_some();
            known.last = found.unwrap_or(rows.end);
            found.into_iter().for_each(&mut add);
        }
        first
    }

    fn describe(&self, _base: &Base, out: &mut Description) {
        let has_parentheses = self.alternatives.len() > 1;
        out.write(if has_parentheses { b"(" } else { b"" });
        for (ndx, alternative) in self.alternatives.iter().enumerate() {
            out.write(if ndx > 0 { b" or " } else { b"" });
            alternative.describe(out); // Throws
        }
        out.write(if has_parentheses { b")" } else { b"" });
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        self.alternatives.iter().for_each(|alternative| alternative.collect_first_dependencies(tables)); // Throws
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        ("6OrNodeE", "")
    }

    fn alternatives(&mut self) -> Option<&mut Vec<All>> {
        Some(&mut self.alternatives)
    }
}

/// The rows from `start` to `end` have been looked at. `first` is the first of them that matches.
#[derive(Clone, Copy, Default)]
struct KnownRows {
    start: usize,
    end: usize,
    first: Option<usize>,
}

struct Not {
    condition: All,
    known: KnownRows,
}

pub(crate) fn not(condition: All) -> Node {
    Node::new(COLKEY_NULL, TIME, Not { condition, known: KnownRows::default() })
}

impl Not {
    fn look_at(&mut self, cluster: &Cluster, mut rows: Range<usize>) -> Option<usize> {
        rows.find(|&row| self.condition.find_first(cluster, row..row + 1).is_none()) // Throws
    }

    /// Keeps what is known about more rows than before.
    fn learn(&mut self, start: usize, end: usize, first: Option<usize>) -> Option<usize> {
        self.known = KnownRows { start, end, first };
        first
    }
}

impl Condition for Not {
    fn clone_box(&self) -> Box<dyn Condition> {
        Box::new(Not { condition: self.condition.clone(), known: self.known })
    }

    fn set_table(&mut self, base: &Base) {
        self.condition.set_table(base.table); // Throws
    }

    fn init(&mut self, _base: &mut Base, _will_query_ranges: bool) {
        // The condition looks at one row at a time.
        self.condition.init(false); // Throws
    }

    unsafe fn set_cluster(&mut self, _base: &Base, cluster: &Cluster) {
        // SAFETY: same contract.
        unsafe { self.condition.set_cluster(cluster) }; // Throws
        self.known = KnownRows::default();
    }

    fn find_first(&mut self, _base: &Base, cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        let Range { start, end } = rows;
        let known = self.known;
        if start <= known.start && end >= known.end {
            // All of the known rows.
            if let Some(row) = self.look_at(cluster, start..known.start).or(known.first) {
                return self.learn(start, known.end, Some(row));
            }
            let first = self.look_at(cluster, known.end..end);
            self.learn(start, end, first)
        } else if start >= known.start && end <= known.end {
            // Only known rows.
            match known.first {
                Some(first) if first > end => None,
                Some(first) if first >= start => Some(first),
                _ => self.look_at(cluster, rows),
            }
        } else if start < known.start && end >= known.start {
            let first = self.look_at(cluster, start..known.start).or(known.first);
            self.learn(start, known.end, first).filter(|&row| row < end)
        } else if start <= known.end && end > known.end {
            match known.first {
                Some(first) if first >= start => self.learn(known.start, end, Some(first)),
                Some(first) => {
                    let found = self.look_at(cluster, rows);
                    self.learn(known.start, end, Some(first));
                    found
                }
                None => {
                    let first = self.look_at(cluster, known.end..end);
                    self.learn(known.start, end, first)
                }
            }
        } else {
            let first = self.look_at(cluster, rows);
            if end.wrapping_sub(start) > known.end - known.start {
                self.learn(start, end, first);
            }
            first
        }
    }

    fn describe(&self, _base: &Base, out: &mut Description) {
        out.write(b"!(");
        self.condition.describe(out); // Throws
        out.write(b")");
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        self.condition.collect_first_dependencies(tables); // Throws
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        ("7NotNodeE", "")
    }
}
