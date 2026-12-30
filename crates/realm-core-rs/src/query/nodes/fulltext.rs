//! The search in a full-text index: `StringNodeFulltext`.

use core::ops::Range;
use std::collections::BTreeSet;

use super::{Base, Condition, Description, Evaluator, Node};
use crate::cluster::Cluster;
use crate::index_string::fulltext::find_all_fulltext;
use crate::libstdcxx::LocalVec;
use crate::expr::LinkMap;
use crate::table::index::get_string_index;
use crate::table::Table;
use crate::types::{StringData, TableRef};

/// A `LinkMap`: the links from an object of the query to the one with the text.
#[derive(Clone)]
pub(crate) struct Path(LinkMap);

impl Path {
    /// No links: the column is in the table of the query.
    pub(crate) fn new() -> Self {
        Path(LinkMap::empty())
    }

    /// The links of an expression.
    pub(crate) fn of(links: &LinkMap) -> Self {
        Path(links.clone())
    }

    fn set_table(&mut self, table: TableRef) {
        self.0.set_base_table(table); // Throws
    }

    /// The table at the end.
    pub(crate) fn target(&self) -> &Table {
        let target = self.0.target_table();
        // SAFETY: the path has a table, which the group has.
        unsafe { Table::from_ref(&target) } // Throws
    }

    /// The objects that have such links to one of these.
    fn origins(&self, keys: &[i64]) -> Option<Vec<i64>> {
        if !self.0.has_links() {
            return None;
        }
        let mut all = BTreeSet::new();
        for &key in keys {
            all.extend(self.0.origin_objkeys(key, 0)); // Throws
        }
        Some(all.into_iter().collect())
    }
}

struct Fulltext {
    path: Path,
    /// The text, with a NUL after it, or null.
    text: Option<Box<[u8]>>,
    evaluator: Option<Evaluator>,
}

/// `<path>.<column> FULLTEXT <text>`. The column must have a full-text index.
pub(crate) fn fulltext(text: Option<&[u8]>, column: i64, path: Path) -> Node {
    let text = text.map(|text| [text, b"\0"].concat().into());
    Node::new(column, 10.0, Fulltext { path, text, evaluator: None })
}

impl Fulltext {
    fn text(&self) -> Option<&[u8]> {
        self.text.as_deref().map(|text| &text[..text.len() - 1])
    }
}

impl Condition for Fulltext {
    fn clone_box(&self) -> Box<dyn Condition> {
        Box::new(Fulltext { path: self.path.clone(), text: self.text.clone(), evaluator: None })
    }

    fn set_table(&mut self, base: &Base) {
        self.path.set_table(base.table); // Throws
    }

    fn init(&mut self, base: &mut Base, _will_query_ranges: bool) {
        base.time = 0.0;
        self.evaluator = None;
        let mut matches = LocalVec::new();
        let index = get_string_index(self.path.target(), base.column); // Throws
        // SAFETY: the column has a full-text index. There is a NUL after the text.
        unsafe { find_all_fulltext(index.cast(), &mut matches.0, self.text().map_or(StringData::NULL, StringData::of)) }; // Throws
        let keys = self.path.origins(&matches).unwrap_or_else(|| matches.to_vec()); // Throws
        self.evaluator = Some(Evaluator::of_keys(keys));
    }

    unsafe fn set_cluster(&mut self, _base: &Base, _cluster: &Cluster) {}

    fn find_first(&mut self, _base: &Base, cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        self.evaluator.as_mut().and_then(|evaluator| evaluator.search(cluster, rows))
    }

    fn matches_by_index(&self) -> Option<&Evaluator> {
        self.evaluator.as_ref()
    }

    fn has_search_index(&self, _base: &Base) -> bool {
        true
    }

    fn describe(&self, base: &Base, out: &mut Description) {
        out.column(base); // Throws
        out.write(b" FULLTEXT ");
        out.string(self.text()); // Throws
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        ("18StringNodeFulltextE", "")
    }
}
