//! The entry points that pick a path by index kind (plain, list of strings,
//! full text): `insert`, `set`, `erase`, `erase_list`, the bulk inserts, and
//! the full-text search.

use core::mem::MaybeUninit;

use super::column::LocalList;
use super::find::{index_string_find_all_prefix, local_key_set, si_find_all_no_copy, FindRes};
use super::modify::{erase_string, insert_with_offset};
use super::*;
use crate::bplustree::TreeRef;
use crate::abi::array::vtable_fn;
use crate::bplustree::base_init_from_ref as bptree_base_init_from_ref;
use crate::bpt::Tree;
use crate::collection_parent::elem::StrE;
use crate::cxx::{CxxObj, PendingException};
use crate::exceptions::{self, IllegalOperation};
use crate::libstdcxx::{LocalVec, StdString, StdVec};
use crate::lst;
use crate::rb_tree::{StringSet, TreeGuard};
use crate::tokenizer::{tokenizer_get_all_tokens, tokenizer_get_search_tokens, SearchTokens, Tokenizer, TokenizerPtr};

extern "C-unwind" {
    fn realm_rs_bpt_string_c1(this: *mut u8, alloc: *const u8);
    fn realm_rs_bpt_string_d1(this: *mut u8);
}

type LocalStringSet = MaybeUninit<StringSet>;

/// `tokenizer.reset(text); tokenizer.get_all_tokens()`. Null has no tokens.
///
/// # Safety
/// `storage` must stay in place for as long as the guard. `text` must have a readable byte
/// after it.
unsafe fn all_tokens(storage: &mut LocalStringSet, tokenizer: &mut Tokenizer, text: &[u8]) -> TreeGuard<StdString> {
    // SAFETY: same contract. The set is constructed when the function returns.
    unsafe {
        tokenizer.reset(text); // Throws
        TreeGuard::construct(storage.as_mut_ptr(), StdString::destroy, |out| {
            tokenizer_get_all_tokens(out, tokenizer); // Throws
        })
    }
}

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
#[export_name = "_ZN5realm11StringIndex6insertENS_6ObjKeyERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn insert(this: *mut StringIndex, key: i64, value: *const Mixed) {
    // SAFETY: same contract. A string in the database has a byte after it.
    unsafe {
        let string = Value::new(*value);
        if (*this).column.tokenize {
            if let Some(text) = string.string() {
                let mut words = MaybeUninit::uninit();
                let words = all_tokens(&mut words, &mut TokenizerPtr::get_instance(), text); // Throws
                for word in words.tree().iter() {
                    insert_word(this, key, word.as_bytes()); // Throws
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
#[export_name = "_ZN5realm11StringIndex3setENS_6ObjKeyERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn set(this: *mut StringIndex, key: i64, new_value: *const Mixed) {
    // SAFETY: same contract. The sets stay in place. A string in the database has a byte after
    // it.
    unsafe {
        let new_string = Value::new(*new_value);
        let old_value = (*this).column.value(key); // Throws
        let mut buffer = [0; 16];

        if (*this).column.tokenize {
            let mut tokenizer = TokenizerPtr::get_instance(); // Throws
            // Without a text the set is empty, and that takes no allocation.
            let mut tokens = |storage, text: Option<&[u8]>| match text {
                Some(text) => all_tokens(storage, &mut tokenizer, text), // Throws
                None => TreeGuard::new(storage.as_mut_ptr(), StdString::destroy),
            };
            let old_string = old_value.index_data(&mut buffer).filter(|s| !s.is_empty());
            let (mut old_words, mut new_words) = (MaybeUninit::uninit(), MaybeUninit::uninit());
            let old_words = tokens(&mut old_words, old_string); // Throws
            let new_words = tokens(&mut new_words, new_string.string()); // Throws

            // Do a diff, deleting words no longer present and
            // inserting new words
            let mut old = old_words.tree().iter().map(StdString::as_bytes).peekable();
            let mut new = new_words.tree().iter().map(StdString::as_bytes).peekable();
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
#[export_name = "_ZN5realm11StringIndex5eraseENS_6ObjKeyE"]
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
            let mut words = MaybeUninit::uninit();
            let words = all_tokens(&mut words, &mut TokenizerPtr::get_instance(), text); // Throws
            for word in words.tree().iter() {
                erase_string(this, key, string_data(Some(word.as_bytes()))); // Throws
            }
        } else if column.full_word {
            // This is a list (of strings)
            let mut list = LocalList::new();
            erase_list(this, key, column.list(key, &mut list).ptr()); // Throws
        } else {
            let value = column.value(key); // Throws
            erase_string(this, key, string_data(value.index_data(&mut buffer))); // Throws
        }
    }
}

/// `void StringIndex::erase_list(ObjKey, const Lst<String>&)`
///
/// # Safety
/// As for [`erase`]. `list` must be a constructed list, whose strings do not change here.
#[export_name = "_ZN5realm11StringIndex10erase_listENS_6ObjKeyERKNS_3LstINS_10StringDataEEE"]
pub unsafe extern "C-unwind" fn erase_list(this: *mut StringIndex, key: i64, list: *const u8) {
    let list = list.cast_mut();
    let mut strings = LocalVec::<Option<&[u8]>>::new();
    // SAFETY: same contract.
    unsafe {
        strings.0.reserve(lst::size::<StrE>(list)); // Throws
        let mut ndx = 0;
        while ndx < lst::size::<StrE>(list) {
            strings.push(lst::get::<StrE>(list, ndx).as_bytes()); // Throws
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
#[export_name = "_ZN5realm11StringIndex11insert_bulkEPKNS_13ArrayUnsignedEmmRNS_12ArrayPayloadE"]
pub unsafe extern "C-unwind" fn insert_bulk(
    this: *mut StringIndex,
    keys: *const u8,
    key_offset: u64,
    num_values: usize,
    values: *const u8,
) {
    /// `ArrayPayload::get_any(ndx)` (vtable slot 4).
    const PAYLOAD_GET_ANY: usize = 0x20;
    // SAFETY: same contract. The function pointer is that of the slot.
    unsafe {
        let get_any: unsafe extern "C-unwind" fn(*mut Mixed, *const u8, usize) -> *mut Mixed =
            vtable_fn(values, PAYLOAD_GET_ANY);
        for (ndx, key) in cluster_keys(keys, key_offset, num_values) {
            let mut value = Mixed::NULL;
            get_any(&mut value, values, ndx);
            insert(this, key, &value); // Throws
        }
    }
}

/// `void StringIndex::insert_bulk_list(const ArrayUnsigned* keys, uint64_t
/// key_offset, size_t num_values, ArrayInteger& ref_array)`
///
/// # Safety
/// As for [`insert_bulk`]. The elements of `ref_array` must be null or refs of string lists.
#[export_name = "_ZN5realm11StringIndex16insert_bulk_listEPKNS_13ArrayUnsignedEmmRNS_12ArrayIntegerE"]
pub unsafe extern "C-unwind" fn insert_bulk_list(
    this: *mut StringIndex,
    keys: *const u8,
    key_offset: u64,
    num_values: usize,
    ref_array: *mut u8,
) {
    let refs = ArrayPtr(ref_array);
    // SAFETY: same contract. The tree has the size of its storage, and stays in place.
    unsafe {
        for (ndx, key) in cluster_keys(keys, key_offset, num_values) {
            let r = refs.get(ndx) as usize;
            if r == 0 {
                continue;
            }
            let mut strings = CxxObj::<{ L::BPlusTreeString_SIZE / 8 }>::new();
            realm_rs_bpt_string_c1(strings.ptr(), refs.alloc_ptr());
            strings.constructed(|tree| realm_rs_bpt_string_d1(tree));
            bptree_base_init_from_ref(TreeRef::from_ptr(strings.ptr()), r);
            Tree::<StrE>::from_ptr(strings.ptr()).for_all(|string| {
                insert(this, key, &Value::from_string(string.as_bytes()).0); // Throws
                true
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

/// `throw InvalidArgument("Missing search token")`
#[cold]
fn throw_missing_search_token() -> ! {
    crate::tokenizer::throw_invalid_argument(b"Missing search token")
}

/// `throw IllegalOperation("Exclude by prefix is not implemented")`
#[cold]
fn throw_exclude_by_prefix() -> ! {
    let exception = PendingException::new(L::Exception_SIZE);
    let message = b"Exclude by prefix is not implemented";
    let code = crate::error_codes::code::IllegalOperation;
    // SAFETY: the exception is a `LogicError` with the vptr of the derived class, in storage of
    // its size.
    unsafe {
        exceptions::logic_error_c1(exception.ptr(), code, message.len(), message.as_ptr()); // Throws
        let vtable = crate::abi::vtable::address_point(&IllegalOperation::VTABLE);
        exception.ptr().cast::<*const u8>().write(vtable);
        exception.throw(IllegalOperation::TI.as_ptr().cast(), IllegalOperation::d1)
    }
}

/// `void StringIndex::find_all_fulltext(std::vector<ObjKey>&, StringData) const`
///
/// # Safety
/// `this` must be an attached full-text index. `result` must be constructed. `value` must be
/// readable, and have a readable byte after it.
#[export_name = "_ZNK5realm11StringIndex17find_all_fulltextERSt6vectorINS_6ObjKeyESaIS2_EENS_10StringDataE"]
pub unsafe extern "C-unwind" fn find_all_fulltext(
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

        let mut tokenizer = TokenizerPtr::get_instance(); // Throws
        tokenizer.reset(value.as_bytes().unwrap_or_default());
        let mut tokens = MaybeUninit::<SearchTokens>::uninit();
        let tokens = tokenizer_get_search_tokens(tokens.as_mut_ptr(), &mut *tokenizer); // Throws
        let includes = TreeGuard::construct(&raw mut (*tokens).includes, StdString::destroy, |_| {});
        let excludes = TreeGuard::construct(&raw mut (*tokens).excludes, StdString::destroy, |_| {});

        if includes.tree().is_empty() {
            if excludes.tree().is_empty() {
                throw_missing_search_token();
            }
            let all_keys = index.column.all_keys(); // Throws
            result.free();
            *result = all_keys;
        }
        for token in includes.tree().iter().map(StdString::as_bytes) {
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

        for token in excludes.tree().iter().map(StdString::as_bytes) {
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
