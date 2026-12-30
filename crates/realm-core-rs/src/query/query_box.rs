//! Owners of a `Query` and of a shared `DescriptorOrdering`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::MaybeUninit;
use core::ops::Deref;
use core::ptr::null_mut;

use super::q::{
    ordering_bind, ordering_unbind, qp, query_and_query, query_copy_c1, query_d1, query_get_ordering, query_set_ordering,
    Query,
};
use super::q_exec::{count_ordering, find, get_description};
use crate::libstdcxx::CxxBox;
use crate::sort_descriptor::DescriptorOrdering;
use crate::to_string::with_built_string;
use crate::types::TableRef;

/// A `Query` that stays where it was constructed. The transaction of the query must be there when it is used.
pub(crate) struct QueryBox(CxxBox<MaybeUninit<Query>>);

impl QueryBox {
    /// # Safety
    /// `init` must construct a `Query` at its argument.
    pub(crate) unsafe fn construct(init: impl FnOnce(*mut u8)) -> Self {
        // SAFETY: same contract.
        QueryBox(unsafe { CxxBox::construct(|query: *mut MaybeUninit<Query>| init(query.cast())) })
    }

    /// # Safety
    /// `query` must be a `Query` from `new`, which this owns from now on.
    pub(crate) unsafe fn from_raw(query: *mut u8) -> Self {
        // SAFETY: same contract.
        QueryBox(unsafe { CxxBox::from_raw(query.cast()) }.expect("the pointer has a query"))
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.0.address().cast()
    }

    pub(crate) fn table_ref(&self) -> TableRef {
        // SAFETY: this is a query.
        unsafe { (*qp(self.as_ptr())).table }
    }

    /// `Query(this.and_query(other))`. The copy matters: a set of values for `IN` has another order in it, which the
    /// description shows.
    pub(crate) fn and(self, other: &QueryBox) -> Self {
        // SAFETY: both are queries.
        unsafe { query_and_query(self.as_ptr(), other.as_ptr()) }; // Throws
        self.clone() // Throws
    }

    /// `get_ordering()`: the query does not have it any more.
    pub(crate) fn take_ordering(&mut self) -> Option<SharedOrdering> {
        let mut ordering = null_mut();
        // SAFETY: this is a query, whose reference is moved out.
        unsafe {
            query_get_ordering(&mut ordering, self.as_ptr());
            SharedOrdering::from_raw(ordering)
        }
    }

    /// `set_ordering(ordering)`
    pub(crate) fn set_ordering(&self, ordering: SharedOrdering) {
        let mut ordering = core::mem::ManuallyDrop::new(ordering).0;
        // SAFETY: this is a query, which takes over the reference.
        unsafe { query_set_ordering(self.as_ptr(), &mut ordering) };
    }

    /// `count(ordering)`
    pub(crate) fn count(&self, ordering: &DescriptorOrdering) -> usize {
        // SAFETY: both are alive.
        unsafe { count_ordering(self.as_ptr(), ordering.as_ptr()) } // Throws
    }

    /// `find()`: the key of the first object, or the null key.
    pub(crate) fn find(&self) -> i64 {
        // SAFETY: this is a query.
        unsafe { find(self.as_ptr()) } // Throws
    }

    /// `get_description()`
    pub(crate) fn description(&self) -> Vec<u8> {
        // SAFETY: this is a query. The function constructs the string.
        unsafe { with_built_string(|text| _ = get_description(text.cast(), self.as_ptr()), <[u8]>::to_vec) } // Throws
    }
}

impl Clone for QueryBox {
    fn clone(&self) -> Self {
        // SAFETY: this is a query.
        unsafe { Self::construct(|copy| query_copy_c1(copy, self.as_ptr())) } // Throws
    }
}

impl Drop for QueryBox {
    fn drop(&mut self) {
        // SAFETY: the query is constructed, and not used again.
        unsafe { query_d1(self.as_ptr()) }
    }
}

/// `util::bind_ptr<DescriptorOrdering>` that is not null.
pub(crate) struct SharedOrdering(*mut u8);

impl SharedOrdering {
    pub(crate) fn new(ordering: DescriptorOrdering) -> Self {
        let ordering = ordering.into_shared();
        // SAFETY: a shared ordering, with no owner yet.
        unsafe { ordering_bind(ordering) };
        SharedOrdering(ordering)
    }

    /// # Safety
    /// `ordering` must be null, or a shared ordering whose reference this owns from now on.
    unsafe fn from_raw(ordering: *mut u8) -> Option<Self> {
        (!ordering.is_null()).then_some(SharedOrdering(ordering))
    }
}

impl Clone for SharedOrdering {
    fn clone(&self) -> Self {
        // SAFETY: this has a reference.
        unsafe { ordering_bind(self.0) };
        SharedOrdering(self.0)
    }
}

impl Deref for SharedOrdering {
    type Target = DescriptorOrdering;
    fn deref(&self) -> &DescriptorOrdering {
        // SAFETY: this has a reference.
        unsafe { DescriptorOrdering::from_ptr(self.0) }
    }
}

impl Drop for SharedOrdering {
    fn drop(&mut self) {
        // SAFETY: this has a reference, which is not used again.
        unsafe { ordering_unbind(self.0) }
    }
}
