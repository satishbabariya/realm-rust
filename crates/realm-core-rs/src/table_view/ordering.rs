//! The descriptors that a view is sorted, made distinct and limited by.

use super::TableView;
use crate::sort_descriptor::{execute_on_keys, execute_on_pairs, ColumnKey, IndexPair, IndexPairs};
pub(crate) use crate::sort_descriptor::DescriptorOrdering;

impl TableView {

    /// `distinct(column)`
    pub(crate) fn distinct_by(&self, column: i64) {
        self.ordering.append_distinct(vec![vec![ColumnKey::new(column)]]); // Throws
        self.collect_dependencies(); // Throws
        self.do_sync(); // Throws
    }

    /// `m_descriptor_ordering.collect_dependencies(m_table)`
    pub(super) fn collect_dependencies(&self) {
        self.ordering.collect_dependencies(self.table()); // Throws
    }

    /// `do_apply_descriptors`: sorts, filters and shortens the keys as `ordering` says.
    pub(super) fn apply_descriptors(&self, ordering: &DescriptorOrdering) {
        if ordering.len() == 0 || self.len() == 0 {
            return;
        }
        // The keys of a step that needs them with their indexes. Keys without an object go to the end.
        let mut pairs = IndexPairs::default();
        let mut in_pairs = false;
        let mut num_detached = 0;
        let mut len = self.len();
        let take_from_pairs = |pairs: &IndexPairs, num_detached: usize| {
            self.keys.clear();
            pairs.pairs.iter().for_each(|pair| self.keys.push(pair.key)); // Throws
            (0..num_detached).for_each(|_| self.keys.push(super::NULL_KEY)); // Throws
        };
        ordering.with_descriptors(|descriptors| {
            for (ndx, descriptor) in descriptors.iter().enumerate() {
                let next = descriptors.get(ndx + 1);
                if descriptor.needs_index_pairs() {
                    if !in_pairs {
                        pairs.pairs.clear();
                        pairs.pairs.reserve(len); // Throws
                        for ndx in 0..len {
                            let key = self.keys.at(ndx);
                            // Throws
                            if self.has_object(key) {
                                pairs.pairs.push(IndexPair::new(key, ndx));
                            } else {
                                num_detached += 1;
                            }
                        }
                        in_pairs = true;
                    }
                    execute_on_pairs(descriptor, self.table(), &mut pairs, next); // Throws
                } else {
                    if core::mem::replace(&mut in_pairs, false) {
                        take_from_pairs(&pairs, num_detached); // Throws
                    }
                    execute_on_keys(descriptor, &self.keys);
                    len = self.len();
                }
            }
        });
        if in_pairs {
            take_from_pairs(&pairs, num_detached); // Throws
        }
    }
}
