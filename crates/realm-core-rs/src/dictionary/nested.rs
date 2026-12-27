//! The collections and the paths in a dictionary. The index of a nested collection is the key that
//! its element has in the tree of values.

use super::{throw_stale, Dictionary, DictionaryBase};
use crate::abi::layout as L;
use crate::array_string;
use crate::cluster::leaf::{Kind, Leaf, LeafBuf};
use crate::collection::base::CollectionType;
use crate::cxx::{noexcept, with_string, PendingException};
use crate::error_codes::code;
use crate::libstdcxx::StdString;
use crate::lst::mixed::LstMixed;
use crate::path_element::{Path, PathElement};
use crate::shared_ptr::SharedPtr;
use crate::throw::{throw, throw_format_in, Class};
use crate::to_string::Ostream;
use crate::types::{Mixed, Printable, StringData};
use crate::{array_mixed, mixed};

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
    let args = [Printable::callback(core::ptr::from_ref(key).cast(), print_mixed)];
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

/// A string for a leaf. Its data stays in `string`.
fn string_data(string: &StdString) -> StringData {
    let bytes = string.as_bytes();
    StringData { data: bytes.as_ptr(), size: bytes.len() }
}

/// `swap_content(fields1, fields2, index1, index2)`: swaps two entries of a dictionary in an old
/// file, which is a cluster tree. `fields1` and `fields2` are the arrays of their clusters.
///
/// # Safety
/// Both must be such arrays, and the indices less than the sizes of the clusters.
pub(super) unsafe fn swap_content(this: &DictionaryBase, fields1: *mut u8, fields2: *mut u8, ndx1: usize, ndx2: usize) {
    const KEYS: usize = 1;
    const VALUES: usize = 2;
    /// Attaches `leaf` to a column of a cluster.
    ///
    /// # Safety
    /// As for `swap_content`.
    unsafe fn attach(leaf: Leaf<'_>, fields: *mut u8, column: usize) {
        // SAFETY: same contract. An array has this base.
        unsafe {
            leaf.set_parent(fields.add(L::Array_ARRAYPARENT_BASE), column);
            leaf.init_from_parent();
        }
    }
    /// The value, whose data is copied into `buffer`.
    ///
    /// # Safety
    /// `leaf` must be an attached leaf of `Mixed` with this element.
    unsafe fn value_at(leaf: Leaf<'_>, ndx: usize, buffer: &mut StdString) -> Mixed {
        let mut value = Mixed::NULL;
        // SAFETY: same contract. `buffer` is a string.
        unsafe {
            array_mixed::get(&mut value, leaf.as_ptr(), ndx);
            mixed::use_buffer(&mut value, core::ptr::from_mut(buffer).cast());
        }
        value
    }
    let alloc = this.base.allocator(); // Throws
    with_string(b"", |buffer1| {
        with_string(b"", |buffer2| {
            // SAFETY: same contract. The leaves have the types of the columns. No leaf is used after
            // another one changes its cluster, and what a value points to is in the buffers.
            unsafe {
                let mut storage = LeafBuf::new();
                let keys = storage.construct(Kind::String, alloc);
                attach(keys, fields1, KEYS);
                buffer1.assign(array_string::get(keys.as_ptr(), ndx1).as_bytes().unwrap_or(&[])); // Throws
                attach(keys, fields2, KEYS);
                buffer2.assign(array_string::get(keys.as_ptr(), ndx2).as_bytes().unwrap_or(&[])); // Throws
                array_string::set(keys.as_ptr(), ndx2, string_data(buffer1)); // Throws
                attach(keys, fields1, KEYS);
                array_string::set(keys.as_ptr(), ndx1, string_data(buffer2)); // Throws

                let mut storage = LeafBuf::new();
                let values = storage.construct(Kind::Mixed, alloc);
                attach(values, fields1, VALUES);
                let value1 = value_at(values, ndx1, buffer1);
                attach(values, fields2, VALUES);
                let value2 = value_at(values, ndx2, buffer2);
                array_mixed::set(values.as_ptr(), ndx2, value1); // Throws
                attach(values, fields1, VALUES);
                array_mixed::set(values.as_ptr(), ndx1, value2); // Throws
            }
        })
    })
}
