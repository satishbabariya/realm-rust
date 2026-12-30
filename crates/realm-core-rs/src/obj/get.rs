//! Reading the values of an object.

use super::*;
use crate::abi::array::NodeView;
use crate::array::get_from_header;
use crate::cluster::leaf_kind;
use crate::leaf::{binary_in, text_in, Accessor, Leaf};

impl Obj {
    /// The ref in the slot of a column.
    ///
    /// # Safety
    /// The accessor must be up to date, and its table must have a column with this index.
    pub(super) unsafe fn column_ref(&self, idx: u32) -> usize {
        // SAFETY: the memory is that of the cluster of the object.
        unsafe { get_from_header(self.mem.get().addr, idx as usize + 1) as usize }
    }

    /// The node of the leaf of a column. The accessor must be up to date.
    fn leaf_node(&self, idx: u32) -> NodeView<'_> {
        // SAFETY: the leaf is a node of the table, which changes only after the accessor of the object is used.
        unsafe { NodeView::new(self.column_ref(idx), self.unchecked_table().allocator()) }
    }

    /// The leaf of a column, to read it. The accessor must be up to date.
    pub(super) fn current_leaf(&self, idx: u32) -> Leaf {
        let table = self.unchecked_table();
        let kind = leaf_kind(table.leaf_ndx2colkey(idx as usize)).expect("the column has a valid type");
        // SAFETY: the memory is that of a cluster of the table, whose leaf for the column has this format. The allocator is
        // that of the table, which outlives the use of the object.
        unsafe {
            let mut leaf = Leaf::new(kind, table.allocator());
            leaf.set_spec(&table.clusters, idx as usize);
            leaf.init_from_ref(self.column_ref(idx)); // Throws
            leaf
        }
    }

    /// What the leaf of a column has. A text or binary value points into it.
    pub(super) fn field(&self, idx: u32) -> Mixed {
        self.refresh(); // Throws
        self.current_leaf(idx).get_any(self.row.get()) // Throws
    }

    /// `_get<int64_t>(ColKey::Idx)`: an integer, or the ref of a collection.
    pub(crate) fn int_field(&self, idx: u32) -> i64 {
        self.refresh(); // Throws
        self.leaf_node(idx).elements().get(self.row.get())
    }

    /// `_get<StringData>(ColKey::Idx)`, for a column of strings
    pub(super) fn string_field(&self, idx: u32) -> StringData {
        self.refresh(); // Throws
        let table = self.table(); // Throws
        if table.is_string_enum(table.leaf_ndx2spec_ndx(idx as usize)) {
            return self.current_leaf(idx).texts().get(self.row.get()).into();
        }
        text_in(self.leaf_node(idx), self.row.get()).into()
    }

    /// `_get<BinaryData>(ColKey::Idx)`, for a column of binaries
    pub(super) fn binary_field(&self, idx: u32) -> BinaryData {
        self.refresh(); // Throws
        binary_in(self.leaf_node(idx), self.row.get()).into()
    }

    /// `_get<Mixed>(ColKey::Idx)`, for a column with values of any type: null for a link to a tombstone
    pub(super) fn mixed_field(&self, idx: u32) -> Mixed {
        let value = self.field(idx); // Throws
        if value.is_unresolved_link() { Mixed::NULL } else { value }
    }

    /// `_get<ObjKey>(ColKey::Idx)`, for a column of links: null for a link to a tombstone
    pub(super) fn link_field(&self, idx: u32) -> i64 {
        let key = self.int_field(idx).wrapping_sub(1); // Throws
        if key_unresolved(key) { NULL_KEY } else { key }
    }

    /// `get<ObjKey>(ColKey)`: the key that a link has, or [`NULL_KEY`].
    pub(crate) fn link_key(&self, col: i64) -> i64 {
        self.table().check_column(col); // Throws
        assert!(col_type(col) == CT_LINK && !col_has(col, ATTR_COLLECTION));
        self.link_field(col_idx(col)) // Throws
    }

    /// `get_any(ColKey)`. It throws if the object is not valid, or has no such column.
    pub(crate) fn value(&self, col: i64) -> Mixed {
        let table = self.table(); // Throws
        table.check_column(col); // Throws
        let idx = col_idx(col);
        if col_has(col, ATTR_COLLECTION) {
            let collection = self.int_field(idx) as usize; // Throws
            return mixed_ref(collection, table_get_collection_type(table.as_ptr(), col) as i32);
        }
        // All of them throw as `refresh`.
        match col_type(col) {
            CT_INT if !col_has(col, ATTR_NULLABLE) => Mixed::from_int(self.int_field(idx)),
            CT_STRING => self.string_field(idx).into(),
            CT_BINARY => mixed_binary(self.binary_field(idx)),
            CT_MIXED => self.mixed_field(idx),
            CT_LINK => mixed_key(self.link_field(idx)),
            CT_INT | CT_BOOL | CT_FLOAT | CT_DOUBLE | CT_TIMESTAMP | CT_DECIMAL | CT_OBJECTID | CT_UUID => self.field(idx),
            _ => unreachable_code(651),
        }
    }

    /// `is_null(ColKey)`
    pub(crate) fn is_null(&self, col: i64) -> bool {
        self.checked_refresh(); // Throws
        if !col_has(col, ATTR_NULLABLE) || col_has(col, ATTR_COLLECTION) {
            return false;
        }
        assert!(self.table().leaf_ndx2colkey(col_idx(col) as usize) == col);
        let row = self.row.get();
        match self.current_leaf(col_idx(col)) {
            Leaf::Binary(binaries) => binaries.is_null(row),
            // Also a link to a tombstone.
            Leaf::Key(keys) => keys.get(row).wrapping_sub(1) < 0,
            Leaf::TypedLink(_) | Leaf::Backlink(_) => unreachable_code(785),
            leaf => leaf.get_any(row).is_null(),
        }
    }
}

pub(super) fn mixed_binary(value: BinaryData) -> Mixed {
    if value.is_null() {
        return Mixed::NULL;
    }
    Mixed::new(data_type::BINARY, [value.data as u64, value.size as u64])
}
