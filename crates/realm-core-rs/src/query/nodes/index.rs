//! `IndexEvaluator`: the objects that a search index has for a value.

use core::ops::Range;

use super::Base;
use crate::cluster::Cluster;
use crate::collection::base::TreeCell;
use crate::collection_parent::elem::I64;
use crate::index_string::handle::Matches;
use crate::types::Mixed;

const NULL_KEY: i64 = -1;

/// The keys, in ascending order.
enum Keys {
    None,
    One(i64),
    /// They are in a tree of the index, which does not change during a run of the query.
    Tree(TreeCell<I64>),
    Own(Vec<i64>),
}

pub(crate) struct Evaluator {
    keys: Keys,
    /// Which of the keys are for this value.
    range: Range<usize>,
    /// The next key to look for: its place in `range`, and the key.
    next: usize,
    next_key: i64,
    /// Where the last search started.
    last_start: i64,
}

impl Evaluator {
    fn new(keys: Keys, range: Range<usize>) -> Self {
        let mut evaluator = Evaluator { keys, next: range.start, range, next_key: NULL_KEY, last_start: NULL_KEY };
        evaluator.next_key = evaluator.key_at(evaluator.next);
        evaluator
    }

    /// The objects with this value in the column, or `None` if the column has no index.
    ///
    /// # Safety
    /// The data of a string or binary `value` must be readable.
    pub(super) unsafe fn of_value(base: &Base, value: Mixed) -> Option<Self> {
        let index = base.index()?;
        // SAFETY: same contract.
        let (keys, range) = match unsafe { index.matches(value) } {
            Matches::None => (Keys::None, 0..0),
            Matches::One(key) => (Keys::One(key), 0..1),
            // SAFETY: the tree is part of the index, in its allocator.
            Matches::Column { r#ref, start, end } => (Keys::Tree(unsafe { TreeCell::of_ref(index.alloc(), r#ref) }), start..end), // Throws
        };
        Some(Self::new(keys, range))
    }

    pub(super) fn of_keys(keys: Vec<i64>) -> Self {
        let range = 0..keys.len();
        Self::new(Keys::Own(keys), range)
    }

    /// The key at this place, or the null key after the last one.
    fn key_at(&self, at: usize) -> i64 {
        if at >= self.range.end {
            return NULL_KEY;
        }
        match &self.keys {
            Keys::None => NULL_KEY,
            Keys::One(key) => *key,
            Keys::Tree(tree) => tree.get().get(at),
            Keys::Own(keys) => keys[at],
        }
    }

    /// The number of objects.
    pub(crate) fn len(&self) -> usize {
        self.range.len()
    }

    /// The key of one of the objects.
    pub(crate) fn get(&self, ndx: usize) -> i64 {
        self.key_at(self.range.start + ndx)
    }

    /// `do_search_index()`: the first of these rows of the cluster that has one of the objects.
    pub(super) fn search(&mut self, cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        let first_key = cluster.key(rows.start);
        if first_key < self.last_start {
            // The query starts again.
            self.next = self.range.start;
            self.next_key = self.key_at(self.next);
        }
        self.last_start = first_key;
        while self.next < self.range.end && self.next_key < first_key {
            self.next += 1;
            self.next_key = self.key_at(self.next);
        }
        if self.next >= self.range.end || self.next_key > cluster.key(rows.end - 1) {
            return None;
        }
        Some(cluster.lower_bound_key((self.next_key as u64).wrapping_sub(cluster.offset())))
    }
}
