//! The values of a column in a cluster, for the conditions.

use core::marker::PhantomData;
use core::ops::Range;

use crate::abi::array::Array;
use crate::abi::decimal::Decimal128;
use crate::cluster::Cluster;
use crate::leaf::{self, Leaf};
use crate::query::cond::Fixed;
use crate::types::{Mixed, Timestamp};

/// How the values in the leaves of a column are read.
pub(super) trait Column {
    /// The accessor for this kind of leaf.
    type Leaf;
    type Value<'a>;

    /// Panics if the leaf is of another kind.
    fn of(leaf: &Leaf) -> &Self::Leaf;
    fn read(leaf: &Self::Leaf, ndx: usize) -> Self::Value<'_>;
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
    Ints: array, Array => Option<i64>, |leaf, ndx| Some(leaf.get(ndx));
    NullableInts: nullable_ints, leaf::NullableInts => Option<i64>, |leaf, ndx| leaf.get(ndx);
    Bools: array, Array => Option<bool>, |leaf, ndx| leaf::bool_of(leaf.get(ndx));
    /// Null is a NaN.
    Floats: floats, leaf::Reals<f32> => f32, |leaf, ndx| leaf.number(ndx);
    /// Null is a NaN.
    Doubles: doubles, leaf::Reals<f64> => f64, |leaf, ndx| leaf.number(ndx);
    /// Seconds and nanoseconds.
    Timestamps: timestamps, leaf::Timestamps => Option<(i64, i32)>, |leaf, ndx| {
        leaf.get(ndx).map(|value| (value.seconds, value.nanoseconds))
    };
    Decimals: decimals, leaf::Decimals => Decimal128, |leaf, ndx| leaf.get(ndx);
    ObjectIds: object_ids, leaf::Fixed<12> => Option<Fixed<12>>, |leaf, ndx| leaf.get(ndx).map(Fixed);
    Uuids: uuids, leaf::Fixed<16> => Option<Fixed<16>>, |leaf, ndx| leaf.get(ndx).map(Fixed);
    Strings: texts, leaf::Texts => Option<&'a [u8]>, |leaf, ndx| leaf.get(ndx);
    Binaries: binaries, leaf::Binaries => Option<&'a [u8]>, |leaf, ndx| leaf.get(ndx);
    AnyValues: mixed, leaf::MixedValues => Mixed, |leaf, ndx| leaf.get(ndx);
    /// The refs of the collections of a column, which are 0 for the empty ones.
    Refs: array, Array => usize, |leaf, ndx| leaf.get_ref(ndx);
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
    /// # Safety
    /// The cluster must not change as long as this reads the leaf.
    pub(super) unsafe fn attach(&mut self, cluster: &Cluster, column: i64) {
        let leaf = self.leaf.insert(Box::new(cluster.table().new_leaf(column)));
        cluster.attach_leaf(column, leaf) // Throws
    }

    fn leaf(&self) -> &C::Leaf {
        C::of(self.leaf.as_ref().expect("the query is at a cluster"))
    }

    /// The values of these rows.
    #[inline]
    pub(super) fn values(&self, rows: Range<usize>) -> impl Iterator<Item = (usize, C::Value<'_>)> {
        let leaf = (!rows.is_empty()).then(|| self.leaf());
        leaf.into_iter().flat_map(move |leaf| rows.clone().map(move |row| (row, C::read(leaf, row))))
    }

    /// The first of these rows with a value for which `is_match` is true.
    #[inline]
    pub(super) fn find(&self, mut rows: Range<usize>, mut is_match: impl FnMut(C::Value<'_>) -> bool) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        let leaf = self.leaf();
        rows.find(|&row| is_match(C::read(leaf, row)))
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
    ///
    /// # Safety
    /// The data of a string or binary `value` must be readable.
    pub(super) unsafe fn find_equal(&self, rows: Range<usize>, value: Mixed) -> Option<usize> {
        // SAFETY: same contract.
        if rows.is_empty() { None } else { unsafe { self.leaf().find(&value, rows) } }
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
    fn find_between(leaf: &Array, mut rows: Range<usize>, from: i64, to: i64) -> Option<usize> {
        let (least, greatest) = leaf.bounds();
        if greatest < from || least > to {
            return None;
        }
        rows.find(|&row| (from..=to).contains(&leaf.get(row)))
    }
}

impl Ranged for NullableInts {
    type Bound = i64;
    fn find_between(leaf: &leaf::NullableInts, rows: Range<usize>, from: i64, to: i64) -> Option<usize> {
        leaf.find_between(from, to, rows)
    }
}

impl Ranged for Timestamps {
    type Bound = (i64, i32);
    fn find_between(leaf: &leaf::Timestamps, rows: Range<usize>, from: (i64, i32), to: (i64, i32)) -> Option<usize> {
        let bound = |(seconds, nanoseconds)| Timestamp { seconds, nanoseconds, is_null: false };
        leaf.find_between(bound(from), bound(to), rows)
    }
}

impl<C: Ranged> Reader<C> {
    pub(super) fn find_between(&self, rows: Range<usize>, from: C::Bound, to: C::Bound) -> Option<usize> {
        if rows.is_empty() { None } else { C::find_between(self.leaf(), rows, from, to) }
    }
}
