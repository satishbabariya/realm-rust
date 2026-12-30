//! `LinkMap`: the links that a property of linked objects follows from the objects of a table.

use super::path::{ColumnKey, Elem};
use super::*;
use crate::bpt::{with_tree, Tree};
use crate::bplustree::TreeRef;
use crate::cluster::leaf::{Kind, Leaf, LeafBuf};
use crate::cluster::Cluster;
use crate::collection_parent::elem::{MixE, StrE};
use crate::dictionary::Dictionary;
use crate::lst::key::KeyE;
use crate::lst::lnk_lst::LnkLst;
use crate::obj::Obj;
use crate::obj_list::ObjList;
use crate::table::columns::{get_opposite_column, get_opposite_table};
use crate::table::Table;
use crate::types::{data_type as dt, Mixed, TableRef};

/// `LinkMap`
#[derive(Default)]
pub(crate) struct LinkMap {
    pub(crate) keys: Vec<ColumnKey>,
    /// The column type of each link column, once there is a base table.
    link_types: Vec<i64>,
    /// The base table, then the target of each link column.
    tables: Vec<TableRef>,
    only_unary_links: bool,
    /// The leaf of the first link column in the cluster that is searched. It stays in place.
    leaf: Option<Box<LeafBuf>>,
    /// The accessor in `leaf`, which `set_cluster` constructed.
    leaf_accessor: Option<(*mut u8, Kind)>,
}

impl Clone for LinkMap {
    /// `LinkMap(const LinkMap&)`: without the leaf.
    fn clone(&self) -> Self {
        LinkMap {
            keys: self.keys.clone(),
            link_types: self.link_types.clone(),
            tables: self.tables.clone(),
            only_unary_links: self.only_unary_links,
            leaf: None,
            leaf_accessor: None,
        }
    }
}

/// A table of a link map. Its tables are alive while the query is used, so the ref is not checked.
fn table(t: &TableRef) -> &Table {
    // SAFETY: the tables of a link map are tables of the group of the query, which is alive while it is used.
    unsafe { Table::from_ptr(t.table) }
}

impl LinkMap {
    /// `LinkMap(table, columns)`
    pub(crate) fn new(base: TableRef, keys: Vec<ColumnKey>) -> Self {
        let mut this = LinkMap { keys, only_unary_links: true, ..Default::default() };
        this.set_base_table(base);
        this
    }

    /// `LinkMap()`: no links, and no table yet.
    pub(crate) fn empty() -> Self {
        LinkMap { only_unary_links: true, ..Default::default() }
    }

    pub(crate) fn nb_hops(&self) -> usize {
        self.keys.len()
    }

    pub(crate) fn has_links(&self) -> bool {
        !self.keys.is_empty()
    }

    /// `links_exist()`
    pub(crate) fn links_exist(&self) -> bool {
        self.has_links()
    }

    pub(crate) fn has_indexes(&self) -> bool {
        self.keys.iter().any(ColumnKey::has_index)
    }

    pub(crate) fn first_column_key(&self) -> i64 {
        assert!(self.has_links());
        self.keys[0].col
    }

    pub(crate) fn only_unary_links(&self) -> bool {
        self.only_unary_links
    }

    pub(crate) fn base_table(&self) -> TableRef {
        self.tables.first().copied().unwrap_or(TableRef::NULL)
    }

    pub(crate) fn target_table(&self) -> TableRef {
        *self.tables.last().expect("a link map has a base table")
    }

    pub(crate) fn tables(&self) -> &[TableRef] {
        &self.tables
    }

    /// `pop_last()`
    pub(crate) fn pop_last(&mut self) -> i64 {
        let key = self.keys.pop().expect("there is a link");
        self.tables.pop();
        key.col
    }

    /// `set_base_table(table)`
    pub(crate) fn set_base_table(&mut self, mut t: TableRef) {
        if t == self.base_table() {
            return;
        }
        self.tables.clear();
        self.tables.push(t);
        self.link_types.clear();
        self.only_unary_links = true;
        for key in &self.keys {
            let ty = col_type(key.col);
            assert!(ty == COL_TYPE_LINK || ty == COL_TYPE_BACKLINK);
            if ty == COL_TYPE_BACKLINK || (ty == COL_TYPE_LINK && is_collection(key.col)) {
                self.only_unary_links = false;
            }
            self.link_types.push(ty);
            t = get_opposite_table(table(&t), key.col);
            self.tables.push(t);
        }
    }

    /// `set_cluster(cluster)`
    pub(crate) fn set_cluster(&mut self, cluster: &Cluster) {
        let alloc = table(&self.base_table()).allocator();
        let col = self.keys[0].col;
        let kind = match self.link_types[0] {
            COL_TYPE_LINK if is_list(col) => Kind::Key,
            COL_TYPE_LINK if is_dictionary(col) => Kind::Int,
            COL_TYPE_LINK => Kind::Key,
            COL_TYPE_BACKLINK => Kind::Backlink,
            _ => unreachable_code(),
        };
        let buf = self.leaf.get_or_insert_with(|| Box::new(LeafBuf::new()));
        // SAFETY: the allocator is the one of the base table, which outlives the query. The buffer is on the heap
        // and stays there.
        let leaf = unsafe { buf.construct(kind, alloc) };
        self.leaf_accessor = Some((leaf.as_ptr(), kind));
        // SAFETY: the column is one of the table of the cluster.
        unsafe { cluster.init_leaf(col, leaf) };
    }

    fn leaf(&self) -> Leaf<'_> {
        let (leaf, kind) = self.leaf_accessor.expect("the link map has a cluster");
        // SAFETY: `set_cluster` constructed an accessor of this kind there, in the buffer, which this owns.
        unsafe { Leaf::from_ptr(leaf, kind) }
    }

    /// `collect_dependencies(tables)`
    pub(crate) fn collect_dependencies(&self, tables: &mut Vec<u32>) {
        for t in &self.tables {
            let key = table(t).key();
            if !tables.contains(&key) {
                tables.push(key);
            }
        }
    }

    /// `description(state)`
    pub(crate) fn description(&self, state: &mut State) -> Vec<u8> {
        let mut s = Vec::new();
        for (i, key) in self.keys.iter().enumerate() {
            if let Some(t) = self.tables.get(i).filter(|t| !t.table.is_null()) {
                s.extend(state.column_name(table(t), key.col));
                if key.has_index() {
                    s.push(b'[');
                    s.extend(key.index.text());
                    s.push(b']');
                }
                if i != self.keys.len() - 1 {
                    s.extend(VALUE_SEPARATOR);
                }
            }
        }
        s
    }

    /// `get_unary_link_or_not_found(row)`
    pub(crate) fn unary_link_or_not_found(&self, row: usize) -> i64 {
        assert!(self.only_unary_links);
        let mut result = NULL_KEY;
        self.map_links_row(0, row, &mut |key| {
            result = key;
            false
        });
        result
    }

    /// `get_links(row)`
    pub(crate) fn links(&self, row: usize) -> Vec<i64> {
        let mut keys = Vec::new();
        self.map_links(row, |key| {
            keys.push(key);
            true
        });
        keys
    }

    /// `count_links(row)`
    pub(crate) fn count_links(&self, row: usize) -> usize {
        let mut count = 0;
        self.map_links(row, |_| {
            count += 1;
            true
        });
        count
    }

    /// `count_all_backlinks(row)`
    pub(crate) fn count_all_backlinks(&self, row: usize) -> usize {
        let target_ref = self.target_table();
        let target = table(&target_ref);
        let mut count = 0;
        self.map_links(row, |key| {
            count += target.clusters.get(key).backlink_count();
            true
        });
        count
    }

    /// `map_links(row, f)`
    pub(crate) fn map_links(&self, row: usize, mut f: impl FnMut(i64) -> bool) {
        self.map_links_row(0, row, &mut f);
    }

    /// `map_links(column, key, f)`
    fn map_links_key(&self, column: usize, key: i64, f: &mut dyn FnMut(i64) -> bool) -> bool {
        // !key || key.is_unresolved()
        if key < 0 {
            return true;
        }
        if column == self.keys.len() {
            return f(key);
        }
        let ty = self.link_types[column];
        let key_of_column = &self.keys[column];
        let col = key_of_column.col;
        let obj = table(&self.tables[column]).clusters.get(key); // Throws
        if is_collection(col) {
            match &key_of_column.index {
                Elem::All => {
                    let links = obj.link_collection(col).expect("the column has a collection of links"); // Throws
                    for t in 0..links.len() {
                        if !self.map_links_key(column + 1, links.key(t), f) {
                            return false;
                        }
                    }
                }
                Elem::Key(key) => {
                    assert!(is_dictionary(col));
                    let key = Mixed::from_text(key);
                    // SAFETY: the object has this dictionary, and the key is a text of this.
                    let found = unsafe {
                        Dictionary::with_updated_owner(core::ptr::from_ref(&obj).cast(), col, |dict| dict.try_get(&key))
                    }; // Throws
                    if let Some(link) = found {
                        if !self.map_links_key(column + 1, link.int_val(), f) {
                            return false;
                        }
                    }
                }
                Elem::Index(ndx) => {
                    assert!(is_list(col));
                    let list = LnkLst::of(&obj, col); // Throws
                    let size = list.len();
                    if size != 0 {
                        let ndx = if *ndx == NPOS { size - 1 } else { *ndx };
                        if ndx < size && !self.map_links_key(column + 1, ObjList::key(&list, ndx), f) {
                            return false;
                        }
                    }
                }
            }
            true
        } else if ty == COL_TYPE_LINK {
            self.map_links_key(column + 1, obj.link_key(col), f)
        } else if ty == COL_TYPE_BACKLINK {
            obj.all_backlinks(col).iter().all(|&key| self.map_links_key(column + 1, key, f))
        } else {
            terminate_map_links()
        }
    }

    /// `map_links(column, row, f)`: the first hop reads the leaf of the cluster.
    fn map_links_row(&self, column: usize, row: usize, f: &mut dyn FnMut(i64) -> bool) {
        let ty = self.link_types[column];
        let key = &self.keys[column];
        let col = key.col;
        let leaf = self.leaf();
        if is_collection(col) {
            let alloc = table(&self.base_table()).allocator();
            if is_dictionary(col) {
                let ints = leaf.base();
                // SAFETY: (all of these) the leaf is attached to the cluster, and `row` is one of its rows. The
                // arrays are made on the stack and attached to the leaf, which outlives them.
                unsafe {
                    if ints.get(row) == 0 {
                        return;
                    }
                    let mut top = crate::abi::array::stack_array(alloc);
                    let top = top.ptr();
                    top.set_parent(ints.as_array_parent(), row);
                    top.init_from_parent();
                    let attach = |tree: TreeRef<'_>, slot| {
                        tree.set_parent(top.as_array_parent(), slot);
                        tree.init_from_parent();
                    };
                    with_tree(alloc, |values| attach(values, 1), |values: Tree<'_, MixE>| {
                        let range = if let Elem::Key(k) = &key.index {
                            let k = Mixed::from_text(k).get_string();
                            let find = |keys: Tree<'_, StrE>| keys.find_first(k);
                            let Some(ndx) = with_tree(alloc, |keys| attach(keys, 0), find) else { return };
                            ndx..ndx + 1
                        } else {
                            0..values.len()
                        };
                        for ndx in range {
                            let m = values.get(ndx);
                            if m.is_type(dt::TYPED_LINK) && !self.map_links_key(column + 1, m.link().key, f) {
                                break;
                            }
                        }
                    });
                }
            } else {
                // SAFETY: as above. `ArrayList::get(row)` and `ArrayKey::get_as_ref(row)` both read the array.
                let r = unsafe { leaf.base().get_as_ref(row) };
                if r != 0 {
                    // SAFETY: the ref is that of the list of the object, in the file of the allocator.
                    let attach = |tree: TreeRef<'_>| unsafe { crate::bplustree::base_init_from_ref(tree, r) };
                    // SAFETY: the allocator is alive.
                    unsafe { with_tree(alloc, attach, |links: Tree<'_, KeyE>| {
                        let size = links.len();
                        let (mut start, mut end) = (0, size);
                        if let Elem::Index(ndx) = key.index {
                            start = ndx;
                            if start == NPOS {
                                start = size.wrapping_sub(1);
                            } else if start < size {
                                end = start + 1;
                            }
                        }
                        let mut t = start;
                        while t < end {
                            if !self.map_links_key(column + 1, links.get(t), f) {
                                break;
                            }
                            t += 1;
                        }
                    }) };
                }
            }
        } else if ty == COL_TYPE_LINK {
            // SAFETY: as above. `ArrayKey::get` is the stored value minus one.
            let key = unsafe { leaf.base().get(row) }.wrapping_sub(1);
            self.map_links_key(column + 1, key, f);
        } else if ty == COL_TYPE_BACKLINK {
            for t in 0..leaf.backlink_count(row) {
                if !self.map_links_key(column + 1, leaf.backlink(row, t), f) {
                    break;
                }
            }
        } else {
            terminate_map_links()
        }
    }

    /// `get_origin_objkeys(key, column)`
    pub(crate) fn origin_objkeys(&self, key: i64, column: usize) -> Vec<i64> {
        if column == self.link_types.len() {
            return vec![key];
        }
        let keys = self.origin_objkeys(key, column + 1);
        let mut ret = Vec::new();
        let origin_col = self.keys[column].col;
        let origin = table(&self.tables[column]);
        if self.link_types[column] == COL_TYPE_BACKLINK {
            let link_table = get_opposite_table(origin, origin_col);
            let link_col = get_opposite_column(origin, origin_col);
            for k in keys {
                let obj = table(&link_table).clusters.get(k); // Throws
                if is_collection(link_col) {
                    let links = obj.link_collection(link_col).expect("the column has a collection of links");
                    ret.extend((0..links.len()).map(|i| links.key(i)).filter(|&x| x != NULL_KEY));
                } else if col_type(link_col) == COL_TYPE_LINK {
                    ret.push(obj.link_key(link_col));
                }
            }
        } else {
            let target = table(&self.tables[column + 1]);
            for k in keys {
                let obj: Obj = target.clusters.get(k); // Throws
                let count = obj.backlink_count_from(origin, origin_col);
                for i in 0..count {
                    ret.push(obj.backlink(obj.backlink_column_of(origin, origin_col), i));
                }
            }
        }
        ret
    }
}

fn terminate_map_links() -> ! {
    crate::terminate::terminate(c"Invalid column type in LinkMap::map_links()", QUERY_EXPRESSION_CPP, 0x82)
}
