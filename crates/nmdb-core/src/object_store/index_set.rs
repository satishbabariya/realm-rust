//! Port of `object-store/index_set.cpp`: a set of indices, as sorted ranges.
//!
//! C++ has the ranges in chunks of 256, so that a change in the middle moves less memory. That is not visible
//! from outside, except for a bug: `count(start, end)` leaves out the indices of the last chunk if `end` is inside
//! its first range. This port has one vector, and counts them.

#![forbid(unsafe_code)]

/// The indices from `start` up to, but without, `end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    pub(crate) start: usize,
    pub(crate) end: usize,
}

impl Range {
    const fn len(self) -> usize {
        self.end - self.start
    }
}

/// `IndexSet`: the ranges are sorted, not empty, and there is a gap between each two.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct IndexSet(Vec<Range>);

/// Puts sorted ranges together to a set.
struct Builder(Vec<Range>);

impl Builder {
    /// Adds a range that starts at or after the end of the last one.
    fn push(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        match self.0.last_mut() {
            Some(last) if last.end >= start => last.end = last.end.max(end),
            _ => self.0.push(Range { start, end }),
        }
    }
}

impl IndexSet {
    pub(crate) const fn new() -> Self {
        IndexSet(Vec::new())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn ranges(&self) -> &[Range] {
        &self.0
    }

    /// `as_indexes()`
    pub(crate) fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().flat_map(|range| range.start..range.end)
    }

    /// The position of the first range that ends after `index`.
    fn find(&self, index: usize) -> usize {
        self.0.partition_point(|range| range.end <= index)
    }

    pub(crate) fn contains(&self, index: usize) -> bool {
        self.0.get(self.find(index)).is_some_and(|range| range.start <= index)
    }

    /// `count()`: how many indices there are.
    pub(crate) fn len(&self) -> usize {
        self.0.iter().map(|range| range.len()).sum()
    }

    /// `count(start, end)`: how many of the indices from `start` up to `end` there are.
    pub(crate) fn count(&self, start: usize, end: usize) -> usize {
        self.0[self.find(start)..]
            .iter()
            .take_while(|range| range.start < end)
            .map(|range| range.end.min(end) - range.start.max(start))
            .sum()
    }

    pub(crate) fn add(&mut self, index: usize) {
        self.add_at(self.find(index), index);
    }

    /// `do_add()`: `at` is the position of the first range that ends after `index`.
    fn add_at(&mut self, at: usize, index: usize) {
        if self.0.get(at).is_some_and(|range| range.start <= index) {
            return;
        }
        let joins_next = self.0.get(at).is_some_and(|range| range.start == index + 1);
        let joins_previous = at > 0 && self.0[at - 1].end == index;
        match (joins_previous, joins_next) {
            (true, true) => {
                self.0[at - 1].end = self.0[at].end;
                self.0.remove(at);
            }
            (true, false) => self.0[at - 1].end = index + 1,
            (false, true) => self.0[at].start = index,
            (false, false) => self.0.insert(at, Range { start: index, end: index + 1 }),
        }
    }

    pub(crate) fn add_all(&mut self, other: &IndexSet) {
        if other.is_empty() {
            return;
        }
        let mut built = Builder(Vec::with_capacity(self.0.len()));
        let mut ranges = core::mem::take(&mut self.0).into_iter().peekable();
        for &Range { start, end } in &other.0 {
            while let Some(range) = ranges.next_if(|range| range.start <= start) {
                built.push(range.start, range.end);
            }
            built.push(start, end);
        }
        for range in ranges {
            built.push(range.start, range.end);
        }
        self.0 = built.0;
    }

    /// `add_shifted(index)`: adds the index that is number `index` of those which are not in the set, and
    /// returns it.
    pub(crate) fn add_shifted(&mut self, mut index: usize) -> usize {
        let mut at = 0;
        while let Some(range) = self.0.get(at).filter(|range| range.start <= index) {
            index += range.len();
            at += 1;
        }
        self.add_at(at, index);
        index
    }

    /// `add_shifted_by(shifted_by, values)`: adds those of `values` which are not in `shifted_by`, each
    /// unshifted by `shifted_by` and then shifted by this set.
    pub(crate) fn add_shifted_by(&mut self, shifted_by: &IndexSet, values: &IndexSet) {
        if values.is_empty() {
            return;
        }
        let mut built = Builder(Vec::with_capacity(self.0.len()));
        let mut old = core::mem::take(&mut self.0).into_iter().peekable();
        let mut shifts = shifted_by.0.iter().peekable();
        let (mut skip_until, mut old_shift, mut new_shift) = (0, 0, 0);
        for index in values.iter() {
            while let Some(range) = shifts.next_if(|range| range.start <= index) {
                new_shift += range.len();
                skip_until = range.end;
            }
            if index < skip_until {
                continue;
            }
            while let Some(range) = old.next_if(|range| range.start <= index - new_shift + old_shift) {
                built.push(range.start, range.end);
                old_shift += range.len();
            }
            let index = index - new_shift + old_shift;
            built.push(index, index + 1);
        }
        for range in old {
            built.push(range.start, range.end);
        }
        self.0 = built.0;
    }

    /// `set(len)`: the indices up to `len`.
    pub(crate) fn set(&mut self, len: usize) {
        self.0.clear();
        if len != 0 {
            self.0.push(Range { start: 0, end: len });
        }
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    /// `insert_at(index, count)`: makes room for the new indices, and adds them.
    pub(crate) fn insert_at(&mut self, index: usize, count: usize) {
        let at = self.find(index);
        let inside = self.0.get(at).is_some_and(|range| range.start <= index);
        let after = if inside {
            self.0[at].end += count;
            at + 1
        } else {
            at
        };
        self.shift_from(after, count);
        if !inside {
            // The next range starts after the new ones, but the previous one can end before them.
            if at > 0 && self.0[at - 1].end == index {
                self.0[at - 1].end += count;
            } else {
                self.0.insert(at, Range { start: index, end: index + count });
            }
        }
    }

    fn shift_from(&mut self, at: usize, count: usize) {
        for range in &mut self.0[at..] {
            range.start += count;
            range.end += count;
        }
    }

    /// `insert_at(positions)`: makes room for all of them, and adds them.
    pub(crate) fn insert_all_at(&mut self, positions: &IndexSet) {
        self.shift_for(positions, true);
    }

    /// `shift_for_insert_at(index, count)`: makes room for new indices, without adding them.
    pub(crate) fn shift_for_insert_at(&mut self, index: usize, count: usize) {
        let mut at = self.find(index);
        if let Some(range) = self.0.get(at).copied().filter(|range| range.start < index) {
            self.0[at].end = index;
            at += 1;
            self.0.insert(at, Range { start: index, end: range.end });
        }
        self.shift_from(at, count);
    }

    /// `shift_for_insert_at(positions)`
    pub(crate) fn shift_for_insert_all_at(&mut self, positions: &IndexSet) {
        self.shift_for(positions, false);
    }

    fn shift_for(&mut self, positions: &IndexSet, add: bool) {
        if positions.is_empty() || (self.is_empty() && !add) {
            return;
        }
        let mut built = Builder(Vec::with_capacity(self.0.len()));
        let mut shift = 0;
        let mut inserted = positions.0.iter().peekable();
        for &Range { mut start, end } in &self.0 {
            while start < end {
                let Some(next) = inserted.peek() else { break };
                if start + shift < next.start {
                    // Those that end up before the next position.
                    let part = end.min(next.start - shift);
                    built.push(start + shift, part + shift);
                    start = part;
                } else {
                    if add {
                        built.push(next.start, next.end);
                    }
                    shift += next.len();
                    inserted.next();
                }
            }
            built.push(start + shift, end + shift);
        }
        if add {
            for range in inserted {
                built.push(range.start, range.end);
            }
        }
        self.0 = built.0;
    }

    /// `erase_at(index)`: removes the index, and those after it move up.
    pub(crate) fn erase_at(&mut self, index: usize) {
        let mut at = self.find(index);
        if let Some(range) = self.0.get_mut(at) {
            if range.start <= index {
                range.end -= 1;
                if range.start == range.end {
                    self.0.remove(at);
                } else {
                    at += 1;
                }
            } else if at > 0 && self.0[at - 1].end + 1 == self.0[at].start {
                self.0[at - 1].end = self.0[at].end - 1;
                self.0.remove(at);
            }
        }
        for range in &mut self.0[at..] {
            range.start -= 1;
            range.end -= 1;
        }
    }

    /// `erase_at(positions)`
    pub(crate) fn erase_all_at(&mut self, positions: &IndexSet) {
        if self.is_empty() || positions.is_empty() {
            return;
        }
        let mut built = Builder(Vec::with_capacity(self.0.len()));
        let mut shift = 0;
        let mut erased = positions.0.iter().copied().peekable();
        for &Range { mut start, end } in &self.0 {
            while start < end {
                let Some(next) = erased.peek_mut().filter(|next| next.start < end) else { break };
                if start < next.start {
                    built.push(start - shift, next.start - shift);
                    start = next.start;
                }
                // Both are at or after `next.start` now.
                shift += end.min(next.end) - next.start;
                start = start.max(end.min(next.end));
                if next.end <= end {
                    erased.next();
                } else {
                    next.start = end;
                }
            }
            built.push(start - shift, end.max(start) - shift);
        }
        self.0 = built.0;
    }

    /// `erase_or_unshift(index)`: like `erase_at()`. Returns the index without those of the set before it, or
    /// `None` if it was in the set.
    pub(crate) fn erase_or_unshift(&mut self, index: usize) -> Option<usize> {
        let unshifted = (!self.contains(index)).then(|| self.unshift(index));
        self.erase_at(index);
        unshifted
    }

    /// `remove(index, count)`
    pub(crate) fn remove(&mut self, index: usize) {
        self.remove_range(Range { start: index, end: index + 1 });
    }

    fn remove_range(&mut self, removed: Range) {
        let first = self.find(removed.start);
        let last = first + self.0[first..].partition_point(|range| range.start < removed.end);
        let Some((left, right)) = self.0[first..last].first().zip(self.0[first..last].last()) else {
            return;
        };
        let kept = [
            Range { start: left.start, end: removed.start },
            Range { start: removed.end, end: right.end },
        ];
        self.0.splice(first..last, kept.into_iter().filter(|range| range.start < range.end));
    }

    /// `remove(values)`
    pub(crate) fn remove_all(&mut self, values: &IndexSet) {
        for &range in &values.0 {
            self.remove_range(range);
        }
    }

    /// `shift(index)`: the index that is number `index` of those which are not in the set.
    pub(crate) fn shift(&self, mut index: usize) -> usize {
        for range in &self.0 {
            if range.start > index {
                break;
            }
            index += range.len();
        }
        index
    }

    /// `unshift(index)`: how many smaller indices are not in the set.
    pub(crate) fn unshift(&self, index: usize) -> usize {
        index - self.count(0, index)
    }
}

impl FromIterator<usize> for IndexSet {
    fn from_iter<I: IntoIterator<Item = usize>>(indices: I) -> Self {
        let mut set = IndexSet::new();
        indices.into_iter().for_each(|index| set.add(index));
        set
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// The simplest implementation of each function.
    fn model(set: &IndexSet) -> BTreeSet<usize> {
        for pair in set.0.windows(2) {
            assert!(pair[0].end < pair[1].start, "{set:?}");
        }
        assert!(set.0.iter().all(|range| range.start < range.end), "{set:?}");
        set.iter().collect()
    }

    fn insert_at(set: &BTreeSet<usize>, index: usize, add: bool) -> BTreeSet<usize> {
        let mut moved: BTreeSet<_> = set.iter().map(|&i| if i >= index { i + 1 } else { i }).collect();
        if add {
            moved.insert(index);
        }
        moved
    }

    fn erase_at(set: &BTreeSet<usize>, index: usize) -> BTreeSet<usize> {
        set.iter().filter(|&&i| i != index).map(|&i| if i > index { i - 1 } else { i }).collect()
    }

    #[test]
    fn like_a_set_of_numbers() {
        let mut state = 1u64;
        let mut random = move |below: u64| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((state >> 33) % below) as usize
        };
        for _ in 0..20_000 {
            let mut some = |n: u64, below: u64| -> IndexSet { (0..random(n)).map(|_| random(below)).collect() };
            let (set, other) = (some(12, 24), some(8, 30));
            let (start, count) = (random(28), 1 + random(4));
            let (m, o) = (model(&set), model(&other));
            assert_eq!(set.len(), m.len());
            assert_eq!(set.contains(start), m.contains(&start));
            assert_eq!(set.count(start, start + count), m.range(start..start + count).count());
            assert_eq!(set.unshift(start), start - m.range(..start).count());
            let free = (0..).filter(|i| !m.contains(i)).nth(start).unwrap();
            assert_eq!(set.shift(start), free);

            let check = |change: &dyn Fn(&mut IndexSet), expected: BTreeSet<usize>| {
                let mut changed = set.clone();
                change(&mut changed);
                assert_eq!(model(&changed), expected, "{set:?} {other:?} {start} {count}");
            };
            check(&|s| s.add(start), m.iter().copied().chain([start]).collect());
            check(&|s| s.add_all(&other), m.union(&o).copied().collect());
            check(&|s| assert_eq!(s.add_shifted(start), free), m.iter().copied().chain([free]).collect());
            let shifted = o.iter().filter(|i| !m.contains(i)).map(|&i| {
                let unshifted = i - m.range(..i).count();
                (0..).filter(|i| !o.contains(i)).nth(unshifted).unwrap()
            });
            let mut target = other.clone();
            target.add_shifted_by(&set, &other);
            assert_eq!(model(&target), o.iter().copied().chain(shifted).collect());
            check(&|s| s.remove(start), m.iter().copied().filter(|&i| i != start).collect());
            check(&|s| s.remove_all(&other), m.difference(&o).copied().collect());
            check(&|s| s.erase_at(start), erase_at(&m, start));
            check(&|s| s.erase_all_at(&other), o.iter().rev().fold(m.clone(), |s, &i| erase_at(&s, i)));
            check(&|s| s.insert_at(start, count), (0..count).fold(m.clone(), |s, _| insert_at(&s, start, true)));
            check(&|s| s.insert_all_at(&other), o.iter().fold(m.clone(), |s, &i| insert_at(&s, i, true)));
            check(&|s| s.shift_for_insert_at(start, count), (0..count).fold(m.clone(), |s, _| insert_at(&s, start, false)));
            check(&|s| s.shift_for_insert_all_at(&other), o.iter().fold(m.clone(), |s, &i| insert_at(&s, i, false)));
            let mut erased = set.clone();
            let unshifted = erased.erase_or_unshift(start);
            assert_eq!(unshifted, (!m.contains(&start)).then(|| start - m.range(..start).count()));
        }
    }
}
