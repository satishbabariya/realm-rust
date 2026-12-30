//! The entry points that pick a path by index kind (plain, list of strings,
//! full text): `insert`, `set`, `erase`, `erase_list`, the bulk inserts, and
//! the full-text search.

use crate::cluster::leaf::Leaf;
use core::mem::MaybeUninit;

use super::find::{index_string_find_all_prefix, local_key_set, si_find_all_no_copy, FindRes};
use super::modify::{erase_string, insert_with_offset};
use super::*;
use crate::bplustree::TreeRef;
use crate::bplustree::base_init_from_ref as bptree_base_init_from_ref;
use crate::bpt::{with_tree, Tree};
use crate::collection_parent::elem::StrE;
use crate::error_codes::code;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::lst::Lst;
use crate::throw::{throw, throw_invalid_argument, Class};
use crate::tokenizer::{all_tokens, SearchTokens};

/// `Mixed m(word); insert_with_offset(key, m.get_index_data(buffer), m, 0)`
///
/// # Safety
/// `this` must be attached, and no one else may use its nodes.
unsafe fn insert_word(this: *mut StringIndex, key: i64, word: &[u8]) {
    // SAFETY: same contract. The word is its own index data.
    unsafe { insert_with_offset(this, key, string_data(Some(word)), &Value::from_string(Some(word)).0, 0) } // Throws
}

// ---------------------------------------------------------------------------
// insert / set / erase
// ---------------------------------------------------------------------------

/// `void StringIndex::insert(ObjKey, const Mixed&)`
///
/// # Safety
/// `this` must be attached, and no one else may use its nodes. `value` must be readable.
pub unsafe extern "C-unwind" fn insert(this: *mut StringIndex, key: i64, value: *const Mixed) {
    // SAFETY: same contract. A string in the database has a byte after it.
    unsafe {
        let string = Value::new(*value);
        if (*this).column.tokenize {
            if let Some(text) = string.string() {
                for word in all_tokens(text) {
                    insert_word(this, key, &word); // Throws
                }
            }
        } else {
            let mut buffer = [0; 16];
            insert_with_offset(this, key, string_data(string.index_data(&mut buffer)), value, 0); // Throws
        }
    }
}

/// `void StringIndex::set(ObjKey, const Mixed& new_value)`
///
/// # Safety
/// As for [`insert`]. The object must have the old value.
pub unsafe extern "C-unwind" fn set(this: *mut StringIndex, key: i64, new_value: *const Mixed) {
    // SAFETY: same contract. The sets stay in place. A string in the database has a byte after
    // it.
    unsafe {
        let new_string = Value::new(*new_value);
        let old_value = (*this).column.value(key); // Throws
        let mut buffer = [0; 16];

        if (*this).column.tokenize {
            let old_string = old_value.index_data(&mut buffer).filter(|s| !s.is_empty());
            let old_words = all_tokens(old_string.unwrap_or_default());
            let new_words = all_tokens(new_string.string().unwrap_or_default());

            // Do a diff, deleting words no longer present and
            // inserting new words
            let mut old = old_words.iter().map(Vec::as_slice).peekable();
            let mut new = new_words.iter().map(Vec::as_slice).peekable();
            loop {
                match (old.peek(), new.peek()) {
                    (Some(a), Some(b)) if a == b => {
                        old.next();
                        new.next();
                    }
                    (Some(a), b) if b.is_none_or(|b| a < b) => {
                        erase_string(this, key, string_data(Some(a))); // Throws
                        old.next();
                    }
                    (_, Some(b)) => {
                        insert_word(this, key, b); // Throws
                        new.next();
                    }
                    _ => break,
                }
            }
        } else if new_string != old_value {
            // We must erase this row first because erase uses find_first which
            // might find the duplicate if we insert before erasing.
            erase(this, key); // Throws
            insert_with_offset(this, key, string_data(new_string.index_data(&mut buffer)), new_value, 0); // Throws
        }
    }
}

/// `void StringIndex::erase(ObjKey)`
///
/// # Safety
/// `this` must be attached and have the object's value, and no one else may use its nodes.
pub unsafe extern "C-unwind" fn erase(this: *mut StringIndex, key: i64) {
    // SAFETY: same contract. The set and the list stay in place. A string in the database has a
    // byte after it.
    unsafe {
        let column = (*this).column;
        let mut buffer = [0; 16];
        if column.tokenize {
            // This is a full text index
            let value = column.value(key); // Throws
            let text = value.index_data(&mut buffer).unwrap_or_default();
            for word in all_tokens(text) {
                erase_string(this, key, string_data(Some(&word))); // Throws
            }
        } else if column.full_word {
            // This is a list (of strings)
            erase_list(this, key, &column.list(key)); // Throws
        } else {
            let value = column.value(key); // Throws
            erase_string(this, key, string_data(value.index_data(&mut buffer))); // Throws
        }
    }
}

/// `void StringIndex::erase_list(ObjKey, const Lst<String>&)`
///
/// # Safety
/// As for [`erase`]. The index must have the strings of the list.
pub unsafe extern "C-unwind" fn erase_list(this: *mut StringIndex, key: i64, list: &Lst<StrE>) {
    let mut strings = LocalVec::<Option<&[u8]>>::new();
    // SAFETY: same contract.
    unsafe {
        strings.0.reserve(list.len()); // Throws
        let mut ndx = 0;
        while ndx < list.len() {
            strings.push(list.get(ndx).as_bytes()); // Throws
            ndx += 1;
        }

        // std::sort then std::unique: equal elements have equal bytes, and only
        // the bytes reach erase_string, so neither stability nor which duplicate
        // survives is observable.
        strings.sort_unstable();
        for equal in strings.chunk_by(|a, b| a == b) {
            erase_string(this, key, string_data(equal[0])); // Throws
        }
    }
}

// ---------------------------------------------------------------------------
// Bulk inserts
// ---------------------------------------------------------------------------

/// The keys of the values in a cluster.
///
/// # Safety
/// `keys` must be null, or an attached `ArrayUnsigned` with `num_values` elements which does not
/// change while the result is used.
unsafe fn cluster_keys(keys: *const u8, key_offset: u64, num_values: usize) -> impl Iterator<Item = (usize, i64)> {
    (0..num_values).map(move |ndx| {
        let key = if keys.is_null() {
            ndx as u64
        } else {
            // SAFETY: same contract.
            unsafe { crate::array_unsigned::get(keys.cast_mut(), ndx) }
        };
        (ndx, key.wrapping_add(key_offset) as i64)
    })
}

/// `void StringIndex::insert_bulk(const ArrayUnsigned* keys, uint64_t
/// key_offset, size_t num_values, ArrayPayload& values)`
///
/// # Safety
/// `this` must be attached, and no one else may use its nodes. `keys` must be null or an attached
/// array. It and `values` must have `num_values` elements.
pub(crate) unsafe fn insert_bulk(
    this: *mut StringIndex,
    keys: *const u8,
    key_offset: u64,
    num_values: usize,
    values: Leaf<'_>,
) {
    // SAFETY: same contract.
    unsafe {
        for (ndx, key) in cluster_keys(keys, key_offset, num_values) {
            insert(this, key, &values.get_any(ndx)); // Throws
        }
    }
}

/// `void StringIndex::insert_bulk_list(const ArrayUnsigned* keys, uint64_t
/// key_offset, size_t num_values, ArrayInteger& ref_array)`
///
/// # Safety
/// As for [`insert_bulk`]. The elements of `refs` must be null or refs of string lists.
pub(crate) unsafe fn insert_bulk_list(
    this: *mut StringIndex,
    keys: *const u8,
    key_offset: u64,
    num_values: usize,
    refs: ArrayPtr,
) {
    // SAFETY: same contract. The tree has the size of its storage, and stays in place.
    unsafe {
        for (ndx, key) in cluster_keys(keys, key_offset, num_values) {
            let r = refs.get(ndx) as usize;
            if r == 0 {
                continue;
            }
            let attach = |tree: TreeRef<'_>| bptree_base_init_from_ref(tree, r);
            with_tree(refs.alloc_ptr(), attach, |strings: Tree<'_, StrE>| {
                strings.for_all(|string| {
                    insert(this, key, &Value::from_string(string.as_bytes()).0); // Throws
                    true
                })
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Full-text search
// ---------------------------------------------------------------------------

/// `intersect(result, keys)`: keeps only the keys that are also in `keys`, which are in
/// order. If there are none yet, it takes them all. They should be `num_keys`.
fn intersect(result: &mut StdVec<i64>, num_keys: usize, mut keys: impl Iterator<Item = i64>) {
    if result.is_empty() {
        result.reserve(num_keys); // Throws
        keys.for_each(|key| result.push(key)); // Throws
        return;
    }
    let mut key = keys.next();
    retain(result, |old| {
        while key.is_some_and(|key| key < old) {
            key = keys.next(); // ignore new matches
        }
        key == Some(old)
    });
}

/// Removes the keys that are also in `keys`, which are in order.
fn subtract(result: &mut StdVec<i64>, mut keys: impl Iterator<Item = i64>) {
    let mut key = keys.next();
    retain(result, |old| {
        while key.is_some_and(|key| key < old) {
            key = keys.next();
        }
        key != Some(old)
    });
}

/// Keeps the elements for which `keep` returns true.
fn retain(result: &mut StdVec<i64>, mut keep: impl FnMut(i64) -> bool) {
    let mut len = 0;
    let elements = result.as_mut_slice();
    for ndx in 0..elements.len() {
        if keep(elements[ndx]) {
            elements[len] = elements[ndx];
            len += 1;
        }
    }
    result.truncate(len);
}

/// `throw IllegalOperation("Exclude by prefix is not implemented")`
#[cold]
fn throw_exclude_by_prefix() -> ! {
    let message = b"Exclude by prefix is not implemented";
    throw(Class::IllegalOperation, code::IllegalOperation, message)
}

/// `void StringIndex::find_all_fulltext(std::vector<ObjKey>&, StringData) const`
///
/// # Safety
/// `this` must be an attached full-text index. `result` must be constructed. `value` must be
/// readable, and have a readable byte after it.
pub unsafe fn find_all_fulltext(
    this: *const StringIndex,
    result: *mut StdVec<i64>,
    value: StringData,
) {
    // SAFETY: same contract. The sets stay in place, and are constructed when the function
    // returns. The lists are attached, and stay in place too.
    unsafe {
        let index = &*this;
        let result = &mut *result;
        let find_token = |token: &[u8], found: &mut InternalFindResult| {
            si_find_all_no_copy(index, Value::from_string(Some(token)).0, found)
        };
        let mut found = InternalFindResult::default();

        let SearchTokens { includes, excludes } = SearchTokens::parse(value.as_bytes().unwrap_or_default())
            .unwrap_or_else(|message| throw_invalid_argument(message.as_bytes())); // Throws

        if includes.is_empty() {
            if excludes.is_empty() {
                throw_invalid_argument(b"Missing search token");
            }
            let all_keys = index.column.all_keys(); // Throws
            result.free();
            *result = all_keys;
        }
        for token in &includes {
            if let Some(prefix) = token.strip_suffix(b"*") {
                let mut keys = MaybeUninit::uninit();
                let keys = local_key_set(&mut keys);
                let header = index.array.header();
                index_string_find_all_prefix(index.array.0, keys.as_mut_ptr(), string_data(Some(prefix)), header);
                intersect(result, keys.tree().len(), keys.tree().iter().copied()); // Throws
            } else {
                match find_token(token, &mut found) {
                    FindRes::NotFound => result.clear(),
                    FindRes::Column => {
                        // The size is that of the range that was found, but this takes the whole
                        // column, as in the C++.
                        int_col!(keys, index.alloc(), found.payload as usize);
                        let num_keys = found.end_ndx.wrapping_sub(found.start_ndx);
                        intersect(result, num_keys, KeyList::new(keys.raw()).iter()); // Throws
                    }
                    FindRes::Single => {
                        // merge in single res
                        let keep = result.is_empty() || result.as_slice().binary_search(&found.payload).is_ok();
                        result.clear();
                        if keep {
                            result.push(found.payload); // Throws
                        }
                    }
                }
            }
            if result.is_empty() {
                return;
            }
        }

        for token in &excludes {
            if token.ends_with(b"*") {
                throw_exclude_by_prefix();
            }
            if result.is_empty() {
                return;
            }
            match find_token(token, &mut found) {
                FindRes::NotFound => {} // Nothing to exclude
                FindRes::Column => {
                    int_col!(keys, index.alloc(), found.payload as usize);
                    let keys = KeyList::new(keys.raw());
                    subtract(result, (found.start_ndx..found.end_ndx).map(|ndx| keys.get(ndx)));
                }
                FindRes::Single => {
                    // exclude single res
                    if let Ok(ndx) = result.as_slice().binary_search(&found.payload) {
                        result.erase(ndx);
                    }
                }
            }
        }
    }
}
