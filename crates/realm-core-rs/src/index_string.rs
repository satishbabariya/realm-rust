//! The search index over a column of strings, integers, bools, timestamps, ids or `Mixed` (`index_string.cpp`).
//!
//! It is a tree of nodes. Element 0 of a node is the ref of an array of 4-byte keys, whose elements have 32 bits from the start.
//! Element `i + 1` belongs to key `i`. In a leaf it is one of these:
//! - the key of an object as a tagged integer (`key << 1 | 1`),
//! - the ref of a list of object keys, whose context flag is not set,
//! - the ref of an index for the next 4 bytes of the values, whose context flag is set.
//!
//! An inner node has the last key of each child.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod column;
mod find;
mod fulltext;
mod modify;

use core::cell::Cell;
use core::marker::PhantomData;
use core::ops::Deref;

use crate::abi::array::{ArrayCell, NodeView};
use crate::abi::layout as L;
use crate::btree::BTree;
use crate::collection_parent::elem::I64;
use crate::types::Mixed;

pub(crate) use column::ClusterColumn;
pub(crate) use find::Matches;

/// `StringIndex::s_max_offset`
const MAX_OFFSET: usize = 200;
/// `StringIndex::s_index_key_length`
const KEY_LENGTH: usize = 4;
/// A key takes 31 bits and a sign bit, so an array with room for this value has 32-bit elements.
const MAX_KEY: i64 = 0x7FFF_FFFF;

/// The search index of a column (`StringIndex`), which its table owns.
///
/// Its root is attached to a node of the index in the file. All values in the index are those of the objects in the column.
pub(crate) struct StringIndex {
    column: Cell<ClusterColumn>,
    root: ArrayCell,
}

impl StringIndex {
    /// A new index without entries. The caller must give it a parent, or free its nodes.
    ///
    /// # Safety
    /// `alloc` must be a valid allocator that outlives the index.
    pub(crate) unsafe fn create(column: ClusterColumn, alloc: *const u8) -> Box<Self> {
        // SAFETY: same contract.
        let root = unsafe { ArrayCell::new(alloc) };
        modify::create_node(&root, true); // Throws
        Box::new(StringIndex { column: Cell::new(column), root })
    }

    /// The index whose ref is element `ndx` of `parent`.
    ///
    /// # Safety
    /// The element must be the ref of an index over the column. `parent` must outlive the index, and stay in place.
    pub(crate) unsafe fn attach(column: ClusterColumn, parent: &ArrayCell, ndx: usize) -> Box<Self> {
        // SAFETY: same contract.
        unsafe {
            let root = ArrayCell::new(parent.allocator());
            root.init_from_ref(parent.get_ref(ndx));
            root.set_parent(parent.as_array_parent(), ndx);
            Box::new(StringIndex { column: Cell::new(column), root })
        }
    }

    /// `set_parent(parent, ndx_in_parent)`
    ///
    /// # Safety
    /// `parent` must outlive the index, and stay in place. Element `ndx` must be for the ref of this index.
    pub(crate) unsafe fn set_parent(&self, parent: &ArrayCell, ndx: usize) {
        // SAFETY: same contract.
        unsafe { self.root.set_parent(parent.as_array_parent(), ndx) }
    }

    /// `update_from_parent()`: attaches the index to the ref in its parent, which can be another one than before.
    pub(crate) fn update_from_parent(&self) {
        // SAFETY: the parent is alive, and has the ref of the index.
        unsafe { self.root.as_ptr().init_from_parent() }
    }

    /// `refresh_accessor_tree(column)`: [`Self::update_from_parent`], and sets the column.
    pub(crate) fn refresh(&self, column: ClusterColumn) {
        self.update_from_parent();
        self.column.set(column);
    }

    /// `get_ref()`
    pub(crate) fn node_ref(&self) -> usize {
        self.root.node_ref()
    }

    /// `destroy()`: frees the nodes. The index can then only be dropped.
    pub(crate) fn destroy(&self) {
        self.root.destroy_deep()
    }

    /// The root for a read.
    fn view(&self) -> NodeView<'_> {
        // SAFETY: nothing changes the index of a table while something reads it.
        unsafe { NodeView::new(self.root.node_ref(), self.root.allocator()) }
    }
}

// ---------------------------------------------------------------------------
// Values and their index data
// ---------------------------------------------------------------------------

/// A `Mixed` whose string or binary, if it is one, is readable during `'a`.
#[derive(Clone, Copy)]
struct Value<'a>(Mixed, PhantomData<&'a [u8]>);

impl<'a> Value<'a> {
    /// # Safety
    /// The string or binary must be readable, and not change, during `'a`.
    unsafe fn new(value: Mixed) -> Self {
        Value(value, PhantomData)
    }

    fn text(text: Option<&'a [u8]>) -> Self {
        Value(Mixed::of_text(text), PhantomData)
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

    /// `Mixed::get_index_data(buffer)`: the bytes that the index is over. They are those of the string, or are put in `buffer`.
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

/// `StringIndex::create_key(StringData, size_t offset)`: up to 4 bytes from `offset`, the first one most significant. Values are
/// keyed as if an 'X' followed them. Null gives 0.
fn create_key(index_data: Option<&[u8]>, offset: usize) -> i32 {
    let Some(rest) = index_data.and_then(|data| data.get(offset..)) else { return 0 };
    let key = rest.first_chunk().copied().unwrap_or_else(|| {
        let mut key = [0; KEY_LENGTH];
        key[..rest.len()].copy_from_slice(rest);
        key[rest.len()] = b'X';
        key
    });
    i32::from_be_bytes(key)
}

/// `reconstruct_string(offset, key, new_string)`: what the index has matched of `new_string` so far, through the last key.
fn matched_part(offset: usize, key: i32, new_string: Option<&[u8]>) -> Option<&[u8]> {
    if key == 0 {
        return None;
    }
    // The last 'X' marks the end of the string.
    let len = key.to_be_bytes().iter().rposition(|&c| c == b'X').unwrap_or(KEY_LENGTH);
    new_string.map(|string| &string[..offset + len])
}

// ---------------------------------------------------------------------------
// Lists of object keys
// ---------------------------------------------------------------------------

/// A list of object keys. They are in order of the values that the objects have, and then of the keys.
type KeyList = BTree<I64>;

/// A [`KeyList`] whose ref is in a node that stays in place during `'a`.
struct List<'a>(KeyList, PhantomData<&'a ()>);

impl<'a> List<'a> {
    /// For a read.
    fn of_view(node: NodeView<'a>, ndx: usize) -> Self {
        let r#ref = node.elements().get(ndx) as usize;
        // SAFETY: the element is the ref of a list in the same allocator, which does not change during `'a`.
        List(unsafe { KeyList::at(node.allocator(), r#ref) }, PhantomData)
    }

    /// For changes. The node gets the new ref.
    fn of_node(node: &'a ArrayCell, ndx: usize) -> Self {
        // SAFETY: the element is the ref of a list in the same allocator. The node stays in place during `'a`.
        unsafe {
            let list = KeyList::at(node.allocator(), node.get_ref(ndx));
            list.set_parent(node.as_array_parent(), ndx);
            List(list, PhantomData)
        }
    }
}

impl Deref for List<'_> {
    type Target = KeyList;
    fn deref(&self) -> &KeyList {
        &self.0
    }
}
