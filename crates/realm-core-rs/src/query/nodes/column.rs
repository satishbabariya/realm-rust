//! The values of a column in a cluster, for the conditions.

use core::marker::PhantomData;
use core::ops::Range;

use crate::abi::decimal::Decimal128;
use crate::cluster::leaf::{Kind, Leaf, LeafBuf};
use crate::cluster::Cluster;
use crate::query::cond::Fixed;
use crate::query::leaf::{LBinary, LBoolNull, LDecimal, LDouble, LFloat, LInt, LIntNull, LObjectId, LTimestamp, LUuid, LeafT};
use crate::types::{Mixed, StringData, Timestamp};
use crate::{array_integer, array_timestamp};

/// The kind of leaf that a cluster has for a column.
pub(super) trait Column {
    const KIND: Kind;
    type Value<'a>;

    /// # Safety
    /// `leaf` must be an attached leaf of this kind with more than `ndx` values, which does not change during `'a`.
    unsafe fn read<'a>(leaf: *mut u8, ndx: usize) -> Self::Value<'a>;
}

macro_rules! columns {
    ($($(#[$doc:meta])* $name:ident: $leaf:ty => $value:ty, $of:expr;)*) => {$(
        $(#[$doc])*
        pub(super) struct $name;
        impl Column for $name {
            const KIND: Kind = <$leaf as LeafT>::KIND;
            type Value<'a> = $value;
            #[inline]
            unsafe fn read<'a>(leaf: *mut u8, ndx: usize) -> Self::Value<'a> {
                let of: fn(<$leaf as LeafT>::V) -> $value = $of;
                // SAFETY: same contract.
                of(unsafe { <$leaf as LeafT>::get(leaf, ndx) })
            }
        }
    )*};
}
columns! {
    Ints: LInt => Option<i64>, Some;
    NullableInts: LIntNull => Option<i64>, |value| value;
    Bools: LBoolNull => Option<bool>, |value| value;
    /// Null is a NaN.
    Floats: LFloat => f32, |value| value;
    /// Null is a NaN.
    Doubles: LDouble => f64, |value| value;
    /// Seconds and nanoseconds.
    Timestamps: LTimestamp => Option<(i64, i32)>, |value| (!value.is_null).then_some((value.seconds, value.nanoseconds));
    Decimals: LDecimal => Decimal128, |value| value;
    ObjectIds: LObjectId => Option<Fixed<12>>, |value| value;
    Uuids: LUuid => Option<Fixed<16>>, |value| value;
}

pub(super) struct Strings;
impl Column for Strings {
    const KIND: Kind = Kind::String;
    type Value<'a> = Option<&'a [u8]>;
    unsafe fn read<'a>(leaf: *mut u8, ndx: usize) -> Self::Value<'a> {
        // SAFETY: same contract. The text is in the leaf.
        unsafe { crate::array_string::get(leaf, ndx).as_bytes() }
    }
}

pub(super) struct Binaries;
impl Column for Binaries {
    const KIND: Kind = <LBinary as LeafT>::KIND;
    type Value<'a> = Option<&'a [u8]>;
    unsafe fn read<'a>(leaf: *mut u8, ndx: usize) -> Self::Value<'a> {
        // SAFETY: same contract. The data is in the leaf.
        unsafe {
            let StringData { data, size } = LBinary::get(leaf, ndx);
            StringData { data, size }.as_bytes()
        }
    }
}

pub(super) struct AnyValues;
impl Column for AnyValues {
    const KIND: Kind = Kind::Mixed;
    type Value<'a> = Mixed;
    unsafe fn read<'a>(leaf: *mut u8, ndx: usize) -> Self::Value<'a> {
        let mut value = Mixed::NULL;
        // SAFETY: same contract.
        unsafe { crate::array_mixed::get(&mut value, leaf, ndx) };
        value
    }
}

/// The key of the target of a link, or the null key.
pub(super) struct Links;
impl Column for Links {
    const KIND: Kind = Kind::Key;
    type Value<'a> = i64;
    unsafe fn read<'a>(leaf: *mut u8, ndx: usize) -> Self::Value<'a> {
        // SAFETY: same contract. Such a leaf has the keys plus one.
        unsafe { Leaf::from_ptr(leaf, Kind::Key).base().get(ndx) }.wrapping_sub(1)
    }
}

/// The refs of the collections of a column, which are 0 for the empty ones.
pub(super) struct Refs;
impl Column for Refs {
    const KIND: Kind = Kind::Key;
    type Value<'a> = usize;
    unsafe fn read<'a>(leaf: *mut u8, ndx: usize) -> Self::Value<'a> {
        // SAFETY: same contract.
        unsafe { Leaf::from_ptr(leaf, Kind::Key).base().get_as_ref(ndx) }
    }
}

/// The leaf of a column in the cluster that a query looks at.
///
/// The leaf does not change while it is read: a query reads it between [`Reader::attach`] and the end of its run, or of its
/// check of an object.
pub(super) struct Reader<C> {
    leaf: Option<Box<LeafBuf>>,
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
    /// The column must have leaves of this kind, and the cluster not change as long as this reads the leaf.
    pub(super) unsafe fn attach(&mut self, cluster: &Cluster, column: i64) {
        let buffer = self.leaf.get_or_insert_with(|| Box::new(LeafBuf::new()));
        **buffer = LeafBuf::new();
        // SAFETY: same contract. The buffer is in a box, so it stays in place.
        unsafe {
            let leaf = buffer.construct(C::KIND, cluster.table().allocator());
            cluster.init_leaf(column, leaf); // Throws
        }
    }

    /// The leaf, which has at least `end` values.
    fn leaf(&self, end: usize) -> *mut u8 {
        let buffer = self.leaf.as_ref().expect("the query is at a cluster");
        let leaf = buffer.leaf().expect("the buffer has a leaf");
        assert!(end <= leaf.len());
        leaf.as_ptr()
    }

    /// The values of these rows.
    #[inline]
    pub(super) fn values(&self, rows: Range<usize>) -> impl Iterator<Item = (usize, C::Value<'_>)> {
        let leaf = if rows.is_empty() { core::ptr::null_mut() } else { self.leaf(rows.end) };
        // SAFETY: the leaf has the rows, and is as this type says.
        rows.map(move |row| (row, unsafe { C::read(leaf, row) }))
    }

    /// The first of these rows with a value for which `is_match` is true.
    #[inline]
    pub(super) fn find(&self, rows: Range<usize>, mut is_match: impl FnMut(C::Value<'_>) -> bool) -> Option<usize> {
        self.values(rows).find_map(|(row, value)| is_match(value).then_some(row))
    }
}

impl Reader<Strings> {
    /// The first of these rows with this text, or null.
    pub(super) fn find_equal(&self, rows: Range<usize>, text: Option<&[u8]>) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        let text = text.map_or(StringData::NULL, StringData::of);
        // SAFETY: the leaf has the rows, and is as this type says.
        let row = unsafe { crate::array_string::find_first(self.leaf(rows.end), text, rows.start, rows.end) };
        (row != usize::MAX).then_some(row)
    }
}

impl Reader<Links> {
    /// The first of these rows with a link to this key, or without one for the null key.
    pub(super) fn find_key(&self, rows: Range<usize>, key: i64) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        // SAFETY: the leaf has the rows, and is as this type says. It has the keys plus one.
        let row = unsafe { Leaf::from_ptr(self.leaf(rows.end), Kind::Key).base().find_first(key.wrapping_add(1), rows.start, rows.end) };
        (row != usize::MAX).then_some(row)
    }
}

impl Reader<AnyValues> {
    /// The first of these rows with a value that is equal to this one.
    ///
    /// # Safety
    /// The data of a string or binary `value` must be readable.
    pub(super) unsafe fn find_equal(&self, rows: Range<usize>, value: Mixed) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        // SAFETY: same contract. The leaf has the rows.
        let row = unsafe { crate::array_mixed::find_first(self.leaf(rows.end), value, rows.start, rows.end) };
        (row != usize::MAX).then_some(row)
    }
}

/// A column that can be searched for the values in a range.
pub(super) trait Ranged: Column {
    type Bound: Copy + 'static;

    /// The first of these rows with a value from `from` to `to`, or `usize::MAX`.
    ///
    /// # Safety
    /// `leaf` must be an attached leaf of this kind that has the rows.
    unsafe fn find_between(leaf: *mut u8, rows: Range<usize>, from: Self::Bound, to: Self::Bound) -> usize;
}

impl Ranged for Ints {
    type Bound = i64;
    unsafe fn find_between(leaf: *mut u8, rows: Range<usize>, from: i64, to: i64) -> usize {
        // SAFETY: same contract.
        unsafe { array_integer::int_find_first_in_range(leaf, from, to, rows.start, rows.end) }
    }
}

impl Ranged for NullableInts {
    type Bound = i64;
    unsafe fn find_between(leaf: *mut u8, rows: Range<usize>, from: i64, to: i64) -> usize {
        // SAFETY: same contract.
        unsafe { array_integer::find_first_in_range(leaf, from, to, rows.start, rows.end) }
    }
}

impl Ranged for Timestamps {
    type Bound = (i64, i32);
    unsafe fn find_between(leaf: *mut u8, rows: Range<usize>, from: (i64, i32), to: (i64, i32)) -> usize {
        let bound = |(seconds, nanoseconds)| Timestamp { seconds, nanoseconds, is_null: false };
        // SAFETY: same contract.
        unsafe { array_timestamp::find_first_in_range(leaf, bound(from), bound(to), rows.start, rows.end) }
    }
}

impl<C: Ranged> Reader<C> {
    pub(super) fn find_between(&self, rows: Range<usize>, from: C::Bound, to: C::Bound) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        // SAFETY: the leaf has the rows, and is as this type says.
        let row = unsafe { C::find_between(self.leaf(rows.end), rows, from, to) };
        (row != usize::MAX).then_some(row)
    }
}
