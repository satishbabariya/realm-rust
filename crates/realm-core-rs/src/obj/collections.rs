//! The collections of an object.

use super::*;
use crate::collection::base::{CollectionBase, UniqueCollection};
use crate::collection_parent::{new_collection, new_list, new_set_base};
use crate::db::SharedPtr;
use crate::dictionary::{string_bytes, Dictionary};
use crate::lst::lnk_lst::{LnkLst, OBJ_LIST};
use crate::lst::mixed::LstMixed;
use crate::lst::ListBase;
use crate::path_element::{Path, PathElement};
use crate::set::lnk_set::{self, LnkSet};
use crate::set::SetBase;

/// The collection that a pointer has, which must not be null.
fn collection_of(collection: &SharedPtr) -> &CollectionBase {
    assert!(!collection.get().is_null());
    // SAFETY: the functions here use this only for pointers to a `CollectionBase`.
    unsafe { CollectionBase::from_ptr(collection.get()) }
}

/// The value that an element of a path has in a collection. Throws if there is no such element.
fn value_at(collection: &CollectionBase, element: &PathElement) -> Mixed {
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
fn enter(collection: &mut SharedPtr, element: &PathElement, value: &Mixed) -> bool {
    let nested = if value.is_type(data_type::LIST) {
        collection_of(collection).list_at(element) // Throws
    } else if value.is_type(data_type::DICTIONARY) {
        collection_of(collection).dictionary_at(element) // Throws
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
    pub(crate) fn list(&self, col: i64) -> UniqueCollection<ListBase> {
        let list = new_list(col); // Throws
        list.collection().set_owner(self, col); // Throws
        list
    }

    /// `get_setbase_ptr(ColKey)`
    pub(crate) fn set(&self, col: i64) -> UniqueCollection<SetBase> {
        let set = new_set_base(col); // Throws
        set.collection.set_owner(self, col); // Throws
        set
    }

    /// `get_collection_ptr(ColKey)`: a [`CollectionBase`].
    pub(crate) fn collection(&self, col: i64) -> SharedPtr {
        if col_has(col, ATTR_COLLECTION) {
            let collection = new_collection(col, 0); // Throws
            collection_of(&collection).set_owner(self, col); // Throws
            return collection;
        }
        // Throws
        if self.value(col).is_type(data_type::LIST) {
            LstMixed::new_shared(self, col)
        } else {
            Dictionary::new_shared(self, col)
        }
    }

    /// `get_collection_ptr(const Path&)`: a [`CollectionBase`], which can be nested. The path starts
    /// with a column or the name of a property.
    pub(crate) fn collection_at(&self, path: &Path) -> SharedPtr {
        let [first, nested @ ..] = path.as_slice() else { panic!("the path is not empty") };
        let col = first.as_column().unwrap_or_else(|| {
            let name = first.get_key();
            self.table().column_key(StringData { data: name.as_ptr(), size: name.len() }) // Throws
        });
        let mut collection = self.collection(col); // Throws
        for element in nested {
            let value = value_at(collection_of(&collection), element); // Throws
            if !enter(&mut collection, element, &value) {
                throw_invalid_argument(code::InvalidArgument, b"Wrong path");
            }
        }
        collection
    }

    /// `get_collection_by_stable_path(path)`: as [`collection_at`](Self::collection_at), or null if
    /// there is no such collection any more. The indices are those of [`stable_index`].
    pub(crate) fn collection_by_stable_path(&self, path: &[u64]) -> SharedPtr {
        let [first, nested @ ..] = path else { panic!("the path is not empty") };
        let mut collection = self.collection(self.table().leaf_ndx2colkey(si_index(*first) as usize)); // Throws
        for index in nested {
            if !enter_by_index(&mut collection, *index) {
                return SharedPtr::null();
            }
        }
        collection
    }

    /// `get_linkcollection_ptr(ColKey)`: a new `ObjList` that the caller owns, or null if the column
    /// is not a collection.
    pub(crate) fn link_collection(&self, col: i64) -> *mut u8 {
        // Throws
        if col_has(col, ATTR_LIST) {
            LnkLst::new_unique(self, col).cast::<u8>().wrapping_add(OBJ_LIST)
        } else if col_has(col, ATTR_SET) {
            LnkSet::new_unique(self, col).cast::<u8>().wrapping_add(lnk_set::OBJ_LIST)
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
fn enter_by_index(collection: &mut SharedPtr, index: u64) -> bool {
    if let Some(dictionary) = collection_of(collection).as_dictionary() {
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
    let Some(list) = collection_of(collection).as_list_of_mixed() else { return false };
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
