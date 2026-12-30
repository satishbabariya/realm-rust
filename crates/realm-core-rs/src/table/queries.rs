//! The searches of `Table` for a value, those that make a `Query`, and small public members that no
//! trace calls (sorted views, enumerated strings, columns of incoming links).

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::leaf::{with_leaf, Leaf, LeafClass};
use super::objects::find_primary_key;
use super::*;
use crate::abi::decimal::Decimal128;
use crate::array_fixed_bytes::{object_id, uuid};
use crate::cluster::leaf::Kind;
use crate::cluster_tree::Step;
use crate::cxx::CxxObj;
use crate::query::q::{query_c1_tv, query_d1};
use crate::query::{q_build, q_exec};
use crate::types::{data_type, BinaryData, Mixed, Timestamp};
pub use crate::types::{OptBool, OptI64};

const NULL_KEY: i64 = -1;

/// `ObjectId` or `UUID`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Bytes<const N: usize>([u8; N]);
/// `std::optional` of one
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptBytes<const N: usize> {
    v: Bytes<N>,
    engaged: bool,
}
type ObjectId = Bytes<{ L::ObjectId_SIZE }>;
type Uuid = Bytes<{ L::UUID_SIZE }>;
type OptObjectId = OptBytes<{ L::ObjectId_SIZE }>;
type OptUuid = OptBytes<{ L::UUID_SIZE }>;

/// Runs `f` with `where()`, a query for all objects of the table.
fn with_query<R>(t: &Table, f: impl FnOnce(*mut u8) -> R) -> R {
    let mut query = CxxObj::<{ L::Query_SIZE / 8 }>::new();
    // SAFETY: the query stays in place, because it points into itself.
    unsafe {
        query_c1_tv(query.ptr(), t.own_ref(), null_mut()); // Throws
        query.constructed(|query| query_d1(query));
    }
    let result = f(query.ptr()); // Throws
    query.destroy();
    result
}

/// `where().condition().find_all()`
///
/// # Safety
/// As for [`count_where`]. `ret` is writable, and gets the `TableView`.
unsafe fn find_all_where(ret: *mut u8, t: &Table, condition: impl FnOnce(*mut u8) -> *mut u8) -> *mut u8 {
    // SAFETY: same contract.
    with_query(t, |query| unsafe { q_exec::find_all(ret, condition(query), usize::MAX) }) // Throws
}

// ---------------------------------------------------------------------------
// find_first
// ---------------------------------------------------------------------------

/// `Mixed(StringData)`
fn mixed_string(value: StringData) -> Mixed {
    if value.is_null() { Mixed::NULL } else { Mixed::new(data_type::STRING, [value.data as u64, value.size as u64]) }
}

/// `Mixed(ObjectId)` or `Mixed(UUID)`
fn mixed_bytes<const N: usize>(data_type: i32, value: &Bytes<N>) -> Mixed {
    let mut words = [0; 16];
    words[..N].copy_from_slice(&value.0);
    let words = u128::from_le_bytes(words);
    Mixed::new(data_type, [words as u64, (words >> 64) as u64])
}

/// A type that `find_first` looks for.
trait Value: Copy {
    /// The type of the arrays.
    const KIND: Kind;

    /// `value_is_null(value)`
    fn is_null(&self) -> bool {
        false
    }

    /// `Mixed(value)`, which a search index and the primary key take. `None` for an `ObjKey`, for
    /// which there is neither.
    fn mixed(&self) -> Option<Mixed>;

    /// `leaf.find_first(value, 0, len)`: the index, or `usize::MAX`.
    ///
    /// # Safety
    /// `leaf` must be an attached array of this kind with `len` elements. If the value has a
    /// pointer, its data must be readable.
    unsafe fn find_in(&self, leaf: &Leaf, len: usize) -> usize;
}

/// `Table::find_first<T>(ColKey, T)`
///
/// # Safety
/// The column must have values of this type. If the value has a pointer, its data must be readable.
unsafe fn find_first<T: Value>(t: &Table, col_key: i64, value: T) -> i64 {
    t.check_column(col_key); // Throws
    if col_attrs(col_key) & ATTR_NULLABLE == 0 && value.is_null() {
        return NULL_KEY;
    }
    if let Some(mixed) = value.mixed() {
        if let Some(index) = t.index(col_index(col_key)) {
            return index.find_first(&mixed).unwrap_or(NULL_KEY); // Throws
        }
        if col_key == t.primary_key_col() {
            return find_primary_key(t, mixed); // Throws
        }
    }
    let mut found = NULL_KEY;
    let mut find_in = |leaf: &Leaf| {
        t.clusters.traverse(|cluster| {
            // SAFETY: same contract. The array is attached to that of the column, which has an
            // element for each object.
            let ndx = unsafe {
                cluster.init_leaf(col_key, leaf.payload); // Throws
                value.find_in(leaf, cluster.len())
            };
            if ndx == usize::MAX {
                return Step::Next;
            }
            found = cluster.key(ndx);
            Step::Stop
        }) // Throws
    };
    // SAFETY: the allocator is that of the table.
    unsafe { with_leaf(LeafClass::Cluster(T::KIND), t.allocator(), &mut find_in) }; // Throws
    found
}

impl Value for i64 {
    const KIND: Kind = Kind::Int;
    fn mixed(&self) -> Option<Mixed> {
        Some(Mixed::from_int(*self))
    }
    unsafe fn find_in(&self, leaf: &Leaf, len: usize) -> usize {
        // SAFETY: same contract.
        unsafe { crate::array::find_first(leaf.object, *self, 0, len) }
    }
}

impl Value for OptI64 {
    const KIND: Kind = Kind::IntNull;
    fn is_null(&self) -> bool {
        !self.engaged
    }
    fn mixed(&self) -> Option<Mixed> {
        Some(self.get().map_or(Mixed::NULL, Mixed::from_int))
    }
    unsafe fn find_in(&self, leaf: &Leaf, len: usize) -> usize {
        // SAFETY: same contract.
        unsafe { crate::array_integer::find_first(leaf.object, *self, 0, len) }
    }
}

impl Value for bool {
    const KIND: Kind = Kind::BoolNull;
    fn mixed(&self) -> Option<Mixed> {
        Some(Mixed::from_bool(*self))
    }
    unsafe fn find_in(&self, leaf: &Leaf, len: usize) -> usize {
        // SAFETY: same contract.
        unsafe { crate::array::find_first(leaf.object, (*self).into(), 0, len) }
    }
}

impl Value for OptBool {
    const KIND: Kind = Kind::BoolNull;
    fn is_null(&self) -> bool {
        !self.engaged
    }
    fn mixed(&self) -> Option<Mixed> {
        Some(if self.engaged { Mixed::from_bool(self.v != 0) } else { Mixed::NULL })
    }
    unsafe fn find_in(&self, leaf: &Leaf, len: usize) -> usize {
        /// `ArrayBoolNull::null_value`
        const NULL: i64 = 3;
        // SAFETY: same contract.
        unsafe { crate::array::find_first(leaf.object, if self.engaged { self.v.into() } else { NULL }, 0, len) }
    }
}

/// `BasicArray<T>::find_first`: a NaN is not equal to itself.
///
/// # Safety
/// As for [`Value::find_in`].
unsafe fn find_number<T: Copy + PartialEq>(leaf: &Leaf, value: T, len: usize) -> usize {
    if len == 0 {
        return usize::MAX;
    }
    // SAFETY: same contract. Nothing changes the array.
    let elements = unsafe { core::slice::from_raw_parts(leaf.elements::<T>(), len) };
    elements.iter().position(|element| *element == value).unwrap_or(usize::MAX)
}

impl Value for f32 {
    const KIND: Kind = Kind::Float;
    fn is_null(&self) -> bool {
        crate::obj::is_null_float_bits(self.to_bits())
    }
    fn mixed(&self) -> Option<Mixed> {
        Some(Mixed::new(data_type::FLOAT, [self.to_bits().into(), 0]))
    }
    unsafe fn find_in(&self, leaf: &Leaf, len: usize) -> usize {
        // SAFETY: same contract.
        unsafe { find_number(leaf, *self, len) }
    }
}

impl Value for f64 {
    const KIND: Kind = Kind::Double;
    fn is_null(&self) -> bool {
        crate::obj::is_null_double_bits(self.to_bits())
    }
    fn mixed(&self) -> Option<Mixed> {
        Some(Mixed::from_double(*self))
    }
    unsafe fn find_in(&self, leaf: &Leaf, len: usize) -> usize {
        // SAFETY: same contract.
        unsafe { find_number(leaf, *self, len) }
    }
}

impl Value for Decimal128 {
    const KIND: Kind = Kind::Decimal;
    fn is_null(&self) -> bool {
        Decimal128::is_null(self)
    }
    fn mixed(&self) -> Option<Mixed> {
        Some(super::aggregates::mixed_decimal(self))
    }
    unsafe fn find_in(&self, leaf: &Leaf, len: usize) -> usize {
        // SAFETY: same contract.
        unsafe { crate::array_decimal128::find_first(leaf.object, *self, 0, len) }
    }
}

macro_rules! fixed_bytes_value {
    ($value:ty, $optional:ty, $kind:expr, $data_type:expr, $array:ident) => {
        impl Value for $value {
            const KIND: Kind = $kind;
            fn mixed(&self) -> Option<Mixed> {
                Some(mixed_bytes($data_type, self))
            }
            unsafe fn find_in(&self, leaf: &Leaf, len: usize) -> usize {
                // SAFETY: same contract.
                unsafe { $array::find_first(leaf.object, &self.0, 0, len) }
            }
        }

        impl Value for $optional {
            const KIND: Kind = $kind;
            fn is_null(&self) -> bool {
                !self.engaged
            }
            fn mixed(&self) -> Option<Mixed> {
                if self.engaged { self.v.mixed() } else { Some(Mixed::NULL) }
            }
            unsafe fn find_in(&self, leaf: &Leaf, len: usize) -> usize {
                // SAFETY: same contract.
                unsafe {
                    if self.engaged {
                        self.v.find_in(leaf, len)
                    } else {
                        $array::null_find_first_null(leaf.object, 0, len)
                    }
                }
            }
        }
    };
}
fixed_bytes_value!(ObjectId, OptObjectId, Kind::ObjectIdNull, data_type::OBJECT_ID, object_id);
fixed_bytes_value!(Uuid, OptUuid, Kind::UuidNull, data_type::UUID, uuid);

impl Value for Timestamp {
    const KIND: Kind = Kind::Timestamp;
    fn is_null(&self) -> bool {
        self.is_null
    }
    fn mixed(&self) -> Option<Mixed> {
        Some(super::aggregates::mixed_timestamp(self))
    }
    unsafe fn find_in(&self, leaf: &Leaf, len: usize) -> usize {
        // SAFETY: same contract.
        unsafe { crate::array_timestamp::find_first_equal(leaf.object, *self, 0, len) }
    }
}

impl Value for StringData {
    const KIND: Kind = Kind::String;
    fn is_null(&self) -> bool {
        StringData::is_null(*self)
    }
    fn mixed(&self) -> Option<Mixed> {
        Some(mixed_string(*self))
    }
    unsafe fn find_in(&self, leaf: &Leaf, len: usize) -> usize {
        // SAFETY: same contract.
        unsafe { crate::array_string::find_first(leaf.object, *self, 0, len) }
    }
}

impl Value for BinaryData {
    const KIND: Kind = Kind::Binary;
    fn is_null(&self) -> bool {
        self.data.is_null()
    }
    fn mixed(&self) -> Option<Mixed> {
        Some(if self.data.is_null() {
            Mixed::NULL
        } else {
            Mixed::new(data_type::BINARY, [self.data as u64, self.size as u64])
        })
    }
    unsafe fn find_in(&self, leaf: &Leaf, len: usize) -> usize {
        // SAFETY: same contract.
        unsafe { crate::array_binary::find_first(leaf.object, *self, 0, len) }
    }
}

impl Value for Mixed {
    const KIND: Kind = Kind::Mixed;
    fn is_null(&self) -> bool {
        Mixed::is_null(self)
    }
    fn mixed(&self) -> Option<Mixed> {
        Some(*self)
    }
    unsafe fn find_in(&self, leaf: &Leaf, len: usize) -> usize {
        // SAFETY: same contract.
        unsafe { crate::array_mixed::find_first(leaf.object, *self, 0, len) } // Throws
    }
}

/// `ObjKey`
#[derive(Clone, Copy)]
struct Key(i64);
impl Value for Key {
    const KIND: Kind = Kind::Key;
    fn is_null(&self) -> bool {
        self.0 == NULL_KEY
    }
    fn mixed(&self) -> Option<Mixed> {
        None
    }
    unsafe fn find_in(&self, leaf: &Leaf, len: usize) -> usize {
        // The array has the keys plus one, so that null is 0.
        // SAFETY: same contract.
        unsafe { crate::array::find_first(leaf.array.as_ptr().0, self.0 + 1, 0, len) }
    }
}

macro_rules! find_first_export {
    ($($name:ident, $symbol:literal, $argument:ty, $value:expr;)*) => {$(
        /// `find_first` for this type.
        ///
        /// # Safety
        /// The column must have values of this type. If the value has a pointer, its data must be
        /// readable.
        #[export_name = concat!("_ZNK5realm5Table", $symbol)]
        pub unsafe extern "C-unwind" fn $name(t: &Table, col_key: i64, value: $argument) -> i64 {
            // SAFETY: same contract.
            unsafe { find_first(t, col_key, $value(value)) } // Throws
        }
    )*};
}
fn same<T>(value: T) -> T {
    value
}
/// A `bool` argument. GCC leaves the upper bits of narrow argument registers undefined.
fn is_true(value: u32) -> bool {
    value as u8 != 0
}
find_first_export! {
    find_first_i64, "10find_firstIlEENS_6ObjKeyENS_6ColKeyET_", i64, same;
    find_first_bool_t, "10find_firstIbEENS_6ObjKeyENS_6ColKeyET_", u32, is_true;
    find_first_f32, "10find_firstIfEENS_6ObjKeyENS_6ColKeyET_", f32, same;
    find_first_f64, "10find_firstIdEENS_6ObjKeyENS_6ColKeyET_", f64, same;
    find_first_dec, "10find_firstINS_10Decimal128EEENS_6ObjKeyENS_6ColKeyET_", Decimal128, same;
    find_first_oid, "10find_firstINS_8ObjectIdEEENS_6ObjKeyENS_6ColKeyET_", ObjectId, same;
    find_first_key, "10find_firstINS_6ObjKeyEEES2_NS_6ColKeyET_", i64, Key;
    find_first_opt_bool, "10find_firstISt8optionalIbEEENS_6ObjKeyENS_6ColKeyET_", OptBool, same;
    find_first_opt_i64, "10find_firstISt8optionalIlEEENS_6ObjKeyENS_6ColKeyET_", OptI64, same;
    find_first_str, "10find_firstINS_10StringDataEEENS_6ObjKeyENS_6ColKeyET_", StringData, same;
    find_first_bin, "10find_firstINS_10BinaryDataEEENS_6ObjKeyENS_6ColKeyET_", BinaryData, same;
    find_first_ts, "10find_firstINS_9TimestampEEENS_6ObjKeyENS_6ColKeyET_", Timestamp, same;
    find_first_uuid_t, "10find_firstINS_4UUIDEEENS_6ObjKeyENS_6ColKeyET_", Uuid, same;
    find_first_opt_oid, "10find_firstISt8optionalINS_8ObjectIdEEEENS_6ObjKeyENS_6ColKeyET_", OptObjectId, same;
    find_first_opt_uuid, "10find_firstISt8optionalINS_4UUIDEEEENS_6ObjKeyENS_6ColKeyET_", OptUuid, same;
    find_first_mixed, "10find_firstINS_5MixedEEENS_6ObjKeyENS_6ColKeyET_", Mixed, same;

    find_first_timestamp, "20find_first_timestampENS_6ColKeyENS_9TimestampE", Timestamp, same;
    find_first_object_id, "20find_first_object_idENS_6ColKeyENS_8ObjectIdE", ObjectId, same;
    find_first_float, "16find_first_floatENS_6ColKeyEf", f32, same;
    find_first_double, "17find_first_doubleENS_6ColKeyEd", f64, same;
    find_first_decimal, "18find_first_decimalENS_6ColKeyENS_10Decimal128E", Decimal128, same;
    find_first_string, "17find_first_stringENS_6ColKeyENS_10StringDataE", StringData, same;
    find_first_binary, "17find_first_binaryENS_6ColKeyENS_10BinaryDataE", BinaryData, same;
    find_first_uuid, "15find_first_uuidENS_6ColKeyENS_4UUIDE", Uuid, same;
}

// ---------------------------------------------------------------------------
// find_all and sorted views
// ---------------------------------------------------------------------------

macro_rules! find_all_export {
    ($($name:ident, $name_const:ident, $symbol:literal, $argument:ty, $condition:expr;)*) => {$(
        /// `find_all` for this type.
        ///
        /// # Safety
        /// `ret` must be writable, and gets the `TableView`. If the value has a pointer, its data
        /// must be readable.
        #[export_name = concat!("_ZNK5realm5Table", $symbol)]
        pub unsafe extern "C-unwind" fn $name_const(
            ret: *mut u8,
            t: &Table,
            col_key: i64,
            value: $argument,
        ) -> *mut u8 {
            // SAFETY: same contract. The condition returns the query.
            unsafe { find_all_where(ret, t, |query| $condition(query, col_key, value)) } // Throws
        }

        /// The same for a table that is not const.
        ///
        /// # Safety
        /// The same.
        #[export_name = concat!("_ZN5realm5Table", $symbol)]
        pub unsafe extern "C-unwind" fn $name(ret: *mut u8, t: &Table, col_key: i64, value: $argument) -> *mut u8 {
            // SAFETY: same contract.
            unsafe { $name_const(ret, t, col_key, value) } // Throws
        }
    )*};
}
find_all_export! {
    find_all_int, find_all_int_c, "12find_all_intENS_6ColKeyEl", i64, q_build::equal_long;
    find_all_float, find_all_float_c, "14find_all_floatENS_6ColKeyEf", f32, q_build::equal_float;
    find_all_double, find_all_double_c, "15find_all_doubleENS_6ColKeyEd", f64, q_build::equal_double;
    find_all_string, find_all_string_c, "15find_all_stringENS_6ColKeyENS_10StringDataE", StringData,
        |query, col_key, value| q_build::equal_str(query, col_key, value, 1);
}

// ---------------------------------------------------------------------------
// Small members
// ---------------------------------------------------------------------------
