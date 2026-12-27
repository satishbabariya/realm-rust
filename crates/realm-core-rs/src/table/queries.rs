//! The searches of `Table` for a value, those that make a `Query`, and small public members that no
//! trace calls (sorted views, enumerated strings, columns of incoming links).

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::columns::{get_opposite_column, get_opposite_table, get_opposite_table_key};
use super::leaf::{with_leaf, Leaf, LeafClass};
use super::objects::{find_primary_key, OptBacklinkOrigin};
use super::tree::with_tree_at;
use super::*;
use crate::abi::array::vtable_fn;
use crate::abi::decimal::Decimal128;
use crate::array_fixed_bytes::{object_id, uuid};
use crate::cluster::leaf::Kind;
use crate::cluster_tree::handle::Step;
use crate::collection_parent::elem::StrE;
use crate::cxx::CxxObj;
use crate::dictionary::Dictionary;
use crate::libstdcxx::LocalVec;
use crate::query::inline::table_view_d1;
use crate::query::q::{query_c1_list_ptr, query_c1_tv, query_d1};
use crate::query::{q_build, q_exec};
use crate::sort_descriptor::{sort_d1, sort_descriptor_copy_c1};
use crate::table_view::{table_view_sort, table_view_sort_col};
use crate::throw::{throw, Class};
use crate::types::{data_type, BinaryData, Mixed, Timestamp};
pub use crate::types::{OptBool, OptF32, OptF64, OptI64};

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

/// `where().condition().count()`
///
/// # Safety
/// `condition` gets a query, and must return it.
unsafe fn count_where(t: &Table, condition: impl FnOnce(*mut u8) -> *mut u8) -> usize {
    // SAFETY: same contract.
    with_query(t, |query| unsafe { q_exec::count(condition(query)) }) // Throws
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
// count
// ---------------------------------------------------------------------------

/// `size_t Table::count_int(ColKey, int64_t) const`
#[export_name = "_ZNK5realm5Table9count_intENS_6ColKeyEl"]
pub extern "C-unwind" fn count_int(t: &Table, col_key: i64, value: i64) -> usize {
    t.check_column(col_key); // Throws
    if let Some(index) = t.index(col_index(col_key)) {
        return index.count(&Mixed::from_int(value));
    }
    // SAFETY: the condition returns the query.
    unsafe { count_where(t, |query| q_build::equal_long(query, col_key, value)) } // Throws
}

/// `size_t Table::count_float(ColKey, float) const`
#[export_name = "_ZNK5realm5Table11count_floatENS_6ColKeyEf"]
pub extern "C-unwind" fn count_float(t: &Table, col_key: i64, value: f32) -> usize {
    // SAFETY: the condition returns the query.
    unsafe { count_where(t, |query| q_build::equal_float(query, col_key, value)) } // Throws
}

/// `size_t Table::count_double(ColKey, double) const`
#[export_name = "_ZNK5realm5Table12count_doubleENS_6ColKeyEd"]
pub extern "C-unwind" fn count_double(t: &Table, col_key: i64, value: f64) -> usize {
    // SAFETY: the condition returns the query.
    unsafe { count_where(t, |query| q_build::equal_double(query, col_key, value)) } // Throws
}

/// `size_t Table::count_string(ColKey, StringData) const`
///
/// # Safety
/// The string must be readable.
#[export_name = "_ZNK5realm5Table12count_stringENS_6ColKeyENS_10StringDataE"]
pub unsafe extern "C-unwind" fn count_string(t: &Table, col_key: i64, value: StringData) -> usize {
    t.check_column(col_key); // Throws
    if let Some(index) = t.index(col_index(col_key)) {
        return index.count(&mixed_string(value));
    }
    // SAFETY: same contract. The condition returns the query.
    unsafe { count_where(t, |query| q_build::equal_str(query, col_key, value, 1)) } // Throws
}

/// `size_t Table::count_decimal(ColKey, Decimal128) const`
///
/// # Safety
/// The column must have values of this type.
#[export_name = "_ZNK5realm5Table13count_decimalENS_6ColKeyENS_10Decimal128E"]
pub unsafe extern "C-unwind" fn count_decimal(t: &Table, col_key: i64, value: Decimal128) -> usize {
    let mut count = 0;
    let mut count_in = |leaf: &Leaf| {
        t.clusters.traverse(|cluster| {
            // SAFETY: same contract. The array is attached to that of the column.
            unsafe {
                cluster.init_leaf(col_key, leaf.payload); // Throws
                for ndx in 0..leaf.array.len() {
                    let element = crate::array_decimal128::get(leaf.object, ndx);
                    if value.is_null() && element.is_null() || crate::decimal128::eq(&element, &value) {
                        count += 1;
                    }
                }
            }
            Step::Next
        }) // Throws
    };
    // SAFETY: the allocator is that of the table.
    unsafe { with_leaf(LeafClass::Cluster(Kind::Decimal), t.allocator(), &mut count_in) }; // Throws
    count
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

/// `ObjKey Table::find_first_null(ColKey) const`
#[export_name = "_ZNK5realm5Table15find_first_nullENS_6ColKeyE"]
pub extern "C-unwind" fn find_first_null(t: &Table, col_key: i64) -> i64 {
    // SAFETY: the query is valid.
    with_query(t, |query| unsafe { q_exec::find(q_build::equal_null(query, col_key)) }) // Throws
}

/// `find_first<null>`
#[export_name = "_ZNK5realm5Table10find_firstINS_4nullEEENS_6ObjKeyENS_6ColKeyET_"]
pub extern "C-unwind" fn find_first_null_t(t: &Table, col_key: i64) -> i64 {
    find_first_null(t, col_key) // Throws
}

/// `find_first<util::Optional<float>>`
///
/// # Safety
/// The column must have values of this type.
#[export_name = "_ZNK5realm5Table10find_firstISt8optionalIfEEENS_6ObjKeyENS_6ColKeyET_"]
pub unsafe extern "C-unwind" fn find_first_opt_f32(t: &Table, col_key: i64, value: OptF32) -> i64 {
    // SAFETY: same contract.
    if value.engaged { unsafe { find_first(t, col_key, value.v) } } else { find_first_null(t, col_key) } // Throws
}

/// `find_first<util::Optional<double>>`
///
/// # Safety
/// The column must have values of this type.
#[export_name = "_ZNK5realm5Table10find_firstISt8optionalIdEEENS_6ObjKeyENS_6ColKeyET_"]
pub unsafe extern "C-unwind" fn find_first_opt_f64(t: &Table, col_key: i64, value: OptF64) -> i64 {
    // SAFETY: same contract.
    if value.engaged { unsafe { find_first(t, col_key, value.v) } } else { find_first_null(t, col_key) } // Throws
}

/// `ObjKey Table::find_first_int(ColKey, int64_t) const`
///
/// # Safety
/// The column must have values of this type.
#[export_name = "_ZNK5realm5Table14find_first_intENS_6ColKeyEl"]
pub unsafe extern "C-unwind" fn find_first_int(t: &Table, col_key: i64, value: i64) -> i64 {
    // SAFETY: same contract.
    unsafe {
        if col_attrs(col_key) & ATTR_NULLABLE != 0 {
            find_first(t, col_key, OptI64::some(value)) // Throws
        } else {
            find_first(t, col_key, value) // Throws
        }
    }
}

/// `ObjKey Table::find_first_bool(ColKey, bool) const`
///
/// # Safety
/// The column must have values of this type.
#[export_name = "_ZNK5realm5Table15find_first_boolENS_6ColKeyEb"]
pub unsafe extern "C-unwind" fn find_first_bool(t: &Table, col_key: i64, value: u32) -> i64 {
    let value = is_true(value);
    // SAFETY: same contract.
    unsafe {
        if col_attrs(col_key) & ATTR_NULLABLE != 0 {
            find_first(t, col_key, OptBool { v: value.into(), engaged: true }) // Throws
        } else {
            find_first(t, col_key, value) // Throws
        }
    }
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

/// `TableView Table::find_all_bool(ColKey, bool)`
///
/// # Safety
/// `ret` must be writable, and gets the `TableView`.
#[export_name = "_ZN5realm5Table13find_all_boolENS_6ColKeyEb"]
pub unsafe extern "C-unwind" fn find_all_bool(ret: *mut u8, t: &Table, col_key: i64, value: u32) -> *mut u8 {
    // SAFETY: same contract. The condition returns the query.
    unsafe { find_all_where(ret, t, |query| q_build::equal_bool(query, col_key, is_true(value).into())) } // Throws
}

/// `TableView Table::find_all_bool(ColKey, bool) const`: this one calls `find_all<int64_t>`, so it
/// compares integers.
///
/// # Safety
/// `ret` must be writable, and gets the `TableView`.
#[export_name = "_ZNK5realm5Table13find_all_boolENS_6ColKeyEb"]
pub unsafe extern "C-unwind" fn find_all_bool_c(ret: *mut u8, t: &Table, col_key: i64, value: u32) -> *mut u8 {
    // SAFETY: same contract. The condition returns the query.
    unsafe { find_all_where(ret, t, |query| q_build::equal_long(query, col_key, is_true(value).into())) } // Throws
}

/// `TableView Table::find_all_null(ColKey) const`
///
/// # Safety
/// `ret` must be writable, and gets the `TableView`.
#[export_name = "_ZNK5realm5Table13find_all_nullENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn find_all_null_c(ret: *mut u8, t: &Table, col_key: i64) -> *mut u8 {
    // SAFETY: same contract. The condition returns the query.
    unsafe { find_all_where(ret, t, |query| q_build::equal_null(query, col_key)) } // Throws
}

/// `TableView Table::find_all_null(ColKey)`
///
/// # Safety
/// `ret` must be writable, and gets the `TableView`.
#[export_name = "_ZN5realm5Table13find_all_nullENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn find_all_null(ret: *mut u8, t: &Table, col_key: i64) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { find_all_null_c(ret, t, col_key) } // Throws
}

/// `TableView Table::find_all_binary(ColKey, BinaryData)`, which throws.
#[export_name = "_ZN5realm5Table15find_all_binaryENS_6ColKeyENS_10BinaryDataE"]
pub extern "C-unwind" fn find_all_binary(_ret: *mut u8, _t: &Table, _col_key: i64, _value: BinaryData) -> *mut u8 {
    throw(
        Class::Exception,
        crate::error_codes::code::IllegalOperation,
        b"Table::find_all_binary not supported",
    )
}

/// `TableView Table::find_all_binary(ColKey, BinaryData) const`, which throws.
#[export_name = "_ZNK5realm5Table15find_all_binaryENS_6ColKeyENS_10BinaryDataE"]
pub extern "C-unwind" fn find_all_binary_c(ret: *mut u8, t: &Table, col_key: i64, value: BinaryData) -> *mut u8 {
    find_all_binary(ret, t, col_key, value) // Throws
}

/// `TableView Table::find_all_fulltext(ColKey, StringData) const`
///
/// # Safety
/// `ret` must be writable, and gets the `TableView`. The string must be readable.
#[export_name = "_ZNK5realm5Table17find_all_fulltextENS_6ColKeyENS_10StringDataE"]
pub unsafe extern "C-unwind" fn find_all_fulltext(
    ret: *mut u8,
    t: &Table,
    col_key: i64,
    terms: StringData,
) -> *mut u8 {
    // SAFETY: same contract. The condition returns the query.
    unsafe { find_all_where(ret, t, |query| q_build::fulltext(query, col_key, terms)) } // Throws
}

/// `TableView view = where().find_all(); sort(view); return view;`
///
/// # Safety
/// `ret` must be writable, and gets the `TableView`.
unsafe fn sorted_view(ret: *mut u8, t: &Table, sort: impl FnOnce(*mut u8)) -> *mut u8 {
    /// Destroys the view if the sort throws.
    struct DestroyView(*mut u8);
    impl Drop for DestroyView {
        fn drop(&mut self) {
            // SAFETY: the view is constructed, and nothing uses it again.
            unsafe { table_view_d1(self.0) }
        }
    }
    // SAFETY: same contract. The condition returns the query.
    unsafe { find_all_where(ret, t, |query| query) }; // Throws
    let destroy_view = DestroyView(ret);
    sort(ret); // Throws
    core::mem::forget(destroy_view);
    ret
}

/// `TableView Table::get_sorted_view(ColKey, bool) const`
///
/// # Safety
/// `ret` must be writable, and gets the `TableView`.
#[export_name = "_ZNK5realm5Table15get_sorted_viewENS_6ColKeyEb"]
pub unsafe extern "C-unwind" fn get_sorted_view_col_c(
    ret: *mut u8,
    t: &Table,
    col_key: i64,
    ascending: u32,
) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { sorted_view(ret, t, |view| table_view_sort_col(view, col_key, is_true(ascending).into())) } // Throws
}

/// `TableView Table::get_sorted_view(ColKey, bool)`
///
/// # Safety
/// `ret` must be writable, and gets the `TableView`.
#[export_name = "_ZN5realm5Table15get_sorted_viewENS_6ColKeyEb"]
pub unsafe extern "C-unwind" fn get_sorted_view_col(ret: *mut u8, t: &Table, col_key: i64, ascending: u32) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { get_sorted_view_col_c(ret, t, col_key, ascending) } // Throws
}

/// Runs `f` with a copy of a `SortDescriptor`, which is what `std::move` makes of one that is
/// passed by value: the class has no move constructor.
///
/// # Safety
/// `order` must be a constructed `SortDescriptor`.
unsafe fn with_order_copy<R>(order: *const u8, f: impl FnOnce(*mut u8) -> R) -> R {
    let mut copy = CxxObj::<{ L::SortDescriptor_SIZE / 8 }>::new();
    // SAFETY: same contract. The copy stays in place.
    unsafe {
        sort_descriptor_copy_c1(copy.ptr(), order); // Throws
        copy.constructed(|copy| sort_d1(copy));
    }
    let result = f(copy.ptr()); // Throws
    copy.destroy();
    result
}

/// `TableView Table::get_sorted_view(SortDescriptor)`
///
/// # Safety
/// `ret` must be writable, and gets the `TableView`. `order` must be a constructed
/// `SortDescriptor`.
#[export_name = "_ZN5realm5Table15get_sorted_viewENS_14SortDescriptorE"]
pub unsafe extern "C-unwind" fn get_sorted_view(ret: *mut u8, t: &Table, order: *mut u8) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { sorted_view(ret, t, |view| with_order_copy(order, |order| table_view_sort(view, order))) } // Throws
}

/// `TableView Table::get_sorted_view(SortDescriptor) const`, which calls the other one.
///
/// # Safety
/// As for [`get_sorted_view`].
#[export_name = "_ZNK5realm5Table15get_sorted_viewENS_14SortDescriptorE"]
pub unsafe extern "C-unwind" fn get_sorted_view_c(ret: *mut u8, t: &Table, order: *mut u8) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { with_order_copy(order, |order| get_sorted_view(ret, t, order)) } // Throws
}

/// `Query Table::where(const Dictionary&) const`
///
/// # Safety
/// `ret` must be writable, and gets the `Query`. `dictionary` must be a constructed `Dictionary`.
#[export_name = "_ZNK5realm5Table5whereERKNS_10DictionaryE"]
pub unsafe extern "C-unwind" fn where_dictionary(ret: *mut u8, t: &Table, dictionary: *const u8) -> *mut u8 {
    /// A `std::unique_ptr<ObjList>`
    struct ObjList(*mut u8);
    impl Drop for ObjList {
        fn drop(&mut self) {
            type Delete = unsafe extern "C-unwind" fn(*mut u8);
            if !self.0.is_null() {
                // SAFETY: this owns the list. The second slot is that of the deleting destructor.
                unsafe { vtable_fn::<Delete>(self.0, size_of::<usize>())(self.0) }
            }
        }
    }
    let mut list = ObjList(null_mut());
    // SAFETY: same contract. The query takes the list.
    unsafe {
        list.0 = Dictionary::from_ptr(dictionary).clone_as_obj_list(); // Throws
        query_c1_list_ptr(ret, t.own_ref(), &mut list.0); // Throws
    }
    ret
}

// ---------------------------------------------------------------------------
// Enumerated strings
// ---------------------------------------------------------------------------

/// Whether a column of strings has the indexes of its unique values.
fn is_enumerated(t: &Table, col_key: i64) -> bool {
    let spec_ndx = t.colkey2spec_ndx(col_key);
    t.with_spec(|spec| crate::spec::is_string_enum_type(spec, spec_ndx))
}

/// `void Table::enumerate_string_column(ColKey)`
#[export_name = "_ZN5realm5Table23enumerate_string_columnENS_6ColKeyE"]
pub extern "C-unwind" fn enumerate_string_column(t: &Table, col_key: i64) {
    t.check_column(col_key); // Throws
    let is_string = col_type(col_key) == COL_TYPE_STRING && col_attrs(col_key) & ATTR_COLLECTION == 0;
    if is_string && !is_enumerated(t, col_key) {
        t.clusters.enumerate_string_column(col_key); // Throws
    }
}

/// `size_t Table::get_num_unique_values(ColKey) const`
#[export_name = "_ZNK5realm5Table21get_num_unique_valuesENS_6ColKeyE"]
pub extern "C-unwind" fn get_num_unique_values(t: &Table, col_key: i64) -> usize {
    if !is_enumerated(t, col_key) {
        return 0;
    }
    let spec_ndx = t.colkey2spec_ndx(col_key);
    let mut parent = null_mut();
    let keys_ref = t.with_spec(|spec| crate::spec::get_enumkeys_ref(spec, spec_ndx, &mut parent));
    // SAFETY: the ref is that of the unique values, which are strings.
    unsafe { with_tree_at::<StrE, _>(t, keys_ref, |keys| keys.len()) } // Throws
}

// ---------------------------------------------------------------------------
// Backlink columns
// ---------------------------------------------------------------------------

/// `std::vector<std::pair<TableKey, ColKey>> Table::get_incoming_link_columns() const noexcept`
#[export_name = "_ZNK5realm5Table25get_incoming_link_columnsEv"]
pub extern "C-unwind" fn get_incoming_link_columns(t: &Table) -> StdVec<[u64; 2]> {
    let mut columns = LocalVec::new();
    for col_key in t.backlink_columns_by_leaf() {
        columns.push([get_opposite_table_key(t, col_key).into(), get_opposite_column(t, col_key) as u64]); // Throws
    }
    columns.into_inner()
}

/// `Table::BacklinkOrigin Table::find_backlink_origin(StringData, StringData) const noexcept`
///
/// # Safety
/// The names must be readable.
#[export_name = "_ZNK5realm5Table20find_backlink_originENS_10StringDataES1_"]
pub unsafe extern "C-unwind" fn find_backlink_origin_by_name(
    t: &Table,
    origin_table_name: StringData,
    origin_col_name: StringData,
) -> OptBacklinkOrigin {
    use crate::query_engine::strings::sd_eq;
    for col in t.backlink_columns_by_leaf() {
        let origin_table_ref = get_opposite_table(t, col); // Throws
        let origin_col = get_opposite_column(t, col);
        // SAFETY: the group owns the table. The names can be read.
        unsafe {
            let origin_table = Table::from_ref(&origin_table_ref); // Throws
            if sd_eq(super::objects::get_name(origin_table), origin_table_name)
                && sd_eq(origin_table.column_name(origin_col), origin_col_name)
            {
                return OptBacklinkOrigin::some(origin_table_ref, origin_col);
            }
        }
    }
    OptBacklinkOrigin::NONE
}

/// `ColKey Table::find_opposite_column(ColKey) const`
#[export_name = "_ZNK5realm5Table20find_opposite_columnENS_6ColKeyE"]
pub extern "C" fn find_opposite_column(t: &Table, col_key: i64) -> i64 {
    let ndx = (0..t.opposite_column.len()).find(|ndx| t.opposite_column.get(*ndx) == col_key);
    ndx.map_or(COLKEY_NULL, |ndx| {
        let spec_ndx = t.leaf_ndx2spec_ndx(ndx);
        t.with_spec(|spec| crate::spec::get_key(spec, spec_ndx))
    })
}

// ---------------------------------------------------------------------------
// Small members
// ---------------------------------------------------------------------------

/// `bool Table::is_list(ColKey) const`
#[export_name = "_ZNK5realm5Table7is_listENS_6ColKeyE"]
pub extern "C" fn is_list(_t: &Table, col_key: i64) -> bool {
    col_attrs(col_key) & ATTR_LIST != 0
}

/// `void Table::verify() const`: empty without `REALM_DEBUG`.
#[export_name = "_ZNK5realm5Table6verifyEv"]
pub extern "C" fn verify(_t: &Table) {}

/// `void Table::set_col_key_sequence_number(uint64_t)`
#[export_name = "_ZN5realm5Table27set_col_key_sequence_numberEm"]
pub extern "C-unwind" fn set_col_key_sequence_number(t: &Table, seq: u64) {
    t.top.set_tagged(TOP_COLUMN_KEY, seq); // Throws
}

/// `static const uint64_t Table::max_num_columns`
#[export_name = "_ZN5realm5Table15max_num_columnsE"]
pub static MAX_NUM_COLUMNS: u64 = 0xFFFF;
