//! How a [`BTree`](super::BTree) stores each type of elements.

use super::{BTree, Element};
use crate::abi::decimal::Decimal128;
use crate::collection_parent::elem::*;
use crate::leaf::{bool_of, Kind, Leaf, BOOL_NULL};
use crate::lst::key::KeyE;
use crate::types::{data_type, Mixed, Timestamp};

/// `$kind` is the kind of leaf. `$get` and `$get_mut` give its accessor, and `$decode` and `$encode` convert between the values here and
/// the values there.
macro_rules! elements {
    ($($E:ident: $kind:ident, $get:ident, $get_mut:ident, |$stored:pat_param| $decode:expr, |$value:pat_param| $encode:expr;)*) => {$(
        impl Element for $E {
            const KIND: Kind = Kind::$kind;
            fn get(leaf: &Leaf, ndx: usize) -> Self::V {
                let $stored = leaf.$get().get(ndx);
                $decode
            }
            unsafe fn set(leaf: &mut Leaf, ndx: usize, $value: Self::V) {
                leaf.$get_mut().set(ndx, $encode) // Throws
            }
            unsafe fn insert(leaf: &mut Leaf, ndx: usize, $value: Self::V) {
                leaf.$get_mut().insert(ndx, $encode) // Throws
            }
            unsafe fn find(leaf: &Leaf, $value: Self::V) -> Option<usize> {
                leaf.$get().find($encode, 0..leaf.len())
            }
        }
    )*};
}
elements! {
    I64: Int, array, array_mut, |v| v, |v| v;
    Bool: Int, array, array_mut, |v| v != 0, |v| i64::from(v);
    OptBoolE: BoolNull, array, array_mut, |v| Self::pack(bool_of(v)), |v| Self::unpack(v).map_or(BOOL_NULL, i64::from);
    // A list of links has the keys as they are. A cluster has the keys plus one.
    KeyE: Key, array, array_mut, |v| v, |v| v;
    OptI64E: IntNull, nullable_ints, nullable_ints_mut, |v| Self::pack(v), |v| Self::unpack(v);
    OptF32E: Float, floats, floats_mut, |v| Self::pack(v), |v| Self::unpack(v);
    OptF64E: Double, doubles, doubles_mut, |v| Self::pack(v), |v| Self::unpack(v);
    OptOidE: ObjectIdNull, object_ids, object_ids_mut, |v| Self::pack(v.map(Oid)), |v| Self::unpack(v).map(|v| v.0);
    OptUuidE: UuidNull, uuids, uuids_mut, |v| Self::pack(v.map(Uuid)), |v| Self::unpack(v).map(|v| v.0);
    TsE: Timestamp, timestamps, timestamps_mut,
        |v| v.unwrap_or(Timestamp { seconds: 0, nanoseconds: 0, is_null: true }), |v| (!v.is_null).then_some(v);
}

/// Floats and doubles that can not be null. The NaN that stands for null is a value like any other.
macro_rules! reals {
    ($($E:ident: $kind:ident, $get:ident, $get_mut:ident;)*) => {$(
        impl Element for $E {
            const KIND: Kind = Kind::$kind;
            fn get(leaf: &Leaf, ndx: usize) -> Self::V {
                leaf.$get().number(ndx)
            }
            unsafe fn set(leaf: &mut Leaf, ndx: usize, value: Self::V) {
                leaf.$get_mut().set(ndx, Some(value)) // Throws
            }
            unsafe fn insert(leaf: &mut Leaf, ndx: usize, value: Self::V) {
                leaf.$get_mut().insert(ndx, Some(value)) // Throws
            }
            unsafe fn find(leaf: &Leaf, value: Self::V) -> Option<usize> {
                leaf.$get().find(Some(value), 0..leaf.len())
            }
        }
    )*};
}
reals! {
    F32: Float, floats, floats_mut;
    F64: Double, doubles, doubles_mut;
}

/// Ids that can not be null.
macro_rules! ids {
    ($($E:ident($Id:ident): $kind:ident, $get:ident, $get_mut:ident;)*) => {$(
        impl Element for $E {
            const KIND: Kind = Kind::$kind;
            fn get(leaf: &Leaf, ndx: usize) -> $Id {
                $Id(leaf.$get().bytes(ndx))
            }
            unsafe fn set(leaf: &mut Leaf, ndx: usize, value: $Id) {
                leaf.$get_mut().set(ndx, Some(value.0)) // Throws
            }
            unsafe fn insert(leaf: &mut Leaf, ndx: usize, value: $Id) {
                leaf.$get_mut().insert(ndx, Some(value.0)) // Throws
            }
            unsafe fn find(leaf: &Leaf, value: $Id) -> Option<usize> {
                leaf.$get().find(Some(value.0), 0..leaf.len())
            }
        }
    )*};
}
ids! {
    OidE(Oid): ObjectIdNull, object_ids, object_ids_mut;
    UuidE(Uuid): UuidNull, uuids, uuids_mut;
}

impl Element for Dec {
    const KIND: Kind = Kind::Decimal;
    fn get(leaf: &Leaf, ndx: usize) -> Decimal128 {
        leaf.decimals().get(ndx)
    }
    unsafe fn set(leaf: &mut Leaf, ndx: usize, value: Decimal128) {
        leaf.decimals_mut().set(ndx, value) // Throws
    }
    unsafe fn insert(leaf: &mut Leaf, ndx: usize, value: Decimal128) {
        leaf.decimals_mut().insert(ndx, value) // Throws
    }
    unsafe fn find(leaf: &Leaf, value: Decimal128) -> Option<usize> {
        // The default value is found at 0 even if the leaf is empty.
        leaf.decimals().find(value, 0..leaf.len()).filter(|&ndx| ndx < leaf.len())
    }
}

impl Element for LinkE {
    const KIND: Kind = Kind::TypedLink;
    fn get(leaf: &Leaf, ndx: usize) -> Link {
        leaf.links().get(ndx)
    }
    unsafe fn set(leaf: &mut Leaf, ndx: usize, value: Link) {
        leaf.links_mut().set(ndx, value) // Throws
    }
    unsafe fn insert(leaf: &mut Leaf, ndx: usize, value: Link) {
        leaf.links_mut().insert(ndx, value) // Throws
    }
    unsafe fn find(leaf: &Leaf, value: Link) -> Option<usize> {
        leaf.links().find(value)
    }
}

/// The values that an exchange of two elements needs a copy of, because the first change can move the bytes of the other element.
fn copy_bytes(value: Str) -> Option<Vec<u8>> {
    // SAFETY: the value is from a tree that did not change since.
    unsafe { value.as_bytes() }.map(<[u8]>::to_vec)
}

/// Strings and binaries.
macro_rules! bytes {
    ($($E:ident: $kind:ident, $get:ident, $get_mut:ident;)*) => {$(
        impl Element for $E {
            const KIND: Kind = Kind::$kind;
            fn get(leaf: &Leaf, ndx: usize) -> Str {
                leaf.$get().get(ndx).into()
            }
            unsafe fn set(leaf: &mut Leaf, ndx: usize, value: Str) {
                // SAFETY: same contract.
                leaf.$get_mut().set(ndx, unsafe { value.as_bytes() }) // Throws
            }
            unsafe fn insert(leaf: &mut Leaf, ndx: usize, value: Str) {
                // SAFETY: same contract.
                leaf.$get_mut().insert(ndx, unsafe { value.as_bytes() }) // Throws
            }
            unsafe fn find(leaf: &Leaf, value: Str) -> Option<usize> {
                // SAFETY: same contract.
                leaf.$get().find(unsafe { value.as_bytes() }, 0..leaf.len())
            }
            fn swap(tree: &BTree<Self>, first: usize, second: usize) {
                let (a, b) = (copy_bytes(tree.get(first)), copy_bytes(tree.get(second))); // Throws
                // SAFETY: the data is in the copies.
                unsafe {
                    tree.set(first, b.as_deref().into()); // Throws
                    tree.set(second, a.as_deref().into()); // Throws
                }
            }
        }
    )*};
}
bytes! {
    StrE: String, texts, texts_mut;
    BinE: Binary, binaries, binaries_mut;
}

impl Element for MixE {
    const KIND: Kind = Kind::Mixed;
    fn get(leaf: &Leaf, ndx: usize) -> Mixed {
        leaf.mixed().get(ndx)
    }
    unsafe fn set(leaf: &mut Leaf, ndx: usize, value: Mixed) {
        // SAFETY: same contract.
        unsafe { leaf.mixed_mut().set(ndx, &value) } // Throws
    }
    unsafe fn insert(leaf: &mut Leaf, ndx: usize, value: Mixed) {
        // SAFETY: same contract.
        unsafe { leaf.mixed_mut().insert(ndx, &value) } // Throws
    }
    unsafe fn find(leaf: &Leaf, value: Mixed) -> Option<usize> {
        // SAFETY: same contract.
        unsafe { leaf.mixed().find(&value, 0..leaf.len()) }
    }
    fn swap(tree: &BTree<Self>, first: usize, second: usize) {
        let (a, b) = (tree.get(first), tree.get(second));
        let has_bytes = |value: &Mixed| value.is_type(data_type::STRING) || value.is_type(data_type::BINARY);
        // `None` if the value has no data elsewhere.
        let copy = |value: &Mixed| if has_bytes(value) { copy_bytes(value.get_string()) } else { None }; // Throws
        let with_copy = |value: Mixed, copy: &Option<Vec<u8>>| match copy {
            Some(copy) => Mixed::new(value.data_type(), [copy.as_ptr() as u64, copy.len() as u64]),
            None => value,
        };
        let (a_copy, b_copy) = (copy(&a), copy(&b)); // Throws
        // SAFETY: the data is in the copies.
        unsafe {
            tree.set(first, with_copy(b, &b_copy)); // Throws
            tree.set(second, with_copy(a, &a_copy)); // Throws
        }
    }
}
