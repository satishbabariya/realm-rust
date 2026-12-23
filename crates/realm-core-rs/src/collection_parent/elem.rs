//! The fifteen element types of the `Set<T>` instantiations collection_parent
//! defines, as one trait: how `T` is passed, compared, turned into a `Mixed`,
//! read from and inserted into its `BPlusTree<T>`, and aggregated.
//!
//! Values cross the C ABI by value exactly as the C++ passes them (SysV
//! classification of the trivially copyable `T`): `optional<UUID>` (17 bytes)
//! in memory, everything else in registers. The `repr(C)` mirrors below give
//! Rust the same classification.
//!
//! The tree's members that the header leaves out of line in other units
//! (`BPlusTree<T>::get_uncached`, the `insert` lambda's `FunctionRef`
//! trampoline, the tree and leaf vtables) are referenced weakly: their first
//! definer in archive order can be an already ported member, and a weak
//! reference never extracts one (JOURNAL, unit 94).

use super::M;
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;

const _: () = assert!(L::Timestamp_SIZE == 16 && L::Timestamp_m_nanoseconds == 8 && L::Timestamp_m_is_null == 12);
const _: () = assert!(L::ObjectId_SIZE == 12 && L::UUID_SIZE == 16 && L::OPTIONAL_UUID_SIZE == 17);
const _: () = assert!(L::Decimal128_SIZE == 16);
const _: () = assert!(L::ObjLink_m_obj_key == 0 && L::ObjLink_m_table_key == 8);

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct OptI64 {
    pub v: i64,
    pub e: bool,
}
/// `std::optional<bool>`; the payload byte is read as `u8` because it is
/// unspecified while disengaged.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct OptBool {
    pub v: u8,
    pub e: bool,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct OptF32 {
    pub v: f32,
    pub e: bool,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct OptF64 {
    pub v: f64,
    pub e: bool,
}
/// `Timestamp`
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Ts {
    pub s: i64,
    pub n: i32,
    pub null: bool,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Oid(pub [u8; 12]);
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct OptOid {
    pub v: Oid,
    pub e: bool,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Uuid(pub [u8; 16]);
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct OptUuid {
    pub v: Uuid,
    pub e: bool,
}
/// `ObjLink`
/// `StringData` / `BinaryData`: `{data, size}`, in two registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Str {
    pub data: *const u8,
    pub size: usize,
}
const _: () = assert!(core::mem::size_of::<Str>() == 16);
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Link {
    pub key: i64,
    pub table: u32,
}

const _: () = assert!(core::mem::size_of::<OptI64>() == 16 && core::mem::size_of::<OptBool>() == 2);
const _: () = assert!(core::mem::size_of::<OptF32>() == 8 && core::mem::size_of::<OptF64>() == 16);
const _: () = assert!(core::mem::size_of::<Ts>() == L::Timestamp_SIZE);
const _: () = assert!(core::mem::size_of::<OptOid>() == 13 && core::mem::align_of::<OptOid>() == 1);
const _: () = assert!(core::mem::size_of::<OptUuid>() == L::OPTIONAL_UUID_SIZE);
const _: () = assert!(core::mem::size_of::<Link>() == 16 && core::mem::size_of::<Decimal128>() == 16);

// Stored `Mixed::m_type` values (`DataType + 1`).
pub(crate) const MT_INT: u32 = L::Mixed_TYPE_INT as u32;
pub(crate) const MT_BOOL: u32 = 2;
pub(crate) const MT_TIMESTAMP: u32 = L::Mixed_TYPE_TIMESTAMP;
pub(crate) const MT_FLOAT: u32 = L::Mixed_TYPE_FLOAT;
pub(crate) const MT_DOUBLE: u32 = L::Mixed_TYPE_DOUBLE;
pub(crate) const MT_DECIMAL: u32 = L::Mixed_TYPE_DECIMAL + 1;
pub(crate) const MT_OBJECTID: u32 = L::Mixed_TYPE_OBJECTID;
pub(crate) const MT_TYPEDLINK: u32 = L::Mixed_TYPE_TYPEDLINK;
pub(crate) const MT_UUID: u32 = L::Mixed_TYPE_UUID;
const _: () = assert!(MT_INT == 1 && MT_TIMESTAMP == 9 && MT_FLOAT == 10 && MT_DOUBLE == 11);
const _: () = assert!(MT_DECIMAL == 12 && MT_OBJECTID == 16 && MT_TYPEDLINK == 17 && MT_UUID == 18);

const NULL_FLOAT: u32 = crate::obj::NULL_FLOAT;
const NULL_DOUBLE: u64 = crate::obj::NULL_DOUBLE;

impl M {
    #[inline]
    pub(crate) fn with<T: Copy>(t: u32, v: T) -> M {
        let mut m = M { m_type: t, _pad: 0, w: [0; 2] };
        unsafe { (m.w.as_mut_ptr() as *mut T).write_unaligned(v) };
        m
    }
    #[inline]
    pub(crate) fn val<T: Copy>(&self) -> T {
        unsafe { (self.w.as_ptr() as *const T).read_unaligned() }
    }
    /// `Mixed(float)`: the null-float pattern is a null `Mixed`.
    pub(crate) fn float(v: f32) -> M {
        if v.to_bits() == NULL_FLOAT {
            M::NULL
        } else {
            M::with(MT_FLOAT, v)
        }
    }
    /// `Mixed(double)`
    pub(crate) fn double(v: f64) -> M {
        if v.to_bits() == NULL_DOUBLE {
            M::NULL
        } else {
            M::with(MT_DOUBLE, v)
        }
    }
    /// `Mixed(Timestamp)`
    pub(crate) fn ts(v: Ts) -> M {
        if v.null {
            M::NULL
        } else {
            M::with(MT_TIMESTAMP, v)
        }
    }
    /// `Mixed(Decimal128)`
    pub(crate) fn dec(v: Decimal128) -> M {
        if unsafe { crate::decimal128::is_null(&v) } {
            M::NULL
        } else {
            M::with(MT_DECIMAL, v)
        }
    }
}

/// The leaf array a `BPlusTree<T>::LeafNode` derives from, which fixes the
/// tree's inline constructor (`init_from_parent`'s `new BPlusTree<T>(alloc)`).
pub(crate) enum Leaf {
    /// `ArrayInteger` / `ArrayIntNull` / `ArrayBool` / `ArrayBoolNull`:
    /// `Array` at +0x50, then the `ArrayPayload` vptr.
    Int,
    /// `BasicArray(Null)<float|double>`: `Node` at +0x50, then the
    /// `ArrayPayload` vptr.
    Float,
    /// `ArrayFixedBytes(Null)` / `ArrayDecimal128` / `ArrayTypedLink`: the
    /// `ArrayPayload` vptr at +0x50, then `Array`; the second vptr is the
    /// primary one plus this offset.
    Fixed(usize),
    /// `ArrayTimestamp`, whose constructor is out of line.
    Timestamp,
    /// `ArrayString` / `ArrayBinary`: out-of-line constructor, one more vptr.
    Str,
    Bin,
    /// `ArrayMixed`: out-of-line constructor, the same vptr stores as
    /// `ArrayTimestamp`.
    Mixed,
}

/// An aggregate-ready value: `RemoveOptional<T>` after `valid_for_agg`.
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
    /// `sizeof(BPlusTree<T>)`
    const TREE_SIZE: usize;
    const LEAF: Leaf;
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

    unsafe fn tree_vt() -> *const u8;
    unsafe fn leaf_vt() -> *const u8;
    /// `BPlusTree<T>::get_uncached(n)`
    unsafe fn get_uncached(tree: *const u8, n: usize) -> Self::V;
    /// The `FunctionRef` trampoline of `BPlusTree<T>::insert`'s lambda.
    fn insert_fun() -> *const u8;
    /// `value_is_null(T)`
    fn is_null(_v: &Self::V) -> bool {
        false
    }
    fn eq(a: &Self::V, b: &Self::V) -> bool;
    fn lt(a: &Self::V, b: &Self::V) -> bool;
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

/// Weak references to the tree members other units define, and GOT getters
/// for the vtables.
macro_rules! tree_syms {
    ($($vt:ident, $lvt:ident, $tvt_sym:literal, $lvt_sym:literal, $get:literal, $fun:literal;)*) => {
        core::arch::global_asm!(
            $(
                concat!(".weak ", $tvt_sym),
                concat!(".weak ", $lvt_sym),
                concat!(".weak ", $get),
                concat!(".weak ", $fun),
                concat!(".text\n.globl realm_rs_cp_", stringify!($vt), "\n.type realm_rs_cp_", stringify!($vt),
                    ",@function\n.p2align 4\nrealm_rs_cp_", stringify!($vt), ":\n    movq ", $tvt_sym,
                    "@GOTPCREL(%rip), %rax\n    ret"),
                concat!(".text\n.globl realm_rs_cp_", stringify!($lvt), "\n.type realm_rs_cp_", stringify!($lvt),
                    ",@function\n.p2align 4\nrealm_rs_cp_", stringify!($lvt), ":\n    movq ", $lvt_sym,
                    "@GOTPCREL(%rip), %rax\n    ret"),
            )*
            options(att_syntax)
        );
    };
}

tree_syms! {
    vt_l, lvt_l, "_ZTVN5realm9BPlusTreeIlEE", "_ZTVN5realm9BPlusTreeIlE8LeafNodeE",
        "_ZNK5realm9BPlusTreeIlE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeIlE6insertEmlEUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESD_S3_m";
    vt_b, lvt_b, "_ZTVN5realm9BPlusTreeIbEE", "_ZTVN5realm9BPlusTreeIbE8LeafNodeE",
        "_ZNK5realm9BPlusTreeIbE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeIbE6insertEmbEUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESD_S3_m";
    vt_f, lvt_f, "_ZTVN5realm9BPlusTreeIfEE", "_ZTVN5realm9BPlusTreeIfE8LeafNodeE",
        "_ZNK5realm9BPlusTreeIfE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeIfE6insertEmfEUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESD_S3_m";
    vt_d, lvt_d, "_ZTVN5realm9BPlusTreeIdEE", "_ZTVN5realm9BPlusTreeIdE8LeafNodeE",
        "_ZNK5realm9BPlusTreeIdE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeIdE6insertEmdEUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESD_S3_m";
    vt_ts, lvt_ts, "_ZTVN5realm9BPlusTreeINS_9TimestampEEE", "_ZTVN5realm9BPlusTreeINS_9TimestampEE8LeafNodeE",
        "_ZNK5realm9BPlusTreeINS_9TimestampEE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_9TimestampEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m";
    vt_oid, lvt_oid, "_ZTVN5realm9BPlusTreeINS_8ObjectIdEEE", "_ZTVN5realm9BPlusTreeINS_8ObjectIdEE8LeafNodeE",
        "_ZNK5realm9BPlusTreeINS_8ObjectIdEE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_8ObjectIdEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m";
    vt_dec, lvt_dec, "_ZTVN5realm9BPlusTreeINS_10Decimal128EEE", "_ZTVN5realm9BPlusTreeINS_10Decimal128EE8LeafNodeE",
        "_ZNK5realm9BPlusTreeINS_10Decimal128EE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_10Decimal128EE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m";
    vt_uuid, lvt_uuid, "_ZTVN5realm9BPlusTreeINS_4UUIDEEE", "_ZTVN5realm9BPlusTreeINS_4UUIDEE8LeafNodeE",
        "_ZNK5realm9BPlusTreeINS_4UUIDEE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_4UUIDEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m";
    vt_link, lvt_link, "_ZTVN5realm9BPlusTreeINS_7ObjLinkEEE", "_ZTVN5realm9BPlusTreeINS_7ObjLinkEE8LeafNodeE",
        "_ZNK5realm9BPlusTreeINS_7ObjLinkEE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_7ObjLinkEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m";
    vt_ol, lvt_ol, "_ZTVN5realm9BPlusTreeISt8optionalIlEEE", "_ZTVN5realm9BPlusTreeISt8optionalIlEE8LeafNodeE",
        "_ZNK5realm9BPlusTreeISt8optionalIlEE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeISt8optionalIlEE6insertEmS9_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESF_S3_m";
    vt_ob, lvt_ob, "_ZTVN5realm9BPlusTreeISt8optionalIbEEE", "_ZTVN5realm9BPlusTreeISt8optionalIbEE8LeafNodeE",
        "_ZNK5realm9BPlusTreeISt8optionalIbEE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeISt8optionalIbEE6insertEmS9_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESF_S3_m";
    vt_of, lvt_of, "_ZTVN5realm9BPlusTreeISt8optionalIfEEE", "_ZTVN5realm9BPlusTreeISt8optionalIfEE8LeafNodeE",
        "_ZNK5realm9BPlusTreeISt8optionalIfEE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeISt8optionalIfEE6insertEmS9_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESF_S3_m";
    vt_od, lvt_od, "_ZTVN5realm9BPlusTreeISt8optionalIdEEE", "_ZTVN5realm9BPlusTreeISt8optionalIdEE8LeafNodeE",
        "_ZNK5realm9BPlusTreeISt8optionalIdEE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeISt8optionalIdEE6insertEmS9_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESF_S3_m";
    vt_ooid, lvt_ooid, "_ZTVN5realm9BPlusTreeISt8optionalINS_8ObjectIdEEEE", "_ZTVN5realm9BPlusTreeISt8optionalINS_8ObjectIdEEE8LeafNodeE",
        "_ZNK5realm9BPlusTreeISt8optionalINS_8ObjectIdEEE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeISt8optionalINS_8ObjectIdEEE6insertEmSA_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESG_S3_m";
    vt_str, lvt_str, "_ZTVN5realm9BPlusTreeINS_10StringDataEEE", "_ZTVN5realm9BPlusTreeINS_10StringDataEE8LeafNodeE",
        "_ZNK5realm9BPlusTreeINS_10StringDataEE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_10StringDataEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m";
    vt_bin, lvt_bin, "_ZTVN5realm9BPlusTreeINS_10BinaryDataEEE", "_ZTVN5realm9BPlusTreeINS_10BinaryDataEE8LeafNodeE",
        "_ZNK5realm9BPlusTreeINS_10BinaryDataEE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_10BinaryDataEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m";
    vt_mix, lvt_mix, "_ZTVN5realm9BPlusTreeINS_5MixedEEE", "_ZTVN5realm9BPlusTreeINS_5MixedEE8LeafNodeE",
        "_ZNK5realm9BPlusTreeINS_5MixedEE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_5MixedEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m";
    vt_ouuid, lvt_ouuid, "_ZTVN5realm9BPlusTreeISt8optionalINS_4UUIDEEEE", "_ZTVN5realm9BPlusTreeISt8optionalINS_4UUIDEEE8LeafNodeE",
        "_ZNK5realm9BPlusTreeISt8optionalINS_4UUIDEEE12get_uncachedEm",
        "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeISt8optionalINS_4UUIDEEE6insertEmSA_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESG_S3_m";
}

#[allow(clashing_extern_declarations)] // set.rs binds BPlusTree<ObjLink>::get_uncached too
extern "C-unwind" {
    fn realm_rs_cp_vt_l() -> *const u8;
    fn realm_rs_cp_lvt_l() -> *const u8;
    fn realm_rs_cp_vt_b() -> *const u8;
    fn realm_rs_cp_lvt_b() -> *const u8;
    fn realm_rs_cp_vt_f() -> *const u8;
    fn realm_rs_cp_lvt_f() -> *const u8;
    fn realm_rs_cp_vt_d() -> *const u8;
    fn realm_rs_cp_lvt_d() -> *const u8;
    fn realm_rs_cp_vt_ts() -> *const u8;
    fn realm_rs_cp_lvt_ts() -> *const u8;
    fn realm_rs_cp_vt_oid() -> *const u8;
    fn realm_rs_cp_lvt_oid() -> *const u8;
    fn realm_rs_cp_vt_dec() -> *const u8;
    fn realm_rs_cp_lvt_dec() -> *const u8;
    fn realm_rs_cp_vt_uuid() -> *const u8;
    fn realm_rs_cp_lvt_uuid() -> *const u8;
    fn realm_rs_cp_vt_link() -> *const u8;
    fn realm_rs_cp_lvt_link() -> *const u8;
    fn realm_rs_cp_vt_ol() -> *const u8;
    fn realm_rs_cp_lvt_ol() -> *const u8;
    fn realm_rs_cp_vt_ob() -> *const u8;
    fn realm_rs_cp_lvt_ob() -> *const u8;
    fn realm_rs_cp_vt_of() -> *const u8;
    fn realm_rs_cp_lvt_of() -> *const u8;
    fn realm_rs_cp_vt_od() -> *const u8;
    fn realm_rs_cp_lvt_od() -> *const u8;
    fn realm_rs_cp_vt_ooid() -> *const u8;
    fn realm_rs_cp_lvt_ooid() -> *const u8;
    fn realm_rs_cp_vt_str() -> *const u8;
    fn realm_rs_cp_lvt_str() -> *const u8;
    fn realm_rs_cp_vt_bin() -> *const u8;
    fn realm_rs_cp_lvt_bin() -> *const u8;
    fn realm_rs_cp_vt_mix() -> *const u8;
    fn realm_rs_cp_lvt_mix() -> *const u8;
    fn realm_rs_cp_vt_ouuid() -> *const u8;
    fn realm_rs_cp_lvt_ouuid() -> *const u8;

    #[link_name = "_ZNK5realm9BPlusTreeIlE12get_uncachedEm"]
    fn get_l(t: *const u8, n: usize) -> i64;
    #[link_name = "_ZNK5realm9BPlusTreeIbE12get_uncachedEm"]
    fn get_b(t: *const u8, n: usize) -> bool;
    #[link_name = "_ZNK5realm9BPlusTreeIfE12get_uncachedEm"]
    fn get_f(t: *const u8, n: usize) -> f32;
    #[link_name = "_ZNK5realm9BPlusTreeIdE12get_uncachedEm"]
    fn get_d(t: *const u8, n: usize) -> f64;
    #[link_name = "_ZNK5realm9BPlusTreeINS_9TimestampEE12get_uncachedEm"]
    fn get_ts(t: *const u8, n: usize) -> Ts;
    #[link_name = "_ZNK5realm9BPlusTreeINS_8ObjectIdEE12get_uncachedEm"]
    fn get_oid(t: *const u8, n: usize) -> Oid;
    #[link_name = "_ZNK5realm9BPlusTreeINS_10Decimal128EE12get_uncachedEm"]
    fn get_dec(t: *const u8, n: usize) -> Decimal128;
    #[link_name = "_ZNK5realm9BPlusTreeINS_4UUIDEE12get_uncachedEm"]
    fn get_uuid(t: *const u8, n: usize) -> Uuid;
    #[link_name = "_ZNK5realm9BPlusTreeINS_7ObjLinkEE12get_uncachedEm"]
    fn get_link(t: *const u8, n: usize) -> Link;
    #[link_name = "_ZNK5realm9BPlusTreeISt8optionalIlEE12get_uncachedEm"]
    fn get_ol(t: *const u8, n: usize) -> OptI64;
    #[link_name = "_ZNK5realm9BPlusTreeISt8optionalIbEE12get_uncachedEm"]
    fn get_ob(t: *const u8, n: usize) -> OptBool;
    #[link_name = "_ZNK5realm9BPlusTreeISt8optionalIfEE12get_uncachedEm"]
    fn get_of(t: *const u8, n: usize) -> OptF32;
    #[link_name = "_ZNK5realm9BPlusTreeISt8optionalIdEE12get_uncachedEm"]
    fn get_od(t: *const u8, n: usize) -> OptF64;
    #[link_name = "_ZNK5realm9BPlusTreeISt8optionalINS_8ObjectIdEEE12get_uncachedEm"]
    fn get_ooid(t: *const u8, n: usize) -> OptOid;
    #[link_name = "_ZNK5realm9BPlusTreeINS_10StringDataEE12get_uncachedEm"]
    fn get_str(t: *const u8, n: usize) -> Str;
    #[link_name = "_ZNK5realm9BPlusTreeINS_10BinaryDataEE12get_uncachedEm"]
    fn get_bin(t: *const u8, n: usize) -> Str;
    #[link_name = "_ZNK5realm9BPlusTreeINS_5MixedEE12get_uncachedEm"]
    fn get_mix(t: *const u8, n: usize) -> M;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_10StringDataEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m"]
    fn ins_str(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_10BinaryDataEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m"]
    fn ins_bin(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_5MixedEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m"]
    fn ins_mix(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZNK5realm9BPlusTreeISt8optionalINS_4UUIDEEE12get_uncachedEm"]
    fn get_ouuid(t: *const u8, n: usize) -> OptUuid;

    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeIlE6insertEmlEUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESD_S3_m"]
    fn ins_l(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeIbE6insertEmbEUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESD_S3_m"]
    fn ins_b(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeIfE6insertEmfEUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESD_S3_m"]
    fn ins_f(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeIdE6insertEmdEUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESD_S3_m"]
    fn ins_d(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_9TimestampEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m"]
    fn ins_ts(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_8ObjectIdEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m"]
    fn ins_oid(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_10Decimal128EE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m"]
    fn ins_dec(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_4UUIDEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m"]
    fn ins_uuid(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_7ObjLinkEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m"]
    fn ins_link(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeISt8optionalIlEE6insertEmS9_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESF_S3_m"]
    fn ins_ol(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeISt8optionalIbEE6insertEmS9_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESF_S3_m"]
    fn ins_ob(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeISt8optionalIfEE6insertEmS9_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESF_S3_m"]
    fn ins_of(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeISt8optionalIdEE6insertEmS9_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESF_S3_m"]
    fn ins_od(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeISt8optionalINS_8ObjectIdEEE6insertEmSA_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESG_S3_m"]
    fn ins_ooid(o: *mut u8, n: *mut u8, i: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeISt8optionalINS_4UUIDEEE6insertEmSA_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESG_S3_m"]
    fn ins_ouuid(o: *mut u8, n: *mut u8, i: usize) -> usize;
}

// ---------------------------------------------------------------------------
// Value semantics shared by several element types

fn ts_lt(a: &Ts, b: &Ts) -> bool {
    if b.null {
        return false;
    }
    if a.null {
        return true;
    }
    a.s < b.s || (a.s == b.s && a.n < b.n)
}
fn ts_gt(a: &Ts, b: &Ts) -> bool {
    if a.null {
        return false;
    }
    if b.null {
        return true;
    }
    a.s > b.s || (a.s == b.s && a.n > b.n)
}
fn ts_eq(a: &Ts, b: &Ts) -> bool {
    if a.null && b.null {
        return true;
    }
    if a.null != b.null {
        return false;
    }
    a.s == b.s && a.n == b.n
}
/// `valid_for_agg(float|double)`: neither the null pattern nor any NaN.
fn f32_ok(v: f32) -> bool {
    v.to_bits() != NULL_FLOAT && !v.is_nan()
}
fn f64_ok(v: f64) -> bool {
    v.to_bits() != NULL_DOUBLE && !v.is_nan()
}
fn dec_ok(v: &Decimal128) -> bool {
    unsafe { !crate::decimal128::is_null(v) && !crate::decimal128::is_nan(v) }
}
fn link_bool(l: &Link) -> bool {
    l.table != crate::abi::layout::TableKey_null_value && l.key != crate::abi::layout::ObjKey_null_value
}
/// `std::optional`'s ordering: a disengaged value is the smallest.
fn opt_lt<T>(ae: bool, be: bool, lt: impl FnOnce() -> bool) -> bool {
    if !be {
        return false;
    }
    if !ae {
        return true;
    }
    lt()
}
fn opt_eq(ae: bool, be: bool, eq: impl FnOnce() -> bool) -> bool {
    if ae != be {
        return false;
    }
    !ae || eq()
}

impl Agg {
    /// `std::less<>` on two valid values.
    pub(crate) fn less(&self, o: &Agg) -> bool {
        match (self, o) {
            (Agg::I(a), Agg::I(b)) => a < b,
            (Agg::F(a), Agg::F(b)) => a < b,
            (Agg::D(a), Agg::D(b)) => a < b,
            (Agg::Dec(a), Agg::Dec(b)) => unsafe { crate::decimal128::lt(a, b) },
            (Agg::T(a), Agg::T(b)) => ts_lt(a, b),
            (Agg::M(a), Agg::M(b)) => mixed_cmp(a, b) < 0,
            _ => false,
        }
    }
    /// `std::greater<>`
    pub(crate) fn greater(&self, o: &Agg) -> bool {
        match (self, o) {
            (Agg::I(a), Agg::I(b)) => a > b,
            (Agg::F(a), Agg::F(b)) => a > b,
            (Agg::D(a), Agg::D(b)) => a > b,
            (Agg::Dec(a), Agg::Dec(b)) => unsafe { crate::decimal128::gt(a, b) },
            (Agg::T(a), Agg::T(b)) => ts_gt(a, b),
            (Agg::M(a), Agg::M(b)) => mixed_cmp(a, b) > 0,
            _ => false,
        }
    }
    pub(crate) fn to_mixed(self) -> M {
        match self {
            Agg::I(v) => M::with(MT_INT, v),
            Agg::F(v) => M::float(v),
            Agg::D(v) => M::double(v),
            Agg::Dec(v) => M::dec(v),
            Agg::T(v) => M::ts(v),
            Agg::M(v) => v,
        }
    }
}

// ---------------------------------------------------------------------------
// The element types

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

const INT_TREE: usize = 0xc8;
const FLOAT_TREE: usize = 0x90;
const FIXED_TREE: usize = 0xc8;
const TS_TREE: usize = 0x1b8;

impl Elem for I64 {
    type V = i64;
    const TREE_SIZE: usize = INT_TREE;
    const LEAF: Leaf = Leaf::Int;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Int);
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_l()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_l()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> i64 {
        get_l(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_l as *const u8
    }
    fn eq(a: &i64, b: &i64) -> bool {
        a == b
    }
    fn lt(a: &i64, b: &i64) -> bool {
        a < b
    }
    fn default_value(_: bool) -> i64 {
        0
    }
    fn to_mixed(v: i64) -> M {
        M::with(MT_INT, v)
    }
    fn from_mixed(m: &M) -> i64 {
        m.val()
    }
    fn agg(v: &i64) -> Option<Agg> {
        Some(Agg::I(*v))
    }
}

impl Elem for Bool {
    type V = bool;
    const TREE_SIZE: usize = INT_TREE;
    const LEAF: Leaf = Leaf::Int;
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_b()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_b()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> bool {
        get_b(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_b as *const u8
    }
    fn eq(a: &bool, b: &bool) -> bool {
        a == b
    }
    fn lt(a: &bool, b: &bool) -> bool {
        !*a & *b
    }
    fn default_value(_: bool) -> bool {
        false
    }
    fn to_mixed(v: bool) -> M {
        M::with(MT_BOOL, v)
    }
    fn from_mixed(m: &M) -> bool {
        m.val::<u8>() != 0
    }
}

impl Elem for F32 {
    type V = f32;
    const TREE_SIZE: usize = FLOAT_TREE;
    const LEAF: Leaf = Leaf::Float;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Double);
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_f()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_f()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> f32 {
        get_f(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_f as *const u8
    }
    fn is_null(v: &f32) -> bool {
        v.to_bits() == NULL_FLOAT
    }
    fn eq(a: &f32, b: &f32) -> bool {
        a == b
    }
    fn lt(a: &f32, b: &f32) -> bool {
        a < b
    }
    fn default_value(_: bool) -> f32 {
        0.0
    }
    fn to_mixed(v: f32) -> M {
        M::float(v)
    }
    fn from_mixed(m: &M) -> f32 {
        m.val()
    }
    fn agg(v: &f32) -> Option<Agg> {
        f32_ok(*v).then_some(Agg::F(*v))
    }
}

impl Elem for F64 {
    type V = f64;
    const TREE_SIZE: usize = FLOAT_TREE;
    const LEAF: Leaf = Leaf::Float;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Double);
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_d()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_d()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> f64 {
        get_d(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_d as *const u8
    }
    fn is_null(v: &f64) -> bool {
        v.to_bits() == NULL_DOUBLE
    }
    fn eq(a: &f64, b: &f64) -> bool {
        a == b
    }
    fn lt(a: &f64, b: &f64) -> bool {
        a < b
    }
    fn default_value(_: bool) -> f64 {
        0.0
    }
    fn to_mixed(v: f64) -> M {
        M::double(v)
    }
    fn from_mixed(m: &M) -> f64 {
        m.val()
    }
    fn agg(v: &f64) -> Option<Agg> {
        f64_ok(*v).then_some(Agg::D(*v))
    }
}

impl Elem for TsE {
    type V = Ts;
    const TREE_SIZE: usize = TS_TREE;
    const LEAF: Leaf = Leaf::Timestamp;
    const MINMAX: bool = true;
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_ts()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_ts()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> Ts {
        get_ts(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_ts as *const u8
    }
    fn is_null(v: &Ts) -> bool {
        v.null
    }
    fn eq(a: &Ts, b: &Ts) -> bool {
        ts_eq(a, b)
    }
    fn lt(a: &Ts, b: &Ts) -> bool {
        ts_lt(a, b)
    }
    fn default_value(nullable: bool) -> Ts {
        // `Timestamp{}` is null; `Timestamp{0, 0}` is the epoch.
        Ts { s: 0, n: 0, null: nullable }
    }
    fn to_mixed(v: Ts) -> M {
        M::ts(v)
    }
    fn from_mixed(m: &M) -> Ts {
        m.val::<[u8; 16]>().pipe_ts()
    }
    fn agg(v: &Ts) -> Option<Agg> {
        (!v.null).then_some(Agg::T(*v))
    }
}

/// Reads a `Timestamp` out of a `Mixed`'s payload bytes.
trait PipeTs {
    fn pipe_ts(self) -> Ts;
}
impl PipeTs for [u8; 16] {
    fn pipe_ts(self) -> Ts {
        Ts {
            s: i64::from_le_bytes(self[0..8].try_into().unwrap()),
            n: i32::from_le_bytes(self[8..12].try_into().unwrap()),
            null: self[12] != 0,
        }
    }
}

impl Elem for OidE {
    type V = Oid;
    const TREE_SIZE: usize = FIXED_TREE;
    const LEAF: Leaf = Leaf::Fixed(0x50);
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_oid()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_oid()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> Oid {
        get_oid(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_oid as *const u8
    }
    fn eq(a: &Oid, b: &Oid) -> bool {
        a.0 == b.0
    }
    fn lt(a: &Oid, b: &Oid) -> bool {
        a.0 < b.0
    }
    fn default_value(_: bool) -> Oid {
        Oid([0; 12])
    }
    fn to_mixed(v: Oid) -> M {
        M::with(MT_OBJECTID, v)
    }
    fn from_mixed(m: &M) -> Oid {
        m.val()
    }
}

impl Elem for Dec {
    type V = Decimal128;
    const TREE_SIZE: usize = FIXED_TREE;
    const LEAF: Leaf = Leaf::Fixed(0x50);
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Decimal);
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_dec()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_dec()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> Decimal128 {
        get_dec(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_dec as *const u8
    }
    fn is_null(v: &Decimal128) -> bool {
        unsafe { crate::decimal128::is_null(v) }
    }
    fn eq(a: &Decimal128, b: &Decimal128) -> bool {
        unsafe { crate::decimal128::eq(a, b) }
    }
    fn lt(a: &Decimal128, b: &Decimal128) -> bool {
        unsafe { crate::decimal128::lt(a, b) }
    }
    fn default_value(nullable: bool) -> Decimal128 {
        // `nullable ? Decimal128(realm::null()) : Decimal128(0)`
        let mut d = core::mem::MaybeUninit::<Decimal128>::uninit();
        unsafe {
            if nullable {
                crate::decimal128::ctor_null(d.as_mut_ptr());
            } else {
                crate::decimal128::ctor_int(d.as_mut_ptr(), 0);
            }
            d.assume_init()
        }
    }
    fn to_mixed(v: Decimal128) -> M {
        M::dec(v)
    }
    fn from_mixed(m: &M) -> Decimal128 {
        m.val()
    }
    fn agg(v: &Decimal128) -> Option<Agg> {
        dec_ok(v).then_some(Agg::Dec(*v))
    }
}

impl Elem for UuidE {
    type V = Uuid;
    const TREE_SIZE: usize = FIXED_TREE;
    const LEAF: Leaf = Leaf::Fixed(0x50);
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_uuid()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_uuid()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> Uuid {
        get_uuid(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_uuid as *const u8
    }
    fn eq(a: &Uuid, b: &Uuid) -> bool {
        a.0 == b.0
    }
    fn lt(a: &Uuid, b: &Uuid) -> bool {
        a.0 < b.0
    }
    fn default_value(_: bool) -> Uuid {
        Uuid([0; 16])
    }
    fn to_mixed(v: Uuid) -> M {
        M::with(MT_UUID, v)
    }
    fn from_mixed(m: &M) -> Uuid {
        m.val()
    }
}

impl Elem for LinkE {
    type V = Link;
    const TREE_SIZE: usize = FIXED_TREE;
    const LEAF: Leaf = Leaf::Fixed(0x48);
    const LINK: bool = true;
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_link()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_link()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> Link {
        get_link(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_link as *const u8
    }
    fn is_null(v: &Link) -> bool {
        !link_bool(v)
    }
    fn eq(a: &Link, b: &Link) -> bool {
        a.key == b.key && a.table == b.table
    }
    fn lt(a: &Link, b: &Link) -> bool {
        a.table < b.table || (a.table == b.table && a.key < b.key)
    }
    fn default_value(_: bool) -> Link {
        Link { key: L::ObjKey_null_value, table: L::TableKey_null_value }
    }
    fn to_mixed(v: Link) -> M {
        if link_bool(&v) {
            M::with(MT_TYPEDLINK, v)
        } else {
            M::NULL
        }
    }
    fn from_mixed(m: &M) -> Link {
        Link { key: m.w[0] as i64, table: m.w[1] as u32 }
    }
}

impl Elem for OptI64E {
    type V = OptI64;
    const TREE_SIZE: usize = INT_TREE;
    const LEAF: Leaf = Leaf::Int;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Int);
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_ol()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_ol()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> OptI64 {
        get_ol(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_ol as *const u8
    }
    fn is_null(v: &OptI64) -> bool {
        !v.e
    }
    fn eq(a: &OptI64, b: &OptI64) -> bool {
        opt_eq(a.e, b.e, || a.v == b.v)
    }
    fn lt(a: &OptI64, b: &OptI64) -> bool {
        opt_lt::<i64>(a.e, b.e, || a.v < b.v)
    }
    fn default_value(nullable: bool) -> OptI64 {
        OptI64 { v: 0, e: !nullable }
    }
    fn to_mixed(v: OptI64) -> M {
        if v.e {
            M::with(MT_INT, v.v)
        } else {
            M::NULL
        }
    }
    fn from_mixed(m: &M) -> OptI64 {
        OptI64 { v: m.val(), e: true }
    }
    fn agg(v: &OptI64) -> Option<Agg> {
        v.e.then_some(Agg::I(v.v))
    }
}

impl Elem for OptBoolE {
    type V = OptBool;
    const TREE_SIZE: usize = INT_TREE;
    const LEAF: Leaf = Leaf::Int;
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_ob()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_ob()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> OptBool {
        get_ob(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_ob as *const u8
    }
    fn is_null(v: &OptBool) -> bool {
        !v.e
    }
    fn eq(a: &OptBool, b: &OptBool) -> bool {
        opt_eq(a.e, b.e, || (a.v != 0) == (b.v != 0))
    }
    fn lt(a: &OptBool, b: &OptBool) -> bool {
        opt_lt::<bool>(a.e, b.e, || a.v == 0 && b.v != 0)
    }
    fn default_value(nullable: bool) -> OptBool {
        OptBool { v: 0, e: !nullable }
    }
    fn to_mixed(v: OptBool) -> M {
        if v.e {
            M::with(MT_BOOL, v.v != 0)
        } else {
            M::NULL
        }
    }
    fn from_mixed(m: &M) -> OptBool {
        OptBool { v: (m.val::<u8>() != 0) as u8, e: true }
    }
}

impl Elem for OptF32E {
    type V = OptF32;
    const TREE_SIZE: usize = FLOAT_TREE;
    const LEAF: Leaf = Leaf::Float;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Double);
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_of()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_of()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> OptF32 {
        get_of(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_of as *const u8
    }
    fn is_null(v: &OptF32) -> bool {
        !v.e
    }
    fn eq(a: &OptF32, b: &OptF32) -> bool {
        opt_eq(a.e, b.e, || a.v == b.v)
    }
    fn lt(a: &OptF32, b: &OptF32) -> bool {
        opt_lt::<f32>(a.e, b.e, || a.v < b.v)
    }
    fn default_value(nullable: bool) -> OptF32 {
        OptF32 { v: 0.0, e: !nullable }
    }
    fn to_mixed(v: OptF32) -> M {
        // `Mixed(util::Optional<float>)`
        if v.e && v.v.to_bits() != NULL_FLOAT {
            M::with(MT_FLOAT, v.v)
        } else {
            M::NULL
        }
    }
    fn from_mixed(m: &M) -> OptF32 {
        OptF32 { v: m.val(), e: true }
    }
    fn agg(v: &OptF32) -> Option<Agg> {
        (v.e && f32_ok(v.v)).then_some(Agg::F(v.v))
    }
}

impl Elem for OptF64E {
    type V = OptF64;
    const TREE_SIZE: usize = FLOAT_TREE;
    const LEAF: Leaf = Leaf::Float;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Double);
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_od()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_od()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> OptF64 {
        get_od(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_od as *const u8
    }
    fn is_null(v: &OptF64) -> bool {
        !v.e
    }
    fn eq(a: &OptF64, b: &OptF64) -> bool {
        opt_eq(a.e, b.e, || a.v == b.v)
    }
    fn lt(a: &OptF64, b: &OptF64) -> bool {
        opt_lt::<f64>(a.e, b.e, || a.v < b.v)
    }
    fn default_value(nullable: bool) -> OptF64 {
        OptF64 { v: 0.0, e: !nullable }
    }
    fn to_mixed(v: OptF64) -> M {
        if v.e && v.v.to_bits() != NULL_DOUBLE {
            M::with(MT_DOUBLE, v.v)
        } else {
            M::NULL
        }
    }
    fn from_mixed(m: &M) -> OptF64 {
        OptF64 { v: m.val(), e: true }
    }
    fn agg(v: &OptF64) -> Option<Agg> {
        (v.e && f64_ok(v.v)).then_some(Agg::D(v.v))
    }
}

impl Elem for OptOidE {
    type V = OptOid;
    const TREE_SIZE: usize = FIXED_TREE;
    const LEAF: Leaf = Leaf::Fixed(0x50);
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_ooid()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_ooid()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> OptOid {
        get_ooid(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_ooid as *const u8
    }
    fn is_null(v: &OptOid) -> bool {
        !v.e
    }
    fn eq(a: &OptOid, b: &OptOid) -> bool {
        opt_eq(a.e, b.e, || a.v.0 == b.v.0)
    }
    fn lt(a: &OptOid, b: &OptOid) -> bool {
        opt_lt::<Oid>(a.e, b.e, || a.v.0 < b.v.0)
    }
    fn default_value(nullable: bool) -> OptOid {
        OptOid { v: Oid([0; 12]), e: !nullable }
    }
    fn to_mixed(v: OptOid) -> M {
        if v.e {
            M::with(MT_OBJECTID, v.v)
        } else {
            M::NULL
        }
    }
    fn from_mixed(m: &M) -> OptOid {
        OptOid { v: m.val(), e: true }
    }
}

impl Elem for OptUuidE {
    type V = OptUuid;
    const TREE_SIZE: usize = FIXED_TREE;
    const LEAF: Leaf = Leaf::Fixed(0x50);
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_ouuid()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_ouuid()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> OptUuid {
        get_ouuid(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_ouuid as *const u8
    }
    fn is_null(v: &OptUuid) -> bool {
        !v.e
    }
    fn eq(a: &OptUuid, b: &OptUuid) -> bool {
        opt_eq(a.e, b.e, || a.v.0 == b.v.0)
    }
    fn lt(a: &OptUuid, b: &OptUuid) -> bool {
        opt_lt::<Uuid>(a.e, b.e, || a.v.0 < b.v.0)
    }
    fn default_value(nullable: bool) -> OptUuid {
        OptUuid { v: Uuid([0; 16]), e: !nullable }
    }
    fn to_mixed(v: OptUuid) -> M {
        if v.e {
            M::with(MT_UUID, v.v)
        } else {
            M::NULL
        }
    }
    fn from_mixed(m: &M) -> OptUuid {
        OptUuid { v: m.val(), e: true }
    }
}

// ---------------------------------------------------------------------------
// StringData, BinaryData and Mixed

const MT_STRING: u32 = (L::DataType_String + 1) as u32;
const MT_BINARY: u32 = (L::DataType_Binary + 1) as u32;
const STR_TREE: usize = 0x250;
const BIN_TREE: usize = 0x230;
const MIX_TREE: usize = 0x488;

/// `int Mixed::compare(const Mixed&) const`
fn mixed_cmp(a: &M, b: &M) -> i32 {
    unsafe { crate::mixed::compare((a as *const M).cast(), (b as *const M).cast()) }
}

/// `operator<(StringData, StringData)` / `operator<(BinaryData, BinaryData)`:
/// null is smallest, then unsigned bytes, then length.
fn bytes_lt(a: &Str, b: &Str) -> bool {
    if a.data.is_null() || b.data.is_null() {
        return (!a.data.is_null() as u8) < (!b.data.is_null() as u8);
    }
    let n = a.size.min(b.size);
    let cmp = unsafe { core::slice::from_raw_parts(a.data, n).cmp(core::slice::from_raw_parts(b.data, n)) };
    if cmp == core::cmp::Ordering::Equal && a.size < b.size {
        return true;
    }
    cmp == core::cmp::Ordering::Less
}
/// `operator==`: same size, same nullness, same bytes.
fn bytes_eq(a: &Str, b: &Str) -> bool {
    a.size == b.size
        && a.data.is_null() == b.data.is_null()
        && (a.size == 0 || unsafe { core::slice::from_raw_parts(a.data, a.size) == core::slice::from_raw_parts(b.data, b.size) })
}
/// The `""` literal of `BPlusTree<StringData>::default_value(false)`.
static EMPTY: u8 = 0;

fn bytes_mixed(t: u32, v: Str) -> M {
    if v.data.is_null() {
        M::NULL
    } else {
        M { m_type: t, _pad: 0, w: [v.data as u64, v.size as u64] }
    }
}
fn mixed_bytes(m: &M) -> Str {
    if m.m_type == 0 {
        return Str { data: core::ptr::null(), size: 0 };
    }
    Str { data: m.w[0] as *const u8, size: m.w[1] as usize }
}

impl Elem for StrE {
    type V = Str;
    const TREE_SIZE: usize = STR_TREE;
    const LEAF: Leaf = Leaf::Str;
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_str()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_str()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> Str {
        get_str(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_str as *const u8
    }
    fn is_null(v: &Str) -> bool {
        v.data.is_null()
    }
    fn eq(a: &Str, b: &Str) -> bool {
        bytes_eq(a, b)
    }
    fn lt(a: &Str, b: &Str) -> bool {
        bytes_lt(a, b)
    }
    fn default_value(nullable: bool) -> Str {
        if nullable {
            Str { data: core::ptr::null(), size: 0 }
        } else {
            Str { data: &raw const EMPTY, size: 0 }
        }
    }
    fn to_mixed(v: Str) -> M {
        bytes_mixed(MT_STRING, v)
    }
    fn from_mixed(m: &M) -> Str {
        mixed_bytes(m)
    }
}

impl Elem for BinE {
    type V = Str;
    const TREE_SIZE: usize = BIN_TREE;
    const LEAF: Leaf = Leaf::Bin;
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_bin()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_bin()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> Str {
        get_bin(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_bin as *const u8
    }
    fn is_null(v: &Str) -> bool {
        v.data.is_null()
    }
    fn eq(a: &Str, b: &Str) -> bool {
        bytes_eq(a, b)
    }
    fn lt(a: &Str, b: &Str) -> bool {
        bytes_lt(a, b)
    }
    fn default_value(nullable: bool) -> Str {
        if nullable {
            Str { data: core::ptr::null(), size: 0 }
        } else {
            Str { data: &raw const EMPTY, size: 0 }
        }
    }
    fn to_mixed(v: Str) -> M {
        bytes_mixed(MT_BINARY, v)
    }
    fn from_mixed(m: &M) -> Str {
        mixed_bytes(m)
    }
}

impl Elem for MixE {
    type V = M;
    const TREE_SIZE: usize = MIX_TREE;
    const LEAF: Leaf = Leaf::Mixed;
    const MINMAX: bool = true;
    const SUM: Option<SumKind> = Some(SumKind::Mixed);
    const MIXED: bool = true;
    unsafe fn tree_vt() -> *const u8 {
        realm_rs_cp_vt_mix()
    }
    unsafe fn leaf_vt() -> *const u8 {
        realm_rs_cp_lvt_mix()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> M {
        get_mix(t, n)
    }
    fn insert_fun() -> *const u8 {
        ins_mix as *const u8
    }
    fn is_null(v: &M) -> bool {
        v.m_type == 0
    }
    fn eq(a: &M, b: &M) -> bool {
        mixed_cmp(a, b) == 0
    }
    fn lt(a: &M, b: &M) -> bool {
        mixed_cmp(a, b) < 0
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
        if v.m_type == 0 {
            return None;
        }
        if v.m_type == MT_DECIMAL && unsafe { crate::decimal128::is_nan(v.w.as_ptr().cast()) } {
            return None;
        }
        Some(Agg::M(*v))
    }
}
