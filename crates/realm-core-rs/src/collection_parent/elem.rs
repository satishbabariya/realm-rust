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

use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::obj::{NULL_DOUBLE, NULL_FLOAT};
use crate::types::{data_type, Mixed};
pub(crate) use crate::types::{
    ObjLink as Link, OptBool, OptF32, OptF64, OptI64, Timestamp as Ts,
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

/// `Mixed(float)`: the null-float pattern is a null `Mixed`.
fn mixed_of_float(v: f32) -> Mixed<'static> {
    match v.to_bits() {
        NULL_FLOAT => Mixed::NULL,
        bits => Mixed::new(data_type::FLOAT, [bits.into(), 0]),
    }
}

/// `Mixed(double)`, as for a float.
fn mixed_of_double(v: f64) -> Mixed<'static> {
    if v.to_bits() == NULL_DOUBLE {
        Mixed::NULL
    } else {
        Mixed::from_double(v)
    }
}

/// `Mixed(Timestamp)`
fn mixed_of_timestamp(v: Ts) -> Mixed<'static> {
    if v.is_null {
        Mixed::NULL
    } else {
        Mixed::new(data_type::TIMESTAMP, [v.seconds as u64, u64::from(v.nanoseconds as u32)])
    }
}

/// `Mixed(Decimal128)`
fn mixed_of_decimal(v: Decimal128) -> Mixed<'static> {
    if v.is_null() {
        Mixed::NULL
    } else {
        Mixed::new(data_type::DECIMAL, v.w)
    }
}

/// The payload of a `Mixed`, as each type. The release build does not check the type.
fn first_bytes<const N: usize>(m: &Mixed) -> [u8; N] {
    *m.payload_bytes().first_chunk().expect("a payload has 16 bytes")
}

/// An aggregate-ready value: `RemoveOptional<T>` after `valid_for_agg`.
#[derive(Clone, Copy)]
pub(crate) enum Agg<'a> {
    I(i64),
    F(f32),
    D(f64),
    Dec(Decimal128),
    T(Ts),
    /// A `Mixed` element (`Minimum<Mixed>` compares with `Mixed::compare`).
    M(Mixed<'a>),
}

impl<'a> Agg<'a> {
    /// How this compares with a value of the same type.
    pub(crate) fn compare(&self, other: &Agg) -> Option<Ordering> {
        match (self, other) {
            (Agg::I(a), Agg::I(b)) => Some(a.cmp(b)),
            (Agg::F(a), Agg::F(b)) => a.partial_cmp(b),
            (Agg::D(a), Agg::D(b)) => a.partial_cmp(b),
            (Agg::Dec(a), Agg::Dec(b)) => Some(decimal128::compare(a, b).cmp(&0)),
            (Agg::T(a), Agg::T(b)) => Some(timestamp_key(a).cmp(&timestamp_key(b))),
            (Agg::M(a), Agg::M(b)) => Some(mixed::cmp(a, b)),
            _ => None,
        }
    }
    /// # Safety
    /// As for [`Mixed::outliving`].
    pub(crate) unsafe fn outliving<'b>(self) -> Agg<'b> {
        match self {
            Agg::I(v) => Agg::I(v),
            Agg::F(v) => Agg::F(v),
            Agg::D(v) => Agg::D(v),
            Agg::Dec(v) => Agg::Dec(v),
            Agg::T(v) => Agg::T(v),
            // SAFETY: same contract.
            Agg::M(v) => Agg::M(unsafe { v.outliving() }),
        }
    }

    /// `Mixed(value)`
    pub(crate) fn to_mixed(self) -> Mixed<'a> {
        match self {
            Agg::I(v) => Mixed::from_int(v),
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
    type V<'a>: Copy;
    /// `MinHelper<T>` / `MaxHelper<T>` are the real ones.
    const MINMAX: bool = false;
    /// `SumHelper<T>` / `AverageHelper<T>` are the real ones.
    const SUM: Option<SumKind> = None;
    /// `Set<Mixed>`: the `*_any` members pass the value through, and
    /// `do_insert`/`do_erase`/`do_clear` are the set.cpp specialisations.
    const MIXED: bool = false;

    /// `value_is_null(T)`
    fn is_null(_v: &Self::V<'_>) -> bool {
        false
    }
    /// How `a` compares with `b`. It is `None` if neither is `==` or `<` the other, or the other
    /// way around.
    fn compare(a: &Self::V<'_>, b: &Self::V<'_>) -> Option<Ordering>;
    /// `a == b`
    fn eq(a: &Self::V<'_>, b: &Self::V<'_>) -> bool {
        Self::compare(a, b) == Some(Ordering::Equal)
    }
    /// `a < b`
    fn lt(a: &Self::V<'_>, b: &Self::V<'_>) -> bool {
        Self::compare(a, b) == Some(Ordering::Less)
    }
    /// `BPlusTree<T>::default_value(nullable)`
    fn default_value<'a>(nullable: bool) -> Self::V<'a>;
    /// `Mixed(T)`
    fn to_mixed<'a>(v: Self::V<'a>) -> Mixed<'a>;
    /// `value.get<RemoveOptional<T>>()`, wrapped back into `T` (the release
    /// build does not check the type).
    fn from_mixed<'a>(m: &Mixed<'a>) -> Self::V<'a>;
    /// `valid_for_agg` and the optional's value.
    fn agg<'a>(_v: &Self::V<'a>) -> Option<Agg<'a>> {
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
    type V<'a> = i64;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Int);
    fn compare(a: &i64, b: &i64) -> Option<Ordering> {
        Some(a.cmp(b))
    }
    fn default_value<'a>(_: bool) -> Self::V<'a> {
        0
    }
    fn to_mixed<'a>(v: i64) -> Mixed<'a> {
        Mixed::from_int(v)
    }
    fn from_mixed(m: &Mixed) -> i64 {
        m.int_val()
    }
    fn agg<'a>(v: &i64) -> Option<Agg<'a>> {
        Some(Agg::I(*v))
    }
}

impl Elem for Bool {
    type V<'a> = bool;
    fn compare(a: &bool, b: &bool) -> Option<Ordering> {
        Some(a.cmp(b))
    }
    fn default_value<'a>(_: bool) -> Self::V<'a> {
        false
    }
    fn to_mixed<'a>(v: bool) -> Mixed<'a> {
        Mixed::from_bool(v)
    }
    fn from_mixed(m: &Mixed) -> bool {
        m.payload()[0] as u8 != 0
    }
}

impl Elem for F32 {
    type V<'a> = f32;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Double);
    fn is_null(v: &f32) -> bool {
        v.to_bits() == NULL_FLOAT
    }
    fn compare(a: &f32, b: &f32) -> Option<Ordering> {
        a.partial_cmp(b)
    }
    fn default_value<'a>(_: bool) -> Self::V<'a> {
        0.0
    }
    fn to_mixed<'a>(v: f32) -> Mixed<'a> {
        mixed_of_float(v)
    }
    fn from_mixed(m: &Mixed) -> f32 {
        f32::from_bits(m.payload()[0] as u32)
    }
    /// The null pattern is a NaN too.
    fn agg<'a>(v: &f32) -> Option<Agg<'a>> {
        (!v.is_nan()).then_some(Agg::F(*v))
    }
}

impl Elem for F64 {
    type V<'a> = f64;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Double);
    fn is_null(v: &f64) -> bool {
        v.to_bits() == NULL_DOUBLE
    }
    fn compare(a: &f64, b: &f64) -> Option<Ordering> {
        a.partial_cmp(b)
    }
    fn default_value<'a>(_: bool) -> Self::V<'a> {
        0.0
    }
    fn to_mixed<'a>(v: f64) -> Mixed<'a> {
        mixed_of_double(v)
    }
    fn from_mixed(m: &Mixed) -> f64 {
        f64::from_bits(m.payload()[0])
    }
    fn agg<'a>(v: &f64) -> Option<Agg<'a>> {
        (!v.is_nan()).then_some(Agg::D(*v))
    }
}

impl Elem for TsE {
    type V<'a> = Ts;
    const MINMAX: bool = true;
    fn is_null(v: &Ts) -> bool {
        v.is_null
    }
    fn compare(a: &Ts, b: &Ts) -> Option<Ordering> {
        Some(timestamp_key(a).cmp(&timestamp_key(b)))
    }
    fn default_value<'a>(nullable: bool) -> Self::V<'a> {
        // `Timestamp{}` is null; `Timestamp{0, 0}` is the epoch.
        Ts { seconds: 0, nanoseconds: 0, is_null: nullable }
    }
    fn to_mixed<'a>(v: Ts) -> Mixed<'a> {
        mixed_of_timestamp(v)
    }
    fn from_mixed(m: &Mixed) -> Ts {
        let [seconds, rest] = m.payload();
        Ts { seconds: seconds as i64, nanoseconds: rest as i32, is_null: (rest >> 32) as u8 != 0 }
    }
    fn agg<'a>(v: &Ts) -> Option<Agg<'a>> {
        (!v.is_null).then_some(Agg::T(*v))
    }
}

impl Elem for OidE {
    type V<'a> = Oid;
    fn compare(a: &Oid, b: &Oid) -> Option<Ordering> {
        Some(a.0.cmp(&b.0))
    }
    fn default_value<'a>(_: bool) -> Self::V<'a> {
        Oid([0; 12])
    }
    fn to_mixed<'a>(v: Oid) -> Mixed<'a> {
        Mixed::from_bytes(data_type::OBJECT_ID, &v.0)
    }
    fn from_mixed(m: &Mixed) -> Oid {
        Oid(first_bytes(m))
    }
}

impl Elem for Dec {
    type V<'a> = Decimal128;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Decimal);
    fn is_null(v: &Decimal128) -> bool {
        v.is_null()
    }
    fn compare(a: &Decimal128, b: &Decimal128) -> Option<Ordering> {
        if decimal128::eq(a, b) {
            Some(Ordering::Equal)
        } else {
            decimal128::lt(a, b).then_some(Ordering::Less)
        }
    }
    fn default_value<'a>(nullable: bool) -> Self::V<'a> {
        // `nullable ? Decimal128(realm::null()) : Decimal128(0)`
        if nullable {
            Decimal128::null()
        } else {
            Decimal128::from_int(0)
        }
    }
    fn to_mixed<'a>(v: Decimal128) -> Mixed<'a> {
        mixed_of_decimal(v)
    }
    fn from_mixed(m: &Mixed) -> Decimal128 {
        Decimal128 { w: m.payload() }
    }
    /// Null is a NaN too.
    fn agg<'a>(v: &Decimal128) -> Option<Agg<'a>> {
        (!v.is_nan()).then_some(Agg::Dec(*v))
    }
}

impl Elem for UuidE {
    type V<'a> = Uuid;
    fn compare(a: &Uuid, b: &Uuid) -> Option<Ordering> {
        Some(a.0.cmp(&b.0))
    }
    fn default_value<'a>(_: bool) -> Self::V<'a> {
        Uuid([0; 16])
    }
    fn to_mixed<'a>(v: Uuid) -> Mixed<'a> {
        Mixed::from_bytes(data_type::UUID, &v.0)
    }
    fn from_mixed(m: &Mixed) -> Uuid {
        Uuid(m.payload_bytes())
    }
}

impl Elem for LinkE {
    type V<'a> = Link;
    fn is_null(v: &Link) -> bool {
        !v.truthy()
    }
    fn compare(a: &Link, b: &Link) -> Option<Ordering> {
        Some((a.table, a.key).cmp(&(b.table, b.key)))
    }
    fn default_value<'a>(_: bool) -> Self::V<'a> {
        Link::NULL
    }
    fn to_mixed<'a>(v: Link) -> Mixed<'a> {
        if v.truthy() {
            Mixed::new(data_type::TYPED_LINK, v.payload())
        } else {
            Mixed::NULL
        }
    }
    fn from_mixed(m: &Mixed) -> Link {
        Link::new(m.int_val(), m.payload()[1] as u32)
    }
}

/// `$Opt` holds `std::optional<T>` as `$V`, for the `T` of `$E`. A disengaged value is null, and
/// the smallest. `$get` and `$put` convert between the value in `$V` and `T`.
macro_rules! optional {
    ($($Opt:ident: $V:ident of $E:ident, $get:expr, $put:expr;)*) => {$(
        impl $Opt {
            pub(crate) fn unpack(v: $V) -> Option<<$E as Elem>::V<'static>> {
                v.engaged.then_some($get(v.v))
            }
            pub(crate) fn pack(v: Option<<$E as Elem>::V<'static>>) -> $V {
                $V { v: $put(v.unwrap_or($E::default_value(false))), engaged: v.is_some() }
            }
        }

        impl Elem for $Opt {
            type V<'a> = $V;
            const MINMAX: bool = $E::MINMAX;
            const SUM: Option<SumKind> = $E::SUM;
            fn is_null(v: &$V) -> bool {
                !v.engaged
            }
            fn compare(a: &$V, b: &$V) -> Option<Ordering> {
                match (Self::unpack(*a), Self::unpack(*b)) {
                    (Some(a), Some(b)) => $E::compare(&a, &b),
                    (a, b) => Some(a.is_some().cmp(&b.is_some())),
                }
            }
            fn default_value<'a>(nullable: bool) -> Self::V<'a> {
                Self::pack((!nullable).then_some($E::default_value(false)))
            }
            fn to_mixed<'a>(v: $V) -> Mixed<'a> {
                Self::unpack(v).map_or(Mixed::NULL, $E::to_mixed)
            }
            fn from_mixed(m: &Mixed) -> $V {
                Self::pack(Some($E::from_mixed(m)))
            }
            fn agg<'a>(v: &$V) -> Option<Agg<'a>> {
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

/// Strings and binaries.
macro_rules! bytes {
    ($($E:ident: $to_mixed:ident;)*) => {$(
        impl Elem for $E {
            type V<'a> = Option<&'a [u8]>;
            fn is_null(v: &Option<&[u8]>) -> bool {
                v.is_none()
            }
            /// Null is smallest, then unsigned bytes, then length.
            fn compare(a: &Option<&[u8]>, b: &Option<&[u8]>) -> Option<Ordering> {
                Some(a.cmp(b))
            }
            fn default_value<'a>(nullable: bool) -> Self::V<'a> {
                (!nullable).then_some(b"")
            }
            fn to_mixed<'a>(v: Self::V<'a>) -> Mixed<'a> {
                Mixed::$to_mixed(v)
            }
            fn from_mixed<'a>(m: &Mixed<'a>) -> Option<&'a [u8]> {
                m.bytes()
            }
        }
    )*};
}
bytes! {
    StrE: text;
    BinE: binary;
}

impl Elem for MixE {
    type V<'a> = Mixed<'a>;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Mixed);
    const MIXED: bool = true;
    fn is_null(v: &Mixed) -> bool {
        v.is_null()
    }
    fn compare(a: &Mixed, b: &Mixed) -> Option<Ordering> {
        Some(mixed::cmp(a, b))
    }
    fn default_value<'a>(_: bool) -> Self::V<'a> {
        Mixed::NULL
    }
    fn to_mixed<'a>(v: Self::V<'a>) -> Mixed<'a> {
        v
    }
    fn from_mixed<'a>(m: &Mixed<'a>) -> Mixed<'a> {
        *m
    }
    /// `valid_for_agg(Mixed)`: not null, and not a NaN decimal.
    fn agg<'a>(v: &Self::V<'a>) -> Option<Agg<'a>> {
        let is_nan = v.is_type(data_type::DECIMAL) && v.decimal_val().is_nan();
        (!v.is_null() && !is_nan).then_some(Agg::M(*v))
    }
}
