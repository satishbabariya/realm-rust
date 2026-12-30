//! The array of a column in a cluster, for each type of column, also those that a cluster itself
//! only reads as nullable.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(super) use crate::cluster::leaf::{Kind, Leaf};
use crate::cluster::leaf::LeafBuf;
use super::Table;

/// Runs `f` with an array of the class for `kind`, which is not attached.
pub(crate) fn with_leaf<R>(t: &Table, kind: Kind, f: impl FnOnce(Leaf<'_>) -> R) -> R {
    let mut buffer = LeafBuf::new();
    // SAFETY: the allocator is that of the table, and the array stays in place.
    f(unsafe { buffer.construct(kind, t.allocator()) }) // Throws
}
