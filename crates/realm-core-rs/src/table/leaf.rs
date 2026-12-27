//! The array of a column in a cluster, for each type of column, also those that a cluster itself
//! only reads as nullable.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::*;
use crate::abi::array::vtable_fn;
use crate::array_fixed_bytes::{object_id, uuid};
use crate::cluster::leaf::{array_first, payload_first, Kind, LeafBuf};
use crate::types::Mixed;

extern "C" {
    #[link_name = "_ZTVN5realm9ArrayBoolE"]
    static ARRAY_BOOL_VTABLE: [*const u8; 0];
}

/// The class of an array.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LeafClass {
    /// One that a cluster uses.
    Cluster(Kind),
    Bool,
    ObjectId,
    Uuid,
}

/// An array of a class, which a cluster can attach to the array of one of its columns.
pub(super) struct Leaf<'a> {
    pub(super) class: LeafClass,
    /// The object, which is `this` for the members of its class.
    pub(super) object: *mut u8,
    /// Its base class `ArrayPayload`.
    pub(super) payload: *mut u8,
    /// Its base class `Array`, or the first array in it.
    pub(super) array: &'a ArrayCell,
}

impl Leaf<'_> {
    /// The elements of a `BasicArray<T>`.
    ///
    /// # Safety
    /// The array must be an attached one of this type.
    pub(super) unsafe fn elements<T: Copy>(&self) -> *mut T {
        // SAFETY: same contract.
        unsafe { self.array.as_ptr().data().cast() }
    }

    /// `get_any(ndx)`
    ///
    /// # Safety
    /// The array must be attached and have this element. A string or binary value points to it.
    pub(super) unsafe fn value(&self, ndx: usize) -> Mixed {
        const PAYLOAD_GET_ANY: usize = 0x20;
        type GetAny = unsafe extern "C-unwind" fn(*const u8, usize) -> Mixed;
        // SAFETY: same contract. The slot is that of `Mixed get_any(size_t) const`.
        unsafe { vtable_fn::<GetAny>(self.payload, PAYLOAD_GET_ANY)(self.payload, ndx) }
    }
}

/// Runs `f` with a `Class(alloc)`, which is not attached.
///
/// # Safety
/// `alloc` must be a valid allocator.
pub(super) unsafe fn with_leaf<R>(class: LeafClass, alloc: *const u8, f: impl FnOnce(&Leaf) -> R) -> R {
    // Each storage has room for the classes that use it, and the array stays in place. Those in
    // `other` have destructors that do nothing.
    let mut buf = LeafBuf::new();
    let mut other = [0u64; 16];
    let other = other.as_mut_ptr().cast::<u8>();
    // SAFETY: same contract. The offsets are those of the address points in each vtable, and of
    // the `ArrayPayload` and the array in each class.
    unsafe {
        let (object, payload, array) = match class {
            LeafClass::Cluster(kind) => {
                let object = buf.construct(kind, alloc).as_ptr();
                match kind {
                    Kind::Int | Kind::IntNull | Kind::BoolNull => (object, L::Array_SIZE, 0),
                    Kind::Float | Kind::Double => (object, L::Node_SIZE, 0),
                    _ => (object, 0, size_of::<usize>()),
                }
            }
            LeafClass::Bool => {
                array_first(other, (&raw const ARRAY_BOOL_VTABLE).cast(), 0x10, 0x68, 0x98, alloc);
                (other, L::Array_SIZE, 0)
            }
            LeafClass::ObjectId => {
                payload_first(other, object_id::VTABLE.as_ptr().cast(), 0x60, 0xa0, alloc);
                (other, 0, size_of::<usize>())
            }
            LeafClass::Uuid => {
                payload_first(other, uuid::VTABLE.as_ptr().cast(), 0x60, 0xa0, alloc);
                (other, 0, size_of::<usize>())
            }
        };
        f(&Leaf { class, object, payload: object.add(payload), array: &*object.add(array).cast() }) // Throws
    }
}
