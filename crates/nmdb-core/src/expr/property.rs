//! `ObjPropertyBase` and `ObjPropertyExpr<T>`: a property of the objects of a table, maybe of linked objects.

use super::*;
use crate::table::Table;

/// `ObjPropertyBase`: the links to follow, and the column at their end.
#[derive(Clone)]
pub(crate) struct Prop {
    pub(crate) link_map: LinkMap,
    pub(crate) column: i64,
    pub(crate) comparison: Option<Comparison>,
}

/// The table that a link map has. Its tables are alive while the query is used, so the ref is not checked.
pub(crate) fn table_of(t: &TableRef) -> &Table {
    t.accessor()
}

impl Prop {
    pub(crate) fn new(column: i64, table: TableRef, links: Vec<ColumnKey>, comparison: Option<Comparison>) -> Self {
        Prop { link_map: LinkMap::new(table, links), column, comparison }
    }

    pub(crate) fn links_exist(&self) -> bool {
        self.link_map.has_links()
    }

    pub(crate) fn target(&self) -> &Table {
        table_of(self.link_map.tables().last().expect("a link map has a base table"))
    }

    // --- `ObjPropertyExpr<T>` ---

    pub(crate) fn has_multiple_values(&self) -> bool {
        self.link_map.has_links() && !self.link_map.only_unary_links()
    }

    pub(crate) fn set_base_table(&mut self, table: TableRef) {
        if table != self.link_map.base_table() {
            self.link_map.set_base_table(table);
        }
    }

    pub(crate) fn has_search_index(&self) -> bool {
        crate::table::index::search_index_type(self.target(), self.column) == crate::table::index::INDEX_GENERAL
    }

    /// `find_all(value)`: the objects of the base table that lead to an object with this value. `data_type` is
    /// the type of the column, and that of a value that is not null.
    pub(crate) fn find_all(&self, value: Mixed, data_type: i32) -> Vec<i64> {
        if value.is_null() && !is_nullable(self.column) {
            return Vec::new();
        }
        let target = self.target();
        let mut result = Vec::new();
        if target.primary_key_col() == self.column {
            let key = crate::table::objects::find_primary_key(target, value); // Throws
            if key != NULL_KEY {
                result.push(key);
            }
        } else {
            let index = target.index(crate::obj::col_idx(self.column) as usize).expect("the column has an index");
            // The caller compares the types first.
            assert!(value.is_null() || value.is_type(data_type));
            result = index.find_all(&value, false); // Throws
        }
        result.into_iter().flat_map(|key| self.link_map.origin_objkeys(key, 0)).collect()
    }

    pub(crate) fn description(&self, state: &mut State) -> Vec<u8> {
        let mut desc = state.describe_expression_type(self.comparison).to_vec();
        desc.extend(state.describe_columns(&self.link_map, self.column)); // Throws
        desc
    }

}

/// Implements [`Property`] for a type with a field `prop: Prop`.
macro_rules! impl_property {
    ($type:ty) => {
        impl $crate::expr::Property for $type {
            fn link_map(&self) -> &$crate::expr::LinkMap {
                &self.prop.link_map
            }
            fn column_key(&self) -> i64 {
                self.prop.column
            }
            fn has_path(&self) -> bool {
                self.has_path()
            }
        }
    };
}
pub(crate) use impl_property;
