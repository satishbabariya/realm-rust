//! How a [`BTree`](super::BTree) stores each type of elements.

use super::{BTree, Element};
use crate::abi::decimal::Decimal128;
use crate::collection_parent::elem::*;
use crate::leaf::{bool_of, Kind, Leaf, BOOL_NULL};
use crate::lst::key::KeyE;
use crate::types::{Mixed, Timestamp};

/// `$kind` is the kind of leaf. `$get` and `$get_mut` give its accessor, and `$decode` and `$encode` convert between the values here and
/// the values there.
macro_rules! elements {
    ($($E:ident: $kind:ident, $get:ident, $get_mut:ident, |$stored:pat_param| $decode:expr, |$value:pat_param| $encode:expr;)*) => {$(
        impl Element for $E {
            const KIND: Kind = Kind::$kind;
            fn get(leaf: &Leaf, ndx: usize) -> Self::V<'_> {
                let $stored = leaf.$get().get(ndx);
                $decode
            }
            fn set(leaf: &mut Leaf, ndx: usize, $value: Self::V<'_>) {
                leaf.$get_mut().set(ndx, $encode) // Throws
            }
            fn insert(leaf: &mut Leaf, ndx: usize, $value: Self::V<'_>) {
                leaf.$get_mut().insert(ndx, $encode) // Throws
            }
            fn find(leaf: &Leaf, $value: Self::V<'_>) -> Option<usize> {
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
            fn get(leaf: &Leaf, ndx: usize) -> Self::V<'_> {
                leaf.$get().number(ndx)
            }
            fn set(leaf: &mut Leaf, ndx: usize, value: Self::V<'_>) {
                leaf.$get_mut().set(ndx, Some(value)) // Throws
            }
            fn insert(leaf: &mut Leaf, ndx: usize, value: Self::V<'_>) {
                leaf.$get_mut().insert(ndx, Some(value)) // Throws
            }
            fn find(leaf: &Leaf, value: Self::V<'_>) -> Option<usize> {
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
            fn set(leaf: &mut Leaf, ndx: usize, value: $Id) {
                leaf.$get_mut().set(ndx, Some(value.0)) // Throws
            }
            fn insert(leaf: &mut Leaf, ndx: usize, value: $Id) {
                leaf.$get_mut().insert(ndx, Some(value.0)) // Throws
            }
            fn find(leaf: &Leaf, value: $Id) -> Option<usize> {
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
    fn set(leaf: &mut Leaf, ndx: usize, value: Decimal128) {
        leaf.decimals_mut().set(ndx, value) // Throws
    }
    fn insert(leaf: &mut Leaf, ndx: usize, value: Decimal128) {
        leaf.decimals_mut().insert(ndx, value) // Throws
    }
    fn find(leaf: &Leaf, value: Decimal128) -> Option<usize> {
        // The default value is found at 0 even if the leaf is empty.
        leaf.decimals().find(value, 0..leaf.len()).filter(|&ndx| ndx < leaf.len())
    }
}

impl Element for LinkE {
    const KIND: Kind = Kind::TypedLink;
    fn get(leaf: &Leaf, ndx: usize) -> Link {
        leaf.links().get(ndx)
    }
    fn set(leaf: &mut Leaf, ndx: usize, value: Link) {
        leaf.links_mut().set(ndx, value) // Throws
    }
    fn insert(leaf: &mut Leaf, ndx: usize, value: Link) {
        leaf.links_mut().insert(ndx, value) // Throws
    }
    fn find(leaf: &Leaf, value: Link) -> Option<usize> {
        leaf.links().find(value)
    }
}

/// Strings and binaries.
macro_rules! bytes {
    ($($E:ident: $kind:ident, $get:ident, $get_mut:ident;)*) => {$(
        impl Element for $E {
            const KIND: Kind = Kind::$kind;
            fn get(leaf: &Leaf, ndx: usize) -> Option<&[u8]> {
                leaf.$get().get(ndx)
            }
            fn set(leaf: &mut Leaf, ndx: usize, value: Option<&[u8]>) {
                leaf.$get_mut().set(ndx, value) // Throws
            }
            fn insert(leaf: &mut Leaf, ndx: usize, value: Option<&[u8]>) {
                leaf.$get_mut().insert(ndx, value) // Throws
            }
            fn find(leaf: &Leaf, value: Option<&[u8]>) -> Option<usize> {
                leaf.$get().find(value, 0..leaf.len())
            }
            fn swap(tree: &BTree<Self>, first: usize, second: usize) {
                // The first change can move the bytes of the other element.
                let [a, b] = [first, second].map(|ndx| tree.get(ndx).map(<[u8]>::to_vec)); // Throws
                tree.set(first, b.as_deref()); // Throws
                tree.set(second, a.as_deref()); // Throws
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
    fn get(leaf: &Leaf, ndx: usize) -> Mixed<'_> {
        leaf.mixed().get(ndx)
    }
    fn set(leaf: &mut Leaf, ndx: usize, value: Mixed) {
        leaf.mixed_mut().set(ndx, &value) // Throws
    }
    fn insert(leaf: &mut Leaf, ndx: usize, value: Mixed) {
        leaf.mixed_mut().insert(ndx, &value) // Throws
    }
    fn find(leaf: &Leaf, value: Mixed) -> Option<usize> {
        leaf.mixed().find(&value, 0..leaf.len())
    }
    fn swap(tree: &BTree<Self>, first: usize, second: usize) {
        let (a, b) = (tree.get(first), tree.get(second));
        // The first change can move the bytes of the other element.
        let [a_copy, b_copy] = [a, b].map(|value| value.bytes().unwrap_or_default().to_vec()); // Throws
        tree.set(first, b.with_data_in(&b_copy)); // Throws
        tree.set(second, a.with_data_in(&a_copy)); // Throws
    }
}
