//! Inserting into and deleting from the index tree: `do_insert`,
//! `leaf_insert`, the node split helpers, `do_delete` and `erase_string`.

use super::find::{col_ref, find_end_of_unsorted, find_start_of_unsorted};
use super::*;
use crate::db::{p_uint, LocalString};

/// `Array::lower_bound_int(value)`: the first index whose element is
/// `>= value` (the array is sorted).
pub(super) unsafe fn lower_bound_int(a: ArrayPtr, value: i64) -> usize {
    let data = a.data();
    let width = a.width() as usize;
    let mut first = 0usize;
    let mut len = a.size();
    while len > 0 {
        let half = len >> 1;
        let mid = first + half;
        if get_direct(data, width, mid) < value {
            first = mid + 1;
            len = len - half - 1;
        } else {
            len = half;
        }
    }
    first
}

#[inline]
unsafe fn full_word(this: *const StringIndex) -> bool {
    (*this).col.full_word
}

// ---------------------------------------------------------------------------
// Lists of object keys
// ---------------------------------------------------------------------------

/// `void StringIndex::insert_with_offset(ObjKey, StringData index_data, const
/// Mixed&, size_t offset)`
#[export_name = "_ZN5realm11StringIndex18insert_with_offsetENS_6ObjKeyENS_10StringDataERKNS_5MixedEm"]
pub unsafe extern "C-unwind" fn insert_with_offset(this: *mut StringIndex, obj_key: i64, index_data: StringData, value: *const Mixed, offset: usize) {
    // Create 4 byte index key
    let key = create_key_at(index_data, offset);
    tree_insert(this, obj_key, key, offset, index_data, value); // Throws
}

/// `void StringIndex::insert_to_existing_list_at_lower(ObjKey, Mixed,
/// IntegerColumn&, const IntegerColumnIterator& lower)`
#[export_name = "_ZN5realm11StringIndex32insert_to_existing_list_at_lowerENS_6ObjKeyENS_5MixedERNS_13IntegerColumnERKNS_21IntegerColumnIteratorE"]
pub unsafe extern "C-unwind" fn insert_to_existing_list_at_lower(this: *mut StringIndex, key: i64, value: Mixed, list: *mut u8, lower: *const ColIter) {
    let lower = *lower;
    let l = col_ref(list);
    // At this point there exists duplicates of this value, we need to
    // insert value beside it's duplicates so that rows are also sorted
    // in ascending order.
    let upper = if full_word(this) {
        ColIter { tree: list, pos: l.size() }
    } else {
        let slc: ClusterColumn = (*this).col;
        find_end_of_unsorted(&slc, &value, list, lower)
    };
    // find insert position (the list has to be kept in sorted order)
    // In most cases the refs will be added to the end. So we test for that
    // first to see if we can avoid the binary search for insert position
    let last_key_value = col_at(&l, upper.pos.wrapping_sub(1));
    if key >= last_key_value {
        l.insert(upper.pos, key);
    } else {
        // insert into the group of duplicates, keeping object keys sorted
        // (std::lower_bound(lower, upper, key.value))
        let mut first = lower.pos;
        let mut len = upper.pos.wrapping_sub(lower.pos) as isize;
        while len > 0 {
            let half = len >> 1;
            let mid = first + half as usize;
            if col_at(&l, mid) < key {
                first = mid + 1;
                len = len - half - 1;
            } else {
                len = half;
            }
        }
        if col_at(&l, first) != key {
            l.insert(first, key);
        }
    }
}

/// `void StringIndex::insert_to_existing_list(ObjKey, Mixed, IntegerColumn&)`
#[export_name = "_ZN5realm11StringIndex23insert_to_existing_listENS_6ObjKeyENS_5MixedERNS_13IntegerColumnE"]
pub unsafe extern "C-unwind" fn insert_to_existing_list(this: *mut StringIndex, key: i64, value: Mixed, list: *mut u8) {
    let slc: ClusterColumn = (*this).col;
    let l = col_ref(list);
    let it_end = l.size();
    let lower = find_start_of_unsorted(&slc, &value, list);

    if lower.pos == it_end {
        // Not found and everything is less, just append it to the end.
        l.insert(usize::MAX, key);
    } else {
        let lower_key = col_at(&l, lower.pos);
        let lower_value = get_value_of(this, lower_key);

        if !mixed_eq(&lower_value, &value) {
            l.insert(lower.pos, key);
        } else {
            // At this point there exists duplicates of this value, we need to
            // insert value beside it's duplicates so that rows are also sorted
            // in ascending order.
            insert_to_existing_list_at_lower(this, key, value, list, &lower);
        }
    }
}

/// `void StringIndex::insert_row_list(size_t ref, size_t offset, StringData)`
#[export_name = "_ZN5realm11StringIndex15insert_row_listEmmNS_10StringDataE"]
pub unsafe extern "C-unwind" fn insert_row_list(this: *mut StringIndex, r: usize, offset: usize, index_data: StringData) {
    // Create 4 byte index key
    let key = create_key_at(index_data, offset);

    // Get subnode table
    let a = si_array(this);
    local_array!(values, alloc_of(a));
    get_child(a, 0, values);

    let ins_pos = lower_bound_int(values, key as i64);
    if ins_pos == values.size() {
        // When key is outside current range, we can just add it
        values.add(key as i64);
        a.add(r as i64);
        return;
    }

    // If key is not present we add it at the correct location
    values.insert(ins_pos, key as i64);
    a.insert(ins_pos + 1, r as i64);
}

// ---------------------------------------------------------------------------
// Inner nodes
// ---------------------------------------------------------------------------

/// `void StringIndex::new_node(const NodeChange&)`
#[export_name = "_ZN5realm11StringIndex8new_nodeERKNS0_10NodeChangeE"]
pub unsafe extern "C-unwind" fn new_node(this: *mut StringIndex, nc: *const NodeChange) {
    let nc = *nc;
    let mut new_node = LocalIndex::new_inner(si_alloc(this));
    let nn = new_node.ptr();
    match nc.ty {
        CHANGE_INSERT_BEFORE => {
            node_add_key(nn, nc.ref1);
            node_add_key(nn, si_get_ref(this));
        }
        CHANGE_INSERT_AFTER => {
            node_add_key(nn, si_get_ref(this));
            node_add_key(nn, nc.ref1);
        }
        CHANGE_SPLIT => {
            node_add_key(nn, nc.ref1);
            node_add_key(nn, nc.ref2);
        }
        _ => {}
    }
    let a = si_array(this);
    a.init_from_ref(si_get_ref(nn));
    a.update_parent();
}

/// `void StringIndex::TreeInsert(ObjKey, key_type, size_t offset, StringData,
/// const Mixed&)`
#[export_name = "_ZN5realm11StringIndex10TreeInsertENS_6ObjKeyEimNS_10StringDataERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn tree_insert(this: *mut StringIndex, obj_key: i64, key: i32, offset: usize, index_data: StringData, value: *const Mixed) {
    let nc = do_insert(this, obj_key, key, offset, index_data, value);
    if nc.ty != CHANGE_NONE {
        new_node(this, &nc);
    }
}

/// `NodeChange StringIndex::do_insert(ObjKey, key_type, size_t offset,
/// StringData, const Mixed&)`
#[export_name = "_ZN5realm11StringIndex9do_insertENS_6ObjKeyEimNS_10StringDataERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn do_insert(
    this: *mut StringIndex,
    obj_key: i64,
    key: i32,
    offset: usize,
    index_data: StringData,
    value: *const Mixed,
) -> NodeChange {
    let a = si_array(this);
    let alloc = alloc_of(a);
    if array_is_inner(a) {
        // Get subnode table
        local_array!(keys, alloc);
        get_child(a, 0, keys);

        // Find the subnode containing the item
        let mut node_ndx = lower_bound_int(keys, key as i64);
        if node_ndx == keys.size() {
            // node can never be empty, so try to fit in last item
            node_ndx = keys.size() - 1;
        }

        // Get sublist
        let mut refs_ndx = node_ndx + 1; // first entry in refs points to offsets
        let r = a.get_as_ref(refs_ndx);
        let mut target = LocalIndex::attach(r, as_parent(a), refs_ndx, &(*this).col, alloc);

        // Insert item
        let nc = do_insert(target.ptr(), obj_key, key, offset, index_data, value);
        if nc.ty == CHANGE_NONE {
            // update keys
            let last_key = get_last_key(target.ptr());
            keys.set(node_ndx, last_key as i64);
            return NodeChange::none(); // no new nodes
        }

        if nc.ty == CHANGE_INSERT_AFTER {
            node_ndx += 1;
            refs_ndx += 1;
        }

        // If there is room, just update node directly
        if keys.size() < REALM_MAX_BPNODE_SIZE {
            if nc.ty == CHANGE_SPLIT {
                node_insert_split(this, node_ndx, nc.ref2);
            } else {
                node_insert(this, node_ndx, nc.ref1); // ::INSERT_BEFORE/AFTER
            }
            return NodeChange::none();
        }

        // Else create new node
        let mut new_node = LocalIndex::new_inner(alloc);
        let nn = new_node.ptr();
        if nc.ty == CHANGE_SPLIT {
            // update offset for left node
            let last_key = get_last_key(target.ptr());
            keys.set(node_ndx, last_key as i64);

            node_add_key(nn, nc.ref2);
            node_ndx += 1;
            refs_ndx += 1;
        } else {
            node_add_key(nn, nc.ref1);
        }

        match node_ndx {
            0 => {
                // insert before
                NodeChange::new(CHANGE_INSERT_BEFORE, si_get_ref(nn), 0)
            }
            REALM_MAX_BPNODE_SIZE => {
                // insert after
                if nc.ty == CHANGE_SPLIT {
                    return NodeChange::new(CHANGE_SPLIT, si_get_ref(this), si_get_ref(nn));
                }
                NodeChange::new(CHANGE_INSERT_AFTER, si_get_ref(nn), 0)
            }
            _ => {
                // split
                // Move items after split to new node
                let len = a.size();
                for i in refs_ndx..len {
                    let ref_i = a.get_as_ref(i);
                    node_add_key(nn, ref_i);
                }
                keys.truncate(node_ndx);
                a.truncate(refs_ndx);
                NodeChange::new(CHANGE_SPLIT, si_get_ref(this), si_get_ref(nn))
            }
        }
    } else {
        // Is there room in the list?
        local_array!(old_keys, alloc);
        get_child(a, 0, old_keys);
        let old_offsets_size = old_keys.size();

        let noextend = old_offsets_size >= REALM_MAX_BPNODE_SIZE;

        // See if we can fit entry into current leaf
        // Works if there is room or it can join existing entries
        if leaf_insert(this, obj_key, key, offset, index_data, value, noextend as i32) {
            return NodeChange::none();
        }

        // Create new list for item (a leaf)
        let mut new_list = LocalIndex::new_leaf(&(*this).col, alloc);
        let nl = new_list.ptr();

        leaf_insert(nl, obj_key, key, offset, index_data, value, 0);

        let ndx = lower_bound_int(old_keys, key as i64);

        // insert before
        if ndx == 0 {
            return NodeChange::new(CHANGE_INSERT_BEFORE, si_get_ref(nl), 0);
        }

        // insert after
        if ndx == old_offsets_size {
            return NodeChange::new(CHANGE_INSERT_AFTER, si_get_ref(nl), 0);
        }

        // split
        let nla = si_array(nl);
        local_array!(new_keys, alloc);
        get_child(nla, 0, new_keys);
        // Move items after split to new list
        for i in ndx..old_offsets_size {
            let v2 = old_keys.get(i);
            let v3 = a.get(i + 1);

            new_keys.add(v2);
            nla.add(v3);
        }
        old_keys.truncate(ndx);
        a.truncate(ndx + 1);

        NodeChange::new(CHANGE_SPLIT, si_get_ref(this), si_get_ref(nl))
    }
}

/// `void StringIndex::node_insert_split(size_t ndx, size_t new_ref)`
#[export_name = "_ZN5realm11StringIndex17node_insert_splitEmm"]
pub unsafe extern "C-unwind" fn node_insert_split(this: *mut StringIndex, ndx: usize, new_ref: usize) {
    let a = si_array(this);
    let alloc = alloc_of(a);
    local_array!(offsets, alloc);
    get_child(a, 0, offsets);

    // Get sublists
    let refs_ndx = ndx + 1; // first entry in refs points to offsets
    let orig_ref = a.get_as_ref(refs_ndx);
    let mut orig_col = LocalIndex::attach(orig_ref, as_parent(a), refs_ndx, &(*this).col, alloc);
    let mut new_col = LocalIndex::attach(new_ref, null_mut(), 0, &(*this).col, alloc);

    // Update original key
    let last_key = get_last_key(orig_col.ptr());
    offsets.set(ndx, last_key as i64);

    // Insert new ref
    let new_key = get_last_key(new_col.ptr());
    offsets.insert(ndx + 1, new_key as i64);
    a.insert(ndx + 2, new_ref as i64);
}

/// `void StringIndex::node_insert(size_t ndx, size_t ref)`
#[export_name = "_ZN5realm11StringIndex11node_insertEmm"]
pub unsafe extern "C-unwind" fn node_insert(this: *mut StringIndex, ndx: usize, r: usize) {
    let a = si_array(this);
    let alloc = alloc_of(a);
    local_array!(offsets, alloc);
    get_child(a, 0, offsets);

    let mut col = LocalIndex::attach(r, null_mut(), 0, &(*this).col, alloc);
    let last_key = get_last_key(col.ptr());

    offsets.insert(ndx, last_key as i64);
    a.insert(ndx + 1, r as i64);
}

/// `void StringIndex::node_add_key(ref_type)`
#[export_name = "_ZN5realm11StringIndex12node_add_keyEm"]
pub unsafe extern "C-unwind" fn node_add_key(this: *mut StringIndex, r: usize) {
    let a = si_array(this);
    let alloc = alloc_of(a);
    local_array!(offsets, alloc);
    get_child(a, 0, offsets);

    local_array!(new_top, alloc);
    local_array!(new_offsets, alloc);
    new_top.init_from_ref(r);
    new_offsets.init_from_ref(new_top.get_as_ref(0));

    let key = array_back(new_offsets);
    offsets.add(key);
    a.add(r as i64);
}

// ---------------------------------------------------------------------------
// Leaves
// ---------------------------------------------------------------------------

/// `throw LogicError(ErrorCodes::LimitExceeded, util::format("String of
/// length %1 exceeds maximum string length of %2.", len, max))`
#[cold]
unsafe fn throw_limit_exceeded(len: usize) -> ! {
    use crate::exceptions::LogicError as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let pe = crate::cxx::PendingException::new(L::Exception_SIZE);
    let mut msg = LocalString::format(
        c"String of length %1 exceeds maximum string length of %2.",
        &[p_uint(len as u64), p_uint(S_MAX_OFFSET as u64)],
    );
    let m = msg.bytes();
    crate::exceptions::logic_error_c1(pe.ptr(), crate::error_codes::code::LimitExceeded, m.len(), m.as_ptr());
    msg.destroy();
    pe.throw(T::TI.as_ptr().cast(), d1)
}

/// A two-element sorted list of object keys (`Array row_list(alloc);
/// row_list.create(type_Normal); add; add`), returning its ref.
unsafe fn make_row_list(alloc: *const u8, first: i64, second: i64) -> usize {
    local_array!(row_list, alloc);
    row_list.create(TYPE_NORMAL, false); // Throws
    row_list.add(first);
    row_list.add(second);
    row_list.r#ref()
}

/// `bool StringIndex::leaf_insert(ObjKey, key_type, size_t offset,
/// StringData, const Mixed&, bool noextend)`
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
    let noextend = noextend as u8 != 0;
    let value = &*value;
    if offset >= S_MAX_OFFSET && full_word(this) {
        let len = if mixed_is_null(value) { 0 } else { value.w[1] as usize };
        throw_limit_exceeded(len);
    }
    let a = si_array(this);
    let alloc = alloc_of(a);
    let ins_pos_refs; // first entry in refs points to offsets

    {
        // Get subnode table
        local_array!(keys, alloc);
        get_child(a, 0, keys);

        // If we are keeping the complete string in the index
        // we want to know if this is the last part
        let is_at_string_end = offset + 4 >= index_data.size;

        let ins_pos = lower_bound_int(keys, key as i64);
        ins_pos_refs = ins_pos + 1; // first entry in refs points to offsets

        if ins_pos == keys.size() {
            if noextend {
                return false;
            }

            // When key is outside current range, we can just add it
            keys.add(key as i64);
            if !full_word(this) || is_at_string_end {
                let shifted = ((obj_key as u64) << 1).wrapping_add(1) as i64; // shift to indicate literal
                a.add(shifted);
            } else {
                // create subindex for rest of string
                let mut subindex = LocalIndex::new_leaf(&(*this).col, alloc);
                insert_with_offset(subindex.ptr(), obj_key, index_data, value, offset + 4);
                a.add(si_get_ref(subindex.ptr()) as i64);
            }
            return true;
        }

        let k = keys.get(ins_pos) as i32;

        // If key is not present we add it at the correct location
        if k != key {
            if noextend {
                return false;
            }

            keys.insert(ins_pos, key as i64);
            if !full_word(this) || is_at_string_end {
                let shifted = ((obj_key as u64) << 1).wrapping_add(1) as i64; // shift to indicate literal
                a.insert(ins_pos_refs, shifted);
            } else {
                // create subindex for rest of string
                let mut subindex = LocalIndex::new_leaf(&(*this).col, alloc);
                insert_with_offset(subindex.ptr(), obj_key, index_data, value, offset + 4);
                a.insert(ins_pos_refs, si_get_ref(subindex.ptr()) as i64);
            }
            return true;
        }
    }

    // This leaf already has a slot for for the key

    let slot_value = a.get(ins_pos_refs) as u64;
    let suboffset = offset + S_INDEX_KEY_LENGTH;

    // Single match (lowest bit set indicates literal row_ndx)
    if slot_value & 1 != 0 {
        let obj_key2 = (slot_value >> 1) as i64;
        let v2 = if full_word(this) {
            mixed_from_sd(reconstruct_string(offset, key, index_data))
        } else {
            get_value_of(this, obj_key2)
        };
        if mixed_eq(&v2, value) {
            if obj_key != obj_key2 {
                // Strings are equal but this is not a list.
                // Create a list and add both rows.

                // convert to list (in sorted order)
                let (lo, hi) = if obj_key < obj_key2 { (obj_key, obj_key2) } else { (obj_key2, obj_key) };
                let r = make_row_list(alloc, lo, hi);
                a.set(ins_pos_refs, r as i64);
            }
        } else {
            let mut buffer = [0u8; 16];
            let index_data_2 = super::index_data(&v2, &mut buffer);
            if sd_eq(index_data, index_data_2) || suboffset > S_MAX_OFFSET {
                // These strings have the same prefix up to this point but we
                // don't want to recurse further, create a list in sorted order.
                let row_ndx_first = mixed_compare(value, &v2) < 0;
                let (lo, hi) = if row_ndx_first { (obj_key, obj_key2) } else { (obj_key2, obj_key) };
                let r = make_row_list(alloc, lo, hi);
                a.set(ins_pos_refs, r as i64);
            } else {
                // These strings have the same prefix up to this point but they
                // are actually not equal. Extend the tree recursivly until the
                // prefix of these strings is different.
                let mut subindex = LocalIndex::new_leaf(&(*this).col, alloc);
                insert_with_offset(subindex.ptr(), obj_key2, index_data_2, &v2, suboffset);
                insert_with_offset(subindex.ptr(), obj_key, index_data, value, suboffset);
                // Join the string of SubIndices to the current position of m_array
                a.set(ins_pos_refs, si_get_ref(subindex.ptr()) as i64);
            }
        }
        return true;
    }

    // If there already is a list of matches, we see if we fit there
    // or it has to be split into a subindex
    let r = slot_value as usize;
    let header = translate_ref(alloc, r);
    if !context_flag_from_header(header) {
        int_col!(sub, alloc, r); // Throws
        sub.set_parent(as_parent(a), ins_pos_refs);

        let mut lower = ColIter { tree: sub.raw(), pos: sub.size() };

        let mut value_exists_in_list = false;
        if full_word(this) {
            lower.pos = 0;
            value_exists_in_list = sd_eq(reconstruct_string(offset, key, index_data), mixed_get_string(value));
        } else {
            let slc: ClusterColumn = (*this).col;
            let it_end = lower;
            lower = find_start_of_unsorted(&slc, value, sub.raw());

            if lower.pos != it_end.pos {
                let lower_value = get_value_of(this, col_at(&sub, lower.pos));
                if mixed_eq(&lower_value, value) {
                    value_exists_in_list = true;
                }
            }
        }

        // If we found the value in this list, add the duplicate to the list.
        if value_exists_in_list {
            insert_to_existing_list_at_lower(this, obj_key, *value, sub.raw(), &lower);
        } else {
            // If the list only stores duplicates we are free to branch and
            // and create a sub index with this existing list as one of the
            // leafs, but if the list doesn't only contain duplicates we
            // must respect that we store a common key prefix up to this
            // point and insert into the existing list.
            let key_of_any_dup = sub.get(0);
            let mut buffer = [0u8; 16];
            // `get(key_of_any_dup)` is a temporary that lives to the end of
            // the full expression; its index data points into `buffer` or
            // into the database, not into the Mixed itself.
            let index_data_2 = if full_word(this) {
                reconstruct_string(offset, key, index_data)
            } else {
                let tmp = get_value_of(this, key_of_any_dup);
                super::index_data(&tmp, &mut buffer)
            };
            if sd_eq(index_data, index_data_2) || suboffset > S_MAX_OFFSET {
                insert_to_existing_list(this, obj_key, *value, sub.raw());
            } else {
                // The buffer is needed for when this is an integer index.
                let mut subindex = LocalIndex::new_leaf(&(*this).col, alloc);
                insert_row_list(subindex.ptr(), sub.get_ref(), suboffset, index_data_2);
                insert_with_offset(subindex.ptr(), obj_key, index_data, value, suboffset);
                a.set(ins_pos_refs, si_get_ref(subindex.ptr()) as i64);
            }
        }
        return true;
    }

    // The key matches, but there is a subindex here so go down a level in the tree.
    let mut subindex = LocalIndex::attach(r, as_parent(a), ins_pos_refs, &(*this).col, alloc);
    insert_with_offset(subindex.ptr(), obj_key, index_data, value, suboffset);

    true
}

// ---------------------------------------------------------------------------
// Deletion
// ---------------------------------------------------------------------------

/// `void StringIndex::do_delete(ObjKey, StringData index_data, size_t offset)`
#[export_name = "_ZN5realm11StringIndex9do_deleteENS_6ObjKeyENS_10StringDataEm"]
pub unsafe extern "C-unwind" fn do_delete(this: *mut StringIndex, obj_key: i64, index_data: StringData, offset: usize) {
    let a = si_array(this);
    let alloc = alloc_of(a);
    local_array!(values, alloc);
    get_child(a, 0, values);

    // Create 4 byte index key
    let key = create_key_at(index_data, offset);

    let pos = lower_bound_int(values, key as i64);
    let pos_refs = pos + 1; // first entry in refs points to offsets

    if array_is_inner(a) {
        let r = a.get_as_ref(pos_refs);
        let mut node = LocalIndex::attach(r, as_parent(a), pos_refs, &(*this).col, alloc);
        do_delete(node.ptr(), obj_key, index_data, offset);

        // Update the ref
        if is_empty(node.ptr()) {
            values.erase(pos);
            a.erase(pos_refs);
            si_destroy(node.ptr());
        } else {
            let max_val = get_last_key(node.ptr());
            if max_val != values.get(pos) as i32 {
                values.set(pos, max_val as i64);
            }
        }
    } else {
        let r = a.get(pos_refs) as u64;
        if r & 1 != 0 {
            values.erase(pos);
            a.erase(pos_refs);
        } else {
            // A real ref either points to a list or a subindex
            let header = translate_ref(alloc, r as usize);
            if context_flag_from_header(header) {
                let mut subindex = LocalIndex::attach(r as usize, as_parent(a), pos_refs, &(*this).col, alloc);
                do_delete(subindex.ptr(), obj_key, index_data, offset + S_INDEX_KEY_LENGTH);

                if is_empty(subindex.ptr()) {
                    values.erase(pos);
                    a.erase(pos_refs);
                    si_destroy(subindex.ptr());
                }
            } else {
                int_col!(sub, alloc, r as usize); // Throws
                sub.set_parent(as_parent(a), pos_refs);
                let rr = sub.find_first(obj_key).unwrap_or(usize::MAX);
                let sub_size = sub.size(); // Slow
                sub.erase(rr);

                if sub_size == 1 {
                    values.erase(pos);
                    a.erase(pos_refs);
                    sub.destroy();
                }
            }
        }
    }
}

/// `void StringIndex::erase_string(ObjKey, StringData)`
#[export_name = "_ZN5realm11StringIndex12erase_stringENS_6ObjKeyENS_10StringDataE"]
pub unsafe extern "C-unwind" fn erase_string(this: *mut StringIndex, key: i64, value: StringData) {
    do_delete(this, key, value, 0);

    // Collapse top nodes with single item
    let a = si_array(this);
    while array_is_inner(a) {
        if a.size() > 2 {
            break;
        }

        let r = a.get_as_ref(1);
        a.set(1, 1); // avoid destruction of the extracted ref
        a.destroy_deep();
        a.init_from_ref(r);
        a.update_parent();
    }
}

/// `col_ref` re-export for the fulltext paths.
#[allow(unused_imports)]
pub(super) use super::find::col_ref as list_ref;
