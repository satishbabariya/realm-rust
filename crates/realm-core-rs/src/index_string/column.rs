//! `ClusterColumn`: the values of the column that an index is for.

use super::Value;
use crate::cluster_tree::{ClusterTree, Step};
use crate::collection_parent::elem::StrE;
use crate::lst::Lst;
use crate::obj::{col_has, ATTR_COLLECTION};

/// Having one says that its tree is that of a table which is attached and has the column.
#[derive(Clone, Copy)]
pub(crate) struct ClusterColumn {
    tree: *const ClusterTree,
    key: i64,
    /// This is a full-text index: it has the words of the strings.
    pub(super) tokenize: bool,
    /// The index has the complete strings, and values are not read from the column.
    pub(super) full_word: bool,
}

impl ClusterColumn {
    /// `ClusterColumn(tree, column_key, type)`
    ///
    /// # Safety
    /// `tree` must be that of a table that has the column, for as long as the index is used.
    pub(crate) unsafe fn new(tree: *const ClusterTree, key: i64, tokenize: bool) -> Self {
        let full_word = tokenize || col_has(key, ATTR_COLLECTION);
        ClusterColumn { tree, key, tokenize, full_word }
    }

    fn tree(&self) -> &ClusterTree {
        // SAFETY: the tree is that of an attached table.
        unsafe { &*self.tree }
    }

    /// `get_value(key)`. Throws if there is no such object.
    pub(super) fn value(&self, key: i64) -> Value<'_> {
        let value = self.tree().get(key).value(self.key); // Throws
        // SAFETY: a string in the table is readable while that does not change.
        unsafe { Value::new(value) }
    }

    /// `get_list(key)`
    pub(super) fn list(&self, key: i64) -> Lst<StrE> {
        let obj = self.tree().get(key); // Throws
        Lst::of(&obj, self.key) // Throws
    }

    /// `get_all_keys()`
    pub(super) fn all_keys(&self) -> Vec<i64> {
        let mut keys = Vec::with_capacity(self.tree().len());
        self.tree().traverse(|cluster| {
            keys.extend((0..cluster.len()).map(|ndx| cluster.key(ndx)));
            Step::Next
        }); // Throws
        keys
    }
}
