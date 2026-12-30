//! `BPlusTreeMixed`: the tree of a collection of `Mixed`. Beside each value it can have a key,
//! which stays the same when the element moves. Nested collections are found by these keys.

use super::Tree;
use crate::array_mixed;
use crate::collection_parent::elem::MixE;
use crate::collection_parent::set_key;

impl Tree<'_, MixE> {
    /// `find_key(key)`: the index of the element with this key.
    pub(crate) fn find_key(self, key: i64) -> Option<usize> {
        let mut result = None;
        // SAFETY: the function uses only the leaf, which is an attached `ArrayMixed`.
        unsafe {
            self.traverse(|leaf, offset| {
                result = super::found(array_mixed::find_key(leaf.as_ptr(), key)).map(|ndx| ndx + offset);
                result.is_none()
            });
        }
        result
    }

    /// `get_key(ndx)`: 0 if the element has no key, or if there is no such element.
    pub(crate) fn key_at(self, ndx: usize) -> i64 {
        let mut key = 0;
        // SAFETY: the leaf is an attached `ArrayMixed`. The function checks the index.
        self.access(ndx, |leaf, ndx| key = unsafe { array_mixed::get_key(leaf.as_ptr(), ndx) }); // Throws
        key
    }

    /// `ensure_keys()`: makes room for the keys. If one leaf has it, all have.
    pub(crate) fn ensure_keys(self) {
        // SAFETY: the function uses only the leaf, which is an attached `ArrayMixed`.
        unsafe { self.traverse(|leaf, _| !array_mixed::ensure_keys(leaf.as_ptr())) } // Throws
    }

    /// `ensure_keys()`, then `CollectionParent::set_key(tree, ndx)`: gives the element a key that no
    /// other element has.
    pub(crate) fn give_key(self, ndx: usize) {
        self.ensure_keys(); // Throws
        assert!(ndx < self.len());
        // SAFETY: this is a tree of `Mixed` that has the element.
        unsafe { set_key(self.as_ptr(), ndx) } // Throws
    }
}
