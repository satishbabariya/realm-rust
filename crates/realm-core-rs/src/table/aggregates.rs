//! `Table::aggregate<T>` and `AggregateHelper<Table>` (sum, avg, min, max).
//!
//! The query states (`QueryStateSum<T>`, `QueryStateMin<T>`, `QueryStateMax<T>`)
//! are C++ objects whose `match` overrides live in other objects; here they
//! are laid out on the stack exactly as the inline constructors leave them
//! and handed to `match` through their vtables.

#![allow(unsafe_op_in_unsafe_fn)]
#![allow(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::raw::*;
use super::*;
use crate::abi::decimal::Decimal128;
use crate::array_mixed::Mixed;
use crate::cluster::cluster_init_leaf;
use crate::cluster::leaf::{Kind, LeafBuf};
use crate::cluster_tree::tree_traverse;

// QueryStateBase layout.
const QS_MINMAX_KEY: usize = L::QueryStateFindFirst_m_minmax_key;
const QS_KEY_OFFSET: usize = L::QueryStateFindFirst_m_key_offset;
const QS_KEY_VALUES: usize = L::QueryStateFindFirst_m_key_values;
const QS_MATCH_COUNT: usize = L::QueryStateFindFirst_m_match_count;
const QS_LIMIT: usize = L::QueryStateFindFirst_m_limit;
const QS_SOURCE_COLUMN: usize = L::QueryStateFindFirst_m_source_column;
/// The derived state (`aggregate_operations::Sum/Minimum/Maximum<T>`).
const QS_STATE: usize = L::QueryStateFindFirst_m_state;
const VS_QS_MATCH: usize = L::QueryStateBase_match_VSLOT;
const _: () = assert!(QS_MINMAX_KEY == 8 && QS_KEY_OFFSET == 16 && QS_KEY_VALUES == 24 && QS_MATCH_COUNT == 32);
const _: () = assert!(QS_LIMIT == 40 && QS_SOURCE_COLUMN == 48 && QS_STATE == 56 && VS_QS_MATCH == 0x18);

const CLUSTER_KEYS: usize = 0x78;
const CLUSTER_OFFSET: usize = 0xb8;

// DataType values the switches dispatch on.
const TYPE_INT: i32 = 0;
const TYPE_MIXED: i32 = 6;
const TYPE_TIMESTAMP: i32 = 8;
const TYPE_FLOAT: i32 = 9;
const TYPE_DOUBLE: i32 = 10;
const TYPE_DECIMAL: i32 = 11;

const NULL_FLOAT_BITS: u32 = 0x7fc0_00aa;
const NULL_DOUBLE_BITS: u64 = 0x7ff8_0000_0000_00aa;

#[allow(improper_ctypes)]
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

/// `std::optional<Mixed>` (sret): the Mixed, then the engaged flag at 0x18.
#[repr(C)]
pub(crate) struct OptMixed {
    pub(crate) value: Mixed,
    pub(crate) engaged: bool,
    _pad: [u8; 7],
}
const _: () = assert!(core::mem::size_of::<OptMixed>() == 32);

unsafe fn set_opt(ret: *mut OptMixed, m: Option<Mixed>) -> *mut OptMixed {
    match m {
        Some(v) => {
            (*ret).value = v;
            (*ret).engaged = true;
        }
        None => (*ret).engaged = false,
    }
    ret
}

pub(crate) fn mixed_int(v: i64) -> Mixed {
    Mixed { m_type: (TYPE_INT + 1) as u32, _pad: 0, w: [v as u64, 0] }
}
/// `Mixed(double)`
pub(crate) fn mixed_double(v: f64) -> Mixed {
    if v.to_bits() == NULL_DOUBLE_BITS {
        Mixed::NULL
    } else {
        Mixed { m_type: (TYPE_DOUBLE + 1) as u32, _pad: 0, w: [v.to_bits(), 0] }
    }
}
/// `Mixed(float)`
pub(crate) fn mixed_float(v: f32) -> Mixed {
    if v.to_bits() == NULL_FLOAT_BITS {
        Mixed::NULL
    } else {
        Mixed { m_type: (TYPE_FLOAT + 1) as u32, _pad: 0, w: [v.to_bits() as u64, 0] }
    }
}
/// `Mixed(Decimal128)`
pub(crate) unsafe fn mixed_decimal(d: &Decimal128) -> Mixed {
    if crate::decimal128::is_null(d) {
        Mixed::NULL
    } else {
        Mixed { m_type: (TYPE_DECIMAL + 1) as u32, _pad: 0, w: d.w }
    }
}
/// `Mixed(Timestamp)`: `{seconds, nanoseconds, is_null}`.
pub(crate) unsafe fn mixed_timestamp(p: *const u8) -> Mixed {
    if rd::<u8>(p, 12) != 0 {
        Mixed::NULL
    } else {
        Mixed { m_type: (TYPE_TIMESTAMP + 1) as u32, _pad: 0, w: [rd(p, 0), rd::<u32>(p, 8) as u64] }
    }
}

/// A `QueryState*<T>` on the stack, as its inline constructor leaves it.
#[repr(C, align(16))]
struct QueryState([u64; 12]);
// Room for the largest instantiation's m_state (QueryStateSum<Decimal128>).
const _: () = assert!(core::mem::size_of::<QueryState>() == 96 && QS_STATE + 32 <= 96);
impl QueryState {
    unsafe fn new(vtable: *const [*const u8; 0]) -> QueryState {
        let mut s = QueryState([0; 12]);
        let p = s.p();
        wr(p, 0, (vtable as *const u8).add(16));
        wr::<i64>(p, QS_MINMAX_KEY, -1);
        wr::<u64>(p, QS_LIMIT, u64::MAX);
        s
    }
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}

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

struct AggCtx {
    kind: AggLeaf,
    leaf: *mut u8,
    payload: *mut u8,
    col: i64,
    st: *mut u8,
}

unsafe extern "C-unwind" fn agg_cb(obj: *mut u8, cluster: *const u8) -> i32 {
    let c = &*(obj as *const AggCtx);
    cluster_init_leaf(cluster, c.col, c.payload);
    let st = c.st;
    wr::<u64>(st, QS_KEY_OFFSET, rd(cluster, CLUSTER_OFFSET));
    let keys = cluster.add(CLUSTER_KEYS);
    wr::<*const u8>(st, QS_KEY_VALUES, if ArrayPtr(keys.cast_mut()).is_attached() { keys } else { core::ptr::null() });
    wr::<*mut u8>(st, QS_SOURCE_COLUMN, c.payload);
    let sz = leaf_size(c.kind, c.leaf);
    let m: unsafe extern "C-unwind" fn(*mut u8, usize) -> bool = vslot(st, VS_QS_MATCH);
    let mut i = 0;
    while i < sz {
        let cont = m(st, i);
        i += 1;
        if !cont {
            break;
        }
    }
    0
}

/// `leaf.size()` of each leaf type: `ArrayIntNull` hides its null slot,
/// `ArrayTimestamp` and `ArrayMixed` count their seconds / composite arrays
/// (their own top array only holds the sub-array refs).
unsafe fn leaf_size(kind: AggLeaf, leaf: *mut u8) -> usize {
    match kind {
        AggLeaf::Int | AggLeaf::Float | AggLeaf::Double => ArrayPtr(leaf).size(),
        AggLeaf::IntNull => ArrayPtr(leaf).size() - 1,
        AggLeaf::Decimal => ArrayPtr(leaf.add(8)).size(),
        AggLeaf::Timestamp => ArrayPtr(leaf.add(L::ArrayTimestamp_m_seconds)).size() - 1,
        AggLeaf::Mixed => ArrayPtr(leaf.add(L::ArrayMixed_m_composite)).size(),
    }
}

/// `LeafType leaf(table->get_alloc())` for `kind`, handed to `f` as
/// (leaf, its `ArrayPayload` base), then `~LeafType`.
pub(crate) unsafe fn with_leaf(t: *const u8, kind: AggLeaf, f: impl FnOnce(*mut u8, *mut u8)) {
    let mut buf = LeafBuf::new();
    let k = match kind {
        AggLeaf::Int => Kind::Int,
        AggLeaf::IntNull => Kind::IntNull,
        AggLeaf::Float => Kind::Float,
        AggLeaf::Double => Kind::Double,
        AggLeaf::Decimal => Kind::Decimal,
        AggLeaf::Mixed => Kind::Mixed,
        AggLeaf::Timestamp => Kind::Timestamp,
    };
    let leaf = buf.construct(k, t);
    let payload = match kind {
        AggLeaf::Int | AggLeaf::IntNull => leaf.p.add(L::Array_SIZE),
        AggLeaf::Float | AggLeaf::Double => leaf.p.add(L::Node_SIZE),
        _ => leaf.p,
    };
    f(leaf.p, payload);
    // ~LeafType: the Array/Node-derived leaves end in ~ArrayPayload; the
    // others are destroyed by `buf`.
    match kind {
        AggLeaf::Int | AggLeaf::IntNull | AggLeaf::Float | AggLeaf::Double => array_payload_d2(payload),
        _ => {}
    }
}

/// `template <typename T> void Table::aggregate(QueryStateBase&, ColKey) const`
pub(crate) unsafe fn aggregate(t: *const u8, st: *mut u8, col: i64, kind: AggLeaf) {
    with_leaf(t, kind, |leaf, payload| {
        let mut ctx = AggCtx { kind, leaf, payload, col, st };
        tree_traverse(t.add(CLUSTERS), (&raw mut ctx).cast(), agg_cb as *const ());
    });
}

/// The `aggregate<T>(st, col)` of an `AggregateHelper` target: `Table` or
/// `Query` (the first argument is the target).
pub(crate) type AggFn = unsafe fn(*const u8, *mut u8, i64, AggLeaf);

macro_rules! aggregate_export {
    ($name:ident, $sym:literal, $kind:expr) => {
        #[export_name = $sym]
        pub unsafe extern "C-unwind" fn $name(t: *const u8, st: *mut u8, col: i64) {
            aggregate(t, st, col, $kind)
        }
    };
}
aggregate_export!(aggregate_int, "_ZNK5realm5Table9aggregateIlEEvRNS_14QueryStateBaseENS_6ColKeyE", AggLeaf::Int);
aggregate_export!(aggregate_opt_int, "_ZNK5realm5Table9aggregateISt8optionalIlEEEvRNS_14QueryStateBaseENS_6ColKeyE", AggLeaf::IntNull);
aggregate_export!(aggregate_float, "_ZNK5realm5Table9aggregateIfEEvRNS_14QueryStateBaseENS_6ColKeyE", AggLeaf::Float);
aggregate_export!(aggregate_double, "_ZNK5realm5Table9aggregateIdEEvRNS_14QueryStateBaseENS_6ColKeyE", AggLeaf::Double);
aggregate_export!(aggregate_decimal, "_ZNK5realm5Table9aggregateINS_10Decimal128EEEvRNS_14QueryStateBaseENS_6ColKeyE", AggLeaf::Decimal);
aggregate_export!(aggregate_mixed, "_ZNK5realm5Table9aggregateINS_5MixedEEEvRNS_14QueryStateBaseENS_6ColKeyE", AggLeaf::Mixed);
aggregate_export!(aggregate_timestamp, "_ZNK5realm5Table9aggregateINS_9TimestampEEEvRNS_14QueryStateBaseENS_6ColKeyE", AggLeaf::Timestamp);

/// `Decimal128()` into the state's `m_result` (Sum<Decimal128>/Sum<Mixed>).
unsafe fn init_decimal_sum(st: &mut QueryState) {
    st.p().add(QS_STATE).cast::<crate::abi::decimal::Decimal128>().write(crate::abi::decimal::Decimal128::new());
}

/// The Sum state's (`result`, `count`) for each element type.
enum SumOut {
    Int(i64, usize),
    Double(f64, usize),
    Decimal(Decimal128, usize),
}

/// `QueryStateSum<RemoveOptional<T>> st; target.aggregate<T>(st, col)`
unsafe fn run_sum(target: *const u8, agg: AggFn, col: i64, ty: i32) -> Option<SumOut> {
    let nullable = col_attrs(col) & ATTR_NULLABLE != 0;
    Some(match ty {
        TYPE_INT => {
            let mut st = QueryState::new(&raw const QS_SUM_INT);
            agg(target, st.p(), col, if nullable { AggLeaf::IntNull } else { AggLeaf::Int });
            SumOut::Int(rd(st.p(), QS_STATE), rd(st.p(), QS_STATE + 8))
        }
        TYPE_FLOAT | TYPE_DOUBLE => {
            let float = ty == TYPE_FLOAT;
            let mut st = QueryState::new(if float { &raw const QS_SUM_FLOAT } else { &raw const QS_SUM_DOUBLE });
            agg(target, st.p(), col, if float { AggLeaf::Float } else { AggLeaf::Double });
            SumOut::Double(rd(st.p(), QS_STATE), rd(st.p(), QS_STATE + 8))
        }
        TYPE_DECIMAL | TYPE_MIXED => {
            let dec = ty == TYPE_DECIMAL;
            let mut st = QueryState::new(if dec { &raw const QS_SUM_DECIMAL } else { &raw const QS_SUM_MIXED });
            init_decimal_sum(&mut st);
            agg(target, st.p(), col, if dec { AggLeaf::Decimal } else { AggLeaf::Mixed });
            SumOut::Decimal(rd(st.p(), QS_STATE), rd(st.p(), QS_STATE + 16))
        }
        _ => return None,
    })
}

/// `std::optional<Mixed> Table::sum(ColKey) const`
#[export_name = "_ZNK5realm5Table3sumENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn sum(ret: *mut OptMixed, t: *const u8, col: i64) -> *mut OptMixed {
    helper_sum(ret, t, t, aggregate, col)
}
/// `AggregateHelper<Target>::sum(table, target, col)`
pub(crate) unsafe fn helper_sum(ret: *mut OptMixed, t: *const u8, target: *const u8, agg: AggFn, col: i64) -> *mut OptMixed {
    check_column(t, col);
    if col_attrs(col) & ATTR_COLLECTION != 0 {
        return set_opt(ret, None);
    }
    let r = run_sum(target, agg, col, col_type(col)).map(|s| match s {
        SumOut::Int(v, _) => mixed_int(v),
        SumOut::Double(v, _) => mixed_double(v),
        SumOut::Decimal(d, _) => mixed_decimal(&d),
    });
    set_opt(ret, r)
}

/// `std::optional<Mixed> Table::avg(ColKey, size_t*) const`
#[export_name = "_ZNK5realm5Table3avgENS_6ColKeyEPm"]
pub unsafe extern "C-unwind" fn avg(ret: *mut OptMixed, t: *const u8, col: i64, value_count: *mut usize) -> *mut OptMixed {
    helper_avg(ret, t, t, aggregate, col, value_count)
}
/// `AggregateHelper<Target>::avg(table, target, col, value_count)`
pub(crate) unsafe fn helper_avg(ret: *mut OptMixed, t: *const u8, target: *const u8, agg: AggFn, col: i64, value_count: *mut usize) -> *mut OptMixed {
    check_column(t, col);
    if col_attrs(col) & ATTR_COLLECTION != 0 {
        return set_opt(ret, None);
    }
    let r = run_sum(target, agg, col, col_type(col)).map(|s| {
        let count = match s {
            SumOut::Int(_, c) | SumOut::Double(_, c) | SumOut::Decimal(_, c) => c,
        };
        if !value_count.is_null() {
            *value_count = count;
        }
        if count == 0 {
            return Mixed::NULL;
        }
        match s {
            SumOut::Int(v, c) => mixed_double(v as f64 / c as f64),
            SumOut::Double(v, c) => mixed_double(v / c as f64),
            SumOut::Decimal(d, c) => mixed_decimal(&crate::decimal128::div_usize(&d, c)),
        }
    });
    set_opt(ret, r)
}

/// `AggregateHelper<Table>::minmax<QueryState>(table, target, col, return_ndx)`
pub(crate) unsafe fn helper_minmax(ret: *mut OptMixed, t: *const u8, target: *const u8, agg: AggFn, col: i64, return_ndx: *mut i64, max: bool) -> *mut OptMixed {
    check_column(t, col);
    if col_attrs(col) & ATTR_COLLECTION != 0 {
        return set_opt(ret, None);
    }
    let ty = col_type(col);
    let (vt, kind) = match ty {
        TYPE_INT => (
            if max { &raw const QS_MAX_INT } else { &raw const QS_MIN_INT },
            if col_attrs(col) & ATTR_NULLABLE != 0 { AggLeaf::IntNull } else { AggLeaf::Int },
        ),
        TYPE_FLOAT => (if max { &raw const QS_MAX_FLOAT } else { &raw const QS_MIN_FLOAT }, AggLeaf::Float),
        TYPE_DOUBLE => (if max { &raw const QS_MAX_DOUBLE } else { &raw const QS_MIN_DOUBLE }, AggLeaf::Double),
        TYPE_DECIMAL => (if max { &raw const QS_MAX_DECIMAL } else { &raw const QS_MIN_DECIMAL }, AggLeaf::Decimal),
        TYPE_TIMESTAMP => (if max { &raw const QS_MAX_TIMESTAMP } else { &raw const QS_MIN_TIMESTAMP }, AggLeaf::Timestamp),
        TYPE_MIXED => (if max { &raw const QS_MAX_MIXED } else { &raw const QS_MIN_MIXED }, AggLeaf::Mixed),
        _ => return set_opt(ret, None),
    };
    let mut st = QueryState::new(vt);
    agg(target, st.p(), col, kind);
    let p = st.p();
    if !return_ndx.is_null() {
        *return_ndx = rd(p, QS_MINMAX_KEY);
    }
    let s = p.add(QS_STATE);
    // `m_state.is_null() ? Mixed() : m_state.result()`: util::Optional<T>
    // with the engaged flag right after the value.
    let r = match kind {
        AggLeaf::Int | AggLeaf::IntNull => {
            if rd::<u8>(s, 8) != 0 { mixed_int(rd(s, 0)) } else { Mixed::NULL }
        }
        AggLeaf::Float => {
            if rd::<u8>(s, 4) != 0 { mixed_float(rd(s, 0)) } else { Mixed::NULL }
        }
        AggLeaf::Double => {
            if rd::<u8>(s, 8) != 0 { mixed_double(rd(s, 0)) } else { Mixed::NULL }
        }
        AggLeaf::Decimal => {
            if rd::<u8>(s, 16) != 0 { mixed_decimal(&*(s as *const Decimal128)) } else { Mixed::NULL }
        }
        AggLeaf::Timestamp => {
            if rd::<u8>(s, 16) != 0 { mixed_timestamp(s) } else { Mixed::NULL }
        }
        AggLeaf::Mixed => {
            if rd::<u8>(s, 24) != 0 { rd(s, 0) } else { Mixed::NULL }
        }
    };
    set_opt(ret, Some(r))
}

/// `std::optional<Mixed> AggregateHelper<Table>::minmax<QueryStateMin>(...)`
#[export_name = "_ZN5realm15AggregateHelperINS_5TableEE6minmaxINS_13QueryStateMinEEESt8optionalINS_5MixedEERKS1_S9_NS_6ColKeyEPNS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn minmax_min(ret: *mut OptMixed, t: *const u8, _target: *const u8, col: i64, return_ndx: *mut i64) -> *mut OptMixed {
    helper_minmax(ret, t, t, aggregate, col, return_ndx, false)
}
/// `std::optional<Mixed> AggregateHelper<Table>::minmax<QueryStateMax>(...)`
#[export_name = "_ZN5realm15AggregateHelperINS_5TableEE6minmaxINS_13QueryStateMaxEEESt8optionalINS_5MixedEERKS1_S9_NS_6ColKeyEPNS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn minmax_max(ret: *mut OptMixed, t: *const u8, _target: *const u8, col: i64, return_ndx: *mut i64) -> *mut OptMixed {
    helper_minmax(ret, t, t, aggregate, col, return_ndx, true)
}

/// `std::optional<Mixed> Table::min(ColKey, ObjKey*) const`
#[export_name = "_ZNK5realm5Table3minENS_6ColKeyEPNS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn min(ret: *mut OptMixed, t: *const u8, col: i64, return_ndx: *mut i64) -> *mut OptMixed {
    minmax_min(ret, t, t, col, return_ndx)
}
/// `std::optional<Mixed> Table::max(ColKey, ObjKey*) const`
#[export_name = "_ZNK5realm5Table3maxENS_6ColKeyEPNS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn max(ret: *mut OptMixed, t: *const u8, col: i64, return_ndx: *mut i64) -> *mut OptMixed {
    minmax_max(ret, t, t, col, return_ndx)
}
