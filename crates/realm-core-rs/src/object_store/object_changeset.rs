//! Port of `object-store/object_changeset.cpp`: what changed in the objects of a table.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

/// `ObjectChangeSet`: the keys of the objects that were changed.
#[derive(Default)]
pub(crate) struct ObjectChangeSet {
    deletions: HashSet<i64>,
    insertions: HashSet<i64>,
    /// The changed columns of each modified object.
    modifications: HashMap<i64, HashSet<i64>>,
}

impl ObjectChangeSet {
    pub(crate) fn is_empty(&self) -> bool {
        self.deletions.is_empty() && self.insertions.is_empty() && self.modifications.is_empty()
    }

    /// Whether an object was modified or inserted.
    pub(crate) fn has_modifications_or_insertions(&self) -> bool {
        !self.modifications.is_empty() || !self.insertions.is_empty()
    }

    pub(crate) fn object_created(&mut self, obj: i64) {
        self.insertions.insert(obj);
    }

    pub(crate) fn object_removed(&mut self, obj: i64) {
        self.modifications.remove(&obj);
        if !self.insertions.remove(&obj) {
            self.deletions.insert(obj);
        }
    }

    pub(crate) fn object_modified(&mut self, obj: i64, col: i64) {
        // don't report modifications on new objects
        if !self.insertions.contains(&obj) {
            self.modifications.entry(obj).or_default().insert(col);
        }
    }

    pub(crate) fn is_deleted(&self, obj: i64) -> bool {
        self.deletions.contains(&obj)
    }

    pub(crate) fn is_inserted(&self, obj: i64) -> bool {
        self.insertions.contains(&obj)
    }

    /// `modifications_contains(obj, filter)`: whether one of these columns was changed, or any column if the filter is
    /// empty.
    pub(crate) fn is_modified(&self, obj: i64, filter: &[i64]) -> bool {
        self.modified_columns(obj)
            .is_some_and(|columns| filter.is_empty() || filter.iter().any(|col| columns.contains(col)))
    }

    /// `get_columns_modified(obj)`
    pub(crate) fn modified_columns(&self, obj: i64) -> Option<&HashSet<i64>> {
        self.modifications.get(&obj)
    }
}
