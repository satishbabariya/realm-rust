//! The collections and the paths in a dictionary. The index of a nested collection is the key that
//! its element has in the tree of values.

use std::sync::Arc;

use super::Dictionary;
use crate::abi::layout as L;
use crate::collection::base::{check_level, CollectionType};
use crate::error::noexcept;
use crate::error_codes::code;
use crate::lst::mixed::LstMixed;
use crate::path_element::PathElement;
use crate::throw::{throw, Class};
use crate::to_string::Ostream;
use crate::types::Mixed;
use crate::mixed;

const _: () = assert!(L::StableIndex_m_salt == 4 && L::StableIndex_SIZE == 8);

/// `StableIndex(int64_t salt)`: the salt is in the high half. The other fields are zero.
pub(crate) fn stable_index(salt: i64) -> u64 {
    u64::from(salt as u32) << 32
}

/// `StableIndex::get_salt()`
pub(crate) fn salt_of(index: u64) -> i64 {
    i64::from((index >> 32) as i32)
}

/// `out << value`
///
/// # Safety
/// `out` must be a stream, and `value` point to a `Mixed` whose data is readable.
pub(super) unsafe extern "C-unwind" fn print_mixed(out: *mut Ostream, value: *const u8) {
    // SAFETY: same contract.
    unsafe { mixed::ostream_mixed(out, value.cast()) }; // Throws
}

impl Dictionary {
    /// `insert_collection(path_elem, type)`
    pub(crate) fn insert_collection(&self, element: &PathElement, collection_type: CollectionType) {
        if matches!(collection_type, CollectionType::Set) {
            let message = b"Set nested in Dictionary is not supported";
            throw(Class::IllegalOperation, code::IllegalOperation, message);
        }
        check_level(self.level); // Throws
        // SAFETY: a collection without a ref has no data. The key is a string in the element.
        unsafe { self.insert(Mixed::from_text(element.get_key()), collection_type.mixed(0)) }; // Throws
    }

    /// `build_index(key)`: the index of the collection with this key.
    ///
    /// # Safety
    /// The data of a string in `key` must be readable.
    pub(super) unsafe fn index_of(&self, key: &Mixed) -> u64 {
        // SAFETY: same contract.
        let ndx = unsafe { self.find_key(key) }.unwrap_or_else(|| noexcept(|| self.len()));
        let salt = if ndx == self.len() { 0 } else { self.values().key_at(ndx) }; // Throws
        stable_index(salt)
    }

    fn index_of_element(&self, element: &PathElement) -> u64 {
        // SAFETY: the key is a string in the element.
        unsafe { self.index_of(&Mixed::from_text(element.get_key())) } // Throws
    }

    /// `get_dictionary(path_elem)`
    pub(crate) fn dictionary_at(&self, element: &PathElement) -> Arc<Dictionary> {
        self.update_if_needed(); // Throws
        let index = self.index_of_element(element); // Throws
        Self::new_nested(self.shared_parent(), self.base().col_key(), self.level.wrapping_add(1), index) // Throws
    }

    /// `get_list(path_elem)`
    pub(crate) fn list_at(&self, element: &PathElement) -> Arc<LstMixed> {
        self.update_if_needed(); // Throws
        let index = self.index_of_element(element); // Throws
        LstMixed::new_nested(self.shared_parent(), self.base().col_key(), self.level.wrapping_add(1), index) // Throws
    }

    /// The element that is the collection with this index.
    pub(super) fn find_key_of(&self, index: u64) -> Option<usize> {
        self.values().find_key(salt_of(index))
    }

    /// `find_index(index)`
    pub(crate) fn find_index(&self, index: u64) -> usize {
        self.update_if_needed(); // Throws
        self.find_key_of(index).unwrap_or(usize::MAX)
    }
}
