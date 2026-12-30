//! Port of `realm/cluster.cpp`: `ClusterNode`, which is a node of a `ClusterTree`, `Cluster`, which
//! is a leaf of one, and `FieldValues`.
//!
//! A cluster is an array of refs. Slot 0 has the array of the keys (the general form), or a tagged
//! number of objects (the compact form, for the keys from 0 to that number). Slot `1 + i` has the
//! leaf of the column with index `i`. Each access to a leaf makes an accessor for it (see `leaf.rs`).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod erase;
mod field_values;

use crate::alloc::AllocRef;
use core::cell::{Cell, UnsafeCell};
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;

pub(crate) use erase::{cluster_remove_backlinks_keys, cluster_remove_backlinks_links};
pub(crate) use field_values::field_values_insert;

use crate::array::{destroy_deep_ref, ArrayCell, LocalArray, MemRef, NodeView, Place};
use crate::abi::layout as L;
use crate::leaf::{Accessor, Kind, Leaf};
use crate::array_unsigned::ArrayUnsigned;
use crate::cluster_tree::FieldValue;
use crate::error_codes::code;
use crate::libstdcxx::StdVec;
use crate::obj::{State, NULL_KEY};
use crate::table::columns::{find_or_add_backlink_column, get_opposite_column, get_opposite_table};
use crate::table::objects::get_name;
use crate::table::{
    col_attrs, col_index, col_type, Table, ATTR_COLLECTION, ATTR_NULLABLE, COL_TYPE_BACKLINK, COL_TYPE_BINARY,
    COL_TYPE_BOOL, COL_TYPE_DECIMAL, COL_TYPE_DOUBLE, COL_TYPE_FLOAT, COL_TYPE_INT, COL_TYPE_LINK, COL_TYPE_MIXED,
    COL_TYPE_OBJECTID, COL_TYPE_STRING, COL_TYPE_TIMESTAMP, COL_TYPE_TYPEDLINK, COL_TYPE_UUID,
};
use crate::throw::{throw, throw_format, Class};
use crate::types::{data_type, Mixed, ObjLink, Printable};

/// The slot of the first column. The keys come before it.
const FIRST_COLUMN: usize = 1;
/// The most objects in a cluster (`cluster_node_size`).
const MAX_OBJECTS: usize = 256;

/// The table of a tree and its allocator, for the accessors of the nodes. Both are valid for as long as anything uses this.
#[derive(Clone, Copy)]
pub(crate) struct Owner {
    /// `None` for a tree in an old dictionary.
    table: Option<NonNull<Table>>,
    alloc: AllocRef,
}

impl Owner {
    /// # Safety
    /// `table` must be null, or a table with this allocator. It must stay in place until the last accessor that has this is used
    /// the last time.
    pub(crate) unsafe fn new(table: *mut Table, alloc: AllocRef) -> Self {
        Owner { table: NonNull::new(table), alloc }
    }

    pub(crate) fn alloc(self) -> AllocRef {
        self.alloc
    }

    /// `get_owning_table()`
    pub(crate) fn table(&self) -> Option<&Table> {
        // SAFETY: the table is alive.
        self.table.map(|table| unsafe { table.as_ref() })
    }
}

/// `ClusterNode`, what the accessors of all nodes of a `ClusterTree` have.
///
/// The fields can change while a shared reference exists. A method that reads the node needs one that is attached.
pub(crate) struct ClusterNode {
    pub(crate) array: ArrayCell,
    owner: Owner,
    /// `m_keys`. It is not attached in the compact form, and has a parent only during [`Self::change_keys`].
    keys: UnsafeCell<ArrayUnsigned>,
    offset: Cell<u64>,
}

impl ClusterNode {
    /// `ClusterNode(offset, tree.get_alloc(), tree)`, which is not attached.
    pub(crate) fn new(owner: Owner, offset: u64) -> Self {
        ClusterNode {
            array: ArrayCell::new(owner.alloc),
            owner,
            keys: UnsafeCell::new(ArrayUnsigned::new(owner.alloc)),
            offset: Cell::new(offset),
        }
    }

    pub(crate) fn owner(&self) -> Owner {
        self.owner
    }

    /// `*get_owning_table()`
    pub(crate) fn table(&self) -> &Table {
        self.owner.table().expect("the tree is that of a table")
    }

    /// The array of the keys, which are relative to the offset of this node. `None` in the compact
    /// form. It must not be used after a change of the keys.
    pub(crate) fn keys(&self) -> Option<&ArrayUnsigned> {
        // SAFETY: the callers do nothing that changes the keys while they use this.
        Some(unsafe { &*self.keys.get() }).filter(|keys| keys.is_attached())
    }

    /// Runs `change`, which must use the keys only through its argument. The node gets the new ref if they move.
    pub(crate) fn change_keys<R>(&self, change: impl FnOnce(&mut ArrayUnsigned) -> R) -> R {
        // SAFETY: the keys are used in no other way until `change` returns. The node stays in place until then, and after that
        // the keys have no parent any more.
        let (keys, place) = unsafe { (&mut *self.keys.get(), self.array.place(0)) };
        keys.set_parent(place);
        let result = change(keys); // Throws
        keys.set_parent(Place::NONE);
        result
    }

    /// Attaches the array of the keys.
    ///
    /// # Safety
    /// `ref` must be that of the keys of a node in the allocator.
    pub(crate) unsafe fn attach_keys_at(&self, r#ref: usize) {
        // SAFETY: same contract.
        self.change_keys(|keys| unsafe { keys.init_from_ref(r#ref) })
    }

    /// `get_key_value(ndx)`: the key of an object without the offset.
    pub(crate) fn key_value(&self, ndx: usize) -> u64 {
        self.keys().map_or(ndx as u64, |keys| keys.get(ndx))
    }

    /// `get_offset()`: what is added to [`Self::key_value`].
    pub(crate) fn offset(&self) -> u64 {
        self.offset.get()
    }

    pub(crate) fn set_offset(&self, offset: u64) {
        self.offset.set(offset)
    }

    /// `get_real_key(ndx)`: the key of an object.
    pub(crate) fn key(&self, ndx: usize) -> i64 {
        self.key_value(ndx).wrapping_add(self.offset()) as i64
    }
}

/// `Cluster`, a leaf of a [`ClusterTree`](crate::cluster_tree::ClusterTree). It has no fields of its own.
pub(crate) struct Cluster(ClusterNode);

impl Deref for Cluster {
    type Target = ClusterNode;
    fn deref(&self) -> &ClusterNode {
        &self.0
    }
}

/// The accessor of the leaf of a column in a cluster. The array of the cluster gets the new ref if the leaf moves.
pub(crate) struct ColumnLeaf<'a>(Leaf, PhantomData<&'a Cluster>);

impl Deref for ColumnLeaf<'_> {
    type Target = Leaf;
    fn deref(&self) -> &Leaf {
        &self.0
    }
}

impl DerefMut for ColumnLeaf<'_> {
    fn deref_mut(&mut self) -> &mut Leaf {
        &mut self.0
    }
}

/// The accessor class for the leaf of a column, or `None` if no column has such a type.
pub(crate) fn leaf_kind(col_key: i64) -> Option<Kind> {
    let attributes = col_attrs(col_key);
    if attributes & ATTR_COLLECTION != 0 {
        return Some(Kind::Ref);
    }
    Some(match col_type(col_key) {
        COL_TYPE_INT if attributes & ATTR_NULLABLE != 0 => Kind::IntNull,
        COL_TYPE_INT => Kind::Int,
        COL_TYPE_BOOL => Kind::BoolNull,
        COL_TYPE_FLOAT => Kind::Float,
        COL_TYPE_DOUBLE => Kind::Double,
        COL_TYPE_STRING => Kind::String,
        COL_TYPE_BINARY => Kind::Binary,
        COL_TYPE_MIXED => Kind::Mixed,
        COL_TYPE_TIMESTAMP => Kind::Timestamp,
        COL_TYPE_DECIMAL => Kind::Decimal,
        COL_TYPE_OBJECTID => Kind::ObjectIdNull,
        COL_TYPE_UUID => Kind::UuidNull,
        COL_TYPE_LINK => Kind::Key,
        COL_TYPE_TYPEDLINK => Kind::TypedLink,
        COL_TYPE_BACKLINK => Kind::Backlink,
        _ => return None,
    })
}

impl Table {
    /// An accessor for the leaves of a column, which is not attached.
    pub(crate) fn new_leaf(&self, col_key: i64) -> Leaf {
        let kind = leaf_kind(col_key).expect("the column has a valid type");
        Leaf::new(kind, self.allocator())
    }
}

/// `REALM_UNREACHABLE()` at a line of `cluster.cpp`.
#[cold]
fn unreachable_at(line: i64) -> ! {
    const FILE: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/cluster.cpp");
    crate::terminate::terminate(c"Unreachable code", FILE, line)
}

/// The name of the table, for a message.
fn text(name: &[u8]) -> Printable<'_> {
    Printable::bytes(name)
}

/// `static MemRef Cluster::create_empty_cluster(Allocator&)`: a cluster without columns.
pub(crate) fn create_empty_cluster(alloc: AllocRef) -> MemRef {
    let array = LocalArray::new(alloc);
    array.create(L::NodeHeader_type_HasRefs, false, 0, 0); // Throws
    array.push(1); // Throws. A tagged zero.
    array.mem()
}

// ---------------------------------------------------------------------------
// Cluster: creation, and what it has
// ---------------------------------------------------------------------------

impl Cluster {
    /// `Cluster(offset, tree.get_alloc(), tree)`, which is not attached.
    pub(crate) fn new(owner: Owner, offset: u64) -> Self {
        Cluster(ClusterNode::new(owner, offset))
    }

    /// An accessor without a parent for the cluster at `mem`.
    ///
    /// # Safety
    /// `mem` must be a leaf of a tree of this owner.
    pub(crate) unsafe fn at(owner: Owner, offset: u64, mem: MemRef) -> Self {
        let this = Self::new(owner, offset);
        // SAFETY: same contract.
        unsafe { this.array.init_from_mem(mem) };
        this.attach_keys();
        this
    }

    /// An accessor for the cluster at `mem`, whose object at `ndx` has this key.
    ///
    /// # Safety
    /// As for [`Self::at`].
    pub(crate) unsafe fn with_object(owner: Owner, mem: MemRef, ndx: usize, key: i64) -> Self {
        // SAFETY: same contract.
        let this = unsafe { Self::at(owner, 0, mem) };
        this.set_offset((key as u64).wrapping_sub(this.key_value(ndx)));
        this
    }

    /// Attaches the keys to what the node has, if there are any.
    fn attach_keys(&self) {
        if self.array.get_tagged(0).is_none() {
            // SAFETY: a slot 0 without a tag has the ref of the keys.
            unsafe { self.attach_keys_at(self.array.get_ref(0)) }
        }
    }

    /// `update_from_parent()`: attaches the cluster to the node that the parent has now. Like C++, this keeps an old array of
    /// keys if there is none now.
    pub(crate) fn update_from_parent(&self) {
        self.array.init_from_parent();
        self.attach_keys();
    }

    /// The number of objects in the compact form.
    fn compact_len(&self) -> usize {
        self.array.get(0) as usize >> 1
    }

    /// `node_size()`: the number of objects, which is 0 if the cluster is not attached.
    pub(crate) fn len(&self) -> usize {
        if !self.array.is_attached() {
            return 0;
        }
        self.keys().map_or_else(|| self.compact_len(), ArrayUnsigned::len)
    }

    /// `lower_bound_key(RowKey)`: the index of the first object whose [`key_value`] is not less.
    ///
    /// [`key_value`]: ClusterNode::key_value
    pub(crate) fn lower_bound_key(&self, key_value: u64) -> usize {
        match self.keys() {
            Some(keys) => keys.lower_bound(key_value),
            None => key_value.min(self.compact_len() as u64) as usize,
        }
    }

    /// The index of the object with this [`key_value`](ClusterNode::key_value).
    fn find(&self, key_value: u64) -> Option<usize> {
        let ndx = self.lower_bound_key(key_value);
        (ndx < self.len() && self.key_value(ndx) == key_value).then_some(ndx)
    }

    /// `ensure_general_form()`: creates an array for the keys if there is none.
    pub(crate) fn ensure_general_form(&self) {
        if self.keys().is_none() {
            let len = self.compact_len();
            self.change_keys(|keys| {
                keys.create(len, 255); // Throws
                keys.update_parent(); // Throws
                for ndx in 0..len {
                    keys.set(ndx, ndx as u64); // Throws
                }
            });
        }
    }

    /// The accessor class for the leaf of a column. The strings of an enumerated column are integers
    /// there.
    fn stored_kind(&self, col_key: i64) -> Option<Kind> {
        let table = self.table();
        match leaf_kind(col_key) {
            Some(Kind::String) if table.is_string_enum(table.leaf_ndx2spec_ndx(col_index(col_key))) => Some(Kind::Int),
            kind => kind,
        }
    }

    /// The accessor of the leaf of a column. `kind` is that of [`leaf_kind`] or [`Self::stored_kind`].
    fn leaf_of_kind(&self, kind: Kind, col_key: i64) -> ColumnLeaf<'_> {
        let col_ndx = col_index(col_key);
        // SAFETY: the table has the column, whose leaf has this format. The result borrows the cluster, so its array outlives
        // the accessor.
        let place = unsafe { self.array.place(col_ndx + FIRST_COLUMN) };
        let mut leaf = Leaf::new(kind, self.array.allocator());
        leaf.set_spec(self.owner(), col_ndx);
        leaf.set_parent(place);
        leaf.init_from_parent();
        ColumnLeaf(leaf, PhantomData)
    }

    /// The accessor of the leaf of a column.
    pub(crate) fn leaf(&self, col_key: i64) -> ColumnLeaf<'_> {
        assert!(self.table().leaf_ndx2colkey(col_index(col_key)) == col_key);
        self.leaf_of_kind(leaf_kind(col_key).expect("the column has a valid type"), col_key)
    }

    /// Attaches `leaf` to the leaf of a column, to read it until the cluster changes. Throws if the table does not have the
    /// column, and panics if the kind is not the one for it.
    pub(crate) fn attach_leaf(&self, col_key: i64, leaf: &mut Leaf) {
        assert!(leaf_kind(col_key) == Some(leaf.kind()));
        if let Some(table) = self.owner().table() {
            table.check_column(col_key); // Throws
        }
        let col_ndx = col_index(col_key);
        leaf.set_spec(self.owner(), col_ndx);
        // SAFETY: the leaf of the column has the format for the kind.
        unsafe { leaf.init_from_ref(self.array.get_ref(col_ndx + FIRST_COLUMN)) }
    }

    /// The group of the table.
    fn group(&self) -> &crate::group::Group {
        self.table().parent_group().expect("the table is in a group")
    }

    /// `create()`: a new node with a leaf for each column.
    pub(crate) fn create(owner: Owner) -> Self {
        let this = Self::new(owner, 0);
        let array = &this.array;
        array.create(L::NodeHeader_type_HasRefs, false, FIRST_COLUMN, 0); // Throws
        array.set_tagged(0, 0); // Throws
        for col_key in this.table().all_columns() {
            let slot = col_index(col_key) + FIRST_COLUMN;
            while array.len() <= slot {
                array.push(0); // Throws
            }
            let kind = this.stored_kind(col_key).unwrap_or_else(|| unreachable_at(193));
            let mut leaf = Leaf::new(kind, array.allocator());
            leaf.create(); // Throws
            array.set(slot, leaf.node_ref() as i64); // Throws
        }
        array.ensure_size(array.len() * 8); // Throws
        array.take_missing_parent_update();
        this
    }
}

/// `static size_t Cluster::node_size_from_header(Allocator&, const char*)`: the number of objects of a cluster.
pub(crate) fn cluster_node_size(node: NodeView<'_>) -> usize {
    match node.child(0) {
        Some(keys) => keys.header.size(),
        None => (node.elements().get(0) >> 1) as usize,
    }
}

// ---------------------------------------------------------------------------
// Cluster: columns
// ---------------------------------------------------------------------------

impl Cluster {
    /// `void Cluster::insert_column(ColKey)`: adds a leaf with a default value for each object.
    pub(crate) fn insert_column(&self, col_key: i64) {
        let array = &self.array;
        let slot = col_index(col_key) + FIRST_COLUMN;
        let kind = leaf_kind(col_key).unwrap_or_else(|| unreachable_at(649));
        let mut leaf = Leaf::new(kind, array.allocator());
        if kind == Kind::Ref {
            leaf.array_mut().create(L::NodeHeader_type_HasRefs, false, self.len(), 0); // Throws
        } else {
            leaf.create(); // Throws
            for _ in 0..self.len() {
                leaf.add_default(col_attrs(col_key) & ATTR_NULLABLE != 0); // Throws
            }
        }
        // C++ does not do self for a collection, so it writes outside of the node there if a column before self one has no
        // place yet.
        while array.len() < slot {
            array.push(0); // Throws
        }
        if slot == array.len() {
            array.push(leaf.node_ref() as i64); // Throws
        } else {
            array.set(slot, leaf.node_ref() as i64); // Throws
        }
    }

    /// `void Cluster::remove_column(ColKey)`
    pub(crate) fn remove_column(&self, col_key: i64) {
        let array = &self.array;
        let slot = col_index(col_key) + FIRST_COLUMN;
        let r#ref = array.get_ref(slot);
        if r#ref != 0 {
            // SAFETY: the leaf is not used after self. Its ref is replaced below.
            unsafe { destroy_deep_ref(r#ref, array.allocator()) };
        }
        if slot == array.len() - 1 {
            array.remove(slot); // Throws
        } else {
            array.set(slot, 0); // Throws
        }
    }
}

// ---------------------------------------------------------------------------
// Cluster: objects
// ---------------------------------------------------------------------------

/// `*table.get_opposite_table(col)`
fn opposite_table(table: &Table, col_key: i64) -> &Table {
    // SAFETY: the target of a link column is a table of the same group, which keeps it alive.
    unsafe { Table::from_ref(&get_opposite_table(table, col_key)) } // Throws
}

impl Cluster {
    /// Adds a backlink to an object that `origin_key` links to with a column for any table.
    fn add_backlink(&self, col_key: i64, link: ObjLink, target_table: &Table, origin_key: i64) {
        let backlink_col = find_or_add_backlink_column(target_table, col_key, self.table().key()); // Throws
        target_table.clusters.get(link.key).add_backlink(backlink_col, origin_key); // Throws
    }

    /// `do_insert_key(ndx, col, value, origin_key)`
    fn insert_key(&self, ndx: usize, col_key: i64, value: &Mixed, origin_key: i64) {
        let target_key = if value.is_null() { NULL_KEY } else { value.int_val() };
        self.leaf(col_key).array_mut().insert(ndx, target_key.wrapping_add(1)); // Throws
        if target_key != NULL_KEY {
            let backlink_col = get_opposite_column(self.table(), col_key);
            let target_table = opposite_table(self.table(), col_key); // Throws
            target_table.clusters.get(target_key).add_backlink(backlink_col, origin_key); // Throws
        }
    }

    /// `do_insert_mixed(ndx, col, value, origin_key)`
    fn insert_mixed(&self, ndx: usize, col_key: i64, value: &Mixed, origin_key: i64) {
        self.leaf(col_key).mixed_mut().insert(ndx, value); // Throws
        if value.is_type(data_type::TYPED_LINK) {
            let fail = |message| throw(Class::IllegalOperation, code::IllegalOperation, message);
            if self.table().is_asymmetric() {
                fail(b"Object value not supported in asymmetric table");
            }
            let target_table = self.group().attached_table(value.link().table); // Throws
            if target_table.is_asymmetric() {
                fail(b"Ephemeral object value not supported");
            }
            self.add_backlink(col_key, value.link(), target_table, origin_key); // Throws
        }
    }

    /// `do_insert_link(ndx, col, value, origin_key)`
    fn insert_link(&self, ndx: usize, col_key: i64, value: &Mixed, origin_key: i64) {
        let link = if value.is_null() { ObjLink::NULL } else { value.link() };
        self.leaf(col_key).links_mut().insert(ndx, link); // Throws
        if link.truthy() {
            let target_table = self.group().attached_table(link.table); // Throws
            self.add_backlink(col_key, link, target_table, origin_key); // Throws
        }
    }

    /// `insert_row(ndx, key, values)`: adds an object. The columns without a value get the default one.
    fn insert_row(&self, ndx: usize, key_value: u64, values: &StdVec<FieldValue>) {
        self.array.copy_on_write(self.array.len() * 8); // Throws
        match self.keys() {
            Some(_) => self.change_keys(|keys| keys.insert(ndx, key_value)), // Throws
            None => self.array.set_tagged(0, self.compact_len() as u64 + 1), // Throws
        }
        let origin_key = key_value.wrapping_add(self.offset()) as i64;
        let mut values = values.as_slice().iter().peekable();
        for col_key in self.table().all_columns() {
            let attributes = col_attrs(col_key);
            let is_same_column = |value: &&FieldValue| col_index(value.col_key) == col_index(col_key);
            let mut value = values.next_if(is_same_column).map_or(Mixed::NULL, |value| value.value);
            if attributes & ATTR_COLLECTION != 0 {
                value = Mixed::NULL;
            }
            match leaf_kind(col_key) {
                Some(Kind::Mixed) => self.insert_mixed(ndx, col_key, &value, origin_key), // Throws
                Some(Kind::Key) => self.insert_key(ndx, col_key, &value, origin_key), // Throws
                Some(Kind::TypedLink) => self.insert_link(ndx, col_key, &value, origin_key), // Throws
                Some(kind) => {
                    let has_data = value.is_type(data_type::STRING) || value.is_type(data_type::BINARY);
                    assert!(value.is_null() || has_data || !matches!(kind, Kind::String | Kind::Binary));
                    let is_nullable = attributes & ATTR_NULLABLE != 0;
                    self.leaf(col_key).insert_value(ndx, &value, is_nullable) // Throws
                }
                None => {}
            }
        }
    }

    /// `move(ndx, new_leaf, offset)`: moves the objects from `ndx` on to the end of `new_leaf`, and
    /// subtracts `offset` from their keys. Both must have an array of keys.
    pub(crate) fn move_to(&self, ndx: usize, new_leaf: &Cluster, offset: i64) {
        for col_key in self.table().all_columns() {
            let Some(kind) = self.stored_kind(col_key) else { continue };
            self.leaf_of_kind(kind, col_key).move_to(&mut new_leaf.leaf_of_kind(kind, col_key), ndx) // Throws
        }
        let (Some(keys), true) = (self.keys(), new_leaf.keys().is_some()) else {
            panic!("a cluster in the compact form can't be divided");
        };
        new_leaf.change_keys(|new_keys| {
            for ndx in ndx..keys.len() {
                new_keys.push(keys.get(ndx).wrapping_sub(offset as u64)); // Throws
            }
        });
        self.change_keys(|keys| keys.truncate(ndx)); // Throws
    }

    /// `throw KeyAlreadyUsed(...)`
    #[cold]
    fn throw_key_already_used(&self, key_value: u64) -> ! {
        let args = [Printable::uint(key_value), text(get_name(self.table()))];
        throw_format(Class::KeyAlreadyUsed, code::KeyAlreadyUsed, c"When inserting key '%1' in '%2'", &args)
    }

    /// `ref_type Cluster::insert(RowKey, const FieldValues&, State&)`: adds an object. If the cluster is
    /// full, this divides it and returns the ref of the new one.
    pub(crate) fn insert(&self, key_value: u64, values: &StdVec<FieldValue>, state: &mut State) -> usize {
        let len = self.len();
        let ndx = self.lower_bound_key(key_value);
        let next_key_value = (ndx < len).then(|| self.key_value(ndx));
        if next_key_value == Some(key_value) {
            self.throw_key_already_used(key_value);
        }
        if len < MAX_OBJECTS {
            if key_value > len as u64 {
                self.ensure_general_form(); // Throws
            }
            self.insert_row(ndx, key_value, values); // Throws
            state.set_mem(self.array.mem());
            state.index = ndx;
            return 0;
        }
        let new_leaf = Cluster::create(self.owner()); // Throws
        match next_key_value {
            None => {
                new_leaf.insert_row(0, 0, values); // Throws
                state.split_key = key_value as i64;
                state.set_mem(new_leaf.array.mem());
                state.index = 0;
            }
            Some(split_key) => {
                new_leaf.ensure_general_form(); // Throws
                self.move_to(ndx, &new_leaf, split_key as i64); // Throws
                self.insert_row(ndx, key_value, values); // Throws
                state.set_mem(self.array.mem());
                state.split_key = split_key as i64;
                state.index = ndx;
            }
        }
        new_leaf.array.node_ref()
    }

    /// `bool Cluster::try_get(RowKey, State&) const noexcept`
    pub(crate) fn try_get(&self, key_value: u64, state: &mut State) -> bool {
        state.set_mem(self.array.mem());
        let ndx = self.lower_bound_key(key_value);
        let found = ndx < self.len() && self.key_value(ndx) == key_value;
        if found || self.keys().is_some() {
            state.index = ndx;
        }
        found
    }

    /// `ObjKey Cluster::get(size_t, State&) const`
    pub(crate) fn get(&self, ndx: usize, state: &mut State) -> i64 {
        state.index = ndx;
        state.set_mem(self.array.mem());
        self.key(ndx)
    }

    /// `size_t Cluster::get_ndx(RowKey, size_t ndx) const noexcept`: the index in the tree of an object.
    /// `ndx` is that of the first object here.
    pub(crate) fn get_ndx(&self, key_value: u64, ndx: usize) -> usize {
        self.find(key_value).map_or(usize::MAX, |found| found.wrapping_add(ndx))
    }
}

