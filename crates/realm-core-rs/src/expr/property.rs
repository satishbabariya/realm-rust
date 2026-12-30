//! `ObjPropertyBase` and `ObjPropertyExpr<T>`: a property of the objects of a table, maybe of linked objects.

use super::*;
use crate::libstdcxx::StdVec;
use crate::table::Table;
use crate::types::data_type as dt;

/// `ObjPropertyBase`: the links to follow, and the column at their end.
#[derive(Clone)]
pub(crate) struct Prop {
    pub(crate) link_map: LinkMap,
    pub(crate) column: i64,
    pub(crate) comparison: Option<Comparison>,
}

/// The table that a link map has. Its tables are alive while the query is used, so the ref is not checked.
pub(crate) fn table_of(t: &TableRef) -> &Table {
    // SAFETY: the tables of an expression are tables of the group of the query, which is alive while it is used.
    unsafe { Table::from_ptr(t.table) }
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
    /// the one of `T`, which `value.get<T>()` reads the value as.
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
            let value = if value.is_null() { Mixed::NULL } else { reinterpret(&value, data_type) };
            let mut keys = StdVec::EMPTY;
            // SAFETY: a text in the value is that of the query, which is alive.
            unsafe { index.find_all(&mut keys, value, false) }; // Throws
            result.extend_from_slice(keys.as_slice());
            keys.free();
        }
        result.into_iter().flat_map(|key| self.link_map.origin_objkeys(key, 0)).collect()
    }

    pub(crate) fn description(&self, state: &mut State) -> Vec<u8> {
        let mut desc = state.describe_expression_type(self.comparison).to_vec();
        desc.extend(state.describe_columns(&self.link_map, self.column)); // Throws
        desc
    }

}

/// `Mixed(value.get<T>())`: the payload read as a `T`, which release builds do not check.
pub(crate) fn reinterpret(value: &Mixed, data_type: i32) -> Mixed {
    let [a, b] = value.w;
    match data_type {
        dt::INT => Mixed::from_int(a as i64),
        dt::BOOL => Mixed::from_bool(a & 0xff != 0),
        dt::FLOAT if crate::obj::is_null_float_bits(a as u32) => Mixed::NULL,
        dt::FLOAT => Mixed::new(dt::FLOAT, [a & 0xffff_ffff, 0]),
        dt::DOUBLE if crate::obj::is_null_double_bits(a) => Mixed::NULL,
        dt::DOUBLE => Mixed::new(dt::DOUBLE, [a, 0]),
        dt::STRING | dt::BINARY if a == 0 => Mixed::NULL,
        dt::STRING | dt::BINARY => Mixed::new(data_type, [a, b]),
        dt::TIMESTAMP if (b >> 32) as u8 != 0 => Mixed::NULL,
        dt::TIMESTAMP => Mixed::new(dt::TIMESTAMP, [a, b & 0xffff_ffff]),
        dt::OBJECT_ID => Mixed::new(dt::OBJECT_ID, [a, b & 0xffff_ffff]),
        dt::DECIMAL => crate::obj::mixed_decimal(value.decimal_val()),
        dt::UUID => Mixed::new(dt::UUID, [a, b]),
        _ => *value,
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
