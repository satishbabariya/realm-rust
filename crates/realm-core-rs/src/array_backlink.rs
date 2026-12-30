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

use core::mem::MaybeUninit;

use crate::abi::array::{destroy_deep_ref, translate, ArrayPtr};
use crate::abi::layout as L;
use crate::bplustree::base_size_from_header;
use crate::int_tree::BTree;

/// What an element of the array says about an object's incoming links.
#[derive(Clone, Copy)]
enum Backlinks {
    None,
    /// The key of the one object that links here.
    One(i64),
    /// The ref of a tree with the keys of two or more.
    Many(usize),
}

impl Backlinks {
    fn decode(value: i64) -> Self {
        // The shift is unsigned, as in C++.
        let value = value as u64;
        match value {
            0 => Backlinks::None,
            _ if value & 1 != 0 => Backlinks::One((value >> 1) as i64),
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

/// `size_t ArrayBacklink::get_backlink_count(size_t ndx) const`
///
/// # Safety
/// As for [`add`].
pub unsafe extern "C" fn get_backlink_count(this: *const u8, ndx: usize) -> usize {
    let a = array(this);
    // SAFETY: the ref is that of a tree in the array's allocator.
    unsafe {
        match Backlinks::decode(a.get(ndx)) {
            Backlinks::None => 0,
            Backlinks::One(_) => 1,
            Backlinks::Many(r#ref) => base_size_from_header(translate(a.alloc_ptr(), r#ref)),
        }
    }
}

/// `ObjKey ArrayBacklink::get_backlink(size_t ndx, size_t index) const`
///
/// # Safety
/// As for [`add`], and `index` must be less than the backlink count of `ndx`.
pub unsafe fn get_backlink(this: *const u8, ndx: usize, index: usize) -> i64 {
    let a = array(this);
    // SAFETY: as in `add`.
    unsafe {
        match Backlinks::decode(a.get(ndx)) {
            Backlinks::None => unreachable!("no index is less than a count of 0"),
            Backlinks::One(key) => key,
            Backlinks::Many(r#ref) => {
                let mut buf = MaybeUninit::uninit();
                let list = BTree::construct(&mut buf, a.alloc_ptr());
                list.init_from_ref(r#ref);
                list.get(index)
            }
        }
    }
}
