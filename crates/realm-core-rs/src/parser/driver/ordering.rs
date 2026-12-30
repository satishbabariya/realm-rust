//! `DescriptorOrderingNode::visit`: SORT / DISTINCT / LIMIT clauses.

use super::link_chain::LinkChain;
use super::*;
use crate::parser::syntax::{Clause, Path};
use crate::sort_descriptor::{ColumnKey, ColumnPath, Descriptor, DescriptorOrdering};

impl Driver<'_> {
    pub(super) fn ordering(&self, clauses: &[Clause]) -> Option<DescriptorOrdering> {
        if clauses.is_empty() {
            return None;
        }
        let ordering = DescriptorOrdering::new();
        for clause in clauses {
            match clause {
                Clause::Limit(limit) => ordering.append_limit(*limit),
                Clause::Distinct(paths) => {
                    ordering.append_distinct(paths.iter().map(|path| self.columns(path, b"distinct")).collect())
                }
                Clause::Sort(paths) => {
                    let columns = paths.iter().map(|(path, _)| self.columns(path, b"sort")).collect();
                    let ascending = paths.iter().map(|&(_, is_ascending)| is_ascending).collect();
                    ordering.prepend_sort(Descriptor::sort(columns, ascending)) // Throws
                }
            }
        }
        Some(ordering)
    }

    /// The columns of a path. Throws if there is no such property.
    fn columns(&self, path: &Path, clause: &[u8]) -> ColumnPath {
        let mut columns = ColumnPath::new();
        let mut chain = LinkChain::new(self.base_table, None);
        for (ndx, item) in path.items.iter().enumerate() {
            let name = self.mapping.translate(chain.current_table, key_of(item)); // Throws
            // After a dictionary comes a key in it.
            if let Some(last) = columns.last_mut().filter(|last: &&mut ColumnKey| is_dictionary(last.col)) {
                last.key = Some(name.into());
                continue;
            }
            let Some(column) = column_key(chain.current_table, &name) else {
                let fmt = c"No property '%1' found on object type '%2' specified in '%3' clause";
                let values = [Printable::bytes(&name), class_name(chain.current_table), Printable::bytes(clause)];
                throw_fmt(QueryError::Query, fmt, &values)
            };
            columns.push(ColumnKey::new(column));
            if ndx + 1 < path.items.len() {
                chain.add(column); // Throws
            }
        }
        columns
    }
}
