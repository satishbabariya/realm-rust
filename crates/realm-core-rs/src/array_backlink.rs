//! Port of `upstream/src/realm/array_backlink.cpp`.
//!
//! `ArrayBacklink : ArrayPayload, private Array` holds one slot per object in a
//! cluster. Each slot encodes that object's incoming links:
//!
//! - `0`: no backlinks.
//! - `key << 1 | 1`: exactly one backlink, stored inline as a tagged value.
//! - an even value: the ref of a `BPlusTree<int64_t>` holding two or more keys.
//!
//! Going from one backlink to two converts the tagged value into a new tree whose
//! first element is the old key. Going from two to one destroys the tree and
//! stores the survivor as a tagged value again. Removal from a tree moves the last
//! key into the removed key's position and then erases the last position.
//!
//! The unit's own vtable, typeinfo and destructors are emitted by its callers
//! (cluster.cpp and others), so only the out-of-line methods live here.
//!
//! `CascadeState::enqueue_for_nullification` is inline in group.hpp. This object
//! was its only emitter, and only this object called it, so the port inlines it
//! into `nullify_fwd_links` and does not export it.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::array::{destroy_deep_ref, ArrayPtr};
use crate::abi::layout as L;

/// What an element of the array says about an object's incoming links.
#[derive(Clone, Copy)]
enum Backlinks {
    None,
    /// One object links here.
    One,
    /// The ref of a tree with the keys of two or more.
    Many(usize),
}

impl Backlinks {
    fn decode(value: i64) -> Self {
        // The shift is unsigned, as in C++.
        let value = value as u64;
        match value {
            0 => Backlinks::None,
            _ if value & 1 != 0 => Backlinks::One,
            _ => Backlinks::Many(value as usize),
        }
    }
}

/// The array of a C++ `ArrayBacklink`. It is **attached** when its array is. A
/// change also needs a valid or null parent.
fn array(this: *const u8) -> ArrayPtr {
    ArrayPtr(this.cast_mut().wrapping_add(L::ArrayBacklink_ARRAY_BASE))
}

/// `void ArrayBacklink::erase(size_t ndx)`
///
/// # Safety
/// As for [`add`].
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    let a = array(this);
    // SAFETY: only this element refers to the tree.
    unsafe {
        if let Backlinks::Many(r#ref) = Backlinks::decode(a.get(ndx)) {
            destroy_deep_ref(r#ref, a.alloc_ptr());
        }
        a.erase(ndx); // Throws
    }
}
