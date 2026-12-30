//! [`LinkChain`]: the links that a path follows.

use super::*;
use crate::col_key::col_type;
use crate::parser::syntax::Quantifier;
use crate::table::columns::get_opposite_table;
use crate::types::data_type;

/// `ExtendedColumnKey`: a column of links, and which of its elements to follow.
#[derive(Clone)]
pub(super) struct Link {
    pub(super) column: i64,
    pub(super) index: PathItem,
}

#[derive(Clone)]
pub(super) struct LinkChain<'a> {
    pub(super) links: Vec<Link>,
    /// Where the first link starts, and where the last one leads to.
    pub(super) base_table: &'a Table,
    pub(super) current_table: &'a Table,
    pub(super) quantifier: Option<Quantifier>,
}

/// The table that a link leads to.
fn opposite_table(table: &Table, column: i64) -> &Table {
    let opposite = get_opposite_table(table, column); // Throws
    // SAFETY: the table is in the same group, so it lives as long as the other one.
    unsafe { Table::from_ref(&opposite) } // Throws
}

impl<'a> LinkChain<'a> {
    pub(super) fn new(base_table: &'a Table, quantifier: Option<Quantifier>) -> Self {
        LinkChain { links: Vec::new(), base_table, current_table: base_table, quantifier }
    }

    /// `add(column)`: follows the column. Returns whether it is one with links.
    pub(super) fn add(&mut self, column: i64) -> bool {
        let is_link = matches!(col_type(column), data_type::LINK | TYPE_BACKLINK);
        if is_link {
            self.current_table = opposite_table(self.current_table, column); // Throws
            self.links.push(Link { column, index: PathItem::All });
        }
        is_link
    }

    /// `link(name)`: as [`add`](Self::add), for the name of a column.
    pub(super) fn link(&mut self, name: &[u8]) -> bool {
        column_key(self.current_table, name).is_some_and(|column| self.add(column)) // Throws
    }

    /// `index(item)`: selects elements of the last column. Returns whether it can have such an index.
    pub(super) fn index(&mut self, item: &PathItem) -> bool {
        let Some(last) = self.links.last_mut() else { return false };
        if last.index != PathItem::All {
            return false;
        }
        let is_possible = match item {
            PathItem::All => true,
            PathItem::Index(_) => is_list(last.column),
            PathItem::Key(_) => is_dictionary(last.column),
        };
        if is_possible {
            last.index = item.clone();
        }
        is_possible
    }

    /// `pop_back()`
    pub(super) fn pop(&mut self) {
        self.links.pop();
        self.current_table =
            self.links.iter().fold(self.base_table, |table, link| opposite_table(table, link.column)); // Throws
    }
}
