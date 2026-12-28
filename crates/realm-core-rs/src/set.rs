//! Port of `realm/set.cpp`: what the sets of links and of `Mixed` do beside changing their tree,
//! the algebra of sets, and the migration of sets in old files. `Set<T>` is in
//! collection_parent/set_t.rs, and `LnkSet` in set/lnk_set.rs.
//!
//! What the file format depends on:
//! - A set of links adds or removes the backlink before it changes the tree.
//! - `Set<Mixed>::migrate` and the `migration_resort` members run while a file is upgraded. They
//!   apply a permutation as a sequence of swaps, which depends on how libstdc++ sorts equal
//!   elements (std_sort.rs).
//! - The algebra goes through the `<algorithm>` functions and vectors that the C++ uses, so the
//!   allocations are the same.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use core::cmp::Ordering;
use core::mem::offset_of;
use core::ptr::null_mut;

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::bplustree::TreeRef;
use crate::bpt::{export, Tree};
use crate::collection::base::CollectionBase;
use crate::collection::check_for_last_unresolved;
use crate::collection_parent::check_column_type_mixed;
use crate::collection_parent::elem::{BinE, Elem, LinkE, MixE, StrE};
use crate::collection_parent::set_t::{Pair, Set, SetElem};
use crate::dictionary::json::call_with_mixed;
use crate::group;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::lst::{KeyE, LstE};
use crate::obj::{CascadeState, MODE_ALL, MODE_STRONG};
use crate::replication::handle::Replication;
use crate::table::columns::{get_opposite_table_key, get_parent_group, remove_recursive};
use crate::to_json::mixed_to_json;
use crate::to_string::{OStream, Ostream};
use crate::types::{data_type, FunctionRef, Mixed, ObjLink};

mod header_inline;
pub(crate) mod lnk_set;

// ---------------------------------------------------------------------------
// SetBase

/// A C++ `SetBase`: what all sets start with. A reference to one is a promise that the set is
/// constructed, and that its owner is alive if it has one.
#[repr(C)]
pub(crate) struct SetBase {
    pub(crate) collection: CollectionBase,
    /// Null, or a `BPlusTree<T>` that the set owns. A `LnkSet` has another set with the tree.
    pub(crate) tree: Cell<*mut u8>,
}
const _: () = {
    assert!(offset_of!(SetBase, tree) == L::SetBase_m_tree);
    assert!(L::SetObjKey_IMPL_BASE == 0 && L::SetObjKey_SETBASE_BASE == 0 && L::SetObjKey_COLLECTION_BASE == 0);
};

impl SetBase {
    pub(crate) fn new(vptr: *const u8) -> Self {
        SetBase { collection: CollectionBase::new(vptr), tree: Cell::new(null_mut()) }
    }

    /// # Safety
    /// `this` must point to a set as described above, during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        core::ptr::from_ref(self).cast_mut().cast()
    }

    /// `m_tree.reset(tree)`
    pub(crate) fn reset_tree(&self, tree: *mut u8) {
        let old = self.tree.replace(tree);
        if !old.is_null() {
            // SAFETY: the set owned the tree, and does not have it any more.
            unsafe { TreeRef::from_ptr(old).delete() }
        }
    }

    /// The virtual `insert_any(value)`
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable, and not in the set.
    pub(crate) unsafe fn insert_any(&self, value: Mixed) {
        type Insert = unsafe extern "C-unwind" fn(*mut u8, Mixed) -> Pair;
        // SAFETY: same contract. The slot has this signature.
        unsafe { vtable_fn::<Insert>(self.as_ptr(), L::SetBase_insert_any_VSLOT)(self.as_ptr(), value) }; // Throws
    }

    /// The virtual `erase_any(value)`
    ///
    /// # Safety
    /// As for [`insert_any`](Self::insert_any).
    unsafe fn erase_any(&self, value: Mixed) {
        type Erase = unsafe extern "C-unwind" fn(*mut u8, Mixed) -> Pair;
        // SAFETY: same contract. The slot has this signature.
        unsafe { vtable_fn::<Erase>(self.as_ptr(), L::SetBase_erase_any_VSLOT)(self.as_ptr(), value) }; // Throws
    }

    /// `to_json(out, mode, fn)`. `print_link` writes the links.
    ///
    /// # Safety
    /// `print_link` must be a function that takes a `const Mixed&`.
    unsafe fn to_json(&self, out: &mut OStream, mode: i32, print_link: FunctionRef) {
        if mode == L::JSONOutputMode_xjson_plus {
            out.write(b"{ \"$set\": "); // Throws
        }
        out.write(b"["); // Throws
        for ndx in 0..self.collection.len() {
            if ndx > 0 {
                out.write(b","); // Throws
            }
            let value = self.collection.get_any(ndx); // Throws
            // SAFETY: same contract. The data of the value is in the set.
            unsafe {
                if value.is_type(data_type::LINK) || value.is_type(data_type::TYPED_LINK) {
                    call_with_mixed(print_link, &value); // Throws
                } else {
                    mixed_to_json(&value, out.as_mut_ptr(), mode); // Throws
                }
            }
        }
        out.write(b"]"); // Throws
        if mode == L::JSONOutputMode_xjson_plus {
            out.write(b"}"); // Throws
        }
    }

    /// `resort_range(start, end)`: sorts these elements, with as few swaps as possible.
    fn resort_range(&self, start: usize, end: usize) {
        let end = end.min(self.collection.len()); // Throws
        if start >= end {
            return;
        }
        let mut indices = LocalVec::new();
        fill_indices(&mut indices.0, end - start, true); // Throws
        let elements = Seq::Collection(&self.collection);
        crate::std_sort::sort(&mut indices, |&a, &b| {
            // The right operand is read first.
            elements.compare(start + b, elements, start + a) == Ordering::Greater // Throws
        });
        // SAFETY: the set has elements, so it has a tree.
        let tree = unsafe { TreeRef::from_ptr(self.tree.get()) };
        for i in 0..indices.len() {
            let from = indices[i];
            if from != i {
                tree.swap(i + start, start + from); // Throws
                let moved = (i..indices.len()).find(|&j| indices[j] == i).expect("the indices are a permutation");
                indices[moved] = from;
                indices[i] = i;
            }
        }
    }
}

export!("_ZN5realm7SetBase12resort_rangeEmm", fn(this: &SetBase, start: usize, end: usize) {
    this.resort_range(start, end) // Throws
});
export!("_ZNK5realm7SetBase11insert_replEPNS_11ReplicationEmNS_5MixedE",
    unsafe fn(this: &SetBase, replication: &Replication, ndx: usize, value: Mixed) {
        // SAFETY: C++ passes a valid value.
        unsafe { replication.set_insert(this, ndx, value) } // Throws
    }
);
export!("_ZNK5realm7SetBase10erase_replEPNS_11ReplicationEmNS_5MixedE",
    unsafe fn(this: &SetBase, replication: &Replication, ndx: usize, value: Mixed) {
        // SAFETY: C++ passes a valid value.
        unsafe { replication.set_erase(this, ndx, value) } // Throws
    }
);
export!("_ZNK5realm7SetBase10clear_replEPNS_11ReplicationE", fn(this: &SetBase, replication: &Replication) {
    replication.set_clear(this) // Throws
});
export!("_ZNK5realm18CollectionBaseImplINS_7SetBaseEE7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE",
    unsafe fn(this: &SetBase, out: *mut Ostream, mode: i32, print_link: FunctionRef) {
        // SAFETY: C++ passes a stream, and a function for links.
        unsafe { this.to_json(OStream::from_raw(out), mode, print_link) } // Throws
    }
);

/// `set_sorted_indices(len, indices, ascending)`: all indices, in one direction.
pub(crate) fn fill_indices(indices: &mut StdVec<usize>, len: usize, ascending: bool) {
    indices.resize(len, 0); // Throws
    for (i, index) in indices.as_mut_slice().iter_mut().enumerate() {
        *index = if ascending { i } else { len - 1 - i };
    }
}

export!("_ZN5realm18set_sorted_indicesEmRSt6vectorImSaImEEb",
    fn(len: usize, indices: &mut StdVec<usize>, ascending: u32) {
        // GCC leaves the upper bits of narrow argument registers undefined.
        fill_indices(indices, len, ascending as u8 != 0) // Throws
    }
);

/// `std::sort(first, last, comp)`.
///
/// # Safety
/// `[first, last)` must be a range of elements that nothing else uses.
pub(crate) unsafe fn cxx_sort<T: Copy, F: Fn(&T, &T) -> bool>(first: *mut T, last: *mut T, comp: &F) {
    if first != last {
        // SAFETY: same contract.
        let range = unsafe { core::slice::from_raw_parts_mut(first, last.offset_from(first) as usize) };
        crate::std_sort::sort(range, comp);
    }
}

// ---------------------------------------------------------------------------
// The sets with links

/// How to remove the target of a link that goes away. A tombstone goes with its last link.
fn cascade_for(target_key: i64) -> CascadeState {
    CascadeState::new(if is_unresolved(target_key) { MODE_ALL } else { MODE_STRONG })
}

/// `ObjKey::is_unresolved()`
fn is_unresolved(key: i64) -> bool {
    key <= -2
}

/// Erases an element that is a link, after its backlink.
fn erase_link<E: SetElem>(set: &Set<E>, ndx: usize, link: ObjLink) {
    let mut state = cascade_for(link.key);
    let recurse = set.base.remove_backlink(link, &mut state); // Throws
    set.tree().erase(ndx); // Throws
    if recurse {
        remove_recursive(set.base.table(), &mut state); // Throws
    }
}

/// Erases all elements, from the last one.
fn erase_each<E: SetElem>(set: &Set<E>) {
    for ndx in (0..set.len()).rev() {
        E::do_erase(set, ndx); // Throws
    }
}

impl Set<KeyE> {
    /// The link to an object in the target table.
    fn link_to(&self, key: i64) -> ObjLink {
        ObjLink::new(key, get_opposite_table_key(self.base.table(), self.base.col_key())) // Throws
    }

    /// `m_tree->set_context_flag(has_unresolved)`
    fn set_has_unresolved(&self, has_unresolved: bool) {
        // SAFETY: the tree is one of this type.
        unsafe { TreeRef::from_ptr(self.tree().as_ptr()) }.set_context_flag(has_unresolved);
    }
}

impl SetElem for KeyE {
    fn check_column_type(col: i64) {
        <Self as LstE>::check_column_type(col) // Throws
    }
    unsafe fn do_insert(set: &Set<Self>, ndx: usize, target_key: i64) {
        set.base.set_backlink(set.link_to(target_key)); // Throws
        // SAFETY: a key has no data.
        unsafe { set.tree().insert(ndx, target_key) }; // Throws
        if is_unresolved(target_key) {
            set.set_has_unresolved(true);
        }
    }
    fn do_erase(set: &Set<Self>, ndx: usize) {
        let old_key = set.get(ndx); // Throws
        erase_link(set, ndx, set.link_to(old_key)); // Throws
        if is_unresolved(old_key) {
            // SAFETY: the tree is one of keys.
            unsafe { check_for_last_unresolved(set.tree().as_ptr()) } // Throws
        }
    }
    fn do_clear(set: &Set<Self>) {
        erase_each(set); // Throws
        set.set_has_unresolved(false);
    }
}

impl SetElem for LinkE {
    fn check_column_type(col: i64) {
        <Self as LstE>::check_column_type(col) // Throws
    }
    unsafe fn do_insert(set: &Set<Self>, ndx: usize, target_link: ObjLink) {
        set.base.set_backlink(target_link); // Throws
        // SAFETY: a link has no data.
        unsafe { set.tree().insert(ndx, target_link) } // Throws
    }
    fn do_erase(set: &Set<Self>, ndx: usize) {
        erase_link(set, ndx, set.get(ndx)) // Throws
    }
}

impl SetElem for MixE {
    fn check_column_type(col: i64) {
        check_column_type_mixed(col) // Throws
    }
    unsafe fn do_insert(set: &Set<Self>, ndx: usize, value: Mixed) {
        if value.is_type(data_type::TYPED_LINK) {
            let link = value.link();
            // SAFETY: the table of a set is in a group.
            unsafe { group::validate(get_parent_group(set.base.table()), link) }; // Throws
            set.base.set_backlink(link); // Throws
        }
        // SAFETY: same contract.
        unsafe { set.tree().insert(ndx, value) } // Throws
    }
    fn do_erase(set: &Set<Self>, ndx: usize) {
        let old = set.get(ndx); // Throws
        if old.is_type(data_type::TYPED_LINK) {
            erase_link(set, ndx, old.link()); // Throws
        } else {
            set.tree().erase(ndx); // Throws
        }
    }
    fn do_clear(set: &Set<Self>) {
        erase_each(set) // Throws
    }
}

impl Set<MixE> {
    /// `migrate()`: moves every string before the binaries. Old versions sorted them as one type.
    pub(crate) fn migrate(&self) {
        let has_type = |ndx: &usize, data_type| self.tree().get(*ndx).is_type(data_type); // Throws
        let len = self.len(); // Throws
        let Some(start) = (0..len).find(|ndx| has_type(ndx, data_type::BINARY)) else { return };
        let mut first_binary = start;
        for ndx in start..len {
            if has_type(&ndx, data_type::STRING) {
                let tree: Tree<'_, MixE> = self.tree();
                // SAFETY: null has no data.
                unsafe { tree.insert(first_binary, Mixed::NULL) }; // Throws
                tree.swap(ndx + 1, first_binary); // Throws
                tree.erase(ndx + 1); // Throws
                first_binary += 1;
            }
        }
    }

    /// `migration_resort()`: sorts the strings and the binaries again.
    pub(crate) fn migration_resort(&self) {
        let first_string = self.partition_point(0, |value| {
            // SAFETY: the data of the value is in the set, and that of the other is a constant.
            unsafe { MixE::lt(value, &Mixed::from_text(b"")) }
        }); // Throws
        let is_text = |value: &Mixed| value.is_type(data_type::STRING) || value.is_type(data_type::BINARY);
        let end = self.partition_point(first_string, is_text); // Throws
        self.set.resort_range(first_string, end); // Throws
    }
}

/// `Set<StringData>::migration_resort()` and that of `Set<BinaryData>`
pub(crate) fn resort_all<E: SetElem>(set: &Set<E>) {
    set.set.resort_range(0, set.len()) // Throws
}

export!("_ZN5realm3SetINS_6ObjKeyEE9do_insertEmS1_", fn(this: &Set<KeyE>, ndx: usize, target_key: i64) {
    // SAFETY: C++ created the set. A key has no data.
    unsafe { <KeyE as SetElem>::do_insert(this, ndx, target_key) } // Throws
});
export!("_ZN5realm3SetINS_6ObjKeyEE8do_eraseEm", fn(this: &Set<KeyE>, ndx: usize) {
    <KeyE as SetElem>::do_erase(this, ndx) // Throws
});
export!("_ZN5realm3SetINS_6ObjKeyEE8do_clearEv", fn(this: &Set<KeyE>) {
    <KeyE as SetElem>::do_clear(this) // Throws
});
export!("_ZN5realm3SetINS_6ObjKeyEE7migrateEv", noexcept fn(_this: &Set<KeyE>) {});
export!("_ZN5realm3SetINS_7ObjLinkEE9do_insertEmS1_", fn(this: &Set<LinkE>, ndx: usize, target_link: ObjLink) {
    // SAFETY: C++ created the set. A link has no data.
    unsafe { <LinkE as SetElem>::do_insert(this, ndx, target_link) } // Throws
});
export!("_ZN5realm3SetINS_7ObjLinkEE8do_eraseEm", fn(this: &Set<LinkE>, ndx: usize) {
    <LinkE as SetElem>::do_erase(this, ndx) // Throws
});
export!("_ZN5realm3SetINS_5MixedEE9do_insertEmS1_", unsafe fn(this: &Set<MixE>, ndx: usize, value: Mixed) {
    // SAFETY: C++ created the set, and passes a valid value.
    unsafe { <MixE as SetElem>::do_insert(this, ndx, value) } // Throws
});
export!("_ZN5realm3SetINS_5MixedEE8do_eraseEm", fn(this: &Set<MixE>, ndx: usize) {
    <MixE as SetElem>::do_erase(this, ndx) // Throws
});
export!("_ZN5realm3SetINS_5MixedEE8do_clearEv", fn(this: &Set<MixE>) {
    <MixE as SetElem>::do_clear(this) // Throws
});
export!("_ZN5realm3SetINS_5MixedEE7migrateEv", fn(this: &Set<MixE>) {
    this.migrate() // Throws
});
export!("_ZN5realm3SetINS_5MixedEE16migration_resortEv", fn(this: &Set<MixE>) {
    this.migration_resort() // Throws
});
export!("_ZN5realm3SetINS_10StringDataEE16migration_resortEv", fn(this: &Set<StrE>) {
    resort_all(this) // Throws
});
export!("_ZN5realm3SetINS_10BinaryDataEE16migration_resortEv", fn(this: &Set<BinE>) {
    resort_all(this) // Throws
});

// ---------------------------------------------------------------------------
// The algebra of sets

/// Sorted values: a set, whose elements are read one by one, or a copy of another collection.
#[derive(Clone, Copy)]
enum Seq<'a> {
    Collection(&'a CollectionBase),
    Values(&'a [Mixed]),
}

impl Seq<'_> {
    fn len(self) -> usize {
        match self {
            Seq::Collection(collection) => collection.len(), // Throws
            Seq::Values(values) => values.len(),
        }
    }

    fn get(self, ndx: usize) -> Mixed {
        match self {
            Seq::Collection(collection) => collection.get_any(ndx), // Throws
            Seq::Values(values) => values[ndx],
        }
    }

    /// Compares an element with one of `other`, which is read second.
    fn compare(self, ndx: usize, other: Seq<'_>, other_ndx: usize) -> Ordering {
        let value = self.get(ndx); // Throws
        let other_value = other.get(other_ndx); // Throws
        compare(&value, &other_value)
    }
}

/// `a.compare(b)`, for values of collections that do not change at the moment.
fn compare(a: &Mixed, b: &Mixed) -> Ordering {
    // SAFETY: the data of both is in the collections.
    unsafe { crate::mixed::compare(a, b) }.cmp(&0)
}

/// `convert_to_set(rhs)`: the values of a collection, sorted and without duplicates.
fn convert_to_set(rhs: &CollectionBase) -> LocalVec<Mixed> {
    let len = rhs.len(); // Throws
    let mut values = LocalVec::new();
    values.reserve(len); // Throws
    for ndx in 0..len {
        values.push(rhs.get_any(ndx)); // Throws
    }
    crate::std_sort::sort(&mut values, |a, b| compare(a, b) == Ordering::Less);
    // std::unique
    let mut kept = 0;
    for ndx in 0..len {
        let sorted: &mut [Mixed] = &mut values;
        if kept == 0 || compare(&sorted[kept - 1], &sorted[ndx]) != Ordering::Equal {
            sorted[kept] = sorted[ndx];
            kept += 1;
        }
    }
    values.0.truncate(kept);
    values
}

/// Runs `f` with the values of the other operand. A set is used as it is.
fn with_other<R>(rhs: &CollectionBase, f: impl FnOnce(Seq<'_>) -> R) -> R {
    match rhs.as_set() {
        Some(set) => f(Seq::Collection(&set.collection)), // Throws
        None => f(Seq::Values(&convert_to_set(rhs))), // Throws
    }
}

/// A sequence with its length, which is read once.
type Range<'a> = (Seq<'a>, usize);

/// Walks through two sorted ranges at once. `visit` gets each pair that meets, and how they
/// compare. It ends the walk with false. The result is where the walk ended in both.
fn walk((a, a_len): Range<'_>, (b, b_len): Range<'_>, mut visit: impl FnMut(Ordering, usize) -> bool) -> [usize; 2] {
    let (mut i, mut j) = (0, 0);
    while i != a_len && j != b_len {
        let order = a.compare(i, b, j); // Throws
        if !visit(order, i) {
            break;
        }
        i += usize::from(order != Ordering::Greater);
        j += usize::from(order != Ordering::Less);
    }
    [i, j]
}

/// `std::set_difference`: the values of `a` that are not in `b`.
fn set_difference(a: Range<'_>, b: Range<'_>) -> LocalVec<Mixed> {
    let mut difference = LocalVec::new();
    let [rest, _] = walk(a, b, |order, i| {
        if order == Ordering::Less {
            difference.push(a.0.get(i)); // Throws
        }
        true
    }); // Throws
    for i in rest..a.1 {
        difference.push(a.0.get(i)); // Throws
    }
    difference
}

/// `std::set_intersection`: the values of `a` that are in `b`.
fn set_intersection(a: Range<'_>, b: Range<'_>) -> LocalVec<Mixed> {
    let mut intersection = LocalVec::new();
    walk(a, b, |order, i| {
        if order == Ordering::Equal {
            intersection.push(a.0.get(i)); // Throws
        }
        true
    }); // Throws
    intersection
}

/// `std::includes`: whether all values of `b` are in `a`.
fn includes(a: Range<'_>, b: Range<'_>) -> bool {
    let [_, end] = walk(a, b, |order, _| order != Ordering::Greater); // Throws
    end == b.1
}

/// The set algebra. The order in which the sizes are read is that of the C++, because the first
/// access to a set allocates its tree.
impl SetBase {
    fn elements(&self) -> Seq<'_> {
        Seq::Collection(&self.collection)
    }

    /// The elements with their number.
    fn range(&self) -> Range<'_> {
        (self.elements(), self.collection.len()) // Throws
    }

    /// `is_subset_of(rhs)`
    pub(crate) fn is_subset_of(&self, rhs: &CollectionBase) -> bool {
        with_other(rhs, |other| includes((other, other.len()), self.range())) // Throws
    }

    /// `is_strict_subset_of(rhs)`
    pub(crate) fn is_strict_subset_of(&self, rhs: &CollectionBase) -> bool {
        // Throws
        with_other(rhs, |other| {
            self.collection.len() != other.len() && includes((other, other.len()), self.range())
        })
    }

    /// `is_superset_of(rhs)`
    pub(crate) fn is_superset_of(&self, rhs: &CollectionBase) -> bool {
        // Throws
        with_other(rhs, |other| {
            let other = (other, other.len());
            includes(self.range(), other)
        })
    }

    /// `is_strict_superset_of(rhs)`
    pub(crate) fn is_strict_superset_of(&self, rhs: &CollectionBase) -> bool {
        // Throws
        with_other(rhs, |other| {
            self.collection.len() != other.len() && {
                let other = (other, other.len());
                includes(self.range(), other)
            }
        })
    }

    /// `intersects(rhs)`
    pub(crate) fn intersects(&self, rhs: &CollectionBase) -> bool {
        // Throws
        with_other(rhs, |other| {
            let other = (other, other.len());
            let mut found = false;
            walk(self.range(), other, |order, _| {
                found = order == Ordering::Equal;
                !found
            });
            found
        })
    }

    /// `set_equals(rhs)`
    pub(crate) fn set_equals(&self, rhs: &CollectionBase) -> bool {
        // Throws
        with_other(rhs, |other| {
            self.collection.len() == other.len() && includes((other, other.len()), self.range())
        })
    }

    /// `assign_union(rhs)`
    pub(crate) fn assign_union(&self, rhs: &CollectionBase) {
        if self.collection.is_same_as(rhs) {
            return;
        }
        with_other(rhs, |other| {
            let new = set_difference((other, other.len()), self.range()); // Throws
            self.insert_all(&new); // Throws
        })
    }

    /// `assign_intersection(rhs)`
    pub(crate) fn assign_intersection(&self, rhs: &CollectionBase) {
        if self.collection.is_same_as(rhs) {
            return;
        }
        with_other(rhs, |other| {
            let common = set_intersection((other, other.len()), self.range()); // Throws
            self.collection.clear(); // Throws
            self.insert_all(&common); // Throws
        })
    }

    /// `assign_difference(rhs)`
    pub(crate) fn assign_difference(&self, rhs: &CollectionBase) {
        if self.collection.is_same_as(rhs) {
            self.collection.clear(); // Throws
            return;
        }
        with_other(rhs, |other| {
            let common = set_intersection((other, other.len()), self.range()); // Throws
            self.erase_all(&common); // Throws
        })
    }

    /// `assign_symmetric_difference(rhs)`
    pub(crate) fn assign_symmetric_difference(&self, rhs: &CollectionBase) {
        if self.collection.is_same_as(rhs) {
            self.collection.clear(); // Throws
            return;
        }
        with_other(rhs, |other| {
            let new = set_difference((other, other.len()), self.range()); // Throws
            let common = set_intersection((other, other.len()), self.range()); // Throws
            self.erase_all(&common); // Throws
            self.insert_all(&new); // Throws
        })
    }

    /// Inserts values from the other operand.
    fn insert_all(&self, values: &[Mixed]) {
        for value in values {
            // SAFETY: the data of the value is in the other operand.
            unsafe { self.insert_any(*value) } // Throws
        }
    }

    /// Erases values from the other operand.
    fn erase_all(&self, values: &[Mixed]) {
        for value in values {
            // SAFETY: the data of the value is in the other operand.
            unsafe { self.erase_any(*value) } // Throws
        }
    }
}

export!("_ZNK5realm7SetBase12is_subset_ofERKNS_14CollectionBaseE", fn(this: &SetBase, rhs: &CollectionBase) -> bool {
    this.is_subset_of(rhs) // Throws
});
export!("_ZNK5realm7SetBase19is_strict_subset_ofERKNS_14CollectionBaseE",
    fn(this: &SetBase, rhs: &CollectionBase) -> bool {
        this.is_strict_subset_of(rhs) // Throws
    }
);
export!("_ZNK5realm7SetBase14is_superset_ofERKNS_14CollectionBaseE",
    fn(this: &SetBase, rhs: &CollectionBase) -> bool {
        this.is_superset_of(rhs) // Throws
    }
);
export!("_ZNK5realm7SetBase21is_strict_superset_ofERKNS_14CollectionBaseE",
    fn(this: &SetBase, rhs: &CollectionBase) -> bool {
        this.is_strict_superset_of(rhs) // Throws
    }
);
export!("_ZNK5realm7SetBase10intersectsERKNS_14CollectionBaseE",
    fn(this: &SetBase, rhs: &CollectionBase) -> bool {
        this.intersects(rhs) // Throws
    }
);
export!("_ZNK5realm7SetBase10set_equalsERKNS_14CollectionBaseE",
    fn(this: &SetBase, rhs: &CollectionBase) -> bool {
        this.set_equals(rhs) // Throws
    }
);
export!("_ZN5realm7SetBase12assign_unionERKNS_14CollectionBaseE",
    fn(this: &SetBase, rhs: &CollectionBase) {
        this.assign_union(rhs) // Throws
    }
);
export!("_ZN5realm7SetBase19assign_intersectionERKNS_14CollectionBaseE",
    fn(this: &SetBase, rhs: &CollectionBase) {
        this.assign_intersection(rhs) // Throws
    }
);
export!("_ZN5realm7SetBase17assign_differenceERKNS_14CollectionBaseE",
    fn(this: &SetBase, rhs: &CollectionBase) {
        this.assign_difference(rhs) // Throws
    }
);
export!("_ZN5realm7SetBase27assign_symmetric_differenceERKNS_14CollectionBaseE",
    fn(this: &SetBase, rhs: &CollectionBase) {
        this.assign_symmetric_difference(rhs) // Throws
    }
);
