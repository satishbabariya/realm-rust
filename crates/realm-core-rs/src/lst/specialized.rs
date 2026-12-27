//! The lists that maintain more than their tree: the string index of a `Lst<StringData>`, and the
//! backlinks of `Lst<ObjKey>` and `Lst<ObjLink>`.

use super::{KeyE, Lst, LstE};
use crate::abi::layout as L;
use crate::bplustree::TreeRef;
use crate::collection::{check_for_last_unresolved, virtual2real_tree};
use crate::collection_parent::elem::{Elem, LinkE, StrE};
use crate::index_string::handle::Index;
use crate::obj::backlinks::remove_one_backlink;
use crate::obj::{CascadeState, MODE_ALL, MODE_STRONG};
use crate::table::columns::{get_opposite_column, get_opposite_table_key, remove_recursive};
use crate::table::index::get_string_index;
use crate::table::Table;
use crate::types::{ObjLink, ObjectKeys, StringData};

/// `ObjKey::is_unresolved()`
fn is_unresolved(key: i64) -> bool {
    key <= -2
}

/// How to remove the target of a link that goes away. A tombstone goes with its last link.
fn cascade_mode(target_key: i64) -> i32 {
    if is_unresolved(target_key) {
        MODE_ALL
    } else {
        MODE_STRONG
    }
}

// ---------------------------------------------------------------------------
// Lst<StringData>

impl Lst<StrE> {
    fn string_index(&self) -> Option<Index<'_>> {
        let index = get_string_index(self.base().table(), self.base().col_key()); // Throws
        // SAFETY: the table owns the index, which is attached.
        unsafe { Index::from_ptr(index.cast()) }
    }

    /// Removes the element from the index, unless another element has the same value.
    fn remove_from_index(&self, index: Index<'_>, ndx: usize) {
        let old = self.tree().get(ndx); // Throws
        let mut count = 0;
        // SAFETY: the closure does not use the tree, and the data of the strings is in the tree.
        unsafe {
            // Throws
            self.tree().for_all(|value| {
                count += usize::from(StrE::eq(&value, &old));
                count <= 1
            });
            if count == 1 {
                index.erase_string(self.base().owner_key(), old); // Throws
            }
        }
    }
}

impl LstE for StrE {
    const DATA_TYPE: i32 = L::DataType_String;

    unsafe fn do_set(list: &Lst<Self>, ndx: usize, value: StringData) {
        if let Some(index) = list.string_index() {
            list.remove_from_index(index, ndx); // Throws
            index.insert(list.base().owner_key(), &StrE::to_mixed(value)); // Throws
        }
        // SAFETY: same contract.
        unsafe { list.tree().set(ndx, value) } // Throws
    }

    unsafe fn do_insert(list: &Lst<Self>, ndx: usize, value: StringData) {
        if let Some(index) = list.string_index() {
            // Inserting a value that is already there changes nothing.
            index.insert(list.base().owner_key(), &StrE::to_mixed(value)); // Throws
        }
        // SAFETY: same contract.
        unsafe { list.tree().insert(ndx, value) } // Throws
    }

    fn do_remove(list: &Lst<Self>, ndx: usize) {
        if let Some(index) = list.string_index() {
            list.remove_from_index(index, ndx); // Throws
        }
        list.tree().erase(ndx); // Throws
    }

    fn do_clear(list: &Lst<Self>) {
        if let Some(index) = list.string_index() {
            index.erase_list(list.base().owner_key(), list); // Throws
        }
        list.tree().clear(); // Throws
    }
}

// ---------------------------------------------------------------------------
// Lst<ObjKey>

impl Lst<KeyE> {
    /// The link to an object in the target table.
    fn link_to(&self, key: i64) -> ObjLink {
        ObjLink::new(key, get_opposite_table_key(self.base().table(), self.base().col_key()))
    }

    /// `m_tree->set_context_flag(has_unresolved)`
    pub(super) fn set_has_unresolved(&self, has_unresolved: bool) {
        // SAFETY: the tree is one of this type.
        unsafe { TreeRef::from_ptr(self.tree().as_ptr()) }.set_context_flag(has_unresolved);
    }

    /// `check_for_last_unresolved(m_tree)`
    fn check_for_last_unresolved(&self) {
        // SAFETY: the tree is null or of this type.
        unsafe { check_for_last_unresolved(self.tree_ptr()) } // Throws
    }

    /// Clears a list of embedded objects, which are removed with it.
    fn clear_embedded(&self, target_table: &Table, len: usize) {
        let origin_table = self.base().table(); // Throws
        let backlink_col = get_opposite_column(origin_table, self.base().col_key());
        let mut state = CascadeState::new(MODE_STRONG);
        for ndx in 0..len {
            let object = self.tree().get(ndx); // Throws
            let mut target = target_table.clusters.get(object); // Throws
            // SAFETY: the object is valid, and has a backlink from the owner of this list.
            unsafe { remove_one_backlink(&mut target, backlink_col, self.base().owner_key()) }; // Throws
            state.to_be_deleted.push(ObjectKeys { table: target_table.key(), object }); // Throws
        }
        self.tree().clear(); // Throws
        self.set_has_unresolved(false);
        remove_recursive(origin_table, &mut state); // Throws
    }
}

impl LstE for KeyE {
    const DATA_TYPE: i32 = L::DataType_Link;

    fn check_column_type(col: i64) {
        crate::collection_parent::check_column_type_objkey(col); // Throws
    }

    unsafe fn do_set(list: &Lst<Self>, ndx: usize, target_key: i64) {
        let new_link = list.link_to(target_key); // Throws
        let old_key = list.get(ndx); // Throws
        let old_link = ObjLink::new(old_key, new_link.table);
        let mut state = CascadeState::new(MODE_STRONG);
        let recurse = list.base().replace_backlink(old_link, new_link, &mut state); // Throws
        // SAFETY: a key has no data.
        unsafe { list.tree().set(ndx, target_key) }; // Throws
        if recurse {
            remove_recursive(list.base().table(), &mut state); // Throws
        }
        match (is_unresolved(old_key), is_unresolved(target_key)) {
            (false, true) => list.set_has_unresolved(true),
            // This can have been the last unresolved link.
            (true, false) => list.check_for_last_unresolved(), // Throws
            _ => {}
        }
    }

    unsafe fn do_insert(list: &Lst<Self>, ndx: usize, target_key: i64) {
        list.base().set_backlink(list.link_to(target_key)); // Throws
        // SAFETY: a key has no data.
        unsafe { list.tree().insert(ndx, target_key) }; // Throws
        if is_unresolved(target_key) {
            list.set_has_unresolved(true);
        }
    }

    fn do_remove(list: &Lst<Self>, ndx: usize) {
        let old_key = list.get(ndx); // Throws
        let mut state = CascadeState::new(cascade_mode(old_key));
        let recurse = list.base().remove_backlink(list.link_to(old_key), &mut state); // Throws
        list.tree().erase(ndx); // Throws
        if recurse {
            remove_recursive(list.base().table(), &mut state); // Throws
        }
        if is_unresolved(old_key) {
            list.check_for_last_unresolved(); // Throws
        }
    }

    fn do_clear(list: &Lst<Self>) {
        const NULL_KEY: i64 = -1;
        let target_table = list.base().target_table(); // Throws
        // SAFETY: the target table is alive as long as the list is used.
        let target_table = unsafe { Table::from_ref(&target_table) }; // Throws
        let len = list.len(); // Throws
        if target_table.table_type() == L::Table_Type_Embedded {
            list.clear_embedded(target_table, len); // Throws
            return;
        }
        for ndx in (0..len).rev() {
            // SAFETY: a key has no data.
            unsafe { Self::do_set(list, ndx, NULL_KEY) }; // Throws
            list.tree().erase(ndx); // Throws
        }
        list.set_has_unresolved(false);
    }

    /// Users do not see the unresolved links.
    fn translate_index(list: &Lst<Self>, ndx: usize) -> usize {
        // SAFETY: the tree is one of this type.
        unsafe { virtual2real_tree(list.tree().as_ptr(), ndx) }
    }
}

// ---------------------------------------------------------------------------
// Lst<ObjLink>

impl LstE for LinkE {
    const DATA_TYPE: i32 = L::DataType_TypedLink;

    unsafe fn do_set(list: &Lst<Self>, ndx: usize, target_link: ObjLink) {
        let old_link = list.get(ndx); // Throws
        let mut state = CascadeState::new(cascade_mode(old_link.key));
        let recurse = list.base().replace_backlink(old_link, target_link, &mut state); // Throws
        // SAFETY: a link has no data.
        unsafe { list.tree().set(ndx, target_link) }; // Throws
        if recurse {
            remove_recursive(list.base().table(), &mut state); // Throws
        }
    }

    unsafe fn do_insert(list: &Lst<Self>, ndx: usize, target_link: ObjLink) {
        list.base().set_backlink(target_link); // Throws
        // SAFETY: a link has no data.
        unsafe { list.tree().insert(ndx, target_link) } // Throws
    }

    fn do_remove(list: &Lst<Self>, ndx: usize) {
        let old_link = list.get(ndx); // Throws
        let mut state = CascadeState::new(cascade_mode(old_link.key));
        let recurse = list.base().remove_backlink(old_link, &mut state); // Throws
        list.tree().erase(ndx); // Throws
        if recurse {
            remove_recursive(list.base().table(), &mut state); // Throws
        }
    }
}
