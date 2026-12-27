//! Inserting into and deleting from the index tree: `do_insert`,
//! `leaf_insert`, the node split helpers, `do_delete` and `erase_string`.
//!
//! In the functions that change an index, `this` must be attached, and no one else may use
//! its nodes. The keys in an index must be those of objects in the table, with the values
//! that the index has for them. Strings and values must be readable, and not in a node that
//! the function changes.

use super::find::{find_end, find_start};
use super::*;
use crate::cxx::PendingException;
use crate::db::{p_uint, LocalString};
use crate::exceptions::{logic_error_c1, LogicError};

/// `Array::lower_bound_int(value)`: the first index whose element is
/// `>= value` (the array is sorted).
///
/// # Safety
/// `array` must be attached.
unsafe fn lower_bound_int(array: ArrayPtr, value: i64) -> usize {
    // SAFETY: same contract. The elements are not used after this.
    unsafe { array.elements() }.partition_point(|element| element < value)
}

impl KeyList {
    /// # Safety
    /// No one else may use the nodes of the list. `ndx` must not be more than its length.
    unsafe fn insert(&self, ndx: usize, key: i64) {
        // SAFETY: same contract.
        unsafe { self.0.insert(ndx, key) } // Throws
    }

    /// Inserts a key for `value` in the group of keys from `lower`, which have that value.
    ///
    /// # Safety
    /// As for [`insert`](Self::insert).
    unsafe fn insert_duplicate(&self, column: &ClusterColumn, key: i64, value: &Value, lower: usize) {
        // At this point there exists duplicates of this value, we need to
        // insert value beside it's duplicates so that rows are also sorted
        // in ascending order.
        let upper = if column.full_word { self.len() } else { find_end(column, value, self, lower) };
        // find insert position (the list has to be kept in sorted order)
        // In most cases the refs will be added to the end. So we test for that
        // first to see if we can avoid the binary search for insert position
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
        // SAFETY: same contract. The position is in the group or at its end.
        unsafe { self.insert(ndx, key) } // Throws
    }

    /// Inserts a key for `value`, in order of the values and then of the keys.
    ///
    /// # Safety
    /// As for [`insert`](Self::insert).
    unsafe fn insert_sorted(&self, column: &ClusterColumn, key: i64, value: &Value) {
        let lower = find_start(column, value, self);
        // SAFETY: same contract. The position is in the list or at its end. For the end the C++
        // gives `npos`.
        unsafe {
            if lower == self.len() {
                self.insert(usize::MAX, key); // Throws
            } else if column.value(self.get(lower)) != *value {
                self.insert(lower, key); // Throws
            } else {
                self.insert_duplicate(column, key, value, lower); // Throws
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Lists of object keys
// ---------------------------------------------------------------------------

/// `void StringIndex::insert_with_offset(ObjKey, StringData index_data, const
/// Mixed&, size_t offset)`
///
/// # Safety
/// See the module.
#[export_name = "_ZN5realm11StringIndex18insert_with_offsetENS_6ObjKeyENS_10StringDataERKNS_5MixedEm"]
pub unsafe extern "C-unwind" fn insert_with_offset(
    this: *mut StringIndex,
    obj_key: i64,
    index_data: StringData,
    value: *const Mixed,
    offset: usize,
) {
    // SAFETY: same contract.
    unsafe {
        let key = create_key(index_data.as_bytes(), offset);
        tree_insert(this, obj_key, key, offset, index_data, value); // Throws
    }
}

/// `void StringIndex::insert_to_existing_list_at_lower(ObjKey, Mixed,
/// IntegerColumn&, const IntegerColumnIterator& lower)`
///
/// # Safety
/// See the module. `list` must be an attached list of the index, with `value` at `lower`.
#[export_name = "_ZN5realm11StringIndex32insert_to_existing_list_at_lowerENS_6ObjKeyENS_5MixedERNS_13IntegerColumnERKNS_21IntegerColumnIteratorE"]
pub unsafe extern "C-unwind" fn insert_to_existing_list_at_lower(
    this: *mut StringIndex,
    key: i64,
    value: Mixed,
    list: *mut u8,
    lower: *const ColIter,
) {
    // SAFETY: same contract.
    unsafe { KeyList::new(list).insert_duplicate(&(*this).column, key, &Value::new(value), (*lower).pos) } // Throws
}

/// `void StringIndex::insert_to_existing_list(ObjKey, Mixed, IntegerColumn&)`
///
/// # Safety
/// See the module. `list` must be an attached list of the index.
#[export_name = "_ZN5realm11StringIndex23insert_to_existing_listENS_6ObjKeyENS_5MixedERNS_13IntegerColumnE"]
pub unsafe extern "C-unwind" fn insert_to_existing_list(this: *mut StringIndex, key: i64, value: Mixed, list: *mut u8) {
    // SAFETY: same contract.
    unsafe { KeyList::new(list).insert_sorted(&(*this).column, key, &Value::new(value)) } // Throws
}

/// `void StringIndex::insert_row_list(size_t ref, size_t offset, StringData)`
///
/// # Safety
/// See the module. `ref` must be that of a list, which the index takes over.
#[export_name = "_ZN5realm11StringIndex15insert_row_listEmmNS_10StringDataE"]
pub unsafe extern "C-unwind" fn insert_row_list(
    this: *mut StringIndex,
    r#ref: usize,
    offset: usize,
    index_data: StringData,
) {
    // SAFETY: same contract. There is a slot for each key, after that of the keys.
    unsafe {
        let key = i64::from(create_key(index_data.as_bytes(), offset));
        let array = (*this).array;
        local_array!(keys, (*this).alloc());
        get_child(array, 0, keys);

        let ndx = lower_bound_int(keys, key);
        if ndx == keys.size() {
            // When key is outside current range, we can just add it
            keys.add(key); // Throws
            array.add(r#ref as i64); // Throws
        } else {
            // If key is not present we add it at the correct location
            keys.insert(ndx, key); // Throws
            array.insert(ndx + 1, r#ref as i64); // Throws
        }
    }
}

// ---------------------------------------------------------------------------
// Inner nodes
// ---------------------------------------------------------------------------

/// `void StringIndex::new_node(const NodeChange&)`
///
/// # Safety
/// See the module. The refs in `change` must be those of nodes, which the index takes over.
#[export_name = "_ZN5realm11StringIndex8new_nodeERKNS0_10NodeChangeE"]
pub unsafe extern "C-unwind" fn new_node(this: *mut StringIndex, change: *const NodeChange) {
    // SAFETY: same contract. The array is attached to the new root before it is used again.
    unsafe {
        let NodeChange { ref1, ref2, ty } = *change;
        let new_root = LocalIndex::new_inner((*this).alloc()); // Throws
        let children = match ty {
            ChangeType::None => None,
            ChangeType::InsertBefore => Some([ref1, (*this).get_ref()]),
            ChangeType::InsertAfter => Some([(*this).get_ref(), ref1]),
            ChangeType::Split => Some([ref1, ref2]),
        };
        for child in children.into_iter().flatten() {
            new_root.add_child(child); // Throws
        }
        (*this).array.init_from_ref(new_root.get_ref());
        (*this).array.update_parent(); // Throws
    }
}

/// `void StringIndex::TreeInsert(ObjKey, key_type, size_t offset, StringData,
/// const Mixed&)`
///
/// # Safety
/// See the module.
#[export_name = "_ZN5realm11StringIndex10TreeInsertENS_6ObjKeyEimNS_10StringDataERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn tree_insert(
    this: *mut StringIndex,
    obj_key: i64,
    key: i32,
    offset: usize,
    index_data: StringData,
    value: *const Mixed,
) {
    // SAFETY: same contract.
    unsafe {
        let change = do_insert(this, obj_key, key, offset, index_data, value); // Throws
        if change.ty != ChangeType::None {
            new_node(this, &change); // Throws
        }
    }
}

/// `NodeChange StringIndex::do_insert(ObjKey, key_type, size_t offset,
/// StringData, const Mixed&)`
///
/// # Safety
/// See the module.
#[export_name = "_ZN5realm11StringIndex9do_insertENS_6ObjKeyEimNS_10StringDataERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn do_insert(
    this: *mut StringIndex,
    obj_key: i64,
    key: i32,
    offset: usize,
    index_data: StringData,
    value: *const Mixed,
) -> NodeChange {
    // SAFETY: same contract.
    unsafe {
        let new = NewEntry {
            obj_key,
            key,
            offset,
            index_data: index_data.as_bytes(),
            value: Value::new(*value),
        };
        (*this).do_insert(&new) // Throws
    }
}

/// What `do_insert` and `leaf_insert` put in the index.
struct NewEntry<'a> {
    obj_key: i64,
    /// The part of the index data at `offset`.
    key: i32,
    offset: usize,
    index_data: Option<&'a [u8]>,
    value: Value<'a>,
}

impl StringIndex {
    /// # Safety
    /// See the module.
    unsafe fn do_insert(&self, new: &NewEntry) -> NodeChange {
        // SAFETY: same contract.
        unsafe {
            if self.is_inner() {
                self.inner_insert(new) // Throws
            } else {
                self.leaf_insert_or_split(new) // Throws
            }
        }
    }

    /// # Safety
    /// See the module. This must be an inner node.
    unsafe fn inner_insert(&self, new: &NewEntry) -> NodeChange {
        let array = self.array;
        // SAFETY: same contract. An inner node is not empty, and has a ref for each key, after that
        // of the keys. The new nodes are attached.
        unsafe {
            local_array!(keys, self.alloc());
            get_child(array, 0, keys);

            // Find the subnode containing the item. It can also go in the last one.
            let mut ndx = lower_bound_int(keys, i64::from(new.key)).min(keys.size() - 1);
            let target = LocalIndex::child(self, ndx + 1); // Throws
            let change = target.do_insert(new); // Throws
            if change.ty == ChangeType::None {
                // update keys
                keys.set(ndx, i64::from(target.last_key())); // Throws
                return NodeChange::NONE; // no new nodes
            }
            if change.ty == ChangeType::InsertAfter {
                ndx += 1;
            }

            // If there is room, just update node directly
            if keys.size() < REALM_MAX_BPNODE_SIZE {
                if change.ty == ChangeType::Split {
                    self.insert_split(ndx, change.ref2); // Throws
                } else {
                    self.insert_child(ndx, change.ref1); // Throws
                }
                return NodeChange::NONE;
            }

            // Else create new node
            let new_node = LocalIndex::new_inner(self.alloc()); // Throws
            if change.ty == ChangeType::Split {
                // update offset for left node
                keys.set(ndx, i64::from(target.last_key())); // Throws
                new_node.add_child(change.ref2); // Throws
                ndx += 1;
            } else {
                new_node.add_child(change.ref1); // Throws
            }

            match ndx {
                0 => NodeChange::new(ChangeType::InsertBefore, new_node.get_ref(), 0),
                REALM_MAX_BPNODE_SIZE if change.ty != ChangeType::Split => {
                    NodeChange::new(ChangeType::InsertAfter, new_node.get_ref(), 0)
                }
                _ => {
                    if ndx != REALM_MAX_BPNODE_SIZE {
                        // Move items after split to new node
                        for i in ndx + 1..array.size() {
                            new_node.add_child(array.get_as_ref(i)); // Throws
                        }
                        keys.truncate(ndx); // Throws
                        array.truncate(ndx + 1); // Throws
                    }
                    NodeChange::new(ChangeType::Split, self.get_ref(), new_node.get_ref())
                }
            }
        }
    }

    /// # Safety
    /// See the module. This must be a leaf.
    unsafe fn leaf_insert_or_split(&self, new: &NewEntry) -> NodeChange {
        let array = self.array;
        // SAFETY: same contract. A leaf has a slot for each key, after that of the keys. The new
        // nodes are attached.
        unsafe {
            // Is there room in the list?
            local_array!(old_keys, self.alloc());
            get_child(array, 0, old_keys);
            let old_size = old_keys.size();
            let noextend = old_size >= REALM_MAX_BPNODE_SIZE;

            // See if we can fit entry into current leaf
            // Works if there is room or it can join existing entries
            if self.leaf_insert(new, noextend) {
                return NodeChange::NONE;
            }

            // Create new list for item (a leaf)
            let new_leaf = LocalIndex::new_leaf(&self.column, self.alloc()); // Throws
            new_leaf.leaf_insert(new, false); // Throws

            let ndx = lower_bound_int(old_keys, i64::from(new.key));
            if ndx == 0 {
                return NodeChange::new(ChangeType::InsertBefore, new_leaf.get_ref(), 0);
            }
            if ndx == old_size {
                return NodeChange::new(ChangeType::InsertAfter, new_leaf.get_ref(), 0);
            }

            // split
            local_array!(new_keys, self.alloc());
            get_child(new_leaf.array, 0, new_keys);
            // Move items after split to new list
            for i in ndx..old_size {
                let (key, slot) = (old_keys.get(i), array.get(i + 1));
                new_keys.add(key); // Throws
                new_leaf.array.add(slot); // Throws
            }
            old_keys.truncate(ndx); // Throws
            array.truncate(ndx + 1); // Throws

            NodeChange::new(ChangeType::Split, self.get_ref(), new_leaf.get_ref())
        }
    }

    /// `node_insert_split(ndx, new_ref)`: child `ndx` was split. The new one goes after it.
    ///
    /// # Safety
    /// See the module. This must be an inner node with a child at `ndx`. `new_ref` must be that of
    /// a node, which the index takes over.
    unsafe fn insert_split(&self, ndx: usize, new_ref: usize) {
        // SAFETY: same contract. There is a ref for each key, after that of the keys.
        unsafe {
            local_array!(keys, self.alloc());
            get_child(self.array, 0, keys);

            // Get sublists
            let old_child = LocalIndex::child(self, ndx + 1); // Throws
            let new_child = LocalIndex::attach(new_ref, None, 0, &self.column, self.alloc()); // Throws

            // Update original key
            keys.set(ndx, i64::from(old_child.last_key())); // Throws

            // Insert new ref
            keys.insert(ndx + 1, i64::from(new_child.last_key())); // Throws
            self.array.insert(ndx + 2, new_ref as i64); // Throws
        }
    }

    /// `node_insert(ndx, ref)`: a new child goes at `ndx`.
    ///
    /// # Safety
    /// As for [`insert_split`](Self::insert_split), but `ndx` can also be the number of children.
    unsafe fn insert_child(&self, ndx: usize, new_ref: usize) {
        // SAFETY: same contract. There is a ref for each key, after that of the keys.
        unsafe {
            local_array!(keys, self.alloc());
            get_child(self.array, 0, keys);
            let new_child = LocalIndex::attach(new_ref, None, 0, &self.column, self.alloc()); // Throws
            keys.insert(ndx, i64::from(new_child.last_key())); // Throws
            self.array.insert(ndx + 1, new_ref as i64); // Throws
        }
    }

    /// `node_add_key(ref)`: a new child goes at the end.
    ///
    /// # Safety
    /// As for [`insert_split`](Self::insert_split).
    unsafe fn add_child(&self, new_ref: usize) {
        // SAFETY: same contract. A node has at least one key.
        unsafe {
            let alloc = self.alloc();
            local_array!(keys, alloc);
            get_child(self.array, 0, keys);
            let last_key = {
                let new_keys = Node::from_ref(alloc, new_ref).keys(alloc);
                new_keys.get(new_keys.len() - 1)
            };
            keys.add(last_key); // Throws
            self.array.add(new_ref as i64); // Throws
        }
    }
}

/// `void StringIndex::node_insert_split(size_t ndx, size_t new_ref)`
///
/// # Safety
/// As for `StringIndex::insert_split`.
#[export_name = "_ZN5realm11StringIndex17node_insert_splitEmm"]
pub unsafe extern "C-unwind" fn node_insert_split(this: *mut StringIndex, ndx: usize, new_ref: usize) {
    // SAFETY: same contract.
    unsafe { (*this).insert_split(ndx, new_ref) } // Throws
}

/// `void StringIndex::node_insert(size_t ndx, size_t ref)`
///
/// # Safety
/// As for `StringIndex::insert_child`.
#[export_name = "_ZN5realm11StringIndex11node_insertEmm"]
pub unsafe extern "C-unwind" fn node_insert(this: *mut StringIndex, ndx: usize, r#ref: usize) {
    // SAFETY: same contract.
    unsafe { (*this).insert_child(ndx, r#ref) } // Throws
}

/// `void StringIndex::node_add_key(ref_type)`
///
/// # Safety
/// As for `StringIndex::add_child`.
#[export_name = "_ZN5realm11StringIndex12node_add_keyEm"]
pub unsafe extern "C-unwind" fn node_add_key(this: *mut StringIndex, r#ref: usize) {
    // SAFETY: same contract.
    unsafe { (*this).add_child(r#ref) } // Throws
}

// ---------------------------------------------------------------------------
// Leaves
// ---------------------------------------------------------------------------

/// `throw LogicError(ErrorCodes::LimitExceeded, util::format("String of
/// length %1 exceeds maximum string length of %2.", len, max))`
#[cold]
fn throw_limit_exceeded(len: usize) -> ! {
    let exception = PendingException::new(L::Exception_SIZE);
    // SAFETY: the format has two arguments. The exception is constructed in storage of its size.
    unsafe {
        let mut message = LocalString::format(
            c"String of length %1 exceeds maximum string length of %2.",
            &[p_uint(len as u64), p_uint(S_MAX_OFFSET as u64)],
        ); // Throws
        let bytes = message.bytes();
        let code = crate::error_codes::code::LimitExceeded;
        logic_error_c1(exception.ptr(), code, bytes.len(), bytes.as_ptr()); // Throws
        message.destroy();
        exception.throw(LogicError::TI.as_ptr().cast(), LogicError::d1)
    }
}

/// A two-element sorted list of object keys (`Array row_list(alloc);
/// row_list.create(type_Normal); add; add`), returning its ref.
///
/// # Safety
/// `alloc` must be an allocator.
unsafe fn make_row_list(alloc: *const u8, keys: [i64; 2]) -> i64 {
    // SAFETY: same contract. The array is attached when it is created.
    unsafe {
        local_array!(row_list, alloc);
        row_list.create(TYPE_NORMAL, false); // Throws
        for key in keys {
            row_list.add(key); // Throws
        }
        row_list.r#ref() as i64
    }
}

/// `bool StringIndex::leaf_insert(ObjKey, key_type, size_t offset,
/// StringData, const Mixed&, bool noextend)`
///
/// # Safety
/// See the module. This must be a leaf.
#[export_name = "_ZN5realm11StringIndex11leaf_insertENS_6ObjKeyEimNS_10StringDataERKNS_5MixedEb"]
pub unsafe extern "C-unwind" fn leaf_insert(
    this: *mut StringIndex,
    obj_key: i64,
    key: i32,
    offset: usize,
    index_data: StringData,
    value: *const Mixed,
    noextend: i32,
) -> bool {
    // SAFETY: same contract.
    unsafe {
        let new = NewEntry {
            obj_key,
            key,
            offset,
            index_data: index_data.as_bytes(),
            value: Value::new(*value),
        };
        (*this).leaf_insert(&new, noextend as u8 != 0) // Throws
    }
}

impl StringIndex {
    /// `insert_with_offset`
    ///
    /// # Safety
    /// See the module.
    unsafe fn insert_at(&self, obj_key: i64, index_data: Option<&[u8]>, value: &Value, offset: usize) {
        // SAFETY: same contract. The function changes the nodes, but not the object itself.
        unsafe {
            let this = (&raw const *self).cast_mut();
            insert_with_offset(this, obj_key, string_data(index_data), &value.0, offset); // Throws
        }
    }

    /// Inserts an entry. Returns false if there is no slot for its key and `noextend` is true.
    ///
    /// # Safety
    /// See the module. This must be a leaf.
    unsafe fn leaf_insert(&self, new: &NewEntry, noextend: bool) -> bool {
        let full_word = self.column.full_word;
        if new.offset >= S_MAX_OFFSET && full_word {
            throw_limit_exceeded(new.value.string().map_or(0, <[u8]>::len));
        }
        let array = self.array;
        let key = i64::from(new.key);
        // SAFETY: same contract. There is a slot for each key, after that of the keys.
        unsafe {
            let slot_ndx = {
                local_array!(keys, self.alloc());
                get_child(array, 0, keys);
                let ndx = lower_bound_int(keys, key);
                let at_end = ndx == keys.size();
                if at_end || keys.get(ndx) != key {
                    if noextend {
                        return false;
                    }
                    if at_end {
                        // When key is outside current range, we can just add it
                        keys.add(key); // Throws
                    } else {
                        // If key is not present we add it at the correct location
                        keys.insert(ndx, key); // Throws
                    }

                    // If we are keeping the complete string in the index
                    // we want to know if this is the last part
                    let is_at_string_end = new.offset + S_INDEX_KEY_LENGTH >= new.index_data.map_or(0, <[u8]>::len);
                    let slot = if !full_word || is_at_string_end {
                        object_slot(new.obj_key)
                    } else {
                        // create subindex for rest of string
                        let subindex = LocalIndex::new_leaf(&self.column, self.alloc()); // Throws
                        subindex.insert_at(new.obj_key, new.index_data, &new.value, new.offset + S_INDEX_KEY_LENGTH);
                        subindex.get_ref() as i64
                    };
                    if at_end {
                        array.add(slot); // Throws
                    } else {
                        array.insert(ndx + 1, slot); // Throws
                    }
                    return true;
                }
                ndx + 1
            };

            // This leaf already has a slot for for the key
            match Entry::new(self.alloc(), array.get(slot_ndx)) {
                Entry::Object(old_key) => self.insert_beside_object(new, slot_ndx, old_key), // Throws
                // If there already is a list of matches, we see if we fit there
                // or it has to be split into a subindex
                Entry::List(r) => self.insert_beside_list(new, slot_ndx, r), // Throws
                // The key matches, but there is a subindex here so go down a level in the tree.
                Entry::Index(..) => {
                    let subindex = LocalIndex::child(self, slot_ndx); // Throws
                    subindex.insert_at(new.obj_key, new.index_data, &new.value, new.offset + S_INDEX_KEY_LENGTH);
                }
            }
        }
        true
    }

    /// Inserts an entry in a slot that has the key of one object.
    ///
    /// # Safety
    /// See the module. The slot at `slot_ndx` must be that of `old_key`.
    unsafe fn insert_beside_object(&self, new: &NewEntry, slot_ndx: usize, old_key: i64) {
        let suboffset = new.offset + S_INDEX_KEY_LENGTH;
        let old_value = if self.column.full_word {
            Value::from_string(reconstruct_string(new.offset, new.key, new.index_data))
        } else {
            self.column.value(old_key) // Throws
        };
        let mut buffer = [0; 16];
        // SAFETY: same contract.
        unsafe {
            let slot = if old_value == new.value {
                if new.obj_key == old_key {
                    return;
                }
                // Strings are equal but this is not a list.
                // Create a list and add both rows, in sorted order.
                make_row_list(self.alloc(), [new.obj_key.min(old_key), new.obj_key.max(old_key)]) // Throws
            } else {
                let old_index_data = old_value.index_data(&mut buffer);
                if new.index_data == old_index_data || suboffset > S_MAX_OFFSET {
                    // These strings have the same prefix up to this point but we
                    // don't want to recurse further, create a list in sorted order.
                    let new_first = new.value.compare(&old_value) < 0;
                    let keys = if new_first { [new.obj_key, old_key] } else { [old_key, new.obj_key] };
                    make_row_list(self.alloc(), keys) // Throws
                } else {
                    // These strings have the same prefix up to this point but they
                    // are actually not equal. Extend the tree recursivly until the
                    // prefix of these strings is different.
                    let subindex = LocalIndex::new_leaf(&self.column, self.alloc()); // Throws
                    subindex.insert_at(old_key, old_index_data, &old_value, suboffset); // Throws
                    subindex.insert_at(new.obj_key, new.index_data, &new.value, suboffset); // Throws
                    // Join the string of SubIndices to the current position of m_array
                    subindex.get_ref() as i64
                }
            };
            self.array.set(slot_ndx, slot); // Throws
        }
    }

    /// Inserts an entry in a slot that has a list of object keys.
    ///
    /// # Safety
    /// See the module. The slot at `slot_ndx` must be `ref`, that of a list.
    unsafe fn insert_beside_list(&self, new: &NewEntry, slot_ndx: usize, r#ref: usize) {
        let NewEntry { obj_key, key, offset, index_data, value } = *new;
        let column = &self.column;
        let suboffset = offset + S_INDEX_KEY_LENGTH;
        // SAFETY: same contract. The list is attached, and stays in place.
        unsafe {
            int_col!(tree, self.alloc(), r#ref); // Throws
            tree.set_parent(self.array.as_array_parent(), slot_ndx);
            let list = KeyList::new(tree.raw());

            // If we found the value in this list, add the duplicate to the list.
            if column.full_word {
                if reconstruct_string(offset, key, index_data) == value.string() {
                    return list.insert_duplicate(column, obj_key, &value, 0); // Throws
                }
            } else {
                let lower = find_start(column, &value, &list);
                if lower != list.len() && column.value(list.get(lower)) == value {
                    return list.insert_duplicate(column, obj_key, &value, lower); // Throws
                }
            }

            // If the list only stores duplicates we are free to branch and
            // and create a sub index with this existing list as one of the
            // leafs, but if the list doesn't only contain duplicates we
            // must respect that we store a common key prefix up to this
            // point and insert into the existing list.
            let key_of_any_dup = list.get(0);
            let old_value;
            let mut buffer = [0; 16]; // needed for when this is an integer index
            let old_index_data = if column.full_word {
                reconstruct_string(offset, key, index_data)
            } else {
                old_value = column.value(key_of_any_dup); // Throws
                old_value.index_data(&mut buffer)
            };
            if index_data == old_index_data || suboffset > S_MAX_OFFSET {
                list.insert_sorted(column, obj_key, &value); // Throws
            } else {
                let mut subindex = LocalIndex::new_leaf(column, self.alloc()); // Throws
                insert_row_list(&mut subindex.0, list.get_ref(), suboffset, string_data(old_index_data)); // Throws
                subindex.insert_at(obj_key, index_data, &value, suboffset); // Throws
                self.array.set(slot_ndx, subindex.get_ref() as i64); // Throws
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Deletion
// ---------------------------------------------------------------------------

/// `void StringIndex::do_delete(ObjKey, StringData index_data, size_t offset)`
///
/// # Safety
/// See the module. The index must have the entry.
#[export_name = "_ZN5realm11StringIndex9do_deleteENS_6ObjKeyENS_10StringDataEm"]
pub unsafe extern "C-unwind" fn do_delete(
    this: *mut StringIndex,
    obj_key: i64,
    index_data: StringData,
    offset: usize,
) {
    // SAFETY: same contract.
    unsafe { (*this).delete(obj_key, index_data.as_bytes(), offset) } // Throws
}

impl StringIndex {
    /// # Safety
    /// See the module. The index must have the entry.
    unsafe fn delete(&self, obj_key: i64, index_data: Option<&[u8]>, offset: usize) {
        let array = self.array;
        // SAFETY: same contract. There is a slot for each key, after that of the keys. A list is
        // attached, and stays in place. It has the object key.
        unsafe {
            local_array!(keys, self.alloc());
            get_child(array, 0, keys);
            let ndx = lower_bound_int(keys, i64::from(create_key(index_data, offset)));
            let slot_ndx = ndx + 1;
            let erase_slot = || {
                keys.erase(ndx); // Throws
                array.erase(slot_ndx); // Throws
            };

            if self.is_inner() {
                let node = LocalIndex::child(self, slot_ndx); // Throws
                node.delete(obj_key, index_data, offset); // Throws

                // Update the ref
                if node.is_empty() {
                    erase_slot(); // Throws
                    node.root_array.destroy_deep();
                } else {
                    let last_key = i64::from(node.last_key());
                    if last_key != keys.get(ndx) {
                        keys.set(ndx, last_key); // Throws
                    }
                }
                return;
            }
            match Entry::new(self.alloc(), array.get(slot_ndx)) {
                Entry::Object(_) => erase_slot(), // Throws
                // A real ref either points to a list or a subindex
                Entry::Index(..) => {
                    let subindex = LocalIndex::child(self, slot_ndx); // Throws
                    subindex.delete(obj_key, index_data, offset + S_INDEX_KEY_LENGTH); // Throws
                    if subindex.is_empty() {
                        erase_slot(); // Throws
                        subindex.root_array.destroy_deep();
                    }
                }
                Entry::List(r) => {
                    int_col!(list, self.alloc(), r); // Throws
                    list.set_parent(array.as_array_parent(), slot_ndx);
                    let ndx_in_list = list.find_first(obj_key).unwrap_or(usize::MAX);
                    let size = list.size(); // Slow
                    list.erase(ndx_in_list); // Throws
                    if size == 1 {
                        erase_slot(); // Throws
                        list.destroy();
                    }
                }
            }
        }
    }
}

/// `void StringIndex::erase_string(ObjKey, StringData)`
///
/// # Safety
/// See the module. The index must have the entry.
#[export_name = "_ZN5realm11StringIndex12erase_stringENS_6ObjKeyENS_10StringDataE"]
pub unsafe extern "C-unwind" fn erase_string(this: *mut StringIndex, key: i64, value: StringData) {
    // SAFETY: same contract. Element 1 of an inner node is the ref of its first child.
    unsafe {
        do_delete(this, key, value, 0); // Throws

        // Collapse top nodes with single item
        let array = (*this).array;
        while (*this).is_inner() && array.size() <= 2 {
            let r#ref = array.get_as_ref(1);
            array.set(1, 1); // avoid destruction of the extracted ref
            array.destroy_deep();
            array.init_from_ref(r#ref);
            array.update_parent(); // Throws
        }
    }
}
