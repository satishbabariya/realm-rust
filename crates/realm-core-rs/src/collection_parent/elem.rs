//! The element types of lists and sets, as one trait: how `T` is passed, compared, turned into a
//! `Mixed` and aggregated. `crate::bpt` adds how a `BPlusTree<T>` stores them.
//!
//! Values cross the C ABI by value exactly as the C++ passes them (SysV
//! classification of the trivially copyable `T`): `optional<UUID>` (17 bytes)
//! in memory, everything else in registers. The `repr(C)` mirrors below give
//! Rust the same classification.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cmp::Ordering;

use super::M;
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::obj::{NULL_DOUBLE, NULL_FLOAT};
use crate::types::data_type;
pub(crate) use crate::types::{
    ObjLink as Link, OptBool, OptF32, OptF64, OptI64, StringData as Str, Timestamp as Ts,
};
use crate::{decimal128, mixed};

/// `realm::ObjectId`
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Oid(pub [u8; 12]);
/// `std::optional<ObjectId>`
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct OptOid {
    pub v: Oid,
    pub engaged: bool,
}
/// `realm::UUID`
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Uuid(pub [u8; 16]);
/// `std::optional<UUID>`
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct OptUuid {
    pub v: Uuid,
    pub engaged: bool,
}
const _: () = {
    assert!(size_of::<Oid>() == L::ObjectId_SIZE && size_of::<Uuid>() == L::UUID_SIZE);
    assert!(size_of::<OptOid>() == L::OPTIONAL_OBJECTID_SIZE && size_of::<OptUuid>() == L::OPTIONAL_UUID_SIZE);
};
crate::narrow_identity!(OptI64, OptBool, OptF32, OptF64, Oid, OptOid, Uuid, OptUuid, Link);

/// A `Mixed` with up to 16 bytes of payload.
fn mixed_of_bytes(data_type: i32, bytes: &[u8]) -> M {
    let mut payload = [0; 16];
    payload[..bytes.len()].copy_from_slice(bytes);
    let payload = u128::from_le_bytes(payload);
    M::new(data_type, [payload as u64, (payload >> 64) as u64])
}

/// `Mixed(float)`: the null-float pattern is a null `Mixed`.
fn mixed_of_float(v: f32) -> M {
    match v.to_bits() {
        NULL_FLOAT => M::NULL,
        bits => M::new(data_type::FLOAT, [bits.into(), 0]),
    }
}

/// `Mixed(double)`, as for a float.
fn mixed_of_double(v: f64) -> M {
    if v.to_bits() == NULL_DOUBLE {
        M::NULL
    } else {
        M::from_double(v)
    }
}

/// `Mixed(Timestamp)`
fn mixed_of_timestamp(v: Ts) -> M {
    if v.is_null {
        M::NULL
    } else {
        M::new(data_type::TIMESTAMP, [v.seconds as u64, u64::from(v.nanoseconds as u32)])
    }
}

/// `Mixed(Decimal128)`
fn mixed_of_decimal(v: Decimal128) -> M {
    if v.is_null() {
        M::NULL
    } else {
        M::new(data_type::DECIMAL, v.w)
    }
}

/// The payload of a `Mixed`, as each type. The release build does not check the type.
fn first_bytes<const N: usize>(m: &M) -> [u8; N] {
    *m.payload_bytes().first_chunk().expect("a payload has 16 bytes")
}

/// An aggregate-ready value: `RemoveOptional<T>` after `valid_for_agg`. The data of a `Mixed` must
/// be readable to compare it.
#[derive(Clone, Copy)]
pub(crate) enum Agg {
    I(i64),
    F(f32),
    D(f64),
    Dec(Decimal128),
    T(Ts),
    /// A `Mixed` element (`Minimum<Mixed>` compares with `Mixed::compare`).
    M(M),
}

impl Agg {
    /// How this compares with a value of the same type.
    ///
    /// # Safety
    /// The data of a string or binary in either must be readable.
    pub(crate) unsafe fn compare(&self, other: &Agg) -> Option<Ordering> {
        match (self, other) {
            (Agg::I(a), Agg::I(b)) => Some(a.cmp(b)),
            (Agg::F(a), Agg::F(b)) => a.partial_cmp(b),
            (Agg::D(a), Agg::D(b)) => a.partial_cmp(b),
            (Agg::Dec(a), Agg::Dec(b)) => Some(decimal128::compare(a, b).cmp(&0)),
            (Agg::T(a), Agg::T(b)) => Some(timestamp_key(a).cmp(&timestamp_key(b))),
            // SAFETY: same contract.
            (Agg::M(a), Agg::M(b)) => unsafe { Some(mixed::compare(a, b).cmp(&0)) },
            _ => None,
        }
    }
    /// `Mixed(value)`
    pub(crate) fn to_mixed(self) -> M {
        match self {
            Agg::I(v) => M::from_int(v),
            Agg::F(v) => mixed_of_float(v),
            Agg::D(v) => mixed_of_double(v),
            Agg::Dec(v) => mixed_of_decimal(v),
            Agg::T(v) => mixed_of_timestamp(v),
            Agg::M(v) => v,
        }
    }
}

/// `Sum<RemoveOptional<T>>::ResultType` accumulation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SumKind {
    /// `int64_t`, wrapping, every value counted.
    Int,
    /// `double` (float and double elements).
    Double,
    Decimal,
    /// `Sum<Mixed>`: `accumulate_numeric_to` into a `Decimal128`.
    Mixed,
}

pub(crate) trait Elem: 'static {
    type V: Copy;
    /// `MinHelper<T>` / `MaxHelper<T>` are the real ones.
    const MINMAX: bool = false;
    /// `SumHelper<T>` / `AverageHelper<T>` are the real ones.
    const SUM: Option<SumKind> = None;
    /// `ObjLink` sets keep backlinks: `do_insert`/`do_erase` are the set.cpp
    /// members, and inserting a null link into a non-nullable set throws.
    const LINK: bool = false;
    /// `Set<Mixed>`: the `*_any` members pass the value through, and
    /// `do_insert`/`do_erase`/`do_clear` are the set.cpp specialisations.
    const MIXED: bool = false;

    /// `value_is_null(T)`
    fn is_null(_v: &Self::V) -> bool {
        false
    }
    /// How `a` compares with `b`. It is `None` if neither is `==` or `<` the other, or the other
    /// way around.
    ///
    /// # Safety
    /// The data of a string or binary, also in a `Mixed`, must be readable.
    unsafe fn compare(a: &Self::V, b: &Self::V) -> Option<Ordering>;
    /// `a == b`
    ///
    /// # Safety
    /// As for [`compare`](Self::compare).
    unsafe fn eq(a: &Self::V, b: &Self::V) -> bool {
        // SAFETY: same contract.
        unsafe { Self::compare(a, b) == Some(Ordering::Equal) }
    }
    /// `a < b`
    ///
    /// # Safety
    /// As for [`compare`](Self::compare).
    unsafe fn lt(a: &Self::V, b: &Self::V) -> bool {
        // SAFETY: same contract.
        unsafe { Self::compare(a, b) == Some(Ordering::Less) }
    }
    /// `BPlusTree<T>::default_value(nullable)`
    fn default_value(nullable: bool) -> Self::V;
    /// `Mixed(T)`
    fn to_mixed(v: Self::V) -> M;
    /// `value.get<RemoveOptional<T>>()`, wrapped back into `T` (the release
    /// build does not check the type).
    fn from_mixed(m: &M) -> Self::V;
    /// `valid_for_agg` and the optional's value.
    fn agg(_v: &Self::V) -> Option<Agg> {
        None
    }
}

/// The order of `Timestamp`: null first.
fn timestamp_key(v: &Ts) -> Option<(i64, i32)> {
    (!v.is_null).then_some((v.seconds, v.nanoseconds))
}

pub(crate) struct I64;
pub(crate) struct Bool;
pub(crate) struct F32;
pub(crate) struct F64;
pub(crate) struct TsE;
pub(crate) struct OidE;
pub(crate) struct Dec;
pub(crate) struct UuidE;
pub(crate) struct LinkE;
pub(crate) struct OptI64E;
pub(crate) struct OptBoolE;
pub(crate) struct OptF32E;
pub(crate) struct OptF64E;
pub(crate) struct OptOidE;
pub(crate) struct OptUuidE;
pub(crate) struct StrE;
pub(crate) struct BinE;
pub(crate) struct MixE;

impl Elem for I64 {
    type V = i64;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Int);
    unsafe fn compare(a: &i64, b: &i64) -> Option<Ordering> {
        Some(a.cmp(b))
    }
    fn default_value(_: bool) -> i64 {
        0
    }
    fn to_mixed(v: i64) -> M {
        M::from_int(v)
    }
    fn from_mixed(m: &M) -> i64 {
        m.int_val()
    }
    fn agg(v: &i64) -> Option<Agg> {
        Some(Agg::I(*v))
    }
}

impl Elem for Bool {
    type V = bool;
    unsafe fn compare(a: &bool, b: &bool) -> Option<Ordering> {
        Some(a.cmp(b))
    }
    fn default_value(_: bool) -> bool {
        false
    }
    fn to_mixed(v: bool) -> M {
        M::from_bool(v)
    }
    fn from_mixed(m: &M) -> bool {
        m.w[0] as u8 != 0
    }
}

impl Elem for F32 {
    type V = f32;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Double);
    fn is_null(v: &f32) -> bool {
        v.to_bits() == NULL_FLOAT
    }
    unsafe fn compare(a: &f32, b: &f32) -> Option<Ordering> {
        a.partial_cmp(b)
    }
    fn default_value(_: bool) -> f32 {
        0.0
    }
    fn to_mixed(v: f32) -> M {
        mixed_of_float(v)
    }
    fn from_mixed(m: &M) -> f32 {
        f32::from_bits(m.w[0] as u32)
    }
    /// The null pattern is a NaN too.
    fn agg(v: &f32) -> Option<Agg> {
        (!v.is_nan()).then_some(Agg::F(*v))
    }
}

impl Elem for F64 {
    type V = f64;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Double);
    fn is_null(v: &f64) -> bool {
        v.to_bits() == NULL_DOUBLE
    }
    unsafe fn compare(a: &f64, b: &f64) -> Option<Ordering> {
        a.partial_cmp(b)
    }
    fn default_value(_: bool) -> f64 {
        0.0
    }
    fn to_mixed(v: f64) -> M {
        mixed_of_double(v)
    }
    fn from_mixed(m: &M) -> f64 {
        f64::from_bits(m.w[0])
    }
    fn agg(v: &f64) -> Option<Agg> {
        (!v.is_nan()).then_some(Agg::D(*v))
    }
}

impl Elem for TsE {
    type V = Ts;
    const MINMAX: bool = true;
    fn is_null(v: &Ts) -> bool {
        v.is_null
    }
    unsafe fn compare(a: &Ts, b: &Ts) -> Option<Ordering> {
        Some(timestamp_key(a).cmp(&timestamp_key(b)))
    }
    fn default_value(nullable: bool) -> Ts {
        // `Timestamp{}` is null; `Timestamp{0, 0}` is the epoch.
        Ts { seconds: 0, nanoseconds: 0, is_null: nullable }
    }
    fn to_mixed(v: Ts) -> M {
        mixed_of_timestamp(v)
    }
    fn from_mixed(m: &M) -> Ts {
        let [seconds, rest] = m.w;
        Ts { seconds: seconds as i64, nanoseconds: rest as i32, is_null: (rest >> 32) as u8 != 0 }
    }
    fn agg(v: &Ts) -> Option<Agg> {
        (!v.is_null).then_some(Agg::T(*v))
    }
}

impl Elem for OidE {
    type V = Oid;
    unsafe fn compare(a: &Oid, b: &Oid) -> Option<Ordering> {
        Some(a.0.cmp(&b.0))
    }
    fn default_value(_: bool) -> Oid {
        Oid([0; 12])
    }
    fn to_mixed(v: Oid) -> M {
        mixed_of_bytes(data_type::OBJECT_ID, &v.0)
    }
    fn from_mixed(m: &M) -> Oid {
        Oid(first_bytes(m))
    }
}

impl Elem for Dec {
    type V = Decimal128;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Decimal);
    fn is_null(v: &Decimal128) -> bool {
        v.is_null()
    }
    unsafe fn compare(a: &Decimal128, b: &Decimal128) -> Option<Ordering> {
        if decimal128::eq(a, b) {
            Some(Ordering::Equal)
        } else {
            decimal128::lt(a, b).then_some(Ordering::Less)
        }
    }
    fn default_value(nullable: bool) -> Decimal128 {
        // `nullable ? Decimal128(realm::null()) : Decimal128(0)`
        if nullable {
            Decimal128::null()
        } else {
            Decimal128::from_int(0)
        }
    }
    fn to_mixed(v: Decimal128) -> M {
        mixed_of_decimal(v)
    }
    fn from_mixed(m: &M) -> Decimal128 {
        Decimal128 { w: m.w }
    }
    /// Null is a NaN too.
    fn agg(v: &Decimal128) -> Option<Agg> {
        (!v.is_nan()).then_some(Agg::Dec(*v))
    }
}

impl Elem for UuidE {
    type V = Uuid;
    unsafe fn compare(a: &Uuid, b: &Uuid) -> Option<Ordering> {
        Some(a.0.cmp(&b.0))
    }
    fn default_value(_: bool) -> Uuid {
        Uuid([0; 16])
    }
    fn to_mixed(v: Uuid) -> M {
        mixed_of_bytes(data_type::UUID, &v.0)
    }
    fn from_mixed(m: &M) -> Uuid {
        Uuid(m.payload_bytes())
    }
}

impl Elem for LinkE {
    type V = Link;
    const LINK: bool = true;
    fn is_null(v: &Link) -> bool {
        !v.truthy()
    }
    unsafe fn compare(a: &Link, b: &Link) -> Option<Ordering> {
        Some((a.table, a.key).cmp(&(b.table, b.key)))
    }
    fn default_value(_: bool) -> Link {
        Link::NULL
    }
    fn to_mixed(v: Link) -> M {
        if v.truthy() {
            M::new(data_type::TYPED_LINK, v.payload())
        } else {
            M::NULL
        }
    }
    fn from_mixed(m: &M) -> Link {
        Link::new(m.int_val(), m.w[1] as u32)
    }
}

/// `$Opt` holds `std::optional<T>` as `$V`, for the `T` of `$E`. A disengaged value is null, and
/// the smallest. `$get` and `$put` convert between the value in `$V` and `T`.
macro_rules! optional {
    ($($Opt:ident: $V:ident of $E:ident, $get:expr, $put:expr;)*) => {$(
        impl $Opt {
            pub(crate) fn unpack(v: $V) -> Option<<$E as Elem>::V> {
                v.engaged.then_some($get(v.v))
            }
            pub(crate) fn pack(v: Option<<$E as Elem>::V>) -> $V {
                $V { v: $put(v.unwrap_or($E::default_value(false))), engaged: v.is_some() }
            }
        }

        impl Elem for $Opt {
            type V = $V;
            const MINMAX: bool = $E::MINMAX;
            const SUM: Option<SumKind> = $E::SUM;
            fn is_null(v: &$V) -> bool {
                !v.engaged
            }
            unsafe fn compare(a: &$V, b: &$V) -> Option<Ordering> {
                match (Self::unpack(*a), Self::unpack(*b)) {
                    // SAFETY: same contract.
                    (Some(a), Some(b)) => unsafe { $E::compare(&a, &b) },
                    (a, b) => Some(a.is_some().cmp(&b.is_some())),
                }
            }
            fn default_value(nullable: bool) -> $V {
                Self::pack((!nullable).then_some($E::default_value(false)))
            }
            fn to_mixed(v: $V) -> M {
                Self::unpack(v).map_or(M::NULL, $E::to_mixed)
            }
            fn from_mixed(m: &M) -> $V {
                Self::pack(Some($E::from_mixed(m)))
            }
            fn agg(v: &$V) -> Option<Agg> {
                Self::unpack(*v).and_then(|v| $E::agg(&v))
            }
        }
    )*};
}
optional! {
    OptI64E: OptI64 of I64, |v| v, |v| v;
    OptBoolE: OptBool of Bool, |v| v != 0, u8::from;
    OptF32E: OptF32 of F32, |v| v, |v| v;
    OptF64E: OptF64 of F64, |v| v, |v| v;
    OptOidE: OptOid of OidE, |v| v, |v| v;
    OptUuidE: OptUuid of UuidE, |v| v, |v| v;
}

/// The `""` literal of `BPlusTree<StringData>::default_value(false)`.
static EMPTY: u8 = 0;

/// Strings and binaries, which both have the layout of `StringData`.
macro_rules! bytes {
    ($($E:ident: $data_type:expr;)*) => {$(
        impl Elem for $E {
            type V = Str;
            fn is_null(v: &Str) -> bool {
                v.is_null()
            }
            /// Null is smallest, then unsigned bytes, then length.
            unsafe fn compare(a: &Str, b: &Str) -> Option<Ordering> {
                // SAFETY: same contract.
                unsafe { Some(a.as_bytes().cmp(&b.as_bytes())) }
            }
            fn default_value(nullable: bool) -> Str {
                if nullable {
                    Str::NULL
                } else {
                    Str { data: &raw const EMPTY, size: 0 }
                }
            }
            fn to_mixed(v: Str) -> M {
                if v.is_null() {
                    M::NULL
                } else {
                    M::new($data_type, [v.data as u64, v.size as u64])
                }
            }
            fn from_mixed(m: &M) -> Str {
                m.get_string()
            }
        }
    )*};
}
bytes! {
    StrE: data_type::STRING;
    BinE: data_type::BINARY;
}

impl Elem for MixE {
    type V = M;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Mixed);
    const MIXED: bool = true;
    fn is_null(v: &M) -> bool {
        v.is_null()
    }
    unsafe fn compare(a: &M, b: &M) -> Option<Ordering> {
        // SAFETY: same contract.
        unsafe { Some(mixed::compare(a, b).cmp(&0)) }
    }
    fn default_value(_: bool) -> M {
        M::NULL
    }
    fn to_mixed(v: M) -> M {
        v
    }
    fn from_mixed(m: &M) -> M {
        *m
    }
    /// `valid_for_agg(Mixed)`: not null, and not a NaN decimal.
    fn agg(v: &M) -> Option<Agg> {
        let is_nan = v.is_type(data_type::DECIMAL) && Decimal128 { w: v.w }.is_nan();
        (!v.is_null() && !is_nan).then_some(Agg::M(*v))
    }
}
