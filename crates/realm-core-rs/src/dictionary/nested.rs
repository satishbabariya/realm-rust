//! The collections and the paths in a dictionary. The index of a nested collection is the key that
//! its element has in the tree of values.

use super::{throw_stale, Dictionary};
use crate::abi::layout as L;
use crate::collection::base::CollectionType;
use crate::cxx::{noexcept, PendingException};
use crate::error_codes::code;
use crate::lst::mixed::LstMixed;
use crate::path_element::{Path, PathElement};
use crate::shared_ptr::SharedPtr;
use crate::throw::{throw, throw_format_in, Class};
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

/// `throw KeyNotFound(util::format("Cannot remove key %1 from dictionary: key not found", key))`
///
/// # Safety
/// The data of a string in `key` must be readable.
pub(super) unsafe fn throw_key_not_found(key: &Mixed) -> ! {
    // C++ allocates the exception before it makes the message.
    let pending = PendingException::new(L::Exception_SIZE);
    let args = [crate::table::objects::print_mixed(key)];
    let format = c"Cannot remove key %1 from dictionary: key not found";
    throw_format_in(pending, Class::KeyNotFound, code::KeyNotFound, format, &args)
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
        self.parent.check_level(); // Throws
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
    pub(crate) fn dictionary_at(&self, element: &PathElement) -> SharedPtr {
        self.update_if_needed(); // Throws
        let (parent, level) = (self.shared_parent(), self.parent.level().wrapping_add(1)); // Throws
        // SAFETY: this is such a pointer.
        unsafe { Self::new_nested(parent, self.base().col_key(), level, || self.index_of_element(element)) } // Throws
    }

    /// `get_list(path_elem)`
    pub(crate) fn list_at(&self, element: &PathElement) -> SharedPtr {
        self.update_if_needed(); // Throws
        let (parent, level) = (self.shared_parent(), self.parent.level().wrapping_add(1)); // Throws
        // SAFETY: this is such a pointer.
        unsafe { LstMixed::new_nested(parent, self.base().col_key(), level, || self.index_of_element(element)) }
        // Throws
    }

    /// The element that is the collection with this index.
    fn find_salt(&self, index: u64) -> Option<usize> {
        self.values().find_key(salt_of(index))
    }

    /// `get_collection_ref(index, type)`
    pub(super) fn collection_ref(&self, index: u64, collection_type: CollectionType) -> usize {
        let Some(ndx) = self.find_salt(index) else { throw_stale(b"This collection is no more") };
        let value = self.values().get(ndx); // Throws
        if !value.is_type(collection_type.data_type()) {
            collection_type.throw_not_this();
        }
        value.w[0] as usize
    }

    /// `check_collection_ref(index, type)`
    pub(super) fn has_collection(&self, index: u64, collection_type: CollectionType) -> bool {
        noexcept(|| {
            self.find_salt(index).is_some_and(|ndx| self.values().get(ndx).is_type(collection_type.data_type()))
        })
    }

    /// `set_collection_ref(index, ref, type)`
    pub(super) fn set_collection_ref(&self, index: u64, r#ref: usize, collection_type: CollectionType) {
        let Some(ndx) = self.find_salt(index) else { throw_stale(b"Collection has been deleted") };
        // SAFETY: the value is a ref, which has no data to read.
        unsafe { self.values().set(ndx, collection_type.mixed(r#ref)) } // Throws
    }

    /// `add_index(path, index)`
    pub(super) fn add_index(&self, path: &mut Path, index: u64) {
        let key = self.key(self.find_salt(index).unwrap_or(usize::MAX)); // Throws
        // SAFETY: the key is in the dictionary.
        path.push_key(unsafe { super::string_bytes(&key) }); // Throws
    }

    /// `find_index(index)`
    pub(crate) fn find_index(&self, index: u64) -> usize {
        self.update_if_needed(); // Throws
        self.find_salt(index).unwrap_or(usize::MAX)
    }
}
