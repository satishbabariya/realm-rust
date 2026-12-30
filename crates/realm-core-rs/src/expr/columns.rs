//! `Columns<T>` for a property with one value: `Columns<T>` itself for `int64_t`, `bool`, `float` and `double`,
//! which reads a run of objects at once, `SimpleQuerySupport<T>` for the other types, and `Columns<Mixed>`, which
//! can also follow a path into the collections in the value.

use super::nested::PathSearch;
use super::property::{impl_property, table_of, Prop};
use super::*;
use crate::cluster::leaf::{Kind, Leaf, LeafBuf};
use crate::types::data_type as dt;

/// How a property is read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// `Columns<T>`: up to `ValueBase::chunk_size` objects at once.
    Chunked,
    /// `SimpleQuerySupport<T>`: one object.
    Single,
    /// `Columns<Mixed>`
    Mixed,
}

const CHUNK_SIZE: usize = 8;

/// A leaf accessor on the heap, which stays in place for the cluster.
#[derive(Default)]
pub(crate) struct OwnedLeaf {
    buffer: Option<Box<LeafBuf>>,
    accessor: Option<(*mut u8, Kind)>,
}

impl OwnedLeaf {
    /// `m_leaf.emplace(alloc); cluster->init_leaf(col, &m_leaf)`
    pub(crate) fn attach(&mut self, kind: Kind, table: &crate::table::Table, cluster: &Cluster, col: i64) {
        let buffer = self.buffer.get_or_insert_with(|| Box::new(LeafBuf::new()));
        // SAFETY: the allocator is the one of the table, which outlives the query. The buffer is on the heap.
        let leaf = unsafe { buffer.construct(kind, table.allocator()) };
        self.accessor = Some((leaf.as_ptr(), kind));
        // SAFETY: the column is one of the table of the cluster.
        unsafe { cluster.init_leaf(col, leaf) };
    }

    pub(crate) fn reset(&mut self) {
        self.accessor = None;
    }

    pub(crate) fn get(&self) -> Option<Leaf<'_>> {
        // SAFETY: `attach` constructed an accessor of this kind there, in the buffer, which this owns.
        self.accessor.map(|(leaf, kind)| unsafe { Leaf::from_ptr(leaf, kind) })
    }
}

/// `Columns<T>` for a property with one value. `T` is the type of the column, except for `Mixed`.
pub(crate) struct Columns {
    prop: Prop,
    data_type: i32,
    mode: Mode,
    leaf: OwnedLeaf,
    /// `Columns<Mixed>::m_ctrl`
    search: PathSearch,
}

impl Clone for Columns {
    fn clone(&self) -> Self {
        Columns {
            prop: self.prop.clone(),
            data_type: self.data_type,
            mode: self.mode,
            leaf: OwnedLeaf::default(),
            search: self.search.clone(),
        }
    }
}

impl_property!(Columns);

impl Columns {
    /// `Columns<T>(column, table, links, type)` for the type of the column.
    pub(crate) fn new(column: i64, table: TableRef, links: Vec<ColumnKey>, comparison: Option<Comparison>) -> Self {
        let data_type = crate::obj::col_type(column) as i32;
        let mode = match data_type {
            dt::INT | dt::BOOL | dt::FLOAT | dt::DOUBLE => Mode::Chunked,
            super::value::TYPE_MIXED => Mode::Mixed,
            _ => Mode::Single,
        };
        let mut this = Columns {
            prop: Prop::new(column, table, links, comparison),
            data_type,
            mode,
            leaf: OwnedLeaf::default(),
            search: PathSearch::new(),
        };
        if mode == Mode::Mixed {
            this.set_mixed_ctrl(table);
        }
        this
    }

    /// `Columns<Mixed>::path(path)`
    pub(crate) fn set_path(&mut self, path: &[Elem]) {
        for elem in path {
            if *elem == Elem::All {
                self.search.path_only_unary_keys = false;
            }
            self.search.path.push(elem.clone());
        }
    }

    pub(crate) fn has_path(&self) -> bool {
        !self.search.path.is_empty()
    }

    pub(crate) fn prop(&self) -> &Prop {
        &self.prop
    }

    fn set_mixed_ctrl(&mut self, table: TableRef) {
        self.search.alloc = self.prop.target().allocator();
        self.search.group = table_of(&table).parent_group().map_or(core::ptr::null(), |g| g as *const _);
    }

    fn leaf_kind(&self) -> Kind {
        let nullable = is_nullable(self.prop.column);
        match self.data_type {
            dt::INT if nullable => Kind::IntNull,
            dt::INT => Kind::Int,
            dt::BOOL if nullable => Kind::BoolNull,
            dt::BOOL => Kind::Bool,
            dt::FLOAT => Kind::Float,
            dt::DOUBLE => Kind::Double,
            dt::STRING => Kind::String,
            dt::BINARY => Kind::Binary,
            dt::TIMESTAMP => Kind::Timestamp,
            dt::DECIMAL => Kind::Decimal,
            dt::OBJECT_ID => Kind::ObjectIdNull,
            dt::UUID => Kind::UuidNull,
            super::value::TYPE_MIXED => Kind::Mixed,
            _ => unreachable_code(),
        }
    }

    /// The value of the property of a linked object.
    fn value_of(&self, key: i64) -> Mixed {
        self.prop.target().clusters.get(key).value(self.prop.column) // Throws
    }

    /// `Columns<T>::evaluate_internal(index, destination)`
    fn evaluate_chunk(&self, index: usize, destination: &mut Values) {
        if self.prop.links_exist() {
            let link_map = &self.prop.link_map;
            if link_map.only_unary_links() {
                destination.init(false, 1);
                destination.set_null(0);
                let key = link_map.unary_link_or_not_found(index);
                if key != NULL_KEY {
                    let value = self.value_of(key); // Throws
                    if !value.is_null() {
                        destination.set_typed(0, value);
                    }
                }
            } else {
                let links = link_map.links(index); // Throws
                destination.init_for_links(link_map.only_unary_links(), links.len());
                for (t, key) in links.into_iter().enumerate() {
                    let value = self.value_of(key); // Throws
                    destination.set_typed(t, value);
                }
            }
        } else {
            let leaf = self.leaf.get().expect("the property has a leaf");
            let rows = (leaf.len() - index).min(CHUNK_SIZE);
            destination.init(false, rows);
            for t in 0..rows {
                destination.set_typed(t, leaf.get_any(index + t));
            }
        }
    }

    /// `SimpleQuerySupport<T>::evaluate(index, destination)`
    fn evaluate_single(&self, index: usize, destination: &mut Values) {
        if self.prop.links_exist() {
            let link_map = &self.prop.link_map;
            if link_map.only_unary_links() {
                destination.set_null(0);
                let key = link_map.unary_link_or_not_found(index);
                if key != NULL_KEY {
                    destination.set(0, self.value_of(key)); // Throws
                }
            } else {
                let links = link_map.links(index); // Throws
                destination.init(true, links.len());
                for (t, key) in links.into_iter().enumerate() {
                    destination.set(t, self.value_of(key)); // Throws
                }
            }
        } else {
            let leaf = self.leaf.get().expect("the property has a leaf");
            destination.set(0, leaf.get_any(index));
        }
    }

    /// `Columns<Mixed>::evaluate(index, destination)`
    fn evaluate_mixed(&mut self, index: &mut Index, destination: &mut Values) {
        if self.search.path.is_empty() {
            destination.init(false, 1);
            self.evaluate_single(index.row, destination);
            return;
        }
        if index.initialize() {
            let mut dest = Values::default();
            dest.init(false, 1);
            self.evaluate_single(index.row, &mut dest);
            self.search.matches.clear();
            for value in dest.as_slice() {
                // SAFETY: the allocator and the group are those of the table, and the value is from it.
                unsafe { self.search.get_any(*value, 0) }; // Throws
            }
            if !index.set_size(self.search.matches.len()) {
                destination.init(true, 0);
                return;
            }
        }
        let matches = &self.search.matches[index.next_sub()];
        destination.init(!self.search.path_only_unary_keys || matches.is_empty(), matches.len());
        for (i, value) in matches.iter().enumerate() {
            destination.set(i, *value);
        }
    }

    /// `evaluate(ObjKey key, ValueBase& destination)`: the value of an object of the target table.
    pub(crate) fn evaluate_key(&self, key: i64, destination: &mut Values) {
        if self.mode == Mode::Chunked {
            destination.init(false, 1);
            destination.set_typed(0, self.value_of(key)); // Throws
        } else {
            destination.set(0, self.value_of(key)); // Throws
        }
    }
}

impl Subexpr for Columns {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    fn set_base_table(&mut self, table: TableRef) {
        self.prop.set_base_table(table);
        if self.mode == Mode::Mixed {
            self.set_mixed_ctrl(table);
        }
    }

    fn description(&self, state: &mut State) -> Vec<u8> {
        let mut desc = self.prop.description(state); // Throws
        for elem in &self.search.path {
            desc.push(b'[');
            desc.extend(elem.text());
            desc.push(b']');
        }
        desc
    }

    fn set_cluster(&mut self, cluster: &Cluster) {
        if self.prop.links_exist() {
            self.prop.link_map.set_cluster(cluster);
            self.leaf.reset();
        } else {
            let kind = self.leaf_kind();
            let base = self.prop.link_map.base_table();
            self.leaf.attach(kind, table_of(&base), cluster, self.prop.column);
        }
    }

    fn get_base_table(&self) -> TableRef {
        self.prop.link_map.base_table()
    }

    fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        self.prop.link_map.collect_dependencies(tables);
    }

    fn has_multiple_values(&self) -> bool {
        self.prop.has_multiple_values()
    }

    fn has_search_index(&self) -> bool {
        self.prop.has_search_index()
    }

    fn has_indexes_in_link_map(&self) -> bool {
        self.prop.link_map.has_indexes()
    }

    fn find_all(&self, value: Mixed) -> Vec<i64> {
        self.prop.find_all(value, self.data_type)
    }

    fn get_type(&self) -> i32 {
        self.data_type
    }

    fn evaluate(&mut self, index: &mut Index, destination: &mut Values) {
        match self.mode {
            Mode::Chunked => self.evaluate_chunk(index.row, destination),
            Mode::Single => self.evaluate_single(index.row, destination),
            Mode::Mixed => self.evaluate_mixed(index, destination),
        }
    }

    fn get_comparison_type(&self) -> Option<Comparison> {
        self.prop.comparison
    }

    fn as_property(&self) -> Option<&dyn Property> {
        Some(self)
    }

    fn class(&self) -> Class {
        Class::Columns(match self.data_type {
            dt::STRING => ColumnsOf::String,
            dt::BINARY => ColumnsOf::Binary,
            super::value::TYPE_MIXED => ColumnsOf::Mixed,
            _ => ColumnsOf::Other,
        })
    }
}
