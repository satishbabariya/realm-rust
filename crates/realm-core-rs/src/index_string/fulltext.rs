//! What depends on the kind of index: that of values, of lists of strings, or of words. And the search for words.

use super::{Matches, StringIndex, Value};
use crate::btree::BTree;
use crate::cluster::Cluster;
use crate::collection_parent::elem::StrE;
use crate::error_codes::code;
use crate::leaf::Leaf;
use crate::lst::Lst;
use crate::throw::{throw, throw_invalid_argument, Class};
use crate::tokenizer::{all_tokens, SearchTokens};
use crate::types::Mixed;

impl StringIndex {
    fn insert_word(&self, object: i64, word: &[u8]) {
        // The word is its own index data.
        self.insert_entry(object, Value::text(Some(word)), Some(word)) // Throws
    }

    /// `insert(object, value)`. Text in the value must be readable.
    pub(crate) fn insert(&self, object: i64, value: &Mixed) {
        // SAFETY: the value is readable.
        self.insert_value(object, unsafe { Value::new(*value) }) // Throws
    }

    fn insert_value(&self, object: i64, value: Value) {
        if self.column.get().tokenize {
            let words = value.string().map(all_tokens).unwrap_or_default();
            words.iter().for_each(|word| self.check_length(Some(word))); // Throws
            for word in words {
                self.insert_word(object, &word); // Throws
            }
        } else {
            self.insert_entry(object, value, value.index_data(&mut [0; 16])) // Throws
        }
    }

    /// `set(object, new_value)`: replaces the entries of an object that still has the old value. Text in the new one must be
    /// readable.
    pub(crate) fn set(&self, object: i64, new_value: &Mixed) {
        // SAFETY: the value is readable.
        let new_value = unsafe { Value::new(*new_value) };
        let column = self.column.get();
        let old_value = column.value(object); // Throws
        if column.tokenize {
            let old_words = all_tokens(old_value.index_data(&mut [0; 16]).unwrap_or_default());
            let new_words = all_tokens(new_value.string().unwrap_or_default());
            new_words.difference(&old_words).for_each(|word| self.check_length(Some(word))); // Throws
            // In the order of the words, as the order of the changes decides the bytes in the file.
            for word in old_words.symmetric_difference(&new_words) {
                if old_words.contains(word) {
                    self.remove_entry(object, Some(word)); // Throws
                } else {
                    self.insert_word(object, word); // Throws
                }
            }
        } else if new_value != old_value {
            // We must erase this row first because erase uses find_first which
            // might find the duplicate if we insert before erasing.
            self.erase(object); // Throws
            self.insert_value(object, new_value); // Throws
        }
    }

    /// `erase(object)`: removes the entries of an object, which must still have the value.
    pub(crate) fn erase(&self, object: i64) {
        let column = self.column.get();
        if column.full_word && !column.tokenize {
            return self.erase_list(object, &column.list(object)); // Throws
        }
        let value = column.value(object); // Throws
        let mut buffer = [0; 16];
        let index_data = value.index_data(&mut buffer);
        if column.tokenize {
            for word in all_tokens(index_data.unwrap_or_default()) {
                self.remove_entry(object, Some(&word)); // Throws
            }
        } else {
            self.remove_entry(object, index_data); // Throws
        }
    }

    /// `erase_list(object, list)`: removes the entries of a list, which the index must have.
    pub(crate) fn erase_list(&self, object: i64, list: &Lst<StrE>) {
        // SAFETY: the strings are in the list, which does not change here.
        let mut strings: Vec<_> = (0..list.len()).map(|ndx| unsafe { list.get(ndx).as_bytes() }).collect(); // Throws
        strings.sort_unstable();
        strings.dedup();
        for string in strings {
            self.remove_entry(object, string); // Throws
        }
    }

    /// `insert_bulk` or `insert_bulk_list`: adds the values of a cluster, or the strings of its lists. `leaf` has these values,
    /// or the refs of the lists.
    pub(crate) fn insert_cluster(&self, cluster: &Cluster, leaf: &Leaf) {
        for row in 0..cluster.len() {
            let object = cluster.key(row);
            let Leaf::Ref(refs) = leaf else {
                self.insert(object, &leaf.get_any(row)); // Throws
                continue;
            };
            let r#ref = refs.get_ref(row);
            if r#ref != 0 {
                // SAFETY: a column of lists that has an index is one of strings.
                let strings = unsafe { BTree::<StrE>::at(refs.allocator(), r#ref) };
                // SAFETY: the strings are in the list, which does not change here.
                strings.for_each(|string, _| self.insert_value(object, Value::text(unsafe { string.as_bytes() }))); // Throws
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Full-text search
// ---------------------------------------------------------------------------

/// `intersect(result, keys)`: keeps only the keys that are also in `keys`, which are in order. If there are none yet, it takes
/// them all.
fn intersect(result: &mut Vec<i64>, mut keys: impl Iterator<Item = i64>) {
    if result.is_empty() {
        result.extend(keys);
        return;
    }
    let mut key = keys.next();
    result.retain(|old| {
        while key.is_some_and(|key| key < *old) {
            key = keys.next(); // ignore new matches
        }
        key == Some(*old)
    });
}

/// Removes the keys that are also in `keys`, which are in order.
fn subtract(result: &mut Vec<i64>, mut keys: impl Iterator<Item = i64>) {
    let mut key = keys.next();
    result.retain(|old| {
        while key.is_some_and(|key| key < *old) {
            key = keys.next();
        }
        key != Some(*old)
    });
}

/// `throw IllegalOperation("Exclude by prefix is not implemented")`
#[cold]
fn throw_exclude_by_prefix() -> ! {
    throw(Class::IllegalOperation, code::IllegalOperation, b"Exclude by prefix is not implemented")
}

impl StringIndex {
    /// `find_all_fulltext(text)`: the objects that have all the words. This must be a full-text index.
    pub(crate) fn find_all_fulltext(&self, text: &[u8]) -> Vec<i64> {
        let SearchTokens { includes, excludes } =
            SearchTokens::parse(text).unwrap_or_else(|message| throw_invalid_argument(message.as_bytes())); // Throws
        let mut result = Vec::new();
        if includes.is_empty() {
            if excludes.is_empty() {
                throw_invalid_argument(b"Missing search token");
            }
            result = self.column.get().all_keys(); // Throws
        }
        for token in &includes {
            if let Some(prefix) = token.strip_suffix(b"*") {
                intersect(&mut result, self.find_prefix(prefix).into_iter());
            } else {
                match self.matches_of_text(token) {
                    Matches::None => result.clear(),
                    // This takes the whole list, not only the range, as in C++.
                    Matches::Column { r#ref, .. } => intersect(&mut result, self.key_list(r#ref).to_vec().into_iter()),
                    Matches::One(key) => {
                        let keep = result.is_empty() || result.binary_search(&key).is_ok();
                        result.clear();
                        result.extend(keep.then_some(key));
                    }
                }
            }
            if result.is_empty() {
                return result;
            }
        }

        for token in &excludes {
            if token.ends_with(b"*") {
                throw_exclude_by_prefix();
            }
            if result.is_empty() {
                break;
            }
            match self.matches_of_text(token) {
                Matches::None => {}
                Matches::Column { r#ref, start, end } => {
                    let keys = self.key_list(r#ref);
                    subtract(&mut result, (start..end).map(|ndx| keys.get(ndx)));
                }
                Matches::One(key) => {
                    if let Ok(ndx) = result.binary_search(&key) {
                        result.remove(ndx);
                    }
                }
            }
        }
        result
    }
}
