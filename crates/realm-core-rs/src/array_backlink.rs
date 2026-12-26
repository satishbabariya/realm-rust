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
use crate::cluster::{cluster_get_col_key, cluster_node_get_owning_table, get_real_key};
use crate::index_string::vec::CVec;
use crate::int_tree::BTree;
use crate::obj::backlinks::nullify_link;
use crate::obj::{table_clusters, table_key, tree_try_get_obj, CascadeState};
use crate::table::columns::{get_opposite_column, get_opposite_table};
use crate::table_ref::table_ref_deref;
use crate::types::{CascadeLink, ObjLink};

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

    /// The element for a single backlink.
    fn encode_one(key: i64) -> i64 {
        key << 1 | 1
    }
}

/// The array of a C++ `ArrayBacklink`. It is **attached** when its array is. A
/// change also needs a valid or null parent.
fn array(this: *const u8) -> ArrayPtr {
    ArrayPtr(this.cast_mut().wrapping_add(L::ArrayBacklink_ARRAY_BASE))
}

/// `void ArrayBacklink::add(size_t ndx, ObjKey key)`
///
/// # Safety
/// `this` must be an attached `ArrayBacklink` with more than `ndx` elements.
#[export_name = "_ZN5realm13ArrayBacklink3addEmNS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn add(this: *mut u8, ndx: usize, key: i64) {
    let a = array(this);
    // SAFETY: an element with an even value is the ref of a tree in the array's
    // allocator. The tree stays in `buf` and is gone when this returns.
    unsafe {
        let old = Backlinks::decode(a.get(ndx));
        if let Backlinks::None = old {
            a.set(ndx, Backlinks::encode_one(key)); // Throws
            return;
        }

        let mut buf = MaybeUninit::uninit();
        let list = BTree::construct(&mut buf, a.alloc_ptr());
        match old {
            Backlinks::None => {}
            Backlinks::One(old_key) => {
                // The order matters for the file: the tree, its ref, then the keys.
                list.create(); // Throws
                a.set_as_ref(ndx, list.get_ref()); // Throws
                list.insert(usize::MAX, old_key); // Throws
            }
            Backlinks::Many(r#ref) => {
                list.init_from_ref(r#ref);
                list.set_parent(a.as_array_parent(), ndx);
                list.split_if_needed(); // Throws
            }
        }
        list.insert(usize::MAX, key); // Throws
    }
}

/// `bool ArrayBacklink::remove(size_t ndx, ObjKey key)`: true if the last backlink
/// was removed.
///
/// # Safety
/// As for [`add`].
#[export_name = "_ZN5realm13ArrayBacklink6removeEmNS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn remove(this: *mut u8, ndx: usize, key: i64) -> bool {
    let a = array(this);
    // SAFETY: as in `add`. A tree has at least two elements.
    unsafe {
        let r#ref = match Backlinks::decode(a.get(ndx)) {
            Backlinks::None => return true,
            Backlinks::One(old_key) => {
                if old_key == key {
                    a.set(ndx, 0); // Throws
                }
                return old_key == key;
            }
            Backlinks::Many(r#ref) => r#ref,
        };

        let mut buf = MaybeUninit::uninit();
        let list = BTree::construct(&mut buf, a.alloc_ptr());
        list.init_from_ref(r#ref);
        list.set_parent(a.as_array_parent(), ndx);
        list.split_if_needed(); // Throws

        let last_ndx = list.size().wrapping_sub(1);
        if let Some(backlink_ndx) = list.find_first(key) {
            // The last key takes the place of the removed one.
            if backlink_ndx != last_ndx {
                list.set(backlink_ndx, list.get(last_ndx)); // Throws
            }
            list.erase(last_ndx); // Throws
        }

        // One backlink left: store it in the array.
        if last_ndx == 1 {
            let last_key = list.get(0);
            list.destroy();
            a.set(ndx, Backlinks::encode_one(last_key)); // Throws
        }
        false
    }
}

/// `void ArrayBacklink::erase(size_t ndx)`
///
/// # Safety
/// As for [`add`].
#[export_name = "_ZN5realm13ArrayBacklink5eraseEm"]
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
#[export_name = "_ZNK5realm13ArrayBacklink18get_backlink_countEm"]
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
#[export_name = "_ZNK5realm13ArrayBacklink12get_backlinkEmm"]
pub unsafe extern "C-unwind" fn get_backlink(this: *const u8, ndx: usize, index: usize) -> i64 {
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

/// `void ArrayBacklink::verify() const`: empty without `REALM_DEBUG`.
#[export_name = "_ZNK5realm13ArrayBacklink6verifyEv"]
pub extern "C" fn verify(_this: *const u8) {}

/// `bool ArrayBacklink::verify_backlink(size_t, int64_t)`: `return true` without
/// `REALM_DEBUG`.
#[export_name = "_ZN5realm13ArrayBacklink15verify_backlinkEml"]
pub extern "C" fn verify_backlink(_this: *mut u8, _ndx: usize, _link: i64) -> bool {
    true
}

/// Inline `CascadeState::enqueue_for_nullification(Table& src_table, ColKey,
/// ObjKey origin_key, ObjLink target_link)`.
///
/// # Safety
/// `state` must be a valid `CascadeState`, and `src_table` a live table with the
/// link column `src_col_key`.
unsafe fn enqueue_for_nullification(
    state: *mut CascadeState,
    src_table: *mut u8,
    src_col_key: i64,
    origin_key: i64,
    target: ObjLink,
) {
    // SAFETY: a group that is not null is live, and `m_to_be_nullified` is a
    // `std::vector<CascadeState::Link>`.
    unsafe {
        let group = (*state).group;
        // `std::function::operator bool` of the notification handler.
        if !group.is_null() && !(*group.add(L::Group_m_notify_handler_impl).cast::<*const u8>()).is_null() {
            let links = (&raw mut (*state).to_be_nullified).cast::<CVec<CascadeLink>>();
            (*links).push(CascadeLink {
                origin_table: table_key(src_table),
                _pad: 0,
                origin_col_key: src_col_key,
                origin_key,
                old_target_link: target,
            }); // Throws
            return;
        }
        // `if (Obj obj = src_table.try_get_object(origin_key)) std::move(obj).nullify_link(...)`
        let mut obj = tree_try_get_obj(table_clusters(src_table), origin_key);
        if !obj.table.table.is_null() {
            nullify_link(&mut obj, src_col_key, target); // Throws
        }
    }
}

/// `void ArrayBacklink::nullify_fwd_links(size_t ndx, CascadeState& state)`
///
/// # Safety
/// As for [`add`]. The parent of `this` must be a `Cluster` of a live table, and
/// `state` a valid `CascadeState`.
#[export_name = "_ZN5realm13ArrayBacklink17nullify_fwd_linksEmRNS_12CascadeStateE"]
pub(crate) unsafe extern "C-unwind" fn nullify_fwd_links(this: *mut u8, ndx: usize, state: *mut CascadeState) {
    let a = array(this);
    // SAFETY: as in `add`. The table that a backlink column names is live as long as
    // the target table is.
    unsafe {
        let backlinks = Backlinks::decode(a.get(ndx));
        if let Backlinks::None = backlinks {
            return;
        }

        // The parent is the Cluster (as an ArrayParent*).
        let cluster = a.parent().sub(L::Cluster_ARRAYPARENT_BASE);
        let target_table = cluster_node_get_owning_table(cluster);
        let target_col_key = cluster_get_col_key(cluster, a.ndx_in_parent());
        let target = ObjLink::new(get_real_key(cluster, ndx), table_key(target_table));

        let source_table = get_opposite_table(target_table, target_col_key); // Throws
        let src_col_key = get_opposite_column(target_table, target_col_key);
        let nullify = |origin_key| {
            enqueue_for_nullification(state, table_ref_deref(&source_table), src_col_key, origin_key, target); // Throws
        };

        match backlinks {
            Backlinks::None => {}
            Backlinks::One(key) => nullify(key),
            Backlinks::Many(r#ref) => {
                let mut buf = MaybeUninit::uninit();
                let list = BTree::construct(&mut buf, a.alloc_ptr());
                list.init_from_ref(r#ref);
                for i in 0..list.size() {
                    nullify(list.get(i));
                }
            }
        }
    }
}
