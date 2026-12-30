//! The expressions over links: `Columns<Link>`, `UnaryLinkCompare`, `LinkCount`, `BacklinkCount` and `KeyValue`.

use super::*;
use crate::types::data_type as dt;

/// `Mixed(ObjKey)`: null for the null key.
pub(crate) fn obj_key_mixed(key: i64) -> Mixed {
    if key == NULL_KEY {
        Mixed::NULL
    } else {
        Mixed::new(dt::LINK, [key as u64, 0])
    }
}

/// `Value<int64_t>(n)`
fn set_count(destination: &mut Values, n: usize) {
    destination.init(false, 1);
    destination.set(0, Mixed::from_int(n as i64));
}

/// `LinkCount`: `link.@count`. With more than one hop, the last column is counted in each object that the hops
/// before it reach.
#[derive(Clone)]
pub(crate) struct LinkCount {
    link_map: LinkMap,
    column_key: i64,
}

impl LinkCount {
    pub(crate) fn new(mut link_map: LinkMap) -> Self {
        let column_key = if link_map.nb_hops() > 1 { link_map.pop_last() } else { COLKEY_NULL };
        LinkCount { link_map, column_key }
    }
}

impl Subexpr for LinkCount {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    fn set_base_table(&mut self, table: TableRef) {
        self.link_map.set_base_table(table);
    }

    fn description(&self, state: &mut State) -> Vec<u8> {
        let mut desc = state.describe_columns(&self.link_map, self.column_key); // Throws
        desc.extend_from_slice(VALUE_SEPARATOR);
        desc.extend_from_slice(b"@count");
        desc
    }

    fn set_cluster(&mut self, cluster: &Cluster) {
        self.link_map.set_cluster(cluster);
    }

    fn get_base_table(&self) -> TableRef {
        self.link_map.base_table()
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        self.link_map.collect_dependencies(tables);
    }

    fn get_type(&self) -> i32 {
        dt::INT
    }

    fn evaluate(&mut self, index: &mut Index, destination: &mut Values) {
        if self.column_key == COLKEY_NULL {
            set_count(destination, self.link_map.count_links(index.row)); // Throws
            return;
        }
        let links = self.link_map.links(index.row); // Throws
        destination.init(true, links.len());
        let target = self.link_map.target_table();
        // SAFETY: the target table of a link map that has links is alive while the query runs.
        let table = unsafe { crate::table::Table::from_ptr(target.table) };
        let col = self.column_key;
        for (i, key) in links.into_iter().enumerate() {
            let obj = table.clusters.get(key); // Throws
            // SAFETY: the column is a link, a collection or a backlink column of the target table: its values are
            // integers or refs, and never null.
            let val = unsafe { obj.int_field(crate::col_key::col_index(col) as u32) }; // Throws
            let size = if col_type(col) == COL_TYPE_LINK && !is_collection(col) {
                usize::from(val != 0) // A single link
            } else if val & 1 != 0 {
                1 // A backlink column with one value
            } else {
                // SAFETY: the value is the ref of a collection or backlink list in the file of the table.
                unsafe { crate::collection::get_collection_size_from_ref(val as usize, table.allocator()) }
            };
            destination.set(i, Mixed::from_int(size as i64));
        }
    }
}

/// `BacklinkCount<Int>`: `@links.@count`, the number of links to an object from every column.
#[derive(Clone)]
pub(crate) struct BacklinkCount {
    link_map: LinkMap,
    /// The cluster of the base table, when the link map has no links.
    cluster: Option<core::ptr::NonNull<Cluster>>,
}

impl BacklinkCount {
    pub(crate) fn new(link_map: LinkMap) -> Self {
        BacklinkCount { link_map, cluster: None }
    }
}

impl Subexpr for BacklinkCount {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    fn set_base_table(&mut self, table: TableRef) {
        self.link_map.set_base_table(table);
    }

    fn description(&self, state: &mut State) -> Vec<u8> {
        let mut desc = Vec::new();
        if self.link_map.links_exist() {
            desc = state.describe_columns(&self.link_map, COLKEY_NULL); // Throws
            desc.extend_from_slice(VALUE_SEPARATOR);
        }
        desc.extend_from_slice(b"@links.@count");
        desc
    }

    fn set_cluster(&mut self, cluster: &Cluster) {
        if self.link_map.has_links() {
            self.link_map.set_cluster(cluster);
        } else {
            self.cluster = Some(core::ptr::NonNull::from(cluster));
        }
    }

    fn get_base_table(&self) -> TableRef {
        self.link_map.base_table()
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        self.link_map.collect_dependencies(tables);
    }

    fn get_type(&self) -> i32 {
        dt::INT
    }

    fn evaluate(&mut self, index: &mut Index, destination: &mut Values) {
        let count = if self.link_map.has_links() {
            self.link_map.count_all_backlinks(index.row) // Throws
        } else {
            let cluster = self.cluster.expect("set_cluster comes before evaluate");
            // SAFETY: a query sets the cluster before it evaluates the rows of it, and the cluster stays in place
            // while it does.
            let key = unsafe { cluster.as_ref() }.key(index.row);
            let base = self.link_map.base_table();
            // SAFETY: the base table is alive while the query runs.
            let table = unsafe { crate::table::Table::from_ptr(base.table) };
            table.clusters.get(key).backlink_count() // Throws
        };
        set_count(destination, count);
    }
}

/// `Columns<Link>`: the links of a link column, as object keys.
#[derive(Clone)]
pub(crate) struct LinkColumns {
    link_map: LinkMap,
    comparison: Option<Comparison>,
    is_list: bool,
}

impl LinkColumns {
    pub(crate) fn new(column: i64, table: TableRef, links: Vec<ColumnKey>, comparison: Option<Comparison>) -> Self {
        LinkColumns { link_map: LinkMap::new(table, links), comparison, is_list: is_list(column) }
    }

    pub(crate) fn link_map(&self) -> &LinkMap {
        &self.link_map
    }

    /// `count()`
    pub(crate) fn count(&self) -> LinkCount {
        LinkCount::new(self.link_map.clone())
    }

}

impl Subexpr for LinkColumns {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    fn set_base_table(&mut self, table: TableRef) {
        self.link_map.set_base_table(table);
    }

    fn description(&self, state: &mut State) -> Vec<u8> {
        let mut desc = state.describe_expression_type(self.comparison).to_vec();
        desc.extend(state.describe_columns(&self.link_map, COLKEY_NULL)); // Throws
        desc
    }

    fn set_cluster(&mut self, cluster: &Cluster) {
        assert!(self.link_map.has_links());
        self.link_map.set_cluster(cluster);
    }

    fn get_base_table(&self) -> TableRef {
        self.link_map.base_table()
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        self.link_map.collect_dependencies(tables);
    }

    fn has_multiple_values(&self) -> bool {
        self.is_list || !self.link_map.only_unary_links()
    }

    fn get_target_table(&self) -> TableRef {
        self.link_map.target_table()
    }

    fn get_type(&self) -> i32 {
        dt::LINK
    }

    fn evaluate(&mut self, index: &mut Index, destination: &mut Values) {
        let links = self.link_map.links(index.row); // Throws
        if self.link_map.only_unary_links() {
            destination.init(false, 1);
            destination.set(0, obj_key_mixed(links.first().copied().unwrap_or(NULL_KEY)));
        } else {
            destination.init(true, links.len());
            for (i, key) in links.into_iter().enumerate() {
                destination.set(i, obj_key_mixed(key));
            }
        }
    }

    fn get_comparison_type(&self) -> Option<Comparison> {
        self.comparison
    }

    fn class(&self) -> Class {
        Class::Columns(ColumnsOf::Link)
    }
}
