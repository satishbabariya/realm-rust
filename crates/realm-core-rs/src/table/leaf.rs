//! The array of a column in a cluster, for each type of column, also those that a cluster itself
//! only reads as nullable.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::*;
use crate::array_fixed_bytes::{object_id, uuid};
use crate::cluster::leaf::{array_first, payload_first, Kind, LeafBuf};

extern "C" {
    #[link_name = "_ZTVN5realm9ArrayBoolE"]
    static ARRAY_BOOL_VTABLE: [*const u8; 0];
}

/// The class of an array.
#[derive(Clone, Copy)]
pub(super) enum LeafClass {
    /// One that a cluster uses.
    Cluster(Kind),
    Bool,
    ObjectId,
    Uuid,
}

/// Runs `f` with the `ArrayPayload` of a `Class(alloc)`, which is not attached.
///
/// # Safety
/// `alloc` must be a valid allocator.
pub(super) unsafe fn with_leaf<R>(class: LeafClass, alloc: *const u8, f: impl FnOnce(*mut u8) -> R) -> R {
    // Each storage has room for the classes that use it, and the array stays in place. Those in
    // `other` have destructors that do nothing.
    let mut buf = LeafBuf::new();
    let mut other = [0u64; 16];
    let other = other.as_mut_ptr().cast::<u8>();
    // SAFETY: same contract. The offsets are those of the address points in each vtable, and of
    // the `ArrayPayload` in each class.
    unsafe {
        let payload = match class {
            LeafClass::Cluster(kind) => {
                let leaf = buf.construct(kind, alloc).p;
                match kind {
                    Kind::Int | Kind::IntNull | Kind::BoolNull => leaf.add(L::Array_SIZE),
                    Kind::Float | Kind::Double => leaf.add(L::Node_SIZE),
                    _ => leaf,
                }
            }
            LeafClass::Bool => {
                array_first(other, (&raw const ARRAY_BOOL_VTABLE).cast(), 0x10, 0x68, 0x98, alloc);
                other.add(L::Array_SIZE)
            }
            LeafClass::ObjectId => {
                payload_first(other, object_id::VTABLE.as_ptr().cast(), 0x60, 0xa0, alloc);
                other
            }
            LeafClass::Uuid => {
                payload_first(other, uuid::VTABLE.as_ptr().cast(), 0x60, 0xa0, alloc);
                other
            }
        };
        f(payload) // Throws
    }
}
