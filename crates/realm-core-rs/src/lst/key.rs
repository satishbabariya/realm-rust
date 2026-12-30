//! `BPlusTree<ObjKey>` as an element type: the leaf is an
//! `ArrayKeyNonNullable` (`ArrayKeyBase<0>`: keys stored as they are, unlike
//! the cluster's `ArrayKey`, which stores `key + 1`). The list reaches
//! the leaves through `bpt.rs`, as the inline members do.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cmp::Ordering;

use crate::bpt::int_leaf;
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
