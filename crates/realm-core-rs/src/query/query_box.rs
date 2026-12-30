//! What the C API does with a `Query`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::q::Query;

impl Query {
    /// `Query(this.and_query(other))`. The copies matter: a set of values for `IN` has another order in them, which the
    /// description shows.
    pub(crate) fn and(mut self, other: &Query) -> Self {
        self.and_query(&mut other.clone()); // Throws
        self.clone() // Throws
    }
}
