//! The comparison of two objects by their values.

use super::*;
use crate::bpt::export;
use crate::collection::base::CollectionBase;
use crate::collection_parent::elem::MixE;
use crate::collection_parent::set_t::Set;
use crate::dictionary::json::DummyParent;
use crate::dictionary::{string_bytes, Dictionary};
use crate::lst::mixed::LstMixed;
use crate::path_element::PathElement;

/// `a == b`
///
/// # Safety
/// The data of both must be readable.
unsafe fn is_equal(a: &Mixed, b: &Mixed) -> bool {
    // SAFETY: same contract.
    unsafe { crate::mixed::compare(a, b) == 0 }
}

/// A property of an object, and the property with that name of another one.
#[derive(Clone, Copy)]
struct Property<'a> {
    obj: &'a Obj,
    col: i64,
    other: &'a Obj,
    name: StringData,
}

impl Property<'_> {
    /// The column of the other object.
    fn other_col(self) -> i64 {
        self.other.table().column_key(self.name) // Throws
    }

    /// `compare_values(value, other_value, ..)`: whether two values of the property are equal.
    ///
    /// # Safety
    /// The data of both values must be readable.
    unsafe fn is_equal(self, value: &Mixed, other_value: &Mixed) -> bool {
        if value.is_null() || value.m_type != other_value.m_type {
            return value.is_null() && other_value.is_null();
        }
        // Throws
        if value.is_type(data_type::LINK) || value.is_type(data_type::TYPED_LINK) {
            let target = self.obj.linked_by(self.col, value);
            let other_target = self.other.linked_by(self.other_col(), other_value);
            if target.table().is_embedded() {
                return target.is_equal(&other_target);
            }
            let (key, other_key) = (target.primary_key(), other_target.primary_key());
            // SAFETY: the keys are in the objects, which do not change.
            return unsafe { is_equal(&key, &other_key) };
        }
        if value.is_type(data_type::LIST) {
            return LstMixed::with_owner(self.obj, self.col, |list| {
                LstMixed::with_owner(self.other, self.other_col(), |other| self.is_equal_list(list, other))
            });
        }
        if value.is_type(data_type::SET) {
            return Set::<MixE>::with_owner(self.obj, self.col, |set| {
                let is_same = |other: &Set<MixE>| set.set.collection.is_same_as(&other.set.collection);
                Set::<MixE>::with_owner(self.other, self.other_col(), is_same)
            });
        }
        if value.is_type(data_type::DICTIONARY) {
            return Dictionary::with_owner(self.obj, self.col, |dictionary| {
                let is_equal = |other: &Dictionary| self.is_equal_dictionary(dictionary, other);
                Dictionary::with_owner(self.other, self.other_col(), is_equal)
            });
        }
        // SAFETY: same contract.
        unsafe { is_equal(value, other_value) }
    }

    /// `compare_list_in_mixed`. As in C++, the result of the first nested collection is that of all.
    fn is_equal_list(self, list: &LstMixed, other: &LstMixed) -> bool {
        if list.len() != other.len() {
            return false;
        }
        let mut ndx = 0;
        while ndx < list.len() {
            let (value, other_value) = (list.get(ndx), other.get(ndx)); // Throws
            // SAFETY: a list is a collection.
            let collection = unsafe { CollectionBase::from_ptr(list.as_ptr()) };
            let with_element = |f: &dyn Fn(&PathElement) -> bool| f(&PathElement::index(ndx));
            if let Some(is_equal) = self.is_equal_nested(collection, &value, &other_value, with_element) {
                return is_equal;
            }
            // SAFETY: the values are in the lists, which do not change.
            if !unsafe { self.is_equal(&value, &other_value) } {
                return false;
            }
            ndx += 1;
        }
        true
    }

    /// `compare_dict_in_mixed`. As in C++, the result of the first nested collection is that of all.
    fn is_equal_dictionary(self, dictionary: &Dictionary, other: &Dictionary) -> bool {
        if dictionary.len() != other.len() {
            return false;
        }
        let mut ndx = 0;
        while ndx < dictionary.len() {
            let ((key, value), (other_key, other_value)) = (dictionary.get_pair(ndx), other.get_pair(ndx)); // Throws
            // SAFETY: the keys are in the dictionaries, which do not change.
            if !unsafe { is_equal(&key, &other_key) } {
                return false;
            }
            // SAFETY: as above.
            let key = unsafe { string_bytes(&key) };
            // SAFETY: a dictionary is a collection.
            let collection = unsafe { CollectionBase::from_ptr(dictionary.as_ptr()) };
            let with_element = |f: &dyn Fn(&PathElement) -> bool| PathElement::with_key(key, f);
            if let Some(is_equal) = self.is_equal_nested(collection, &value, &other_value, with_element) {
                return is_equal;
            }
            // SAFETY: the values are in the dictionaries, which do not change.
            if !unsafe { self.is_equal(&value, &other_value) } {
                return false;
            }
            ndx += 1;
        }
        true
    }

    /// Compares two elements that are both lists or both dictionaries, else returns `None`.
    /// `with_element` makes the path element for `collection`.
    fn is_equal_nested(
        self,
        collection: &CollectionBase,
        value: &Mixed,
        other_value: &Mixed,
        with_element: impl FnOnce(&dyn Fn(&PathElement) -> bool) -> bool,
    ) -> Option<bool> {
        let both = |data_type: i32| value.is_type(data_type) && other_value.is_type(data_type);
        let is_list = both(data_type::LIST);
        if !is_list && !both(data_type::DICTIONARY) {
            return None;
        }
        // SAFETY: the table is that of the other object.
        let parent = unsafe { DummyParent::new(self.other.table_ref(), other_value.w[0] as usize) }; // Throws
        // Throws
        Some(if is_list {
            LstMixed::with_parent(parent.as_parent(), 0, |other| {
                with_element(&|element| {
                    let nested = collection.list_at(element);
                    // SAFETY: the element is a list.
                    self.is_equal_list(unsafe { LstMixed::from_ptr(nested.get()) }, other)
                })
            })
        } else {
            Dictionary::with_parent(parent.as_parent(), 0, |other| {
                with_element(&|element| {
                    let nested = collection.dictionary_at(element);
                    // SAFETY: the element is a dictionary.
                    self.is_equal_dictionary(unsafe { Dictionary::from_ptr(nested.get()) }, other)
                })
            })
        })
    }

    /// Whether the collections of the property have equal elements in the same order.
    fn is_equal_collection(self) -> bool {
        let collection = self.obj.collection(self.col); // Throws
        let other = self.other.collection(self.other_col()); // Throws
        // SAFETY: both are collections.
        let [collection, other] = unsafe { [&collection, &other].map(|ptr| CollectionBase::from_ptr(ptr.get())) };
        let len = collection.len(); // Throws
        if other.len() != len {
            return false;
        }
        if let Some(dictionary) = collection.as_dictionary() {
            let other = other.as_dictionary().expect("both properties are dictionaries");
            // Throws
            return (0..len).all(|ndx| {
                let (key, value) = dictionary.get_pair(ndx);
                // SAFETY: the keys and values are in the dictionaries, which do not change.
                unsafe { other.try_get(&key).is_some_and(|other_value| self.is_equal(&value, &other_value)) }
            });
        }
        // Throws
        (0..len).all(|ndx| {
            let other_value = other.get_any(ndx);
            // SAFETY: the values are in the collections, which do not change.
            unsafe { self.is_equal(&collection.get_any(ndx), &other_value) }
        })
    }
}

impl Obj {
    /// `*this == other`: whether each property of this object has the same value in the other one.
    pub(crate) fn is_equal(&self, other: &Obj) -> bool {
        let table = self.table(); // Throws
        // Throws
        table.public_columns().all(|col| {
            let property = Property { obj: self, col, other, name: table.column_name(col) };
            if col_has(col, ATTR_COLLECTION) {
                return property.is_equal_collection();
            }
            let other_value = other.value(property.other_col());
            // SAFETY: the values are in the objects, which do not change.
            unsafe { property.is_equal(&self.value(col), &other_value) }
        })
    }
}

export!("_ZNK5realm3ObjeqERKS0_", fn(this: &Obj, other: &Obj) -> bool { this.is_equal(other) });
export!("_ZNK5realm3Obj14compare_valuesENS_5MixedES1_NS_6ColKeyES0_NS_10StringDataE",
    fn(this: &Obj, value: Mixed, other_value: Mixed, col: i64, other: Obj, name: StringData) -> bool {
        // SAFETY: C++ passes values that can be read.
        unsafe { Property { obj: this, col, other: &other, name }.is_equal(&value, &other_value) } // Throws
    }
);
export!("_ZNK5realm3Obj21compare_list_in_mixedERNS_3LstINS_5MixedEEES4_NS_6ColKeyES0_NS_10StringDataE",
    fn(this: &Obj, list: &LstMixed, other_list: &LstMixed, col: i64, other: Obj, name: StringData) -> bool {
        Property { obj: this, col, other: &other, name }.is_equal_list(list, other_list) // Throws
    }
);
export!("_ZNK5realm3Obj21compare_dict_in_mixedERNS_10DictionaryES2_NS_6ColKeyES0_NS_10StringDataE",
    fn(this: &Obj, dict: &Dictionary, other_dict: &Dictionary, col: i64, other: Obj, name: StringData) -> bool {
        Property { obj: this, col, other: &other, name }.is_equal_dictionary(dict, other_dict) // Throws
    }
);
