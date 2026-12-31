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
use crate::btree::{BTree, Element};
use crate::collection::base::{Aggregate, CollectionBase, CollectionBaseImpl, CollectionType, ListBase, TreeCell, UpdateStatus};
use crate::collection::out_of_bounds;
use crate::collection_parent::elem::{self as el};
use crate::collection_parent::M;
use crate::dictionary::json::LinkPrinter;
use crate::error::{Error, OrThrow};
use crate::error_codes::code;
use crate::obj::Obj;
use crate::path_element::FullPath;
use crate::throw::{error_format, throw, Class};
use crate::to_json::mixed_to_json;
use crate::to_string::OStream;
use crate::types::data_type;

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
fn validate_index(list: &dyn CollectionBase, msg: &CStr, ndx: usize, size: usize) -> Result<(), Error> {
    if ndx >= size {
        return Err(out_of_bounds(list, msg, ndx, size));
    }
    Ok(())
}

/// `InvalidArgument(ErrorCodes::PropertyNotNullable, util::format("List: %1", get_property_name()))`
#[cold]
fn not_nullable(list: &dyn CollectionBase) -> Error {
    let name = crate::types::Printable::bytes(list.property_name()); // Throws
    error_format(Class::InvalidArgument, code::PropertyNotNullable, c"List: %1", &[name])
}

// ---------------------------------------------------------------------------
// The element types

/// An element type of lists, except `Mixed`. The defaults are for a type that needs only the tree.
pub(crate) trait LstE: Element + 'static {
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
    /// The list must have been created.
    fn do_set(list: &Lst<Self>, ndx: usize, value: Self::V<'_>) -> Result<(), Error> {
        list.tree().set(ndx, value); // Throws
        Ok(())
    }

    /// `do_insert(ndx, value)`
    ///
    /// The list must have been created.
    fn do_insert(list: &Lst<Self>, ndx: usize, value: Self::V<'_>) -> Result<(), Error> {
        list.tree().insert(ndx, value); // Throws
        Ok(())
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
pub(crate) struct Lst<E: Element> {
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
    fn tree(&self) -> &BTree<E> {
        self.tree.get()
    }

    /// `update_if_needed()`
    pub(crate) fn update_if_needed(&self) -> UpdateStatus {
        // Throws
        match self.base().update_status() {
            UpdateStatus::Detached => {
                self.tree.detach();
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
        self.base().update_content_version(); // Throws
        // SAFETY: the ref is that of a list of this type, which stays in its place while it is used.
        unsafe { self.tree.init(self.base(), allow_create) } // Throws
    }

    /// The tree, or `None` if the list is detached.
    fn updated_tree(&self) -> Option<&BTree<E>> {
        // Throws
        (self.update_if_needed() != UpdateStatus::Detached).then(|| self.tree())
    }
}

/// Reading.
impl<E: LstE> Lst<E> {
    /// `size()`
    pub(crate) fn len(&self) -> usize {
        self.updated_tree().map_or(0, BTree::len) // Throws
    }

    /// `do_get(ndx, msg)`
    fn do_get(&self, ndx: usize, msg: &CStr) -> Result<E::V<'_>, Error> {
        validate_index(self, msg, ndx, self.len())?;
        Ok(self.tree().get(ndx)) // Throws
    }

    /// `get(ndx)`
    pub(crate) fn get(&self, ndx: usize) -> E::V<'_> {
        self.do_get(ndx, c"get()").or_throw() // Throws
    }

    /// `get_any(ndx)`
    fn get_any(&self, ndx: usize) -> Result<M<'_>, Error> {
        self.do_get(ndx, c"get()").map(E::to_mixed)
    }

    /// `find_first(value)`: `npos` if the list does not have it.
    pub(crate) fn find_first(&self, value: E::V<'_>) -> usize {
        self.updated_tree().and_then(|tree| tree.find(value)).unwrap_or(usize::MAX) // Throws
    }

    /// `find_any(value)`
    fn find_any(&self, value: M) -> usize {
        if !value.is_null() && !value.is_type(E::DATA_TYPE) {
            return usize::MAX;
        }
        self.find_first(self.value_of(&value)) // Throws
    }

    fn null_value(&self) -> E::V<'static> {
        E::default_value(self.base().is_nullable())
    }

    /// The value for the members that take a `Mixed`.
    fn value_of<'a>(&self, value: &M<'a>) -> E::V<'a> {
        if value.is_null() {
            E::default_value(self.base().is_nullable())
        } else {
            E::from_mixed(value)
        }
    }

}

/// Changes. The data of a string or binary value must not be in the list, because it can move.
impl<E: LstE> Lst<E> {
    fn check_nullable(&self, value: &E::V<'_>) -> Result<(), Error> {
        if E::is_null(value) && !self.base().is_nullable() {
            return Err(not_nullable(self));
        }
        Ok(())
    }

    /// `set(ndx, value)`: gives the old value.
    pub(crate) fn set(&self, ndx: usize, value: E::V<'_>) -> Result<E::V<'_>, Error> {
        self.check_nullable(&value)?;
        let old = self.do_get(ndx, c"set()")?; // Throws
        if let Some(replication) = self.base().replication() {
            replication.list_set(self, ndx, E::to_mixed(value)); // Throws
        }
        if !E::eq(&old, &value) {
            E::do_set(self, ndx, value)?; // Throws
            self.base().bump_content_version(); // Throws
        }
        Ok(old)
    }

    /// `insert(ndx, value)`
    pub(crate) fn insert(&self, ndx: usize, value: E::V<'_>) -> Result<(), Error> {
        self.check_nullable(&value)?;
        let len = self.len(); // Throws
        validate_index(self, c"insert()", ndx, len + 1)?;
        self.ensure_created(); // Throws
        if let Some(replication) = self.base().replication() {
            replication.list_insert(self, ndx, E::to_mixed(value)); // Throws
        }
        E::do_insert(self, ndx, value)?; // Throws
        self.base().bump_content_version(); // Throws
        Ok(())
    }

    /// `remove(ndx)`: gives the old value.
    fn remove(&self, ndx: usize) -> Result<E::V<'_>, Error> {
        let old = self.do_get(ndx, c"remove()")?; // Throws
        if let Some(replication) = self.base().replication() {
            replication.list_erase(self, ndx); // Throws
        }
        E::do_remove(self, ndx); // Throws
        self.base().bump_content_version(); // Throws
        Ok(old)
    }

    /// `remove(from, to)`: from the back.
    pub(crate) fn remove_range(&self, from: usize, to: usize) -> Result<(), Error> {
        for ndx in (from..to).rev() {
            self.remove(ndx)?; // Throws
        }
        Ok(())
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
    fn move_element(&self, from: usize, to: usize) -> Result<(), Error> {
        let len = self.len(); // Throws
        validate_index(self, c"move()", from, len)?;
        validate_index(self, c"move()", to, len)?;
        if from == to {
            return Ok(());
        }
        if let Some(replication) = self.base().replication() {
            replication.list_move(self, from, to); // Throws
        }
        let (from, to) = if to > from { (from, to + 1) } else { (from + 1, to) };
        let tree = self.tree();
        tree.insert(to, self.null_value()); // Throws
        tree.swap(from, to); // Throws
        tree.erase(from); // Throws
        self.base().bump_content_version(); // Throws
        Ok(())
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
        let ndx = self.find_first(target); // Throws
        if let Some(replication) = self.base().replication() {
            replication.link_list_nullify(self, ndx); // Throws
        }
        self.tree().erase(ndx); // Throws
    }
}

/// `CollectionBaseImpl<LstBase>::to_json(out, mode, fn)`. `print_link` writes the links.
fn list_to_json(list: &dyn CollectionBase, out: &mut OStream, mode: i32, print_link: LinkPrinter<'_>) {
    // The size comes first: the tree can be allocated before the stream grows.
    let len = list.len(); // Throws
    out.write(b"["); // Throws
    for ndx in 0..len {
        if ndx > 0 {
            out.write(b","); // Throws
        }
        let value = list.get_any(ndx).or_throw(); // Throws
        if value.is_type(data_type::LINK) || value.is_type(data_type::TYPED_LINK) {
            print_link(out, &value); // Throws
        } else {
            mixed_to_json(&value, out, mode)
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
    fn get_any(&self, ndx: usize) -> Result<M<'_>, Error> {
        self.get_any(ndx)
    }
    fn find_any(&self, value: M) -> usize {
        self.find_any(value)
    }
    fn aggregate(&self, kind: Aggregate) -> Option<M<'_>> {
        agg::aggregate::<E>(self.updated_tree(), kind) // Throws
    }
    fn clear(&self) {
        self.clear()
    }
    fn update_if_needed(&self) -> UpdateStatus {
        self.update_if_needed()
    }
    fn to_json(&self, out: &mut OStream, mode: i32, print_link: LinkPrinter<'_>) {
        list_to_json(self, out, mode, print_link)
    }
    fn translate_index(&self, ndx: usize) -> usize {
        E::translate_index(self, ndx)
    }
    fn as_list(&self) -> Option<&dyn ListBase> {
        Some(self)
    }
}

impl<E: LstE> ListBase for Lst<E> {
    fn insert_any(&self, ndx: usize, value: M) -> Result<(), Error> {
        self.insert(ndx, self.value_of(&value))
    }
    fn set_any(&self, ndx: usize, value: M) -> Result<(), Error> {
        self.set(ndx, self.value_of(&value))?;
        Ok(())
    }
    fn remove_range(&self, from: usize, to: usize) -> Result<(), Error> {
        self.remove_range(from, to)
    }
    fn move_element(&self, from: usize, to: usize) -> Result<(), Error> {
        self.move_element(from, to)
    }
    fn data_type(&self) -> i32 {
        E::DATA_TYPE
    }
}
