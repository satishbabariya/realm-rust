//! The descriptors that a view is sorted, filtered and shortened by.

use core::mem::{offset_of, size_of, MaybeUninit};
use core::ptr::null;

use super::TableView;
use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::cxx::{CxxObj};
use crate::group::Group;
use crate::libstdcxx::{BitVec, LocalVec, Movable, StdVec, VecCell};
use crate::path_element::PathElement;
use crate::sort_descriptor::{
    columns_descriptor_c2, distinct_d1, ordering_append_distinct, ordering_assign, ordering_collect_dependencies,
    ordering_get_versions, ordering_will_apply_distinct, ordering_will_apply_sort, sorter_cache_first_column, sorter_destroy, veck_destroy, vveck_destroy,
    DISTINCT_DESCRIPTOR_VTABLE,
};
use crate::table::{Table, TableVersions};
use crate::types::TableRef;

/// `DescriptorOrdering`
#[repr(C)]
pub struct DescriptorOrdering {
    vtable: *const u8,
    ref_count: usize,
    descriptors: VecCell<*const u8>,
    dependencies: VecCell<u32>,
}
const _: () = {
    assert!(size_of::<DescriptorOrdering>() == L::DescriptorOrdering_SIZE);
    assert!(offset_of!(DescriptorOrdering, descriptors) == L::DescriptorOrdering_m_descriptors);
};

impl DescriptorOrdering {
    pub(crate) const fn new() -> Self {
        extern "C" {
            #[link_name = "_ZTVN5realm18DescriptorOrderingE"]
            static VTABLE: [*const u8; 0];
        }
        DescriptorOrdering {
            vtable: (&raw const VTABLE).cast::<u8>().wrapping_add(16),
            ref_count: 0,
            descriptors: VecCell::new(),
            dependencies: VecCell::new(),
        }
    }

    /// `DescriptorOrdering(DescriptorOrdering&&)`: a new ordering with the descriptors and dependencies of
    /// this, which is left with none.
    pub(crate) fn take(&self) -> Self {
        let ordering = Self::new();
        ordering.descriptors.move_from(self.descriptors.take());
        ordering.dependencies.move_from(self.dependencies.take());
        ordering
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        (&raw const *self).cast_mut().cast()
    }

    pub(crate) fn len(&self) -> usize {
        self.descriptors.len()
    }

    /// The direction of the last `SortDescriptor`, true for ascending, and whether there is a `DistinctDescriptor`.
    /// This is all that matters for a collection of plain values.
    pub(crate) fn sort_and_distinct(&self) -> (Option<bool>, bool) {
        let (mut sort_order, mut distinct) = (None, false);
        for descriptor in (0..self.len()).filter_map(|ndx| self.get(ndx)) {
            match descriptor.descriptor_type() {
                DESCRIPTOR_TYPE_SORT => sort_order = descriptor.first_direction(),
                DESCRIPTOR_TYPE_DISTINCT => distinct = true,
                _ => {}
            }
        }
        (sort_order, distinct)
    }

    pub(super) fn get(&self, ndx: usize) -> Option<Descriptor<'_>> {
        self.descriptors.get(ndx).map(|descriptor| {
            // SAFETY: this owns its descriptors.
            Descriptor(unsafe { &*descriptor.cast() })
        })
    }

    /// `will_apply_sort()`
    pub(super) fn will_apply_sort(&self) -> bool {
        // SAFETY: this is valid.
        unsafe { ordering_will_apply_sort(self.as_ptr()) }
    }

    /// `will_apply_distinct()`
    pub(super) fn will_apply_distinct(&self) -> bool {
        // SAFETY: this is valid.
        unsafe { ordering_will_apply_distinct(self.as_ptr()) }
    }

    /// The move assignment: the descriptors of this are deleted, and `other` is left without any.
    pub(super) fn move_assign(&self, other: &DescriptorOrdering) {
        let old = self.descriptors.take();
        self.descriptors.move_from(other.descriptors.take());
        for &descriptor in old.iter() {
            if !descriptor.is_null() {
                // SAFETY: this owned the descriptor, which `new` made; nothing else points to it now.
                unsafe { crate::object_store::results::helpers::vdelete(descriptor.cast_mut()) }
            }
        }
        drop(old);
        self.dependencies.move_from(other.dependencies.take());
    }

    /// The copy assignment.
    pub(super) fn assign(&self, other: &DescriptorOrdering) {
        // SAFETY: both are valid.
        unsafe { ordering_assign(self.as_ptr(), other.as_ptr()) }; // Throws
    }

    /// `collect_dependencies(m_table.unchecked_ptr())`
    ///
    /// # Safety
    /// The table must be alive.
    pub(crate) unsafe fn collect_dependencies(&self, table: TableRef) {
        // SAFETY: same contract.
        unsafe { ordering_collect_dependencies(self.as_ptr(), table.table) } // Throws
    }

    /// `get_versions(group, versions)`: adds the versions of the tables that the descriptors use.
    pub(crate) fn add_versions(&self, group: Option<&Group>, versions: &mut TableVersions) {
        let group = group.map_or(null(), |group| group.as_ptr().cast_const());
        // SAFETY: this is valid. It only uses the group if it has dependencies, which are tables of it.
        unsafe { ordering_get_versions(self.as_ptr(), group, (&raw mut *versions).cast()) } // Throws
    }
}

/// The other values of `DescriptorType`, which are before that of a limit.
const DESCRIPTOR_TYPE_SORT: i32 = 0;
const DESCRIPTOR_TYPE_DISTINCT: i32 = 1;
const _: () = assert!(L::DescriptorType_Limit == 2);

/// `BaseDescriptor`
#[derive(Clone, Copy)]
pub(super) struct Descriptor<'a>(&'a *const u8);

impl Descriptor<'_> {
    fn as_ptr(self) -> *const u8 {
        (&raw const *self.0).cast()
    }

    /// `get_type()`
    fn descriptor_type(self) -> i32 {
        type GetType = unsafe extern "C-unwind" fn(*const u8) -> i32;
        // SAFETY: the slot has this signature.
        unsafe { vtable_fn::<GetType>(self.as_ptr(), L::BaseDescriptor_get_type_VSLOT)(self.as_ptr()) }
    }

    /// `is_ascending(0)` of a `SortDescriptor`, for which this must be called only.
    fn first_direction(self) -> Option<bool> {
        assert!(self.descriptor_type() == DESCRIPTOR_TYPE_SORT);
        // SAFETY: a descriptor of this type has this vector. Its first word is initialized if it has a bit.
        unsafe {
            let ascending = &*self.as_ptr().add(L::SortDescriptor_m_ascending).cast::<BitVec>();
            (ascending.len() != 0).then(|| ascending.first())
        }
    }

    /// The `m_limit` of a `LimitDescriptor`.
    pub(super) fn as_limit(self) -> Option<usize> {
        (self.descriptor_type() == L::DescriptorType_Limit).then(|| {
            // SAFETY: a descriptor of this type has the limit.
            unsafe { self.as_ptr().add(L::LimitDescriptor_m_limit).cast::<usize>().read() }
        })
    }

    /// `need_indexpair()`: whether this works on index pairs, and not on keys.
    pub(super) fn needs_index_pairs(self) -> bool {
        type NeedIndexpair = unsafe extern "C-unwind" fn(*const u8) -> bool;
        // SAFETY: the slot has this signature.
        unsafe { vtable_fn::<NeedIndexpair>(self.as_ptr(), L::BaseDescriptor_need_indexpair_VSLOT)(self.as_ptr()) }
    }

    /// `execute(index_pairs, sorter(table, index_pairs), next)`
    pub(super) fn execute_on_pairs(self, table: &Table, pairs: &mut StdVec<IndexPair>, next: Option<Self>) {
        type Sorter = unsafe extern "C-unwind" fn(*mut u8, *const u8, *const u8, *const u8) -> *mut u8;
        type Execute = unsafe extern "C-unwind" fn(*const u8, *mut u8, *const u8, *const u8);
        let this = self.as_ptr();
        let pairs: *mut u8 = (&raw mut *pairs).cast();
        let next = next.map_or(null(), Self::as_ptr);
        let mut predicate = CxxObj::<{ L::Sorter_SIZE / 8 }>::new();
        // SAFETY: the slots have these signatures. The sorter stays in place.
        unsafe {
            vtable_fn::<Sorter>(this, L::BaseDescriptor_sorter_VSLOT)(predicate.ptr(), this, table.as_ptr(), pairs);
            predicate.constructed(|sorter| sorter_destroy(sorter));
            // The values of the first column are copied to the pairs.
            sorter_cache_first_column(predicate.ptr(), pairs); // Throws
            let execute = vtable_fn::<Execute>(this, L::BaseDescriptor_execute_indexpairs_VSLOT);
            execute(this, pairs, predicate.ptr(), next); // Throws
        }
    }

    /// `execute(table, key_values, next)`
    pub(super) fn execute_on_keys(self, table: &Table, keys: &VecCell<i64>, next: Option<Self>) {
        type Execute = unsafe extern "C-unwind" fn(*const u8, *const u8, *mut u8, *const u8);
        let this = self.as_ptr();
        let next = next.map_or(null(), Self::as_ptr);
        // SAFETY: the slot has this signature. The keys are the first member of `KeyValues`, and the only one
        // that a descriptor uses.
        unsafe {
            let execute = vtable_fn::<Execute>(this, L::BaseDescriptor_execute_keyvalues_VSLOT);
            execute(this, table.as_ptr(), keys.as_ptr().cast(), next); // Throws
        }
    }
}

/// `BaseDescriptor::IndexPair`: the key of an object and its index in the view.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct IndexPair {
    pub(super) key: i64,
    index_in_view: usize,
    /// The value of the first column to sort by. A null has only the type, as in C++.
    value_type: u32,
    value: MaybeUninit<[u32; 5]>,
}
const _: () = {
    assert!(size_of::<IndexPair>() == L::IndexPair_SIZE);
    assert!(offset_of!(IndexPair, key) == L::IndexPair_key_for_object);
    assert!(offset_of!(IndexPair, index_in_view) == L::IndexPair_index_in_view);
    assert!(offset_of!(IndexPair, value_type) == L::IndexPair_cached_value + L::Mixed_m_type);
};

impl IndexPair {
    pub(super) fn new(key: i64, index_in_view: usize) -> Self {
        IndexPair { key, index_in_view, value_type: 0, value: MaybeUninit::uninit() }
    }
}

// --- Arguments --------------------------------------------------------------------------------------------

/// `std::function<bool(const Obj&)>`
#[repr(C)]
struct Predicate {
    functor: MaybeUninit<[usize; 2]>,
    manager: Option<unsafe extern "C-unwind" fn(*mut Predicate, *const Predicate, i32) -> bool>,
    invoker: *const u8,
}
const _: () = assert!(size_of::<Predicate>() == L::StdFunction_SIZE);

/// `FilterDescriptor`
#[repr(C)]
pub struct FilterDescriptor {
    vtable: *const u8,
    predicate: Predicate,
}
const _: () = {
    assert!(size_of::<FilterDescriptor>() == L::FilterDescriptor_SIZE);
    assert!(offset_of!(FilterDescriptor, predicate) == L::FilterDescriptor_m_predicate);
};

impl FilterDescriptor {
}

/// `ExtendedColumnKey`
#[repr(C)]
struct ExtendedColumnKey {
    col_key: i64,
    index: PathElement,
}
const _: () = {
    assert!(size_of::<ExtendedColumnKey>() == L::ExtendedColumnKey_SIZE);
    assert!(offset_of!(ExtendedColumnKey, col_key) == L::ExtendedColumnKey_m_colkey);
    assert!(offset_of!(ExtendedColumnKey, index) == L::ExtendedColumnKey_m_index);
};
// SAFETY: this module makes only elements without a string.
unsafe impl Movable for ExtendedColumnKey {}

type ColumnPath = StdVec<ExtendedColumnKey>;
// SAFETY: a vector points only to its buffer.
unsafe impl Movable for ColumnPath {}

/// `std::vector<std::vector<ExtendedColumnKey>>{{column}}`. C++ first makes the inner vector in an initializer
/// list, and then a copy of it in the outer one. Both live until the end of the statement.
struct ColumnPaths {
    paths: StdVec<ColumnPath>,
    initializer: ColumnPath,
}

impl ColumnPaths {
    fn new(col_key: i64) -> Self {
        let mut this = ColumnPaths { paths: StdVec::EMPTY, initializer: ColumnPath::EMPTY };
        this.initializer.push(ExtendedColumnKey { col_key, index: PathElement::ALL }); // Throws
        this.paths.reserve(1); // Throws
        this.paths.push(ColumnPath::EMPTY);
        this.paths.as_mut_slice()[0].push(ExtendedColumnKey { col_key, index: PathElement::ALL }); // Throws
        this
    }
}

impl Drop for ColumnPaths {
    fn drop(&mut self) {
        // SAFETY: the vectors are constructed, and are not used again.
        unsafe {
            vveck_destroy((&raw mut self.paths).cast());
            veck_destroy((&raw mut self.initializer).cast());
        }
    }
}

impl TableView {

    /// `distinct(columns)`
    ///
    /// # Safety
    /// `columns` must be a constructed `DistinctDescriptor`. This moves its columns out.
    pub(super) unsafe fn distinct(&self, columns: *mut u8) {
        // SAFETY: same contract.
        unsafe { ordering_append_distinct(self.ordering.as_ptr(), columns) }; // Throws
        self.collect_dependencies(); // Throws
        self.do_sync(); // Throws
    }

    /// `distinct(column)`
    pub(crate) fn distinct_by(&self, column: i64) {
        let mut columns = ColumnPaths::new(column); // Throws
        let mut descriptor = CxxObj::<{ L::DistinctDescriptor_SIZE / 8 }>::new();
        // SAFETY: the vector is constructed. A `DistinctDescriptor` is a `ColumnsDescriptor` with another vtable.
        unsafe {
            columns_descriptor_c2(descriptor.ptr(), (&raw mut columns.paths).cast());
            descriptor.ptr().cast::<*const u8>().write(DISTINCT_DESCRIPTOR_VTABLE.as_ptr().add(2).cast());
            descriptor.constructed(|descriptor| distinct_d1(descriptor));
            self.distinct(descriptor.ptr()); // Throws
        }
        descriptor.destroy();
    }

    /// `m_descriptor_ordering.collect_dependencies(m_table)`
    pub(super) fn collect_dependencies(&self) {
        // SAFETY: the table is as this type says.
        unsafe { self.ordering.collect_dependencies(self.table.get()) } // Throws
    }

    /// `do_apply_descriptors`: sorts, filters and shortens the keys as `ordering` says.
    pub(super) fn apply_descriptors(&self, ordering: &DescriptorOrdering) {
        if ordering.len() == 0 || self.len() == 0 {
            return;
        }
        // The keys of a step that needs them with their indexes. Keys without an object go to the end.
        let mut pairs = LocalVec::<IndexPair>::new();
        let mut in_pairs = false;
        let mut num_detached = 0;
        let mut len = self.len();
        let take_from_pairs = |pairs: &[IndexPair], num_detached: usize| {
            self.keys.clear();
            pairs.iter().for_each(|pair| self.keys.push(pair.key)); // Throws
            (0..num_detached).for_each(|_| self.keys.push(super::NULL_KEY)); // Throws
        };
        for ndx in 0..ordering.len() {
            let Some(descriptor) = ordering.get(ndx) else { break };
            let next = ordering.get(ndx + 1);
            if descriptor.needs_index_pairs() {
                if !in_pairs {
                    pairs.reserve(len); // Throws
                    pairs.clear();
                    for ndx in 0..len {
                        let key = self.keys.at(ndx);
                        // Throws
                        if self.has_object(key) {
                            pairs.push(IndexPair::new(key, ndx));
                        } else {
                            num_detached += 1;
                        }
                    }
                    in_pairs = true;
                }
                descriptor.execute_on_pairs(self.table(), &mut pairs.0, next); // Throws
            } else {
                if core::mem::replace(&mut in_pairs, false) {
                    take_from_pairs(&pairs, num_detached); // Throws
                }
                descriptor.execute_on_keys(self.table(), &self.keys, next); // Throws
                len = self.len();
            }
        }
        if in_pairs {
            take_from_pairs(&pairs, num_detached); // Throws
        }
    }
}
