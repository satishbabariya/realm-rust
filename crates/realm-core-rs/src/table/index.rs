//! Search indexes: creating, refreshing, populating, updating and removing
//! the `StringIndex` accessors in `m_index_accessors`.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::columns::terminate;
use super::leaf::{with_leaf, LeafClass};
use super::misc::{text, throw_illegal_operation};
use super::*;
use crate::cluster::leaf::Kind;
use crate::cluster_tree::handle::{FieldValue, Step};
use crate::error_codes::code::InvalidProperty;
use crate::index_string::ClusterColumn;
use crate::throw::{throw, Class};
use crate::types::Mixed;

// `IndexType`
pub(crate) const INDEX_NONE: i32 = 0;
pub(crate) const INDEX_GENERAL: i32 = 1;
pub(crate) const INDEX_FULLTEXT: i32 = 2;

impl Table {
    /// `ClusterColumn(&m_clusters, col_key, type)`
    fn index_column(&self, col_key: i64, fulltext: bool) -> ClusterColumn {
        // SAFETY: the tree is that of this table, which owns the indexes.
        unsafe { ClusterColumn::new(self.clusters.as_ptr(), col_key, fulltext) }
    }
}

/// `void Table::refresh_index_accessors()`
#[export_name = "_ZN5realm5Table23refresh_index_accessorsEv"]
pub extern "C-unwind" fn refresh_index_accessors(t: &Table) {
    let num_columns = t.leaf_ndx2colkey.len();
    t.resize_index_accessors(num_columns); // Throws
    for col_ndx in 0..num_columns {
        let index_ref = t.index_refs.get_ref(col_ndx);
        if index_ref == 0 {
            // SAFETY: null is always valid, and the column has no index.
            unsafe { t.set_index(col_ndx, null_mut()) }
            continue;
        }
        let col_key = t.leaf_ndx2colkey(col_ndx);
        let fulltext = t.column_attr(col_key) & ATTR_FULLTEXT_INDEXED != 0;
        let column = t.index_column(col_key, fulltext);
        if let Some(index) = t.index(col_ndx) {
            index.refresh(column);
        } else {
            let parent = t.index_refs.as_array_parent();
            // SAFETY: the array of refs has that of the index.
            unsafe {
                let index = Index::attach(index_ref, parent, col_ndx, column, t.allocator()); // Throws
                t.set_index(col_ndx, index);
            }
        }
    }
}

/// `void Table::populate_search_index(ColKey)`
#[export_name = "_ZN5realm5Table21populate_search_indexENS_6ColKeyE"]
pub extern "C-unwind" fn populate_search_index(t: &Table, col_key: i64) {
    let index = t.index(col_index(col_key)).expect("the column has an index");
    let nullable = col_attrs(col_key) & ATTR_NULLABLE != 0;
    let is_list = col_attrs(col_key) & ATTR_LIST != 0;
    let class = match col_type(col_key) {
        // The array has the refs of the lists.
        COL_TYPE_STRING if is_list => LeafClass::Cluster(Kind::Int),
        COL_TYPE_STRING => LeafClass::Cluster(Kind::String),
        COL_TYPE_INT if nullable => LeafClass::Cluster(Kind::IntNull),
        COL_TYPE_INT => LeafClass::Cluster(Kind::Int),
        COL_TYPE_BOOL if nullable => LeafClass::Cluster(Kind::BoolNull),
        COL_TYPE_BOOL => LeafClass::Bool,
        COL_TYPE_TIMESTAMP => LeafClass::Cluster(Kind::Timestamp),
        COL_TYPE_OBJECTID if nullable => LeafClass::Cluster(Kind::ObjectIdNull),
        COL_TYPE_OBJECTID => LeafClass::ObjectId,
        COL_TYPE_UUID if nullable => LeafClass::Cluster(Kind::UuidNull),
        COL_TYPE_UUID => LeafClass::Uuid,
        COL_TYPE_MIXED => LeafClass::Cluster(Kind::Mixed),
        _ => terminate(c"Assertion failed: false && \"Data type does not support search index\"", 763),
    };
    let insert_clusters = |leaf: *mut u8| {
        t.clusters.traverse(|cluster| {
            let (keys, offset, len) = (cluster.keys(), cluster.offset(), cluster.len());
            // SAFETY: the leaf is of the type of the column. It has the values of the cluster, or
            // for lists the refs, in an `ArrayInteger`, which starts before the `ArrayPayload`.
            unsafe {
                cluster.init_leaf(col_key, leaf); // Throws
                if is_list {
                    index.insert_bulk_list(keys, offset, len, leaf.sub(L::Array_SIZE)); // Throws
                } else {
                    index.insert_bulk(keys, offset, len, leaf); // Throws
                }
            }
            Step::Next
        }) // Throws
    };
    // SAFETY: the allocator is that of the table.
    unsafe { with_leaf(class, t.allocator(), insert_clusters) } // Throws
}

// ---------------------------------------------------------------------------
// Index maintenance on object changes
// ---------------------------------------------------------------------------

/// `void Table::erase_from_search_indexes(ObjKey)`
#[export_name = "_ZN5realm5Table25erase_from_search_indexesENS_6ObjKeyE"]
pub extern "C-unwind" fn erase_from_search_indexes(t: &Table, key: i64) {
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
        COL_TYPE_STRING if value.is_null() => Mixed::from_text(b""),
        _ if value.is_null() => Mixed::new(column_type, [0; 2]),
        COL_TYPE_INT => Mixed::from_int(value.int_val()),
        // C++ sets only the first byte.
        COL_TYPE_BOOL => Mixed::from_bool(value.w[0] as u8 != 0),
        COL_TYPE_STRING if value.get_string().is_null() => Mixed::NULL,
        _ => value,
    }
}

/// `void Table::update_indexes(ObjKey, const FieldValues&)`
#[export_name = "_ZN5realm5Table14update_indexesENS_6ObjKeyERKNS_11FieldValuesE"]
pub extern "C-unwind" fn update_indexes(t: &Table, key: i64, values: &StdVec<FieldValue>) {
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
#[export_name = "_ZN5realm5Table13clear_indexesEv"]
pub extern "C-unwind" fn clear_indexes(t: &Table) {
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
#[export_name = "_ZN5realm5Table19do_add_search_indexENS_6ColKeyENS_9IndexTypeE"]
pub extern "C-unwind" fn do_add_search_index(t: &Table, col_key: i64, index_type: i32) {
    let col_ndx = col_index(col_key);
    if t.index(col_ndx).is_some() {
        return;
    }
    if !supports_index(col_key, index_type) {
        throw_illegal_operation(c"Index not supported for this property: %1", &[text(t.column_name(col_key))]);
    }
    let column = t.index_column(col_key, index_type == INDEX_FULLTEXT);
    // SAFETY: the table owns the new index. The array of refs gets its ref, and is in the table.
    let index_ref = unsafe {
        t.set_index(col_ndx, Index::create(column, t.allocator())); // Throws
        let index = t.index(col_ndx).unwrap();
        index.set_parent(t.index_refs.as_array_parent(), col_ndx);
        index.node_ref()
    };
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
#[export_name = "_ZN5realm5Table16add_search_indexENS_6ColKeyENS_9IndexTypeE"]
pub extern "C-unwind" fn add_search_index(t: &Table, col_key: i64, index_type: i32) {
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
#[export_name = "_ZN5realm5Table19remove_search_indexENS_6ColKeyE"]
pub extern "C-unwind" fn remove_search_index(t: &Table, col_key: i64) {
    t.check_column(col_key); // Throws
    let col_ndx = col_index(col_key);
    let Some(index) = t.index(col_ndx) else { return };
    index.destroy();
    // SAFETY: null is always valid. The nodes of the old index are gone.
    unsafe { t.set_index(col_ndx, null_mut()) }
    t.index_refs.set(col_ndx, 0); // Throws
    t.set_column_attr(col_key, t.column_attr(col_key) & !(ATTR_INDEXED | ATTR_FULLTEXT_INDEXED)); // Throws
}

// ---------------------------------------------------------------------------
// What a column has
// ---------------------------------------------------------------------------

/// `bool Table::is_enumerated(ColKey) const noexcept`
#[export_name = "_ZNK5realm5Table13is_enumeratedENS_6ColKeyE"]
pub extern "C" fn is_enumerated(t: &Table, col_key: i64) -> bool {
    let spec_ndx = t.colkey2spec_ndx(col_key);
    t.with_spec(|spec| crate::spec::is_string_enum_type(spec, spec_ndx))
}

/// `IndexType Table::search_index_type(ColKey) const noexcept`
#[export_name = "_ZNK5realm5Table17search_index_typeENS_6ColKeyE"]
pub extern "C" fn search_index_type(t: &Table, col_key: i64) -> i32 {
    if t.index(col_index(col_key)).is_none() {
        INDEX_NONE
    } else if t.column_attr(col_key) & ATTR_FULLTEXT_INDEXED != 0 {
        INDEX_FULLTEXT
    } else {
        INDEX_GENERAL
    }
}

/// `SearchIndex* Table::get_search_index(ColKey) const noexcept`
#[export_name = "_ZNK5realm5Table16get_search_indexENS_6ColKeyE"]
pub extern "C-unwind" fn get_search_index(t: &Table, col_key: i64) -> *mut u8 {
    t.check_column(col_key); // Throws
    t.index_accessors.at(col_index(col_key)).cast()
}

/// `StringIndex* Table::get_string_index(ColKey) const noexcept`: the
/// `dynamic_cast` always succeeds (every accessor is a `StringIndex`).
#[export_name = "_ZNK5realm5Table16get_string_indexENS_6ColKeyE"]
pub extern "C-unwind" fn get_string_index(t: &Table, col_key: i64) -> *mut u8 {
    get_search_index(t, col_key) // Throws
}
