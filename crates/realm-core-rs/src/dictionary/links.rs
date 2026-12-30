//! The links in a dictionary: their backlinks, and what happens when the target goes away.

use super::link_values::DictionaryLinkValues;
use super::nested::stable_index;
use super::{string_bytes, Dictionary};
use crate::lst::mixed::LstMixed;
use crate::obj::CascadeState;
use crate::path_element::PathElement;
use crate::types::{data_type, Mixed, ObjLink};

impl Dictionary {
    /// `clear_backlink(ndx, state)`: removes the backlinks of the value. If this is true, the objects
    /// in `state` must be removed.
    pub(super) fn clear_backlink(&self, ndx: usize, state: &mut CascadeState) -> bool {
        let value = self.values().get(ndx); // Throws
        let index = || stable_index(self.values().key_at(ndx));
        // Throws
        if value.is_type(data_type::TYPED_LINK) {
            self.base().remove_backlink(value.link(), state)
        } else if value.is_type(data_type::DICTIONARY) {
            Self::with_parent(&self.parent, index(), |dictionary| dictionary.remove_backlinks(state))
        } else if value.is_type(data_type::LIST) {
            LstMixed::with_parent(&self.parent, index(), |list| list.remove_backlinks(state))
        } else {
            false
        }
    }

    /// `remove_backlinks(state)`. The result is that of `clear_backlink`.
    pub(crate) fn remove_backlinks(&self, state: &mut CascadeState) -> bool {
        // Every value is visited.
        (0..self.len()).fold(false, |recurse, ndx| self.clear_backlink(ndx, state) | recurse) // Throws
    }

    /// Whether one of the functions is true for a collection in the dictionary.
    fn any_nested(&self, in_dictionary: impl Fn(&Self) -> bool, in_list: impl Fn(&LstMixed) -> bool) -> bool {
        // Throws
        (0..self.len()).any(|ndx| {
            let value = self.values().get(ndx); // Throws
            let key = self.key(ndx); // Throws
            // SAFETY: the key is in the dictionary, and copied before anything changes that.
            let with_key = |f: &dyn Fn(&PathElement) -> bool| PathElement::with_key(unsafe { string_bytes(&key) }, f);
            if value.is_type(data_type::DICTIONARY) {
                with_key(&|element| {
                    let dictionary = self.dictionary_at(element); // Throws
                    // SAFETY: this is a dictionary, and `dictionary` keeps it alive.
                    in_dictionary(unsafe { Self::from_ptr(dictionary.get()) }) // Throws
                })
            } else if value.is_type(data_type::LIST) {
                with_key(&|element| {
                    let list = self.list_at(element); // Throws
                    // SAFETY: this is such a list, and `list` keeps it alive.
                    in_list(unsafe { LstMixed::from_ptr(list.get()) }) // Throws
                })
            } else {
                false
            }
        })
    }

    /// `nullify(ndx)`: sets the value to null. The backlink is not there any more.
    pub(crate) fn nullify_at(&self, ndx: usize) {
        // SAFETY: the key is in the dictionary. Null has no data.
        unsafe {
            if let Some(replication) = self.base().replication() {
                replication.dictionary_set(self.base.collection(), ndx, self.key(ndx), Mixed::NULL); // Throws
            }
            self.values().set(ndx, Mixed::NULL); // Throws
        }
    }

    /// `nullify(link)`: sets the first link to this object to null, here or in a nested collection.
    pub(crate) fn nullify(&self, link: ObjLink) -> bool {
        if let Some(ndx) = self.find_link(link) {
            self.nullify_at(ndx); // Throws
            return true;
        }
        self.any_nested(|dictionary| dictionary.nullify(link), |list| list.nullify(link)) // Throws
    }

    /// `replace_link(old_link, replace_link)`: the first such link, here or in a nested collection.
    pub(crate) fn replace_link(&self, old_link: ObjLink, new_link: ObjLink) -> bool {
        if let Some(ndx) = self.find_link(old_link) {
            // SAFETY: the dictionary has the key, so it does not move. A link has no data.
            unsafe { self.insert(self.key(ndx), Mixed::from_link(new_link)) }; // Throws
            return true;
        }
        self.any_nested(
            |dictionary| dictionary.replace_link(old_link, new_link),
            |list| list.replace_link(old_link, new_link),
        ) // Throws
    }

    /// The `ObjList` base of a new `DictionaryLinkValues(*this)`, which the caller owns.
    pub(crate) fn new_obj_list(&self) -> *mut u8 {
        DictionaryLinkValues::obj_list(DictionaryLinkValues::new_unique(self)) // Throws
    }

    /// `clone_as_obj_list()`: a `unique_ptr<ObjList>`, which is null if the values are not links.
    pub(crate) fn clone_as_obj_list(&self) -> *mut u8 {
        if self.value_type() == data_type::LINK {
            self.new_obj_list() // Throws
        } else {
            core::ptr::null_mut()
        }
    }
}
