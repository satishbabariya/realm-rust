//! What `std::map`, `std::set` and `std::multimap` are for database: values in order, in a vector.
//!
//! The values are kept sorted, so iteration, `lower_bound` and the place of a new value equal to others (after them, as
//! `std::multimap::emplace` puts it) are those of the C++ tree. An insertion or a removal moves the values after it,
//! which is fast for the maps of database: the free blocks of a file, the versions that are still read, the tables to clear
//! and the keys of an index search. The order of equal values decides which free block is used, so it is part of the
//! file format.

#![forbid(unsafe_code)]
// The unit tests use only some of it.
#![cfg_attr(test, allow(dead_code))]

use core::cmp::Ordering;

/// A `std::map` or `std::set` with values of `T`. For a map, that is the pair.
pub(crate) struct RbTree<T> {
    values: Vec<T>,
}

impl<T> Default for RbTree<T> {
    fn default() -> Self {
        RbTree { values: Vec::new() }
    }
}

impl<T> RbTree<T> {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn len(&self) -> usize {
        self.values.len()
    }

    /// The values in order.
    pub(crate) fn iter(&self) -> core::slice::Iter<'_, T> {
        self.values.iter()
    }

    /// `clear()`
    pub(crate) fn clear(&mut self) {
        self.values.clear();
    }

    /// `= std::move(src)`: leaves `src` empty.
    pub(crate) fn take_from(&mut self, src: &mut Self) {
        self.values = core::mem::take(&mut src.values);
    }

    /// `insert`, and `emplace` of a map after a search: when no value is equal to the key (`order` gives how a value
    /// compares with it), the value that `make` gives goes in its place. Returns the new or the equal value.
    pub(crate) fn insert_unique(&mut self, order: impl Fn(&T) -> Ordering, make: impl FnOnce() -> T) -> &mut T {
        let ndx = match self.values.binary_search_by(order) {
            Ok(ndx) => ndx,
            Err(ndx) => {
                self.values.insert(ndx, make()); // Throws
                ndx
            }
        };
        &mut self.values[ndx]
    }
}

/// A place in a tree: a value, or the end. It borrows the tree, so all changes go through it.
///
/// The values may be equal to each other, as in a `std::multimap`.
pub(crate) struct Cursor<'a, T> {
    tree: &'a mut RbTree<T>,
    /// The index of the value, or the number of values at the end.
    ndx: usize,
}

impl<'a, T> Cursor<'a, T> {
    /// `end()`
    pub(crate) fn end(tree: &'a mut RbTree<T>) -> Self {
        let ndx = tree.len();
        Cursor { tree, ndx }
    }

    /// The tree.
    pub(crate) fn tree(&self) -> &RbTree<T> {
        self.tree
    }

    /// The value here, or `None` at the end.
    pub(crate) fn value(&self) -> Option<&T> {
        self.tree.values.get(self.ndx)
    }

    /// As [`value`](Self::value). A change must not affect the order.
    pub(crate) fn value_mut(&mut self) -> Option<&mut T> {
        self.tree.values.get_mut(self.ndx)
    }

    /// `--it`. Returns false at the first value, or if there is none, and then stays there.
    pub(crate) fn move_back(&mut self) -> bool {
        if self.ndx == 0 {
            return false;
        }
        self.ndx -= 1;
        true
    }

    /// `end()`
    pub(crate) fn move_to_end(&mut self) {
        self.ndx = self.tree.len();
    }

    /// `++it`. Stays at the end.
    pub(crate) fn advance(&mut self) {
        self.ndx = (self.ndx + 1).min(self.tree.len());
    }

    /// `lower_bound`: goes to the first value for which `is_less` is false. The values for which it is
    /// true must be before all others.
    pub(crate) fn seek(&mut self, is_less: impl Fn(&T) -> bool) {
        self.ndx = self.tree.values.partition_point(is_less);
    }

    /// `_M_emplace_equal`: adds a value before the first one for which `is_greater` is true, and goes
    /// there. The values for which it is true must be after all others.
    pub(crate) fn insert_equal(&mut self, value: T, is_greater: impl Fn(&T) -> bool) {
        self.ndx = self.tree.values.partition_point(|other| !is_greater(other));
        self.tree.values.insert(self.ndx, value); // Throws
    }

    /// `erase(it)`: removes the value here and goes to the end. `None` if this was the end already.
    pub(crate) fn remove(&mut self) -> Option<T> {
        self.value()?;
        let value = self.tree.values.remove(self.ndx);
        self.move_to_end();
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_values_go_after_the_others() {
        let mut tree = RbTree::new();
        let mut cursor = Cursor::end(&mut tree);
        for (key, n) in [(2, 'a'), (1, 'b'), (2, 'c'), (3, 'd'), (2, 'e')] {
            cursor.insert_equal((key, n), |other: &(i32, char)| other.0 > key);
        }
        let order: String = tree.iter().map(|v| v.1).collect();
        assert_eq!(order, "baced");
        let mut cursor = Cursor::end(&mut tree);
        cursor.seek(|v: &(i32, char)| v.0 < 2);
        assert_eq!(cursor.value(), Some(&(2, 'a')));
        assert!(cursor.move_back());
        assert_eq!(cursor.value(), Some(&(1, 'b')));
        assert!(!cursor.move_back());
        assert_eq!(cursor.remove(), Some((1, 'b')));
        assert_eq!(cursor.value(), None);
    }

    #[test]
    fn unique_values_are_found() {
        let mut set = RbTree::new();
        for key in [5i64, 1, 5, 3] {
            set.insert_unique(|other: &i64| other.cmp(&key), || key);
        }
        assert_eq!(set.iter().copied().collect::<Vec<_>>(), [1, 3, 5]);
    }
}
