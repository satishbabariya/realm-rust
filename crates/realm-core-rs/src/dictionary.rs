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

use core::cell::{Cell, OnceCell};
use core::cmp::Ordering;
use core::ffi::CStr;
use std::sync::{Arc, Weak};

use crate::error::noexcept;
use crate::abi::array::ArrayCell;
use crate::abi::layout as L;
use crate::btree::{BTree, Element};
use crate::collection::base::{CollectionBaseImpl, CollectionParent, CollectionType, UpdateStatus};
use crate::collection::out_of_bounds;
use crate::collection_parent::elem::{Elem, MixE, StrE, I64};
use crate::error_codes::code;
use crate::libstdcxx::StdVec;
use crate::lst::key::KeyE;
use crate::lst::mixed::{is_collection, typed_link, unresolved_to_null, validate_link};
use crate::obj::{checked_update_if_needed, CascadeState, Obj, MODE_STRONG};
use crate::table::columns::{get_opposite_table, get_opposite_table_key, remove_recursive};
use crate::table::objects::{create_linked_object, create_object};
use crate::table::{Table, COL_TYPE_LINK, COL_TYPE_MIXED};
use crate::throw::{throw, Class};
use crate::types::{data_type, Mixed, ObjLink};

pub(crate) mod agg;
pub(crate) mod json;
pub(crate) mod link_values;
mod links;
mod migrate;
pub(crate) mod nested;
mod parent;

const NULL_KEY: i64 = -1;

/// `Array::type_HasRefs`
const TYPE_HAS_REFS: i32 = 2;
/// The slots of the top array.
const TOP_KEYS: usize = 0;
const TOP_VALUES: usize = 1;

/// `Dictionary`: the accessor for one.
///
/// A string or binary from the dictionary points into the file, so its data is readable until the
/// dictionary changes. The dictionary must stay in place from when it is used first.
pub(crate) struct Dictionary {
    state: CollectionBaseImpl,
    /// The dictionary is attached if this is there and attached.
    nodes: OnceCell<Nodes>,
    key_type: Cell<i32>,
    /// How deep the dictionary is nested.
    level: u8,
    /// This dictionary, if an `Arc` has it.
    weak_self: Weak<Dictionary>,
}

/// The top array and the two trees, which have it as their parent. They stay in their place.
struct Nodes {
    top: Box<ArrayCell>,
    keys: Keys,
    values: BTree<MixE>,
}

impl Nodes {
    /// # Safety
    /// `alloc` must be a valid allocator that outlives this.
    unsafe fn new(alloc: *const u8, key_type: i32) -> Self {
        // SAFETY: same contract. The array lives as long as the trees, and has these slots when they are used.
        unsafe {
            let top = Box::new(ArrayCell::new(alloc));
            let parent = top.as_array_parent();
            let values = BTree::new(alloc);
            values.set_parent(parent, TOP_VALUES);
            let keys = if key_type == data_type::INT {
                let keys = BTree::new(alloc);
                keys.set_parent(parent, TOP_KEYS);
                Keys::Int(keys)
            } else {
                let keys = BTree::new(alloc);
                keys.set_parent(parent, TOP_KEYS);
                Keys::Str(keys)
            };
            Nodes { top, keys, values }
        }
    }

    fn detach(&self) {
        self.top.detach();
        self.values.detach();
        match &self.keys {
            Keys::Str(keys) => keys.detach(),
            Keys::Int(keys) => keys.detach(),
        }
    }

    /// Attaches the nodes to the dictionary at `ref`.
    ///
    /// # Safety
    /// `ref` must be that of a dictionary with this type of keys in the allocator.
    unsafe fn init_from_ref(&self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe {
            self.top.init_from_ref(r#ref);
            match &self.keys {
                Keys::Str(keys) => keys.init_from_parent(),
                Keys::Int(keys) => keys.init_from_parent(),
            };
            self.values.init_from_parent();
        }
    }

    /// Makes a dictionary without entries.
    fn create(&self) {
        self.detach();
        self.top.create(TYPE_HAS_REFS, false, 2, 0); // Throws
        self.values.create(); // Throws
        match &self.keys {
            Keys::Str(keys) => keys.create(), // Throws
            Keys::Int(keys) => keys.create(), // Throws
        }
        self.top.update_parent(); // Throws
    }
}

/// The tree of keys.
enum Keys {
    Str(BTree<StrE>),
    Int(BTree<I64>),
}

/// `std::lower_bound`: the first index whose key is not less than `key`.
///
/// # Safety
/// The data of a string must be readable.
unsafe fn lower_bound<E: Element>(keys: &BTree<E>, key: E::V) -> usize {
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

impl Keys {
    fn len(&self) -> usize {
        match self {
            Keys::Str(keys) => keys.len(),
            Keys::Int(keys) => keys.len(),
        }
    }

    fn get(&self, ndx: usize) -> Mixed {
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
    unsafe fn lower_bound(&self, key: &Mixed) -> usize {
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
    unsafe fn insert(&self, ndx: usize, key: &Mixed) {
        // SAFETY: same contract.
        unsafe {
            match self {
                Keys::Str(keys) => keys.insert(ndx, key.get_string()), // Throws
                Keys::Int(keys) => keys.insert(ndx, key.int_val()),    // Throws
            }
        }
    }

    fn erase(&self, ndx: usize) {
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

/// Construction.
impl Dictionary {
    pub(crate) fn base(&self) -> &CollectionBaseImpl {
        &self.state
    }

    fn from_state(state: CollectionBaseImpl, level: u8) -> Self {
        Dictionary {
            state,
            nodes: OnceCell::new(),
            key_type: Cell::new(data_type::STRING),
            level,
            weak_self: Weak::new(),
        }
    }

    /// `Dictionary(col_key, level)`
    pub(crate) fn new(col: i64, level: u8) -> Self {
        const COL_DICTIONARY: i64 = 1 << 28;
        if col & COL_DICTIONARY == 0 && crate::table::col_type(col) != COL_TYPE_MIXED {
            throw(Class::InvalidArgument, code::TypeMismatch, b"Property not a dictionary");
        }
        Self::from_state(CollectionBaseImpl::new(CollectionType::Dictionary, col), level)
    }

    /// `Dictionary()`: a dictionary without a column.
    pub(crate) fn empty() -> Self {
        Self::from_state(CollectionBaseImpl::empty(CollectionType::Dictionary), 0)
    }

    /// `Dictionary(owner, col_key)`
    pub(crate) fn of(owner: &Obj, col: i64) -> Self {
        let mut dictionary = Self::new(col, 1); // Throws
        dictionary.set_owner(owner, col); // Throws
        dictionary
    }

    /// `Dictionary(const Dictionary& other)`. The copy is not attached.
    pub(crate) fn copy(&self) -> Self {
        let copy = Self::from_state(self.state.copy(), self.level);
        copy.key_type.set(self.key_type.get());
        copy
    }

    /// The dictionary in an `Arc`, which collections in it can have as their parent.
    pub(crate) fn into_shared(self) -> Arc<Self> {
        Arc::new_cyclic(|weak| Dictionary { weak_self: weak.clone(), ..self })
    }

    /// `set_owner(owner, col_key)`
    pub(crate) fn set_owner(&mut self, owner: &Obj, col: i64) {
        self.state.set_owner(owner, col); // Throws
        self.update_key_type(); // Throws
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
        let dictionary = Self::of(owner, col); // Throws
        f(&dictionary) // Throws
    }

    /// Runs `f` with `Dictionary(alloc, col_key, ref)`: a dictionary without an owner, for reading.
    ///
    /// # Safety
    /// `alloc` must be a valid allocator, and `ref` that of a dictionary in it whose keys are strings.
    pub(crate) unsafe fn with_ref<R>(alloc: *mut u8, col: i64, r#ref: usize, f: impl FnOnce(&Self) -> R) -> R {
        let mut dictionary = Self::from_state(CollectionBaseImpl::new(CollectionType::Dictionary, col), 0);
        dictionary.state.set_owner(&Obj::null(), col);
        // SAFETY: same contract.
        unsafe { dictionary.state.set_allocator(alloc) };
        let dictionary = &dictionary;
        // SAFETY: same contract.
        unsafe { dictionary.nodes.get_or_init(|| Nodes::new(alloc, data_type::STRING)).init_from_ref(r#ref) };
        f(dictionary) // Throws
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
    pub(crate) fn with_parent<R>(
        parent: &(dyn CollectionParent + 'static),
        index: u64,
        f: impl FnOnce(&Self) -> R,
    ) -> R {
        // SAFETY: the parent outlives the dictionary.
        let state = unsafe { CollectionBaseImpl::in_parent(CollectionType::Dictionary, parent, index) }; // Throws
        let dictionary = Self::from_state(state, 0);
        f(&dictionary) // Throws
    }

    /// `std::make_shared<Dictionary>(col_key, level)`, then `set_owner(parent, index)`.
    pub(crate) fn new_nested(parent: Arc<dyn CollectionParent>, col: i64, level: u8, index: u64) -> Arc<Self> {
        let mut dictionary = Self::new(col, level); // Throws
        dictionary.state.set_owner_parent(parent, index); // Throws
        dictionary.update_key_type(); // Throws
        dictionary.into_shared()
    }

    /// This dictionary as a parent, or a copy if no `Arc` has this one.
    fn shared_parent(&self) -> Arc<dyn CollectionParent> {
        self.weak_self.upgrade().unwrap_or_else(|| self.copy().into_shared())
    }
}

/// The state of the accessor.
impl Dictionary {
    fn nodes(&self) -> &Nodes {
        self.nodes.get().expect("the dictionary was attached")
    }

    /// `*m_dictionary_top`
    fn top(&self) -> &ArrayCell {
        &self.nodes().top
    }

    fn is_attached(&self) -> bool {
        self.nodes.get().is_some_and(|nodes| nodes.top.is_attached())
    }

    fn detach(&self) {
        if let Some(nodes) = self.nodes.get() {
            nodes.detach();
        }
    }

    fn keys(&self) -> &Keys {
        &self.nodes().keys
    }

    /// `*m_values`
    fn values(&self) -> &BTree<MixE> {
        &self.nodes().values
    }

    /// `init_from_parent(allow_create)`. If this throws, the dictionary is detached.
    fn init_from_parent(&self, allow_create: bool) -> UpdateStatus {
        struct DetachOnUnwind<'a>(&'a Dictionary);
        impl Drop for DetachOnUnwind<'_> {
            fn drop(&mut self) {
                self.0.detach();
            }
        }
        self.base().update_content_version(); // Throws
        let detach = DetachOnUnwind(self);
        let r#ref = self.base().collection_ref(); // Throws
        if r#ref == 0 && !allow_create {
            return UpdateStatus::Detached;
        }
        let nodes = self.nodes.get_or_init(|| {
            // SAFETY: the allocator is that of the table, which outlives the dictionary. The parent is in the dictionary.
            unsafe {
                let nodes = Nodes::new(self.base().allocator(), self.key_type.get()); // Throws
                nodes.top.set_parent(self.base().array_parent(), 0);
                nodes
            }
        });
        if r#ref != 0 {
            // SAFETY: this is the ref of a dictionary.
            unsafe { nodes.init_from_ref(r#ref) }
        } else {
            nodes.create(); // Throws
        }
        core::mem::forget(detach);
        UpdateStatus::Updated
    }

    /// `do_update_if_needed(allow_create)`
    fn update_or_create(&self, allow_create: bool) -> UpdateStatus {
        // Throws
        match self.base().update_status() {
            UpdateStatus::Detached => {
                self.detach();
                UpdateStatus::Detached
            }
            UpdateStatus::NoChange if self.is_attached() => UpdateStatus::NoChange,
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

    /// `for_all_keys<StringData>(f)`, for a dictionary whose keys are strings.
    pub(crate) fn for_each_string_key(&self, f: impl FnMut(Mixed)) {
        // Throws
        if self.update() {
            self.for_each_string_key_attached(f); // Throws
        }
    }

    /// As [`for_each_string_key`](Self::for_each_string_key), for a dictionary that [`with_ref`](Self::with_ref)
    /// attached: it has no owner to update from.
    pub(crate) fn for_each_string_key_attached(&self, mut f: impl FnMut(Mixed)) {
        // SAFETY: this is the tree of keys. It gets an accessor of its own, so `f` can use the dictionary.
        let keys = unsafe { BTree::<StrE>::at(self.base().allocator(), self.top().get_ref(TOP_KEYS)) }; // Throws
        keys.for_each(|key, _| f(StrE::to_mixed(key))); // Throws
    }

    fn check_index(&self, message: &CStr, ndx: usize) {
        let len = self.len(); // Throws
        if ndx >= len {
            out_of_bounds(self, message, ndx, len)
        }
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
        self.update().then(|| unsafe { self.values().find(value) }).flatten() // Throws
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
        let len = keys.len();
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
        if !value.is_type(data_type::TYPED_LINK) {
            return Obj::null();
        }
        // SAFETY: the table of the owner is alive as long as the dictionary is used.
        let table = unsafe { Table::from_ref(&self.base().obj_table()) }; // Throws
        table.group().object(value.link()) // Throws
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
        if !self.is_attached() {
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
                Some(replication) if inserted => replication.dictionary_insert(self, ndx, key, value), // Throws
                Some(replication) => replication.dictionary_set(self, ndx, key, value), // Throws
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
            unsafe { replication.dictionary_erase(self, ndx, key) }; // Throws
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
            if len > 0 || !in_collection_column || self.level > 1 {
                replication.dictionary_clear(self); // Throws
            }
        }
        if len == 0 {
            return;
        }
        let mut state = CascadeState::new(MODE_STRONG);
        let recurse = self.remove_backlinks(&mut state); // Throws
        // SAFETY: the array is not used again.
        unsafe { self.top().as_ptr().destroy_deep() };
        self.detach();
        self.base().set_collection_ref(0); // Throws
        // C++ does not do this, so that other accessors of the dictionary go on with the freed nodes.
        self.base().bump_content_version(); // Throws
        if recurse {
            remove_recursive(self.base().table(), &mut state); // Throws
        }
    }
}
