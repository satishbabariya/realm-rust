//! Port of `object-store/impl/collection_change_builder.cpp`: what changed in a collection.
//!
//! These are ordinary Rust types, without unsafe code. The sort that puts equal keys in some order is
//! `std::sort`, because the changes that are found for duplicates depend on it.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use super::index_set::IndexSet;
use crate::std_sort::sort;

/// `CollectionChangeSet::Move`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Move {
    pub(crate) from: usize,
    pub(crate) to: usize,
}

/// `CollectionChangeSet`: what a callback gets.
#[derive(Clone, Debug, Default)]
pub(crate) struct CollectionChangeSet {
    /// Indices in the old collection.
    pub(crate) deletions: IndexSet,
    /// Indices in the new collection.
    pub(crate) insertions: IndexSet,
    /// Indices in the old collection.
    pub(crate) modifications: IndexSet,
    /// The same ones as indices in the new collection.
    pub(crate) modifications_new: IndexSet,
    /// `from` is in `deletions` too, and `to` in `insertions`.
    pub(crate) moves: Vec<Move>,
    pub(crate) collection_root_was_deleted: bool,
    pub(crate) collection_was_cleared: bool,
    /// The columns that were changed, with the indices in the new collection.
    pub(crate) columns: BTreeMap<i64, IndexSet>,
}

impl CollectionChangeSet {
    pub(crate) fn is_empty(&self) -> bool {
        self.deletions.is_empty()
            && self.insertions.is_empty()
            && self.modifications.is_empty()
            && self.modifications_new.is_empty()
            && self.moves.is_empty()
            && !self.collection_root_was_deleted
            && !self.collection_was_cleared
    }
}

/// `CollectionChangeBuilder`: changes to which others are still added.
///
/// An index can be in both `insertions` and `modifications`, in case it does not stay an insertion.
#[derive(Clone, Debug, Default)]
pub(crate) struct CollectionChangeBuilder {
    pub(crate) deletions: IndexSet,
    pub(crate) insertions: IndexSet,
    /// Indices in the new collection.
    pub(crate) modifications: IndexSet,
    pub(crate) moves: Vec<Move>,
    pub(crate) collection_root_was_deleted: bool,
    pub(crate) collection_was_cleared: bool,
    pub(crate) columns: BTreeMap<i64, IndexSet>,
    /// The elements in which something changed that is a collection itself: the number in their `StableIndex`.
    pub(crate) paths: BTreeSet<i64>,
}

impl CollectionChangeBuilder {
    pub(crate) fn is_empty(&self) -> bool {
        self.deletions.is_empty()
            && self.insertions.is_empty()
            && self.modifications.is_empty()
            && self.moves.is_empty()
            && !self.collection_root_was_deleted
            && !self.collection_was_cleared
    }

    /// `merge(c)`: adds the changes that were made after these ones.
    pub(crate) fn merge(&mut self, mut c: CollectionChangeBuilder) {
        if c.is_empty() {
            return;
        }
        if self.is_empty() {
            *self = c;
            return;
        }

        // First update any old moves
        if !c.moves.is_empty() || !c.deletions.is_empty() || !c.insertions.is_empty() {
            let mut moves = core::mem::take(&mut self.moves);
            moves.retain_mut(|old| {
                // Check if the moved row was moved again, and if so just update the destination
                if let Some(at) = c.moves.iter().position(|new| new.from == old.to) {
                    let new = c.moves.swap_remove(at);
                    self.keep_modification(&mut c, new);
                    old.to = new.to;
                    return true;
                }
                // Check if the destination was deleted. Removing the insertion for this move happens later
                if c.deletions.contains(old.to) {
                    return false;
                }
                // Update the destination to adjust for any new insertions and deletions
                old.to = c.insertions.shift(c.deletions.unshift(old.to));
                true
            });
            self.moves = moves;
        }

        // Ignore new moves of rows which were previously inserted (the implicit delete from the move removes the
        // insertion)
        c.moves.retain(|new| !self.insertions.contains(new.from));

        // Ensure that any previously modified rows which were moved are still modified
        for i in 0..c.moves.len() {
            let new = c.moves[i];
            self.keep_modification(&mut c, new);
        }

        // Update the source position of new moves to compensate for the changes made in the old changeset
        for new in &mut c.moves {
            new.from = self.deletions.shift(self.insertions.unshift(new.from));
        }
        self.moves.append(&mut c.moves);

        // New deletion indices have been shifted by the insertions, so unshift them before adding
        self.deletions.add_shifted_by(&self.insertions, &c.deletions);

        // Drop any inserted-then-deleted rows, then merge in new insertions
        self.insertions.erase_all_at(&c.deletions);
        self.insertions.insert_all_at(&c.insertions);

        self.clean_up_stale_moves();

        let CollectionChangeBuilder { deletions, insertions, .. } = &c;
        let update = |indices: &mut IndexSet| {
            indices.erase_all_at(deletions);
            indices.shift_for_insert_all_at(insertions);
        };
        update(&mut self.modifications);
        self.modifications.add_all(&c.modifications);
        self.columns.values_mut().for_each(update);
        for (col, other) in &c.columns {
            self.columns.entry(*col).or_default().add_all(other);
        }
        self.collection_root_was_deleted |= c.collection_root_was_deleted;
        self.collection_was_cleared = c.collection_was_cleared;
    }

    /// If the row that `new` moves is modified in these changes, it is in the later changes `c` too.
    fn keep_modification(&self, c: &mut CollectionChangeBuilder, new: Move) {
        if self.modifications.contains(new.from) {
            c.modifications.add(new.to);
        }
        for (col, indices) in &self.columns {
            if indices.contains(new.from) {
                c.columns.entry(*col).or_default().add(new.to);
            }
        }
    }

    /// Removes the moves that do nothing any more, with their deletion and insertion. This is not just a check for
    /// `from == to`, because rows can also be shifted by other insertions and deletions.
    pub(crate) fn clean_up_stale_moves(&mut self) {
        let CollectionChangeBuilder { deletions, insertions, moves, .. } = self;
        moves.retain(|m| {
            if deletions.unshift(m.from) != insertions.unshift(m.to) {
                return true;
            }
            deletions.remove(m.from);
            insertions.remove(m.to);
            false
        });
    }

    fn for_each_column(&mut self, change: impl FnMut(&mut IndexSet)) {
        core::iter::once(&mut self.modifications).chain(self.columns.values_mut()).for_each(change);
    }

    pub(crate) fn modify(&mut self, index: usize) {
        self.modifications.add(index);
    }

    pub(crate) fn insert(&mut self, index: usize) {
        self.for_each_column(|indices| indices.shift_for_insert_at(index, 1));
        self.insertions.insert_at(index, 1);
        for m in self.moves.iter_mut().filter(|m| m.to >= index) {
            m.to += 1;
        }
        self.collection_was_cleared = false;
    }

    pub(crate) fn erase(&mut self, index: usize) {
        self.for_each_column(|indices| indices.erase_at(index));
        if let Some(unshifted) = self.insertions.erase_or_unshift(index) {
            self.deletions.add_shifted(unshifted);
        }
        self.moves.retain(|m| m.to != index);
        for m in self.moves.iter_mut().filter(|m| m.to > index) {
            m.to -= 1;
        }
    }

    pub(crate) fn clear(&mut self, old_size: usize) {
        let old_size = old_size.wrapping_add(self.deletions.len()).wrapping_sub(self.insertions.len());
        self.modifications.clear();
        self.insertions.clear();
        self.moves.clear();
        self.columns.clear();
        self.deletions.set(old_size);
        self.collection_was_cleared = true;
    }

    /// `move(from, to)`
    pub(crate) fn move_element(&mut self, from: usize, to: usize) {
        let mut updated_existing_move = false;
        for m in &mut self.moves {
            if m.to != from {
                // Shift other moves if this row is moving from one side of them to the other
                if m.to >= to && m.to < from {
                    m.to += 1;
                } else if m.to <= to && m.to > from {
                    m.to -= 1;
                }
                continue;
            }
            // Collapse A -> B, B -> C into a single A -> C move
            m.to = to;
            updated_existing_move = true;
            self.insertions.erase_at(from);
            self.insertions.insert_at(to, 1);
        }
        if !updated_existing_move {
            let unshifted = self.insertions.erase_or_unshift(from);
            self.insertions.insert_at(to, 1);
            // Don't report deletions/moves for newly inserted rows
            if let Some(unshifted) = unshifted {
                let from = self.deletions.add_shifted(unshifted);
                self.moves.push(Move { from, to });
            }
        }
        self.for_each_column(|indices| {
            let modified = indices.contains(from);
            indices.erase_at(from);
            if modified {
                indices.insert_at(to, 1);
            } else {
                indices.shift_for_insert_at(to, 1);
            }
        });
    }

    /// `finalize()`
    pub(crate) fn finalize(mut self) -> CollectionChangeSet {
        // Calculate which indices in the old collection were modified
        let mut modifications_in_old = self.modifications.clone();
        modifications_in_old.erase_all_at(&self.insertions);
        modifications_in_old.shift_for_insert_all_at(&self.deletions);

        // We don't want insertions in the final modification set
        self.modifications.remove_all(&self.insertions);

        CollectionChangeSet {
            deletions: self.deletions,
            insertions: self.insertions,
            modifications: modifications_in_old,
            modifications_new: self.modifications,
            moves: self.moves,
            collection_root_was_deleted: self.collection_root_was_deleted,
            collection_was_cleared: self.collection_was_cleared,
            columns: self.columns,
        }
    }
}

// ---------------------------------------------------------------------------
// Differences between two sequences
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct RowInfo {
    key: i64,
    previous: Option<usize>,
    index: usize,
}

/// A key and its index in the sequence.
#[derive(Clone, Copy)]
struct Row {
    key: i64,
    index: usize,
}

/// A part that both sequences have.
#[derive(Clone, Copy)]
struct Match {
    /// Where it begins in the old and in the new sequence.
    i: usize,
    j: usize,
    size: usize,
    /// How many of its rows were modified, if that was counted.
    modified: Option<usize>,
}

/// `LongestCommonSubsequenceCalculator`: `a` is sorted by index, and `b` by key.
struct LongestCommonSubsequence<'a> {
    modified: &'a IndexSet,
    a: &'a [Row],
    b: &'a [Row],
    matches: Vec<Match>,
}

impl LongestCommonSubsequence<'_> {
    /// The longest part that `begin1..end1` of `a` and `begin2..end2` of `b` have in common.
    fn find_longest_match(&self, begin1: usize, end1: usize, begin2: usize, end2: usize) -> Match {
        // The length of the match that ends at each `j`, for the previous and for the current row.
        let mut previous: Vec<(usize, usize)> = Vec::new();
        let mut current: Vec<(usize, usize)> = Vec::new();
        let mut best = Match { i: begin1, j: begin2, size: 0, modified: Some(0) };
        for i in begin1..end1 {
            core::mem::swap(&mut previous, &mut current);
            current.clear();

            let key = self.a[i].key;
            let first = self.b.partition_point(|row| row.key < key);
            let same = self.b[first..].iter().take_while(|row| row.key == key).map(|row| row.index);
            for j in same.skip_while(|&j| j < begin2).take_while(|&j| j < end2) {
                let size = previous.iter().find(|(k, _)| k + 1 == j).map_or(1, |(_, len)| len + 1);
                current.push((j, size));
                let found = Match { i: (i + 1).wrapping_sub(size), j: (j + 1).wrapping_sub(size), size, modified: None };
                if size > best.size {
                    best = found;
                } else if size == best.size {
                    // Given two equal-length matches, prefer the one with fewer modified rows
                    let count = |last: usize| self.modified.count((last + 1).wrapping_sub(size), last + 1);
                    let modified = *best.modified.get_or_insert_with(|| count(best.j));
                    if count(j) < modified {
                        best = Match { modified: Some(count(j)), ..found };
                    }
                }
            }
        }
        best
    }

    fn find_longest_matches(&mut self, begin1: usize, end1: usize, begin2: usize, end2: usize) {
        let m = self.find_longest_match(begin1, end1, begin2, end2);
        if m.size == 0 {
            return;
        }
        if m.i > begin1 && m.j > begin2 {
            self.find_longest_matches(begin1, m.i, begin2, m.j);
        }
        self.matches.push(m);
        // C++ compares the first one with `end2` too.
        if m.i + m.size < end2 && m.j + m.size < end2 {
            self.find_longest_matches(m.i + m.size, end1, m.j + m.size, end2);
        }
    }
}

fn calculate_moves_sorted(rows: &[RowInfo], changes: &mut CollectionChangeBuilder) {
    // The old and the new sequence, without the rows that only one of them has.
    let mut a: Vec<Row> =
        rows.iter().map(|row| Row { key: row.key, index: row.previous.expect("the row is in both") }).collect();
    a.sort_unstable_by_key(|row| (row.index, row.key));

    // Find the first index which differs, and skip everything else if there aren't any
    let Some(first_difference) = a.iter().zip(rows).position(|(old, new)| old.key != new.key) else { return };

    let mut b: Vec<Row> = rows.iter().enumerate().map(|(index, row)| Row { key: row.key, index }).collect();
    b.sort_unstable_by_key(|row| (row.key, row.index));

    let mut calculator =
        LongestCommonSubsequence { modified: &changes.modifications, a: &a, b: &b, matches: Vec::new() };
    calculator.find_longest_matches(first_difference, a.len(), first_difference, b.len());
    let mut matches = calculator.matches;
    matches.push(Match { i: a.len(), j: b.len(), size: 0, modified: None });

    // And then insert and delete rows as needed to align them
    let (mut i, mut j) = (first_difference, first_difference);
    for m in matches {
        while i < m.i {
            changes.deletions.add(a[i].index);
            i += 1;
        }
        while j < m.j {
            changes.insertions.add(rows[j].index);
            j += 1;
        }
        i += m.size;
        j += m.size;
    }
}

fn row_info(keys: impl Iterator<Item = i64>) -> Vec<RowInfo> {
    let mut rows: Vec<_> = keys.enumerate().map(|(index, key)| RowInfo { key, previous: None, index }).collect();
    sort(&mut rows, |a, b| a.key < b.key);
    rows
}

impl CollectionChangeBuilder {
    /// `calculate(old, new, did_change, in_table_order)`: which rows must be inserted and deleted to turn `old` into
    /// `new`, and those of both for which `did_change` is true.
    pub(crate) fn calculate(
        old: impl Iterator<Item = i64>,
        new: impl Iterator<Item = i64>,
        mut did_change: impl FnMut(i64) -> bool,
        in_table_order: bool,
    ) -> Self {
        let mut changes = CollectionChangeBuilder::default();
        let mut new = row_info(new);
        let mut unseen = new.iter_mut().peekable();
        for old in row_info(old) {
            while let Some(row) = unseen.next_if(|row| row.key < old.key) {
                changes.insertions.add(row.index);
            }
            match unseen.next_if(|row| row.key == old.key) {
                Some(row) => row.previous = Some(old.index),
                None => changes.deletions.add(old.index),
            }
        }
        for row in unseen {
            changes.insertions.add(row.index);
        }

        // The new insertions are not needed for the further calculations
        new.retain(|row| row.previous.is_some());
        new.sort_unstable_by_key(|row| row.index);

        for row in &new {
            if did_change(row.key) {
                changes.modifications.add(row.index);
            }
        }
        if !in_table_order {
            calculate_moves_sorted(&new, &mut changes);
        }
        changes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random_sequence(random: &mut impl FnMut(u64) -> usize) -> Vec<i64> {
        (0..random(12)).map(|_| random(10) as i64).collect()
    }

    fn random_numbers() -> impl FnMut(u64) -> usize {
        let mut state = 7u64;
        move |below| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((state >> 33) % below) as usize
        }
    }

    /// Applies the deletions and the insertions to `old`.
    fn apply(old: &[i64], new: &[i64], deletions: &IndexSet, insertions: &IndexSet) -> Vec<i64> {
        let mut rows = old.to_vec();
        for i in deletions.iter().collect::<Vec<_>>().into_iter().rev() {
            rows.remove(i);
        }
        insertions.iter().for_each(|i| rows.insert(i, new[i]));
        rows
    }

    #[test]
    fn calculated_changes_lead_to_the_new_sequence() {
        let mut random = random_numbers();
        for _ in 0..20_000 {
            let (old, new) = (random_sequence(&mut random), random_sequence(&mut random));
            let c = CollectionChangeBuilder::calculate(old.iter().copied(), new.iter().copied(), |k| k % 3 == 0, false);
            assert_eq!(apply(&old, &new, &c.deletions, &c.insertions), new, "{old:?} {c:?}");
        }
    }

    #[test]
    fn recorded_and_merged_changes_lead_to_the_new_sequence() {
        let mut random = random_numbers();
        for _ in 0..20_000 {
            let old: Vec<i64> = (0..random(8) as i64).collect();
            let mut now = old.clone();
            let mut all = CollectionChangeBuilder::default();
            let mut next = 100;
            for _ in 0..1 + random(3) {
                let mut c = CollectionChangeBuilder::default();
                for _ in 0..random(6) {
                    let index = random(now.len() as u64 + 1);
                    match random(8) {
                        0..=2 => {
                            now.insert(index, next);
                            c.insert(index);
                            next += 1;
                        }
                        3 | 4 if index < now.len() => {
                            now.remove(index);
                            c.erase(index);
                        }
                        5 | 6 if index < now.len() => {
                            let to = random(now.len() as u64);
                            if to != index {
                                let row = now.remove(index);
                                now.insert(to, row);
                                c.move_element(index, to);
                            }
                        }
                        7 if random(4) == 0 => {
                            c.clear(now.len());
                            now.clear();
                        }
                        _ => {}
                    }
                }
                all.merge(c);
            }
            for m in &all.moves {
                assert!(all.deletions.contains(m.from) && all.insertions.contains(m.to), "{all:?}");
                assert_eq!(old[m.from], now[m.to]);
            }
            assert_eq!(apply(&old, &now, &all.deletions, &all.insertions), now, "{old:?} {all:?}");
        }
    }
}
