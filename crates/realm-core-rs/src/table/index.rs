//! Search indexes: creating, refreshing, populating, updating and removing
//! the `StringIndex` accessors in `m_index_accessors`.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::columns::terminate;
use super::misc::{text, throw_illegal_operation};
use super::*;
use crate::cluster_tree::{FieldValue, Step};
use crate::error_codes::code::InvalidProperty;
use crate::index_string::{ClusterColumn, StringIndex};
use crate::throw::{throw, Class};
use crate::types::Mixed;
use std::sync::Arc;
use core::cell::UnsafeCell;

// `IndexType`
pub(crate) const INDEX_NONE: i32 = 0;
pub(crate) const INDEX_GENERAL: i32 = 1;
pub(crate) const INDEX_FULLTEXT: i32 = 2;

impl Table {
    /// `ClusterColumn(&m_clusters, col_key, type)`
    fn index_column(&self, col_key: i64, fulltext: bool) -> ClusterColumn {
        ClusterColumn::new(self.own_ref().accessor(), col_key, fulltext)
    }
}

/// `m_index_accessors`: the search index of each column that has one. Who uses an index has a share of it.
pub(super) struct IndexAccessors(UnsafeCell<Vec<Option<Arc<StringIndex>>>>);

impl IndexAccessors {
    pub(super) const fn new() -> Self {
        IndexAccessors(UnsafeCell::new(Vec::new()))
    }

    fn list(&self) -> &[Option<Arc<StringIndex>>] {
        // SAFETY: the callers only copy from it, and that does not change it.
        unsafe { &*self.0.get() }
    }

    pub(super) fn len(&self) -> usize {
        self.list().len()
    }

    /// The index of this column, which there must be.
    pub(super) fn get(&self, col_ndx: usize) -> Option<Arc<StringIndex>> {
        self.list()[col_ndx].clone()
    }

    pub(super) fn set(&self, col_ndx: usize, index: Option<StringIndex>) {
        // SAFETY: the list is not used in another way meanwhile. The old index goes after that.
        let old = core::mem::replace(unsafe { &mut (&mut *self.0.get())[col_ndx] }, index.map(Arc::new));
        drop(old);
    }

    /// The indexes of the columns from `len` on go.
    pub(super) fn resize(&self, len: usize) {
        (len..self.len()).for_each(|col_ndx| self.set(col_ndx, None));
        // SAFETY: the list is not used in another way meanwhile.
        unsafe { (*self.0.get()).resize(len, None) } // Throws
    }
}

/// `void Table::refresh_index_accessors()`
pub fn refresh_index_accessors(t: &Table) {
    let num_columns = t.leaf_ndx2colkey.len();
    t.resize_index_accessors(num_columns); // Throws
    for col_ndx in 0..num_columns {
        let index_ref = t.index_refs.get_ref(col_ndx);
        if index_ref == 0 {
            t.index_accessors.set(col_ndx, None);
            continue;
        }
        let col_key = t.leaf_ndx2colkey(col_ndx);
        let fulltext = t.column_attr(col_key) & ATTR_FULLTEXT_INDEXED != 0;
        let column = t.index_column(col_key, fulltext);
        if let Some(index) = t.index(col_ndx) {
            index.refresh(column);
        } else {
            t.index_accessors.set(col_ndx, Some(StringIndex::attach(column, t.index_refs, col_ndx))); // Throws
        }
    }
}

/// `void Table::populate_search_index(ColKey)`
pub fn populate_search_index(t: &Table, col_key: i64) {
    let index = t.index(col_index(col_key)).expect("the column has an index");
    if !matches!(
        col_type(col_key),
        COL_TYPE_STRING
            | COL_TYPE_INT
            | COL_TYPE_BOOL
            | COL_TYPE_TIMESTAMP
            | COL_TYPE_OBJECTID
            | COL_TYPE_UUID
            | COL_TYPE_MIXED
    ) {
        terminate(c"Assertion failed: false && \"Data type does not support search index\"", 763);
    }
    let mut leaf = t.new_leaf(col_key);
    // Throws
    t.clusters.traverse(|cluster| {
        cluster.attach_leaf(col_key, &mut leaf); // Throws
        index.insert_cluster(cluster, &leaf); // Throws
        Step::Next
    });
}

// ---------------------------------------------------------------------------
// Index maintenance on object changes
// ---------------------------------------------------------------------------

/// `void Table::erase_from_search_indexes(ObjKey)`
pub fn erase_from_search_indexes(t: &Table, key: i64) {
    // Tombstones are in no index.
    if !crate::obj::key_unresolved(key) {
        for index in t.indexes() {
            index.erase(key); // Throws
        }
    }
}

/// The value that a new object gets in an indexed column, from what the caller gave.
fn initial_value(col_key: i64, value: Mixed) -> Mixed {
    let column_type = col_type(col_key);
    let supported = matches!(
        column_type,
        COL_TYPE_INT
            | COL_TYPE_BOOL
            | COL_TYPE_STRING
            | COL_TYPE_TIMESTAMP
            | COL_TYPE_OBJECTID
            | COL_TYPE_MIXED
            | COL_TYPE_UUID
    );
    if !supported {
        unreachable_code(855);
    }
    let nullable = col_attrs(col_key) & ATTR_NULLABLE != 0;
    match column_type {
        COL_TYPE_MIXED => value,
        // `default_value(nullable)`
        _ if value.is_null() && nullable => Mixed::NULL,
        COL_TYPE_STRING if value.is_null() => Mixed::text(Some(b"")),
        _ if value.is_null() => Mixed::new(column_type, [0; 2]),
        COL_TYPE_INT => Mixed::from_int(value.int_val()),
        // C++ sets only the first byte.
        COL_TYPE_BOOL => Mixed::from_bool(value.payload()[0] as u8 != 0),
        _ => value,
    }
}

/// `void Table::update_indexes(ObjKey, const FieldValues&)`
pub fn update_indexes(t: &Table, key: i64, values: &StdVec<FieldValue>) {
    if crate::obj::key_unresolved(key) {
        return;
    }
    // The values are in the order of their columns.
    let mut values = values.as_slice().iter().peekable();
    for col_ndx in 0..t.index_accessors.len() {
        let field = values.next_if(|field| col_index(field.col_key) == col_ndx);
        let Some(index) = t.index(col_ndx) else { continue };
        let col_key = t.leaf_ndx2colkey(col_ndx);
        if col_attrs(col_key) & ATTR_COLLECTION == 0 {
            let value = field.map_or(Mixed::NULL, |field| field.value);
            index.insert(key, &initial_value(col_key, value)); // Throws
        }
    }
}

/// `void Table::clear_indexes()`
pub fn clear_indexes(t: &Table) {
    for index in t.indexes() {
        index.clear(); // Throws
    }
}

// ---------------------------------------------------------------------------
// Adding and removing indexes
// ---------------------------------------------------------------------------

/// Whether a column can have an index of this type.
fn supports_index(col_key: i64, index_type: i32) -> bool {
    let attrs = col_attrs(col_key);
    match col_type(col_key) {
        COL_TYPE_STRING => attrs & ATTR_COLLECTION == 0 || attrs & ATTR_LIST != 0,
        COL_TYPE_INT | COL_TYPE_BOOL | COL_TYPE_TIMESTAMP | COL_TYPE_OBJECTID | COL_TYPE_MIXED | COL_TYPE_UUID => {
            attrs & ATTR_COLLECTION == 0 && index_type != INDEX_FULLTEXT
        }
        _ => false,
    }
}

/// `void Table::do_add_search_index(ColKey, IndexType)`
pub fn do_add_search_index(t: &Table, col_key: i64, index_type: i32) {
    let col_ndx = col_index(col_key);
    if t.index(col_ndx).is_some() {
        return;
    }
    if !supports_index(col_key, index_type) {
        throw_illegal_operation(c"Index not supported for this property: %1", &[text(t.column_name(col_key))]);
    }
    let column = t.index_column(col_key, index_type == INDEX_FULLTEXT);
    let index = StringIndex::create(column, t.allocator()); // Throws
    index.set_parent(t.index_refs, col_ndx);
    let index_ref = index.node_ref();
    t.index_accessors.set(col_ndx, Some(index));
    t.index_refs.set(col_ndx, index_ref as i64); // Throws
    populate_search_index(t, col_key); // Throws
}

/// `throw InvalidColumnKey("primary key cannot have a full text index")`
#[cold]
pub(super) fn throw_fulltext_primary_key() -> ! {
    throw(Class::InvalidColumnKey, InvalidProperty, b"primary key cannot have a full text index")
}

impl Table {
    /// Replaces the attributes of a column in the spec.
    fn set_column_attr(&self, col_key: i64, attr: u32) {
        let spec_ndx = self.colkey2spec_ndx(col_key);
        self.with_spec(|spec| spec.set_column_attr(spec_ndx, attr)) // Throws
    }
}

/// `void Table::add_search_index(ColKey, IndexType)`
pub fn add_search_index(t: &Table, col_key: i64, index_type: i32) {
    t.check_column(col_key); // Throws
    // As it is before the other index is removed, so it can end up with both attributes.
    let attr = t.column_attr(col_key);
    if col_key == t.primary_key_col() && index_type == INDEX_FULLTEXT {
        throw_fulltext_primary_key();
    }
    let (own_attr, other_attr) = match index_type {
        INDEX_NONE => return remove_search_index(t, col_key), // Throws
        INDEX_FULLTEXT => (ATTR_FULLTEXT_INDEXED, ATTR_INDEXED),
        _ => (ATTR_INDEXED, ATTR_FULLTEXT_INDEXED),
    };
    if attr & own_attr != 0 {
        return;
    }
    if attr & other_attr != 0 {
        remove_search_index(t, col_key); // Throws
    }
    do_add_search_index(t, col_key, index_type); // Throws
    t.set_column_attr(col_key, attr | own_attr); // Throws
}

/// `void Table::remove_search_index(ColKey)`
pub fn remove_search_index(t: &Table, col_key: i64) {
    t.check_column(col_key); // Throws
    let col_ndx = col_index(col_key);
    let Some(index) = t.index(col_ndx) else { return };
    index.destroy();
    t.index_accessors.set(col_ndx, None);
    t.index_refs.set(col_ndx, 0); // Throws
    t.set_column_attr(col_key, t.column_attr(col_key) & !(ATTR_INDEXED | ATTR_FULLTEXT_INDEXED)); // Throws
}

// ---------------------------------------------------------------------------
// What a column has
// ---------------------------------------------------------------------------

/// `bool Table::is_enumerated(ColKey) const noexcept`
pub fn is_enumerated(t: &Table, col_key: i64) -> bool {
    let spec_ndx = t.colkey2spec_ndx(col_key);
    t.with_spec(|spec| crate::spec::is_string_enum_type(spec, spec_ndx))
}

/// `IndexType Table::search_index_type(ColKey) const noexcept`
pub fn search_index_type(t: &Table, col_key: i64) -> i32 {
    if t.index(col_index(col_key)).is_none() {
        INDEX_NONE
    } else if t.column_attr(col_key) & ATTR_FULLTEXT_INDEXED != 0 {
        INDEX_FULLTEXT
    } else {
        INDEX_GENERAL
    }
}

impl Table {
    /// `get_string_index(column)->is_fulltext_index()`. Throws if the table does not have the column.
    pub(crate) fn has_fulltext_index(&self, col_key: i64) -> bool {
        self.check_column(col_key); // Throws
        search_index_type(self, col_key) == INDEX_FULLTEXT
    }
}

/// `Table::get_search_index(ColKey)`. Throws if the table does not have the column.
pub(crate) fn get_search_index(t: &Table, col_key: i64) -> Option<Arc<StringIndex>> {
    t.check_column(col_key); // Throws
    t.index(col_index(col_key))
}
