//! The conditions about values of a fixed size: `IntegerNode`, `BoolNode`, `FloatDoubleNode`, `TimestampNode`,
//! `DecimalNode`, `FixedBytesNode` and `BetweenNode`.

use core::ops::Range;

use super::column::{Bools, Column, Decimals, Doubles, Floats, Ints, NullableInts, ObjectIds, Ranged, Reader, Timestamps, Uuids};
use super::op::with_comparison;
use super::{Base, Condition, Description, Evaluator, Node, Op};
use crate::abi::decimal::Decimal128;
use crate::cluster::Cluster;
use crate::col_key::is_nullable;
use crate::needles::{Needle, Needles};
use crate::obj::{is_null_double_bits, is_null_float_bits, NULL_DOUBLE, NULL_FLOAT};
use crate::query::cond::Cmp;
use crate::query::state::QueryState;
use crate::object_id::ObjectId;
use crate::uuid::Uuid;
use crate::serializer::{print_value_double, print_value_float, print_value_object_id, print_value_timestamp, print_value_uuid};
use crate::string_data::hash_bytes;
use crate::throw::throw_invalid_argument;
use crate::types::{Mixed, Timestamp};

const INT_TIME: f64 = 0.25;

/// A column of such values.
pub(super) trait Scalar: Column + 'static {
    type Item: Cmp + Copy + 'static;
    /// The name of the C++ class up to the operator.
    const CLASS: &'static str;
    /// `m_dT`, and what a run sets it to.
    const TIME: f64 = 1.0;
    const RUN_TIME: Option<f64> = None;
    /// Whether [`Compare`] looks into a search index for equal values. The others do not have one, or use [`OneOf`].
    const IS_INDEXED: bool = false;

    fn item(value: Self::Value<'_>, nullable: bool) -> Option<Self::Item>;
    /// The value for a search index.
    fn mixed(_value: Self::Item) -> Mixed<'static> {
        Mixed::NULL
    }
    fn print(value: Option<Self::Item>, out: &mut Description);
}

fn write_int(value: i64, out: &mut Description) {
    out.write(value.to_string().as_bytes());
}

/// Writes null for `None`.
fn write_optional<T>(value: Option<T>, out: &mut Description, write: impl FnOnce(T, &mut Description)) {
    match value {
        Some(value) => write(value, out), // Throws
        None => out.write(b"NULL"),
    }
}

macro_rules! ints {
    ($($column:ty, $class:literal;)*) => {$(
        impl Scalar for $column {
            type Item = i64;
            const CLASS: &'static str = $class;
            const RUN_TIME: Option<f64> = Some(INT_TIME);
            #[inline]
            fn item(value: Option<i64>, _nullable: bool) -> Option<i64> {
                value
            }
            fn mixed(value: i64) -> Mixed<'static> {
                Mixed::from_int(value)
            }
            fn print(value: Option<i64>, out: &mut Description) {
                write_optional(value, out, write_int);
            }
        }
    )*};
}
ints! {
    Ints, "11IntegerNodeINS_12ArrayIntegerENS_";
    NullableInts, "11IntegerNodeINS_12ArrayIntNullENS_";
}

impl Scalar for Bools {
    type Item = bool;
    const CLASS: &'static str = "8BoolNodeINS_";
    const IS_INDEXED: bool = true;
    fn item(value: Option<bool>, _nullable: bool) -> Option<bool> {
        value
    }
    fn mixed(value: bool) -> Mixed<'static> {
        Mixed::from_bool(value)
    }
    fn print(value: Option<bool>, out: &mut Description) {
        write_optional(value, out, |value, out| out.write(if value { b"true" } else { b"false" }));
    }
}

macro_rules! floats {
    ($($column:ty: $item:ty, $class:literal, $is_null:path, $null:expr, $print:path;)*) => {$(
        impl Scalar for $column {
            type Item = $item;
            const CLASS: &'static str = $class;
            #[inline]
            fn item(value: $item, nullable: bool) -> Option<$item> {
                (!(nullable && $is_null(value.to_bits()))).then_some(value)
            }
            fn print(value: Option<$item>, out: &mut Description) {
                let value = value.unwrap_or(<$item>::from_bits($null));
                out.write(&$print(value));
            }
        }
    )*};
}
floats! {
    Floats: f32, "15FloatDoubleNodeINS_10BasicArrayIfEENS_", is_null_float_bits, NULL_FLOAT, print_value_float;
    Doubles: f64, "15FloatDoubleNodeINS_10BasicArrayIdEENS_", is_null_double_bits, NULL_DOUBLE, print_value_double;
}

impl Scalar for Timestamps {
    type Item = Timestamp;
    const CLASS: &'static str = "13TimestampNodeINS_";
    const TIME: f64 = 2.0;
    const IS_INDEXED: bool = true;
    fn item(value: Option<Timestamp>, _nullable: bool) -> Option<Timestamp> {
        value
    }
    fn mixed(value: Timestamp) -> Mixed<'static> {
        Mixed::Timestamp(value)
    }
    fn print(value: Option<Timestamp>, out: &mut Description) {
        write_optional(value, out, |value, out| out.write(&print_value_timestamp(value)));
    }
}

impl Scalar for Decimals {
    type Item = Decimal128;
    const CLASS: &'static str = "11DecimalNodeINS_";
    fn item(value: Decimal128, _nullable: bool) -> Option<Decimal128> {
        (!value.is_null()).then_some(value)
    }
    fn print(value: Option<Decimal128>, out: &mut Description) {
        let value = value.unwrap_or(Decimal128::null());
        out.write(value.to_text().as_bytes()); // Throws
    }
}

macro_rules! fixed_bytes {
    ($($column:ty: $value:ident, $print:path;)*) => {$(
        impl Scalar for $column {
            type Item = $value;
            const CLASS: &'static str = "14FixedBytesNodeINS_";
            fn item(value: Option<$value>, _nullable: bool) -> Option<$value> {
                value
            }
            fn mixed(value: $value) -> Mixed<'static> {
                Mixed::$value(value)
            }
            fn print(value: Option<$value>, out: &mut Description) {
                write_optional(value, out, |value, out| {
                    out.write(&$print(&value));
                });
            }
        }
    )*};
}
fixed_bytes! {
    ObjectIds: ObjectId, print_value_object_id;
    Uuids: Uuid, print_value_uuid;
}

fn optional_mixed<C: Scalar>(value: Option<C::Item>) -> Mixed<'static> {
    value.map_or(Mixed::NULL, C::mixed)
}

// --- One value ------------------------------------------------------------------------------------------

/// `<column> <operator> <value>`
struct Compare<C: Scalar> {
    op: Op,
    value: Option<C::Item>,
    nullable: bool,
    /// Whether this looks into the index of the column.
    is_indexed: bool,
    evaluator: Option<Evaluator>,
    leaf: Reader<C>,
}

impl<C: Scalar> Compare<C> {
    fn node(op: Op, value: Option<C::Item>, column: i64) -> Node {
        let (evaluator, leaf) = Default::default();
        Node::new(column, C::TIME, Self { op, value, nullable: is_nullable(column), is_indexed: false, evaluator, leaf })
    }
}

impl<C: Scalar> Condition for Compare<C> {
    fn clone_box(&self) -> Box<dyn Condition> {
        let Self { op, value, nullable, is_indexed, .. } = *self;
        let (evaluator, leaf) = Default::default();
        Box::new(Self { op, value, nullable, is_indexed, evaluator, leaf })
    }

    fn set_table(&mut self, base: &Base) {
        self.is_indexed = C::IS_INDEXED && self.op == Op::Equal && base.has_index(); // Throws
    }

    fn init(&mut self, base: &mut Base, _will_query_ranges: bool) {
        if let Some(time) = C::RUN_TIME {
            base.time = time;
        }
        self.evaluator = None;
        if self.is_indexed {
            self.evaluator = Evaluator::of_value(base, optional_mixed::<C>(self.value)); // Throws
            base.time = 0.0;
        }
    }

    fn set_cluster(&mut self, base: &Base, cluster: &Cluster) {
        self.leaf.attach(cluster, base.column) // Throws
    }

    fn find_first(&mut self, _base: &Base, cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        if let Some(evaluator) = &mut self.evaluator {
            return evaluator.search(cluster, rows);
        }
        let (value, nullable) = (self.value, self.nullable);
        with_comparison!(self.op, compare => self.leaf.find(rows, |other| compare(&C::item(other, nullable), &value)), else None)
    }

    fn find_all(&mut self, _base: &Base, cluster: &Cluster, rows: Range<usize>, state: &mut QueryState) -> bool {
        let (value, nullable) = (self.value, self.nullable);
        with_comparison!(self.op, compare => {
            let is_match = |other| compare(&C::item(other, nullable), &value);
            self.leaf.try_each(rows, |row, other| !is_match(other) || state.match_row(cluster, row))
        }, else true)
    }

    fn matches_by_index(&self) -> Option<&Evaluator> {
        self.evaluator.as_ref()
    }

    fn has_search_index(&self, _base: &Base) -> bool {
        self.is_indexed
    }

    fn describe(&self, base: &Base, out: &mut Description) {
        out.condition(base, self.op, |out| C::print(self.value, out)); // Throws
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        (C::CLASS, self.op.class_name())
    }
}

// --- One of several values --------------------------------------------------------------------------------

impl Needle for ObjectId {
    fn hash(&self) -> usize {
        hash_bytes(&self.0)
    }
}

impl Needle for Uuid {
    fn hash(&self) -> usize {
        hash_bytes(&self.0)
    }
}

/// Whether the column can be used with [`OneOf`].
trait Listed: Scalar<Item: Needle> {
    /// As in C++, a query with a limit gets all matches of a cluster when it looks for one of several values.
    const IGNORES_LIMIT: bool = false;
    /// The value for an element of a list, or `None` if no object can have it.
    fn of_mixed(value: &Mixed) -> Option<Option<Self::Item>>;
    /// The first of these rows with this value, or null.
    fn find(leaf: &Reader<Self>, rows: Range<usize>, value: Option<Self::Item>) -> Option<usize>
    where
        Self: Sized,
    {
        leaf.find(rows, |other| super::op::equal(&Self::item(other, true), &value))
    }
}

/// The integer that is equal to an `int` or a `double`.
fn integer_of(value: &Mixed) -> Option<i64> {
    match *value {
        Mixed::Int(value) => Some(value),
        Mixed::Double(value) => {
            const LIMIT: f64 = 9_223_372_036_854_775_808.0;
            ((-LIMIT..LIMIT).contains(&value) && value.trunc() == value).then_some(value as i64)
        }
        _ => None,
    }
}

impl Listed for Ints {
    const IGNORES_LIMIT: bool = true;
    fn of_mixed(value: &Mixed) -> Option<Option<i64>> {
        integer_of(value).map(Some)
    }
    fn find(leaf: &Reader<Self>, rows: Range<usize>, value: Option<i64>) -> Option<usize> {
        leaf.find_int(rows, value?)
    }
}

impl Listed for NullableInts {
    const IGNORES_LIMIT: bool = true;
    fn of_mixed(value: &Mixed) -> Option<Option<i64>> {
        if value.is_null() { Some(None) } else { integer_of(value).map(Some) }
    }
    fn find(leaf: &Reader<Self>, rows: Range<usize>, value: Option<i64>) -> Option<usize> {
        leaf.find_int(rows, value)
    }
}

macro_rules! listed_bytes {
    ($($column:ty: $type:ident;)*) => {$(
        impl Listed for $column {
            fn of_mixed(value: &Mixed) -> Option<Option<Self::Item>> {
                match *value {
                    Mixed::Null => Some(None),
                    Mixed::$type(value) => Some(Some(value)),
                    _ => None,
                }
            }
        }
    )*};
}
listed_bytes! {
    ObjectIds: ObjectId;
    Uuids: Uuid;
}

/// `<column> == <value>` or `<column> IN {<value>, ..}`
struct OneOf<C: Listed> {
    value: Option<C::Item>,
    /// If there are any, they are the values instead.
    needles: Needles<Option<C::Item>>,
    evaluator: Option<Evaluator>,
    leaf: Reader<C>,
}

impl<C: Listed> OneOf<C> {
    fn new(value: Option<C::Item>, needles: Needles<Option<C::Item>>) -> Self {
        OneOf { value, needles, evaluator: None, leaf: Reader::default() }
    }

    fn node(value: Option<C::Item>, column: i64) -> Node {
        Node::new(column, C::TIME, Self::new(value, Needles::default()))
    }

    fn node_of_list(value: Option<C::Item>, values: &[Mixed], column: i64) -> (Node, bool) {
        let mut needles = Needles::default();
        values.iter().filter_map(C::of_mixed).for_each(|value| needles.insert(value));
        let is_empty = needles.is_empty();
        (Node::new(column, C::TIME, Self::new(value, needles)), is_empty)
    }
}

impl<C: Listed> Condition for OneOf<C> {
    fn clone_box(&self) -> Box<dyn Condition> {
        Box::new(Self::new(self.value, self.needles.clone()))
    }

    fn init(&mut self, base: &mut Base, _will_query_ranges: bool) {
        if let Some(time) = C::RUN_TIME {
            base.time = time;
        }
        self.evaluator = None;
        if self.needles.is_empty() && base.has_index() {
            self.evaluator = Evaluator::of_value(base, optional_mixed::<C>(self.value)); // Throws
            base.time = 0.0;
        }
    }

    fn set_cluster(&mut self, base: &Base, cluster: &Cluster) {
        self.leaf.attach(cluster, base.column) // Throws
    }

    fn find_first(&mut self, _base: &Base, cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        if !self.needles.is_empty() {
            return self.leaf.find(rows, |value| self.needles.contains(&C::item(value, true)));
        }
        if let Some(evaluator) = &mut self.evaluator {
            return evaluator.search(cluster, rows);
        }
        C::find(&self.leaf, rows, self.value)
    }

    fn find_all(&mut self, _base: &Base, cluster: &Cluster, mut rows: Range<usize>, state: &mut QueryState) -> bool {
        if !self.needles.is_empty() {
            return self.leaf.try_each(rows, |row, value| {
                !self.needles.contains(&C::item(value, true)) || state.match_row(cluster, row) || C::IGNORES_LIMIT
            });
        }
        while let Some(row) = C::find(&self.leaf, rows.clone(), self.value) {
            if !state.match_row(cluster, row) {
                return false;
            }
            rows.start = row + 1;
        }
        true
    }

    fn matches_by_index(&self) -> Option<&Evaluator> {
        self.evaluator.as_ref()
    }

    fn has_search_index(&self, base: &Base) -> bool {
        base.has_index() // Throws
    }

    fn describe(&self, base: &Base, out: &mut Description) {
        if self.needles.is_empty() {
            out.condition(base, Op::Equal, |out| C::print(self.value, out)); // Throws
        } else {
            out.one_of(base, self.needles.iter(), |out, value| C::print(*value, out)); // Throws
        }
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        (C::CLASS, Op::Equal.class_name())
    }

    fn consume(&mut self, other: &dyn Condition) -> bool {
        let other = other as &dyn core::any::Any;
        let Some(other) = other.downcast_ref::<Self>() else { return false };
        if self.needles.is_empty() {
            self.needles.insert(self.value);
        }
        if other.needles.is_empty() {
            self.needles.insert(other.value);
        } else {
            other.needles.iter().for_each(|value| self.needles.insert(*value));
        }
        true
    }
}

// --- A range ----------------------------------------------------------------------------------------------

/// `<column> between {<from>, <to>}`
struct Between<C: Ranged + Scalar> {
    from: C::Bound,
    to: C::Bound,
    leaf: Reader<C>,
}

impl<C: Ranged<Bound = <C as Scalar>::Item> + Scalar> Condition for Between<C> {
    fn clone_box(&self) -> Box<dyn Condition> {
        Box::new(Self { from: self.from, to: self.to, leaf: Reader::default() })
    }

    fn init(&mut self, base: &mut Base, _will_query_ranges: bool) {
        base.time = INT_TIME;
    }

    fn set_cluster(&mut self, base: &Base, cluster: &Cluster) {
        self.leaf.attach(cluster, base.column) // Throws
    }

    fn find_first(&mut self, _base: &Base, _cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        self.leaf.find_between(rows, self.from, self.to)
    }

    fn describe(&self, base: &Base, out: &mut Description) {
        out.column(base); // Throws
        out.write(b" between {");
        C::print(Some(self.from), out); // Throws
        out.write(b", ");
        C::print(Some(self.to), out); // Throws
        out.write(b"}");
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        ("11BetweenNodeINS_", C::CLASS)
    }
}

fn between<C: Ranged<Bound = <C as Scalar>::Item> + Scalar>(from: C::Bound, to: C::Bound, column: i64) -> Node {
    Node::new(column, 1.0, Between::<C> { from, to, leaf: Reader::default() })
}

// --- The nodes ----------------------------------------------------------------------------------------------

/// `value` must not be null if the column is not nullable.
pub(crate) fn int(op: Op, value: Option<i64>, column: i64) -> Node {
    match (op, is_nullable(column)) {
        (Op::Equal, false) => OneOf::<Ints>::node(value, column),
        (Op::Equal, true) => OneOf::<NullableInts>::node(value, column),
        (_, false) => Compare::<Ints>::node(op, value, column),
        (_, true) => Compare::<NullableInts>::node(op, value, column),
    }
}

/// If none of the values can be in the column, this is `<column> == -1`, as in C++.
pub(crate) fn int_in(values: &[Mixed], column: i64) -> Node {
    if is_nullable(column) {
        OneOf::<NullableInts>::node_of_list(Some(-1), values, column).0
    } else {
        OneOf::<Ints>::node_of_list(Some(-1), values, column).0
    }
}

pub(crate) fn int_between(from: i64, to: i64, column: i64) -> Node {
    if is_nullable(column) { between::<NullableInts>(from, to, column) } else { between::<Ints>(from, to, column) }
}

pub(crate) fn bool(op: Op, value: Option<bool>, column: i64) -> Node {
    Compare::<Bools>::node(op, value, column)
}

pub(crate) fn float(op: Op, value: f32, column: i64) -> Node {
    Compare::<Floats>::node(op, Floats::item(value, is_nullable(column)), column)
}

pub(crate) fn double(op: Op, value: f64, column: i64) -> Node {
    Compare::<Doubles>::node(op, Doubles::item(value, is_nullable(column)), column)
}

pub(crate) fn timestamp(op: Op, value: Option<Timestamp>, column: i64) -> Node {
    Compare::<Timestamps>::node(op, value, column)
}

pub(crate) fn timestamp_between(from: Timestamp, to: Timestamp, column: i64) -> Node {
    between::<Timestamps>(from, to, column)
}

pub(crate) fn decimal(op: Op, value: Decimal128, column: i64) -> Node {
    Compare::<Decimals>::node(op, Decimals::item(value, true), column)
}

fn fixed_bytes<C: Listed>(op: Op, value: Option<C::Item>, column: i64) -> Node {
    if op == Op::Equal { OneOf::<C>::node(value, column) } else { Compare::<C>::node(op, value, column) }
}

fn fixed_bytes_in<C: Listed>(values: &[Mixed], column: i64) -> Node {
    match OneOf::<C>::node_of_list(None, values, column) {
        (node, false) => node,
        _ => throw_invalid_argument(b"No arguments to compare to"),
    }
}

pub(crate) fn object_id(op: Op, value: Option<ObjectId>, column: i64) -> Node {
    fixed_bytes::<ObjectIds>(op, value, column)
}

/// Throws if none of the values can be in the column.
pub(crate) fn object_id_in(values: &[Mixed], column: i64) -> Node {
    fixed_bytes_in::<ObjectIds>(values, column)
}

pub(crate) fn uuid(op: Op, value: Option<Uuid>, column: i64) -> Node {
    fixed_bytes::<Uuids>(op, value, column)
}

/// Throws if none of the values can be in the column.
pub(crate) fn uuid_in(values: &[Mixed], column: i64) -> Node {
    fixed_bytes_in::<Uuids>(values, column)
}
