//! An owner of `Results`, with the functions that the C API has for them.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::MaybeUninit;

use super::*;
use crate::libstdcxx::CxxBox;
use crate::obj::Obj;
use crate::object_store::collection::Accessor;
use crate::object_store::collection_notifier::{Callback, NotificationToken};
use crate::object_store::deep_change_checker::KeyPathArray;
use crate::object_store::shared_realm::RealmRef;
use crate::query::query_box::QueryBox;
use crate::types::{Mixed, TableRef};

/// `Results` that stay where they were constructed.
///
/// The functions of `Results` change them behind a `&`, with the address and never with a reference. They lock a mutex
/// for that.
pub(crate) struct ResultsBox(CxxBox<MaybeUninit<Results>>);

type AggregateFn = unsafe extern "C-unwind" fn(*mut OptMixed, *mut u8, i64) -> *mut OptMixed;

impl ResultsBox {
    /// # Safety
    /// `init` must construct `Results` at its argument.
    pub(crate) unsafe fn construct(init: impl FnOnce(*mut u8)) -> Self {
        // SAFETY: same contract.
        ResultsBox(unsafe { CxxBox::construct(|results: *mut MaybeUninit<Results>| init(results.cast())) })
    }

    /// `Results(realm, query, ordering)`
    pub(crate) fn of_query(realm: &RealmRef, query: QueryBox, ordering: &DescriptorOrdering) -> Self {
        let (mut realm, ordering) = (realm.shared().clone(), ordering.clone()); // Throws
        // SAFETY: the arguments are moved from.
        unsafe { Self::construct(|this| results_query_c1(this, (&raw mut realm).cast(), query.as_ptr(), ordering.as_ptr())) }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.0.address().cast()
    }

    /// The realm. Invalid results can have none.
    pub(crate) fn realm(&self) -> Option<&RealmRef> {
        // SAFETY: these are results. Nothing changes the realm.
        unsafe {
            let realm = &(*rp(self.as_ptr())).realm;
            (!realm.get().is_null()).then(|| RealmRef::of(realm))
        }
    }

    pub(crate) fn is_valid(&self) -> bool {
        // SAFETY: these are results. So it is in the functions below.
        unsafe { results_is_valid(self.as_ptr()) } // Throws
    }

    pub(crate) fn is_frozen(&self) -> bool {
        // SAFETY: as above.
        unsafe { results_is_frozen(self.as_ptr()) }
    }

    /// `size()`
    pub(crate) fn len(&self) -> usize {
        // SAFETY: as above.
        unsafe { results_size(self.as_ptr()) } // Throws
    }

    /// `get_table()`
    pub(crate) fn table(&self) -> TableRef {
        // SAFETY: as above.
        unsafe { results_get_table(self.as_ptr()) } // Throws
    }

    /// `get_query()`
    pub(crate) fn query(&self) -> QueryBox {
        // SAFETY: as above.
        unsafe { QueryBox::construct(|query| _ = results_get_query(query, self.as_ptr())) } // Throws
    }

    /// `get_any(index)`
    pub(crate) fn get(&self, index: usize) -> Mixed {
        let mut value = Mixed::NULL;
        // SAFETY: as above.
        unsafe { results_get_any(&mut value, self.as_ptr(), index) }; // Throws
        value
    }

    /// `get<Obj>(index)`
    pub(crate) fn object(&self, index: usize) -> Obj {
        let mut object = Obj::null();
        // SAFETY: as above.
        unsafe { results_get_obj(&mut object, self.as_ptr(), index) }; // Throws
        object
    }

    /// `get_list(index)` or `get_dictionary(index)`
    pub(crate) fn nested<T: Accessor>(&self, index: usize) -> T {
        // SAFETY: as above.
        unsafe { results_get_nested(self.as_ptr(), index) } // Throws
    }

    /// `index_of(value)`: `usize::MAX` if there is none.
    pub(crate) fn index_of(&self, value: &Mixed) -> usize {
        // SAFETY: as above.
        unsafe { results_index_of_mixed(self.as_ptr(), value) } // Throws
    }

    /// `index_of(object)`: `usize::MAX` if there is none.
    pub(crate) fn index_of_object(&self, object: &Obj) -> usize {
        // SAFETY: as above.
        unsafe { results_index_of_obj(self.as_ptr(), object) } // Throws
    }

    /// `clear()`: removes the elements from the realm or the collection.
    pub(crate) fn clear(&self) {
        // SAFETY: as above.
        unsafe { results_clear(self.as_ptr()) } // Throws
    }

    fn aggregate(&self, function: AggregateFn, column: i64) -> Option<Mixed> {
        let mut value = OptMixed::NONE;
        // SAFETY: as above.
        unsafe { function(&mut value, self.as_ptr(), column) }; // Throws
        value.get()
    }

    pub(crate) fn min(&self, column: i64) -> Option<Mixed> {
        self.aggregate(results_min, column) // Throws
    }

    pub(crate) fn max(&self, column: i64) -> Option<Mixed> {
        self.aggregate(results_max, column) // Throws
    }

    pub(crate) fn sum(&self, column: i64) -> Option<Mixed> {
        self.aggregate(results_sum, column) // Throws
    }

    pub(crate) fn average(&self, column: i64) -> Option<Mixed> {
        self.aggregate(results_average, column) // Throws
    }

    /// `filter(query)`
    pub(crate) fn filter(&self, query: &QueryBox) -> Self {
        // SAFETY: as above.
        unsafe { Self::construct(|this| _ = results_filter(this, self.as_ptr(), query.as_ptr())) } // Throws
    }

    /// `apply_ordering(ordering)`
    pub(crate) fn apply_ordering(&self, ordering: &DescriptorOrdering) -> Self {
        let ordering = ordering.clone(); // Throws
        // SAFETY: as above. The ordering is moved from.
        unsafe { Self::construct(|this| _ = results_apply_ordering(this, self.as_ptr(), ordering.as_ptr())) } // Throws
    }

    /// `limit(max_count)`
    pub(crate) fn limit(&self, max_count: usize) -> Self {
        // SAFETY: as above.
        unsafe { Self::construct(|this| _ = results_limit(this, self.as_ptr(), max_count)) } // Throws
    }

    /// `snapshot()`
    pub(crate) fn snapshot(&self) -> Self {
        // SAFETY: as above.
        unsafe { Self::construct(|this| _ = results_snapshot(this, self.as_ptr())) } // Throws
    }

    /// `freeze(realm)`: the same results in another realm.
    pub(crate) fn freeze(&self, realm: &RealmRef) -> Self {
        let realm = (&raw const *realm.shared()).cast();
        // SAFETY: as above.
        unsafe { Self::construct(|this| _ = results_freeze(this, self.as_ptr(), realm)) } // Throws
    }

    pub(crate) fn add_notification_callback(&self, callback: Callback, key_paths: Option<KeyPathArray>) -> NotificationToken {
        // SAFETY: as above.
        unsafe { results_add_notification_callback(self.as_ptr(), callback, key_paths) } // Throws
    }
}

impl Clone for ResultsBox {
    fn clone(&self) -> Self {
        // SAFETY: these are results.
        unsafe { Self::construct(|copy| results_copy_c1(copy, self.as_ptr())) } // Throws
    }
}

impl Drop for ResultsBox {
    fn drop(&mut self) {
        // SAFETY: the results are constructed, and not used again.
        unsafe { results_d1(self.as_ptr()) }
    }
}
