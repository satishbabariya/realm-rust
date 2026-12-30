//! `Set<T>` (set.hpp) for the element types of `elem.rs`.
//!
//! `size()` and `get()` go through `update_if_needed()` each time, as in C++. `find_impl` is
//! libstdc++'s `lower_bound` over the set's iterators.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::elem::{BinE, Bool, Dec, OidE, OptBoolE, OptF32E, OptF64E, OptI64E, OptOidE, OptUuidE, StrE, TsE, UuidE};
use super::elem::{F32, F64, I64};
use super::{COL_ATTR_SET, M};
use crate::bpt::{Bpt, Tree};
use crate::collection::base::{Aggregate, CollectionBase, CollectionBaseImpl, CollectionType, SetBase, TreeCell, UpdateStatus};
use crate::collection::{do_init_from_parent, out_of_bounds};
use crate::error_codes::code;
use crate::libstdcxx::StdVec;
use crate::lst::{LstE};
use crate::obj::Obj;
use crate::set::{fill_indices, set_to_json, throw_invalid_null};
use crate::throw::{throw, Class};
use crate::to_string::OStream;
use crate::types::FunctionRef;

/// `std::pair<size_t, bool>`
#[derive(Clone, Copy)]
pub(crate) struct Pair {
    pub ndx: usize,
    pub ok: bool,
}

/// An element type of sets. The defaults are for a type without links.
pub(crate) trait SetElem: Bpt + 'static {
    /// `check_column_type<T>(col)`. The null key is allowed.
    fn check_column_type(col: i64);

    /// `do_insert(ndx, value)`
    ///
    /// # Safety
    /// As for [`Tree::insert`]. The set must have been created.
    unsafe fn do_insert(set: &Set<Self>, ndx: usize, value: Self::V) {
        // SAFETY: same contract.
        unsafe { set.tree().insert(ndx, value) } // Throws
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
pub(crate) struct Set<E: Bpt> {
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

    /// `m_tree.get()`
    pub(crate) fn tree_ptr(&self) -> *mut u8 {
        self.tree.as_ptr()
    }

    /// `*m_tree`
    pub(crate) fn tree(&self) -> Tree<'_, E> {
        self.tree.get()
    }

    /// `update_if_needed()`
    pub(crate) fn update_if_needed(&self) -> UpdateStatus {
        // Throws
        match self.base.update_status() {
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
        if self.base.should_update() || !self.tree.is_attached() {
            self.init_from_parent(true); // Throws
        }
    }

    /// `init_from_parent(allow_create)`
    pub(crate) fn init_from_parent(&self, allow_create: bool) -> UpdateStatus {
        self.base.update_content_version();
        self.tree.ensure(&self.base); // Throws
        let r#ref = self.base.collection_ref(); // Throws
        // SAFETY: the ref is 0 or that of a tree of this type.
        unsafe { do_init_from_parent(self.tree.tree_ref(), r#ref, allow_create) } // Throws
    }

    /// The tree, or `None` if the set is detached.
    fn updated_tree(&self) -> Option<Tree<'_, E>> {
        // Throws
        (self.update_if_needed() != UpdateStatus::Detached).then(|| self.tree())
    }
}

/// The elements.
impl<E: SetElem> Set<E> {
    /// `size()`
    pub(crate) fn len(&self) -> usize {
        self.updated_tree().map_or(0, Tree::len) // Throws
    }

    /// `get(ndx)`
    pub(crate) fn get(&self, ndx: usize) -> E::V {
        let len = self.len(); // Throws
        if ndx >= len {
            out_of_bounds(self, c"get()", ndx, len)
        }
        self.tree().get(ndx) // Throws
    }

    /// `std::partition_point`: the index of the first element from `first` on that is not in the
    /// front part. `in_front` is true for the elements of that part.
    pub(crate) fn partition_point(&self, mut first: usize, in_front: impl Fn(&E::V) -> bool) -> usize {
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
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    unsafe fn lower_bound(&self, value: &E::V) -> usize {
        // SAFETY: the data of both is readable.
        self.partition_point(0, |element| unsafe { E::lt(element, value) }) // Throws
    }

    /// The index of `value`, or where it goes.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    unsafe fn search(&self, value: &E::V) -> Result<usize, usize> {
        // SAFETY: same contract.
        let ndx = unsafe { self.lower_bound(value) }; // Throws
        // SAFETY: the data of both is readable.
        if ndx != self.len() && unsafe { E::eq(&self.get(ndx), value) } {
            Ok(ndx)
        } else {
            Err(ndx)
        }
    }

    /// `find(value)`: `npos` if the set does not have it.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn find(&self, value: E::V) -> usize {
        // SAFETY: same contract.
        unsafe { self.search(&value) }.unwrap_or(usize::MAX) // Throws
    }

    /// `find_any(value)`
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable. If it is not null, it must have the
    /// type of the elements.
    pub(crate) unsafe fn find_any(&self, value: M) -> usize {
        if !E::MIXED && value.m_type == 0 && !self.base.is_nullable() {
            return usize::MAX;
        }
        // SAFETY: same contract.
        unsafe { self.find(self.value_of(&value)) } // Throws
    }

    /// `insert(value)`: where the value is, and whether it is new.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable, and not in the set.
    pub(crate) unsafe fn insert(&self, value: E::V) -> Pair {
        self.ensure_created(); // Throws
        if !self.base.is_nullable() && E::is_null(&value) {
            throw_invalid_null(self)
        }
        // Throws
        // SAFETY: same contract.
        let ndx = match unsafe { self.search(&value) } {
            Ok(ndx) => return Pair { ndx, ok: false },
            Err(ndx) => ndx,
        };
        // SAFETY: this is a set, which was created. The data of the value is readable.
        unsafe {
            if let Some(replication) = self.base.replication() {
                replication.set_insert(self, ndx, E::to_mixed(value)); // Throws
            }
            E::do_insert(self, ndx, value); // Throws
        }
        self.base.bump_content_version();
        Pair { ndx, ok: true }
    }

    /// `erase(value)`: where the value was, and whether it was there.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable, and not in the set.
    pub(crate) unsafe fn erase(&self, value: E::V) -> Pair {
        // Throws
        // SAFETY: same contract.
        let Ok(ndx) = (unsafe { self.search(&value) }) else { return Pair { ndx: usize::MAX, ok: false } };
        if let Some(replication) = self.base.replication() {
            // SAFETY: this is a set. The data of the value is readable.
            replication.set_erase(self, ndx); // Throws
        }
        E::do_erase(self, ndx); // Throws
        self.base.bump_content_version();
        Pair { ndx, ok: true }
    }

    /// Removes the link `value`, which the set has. Its backlink goes in another way.
    ///
    /// # Safety
    /// As for [`erase`](Self::erase).
    pub(crate) unsafe fn nullify(&self, value: E::V) {
        // SAFETY: same contract.
        unsafe {
            let ndx = self.search(&value).expect("the set has the link"); // Throws
            if let Some(replication) = self.base.replication() {
                replication.set_erase(self, ndx); // Throws
            }
            self.tree().erase(ndx); // Throws
        }
    }

    fn null_value(&self) -> E::V {
        E::default_value(self.base.is_nullable())
    }

    /// The value for `insert_any` and `erase_any`.
    fn value_of(&self, value: &M) -> E::V {
        if !E::MIXED && value.m_type == 0 {
            self.null_value()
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
    pub(crate) fn get_any(&self, ndx: usize) -> M {
        E::to_mixed(self.get(ndx)) // Throws
    }
    /// # Safety
    /// As for [`insert`](Self::insert). If the value is not null, it must have the type of the elements.
    pub(crate) unsafe fn insert_any(&self, value: M) -> Pair {
        // SAFETY: same contract.
        unsafe { self.insert(self.value_of(&value)) } // Throws
    }

    /// # Safety
    /// As for [`erase`](Self::erase). If the value is not null, it must have the type of the elements.
    pub(crate) unsafe fn erase_any(&self, value: M) -> Pair {
        // SAFETY: same contract.
        unsafe { self.erase(self.value_of(&value)) } // Throws
    }

    /// `sort(indices, ascending)`: a set is sorted, so these are all indices in one direction.
    pub(crate) fn sort(&self, indices: &mut StdVec<usize>, ascending: bool) {
        fill_indices(indices, self.len(), ascending) // Throws
    }
}

impl<E: SetElem> CollectionBase for Set<E> {
    fn state(&self) -> &CollectionBaseImpl {
        &self.base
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
    /// A set has no duplicates, so this only sorts.
    fn distinct(&self, indices: &mut StdVec<usize>, order: Option<bool>) {
        self.sort(indices, order.unwrap_or(true))
    }
    unsafe fn find_any(&self, value: M) -> usize {
        // SAFETY: same contract.
        unsafe { self.find_any(value) }
    }
    fn aggregate(&self, kind: Aggregate) -> Option<M> {
        crate::lst::agg::aggregate::<E>(self.updated_tree(), kind) // Throws
    }
    fn clear(&self) {
        self.clear()
    }
    fn update_if_needed(&self) -> UpdateStatus {
        self.update_if_needed()
    }
    unsafe fn to_json(&self, out: &mut OStream, mode: i32, print_link: FunctionRef) {
        // SAFETY: same contract.
        unsafe { set_to_json(self, out, mode, print_link) }
    }
    fn as_set(&self) -> Option<&dyn SetBase> {
        Some(self)
    }
}

impl<E: SetElem> SetBase for Set<E> {
    unsafe fn insert_any(&self, value: M) -> Pair {
        // SAFETY: same contract.
        unsafe { self.insert_any(value) }
    }
    unsafe fn erase_any(&self, value: M) -> Pair {
        // SAFETY: same contract.
        unsafe { self.erase_any(value) }
    }
}
