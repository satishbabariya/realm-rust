//! The values of a column in a cluster, for the conditions.

use core::marker::PhantomData;
use core::ops::Range;

use crate::array::Array;
use crate::abi::decimal::Decimal128;
use crate::cluster::Cluster;
use crate::leaf::{self, Leaf};
use crate::object_id::ObjectId;
use crate::types::{Mixed, NodeRef, Timestamp};
use crate::uuid::Uuid;

/// How the values in the leaves of a column are read.
pub(super) trait Column {
    /// The accessor for this kind of leaf.
    type Leaf;
    type Value<'a>;

    /// Panics if the leaf is of another kind.
    fn of(leaf: &Leaf) -> &Self::Leaf;
    fn read(leaf: &Self::Leaf, ndx: usize) -> Self::Value<'_>;
    /// Calls `visit` with each of these rows and its value until it returns false. Returns whether it never did.
    #[inline]
    fn try_each<'a>(leaf: &'a Self::Leaf, mut rows: Range<usize>, mut visit: impl FnMut(usize, Self::Value<'a>) -> bool) -> bool {
        rows.all(|row| visit(row, Self::read(leaf, row)))
    }
}

macro_rules! columns {
    ($($(#[$doc:meta])* $name:ident: $of:ident, $Leaf:ty => $value:ty, |$leaf:ident, $ndx:ident| $read:expr;)*) => {$(
        $(#[$doc])*
        pub(super) struct $name;
        impl Column for $name {
            type Leaf = $Leaf;
            type Value<'a> = $value;
            fn of(leaf: &Leaf) -> &$Leaf {
                leaf.$of()
            }
            #[inline]
            fn read($leaf: &$Leaf, $ndx: usize) -> Self::Value<'_> {
                $read
            }
        }
    )*};
}
columns! {
    NullableInts: nullable_ints, leaf::NullableInts => Option<i64>, |leaf, ndx| leaf.get(ndx);
    Bools: array, Array => Option<bool>, |leaf, ndx| leaf::bool_of(leaf.get(ndx));
    /// Null is a NaN.
    Floats: floats, leaf::Reals<f32> => f32, |leaf, ndx| leaf.number(ndx);
    /// Null is a NaN.
    Doubles: doubles, leaf::Reals<f64> => f64, |leaf, ndx| leaf.number(ndx);
    Timestamps: timestamps, leaf::Timestamps => Option<Timestamp>, |leaf, ndx| leaf.get(ndx);
    Decimals: decimals, leaf::Decimals => Decimal128, |leaf, ndx| leaf.get(ndx);
    ObjectIds: object_ids, leaf::Fixed<12> => Option<ObjectId>, |leaf, ndx| leaf.get(ndx).map(ObjectId);
    Uuids: uuids, leaf::Fixed<16> => Option<Uuid>, |leaf, ndx| leaf.get(ndx).map(Uuid);
    Binaries: binaries, leaf::Binaries => Option<&'a [u8]>, |leaf, ndx| leaf.get(ndx);
    AnyValues: mixed, leaf::MixedValues => Mixed<'a>, |leaf, ndx| leaf.get(ndx);
    /// The refs of the collections of a column, which are 0 for the empty ones.
    Refs: array, Array => Option<NodeRef>, |leaf, ndx| leaf.node_at(ndx);
}

/// Integers that are not null.
pub(super) struct Ints;
impl Column for Ints {
    type Leaf = Array;
    type Value<'a> = Option<i64>;
    fn of(leaf: &Leaf) -> &Array {
        leaf.array()
    }
    #[inline]
    fn read(leaf: &Array, ndx: usize) -> Option<i64> {
        Some(leaf.get(ndx))
    }
    #[inline]
    fn try_each<'a>(leaf: &'a Array, rows: Range<usize>, mut visit: impl FnMut(usize, Self::Value<'a>) -> bool) -> bool {
        assert!(rows.end <= leaf.len());
        leaf.elements().try_each(rows, |row, value| visit(row, Some(value)))
    }
}

pub(super) struct Strings;
impl Column for Strings {
    type Leaf = leaf::Texts;
    type Value<'a> = Option<&'a [u8]>;
    fn of(leaf: &Leaf) -> &leaf::Texts {
        leaf.texts()
    }
    #[inline]
    fn read(leaf: &leaf::Texts, ndx: usize) -> Option<&[u8]> {
        leaf.get(ndx)
    }
    #[inline]
    fn try_each<'a>(leaf: &'a leaf::Texts, rows: Range<usize>, visit: impl FnMut(usize, Self::Value<'a>) -> bool) -> bool {
        leaf.try_each(rows, visit)
    }
}

/// The key of the target of a link, or the null key.
pub(super) struct Links;
impl Column for Links {
    type Leaf = Array;
    type Value<'a> = i64;
    fn of(leaf: &Leaf) -> &Array {
        match leaf {
            // `@links.Table.property == link` compares the link with the encoded backlinks, in C++ too.
            Leaf::Backlink(backlinks) => backlinks.encoded(),
            _ => leaf.array(),
        }
    }
    #[inline]
    fn read(leaf: &Array, ndx: usize) -> i64 {
        leaf.get(ndx).wrapping_sub(1)
    }
}

/// The leaf of a column in the cluster that a query looks at.
///
/// The leaf does not change while it is read: a query reads it between [`Reader::attach`] and the end of its run, or of its
/// check of an object.
pub(super) struct Reader<C> {
    leaf: Option<Box<Leaf>>,
    column: PhantomData<C>,
}

impl<C> Default for Reader<C> {
    fn default() -> Self {
        Reader { leaf: None, column: PhantomData }
    }
}

impl<C: Column> Reader<C> {
    /// Goes to the column in another cluster.
    ///
    /// The cluster must not change as long as this reads the leaf.
    pub(super) fn attach(&mut self, cluster: &Cluster, column: i64) {
        let leaf = self.leaf.insert(Box::new(cluster.table().new_leaf(column)));
        cluster.attach_leaf(column, leaf) // Throws
    }

    fn leaf(&self) -> &C::Leaf {
        C::of(self.leaf.as_ref().expect("the query is at a cluster"))
    }

    /// Calls `visit` with each of these rows and its value until it returns false. Returns whether it never did.
    #[inline]
    pub(super) fn try_each<'a>(&'a self, rows: Range<usize>, visit: impl FnMut(usize, C::Value<'a>) -> bool) -> bool {
        rows.is_empty() || C::try_each(self.leaf(), rows, visit)
    }

    /// The first of these rows with a value for which `is_match` is true.
    #[inline]
    pub(super) fn find(&self, rows: Range<usize>, mut is_match: impl FnMut(C::Value<'_>) -> bool) -> Option<usize> {
        let mut found = None;
        self.try_each(rows, |row, value| {
            found = is_match(value).then_some(row);
            found.is_none()
        });
        found
    }
}

impl Reader<Ints> {
    /// The first of these rows with this value.
    pub(super) fn find_int(&self, rows: Range<usize>, value: i64) -> Option<usize> {
        if rows.is_empty() { None } else { self.leaf().find(value, rows) }
    }
}

impl Reader<NullableInts> {
    /// The first of these rows with this value, or null.
    pub(super) fn find_int(&self, rows: Range<usize>, value: Option<i64>) -> Option<usize> {
        if rows.is_empty() { None } else { self.leaf().find(value, rows) }
    }
}

impl Reader<Strings> {
    /// The first of these rows with this text, or null.
    pub(super) fn find_equal(&self, rows: Range<usize>, text: Option<&[u8]>) -> Option<usize> {
        if rows.is_empty() { None } else { self.leaf().find(text, rows) }
    }
}

impl Reader<Links> {
    /// The first of these rows with a link to this key, or without one for the null key.
    pub(super) fn find_key(&self, rows: Range<usize>, key: i64) -> Option<usize> {
        // The leaf has the keys plus one.
        if rows.is_empty() { None } else { self.leaf().find(key.wrapping_add(1), rows) }
    }
}

impl Reader<AnyValues> {
    /// The first of these rows with a value that is equal to this one.
    pub(super) fn find_equal(&self, rows: Range<usize>, value: Mixed) -> Option<usize> {
        if rows.is_empty() { None } else { self.leaf().find(&value, rows) }
    }
}

/// A column that can be searched for the values in a range.
pub(super) trait Ranged: Column {
    type Bound: Copy + 'static;

    /// The first of these rows with a value from `from` to `to`.
    fn find_between(leaf: &Self::Leaf, rows: Range<usize>, from: Self::Bound, to: Self::Bound) -> Option<usize>;
}

impl Ranged for Ints {
    type Bound = i64;
    fn find_between(leaf: &Array, rows: Range<usize>, from: i64, to: i64) -> Option<usize> {
        let (least, greatest) = leaf.bounds();
        if greatest < from || least > to {
            return None;
        }
        let mut found = None;
        leaf.elements().try_each(rows, |row, value| {
            found = (from..=to).contains(&value).then_some(row);
            found.is_none()
        });
        found
    }
}

impl Ranged for NullableInts {
    type Bound = i64;
    fn find_between(leaf: &leaf::NullableInts, rows: Range<usize>, from: i64, to: i64) -> Option<usize> {
        leaf.find_between(from, to, rows)
    }
}

impl Ranged for Timestamps {
    type Bound = Timestamp;
    fn find_between(leaf: &leaf::Timestamps, rows: Range<usize>, from: Timestamp, to: Timestamp) -> Option<usize> {
        leaf.find_between(from, to, rows)
    }
}

impl<C: Ranged> Reader<C> {
    pub(super) fn find_between(&self, rows: Range<usize>, from: C::Bound, to: C::Bound) -> Option<usize> {
        if rows.is_empty() { None } else { C::find_between(self.leaf(), rows, from, to) }
    }
}
