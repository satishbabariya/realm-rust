//! `BPlusTree<ObjKey>` as an element type: the leaf is an
//! `ArrayKeyNonNullable` (`ArrayKeyBase<0>`: keys stored as they are, unlike
//! the cluster's `ArrayKey`, which stores `key + 1`). The list reaches
//! the leaves through `bpt.rs`, as the inline members do.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cmp::Ordering;

use crate::bpt::{int_leaf, LeafNode, Tree};
use crate::cluster::leaf::{Kind, Leaf};
use crate::collection_parent::elem::Elem;
use crate::collection_parent::M;
use crate::types::data_type;

pub(crate) struct KeyE;

/// `ObjKey()`
const NULL_KEY: i64 = -1;

impl Elem for KeyE {
    type V = i64;
    /// `value_is_null(ObjKey)`: `!key`
    fn is_null(v: &i64) -> bool {
        *v == NULL_KEY
    }
    unsafe fn compare(a: &i64, b: &i64) -> Option<Ordering> {
        Some(a.cmp(b))
    }
    fn default_value(_: bool) -> i64 {
        NULL_KEY
    }
    /// `Mixed(ObjKey)` is null for a null key, else a `type_Link`.
    fn to_mixed(v: i64) -> M {
        if v != NULL_KEY {
            M::new(data_type::LINK, [v as u64, 0])
        } else {
            M::NULL
        }
    }
    fn from_mixed(m: &M) -> i64 {
        m.int_val()
    }
}

int_leaf!(
    KeyE,
    Key,
    |v| v,
    |v| v,
    "_ZTVN5realm9BPlusTreeINS_6ObjKeyEEE",
    "_ZTVN5realm9BPlusTreeINS_6ObjKeyEE8LeafNodeE"
);

/// The `FunctionRef` trampoline of `BPlusTree<ObjKey>::insert`'s lambda.
#[export_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_6ObjKeyEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m"]
extern "C-unwind" fn insert_trampoline(value: &i64, node: LeafNode<'_, KeyE>, ndx: usize) -> usize {
    // SAFETY: a key has no data.
    unsafe { node.insert(ndx, *value) }
}

/// `ObjKey BPlusTree<ObjKey>::get(size_t) const`
#[export_name = "_ZNK5realm9BPlusTreeINS_6ObjKeyEE3getEm"]
extern "C-unwind" fn get(this: Tree<'_, KeyE>, ndx: usize) -> i64 {
    this.get(ndx)
}
