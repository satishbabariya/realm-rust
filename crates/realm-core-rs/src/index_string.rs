//! Port of `upstream/src/realm/index_string.cpp`: the search index over string,
//! integer, bool, timestamp, ObjectId, UUID and Mixed columns.
//!
//! A `StringIndex` is a tree of `IndexArray` nodes. Every node's slot 0 holds
//! the ref of an array of 4-byte keys (created 32 bits wide); slot `i + 1`
//! belongs to key `i`. In a leaf a slot is a tagged object key (`key << 1 | 1`),
//! the ref of an `IntegerColumn` of object keys (a list: the node's context
//! flag is clear), or the ref of a sub-index for the next 4 bytes of the value
//! (context flag set). Inner B+-tree nodes hold the last key of each child.
//!
//! The file bytes come from the order and kind of the `Array` / `BPlusTree`
//! mutations, so the port follows the C++ statement by statement and calls the
//! same out-of-line functions (`Array::insert`, `Array::set`,
//! `Array::lower_bound_int`, `BPlusTreeBase::bptree_insert` ...). Inline C++
//! (`Array::create`, `Array::erase`, `ensure_minimum_width`, `get_direct`,
//! `lower_bound<32>`, the `IntegerColumn` methods) is written out, as the
//! oracle inlines it.
//!
//! Heap use follows the oracle too: each `StringIndex` accessor allocates its
//! `IndexArray` with `new` (112 bytes), result vectors grow by libstdc++'s
//! `_M_realloc_insert` / `reserve` rules, `std::set<int64_t>` nodes are 40
//! bytes, and strings come from `case_map` and the tokenizer exactly as the C++
//! gets them, because recycled heap bytes can reach a compacted file.
//!
//! This object was the first in `librealm.a` to emit several weak symbols that
//! the port needs (`vtable for IndexArray`, `typeinfo for SearchIndex`, the
//! `IndexArray` destructors), so they are defined here; the other emitters'
//! copies are identical.
//!
//! Deviations (unobservable):
//! - `IntegerColumn` locals are built as `BPlusTree<int64_t>` (the vtable this
//!   object would emit for `IntegerColumn` differs only in its typeinfo and
//!   destructor names, and nothing inspects the dynamic type of a local).
//! - `std::sort` of `StringData` / `ObjKey` vectors is Rust's in-place unstable
//!   sort: elements that compare equal are byte-identical strings or equal keys,
//!   and neither sort allocates.
//! - `verify()` is empty, as in the release build.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod column;
mod find;
pub(crate) mod handle;
pub(crate) mod fulltext;
mod modify;
mod rtti;

use core::marker::PhantomData;
use core::mem::{offset_of, ManuallyDrop};

use crate::abi::array::{construct_array_at, header_at, translate, ArrayPtr, HEADER_SIZE};
use crate::abi::layout as L;
use crate::array::{ensure_minimum_width, set_type as array_set_type};
use crate::cxx::operator_new;
use crate::format::{Elements, Header};
use crate::int_tree::BTree;
use crate::types::{Mixed, StringData};

pub use column::ClusterColumn;

const REALM_MAX_BPNODE_SIZE: usize = 1000;
/// `StringIndex::s_max_offset`
const S_MAX_OFFSET: usize = 200;
/// `StringIndex::s_index_key_length`
const S_INDEX_KEY_LENGTH: usize = 4;
/// A key takes 31 bits and a sign bit, so an array with room for this value has 32-bit elements.
const MAX_KEY: i64 = 0x7FFF_FFFF;

const TYPE_NORMAL: i32 = L::NodeHeader_type_Normal;
const TYPE_INNER_BPTREE_NODE: i32 = L::NodeHeader_type_InnerBptreeNode;
const TYPE_HAS_REFS: i32 = L::NodeHeader_type_HasRefs;

/// `null_key.value`
const NULL_KEY: i64 = -1;

// ---------------------------------------------------------------------------
// ABI types
// ---------------------------------------------------------------------------

/// `realm::StringIndex`: a `SearchIndex`, then a `std::unique_ptr<IndexArray>` that owns
/// the root array of its base.
///
/// Having a reference to one says that it is attached: its array has a node of the index in
/// the file of its column's table, which stays there while the reference is used.
#[repr(C)]
pub struct StringIndex {
    vptr: *const u8,
    column: ClusterColumn,
    root_array: ArrayPtr,
    array: ArrayPtr,
}
const _: () = {
    assert!(size_of::<StringIndex>() == L::StringIndex_SIZE);
    assert!(offset_of!(StringIndex, column) == L::StringIndex_m_target_column);
    assert!(offset_of!(StringIndex, root_array) == L::StringIndex_m_root_array);
    assert!(offset_of!(StringIndex, array) == L::StringIndex_m_array);
    assert!(L::IndexArray_SIZE == L::Array_SIZE && size_of::<ArrayPtr>() == 8);
};

/// `realm::InternalFindResult`
#[repr(C)]
#[derive(Default)]
pub struct InternalFindResult {
    /// The one key that was found, or the ref of a list of keys.
    payload: i64,
    /// Where the result is in that list.
    start_ndx: usize,
    end_ndx: usize,
}
const _: () = {
    assert!(size_of::<InternalFindResult>() == L::InternalFindResult_SIZE);
    assert!(offset_of!(InternalFindResult, payload) == L::InternalFindResult_payload);
    assert!(offset_of!(InternalFindResult, start_ndx) == L::InternalFindResult_start_ndx);
    assert!(offset_of!(InternalFindResult, end_ndx) == L::InternalFindResult_end_ndx);
};

/// `IntegerColumnIterator`: `{const IntegerColumn* m_tree; size_t m_pos;}`,
/// passed and returned in two registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ColIter {
    tree: *const u8,
    pos: usize,
}

/// `StringIndex::NodeChange::ChangeType`
#[repr(i32)]
#[derive(Clone, Copy, PartialEq)]
pub enum ChangeType {
    None,
    InsertBefore,
    InsertAfter,
    Split,
}

/// `StringIndex::NodeChange` (24 bytes, returned through a hidden pointer).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NodeChange {
    ref1: usize,
    ref2: usize,
    ty: ChangeType,
}

impl NodeChange {
    const NONE: Self = NodeChange { ref1: 0, ref2: 0, ty: ChangeType::None };

    fn new(ty: ChangeType, ref1: usize, ref2: usize) -> Self {
        NodeChange { ref1, ref2, ty }
    }
}

// ---------------------------------------------------------------------------
// Values and their index data
// ---------------------------------------------------------------------------

/// A `Mixed` whose string or binary, if it is one, is readable during `'a`.
#[derive(Clone, Copy)]
#[repr(transparent)]
struct Value<'a>(Mixed, PhantomData<&'a [u8]>);

impl<'a> Value<'a> {
    /// # Safety
    /// The string or binary must be readable, and not change, during `'a`.
    unsafe fn new(value: Mixed) -> Self {
        Value(value, PhantomData)
    }

    fn from_string(string: Option<&'a [u8]>) -> Self {
        let value = match string {
            Some(s) => {
                let w = [s.as_ptr() as u64, s.len() as u64];
                Mixed { m_type: (L::DataType_String + 1) as u32, _pad: 0, w }
            }
            None => Mixed::NULL,
        };
        Value(value, PhantomData)
    }

    fn is_string(&self) -> bool {
        self.0.is_type(L::DataType_String)
    }

    /// The string, or `None` if this is null or has another type.
    fn string(&self) -> Option<&'a [u8]> {
        if !self.is_string() {
            return None;
        }
        // SAFETY: the string is readable during `'a`.
        unsafe { self.0.get_string().as_bytes() }
    }

    /// `Mixed::compare`
    fn compare(&self, other: &Value) -> i32 {
        // SAFETY: both values are readable.
        unsafe { crate::mixed::compare(&self.0, &other.0) }
    }

    /// `Mixed::get_index_data(buffer)`: the bytes that the index is over. They are those of
    /// the string, or are put in `buffer`.
    fn index_data<'b>(&self, buffer: &'b mut [u8; 16]) -> Option<&'b [u8]>
    where
        'a: 'b,
    {
        // SAFETY: the value is readable. The result is in it or in the buffer.
        unsafe { crate::mixed::get_index_data(&self.0, buffer).as_bytes() }
    }
}

impl PartialEq for Value<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.compare(other) == 0
    }
}

fn string_data(string: Option<&[u8]>) -> StringData {
    string.map_or(StringData::NULL, |s| StringData { data: s.as_ptr(), size: s.len() })
}

/// `StringIndex::create_key(StringData, size_t offset)`: up to 4 bytes from `offset`, the
/// first one most significant. Values are keyed as if an 'X' followed them. Null gives 0.
fn create_key(index_data: Option<&[u8]>, offset: usize) -> i32 {
    let Some(rest) = index_data.and_then(|data| data.get(offset..)) else { return 0 };
    let key = rest.first_chunk().copied().unwrap_or_else(|| {
        let mut key = [0; S_INDEX_KEY_LENGTH];
        key[..rest.len()].copy_from_slice(rest);
        key[rest.len()] = b'X';
        key
    });
    i32::from_be_bytes(key)
}

/// `reconstruct_string(offset, key, new_string)`: the prefix of `new_string`
/// the index has matched so far, through the last key.
fn reconstruct_string(offset: usize, key: i32, new_string: Option<&[u8]>) -> Option<&[u8]> {
    if key == 0 {
        return None;
    }
    // The last 'X' marks the end of the string.
    let rest_len = key.to_be_bytes().iter().rposition(|&c| c == b'X').unwrap_or(S_INDEX_KEY_LENGTH);
    new_string.map(|s| &s[..offset + rest_len])
}

// ---------------------------------------------------------------------------
// Nodes and lists
// ---------------------------------------------------------------------------

/// A node of the index, or its array of keys, which is read without an accessor.
#[derive(Clone, Copy)]
struct Node<'a> {
    header: &'a Header,
    elements: Elements<'a>,
}

impl<'a> Node<'a> {
    /// # Safety
    /// `header` must be that of a node, which must not change during `'a`.
    unsafe fn at(header: *const u8) -> Self {
        // SAFETY: same contract. The elements follow the header.
        unsafe {
            let header = header_at(header);
            let (size, width) = (header.size(), header.width());
            let payload = (&raw const *header).cast::<u8>().add(HEADER_SIZE);
            let payload = core::slice::from_raw_parts(payload, header.payload_len(size, width));
            Node { header, elements: Elements::new(payload, width, size) }
        }
    }

    /// # Safety
    /// `ref` must be that of a node of `alloc`, which must not change during `'a`.
    unsafe fn from_ref(alloc: *const u8, r#ref: usize) -> Self {
        // SAFETY: same contract.
        unsafe { Self::at(translate(alloc, r#ref)) }
    }

    /// Where a key is in this node.
    ///
    /// # Safety
    /// This must be a node of an index in `alloc`, which must not change during `'a`.
    unsafe fn keys(&self, alloc: *const u8) -> Elements<'a> {
        // SAFETY: same contract. The first element is the ref of the keys.
        unsafe { Self::from_ref(alloc, self.elements.get(0) as usize).elements }
    }

    fn is_inner(&self) -> bool {
        self.header.is_inner_bptree_node()
    }
}

/// What the index has for a key.
enum Entry<'a> {
    /// The key of the one object.
    Object(i64),
    /// The ref of a sorted list of object keys.
    List(usize),
    /// An index for the next bytes of the values.
    Index(Node<'a>),
}

impl<'a> Entry<'a> {
    /// # Safety
    /// `slot` must be an element of a leaf of an index in `alloc`, which must not change
    /// during `'a`.
    unsafe fn new(alloc: *const u8, slot: i64) -> Self {
        // The lowest bit is set for an object key.
        if slot & 1 != 0 {
            return Entry::Object((slot as u64 >> 1) as i64);
        }
        let r#ref = slot as usize;
        // SAFETY: same contract. Without the bit it is a ref.
        let node = unsafe { Node::from_ref(alloc, r#ref) };
        if node.header.context_flag() {
            Entry::Index(node)
        } else {
            Entry::List(r#ref)
        }
    }
}

/// The slot for one object key.
fn object_slot(key: i64) -> i64 {
    (key << 1) | 1
}

/// A list of object keys: an `IntegerColumn` that is attached. It is not owned.
struct KeyList(ManuallyDrop<BTree>);

impl KeyList {
    /// # Safety
    /// `tree` must be an attached tree, which outlives this.
    unsafe fn new(tree: *const u8) -> Self {
        // SAFETY: same contract.
        KeyList(ManuallyDrop::new(unsafe { BTree::from_raw(tree.cast_mut()) }))
    }

    fn len(&self) -> usize {
        // SAFETY: the tree is attached.
        unsafe { self.0.size() }
    }

    fn get(&self, ndx: usize) -> i64 {
        assert!(ndx < self.len());
        // SAFETY: the tree is attached, and has this element.
        unsafe { self.0.get(ndx) }
    }

    fn iter(&self) -> impl Iterator<Item = i64> + '_ {
        (0..self.len()).map(|ndx| self.get(ndx))
    }

    fn get_ref(&self) -> usize {
        // SAFETY: the tree is attached.
        unsafe { self.0.get_ref() }
    }

    fn at(&self, pos: usize) -> ColIter {
        ColIter { tree: self.0.raw(), pos }
    }
}

/// `Array a(alloc);` on the Rust stack.
macro_rules! local_array {
    ($name:ident, $alloc:expr) => {
        let mut $name = crate::abi::array::stack_array($alloc);
        let $name = $name.ptr();
    };
}
pub(crate) use local_array;

/// `IntegerColumn name(alloc, ref);`, built in place. `$name` is the `BTree` handle, which
/// destroys it at the end of the scope.
macro_rules! int_col {
    ($name:ident, $alloc:expr, $ref:expr) => {
        let mut buf = core::mem::MaybeUninit::uninit();
        let $name = crate::int_tree::BTree::construct(&mut buf, $alloc);
        $name.init_from_ref($ref);
    };
}
pub(crate) use int_col;

/// `get_child(parent, child_ref_ndx, child)`
///
/// # Safety
/// `parent` must be an attached array that outlives `child`, with a ref at `child_ref_ndx`.
/// `child` must be constructed.
unsafe fn get_child(parent: ArrayPtr, child_ref_ndx: usize, child: ArrayPtr) {
    // SAFETY: same contract.
    unsafe {
        child.init_from_ref(parent.get_as_ref(child_ref_ndx));
        child.set_parent(parent.as_array_parent(), child_ref_ndx);
    }
}

/// `Array::back()`
///
/// # Safety
/// `array` must be attached, and not empty.
unsafe fn array_back(array: ArrayPtr) -> i64 {
    // SAFETY: same contract.
    unsafe { array.get(array.size() - 1) }
}

// ---------------------------------------------------------------------------
// StringIndex accessors
// ---------------------------------------------------------------------------

impl StringIndex {
    fn alloc(&self) -> *const u8 {
        // SAFETY: the array is attached.
        unsafe { self.array.alloc_ptr() }
    }

    /// `SearchIndex::get_ref()`
    fn get_ref(&self) -> usize {
        // SAFETY: the array is attached.
        unsafe { self.root_array.r#ref() }
    }

    fn is_inner(&self) -> bool {
        // SAFETY: the array is attached.
        unsafe { self.array.is_inner_bptree_node() }
    }

    /// The node, for a read. It must not change while that is used.
    fn node(&self) -> Node<'_> {
        // SAFETY: the array is attached.
        unsafe { Node::at(self.array.header()) }
    }

    /// `is_empty()`: the first element is the ref of the keys.
    fn is_empty(&self) -> bool {
        // SAFETY: the array is attached.
        unsafe { self.array.size() == 1 }
    }

    /// `get_last_key()`
    fn last_key(&self) -> i32 {
        // SAFETY: the array is attached, and has an array of keys, which is not empty.
        unsafe {
            local_array!(keys, self.alloc());
            get_child(self.array, 0, keys);
            array_back(keys) as i32
        }
    }
}

/// `IndexArray(Allocator&)` placed at `p`.
///
/// # Safety
/// `p` must be writable for an array, and `alloc` an allocator that outlives it.
unsafe fn construct_index_array(p: *mut u8, alloc: *const u8) {
    let vtable = rtti::INDEX_ARRAY_VTABLE.as_ptr().cast::<u8>();
    // SAFETY: same contract. The vptrs are those of the class.
    unsafe {
        construct_array_at(p, vtable.wrapping_add(L::Array_VT_NODE), vtable.wrapping_add(L::Array_VT_PARENT), alloc);
    }
}

/// `delete array`, with the virtual destructor. A null pointer is ignored.
///
/// # Safety
/// `array` must be null, or from `operator new` and not used again.
unsafe fn delete_index_array(array: ArrayPtr) {
    if !array.0.is_null() {
        // SAFETY: same contract. The second virtual function is the deleting destructor.
        unsafe {
            let delete: unsafe extern "C" fn(*mut u8) = crate::abi::array::vtable_fn(array.0, 8);
            delete(array.0);
        }
    }
}

/// A `std::unique_ptr<IndexArray>`, which is not null.
struct OwnedArray(ArrayPtr);

impl OwnedArray {
    /// `std::make_unique<IndexArray>(alloc)`
    ///
    /// # Safety
    /// `alloc` must be an allocator that outlives this.
    unsafe fn new(alloc: *const u8) -> Self {
        // SAFETY: same contract.
        unsafe {
            let p = operator_new(L::IndexArray_SIZE); // Throws
            construct_index_array(p, alloc);
            OwnedArray(ArrayPtr(p))
        }
    }

    /// `StringIndex::create_node(alloc, is_leaf)`
    ///
    /// # Safety
    /// As for [`new`](Self::new).
    unsafe fn create_node(alloc: *const u8, is_leaf: bool) -> Self {
        // SAFETY: same contract. The arrays are attached when they are created.
        unsafe {
            let top = Self::new(alloc); // Throws
            top.0.create(if is_leaf { TYPE_HAS_REFS } else { TYPE_INNER_BPTREE_NODE }, false); // Throws
            // Mark that this is part of index (as opposed to columns under leaves)
            top.0.set_context_flag(true);

            local_array!(keys, alloc);
            keys.create(TYPE_NORMAL, false); // Throws
            ensure_minimum_width(keys.0, MAX_KEY); // Throws
            top.0.add(keys.r#ref() as i64); // first entry in refs points to offsets
            top
        }
    }

    fn release(self) -> ArrayPtr {
        ManuallyDrop::new(self).0
    }
}

impl Drop for OwnedArray {
    fn drop(&mut self) {
        // SAFETY: the array is owned.
        unsafe { delete_index_array(self.0) }
    }
}

/// A `StringIndex` that Rust owns. It has no pointers into itself, so it may move.
struct LocalIndex(StringIndex);

impl LocalIndex {
    /// `StringIndex(const ClusterColumn&, std::unique_ptr<IndexArray> root)`
    fn from_root(column: ClusterColumn, root: OwnedArray) -> Self {
        let array = root.release();
        LocalIndex(StringIndex { vptr: rtti::string_index_vptr(), column, root_array: array, array })
    }

    /// `StringIndex(const ClusterColumn&, Allocator&)`
    ///
    /// # Safety
    /// `alloc` must be an allocator that outlives this.
    unsafe fn new_leaf(column: &ClusterColumn, alloc: *const u8) -> Self {
        // SAFETY: same contract.
        Self::from_root(*column, unsafe { OwnedArray::create_node(alloc, true) }) // Throws
    }

    /// `StringIndex(inner_node_tag, Allocator&)`. It has no column, and reads no values.
    ///
    /// # Safety
    /// `alloc` must be an allocator that outlives this.
    unsafe fn new_inner(alloc: *const u8) -> Self {
        // SAFETY: same contract.
        Self::from_root(ClusterColumn::NONE, unsafe { OwnedArray::create_node(alloc, false) }) // Throws
    }

    /// `StringIndex(ref_type, ArrayParent*, size_t ndx_in_parent, const
    /// ClusterColumn&, Allocator&)`
    ///
    /// # Safety
    /// `ref` must be that of a node of an index in `alloc`, which outlives this. `parent` must
    /// be null, or an array that outlives this and has the ref at `ndx_in_parent`.
    unsafe fn attach(
        r#ref: usize,
        parent: Option<ArrayPtr>,
        ndx_in_parent: usize,
        column: &ClusterColumn,
        alloc: *const u8,
    ) -> Self {
        // SAFETY: same contract.
        unsafe {
            let root = OwnedArray::new(alloc); // Throws
            root.0.init_from_ref(r#ref);
            let parent = parent.map_or(core::ptr::null_mut(), |parent| parent.as_array_parent());
            root.0.set_parent(parent, ndx_in_parent);
            Self::from_root(*column, root)
        }
    }

    /// The index in element `ndx` of `parent`.
    ///
    /// # Safety
    /// `parent` must outlive this, and have the ref of a node at `ndx`.
    unsafe fn child(parent: &StringIndex, ndx: usize) -> Self {
        // SAFETY: same contract.
        unsafe {
            let r#ref = parent.array.get_as_ref(ndx);
            Self::attach(r#ref, Some(parent.array), ndx, &parent.column, parent.alloc()) // Throws
        }
    }
}

impl core::ops::Deref for LocalIndex {
    type Target = StringIndex;
    fn deref(&self) -> &StringIndex {
        &self.0
    }
}

impl Drop for LocalIndex {
    fn drop(&mut self) {
        // SAFETY: the array is owned.
        unsafe { delete_index_array(self.0.array) }
    }
}

// ---------------------------------------------------------------------------
// Exports. `this` must be an attached index in all of them.
// ---------------------------------------------------------------------------

/// `static std::unique_ptr<IndexArray> StringIndex::create_node(Allocator&, bool is_leaf)`
///
/// # Safety
/// `ret` must be writable, and `alloc` an allocator that outlives the array.
#[export_name = "_ZN5realm11StringIndex11create_nodeERNS_9AllocatorEb"]
pub unsafe extern "C-unwind" fn create_node(ret: *mut *mut u8, alloc: *const u8, is_leaf: i32) -> *mut *mut u8 {
    // SAFETY: same contract.
    unsafe { ret.write(OwnedArray::create_node(alloc, is_leaf as u8 != 0).release().0) }; // Throws
    ret
}

/// `StringIndex::key_type StringIndex::get_last_key() const`
///
/// # Safety
/// `this` must be attached and not empty.
#[export_name = "_ZNK5realm11StringIndex12get_last_keyEv"]
pub unsafe extern "C-unwind" fn get_last_key(this: *const StringIndex) -> i32 {
    // SAFETY: same contract.
    unsafe { (*this).last_key() }
}

/// `bool StringIndex::is_empty() const`
///
/// # Safety
/// `this` must be attached.
#[export_name = "_ZNK5realm11StringIndex8is_emptyEv"]
pub unsafe extern "C" fn is_empty(this: *const StringIndex) -> bool {
    // SAFETY: same contract.
    unsafe { (*this).is_empty() }
}

/// `Mixed StringIndex::get(ObjKey) const`
///
/// # Safety
/// `this` must be attached, and `ret` writable.
#[export_name = "_ZNK5realm11StringIndex3getENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn get(ret: *mut Mixed, this: *const StringIndex, key: i64) -> *mut Mixed {
    // SAFETY: same contract.
    unsafe { column::get_value(ret, &(*this).column, key) } // Throws
}

/// `void StringIndex::verify() const`, which is empty without REALM_DEBUG.
#[export_name = "_ZNK5realm11StringIndex6verifyEv"]
pub extern "C" fn verify(_this: *const StringIndex) {}

/// `void StringIndex::clear()`
///
/// # Safety
/// `this` must be attached, and no one else may use its nodes.
#[export_name = "_ZN5realm11StringIndex5clearEv"]
pub unsafe extern "C-unwind" fn clear(this: *mut StringIndex) {
    // SAFETY: same contract. The first element of the array is the ref of the keys.
    unsafe {
        let array = (*this).array;
        local_array!(keys, (*this).alloc());
        get_child(array, 0, keys);
        keys.truncate(0); // Throws
        ensure_minimum_width(keys.0, MAX_KEY); // Throws

        array.truncate_and_destroy_children(1); // Don't touch the keys
        array_set_type(array.0, TYPE_HAS_REFS);
    }
}

/// `bool StringIndex::has_duplicate_values() const noexcept`
///
/// # Safety
/// `this` must be attached.
#[export_name = "_ZNK5realm11StringIndex20has_duplicate_valuesEv"]
pub unsafe extern "C" fn has_duplicate_values(this: *const StringIndex) -> bool {
    // SAFETY: same contract. The node is in the allocator of the index.
    unsafe { find::has_duplicate_values((*this).node(), (*this).alloc(), &(*this).column) }
}
