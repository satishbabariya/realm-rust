//! `Query`'s condition builders and the anonymous-namespace
//! `make_condition_node<Cond>(table, column, value)` dispatcher (`query.cpp`).
//!
//! C++ picks the node through overload resolution on
//! `MakeConditionNode<Node>::make(ColKey, T)`: a non-template overload wins
//! only on an exact type match, anything else hits the catch-all template that
//! throws `LogicError(TypeMismatch, "Could not build query")`. The table below
//! spells out the combinations that resolve to a node; everything else throws
//! after `check_column`, as in the oracle.

use crate::table::Table;
use super::exports::*;
use super::inline::{rd, wr};
use super::leaf::{LDouble, LFloat, LInt, LIntNull, LObjectId, LTimestamp, LUuid};
use super::node::{
    bn_construct, bo_construct, bt_construct, dn_construct, fb_construct, fd_construct, in_construct, ts_construct, BetweenLeaf, FixedLeaf, IntLeaf, Vt,
    BN_SIZE, BO_SIZE, DN_SIZE, FD_SIZE, TS_SIZE,
};
use super::q::*;
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::array_string_short::StringData;
use crate::array_timestamp::Timestamp;
use crate::cxx::operator_new;
use crate::query_engine::{CxxVec, HeapGuard};
use crate::table_ref::TableRefRepr;

use super::cond::Fixed;
use super::hset::OptI64;
use super::links_to::{links_to_node_base_c2, lt_construct_vt, LT_SIZE};
use super::mixed_node::{mn_construct, MN_SIZE};
use super::strings::{sc_construct, si_construct, sn_construct, SC_SIZE, SI_SIZE, SN_SIZE};
use crate::exceptions::logic_error_c1 as logic_error_ctor;
use crate::query_engine::expression_node_c1;
use crate::query_engine::strings::string_node_equal_c1 as string_node_equal_list_c1;
use crate::query_expression::link_map::link_map_copy_c1 as link_map_copy;
use crate::table::index::get_string_index as table_get_string_index;
use crate::query_engine::strings::string_node_fulltext_c1;
use crate::table::columns::get_link_target as table_get_link_target;

extern "C" {
    #[link_name = "_ZTIN5realm10LogicErrorE"]
    static TYPEINFO_LOGIC_ERROR: u8;
    #[link_name = "_ZN5realm10LogicErrorD1Ev"]
    fn logic_error_dtor(this: *mut u8);
    #[link_name = "_ZTVN5realm15FalseExpressionE"]
    static FALSE_EXPRESSION_VTABLE: [usize; 0];
}

/// `IntegerNode<ArrayInteger, Greater>` / `<..., Less>`: no member of theirs
/// is exported by this unit's generated table; only the vtables are named.
pub(crate) struct VtIntGreater;
impl Vt for VtIntGreater {
    fn vt() -> *const u8 {
        extern "C" {
            #[link_name = "_ZTVN5realm11IntegerNodeINS_12ArrayIntegerENS_7GreaterEEE"]
            static V: [usize; 0];
        }
        (&raw const V).cast::<u8>().wrapping_add(16)
    }
}
pub(crate) struct VtIntLess;
impl Vt for VtIntLess {
    fn vt() -> *const u8 {
        extern "C" {
            #[link_name = "_ZTVN5realm11IntegerNodeINS_12ArrayIntegerENS_4LessEEE"]
            static V: [usize; 0];
        }
        (&raw const V).cast::<u8>().wrapping_add(16)
    }
}

const FALSE_EXPRESSION_SIZE: usize = 8;
const LINK_MAP_SIZE: usize = L::LinkMap_SIZE;
const FULLTEXT_SIZE: usize = L::StringNodeFulltext_SIZE;
const LM_TABLES: usize = L::LinkMap_m_tables;
/// `SearchIndex::m_is_fulltext` (`is_fulltext_index()`).
const SEARCH_INDEX_IS_FULLTEXT: usize = 0x18;
const ERROR_TYPE_MISMATCH: i32 = 3001;

// ColKey decoding (as the oracle does it: `(key >> 16) & 0x3f`, attribute bits).
const COL_ATTR_NULLABLE: i64 = 0x400_0000;
const COL_INT: i64 = 0;
const COL_BOOL: i64 = 1;
const COL_STRING: i64 = 2;
const COL_BINARY: i64 = 4;
const COL_MIXED: i64 = 6;
const COL_TIMESTAMP: i64 = 8;
const COL_FLOAT: i64 = 9;
const COL_DOUBLE: i64 = 10;
const COL_DECIMAL: i64 = 11;
const COL_LINK: i64 = 12;
const COL_OBJECT_ID: i64 = 15;
const COL_UUID: i64 = 17;

// Mixed::m_type is the DataType plus one (0 = null).
const MT_INT: u32 = 1;
const MT_BOOL: u32 = 2;
const MT_STRING: u32 = 3;
const MT_BINARY: u32 = 5;
const MT_TIMESTAMP: u32 = 9;
const MT_FLOAT: u32 = 10;
const MT_DOUBLE: u32 = 11;
const MT_DECIMAL: u32 = 12;
const MT_LINK: u32 = 13;
const MT_OBJECT_ID: u32 = 16;
const MT_TYPED_LINK: u32 = 17;
const MT_UUID: u32 = 18;
const NULL_KEY: i64 = -1;

#[inline]
fn col_type(col: i64) -> i64 {
    (col >> 16) & 0x3f
}
#[inline]
fn nullable(col: i64) -> bool {
    col & COL_ATTR_NULLABLE != 0
}

/// The condition template argument.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum C {
    Equal,
    NotEqual,
    Greater,
    Less,
    GreaterEqual,
    LessEqual,
    EqualIns,
    NotEqualIns,
    BeginsWith,
    BeginsWithIns,
    EndsWith,
    EndsWithIns,
    Contains,
    ContainsIns,
    Like,
    LikeIns,
}

/// The builder's value argument `T`.
#[derive(Clone, Copy)]
pub(crate) enum V {
    Int(i64),
    Bool(bool),
    Float(f32),
    Double(f64),
    Str(StringData),
    Bin(StringData),
    Ts(Timestamp),
    Dec(Decimal128),
    Oid([u8; 12]),
    Uuid([u8; 16]),
    Mixed(Mixed),
    Null,
}

/// `throw_type_mismatch_error()`
#[cold]
pub(crate) fn throw_type_mismatch() -> ! {
    let msg = b"Could not build query";
    let pe = crate::cxx::PendingException::new(L::LogicError_SIZE);
    // SAFETY: `pe` is storage for a `LogicError`; `msg` is a readable byte
    // range; the typeinfo and destructor match the constructed object.
    unsafe {
        logic_error_ctor(pe.ptr(), ERROR_TYPE_MISMATCH, msg.len(), msg.as_ptr());
        pe.throw(&raw const TYPEINFO_LOGIC_ERROR, logic_error_dtor)
    }
}

/// `new Node(args...)`: `operator new`, then the constructor; the block is
/// freed if the constructor throws.
#[inline]
pub(crate) fn new_node(size: usize, construct: impl FnOnce(*mut u8)) -> *mut u8 {
    // SAFETY: `operator new` has no preconditions (it throws on failure).
    let p = unsafe { operator_new(size) };
    let hg = HeapGuard(p, size);
    construct(p);
    core::mem::forget(hg);
    p
}

// --- Mixed(T) ----------------------------------------------------------------

const MIXED_NULL: Mixed = Mixed { m_type: 0, _pad: 0, w: [0, 0] };
fn mixed_of(m_type: u32, w0: u64, w1: u64) -> Mixed {
    Mixed { m_type, _pad: 0, w: [w0, w1] }
}
/// `Mixed(value)` for each builder argument type.
///
/// # Safety
/// A string or binary payload in `v` is a readable byte range; the `Mixed` borrows it.
unsafe fn to_mixed(v: V) -> Mixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        match v {
            V::Int(i) => mixed_of(MT_INT, i as u64, 0),
            V::Bool(b) => mixed_of(MT_BOOL, b as u64, 0),
            V::Float(f) => {
                if crate::obj::is_null_float_bits(f.to_bits()) {
                    MIXED_NULL
                } else {
                    mixed_of(MT_FLOAT, f.to_bits() as u64, 0)
                }
            }
            V::Double(d) => {
                if crate::obj::is_null_double_bits(d.to_bits()) {
                    MIXED_NULL
                } else {
                    mixed_of(MT_DOUBLE, d.to_bits(), 0)
                }
            }
            V::Str(s) => {
                if s.data.is_null() {
                    MIXED_NULL
                } else {
                    mixed_of(MT_STRING, s.data as u64, s.size as u64)
                }
            }
            V::Bin(s) => {
                if s.data.is_null() {
                    MIXED_NULL
                } else {
                    mixed_of(MT_BINARY, s.data as u64, s.size as u64)
                }
            }
            V::Ts(t) => {
                if t.is_null {
                    MIXED_NULL
                } else {
                    mixed_of(MT_TIMESTAMP, t.seconds as u64, t.nanoseconds as u32 as u64)
                }
            }
            V::Dec(d) => {
                if crate::decimal128::is_null(&d) {
                    MIXED_NULL
                } else {
                    mixed_of(MT_DECIMAL, d.w[0], d.w[1])
                }
            }
            V::Oid(b) => {
                let mut w = [0u64; 2];
                core::ptr::copy_nonoverlapping(b.as_ptr(), w.as_mut_ptr().cast::<u8>(), 12);
                mixed_of(MT_OBJECT_ID, w[0], w[1])
            }
            V::Uuid(b) => {
                let w: [u64; 2] = core::mem::transmute(b);
                mixed_of(MT_UUID, w[0], w[1])
            }
            V::Mixed(m) => m,
            V::Null => MIXED_NULL,
        }
    }
}
fn mixed_bytes<const N: usize>(m: &Mixed) -> [u8; N] {
    const { assert!(N <= 16) };
    let mut out = [0u8; N];
    // SAFETY: `m.w` holds 16 readable bytes and `N <= 16`; `out` has `N`.
    unsafe { core::ptr::copy_nonoverlapping(m.w.as_ptr().cast::<u8>(), out.as_mut_ptr(), N) };
    out
}
fn mixed_sd(m: &Mixed) -> StringData {
    StringData { data: m.w[0] as *const u8, size: m.w[1] as usize }
}
/// `Mixed::get<Timestamp>()`: `Timestamp(seconds, nanoseconds)`.
fn mixed_ts(m: &Mixed) -> Timestamp {
    Timestamp { seconds: m.w[0] as i64, nanoseconds: m.w[1] as u32 as i32, is_null: false }
}
fn null_timestamp() -> Timestamp {
    Timestamp { seconds: 0, nanoseconds: 0, is_null: true }
}

macro_rules! pick {
    ($c:expr; $($cv:ident => $e:expr),* $(,)?) => {
        match $c {
            $(C::$cv => $e,)*
            #[allow(unreachable_patterns)]
            _ => throw_type_mismatch(),
        }
    };
}

// --- the node families --------------------------------------------------------

/// # Safety
/// `col` is a column key of the value's type in a live table.
unsafe fn int_node(c: C, v: i64, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let base = <LInt as IntLeaf>::BASE_SIZE;
        let eq = <LInt as IntLeaf>::EQ_SIZE;
        pick!(c;
            Equal => new_node(eq, |p| in_construct::<LInt, Vt75, true>(p, v, col)),
            NotEqual => new_node(base, |p| in_construct::<LInt, Vt24, false>(p, v, col)),
            Greater => new_node(base, |p| in_construct::<LInt, VtIntGreater, false>(p, v, col)),
            Less => new_node(base, |p| in_construct::<LInt, VtIntLess, false>(p, v, col)),
        )
    }
}
/// # Safety
/// `col` is a column key of the value's type in a live table.
unsafe fn int_null_node(c: C, v: OptI64, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let base = <LIntNull as IntLeaf>::BASE_SIZE;
        let eq = <LIntNull as IntLeaf>::EQ_SIZE;
        pick!(c;
            Equal => new_node(eq, |p| in_construct::<LIntNull, Vt77, true>(p, v, col)),
            NotEqual => new_node(base, |p| in_construct::<LIntNull, Vt26, false>(p, v, col)),
            Greater => new_node(base, |p| in_construct::<LIntNull, Vt70, false>(p, v, col)),
            Less => new_node(base, |p| in_construct::<LIntNull, Vt106, false>(p, v, col)),
            GreaterEqual => new_node(base, |p| in_construct::<LIntNull, Vt117, false>(p, v, col)),
            LessEqual => new_node(base, |p| in_construct::<LIntNull, Vt131, false>(p, v, col)),
            EqualIns => new_node(base, |p| in_construct::<LIntNull, Vt83, false>(p, v, col)),
            NotEqualIns => new_node(base, |p| in_construct::<LIntNull, Vt44, false>(p, v, col)),
        )
    }
}
/// # Safety
/// `col` is a column key of the value's type in a live table.
unsafe fn bool_node(c: C, v: Option<bool>, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        pick!(c;
            Equal => new_node(BO_SIZE, |p| bo_construct::<Vt80>(p, v, col)),
            NotEqual => new_node(BO_SIZE, |p| bo_construct::<Vt32>(p, v, col)),
            Greater => new_node(BO_SIZE, |p| bo_construct::<Vt69>(p, v, col)),
            Less => new_node(BO_SIZE, |p| bo_construct::<Vt105>(p, v, col)),
            GreaterEqual => new_node(BO_SIZE, |p| bo_construct::<Vt116>(p, v, col)),
            LessEqual => new_node(BO_SIZE, |p| bo_construct::<Vt130>(p, v, col)),
            EqualIns => new_node(BO_SIZE, |p| bo_construct::<Vt84>(p, v, col)),
            NotEqualIns => new_node(BO_SIZE, |p| bo_construct::<Vt45>(p, v, col)),
        )
    }
}
/// # Safety
/// `col` is a column key of the value's type in a live table.
unsafe fn float_node(c: C, v: f32, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        pick!(c;
            Equal => new_node(FD_SIZE, |p| fd_construct::<LFloat, Vt78>(p, v, col)),
            NotEqual => new_node(FD_SIZE, |p| fd_construct::<LFloat, Vt30>(p, v, col)),
            Greater => new_node(FD_SIZE, |p| fd_construct::<LFloat, Vt62>(p, v, col)),
            Less => new_node(FD_SIZE, |p| fd_construct::<LFloat, Vt98>(p, v, col)),
            GreaterEqual => new_node(FD_SIZE, |p| fd_construct::<LFloat, Vt109>(p, v, col)),
            LessEqual => new_node(FD_SIZE, |p| fd_construct::<LFloat, Vt123>(p, v, col)),
            EqualIns => new_node(FD_SIZE, |p| fd_construct::<LFloat, Vt86>(p, v, col)),
            NotEqualIns => new_node(FD_SIZE, |p| fd_construct::<LFloat, Vt48>(p, v, col)),
        )
    }
}
/// # Safety
/// `col` is a column key of the value's type in a live table.
unsafe fn double_node(c: C, v: f64, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        pick!(c;
            Equal => new_node(FD_SIZE, |p| fd_construct::<LDouble, Vt79>(p, v, col)),
            NotEqual => new_node(FD_SIZE, |p| fd_construct::<LDouble, Vt31>(p, v, col)),
            Greater => new_node(FD_SIZE, |p| fd_construct::<LDouble, Vt64>(p, v, col)),
            Less => new_node(FD_SIZE, |p| fd_construct::<LDouble, Vt100>(p, v, col)),
            GreaterEqual => new_node(FD_SIZE, |p| fd_construct::<LDouble, Vt111>(p, v, col)),
            LessEqual => new_node(FD_SIZE, |p| fd_construct::<LDouble, Vt125>(p, v, col)),
            EqualIns => new_node(FD_SIZE, |p| fd_construct::<LDouble, Vt87>(p, v, col)),
            NotEqualIns => new_node(FD_SIZE, |p| fd_construct::<LDouble, Vt49>(p, v, col)),
        )
    }
}
/// # Safety
/// `col` is a column key of the value's type in a live table; `v` is a readable byte range.
unsafe fn string_node(c: C, v: StringData, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        pick!(c;
            Equal => crate::query_engine::strings::new_string_node_equal(v, col),
            EqualIns => crate::query_engine::strings::new_string_node_equal_ins(v, col),
            NotEqual => new_node(SN_SIZE, |p| sn_construct::<super::cond::NotEqual, Vt10>(p, v, col)),
            NotEqualIns => new_node(SN_SIZE, |p| sn_construct::<super::cond::NotEqualIns, Vt11>(p, v, col)),
            EndsWithIns => new_node(SN_SIZE, |p| sn_construct::<super::cond::EndsWithIns, Vt12>(p, v, col)),
            EndsWith => new_node(SN_SIZE, |p| sn_construct::<super::cond::EndsWith, Vt13>(p, v, col)),
            ContainsIns => new_node(SI_SIZE, |p| si_construct::<Vt14>(p, v, col)),
            Contains => new_node(SC_SIZE, |p| sc_construct::<Vt15>(p, v, col)),
            Greater => new_node(SN_SIZE, |p| sn_construct::<super::cond::Greater, Vt16>(p, v, col)),
            LikeIns => new_node(SN_SIZE, |p| sn_construct::<super::cond::LikeIns, Vt17>(p, v, col)),
            Like => new_node(SN_SIZE, |p| sn_construct::<super::cond::Like, Vt18>(p, v, col)),
            Less => new_node(SN_SIZE, |p| sn_construct::<super::cond::Less, Vt19>(p, v, col)),
            GreaterEqual => new_node(SN_SIZE, |p| sn_construct::<super::cond::GreaterEqual, Vt20>(p, v, col)),
            BeginsWithIns => new_node(SN_SIZE, |p| sn_construct::<super::cond::BeginsWithIns, Vt21>(p, v, col)),
            BeginsWith => new_node(SN_SIZE, |p| sn_construct::<super::cond::BeginsWith, Vt22>(p, v, col)),
            LessEqual => new_node(SN_SIZE, |p| sn_construct::<super::cond::LessEqual, Vt23>(p, v, col)),
        )
    }
}
/// # Safety
/// `col` is a column key of the value's type in a live table; `v` is a readable byte range.
unsafe fn binary_node(c: C, v: StringData, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        pick!(c;
            Equal => new_node(BN_SIZE, |p| bn_construct::<Vt93>(p, v, col)),
            NotEqual => new_node(BN_SIZE, |p| bn_construct::<Vt41>(p, v, col)),
            Greater => new_node(BN_SIZE, |p| bn_construct::<Vt68>(p, v, col)),
            Less => new_node(BN_SIZE, |p| bn_construct::<Vt104>(p, v, col)),
            GreaterEqual => new_node(BN_SIZE, |p| bn_construct::<Vt115>(p, v, col)),
            LessEqual => new_node(BN_SIZE, |p| bn_construct::<Vt129>(p, v, col)),
            EqualIns => new_node(BN_SIZE, |p| bn_construct::<Vt85>(p, v, col)),
            NotEqualIns => new_node(BN_SIZE, |p| bn_construct::<Vt46>(p, v, col)),
            BeginsWith => new_node(BN_SIZE, |p| bn_construct::<Vt122>(p, v, col)),
            BeginsWithIns => new_node(BN_SIZE, |p| bn_construct::<Vt121>(p, v, col)),
            EndsWith => new_node(BN_SIZE, |p| bn_construct::<Vt56>(p, v, col)),
            EndsWithIns => new_node(BN_SIZE, |p| bn_construct::<Vt55>(p, v, col)),
            Contains => new_node(BN_SIZE, |p| bn_construct::<Vt61>(p, v, col)),
            ContainsIns => new_node(BN_SIZE, |p| bn_construct::<Vt60>(p, v, col)),
            Like => new_node(BN_SIZE, |p| bn_construct::<Vt97>(p, v, col)),
            LikeIns => new_node(BN_SIZE, |p| bn_construct::<Vt96>(p, v, col)),
        )
    }
}
/// # Safety
/// `col` is a column key of the value's type in a live table.
unsafe fn timestamp_node(c: C, v: Timestamp, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        pick!(c;
            Equal => new_node(TS_SIZE, |p| ts_construct::<Vt81>(p, v, col)),
            NotEqual => new_node(TS_SIZE, |p| ts_construct::<Vt33>(p, v, col)),
            Greater => new_node(TS_SIZE, |p| ts_construct::<Vt65>(p, v, col)),
            Less => new_node(TS_SIZE, |p| ts_construct::<Vt101>(p, v, col)),
            GreaterEqual => new_node(TS_SIZE, |p| ts_construct::<Vt112>(p, v, col)),
            LessEqual => new_node(TS_SIZE, |p| ts_construct::<Vt126>(p, v, col)),
        )
    }
}
/// # Safety
/// `col` is a column key of the value's type in a live table.
unsafe fn decimal_node(c: C, v: Decimal128, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        pick!(c;
            Equal => new_node(DN_SIZE, |p| dn_construct::<Vt92>(p, v, col)),
            NotEqual => new_node(DN_SIZE, |p| dn_construct::<Vt39>(p, v, col)),
            Greater => new_node(DN_SIZE, |p| dn_construct::<Vt67>(p, v, col)),
            Less => new_node(DN_SIZE, |p| dn_construct::<Vt103>(p, v, col)),
            GreaterEqual => new_node(DN_SIZE, |p| dn_construct::<Vt114>(p, v, col)),
            LessEqual => new_node(DN_SIZE, |p| dn_construct::<Vt128>(p, v, col)),
            EqualIns => new_node(DN_SIZE, |p| dn_construct::<Vt88>(p, v, col)),
            NotEqualIns => new_node(DN_SIZE, |p| dn_construct::<Vt50>(p, v, col)),
        )
    }
}
/// # Safety
/// `col` is a column key of the value's type in a live table.
unsafe fn oid_node(c: C, v: Option<Fixed<12>>, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let base = <LObjectId as FixedLeaf<12>>::BASE_SIZE;
        let eq = <LObjectId as FixedLeaf<12>>::EQ_SIZE;
        pick!(c;
            Equal => new_node(eq, |p| fb_construct::<LObjectId, Vt82, 12, true>(p, v, col)),
            NotEqual => new_node(base, |p| fb_construct::<LObjectId, Vt35, 12, false>(p, v, col)),
            Greater => new_node(base, |p| fb_construct::<LObjectId, Vt66, 12, false>(p, v, col)),
            Less => new_node(base, |p| fb_construct::<LObjectId, Vt102, 12, false>(p, v, col)),
            GreaterEqual => new_node(base, |p| fb_construct::<LObjectId, Vt113, 12, false>(p, v, col)),
            LessEqual => new_node(base, |p| fb_construct::<LObjectId, Vt127, 12, false>(p, v, col)),
            EqualIns => new_node(base, |p| fb_construct::<LObjectId, Vt89, 12, false>(p, v, col)),
            NotEqualIns => new_node(base, |p| fb_construct::<LObjectId, Vt51, 12, false>(p, v, col)),
        )
    }
}
/// # Safety
/// `col` is a column key of the value's type in a live table.
unsafe fn uuid_node(c: C, v: Option<Fixed<16>>, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let base = <LUuid as FixedLeaf<16>>::BASE_SIZE;
        let eq = <LUuid as FixedLeaf<16>>::EQ_SIZE;
        pick!(c;
            Equal => new_node(eq, |p| fb_construct::<LUuid, Vt91, 16, true>(p, v, col)),
            NotEqual => new_node(base, |p| fb_construct::<LUuid, Vt42, 16, false>(p, v, col)),
            Greater => new_node(base, |p| fb_construct::<LUuid, Vt71, 16, false>(p, v, col)),
            Less => new_node(base, |p| fb_construct::<LUuid, Vt107, 16, false>(p, v, col)),
            GreaterEqual => new_node(base, |p| fb_construct::<LUuid, Vt118, 16, false>(p, v, col)),
            LessEqual => new_node(base, |p| fb_construct::<LUuid, Vt132, 16, false>(p, v, col)),
            EqualIns => new_node(base, |p| fb_construct::<LUuid, Vt90, 16, false>(p, v, col)),
            NotEqualIns => new_node(base, |p| fb_construct::<LUuid, Vt52, 16, false>(p, v, col)),
        )
    }
}
/// # Safety
/// `col` is a column key of the value's type in a live table; `v`'s string or binary payload, if any, is readable.
unsafe fn mixed_node(c: C, v: Mixed, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        pick!(c;
            Equal => crate::query_engine::mixed::new_mixed_node_equal(v, col),
            EqualIns => crate::query_engine::mixed::new_mixed_node_equal_ins(v, col),
            NotEqual => new_node(MN_SIZE, |p| mn_construct::<Vt28>(p, v, col)),
            NotEqualIns => new_node(MN_SIZE, |p| mn_construct::<Vt47>(p, v, col)),
            EndsWith => new_node(MN_SIZE, |p| mn_construct::<Vt53>(p, v, col)),
            EndsWithIns => new_node(MN_SIZE, |p| mn_construct::<Vt54>(p, v, col)),
            Contains => new_node(MN_SIZE, |p| mn_construct::<Vt58>(p, v, col)),
            ContainsIns => new_node(MN_SIZE, |p| mn_construct::<Vt59>(p, v, col)),
            Greater => new_node(MN_SIZE, |p| mn_construct::<Vt63>(p, v, col)),
            Less => new_node(MN_SIZE, |p| mn_construct::<Vt99>(p, v, col)),
            GreaterEqual => new_node(MN_SIZE, |p| mn_construct::<Vt110>(p, v, col)),
            LessEqual => new_node(MN_SIZE, |p| mn_construct::<Vt124>(p, v, col)),
            Like => new_node(MN_SIZE, |p| mn_construct::<Vt94>(p, v, col)),
            LikeIns => new_node(MN_SIZE, |p| mn_construct::<Vt95>(p, v, col)),
            BeginsWith => new_node(MN_SIZE, |p| mn_construct::<Vt119>(p, v, col)),
            BeginsWithIns => new_node(MN_SIZE, |p| mn_construct::<Vt120>(p, v, col)),
        )
    }
}
/// `new LinksToNode<Cond>(col, key)` (Equal / NotEqual).
///
/// # Safety
/// `col` is a link column key of a live table.
unsafe fn links_to_key_node(c: C, col: i64, key: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let vt = match c {
            C::Equal => Vt57::vt(),
            _ => Vt37::vt(),
        };
        new_node(LT_SIZE, |p| {
            links_to_node_base_c2(p, col, key);
            wr(p, 0, vt);
        })
    }
}

/// `new FalseExpression()` into a fresh `unique_ptr<Expression>`.
fn new_false_expression() -> *mut u8 {
    // SAFETY: a fresh `FalseExpression`-sized block gets its vptr (the
    // vtable's address point); the class has no other members.
    unsafe {
        let p = operator_new(FALSE_EXPRESSION_SIZE);
        wr(p, 0, (&raw const FALSE_EXPRESSION_VTABLE).cast::<u8>().wrapping_add(16));
        p
    }
}

/// `make_condition_node<Cond>(table, column_key, value)`
///
/// # Safety
/// `t` points to a live `Table`; a string or binary payload in `v` is a readable byte range.
pub(crate) unsafe fn make_condition_node(t: *const u8, col: i64, c: C, v: V) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        super::inline::table_check_column(t, col);
        let cmp = matches!(c, C::Equal | C::NotEqual | C::Greater | C::Less | C::GreaterEqual | C::LessEqual);
        match col_type(col) {
            COL_INT => {
                if nullable(col) {
                    match v {
                        V::Int(i) => int_null_node(c, OptI64::some(i), col),
                        V::Null => int_null_node(c, OptI64::NONE, col),
                        V::Mixed(m) => int_null_node(c, if m.m_type == 0 { OptI64::NONE } else { OptI64::some(m.w[0] as i64) }, col),
                        _ => throw_type_mismatch(),
                    }
                } else {
                    match v {
                        V::Int(i) => int_node(c, i, col),
                        _ => throw_type_mismatch(),
                    }
                }
            }
            COL_BOOL => match v {
                V::Bool(b) => bool_node(c, Some(b), col),
                V::Null => bool_node(c, None, col),
                V::Mixed(m) => bool_node(c, Some(m.w[0] as u8 != 0), col),
                _ => throw_type_mismatch(),
            },
            COL_FLOAT => match v {
                V::Float(f) => float_node(c, f, col),
                V::Null => float_node(c, f32::from_bits(crate::obj::NULL_FLOAT), col),
                V::Mixed(m) => float_node(c, f32::from_bits(m.w[0] as u32), col),
                _ => throw_type_mismatch(),
            },
            COL_DOUBLE => match v {
                V::Double(d) => double_node(c, d, col),
                V::Null => double_node(c, f64::from_bits(crate::obj::NULL_DOUBLE), col),
                V::Mixed(m) => double_node(c, f64::from_bits(m.w[0]), col),
                _ => throw_type_mismatch(),
            },
            COL_STRING => match v {
                V::Str(s) => string_node(c, s, col),
                V::Null => string_node(c, StringData { data: core::ptr::null(), size: 0 }, col),
                _ => throw_type_mismatch(),
            },
            COL_BINARY => match v {
                V::Bin(b) => binary_node(c, b, col),
                V::Null => binary_node(c, StringData { data: core::ptr::null(), size: 0 }, col),
                V::Mixed(m) => binary_node(c, mixed_sd(&m), col),
                _ => throw_type_mismatch(),
            },
            COL_TIMESTAMP => match v {
                V::Ts(ts) => timestamp_node(c, ts, col),
                V::Null => timestamp_node(c, null_timestamp(), col),
                V::Mixed(m) if cmp => timestamp_node(c, mixed_ts(&m), col),
                _ => throw_type_mismatch(),
            },
            COL_DECIMAL => match v {
                V::Dec(d) => decimal_node(c, d, col),
                V::Null => decimal_node(c, Decimal128::null(), col),
                V::Mixed(m) => decimal_node(c, Decimal128 { w: m.w }, col),
                _ => throw_type_mismatch(),
            },
            COL_OBJECT_ID => match v {
                V::Oid(b) => oid_node(c, Some(Fixed(b)), col),
                V::Null => oid_node(c, None, col),
                V::Mixed(m) => oid_node(c, Some(Fixed(mixed_bytes::<12>(&m))), col),
                _ => throw_type_mismatch(),
            },
            COL_UUID => match v {
                V::Uuid(b) => uuid_node(c, Some(Fixed(b)), col),
                V::Null => uuid_node(c, None, col),
                V::Mixed(m) => uuid_node(c, Some(Fixed(mixed_bytes::<16>(&m))), col),
                _ => throw_type_mismatch(),
            },
            COL_MIXED => mixed_node(c, to_mixed(v), col),
            COL_LINK => match v {
                V::Mixed(m) if matches!(c, C::Equal | C::NotEqual) => {
                    let mut key = NULL_KEY;
                    if m.m_type == MT_LINK {
                        key = m.w[0] as i64;
                    } else if m.m_type == MT_TYPED_LINK {
                        let target = table_get_link_target(Table::from_ptr(t.cast_mut()), col);
                        let tt = crate::table_ref::const_table_ref_arrow(&target);
                        if rd::<u32>(tt, L::Table_m_key) != m.w[1] as u32 {
                            // new ExpressionNode(std::make_unique<FalseExpression>())
                            let p = operator_new(L::ExpressionNode_SIZE);
                            let hg = HeapGuard(p, L::ExpressionNode_SIZE);
                            let mut e = new_false_expression();
                            expression_node_c1(p, &mut e);
                            core::mem::forget(hg);
                            return p;
                        }
                        key = m.w[0] as i64;
                    }
                    links_to_key_node(c, col, key)
                }
                _ => throw_type_mismatch(),
            },
            _ => throw_type_mismatch(),
        }
    }
}

/// `add_condition<Cond>(column_key, value)`: `*m_table` first, then the node.
///
/// # Safety
/// `q` points to a live `Query` with its table set; a string or binary payload in `v` is a readable byte range.
pub(crate) unsafe fn add_condition(q: *mut u8, col: i64, c: C, v: V) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = crate::table_ref::table_ref_deref((&raw mut (*qp(q)).table).cast());
        let mut n = NodeSlot(make_condition_node(t, col, c, v));
        add_node(q, n.slot());
        q
    }
}

// --- exported builders ----------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObjectIdArg([u8; 12]);
#[repr(C)]
#[derive(Clone, Copy)]
pub struct UuidArg([u8; 16]);
const _: () = assert!(core::mem::size_of::<ObjectIdArg>() == 12);
const _: () = assert!(core::mem::size_of::<UuidArg>() == 16);

macro_rules! builders {
    ($($sym:literal => fn $name:ident($($arg:ident : $ty:ty),*) $body:expr;)*) => {
        $(
            /// The `Query` condition builder named by the export symbol.
            ///
            /// # Safety
            /// `q` points to a live `Query` with its table set; a string or
            /// binary argument is a readable byte range.
            #[export_name = $sym]
            pub unsafe extern "C-unwind" fn $name(q: *mut u8, col: i64 $(, $arg: <$ty as crate::abi_narrow::Narrow>::Reg)*) -> *mut u8 {
                $(let $arg = <$ty as crate::abi_narrow::Narrow>::from_reg($arg);)*
                // SAFETY: the caller guarantees `q` and the arguments (see `# Safety`).
                #[allow(unused_unsafe)]
                unsafe { $body(q, col) }
            }
        )*
    };
}

#[inline]
fn ci(case_sensitive: bool, yes: C, no: C) -> C {
    if case_sensitive { yes } else { no }
}

builders! {
    // int64
    "_ZN5realm5Query5equalENS_6ColKeyEl" => fn equal_long(v: i64) |q, col| add_condition(q, col, C::Equal, V::Int(v));
    "_ZN5realm5Query9not_equalENS_6ColKeyEl" => fn not_equal_long(v: i64) |q, col| add_condition(q, col, C::NotEqual, V::Int(v));
    "_ZN5realm5Query7greaterENS_6ColKeyEl" => fn greater_long(v: i64) |q, col| add_condition(q, col, C::Greater, V::Int(v));
    "_ZN5realm5Query4lessENS_6ColKeyEl" => fn less_long(v: i64) |q, col| add_condition(q, col, C::Less, V::Int(v));
    "_ZN5realm5Query13greater_equalENS_6ColKeyEl" => fn greater_equal_long(v: i64) |q, col| greater_equal_i64(q, col, v);
    "_ZN5realm5Query10less_equalENS_6ColKeyEl" => fn less_equal_long(v: i64) |q, col| less_equal_i64(q, col, v);
    // int
    "_ZN5realm5Query5equalENS_6ColKeyEi" => fn equal_int(v: i32) |q, col| add_condition(q, col, C::Equal, V::Int(v as i64));
    "_ZN5realm5Query9not_equalENS_6ColKeyEi" => fn not_equal_int(v: i32) |q, col| add_condition(q, col, C::NotEqual, V::Int(v as i64));
    "_ZN5realm5Query7betweenENS_6ColKeyEii" => fn between_int(from: i32, to: i32) |q, col| between_long(q, col, from as i64, to as i64);
    "_ZN5realm5Query7betweenENS_6ColKeyEff" => fn between_float(from: f32, to: f32) |q, col| {
        group(q);
        greater_equal_float(q, col, from);
        less_equal_float(q, col, to);
        end_group(q);
        q
    };
    "_ZN5realm5Query7betweenENS_6ColKeyEdd" => fn between_double(from: f64, to: f64) |q, col| {
        group(q);
        greater_equal_double(q, col, from);
        less_equal_double(q, col, to);
        end_group(q);
        q
    };
    "_ZN5realm5Query7betweenENS_6ColKeyENS_10Decimal128ES2_" => fn between_dec(from: Decimal128, to: Decimal128) |q, col| {
        group(q);
        greater_equal_dec(q, col, from);
        less_equal_dec(q, col, to);
        end_group(q);
        q
    };
    "_ZN5realm5Query7greaterENS_6ColKeyEi" => fn greater_int(v: i32) |q, col| add_condition(q, col, C::Greater, V::Int(v as i64));
    "_ZN5realm5Query4lessENS_6ColKeyEi" => fn less_int(v: i32) |q, col| add_condition(q, col, C::Less, V::Int(v as i64));
    "_ZN5realm5Query13greater_equalENS_6ColKeyEi" => fn greater_equal_int(v: i32) |q, col| greater_equal_i64(q, col, v as i64);
    "_ZN5realm5Query10less_equalENS_6ColKeyEi" => fn less_equal_int(v: i32) |q, col| less_equal_i64(q, col, v as i64);
    // bool
    "_ZN5realm5Query5equalENS_6ColKeyEb" => fn equal_bool(v: bool) |q, col| add_condition(q, col, C::Equal, V::Bool(v));
    "_ZN5realm5Query9not_equalENS_6ColKeyEb" => fn not_equal_bool(v: bool) |q, col| add_condition(q, col, C::NotEqual, V::Bool(v));
    // null
    "_ZN5realm5Query5equalENS_6ColKeyENS_4nullE" => fn equal_null() |q, col| add_condition(q, col, C::Equal, V::Null);
    "_ZN5realm5Query9not_equalENS_6ColKeyENS_4nullE" => fn not_equal_null() |q, col| add_condition(q, col, C::NotEqual, V::Null);
    // float
    "_ZN5realm5Query5equalENS_6ColKeyEf" => fn equal_float(v: f32) |q, col| add_condition(q, col, C::Equal, V::Float(v));
    "_ZN5realm5Query9not_equalENS_6ColKeyEf" => fn not_equal_float(v: f32) |q, col| add_condition(q, col, C::NotEqual, V::Float(v));
    "_ZN5realm5Query7greaterENS_6ColKeyEf" => fn greater_float(v: f32) |q, col| add_condition(q, col, C::Greater, V::Float(v));
    "_ZN5realm5Query13greater_equalENS_6ColKeyEf" => fn greater_equal_float(v: f32) |q, col| add_condition(q, col, C::GreaterEqual, V::Float(v));
    "_ZN5realm5Query10less_equalENS_6ColKeyEf" => fn less_equal_float(v: f32) |q, col| add_condition(q, col, C::LessEqual, V::Float(v));
    "_ZN5realm5Query4lessENS_6ColKeyEf" => fn less_float(v: f32) |q, col| add_condition(q, col, C::Less, V::Float(v));
    // double
    "_ZN5realm5Query5equalENS_6ColKeyEd" => fn equal_double(v: f64) |q, col| add_condition(q, col, C::Equal, V::Double(v));
    "_ZN5realm5Query9not_equalENS_6ColKeyEd" => fn not_equal_double(v: f64) |q, col| add_condition(q, col, C::NotEqual, V::Double(v));
    "_ZN5realm5Query7greaterENS_6ColKeyEd" => fn greater_double(v: f64) |q, col| add_condition(q, col, C::Greater, V::Double(v));
    "_ZN5realm5Query13greater_equalENS_6ColKeyEd" => fn greater_equal_double(v: f64) |q, col| add_condition(q, col, C::GreaterEqual, V::Double(v));
    "_ZN5realm5Query10less_equalENS_6ColKeyEd" => fn less_equal_double(v: f64) |q, col| add_condition(q, col, C::LessEqual, V::Double(v));
    "_ZN5realm5Query4lessENS_6ColKeyEd" => fn less_double(v: f64) |q, col| add_condition(q, col, C::Less, V::Double(v));
    // Timestamp
    "_ZN5realm5Query5equalENS_6ColKeyENS_9TimestampE" => fn equal_ts(v: Timestamp) |q, col| add_condition(q, col, C::Equal, V::Ts(v));
    "_ZN5realm5Query9not_equalENS_6ColKeyENS_9TimestampE" => fn not_equal_ts(v: Timestamp) |q, col| add_condition(q, col, C::NotEqual, V::Ts(v));
    "_ZN5realm5Query7greaterENS_6ColKeyENS_9TimestampE" => fn greater_ts(v: Timestamp) |q, col| add_condition(q, col, C::Greater, V::Ts(v));
    "_ZN5realm5Query13greater_equalENS_6ColKeyENS_9TimestampE" => fn greater_equal_ts(v: Timestamp) |q, col| add_condition(q, col, C::GreaterEqual, V::Ts(v));
    "_ZN5realm5Query10less_equalENS_6ColKeyENS_9TimestampE" => fn less_equal_ts(v: Timestamp) |q, col| add_condition(q, col, C::LessEqual, V::Ts(v));
    "_ZN5realm5Query4lessENS_6ColKeyENS_9TimestampE" => fn less_ts(v: Timestamp) |q, col| add_condition(q, col, C::Less, V::Ts(v));
    // ObjectId
    "_ZN5realm5Query5equalENS_6ColKeyENS_8ObjectIdE" => fn equal_oid(v: ObjectIdArg) |q, col| add_condition(q, col, C::Equal, V::Oid(v.0));
    "_ZN5realm5Query9not_equalENS_6ColKeyENS_8ObjectIdE" => fn not_equal_oid(v: ObjectIdArg) |q, col| add_condition(q, col, C::NotEqual, V::Oid(v.0));
    "_ZN5realm5Query7greaterENS_6ColKeyENS_8ObjectIdE" => fn greater_oid(v: ObjectIdArg) |q, col| add_condition(q, col, C::Greater, V::Oid(v.0));
    "_ZN5realm5Query13greater_equalENS_6ColKeyENS_8ObjectIdE" => fn greater_equal_oid(v: ObjectIdArg) |q, col| add_condition(q, col, C::GreaterEqual, V::Oid(v.0));
    "_ZN5realm5Query10less_equalENS_6ColKeyENS_8ObjectIdE" => fn less_equal_oid(v: ObjectIdArg) |q, col| add_condition(q, col, C::LessEqual, V::Oid(v.0));
    "_ZN5realm5Query4lessENS_6ColKeyENS_8ObjectIdE" => fn less_oid(v: ObjectIdArg) |q, col| add_condition(q, col, C::Less, V::Oid(v.0));
    // UUID
    "_ZN5realm5Query5equalENS_6ColKeyENS_4UUIDE" => fn equal_uuid(v: UuidArg) |q, col| add_condition(q, col, C::Equal, V::Uuid(v.0));
    "_ZN5realm5Query9not_equalENS_6ColKeyENS_4UUIDE" => fn not_equal_uuid(v: UuidArg) |q, col| add_condition(q, col, C::NotEqual, V::Uuid(v.0));
    "_ZN5realm5Query7greaterENS_6ColKeyENS_4UUIDE" => fn greater_uuid(v: UuidArg) |q, col| add_condition(q, col, C::Greater, V::Uuid(v.0));
    "_ZN5realm5Query13greater_equalENS_6ColKeyENS_4UUIDE" => fn greater_equal_uuid(v: UuidArg) |q, col| add_condition(q, col, C::GreaterEqual, V::Uuid(v.0));
    "_ZN5realm5Query10less_equalENS_6ColKeyENS_4UUIDE" => fn less_equal_uuid(v: UuidArg) |q, col| add_condition(q, col, C::LessEqual, V::Uuid(v.0));
    "_ZN5realm5Query4lessENS_6ColKeyENS_4UUIDE" => fn less_uuid(v: UuidArg) |q, col| add_condition(q, col, C::Less, V::Uuid(v.0));
    // Decimal128
    "_ZN5realm5Query5equalENS_6ColKeyENS_10Decimal128E" => fn equal_dec(v: Decimal128) |q, col| add_condition(q, col, C::Equal, V::Dec(v));
    "_ZN5realm5Query9not_equalENS_6ColKeyENS_10Decimal128E" => fn not_equal_dec(v: Decimal128) |q, col| add_condition(q, col, C::NotEqual, V::Dec(v));
    "_ZN5realm5Query7greaterENS_6ColKeyENS_10Decimal128E" => fn greater_dec(v: Decimal128) |q, col| add_condition(q, col, C::Greater, V::Dec(v));
    "_ZN5realm5Query13greater_equalENS_6ColKeyENS_10Decimal128E" => fn greater_equal_dec(v: Decimal128) |q, col| add_condition(q, col, C::GreaterEqual, V::Dec(v));
    "_ZN5realm5Query10less_equalENS_6ColKeyENS_10Decimal128E" => fn less_equal_dec(v: Decimal128) |q, col| add_condition(q, col, C::LessEqual, V::Dec(v));
    "_ZN5realm5Query4lessENS_6ColKeyENS_10Decimal128E" => fn less_dec(v: Decimal128) |q, col| add_condition(q, col, C::Less, V::Dec(v));
    // Mixed
    "_ZN5realm5Query5equalENS_6ColKeyENS_5MixedEb" => fn equal_mixed(v: Mixed, cs: bool) |q, col| add_condition(q, col, ci(cs, C::Equal, C::EqualIns), V::Mixed(v));
    "_ZN5realm5Query9not_equalENS_6ColKeyENS_5MixedEb" => fn not_equal_mixed(v: Mixed, cs: bool) |q, col| add_condition(q, col, ci(cs, C::NotEqual, C::NotEqualIns), V::Mixed(v));
    "_ZN5realm5Query11begins_withENS_6ColKeyENS_5MixedEb" => fn begins_with_mixed(v: Mixed, cs: bool) |q, col| add_condition(q, col, ci(cs, C::BeginsWith, C::BeginsWithIns), V::Mixed(v));
    "_ZN5realm5Query9ends_withENS_6ColKeyENS_5MixedEb" => fn ends_with_mixed(v: Mixed, cs: bool) |q, col| add_condition(q, col, ci(cs, C::EndsWith, C::EndsWithIns), V::Mixed(v));
    "_ZN5realm5Query8containsENS_6ColKeyENS_5MixedEb" => fn contains_mixed(v: Mixed, cs: bool) |q, col| add_condition(q, col, ci(cs, C::Contains, C::ContainsIns), V::Mixed(v));
    "_ZN5realm5Query4likeENS_6ColKeyENS_5MixedEb" => fn like_mixed(v: Mixed, cs: bool) |q, col| add_condition(q, col, ci(cs, C::Like, C::LikeIns), V::Mixed(v));
    "_ZN5realm5Query7greaterENS_6ColKeyENS_5MixedE" => fn greater_mixed(v: Mixed) |q, col| add_condition(q, col, C::Greater, V::Mixed(v));
    "_ZN5realm5Query13greater_equalENS_6ColKeyENS_5MixedE" => fn greater_equal_mixed(v: Mixed) |q, col| add_condition(q, col, C::GreaterEqual, V::Mixed(v));
    "_ZN5realm5Query10less_equalENS_6ColKeyENS_5MixedE" => fn less_equal_mixed(v: Mixed) |q, col| add_condition(q, col, C::LessEqual, V::Mixed(v));
    "_ZN5realm5Query4lessENS_6ColKeyENS_5MixedE" => fn less_mixed(v: Mixed) |q, col| add_condition(q, col, C::Less, V::Mixed(v));
    // StringData
    "_ZN5realm5Query5equalENS_6ColKeyENS_10StringDataEb" => fn equal_str(v: StringData, cs: bool) |q, col| add_condition(q, col, ci(cs, C::Equal, C::EqualIns), V::Str(v));
    "_ZN5realm5Query9not_equalENS_6ColKeyENS_10StringDataEb" => fn not_equal_str(v: StringData, cs: bool) |q, col| add_condition(q, col, ci(cs, C::NotEqual, C::NotEqualIns), V::Str(v));
    "_ZN5realm5Query11begins_withENS_6ColKeyENS_10StringDataEb" => fn begins_with_str(v: StringData, cs: bool) |q, col| add_condition(q, col, ci(cs, C::BeginsWith, C::BeginsWithIns), V::Str(v));
    "_ZN5realm5Query9ends_withENS_6ColKeyENS_10StringDataEb" => fn ends_with_str(v: StringData, cs: bool) |q, col| add_condition(q, col, ci(cs, C::EndsWith, C::EndsWithIns), V::Str(v));
    "_ZN5realm5Query8containsENS_6ColKeyENS_10StringDataEb" => fn contains_str(v: StringData, cs: bool) |q, col| add_condition(q, col, ci(cs, C::Contains, C::ContainsIns), V::Str(v));
    "_ZN5realm5Query4likeENS_6ColKeyENS_10StringDataEb" => fn like_str(v: StringData, cs: bool) |q, col| add_condition(q, col, ci(cs, C::Like, C::LikeIns), V::Str(v));
    "_ZN5realm5Query7greaterENS_6ColKeyENS_10StringDataE" => fn greater_str(v: StringData) |q, col| add_condition(q, col, C::Greater, V::Str(v));
    "_ZN5realm5Query13greater_equalENS_6ColKeyENS_10StringDataE" => fn greater_equal_str(v: StringData) |q, col| add_condition(q, col, C::GreaterEqual, V::Str(v));
    "_ZN5realm5Query4lessENS_6ColKeyENS_10StringDataE" => fn less_str(v: StringData) |q, col| add_condition(q, col, C::Less, V::Str(v));
    "_ZN5realm5Query10less_equalENS_6ColKeyENS_10StringDataE" => fn less_equal_str(v: StringData) |q, col| add_condition(q, col, C::LessEqual, V::Str(v));
    // BinaryData
    "_ZN5realm5Query5equalENS_6ColKeyENS_10BinaryDataEb" => fn equal_bin(v: StringData, cs: bool) |q, col| add_condition(q, col, ci(cs, C::Equal, C::EqualIns), V::Bin(v));
    "_ZN5realm5Query9not_equalENS_6ColKeyENS_10BinaryDataEb" => fn not_equal_bin(v: StringData, cs: bool) |q, col| add_condition(q, col, ci(cs, C::NotEqual, C::NotEqualIns), V::Bin(v));
    "_ZN5realm5Query11begins_withENS_6ColKeyENS_10BinaryDataEb" => fn begins_with_bin(v: StringData, cs: bool) |q, col| add_condition(q, col, ci(cs, C::BeginsWith, C::BeginsWithIns), V::Bin(v));
    "_ZN5realm5Query9ends_withENS_6ColKeyENS_10BinaryDataEb" => fn ends_with_bin(v: StringData, cs: bool) |q, col| add_condition(q, col, ci(cs, C::EndsWith, C::EndsWithIns), V::Bin(v));
    "_ZN5realm5Query8containsENS_6ColKeyENS_10BinaryDataEb" => fn contains_bin(v: StringData, cs: bool) |q, col| add_condition(q, col, ci(cs, C::Contains, C::ContainsIns), V::Bin(v));
    "_ZN5realm5Query4likeENS_6ColKeyENS_10BinaryDataEb" => fn like_bin(v: StringData, cs: bool) |q, col| add_condition(q, col, ci(cs, C::Like, C::LikeIns), V::Bin(v));
}

/// `greater_equal(col, int64_t)`: `> value - 1`, nothing for `LLONG_MIN`.
///
/// # Safety
/// `q` points to a live `Query` with its table set.
unsafe fn greater_equal_i64(q: *mut u8, col: i64, v: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if v > i64::MIN {
            add_condition(q, col, C::Greater, V::Int(v - 1));
        }
        q
    }
}
/// `less_equal(col, int64_t)`: `< value + 1`, nothing for `LLONG_MAX`.
///
/// # Safety
/// `q` points to a live `Query` with its table set.
unsafe fn less_equal_i64(q: *mut u8, col: i64, v: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if v < i64::MAX {
            add_condition(q, col, C::Less, V::Int(v + 1));
        }
        q
    }
}

/// `Query& Query::between(ColKey, int64_t from, int64_t to)`
#[export_name = "_ZN5realm5Query7betweenENS_6ColKeyEll"]
///
/// # Safety
/// `q` points to a live `Query` with its table set.
pub unsafe extern "C-unwind" fn between_long(q: *mut u8, col: i64, from: i64, to: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = if nullable(col) {
            new_node(<LIntNull as BetweenLeaf>::SIZE_NODE, |p| bt_construct::<LIntNull, Vt73>(p, from, to, col))
        } else {
            new_node(<LInt as BetweenLeaf>::SIZE_NODE, |p| bt_construct::<LInt, Vt72>(p, from, to, col))
        };
        let mut n = NodeSlot(p);
        add_node(q, n.slot());
        q
    }
}
/// `Query& Query::between(ColKey, Timestamp from, Timestamp to)`
#[export_name = "_ZN5realm5Query7betweenENS_6ColKeyENS_9TimestampES2_"]
///
/// # Safety
/// `q` points to a live `Query` with its table set.
pub unsafe extern "C-unwind" fn between_ts(q: *mut u8, col: i64, from: Timestamp, to: Timestamp) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = new_node(<LTimestamp as BetweenLeaf>::SIZE_NODE, |p| bt_construct::<LTimestamp, Vt74>(p, from, to, col));
        let mut n = NodeSlot(p);
        add_node(q, n.slot());
        q
    }
}

/// `links_to(col, keys)` / `not_links_to(col, keys)`:
/// `new LinksToNode<Cond>(col, keys)`.
///
/// # Safety
/// `q` points to a live `Query` with its table set; `keys` to a live `std::vector<ObjKey>`.
unsafe fn links_to_vec(q: *mut u8, col: i64, keys: *const CxxVec<8>, equal: bool) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = if equal {
            new_node(LT_SIZE, |p| lt_construct_vt::<Vt57>(p, col, &*keys))
        } else {
            new_node(LT_SIZE, |p| lt_construct_vt::<Vt37>(p, col, &*keys))
        };
        let mut n = NodeSlot(p);
        add_node(q, n.slot());
        q
    }
}
#[export_name = "_ZN5realm5Query8links_toENS_6ColKeyERKSt6vectorINS_6ObjKeyESaIS3_EE"]
/// # Safety
/// `q` points to a live `Query` with its table set; `keys` to a live `std::vector<ObjKey>`.
pub unsafe extern "C-unwind" fn links_to(q: *mut u8, col: i64, keys: *const CxxVec<8>) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        links_to_vec(q, col, keys, true)
    }
}
#[export_name = "_ZN5realm5Query12not_links_toENS_6ColKeyERKSt6vectorINS_6ObjKeyESaIS3_EE"]
/// # Safety
/// `q` points to a live `Query` with its table set; `keys` to a live `std::vector<ObjKey>`.
pub unsafe extern "C-unwind" fn not_links_to(q: *mut u8, col: i64, keys: *const CxxVec<8>) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        links_to_vec(q, col, keys, false)
    }
}

/// `index && index->is_fulltext_index()`, else `IllegalOperation`.
///
/// # Safety
/// `index` is null or points to a live `SearchIndex`.
unsafe fn require_fulltext(index: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if index.is_null() || rd::<u8>(index, SEARCH_INDEX_IS_FULLTEXT) == 0 {
            crate::obj::throw_illegal_operation(b"Column has no fulltext index");
        }
    }
}

/// `Query& Query::fulltext(ColKey, StringData)`
#[export_name = "_ZN5realm5Query8fulltextENS_6ColKeyENS_10StringDataE"]
///
/// # Safety
/// `q` points to a live `Query` with its table set; `v` is a readable byte range.
pub unsafe extern "C-unwind" fn fulltext(q: *mut u8, col: i64, v: StringData) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = table_arrow(q);
        require_fulltext(table_get_string_index(Table::from_ptr(t), col));
        let p = operator_new(FULLTEXT_SIZE);
        let hg = HeapGuard(p, FULLTEXT_SIZE);
        let mut lm = LinkMapSlot(core::ptr::null_mut());
        string_node_fulltext_c1(p, v, col, &mut lm.0);
        core::mem::forget(hg);
        drop(lm);
        let mut n = NodeSlot(p);
        add_node(q, n.slot());
        q
    }
}

/// A `unique_ptr<LinkMap>` temporary.
struct LinkMapSlot(*mut u8);
impl Drop for LinkMapSlot {
    fn drop(&mut self) {
        // SAFETY: the slot holds null or a heap `LinkMap` that it alone owns.
        unsafe {
            if !self.0.is_null() {
                crate::query_engine::strings::link_map_delete(self.0);
            }
        }
    }
}

/// `Query& Query::fulltext(ColKey, StringData, const LinkMap&)`
#[export_name = "_ZN5realm5Query8fulltextENS_6ColKeyENS_10StringDataERKNS_7LinkMapE"]
///
/// # Safety
/// `q` points to a live `Query` with its table set; `v` is a readable byte range; `link_map` points to a live `LinkMap`.
pub unsafe extern "C-unwind" fn fulltext_link_map(q: *mut u8, col: i64, v: StringData, link_map: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // link_map.get_target_table(): m_tables.back()
        let tables_end: *const u8 = rd(link_map, LM_TABLES + 8);
        let target = tables_end.sub(16) as *const TableRefRepr;
        let t = crate::table_ref::const_table_ref_arrow(target);
        require_fulltext(table_get_string_index(Table::from_ptr(t), col));
        // std::make_unique<LinkMap>(link_map)
        let lmp = operator_new(LINK_MAP_SIZE);
        {
            let hg = HeapGuard(lmp, LINK_MAP_SIZE);
            link_map_copy(lmp, link_map);
            core::mem::forget(hg);
        }
        let mut lm = LinkMapSlot(lmp);
        let p = operator_new(FULLTEXT_SIZE);
        let hg = HeapGuard(p, FULLTEXT_SIZE);
        // The argument temporary is moved from `lm` before the call.
        let mut arg = LinkMapSlot(lm.0);
        lm.0 = core::ptr::null_mut();
        string_node_fulltext_c1(p, v, col, &mut arg.0);
        core::mem::forget(hg);
        drop(arg);
        let mut n = NodeSlot(p);
        add_node(q, n.slot());
        drop(n);
        drop(lm);
        q
    }
}

/// `Query& Query::in(ColKey, const Mixed* begin, const Mixed* end)`
#[export_name = "_ZN5realm5Query2inENS_6ColKeyEPKNS_5MixedES4_"]
///
/// # Safety
/// `q` points to a live `Query` with its table set; `begin..end` is a range of live `Mixed`s whose payloads are readable.
pub unsafe extern "C-unwind" fn query_in(q: *mut u8, col: i64, begin: *const Mixed, end: *const Mixed) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let ty = col_type(col);
        let mut node = NodeSlot(core::ptr::null_mut());
        let mut returned = false;
        let caught = crate::cxx::try_catch_invalid_argument(|| {
            if begin == end {
                node.0 = make_unique_false_expression_node();
            } else if ty == COL_UUID {
                let size = <LUuid as FixedLeaf<16>>::EQ_SIZE;
                node.0 = new_node(size, |p| super::node::fb_construct_list::<LUuid, Vt91, 16>(p, col, begin, end));
            } else if ty == COL_OBJECT_ID {
                let size = <LObjectId as FixedLeaf<12>>::EQ_SIZE;
                node.0 = new_node(size, |p| super::node::fb_construct_list::<LObjectId, Vt82, 12>(p, col, begin, end));
            } else if ty == COL_STRING {
                node.0 = new_node(crate::query_engine::strings::STRING_NODE_EQUAL_SIZE, |p| string_node_equal_list_c1(p, col, begin, end));
            } else if ty == COL_INT {
                if nullable(col) {
                    node.0 = new_node(<LIntNull as IntLeaf>::EQ_SIZE, |p| super::node::in_construct_list::<LIntNull, Vt77>(p, col, begin, end));
                } else {
                    node.0 = new_node(<LInt as IntLeaf>::EQ_SIZE, |p| super::node::in_construct_list::<LInt, Vt75>(p, col, begin, end));
                }
            } else {
                // Query cond = this->m_table->where();
                let t = table_arrow(q);
                let mut cond = [0u64; Q_SIZE / 8];
                let c = cond.as_mut_ptr().cast::<u8>();
                query_with_tv(c, rd(t, L::Table_m_own_ref), core::ptr::null_mut());
                let g = QueryGuard(c);
                let mut it = begin;
                while it != end {
                    let m = *it;
                    let v = if ty == COL_MIXED || m.m_type == ty as u32 + 1 {
                        Some(V::Mixed(m))
                    } else if m.m_type == 0 && nullable(col) {
                        Some(V::Null)
                    } else {
                        None
                    };
                    if let Some(v) = v {
                        let tt = crate::table_ref::table_ref_deref((&raw mut (*qp(q)).table).cast());
                        let mut n = NodeSlot(make_condition_node(tt, col, C::Equal, v));
                        add_node(c, n.slot());
                        drop(n);
                        or(c);
                    }
                    it = it.add(1);
                }
                crate::query::q::query_and_query(q, c);
                drop(g);
                returned = true;
            }
        });
        if returned {
            return q;
        }
        if caught {
            // A node built before the throw is gone with its unwinding; a
            // `make_unique` temporary never reached `node`.
            let old = node.0;
            node.0 = make_unique_false_expression_node();
            super::q::delete_node(old);
        }
        add_node(q, node.slot());
        q
    }
}

/// `std::make_unique<ExpressionNode>(std::make_unique<FalseExpression>())`:
/// the argument first, then the node.
fn make_unique_false_expression_node() -> *mut u8 {
    struct ExprSlot(*mut u8);
    impl Drop for ExprSlot {
        fn drop(&mut self) {
            // SAFETY: the slot holds null or a heap `Expression` that it alone owns.
            unsafe {
                if !self.0.is_null() {
                    super::inline::vdtor(self.0, 8);
                }
            }
        }
    }
    let mut e = ExprSlot(new_false_expression());
    // SAFETY: `p` is storage for an `ExpressionNode`; `e.0` is a live
    // `unique_ptr<Expression>`, moved from.
    let p = new_node(L::ExpressionNode_SIZE, |p| unsafe { expression_node_c1(p, &mut e.0) });
    drop(e);
    p
}

/// `Query& Query::links_to(ColKey, ObjKey)`
#[export_name = "_ZN5realm5Query8links_toENS_6ColKeyENS_6ObjKeyE"]
///
/// # Safety
/// `q` points to a live `Query` with its table set.
pub unsafe extern "C-unwind" fn links_to_key(q: *mut u8, col: i64, key: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut n = NodeSlot(links_to_key_node(C::Equal, col, key));
        add_node(q, n.slot());
        q
    }
}
/// `Query& Query::links_to(ColKey, ObjLink)`: `add_condition<Equal>(col, Mixed(link))`.
#[export_name = "_ZN5realm5Query8links_toENS_6ColKeyENS_7ObjLinkE"]
///
/// # Safety
/// `q` points to a live `Query` with its table set.
pub unsafe extern "C-unwind" fn links_to_link(q: *mut u8, col: i64, obj_key: i64, table_key: u64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let tk = table_key as u32;
        let m = if tk != u32::MAX >> 1 && obj_key != NULL_KEY {
            Mixed { m_type: MT_TYPED_LINK, _pad: 0, w: [obj_key as u64, tk as u64] }
        } else {
            MIXED_NULL
        };
        add_condition(q, col, C::Equal, V::Mixed(m))
    }
}
crate::narrow_identity!(ObjectIdArg, UuidArg);
