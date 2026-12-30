//! Changes of the tree: adding and removing the entry of an object.
//!
//! The order and the kind of the changes to the arrays decide the bytes in the file, so they are those of the C++ functions.

use core::cmp::{max, min};

use super::find::{find_end, find_start};
use super::{create_key, matched_part, ClusterColumn, KeyList, List, StringIndex, Value};
use super::{KEY_LENGTH, MAX_KEY, MAX_OFFSET};
use crate::abi::array::{ArrayCell, LocalArray, NodeView};
use crate::abi::layout as L;
use crate::db::p_uint;
use crate::error_codes::code;
use crate::throw::{throw_format, Class};
use crate::tokenizer::all_tokens;

const MAX_BPNODE_SIZE: usize = 1000;

/// `StringIndex::create_node(alloc, is_leaf)`: attaches `node` to a new one with an empty array of keys.
pub(super) fn create_node(node: &ArrayCell, is_leaf: bool) {
    let r#type = if is_leaf { L::NodeHeader_type_HasRefs } else { L::NodeHeader_type_InnerBptreeNode };
    node.create(r#type, false, 0, 0); // Throws
    // Mark that this is part of index (as opposed to columns under leaves)
    node.set_context_flag(true);

    let keys = node.sibling();
    keys.create(L::NodeHeader_type_Normal, false, 0, 0); // Throws
    keys.ensure_minimum_width(MAX_KEY); // Throws
    node.push(keys.node_ref() as i64); // Throws
}

/// What `do_insert` could not do in the node: the caller has to put the ref of a new one beside it.
enum Change {
    None,
    /// `InsertBefore`
    Before(usize),
    /// `InsertAfter`
    After(usize),
    /// Some of the elements are now in the new node, which goes after the old one.
    Split(usize),
}

/// What an element of a leaf is.
enum Slot {
    /// The key of the one object.
    Object(i64),
    /// The ref of a list of object keys.
    List,
    /// The ref of an index for the next bytes of the values.
    Index,
}

/// An entry to add.
#[derive(Clone, Copy)]
struct Entry<'a> {
    object: i64,
    value: Value<'a>,
    index_data: Option<&'a [u8]>,
    /// Where the part of the index data is that this level of the index is for.
    offset: usize,
}

impl<'a> Entry<'a> {
    fn new(object: i64, value: Value<'a>, index_data: Option<&'a [u8]>) -> Self {
        Entry { object, value, index_data, offset: 0 }
    }

    fn key(&self) -> i32 {
        create_key(self.index_data, self.offset)
    }

    /// The entry for the index of the next bytes.
    fn next_part(self) -> Self {
        Entry { offset: self.offset + KEY_LENGTH, ..self }
    }

    /// What all values have that lead to the same place as this one.
    fn matched_part(&self) -> Option<&'a [u8]> {
        matched_part(self.offset, self.key(), self.index_data)
    }
}

/// `throw LogicError(ErrorCodes::LimitExceeded, ..)`
#[cold]
fn throw_limit_exceeded(len: usize) -> ! {
    let args = [p_uint(len as u64), p_uint(MAX_OFFSET as u64)];
    let fmt = c"String of length %1 exceeds maximum string length of %2.";
    throw_format(Class::LogicError, code::LimitExceeded, fmt, &args)
}

/// The slot for one object key.
fn object_slot(key: i64) -> i64 {
    (key << 1) | 1
}

// ---------------------------------------------------------------------------
// Lists of object keys
// ---------------------------------------------------------------------------

impl KeyList {
    fn insert_key(&self, ndx: usize, key: i64) {
        // SAFETY: a key has no data elsewhere.
        unsafe { self.insert(ndx, key) } // Throws
    }

    /// `insert_to_existing_list_at_lower`: adds a key for `value` to the ones from `lower` on, which have that value.
    fn insert_duplicate(&self, column: &ClusterColumn, key: i64, value: &Value, lower: usize) {
        let upper = if column.full_word { self.len() } else { find_end(column, value, self, lower) };
        // The key is often greater than all others, so look there first.
        let ndx = if key >= self.get(upper - 1) {
            upper
        } else {
            let (mut ndx, mut len) = (lower, upper - lower);
            while len > 0 {
                let half = len / 2;
                if self.get(ndx + half) < key {
                    ndx += half + 1;
                    len -= half + 1;
                } else {
                    len = half;
                }
            }
            if self.get(ndx) == key {
                return;
            }
            ndx
        };
        self.insert_key(ndx, key) // Throws
    }

    /// `insert_to_existing_list`: adds a key for `value`, in order of the values and then of the keys.
    fn insert_sorted(&self, column: &ClusterColumn, key: i64, value: &Value) {
        let lower = find_start(column, value, self);
        if lower == self.len() || column.value(self.get(lower)) != *value {
            self.insert_key(lower, key) // Throws
        } else {
            self.insert_duplicate(column, key, value, lower) // Throws
        }
    }
}

// ---------------------------------------------------------------------------
// Nodes
// ---------------------------------------------------------------------------

/// A node of the index over `column`, for changes.
#[derive(Clone, Copy)]
struct Node<'a> {
    array: &'a ArrayCell,
    column: &'a ClusterColumn,
}

impl<'a> Node<'a> {
    fn keys(self) -> LocalArray<'a> {
        LocalArray::attached(self.array, 0)
    }

    /// The node of element `ndx`, which is an inner node or an index.
    fn child(self, ndx: usize) -> LocalArray<'a> {
        LocalArray::attached(self.array, ndx)
    }

    fn of(self, array: &'a ArrayCell) -> Self {
        Node { array, ..self }
    }

    fn new_node(self, is_leaf: bool) -> LocalArray<'static> {
        let node = self.array.sibling();
        create_node(&node, is_leaf); // Throws
        node
    }

    /// `is_empty()`: there is always the ref of the keys.
    fn is_empty(self) -> bool {
        self.array.len() == 1
    }

    /// `get_last_key()`
    fn last_key(self) -> i64 {
        let keys = self.keys();
        keys.get(keys.len() - 1)
    }

    fn slot(self, ndx: usize) -> Slot {
        if let Some(key) = self.array.get_tagged(ndx) {
            return Slot::Object(key as i64);
        }
        // SAFETY: an element that is no key is the ref of a node, which does not change here.
        let node = unsafe { NodeView::new(self.array.get_ref(ndx), self.array.allocator()) };
        if node.header.context_flag() { Slot::Index } else { Slot::List }
    }

    /// `insert_with_offset` or `TreeInsert`. The node must be the root, or that of a subindex.
    fn insert(self, new: &Entry) {
        let new_nodes = match self.insert_or_split(new) {
            Change::None => return,
            Change::Before(r#ref) => [r#ref, self.array.node_ref()],
            Change::After(r#ref) | Change::Split(r#ref) => [self.array.node_ref(), r#ref],
        }; // Throws
        // `new_node(change)`
        let new_root = self.new_node(false); // Throws
        for child in new_nodes {
            self.of(&new_root).add_child(child); // Throws
        }
        // SAFETY: the new node has the old one.
        unsafe { self.array.init_from_ref(new_root.node_ref()) }
        self.array.update_parent(); // Throws
    }

    /// `do_insert`
    fn insert_or_split(self, new: &Entry) -> Change {
        if self.array.is_inner() {
            self.inner_insert(new) // Throws
        } else {
            self.leaf_insert_or_split(new) // Throws
        }
    }

    // --- Inner nodes ---

    fn inner_insert(self, new: &Entry) -> Change {
        let array = self.array;
        let keys = self.keys();
        // Find the subnode containing the item. It can also go in the last one.
        let mut ndx = min(keys.lower_bound(new.key().into()), keys.len() - 1);
        let child = self.child(ndx + 1);
        let target = self.of(&child);
        let change = target.insert_or_split(new); // Throws
        let is_split = matches!(change, Change::Split(_));
        let new_ref = match change {
            Change::None => {
                keys.set(ndx, target.last_key()); // Throws
                return Change::None;
            }
            Change::After(r#ref) => {
                ndx += 1;
                r#ref
            }
            Change::Before(r#ref) | Change::Split(r#ref) => r#ref,
        };

        // If there is room, just update node directly
        if keys.len() < MAX_BPNODE_SIZE {
            if is_split {
                self.insert_split(ndx, new_ref); // Throws
            } else {
                self.insert_child(ndx, new_ref); // Throws
            }
            return Change::None;
        }

        // Else create new node
        let new_node = self.new_node(false); // Throws
        let new_node = self.of(&new_node);
        if is_split {
            // update offset for left node
            keys.set(ndx, target.last_key()); // Throws
            new_node.add_child(new_ref); // Throws
            ndx += 1;
        } else {
            new_node.add_child(new_ref); // Throws
        }
        match ndx {
            0 => return Change::Before(new_node.array.node_ref()),
            MAX_BPNODE_SIZE if !is_split => return Change::After(new_node.array.node_ref()),
            MAX_BPNODE_SIZE => {}
            _ => {
                // Move items after split to new node
                for i in ndx + 1..array.len() {
                    new_node.add_child(array.get_ref(i)); // Throws
                }
                keys.truncate(ndx); // Throws
                array.truncate(ndx + 1); // Throws
            }
        }
        Change::Split(new_node.array.node_ref())
    }

    /// `node_insert_split(ndx, new_ref)`: child `ndx` was split. The new one goes after it.
    fn insert_split(self, ndx: usize, new_ref: usize) {
        let keys = self.keys();
        keys.set(ndx, self.of(&self.child(ndx + 1)).last_key()); // Throws
        keys.insert(ndx + 1, self.last_key_of(new_ref)); // Throws
        self.array.insert(ndx + 2, new_ref as i64); // Throws
    }

    /// `node_insert(ndx, ref)`: a new child goes at `ndx`.
    fn insert_child(self, ndx: usize, new_ref: usize) {
        self.keys().insert(ndx, self.last_key_of(new_ref)); // Throws
        self.array.insert(ndx + 1, new_ref as i64); // Throws
    }

    /// `node_add_key(ref)`: a new child goes at the end.
    fn add_child(self, new_ref: usize) {
        self.keys().push(self.last_key_of(new_ref)); // Throws
        self.array.push(new_ref as i64); // Throws
    }

    /// The last key of a node that no other node has yet.
    fn last_key_of(self, new_ref: usize) -> i64 {
        // SAFETY: the ref is that of a node of the index, which does not change here.
        let node = unsafe { NodeView::new(new_ref, self.array.allocator()) };
        let keys = node.child(0).expect("a node has an array of keys").elements();
        keys.get(keys.len() - 1)
    }

    // --- Leaves ---

    fn leaf_insert_or_split(self, new: &Entry) -> Change {
        let array = self.array;
        // Is there room in the list?
        let old_keys = self.keys();
        let old_len = old_keys.len();
        // See if we can fit entry into current leaf. Works if there is room or it can join existing entries
        if self.leaf_insert(new, old_len >= MAX_BPNODE_SIZE) {
            return Change::None;
        }

        // Create new list for item (a leaf)
        let new_leaf = self.new_node(true); // Throws
        self.of(&new_leaf).leaf_insert(new, false); // Throws
        let ndx = old_keys.lower_bound(new.key().into());
        if ndx == 0 {
            return Change::Before(new_leaf.node_ref());
        }
        if ndx == old_len {
            return Change::After(new_leaf.node_ref());
        }

        // Move items after split to new list
        let new_keys = self.of(&new_leaf).keys();
        for i in ndx..old_len {
            new_keys.push(old_keys.get(i)); // Throws
            new_leaf.push(array.get(i + 1)); // Throws
        }
        old_keys.truncate(ndx); // Throws
        array.truncate(ndx + 1); // Throws
        Change::Split(new_leaf.node_ref())
    }

    /// Adds an entry. Returns false if there is no slot for its key and `is_full` is true.
    fn leaf_insert(self, new: &Entry, is_full: bool) -> bool {
        let full_word = self.column.full_word;
        let key = new.key().into();
        let keys = self.keys();
        let ndx = keys.lower_bound(key);
        if ndx == keys.len() || keys.get(ndx) != key {
            if is_full {
                return false;
            }
            keys.insert(ndx, key); // Throws
            // With the complete string in the index, there are more levels until its end.
            let is_at_end = new.offset + KEY_LENGTH >= new.index_data.map_or(0, <[u8]>::len);
            let slot = if !full_word || is_at_end {
                object_slot(new.object)
            } else {
                self.new_subindex(&[new.next_part()]) // Throws
            };
            self.array.insert(ndx + 1, slot); // Throws
            return true;
        }

        // This leaf already has a slot for the key.
        match self.slot(ndx + 1) {
            Slot::Object(old) => self.insert_beside_object(new, ndx + 1, old), // Throws
            Slot::List => self.insert_beside_list(new, ndx + 1),               // Throws
            Slot::Index => self.of(&self.child(ndx + 1)).insert(&new.next_part()), // Throws
        }
        true
    }

    /// A new index with these entries.
    fn new_subindex(self, entries: &[Entry]) -> i64 {
        let subindex = self.new_node(true); // Throws
        for entry in entries {
            self.of(&subindex).insert(entry); // Throws
        }
        subindex.node_ref() as i64
    }

    /// A new list with two keys.
    fn new_list(self, keys: [i64; 2]) -> i64 {
        let list = self.array.sibling();
        list.create(L::NodeHeader_type_Normal, false, 0, 0); // Throws
        for key in keys {
            list.push(key); // Throws
        }
        list.node_ref() as i64
    }

    /// Adds an entry where the slot `ndx` has the key of one object.
    fn insert_beside_object(self, new: &Entry, ndx: usize, old: i64) {
        let old_value = if self.column.full_word {
            Value::text(new.matched_part())
        } else {
            self.column.value(old) // Throws
        };
        let slot = if old_value == new.value {
            if new.object == old {
                return;
            }
            self.new_list([min(new.object, old), max(new.object, old)]) // Throws
        } else {
            let mut buffer = [0; 16];
            let old_index_data = old_value.index_data(&mut buffer);
            if new.index_data == old_index_data || new.offset + KEY_LENGTH > MAX_OFFSET {
                // These strings have the same prefix up to this point but we don't want to recurse further
                let new_first = new.value.compare(&old_value) < 0;
                self.new_list(if new_first { [new.object, old] } else { [old, new.object] }) // Throws
            } else {
                // These strings have the same prefix up to this point but they are actually not equal. Extend the tree
                // recursively until the prefix of these strings is different.
                let old = Entry { offset: new.offset, ..Entry::new(old, old_value, old_index_data) };
                self.new_subindex(&[old.next_part(), new.next_part()]) // Throws
            }
        };
        self.array.set(ndx, slot); // Throws
    }

    /// Adds an entry where the slot `ndx` has a list of object keys.
    fn insert_beside_list(self, new: &Entry, ndx: usize) {
        let (column, value) = (self.column, &new.value);
        let list = List::of_node(self.array, ndx);

        // If we found the value in this list, add the duplicate to the list.
        if column.full_word {
            if new.matched_part() == value.string() {
                return list.insert_duplicate(column, new.object, value, 0); // Throws
            }
        } else {
            let lower = find_start(column, value, &list);
            if lower != list.len() && column.value(list.get(lower)) == *value {
                return list.insert_duplicate(column, new.object, value, lower); // Throws
            }
        }

        // If the list only stores duplicates we are free to branch and create a sub index with this existing list as one of the
        // leafs, but if the list doesn't only contain duplicates we must respect that we store a common key prefix up to this
        // point and insert into the existing list.
        let old_value;
        let mut buffer = [0; 16];
        let old_index_data = if column.full_word {
            new.matched_part()
        } else {
            old_value = column.value(list.get(0)); // Throws
            old_value.index_data(&mut buffer)
        };
        if new.index_data == old_index_data || new.offset + KEY_LENGTH > MAX_OFFSET {
            list.insert_sorted(column, new.object, value); // Throws
        } else {
            let subindex = self.new_node(true); // Throws
            // `insert_row_list(ref, offset, index_data)`
            let old_key = create_key(old_index_data, new.offset + KEY_LENGTH);
            self.of(&subindex).keys().push(old_key.into()); // Throws
            subindex.push(list.node_ref() as i64); // Throws
            self.of(&subindex).insert(&new.next_part()); // Throws
            self.array.set(ndx, subindex.node_ref() as i64); // Throws
        }
    }

    // --- Removing ---

    /// `do_delete(object, index_data, offset)`: the index must have the entry.
    fn remove(self, object: i64, index_data: Option<&[u8]>, offset: usize) {
        let keys = self.keys();
        let ndx = keys.lower_bound(create_key(index_data, offset).into());
        let remove_slot = || {
            keys.remove(ndx); // Throws
            self.array.remove(ndx + 1); // Throws
        };
        let next_offset = if self.array.is_inner() {
            offset
        } else {
            match self.slot(ndx + 1) {
                Slot::Object(_) => return remove_slot(), // Throws
                Slot::List => {
                    let list = List::of_node(self.array, ndx + 1);
                    // SAFETY: a key has no data elsewhere.
                    let ndx_in_list = unsafe { list.find(object) }.expect("the index has the entry");
                    list.erase(ndx_in_list); // Throws
                    if list.len() == 0 {
                        remove_slot(); // Throws
                        list.destroy();
                    }
                    return;
                }
                Slot::Index => offset + KEY_LENGTH,
            }
        };

        let child = self.child(ndx + 1);
        let node = self.of(&child);
        node.remove(object, index_data, next_offset); // Throws
        if node.is_empty() {
            remove_slot(); // Throws
            child.destroy_deep();
        } else if self.array.is_inner() {
            let last_key = node.last_key();
            if last_key != keys.get(ndx) {
                keys.set(ndx, last_key); // Throws
            }
        }
    }
}

impl StringIndex {
    /// Throws if the index cannot have this text. An index with the complete texts has a level for each 4 bytes of them.
    ///
    /// C++ only notices that at the last level. The other levels are then there, and the entry of the first one has no
    /// slot, so that the index is damaged for all later changes. So this has to be called before any change.
    pub(crate) fn check_length(&self, text: Option<&[u8]>) {
        let len = text.map_or(0, <[u8]>::len);
        if len > MAX_OFFSET && self.column.get().full_word {
            throw_limit_exceeded(len);
        }
    }

    /// [`Self::check_length`] of each entry that this text gets.
    pub(crate) fn check_text(&self, text: Option<&[u8]>) {
        if self.column.get().tokenize {
            all_tokens(text.unwrap_or_default()).iter().for_each(|word| self.check_length(Some(word))); // Throws
        } else {
            self.check_length(text); // Throws
        }
    }

    /// Adds an entry for an object.
    pub(super) fn insert_entry(&self, object: i64, value: Value, index_data: Option<&[u8]>) {
        self.check_length(index_data); // Throws
        let column = self.column.get();
        Node { array: &self.root, column: &column }.insert(&Entry::new(object, value, index_data)) // Throws
    }

    /// `erase_string(object, index_data)`: removes an entry, which the index must have.
    pub(crate) fn remove_entry(&self, object: i64, index_data: Option<&[u8]>) {
        let (root, column) = (&self.root, self.column.get());
        Node { array: root, column: &column }.remove(object, index_data, 0); // Throws

        // Collapse top nodes with single item
        while root.is_inner() && root.len() <= 2 {
            let r#ref = root.get_ref(1);
            root.set(1, 1); // Keeps the child when the root goes
            root.destroy_deep();
            // SAFETY: this was the ref of the only child, and has no other parent now.
            unsafe { root.init_from_ref(r#ref) }
            root.update_parent(); // Throws
        }
    }

    /// `clear()`
    pub(crate) fn clear(&self) {
        let keys = LocalArray::attached(&self.root, 0);
        keys.truncate(0); // Throws
        keys.ensure_minimum_width(MAX_KEY); // Throws
        self.root.truncate_deep(1); // Don't touch the keys. Throws
        self.root.set_type(L::NodeHeader_type_HasRefs); // Throws
    }
}
