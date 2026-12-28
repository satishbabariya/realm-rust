//! `Dictionary`: a collection of values with sorted keys, which are strings or integers. The top
//! array has the ref of the tree of keys and that of the tree of values. A value can be a list or a
//! dictionary of its own, as in a list of `Mixed`. Each link has a backlink.
//!
//! What the file format depends on:
//! - A new dictionary allocates its top array, then the tree of values, then that of the keys. Then
//!   its owner gets the ref.
//! - `insert` adds the key, then the value. It changes an old value only after the replication and
//!   the new content version, and only if the values differ.
//! - A value that becomes a collection gets a key in the tree of values. The other values have none.
//! - `erase` removes the backlinks first, then the key, then the value.
//! - `clear` destroys the top array with all below it.
//! - `migrate` makes the two trees from a cluster tree, which is what old files have.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use core::cmp::Ordering;
use core::ffi::CStr;
use core::mem::offset_of;
use core::ptr::{addr_of_mut, null_mut};

use crate::abi::array::{Array, ArrayCell};
use crate::abi::layout as L;
use crate::bplustree::{base_create, base_init_from_ref, TreeRef};
use crate::bpt::{with_tree, Bpt, Tree};
use crate::collection::base::{CollectionBaseImpl, CollectionParent, CollectionType, UpdateStatus};
use crate::collection_parent::elem::{Elem, MixE, StrE, I64};
use crate::collection_parent::{collection_parent_d2, enable_shared_from_this, Owner};
use crate::cxx::{noexcept, operator_delete, with_object};
use crate::error_codes::code;
use crate::group;
use crate::libstdcxx::{CxxBox, StdVec};
use crate::lst::key::KeyE;
use crate::lst::mixed::{is_collection, typed_link, unresolved_to_null, validate_link};
use crate::obj::{checked_update_if_needed, CascadeState, Obj, MODE_STRONG};
use crate::shared_ptr::{InPlaceBlock, SharedPtr};
use crate::table::columns::{get_opposite_table, get_opposite_table_key, get_parent_group, remove_recursive};
use crate::table::objects::{create_linked_object, create_object};
use crate::table::{Table, COL_TYPE_LINK, COL_TYPE_MIXED};
use crate::throw::{throw, Class};
use crate::types::{data_type, Mixed, ObjLink};

pub(crate) mod agg;
pub(crate) mod base;
pub(crate) mod exports;
pub(crate) mod json;
pub(crate) mod link_values;
mod links;
mod migrate;
pub(crate) mod nested;
mod rtti;

use base::DictionaryBase;

const VPTR: usize = 0x10;
const ARRAY_PARENT_VPTR: usize = 0x188;
const COLLECTION_PARENT_VPTR: usize = 0x1b8;
const NULL_KEY: i64 = -1;

/// `Array::type_HasRefs`
const TYPE_HAS_REFS: i32 = 2;
/// The slots of the top array.
const TOP_KEYS: usize = 0;
const TOP_VALUES: usize = 1;

extern "C" {
    #[link_name = "_ZTVN5realm10DictionaryE"]
    static VTABLE: [*const u8; 0];
    #[link_name = "_ZTVSt19_Sp_counted_deleterIPN5realm10DictionaryESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_DELETER_VTABLE: [*const u8; 0];
}

/// The address point of the vtable at this offset.
fn vptr(offset: usize) -> *const u8 {
    (&raw const VTABLE).cast::<u8>().wrapping_add(offset)
}

/// A C++ `Dictionary`. A reference to one makes the promises of [`DictionaryBase`].
///
/// A string or binary from the dictionary points into the file, so its data is readable until the
/// dictionary changes.
#[repr(C)]
pub(crate) struct Dictionary {
    base: DictionaryBase,
    /// The base that the collections in the dictionary have as their parent.
    parent: CollectionParent,
    /// Null if the dictionary is not attached. The dictionary owns this array and both trees.
    top: Cell<*mut ArrayCell>,
    /// Null, or a tree of the type that `key_type` says. The parent is `top`.
    keys: Cell<*mut u8>,
    /// Null, or a `BPlusTreeMixed`. The parent is `top`.
    values: Cell<*mut u8>,
    key_type: Cell<i32>,
}
const COLLECTION_PARENT: usize = offset_of!(Dictionary, parent);
const _: () = {
    assert!(size_of::<Dictionary>() == L::Dictionary_SIZE);
    assert!(COLLECTION_PARENT == L::Dictionary_COLLECTIONPARENT_BASE);
    assert!(offset_of!(Dictionary, top) == L::Dictionary_m_dictionary_top);
    assert!(offset_of!(Dictionary, keys) == L::Dictionary_m_keys);
    assert!(offset_of!(Dictionary, values) == L::Dictionary_m_values);
    assert!(offset_of!(Dictionary, key_type) == L::Dictionary_m_key_type);
};

/// The tree of keys.
#[derive(Clone, Copy)]
enum Keys<'a> {
    Str(Tree<'a, StrE>),
    Int(Tree<'a, I64>),
}

/// `std::lower_bound`: the first index whose key is not less than `key`.
///
/// # Safety
/// The data of a string must be readable.
unsafe fn lower_bound<E: Bpt>(keys: Tree<'_, E>, key: E::V) -> usize {
    let mut first = 0;
    let mut len = keys.len();
    while len > 0 {
        let half = len / 2;
        let middle = first + half;
        // SAFETY: same contract. The other key is in the tree.
        if unsafe { E::compare(&keys.get(middle), &key) } == Some(Ordering::Less) {
            first = middle + 1;
            len -= half + 1;
        } else {
            len = half;
        }
    }
    first
}

impl<'a> Keys<'a> {
    fn tree(self) -> TreeRef<'a> {
        let tree = match self {
            Keys::Str(keys) => keys.as_ptr(),
            Keys::Int(keys) => keys.as_ptr(),
        };
        // SAFETY: this is the tree of keys.
        unsafe { TreeRef::from_ptr(tree) }
    }

    fn get(self, ndx: usize) -> Mixed {
        // Throws
        match self {
            Keys::Str(keys) => StrE::to_mixed(keys.get(ndx)),
            Keys::Int(keys) => I64::to_mixed(keys.get(ndx)),
        }
    }

    /// The first index whose key is not less than `key`, which must have the type of the keys.
    ///
    /// # Safety
    /// The data of a string must be readable.
    unsafe fn lower_bound(self, key: &Mixed) -> usize {
        // SAFETY: same contract.
        unsafe {
            match self {
                Keys::Str(keys) => lower_bound(keys, key.get_string()), // Throws
                Keys::Int(keys) => lower_bound(keys, key.int_val()),    // Throws
            }
        }
    }

    /// # Safety
    /// As for [`lower_bound`](Self::lower_bound). The data must not be in the tree.
    unsafe fn insert(self, ndx: usize, key: &Mixed) {
        // SAFETY: same contract.
        unsafe {
            match self {
                Keys::Str(keys) => keys.insert(ndx, key.get_string()), // Throws
                Keys::Int(keys) => keys.insert(ndx, key.int_val()),    // Throws
            }
        }
    }

    fn erase(self, ndx: usize) {
        // Throws
        match self {
            Keys::Str(keys) => keys.erase(ndx),
            Keys::Int(keys) => keys.erase(ndx),
        }
    }
}

/// The bytes of a string. An empty slice if it is null.
///
/// # Safety
/// The data of a string in `value` must be readable during `'a`.
pub(crate) unsafe fn string_bytes<'a>(value: &Mixed) -> &'a [u8] {
    // SAFETY: same contract.
    unsafe { value.get_string().as_bytes() }.unwrap_or(&[])
}

/// `validate_key_value(key)`
///
/// # Safety
/// The data of a string must be readable.
unsafe fn validate_key(key: &Mixed) {
    if !key.is_type(data_type::STRING) {
        return;
    }
    // SAFETY: same contract.
    let bytes = unsafe { string_bytes(key) };
    if bytes.first() == Some(&b'$') {
        let message = b"Dictionary::insert: key must not start with '$'";
        throw(Class::Exception, code::InvalidDictionaryKey, message);
    }
    if bytes.contains(&b'.') {
        let message = b"Dictionary::insert: key must not contain '.'";
        throw(Class::Exception, code::InvalidDictionaryKey, message);
    }
}

fn throw_stale(message: &[u8]) -> ! {
    throw(Class::StaleAccessor, code::StaleAccessor, message)
}

/// Construction and destruction.
impl Dictionary {
    /// # Safety
    /// `this` must point to a `Dictionary` as described above, during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        core::ptr::from_ref(self).cast_mut().cast()
    }

    /// What the replication takes.
    pub(crate) fn dictionary_base(&self) -> &DictionaryBase {
        &self.base
    }

    pub(crate) fn base(&self) -> &CollectionBaseImpl {
        &self.base.base
    }

    fn new(base: CollectionBaseImpl, level: u8) -> Self {
        Dictionary {
            base: DictionaryBase::new(vptr(VPTR), base),
            parent: CollectionParent::new(vptr(COLLECTION_PARENT_VPTR), level),
            top: Cell::new(null_mut()),
            keys: Cell::new(null_mut()),
            values: Cell::new(null_mut()),
            key_type: Cell::new(data_type::STRING),
        }
    }

    /// `Dictionary(col_key, level)`. If this throws, there is nothing to destroy.
    ///
    /// # Safety
    /// `this` must be writable. The dictionary must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self, col: i64, level: u8) {
        const COL_DICTIONARY: i64 = 1 << 28;
        // SAFETY: same contract.
        unsafe { this.write(Self::new(CollectionBaseImpl::new(vptr(ARRAY_PARENT_VPTR), col), level)) }
        if col & COL_DICTIONARY == 0 && crate::table::col_type(col) != COL_TYPE_MIXED {
            throw(Class::InvalidArgument, code::TypeMismatch, b"Property not a dictionary");
        }
    }

    /// `Dictionary(owner, col_key)`. If this throws, there is nothing to destroy.
    ///
    /// # Safety
    /// As for [`construct`](Self::construct).
    pub(crate) unsafe fn construct_with_owner(this: *mut Self, owner: &Obj, col: i64) {
        // SAFETY: same contract.
        unsafe {
            Self::construct(this, col, 1); // Throws
            let constructed = OnUnwind(this);
            Self::set_owner(this, owner, col); // Throws
            core::mem::forget(constructed);
        }
    }

    /// `Dictionary(alloc, col_key, ref)`: a dictionary without an owner, for reading. If this
    /// throws, there is nothing to destroy.
    ///
    /// # Safety
    /// As for [`construct`](Self::construct). `alloc` must be an allocator that outlives the
    /// dictionary, and `ref` that of a dictionary in it whose keys are strings.
    pub(crate) unsafe fn construct_with_ref(this: *mut Self, alloc: *mut u8, col: i64, r#ref: usize) {
        // SAFETY: same contract. The null object has no table.
        unsafe {
            this.write(Self::new(CollectionBaseImpl::new(vptr(ARRAY_PARENT_VPTR), col), 0));
            let base = addr_of_mut!((*this).base.base);
            CollectionBaseImpl::set_owner(base, &Obj::null(), col);
            CollectionBaseImpl::set_allocator(base, alloc);
            let constructed = OnUnwind(this);
            let dictionary = &*this;
            dictionary.new_top(); // Throws
            dictionary.top().as_ptr().init_from_ref(r#ref);
            dictionary.replace_tree(&dictionary.keys, dictionary.base().new_tree::<StrE>()); // Throws
            dictionary.new_values(); // Throws
            dictionary.set_tree_parents();
            dictionary.init_trees_from_parent(); // Throws
            core::mem::forget(constructed);
        }
    }

    /// `Dictionary(const Dictionary& other)`. The copy is not attached.
    ///
    /// # Safety
    /// As for [`construct`](Self::construct).
    pub(crate) unsafe fn copy_construct(this: *mut Self, other: &Self) {
        // SAFETY: same contract. Everything but the base is as in `new`.
        unsafe {
            let base = addr_of_mut!((*this).base);
            // The vptr of this is not used before `new` has written the others.
            let vtable = vptr(ARRAY_PARENT_VPTR);
            let empty = Self::new(CollectionBaseImpl::empty(vtable), other.parent.level());
            this.write(empty);
            CollectionBaseImpl::copy_construct(addr_of_mut!((*base).base), other.base(), vtable);
            (*this).key_type.set(other.key_type.get());
        }
    }

    /// `~Dictionary()`
    ///
    /// # Safety
    /// `this` must point to a dictionary that is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            (*this).base.set_vptrs(vptr(VPTR), vptr(ARRAY_PARENT_VPTR));
            (*this).parent.set_vptr(vptr(COLLECTION_PARENT_VPTR));
            (*this).replace_tree(&(*this).values, null_mut());
            (*this).replace_tree(&(*this).keys, null_mut());
            (*this).reset_top(null_mut());
            collection_parent_d2(addr_of_mut!((*this).parent).cast());
            DictionaryBase::destroy(addr_of_mut!((*this).base));
        }
    }

    /// `delete this`
    ///
    /// # Safety
    /// As for [`destroy`](Self::destroy). The dictionary must be from `operator new`.
    pub(crate) unsafe fn delete(this: *mut u8) {
        // SAFETY: same contract.
        unsafe {
            Self::destroy(this.cast());
            operator_delete(this, size_of::<Self>());
        }
    }

    /// `operator=(other)`. This is then not attached. The type of the keys stays as it is.
    ///
    /// # Safety
    /// `this` must be constructed, and stay in place.
    pub(crate) unsafe fn assign(this: *mut Self, other: &Self) {
        if core::ptr::eq(this, other) {
            return;
        }
        // SAFETY: same contract.
        unsafe {
            CollectionBaseImpl::assign(addr_of_mut!((*this).base.base), other.base());
            (*addr_of_mut!((*this).parent)).set_level(other.parent.level());
            (*this).reset_top(null_mut());
            (*this).base().reset_content_version();
        }
    }

    /// `set_owner(owner, col_key)`
    ///
    /// # Safety
    /// `this` must be constructed, and stay in place.
    pub(crate) unsafe fn set_owner(this: *mut Self, owner: &Obj, col: i64) {
        // SAFETY: same contract.
        unsafe {
            CollectionBaseImpl::set_owner(addr_of_mut!((*this).base.base), owner, col); // Throws
            (*this).update_key_type(); // Throws
        }
    }

    /// `set_owner(parent, index)`
    ///
    /// # Safety
    /// As for [`CollectionBaseImpl::set_owner_parent`].
    pub(crate) unsafe fn set_owner_parent(this: *mut Self, parent: SharedPtr, index: u64) {
        // SAFETY: same contract.
        unsafe {
            CollectionBaseImpl::set_owner_parent(addr_of_mut!((*this).base.base), parent, index); // Throws
            (*this).update_key_type(); // Throws
        }
    }

    /// `get_key_type()`: asks the table of the owner for the type of the keys.
    fn update_key_type(&self) {
        let col = self.base().col_key();
        // SAFETY: the table of the owner is alive as long as the dictionary is used.
        let table = unsafe { Table::from_ref(&self.base().obj_table()) }; // Throws
        let key_type = if col as u64 & u64::from(crate::table::ATTR_DICTIONARY) << 22 == 0 {
            data_type::STRING
        } else {
            table.dictionary_key_type(col)
        };
        self.key_type.set(key_type);
        if !matches!(key_type, data_type::STRING | data_type::INT) {
            let message = b"Dictionary keys can only be strings or integers";
            throw(Class::Exception, code::InvalidDictionaryKey, message);
        }
    }

    /// Runs `f` with `Dictionary(obj, col_key)`.
    pub(crate) fn with_owner<R>(owner: &Obj, col: i64, f: impl FnOnce(&Self) -> R) -> R {
        // SAFETY: this constructs a dictionary, which stays in place and is destroyed as one.
        unsafe { with_object(|this| Self::construct_with_owner(this, owner, col), Self::destroy, f) } // Throws
    }

    /// Runs `f` with `Dictionary(alloc, col_key, ref)`.
    ///
    /// # Safety
    /// `alloc` must be a valid allocator, and `ref` that of a dictionary in it.
    pub(crate) unsafe fn with_ref<R>(alloc: *mut u8, col: i64, r#ref: usize, f: impl FnOnce(&Self) -> R) -> R {
        // SAFETY: same contract. The dictionary stays in place and is destroyed as one.
        unsafe { with_object(|this| Self::construct_with_ref(this, alloc, col, r#ref), Self::destroy, f) } // Throws
    }

    /// Runs `f` with `obj->get_dictionary(col_key)`, which updates the object first.
    ///
    /// # Safety
    /// `owner` must be a constructed `Obj`, and `col` a dictionary column of it.
    pub(crate) unsafe fn with_updated_owner<R>(owner: *const Obj, col: i64, f: impl FnOnce(&Self) -> R) -> R {
        // SAFETY: same contract. The update can change the object, so this uses a copy.
        let owner = unsafe {
            checked_update_if_needed(owner); // Throws
            (*owner).clone()
        };
        Self::with_owner(&owner, col, f) // Throws
    }

    /// Runs `f` with `Dictionary(parent, index)`: the dictionary that is an element of `parent`.
    pub(crate) fn with_parent<R>(parent: &CollectionParent, index: u64, f: impl FnOnce(&Self) -> R) -> R {
        // SAFETY: this constructs a dictionary, which stays in place and is destroyed as one. The
        // parent outlives it.
        unsafe {
            let construct = |this: *mut Self| {
                let base = CollectionBaseImpl::in_parent(vptr(ARRAY_PARENT_VPTR), parent, index); // Throws
                this.write(Self::new(base, 0));
            };
            with_object(construct, Self::destroy, f) // Throws
        }
    }

    /// `new Dictionary()`: a dictionary without a column, which the caller owns.
    pub(crate) fn new_empty_unique() -> *mut Self {
        // SAFETY: this constructs a dictionary. `Dictionary()` does not throw.
        let construct = |this: *mut Self| unsafe { this.write(Self::new(CollectionBaseImpl::empty(vptr(ARRAY_PARENT_VPTR)), 0)) };
        // SAFETY: the closure constructs a dictionary.
        unsafe { CxxBox::construct(construct).into_raw() } // Throws
    }

    /// `new Dictionary(col_key, level)`, which the caller owns.
    pub(crate) fn new_unique(col: i64, level: u8) -> *mut Self {
        // SAFETY: this constructs a dictionary.
        unsafe { CxxBox::construct(|this| Self::construct(this, col, level)).into_raw() } // Throws
    }

    /// `std::make_shared<Dictionary>(..)`, with `construct` as the constructor.
    ///
    /// # Safety
    /// `construct` must construct a dictionary at its argument.
    unsafe fn make_shared(construct: impl FnOnce(*mut Self)) -> SharedPtr {
        // SAFETY: same contract. The vtable is that of the block, and the dictionary stays in it.
        unsafe {
            let dictionary = InPlaceBlock::make_shared(rtti::sp_inplace_dictionary_vtable(), construct); // Throws
            let parent = addr_of_mut!((*dictionary.get().cast::<Self>()).parent);
            enable_shared_from_this(parent.cast(), dictionary.control());
            dictionary
        }
    }

    /// `std::make_shared<Dictionary>(col_key, level)`, then `set_owner(parent, index())`.
    ///
    /// # Safety
    /// `parent` must be a `shared_ptr<CollectionParent>` that is not null.
    pub(crate) unsafe fn new_nested(parent: SharedPtr, col: i64, level: u8, index: impl FnOnce() -> u64) -> SharedPtr {
        // SAFETY: same contract.
        unsafe {
            let dictionary = Self::make_shared(|this| Self::construct(this, col, level)); // Throws
            let index = index(); // Throws
            Self::set_owner_parent(dictionary.get().cast(), parent, index); // Throws
            dictionary
        }
    }

    /// `std::make_shared<Dictionary>(owner, col_key)`
    pub(crate) fn new_shared(owner: &Obj, col: i64) -> SharedPtr {
        // SAFETY: this constructs a dictionary.
        unsafe { Self::make_shared(|this| Self::construct_with_owner(this, owner, col)) } // Throws
    }

    /// `std::make_shared<Dictionary>(*this)`
    pub(crate) fn copy_shared(&self) -> SharedPtr {
        // SAFETY: this constructs a dictionary.
        unsafe { Self::make_shared(|this| Self::copy_construct(this, self)) } // Throws
    }

    /// `clone_collection()`: a `shared_ptr` made from a `unique_ptr`.
    fn clone_shared(&self) -> [*mut u8; 2] {
        // SAFETY: this constructs a dictionary. The object of this one is a plain value, and
        // nothing changes it now.
        let copy = unsafe {
            let owner = &*self.base().obj();
            CxxBox::construct(|this| Self::construct_with_owner(this, owner, self.base().col_key())) // Throws
        };
        let owner = Owner { collection: copy.into_raw().cast(), delete: Self::delete };
        let shared = owner.into_shared(&raw const SP_DELETER_VTABLE); // Throws
        // SAFETY: the dictionary is constructed, and has this base.
        unsafe { enable_shared_from_this(shared[0].add(COLLECTION_PARENT), shared[1]) };
        shared
    }

    /// A `shared_ptr<CollectionParent>` to this dictionary, or to a copy if no `shared_ptr` owns
    /// this one.
    fn shared_parent(&self) -> SharedPtr {
        self.parent.shared_from_this().unwrap_or_else(|| {
            let copy = self.copy_shared(); // Throws
            let parent = copy.get().wrapping_add(COLLECTION_PARENT);
            copy.with_object(parent)
        })
    }
}

/// Destroys the dictionary if the rest of its constructor throws.
struct OnUnwind(*mut Dictionary);
impl Drop for OnUnwind {
    fn drop(&mut self) {
        // SAFETY: the dictionary is constructed.
        unsafe { Dictionary::destroy(self.0) }
    }
}

/// The state of the accessor.
impl Dictionary {
    /// `*m_dictionary_top`
    fn top(&self) -> &ArrayCell {
        // SAFETY: if the array is not null, it is constructed.
        unsafe { self.top.get().as_ref() }.expect("the dictionary has a top array")
    }

    fn is_top_attached(&self) -> bool {
        // SAFETY: as in `top`.
        unsafe { self.top.get().as_ref() }.is_some_and(ArrayCell::is_attached)
    }

    /// `m_dictionary_top.reset(top)`
    fn reset_top(&self, top: *mut ArrayCell) {
        let old = self.top.replace(top);
        if !old.is_null() {
            // SAFETY: the dictionary owned the array, and does not have it any more. The destructor
            // of an array does nothing.
            unsafe { operator_delete(old.cast(), size_of::<Array>()) }
        }
    }

    /// `m_dictionary_top = std::make_unique<Array>(get_alloc())`
    fn new_top(&self) {
        let alloc = self.base().allocator(); // Throws
        // SAFETY: this constructs an array. The allocator is alive as long as the dictionary is used.
        let top = unsafe { CxxBox::construct(|this: *mut ArrayCell| Array::construct(this.cast(), alloc)) }; // Throws
        self.reset_top(top.into_raw());
    }

    /// `slot.reset(tree)`, for one of the two trees.
    fn replace_tree(&self, slot: &Cell<*mut u8>, tree: *mut u8) {
        let old = slot.replace(tree);
        if !old.is_null() {
            // SAFETY: the dictionary owned the tree, and does not have it any more.
            unsafe { TreeRef::from_ptr(old).delete() }
        }
    }

    /// `m_values.reset(new BPlusTreeMixed(alloc))`
    fn new_values(&self) {
        self.replace_tree(&self.values, self.base().new_tree::<MixE>()); // Throws
        self.values().make_bplus_tree_mixed();
    }

    fn set_tree_parents(&self) {
        let top = self.top().as_array_parent();
        // SAFETY: the array lives as long as the trees are used, and has these slots.
        unsafe {
            self.keys().tree().set_parent(top, TOP_KEYS);
            TreeRef::from_ptr(self.values.get()).set_parent(top, TOP_VALUES);
        }
    }

    fn init_trees_from_parent(&self) {
        // SAFETY: the top array has the refs of such trees.
        unsafe {
            self.keys().tree().init_from_parent(); // Throws
            TreeRef::from_ptr(self.values.get()).init_from_parent(); // Throws
        }
    }

    fn keys(&self) -> Keys<'_> {
        let keys = self.keys.get();
        assert!(!keys.is_null(), "the dictionary has keys");
        // SAFETY: the tree is of the type that `key_type` says.
        unsafe {
            match self.key_type.get() {
                data_type::STRING => Keys::Str(Tree::from_ptr(keys)),
                data_type::INT => Keys::Int(Tree::from_ptr(keys)),
                _ => unreachable!("the keys are strings or integers"),
            }
        }
    }

    /// `*m_values`
    fn values(&self) -> Tree<'_, MixE> {
        let values = self.values.get();
        assert!(!values.is_null(), "the dictionary has values");
        // SAFETY: the tree is of this type.
        unsafe { Tree::from_ptr(values) }
    }

    /// `init_from_parent(allow_create)`. If this throws, the dictionary is detached.
    fn init_from_parent(&self, allow_create: bool) -> UpdateStatus {
        struct DetachOnUnwind<'a>(&'a Dictionary);
        impl Drop for DetachOnUnwind<'_> {
            fn drop(&mut self) {
                self.0.reset_top(null_mut());
            }
        }
        self.base().update_content_version(); // Throws
        let detach = DetachOnUnwind(self);
        let r#ref = self.base().collection_ref(CollectionType::Dictionary); // Throws
        if (r#ref != 0 || allow_create) && self.top.get().is_null() {
            self.new_top(); // Throws
            // SAFETY: the dictionary outlives its array.
            unsafe { self.top().set_parent(self.base().array_parent(), 0) };
            let keys = match self.key_type.get() {
                data_type::INT => self.base().new_tree::<I64>(), // Throws
                _ => self.base().new_tree::<StrE>(),             // Throws
            };
            self.replace_tree(&self.keys, keys);
            self.new_values(); // Throws
            self.set_tree_parents();
        }
        let status = if r#ref != 0 {
            // SAFETY: this is the ref of the top array of a dictionary.
            unsafe { self.top().as_ptr().init_from_ref(r#ref) };
            self.init_trees_from_parent(); // Throws
            UpdateStatus::Updated
        } else if allow_create {
            self.top().create(TYPE_HAS_REFS, false, 2, 0); // Throws
            // SAFETY: this is the tree of values.
            base_create(unsafe { TreeRef::from_ptr(self.values.get()) }); // Throws
            base_create(self.keys().tree()); // Throws
            self.top().update_parent(); // Throws
            UpdateStatus::Updated
        } else {
            self.reset_top(null_mut());
            UpdateStatus::Detached
        };
        core::mem::forget(detach);
        status
    }

    /// `do_update_if_needed(allow_create)`
    fn update_or_create(&self, allow_create: bool) -> UpdateStatus {
        // Throws
        match self.base().update_status() {
            UpdateStatus::Detached => {
                self.reset_top(null_mut());
                UpdateStatus::Detached
            }
            UpdateStatus::NoChange if self.is_top_attached() => UpdateStatus::NoChange,
            _ => self.init_from_parent(allow_create), // Throws
        }
    }

    /// `update_if_needed()`
    pub(crate) fn update_if_needed(&self) -> UpdateStatus {
        self.update_or_create(false) // Throws
    }

    /// `update()`: whether the dictionary is attached.
    pub(crate) fn update(&self) -> bool {
        self.update_if_needed() != UpdateStatus::Detached // Throws
    }

    /// `ensure_created()`
    fn ensure_created(&self) {
        // Throws
        if self.update_or_create(true) == UpdateStatus::Detached {
            throw_stale(b"Dictionary no longer exists");
        }
    }

    /// `verify()`
    fn verify(&self) {
        self.keys().tree().verify();
        // SAFETY: this is the tree of values.
        unsafe { TreeRef::from_ptr(self.values().as_ptr()) }.verify();
    }
}

/// Reading.
impl Dictionary {
    /// `get_key_data_type()`
    pub(crate) fn key_type(&self) -> i32 {
        self.key_type.get()
    }

    /// `get_value_data_type()`
    pub(crate) fn value_type(&self) -> i32 {
        crate::table::col_type(self.base().col_key())
    }

    /// `size()`
    pub(crate) fn len(&self) -> usize {
        // Throws
        if self.update() { self.values().len() } else { 0 }
    }

    /// `do_get(ndx)`: an unresolved link reads as null. The dictionary must be attached.
    pub(crate) fn value(&self, ndx: usize) -> Mixed {
        unresolved_to_null(self.values().get(ndx)) // Throws
    }

    /// `do_get_key(ndx)`. The dictionary must be attached.
    pub(crate) fn key(&self, ndx: usize) -> Mixed {
        self.keys().get(ndx) // Throws
    }

    /// `do_get_pair(ndx)`. The dictionary must be attached.
    fn pair(&self, ndx: usize) -> (Mixed, Mixed) {
        (self.key(ndx), self.value(ndx)) // Throws
    }

    /// Runs `f` with a tree of its own for one of the two trees, if the dictionary has a value.
    fn with_new_tree<E: Bpt>(&self, slot: usize, f: impl FnOnce(Tree<'_, E>)) {
        // Throws
        if self.update() {
            let r#ref = self.top().get_ref(slot);
            // SAFETY: the callers give the class of the tree that is in this slot.
            unsafe { with_tree(self.base().allocator(), |tree| base_init_from_ref(tree, r#ref), f) }
        }
    }

    /// `for_all_values(f)`
    ///
    /// # Safety
    /// `f` must not change the dictionary.
    pub(crate) unsafe fn for_each_value(&self, mut f: impl FnMut(Mixed)) {
        // SAFETY: same contract.
        self.with_new_tree::<MixE>(TOP_VALUES, |values| unsafe { values.for_each(|value, _| f(value)) })
    }

    /// `for_all_keys<StringData>(f)`, for a dictionary whose keys are strings.
    ///
    /// # Safety
    /// `f` must not change the dictionary.
    pub(crate) unsafe fn for_each_string_key(&self, mut f: impl FnMut(Mixed)) {
        // SAFETY: same contract.
        self.with_new_tree::<StrE>(TOP_KEYS, |keys| unsafe { keys.for_each(|key, _| f(StrE::to_mixed(key))) })
    }

    fn check_index(&self, message: &CStr, ndx: usize) {
        self.base.validate_index(message, ndx, self.len()); // Throws
    }

    /// `get_any(ndx)`
    pub(crate) fn get_any(&self, ndx: usize) -> Mixed {
        self.check_index(c"get_any()", ndx); // Throws
        self.value(ndx) // Throws
    }

    /// `get_pair(ndx)`: the key and the value.
    pub(crate) fn get_pair(&self, ndx: usize) -> (Mixed, Mixed) {
        self.check_index(c"get_pair()", ndx); // Throws
        self.pair(ndx) // Throws
    }

    /// `get_key(ndx)`
    pub(crate) fn get_key(&self, ndx: usize) -> Mixed {
        self.check_index(c"get_key()", ndx); // Throws
        self.key(ndx) // Throws
    }

    /// `find_first(value)`: the index of the first such value.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn find_first(&self, value: Mixed) -> Option<usize> {
        // SAFETY: same contract.
        self.update().then(|| unsafe { self.values().find_first(value) }).flatten() // Throws
    }

    fn find_link(&self, link: ObjLink) -> Option<usize> {
        // SAFETY: a link has no data.
        unsafe { self.find_first(Mixed::from_link(link)) } // Throws
    }

    /// `find_impl(key)`: the index of the first key that is not less than `key`, and that key. It is
    /// null if there is none, or if `key` has another type than the keys.
    ///
    /// # Safety
    /// The data of a string in `key` must be readable. The dictionary must be attached.
    unsafe fn key_slot(&self, key: &Mixed) -> (usize, Mixed) {
        let keys = self.keys();
        let len = keys.tree().len();
        if len == 0 || !key.is_type(self.key_type()) {
            return (len, Mixed::NULL);
        }
        // SAFETY: same contract.
        let ndx = unsafe { keys.lower_bound(key) }; // Throws
        (ndx, if ndx < len { keys.get(ndx) } else { Mixed::NULL }) // Throws
    }

    /// `do_find_key(key)`. If `key` is null, this is the size.
    ///
    /// # Safety
    /// As for [`key_slot`](Self::key_slot).
    unsafe fn key_ndx(&self, key: &Mixed) -> Option<usize> {
        // SAFETY: same contract. The other key is in the dictionary.
        unsafe {
            let (ndx, actual) = self.key_slot(key); // Throws
            MixE::eq(&actual, key).then_some(ndx)
        }
    }

    /// `find_any_key(key)`: the index of the key. It is the size if `key` is null.
    ///
    /// # Safety
    /// The data of a string in `key` must be readable.
    pub(crate) unsafe fn find_key(&self, key: &Mixed) -> Option<usize> {
        // SAFETY: same contract. The dictionary is attached if the update says so.
        noexcept(|| if self.update() { unsafe { self.key_ndx(key) } } else { None })
    }

    /// `find_value(value)`: the key of the first such value, or null.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    unsafe fn key_of_value(&self, value: Mixed) -> Mixed {
        // SAFETY: same contract.
        noexcept(|| unsafe { self.find_first(value) }.map_or(Mixed::NULL, |ndx| self.key(ndx)))
    }

    /// `try_get(key)`
    ///
    /// # Safety
    /// The data of a string in `key` must be readable.
    pub(crate) unsafe fn try_get(&self, key: &Mixed) -> Option<Mixed> {
        if !self.update() {
            return None;
        }
        // SAFETY: same contract. The dictionary is attached.
        unsafe { self.key_ndx(key) }.map(|ndx| self.value(ndx)) // Throws
    }

    /// `get(key)`
    ///
    /// # Safety
    /// As for [`try_get`](Self::try_get).
    pub(crate) unsafe fn get(&self, key: &Mixed) -> Mixed {
        // SAFETY: same contract.
        unsafe { self.try_get(key) } // Throws
            .unwrap_or_else(|| throw(Class::KeyNotFound, code::KeyNotFound, b"Dictionary::get"))
    }

    /// The object that `value` links to, or an object without a table if that is not a typed link.
    pub(super) fn linked_object(&self, value: &Mixed) -> Obj {
        let mut object = Obj::null();
        if value.is_type(data_type::TYPED_LINK) {
            // SAFETY: the table of the owner is alive as long as the dictionary is used. It has a
            // group.
            unsafe {
                let table = Table::from_ref(&self.base().obj_table()); // Throws
                group::get_object((&raw mut object).cast(), get_parent_group(table), value.link()); // Throws
            }
        }
        object
    }

    /// `get_object(key)`
    ///
    /// # Safety
    /// As for [`try_get`](Self::try_get).
    pub(crate) unsafe fn get_object(&self, key: &Mixed) -> Obj {
        // SAFETY: same contract.
        let value = unsafe { self.try_get(key) }; // Throws
        self.linked_object(&value.unwrap_or(Mixed::NULL)) // Throws
    }
}

/// Changes. The data of a string or binary argument must not be in the dictionary, because it can
/// move.
impl Dictionary {
    /// Throws if the dictionary can't have this value.
    fn check_value(&self, table: &Table, value: &Mixed) {
        let col = self.base().col_key();
        if col == L::ColKey_null_value {
            return;
        }
        let nullable = u64::from(crate::table::ATTR_NULLABLE) << 22;
        let col_type = self.value_type();
        let message: &[u8] = if value.is_null() {
            if col as u64 & nullable != 0 {
                return;
            }
            b"Dictionary::insert: Value cannot be null"
        } else if col_type == COL_TYPE_LINK && value.is_type(data_type::TYPED_LINK) {
            if get_opposite_table_key(table, col) == value.link().table {
                return;
            }
            b"Dictionary::insert: Wrong object type"
        } else if col_type != COL_TYPE_MIXED && !value.is_type(col_type) {
            b"Dictionary::insert: Wrong value type"
        } else if value.is_type(data_type::LINK) && col_type != COL_TYPE_LINK {
            b"Dictionary::insert: No target table for link"
        } else {
            return;
        };
        throw(Class::InvalidArgument, code::InvalidDictionaryValue, message)
    }

    /// `value` as it is stored: a link to an object of the target table becomes a typed link. Throws
    /// if there is no such object.
    fn check_link(&self, table: &Table, value: Mixed) -> Mixed {
        if value.is_type(data_type::TYPED_LINK) {
            if !value.link().is_unresolved() {
                validate_link(table, value.link()); // Throws
            }
            return value;
        }
        if !value.is_type(data_type::LINK) {
            return value;
        }
        let target = get_opposite_table(table, self.base().col_key()); // Throws
        // SAFETY: the target table is alive as long as the dictionary is used.
        let target = unsafe { Table::from_ref(&target) }; // Throws
        let link = ObjLink::new(value.int_val(), target.key());
        if !link.is_unresolved() && (link.key == NULL_KEY || !target.clusters.contains(link.key)) {
            throw(Class::InvalidArgument, code::KeyNotFound, b"Target object not found");
        }
        Mixed::from_link(link)
    }

    /// `insert(key, value)`: sets the value if the dictionary has the key. The result is the index
    /// of the key, and whether that is new.
    ///
    /// # Safety
    /// The data of a string or binary in `key` and `value` must be readable.
    pub(crate) unsafe fn insert(&self, key: Mixed, value: Mixed) -> (usize, bool) {
        let table = self.base().table(); // Throws
        if key.data_type() != self.key_type() {
            throw(Class::InvalidArgument, code::InvalidDictionaryKey, b"Dictionary::insert: Invalid key type");
        }
        self.check_value(table, &value); // Throws
        // SAFETY: same contract.
        unsafe { validate_key(&key) }; // Throws
        self.ensure_created(); // Throws
        let value = self.check_link(table, value); // Throws
        if self.top.get().is_null() {
            throw_stale(b"Stale dictionary");
        }
        // SAFETY: same contract. The dictionary is attached.
        unsafe { self.insert_checked(table, key, value) } // Throws
    }

    /// The rest of [`insert`](Self::insert).
    ///
    /// # Safety
    /// As for `insert`. The dictionary must be attached.
    unsafe fn insert_checked(&self, table: &Table, key: Mixed, value: Mixed) -> (usize, bool) {
        // SAFETY: same contract.
        let (ndx, inserted) = unsafe {
            let (ndx, actual_key) = self.key_slot(&key); // Throws
            let inserted = !MixE::eq(&actual_key, &key);
            if inserted {
                self.keys().insert(ndx, &key); // Throws
                self.values().insert(ndx, value); // Throws
            }
            match self.base().replication() {
                Some(replication) if inserted => replication.dictionary_insert(&self.base, ndx, key, value), // Throws
                Some(replication) => replication.dictionary_set(&self.base, ndx, key, value), // Throws
                None => {}
            }
            (ndx, inserted)
        };
        self.base().bump_content_version(); // Throws

        let mut old_link = ObjLink::NULL;
        let mut changed = true;
        if !inserted {
            let old_value = self.values().get(ndx); // Throws
            old_link = typed_link(&old_value);
            // SAFETY: same contract. The old value is in the dictionary.
            unsafe {
                changed = value.m_type != old_value.m_type || !MixE::eq(&value, &old_value);
                if changed {
                    self.values().set(ndx, value); // Throws
                }
            }
        }
        if changed && is_collection(&value) {
            self.values().give_key(ndx); // Throws
        }

        let new_link = typed_link(&value);
        if new_link != old_link {
            let mut state = CascadeState::new(MODE_STRONG);
            // Throws
            if self.base().replace_backlink(old_link, new_link, &mut state) {
                remove_recursive(table, &mut state); // Throws
            }
        }
        (ndx, inserted)
    }

    /// `operator[](key)`: the value, or null, which is then inserted.
    ///
    /// # Safety
    /// As for [`insert`](Self::insert).
    unsafe fn get_or_insert_null(&self, key: Mixed) -> Mixed {
        // SAFETY: same contract.
        unsafe {
            self.try_get(&key).unwrap_or_else(|| {
                self.insert(key, Mixed::NULL); // Throws
                Mixed::NULL
            })
        }
    }

    /// `create_and_insert_linked_object(key)`
    ///
    /// # Safety
    /// As for [`insert`](Self::insert).
    pub(crate) unsafe fn create_and_insert(&self, key: Mixed) -> Obj {
        let target = self.base().target_table(); // Throws
        // SAFETY: the target table is alive as long as the dictionary is used.
        let target = unsafe { Table::from_ref(&target) }; // Throws
        let object = if target.table_type() == L::Table_Type_Embedded {
            create_linked_object(target) // Throws
        } else {
            create_object(target, NULL_KEY, &StdVec::EMPTY) // Throws
        };
        // SAFETY: same contract. A link has no data.
        unsafe { self.insert(key, KeyE::to_mixed(object.key)) }; // Throws
        object
    }

    /// `try_erase(key)`: whether the dictionary had the key.
    ///
    /// # Safety
    /// The data of a string in `key` must be readable.
    pub(crate) unsafe fn try_erase(&self, key: Mixed) -> bool {
        // SAFETY: same contract. The dictionary is attached when the key is searched.
        unsafe {
            validate_key(&key); // Throws
            if !self.update() {
                return false;
            }
            let Some(ndx) = self.key_ndx(&key) else { return false }; // Throws
            self.do_erase(ndx, key); // Throws
        }
        true
    }

    /// `erase(key)`
    ///
    /// # Safety
    /// As for [`try_erase`](Self::try_erase).
    pub(crate) unsafe fn erase(&self, key: Mixed) {
        // SAFETY: same contract.
        unsafe {
            if !self.try_erase(key) {
                nested::throw_key_not_found(&key);
            }
        }
    }

    /// `erase(iterator)`: gives the index of the iterator that C++ returns.
    pub(crate) fn erase_at(&self, ndx: usize) -> usize {
        self.check_index(c"erase()", ndx); // Throws
        // SAFETY: the key is in the dictionary.
        unsafe { self.do_erase(ndx, self.key(ndx)) }; // Throws
        // C++ steps over the element that takes the place of the erased one.
        ndx + usize::from(ndx < self.len()) // Throws
    }

    /// `do_erase(ndx, key)`
    ///
    /// # Safety
    /// The data of a string in `key` must be readable. It can be in the dictionary.
    unsafe fn do_erase(&self, ndx: usize, key: Mixed) {
        {
            let mut state = CascadeState::new(MODE_STRONG);
            // Throws
            if self.clear_backlink(ndx, &mut state) {
                remove_recursive(self.base().table(), &mut state); // Throws
            }
        }
        if let Some(replication) = self.base().replication() {
            // SAFETY: same contract.
            unsafe { replication.dictionary_erase(&self.base, ndx, key) }; // Throws
        }
        self.keys().erase(ndx); // Throws
        self.values().erase(ndx); // Throws
        self.base().bump_content_version(); // Throws
    }

    /// `clear()`
    pub(crate) fn clear(&self) {
        let len = self.len(); // Throws
        let in_collection_column = self.base().col_key() as u64 & L::ColKey_collection_mask != 0;
        // Throws
        if let Some(replication) = self.base().replication() {
            if len > 0 || !in_collection_column || self.parent.level() > 1 {
                replication.dictionary_clear(&self.base); // Throws
            }
        }
        if len == 0 {
            return;
        }
        let mut state = CascadeState::new(MODE_STRONG);
        let recurse = self.remove_backlinks(&mut state); // Throws
        // SAFETY: the array is not used again.
        unsafe { self.top().as_ptr().destroy_deep() };
        self.reset_top(null_mut());
        self.base().set_collection_ref(0, CollectionType::Dictionary); // Throws
        if recurse {
            remove_recursive(self.base().table(), &mut state); // Throws
        }
    }
}
