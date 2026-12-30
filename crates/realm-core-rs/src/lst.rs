//! Port of `realm/list.cpp` and of the `Lst<T>` templates in list.hpp, for every element type
//! except `Mixed` (lst/mixed.rs). `LnkLst` is in lst/lnk_lst.rs.
//!
//! Every member follows the header template's calls one for one: `size()` and `do_get()` go
//! through `update_if_needed()`, the tree is changed through the members of `bpt.rs`, and
//! replication sees the same calls in the same order. What the file format depends on:
//! - `init_from_parent` allocates the tree (`new BPlusTree<T>`) before it asks the parent for the
//!   ref. `ensure_created` allows it to create the tree, so the first insert into an empty list
//!   allocates the leaf.
//! - `move(from, to)` inserts a default value at the shifted `to`, swaps, then erases `from`: the
//!   leaf grows by one element before it shrinks.
//! - `resize` inserts defaults one at a time, then removes from the back.
//! - A list of strings keeps the string index of the column in step, and lists of links keep
//!   backlinks (lst/specialized.rs).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;

use crate::abi::layout as L;
use crate::bpt::{Bpt, Tree};
use crate::collection::base::{Aggregate, CollectionBase, CollectionBaseImpl, CollectionType, ListBase, TreeCell, UpdateStatus};
use crate::collection::{do_init_from_parent, out_of_bounds};
use crate::collection_parent::elem::{self as el};
use crate::collection_parent::M;
use crate::cxx::PendingException;
use crate::dictionary::json::call_with_mixed;
use crate::error_codes::code;
use crate::libstdcxx::StdVec;
use crate::obj::Obj;
use crate::path_element::FullPath;
use crate::throw::{throw, throw_format_in, Class};
use crate::to_json::mixed_to_json;
use crate::to_string::OStream;
use crate::types::{data_type, FunctionRef};

pub(crate) mod agg;
pub(crate) mod key;
pub(crate) mod lnk_lst;
pub(crate) mod mixed;
mod specialized;

pub(crate) use key::KeyE;

const COL_ATTR_NULLABLE: i64 = 1 << 26;
const COL_ATTR_LIST: i64 = 1 << 27;
const COL_NULL: i64 = L::ColKey_null_value;

fn col_type(col: i64) -> i32 {
    ((col >> 16) & 0x3f) as i32
}

// ---------------------------------------------------------------------------
// What the lists share

/// `validate_index(msg, ndx, size)`
fn validate_index(list: &dyn CollectionBase, msg: &CStr, ndx: usize, size: usize) {
    if ndx >= size {
        out_of_bounds(list, msg, ndx, size)
    }
}

/// `throw InvalidArgument(ErrorCodes::PropertyNotNullable, util::format("List: %1", get_property_name()))`
#[cold]
fn throw_not_nullable(list: &dyn CollectionBase) -> ! {
    // The exception is allocated before the message is built.
    let pending = PendingException::new(L::Exception_SIZE);
    let name = crate::to_string::string_printable(list.property_name()); // Throws
    throw_format_in(pending, Class::InvalidArgument, code::PropertyNotNullable, c"List: %1", &[name])
}

// ---------------------------------------------------------------------------
// The element types

/// An element type of lists, except `Mixed`. The defaults are for a type that needs only the tree.
pub(crate) trait LstE: Bpt + 'static {
    /// `ColumnTypeTraits<T>::id`, which is also the type of the column.
    const DATA_TYPE: i32;
    /// Whether the column must be nullable, or `None` if both are allowed.
    const NULLABLE: Option<bool> = None;

    /// `check_column_type<T>(col)`. The null key is allowed.
    fn check_column_type(col: i64) {
        let nullable = col & COL_ATTR_NULLABLE != 0;
        let matches = col_type(col) == Self::DATA_TYPE && Self::NULLABLE.is_none_or(|expected| nullable == expected);
        if col != COL_NULL && !matches {
            crate::collection_parent::throw_invalid_column_key();
        }
    }

    /// `do_set(ndx, value)`
    ///
    /// # Safety
    /// As for [`Tree::set`]. The list must have been created.
    unsafe fn do_set(list: &Lst<Self>, ndx: usize, value: Self::V) {
        // SAFETY: same contract.
        unsafe { list.tree().set(ndx, value) } // Throws
    }

    /// `do_insert(ndx, value)`
    ///
    /// # Safety
    /// As for [`Tree::insert`]. The list must have been created.
    unsafe fn do_insert(list: &Lst<Self>, ndx: usize, value: Self::V) {
        // SAFETY: same contract.
        unsafe { list.tree().insert(ndx, value) } // Throws
    }

    /// `do_remove(ndx)`
    fn do_remove(list: &Lst<Self>, ndx: usize) {
        list.tree().erase(ndx); // Throws
    }

    /// `do_clear()`
    fn do_clear(list: &Lst<Self>) {
        list.tree().clear(); // Throws
    }

    /// `translate_index(ndx)`: the index as the user of the list sees it.
    fn translate_index(_list: &Lst<Self>, ndx: usize) -> usize {
        ndx
    }
}

macro_rules! plain {
    ($($E:ident: $data_type:ident $(, nullable: $nullable:literal)?;)*) => {$(
        impl LstE for el::$E {
            const DATA_TYPE: i32 = L::$data_type;
            $(const NULLABLE: Option<bool> = Some($nullable);)?
        }
    )*};
}
plain! {
    I64: DataType_Int, nullable: false;
    OptI64E: DataType_Int, nullable: true;
    Bool: DataType_Bool;
    OptBoolE: DataType_Bool;
    BinE: DataType_Binary;
    TsE: DataType_Timestamp;
    F32: DataType_Float;
    OptF32E: DataType_Float;
    F64: DataType_Double;
    OptF64E: DataType_Double;
    Dec: DataType_Decimal;
    OidE: DataType_ObjectId;
    OptOidE: DataType_ObjectId;
    UuidE: DataType_UUID;
    OptUuidE: DataType_UUID;
}

// ---------------------------------------------------------------------------
// Lst<T>

/// `Lst<T>`: the accessor for a list of values that are not `Mixed`.
///
/// A string or binary value from the list points into the file, so its data is readable until the
/// list changes. The list must stay in place from when it is used first.
pub(crate) struct Lst<E: Bpt> {
    state: CollectionBaseImpl,
    tree: TreeCell<E>,
}

/// Construction and the state of the accessor.
impl<E: LstE> Lst<E> {
    /// `Lst(col_key)`
    pub(crate) fn new(col: i64) -> Self {
        if col & COL_ATTR_LIST == 0 && col_type(col) != L::DataType_Mixed {
            throw(Class::InvalidArgument, code::TypeMismatch, b"Property not a list");
        }
        E::check_column_type(col); // Throws
        Lst { state: CollectionBaseImpl::new(CollectionType::List, col), tree: TreeCell::new() }
    }

    /// `Lst()`: a list without a column.
    pub(crate) fn empty() -> Self {
        Lst { state: CollectionBaseImpl::empty(CollectionType::List), tree: TreeCell::new() }
    }

    /// `Lst(obj, col_key)`
    pub(crate) fn of(owner: &Obj, col: i64) -> Self {
        let mut list = Self::new(col); // Throws
        list.state.set_owner(owner, col); // Throws
        list
    }

    /// `clone()`
    fn copy(&self) -> Self {
        Lst { state: self.state.copy(), tree: TreeCell::new() }
    }

    /// Runs `f` with `Lst(owner, col_key)`.
    pub(crate) fn with_owner<R>(owner: &Obj, col: i64, f: impl FnOnce(&Self) -> R) -> R {
        let list = Self::of(owner, col); // Throws
        f(&list) // Throws
    }

    fn base(&self) -> &CollectionBaseImpl {
        &self.state
    }

    /// `*m_tree`
    fn tree(&self) -> Tree<'_, E> {
        self.tree.get()
    }

    /// `m_tree.get()`
    fn tree_ptr(&self) -> *mut u8 {
        self.tree.as_ptr()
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

    /// `init_from_parent(allow_create)`
    fn init_from_parent(&self, allow_create: bool) -> UpdateStatus {
        self.tree.ensure(self.base()); // Throws
        self.base().update_content_version(); // Throws
        let r#ref = self.base().collection_ref(); // Throws
        // SAFETY: the ref is 0 or that of a tree of this type.
        unsafe { do_init_from_parent(self.tree.tree_ref(), r#ref, allow_create) } // Throws
    }

    /// The tree, or `None` if the list is detached.
    fn updated_tree(&self) -> Option<Tree<'_, E>> {
        // Throws
        (self.update_if_needed() != UpdateStatus::Detached).then(|| self.tree())
    }
}

/// Reading.
impl<E: LstE> Lst<E> {
    /// `size()`
    pub(crate) fn len(&self) -> usize {
        self.updated_tree().map_or(0, Tree::len) // Throws
    }

    /// `do_get(ndx, msg)`
    fn do_get(&self, ndx: usize, msg: &CStr) -> E::V {
        validate_index(self, msg, ndx, self.len()); // Throws
        self.tree().get(ndx) // Throws
    }

    /// `get(ndx)`
    pub(crate) fn get(&self, ndx: usize) -> E::V {
        self.do_get(ndx, c"get()") // Throws
    }

    /// `get_any(ndx)`
    fn get_any(&self, ndx: usize) -> M {
        E::to_mixed(self.get(ndx)) // Throws
    }

    /// `find_first(value)`: `npos` if the list does not have it.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn find_first(&self, value: E::V) -> usize {
        // SAFETY: same contract.
        self.updated_tree().and_then(|tree| unsafe { tree.find_first(value) }).unwrap_or(usize::MAX) // Throws
    }

    /// `find_any(value)`
    ///
    /// # Safety
    /// As for [`find_first`](Self::find_first).
    unsafe fn find_any(&self, value: M) -> usize {
        if value.m_type != 0 && !value.is_type(E::DATA_TYPE) {
            return usize::MAX;
        }
        // SAFETY: same contract.
        unsafe { self.find_first(self.value_of(&value)) } // Throws
    }

    fn null_value(&self) -> E::V {
        E::default_value(self.base().is_nullable())
    }

    /// The value for the members that take a `Mixed`.
    fn value_of(&self, value: &M) -> E::V {
        if value.m_type == 0 {
            self.null_value()
        } else {
            E::from_mixed(value)
        }
    }

    /// Compares two elements. The second is read first, as in C++.
    fn compare(&self, compare: unsafe fn(&E::V, &E::V) -> bool, left: usize, right: usize) -> bool {
        let right = self.tree().get(right); // Throws
        let left = self.tree().get(left); // Throws
        // SAFETY: the data of both is in the list, which does not change here.
        unsafe { compare(&left, &right) }
    }

    /// `sort(indices, ascending)`: the indices in the order of their elements.
    fn sort(&self, indices: &mut StdVec<usize>, ascending: bool) {
        self.update_if_needed(); // Throws
        // Throws
        agg::do_sort(indices, self.len(), |a, b| {
            // The right operand is read first.
            let b_value = self.tree().get(b); // Throws
            let a_value = self.tree().get(a); // Throws
            // SAFETY: the data of both is in the list, which does not change here.
            unsafe { if ascending { E::lt(&a_value, &b_value) } else { E::lt(&b_value, &a_value) } }
        });
    }

    /// `distinct(indices, sort_order)`: one index for each value.
    fn distinct(&self, indices: &mut StdVec<usize>, order: Option<bool>) {
        indices.clear();
        self.sort(indices, order.unwrap_or(true)); // Throws
        agg::distinct_tail(indices, order.is_some(), |a, b| self.compare(E::eq, a, b)); // Throws
    }
}

/// Changes. The data of a string or binary value must not be in the list, because it can move.
impl<E: LstE> Lst<E> {
    fn check_nullable(&self, value: &E::V) {
        if E::is_null(value) && !self.base().is_nullable() {
            throw_not_nullable(self);
        }
    }

    /// `set(ndx, value)`: gives the old value.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn set(&self, ndx: usize, value: E::V) -> E::V {
        self.check_nullable(&value); // Throws
        let old = self.do_get(ndx, c"set()"); // Throws
        // SAFETY: same contract. The list has a tree, because it has an element.
        unsafe {
            if let Some(replication) = self.base().replication() {
                replication.list_set(self, ndx, E::to_mixed(value)); // Throws
            }
            if !E::eq(&old, &value) {
                E::do_set(self, ndx, value); // Throws
                self.base().bump_content_version(); // Throws
            }
        }
        old
    }

    /// `insert(ndx, value)`
    ///
    /// # Safety
    /// As for [`set`](Self::set).
    pub(crate) unsafe fn insert(&self, ndx: usize, value: E::V) {
        self.check_nullable(&value); // Throws
        let len = self.len(); // Throws
        validate_index(self, c"insert()", ndx, len + 1); // Throws
        self.ensure_created(); // Throws
        // SAFETY: same contract.
        unsafe {
            if let Some(replication) = self.base().replication() {
                replication.list_insert(self, ndx, E::to_mixed(value)); // Throws
            }
            E::do_insert(self, ndx, value); // Throws
        }
        self.base().bump_content_version(); // Throws
    }

    /// `remove(ndx)`: gives the old value.
    fn remove(&self, ndx: usize) -> E::V {
        let old = self.do_get(ndx, c"remove()"); // Throws
        if let Some(replication) = self.base().replication() {
            replication.list_erase(self, ndx); // Throws
        }
        E::do_remove(self, ndx); // Throws
        self.base().bump_content_version(); // Throws
        old
    }

    /// `remove(from, to)`: from the back.
    pub(crate) fn remove_range(&self, from: usize, to: usize) {
        for ndx in (from..to).rev() {
            self.remove(ndx); // Throws
        }
    }

    /// `clear()`
    fn clear(&self) {
        // Throws
        if self.len() == 0 {
            return;
        }
        if let Some(replication) = self.base().replication() {
            replication.list_clear(self); // Throws
        }
        E::do_clear(self); // Throws
        self.base().bump_content_version(); // Throws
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
        // SAFETY: a null or default value has no data.
        unsafe { tree.insert(to, self.null_value()) }; // Throws
        tree.swap(from, to); // Throws
        tree.erase(from); // Throws
        self.base().bump_content_version(); // Throws
    }
}

impl Lst<KeyE> {
    /// `get_path()`
    pub(crate) fn path(&self) -> FullPath {
        self.base().path() // Throws
    }

    /// `nullify_linklist`: removes the first link to `target`, which the list has. The object of the
    /// list updates the content version.
    pub(crate) fn nullify_link(&self, target: i64) {
        // SAFETY: a key has no data.
        let ndx = unsafe { self.find_first(target) }; // Throws
        if let Some(replication) = self.base().replication() {
            replication.link_list_nullify(self, ndx); // Throws
        }
        self.tree().erase(ndx); // Throws
    }
}

/// `CollectionBaseImpl<LstBase>::to_json(out, mode, fn)`. `print_link` writes the links.
///
/// # Safety
/// `print_link` must be a function that takes a `const Mixed&`.
unsafe fn list_to_json(list: &dyn CollectionBase, out: &mut OStream, mode: i32, print_link: FunctionRef) {
    // The size comes first: the tree can be allocated before the stream grows.
    let len = list.len(); // Throws
    out.write(b"["); // Throws
    for ndx in 0..len {
        if ndx > 0 {
            out.write(b","); // Throws
        }
        let value = list.get_any(ndx); // Throws
        // SAFETY: same contract. The data of the value is in the list.
        unsafe {
            if value.is_type(data_type::LINK) || value.is_type(data_type::TYPED_LINK) {
                call_with_mixed(print_link, &value); // Throws
            } else {
                mixed_to_json(&value, out.as_mut_ptr(), mode);
            }
        }
    }
    out.write(b"]"); // Throws
}

impl<E: LstE> CollectionBase for Lst<E> {
    fn state(&self) -> &CollectionBaseImpl {
        &self.state
    }
    fn len(&self) -> usize {
        self.len()
    }
    fn get_any(&self, ndx: usize) -> M {
        self.get_any(ndx)
    }
    fn sort(&self, indices: &mut StdVec<usize>, ascending: bool) {
        self.sort(indices, ascending)
    }
    fn distinct(&self, indices: &mut StdVec<usize>, order: Option<bool>) {
        self.distinct(indices, order)
    }
    unsafe fn find_any(&self, value: M) -> usize {
        // SAFETY: same contract.
        unsafe { self.find_any(value) }
    }
    fn aggregate(&self, kind: Aggregate) -> Option<M> {
        agg::aggregate::<E>(self.updated_tree(), kind) // Throws
    }
    fn clear(&self) {
        self.clear()
    }
    fn update_if_needed(&self) -> UpdateStatus {
        self.update_if_needed()
    }
    unsafe fn to_json(&self, out: &mut OStream, mode: i32, print_link: FunctionRef) {
        // SAFETY: same contract.
        unsafe { list_to_json(self, out, mode, print_link) }
    }
    fn translate_index(&self, ndx: usize) -> usize {
        E::translate_index(self, ndx)
    }
    fn as_list(&self) -> Option<&dyn ListBase> {
        Some(self)
    }
}

impl<E: LstE> ListBase for Lst<E> {
    unsafe fn insert_any(&self, ndx: usize, value: M) {
        // SAFETY: same contract.
        unsafe { self.insert(ndx, self.value_of(&value)) }
    }
    unsafe fn set_any(&self, ndx: usize, value: M) {
        // SAFETY: same contract.
        unsafe { self.set(ndx, self.value_of(&value)) };
    }
    fn remove_range(&self, from: usize, to: usize) {
        self.remove_range(from, to)
    }
    fn move_element(&self, from: usize, to: usize) {
        self.move_element(from, to)
    }
    fn data_type(&self) -> i32 {
        E::DATA_TYPE
    }
}
