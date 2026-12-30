//! The keys of objects as elements of a list or set of links. They are stored as they are, unlike in the leaf of a cluster, which has
//! `key + 1`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cmp::Ordering;

use crate::collection_parent::elem::Elem;
use crate::collection_parent::M;
use crate::types::data_type;

pub(crate) struct KeyE;

/// `ObjKey()`
const NULL_KEY: i64 = -1;

impl Elem for KeyE {
    type V<'a> = i64;
    /// `value_is_null(ObjKey)`: `!key`
    fn is_null(v: &i64) -> bool {
        *v == NULL_KEY
    }
    fn compare(a: &i64, b: &i64) -> Option<Ordering> {
        Some(a.cmp(b))
    }
    fn default_value<'a>(_: bool) -> Self::V<'a> {
        NULL_KEY
    }
    /// `Mixed(ObjKey)` is null for a null key, else a `type_Link`.
    fn to_mixed<'a>(v: i64) -> M<'a> {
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
