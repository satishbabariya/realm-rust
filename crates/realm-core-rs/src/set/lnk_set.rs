//! `LnkSet`: a `Set<ObjKey>` that hides its unresolved links (collection/unresolved.rs).

use core::mem::offset_of;

use super::set_to_json;
use crate::abi::layout as L;
use crate::collection::base::{Aggregate, CollectionBase, CollectionBaseImpl, SetBase, UpdateStatus};
use crate::collection::unresolved::{is_unresolved, Unresolved};
use crate::collection_parent::set_t::{Pair, Set};
use crate::cxx::PendingException;
use crate::exceptions::{out_of_bounds_c1, OutOfBounds};
use crate::libstdcxx::StdVec;
use crate::lst::KeyE;
use crate::obj::Obj;
use crate::obj_list::{ObjListClass, ObjListPart};
use crate::table::objects::batch_erase_rows;
use crate::table::Table;
use crate::to_string::{string_printable, with_format, OStream};
use crate::types::{data_type, FunctionRef, Mixed, ObjLink, TableRef};

/// `LnkSet`: the accessor for a set of links to one table. It must stay in place, as a [`Set`].
pub(crate) struct LnkSet {
    as_obj_list: ObjListPart<LnkSet>,
    unresolved: Unresolved,
    set: Set<KeyE>,
}

/// Construction and the state of the accessor.
impl LnkSet {
    fn from_set(set: Set<KeyE>) -> Self {
        LnkSet { as_obj_list: ObjListPart::new(), unresolved: Unresolved::new(), set }
    }

    /// `LnkSet(owner, col_key)`
    pub(crate) fn of(owner: &Obj, col: i64) -> Self {
        Self::from_set(Set::of(owner, col)) // Throws
    }

    /// `LnkSet(const LnkSet& other)`
    fn copy(&self) -> Self {
        let copy = Self::from_set(self.set.copy());
        copy.unresolved.copy_from(&self.unresolved); // Throws
        copy
    }

    /// Runs `f` with `obj.get_linkset(col_key)`.
    pub(crate) fn with_owner<R>(owner: &Obj, col: i64, f: impl FnOnce(&Self) -> R) -> R {
        let set = Self::of(owner, col); // Throws
        f(&set) // Throws
    }

    /// `&get_obj()`
    pub(crate) fn obj(&self) -> &Obj {
        self.set.base.obj()
    }

    /// `get_col_key()`
    pub(crate) fn col_key(&self) -> i64 {
        self.set.base.col_key()
    }

    /// `update_if_needed()`: of the set, and of the indices of the unresolved links.
    fn update_if_needed(&self) -> UpdateStatus {
        let status = self.set.update_if_needed(); // Throws
        match status {
            UpdateStatus::Detached => self.unresolved.clear(),
            UpdateStatus::Updated => self.update_unresolved(), // Throws
            UpdateStatus::NoChange => {}
        }
        status
    }

    fn update_unresolved(&self) {
        // SAFETY: the tree is null or of this type.
        unsafe { self.unresolved.update(self.set.tree_ptr()) } // Throws
    }

    /// Runs `f` with `*get_target_table()`.
    fn with_target_table<R>(&self, f: impl FnOnce(&Table) -> R) -> R {
        let table = self.set.base.target_table(); // Throws
        // SAFETY: the target table is alive as long as the set is used.
        f(unsafe { Table::from_ref(&table) }) // Throws
    }
}

/// The elements.
impl LnkSet {
    /// `size()`
    pub(crate) fn len(&self) -> usize {
        self.update_if_needed(); // Throws
        self.set.len() - self.unresolved.len() // Throws
    }

    /// `throw OutOfBounds(util::format("Invalid index into set: %1", get_property_name()), ndx, len)`
    #[cold]
    fn throw_out_of_bounds(&self, ndx: usize, len: usize) -> ! {
        // The exception is allocated before the message is built.
        let pending = PendingException::new(L::OutOfBounds_SIZE);
        let name = string_printable(self.property_name()); // Throws
        // Throws
        with_format(c"Invalid index into set: %1", &[name], |message| {
            // SAFETY: the storage has the size of the class.
            unsafe { out_of_bounds_c1(pending.ptr(), message.len(), message.as_ptr(), ndx, len) } // Throws
        });
        // SAFETY: the exception is constructed, and this is its class.
        unsafe { pending.throw(OutOfBounds::TI.as_ptr().cast(), OutOfBounds::d1) }
    }

    /// `get(ndx)`
    pub(crate) fn get(&self, ndx: usize) -> i64 {
        let len = self.len(); // Throws
        if ndx >= len {
            self.throw_out_of_bounds(ndx, len);
        }
        self.set.tree().get(self.unresolved.to_real(ndx)) // Throws
    }

    /// `find(key)`: `npos` if the set does not have it.
    pub(crate) fn find(&self, key: i64) -> usize {
        if is_unresolved(key) {
            return usize::MAX;
        }
        self.update_if_needed(); // Throws
        // SAFETY: a key has no data.
        match unsafe { self.set.find(key) } {
            usize::MAX => usize::MAX,
            ndx => self.unresolved.to_virtual(ndx),
        }
    }

    /// `get_object(ndx)`
    pub(crate) fn object(&self, ndx: usize) -> Obj {
        let key = self.get(ndx); // Throws
        self.with_target_table(|table| table.clusters.get(key)) // Throws
    }

    /// `remove_all_target_rows()`
    pub(crate) fn remove_all_target_rows(&self) {
        // Throws
        if self.set.update_if_needed() != UpdateStatus::Detached {
            // SAFETY: the tree is one of keys.
            self.with_target_table(|table| unsafe { batch_erase_rows(table, self.set.tree_ptr()) }) // Throws
        }
    }
}

/// The indices without the unresolved links.
impl LnkSet {
    /// The result of an insertion into the inner set, with the links found again if it inserted.
    fn inserted(&self, Pair { ndx, ok }: Pair) -> Pair {
        if ok {
            self.update_unresolved(); // Throws
        }
        Pair { ndx: self.unresolved.to_virtual(ndx), ok }
    }

    /// The result of an erasure from the inner set, with the links found again if it erased.
    fn erased(&self, Pair { ndx, ok }: Pair) -> Pair {
        if !ok {
            return Pair { ndx, ok };
        }
        self.update_unresolved(); // Throws
        Pair { ndx: self.unresolved.to_virtual(ndx), ok }
    }

    /// `sort(indices, ascending)`, without the unresolved links.
    fn sort_virtual(&self, indices: &mut StdVec<usize>, ascending: bool) {
        self.update_if_needed(); // Throws
        // The inner set only fills the indices, so the real input indices do not matter.
        self.set.sort(indices, ascending); // Throws
        let unresolved = &self.unresolved;
        if unresolved.len() != 0 {
            let slice = indices.as_mut_slice();
            let mut kept = 0;
            for i in 0..slice.len() {
                // The first real index of a virtual one is never unresolved.
                if unresolved.to_real(unresolved.to_virtual(slice[i])) == slice[i] {
                    slice[kept] = slice[i];
                    kept += 1;
                }
            }
            indices.truncate(kept);
        }
        for ndx in indices.as_mut_slice() {
            *ndx = unresolved.to_virtual(*ndx);
        }
    }
}

impl CollectionBase for LnkSet {
    fn state(&self) -> &CollectionBaseImpl {
        &self.set.base
    }

    fn len(&self) -> usize {
        self.len()
    }

    /// A typed link to the target table.
    fn get_any(&self, ndx: usize) -> Mixed {
        self.update_if_needed(); // Throws
        let key = self.set.get(self.unresolved.to_real(ndx)); // Throws
        Mixed::from_link(ObjLink::new(key, self.with_target_table(Table::key))) // Throws
    }

    fn sort(&self, indices: &mut StdVec<usize>, ascending: bool) {
        self.sort_virtual(indices, ascending)
    }

    /// A set has no duplicates, so this only sorts.
    fn distinct(&self, indices: &mut StdVec<usize>, order: Option<bool>) {
        self.sort_virtual(indices, order.unwrap_or(true)) // Throws
    }

    unsafe fn find_any(&self, value: Mixed) -> usize {
        if value.is_type(data_type::LINK) {
            return self.find(value.int_val()); // Throws
        }
        // Throws
        if value.is_type(data_type::TYPED_LINK) && value.link().table == self.with_target_table(Table::key) {
            return self.find(value.link().key); // Throws
        }
        usize::MAX
    }

    fn aggregate(&self, kind: Aggregate) -> Option<Mixed> {
        self.set.aggregate(kind) // Throws
    }
    fn clear(&self) {
        self.set.clear(); // Throws
        self.unresolved.clear();
    }

    fn update_if_needed(&self) -> UpdateStatus {
        self.update_if_needed()
    }

    unsafe fn to_json(&self, out: &mut OStream, mode: i32, print_link: FunctionRef) {
        // SAFETY: same contract.
        unsafe { set_to_json(&self.set, out, mode, print_link) }
    }

    /// The indices of the unresolved links are not those of the new content then.
    fn has_changed(&self) -> bool {
        self.set.has_changed()
    }

    fn clone_as_obj_list(&self) -> *mut u8 {
        self.clone_list().into_obj_list() // Throws
    }

    fn as_set(&self) -> Option<&dyn SetBase> {
        Some(self)
    }

    fn as_link_set(&self) -> Option<&LnkSet> {
        Some(self)
    }
}

impl SetBase for LnkSet {
    unsafe fn insert_any(&self, value: Mixed) -> Pair {
        self.update_if_needed(); // Throws
        // SAFETY: same contract.
        self.inserted(unsafe { self.set.insert_any(value) }) // Throws
    }

    /// As in C++, this does not update the set first.
    unsafe fn erase_any(&self, value: Mixed) -> Pair {
        // SAFETY: same contract.
        self.erased(unsafe { self.set.erase_any(value) }) // Throws
    }
}

// SAFETY: this is the offset of that part.
unsafe impl ObjListClass for LnkSet {
    const OBJ_LIST: usize = offset_of!(LnkSet, as_obj_list);

    fn len(&self) -> usize {
        self.len()
    }

    fn target_table(&self) -> TableRef {
        self.set.base.target_table() // Throws
    }

    fn key(&self, ndx: usize) -> i64 {
        self.get(ndx)
    }

    fn object(&self, ndx: usize) -> Obj {
        self.object(ndx)
    }

    fn sync_if_needed(&self) {
        self.update_if_needed(); // Throws
    }

    fn add_dependencies(&self, versions: &mut StdVec<[u64; 2]>) {
        if self.is_attached() {
            let table = self.obj().table(); // Throws
            versions.push([table.key().into(), table.content_version()]); // Throws
        }
    }

    fn clone_list(&self) -> Self {
        self.update_if_needed(); // Throws
        self.copy() // Throws
    }

    fn owning_obj(&self) -> Obj {
        self.obj().clone()
    }

    fn owning_col_key(&self) -> i64 {
        self.col_key()
    }
}
