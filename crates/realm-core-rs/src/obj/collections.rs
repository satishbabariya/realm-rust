//! The collections of an object.

use super::*;
use crate::collection::base::{CollectionBase, CollectionParent, CollectionPtr, CollectionType, ListBase, SetBase, UpdateStatus};
use crate::collection_parent::{new_collection, new_list, new_set_base};
use crate::dictionary::{string_bytes, Dictionary};
use crate::libstdcxx::LocalVec;
use crate::lst::lnk_lst::LnkLst;
use crate::lst::mixed::LstMixed;
use crate::obj_list::ObjListClass;
use crate::path_element::{FullPath, Path, PathElement};
use crate::set::lnk_set::LnkSet;
use crate::transact_log::StableIndex;

/// The value that an element of a path has in a collection. Throws if there is no such element.
fn value_at(collection: &dyn CollectionBase, element: &PathElement) -> Mixed {
    match collection.as_dictionary() {
        // SAFETY: the key is in the path, which does not change.
        Some(dictionary) => unsafe { dictionary.get(&bytes_mixed(element.get_key())) }, // Throws
        None => collection.get_any(element.get_index()),                                // Throws
    }
}

/// `Mixed(StringData)`, for a string that is not null.
fn bytes_mixed(string: &[u8]) -> Mixed {
    StringData { data: string.as_ptr(), size: string.len() }.into()
}

/// Replaces a collection by the nested one that `value`, its element, is. Returns false if it is
/// not a collection.
fn enter(collection: &mut CollectionPtr, element: &PathElement, value: &Mixed) -> bool {
    let nested = if value.is_type(data_type::LIST) {
        collection.list_at(element) // Throws
    } else if value.is_type(data_type::DICTIONARY) {
        collection.dictionary_at(element) // Throws
    } else {
        return false;
    };
    *collection = nested;
    true
}

/// The collections of a property. All of these throw if the object is not valid, or if the column
/// does not have such a collection.
impl Obj {
    /// `get_listbase_ptr(ColKey)`
    pub(crate) fn list(&self, col: i64) -> Box<dyn ListBase> {
        new_list(self, col) // Throws
    }

    /// `get_setbase_ptr(ColKey)`
    pub(crate) fn set(&self, col: i64) -> Box<dyn SetBase> {
        new_set_base(self, col) // Throws
    }

    /// `get_collection_ptr(ColKey)`
    pub(crate) fn collection(&self, col: i64) -> CollectionPtr {
        // Throws
        if col_has(col, ATTR_COLLECTION) {
            new_collection(self, col)
        } else if self.value(col).is_type(data_type::LIST) {
            LstMixed::of(self, col).into_shared()
        } else {
            Dictionary::of(self, col).into_shared()
        }
    }

    /// `get_collection_ptr(const Path&)`: a collection, which can be nested. The path starts
    /// with a column or the name of a property.
    pub(crate) fn collection_at(&self, path: &Path) -> CollectionPtr {
        let [first, nested @ ..] = path.as_slice() else { panic!("the path is not empty") };
        let col = first.as_column().unwrap_or_else(|| {
            let name = first.get_key();
            self.table().column_key(StringData { data: name.as_ptr(), size: name.len() }) // Throws
        });
        let mut collection = self.collection(col); // Throws
        for element in nested {
            let value = value_at(&*collection, element); // Throws
            if !enter(&mut collection, element, &value) {
                throw_invalid_argument(code::InvalidArgument, b"Wrong path");
            }
        }
        collection
    }

    /// `get_collection_by_stable_path(path)`: as [`collection_at`](Self::collection_at), or `None` if
    /// there is no such collection any more. The indices are those of [`stable_index`].
    pub(crate) fn collection_by_stable_path(&self, path: &[u64]) -> Option<CollectionPtr> {
        let [first, nested @ ..] = path else { panic!("the path is not empty") };
        let mut collection = self.collection(self.table().leaf_ndx2colkey(si_index(*first) as usize)); // Throws
        for index in nested {
            if !enter_by_index(&mut collection, *index) {
                return None;
            }
        }
        Some(collection)
    }

    /// `get_linkcollection_ptr(ColKey)`: a new `ObjList` that the caller owns, or null if the column
    /// is not a collection.
    pub(crate) fn link_collection(&self, col: i64) -> *mut u8 {
        // Throws
        if col_has(col, ATTR_LIST) {
            LnkLst::of(self, col).into_obj_list()
        } else if col_has(col, ATTR_SET) {
            LnkSet::of(self, col).into_obj_list()
        } else if col_has(col, ATTR_DICTIONARY) {
            self.with_dictionary(col, Dictionary::new_obj_list)
        } else {
            core::ptr::null_mut()
        }
    }

    /// Runs `f` with `get_dictionary(col)`, which updates the object first.
    fn with_dictionary<R>(&self, col: i64, f: impl FnOnce(&Dictionary) -> R) -> R {
        // SAFETY: this is an object. The dictionary throws if the column is another one.
        unsafe { Dictionary::with_updated_owner(self, col, f) } // Throws
    }
}

/// As [`enter`], for the element with this index in a stable path. Returns false if there is none.
fn enter_by_index(collection: &mut CollectionPtr, index: u64) -> bool {
    if let Some(dictionary) = collection.as_dictionary() {
        let ndx = dictionary.find_index(index); // Throws
        if ndx == usize::MAX {
            return false;
        }
        let value = dictionary.get_any(ndx); // Throws
        let key = dictionary.get_key(ndx); // Throws
        // SAFETY: the key is a string in the dictionary. The element has a copy of it.
        let key = unsafe { string_bytes(&key) };
        return PathElement::with_copied_key(key, |element| enter(collection, element, &value)); // Throws
    }
    let Some(list) = collection.as_list_of_mixed() else { return false };
    let ndx = list.find_index(index); // Throws
    if ndx == usize::MAX {
        return false;
    }
    let value = list.get(ndx); // Throws
    enter(collection, &PathElement::index(ndx), &value) // Throws
}

/// `LinkCollectionPtr Obj::get_linkcollection_ptr(ColKey) const`
///
/// # Safety
/// `this` must be a live object, `ret` room for a pointer.
pub unsafe fn get_linkcollection_ptr(ret: *mut *mut u8, this: *const Obj, col: i64) -> *mut *mut u8 {
    // SAFETY: same contract.
    unsafe { ret.write((*this).link_collection(col)) }; // Throws
    ret
}

/// An object as the parent of the collections in its columns. The index is that of a column.
impl CollectionParent for Obj {
    fn path(&self) -> FullPath {
        self.path() // Throws
    }

    fn short_path(&self) -> Path {
        Path::EMPTY
    }

    fn stable_path(&self) -> LocalVec<StableIndex> {
        LocalVec::new()
    }

    fn add_index(&self, path: &mut Path, index: u64) {
        self.add_index(path, index) // Throws
    }

    fn col_key(&self) -> i64 {
        L::ColKey_null_value
    }

    fn table(&self) -> TableRef {
        self.table_ref()
    }

    fn object(&self) -> &Obj {
        self
    }

    fn update_if_needed(&self) -> UpdateStatus {
        self.try_refresh() // Throws
    }

    fn parent_version(&self) -> u32 {
        self.version_counter.get()
    }

    fn update_content_version(&self) {}

    fn collection_ref(&self, index: u64, collection_type: CollectionType) -> usize {
        // SAFETY: the index is from `build_index`, for a collection of this object.
        unsafe { self.collection_ref(index, collection_type) } // Throws
    }

    fn has_collection(&self, index: u64, collection_type: CollectionType) -> bool {
        // SAFETY: the index is from `build_index`, for a collection of this object.
        unsafe { self.has_collection(index, collection_type) } // Throws
    }

    fn set_collection_ref(&self, index: u64, r#ref: usize, collection_type: CollectionType) {
        // SAFETY: as above, and the ref is 0 or that of such a collection.
        unsafe { self.set_collection_ref(index, r#ref, collection_type) } // Throws
    }
}
