//! `Lst<Mixed>`: a list that is also a `CollectionParent`. An element can be a list or a dictionary
//! of its own, which is found by the key that `BPlusTreeMixed` keeps beside the value. Each typed
//! link has a backlink.
//!
//! What the file format depends on:
//! - An element that becomes a collection gets a key. The other elements have none.
//! - `init_from_parent` reads the content version before it allocates the tree, which the other
//!   lists do after.
//! - `clear` of an empty nested list is still replicated.

use core::cell::Cell;
use core::ffi::{c_char, CStr};
use core::mem::{offset_of, MaybeUninit};
use core::ptr::{addr_of_mut, null_mut};

use super::{agg, cbi_copy_c2, cbi_d2, ListBase, COL_NULL};
use crate::abi::layout as L;
use crate::bplustree::TreeRef;
use crate::bpt::{export, Tree};
use crate::collection::base::{CollectionBaseImpl, CollectionParent, CollectionType, UpdateStatus};
use crate::collection::do_init_from_parent;
use crate::collection_parent::elem::{Elem, MixE};
use crate::collection_parent::set_t::{sp_fn, OptBoolArg};
use crate::collection_parent::{enable_shared_from_this, throw_invalid_column_key, OptM, Owner, SpDeleter};
use crate::cxx::{noexcept, operator_delete, with_object};
use crate::dictionary::json::element_to_json;
use crate::dictionary::nested::{salt_of, stable_index};
use crate::dictionary::Dictionary;
use crate::error_codes::code;
use crate::group;
use crate::libstdcxx::{CxxBox, LocalVec, StdVec};
use crate::obj::{CascadeState, Obj, MODE_ALL, MODE_STRONG};
use crate::path_element::{FullPath, Path, PathElement};
use crate::shared_ptr::{InPlaceBlock, SharedPtr};
use crate::table::columns::{get_parent_group, remove_recursive};
use crate::table::Table;
use crate::throw::{throw, Class};
use crate::to_string::{OStream, Ostream};
use crate::types::{data_type, FunctionRef, Mixed, ObjLink, TableRef};

const VPTR: usize = 0x10;
const ARRAY_PARENT_VPTR: usize = 0x1d8;
const COLLECTION_PARENT_VPTR: usize = 0x208;

extern "C" {
    #[link_name = "_ZTVN5realm3LstINS_5MixedEEE"]
    static VTABLE: [*const u8; 0];
    #[link_name = "_ZTVSt19_Sp_counted_deleterIPN5realm3LstINS0_5MixedEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_DELETER_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_INPLACE_VTABLE: [*const u8; 0];
}

/// The address point of the vtable at this offset.
fn vptr(offset: usize) -> *const u8 {
    (&raw const VTABLE).cast::<u8>().wrapping_add(offset)
}

/// A C++ `Lst<Mixed>`. A reference to one makes the promises of [`ListBase`].
///
/// A string or binary value from the list points into the file, so its data is readable until the
/// list changes.
#[repr(C)]
pub(crate) struct LstMixed {
    list: ListBase,
    /// The base that the collections in the list have as their parent.
    parent: CollectionParent,
    /// Null, or a `BPlusTreeMixed` that the list owns.
    tree: Cell<*mut u8>,
}
/// Where the bases are.
const ARRAY_PARENT: usize = super::ARRAY_PARENT;
const COLLECTION_PARENT: usize = offset_of!(LstMixed, parent);
const _: () = {
    // The layout is that of a `Dictionary` up to the tree.
    assert!(COLLECTION_PARENT == L::Dictionary_COLLECTIONPARENT_BASE);
    assert!(offset_of!(LstMixed, tree) == COLLECTION_PARENT + L::CollectionParent_SIZE);
    assert!(size_of::<LstMixed>() == L::LstString_SIZE + L::CollectionParent_SIZE);
};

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

/// Construction, destruction and the state of the accessor.
impl LstMixed {
    /// # Safety
    /// `this` must point to a `Lst<Mixed>` as described above, during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    /// # Safety
    /// `parent` must point to the `CollectionParent` base of a `Lst<Mixed>` as described above,
    /// during `'a`.
    unsafe fn from_parent<'a>(parent: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { Self::from_ptr(parent.sub(COLLECTION_PARENT)) }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.list.as_ptr()
    }

    fn base(&self) -> &CollectionBaseImpl {
        &self.list.base
    }

    fn new(base: CollectionBaseImpl, level: u8) -> Self {
        LstMixed {
            list: ListBase { vptr: Cell::new(vptr(VPTR)), base },
            parent: CollectionParent::new(vptr(COLLECTION_PARENT_VPTR), level),
            tree: Cell::new(null_mut()),
        }
    }

    /// `Lst(col_key, level)`. If this throws, there is nothing to destroy.
    ///
    /// # Safety
    /// `this` must be writable. The list must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self, col: i64, level: u8) {
        // SAFETY: same contract.
        unsafe { this.write(Self::new(CollectionBaseImpl::new(vptr(ARRAY_PARENT_VPTR), col), level)) }
        if col != COL_NULL && super::col_type(col) != L::DataType_Mixed {
            throw_invalid_column_key();
        }
    }

    /// `std::shared_ptr<CollectionBase>(std::make_unique<Lst<Mixed>>())`: a list without a
    /// column.
    pub(crate) fn new_empty_shared() -> SharedPtr {
        let construct = |this: *mut Self| {
            // SAFETY: `this` is the new block. `Lst()` does not throw.
            unsafe { this.write(Self::new(CollectionBaseImpl::empty(vptr(ARRAY_PARENT_VPTR)), 0)) }
        };
        // SAFETY: the closure constructs a list.
        let list = unsafe { CxxBox::construct(construct) }.into_raw(); // Throws
        let owner = Owner { collection: list.cast(), delete: Self::delete };
        let shared = owner.into_shared(&raw const SP_DELETER_VTABLE); // Throws
        // SAFETY: the list is constructed, and has this base. The only reference is that of the
        // result.
        unsafe {
            enable_shared_from_this(shared[0].add(COLLECTION_PARENT), shared[1]);
            SharedPtr::from_raw(shared)
        }
    }

    /// `Lst(owner, col_key)`
    ///
    /// # Safety
    /// As for [`construct`](Self::construct).
    pub(crate) unsafe fn construct_with_owner(this: *mut Self, owner: &Obj, col: i64) {
        struct OnUnwind(*mut LstMixed);
        impl Drop for OnUnwind {
            fn drop(&mut self) {
                // SAFETY: the list is constructed.
                unsafe { LstMixed::destroy(self.0) }
            }
        }
        // SAFETY: same contract.
        unsafe {
            Self::construct(this, col, 1); // Throws
            let constructed = OnUnwind(this);
            CollectionBaseImpl::set_owner(addr_of_mut!((*this).list.base), owner, col); // Throws
            core::mem::forget(constructed);
        }
    }

    /// `Lst(const Lst& other)`
    ///
    /// # Safety
    /// As for [`construct`](Self::construct).
    unsafe fn copy_construct(this: *mut Self, other: &Self) {
        // SAFETY: same contract.
        unsafe {
            cbi_copy_c2(this.cast(), other.as_ptr());
            (*this).list.set_vptrs(vptr(VPTR), vptr(ARRAY_PARENT_VPTR));
            let parent = CollectionParent::new(vptr(COLLECTION_PARENT_VPTR), other.parent.level());
            addr_of_mut!((*this).parent).write(parent);
            addr_of_mut!((*this).tree).write(Cell::new(null_mut()));
        }
    }

    /// `~Lst()`
    ///
    /// # Safety
    /// `this` must point to a list that is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            (*this).list.set_vptrs(vptr(VPTR), vptr(ARRAY_PARENT_VPTR));
            (*this).parent.set_vptr(vptr(COLLECTION_PARENT_VPTR));
            (*this).reset_tree(null_mut());
            crate::collection_parent::collection_parent_d2(addr_of_mut!((*this).parent).cast());
            cbi_d2(this.cast());
        }
    }

    /// `delete this`
    ///
    /// # Safety
    /// As for [`destroy`](Self::destroy). The list must be from `operator new`.
    unsafe fn delete(this: *mut u8) {
        // SAFETY: same contract.
        unsafe {
            Self::destroy(this.cast());
            operator_delete(this, size_of::<Self>());
        }
    }

    /// Runs `f` with `obj.get_list<Mixed>(col_key)`.
    pub(crate) fn with_owner<R>(owner: &Obj, col: i64, f: impl FnOnce(&Self) -> R) -> R {
        // SAFETY: this constructs a list, which stays in place and is destroyed as one.
        unsafe { with_object(|this| Self::construct_with_owner(this, owner, col), Self::destroy, f) } // Throws
    }

    /// Runs `f` with `Lst(parent, index)`: the list that is an element of `parent`.
    pub(crate) fn with_parent<R>(parent: &CollectionParent, index: u64, f: impl FnOnce(&Self) -> R) -> R {
        // SAFETY: this constructs a list, which stays in place and is destroyed as one. The parent
        // outlives it.
        unsafe {
            let construct = |this: *mut Self| {
                let base = CollectionBaseImpl::in_parent(vptr(ARRAY_PARENT_VPTR), parent, index); // Throws
                this.write(Self::new(base, 0));
            };
            with_object(construct, Self::destroy, f) // Throws
        }
    }

    /// `std::make_shared<Lst<Mixed>>(col_key, level)`, then `set_owner(parent, index())`.
    ///
    /// # Safety
    /// `parent` must be a `shared_ptr<CollectionParent>` that is not null.
    pub(crate) unsafe fn new_nested(parent: SharedPtr, col: i64, level: u8, index: impl FnOnce() -> u64) -> SharedPtr {
        let vtable = (&raw const SP_INPLACE_VTABLE).cast();
        // SAFETY: same contract. The vtable is that of the block, and the list stays in it.
        unsafe {
            let list = InPlaceBlock::make_shared(vtable, |this| Self::construct(this, col, level)); // Throws
            let this = list.get().cast::<Self>();
            enable_shared_from_this(addr_of_mut!((*this).parent).cast(), list.control());
            let index = index(); // Throws
            CollectionBaseImpl::set_owner_parent(addr_of_mut!((*this).list.base), parent, index); // Throws
            list
        }
    }

    /// `std::make_shared<Lst<Mixed>>(owner, col_key)`
    pub(crate) fn new_shared(owner: &Obj, col: i64) -> SharedPtr {
        let vtable = (&raw const SP_INPLACE_VTABLE).cast();
        // SAFETY: the vtable is that of the block, and the list stays in it.
        unsafe {
            let list = InPlaceBlock::make_shared(vtable, |this| Self::construct_with_owner(this, owner, col)); // Throws
            let parent = addr_of_mut!((*list.get().cast::<Self>()).parent);
            enable_shared_from_this(parent.cast(), list.control());
            list
        }
    }

    /// `clone()`: a new list, which the caller owns.
    fn clone_unique(&self) -> *mut Self {
        // SAFETY: this constructs a list. The box has nothing to drop but the block, and that is
        // for the caller.
        unsafe { CxxBox::construct(|this| Self::copy_construct(this, self)).into_raw() } // Throws
    }

    /// `clone_collection()`: a `shared_ptr` made from the `unique_ptr` of `clone()`.
    fn clone_shared(&self) -> [*mut u8; 2] {
        let owner = Owner { collection: self.clone_unique().cast(), delete: Self::delete }; // Throws
        let shared = owner.into_shared(&raw const SP_DELETER_VTABLE); // Throws
        // SAFETY: the list is constructed, and has this base.
        unsafe { enable_shared_from_this(shared[0].add(COLLECTION_PARENT), shared[1]) };
        shared
    }

    /// A `shared_ptr<CollectionParent>` to this list, or to a copy if no `shared_ptr` owns this one.
    fn shared_parent(&self) -> SharedPtr {
        if let Some(shared) = self.parent.shared_from_this() {
            return shared;
        }
        let vtable = (&raw const SP_INPLACE_VTABLE).cast();
        // SAFETY: the vtable is that of the block, and the list stays in it. The result has the
        // reference of `copy`.
        unsafe {
            let copy = InPlaceBlock::make_shared(vtable, |this| Self::copy_construct(this, self)); // Throws
            let parent = addr_of_mut!((*copy.get().cast::<Self>()).parent).cast::<u8>();
            enable_shared_from_this(parent, copy.control());
            copy.with_object(parent)
        }
    }

    /// `operator=(other)` but for the tree.
    ///
    /// # Safety
    /// `this` must be a constructed list, and not be `other`.
    unsafe fn assign_base(this: *mut Self, other: &Self) {
        // SAFETY: same contract.
        unsafe {
            CollectionBaseImpl::assign(addr_of_mut!((*this).list.base), &other.list.base);
            (*addr_of_mut!((*this).parent)).set_level(other.parent.level());
        }
    }

    fn try_tree(&self) -> Option<Tree<'_, MixE>> {
        let tree = self.tree.get();
        // SAFETY: if the tree is not null, it is one of this type.
        (!tree.is_null()).then(|| unsafe { Tree::from_ptr(tree) })
    }

    /// `*m_tree`
    fn tree(&self) -> Tree<'_, MixE> {
        self.try_tree().expect("the list has a tree")
    }

    fn has_attached_tree(&self) -> bool {
        self.try_tree().is_some_and(|tree| tree.is_attached())
    }

    /// `m_tree.reset(tree)`
    fn reset_tree(&self, tree: *mut u8) {
        let old = self.tree.replace(tree);
        if !old.is_null() {
            // SAFETY: the list owned the tree, and does not have it any more.
            unsafe { TreeRef::from_ptr(old).delete() }
        }
    }

    /// `update_if_needed()`
    pub(crate) fn update_if_needed(&self) -> UpdateStatus {
        // Throws
        match self.base().update_status() {
            UpdateStatus::Detached => {
                self.reset_tree(null_mut());
                UpdateStatus::Detached
            }
            UpdateStatus::NoChange if self.has_attached_tree() => UpdateStatus::NoChange,
            _ => self.init_from_parent(false), // Throws
        }
    }

    /// `ensure_created()`
    fn ensure_created(&self) {
        if self.base().should_update() || !self.has_attached_tree() {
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
        if self.tree.get().is_null() {
            self.tree.set(self.base().new_tree::<MixE>()); // Throws
            self.tree().make_bplus_tree_mixed();
        }
        // SAFETY: the tree is one of this type. The ref is 0 or that of such a tree.
        unsafe {
            let tree = DetachOnUnwind(TreeRef::from_ptr(self.tree.get()));
            let r#ref = self.base().collection_ref(CollectionType::List); // Throws
            let status = do_init_from_parent(TreeRef::from_ptr(self.tree.get()), r#ref, allow_create.into()); // Throws
            core::mem::forget(tree);
            status
        }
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
        self.list.validate_index(msg, ndx, self.len()); // Throws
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

    /// The tree for an aggregate, or null if the list is detached.
    fn aggregate_tree(&self) -> *mut u8 {
        self.updated_tree().map_or(null_mut(), Tree::as_ptr) // Throws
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
    fn distinct(&self, indices: &mut StdVec<usize>, order: OptBoolArg) {
        indices.clear();
        self.sort(indices, !order.e || order.v != 0); // Throws
        agg::distinct_tail(indices, order.e, |a, b| self.compare(MixE::eq, a, b)); // Throws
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
                replication.list_set(&self.list, ndx, value); // Throws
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
        self.list.validate_index(c"insert()", ndx, len + 1); // Throws
        if value.is_type(data_type::TYPED_LINK) {
            validate_link(self.base().checked_table(), value.link()); // Throws
        }
        // SAFETY: same contract.
        unsafe {
            if let Some(replication) = self.base().replication() {
                replication.list_insert(&self.list, ndx, value, len); // Throws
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

    fn set_null(&self, ndx: usize) {
        // SAFETY: null has no data.
        unsafe { self.set(ndx, Mixed::NULL) }; // Throws
    }

    fn insert_null(&self, ndx: usize) {
        // SAFETY: null has no data.
        unsafe { self.insert(ndx, Mixed::NULL) } // Throws
    }

    /// `remove(ndx)`: gives the old value.
    pub(crate) fn remove(&self, ndx: usize) -> Mixed {
        let old = self.do_get(ndx, c"remove()"); // Throws
        if let Some(replication) = self.base().replication() {
            replication.list_erase(&self.list, ndx); // Throws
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

    /// `resize(new_size)`
    fn resize(&self, new_len: usize) {
        let len = self.len(); // Throws
        if new_len == len {
            return;
        }
        for ndx in len..new_len {
            self.insert_null(ndx); // Throws
        }
        self.remove_range(new_len, len); // Throws
        self.base().bump_both_versions(); // Throws
    }

    /// `clear()`
    pub(crate) fn clear(&self) {
        let len = self.len(); // Throws
        let in_collection_column = self.base().col_key() as u64 & L::ColKey_collection_mask != 0;
        // Throws
        if let Some(replication) = self.base().replication() {
            if len > 0 || !in_collection_column || self.parent.level() > 1 {
                replication.list_clear(&self.list); // Throws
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
        self.list.validate_index(c"move()", from, len); // Throws
        self.list.validate_index(c"move()", to, len); // Throws
        if from == to {
            return;
        }
        if let Some(replication) = self.base().replication() {
            replication.list_move(&self.list, from, to); // Throws
        }
        let (from, to) = if to > from { (from, to + 1) } else { (from + 1, to) };
        let tree = self.tree();
        // SAFETY: null has no data.
        unsafe { tree.insert(to, Mixed::NULL) }; // Throws
        tree.swap(from, to); // Throws
        tree.erase(from); // Throws
        self.base().bump_content_version(); // Throws
    }

    /// `swap(ndx1, ndx2)`
    fn swap(&self, ndx1: usize, ndx2: usize) {
        let len = self.len(); // Throws
        self.list.validate_index(c"swap()", ndx1, len); // Throws
        self.list.validate_index(c"swap()", ndx2, len); // Throws
        if ndx1 == ndx2 {
            return;
        }
        if let Some(replication) = self.base().replication() {
            self.list.swap_repl(replication, ndx1, ndx2); // Throws
        }
        self.tree().swap(ndx1, ndx2); // Throws
        self.base().bump_content_version(); // Throws
    }
}

/// `group->validate(link)`: throws if the group of the table does not have the object.
pub(crate) fn validate_link(table: &Table, link: ObjLink) {
    // SAFETY: a table of a list has a group, which is alive.
    unsafe { group::validate(get_parent_group(table), link) } // Throws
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
            Self::with_parent(&self.parent, self.index_of(ndx), |list| list.remove_backlinks(state)) // Throws
        } else if value.is_type(data_type::DICTIONARY) {
            // Throws
            Dictionary::with_parent(&self.parent, self.index_of(ndx), |dictionary| dictionary.remove_backlinks(state))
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
                let dictionary = self.dictionary_at(ndx); // Throws
                // SAFETY: this is a dictionary, and `dictionary` keeps it alive.
                in_dictionary(unsafe { Dictionary::from_ptr(dictionary.get()) }) // Throws
            } else if value.is_type(data_type::LIST) {
                let list = self.list_at(ndx); // Throws
                // SAFETY: this is such a list, and `list` keeps it alive.
                in_list(unsafe { Self::from_ptr(list.get()) }) // Throws
            } else {
                false
            }
        })
    }

    /// `nullify(link)`: removes the first link to this object, here or in a nested collection.
    pub(crate) fn nullify(&self, link: ObjLink) -> bool {
        if let Some(ndx) = self.find_link(link) {
            if let Some(replication) = self.base().replication() {
                replication.list_erase(&self.list, ndx); // Throws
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
        self.parent.check_level(); // Throws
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
    pub(crate) fn dictionary_at(&self, ndx: usize) -> SharedPtr {
        self.update_if_needed(); // Throws
        let (parent, level) = (self.shared_parent(), self.parent.level().wrapping_add(1)); // Throws
        // SAFETY: this is such a pointer.
        unsafe { Dictionary::new_nested(parent, self.base().col_key(), level, || self.index_of(ndx)) } // Throws
    }

    /// `get_list(ndx)`
    pub(crate) fn list_at(&self, ndx: usize) -> SharedPtr {
        self.update_if_needed(); // Throws
        let (parent, level) = (self.shared_parent(), self.parent.level().wrapping_add(1)); // Throws
        // SAFETY: this is such a pointer.
        unsafe { Self::new_nested(parent, self.base().col_key(), level, || self.index_of(ndx)) } // Throws
    }

    /// The element that is the collection with this index.
    fn find_key(&self, index: u64) -> Option<usize> {
        self.tree().find_key(salt_of(index))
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

    /// `find_index(index)`
    pub(crate) fn find_index(&self, index: u64) -> usize {
        self.update_if_needed(); // Throws
        self.find_key(index).unwrap_or(usize::MAX)
    }

    /// `get_short_path()`
    fn short_path(&self) -> Path {
        self.update_if_needed(); // Throws
        self.base().short_path() // Throws
    }
}

// ---------------------------------------------------------------------------
// Exports

export!("_ZN5realm3LstINS_5MixedEEC1ERKNS_3ObjENS_6ColKeyE", unsafe fn(this: *mut LstMixed, owner: &Obj, col: i64) {
    // SAFETY: C++ passes memory for a list.
    unsafe { LstMixed::construct_with_owner(this, owner, col) }
});

/// Exports the destructors. `this` of a thunk is the base at this offset.
macro_rules! destructor {
    ($offset:expr, $destroy:literal, $delete:literal) => {
        export!($destroy, unsafe fn(this: *mut u8) {
            // SAFETY: C++ destroys the list once.
            unsafe { LstMixed::destroy(this.sub($offset).cast()) }
        });
        export!($delete, unsafe fn(this: *mut u8) {
            // SAFETY: C++ deletes the list once, and allocated it.
            unsafe { LstMixed::delete(this.sub($offset)) }
        });
    };
}
destructor!(0, "_ZN5realm3LstINS_5MixedEED1Ev", "_ZN5realm3LstINS_5MixedEED0Ev");
destructor!(ARRAY_PARENT, "_ZThn8_N5realm3LstINS_5MixedEED1Ev", "_ZThn8_N5realm3LstINS_5MixedEED0Ev");
destructor!(COLLECTION_PARENT, "_ZThn184_N5realm3LstINS_5MixedEED1Ev", "_ZThn184_N5realm3LstINS_5MixedEED0Ev");

// These results are `unique_ptr` and `shared_ptr`, which are returned in memory.
export!("_ZNK5realm3LstINS_5MixedEE5cloneEv",
    fn(result: &mut MaybeUninit<*mut LstMixed>, this: &LstMixed) -> *mut u8 {
        core::ptr::from_mut(result.write(this.clone_unique())).cast()
    }
);
export!("_ZNK5realm3LstINS_5MixedEE16clone_collectionEv",
    fn(result: &mut MaybeUninit<[*mut u8; 2]>, this: &LstMixed) -> *mut u8 {
        core::ptr::from_mut(result.write(this.clone_shared())).cast()
    }
);
export!("_ZN5realm3LstINS_5MixedEE17do_get_collectionINS_10DictionaryEEESt10shared_ptrIT_ERKNS_11PathElementE",
    fn(result: &mut MaybeUninit<SharedPtr>, this: &LstMixed, element: &PathElement) -> *mut u8 {
        core::ptr::from_mut(result.write(this.dictionary_at(element.get_index()))).cast()
    }
);
export!("_ZN5realm3LstINS_5MixedEE17do_get_collectionIS2_EESt10shared_ptrIT_ERKNS_11PathElementE",
    fn(result: &mut MaybeUninit<SharedPtr>, this: &LstMixed, element: &PathElement) -> *mut u8 {
        core::ptr::from_mut(result.write(this.list_at(element.get_index()))).cast()
    }
);
export!("_ZNK5realm3LstINS_5MixedEE14get_dictionaryERKNS_11PathElementE",
    fn(result: &mut MaybeUninit<SharedPtr>, this: &LstMixed, element: &PathElement) -> *mut u8 {
        core::ptr::from_mut(result.write(this.dictionary_at(element.get_index()))).cast()
    }
);
export!("_ZNK5realm3LstINS_5MixedEE8get_listERKNS_11PathElementE",
    fn(result: &mut MaybeUninit<SharedPtr>, this: &LstMixed, element: &PathElement) -> *mut u8 {
        core::ptr::from_mut(result.write(this.list_at(element.get_index()))).cast()
    }
);

export!("_ZN5realm3LstINS_5MixedEEaSERKS2_", unsafe fn(this: *mut LstMixed, other: &LstMixed) -> *mut LstMixed {
    if !core::ptr::eq(this, other) {
        // SAFETY: C++ passes two constructed lists, which are not the same one.
        unsafe {
            LstMixed::assign_base(this, other);
            (*this).reset_tree(null_mut());
            (*this).base().reset_content_version();
        }
    }
    this
});
// The bases have no move assignment, so only the tree moves.
export!("_ZN5realm3LstINS_5MixedEEaSEOS2_", unsafe fn(this: *mut LstMixed, other: &LstMixed) -> *mut LstMixed {
    if !core::ptr::eq(this, other) {
        // SAFETY: C++ passes two constructed lists, which are not the same one.
        unsafe {
            LstMixed::assign_base(this, other);
            (*this).reset_tree(other.tree.replace(null_mut()));
            if !(*this).tree.get().is_null() {
                TreeRef::from_ptr((*this).tree.get()).set_parent((*this).base().array_parent(), 0);
            }
        }
    }
    this
});

export!("_ZNK5realm3LstINS_5MixedEE16init_from_parentEb", fn(this: &LstMixed, allow_create: u32) -> UpdateStatus {
    // GCC leaves the upper bits of narrow argument registers undefined.
    this.init_from_parent(allow_create as u8 != 0)
});
export!("_ZNK5realm3LstINS_5MixedEE4sizeEv", fn(this: &LstMixed) -> usize { this.len() });
export!("_ZNK5realm3LstINS_5MixedEE6do_getEmPKc",
    unsafe fn(this: &LstMixed, ndx: usize, msg: *const c_char) -> Mixed {
        // SAFETY: C++ passes a string.
        this.do_get(ndx, unsafe { CStr::from_ptr(msg) })
    }
);
export!("_ZNK5realm3LstINS_5MixedEE7get_anyEm", fn(this: &LstMixed, ndx: usize) -> Mixed { this.get(ndx) });
export!("_ZNK5realm3LstINS_5MixedEE7is_nullEm", fn(this: &LstMixed, ndx: usize) -> bool { this.get(ndx).is_null() });
export!("_ZNK5realm3LstINS_5MixedEE13get_data_typeEv", fn(_this: &LstMixed) -> i32 { L::DataType_Mixed });
export!("_ZNK5realm3LstINS_5MixedEE10find_firstERKS1_", unsafe fn(this: &LstMixed, value: &Mixed) -> usize {
    // SAFETY: C++ passes a valid value.
    unsafe { this.find_first(*value) }
});
export!("_ZNK5realm3LstINS_5MixedEE8find_anyES1_", unsafe fn(this: &LstMixed, value: Mixed) -> usize {
    // SAFETY: C++ passes a valid value.
    unsafe { this.find_first(value) }
});

export!("_ZN5realm3LstINS_5MixedEE3setEmS1_", unsafe fn(this: &LstMixed, ndx: usize, value: Mixed) -> Mixed {
    // SAFETY: C++ passes a valid value.
    unsafe { this.set(ndx, value) }
});
export!("_ZN5realm3LstINS_5MixedEE7set_anyEmS1_", unsafe fn(this: &LstMixed, ndx: usize, value: Mixed) {
    // SAFETY: C++ passes a valid value.
    unsafe { this.set(ndx, value) };
});
export!("_ZN5realm3LstINS_5MixedEE6do_setEmS1_", unsafe fn(this: &LstMixed, ndx: usize, value: Mixed) {
    // SAFETY: C++ passes a valid value, after it created the list.
    unsafe { this.do_set(ndx, value) }
});
export!("_ZN5realm3LstINS_5MixedEE6insertEmS1_", unsafe fn(this: &LstMixed, ndx: usize, value: Mixed) {
    // SAFETY: C++ passes a valid value.
    unsafe { this.insert(ndx, value) }
});
export!("_ZN5realm3LstINS_5MixedEE10insert_anyEmS1_", unsafe fn(this: &LstMixed, ndx: usize, value: Mixed) {
    // SAFETY: C++ passes a valid value.
    unsafe { this.insert(ndx, value) }
});
export!("_ZN5realm3LstINS_5MixedEE9do_insertEmS1_", unsafe fn(this: &LstMixed, ndx: usize, value: Mixed) {
    // SAFETY: C++ passes a valid value, after it created the list.
    unsafe { this.do_insert(ndx, value) }
});
export!("_ZN5realm3LstINS_5MixedEE8set_nullEm", fn(this: &LstMixed, ndx: usize) { this.set_null(ndx) });
export!("_ZN5realm3LstINS_5MixedEE11insert_nullEm", fn(this: &LstMixed, ndx: usize) { this.insert_null(ndx) });
export!("_ZN5realm3LstINS_5MixedEE6resizeEm", fn(this: &LstMixed, new_len: usize) { this.resize(new_len) });
export!("_ZN5realm3LstINS_5MixedEE6removeEm", fn(this: &LstMixed, ndx: usize) -> Mixed { this.remove(ndx) });
export!("_ZN5realm3LstINS_5MixedEE6removeEmm", fn(this: &LstMixed, from: usize, to: usize) {
    this.remove_range(from, to)
});
export!("_ZN5realm3LstINS_5MixedEE9do_removeEm", fn(this: &LstMixed, ndx: usize) { this.do_remove(ndx) });
export!("_ZN5realm3LstINS_5MixedEE5clearEv", fn(this: &LstMixed) { this.clear() });
export!("_ZN5realm3LstINS_5MixedEE4moveEmm", fn(this: &LstMixed, from: usize, to: usize) { this.move_element(from, to) });
export!("_ZN5realm3LstINS_5MixedEE4swapEmm", fn(this: &LstMixed, ndx1: usize, ndx2: usize) { this.swap(ndx1, ndx2) });

export!("_ZN5realm3LstINS_5MixedEE17insert_collectionERKNS_11PathElementENS_14CollectionTypeE",
    fn(this: &LstMixed, element: &PathElement, collection_type: CollectionType) {
        this.insert_collection(element.get_index(), collection_type)
    }
);
export!("_ZN5realm3LstINS_5MixedEE14set_collectionERKNS_11PathElementENS_14CollectionTypeE",
    fn(this: &LstMixed, element: &PathElement, collection_type: CollectionType) {
        this.set_collection(element.get_index(), collection_type)
    }
);

export!("_ZNK5realm3LstINS_5MixedEE14clear_backlinkEmRNS_12CascadeStateE",
    fn(this: &LstMixed, ndx: usize, state: &mut CascadeState) -> bool { this.clear_backlink(ndx, state) }
);
export!("_ZNK5realm3LstINS_5MixedEE16remove_backlinksERNS_12CascadeStateE",
    fn(this: &LstMixed, state: &mut CascadeState) -> bool { this.remove_backlinks(state) }
);
export!("_ZN5realm3LstINS_5MixedEE7nullifyENS_7ObjLinkE", fn(this: &LstMixed, link: ObjLink) -> bool {
    this.nullify(link)
});
export!("_ZN5realm3LstINS_5MixedEE12replace_linkENS_7ObjLinkES3_",
    fn(this: &LstMixed, old_link: ObjLink, new_link: ObjLink) -> bool { this.replace_link(old_link, new_link) }
);

export!("_ZNK5realm3LstINS_5MixedEE3minEPm", fn(this: &LstMixed, ndx: Option<&mut usize>) -> OptM {
    // SAFETY: the tree is null or of this type.
    unsafe { agg::min_max::<MixE>(this.aggregate_tree(), ndx, false) }
});
export!("_ZNK5realm3LstINS_5MixedEE3maxEPm", fn(this: &LstMixed, ndx: Option<&mut usize>) -> OptM {
    // SAFETY: the tree is null or of this type.
    unsafe { agg::min_max::<MixE>(this.aggregate_tree(), ndx, true) }
});
export!("_ZNK5realm3LstINS_5MixedEE3sumEPm", fn(this: &LstMixed, count: Option<&mut usize>) -> OptM {
    // SAFETY: the tree is null or of this type.
    unsafe { agg::sum::<MixE>(this.aggregate_tree(), count) }
});
export!("_ZNK5realm3LstINS_5MixedEE3avgEPm", fn(this: &LstMixed, count: Option<&mut usize>) -> OptM {
    // SAFETY: the tree is null or of this type.
    unsafe { agg::avg::<MixE>(this.aggregate_tree(), count) }
});
export!("_ZNK5realm3LstINS_5MixedEE4sortERSt6vectorImSaImEEb",
    fn(this: &LstMixed, indices: &mut StdVec<usize>, ascending: u32) {
        // GCC leaves the upper bits of narrow argument registers undefined.
        this.sort(indices, ascending as u8 != 0)
    }
);
export!("_ZNK5realm3LstINS_5MixedEE8distinctERSt6vectorImSaImEESt8optionalIbE",
    fn(this: &LstMixed, indices: &mut StdVec<usize>, order: OptBoolArg) { this.distinct(indices, order) }
);
export!("_ZNK5realm3LstINS_5MixedEE7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKS1_EEE",
    unsafe fn(this: &LstMixed, out: *mut Ostream, mode: i32, print_link: FunctionRef) {
        // SAFETY: C++ passes a stream, and a function for links.
        unsafe { this.to_json(OStream::from_raw(out), mode, print_link) }
    }
);

/// Exports a member of `CollectionParent`, and the thunk for calls through that base.
macro_rules! parent_fn {
    ($sym:literal, $thunk:literal, fn($this:ident $(, $arg:ident: $T:ty)*) $(-> $R:ty)? $body:block) => {
        export!($sym, fn($this: &LstMixed $(, $arg: $T)*) $(-> $R)? $body);
        export!($thunk, unsafe fn(parent: *const u8 $(, $arg: $T)*) $(-> $R)? {
            // SAFETY: C++ passes this base of a list.
            let $this = unsafe { LstMixed::from_parent(parent) };
            $body
        });
    };
}
parent_fn!(
    "_ZNK5realm3LstINS_5MixedEE16update_if_neededEv", "_ZThn184_NK5realm3LstINS_5MixedEE16update_if_neededEv",
    fn(this) -> UpdateStatus { this.update_if_needed() }
);
parent_fn!(
    "_ZNK5realm3LstINS_5MixedEE18get_collection_refENS_11StableIndexENS_14CollectionTypeE",
    "_ZThn184_NK5realm3LstINS_5MixedEE18get_collection_refENS_11StableIndexENS_14CollectionTypeE",
    fn(this, index: u64, collection_type: CollectionType) -> usize { this.collection_ref(index, collection_type) }
);
parent_fn!(
    "_ZNK5realm3LstINS_5MixedEE20check_collection_refENS_11StableIndexENS_14CollectionTypeE",
    "_ZThn184_NK5realm3LstINS_5MixedEE20check_collection_refENS_11StableIndexENS_14CollectionTypeE",
    fn(this, index: u64, collection_type: CollectionType) -> bool { this.has_collection(index, collection_type) }
);
parent_fn!(
    "_ZN5realm3LstINS_5MixedEE18set_collection_refENS_11StableIndexEmNS_14CollectionTypeE",
    "_ZThn184_N5realm3LstINS_5MixedEE18set_collection_refENS_11StableIndexEmNS_14CollectionTypeE",
    fn(this, index: u64, r#ref: usize, collection_type: CollectionType) {
        this.set_collection_ref(index, r#ref, collection_type)
    }
);
parent_fn!(
    "_ZNK5realm3LstINS_5MixedEE9add_indexERSt6vectorINS_11PathElementESaIS4_EERKNS_11StableIndexE",
    "_ZThn184_NK5realm3LstINS_5MixedEE9add_indexERSt6vectorINS_11PathElementESaIS4_EERKNS_11StableIndexE",
    fn(this, path: &mut Path, index: &u64) { this.add_index(path, *index) }
);
parent_fn!(
    "_ZNK5realm3LstINS_5MixedEE10find_indexERKNS_11StableIndexE",
    "_ZThn184_NK5realm3LstINS_5MixedEE10find_indexERKNS_11StableIndexE",
    fn(this, index: &u64) -> usize { this.find_index(*index) }
);
parent_fn!(
    "_ZNK5realm3LstINS_5MixedEE8get_pathEv", "_ZThn184_NK5realm3LstINS_5MixedEE8get_pathEv",
    fn(this) -> FullPath { this.base().path() }
);
parent_fn!(
    "_ZNK5realm3LstINS_5MixedEE14get_short_pathEv", "_ZThn184_NK5realm3LstINS_5MixedEE14get_short_pathEv",
    fn(this) -> Path { this.short_path() }
);
parent_fn!(
    "_ZNK5realm3LstINS_5MixedEE15get_stable_pathEv", "_ZThn184_NK5realm3LstINS_5MixedEE15get_stable_pathEv",
    fn(this) -> LocalVec<u64> { this.base().stable_path() }
);
parent_fn!(
    "_ZNK5realm3LstINS_5MixedEE11get_col_keyEv", "_ZThn184_NK5realm3LstINS_5MixedEE11get_col_keyEv",
    fn(this) -> i64 { this.base().col_key() }
);
parent_fn!(
    "_ZNK5realm3LstINS_5MixedEE9get_tableEv", "_ZThn184_NK5realm3LstINS_5MixedEE9get_tableEv",
    fn(this) -> TableRef { this.base().obj_table() }
);
parent_fn!(
    "_ZNK5realm3LstINS_5MixedEE10get_objectEv", "_ZThn184_NK5realm3LstINS_5MixedEE10get_objectEv",
    fn(this) -> *const Obj { this.base().obj() }
);
parent_fn!(
    "_ZNK5realm3LstINS_5MixedEE14parent_versionEv", "_ZThn184_NK5realm3LstINS_5MixedEE14parent_versionEv",
    fn(this) -> u32 { this.base().parent_version() }
);
parent_fn!(
    "_ZNK5realm3LstINS_5MixedEE22update_content_versionEv",
    "_ZThn184_NK5realm3LstINS_5MixedEE22update_content_versionEv",
    fn(this) { this.base().update_content_version() }
);

// ---------------------------------------------------------------------------
// The shared_ptr control blocks

/// Exports a member of the block for a `unique_ptr`: `_Sp_counted_deleter<Lst<Mixed>*, ...>`.
macro_rules! sp_deleter_fn {
    ($member:ident, $name:literal) => {
        sp_fn!(
            MixE,
            $member,
            $name,
            "_ZTSSt14default_deleteIN5realm3LstINS0_5MixedEEEE"
        );
    };
}
export!("_ZNSt19_Sp_counted_deleterIPN5realm3LstINS0_5MixedEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv",
    unsafe fn(this: &SpDeleter) {
        if !this.object.is_null() {
            // SAFETY: the block owns the list, and C++ calls this once.
            unsafe { LstMixed::delete(this.object) }
        }
    }
);
sp_deleter_fn!(destroy, "_ZNSt19_Sp_counted_deleterIPN5realm3LstINS0_5MixedEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv");
sp_deleter_fn!(d1, "_ZNSt19_Sp_counted_deleterIPN5realm3LstINS0_5MixedEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev");
sp_deleter_fn!(d1, "_ZNSt19_Sp_counted_deleterIPN5realm3LstINS0_5MixedEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev");
sp_deleter_fn!(d0, "_ZNSt19_Sp_counted_deleterIPN5realm3LstINS0_5MixedEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev");
sp_deleter_fn!(get_deleter, "_ZNSt19_Sp_counted_deleterIPN5realm3LstINS0_5MixedEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info");

/// The block of `make_shared<Lst<Mixed>>`.
type Block = InPlaceBlock<LstMixed>;
export!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv",
    unsafe fn(this: *mut Block) {
        // SAFETY: C++ calls this once, when nothing uses the list any more.
        unsafe { LstMixed::destroy(Block::object(this)) }
    }
);
export!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv",
    unsafe fn(this: *mut Block) {
        // SAFETY: C++ frees the block once.
        unsafe { Block::free(this) }
    }
);
export!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev",
    unsafe fn(this: *mut Block) {
        // SAFETY: C++ frees the block once.
        unsafe { Block::free(this) }
    }
);
export!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev",
    fn(_this: *mut Block) {}
);
export!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev",
    fn(_this: *mut Block) {}
);
export!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info",
    unsafe fn(this: *mut Block, type_info: *const u8) -> *mut LstMixed {
        // SAFETY: C++ passes such a block and a `std::type_info`.
        unsafe { Block::get_deleter(this, type_info) }
    }
);
