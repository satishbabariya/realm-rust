//! Expressions for properties: `Columns<T>` and what is made of it.

use super::link_chain::{Link, LinkChain};
use super::subexpr::{comparison_type, Subexpr};
use super::*;
use crate::col_key::col_type;
use crate::expr::collection::Collection;
use crate::expr::columns::Columns;
use crate::expr::links::{BacklinkCount, LinkColumns};
use crate::expr::subquery::{SubColumns, SubQueryCount};
use crate::expr::{ColumnKey, ColumnList, ColumnsOf, Elem, LinkMap};
use crate::parser::syntax::Quantifier;
use crate::query::nodes::Path;
use crate::types::{data_type, TableRef};

// --- Paths and link maps -----------------------------------------------------

/// The element of a path as the expressions have it.
pub(super) fn to_elem(item: &PathItem) -> Elem {
    match item {
        PathItem::Key(key) => Elem::Key(key.as_slice().into()),
        PathItem::Index(ndx) => Elem::Index(*ndx),
        PathItem::All => Elem::All,
    }
}

fn to_path(items: &[PathItem]) -> Vec<Elem> {
    items.iter().map(to_elem).collect()
}

fn column_keys(links: &[Link]) -> Vec<ColumnKey> {
    links.iter().map(|link| ColumnKey { col: link.column, index: to_elem(&link.index) }).collect()
}

// --- Columns<T> --------------------------------------------------------------

impl LinkChain<'_> {
    fn base(&self) -> TableRef {
        self.base_table.own_ref()
    }

    fn link_map(&self) -> LinkMap {
        LinkMap::new(self.base(), column_keys(&self.links)) // Throws
    }

    /// `create_subexpr<T>(column)`
    fn columns(&self, column: i64) -> Subexpr {
        let (base, links, comparison) = (self.base(), column_keys(&self.links), comparison_type(self.quantifier));
        if is_dictionary(column) {
            return Subexpr::new(Collection::dictionary(column, base, links, comparison)); // Throws
        }
        if col_type(column) == data_type::LINK {
            return Subexpr::new(LinkColumns::new(column, base, links, comparison)); // Throws
        }
        let is_known = matches!(
            col_type(column),
            data_type::INT
                | data_type::BOOL
                | data_type::STRING
                | data_type::BINARY
                | data_type::FLOAT
                | data_type::DOUBLE
                | data_type::TIMESTAMP
                | data_type::DECIMAL
                | data_type::UUID
                | data_type::OBJECT_ID
                | TYPE_MIXED
        );
        if !is_known {
            crate::terminate::terminate(c"Unreachable code", DRIVER_CPP, 2172)
        }
        if is_set(column) || is_list(column) {
            Subexpr::new(Collection::new(column, base, links, comparison)) // Throws
        } else {
            Subexpr::new(Columns::new(column, base, links, comparison)) // Throws
        }
    }

    /// `create_subexpr<Link>(column)` for the last link. There must be one.
    pub(super) fn last_link(&self) -> Subexpr {
        let last = self.links.last().expect("there is a link");
        let (base, links, comparison) = (self.base(), column_keys(&self.links), comparison_type(self.quantifier));
        Subexpr::new(LinkColumns::new(last.column, base, links, comparison)) // Throws
    }

    /// `column(name, has_path)`, or `None` if there is no such property. A property with links becomes part of the chain.
    pub(super) fn column(&mut self, name: &[u8], has_path: bool) -> Option<Subexpr> {
        let column = column_key(self.current_table, name)?;
        if is_dictionary(column) {
            return Some(self.columns(column)); // Throws
        }
        if col_type(column) == data_type::LINK {
            self.add(column); // Throws
            return Some(self.columns(column)); // Throws
        }
        // A path in the property means that it is a collection.
        if let Some(quantifier) = self.quantifier.filter(|_| !has_path && !is_set(column) && !is_list(column)) {
            let is_many = |link: &Link| is_collection(link.column) || col_type(link.column) == TYPE_BACKLINK;
            if !self.links.iter().any(is_many) {
                let quantifier: &[u8] = match quantifier {
                    Quantifier::Any => b"ANY",
                    Quantifier::All => b"ALL",
                    Quantifier::None => b"NONE",
                };
                let fmt = c"The keypath following '%1' must contain a list";
                throw_fmt(QueryError::Query, fmt, &[Printable::bytes(quantifier)]);
            }
        }
        Some(self.columns(column)) // Throws
    }

    /// `subquery(query)`: the number of linked objects that the query finds.
    pub(super) fn subquery(&self, query: &Query) -> Subexpr {
        // C++ copies the query for the argument, and then into the expression. A copy can change the order of the
        // values of `IN`, which the description shows.
        let query = query.clone().clone(); // Throws
        Subexpr::new(SubQueryCount::new(query, self.link_map())) // Throws
    }

    /// `get_backlink_count<Int>()`
    pub(super) fn backlink_count(&self) -> Subexpr {
        Subexpr::new(BacklinkCount::new(self.link_map())) // Throws
    }
}

// --- What is made of a property ----------------------------------------------

/// Selects the elements of the property that the items say. Gives the property back if it has none of them.
pub(super) fn select(mut property: Subexpr, items: &[PathItem]) -> Result<Subexpr, Subexpr> {
    let [first, rest @ ..] = items else { return Ok(property) };
    if property.is_columns(ColumnsOf::Mixed) {
        let mixed = property.columns_mut().expect("this is a `Columns<Mixed>`");
        mixed.set_path(&to_path(items));
        return Ok(property);
    }
    if property.is_columns(ColumnsOf::Dictionary) {
        let dictionary = property.collection_mut().expect("this is a `Columns<Dictionary>`");
        match first {
            PathItem::Key(key) if key == b"@values" => {}
            PathItem::Key(key) if key == b"@keys" => return Ok(Subexpr::new(dictionary.keys())), // Throws
            PathItem::Index(_) => return Err(property),
            PathItem::Key(_) | PathItem::All => dictionary.path(&to_path(items)), // Throws
        }
        return Ok(property);
    }
    if property.is_columns(ColumnsOf::ListMixed) {
        let list = property.collection_mut().expect("this is a `Columns<Lst<Mixed>>`");
        return if list.indexes(&to_path(items)) { Ok(property) } else { Err(property) };
    }
    if !rest.is_empty() {
        return Err(property);
    }
    let Some(list) = property.collection_mut() else { return Err(property) };
    if ColumnList::index(list, &to_elem(first)) {
        Ok(property)
    } else {
        Err(property)
    }
}

/// `size()` of linked objects: `LinkCount(link_map)`
pub(super) fn link_count(links: &LinkColumns) -> Subexpr {
    Subexpr::new(links.count()) // Throws
}

impl Subexpr {
    /// `Columns<String>::fulltext(text)`
    pub(super) fn fulltext(&self, text: &Subexpr) -> Query {
        let Some(column) = self.0.downcast_ref::<Columns>().filter(|_| self.is_columns(ColumnsOf::String)) else {
            // C++ does not check this.
            crate::obj::throw_illegal_operation(b"Column has no fulltext index")
        };
        let text = text.value().get_string();
        let property = column.prop();
        let mut query = Query::of_table(property.link_map.base_table()); // Throws
        // SAFETY: the text is in its expression, which is alive.
        let text = unsafe { text.as_bytes() };
        query.fulltext_by_path(property.column, text, Path::of(&property.link_map)); // Throws
        query
    }
}

impl LinkColumns {
    /// The table that the last link leads to.
    pub(super) fn target_table(&self) -> &Table {
        // SAFETY: the tables of a link map are alive while a query is made.
        unsafe { Table::from_ref(&self.link_map().target_table()) } // Throws
    }

    /// The column, if there is only one link.
    pub(super) fn single_link(&self) -> Option<i64> {
        let link_map = self.link_map();
        (link_map.nb_hops() == 1).then(|| link_map.first_column_key())
    }

    /// `link_map().description(state)`
    pub(super) fn links_description(&self) -> Vec<u8> {
        crate::expr::text::with_empty_state(core::ptr::null_mut(), |state| self.link_map().description(state)) // Throws
    }

    /// `column<T>(column)`: a property of the linked objects, or `None` if it has no aggregates.
    pub(super) fn sub_column(&self, column: i64) -> Option<Subexpr> {
        let has_aggregates = matches!(
            col_type(column),
            data_type::INT | data_type::FLOAT | data_type::DOUBLE | data_type::DECIMAL | data_type::TIMESTAMP | TYPE_MIXED
        );
        has_aggregates.then(|| Subexpr::new(SubColumns::new(column, self.link_map().clone()))) // Throws
    }
}
