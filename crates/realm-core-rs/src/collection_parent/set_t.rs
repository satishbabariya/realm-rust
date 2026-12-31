//! `Set<T>` (set.hpp) for the element types of `elem.rs`.
//!
//! `size()` and `get()` go through `update_if_needed()` each time, as in C++. `find_impl` is
//! libstdc++'s `lower_bound` over the set's iterators.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::elem::{BinE, Bool, Dec, OidE, OptBoolE, OptF32E, OptF64E, OptI64E, OptOidE, OptUuidE, StrE, TsE, UuidE};
use super::elem::{F32, F64, I64};
use super::{COL_ATTR_SET, M};
use crate::btree::{BTree, Element};
use crate::collection::base::{Aggregate, CollectionBase, CollectionBaseImpl, CollectionType, SetBase, TreeCell, UpdateStatus};
use crate::collection::out_of_bounds;
use crate::dictionary::json::LinkPrinter;
use crate::error::{Error, OrThrow};
use crate::error_codes::code;
use crate::lst::{LstE};
use crate::obj::Obj;
use crate::set::{invalid_null, set_to_json};
use crate::throw::{throw, Class};
use crate::to_string::OStream;

/// `std::pair<size_t, bool>`
#[derive(Clone, Copy)]
pub(crate) struct Pair {
    pub ndx: usize,
    pub ok: bool,
}

/// An element type of sets. The defaults are for a type without links.
pub(crate) trait SetElem: Element + 'static {
    /// `check_column_type<T>(col)`. The null key is allowed.
    fn check_column_type(col: i64);

    /// `do_insert(ndx, value)`
    ///
    /// The set must have been created.
    fn do_insert(set: &Set<Self>, ndx: usize, value: Self::V<'_>) -> Result<(), Error> {
        set.tree().insert(ndx, value); // Throws
        Ok(())
    }

    /// `do_erase(ndx)`
    fn do_erase(set: &Set<Self>, ndx: usize) {
        set.tree().erase(ndx); // Throws
    }

    /// `do_clear()`
    fn do_clear(set: &Set<Self>) {
        set.tree().clear(); // Throws
    }
}

macro_rules! without_links {
    ($($E:ty),*) => {$(
        impl SetElem for $E {
            fn check_column_type(col: i64) {
                <Self as LstE>::check_column_type(col) // Throws
            }
        }
    )*};
}
without_links!(I64, Bool, F32, F64, StrE, BinE, TsE, OidE, Dec, UuidE);
without_links!(OptI64E, OptBoolE, OptF32E, OptF64E, OptOidE, OptUuidE);

/// `Set<T>`: the accessor for a set.
///
/// A string or binary value from the set points into the file, so its data is readable until the
/// set changes. The set must stay in place from when it is used first.
pub(crate) struct Set<E: Element> {
    pub(crate) base: CollectionBaseImpl,
    tree: TreeCell<E>,
}

/// Construction and the state of the accessor.
impl<E: SetElem> Set<E> {
    /// `Set()`: a set without a column.
    pub(crate) fn empty() -> Self {
        Set { base: CollectionBaseImpl::empty(CollectionType::Set), tree: TreeCell::new() }
    }

    /// `Set(col_key)`
    pub(crate) fn new(col: i64) -> Self {
        if col & COL_ATTR_SET == 0 {
            throw(Class::InvalidArgument, code::TypeMismatch, b"Property not a set");
        }
        E::check_column_type(col); // Throws
        Set { base: CollectionBaseImpl::new(CollectionType::Set, col), tree: TreeCell::new() }
    }

    /// `Set(obj, col_key)`
    pub(crate) fn of(owner: &Obj, col: i64) -> Self {
        let mut set = Self::new(col); // Throws
        set.base.set_owner(owner, col); // Throws
        set
    }

    /// Runs `f` with `obj.get_set<T>(col_key)`.
    pub(crate) fn with_owner<R>(owner: &Obj, col: i64, f: impl FnOnce(&Self) -> R) -> R {
        let set = Self::of(owner, col); // Throws
        f(&set) // Throws
    }

    /// `Set(const Set& other)`
    pub(crate) fn copy(&self) -> Self {
        Set { base: self.base.copy(), tree: TreeCell::new() }
    }

    /// `*m_tree`
    pub(crate) fn tree(&self) -> &BTree<E> {
        self.tree.get()
    }

    /// `update_if_needed()`
    pub(crate) fn update_if_needed(&self) -> UpdateStatus {
        // Throws
        match self.base.update_status() {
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
        if self.base.should_update() || !self.tree.is_attached() {
            self.init_from_parent(true); // Throws
        }
    }

    /// `init_from_parent(allow_create)`
    pub(crate) fn init_from_parent(&self, allow_create: bool) -> UpdateStatus {
        self.base.update_content_version();
        // SAFETY: the ref is that of a set of this type, which stays in its place while it is used.
        unsafe { self.tree.init(&self.base, allow_create) } // Throws
    }

    /// The tree, or `None` if the set is detached.
    fn updated_tree(&self) -> Option<&BTree<E>> {
        // Throws
        (self.update_if_needed() != UpdateStatus::Detached).then(|| self.tree())
    }
}

/// The elements.
impl<E: SetElem> Set<E> {
    /// `size()`
    pub(crate) fn len(&self) -> usize {
        self.updated_tree().map_or(0, BTree::len) // Throws
    }

    /// `get(ndx)`. Fails if there is no such element.
    pub(crate) fn try_get(&self, ndx: usize) -> Result<E::V<'_>, Error> {
        let len = self.len(); // Throws
        if ndx >= len {
            return Err(out_of_bounds(self, c"get()", ndx, len));
        }
        Ok(self.tree().get(ndx)) // Throws
    }

    /// `get(ndx)`. Throws if there is no such element.
    pub(crate) fn get(&self, ndx: usize) -> E::V<'_> {
        self.try_get(ndx).or_throw() // Throws
    }

    /// `std::partition_point`: the index of the first element from `first` on that is not in the
    /// front part. `in_front` is true for the elements of that part.
    pub(crate) fn partition_point(&self, mut first: usize, in_front: impl Fn(&E::V<'_>) -> bool) -> usize {
        let mut len = self.len() - first; // Throws
        while len > 0 {
            let half = len / 2;
            let mid = first + half;
            if in_front(&self.get(mid)) {
                first = mid + 1;
                len -= half + 1;
            } else {
                len = half;
            }
        }
        first
    }

    /// `find_impl(value)`: the index of the first element that is not less than `value`.
    fn lower_bound(&self, value: &E::V<'_>) -> usize {
        self.partition_point(0, |element| E::lt(element, value)) // Throws
    }

    /// The index of `value`, or where it goes.
    fn search(&self, value: &E::V<'_>) -> Result<usize, usize> {
        let ndx = self.lower_bound(value); // Throws
        if ndx != self.len() && E::eq(&self.get(ndx), value) {
            Ok(ndx)
        } else {
            Err(ndx)
        }
    }

    /// `find(value)`: `npos` if the set does not have it.
    pub(crate) fn find(&self, value: E::V<'_>) -> usize {
        self.search(&value).unwrap_or(usize::MAX) // Throws
    }

    /// `find_any(value)`
    ///
    /// If it is not null, it must have the type of the elements.
    pub(crate) fn find_any(&self, value: M) -> usize {
        if !E::MIXED && value.is_null() && !self.base.is_nullable() {
            return usize::MAX;
        }
        self.find(self.value_of(&value)) // Throws
    }

    /// `insert(value)`: where the value is, and whether it is new.
    pub(crate) fn insert(&self, value: E::V<'_>) -> Result<Pair, Error> {
        self.ensure_created(); // Throws
        if !self.base.is_nullable() && E::is_null(&value) {
            return Err(invalid_null(self));
        }
        // Throws
        let ndx = match self.search(&value) {
            Ok(ndx) => return Ok(Pair { ndx, ok: false }),
            Err(ndx) => ndx,
        };
        if let Some(replication) = self.base.replication() {
            replication.set_insert(self, ndx, E::to_mixed(value)); // Throws
        }
        E::do_insert(self, ndx, value)?; // Throws
        self.base.bump_content_version();
        Ok(Pair { ndx, ok: true })
    }

    /// `erase(value)`: where the value was, and whether it was there.
    pub(crate) fn erase(&self, value: E::V<'_>) -> Pair {
        // Throws
        let Ok(ndx) = self.search(&value) else { return Pair { ndx: usize::MAX, ok: false } };
        if let Some(replication) = self.base.replication() {
            // SAFETY: this is a set. The data of the value is readable.
            replication.set_erase(self, ndx); // Throws
        }
        E::do_erase(self, ndx); // Throws
        self.base.bump_content_version();
        Pair { ndx, ok: true }
    }

    /// Removes the link `value`, which the set has. Its backlink goes in another way.
    pub(crate) fn nullify(&self, value: E::V<'_>) {
        let ndx = self.search(&value).expect("the set has the link"); // Throws
        if let Some(replication) = self.base.replication() {
            replication.set_erase(self, ndx); // Throws
        }
        self.tree().erase(ndx); // Throws
    }

    /// The value for `insert_any` and `erase_any`.
    fn value_of<'a>(&self, value: &M<'a>) -> E::V<'a> {
        if !E::MIXED && value.is_null() {
            E::default_value(self.base.is_nullable())
        } else {
            E::from_mixed(value)
        }
    }

    /// `clear()`
    pub(crate) fn clear(&self) {
        // Throws
        if self.len() == 0 {
            return;
        }
        if let Some(replication) = self.base.replication() {
            replication.set_clear(self); // Throws
        }
        E::do_clear(self); // Throws
        self.base.bump_content_version();
    }
}

/// The members that take or give a `Mixed`.
impl<E: SetElem> Set<E> {
    pub(crate) fn get_any(&self, ndx: usize) -> Result<M<'_>, Error> {
        self.try_get(ndx).map(E::to_mixed)
    }
    /// If the value is not null, it must have the type of the elements.
    pub(crate) fn insert_any(&self, value: M) -> Result<Pair, Error> {
        self.insert(self.value_of(&value)) // Throws
    }

    /// If the value is not null, it must have the type of the elements.
    pub(crate) fn erase_any(&self, value: M) -> Pair {
        self.erase(self.value_of(&value)) // Throws
    }
}

impl<E: SetElem> CollectionBase for Set<E> {
    fn state(&self) -> &CollectionBaseImpl {
        &self.base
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
        crate::lst::agg::aggregate::<E>(self.updated_tree(), kind) // Throws
    }
    fn clear(&self) {
        self.clear()
    }
    fn update_if_needed(&self) -> UpdateStatus {
        self.update_if_needed()
    }
    fn to_json(&self, out: &mut OStream, mode: i32, print_link: LinkPrinter<'_>) {
        set_to_json(self, out, mode, print_link)
    }
    fn as_set(&self) -> Option<&dyn SetBase> {
        Some(self)
    }
}

impl<E: SetElem> SetBase for Set<E> {
    fn insert_any(&self, value: M) -> Result<Pair, Error> {
        self.insert_any(value)
    }
    fn erase_any(&self, value: M) -> Pair {
        self.erase_any(value)
    }
}
