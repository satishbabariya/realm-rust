//! Port of `realm/cluster.cpp`: `ClusterNode`, which is a node of a `ClusterTree`, `Cluster`, which
//! is a leaf of one, and `FieldValues`.
//!
//! A cluster is an array of refs. Slot 0 has the array of the keys (the general form), or a tagged
//! number of objects (the compact form, for the keys from 0 to that number). Slot `1 + i` has the
//! leaf of the column with index `i`. Each access to a leaf constructs an accessor for it on the
//! stack, as C++ does (see `cluster/leaf.rs`).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod dump;
mod erase;
mod field_values;
pub(crate) mod leaf;
mod rtti;

use core::cell::Cell;
use core::mem::offset_of;
use core::ops::Deref;

pub(crate) use dump::cluster_dump_objects;
pub(crate) use erase::{cluster_erase, cluster_nullify_incoming_links};
pub(crate) use erase::{cluster_remove_backlinks_keys, cluster_remove_backlinks_links};
pub(crate) use field_values::field_values_insert;
use leaf::{Kind, Leaf, LeafBuf};
use rtti::typed_link_vtable;
pub(crate) use rtti::{cluster_d1, key_array_vptr};

use crate::abi::array::{
    construct_array_at, destroy_deep_ref, get_size_from_header, translate, vtable_fn, ArrayCell, LocalArray, MemRef,
};
use crate::abi::layout as L;
use crate::array::get_from_header;
use crate::array_unsigned::UnsignedCell;
use crate::bpt::Bpt;
use crate::cluster_tree::{ClusterTree, FieldValue};
use crate::cluster_tree::node::{Node, NodeBuf};
use crate::collection_parent::elem::LinkE;
use crate::error_codes::code;
use crate::libstdcxx::StdVec;
use crate::obj::{Obj, State, NULL_KEY};
use crate::table::columns::{find_or_add_backlink_column, get_opposite_column, get_opposite_table};
use crate::table::objects::get_name;
use crate::table::{
    col_attrs, col_index, col_type, Table, ATTR_COLLECTION, ATTR_NULLABLE, COL_TYPE_BACKLINK, COL_TYPE_BINARY,
    COL_TYPE_BOOL, COL_TYPE_DECIMAL, COL_TYPE_DOUBLE, COL_TYPE_FLOAT, COL_TYPE_INT, COL_TYPE_LINK, COL_TYPE_MIXED,
    COL_TYPE_OBJECTID, COL_TYPE_STRING, COL_TYPE_TIMESTAMP, COL_TYPE_TYPEDLINK, COL_TYPE_UUID,
};
use crate::throw::{throw, throw_format, Class};
use crate::types::{data_type, Mixed, ObjLink, Printable, StringData};
use crate::{array_mixed, array_string};

/// The slot of the first column. The keys come before it.
const FIRST_COLUMN: usize = 1;
/// The most objects in a cluster (`cluster_node_size`).
const MAX_OBJECTS: usize = 256;

/// `ClusterNode`, the base class of the nodes of a `ClusterTree`.
///
/// A reference to one is a promise that it is constructed, that its tree and the table of that are
/// alive, and that it is attached to a node of the tree, unless a function says otherwise. All
/// fields are cells, because other pointers reach the node while a shared reference exists. It must
/// stay in place, because the array of the keys has a pointer to its parent.
#[repr(C)]
pub struct ClusterNode {
    pub(crate) array: ArrayCell,
    tree_top: Cell<*const ClusterTree>,
    /// `m_keys`. It is not attached in the compact form.
    pub(crate) keys: UnsignedCell,
    offset: Cell<u64>,
}
const _: () = {
    assert!(size_of::<ClusterNode>() == L::ClusterNode_SIZE && size_of::<ClusterNode>() == L::Cluster_SIZE);
    assert!(offset_of!(ClusterNode, tree_top) == L::ClusterNode_m_tree_top);
    assert!(offset_of!(ClusterNode, keys) == L::ClusterNode_m_keys);
    assert!(offset_of!(ClusterNode, offset) == L::ClusterNode_m_offset);
};

impl ClusterNode {
    pub(crate) fn as_ptr(&self) -> *mut u8 {
        (&raw const *self).cast_mut().cast()
    }

    /// `ClusterNode(offset, tree.get_alloc(), tree)`, which is not attached.
    ///
    /// # Safety
    /// `this` must be writable, and stay in place from now on. `vtable` must be that of the class of
    /// the node. The tree must outlive it.
    pub(crate) unsafe fn construct(this: *mut Self, vtable: *const u8, offset: u64, tree: &ClusterTree) {
        const NODE: usize = 0x10;
        const PARENT: usize = 0xf8;
        // SAFETY: same contract. The vtable has these address points.
        unsafe {
            construct_array_at(this.cast(), vtable.add(NODE), vtable.add(PARENT), tree.allocator());
            (&raw mut (*this).tree_top).write(Cell::new(tree));
            (&raw mut (*this).keys).write(UnsignedCell::new(key_array_vptr(), tree.allocator()));
            (&raw mut (*this).offset).write(Cell::new(offset));
            (*this).keys.set_parent((*this).array.as_array_parent(), 0);
        }
    }

    /// Whether this is a [`Cluster`].
    pub(crate) fn is_leaf(&self) -> bool {
        // SAFETY: a node starts with its vptr.
        unsafe { *self.as_ptr().cast::<*const u8>() == rtti::cluster_vtable().wrapping_add(0x10) }
    }

    /// `m_tree_top`
    pub(crate) fn tree(&self) -> &ClusterTree {
        // SAFETY: the tree is alive.
        unsafe { &*self.tree_top.get() }
    }

    /// `*get_owning_table()`
    pub(crate) fn table(&self) -> &Table {
        self.tree().owner().expect("the tree is that of a table")
    }

    /// The array of the keys, which are relative to the offset of this node. `None` in the compact
    /// form.
    pub(crate) fn keys(&self) -> Option<&UnsignedCell> {
        self.keys.is_attached().then_some(&self.keys)
    }

    /// `m_keys.is_attached() ? &m_keys : nullptr`, an `ArrayUnsigned`.
    pub(crate) fn key_array(&self) -> *const u8 {
        self.keys().map_or(core::ptr::null(), |keys| (&raw const *keys).cast())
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

/// `Cluster`, a leaf of a [`ClusterTree`]. It has no fields of its own.
#[repr(transparent)]
pub struct Cluster(ClusterNode);

impl Deref for Cluster {
    type Target = ClusterNode;
    fn deref(&self) -> &ClusterNode {
        &self.0
    }
}

/// The accessor class for the leaf of a column, or `None` if no column has such a type.
fn leaf_kind(col_key: i64) -> Option<Kind> {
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

/// `REALM_UNREACHABLE()` at a line of `cluster.cpp`.
#[cold]
fn unreachable_at(line: i64) -> ! {
    const FILE: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/cluster.cpp\0");
    let mut no_values = [0; 2];
    // SAFETY: the texts are C strings, and the list is empty.
    unsafe { crate::terminate::terminate(c"Unreachable code".as_ptr().cast(), FILE.as_ptr(), line, &mut no_values) }
}

/// The name of the table, for a message.
fn text<'a>(name: StringData) -> Printable<'a> {
    // SAFETY: a name of a class or a column is in the file.
    unsafe { Printable::text(name) }
}

/// `ClusterNode::get_owning_table()`
#[export_name = "_ZNK5realm11ClusterNode16get_owning_tableEv"]
pub extern "C" fn cluster_node_get_owning_table(this: &ClusterNode) -> *mut u8 {
    this.table().as_ptr()
}

/// `void ClusterNode::get(ObjKey, State&) const`: finds an object. Throws if there is none.
#[export_name = "_ZNK5realm11ClusterNode3getENS_6ObjKeyERNS0_5StateE"]
pub extern "C-unwind" fn cluster_node_get(this: &ClusterNode, key: i64, state: &mut State) {
    if key == NULL_KEY || !Node::of(this).try_get(key as u64, state) {
        let args = [Printable::int(key), text(get_name(this.table()))];
        throw_format(Class::KeyNotFound, code::KeyNotFound, c"No object with key '%1' in '%2'", &args);
    }
}

/// `Obj ClusterTree::get(ObjKey) const`. Throws if there is no such object.
#[export_name = "_ZNK5realm11ClusterTree3getENS_6ObjKeyE"]
pub extern "C-unwind" fn cluster_tree_get(tree: &ClusterTree, key: i64) -> Obj {
    let mut state = State::new();
    cluster_node_get(tree.root_node(), key, &mut state); // Throws
    // SAFETY: this is the place of the object.
    unsafe { Obj::new(tree.table_ref(), state.mem(), key, state.index) } // Throws
}

/// `ClusterNode::IteratorState`: a position in the cluster that an iterator is at.
#[repr(C)]
pub struct IteratorState {
    /// The accessor in the same iterator. It may be detached.
    leaf: *const Cluster,
    pub(crate) key_offset: Cell<i64>,
    pub(crate) index: Cell<usize>,
}
const _: () = {
    assert!(size_of::<IteratorState>() == L::ClusterNodeIteratorState_SIZE);
    assert!(offset_of!(IteratorState, key_offset) == L::ClusterNodeIteratorState_m_key_offset);
    assert!(offset_of!(IteratorState, index) == L::ClusterNodeIteratorState_m_current_index);
};

impl IteratorState {
    /// # Safety
    /// `leaf` must be a constructed cluster that outlives this.
    pub(crate) unsafe fn new(leaf: *const Cluster) -> Self {
        IteratorState { leaf, key_offset: Cell::new(0), index: Cell::new(0) }
    }

    /// `m_current_leaf`
    pub(crate) fn leaf(&self) -> &Cluster {
        // SAFETY: the cluster outlives this.
        unsafe { &*self.leaf }
    }

    /// `clear()`
    pub(crate) fn clear(&self) {
        self.leaf().array.detach();
        self.key_offset.set(0);
        self.index.set(usize::MAX);
    }

    /// `init(state, key)`
    ///
    /// # Safety
    /// `state` must be the place of the object with this key, in the tree of the cluster.
    pub(crate) unsafe fn init(&self, state: &State, key: i64) {
        let leaf = self.leaf();
        // SAFETY: same contract.
        unsafe { leaf.init(state.mem()) };
        self.index.set(state.index);
        self.key_offset.set(key.wrapping_sub(leaf.key_value(state.index) as i64));
        leaf.set_offset(self.key_offset.get() as u64);
    }
}

/// `void ClusterNode::IteratorState::clear()`
#[export_name = "_ZN5realm11ClusterNode13IteratorState5clearEv"]
pub extern "C" fn iterator_state_clear(this: &IteratorState) {
    this.clear()
}

/// `void ClusterNode::IteratorState::init(State&, ObjKey)`
///
/// # Safety
/// As for [`IteratorState::init`].
#[export_name = "_ZN5realm11ClusterNode13IteratorState4initERNS0_5StateENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn iterator_state_init(this: &IteratorState, state: &State, key: i64) {
    // SAFETY: same contract.
    unsafe { this.init(state, key) }
}

/// `static MemRef Cluster::create_empty_cluster(Allocator&)`: a cluster without columns.
///
/// # Safety
/// `alloc` must be a valid allocator.
#[export_name = "_ZN5realm7Cluster20create_empty_clusterERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn create_empty_cluster(alloc: *const u8) -> MemRef {
    // SAFETY: same contract.
    let array = unsafe { LocalArray::new(alloc) };
    array.create(L::NodeHeader_type_HasRefs, false, 0, 0); // Throws
    array.push(1); // Throws. A tagged zero.
    array.mem()
}

// ---------------------------------------------------------------------------
// Cluster: creation, and what it has
// ---------------------------------------------------------------------------

impl Cluster {
    /// # Safety
    /// `this` must be a cluster that keeps the promises of [`ClusterNode`] during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    /// `Cluster(offset, tree.get_alloc(), tree)`, which is not attached.
    ///
    /// # Safety
    /// As for [`ClusterNode::construct`].
    pub(crate) unsafe fn construct(this: *mut Self, offset: u64, tree: &ClusterTree) {
        // SAFETY: same contract.
        unsafe { ClusterNode::construct(this.cast(), rtti::cluster_vtable(), offset, tree) }
    }

    /// `init(mem)`: attaches the cluster to a node.
    ///
    /// # Safety
    /// `mem` must be a leaf of the tree of this cluster.
    pub(crate) unsafe fn init(&self, mem: MemRef) {
        // SAFETY: same contract. A slot 0 without a tag has the ref of the keys.
        unsafe {
            self.array.init_from_mem(mem);
            match self.array.get_tagged(0) {
                Some(_) => self.keys.detach(),
                None => self.keys.init_from_ref(self.array.get_ref(0)),
            }
        }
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
        self.keys().map_or_else(|| self.compact_len(), UnsignedCell::len)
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
            self.keys.create(len, 255); // Throws
            self.keys.update_parent(); // Throws
            for ndx in 0..len {
                self.keys.set(ndx, ndx as u64); // Throws
            }
        }
    }

    /// `get_col_key(ndx_in_parent)`: the column of the leaf in a slot.
    pub(crate) fn column_key(&self, slot: usize) -> i64 {
        self.table().leaf_ndx2colkey((slot as u32).wrapping_sub(1) as usize)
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

    /// Runs `f` with an accessor of the leaf of a column. `kind` is its class.
    ///
    /// # Safety
    /// The table must have the column. `kind` must be that of [`leaf_kind`] or [`Self::stored_kind`].
    unsafe fn with_leaf_as<R>(&self, kind: Kind, col_key: i64, f: impl FnOnce(Leaf<'_>) -> R) -> R {
        let col_ndx = col_index(col_key);
        let mut buffer = LeafBuf::new();
        // SAFETY: same contract. The cluster outlives the accessor, which stays in place.
        let leaf = unsafe {
            let leaf = buffer.construct(kind, self.array.allocator());
            leaf.set_parent(self.array.as_array_parent(), col_ndx + FIRST_COLUMN);
            leaf.set_spec(self.tree(), col_ndx);
            leaf.init_from_parent();
            leaf
        };
        f(leaf)
    }

    /// Runs `f` with an accessor of the leaf of a column.
    pub(crate) fn with_leaf<R>(&self, col_key: i64, f: impl FnOnce(Leaf<'_>) -> R) -> R {
        assert!(self.table().leaf_ndx2colkey(col_index(col_key)) == col_key);
        let kind = leaf_kind(col_key).expect("the column has a valid type");
        // SAFETY: the table has the column.
        unsafe { self.with_leaf_as(kind, col_key, f) }
    }

    /// `init_leaf(ColKey, ArrayPayload*)`: attaches `leaf` to the leaf of a column. Throws if the table
    /// does not have the column.
    ///
    /// # Safety
    /// `leaf` must be a constructed `ArrayPayload` of the class for the column. It is not used after
    /// the cluster changes in another way.
    pub(crate) unsafe fn init_leaf(&self, col_key: i64, leaf: *mut u8) {
        const INIT_FROM_REF: usize = 0x10;
        const SET_PARENT: usize = 0x18;
        const NEED_SPEC: usize = 0x28;
        if let Some(table) = self.tree().owner() {
            table.check_column(col_key); // Throws
        }
        let col_ndx = col_index(col_key);
        let slot = col_ndx + FIRST_COLUMN;
        let r#ref = self.array.get_ref(slot);
        // SAFETY: same contract. The slots have these signatures.
        unsafe {
            if vtable_fn::<unsafe extern "C" fn(*const u8) -> bool>(leaf, NEED_SPEC)(leaf) {
                self.tree().set_spec(leaf, col_ndx);
            }
            vtable_fn::<unsafe extern "C" fn(*mut u8, usize)>(leaf, INIT_FROM_REF)(leaf, r#ref);
            let set_parent = vtable_fn::<unsafe extern "C" fn(*mut u8, *mut u8, usize)>(leaf, SET_PARENT);
            set_parent(leaf, self.array.as_array_parent(), slot);
        }
    }

    /// The group of the table.
    fn group(&self) -> &crate::group::Group {
        self.table().parent_group().expect("the table is in a group")
    }
}

/// `void Cluster::create()`: attaches the cluster to a new node with a leaf for each column.
#[export_name = "_ZN5realm7Cluster6createEv"]
pub extern "C-unwind" fn cluster_create(this: &Cluster) {
    let array = &this.array;
    array.create(L::NodeHeader_type_HasRefs, false, FIRST_COLUMN, 0); // Throws
    array.set_tagged(0, 0); // Throws
    for col_key in this.table().all_columns() {
        let slot = col_index(col_key) + FIRST_COLUMN;
        while array.len() <= slot {
            array.push(0); // Throws
        }
        let kind = this.stored_kind(col_key).unwrap_or_else(|| unreachable_at(193));
        let mut buffer = LeafBuf::new();
        // SAFETY: the allocator and the array outlive the accessor, which stays in place.
        let leaf = unsafe {
            let leaf = buffer.construct(kind, array.allocator());
            leaf.create(); // Throws
            leaf.set_parent(array.as_array_parent(), slot);
            leaf
        };
        leaf.update_parent(); // Throws
    }
    array.ensure_size(array.len() * 8); // Throws
    array.clear_missing_parent_update();
}

/// `void Cluster::init(MemRef)`
///
/// # Safety
/// As for [`Cluster::init`].
#[export_name = "_ZN5realm7Cluster4initENS_6MemRefE"]
pub unsafe extern "C" fn cluster_init(this: &Cluster, mem: MemRef) {
    // SAFETY: same contract.
    unsafe { this.init(mem) }
}

/// `void Cluster::update_from_parent() noexcept`
///
/// # Safety
/// The parent must hold the ref of a leaf of the tree.
#[export_name = "_ZN5realm7Cluster18update_from_parentEv"]
pub unsafe extern "C" fn cluster_update_from_parent(this: &Cluster) {
    // SAFETY: same contract. A slot 0 without a tag has the ref of the keys.
    unsafe {
        this.array.as_ptr().init_from_parent();
        if this.array.get_tagged(0).is_none() {
            this.keys.init_from_ref(this.array.get_ref(0));
        }
    }
}

/// `MemRef Cluster::ensure_writeable(RowKey)`
#[export_name = "_ZN5realm7Cluster16ensure_writeableENS_11ClusterNode6RowKeyE"]
pub extern "C-unwind" fn cluster_ensure_writeable(this: &Cluster, _key: u64) -> MemRef {
    this.array.copy_on_write(8 * this.array.len()); // Throws
    this.array.mem()
}

/// `void Cluster::update_ref_in_parent(RowKey, ref_type)`, which only an inner node has.
#[export_name = "_ZN5realm7Cluster20update_ref_in_parentENS_11ClusterNode6RowKeyEm"]
pub extern "C" fn cluster_update_ref_in_parent(_this: &Cluster, _key: u64, _ref: usize) {
    unreachable_at(239)
}

/// `static size_t Cluster::node_size_from_header(Allocator&, const char*)`: the number of objects.
///
/// # Safety
/// `header` must be a cluster in this allocator.
#[export_name = "_ZN5realm7Cluster21node_size_from_headerERNS_9AllocatorEPKc"]
pub unsafe extern "C" fn cluster_node_size_from_header(alloc: *const u8, header: *const u8) -> usize {
    // SAFETY: same contract. A slot 0 without a tag has the ref of the keys.
    unsafe {
        let first = get_from_header(header, 0);
        if first & 1 != 0 {
            (first >> 1) as usize
        } else {
            get_size_from_header(translate(alloc, first as usize))
        }
    }
}

#[export_name = "_ZNK5realm7Cluster7is_leafEv"]
pub extern "C" fn cluster_is_leaf(_this: &Cluster) -> bool {
    true
}
#[export_name = "_ZNK5realm7Cluster18get_sub_tree_depthEv"]
pub extern "C" fn cluster_get_sub_tree_depth(_this: &Cluster) -> i32 {
    0
}
#[export_name = "_ZNK5realm7Cluster9node_sizeEv"]
pub extern "C" fn cluster_node_size(this: &Cluster) -> usize {
    this.len()
}
#[export_name = "_ZNK5realm7Cluster13get_tree_sizeEv"]
pub extern "C" fn cluster_get_tree_size(this: &Cluster) -> usize {
    this.len()
}
#[export_name = "_ZNK5realm7Cluster18get_last_key_valueEv"]
pub extern "C" fn cluster_get_last_key_value(this: &Cluster) -> i64 {
    this.len().checked_sub(1).map_or(-1, |ndx| this.key_value(ndx) as i64)
}
#[export_name = "_ZNK5realm7Cluster10nb_columnsEv"]
pub extern "C" fn cluster_nb_columns(this: &Cluster) -> usize {
    this.array.len() - FIRST_COLUMN
}
#[export_name = "_ZNK5realm7Cluster11get_col_keyEm"]
pub extern "C" fn cluster_get_col_key(this: &Cluster, ndx_in_parent: usize) -> i64 {
    this.column_key(ndx_in_parent)
}
#[export_name = "_ZN5realm7Cluster19ensure_general_formEv"]
pub extern "C-unwind" fn cluster_ensure_general_form(this: &Cluster) {
    this.ensure_general_form() // Throws
}
/// `void Cluster::verify() const`, which does nothing in a release build.
#[export_name = "_ZNK5realm7Cluster6verifyEv"]
pub extern "C" fn cluster_verify(_this: &Cluster) {}

// ---------------------------------------------------------------------------
// Cluster: columns
// ---------------------------------------------------------------------------

/// `void Cluster::insert_column(ColKey)`: adds a leaf with a default value for each object.
#[export_name = "_ZN5realm7Cluster13insert_columnENS_6ColKeyE"]
pub extern "C-unwind" fn cluster_insert_column(this: &Cluster, col_key: i64) {
    let array = &this.array;
    let slot = col_index(col_key) + FIRST_COLUMN;
    let kind = leaf_kind(col_key).unwrap_or_else(|| unreachable_at(649));
    let mut buffer = LeafBuf::new();
    // SAFETY: the allocator outlives the accessor, which stays in place.
    let leaf = unsafe { buffer.construct(kind, array.allocator()) };
    if kind == Kind::Ref {
        leaf.array().create(L::NodeHeader_type_HasRefs, false, this.len(), 0); // Throws
    } else {
        leaf.create(); // Throws
        for _ in 0..this.len() {
            leaf.add_default(col_attrs(col_key) & ATTR_NULLABLE != 0); // Throws
        }
        while array.len() < slot {
            array.push(0); // Throws
        }
    }
    if slot == array.len() {
        array.push(leaf.get_ref() as i64); // Throws
    } else {
        array.set(slot, leaf.get_ref() as i64); // Throws
    }
}

/// `void Cluster::remove_column(ColKey)`
#[export_name = "_ZN5realm7Cluster13remove_columnENS_6ColKeyE"]
pub extern "C-unwind" fn cluster_remove_column(this: &Cluster, col_key: i64) {
    let array = &this.array;
    let slot = col_index(col_key) + FIRST_COLUMN;
    let r#ref = array.get_ref(slot);
    if r#ref != 0 {
        // SAFETY: the leaf is not used after this. Its ref is replaced below.
        unsafe { destroy_deep_ref(r#ref, array.allocator()) };
    }
    if slot == array.len() - 1 {
        array.remove(slot); // Throws
    } else {
        array.set(slot, 0); // Throws
    }
}

/// `void Cluster::add_leaf(ColKey, ref_type)`
///
/// # Safety
/// `ref` must be that of a leaf for the column, which nothing else owns.
#[export_name = "_ZN5realm7Cluster8add_leafENS_6ColKeyEm"]
pub unsafe extern "C-unwind" fn cluster_add_leaf(this: &Cluster, col_key: i64, r#ref: usize) {
    this.array.insert(col_index(col_key) + FIRST_COLUMN, r#ref as i64); // Throws
}

/// `void Cluster::init_leaf(ColKey, ArrayPayload*) const`
///
/// # Safety
/// As for [`Cluster::init_leaf`].
#[export_name = "_ZNK5realm7Cluster9init_leafENS_6ColKeyEPNS_12ArrayPayloadE"]
pub unsafe extern "C-unwind" fn cluster_init_leaf(this: &Cluster, col_key: i64, leaf: *mut u8) {
    // SAFETY: same contract.
    unsafe { this.init_leaf(col_key, leaf) } // Throws
}

/// `void Cluster::upgrade_string_to_enum(ColKey, ArrayString& keys)`: replaces the strings of a column
/// by their indexes in `keys`.
///
/// # Safety
/// The table must have the column, with strings that are all in `keys`, a sorted `ArrayString`.
#[export_name = "_ZN5realm7Cluster22upgrade_string_to_enumENS_6ColKeyERNS_11ArrayStringE"]
pub unsafe extern "C-unwind" fn cluster_upgrade_string_to_enum(this: &Cluster, col_key: i64, keys: *mut u8) {
    let alloc = this.array.allocator();
    let slot = col_index(col_key) + FIRST_COLUMN;
    let r#ref = this.array.get_ref(slot);
    let mut buffer = LeafBuf::new();
    // SAFETY: same contract. The accessor stays in place. The old leaf is not used after the last call.
    unsafe {
        let indexes = LocalArray::new(alloc);
        indexes.create(L::NodeHeader_type_Normal, false, 0, 0); // Throws
        let values = buffer.construct(Kind::String, alloc);
        values.init_from_ref(r#ref);
        for ndx in 0..values.len() {
            let value = array_string::get(values.as_ptr(), ndx);
            indexes.push(array_string::lower_bound(keys, value) as i64); // Throws
        }
        this.array.set(slot, indexes.node_ref() as i64); // Throws
        destroy_deep_ref(r#ref, alloc);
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
        self.with_leaf(col_key, |leaf| {
            leaf.array().insert(ndx, target_key.wrapping_add(1)); // Throws
            if target_key != NULL_KEY {
                let backlink_col = get_opposite_column(self.table(), col_key);
                let target_table = opposite_table(self.table(), col_key); // Throws
                target_table.clusters.get(target_key).add_backlink(backlink_col, origin_key); // Throws
            }
        })
    }

    /// `do_insert_mixed(ndx, col, value, origin_key)`
    fn insert_mixed(&self, ndx: usize, col_key: i64, value: &Mixed, origin_key: i64) {
        self.with_leaf(col_key, |leaf| {
            assert!(ndx <= leaf.len());
            // SAFETY: the leaf is of this class. The data of a value for a field is readable.
            unsafe { array_mixed::insert(leaf.as_ptr(), ndx, *value) }; // Throws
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
        })
    }

    /// `do_insert_link(ndx, col, value, origin_key)`
    fn insert_link(&self, ndx: usize, col_key: i64, value: &Mixed, origin_key: i64) {
        let link = if value.is_null() { ObjLink::NULL } else { value.link() };
        self.with_leaf(col_key, |leaf| {
            // SAFETY: a link has no data.
            unsafe { LinkE::insert(leaf, ndx, link) }; // Throws
            if link.truthy() {
                let target_table = self.group().attached_table(link.table); // Throws
                self.add_backlink(col_key, link, target_table, origin_key); // Throws
            }
        })
    }

    /// `insert_row(ndx, key, values)`: adds an object. The columns without a value get the default one.
    fn insert_row(&self, ndx: usize, key_value: u64, values: &StdVec<FieldValue>) {
        self.array.copy_on_write(self.array.len() * 8); // Throws
        match self.keys() {
            Some(keys) => keys.insert(ndx, key_value), // Throws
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
                    // SAFETY: a value with a pointer has one if the class needs that. Its data is
                    // readable. The bits of any other value are valid for each class.
                    self.with_leaf(col_key, |leaf| unsafe { leaf.insert_value(ndx, &value, is_nullable) })
                    // Throws
                }
                None => {}
            }
        }
    }

    /// `move(ndx, new_leaf, offset)`: moves the objects from `ndx` on to the end of `new_leaf`, and
    /// subtracts `offset` from their keys. Both must have an array of keys.
    fn move_to(&self, ndx: usize, new_leaf: &Cluster, offset: i64) {
        for col_key in self.table().all_columns() {
            let Some(kind) = self.stored_kind(col_key) else { continue };
            // SAFETY: the clusters are of the same table, which has the column. The class is the one
            // for the leaf.
            unsafe {
                self.with_leaf_as(kind, col_key, |from| {
                    new_leaf.with_leaf_as(kind, col_key, |to| from.move_to(to, ndx)) // Throws
                })
            }
        }
        let (Some(keys), Some(new_keys)) = (self.keys(), new_leaf.keys()) else {
            panic!("a cluster in the compact form can't be divided");
        };
        for ndx in ndx..keys.len() {
            new_keys.push(keys.get(ndx).wrapping_sub(offset as u64)); // Throws
        }
        keys.truncate(ndx); // Throws
    }

    /// `throw KeyAlreadyUsed(...)`
    #[cold]
    fn throw_key_already_used(&self, key_value: u64) -> ! {
        let args = [Printable::uint(key_value), text(get_name(self.table()))];
        throw_format(Class::KeyAlreadyUsed, code::KeyAlreadyUsed, c"When inserting key '%1' in '%2'", &args)
    }
}

/// `void Cluster::insert_row(size_t ndx, RowKey, const FieldValues&)`
#[export_name = "_ZN5realm7Cluster10insert_rowEmNS_11ClusterNode6RowKeyERKNS_11FieldValuesE"]
pub extern "C-unwind" fn cluster_insert_row(
    this: &Cluster,
    ndx: usize,
    key_value: u64,
    values: &StdVec<FieldValue>,
) {
    this.insert_row(ndx, key_value, values) // Throws
}

/// `void Cluster::move(size_t ndx, ClusterNode* new_node, int64_t offset)`
#[export_name = "_ZN5realm7Cluster4moveEmPNS_11ClusterNodeEl"]
pub extern "C-unwind" fn cluster_move(this: &Cluster, ndx: usize, new_leaf: &Cluster, offset: i64) {
    this.move_to(ndx, new_leaf, offset) // Throws
}

/// `ref_type Cluster::insert(RowKey, const FieldValues&, State&)`: adds an object. If the cluster is
/// full, this divides it and returns the ref of the new one.
#[export_name = "_ZN5realm7Cluster6insertENS_11ClusterNode6RowKeyERKNS_11FieldValuesERNS1_5StateE"]
pub extern "C-unwind" fn cluster_insert(
    this: &Cluster,
    key_value: u64,
    values: &StdVec<FieldValue>,
    state: &mut State,
) -> usize {
    let len = this.len();
    let ndx = this.lower_bound_key(key_value);
    let next_key_value = (ndx < len).then(|| this.key_value(ndx));
    if next_key_value == Some(key_value) {
        this.throw_key_already_used(key_value);
    }
    if len < MAX_OBJECTS {
        if key_value > len as u64 {
            this.ensure_general_form(); // Throws
        }
        this.insert_row(ndx, key_value, values); // Throws
        state.set_mem(this.array.mem());
        state.index = ndx;
        return 0;
    }
    let mut buffer = NodeBuf::new();
    let new_leaf = buffer.cluster(this.tree(), 0);
    cluster_create(new_leaf); // Throws
    match next_key_value {
        None => {
            new_leaf.insert_row(0, 0, values); // Throws
            state.split_key = key_value as i64;
            state.set_mem(new_leaf.array.mem());
            state.index = 0;
        }
        Some(split_key) => {
            new_leaf.ensure_general_form(); // Throws
            this.move_to(ndx, new_leaf, split_key as i64); // Throws
            this.insert_row(ndx, key_value, values); // Throws
            state.set_mem(this.array.mem());
            state.split_key = split_key as i64;
            state.index = ndx;
        }
    }
    new_leaf.array.node_ref()
}

/// `bool Cluster::try_get(RowKey, State&) const noexcept`
#[export_name = "_ZNK5realm7Cluster7try_getENS_11ClusterNode6RowKeyERNS1_5StateE"]
pub extern "C" fn cluster_try_get(this: &Cluster, key_value: u64, state: &mut State) -> bool {
    state.set_mem(this.array.mem());
    let ndx = this.lower_bound_key(key_value);
    let found = ndx < this.len() && this.key_value(ndx) == key_value;
    if found || this.keys().is_some() {
        state.index = ndx;
    }
    found
}

/// `ObjKey Cluster::get(size_t, State&) const`
#[export_name = "_ZNK5realm7Cluster3getEmRNS_11ClusterNode5StateE"]
pub extern "C" fn cluster_get(this: &Cluster, ndx: usize, state: &mut State) -> i64 {
    state.index = ndx;
    state.set_mem(this.array.mem());
    this.key(ndx)
}

/// `size_t Cluster::get_ndx(RowKey, size_t ndx) const noexcept`: the index in the tree of an object.
/// `ndx` is that of the first object here.
#[export_name = "_ZNK5realm7Cluster7get_ndxENS_11ClusterNode6RowKeyEm"]
pub extern "C" fn cluster_get_ndx(this: &Cluster, key_value: u64, ndx: usize) -> usize {
    this.find(key_value).map_or(usize::MAX, |found| found.wrapping_add(ndx))
}
