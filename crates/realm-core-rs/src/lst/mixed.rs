//! `Lst<Mixed>`: a list that is also a `CollectionParent`. An element can be a list or a dictionary
//! of its own, which is found by the key that `BPlusTreeMixed` keeps beside the value. Each typed
//! link has a backlink.
//!
//! What the file format depends on:
//! - An element that becomes a collection gets a key. The other elements have none.
//! - `init_from_parent` reads the content version before it allocates the tree, which the other
//!   lists do after.
//! - `clear` of an empty nested list is still replicated.

use core::ffi::CStr;
use std::sync::{Arc, Weak};

use super::{agg, validate_index, COL_NULL};
use crate::abi::layout as L;
use crate::bplustree::TreeRef;
use crate::bpt::Tree;
use crate::collection::base::{
    Aggregate, check_level, CollectionBase, CollectionBaseImpl, CollectionParent, CollectionPtr, CollectionType, ListBase, TreeCell,
    UpdateStatus,
};
use crate::collection::do_init_from_parent;
use crate::collection_parent::elem::{Elem, MixE};
use crate::collection_parent::throw_invalid_column_key;
use crate::cxx::noexcept;
use crate::dictionary::json::element_to_json;
use crate::dictionary::nested::{salt_of, stable_index};
use crate::dictionary::Dictionary;
use crate::error_codes::code;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::obj::{CascadeState, Obj, MODE_ALL, MODE_STRONG};
use crate::path_element::{FullPath, Path, PathElement};
use crate::table::columns::remove_recursive;
use crate::table::Table;
use crate::throw::{throw, Class};
use crate::to_string::OStream;
use crate::transact_log::StableIndex;
use crate::types::{data_type, FunctionRef, Mixed, ObjLink, TableRef};

/// `Lst<Mixed>`: the accessor for such a list.
///
/// A string or binary value from the list points into the file, so its data is readable until the
/// list changes. The list must stay in place from when it is used first.
pub(crate) struct LstMixed {
    state: CollectionBaseImpl,
    tree: TreeCell<MixE>,
    /// How deep the list is nested.
    level: u8,
    /// This list, if an `Arc` has it.
    weak_self: Weak<LstMixed>,
}

/// The link in `value`, or the null link if that is not a typed link.
pub(crate) fn typed_link(value: &Mixed) -> ObjLink {
    if value.is_type(data_type::TYPED_LINK) {
        value.link()
    } else {
        ObjLink::NULL
    }
}

/// `unresolved_to_null(value)`
pub(crate) fn unresolved_to_null(value: Mixed) -> Mixed {
    if value.is_unresolved_link() {
        Mixed::NULL
    } else {
        value
    }
}

pub(crate) fn is_collection(value: &Mixed) -> bool {
    value.is_type(data_type::DICTIONARY) || value.is_type(data_type::LIST)
}

/// Construction and the state of the accessor.
impl LstMixed {
    fn base(&self) -> &CollectionBaseImpl {
        &self.state
    }

    fn from_state(state: CollectionBaseImpl, level: u8) -> Self {
        LstMixed { state, tree: TreeCell::new(), level, weak_self: Weak::new() }
    }

    /// `Lst(col_key, level)`
    pub(crate) fn new(col: i64, level: u8) -> Self {
        if col != COL_NULL && super::col_type(col) != L::DataType_Mixed {
            throw_invalid_column_key();
        }
        Self::from_state(CollectionBaseImpl::new(CollectionType::List, col), level)
    }

    /// `Lst()`: a list without a column.
    pub(crate) fn empty() -> Self {
        Self::from_state(CollectionBaseImpl::empty(CollectionType::List), 0)
    }

    /// `Lst(owner, col_key)`
    pub(crate) fn of(owner: &Obj, col: i64) -> Self {
        let mut list = Self::new(col, 1); // Throws
        list.state.set_owner(owner, col); // Throws
        list
    }

    /// `Lst(const Lst& other)`
    fn copy(&self) -> Self {
        Self::from_state(self.state.copy(), self.level)
    }

    /// The list in an `Arc`, which collections in it can have as their parent.
    pub(crate) fn into_shared(self) -> Arc<Self> {
        Arc::new_cyclic(|weak| LstMixed { weak_self: weak.clone(), ..self })
    }

    /// Runs `f` with `obj.get_list<Mixed>(col_key)`.
    pub(crate) fn with_owner<R>(owner: &Obj, col: i64, f: impl FnOnce(&Self) -> R) -> R {
        let list = Self::of(owner, col); // Throws
        f(&list) // Throws
    }

    /// Runs `f` with `Lst(parent, index)`: the list that is an element of `parent`.
    pub(crate) fn with_parent<R>(
        parent: &(dyn CollectionParent + 'static),
        index: u64,
        f: impl FnOnce(&Self) -> R,
    ) -> R {
        // SAFETY: the parent outlives the list.
        let state = unsafe { CollectionBaseImpl::in_parent(CollectionType::List, parent, index) }; // Throws
        let list = Self::from_state(state, 0);
        f(&list) // Throws
    }

    /// `std::make_shared<Lst<Mixed>>(col_key, level)`, then `set_owner(parent, index)`.
    pub(crate) fn new_nested(parent: Arc<dyn CollectionParent>, col: i64, level: u8, index: u64) -> Arc<Self> {
        let mut list = Self::new(col, level); // Throws
        list.state.set_owner_parent(parent, index); // Throws
        list.into_shared()
    }

    /// This list as a parent, or a copy if no `Arc` has this one.
    fn shared_parent(&self) -> Arc<dyn CollectionParent> {
        self.weak_self.upgrade().unwrap_or_else(|| self.copy().into_shared())
    }

    /// `*m_tree`
    fn tree(&self) -> Tree<'_, MixE> {
        self.tree.get()
    }

    /// `update_if_needed()`
    pub(crate) fn update_if_needed(&self) -> UpdateStatus {
        // Throws
        match self.base().update_status() {
            UpdateStatus::Detached => {
                self.tree.reset();
                UpdateStatus::Detached
            }
            UpdateStatus::NoChange if self.tree.is_attached() => UpdateStatus::NoChange,
            _ => self.init_from_parent(false), // Throws
        }
    }

    /// `ensure_created()`
    fn ensure_created(&self) {
        if self.base().should_update() || !self.tree.is_attached() {
            self.init_from_parent(true); // Throws
        }
    }

    /// `init_from_parent(allow_create)`. If this throws, the tree is detached.
    fn init_from_parent(&self, allow_create: bool) -> UpdateStatus {
        struct DetachOnUnwind<'a>(TreeRef<'a>);
        impl Drop for DetachOnUnwind<'_> {
            fn drop(&mut self) {
                self.0.detach();
            }
        }
        self.base().update_content_version(); // Throws
        self.tree.ensure(self.base()); // Throws
        let tree = DetachOnUnwind(self.tree.tree_ref());
        let r#ref = self.base().collection_ref(); // Throws
        // SAFETY: the ref is 0 or that of such a tree.
        let status = unsafe { do_init_from_parent(self.tree.tree_ref(), r#ref, allow_create) }; // Throws
        core::mem::forget(tree);
        status
    }

    /// The tree, or `None` if the list is detached.
    fn updated_tree(&self) -> Option<Tree<'_, MixE>> {
        // Throws
        (self.update_if_needed() != UpdateStatus::Detached).then(|| self.tree())
    }
}

/// Reading.
impl LstMixed {
    /// `size()`
    pub(crate) fn len(&self) -> usize {
        self.updated_tree().map_or(0, Tree::len) // Throws
    }

    /// The element. An unresolved link reads as null.
    fn element(&self, ndx: usize) -> Mixed {
        unresolved_to_null(self.tree().get(ndx)) // Throws
    }

    /// `do_get(ndx, msg)`
    fn do_get(&self, ndx: usize, msg: &CStr) -> Mixed {
        validate_index(self, msg, ndx, self.len()); // Throws
        self.element(ndx) // Throws
    }

    /// `get(ndx)`
    pub(crate) fn get(&self, ndx: usize) -> Mixed {
        self.do_get(ndx, c"get()") // Throws
    }

    /// `find_first(value)`: `npos` if the list does not have it. An unresolved link is found as null.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn find_first(&self, value: Mixed) -> usize {
        // Throws
        let Some(tree) = self.updated_tree() else { return usize::MAX };
        // SAFETY: same contract.
        let found = unsafe { tree.find_first(value) }; // Throws
        let unresolved = if value.is_null() {
            (0..found.unwrap_or(tree.len())).find(|&ndx| tree.get(ndx).is_unresolved_link()) // Throws
        } else {
            None
        };
        unresolved.or(found).unwrap_or(usize::MAX)
    }

    fn find_link(&self, link: ObjLink) -> Option<usize> {
        // SAFETY: a link has no data.
        let ndx = unsafe { self.find_first(Mixed::from_link(link)) }; // Throws
        (ndx != usize::MAX).then_some(ndx)
    }

    /// Compares two elements. The first is read first.
    fn compare(&self, compare: unsafe fn(&Mixed, &Mixed) -> bool, left: usize, right: usize) -> bool {
        let left = self.element(left); // Throws
        let right = self.element(right); // Throws
        // SAFETY: the data of both is in the list, which does not change here.
        unsafe { compare(&left, &right) }
    }

    /// `sort(indices, ascending)`: the indices in the order of their elements.
    fn sort(&self, indices: &mut StdVec<usize>, ascending: bool) {
        self.update_if_needed(); // Throws
        // Throws
        agg::do_sort(indices, self.len(), |a, b| {
            let (left, right) = if ascending { (a, b) } else { (b, a) };
            self.compare(MixE::lt, left, right)
        });
    }

    /// `distinct(indices, sort_order)`: one index for each value.
    fn distinct(&self, indices: &mut StdVec<usize>, order: Option<bool>) {
        indices.clear();
        self.sort(indices, order.unwrap_or(true)); // Throws
        agg::distinct_tail(indices, order.is_some(), |a, b| self.compare(MixE::eq, a, b)); // Throws
    }

    /// `to_json(out, mode, fn)`. `print_link` writes the links.
    ///
    /// # Safety
    /// `print_link` must be a function that takes a `const Mixed&`.
    pub(crate) unsafe fn to_json(&self, out: &mut OStream, mode: i32, print_link: FunctionRef) {
        // The size comes after this: the stream can grow before the tree is allocated.
        out.write(b"["); // Throws
        for ndx in 0..self.len() {
            if ndx > 0 {
                out.write(b","); // Throws
            }
            let value = self.tree().get(ndx); // Throws
            // SAFETY: same contract. The value is from the list, and the table is that of the owner.
            unsafe { element_to_json(self.base().obj_table(), stable_index(ndx as i64), &value, out, mode, print_link) }
        }
        out.write(b"]"); // Throws
    }
}

/// Changes. The data of a string or binary value must not be in the list, because it can move.
impl LstMixed {
    /// `set(ndx, value)`: gives the old value.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn set(&self, ndx: usize, value: Mixed) -> Mixed {
        let old = self.do_get(ndx, c"set()"); // Throws
        // SAFETY: same contract. The list has a tree, because it has an element.
        unsafe {
            if let Some(replication) = self.base().replication() {
                replication.list_set(self, ndx, value); // Throws
            }
            if value.m_type != old.m_type || !MixE::eq(&value, &old) {
                self.do_set(ndx, value); // Throws
                self.give_key(ndx, &value); // Throws
                self.base().bump_content_version(); // Throws
            }
        }
        old
    }

    /// `insert(ndx, value)`
    ///
    /// # Safety
    /// As for [`set`](Self::set).
    pub(crate) unsafe fn insert(&self, ndx: usize, value: Mixed) {
        self.ensure_created(); // Throws
        let len = self.len(); // Throws
        validate_index(self, c"insert()", ndx, len + 1); // Throws
        if value.is_type(data_type::TYPED_LINK) {
            validate_link(self.base().checked_table(), value.link()); // Throws
        }
        // SAFETY: same contract.
        unsafe {
            if let Some(replication) = self.base().replication() {
                replication.list_insert(self, ndx, value); // Throws
            }
            self.do_insert(ndx, value); // Throws
        }
        self.give_key(ndx, &value); // Throws
        self.base().bump_content_version(); // Throws
    }

    /// Gives the element a key if it is a collection.
    fn give_key(&self, ndx: usize, value: &Mixed) {
        if is_collection(value) {
            self.tree().give_key(ndx); // Throws
        }
    }

    /// `do_set(ndx, value)`
    ///
    /// # Safety
    /// As for [`set`](Self::set). The list must have been created.
    unsafe fn do_set(&self, ndx: usize, value: Mixed) {
        let old_link = typed_link(&self.tree().get(ndx)); // Throws
        let new_link = typed_link(&value);
        if value.is_type(data_type::TYPED_LINK) {
            validate_link(self.base().table(), new_link); // Throws
        }
        let mode = if old_link.is_unresolved() { MODE_ALL } else { MODE_STRONG };
        let mut state = CascadeState::new(mode);
        let recurse = self.base().replace_backlink(old_link, new_link, &mut state); // Throws
        // SAFETY: same contract.
        unsafe { self.tree().set(ndx, value) }; // Throws
        if recurse {
            remove_recursive(self.base().table(), &mut state); // Throws
        }
    }

    /// `do_insert(ndx, value)`
    ///
    /// # Safety
    /// As for [`do_set`](Self::do_set).
    unsafe fn do_insert(&self, ndx: usize, value: Mixed) {
        if value.is_type(data_type::TYPED_LINK) {
            self.base().set_backlink(value.link()); // Throws
        }
        // SAFETY: same contract.
        unsafe { self.tree().insert(ndx, value) } // Throws
    }

    /// `do_remove(ndx)`
    fn do_remove(&self, ndx: usize) {
        let mut state = CascadeState::new(MODE_STRONG);
        let recurse = self.clear_backlink(ndx, &mut state); // Throws
        self.tree().erase(ndx); // Throws
        if recurse {
            remove_recursive(self.base().table(), &mut state); // Throws
        }
    }

    /// `remove(ndx)`: gives the old value.
    pub(crate) fn remove(&self, ndx: usize) -> Mixed {
        let old = self.do_get(ndx, c"remove()"); // Throws
        if let Some(replication) = self.base().replication() {
            replication.list_erase(self, ndx); // Throws
        }
        self.do_remove(ndx); // Throws
        self.base().bump_content_version(); // Throws
        old
    }

    /// `remove(from, to)`: from the back.
    fn remove_range(&self, from: usize, to: usize) {
        for ndx in (from..to).rev() {
            self.remove(ndx); // Throws
        }
    }

    /// `clear()`
    pub(crate) fn clear(&self) {
        let len = self.len(); // Throws
        let in_collection_column = self.base().col_key() as u64 & L::ColKey_collection_mask != 0;
        // Throws
        if let Some(replication) = self.base().replication() {
            if len > 0 || !in_collection_column || self.level > 1 {
                replication.list_clear(self); // Throws
            }
        }
        if len > 0 {
            let mut state = CascadeState::new(MODE_STRONG);
            let recurse = self.remove_backlinks(&mut state); // Throws
            self.tree().clear(); // Throws
            if recurse {
                remove_recursive(self.base().table(), &mut state); // Throws
            }
            self.base().bump_content_version(); // Throws
        }
    }

    /// `move(from, to)`
    fn move_element(&self, from: usize, to: usize) {
        let len = self.len(); // Throws
        validate_index(self, c"move()", from, len); // Throws
        validate_index(self, c"move()", to, len); // Throws
        if from == to {
            return;
        }
        if let Some(replication) = self.base().replication() {
            replication.list_move(self, from, to); // Throws
        }
        let (from, to) = if to > from { (from, to + 1) } else { (from + 1, to) };
        let tree = self.tree();
        // SAFETY: null has no data.
        unsafe { tree.insert(to, Mixed::NULL) }; // Throws
        tree.swap(from, to); // Throws
        tree.erase(from); // Throws
        self.base().bump_content_version(); // Throws
    }
}

/// `group->validate(link)`: throws if the group of the table does not have the object.
pub(crate) fn validate_link(table: &Table, link: ObjLink) {
    table.group().validate(link) // Throws
}

/// Links.
impl LstMixed {
    /// `clear_backlink(ndx, state)`: removes the backlinks of the element. If this is true, the
    /// objects in `state` must be removed.
    fn clear_backlink(&self, ndx: usize, state: &mut CascadeState) -> bool {
        let value = self.tree().get(ndx); // Throws
        if value.is_type(data_type::TYPED_LINK) {
            self.base().remove_backlink(value.link(), state) // Throws
        } else if value.is_type(data_type::LIST) {
            Self::with_parent(self, self.index_of(ndx), |list| list.remove_backlinks(state)) // Throws
        } else if value.is_type(data_type::DICTIONARY) {
            // Throws
            Dictionary::with_parent(self, self.index_of(ndx), |dictionary| dictionary.remove_backlinks(state))
        } else {
            false
        }
    }

    /// `remove_backlinks(state)`. The result is that of [`clear_backlink`](Self::clear_backlink).
    pub(crate) fn remove_backlinks(&self, state: &mut CascadeState) -> bool {
        // Every element is visited.
        (0..self.len()).fold(false, |recurse, ndx| self.clear_backlink(ndx, state) | recurse) // Throws
    }

    /// Whether one of the functions is true for a collection in the list.
    fn any_nested(&self, in_dictionary: impl Fn(&Dictionary) -> bool, in_list: impl Fn(&Self) -> bool) -> bool {
        // Throws
        (0..self.len()).any(|ndx| {
            let value = self.tree().get(ndx); // Throws
            if value.is_type(data_type::DICTIONARY) {
                in_dictionary(&self.dictionary_at(ndx)) // Throws
            } else if value.is_type(data_type::LIST) {
                in_list(&self.list_at(ndx)) // Throws
            } else {
                false
            }
        })
    }

    /// `nullify(link)`: removes the first link to this object, here or in a nested collection.
    pub(crate) fn nullify(&self, link: ObjLink) -> bool {
        if let Some(ndx) = self.find_link(link) {
            if let Some(replication) = self.base().replication() {
                replication.list_erase(self, ndx); // Throws
            }
            self.tree().erase(ndx); // Throws
            return true;
        }
        self.any_nested(
            |dictionary| dictionary.nullify(link),
            |list| list.nullify(link),
        ) // Throws
    }

    /// `replace_link(old_link, new_link)`: the first one, as for [`nullify`](Self::nullify).
    pub(crate) fn replace_link(&self, old_link: ObjLink, new_link: ObjLink) -> bool {
        if let Some(ndx) = self.find_link(old_link) {
            // SAFETY: a link has no data.
            unsafe { self.set(ndx, Mixed::from_link(new_link)) }; // Throws
            return true;
        }
        self.any_nested(
            |dictionary| dictionary.replace_link(old_link, new_link),
            |list| list.replace_link(old_link, new_link),
        ) // Throws
    }
}

/// Nested collections. An index of one is the key of the element.
impl LstMixed {
    fn check_nested(&self, collection_type: CollectionType) {
        if matches!(collection_type, CollectionType::Set) {
            let message = b"Set nested in List<Mixed> is not supported";
            throw(Class::IllegalOperation, code::IllegalOperation, message);
        }
        check_level(self.level); // Throws
    }

    /// `insert_collection(ndx, type)`
    pub(crate) fn insert_collection(&self, ndx: usize, collection_type: CollectionType) {
        self.check_nested(collection_type); // Throws
        // SAFETY: a collection without a ref has no data.
        unsafe { self.insert(ndx, collection_type.mixed(0)) } // Throws
    }

    /// `set_collection(ndx, type)`
    pub(crate) fn set_collection(&self, ndx: usize, collection_type: CollectionType) {
        self.check_nested(collection_type); // Throws
        // SAFETY: a collection without a ref has no data.
        unsafe { self.set(ndx, collection_type.mixed(0)) }; // Throws
    }

    /// The index of the collection that this element is.
    fn index_of(&self, ndx: usize) -> u64 {
        stable_index(self.tree().key_at(ndx)) // Throws
    }

    /// `get_dictionary(ndx)`
    pub(crate) fn dictionary_at(&self, ndx: usize) -> Arc<Dictionary> {
        self.update_if_needed(); // Throws
        let index = self.index_of(ndx); // Throws
        Dictionary::new_nested(self.shared_parent(), self.base().col_key(), self.level.wrapping_add(1), index) // Throws
    }

    /// `get_list(ndx)`
    pub(crate) fn list_at(&self, ndx: usize) -> Arc<LstMixed> {
        self.update_if_needed(); // Throws
        let index = self.index_of(ndx); // Throws
        Self::new_nested(self.shared_parent(), self.base().col_key(), self.level.wrapping_add(1), index) // Throws
    }

    /// The element that is the collection with this index.
    fn find_key(&self, index: u64) -> Option<usize> {
        self.tree().find_key(salt_of(index))
    }

    /// `find_index(index)`
    pub(crate) fn find_index(&self, index: u64) -> usize {
        self.update_if_needed(); // Throws
        self.find_key(index).unwrap_or(usize::MAX)
    }
}

impl CollectionBase for LstMixed {
    fn state(&self) -> &CollectionBaseImpl {
        &self.state
    }
    fn len(&self) -> usize {
        self.len()
    }
    fn get_any(&self, ndx: usize) -> Mixed {
        self.get(ndx)
    }
    fn sort(&self, indices: &mut StdVec<usize>, ascending: bool) {
        self.sort(indices, ascending)
    }
    fn distinct(&self, indices: &mut StdVec<usize>, order: Option<bool>) {
        self.distinct(indices, order)
    }
    unsafe fn find_any(&self, value: Mixed) -> usize {
        // SAFETY: same contract.
        unsafe { self.find_first(value) }
    }
    fn aggregate(&self, kind: Aggregate) -> Option<Mixed> {
        agg::aggregate::<MixE>(self.updated_tree(), kind) // Throws
    }
    fn clear(&self) {
        self.clear()
    }
    fn update_if_needed(&self) -> UpdateStatus {
        self.update_if_needed()
    }
    unsafe fn to_json(&self, out: &mut OStream, mode: i32, print_link: FunctionRef) {
        // SAFETY: same contract.
        unsafe { self.to_json(out, mode, print_link) }
    }
    fn insert_collection(&self, element: &PathElement, collection_type: CollectionType) {
        self.insert_collection(element.get_index(), collection_type) // Throws
    }
    fn set_collection(&self, element: &PathElement, collection_type: CollectionType) {
        self.set_collection(element.get_index(), collection_type) // Throws
    }
    fn dictionary_at(&self, element: &PathElement) -> CollectionPtr {
        self.dictionary_at(element.get_index()) // Throws
    }
    fn list_at(&self, element: &PathElement) -> CollectionPtr {
        self.list_at(element.get_index()) // Throws
    }
    fn short_path(&self) -> Path {
        self.update_if_needed(); // Throws
        self.base().short_path() // Throws
    }
    fn as_list(&self) -> Option<&dyn ListBase> {
        Some(self)
    }
    fn as_list_of_mixed(&self) -> Option<&LstMixed> {
        Some(self)
    }
}

impl ListBase for LstMixed {
    unsafe fn insert_any(&self, ndx: usize, value: Mixed) {
        // SAFETY: same contract.
        unsafe { self.insert(ndx, value) }
    }
    unsafe fn set_any(&self, ndx: usize, value: Mixed) {
        // SAFETY: same contract.
        unsafe { self.set(ndx, value) };
    }
    fn remove_range(&self, from: usize, to: usize) {
        self.remove_range(from, to)
    }
    fn move_element(&self, from: usize, to: usize) {
        self.move_element(from, to)
    }
    fn data_type(&self) -> i32 {
        L::DataType_Mixed
    }
}

impl CollectionParent for LstMixed {
    fn path(&self) -> FullPath {
        self.base().path() // Throws
    }

    fn short_path(&self) -> Path {
        CollectionBase::short_path(self) // Throws
    }

    fn stable_path(&self) -> LocalVec<StableIndex> {
        self.base().stable_path() // Throws
    }

    fn col_key(&self) -> i64 {
        self.base().col_key()
    }

    fn table(&self) -> TableRef {
        self.base().obj_table()
    }

    fn object(&self) -> &Obj {
        self.base().obj()
    }

    fn update_if_needed(&self) -> UpdateStatus {
        self.update_if_needed()
    }

    fn parent_version(&self) -> u32 {
        self.base().parent_version()
    }

    fn update_content_version(&self) {
        self.base().update_content_version()
    }

    /// `get_collection_ref(index, type)`
    fn collection_ref(&self, index: u64, collection_type: CollectionType) -> usize {
        let Some(ndx) = self.find_key(index) else {
            throw(Class::StaleAccessor, code::StaleAccessor, b"This collection is no more")
        };
        let value = self.get(ndx); // Throws
        if !value.is_type(collection_type.data_type()) {
            collection_type.throw_not_this();
        }
        value.w[0] as usize
    }

    /// `check_collection_ref(index, type)`
    fn has_collection(&self, index: u64, collection_type: CollectionType) -> bool {
        noexcept(|| self.find_key(index).is_some_and(|ndx| self.get(ndx).is_type(collection_type.data_type())))
    }

    /// `set_collection_ref(index, ref, type)`
    fn set_collection_ref(&self, index: u64, r#ref: usize, collection_type: CollectionType) {
        let Some(ndx) = self.find_key(index) else {
            throw(Class::StaleAccessor, code::StaleAccessor, b"Collection has been deleted")
        };
        // SAFETY: the value is a ref, which has no data to read.
        unsafe { self.tree().set(ndx, collection_type.mixed(r#ref)) } // Throws
    }

    /// `add_index(path, index)`
    fn add_index(&self, path: &mut Path, index: u64) {
        path.push_index(self.find_key(index).unwrap_or(usize::MAX)); // Throws
    }
}
