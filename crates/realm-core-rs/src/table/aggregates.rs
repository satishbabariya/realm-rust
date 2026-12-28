//! `Table::aggregate<T>` and `AggregateHelper<Table>` (sum, avg, min, max).
//!
//! `QueryStateSum<T>`, `QueryStateMin<T>` and `QueryStateMax<T>` are C++ classes. Their `match`
//! takes one element of an array, and is called through the vtable.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::leaf::LeafClass;
use super::*;
use crate::abi::array::vtable_fn;
use crate::abi::decimal::Decimal128;
use crate::cluster::leaf::Kind;
use crate::cluster::Cluster;
use crate::cluster_tree::Step;
use crate::decimal128::div_usize;
use crate::types::{data_type, Mixed, OptMixed, Timestamp};

const NULL_FLOAT_BITS: u32 = 0x7fc0_00aa;
const NULL_DOUBLE_BITS: u64 = 0x7ff8_0000_0000_00aa;

extern "C" {
    #[link_name = "_ZTVN5realm13QueryStateSumIlEE"]
    static QS_SUM_INT: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateSumIfEE"]
    static QS_SUM_FLOAT: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateSumIdEE"]
    static QS_SUM_DOUBLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateSumINS_10Decimal128EEE"]
    static QS_SUM_DECIMAL: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateSumINS_5MixedEEE"]
    static QS_SUM_MIXED: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateMinIlEE"]
    static QS_MIN_INT: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateMinIfEE"]
    static QS_MIN_FLOAT: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateMinIdEE"]
    static QS_MIN_DOUBLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateMinINS_10Decimal128EEE"]
    static QS_MIN_DECIMAL: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateMinINS_9TimestampEEE"]
    static QS_MIN_TIMESTAMP: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateMinINS_5MixedEEE"]
    static QS_MIN_MIXED: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateMaxIlEE"]
    static QS_MAX_INT: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateMaxIfEE"]
    static QS_MAX_FLOAT: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateMaxIdEE"]
    static QS_MAX_DOUBLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateMaxINS_10Decimal128EEE"]
    static QS_MAX_DECIMAL: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateMaxINS_9TimestampEEE"]
    static QS_MAX_TIMESTAMP: [*const u8; 0];
    #[link_name = "_ZTVN5realm13QueryStateMaxINS_5MixedEEE"]
    static QS_MAX_MIXED: [*const u8; 0];
}

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

/// `Mixed(double)`
pub(crate) fn mixed_double(value: f64) -> Mixed {
    if value.to_bits() == NULL_DOUBLE_BITS { Mixed::NULL } else { Mixed::from_double(value) }
}

/// `Mixed(float)`
pub(crate) fn mixed_float(value: f32) -> Mixed {
    if value.to_bits() == NULL_FLOAT_BITS {
        Mixed::NULL
    } else {
        Mixed::new(data_type::FLOAT, [value.to_bits().into(), 0])
    }
}

/// `Mixed(Decimal128)`
pub(crate) fn mixed_decimal(value: &Decimal128) -> Mixed {
    if value.is_null() { Mixed::NULL } else { Mixed::new(data_type::DECIMAL, value.w) }
}

/// `Mixed(Timestamp)`
pub(crate) fn mixed_timestamp(value: &Timestamp) -> Mixed {
    if value.is_null {
        Mixed::NULL
    } else {
        Mixed::new(data_type::TIMESTAMP, [value.seconds as u64, (value.nanoseconds as u32).into()])
    }
}

// ---------------------------------------------------------------------------
// Query states
// ---------------------------------------------------------------------------

/// `QueryStateBase`, and the `m_state` of a derived class. C++ changes it through the pointer
/// that `match` gets.
#[repr(C)]
struct QueryState<S> {
    vptr: *const u8,
    minmax_key: i64,
    key_offset: u64,
    key_values: *const u8,
    match_count: usize,
    limit: usize,
    source_column: *mut u8,
    state: S,
}
const _: () = {
    assert!(offset_of!(QueryState<u64>, minmax_key) == L::QueryStateFindFirst_m_minmax_key);
    assert!(offset_of!(QueryState<u64>, key_offset) == L::QueryStateFindFirst_m_key_offset);
    assert!(offset_of!(QueryState<u64>, key_values) == L::QueryStateFindFirst_m_key_values);
    assert!(offset_of!(QueryState<u64>, match_count) == L::QueryStateFindFirst_m_match_count);
    assert!(offset_of!(QueryState<u64>, limit) == L::QueryStateFindFirst_m_limit);
    assert!(offset_of!(QueryState<u64>, source_column) == L::QueryStateFindFirst_m_source_column);
    assert!(offset_of!(QueryState<u64>, state) == L::QueryStateFindFirst_m_state);
    assert!(offset_of!(QueryState<Decimal128>, state) == L::QueryStateFindFirst_m_state);
};

/// `aggregate_operations::Sum<T>`
#[repr(C)]
#[derive(Clone, Copy)]
struct Sum<T> {
    result: T,
    count: usize,
}

/// `aggregate_operations::Minimum<T>` or `Maximum<T>`, which is a `util::Optional<T>`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Best<T> {
    value: T,
    engaged: bool,
}

/// The values that an aggregate goes over: calls `match` of the state at the pointer with each,
/// from arrays of this type.
pub(crate) trait Pass: FnOnce(*mut u8, AggLeaf) {}
impl<F: FnOnce(*mut u8, AggLeaf)> Pass for F {}

/// Constructs a state, runs `pass` with it, and gives its `m_state` and `m_minmax_key`.
///
/// # Safety
/// `vtable` must be that of the class with an `m_state` like `state`.
unsafe fn collect<S: Copy>(vtable: *const [*const u8; 0], state: S, leaf: AggLeaf, pass: impl Pass) -> (S, i64) {
    let mut query_state = QueryState {
        vptr: vtable.cast::<u8>().wrapping_add(L::QueryStateFindFirst_VT),
        minmax_key: -1,
        key_offset: 0,
        key_values: core::ptr::null(),
        match_count: 0,
        limit: usize::MAX,
        source_column: null_mut(),
        state,
    };
    let this = &raw mut query_state;
    pass(this.cast(), leaf); // Throws
    // SAFETY: the state is here. It is read through the pointer that C++ had.
    unsafe { ((*this).state, (*this).minmax_key) }
}

// ---------------------------------------------------------------------------
// aggregate<T>
// ---------------------------------------------------------------------------

/// The `cluster_leaf_type` of each `aggregate<T>` instantiation.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum AggLeaf {
    Int,
    IntNull,
    Float,
    Double,
    Decimal,
    Mixed,
    Timestamp,
}

impl AggLeaf {
    fn kind(self) -> Kind {
        match self {
            AggLeaf::Int => Kind::Int,
            AggLeaf::IntNull => Kind::IntNull,
            AggLeaf::Float => Kind::Float,
            AggLeaf::Double => Kind::Double,
            AggLeaf::Decimal => Kind::Decimal,
            AggLeaf::Mixed => Kind::Mixed,
            AggLeaf::Timestamp => Kind::Timestamp,
        }
    }

    /// `leaf.size()`, for an attached array of this type.
    fn len(self, leaf: &leaf::Leaf) -> usize {
        // SAFETY: an array of this class has another array at the offset.
        let inner = |offset| unsafe { &*leaf.object.add(offset).cast::<ArrayCell>() };
        match self {
            AggLeaf::Int | AggLeaf::Float | AggLeaf::Double | AggLeaf::Decimal => leaf.array.len(),
            // The first element is the value that stands for null.
            AggLeaf::IntNull => leaf.array.len() - 1,
            AggLeaf::Timestamp => inner(L::ArrayTimestamp_m_seconds).len() - 1,
            AggLeaf::Mixed => inner(L::ArrayMixed_m_composite).len(),
        }
    }
}

/// `LeafType leaf(table->get_alloc())`: runs `f` with its `ArrayPayload`.
pub(crate) fn with_leaf(t: &Table, kind: AggLeaf, f: impl FnOnce(*mut u8)) {
    // SAFETY: the allocator is that of the table.
    unsafe { leaf::with_leaf(LeafClass::Cluster(kind.kind()), t.allocator(), |leaf| f(leaf.payload)) } // Throws
}

/// `template <typename T> void Table::aggregate(QueryStateBase&, ColKey) const`
///
/// # Safety
/// `state` must be a constructed `QueryStateBase` for the values of the column, and `kind` the
/// type of its arrays.
pub(crate) unsafe fn aggregate(t: &Table, state: *mut u8, col_key: i64, kind: AggLeaf) {
    type Match = unsafe extern "C-unwind" fn(*mut u8, usize) -> bool;
    let state = state.cast::<QueryState<()>>();
    let match_all = |leaf: &leaf::Leaf, cluster: &Cluster| {
        // SAFETY: same contract. The slot is that of `bool match(size_t)`, which takes the index
        // of an element of the source column.
        unsafe {
            cluster.init_leaf(col_key, leaf.payload); // Throws
            (*state).key_offset = cluster.offset();
            (*state).key_values = cluster.key_array();
            (*state).source_column = leaf.payload;
            let r#match = vtable_fn::<Match>(state.cast(), L::QueryStateBase_match_VSLOT);
            for ndx in 0..kind.len(leaf) {
                if !r#match(state.cast(), ndx) {
                    break;
                }
            }
        }
        Step::Next
    };
    // SAFETY: the allocator is that of the table.
    unsafe {
        leaf::with_leaf(LeafClass::Cluster(kind.kind()), t.allocator(), |leaf| {
            t.clusters.traverse(|cluster| match_all(leaf, cluster)); // Throws
        })
    }
}

macro_rules! aggregate_export {
    ($name:ident, $type:literal, $kind:expr) => {
        /// `aggregate<T>`
        ///
        /// # Safety
        /// `state` must be a constructed `QueryStateBase` for values of this type, which must be
        /// that of the column.
        #[export_name = concat!("_ZNK5realm5Table9aggregateI", $type, "EEvRNS_14QueryStateBaseENS_6ColKeyE")]
        pub unsafe extern "C-unwind" fn $name(t: &Table, state: *mut u8, col_key: i64) {
            // SAFETY: same contract.
            unsafe { aggregate(t, state, col_key, $kind) } // Throws
        }
    };
}
aggregate_export!(aggregate_int, "l", AggLeaf::Int);
aggregate_export!(aggregate_opt_int, "St8optionalIlE", AggLeaf::IntNull);
aggregate_export!(aggregate_float, "f", AggLeaf::Float);
aggregate_export!(aggregate_double, "d", AggLeaf::Double);
aggregate_export!(aggregate_decimal, "NS_10Decimal128E", AggLeaf::Decimal);
aggregate_export!(aggregate_mixed, "NS_5MixedE", AggLeaf::Mixed);
aggregate_export!(aggregate_timestamp, "NS_9TimestampE", AggLeaf::Timestamp);

// ---------------------------------------------------------------------------
// AggregateHelper
// ---------------------------------------------------------------------------

/// The result of a sum.
#[derive(Clone, Copy)]
enum Total {
    Int(i64),
    Double(f64),
    Decimal(Decimal128),
}

fn is_nullable(col_key: i64) -> bool {
    col_attrs(col_key) & ATTR_NULLABLE != 0
}

/// Whether the column has a value for each object. Throws if the table does not have the column.
pub(crate) fn is_scalar(t: &Table, col_key: i64) -> bool {
    t.check_column(col_key); // Throws
    col_attrs(col_key) & ATTR_COLLECTION == 0
}

/// `QueryStateSum<T> state; aggregate<T>(state, column)`: the sum and the number of values in it,
/// if the column is of a type that has a sum.
fn run_sum(col_key: i64, pass: impl Pass) -> Option<(Total, usize)> {
    // SAFETY: each class has a sum of this type.
    unsafe {
        let double = |vtable, leaf, pass| {
            let (sum, _) = collect(vtable, Sum { result: 0.0, count: 0 }, leaf, pass); // Throws
            (Total::Double(sum.result), sum.count)
        };
        let decimal = |vtable, leaf, pass| {
            let (sum, _) = collect(vtable, Sum { result: Decimal128::new(), count: 0 }, leaf, pass); // Throws
            (Total::Decimal(sum.result), sum.count)
        };
        Some(match col_type(col_key) {
            COL_TYPE_INT => {
                let leaf = if is_nullable(col_key) { AggLeaf::IntNull } else { AggLeaf::Int };
                let (sum, _) = collect(&raw const QS_SUM_INT, Sum { result: 0, count: 0 }, leaf, pass); // Throws
                (Total::Int(sum.result), sum.count)
            }
            COL_TYPE_FLOAT => double(&raw const QS_SUM_FLOAT, AggLeaf::Float, pass),
            COL_TYPE_DOUBLE => double(&raw const QS_SUM_DOUBLE, AggLeaf::Double, pass),
            COL_TYPE_DECIMAL => decimal(&raw const QS_SUM_DECIMAL, AggLeaf::Decimal, pass),
            COL_TYPE_MIXED => decimal(&raw const QS_SUM_MIXED, AggLeaf::Mixed, pass),
            _ => return None,
        })
    }
}

/// `AggregateHelper<Target>::sum(table, target, column)`, where `pass` goes over the target.
pub(crate) fn helper_sum(t: &Table, col_key: i64, pass: impl Pass) -> OptMixed {
    if !is_scalar(t, col_key) {
        return None.into();
    }
    let sum = run_sum(col_key, pass).map(|(total, _)| match total {
        Total::Int(sum) => Mixed::from_int(sum),
        Total::Double(sum) => mixed_double(sum),
        Total::Decimal(sum) => mixed_decimal(&sum),
    });
    sum.into()
}

/// `AggregateHelper<Target>::avg(table, target, column, value_count)`
pub(crate) fn helper_avg(t: &Table, col_key: i64, value_count: Option<&mut usize>, pass: impl Pass) -> OptMixed {
    if !is_scalar(t, col_key) {
        return None.into();
    }
    let average = run_sum(col_key, pass).map(|(total, count)| {
        if let Some(value_count) = value_count {
            *value_count = count;
        }
        match total {
            _ if count == 0 => Mixed::NULL,
            Total::Int(sum) => mixed_double(sum as f64 / count as f64),
            Total::Double(sum) => mixed_double(sum / count as f64),
            Total::Decimal(sum) => mixed_decimal(&div_usize(&sum, count)),
        }
    });
    average.into()
}

/// Which of the values an aggregate looks for.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Extreme {
    Min,
    Max,
}

/// `AggregateHelper<Target>::minmax<QueryState>(table, target, column, return_ndx)`
pub(crate) fn helper_minmax(
    t: &Table,
    col_key: i64,
    return_ndx: Option<&mut i64>,
    extreme: Extreme,
    pass: impl Pass,
) -> OptMixed {
    /// Runs `pass` with a state of this class.
    ///
    /// # Safety
    /// As for [`collect`].
    unsafe fn run<T: Copy>(
        vtable: *const [*const u8; 0],
        zero: T,
        leaf: AggLeaf,
        pass: impl Pass,
        to_mixed: fn(&T) -> Mixed,
    ) -> (Mixed, i64) {
        // SAFETY: same contract.
        let (best, key) = unsafe { collect(vtable, Best { value: zero, engaged: false }, leaf, pass) }; // Throws
        (if best.engaged { to_mixed(&best.value) } else { Mixed::NULL }, key)
    }

    if !is_scalar(t, col_key) {
        return None.into();
    }
    let pick = |min, max| if extreme == Extreme::Max { max } else { min };
    // SAFETY: each class has an optional value of this type.
    let (best, key) = unsafe {
        match col_type(col_key) {
            COL_TYPE_INT => {
                let leaf = if is_nullable(col_key) { AggLeaf::IntNull } else { AggLeaf::Int };
                let vtable = pick(&raw const QS_MIN_INT, &raw const QS_MAX_INT);
                run(vtable, 0, leaf, pass, |value| Mixed::from_int(*value)) // Throws
            }
            COL_TYPE_FLOAT => {
                let vtable = pick(&raw const QS_MIN_FLOAT, &raw const QS_MAX_FLOAT);
                run(vtable, 0.0, AggLeaf::Float, pass, |value| mixed_float(*value)) // Throws
            }
            COL_TYPE_DOUBLE => {
                let vtable = pick(&raw const QS_MIN_DOUBLE, &raw const QS_MAX_DOUBLE);
                run(vtable, 0.0, AggLeaf::Double, pass, |value| mixed_double(*value)) // Throws
            }
            COL_TYPE_DECIMAL => {
                let vtable = pick(&raw const QS_MIN_DECIMAL, &raw const QS_MAX_DECIMAL);
                run(vtable, Decimal128 { w: [0; 2] }, AggLeaf::Decimal, pass, mixed_decimal) // Throws
            }
            COL_TYPE_TIMESTAMP => {
                let vtable = pick(&raw const QS_MIN_TIMESTAMP, &raw const QS_MAX_TIMESTAMP);
                let zero = Timestamp { seconds: 0, nanoseconds: 0, is_null: false };
                run(vtable, zero, AggLeaf::Timestamp, pass, mixed_timestamp) // Throws
            }
            COL_TYPE_MIXED => {
                let vtable = pick(&raw const QS_MIN_MIXED, &raw const QS_MAX_MIXED);
                run(vtable, Mixed::NULL, AggLeaf::Mixed, pass, |value| *value) // Throws
            }
            _ => return None.into(),
        }
    };
    if let Some(return_ndx) = return_ndx {
        *return_ndx = key;
    }
    Some(best).into()
}

/// A pass over the objects of a table.
fn over_table(t: &Table, col_key: i64) -> impl Pass + '_ {
    // SAFETY: the helpers make the state and the type of the array from that of the column.
    move |state, leaf| unsafe { aggregate(t, state, col_key, leaf) } // Throws
}

/// `std::optional<Mixed> Table::sum(ColKey) const`
#[export_name = "_ZNK5realm5Table3sumENS_6ColKeyE"]
pub extern "C-unwind" fn sum(t: &Table, col_key: i64) -> OptMixed {
    helper_sum(t, col_key, over_table(t, col_key)) // Throws
}

/// `std::optional<Mixed> Table::avg(ColKey, size_t*) const`
#[export_name = "_ZNK5realm5Table3avgENS_6ColKeyEPm"]
pub extern "C-unwind" fn avg(t: &Table, col_key: i64, value_count: Option<&mut usize>) -> OptMixed {
    helper_avg(t, col_key, value_count, over_table(t, col_key)) // Throws
}

/// `std::optional<Mixed> AggregateHelper<Table>::minmax<QueryStateMin>(...)`. The target is the
/// table.
#[export_name = "_ZN5realm15AggregateHelperINS_5TableEE6minmaxINS_13QueryStateMinEEESt8optionalINS_5MixedEERKS1_S9_NS_6ColKeyEPNS_6ObjKeyE"]
pub extern "C-unwind" fn minmax_min(
    t: &Table,
    _target: &Table,
    col_key: i64,
    return_ndx: Option<&mut i64>,
) -> OptMixed {
    helper_minmax(t, col_key, return_ndx, Extreme::Min, over_table(t, col_key)) // Throws
}

/// `std::optional<Mixed> AggregateHelper<Table>::minmax<QueryStateMax>(...)`
#[export_name = "_ZN5realm15AggregateHelperINS_5TableEE6minmaxINS_13QueryStateMaxEEESt8optionalINS_5MixedEERKS1_S9_NS_6ColKeyEPNS_6ObjKeyE"]
pub extern "C-unwind" fn minmax_max(
    t: &Table,
    _target: &Table,
    col_key: i64,
    return_ndx: Option<&mut i64>,
) -> OptMixed {
    helper_minmax(t, col_key, return_ndx, Extreme::Max, over_table(t, col_key)) // Throws
}

/// `std::optional<Mixed> Table::min(ColKey, ObjKey*) const`
#[export_name = "_ZNK5realm5Table3minENS_6ColKeyEPNS_6ObjKeyE"]
pub extern "C-unwind" fn min(t: &Table, col_key: i64, return_ndx: Option<&mut i64>) -> OptMixed {
    minmax_min(t, t, col_key, return_ndx) // Throws
}

/// `std::optional<Mixed> Table::max(ColKey, ObjKey*) const`
#[export_name = "_ZNK5realm5Table3maxENS_6ColKeyEPNS_6ObjKeyE"]
pub extern "C-unwind" fn max(t: &Table, col_key: i64, return_ndx: Option<&mut i64>) -> OptMixed {
    minmax_max(t, t, col_key, return_ndx) // Throws
}
