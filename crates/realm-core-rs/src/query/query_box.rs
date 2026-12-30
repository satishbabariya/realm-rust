//! What the C API does with a `Query`, and the owner of a shared `DescriptorOrdering`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ops::Deref;

use super::q::Query;
use crate::sort_descriptor::DescriptorOrdering;

impl Query {
    /// `Query(this.and_query(other))`. The copies matter: a set of values for `IN` has another order in them, which the
    /// description shows.
    pub(crate) fn and(mut self, other: &Query) -> Self {
        self.and_query(&mut other.clone()); // Throws
        self.clone() // Throws
    }
}

/// `util::bind_ptr<DescriptorOrdering>` that is not null.
pub(crate) struct SharedOrdering(*mut u8);

impl SharedOrdering {
    pub(crate) fn new(ordering: DescriptorOrdering) -> Self {
        let ordering = ordering.into_shared();
        // SAFETY: a shared ordering, with no owner yet.
        unsafe { DescriptorOrdering::bind(ordering) };
        SharedOrdering(ordering)
    }
}

impl Clone for SharedOrdering {
    fn clone(&self) -> Self {
        // SAFETY: this has a reference.
        unsafe { DescriptorOrdering::bind(self.0) };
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
        unsafe { DescriptorOrdering::unbind(self.0) }
    }
}
