//! `ClusterColumn`: the values of the column that an index is for.

use super::Value;
use crate::cluster_tree::{ClusterTree, Step};
use crate::collection_parent::elem::StrE;
use crate::lst::Lst;
use crate::obj::{col_has, ATTR_COLLECTION};
use crate::table::Table;

/// The table must be attached and have the column when something uses this.
#[derive(Clone, Copy)]
pub(crate) struct ClusterColumn {
    table: &'static Table,
    key: i64,
    /// This is a full-text index: it has the words of the strings.
    pub(super) tokenize: bool,
    /// The index has the complete strings, and values are not read from the column.
    pub(super) full_word: bool,
}

impl ClusterColumn {
    /// `ClusterColumn(tree, column_key, type)`
    pub(crate) fn new(table: &'static Table, key: i64, tokenize: bool) -> Self {
        let full_word = tokenize || col_has(key, ATTR_COLLECTION);
        ClusterColumn { table, key, tokenize, full_word }
    }

    fn tree(&self) -> &ClusterTree {
        &self.table.clusters
    }

    /// `get_value(key)`. Throws if there is no such object.
    pub(super) fn value(&self, key: i64) -> Value<'_> {
        Value(self.tree().value(key, self.key)) // Throws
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
