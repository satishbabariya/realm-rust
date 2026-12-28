//! `ObjPropertyExpr<T>`, `SimpleQuerySupport<T>` and the `Columns<T>` of the
//! scalar types (query_expression.hpp), for the element types driver.o
//! instantiates.
//!
//! Every `ObjPropertyExpr<T>` starts the same way: the `Subexpr2<T>` vptr,
//! the `ObjPropertyBase` vptr at 8, the `LinkMap` at 0x10, the column key at
//! 0xe0 and the optional comparison type at 0xe8. The leaf storage follows at
//! 0xf0: an `std::optional<LeafType>` in `SimpleQuerySupport<T>`, an
//! `mpark::variant<monostate, LeafType[, NullableLeafType]>` in the generic
//! `Columns<T>` (int, bool, float, double). `Columns<Mixed>` adds a
//! `Collection::QueryCtrlBlock` after its leaf.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
use super::elem::*;
use crate::abi::array::ArrayPtr;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::cluster::leaf::{construct_at, Kind};
use crate::cxx::operator_delete;
use crate::obj::{self, Obj};
use crate::query_engine::strings::link_map_destroy;
use crate::query_engine::{rd, wr, CxxVec, LocalString, StringGuard, TableRef};
use crate::query_expression::columns::{
    arrow, describe_type_and_columns, get_links, idx_initialize, idx_next, idx_set_size, key_at, mixed_decimal,
    mixed_null, plus_strings, to_string_callback, printable_path_fun, vb_set_value,
};
use crate::query_expression::dictionary::{matches_clear, matches_copy, matches_vec, path_copy, path_destroy, path_vec, PathGuard};
use crate::query_expression::{
    link_map_collect_dependencies, link_map_copy_c1, link_map_get_origin_objkeys, link_map_map_links_row,
    link_map_set_base_table, link_map_set_cluster, lm_base_table, lm_keys, lm_only_unary, lm_target_table, vb_init,
    vb_set_null, vb_size, vb_at, KeyVec, LinkFn, LocalObj, NewGuard, IDX_ROW, MT_NULL,
};
use crate::query_engine::strings::{ECK_INDEX, ECK_SIZE};
use super::sub::LocalVb;
use crate::table::columns::get_parent_group as table_get_parent_group;

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

/// The part every `ObjPropertyExpr<T>` shares: the two vptrs, the
/// `LinkMap`, `m_column_key` and `std::optional<ExpressionComparisonType>`
/// (value byte, then the engaged flag). The `LinkMap` is only reached
/// through raw pointers (its C++ helpers mutate it), so it stays opaque.
#[repr(C)]
pub(crate) struct ObjPropHead {
    vptr: *const u8,
    base_vptr: *const u8,
    link_map: [u64; crate::query_engine::strings::LM_SIZE / 8],
    column_key: i64,
    comparison_type: u16,
}
pub(crate) const OP_LM: usize = core::mem::offset_of!(ObjPropHead, link_map);
pub(crate) const OP_COL: usize = core::mem::offset_of!(ObjPropHead, column_key);
pub(crate) const OP_CMP: usize = core::mem::offset_of!(ObjPropHead, comparison_type);
pub(crate) const OP_LEAF: usize = core::mem::size_of::<ObjPropHead>();
const _: () = {
    assert!(core::mem::offset_of!(ObjPropHead, vptr) == 0);
    assert!(core::mem::offset_of!(ObjPropHead, base_vptr) == 8);
    assert!(OP_LM == 0x10 && OP_COL == 0xe0 && OP_CMP == 0xe8 && OP_LEAF == 0xf0);
    assert!(core::mem::align_of::<ObjPropHead>() == 8);
};

impl ObjPropHead {
    /// The shared head of the expression at `this`.
    ///
    /// # Safety
    ///
    /// `this` points to a live `ObjPropertyExpr<T>` that nothing writes
    /// while the reference is used.
    #[inline]
    unsafe fn of<'a>(this: *const u8) -> &'a ObjPropHead {
        // SAFETY: the caller's contract; the head is the first 0xf0 bytes.
        unsafe { &*this.cast::<ObjPropHead>() }
    }
    /// Copy `other`'s column key and comparison type into `p` and set both
    /// vptrs (the order of these plain stores does not matter).
    ///
    /// # Safety
    ///
    /// `p` points to storage for an `ObjPropertyExpr<T>` whose link map
    /// has been constructed, and that nothing else references.
    #[inline]
    unsafe fn copy_into(p: *mut u8, other: &ObjPropHead, vptr: *const u8, base_vptr: *const u8) {
        let h = p.cast::<ObjPropHead>();
        // SAFETY: the caller's contract; only the plain fields are written,
        // through raw places, so the live link map is not reborrowed.
        unsafe {
            (&raw mut (*h).vptr).write(vptr);
            (&raw mut (*h).base_vptr).write(base_vptr);
            (&raw mut (*h).column_key).write(other.column_key);
            (&raw mut (*h).comparison_type).write(other.comparison_type);
        }
    }
}

/// `Columns<Mixed>`: the `QueryCtrlBlock` after `SimpleQuerySupport<Mixed>`.
pub(crate) const CM_CTRL: usize = OP_LEAF + L::ArrayMixed_SIZE + 8;
pub(crate) const CM_PATH: usize = CM_CTRL + L::QueryCtrlBlock_path;
const CM_MATCHES: usize = CM_CTRL + L::QueryCtrlBlock_matches;
pub(crate) const CM_UNARY_KEYS: usize = CM_CTRL + L::QueryCtrlBlock_path_only_unary_keys;
const CM_ALLOC: usize = CM_CTRL + L::QueryCtrlBlock_alloc;
const CM_GROUP: usize = CM_CTRL + L::QueryCtrlBlock_group;
const CM_SIZE: usize = CM_CTRL + L::QueryCtrlBlock_SIZE;
const _: () = assert!(CM_CTRL == 0x530 && CM_SIZE == 0x578 && L::QueryCtrlBlock_SIZE == 0x48);

/// `IndexType::General`
const INDEX_GENERAL: i32 = 1;
/// `PathElement::Type::all`: an `ExtendedColumnKey` index that is not set.
const PE_ALL: i32 = 3;
const PE_TYPE: usize = L::PathElement_m_type;

// Mixed::m_type (DataType + 1)
const MT_BOOL: u32 = 2;
const MT_STRING: u32 = 3;
const MT_BINARY: u32 = 5;
const MT_TIMESTAMP: u32 = 9;
const MT_FLOAT: u32 = 10;
const MT_DOUBLE: u32 = 11;
const MT_OBJECT_ID: u32 = 16;
const MT_UUID: u32 = 18;
const MT_INT: u32 = 1;

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm10ArrayMixedD1Ev"]
    fn array_mixed_d1(this: *mut u8);
    #[link_name = "_ZN5realm14ArrayTimestampD1Ev"]
    fn array_timestamp_d1(this: *mut u8);
}
extern "C" {
    #[link_name = "_ZTVN5realm9ArrayBoolE"]
    static ARRAY_BOOL_VTABLE: [*const u8; 0];
}

#[inline]
fn mixed(t: u32, w0: u64, w1: u64) -> Mixed {
    Mixed { m_type: t, _pad: 0, w: [w0, w1] }
}
/// `m_link_map`, as the raw pointer its helpers take.
#[inline]
fn lm(this: *const u8) -> *mut u8 {
    this.wrapping_add(OP_LM).cast_mut()
}
/// # Safety
///
/// `this` points to a live `ObjPropertyExpr<T>`.
#[inline]
unsafe fn col(this: *const u8) -> i64 {
    // SAFETY: the caller's contract.
    unsafe {
        ObjPropHead::of(this).column_key
    }
}
/// `ColKey::is_nullable()` / `get_attrs().test(col_attr_Nullable)`
#[inline]
fn col_nullable(c: i64) -> bool {
    (c >> 26) & 1 != 0
}
/// `ObjPropertyBase::links_exist()`
///
/// # Safety
///
/// `this` points to a live `ObjPropertyExpr<T>` whose link map is bound to its base table.
#[inline]
unsafe fn links_exist(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        lm_keys(lm(this)).len() != 0
    }
}
#[inline]
fn table_ref_eq(a: TableRef, b: TableRef) -> bool {
    a.table == b.table && a.version == b.version
}

/// `m_link_map.get_target_table()->get_object(key)`
///
/// # Safety
///
/// `this` points to a live `ObjPropertyExpr<T>` whose link map is bound to its base table.
/// `key` is an object of the link map's target table.
#[inline]
unsafe fn target_object(this: *const u8, key: i64) -> LocalObj {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t = lm_target_table(lm(this));
        LocalObj::get(arrow(&t), key)
    }
}

// ---------------------------------------------------------------------------
// LinkMap::get_unary_link_or_not_found
// ---------------------------------------------------------------------------

/// The `FunctionRef` trampoline of `get_unary_link_or_not_found`'s lambda,
/// which captures `ObjKey& result`: store the key and stop.
///
/// # Safety
///
/// `obj` is the `FunctionRef` object of `unary_link_or_not_found`: its
/// first word points to the `ObjKey` the lambda captured.
#[export_name = "_ZZN5realm4util11FunctionRefIFbNS_6ObjKeyEEEC4IZNKS_7LinkMap27get_unary_link_or_not_foundEmEUlS2_E_EEOT_ENUlPvS2_E_4_FUNESA_S2_"]
pub unsafe extern "C-unwind" fn unary_link_fun(obj: *mut u8, key: i64) -> bool {
    // SAFETY: the caller's contract: the captured key pointer is live and writable.
    unsafe {
        let result: *mut i64 = rd(obj, 0);
        *result = key;
        false
    }
}

/// `ObjKey LinkMap::get_unary_link_or_not_found(size_t index) const`
///
/// # Safety
///
/// `lm` points to a live `LinkMap` bound to a table, with a cluster set,
/// and `row` is a row of that cluster.
unsafe fn unary_link_or_not_found(lm: *const u8, row: usize) -> i64 {
    // SAFETY: the caller's contract; the trampoline's object is `lambda`, which outlives the call.
    unsafe {
        let mut result: i64 = crate::query_expression::NULL_KEY;
        let mut lambda: *mut i64 = &mut result;
        link_map_map_links_row(lm, 0, row, LinkFn { obj: (&raw mut lambda).cast(), cb: unary_link_fun });
        result
    }
}

// ---------------------------------------------------------------------------
// Per element type
// ---------------------------------------------------------------------------

/// What `ObjPropertyExpr<T>` and `Columns<T>` need of `T`.
pub(crate) trait Col {
    /// `sizeof(Columns<T>)`
    const SIZE: usize;
    /// The `ObjPropertyBase` vptr, from the primary one: `Columns<Mixed>`
    /// overrides `has_path`, which adds a slot to its primary table.
    const SECONDARY_VPTR: usize = 0xa8;
    /// `Mixed(value.get<T>())`: the payload read as a `T` (release builds do
    /// not check the type), then converted back.
    fn reinterpret(m: &Mixed) -> Mixed;
    /// Copy-construct what follows the `ObjPropertyBase` in `Columns<T>`
    /// (the leaf starts out empty).
    ///
    /// # Safety
    ///
    /// `p` is storage for a `Columns<T>` of this type whose head is built;
    /// `other` points to a live one.
    unsafe fn copy_rest(p: *mut u8, other: *const u8);
    /// `Mixed(obj.get<T>(col))` (`get<util::Optional<T>>` for ObjectId and
    /// UUID), as `SimpleQuerySupport<T>::evaluate` reads linked objects.
    ///
    /// # Safety
    ///
    /// `obj` points to a live, valid `Obj` and `col` is a column of this
    /// element type in its table.
    unsafe fn obj_get(obj: *const Obj, col: i64) -> Mixed;
}

/// `std::optional<Leaf>` starts out disengaged.
///
/// # Safety
///
/// `p` is storage for a `SimpleQuerySupport<T>` with leaf type `Lf`.
unsafe fn copy_opt_leaf<Lf: SqsLeaf>(p: *mut u8, _other: *const u8) {
    // SAFETY: the caller's contract; the engaged flag follows the leaf.
    unsafe {
        wr::<u8>(p, OP_LEAF + Lf::SIZE, 0);
    }
}

macro_rules! sqs_col {
    ($e:ty, $leaf:ty, |$m:ident| $re:expr, |$o:ident, $c:ident| $get:expr) => {
        impl Col for $e {
            const SIZE: usize = OP_LEAF + <$leaf>::SIZE + 8;
            fn reinterpret($m: &Mixed) -> Mixed {
                $re
            }
            unsafe fn copy_rest(p: *mut u8, other: *const u8) {
                // SAFETY: the trait method's contract, which the caller upholds.
                unsafe {
                    copy_opt_leaf::<$leaf>(p, other)
                }
            }
            unsafe fn obj_get($o: *const Obj, $c: i64) -> Mixed {
                // SAFETY: the trait method's contract, which the caller upholds.
                unsafe {
                    $get
                }
            }
        }
        impl SqsCol for $e {
            type Leaf = $leaf;
        }
    };
}

#[inline]
fn mixed_string(t: u32, data: u64, size: u64) -> Mixed {
    if data == 0 {
        mixed_null()
    } else {
        mixed(t, data, size)
    }
}
#[inline]
fn mixed_timestamp(seconds: i64, nanoseconds: i32, is_null: bool) -> Mixed {
    if is_null {
        mixed_null()
    } else {
        mixed(MT_TIMESTAMP, seconds as u64, nanoseconds as u32 as u64)
    }
}
#[inline]
fn mixed_float(bits: u32) -> Mixed {
    if crate::obj::is_null_float_bits(bits) {
        mixed_null()
    } else {
        mixed(MT_FLOAT, bits as u64, 0)
    }
}
#[inline]
fn mixed_double(bits: u64) -> Mixed {
    if crate::obj::is_null_double_bits(bits) {
        mixed_null()
    } else {
        mixed(MT_DOUBLE, bits, 0)
    }
}
/// `Mixed(util::Optional<ObjectId>)` from `Obj::get`'s register pair: the
/// 12 bytes, then the engaged flag.
#[inline]
fn mixed_opt_object_id(r: obj::R2) -> Mixed {
    if (r.hi >> 32) as u8 == 0 {
        mixed_null()
    } else {
        mixed(MT_OBJECT_ID, r.lo, r.hi & 0xffff_ffff)
    }
}

sqs_col!(ETimestamp, LTimestamp,
    |m| mixed_timestamp(m.w[0] as i64, m.w[1] as u32 as i32, (m.w[1] >> 32) as u8 != 0),
    |o, c| { let t = obj::get_t_timestamp(o, c); mixed_timestamp(t.seconds, t.nanoseconds, t.is_null) });
sqs_col!(EBinary, LBinary,
    |m| mixed_string(MT_BINARY, m.w[0], m.w[1]),
    |o, c| { let b = obj::get_t_binary(o, c); mixed_string(MT_BINARY, b.data as u64, b.size as u64) });
sqs_col!(EString, LString,
    |m| mixed_string(MT_STRING, m.w[0], m.w[1]),
    |o, c| { let s = obj::get_t_string(o, c); mixed_string(MT_STRING, s.data as u64, s.size as u64) });
sqs_col!(EObjectId, LObjectId,
    |m| mixed(MT_OBJECT_ID, m.w[0], m.w[1] & 0xffff_ffff),
    |o, c| mixed_opt_object_id(obj::get_t_opt_object_id(o, c)));
sqs_col!(EDecimal, LDecimal,
    |m| mixed_decimal(m.w),
    |o, c| { let d = obj::get_t_decimal(o, c); mixed_decimal(d.w) });
sqs_col!(EUuid, LUuid,
    |m| mixed(MT_UUID, m.w[0], m.w[1]),
    |o, c| {
        let mut r = [0u8; 17];
        obj::get_t_opt_uuid(r.as_mut_ptr().cast(), o, c);
        if r[16] == 0 {
            mixed_null()
        } else {
            let mut w = [0u64; 2];
            core::ptr::copy_nonoverlapping(r.as_ptr(), w.as_mut_ptr().cast::<u8>(), 16);
            mixed(MT_UUID, w[0], w[1])
        }
    });

impl Col for EMixed {
    const SIZE: usize = CM_SIZE;
    const SECONDARY_VPTR: usize = 0xb0;
    fn reinterpret(m: &Mixed) -> Mixed {
        *m
    }
    unsafe fn copy_rest(p: *mut u8, other: *const u8) {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            copy_opt_leaf::<LMixed>(p, other);
            // Collection::QueryCtrlBlock(const QueryCtrlBlock&)
            path_copy(p.add(CM_PATH), other.add(CM_PATH));
            let gp = PathGuard(p.add(CM_PATH));
            matches_copy(p.add(CM_MATCHES), other.add(CM_MATCHES));
            core::mem::forget(gp);
            wr::<u8>(p, CM_UNARY_KEYS, rd(other, CM_UNARY_KEYS));
            wr::<*mut u8>(p, CM_ALLOC, rd(other, CM_ALLOC));
            wr::<*mut u8>(p, CM_GROUP, rd(other, CM_GROUP));
        }
    }
    unsafe fn obj_get(o: *const Obj, c: i64) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            let mut m = mixed_null();
            obj::get_t_mixed(&mut m, o, c);
            m
        }
    }
}
impl SqsCol for EMixed {
    type Leaf = LMixed;
}

macro_rules! var_col {
    ($e:ty, $a:ty, $b:ty, $req:expr, |$m:ident| $re:expr) => {
        impl Col for $e {
            const SIZE: usize = OP_LEAF + <$a>::SIZE + 8;
            fn reinterpret($m: &Mixed) -> Mixed {
                $re
            }
            unsafe fn copy_rest(p: *mut u8, _other: *const u8) {
                // SAFETY: the trait method's contract, which the caller upholds.
                unsafe {
                    // mpark::variant(): monostate
                    wr::<u32>(p, OP_LEAF + <$a>::SIZE, 0);
                }
            }
            unsafe fn obj_get(o: *const Obj, c: i64) -> Mixed {
                // SAFETY: the trait method's contract, which the caller upholds.
                unsafe {
                    <$a>::obj_get(o, c)
                }
            }
        }
        impl VarCol for $e {
            type A = $a;
            type B = $b;
            const REQ_NULL: bool = $req;
        }
    };
}
var_col!(EInt, LInt, LIntNull, true, |m| mixed(MT_INT, m.w[0], 0));
var_col!(EBool, LBool, LBoolNull, true, |m| mixed(MT_BOOL, m.w[0] & 0xff, 0));
var_col!(EFloat, LFloat, LFloat, false, |m| mixed_float(m.w[0] as u32));
var_col!(EDouble, LDouble, LDouble, false, |m| mixed_double(m.w[0]));

// ---------------------------------------------------------------------------
// Leaves
// ---------------------------------------------------------------------------

/// A leaf accessor held in `m_leaf`.
pub(crate) trait QLeaf {
    const SIZE: usize;
    /// Offset of the `ArrayPayload` base that `Cluster::init_leaf` takes.
    const PAYLOAD: usize;
    /// `new (p) Leaf(alloc)`
    ///
    /// # Safety
    ///
    /// `p` is writable storage of `SIZE` bytes, aligned to 8, holding no
    /// live leaf; `alloc` points to the table's live `Allocator`.
    unsafe fn construct(p: *mut u8, alloc: *const u8);
    /// `~Leaf()`: only the composite leaves own anything.
    ///
    /// # Safety
    ///
    /// `p` points to a leaf of this type built by `construct`, which is
    /// not used afterwards.
    unsafe fn destroy(_p: *mut u8) {}
}
/// A leaf of `SimpleQuerySupport<T>`: `is_null(i) ? null : Mixed(get(i))`.
pub(crate) trait SqsLeaf: QLeaf {
    /// The value at `i` as a `Mixed`.
    ///
    /// # Safety
    ///
    /// `p` points to a live leaf of this type, attached to its cluster,
    /// and `i` is below its size.
    unsafe fn mixed_at(p: *const u8, i: usize) -> Mixed;
}
/// A leaf of the generic `Columns<T>`.
pub(crate) trait ScalarLeaf: QLeaf {
    /// `leaf->size()`
    ///
    /// # Safety
    ///
    /// `p` points to a live leaf of this type, attached to its cluster.
    unsafe fn len(p: *const u8) -> usize;
    /// `leaf->is_null(i) ? null : Mixed(leaf->get(i))`
    ///
    /// # Safety
    ///
    /// As for `len`, and `i` is below the leaf's size.
    unsafe fn mixed_at(p: *const u8, i: usize) -> Mixed;
    /// `Mixed(obj.get<value_type>(col))`
    ///
    /// # Safety
    ///
    /// `o` points to a live, valid `Obj` and `c` is a column of this leaf's
    /// element type in its table.
    unsafe fn obj_get(o: *const Obj, c: i64) -> Mixed;
}

/// `Array` + `ArrayPayload` leaves: Node vptr, ArrayParent vptr, payload vptr.
///
/// # Safety
///
/// `p` is writable storage for an `Array`-based leaf plus its payload vptr,
/// `vt` is that leaf's vtable and `alloc` the table's live `Allocator`.
unsafe fn array_first(p: *mut u8, vt: *const u8, alloc: *const u8) {
    // SAFETY: the caller's contract; every offset is inside the leaf.
    unsafe {
        core::ptr::write_bytes(p, 0, L::Array_SIZE + 8);
        wr::<*const u8>(p, 0, vt.add(0x10));
        wr::<*const u8>(p, L::Array_ARRAYPARENT_BASE, vt.add(0x68));
        wr::<*const u8>(p, L::Array_SIZE, vt.add(0x98));
        wr::<*const u8>(p, L::Array_m_alloc, alloc);
    }
}

macro_rules! kind_leaf {
    ($name:ident, $kind:expr, $size:expr, $payload:expr) => {
        pub(crate) struct $name;
        impl QLeaf for $name {
            const SIZE: usize = $size;
            const PAYLOAD: usize = $payload;
            unsafe fn construct(p: *mut u8, alloc: *const u8) {
                // SAFETY: the trait method's contract, which the caller upholds.
                unsafe {
                    construct_at(p, $kind, alloc)
                }
            }
        }
    };
}
kind_leaf!(LInt, Kind::Int, L::ArrayInteger_SIZE, L::Array_SIZE);
kind_leaf!(LIntNull, Kind::IntNull, L::ArrayIntNull_SIZE, L::Array_SIZE);
kind_leaf!(LBoolNull, Kind::BoolNull, L::ArrayBoolNull_SIZE, L::Array_SIZE);
kind_leaf!(LFloat, Kind::Float, L::BasicArrayFloat_SIZE, L::Node_SIZE);
kind_leaf!(LDouble, Kind::Double, L::BasicArrayDouble_SIZE, L::Node_SIZE);
kind_leaf!(LObjectId, Kind::ObjectIdNull, L::ArrayObjectIdNull_SIZE, 0);
kind_leaf!(LUuid, Kind::UuidNull, L::ArrayUUIDNull_SIZE, 0);
kind_leaf!(LDecimal, Kind::Decimal, L::ArrayDecimal128_SIZE, 0);

/// `ArrayBool`: an `Array` of 1-bit values.
pub(crate) struct LBool;
impl QLeaf for LBool {
    const SIZE: usize = L::ArrayBoolNull_SIZE;
    const PAYLOAD: usize = L::Array_SIZE;
    unsafe fn construct(p: *mut u8, alloc: *const u8) {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            array_first(p, (&raw const ARRAY_BOOL_VTABLE).cast(), alloc)
        }
    }
}
pub(crate) struct LTimestamp;
impl QLeaf for LTimestamp {
    const SIZE: usize = L::ArrayTimestamp_SIZE;
    const PAYLOAD: usize = 0;
    unsafe fn construct(p: *mut u8, alloc: *const u8) {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            construct_at(p, Kind::Timestamp, alloc)
        }
    }
    unsafe fn destroy(p: *mut u8) {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            array_timestamp_d1(p)
        }
    }
}
pub(crate) struct LBinary;
impl QLeaf for LBinary {
    const SIZE: usize = L::ArrayBinary_SIZE;
    const PAYLOAD: usize = 0;
    unsafe fn construct(p: *mut u8, alloc: *const u8) {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            construct_at(p, Kind::Binary, alloc)
        }
    }
    unsafe fn destroy(p: *mut u8) {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            crate::array_binary::blob_classes::dtor_d1(p)
        }
    }
}
pub(crate) struct LString;
impl QLeaf for LString {
    const SIZE: usize = L::ArrayString_SIZE;
    const PAYLOAD: usize = 0;
    unsafe fn construct(p: *mut u8, alloc: *const u8) {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            construct_at(p, Kind::String, alloc)
        }
    }
    unsafe fn destroy(p: *mut u8) {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            crate::array_string::rtti::dtor_d1(p)
        }
    }
}
pub(crate) struct LMixed;
impl QLeaf for LMixed {
    const SIZE: usize = L::ArrayMixed_SIZE;
    const PAYLOAD: usize = 0;
    unsafe fn construct(p: *mut u8, alloc: *const u8) {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            construct_at(p, Kind::Mixed, alloc)
        }
    }
    unsafe fn destroy(p: *mut u8) {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            array_mixed_d1(p)
        }
    }
}

impl SqsLeaf for LTimestamp {
    unsafe fn mixed_at(p: *const u8, i: usize) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            let t = crate::query::leaf::LTimestamp::get(p, i);
            mixed_timestamp(t.seconds, t.nanoseconds, t.is_null)
        }
    }
}
impl SqsLeaf for LBinary {
    unsafe fn mixed_at(p: *const u8, i: usize) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            if crate::array_binary::is_null(p, i) {
                return mixed_null();
            }
            let b = crate::array_binary::get(p, i);
            mixed_string(MT_BINARY, b.data as u64, b.size as u64)
        }
    }
}
impl SqsLeaf for LString {
    unsafe fn mixed_at(p: *const u8, i: usize) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            if crate::array_string::is_null(p, i) {
                return mixed_null();
            }
            let s = crate::array_string::get(p, i);
            mixed_string(MT_STRING, s.data as u64, s.size as u64)
        }
    }
}
impl SqsLeaf for LMixed {
    unsafe fn mixed_at(p: *const u8, i: usize) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            let mut m = mixed_null();
            crate::array_mixed::get(&mut m, p, i);
            m
        }
    }
}
impl SqsLeaf for LDecimal {
    unsafe fn mixed_at(p: *const u8, i: usize) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            let d = crate::array_decimal128::get(p.cast_mut(), i);
            mixed_decimal(core::mem::transmute::<crate::abi::decimal::Decimal128, [u64; 2]>(d))
        }
    }
}
macro_rules! fixed_sqs_leaf {
    ($t:ident, $m:ident, $mt:expr, $mask:expr) => {
        impl SqsLeaf for $t {
            unsafe fn mixed_at(p: *const u8, i: usize) -> Mixed {
                // SAFETY: the trait method's contract, which the caller upholds.
                unsafe {
                    use crate::array_fixed_bytes::$m as fb;
                    if fb::is_null(p, i) {
                        return mixed_null();
                    }
                    let r = fb::get(p, i);
                    mixed($mt, r.lo, r.hi & $mask)
                }
            }
        }
    };
}
fixed_sqs_leaf!(LObjectId, object_id, MT_OBJECT_ID, 0xffff_ffff);
fixed_sqs_leaf!(LUuid, uuid, MT_UUID, u64::MAX);

impl ScalarLeaf for LInt {
    unsafe fn len(p: *const u8) -> usize {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            ArrayPtr(p.cast_mut()).size()
        }
    }
    unsafe fn mixed_at(p: *const u8, i: usize) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            mixed(MT_INT, ArrayPtr(p.cast_mut()).get(i) as u64, 0)
        }
    }
    unsafe fn obj_get(o: *const Obj, c: i64) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            mixed(MT_INT, obj::get_t_int(o, c) as u64, 0)
        }
    }
}
/// `ArrayIntNull`: element 0 holds the null value.
impl ScalarLeaf for LIntNull {
    unsafe fn len(p: *const u8) -> usize {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            ArrayPtr(p.cast_mut()).size() - 1
        }
    }
    unsafe fn mixed_at(p: *const u8, i: usize) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            match crate::query::leaf::LIntNull::get(p, i) {
                None => mixed_null(),
                Some(v) => mixed(MT_INT, v as u64, 0),
            }
        }
    }
    unsafe fn obj_get(o: *const Obj, c: i64) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            let r = obj::get_t_opt_int(o, c);
            if r.engaged {
                mixed(MT_INT, r.v as u64, 0)
            } else {
                mixed_null()
            }
        }
    }
}
impl ScalarLeaf for LBool {
    unsafe fn len(p: *const u8) -> usize {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            ArrayPtr(p.cast_mut()).size()
        }
    }
    unsafe fn mixed_at(p: *const u8, i: usize) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            mixed(MT_BOOL, (ArrayPtr(p.cast_mut()).get(i) != 0) as u64, 0)
        }
    }
    unsafe fn obj_get(o: *const Obj, c: i64) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            mixed(MT_BOOL, obj::get_t_bool(o, c) as u64, 0)
        }
    }
}
/// `ArrayBoolNull`: 3 is null.
impl ScalarLeaf for LBoolNull {
    unsafe fn len(p: *const u8) -> usize {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            ArrayPtr(p.cast_mut()).size()
        }
    }
    unsafe fn mixed_at(p: *const u8, i: usize) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            match crate::query::leaf::LBoolNull::get(p, i) {
                None => mixed_null(),
                Some(b) => mixed(MT_BOOL, b as u64, 0),
            }
        }
    }
    unsafe fn obj_get(o: *const Obj, c: i64) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            let r = obj::get_t_opt_bool(o, c);
            if r.engaged {
                mixed(MT_BOOL, r.v as u64, 0)
            } else {
                mixed_null()
            }
        }
    }
}
impl ScalarLeaf for LFloat {
    unsafe fn len(p: *const u8) -> usize {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            ArrayPtr(p.cast_mut()).size()
        }
    }
    unsafe fn mixed_at(p: *const u8, i: usize) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            mixed_float(crate::query::leaf::LFloat::get(p, i).to_bits())
        }
    }
    unsafe fn obj_get(o: *const Obj, c: i64) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            mixed_float(obj::get_t_float(o, c).to_bits())
        }
    }
}
impl ScalarLeaf for LDouble {
    unsafe fn len(p: *const u8) -> usize {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            ArrayPtr(p.cast_mut()).size()
        }
    }
    unsafe fn mixed_at(p: *const u8, i: usize) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            mixed_double(crate::query::leaf::LDouble::get(p, i).to_bits())
        }
    }
    unsafe fn obj_get(o: *const Obj, c: i64) -> Mixed {
        // SAFETY: the trait method's contract, which the caller upholds.
        unsafe {
            mixed_double(obj::get_t_double(o, c).to_bits())
        }
    }
}
use crate::query::leaf::LeafT as _;

// ---------------------------------------------------------------------------
// ObjPropertyExpr<T>
// ---------------------------------------------------------------------------

/// `Columns<T>(const Columns<T>&)` into fresh storage `p`.
///
/// # Safety
///
/// `p` is uninitialised storage of `C::SIZE` bytes, aligned to 8; `other`
/// points to a live `Columns<T>` of the same type and `vt` is its primary vptr.
pub(crate) unsafe fn copy_construct<C: Col>(p: *mut u8, other: *const u8, vt: *const u8) {
    // SAFETY: the caller's contract; the guard destroys the copied link map if `copy_rest` unwinds.
    unsafe {
        link_map_copy_c1(lm(p), lm(other));
        struct LmGuard(*mut u8);
        impl Drop for LmGuard {
            fn drop(&mut self) {
                // SAFETY: the guard holds the link map just copy-constructed
                // into `p`; it runs only if `copy_rest` unwinds.
                unsafe { link_map_destroy(self.0) }
            }
        }
        let g = LmGuard(lm(p));
        ObjPropHead::copy_into(p, ObjPropHead::of(other), vt, vt.wrapping_add(C::SECONDARY_VPTR));
        C::copy_rest(p, other);
        core::mem::forget(g);
    }
}
/// `make_subexpr<Columns<T>>(static_cast<const Columns<T>&>(*this))`;
/// `vt` is `Columns<T>`'s primary vptr.
///
/// # Safety
///
/// `ret` is writable, `this` points to a live `Columns<T>` of the type `C`
/// names and `vt` is that type's primary vptr.
pub(crate) unsafe fn clone<C: Col>(ret: *mut *mut u8, this: *const u8, vt: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract; the fresh block is `C::SIZE` bytes.
    unsafe {
        let g = NewGuard::new(C::SIZE);
        copy_construct::<C>(g.p, this, vt);
        *ret = g.release();
        ret
    }
}
/// # Safety
///
/// `this` points to a live `ObjPropertyExpr<T>` whose link map is bound to its base table.
/// `tables` points to a live `std::vector<TableKey>`.
pub(crate) unsafe fn collect_dependencies(this: *const u8, tables: *mut CxxVec<4>) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_map_collect_dependencies(lm(this), tables)
    }
}
/// `state.describe_expression_type(m_comparison_type) +
/// state.describe_columns(m_link_map, m_column_key)`
///
/// # Safety
///
/// `ret` is storage for the returned `std::string`; `this` points to a live `ObjPropertyExpr<T>` whose link map is bound to its base table.
/// `state` points to a live `util::serializer::SerialisationState`.
pub(crate) unsafe fn description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        describe_type_and_columns(ret, state, get_comparison_type(this), lm(this), col(this));
        ret
    }
}
/// # Safety
///
/// `this` points to a live `ObjPropertyExpr<T>` whose link map is bound to its base table.
pub(crate) unsafe fn get_base_table(this: *const u8) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        lm_base_table(lm(this))
    }
}
/// # Safety
///
/// `this` points to a live `ObjPropertyExpr<T>`.
pub(crate) unsafe fn get_comparison_type(this: *const u8) -> u16 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ObjPropHead::of(this).comparison_type
    }
}
/// `m_link_map.has_indexes()`
///
/// # Safety
///
/// `this` points to a live `ObjPropertyExpr<T>`.
pub(crate) unsafe fn has_indexes_in_link_map(this: *const u8) -> bool {
    // SAFETY: the caller's contract; each index is read inside the key vector.
    unsafe {
        let keys = lm_keys(lm(this));
        (0..keys.len()).any(|i| rd::<i32>(keys.begin, i * ECK_SIZE + ECK_INDEX + PE_TYPE) != PE_ALL)
    }
}
/// # Safety
///
/// `this` points to a live `ObjPropertyExpr<T>`.
pub(crate) unsafe fn has_multiple_values(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        links_exist(this) && !lm_only_unary(lm(this))
    }
}
/// # Safety
///
/// `this` points to a live `ObjPropertyExpr<T>` whose link map is bound to its base table.
pub(crate) unsafe fn has_search_index(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t = lm_target_table(lm(this));
        crate::table::index::search_index_type(Table::from_ptr(arrow(&t)), col(this)) == INDEX_GENERAL
    }
}
/// # Safety
///
/// `this` points to a live `ObjPropertyExpr<T>`. `table` is a live table ref.
pub(crate) unsafe fn set_base_table(this: *mut u8, table: TableRef) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if !table_ref_eq(table, get_base_table(this)) {
            link_map_set_base_table(lm(this), table);
        }
    }
}

/// `std::vector<ObjKey> find_all(Mixed value) const`
///
/// # Safety
///
/// `ret` is storage for the returned `std::vector<ObjKey>`; `this` points to a live `Columns<T>` of the type `C` names.
/// and its link map is bound to its base table.
pub(crate) unsafe fn find_all<C: Col>(ret: *mut CxxVec<8>, this: *const u8, value: Mixed) -> *mut CxxVec<8> {
    // SAFETY: the caller's contract; slot 5 of the search index vtable is `find_all`.
    unsafe {
        ret.write(CxxVec::new());
        let gr = KeyVecGuard(ret);
        let mut result = KeyVec(CxxVec::new());
        let c = col(this);
        if value.m_type == MT_NULL && !col_nullable(c) {
            core::mem::forget(gr);
            return ret;
        }
        let t = lm_target_table(lm(this));
        if crate::table::objects::get_primary_key_column(Table::from_ptr(arrow(&t))) == c {
            let t = lm_target_table(lm(this));
            let k = crate::table::objects::find_primary_key(Table::from_ptr(arrow(&t)), value);
            if k != crate::query_expression::NULL_KEY {
                result.0.push(&k.to_ne_bytes());
            }
        } else {
            let t = lm_target_table(lm(this));
            let index = crate::table::index::get_search_index(Table::from_ptr(arrow(&t)), c);
            let v = if value.m_type == MT_NULL { mixed_null() } else { C::reinterpret(&value) };
            // virtual void SearchIndex::find_all(std::vector<ObjKey>&, Mixed, bool case_insensitive = false)
            let vt: *const u8 = rd(index, 0);
            let f: unsafe extern "C-unwind" fn(*const u8, *mut CxxVec<8>, Mixed, bool) = core::mem::transmute(rd::<*const u8>(vt, 0x28));
            f(index, &mut result.0, v, false);
        }
        for i in 0..result.0.len() {
            let k = key_at(&result, i);
            let mut ndxs = KeyVec(CxxVec::new());
            link_map_get_origin_objkeys(&mut ndxs.0, lm(this), k, 0);
            (*ret).append_range(ndxs.0.begin, ndxs.0.end);
        }
        core::mem::forget(gr);
        ret
    }
}
struct KeyVecGuard(*mut CxxVec<8>);
impl Drop for KeyVecGuard {
    fn drop(&mut self) {
        // SAFETY: the guard holds the result vector `find_all` constructed
        // in `ret`; it runs only if the search unwinds.
        unsafe { (*self.0).free_storage() }
    }
}

// ---------------------------------------------------------------------------
// SimpleQuerySupport<T>
// ---------------------------------------------------------------------------

pub(crate) trait SqsCol: Col {
    type Leaf: SqsLeaf;
}

/// # Safety
///
/// `this` points to a live `SimpleQuerySupport<T>` with leaf type `Lf`.
#[inline]
unsafe fn opt_engaged<Lf: QLeaf>(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd::<u8>(this, OP_LEAF + Lf::SIZE) != 0
    }
}
/// `m_leaf.reset()`
///
/// # Safety
///
/// `this` points to a live `SimpleQuerySupport<T>` with leaf type `Lf`.
unsafe fn opt_reset<Lf: QLeaf>(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if opt_engaged::<Lf>(this) {
            wr::<u8>(this, OP_LEAF + Lf::SIZE, 0);
            Lf::destroy(this.add(OP_LEAF));
        }
    }
}

/// # Safety
///
/// `this` points to a live `Columns<T>` of the type `C` names.
/// bound to its base table, and `cluster` to a live cluster of that table.
pub(crate) unsafe fn sqs_set_cluster<C: SqsCol>(this: *mut u8, cluster: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if links_exist(this) {
            link_map_set_cluster(lm(this), cluster);
        } else {
            let base = get_base_table(this);
            let alloc = arrow(&base);
            opt_reset::<C::Leaf>(this);
            C::Leaf::construct(this.add(OP_LEAF), alloc);
            wr::<u8>(this, OP_LEAF + C::Leaf::SIZE, 1);
            crate::cluster::Cluster::from_ptr(cluster).init_leaf(col(this), this.add(OP_LEAF + C::Leaf::PAYLOAD));
        }
    }
}

/// # Safety
///
/// `this` points to a live `Columns<T>` of the type `C` names. Its cluster is set,
/// `index` points to a live `Subexpr::Index` of that cluster and `dest` to a
/// live `ValueBase`.
pub(crate) unsafe fn sqs_evaluate<C: SqsCol>(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let row: usize = rd(index, IDX_ROW);
        let c = col(this);
        if links_exist(this) {
            if lm_only_unary(lm(this)) {
                vb_set_null(dest, 0);
                let key = unary_link_or_not_found(lm(this), row);
                if key != crate::query_expression::NULL_KEY {
                    let obj = target_object(this, key);
                    vb_set_value(dest, 0, &C::obj_get(obj.ptr().cast(), c));
                }
            } else {
                let links = get_links(lm(this), row);
                let n = links.0.len();
                vb_init(dest, true, n);
                for t in 0..n {
                    let obj = target_object(this, key_at(&links, t));
                    vb_set_value(dest, t, &C::obj_get(obj.ptr().cast(), c));
                }
            }
        } else {
            vb_set_value(dest, 0, &C::Leaf::mixed_at(this.add(OP_LEAF), row));
        }
    }
}

/// `~SimpleQuerySupport()` / `~Columns<T>()` of the SimpleQuerySupport types.
///
/// # Safety
///
/// `this` points to a live `Columns<T>` of the type `C` names. It is not used afterwards.
pub(crate) unsafe fn sqs_d1<C: SqsCol>(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        opt_reset::<C::Leaf>(this);
        link_map_destroy(lm(this));
    }
}
/// # Safety
///
/// `this` was allocated by `new` as the `SimpleQuerySupport<T>` of `C` and is
/// not used afterwards.
pub(crate) unsafe fn sqs_d0<C: SqsCol>(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        sqs_d1::<C>(this);
        operator_delete(this, OP_LEAF + C::Leaf::SIZE + 8);
    }
}
/// The deleting destructor of `Columns<T>` (same size as its base, except
/// for `Columns<Mixed>`).
///
/// # Safety
///
/// `this` was allocated by `new` as the `Columns<T>` of `C` and is not used
/// afterwards.
pub(crate) unsafe fn sqs_columns_d0<C: SqsCol>(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        sqs_d1::<C>(this);
        operator_delete(this, C::SIZE);
    }
}

// ---------------------------------------------------------------------------
// Columns<T> for int, bool, float, double
// ---------------------------------------------------------------------------

pub(crate) trait VarCol: Col {
    type A: ScalarLeaf;
    type B: ScalarLeaf;
    /// `requires_null_column`: a third alternative for the nullable leaf.
    const REQ_NULL: bool;
}

/// # Safety
///
/// `this` points to a live generic `Columns<T>` of the type `C` names.
#[inline]
unsafe fn var_index<C: VarCol>(this: *const u8) -> u32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(this, OP_LEAF + C::A::SIZE)
    }
}
/// `m_leaf = mpark::monostate()` (destroys the alternative held).
///
/// # Safety
///
/// `this` points to a live generic `Columns<T>` of the type `C` names.
unsafe fn var_reset<C: VarCol>(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        match var_index::<C>(this) {
            1 => C::A::destroy(this.add(OP_LEAF)),
            2 => C::B::destroy(this.add(OP_LEAF)),
            _ => {}
        }
        wr::<u32>(this, OP_LEAF + C::A::SIZE, 0);
    }
}

/// # Safety
///
/// `this` points to a live generic `Columns<T>` of the type `C` names,
/// bound to its base table, and `cluster` to a live cluster of that table.
pub(crate) unsafe fn col_set_cluster<C: VarCol>(this: *mut u8, cluster: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if links_exist(this) {
            link_map_set_cluster(lm(this), cluster);
            var_reset::<C>(this);
            return;
        }
        let base = get_base_table(this);
        let alloc = arrow(&base);
        var_reset::<C>(this);
        let payload = if C::REQ_NULL && col_nullable(col(this)) {
            C::B::construct(this.add(OP_LEAF), alloc);
            wr::<u32>(this, OP_LEAF + C::A::SIZE, 2);
            C::B::PAYLOAD
        } else {
            C::A::construct(this.add(OP_LEAF), alloc);
            wr::<u32>(this, OP_LEAF + C::A::SIZE, 1);
            C::A::PAYLOAD
        };
        crate::cluster::Cluster::from_ptr(cluster).init_leaf(col(this), this.add(OP_LEAF + payload));
    }
}

/// `template <class LeafType2> void evaluate_internal(size_t index, ValueBase&)`
///
/// # Safety
///
/// As for `col_evaluate`, `Lf` is the leaf alternative `this` holds and
/// `index` a row of its cluster.
pub(crate) unsafe fn col_evaluate_internal<C: VarCol, Lf: ScalarLeaf>(this: *mut u8, index: usize, dest: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let c = col(this);
        if links_exist(this) {
            if lm_only_unary(lm(this)) {
                vb_init(dest, false, 1);
                vb_set_null(dest, 0);
                let key = unary_link_or_not_found(lm(this), index);
                if key != crate::query_expression::NULL_KEY {
                    let obj = target_object(this, key);
                    if !obj::is_null(obj.ptr().cast(), c) {
                        vb_set_value(dest, 0, &Lf::obj_get(obj.ptr().cast(), c));
                    }
                }
            } else {
                let links = get_links(lm(this), index);
                let n = links.0.len();
                // init_for_links(only_unary_links() == false, n)
                vb_init(dest, true, n);
                for t in 0..n {
                    let obj = target_object(this, key_at(&links, t));
                    if obj::is_null(obj.ptr().cast(), c) {
                        vb_set_null(dest, t);
                    } else {
                        vb_set_value(dest, t, &Lf::obj_get(obj.ptr().cast(), c));
                    }
                }
            }
        } else {
            let leaf = this.add(OP_LEAF);
            let rows = core::cmp::min(Lf::len(leaf) - index, 8);
            vb_init(dest, false, rows);
            for t in 0..rows {
                vb_set_value(dest, t, &Lf::mixed_at(leaf, index + t));
            }
        }
    }
}
/// # Safety
///
/// `this` points to a live generic `Columns<T>` of the type `C` names, with
/// its cluster set; `index` points to a live `Subexpr::Index` of that
/// cluster and `dest` to a live `ValueBase`.
pub(crate) unsafe fn col_evaluate<C: VarCol>(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let row: usize = rd(index, IDX_ROW);
        if col_nullable(col(this)) {
            col_evaluate_internal::<C, C::B>(this, row, dest)
        } else {
            col_evaluate_internal::<C, C::A>(this, row, dest)
        }
    }
}
/// # Safety
///
/// `this` points to a live generic `Columns<T>` of the type `C` names; it
/// is not used afterwards.
pub(crate) unsafe fn col_d1<C: VarCol>(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        var_reset::<C>(this);
        link_map_destroy(lm(this));
    }
}
/// # Safety
///
/// As for `col_d1`, and `this` was allocated by `new`.
pub(crate) unsafe fn col_d0<C: VarCol>(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        col_d1::<C>(this);
        operator_delete(this, C::SIZE);
    }
}

// ---------------------------------------------------------------------------
// Columns<Mixed>
// ---------------------------------------------------------------------------

/// `Columns<Mixed>(const Columns<Mixed>&)`
///
/// # Safety
///
/// As for `copy_construct` with `Columns<Mixed>`.
pub(crate) unsafe fn cm_copy(p: *mut u8, other: *const u8, vt: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        copy_construct::<EMixed>(p, other, vt)
    }
}
/// `SimpleQuerySupport::set_base_table(table); m_ctrl.alloc =
/// &get_link_map().get_target_table()->get_alloc(); m_ctrl.group =
/// table->get_parent_group();`
///
/// # Safety
///
/// `this` points to a live `Columns<Mixed>` and `table` is a live table ref.
pub(crate) unsafe fn cm_set_base_table(this: *mut u8, table: TableRef) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        set_base_table(this, table);
        let target = lm_target_table(lm(this));
        wr::<*mut u8>(this, CM_ALLOC, arrow(&target));
        wr::<*mut u8>(this, CM_GROUP, table_get_parent_group(Table::from_ptr(arrow(&table))));
    }
}
/// # Safety
///
/// `this` points to a live `Columns<Mixed>`.
pub(crate) unsafe fn cm_has_path(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        path_vec(this.add(CM_PATH) as *mut u8).len() != 0
    }
}
/// `ObjPropertyExpr::description(state) + util::to_string(m_ctrl.path)`
///
/// # Safety
///
/// `ret` is storage for the returned `std::string`, `this` points to a live
/// `Columns<Mixed>` bound to its base table and `state` to a live
/// `util::serializer::SerialisationState`.
pub(crate) unsafe fn cm_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        // GCC evaluates the right operand first.
        let mut b = LocalString::new();
        to_string_callback(b.ptr(), this.add(CM_PATH), printable_path_fun);
        let gb = StringGuard(b.ptr());
        let mut a = LocalString::new();
        description(a.ptr(), this, state);
        core::mem::forget(gb);
        plus_strings(ret, &mut a, &mut b);
        ret
    }
}
/// # Safety
///
/// `this` points to a live `Columns<Mixed>` with its cluster set; `index`
/// points to a live `Subexpr::Index` of that cluster and `dest` to a live
/// `ValueBase`.
pub(crate) unsafe fn cm_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract; each match is a `std::vector<Mixed>` of 24-byte elements.
    unsafe {
        if !cm_has_path(this) {
            vb_init(dest, false, 1);
            sqs_evaluate::<EMixed>(this, index, dest);
            return;
        }
        let matches = matches_vec(this.add(CM_MATCHES));
        if idx_initialize(index) {
            let mut d = LocalVb::new();
            let dv = d.init();
            vb_init(dv, false, 1);
            sqs_evaluate::<EMixed>(this, index, dv);
            matches_clear(matches);
            let sz = vb_size(dv);
            for i in 0..sz {
                let m = *(vb_at(dv, i) as *const crate::types::Mixed);
                crate::collection::get_any(&mut *this.add(CM_CTRL).cast(), m, 0);
            }
            if !idx_set_size(index, matches.len()) {
                vb_init(dest, true, 0);
                return;
            }
        }
        let m = &*(matches.begin.add(idx_next(index) * 24) as *const CxxVec<24>);
        let sz = m.len();
        vb_init(dest, rd::<u8>(this, CM_UNARY_KEYS) == 0 || sz == 0, sz);
        for i in 0..sz {
            crate::query_expression::vb_set_mixed(dest, i, m.begin.add(i * 24));
        }
    }
}
/// `~Columns<Mixed>()`: `m_ctrl`, then `SimpleQuerySupport<Mixed>`.
///
/// # Safety
///
/// `this` points to a live `Columns<Mixed>`; it is not used afterwards.
pub(crate) unsafe fn cm_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let m = matches_vec(this.add(CM_MATCHES));
        matches_clear(m);
        m.free_storage();
        path_destroy(path_vec(this.add(CM_PATH)));
        sqs_d1::<EMixed>(this);
    }
}
/// # Safety
///
/// As for `cm_d1`, and `this` was allocated by `new`.
pub(crate) unsafe fn cm_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        cm_d1(this);
        operator_delete(this, CM_SIZE);
    }
}
