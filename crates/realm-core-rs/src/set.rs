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

use crate::abi::layout as L;
use crate::bplustree::TreeRef;
use crate::bpt::Tree;
use crate::collection::base::CollectionBase;
use crate::collection::check_for_last_unresolved;
use crate::collection_parent::check_column_type_mixed;
use crate::collection_parent::elem::{Elem, LinkE, MixE};
use crate::collection_parent::set_t::{Set, SetElem};
use crate::dictionary::json::call_with_mixed;
use crate::cxx::PendingException;
use crate::error_codes::code;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::lst::{KeyE, LstE};
use crate::obj::{CascadeState, MODE_ALL, MODE_STRONG};
use crate::table::columns::{get_opposite_table_key, remove_recursive};
use crate::to_json::mixed_to_json;
use crate::throw::{throw_format_in, Class};
use crate::to_string::{string_printable, OStream};
use crate::types::{data_type, FunctionRef, Mixed, ObjLink};

pub(crate) mod lnk_set;

/// `CollectionBaseImpl<SetBase>::to_json(out, mode, fn)`. `print_link` writes the links.
///
/// # Safety
/// `print_link` must be a function that takes a `const Mixed&`.
pub(crate) unsafe fn set_to_json(set: &dyn CollectionBase, out: &mut OStream, mode: i32, print_link: FunctionRef) {
    if mode == L::JSONOutputMode_xjson_plus {
        out.write(b"{ \"$set\": "); // Throws
    }
    out.write(b"["); // Throws
    for ndx in 0..set.len() {
        if ndx > 0 {
            out.write(b","); // Throws
        }
        let value = set.get_any(ndx); // Throws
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

/// `throw_invalid_null()`
#[cold]
pub(crate) fn throw_invalid_null(set: &dyn CollectionBase) -> ! {
    // The exception is allocated before the message is built.
    let pending = PendingException::new(L::Exception_SIZE);
    let name = string_printable(set.property_name()); // Throws
    throw_format_in(pending, Class::InvalidArgument, code::PropertyNotNullable, c"Set: %1", &[name]) // Throws
}

/// `set_sorted_indices(len, indices, ascending)`: all indices, in one direction.
pub(crate) fn fill_indices(indices: &mut StdVec<usize>, len: usize, ascending: bool) {
    indices.resize(len, 0); // Throws
    for (i, index) in indices.as_mut_slice().iter_mut().enumerate() {
        *index = if ascending { i } else { len - 1 - i };
    }
}

/// `resort_range(start, end)`: sorts these elements, with as few swaps as possible.
fn resort_range<E: SetElem>(set: &Set<E>, start: usize, end: usize) {
    let end = end.min(set.len()); // Throws
    if start >= end {
        return;
    }
    let mut indices = LocalVec::new();
    fill_indices(&mut indices.0, end - start, true); // Throws
    crate::std_sort::sort(&mut indices, |&a, &b| {
        // The right operand is read first.
        let b = set.get_any(start + b); // Throws
        let a = set.get_any(start + a); // Throws
        // SAFETY: the data of both is in the set, which does not change yet.
        unsafe { crate::mixed::compare(&b, &a) > 0 }
    });
    for i in 0..indices.len() {
        let from = indices[i];
        if from != i {
            set.tree().swap(i + start, start + from); // Throws
            let moved = (i..indices.len()).find(|&j| indices[j] == i).expect("the indices are a permutation");
            indices[moved] = from;
            indices[i] = i;
        }
    }
}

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
            set.base.table().group().validate(link); // Throws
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
        resort_range(self, first_string, end); // Throws
    }
}

/// `Set<StringData>::migration_resort()` and that of `Set<BinaryData>`
pub(crate) fn resort_all<E: SetElem>(set: &Set<E>) {
    resort_range(set, 0, set.len()) // Throws
}
