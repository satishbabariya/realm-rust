//! `BPlusTree<T>` for the eighteen element types that `Lst<T>` and `Set<T>`
//! store (list.cpp).
//!
//! The class template lives in bplustree.hpp; every member the header leaves
//! out of line, the `FunctionRef` trampolines of its lambdas, the
//! `LeafNode` overrides and the vtables were instantiated by whichever
//! translation unit came first in archive order. With list.o ported, the
//! crate is their only definer.
//!
//! Layout (all `T`): `BPlusTreeBase` (0x40 bytes), then the inline
//! `m_leaf_cache` `LeafNode` at 0x40. A `LeafNode` is the `BPlusTreeLeaf`
//! part (vptr, `m_tree`) and the `LeafArray` at +0x10; the tree's size is
//! `0x40 + sizeof(LeafNode)`, and heap leaves are `sizeof(LeafNode)` bytes.
//!
//! Each element type maps to the leaf array the cluster leaves already use
//! (`cluster::leaf::Kind`) for the structural operations (create, ref,
//! parent, erase, move); the value operations (`get`, `set`, `insert`,
//! `find_first`, `size`, `clear`) are the header-inline bodies of each leaf
//! class, calling the same out-of-line members the oracle calls.

use crate::bplustree::{NodeFn, TreeRef};
use crate::abi::array::{ArrayPtr, MemRef};
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::array_fixed_bytes::{object_id, uuid};
use crate::array_integer::NullableInts;
use crate::basic_array::BasicArray;
use crate::types::BinaryData;
use crate::cluster::leaf::{Kind, Leaf as CLeaf};
use crate::collection_parent::elem::*;
use crate::collection_parent::set_t::construct_leaf;
use crate::collection_parent::{rd, wr, M};
use crate::cxx::{operator_delete, operator_new};
use crate::array::verify as array_verify;
use crate::bplustree::{
    base_bptree_erase, base_bptree_insert, base_create, base_d2, base_destroy, base_replace_root,
};
use crate::array_timestamp::find_first_equal as timestamp_find_first_equal;

pub(crate) mod swap;


/// One exported member of `BPlusTree<$e>` (lines generated into
/// bpt/exports.rs by migration/tools/gen_bpt_exports.py).
macro_rules! bpt_fn {
    ($e:ident, d1, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                tree_d1(this)
            }
        };
    };
    ($e:ident, d0, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                tree_d0::<$e>(this)
            }
        };
    };
    ($e:ident, leaf_d1, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            extern "C" fn f(_this: *mut u8) {}
        };
    };
    ($e:ident, leaf_d0, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C" fn f(this: *mut u8) {
                leaf_d0::<$e>(this)
            }
        };
    };
    ($e:ident, thunk_leaf_d1, $n:literal, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            extern "C" fn f(_this: *mut u8) {}
        };
    };
    ($e:ident, thunk_leaf_d0, $n:literal, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C" fn f(this: *mut u8) {
                leaf_d0::<$e>(this.sub($n))
            }
        };
    };
    ($e:ident, thunk_leaf_init_from_ref, $n:literal, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C" fn f(this: *mut u8, r: usize) {
                leaf_init_from_ref::<$e>(this.sub($n), r)
            }
        };
    };
    ($e:ident, leaf_init_from_ref, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C" fn f(this: *mut u8, r: usize) {
                leaf_init_from_ref::<$e>(this, r)
            }
        };
    };
    ($e:ident, leaf_get_ref, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C" fn f(this: *mut u8) -> usize {
                leaf_get_ref::<$e>(this)
            }
        };
    };
    ($e:ident, leaf_set_parent, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C" fn f(this: *mut u8, p: *mut u8, n: usize) {
                leaf_set_parent::<$e>(this, p, n)
            }
        };
    };
    ($e:ident, leaf_update_parent, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                leaf_update_parent::<$e>(this)
            }
        };
    };
    ($e:ident, leaf_size, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C" fn f(this: *mut u8) -> usize {
                leaf_size::<$e>(this)
            }
        };
    };
    ($e:ident, leaf_move, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, new_node: *mut u8, ndx: usize, _adj: i64) {
                leaf_move::<$e>(this, new_node, ndx)
            }
        };
    };
    ($e:ident, leaf_verify, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                leaf_verify::<$e>(this)
            }
        };
    };
    ($e:ident, cache_leaf, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C" fn f(this: *mut u8, mem: MemRef) -> *mut u8 {
                cache_leaf::<$e>(this, mem)
            }
        };
    };
    ($e:ident, clear, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8) {
                clear::<$e>(this)
            }
        };
    };
    ($e:ident, create_leaf_node, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(ret: *mut *mut u8, this: *mut u8) -> *mut *mut u8 {
                create_leaf_node::<$e>(ret, this)
            }
        };
    };
    ($e:ident, init_leaf_node, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(ret: *mut *mut u8, this: *mut u8, r: usize) -> *mut *mut u8 {
                init_leaf_node::<$e>(ret, this, r)
            }
        };
    };
    ($e:ident, replace_root, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, new_root: *mut *mut u8) {
                replace_root(this, new_root)
            }
        };
    };
    ($e:ident, erase, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, n: usize) {
                erase::<$e>(this, n)
            }
        };
    };
    ($e:ident, swap, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, a: usize, b: usize) {
                <$e as Bpt>::swap(this, a, b)
            }
        };
    };
    ($e:ident, get_uncached, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, n: usize) -> <$e as Elem>::V {
                get_uncached::<$e>(this, n)
            }
        };
    };
    ($e:ident, get, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(this: *mut u8, n: usize) -> <$e as Elem>::V {
                get::<$e>(this, n)
            }
        };
    };
    ($e:ident, insert_fun, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(o: *mut u8, n: *mut u8, i: usize) -> usize {
                insert_fun::<$e>(o, n, i)
            }
        };
    };
    ($e:ident, erase_fun, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(o: *mut u8, n: *mut u8, i: usize) -> usize {
                erase_fun::<$e>(o, n, i)
            }
        };
    };
    ($e:ident, get_fun, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(o: *mut u8, n: *mut u8, i: usize) {
                get_fun::<$e>(o, n, i)
            }
        };
    };
    ($e:ident, set_fun, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(o: *mut u8, n: *mut u8, i: usize) {
                set_fun::<$e>(o, n, i)
            }
        };
    };
    ($e:ident, find_fun, $sym:literal) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f(o: *mut u8, n: *mut u8, i: usize) -> i32 {
                find_fun::<$e>(o, n, i)
            }
        };
    };
}

// Leaf-array members the vtables name that other units define (some of
// them only in already ported members, as weak copies): referenced weakly
// so that a vtable slot never extracts a ported member (JOURNAL, unit 94).
core::arch::global_asm!(
    ".weak _ZN5realm11ArrayBinary10set_parentEPNS_11ArrayParentEm",
    ".weak _ZN5realm11ArrayString10set_parentEPNS_11ArrayParentEm",
    ".weak _ZN5realm12ArrayInteger10set_parentEPNS_11ArrayParentEm",
    ".weak _ZN5realm14ArrayTypedLink10set_parentEPNS_11ArrayParentEm",
    ".weak _ZN5realm15ArrayDecimal12810set_parentEPNS_11ArrayParentEm",
    ".weak _ZNK5realm11ArrayString8set_specEPNS_4SpecEm",
    ".weak _ZNK5realm11ArrayString9need_specEv",
    ".weak _ZNK5realm13BPlusTreeLeaf10is_compactEv",
    ".weak _ZNK5realm13BPlusTreeLeaf7is_leafEv",
    ".weak _ZNK5realm14ArrayTypedLink7get_anyEm",
    ".weak _ZNK5realm15ArrayDecimal12813calc_byte_lenEmm",
    ".weak _ZTIN5realm14ArrayTypedLinkE",
    ".weak _ZThn112_N5realm12ArrayInteger10set_parentEPNS_11ArrayParentEm",
    ".weak _ZThn8_NK5realm15ArrayDecimal12813calc_byte_lenEmm",
);

core::arch::global_asm!(include_str!("bpt/rtti.s"), options(att_syntax));

mod exports {
    use super::*;
    include!("bpt/exports.rs");
}

const NPOS: usize = usize::MAX;
/// `IteratorControl::AdvanceToNext` / `Stop`
const ADVANCE: i32 = 0;
const STOP: i32 = 1;

// BPlusTreeBase members.
const B_ROOT: usize = L::BPlusTreeBase_m_root;
const B_ALLOC: usize = L::BPlusTreeBase_m_alloc;
const B_PARENT: usize = L::BPlusTreeBase_m_parent;
const B_NDX: usize = L::BPlusTreeBase_m_ndx_in_parent;
const B_SIZE: usize = L::BPlusTreeBase_m_size;
const B_BEGIN: usize = L::BPlusTreeBase_m_cached_leaf_begin;
const B_END: usize = L::BPlusTreeBase_m_cached_leaf_end;
/// `m_leaf_cache`, and the leaf array inside a `LeafNode`.
pub(crate) const CACHE: usize = 0x40;
pub(crate) const ARR: usize = 0x10;
const _: () = assert!(B_END + 8 == CACHE && L::BPlusTreeNode_m_tree == 8);

// BPlusTreeNode virtual slots (byte offsets).
const V_D0: usize = 0x08;
const V_IS_LEAF: usize = 0x10;
const V_GET_REF: usize = 0x20;
/// `ArrayParent::update_child_ref`
const V_UPDATE_CHILD_REF: usize = 0x18;

#[inline]
unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    rd(rd::<*const u8>(obj, 0), slot)
}
#[inline]
unsafe fn n_is_leaf(n: *mut u8) -> bool {
    let f: unsafe extern "C-unwind" fn(*mut u8) -> bool = core::mem::transmute(vfn(n, V_IS_LEAF));
    f(n)
}
#[inline]
unsafe fn n_get_ref(n: *mut u8) -> usize {
    let f: unsafe extern "C-unwind" fn(*mut u8) -> usize = core::mem::transmute(vfn(n, V_GET_REF));
    f(n)
}
#[inline]
unsafe fn n_delete(n: *mut u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(n, V_D0));
    f(n)
}

/// One element type's leaf array, as `BPlusTree<T>::LeafNode` derives from
/// it. `a` is the leaf array (`node + 0x10`).
pub(crate) trait Bpt: Elem + Sized {
    /// The cluster leaf whose structural operations this leaf shares.
    const KIND: Kind;
    /// `sizeof(BPlusTree<T>::LeafNode)`
    const NODE_SIZE: usize = Self::TREE_SIZE - CACHE;

    #[inline]
    unsafe fn leaf<'a>(a: *mut u8) -> CLeaf<'a> {
        CLeaf::from_ptr(a, Self::KIND)
    }
    unsafe fn get(a: *mut u8, i: usize) -> Self::V;
    unsafe fn set(a: *mut u8, i: usize, v: Self::V);
    unsafe fn insert(a: *mut u8, i: usize, v: Self::V);
    unsafe fn find_first(a: *mut u8, v: Self::V, begin: usize, end: usize) -> usize;
    unsafe fn size(a: *mut u8) -> usize;
    unsafe fn clear(a: *mut u8);
    /// `LeafArray::init_from_mem(mem)` (`cache_leaf`).
    unsafe fn init_from_mem(a: *mut u8, mem: MemRef);
    unsafe fn verify(a: *mut u8) {
        array_verify(Self::leaf(a).base().0);
    }
    unsafe fn erase(a: *mut u8, i: usize) {
        Self::leaf(a).erase(i)
    }
    /// `BPlusTree<T>::swap(ndx1, ndx2)`
    unsafe fn swap(this: *mut u8, a: usize, b: usize) {
        swap_plain::<Self>(this, a, b)
    }
}

// ---------------------------------------------------------------------------
// Integer-class leaves: ArrayInteger, ArrayBool, ArrayIntNull, ArrayBoolNull
// ---------------------------------------------------------------------------

/// `Array::clear()` (inline): `truncate(0)`.
#[inline]
unsafe fn array_clear(a: ArrayPtr) {
    a.truncate(0)
}

impl Bpt for I64 {
    const KIND: Kind = Kind::Int;
    unsafe fn get(a: *mut u8, i: usize) -> i64 {
        ArrayPtr(a).get(i)
    }
    unsafe fn set(a: *mut u8, i: usize, v: i64) {
        ArrayPtr(a).set(i, v)
    }
    unsafe fn insert(a: *mut u8, i: usize, v: i64) {
        ArrayPtr(a).insert(i, v)
    }
    unsafe fn find_first(a: *mut u8, v: i64, b: usize, e: usize) -> usize {
        ArrayPtr(a).find_first(v, b, e)
    }
    unsafe fn size(a: *mut u8) -> usize {
        ArrayPtr(a).size()
    }
    unsafe fn clear(a: *mut u8) {
        array_clear(ArrayPtr(a))
    }
    unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
        ArrayPtr(a).init_from_mem(mem)
    }
}

impl Bpt for Bool {
    const KIND: Kind = Kind::Int;
    /// `ArrayBool::get`: `Array::get(ndx) != 0`.
    unsafe fn get(a: *mut u8, i: usize) -> bool {
        ArrayPtr(a).get(i) != 0
    }
    unsafe fn set(a: *mut u8, i: usize, v: bool) {
        ArrayPtr(a).set(i, v as i64)
    }
    unsafe fn insert(a: *mut u8, i: usize, v: bool) {
        ArrayPtr(a).insert(i, v as i64)
    }
    unsafe fn find_first(a: *mut u8, v: bool, b: usize, e: usize) -> usize {
        ArrayPtr(a).find_first(v as i64, b, e)
    }
    unsafe fn size(a: *mut u8) -> usize {
        ArrayPtr(a).size()
    }
    unsafe fn clear(a: *mut u8) {
        array_clear(ArrayPtr(a))
    }
    unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
        ArrayPtr(a).init_from_mem(mem)
    }
}

/// `ArrayBool::null_value`
const BOOL_NULL: i64 = 3;

impl Bpt for OptBoolE {
    const KIND: Kind = Kind::BoolNull;
    unsafe fn get(a: *mut u8, i: usize) -> OptBool {
        let v = ArrayPtr(a).get(i);
        if v == BOOL_NULL {
            OptBool { v: 0, engaged: false }
        } else {
            OptBool { v: (v != 0) as u8, engaged: true }
        }
    }
    unsafe fn set(a: *mut u8, i: usize, v: OptBool) {
        ArrayPtr(a).set(i, if v.engaged { (v.v != 0) as i64 } else { BOOL_NULL })
    }
    unsafe fn insert(a: *mut u8, i: usize, v: OptBool) {
        ArrayPtr(a).insert(i, if v.engaged { (v.v != 0) as i64 } else { BOOL_NULL })
    }
    /// `ArrayBool::find_first(util::Optional<bool>, begin, end)`
    unsafe fn find_first(a: *mut u8, v: OptBool, b: usize, e: usize) -> usize {
        ArrayPtr(a).find_first(if v.engaged { (v.v != 0) as i64 } else { BOOL_NULL }, b, e)
    }
    unsafe fn size(a: *mut u8) -> usize {
        ArrayPtr(a).size()
    }
    unsafe fn clear(a: *mut u8) {
        array_clear(ArrayPtr(a))
    }
    unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
        ArrayPtr(a).init_from_mem(mem)
    }
}

impl Bpt for OptI64E {
    const KIND: Kind = Kind::IntNull;
    unsafe fn get(a: *mut u8, i: usize) -> OptI64 {
        let v = NullableInts::new(a).get(i);
        OptI64 { v: v.unwrap_or(0), engaged: v.is_some() }
    }
    unsafe fn set(a: *mut u8, i: usize, v: OptI64) {
        NullableInts::new(a).set(i, v.engaged.then_some(v.v))
    }
    unsafe fn insert(a: *mut u8, i: usize, v: OptI64) {
        NullableInts::new(a).insert(i, v.engaged.then_some(v.v))
    }
    unsafe fn find_first(a: *mut u8, v: OptI64, b: usize, e: usize) -> usize {
        crate::array_integer::find_first(a, v, b, e)
    }
    unsafe fn size(a: *mut u8) -> usize {
        NullableInts::new(a).size()
    }
    /// `ArrayIntNull::clear()`: `truncate(0); Array::add(0)`.
    unsafe fn clear(a: *mut u8) {
        let arr = ArrayPtr(a);
        arr.truncate(0);
        arr.add(0);
    }
    unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
        crate::array_integer::init_from_mem(a, mem)
    }
}

// ---------------------------------------------------------------------------
// BasicArray(Null)<float|double>
// ---------------------------------------------------------------------------

/// `$E` holds `$T`, and `$NE` holds `std::optional<$T>` as `$V`.
macro_rules! basic_leaf {
    ($E:ident, $NE:ident, $V:ident, $T:ty, $kind:ident) => {
        impl Bpt for $E {
            const KIND: Kind = Kind::$kind;
            unsafe fn get(a: *mut u8, i: usize) -> $T {
                BasicArray::<$T>::from_ptr(a).get(i)
            }
            unsafe fn set(a: *mut u8, i: usize, v: $T) {
                BasicArray::from_ptr(a).set(i, v)
            }
            unsafe fn insert(a: *mut u8, i: usize, v: $T) {
                BasicArray::from_ptr(a).insert(i, v)
            }
            unsafe fn find_first(a: *mut u8, v: $T, b: usize, e: usize) -> usize {
                BasicArray::from_ptr(a).find(v, b, e).unwrap_or(NPOS)
            }
            unsafe fn size(a: *mut u8) -> usize {
                BasicArray::<$T>::from_ptr(a).len()
            }
            unsafe fn clear(a: *mut u8) {
                BasicArray::<$T>::from_ptr(a).truncate(0)
            }
            unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
                BasicArray::<$T>::from_ptr(a).init_from_mem(mem)
            }
            /// `BasicArray<T>` has no `verify()` of its own beyond the release no-op.
            unsafe fn verify(_a: *mut u8) {}
        }

        impl Bpt for $NE {
            const KIND: Kind = Kind::$kind;
            unsafe fn get(a: *mut u8, i: usize) -> $V {
                let v = BasicArray::<$T>::from_ptr(a).get_nullable(i);
                $V { v: v.unwrap_or(0.0), engaged: v.is_some() }
            }
            unsafe fn set(a: *mut u8, i: usize, v: $V) {
                BasicArray::from_ptr(a).set_nullable(i, v.engaged.then_some(v.v))
            }
            unsafe fn insert(a: *mut u8, i: usize, v: $V) {
                BasicArray::from_ptr(a).insert_nullable(i, v.engaged.then_some(v.v))
            }
            unsafe fn find_first(a: *mut u8, v: $V, b: usize, e: usize) -> usize {
                BasicArray::from_ptr(a).find_nullable(v.engaged.then_some(v.v), b, e).unwrap_or(NPOS)
            }
            unsafe fn size(a: *mut u8) -> usize {
                $E::size(a)
            }
            unsafe fn clear(a: *mut u8) {
                $E::clear(a)
            }
            unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
                $E::init_from_mem(a, mem)
            }
            unsafe fn verify(_a: *mut u8) {}
        }
    };
}
basic_leaf!(F32, OptF32E, OptF32, f32, Float);
basic_leaf!(F64, OptF64E, OptF64, f64, Double);

/// `void BasicArray<float>::insert(size_t ndx, float value)` (out of line in
/// the optional leaves' lambdas).
///
/// # Safety
/// `this` must be an attached `BasicArray<float>` with a valid or null parent.
#[export_name = "_ZN5realm10BasicArrayIfE6insertEmf"]
pub unsafe extern "C-unwind" fn basic_array_float_insert(this: *mut u8, ndx: usize, value: f32) {
    BasicArray::from_ptr(this).insert(ndx, value)
}
/// `void BasicArray<double>::insert(size_t ndx, double value)`
///
/// # Safety
/// `this` must be an attached `BasicArray<double>` with a valid or null parent.
#[export_name = "_ZN5realm10BasicArrayIdE6insertEmd"]
pub unsafe extern "C-unwind" fn basic_array_double_insert(this: *mut u8, ndx: usize, value: f64) {
    BasicArray::from_ptr(this).insert(ndx, value)
}

// ---------------------------------------------------------------------------
// ArrayTimestamp
// ---------------------------------------------------------------------------

#[inline]
unsafe fn ts_secs(a: *mut u8) -> ArrayPtr {
    ArrayPtr(a.add(L::ArrayTimestamp_m_seconds))
}
#[inline]
unsafe fn ts_nanos(a: *mut u8) -> ArrayPtr {
    ArrayPtr(a.add(L::ArrayTimestamp_m_nanoseconds))
}

/// `Timestamp ArrayTimestamp::get(size_t ndx) const` (header-inline; also
/// emitted out of line).
#[export_name = "_ZNK5realm14ArrayTimestamp3getEm"]
pub(crate) unsafe extern "C" fn array_timestamp_get(a: *mut u8, i: usize) -> Ts {
    let secs = ts_secs(a);
    let s = secs.get(i + 1);
    if s == secs.get(0) {
        Ts { seconds: 0, nanoseconds: 0, is_null: true }
    } else {
        Ts { seconds: s, nanoseconds: ts_nanos(a).get(i) as i32, is_null: false }
    }
}

impl Bpt for TsE {
    const KIND: Kind = Kind::Timestamp;
    unsafe fn get(a: *mut u8, i: usize) -> Ts {
        array_timestamp_get(a, i)
    }
    unsafe fn set(a: *mut u8, i: usize, v: Ts) {
        crate::array_timestamp::set(a, i, v)
    }
    unsafe fn insert(a: *mut u8, i: usize, v: Ts) {
        crate::array_timestamp::insert(a, i, v)
    }
    unsafe fn find_first(a: *mut u8, v: Ts, b: usize, e: usize) -> usize {
        timestamp_find_first_equal(a, v, b, e)
    }
    unsafe fn size(a: *mut u8) -> usize {
        ts_secs(a).size() - 1
    }
    /// `m_seconds.clear(); m_nanoseconds.clear();`
    unsafe fn clear(a: *mut u8) {
        let s = ts_secs(a);
        s.truncate(0);
        s.add(0);
        ts_nanos(a).truncate(0);
    }
    unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
        crate::array_timestamp::init_from_mem(a, mem)
    }
    unsafe fn verify(a: *mut u8) {
        crate::array_timestamp::verify(a)
    }
}

// ---------------------------------------------------------------------------
// ArrayFixedBytes(Null)<ObjectId|UUID>, ArrayDecimal128, ArrayTypedLink
// ---------------------------------------------------------------------------

/// The `Array` of a payload-first leaf.
#[inline]
unsafe fn arr8(a: *mut u8) -> ArrayPtr {
    ArrayPtr(a.add(8))
}

macro_rules! fixed_leaf {
    ($E:ident, $NE:ident, $m:ident, $V:ident, $OV:ident, $n:literal) => {
        impl Bpt for $E {
            const KIND: Kind = Kind::$NE;
            unsafe fn get(a: *mut u8, i: usize) -> $V {
                let r = $m::get(a, i);
                let mut v = core::mem::MaybeUninit::<$V>::uninit();
                core::ptr::copy_nonoverlapping((&raw const r).cast::<u8>(), v.as_mut_ptr().cast::<u8>(), $n);
                v.assume_init()
            }
            unsafe fn set(a: *mut u8, i: usize, v: $V) {
                $m::set(a, i, (&raw const v).cast())
            }
            unsafe fn insert(a: *mut u8, i: usize, v: $V) {
                $m::insert(a, i, (&raw const v).cast())
            }
            unsafe fn find_first(a: *mut u8, v: $V, b: usize, e: usize) -> usize {
                $m::find_first(a, (&raw const v).cast(), b, e)
            }
            unsafe fn size(a: *mut u8) -> usize {
                $m::size(a)
            }
            unsafe fn clear(a: *mut u8) {
                array_clear(arr8(a))
            }
            unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
                arr8(a).init_from_mem(mem)
            }
        }
    };
}
fixed_leaf!(OidE, ObjectIdNull, object_id, Oid, OptOid, 12);
fixed_leaf!(UuidE, UuidNull, uuid, Uuid, OptUuid, 16);

impl Bpt for OptOidE {
    const KIND: Kind = Kind::ObjectIdNull;
    unsafe fn get(a: *mut u8, i: usize) -> OptOid {
        let r = object_id::null_get(a, i);
        let mut v = OptOid { v: Oid([0; 12]), engaged: false };
        core::ptr::copy_nonoverlapping((&raw const r).cast::<u8>(), (&raw mut v).cast::<u8>(), 13);
        v
    }
    unsafe fn set(a: *mut u8, i: usize, v: OptOid) {
        object_id::null_set(a, i, (&raw const v).cast())
    }
    unsafe fn insert(a: *mut u8, i: usize, v: OptOid) {
        object_id::null_insert(a, i, (&raw const v).cast())
    }
    unsafe fn find_first(a: *mut u8, v: OptOid, b: usize, e: usize) -> usize {
        object_id::null_find_first(a, (&raw const v).cast(), b, e)
    }
    unsafe fn size(a: *mut u8) -> usize {
        object_id::size(a)
    }
    unsafe fn clear(a: *mut u8) {
        array_clear(arr8(a))
    }
    unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
        arr8(a).init_from_mem(mem)
    }
}

impl Bpt for OptUuidE {
    const KIND: Kind = Kind::UuidNull;
    unsafe fn get(a: *mut u8, i: usize) -> OptUuid {
        let mut v = OptUuid { v: Uuid([0; 16]), engaged: false };
        uuid::null_get((&raw mut v).cast(), a, i);
        v
    }
    unsafe fn set(a: *mut u8, i: usize, v: OptUuid) {
        uuid::null_set(a, i, (&raw const v).cast())
    }
    unsafe fn insert(a: *mut u8, i: usize, v: OptUuid) {
        uuid::null_insert(a, i, (&raw const v).cast())
    }
    unsafe fn find_first(a: *mut u8, v: OptUuid, b: usize, e: usize) -> usize {
        uuid::null_find_first(a, (&raw const v).cast(), b, e)
    }
    unsafe fn size(a: *mut u8) -> usize {
        uuid::size(a)
    }
    unsafe fn clear(a: *mut u8) {
        array_clear(arr8(a))
    }
    unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
        arr8(a).init_from_mem(mem)
    }
}

impl Bpt for Dec {
    const KIND: Kind = Kind::Decimal;
    unsafe fn get(a: *mut u8, i: usize) -> Decimal128 {
        crate::array_decimal128::get(a, i)
    }
    unsafe fn set(a: *mut u8, i: usize, v: Decimal128) {
        crate::array_decimal128::set(a, i, v)
    }
    unsafe fn insert(a: *mut u8, i: usize, v: Decimal128) {
        crate::array_decimal128::insert(a, i, v)
    }
    unsafe fn find_first(a: *mut u8, v: Decimal128, b: usize, e: usize) -> usize {
        crate::array_decimal128::find_first(a, v, b, e)
    }
    unsafe fn size(a: *mut u8) -> usize {
        arr8(a).size()
    }
    unsafe fn clear(a: *mut u8) {
        array_clear(arr8(a))
    }
    unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
        arr8(a).init_from_mem(mem)
    }
}

/// `ArrayTypedLink`: two slots per element, `(table_key + 1) & 0x7fffffff`
/// and `obj_key + 1`.
#[inline]
fn tl_tk(v: &Link) -> i64 {
    ((v.table as i64) + 1) & 0x7FFF_FFFF
}

/// `ObjLink ArrayTypedLink::get(size_t ndx) const` (header-inline; also
/// emitted out of line). `this` is the `ArrayTypedLink` (payload vptr first).
#[export_name = "_ZNK5realm14ArrayTypedLink3getEm"]
pub(crate) unsafe extern "C" fn array_typed_link_get(this: *const u8, ndx: usize) -> Link {
    let arr = arr8(this.cast_mut());
    let n = ndx << 1;
    let tk = ((arr.get(n) - 1) as u32) & 0x7FFF_FFFF;
    Link::new(arr.get(n + 1) - 1, tk)
}

impl Bpt for LinkE {
    const KIND: Kind = Kind::TypedLink;
    unsafe fn get(a: *mut u8, i: usize) -> Link {
        array_typed_link_get(a, i)
    }
    unsafe fn set(a: *mut u8, i: usize, v: Link) {
        let arr = arr8(a);
        let n = i << 1;
        arr.set(n, tl_tk(&v));
        arr.set(n + 1, v.key + 1);
    }
    unsafe fn insert(a: *mut u8, i: usize, v: Link) {
        let arr = arr8(a);
        let n = i << 1;
        arr.insert(n, tl_tk(&v));
        arr.insert(n + 1, v.key + 1);
    }
    unsafe fn find_first(a: *mut u8, v: Link, b: usize, e: usize) -> usize {
        let arr = arr8(a);
        let tk = tl_tk(&v);
        let mut ndx = b.wrapping_mul(2);
        let end = e.wrapping_mul(2);
        loop {
            ndx = arr.find_first(tk, ndx, end);
            if ndx == NPOS {
                return NPOS;
            }
            if ndx & 1 == 0 && arr.get(ndx + 1) - 1 == v.key {
                return ndx / 2;
            }
            ndx += 1;
        }
    }
    unsafe fn size(a: *mut u8) -> usize {
        arr8(a).size() >> 1
    }
    unsafe fn clear(a: *mut u8) {
        array_clear(arr8(a))
    }
    unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
        arr8(a).init_from_mem(mem)
    }
}

// ---------------------------------------------------------------------------
// ArrayString, ArrayBinary, ArrayMixed
// ---------------------------------------------------------------------------

impl Bpt for StrE {
    const KIND: Kind = Kind::String;
    unsafe fn swap(this: *mut u8, a: usize, b: usize) {
        swap::swap_bytes::<Self>(this, a, b)
    }
    unsafe fn get(a: *mut u8, i: usize) -> Str {
        core::mem::transmute(crate::array_string::get(a, i))
    }
    unsafe fn set(a: *mut u8, i: usize, v: Str) {
        crate::array_string::set(a, i, v)
    }
    unsafe fn insert(a: *mut u8, i: usize, v: Str) {
        crate::array_string::insert(a, i, v)
    }
    unsafe fn find_first(a: *mut u8, v: Str, b: usize, e: usize) -> usize {
        crate::array_string::find_first(a, v, b, e)
    }
    unsafe fn size(a: *mut u8) -> usize {
        crate::array_string::size(a)
    }
    unsafe fn clear(a: *mut u8) {
        crate::array_string::clear(a)
    }
    unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
        crate::array_string::init_from_mem(a, mem)
    }
    unsafe fn verify(a: *mut u8) {
        crate::array_string::verify(a)
    }
}

impl Bpt for BinE {
    const KIND: Kind = Kind::Binary;
    unsafe fn swap(this: *mut u8, a: usize, b: usize) {
        swap::swap_bytes::<Self>(this, a, b)
    }
    unsafe fn get(a: *mut u8, i: usize) -> Str {
        core::mem::transmute(crate::array_binary::get(a, i))
    }
    unsafe fn set(a: *mut u8, i: usize, v: Str) {
        crate::array_binary::set(a, i, BinaryData { data: v.data, size: v.size })
    }
    unsafe fn insert(a: *mut u8, i: usize, v: Str) {
        crate::array_binary::insert(a, i, BinaryData { data: v.data, size: v.size })
    }
    unsafe fn find_first(a: *mut u8, v: Str, b: usize, e: usize) -> usize {
        crate::array_binary::find_first(a, BinaryData { data: v.data, size: v.size }, b, e)
    }
    unsafe fn size(a: *mut u8) -> usize {
        crate::array_binary::size(a)
    }
    unsafe fn clear(a: *mut u8) {
        crate::array_binary::clear(a)
    }
    unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
        crate::array_binary::init_from_mem(a, mem)
    }
    unsafe fn verify(a: *mut u8) {
        crate::array_binary::verify(a)
    }
}

impl Bpt for MixE {
    const KIND: Kind = Kind::Mixed;
    unsafe fn swap(this: *mut u8, a: usize, b: usize) {
        swap::swap_mixed(this, a, b)
    }
    unsafe fn get(a: *mut u8, i: usize) -> M {
        let mut m = core::mem::MaybeUninit::<M>::uninit();
        crate::array_mixed::get(m.as_mut_ptr().cast(), a, i);
        m.assume_init()
    }
    unsafe fn set(a: *mut u8, i: usize, v: M) {
        crate::array_mixed::set(a, i, v)
    }
    unsafe fn insert(a: *mut u8, i: usize, v: M) {
        crate::array_mixed::insert(a, i, v)
    }
    unsafe fn find_first(a: *mut u8, v: M, b: usize, e: usize) -> usize {
        crate::array_mixed::find_first(a, v, b, e)
    }
    /// `ArrayMixed::size()`: `m_composite.size()`.
    unsafe fn size(a: *mut u8) -> usize {
        ArrayPtr(a.add(L::ArrayMixed_m_composite)).size()
    }
    unsafe fn clear(a: *mut u8) {
        crate::array_mixed::clear(a)
    }
    unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
        crate::array_mixed::init_from_mem(a, mem)
    }
    unsafe fn verify(a: *mut u8) {
        crate::array_mixed::verify(a)
    }
}

// ---------------------------------------------------------------------------
// The tree and leaf members
// ---------------------------------------------------------------------------

/// `BPlusTree<T>::~BPlusTree()`: `m_leaf_cache`'s destructor has no effect
/// (the leaf arrays' destructors are empty), then `~BPlusTreeBase()`.
pub(crate) unsafe fn tree_d1(this: *mut u8) {
    base_d2(TreeRef::from_ptr(this))
}
pub(crate) unsafe fn tree_d0<E: Bpt>(this: *mut u8) {
    base_d2(TreeRef::from_ptr(this));
    operator_delete(this, E::TREE_SIZE)
}
pub(crate) unsafe fn leaf_d0<E: Bpt>(node: *mut u8) {
    operator_delete(node, E::NODE_SIZE)
}

/// `LeafNode::init_from_ref(ref)` → `LeafArray::init_from_ref(ref)`
pub(crate) unsafe fn leaf_init_from_ref<E: Bpt>(node: *mut u8, r: usize) {
    E::leaf(node.add(ARR)).init_from_ref(r)
}
pub(crate) unsafe fn leaf_get_ref<E: Bpt>(node: *mut u8) -> usize {
    E::leaf(node.add(ARR)).get_ref()
}
pub(crate) unsafe fn leaf_set_parent<E: Bpt>(node: *mut u8, p: *mut u8, n: usize) {
    E::leaf(node.add(ARR)).set_parent(p, n)
}
pub(crate) unsafe fn leaf_update_parent<E: Bpt>(node: *mut u8) {
    E::leaf(node.add(ARR)).update_parent()
}
pub(crate) unsafe fn leaf_size<E: Bpt>(node: *mut u8) -> usize {
    E::size(node.add(ARR))
}
/// `LeafNode::move(new_node, ndx, int64_t)` → `LeafArray::move(*dst, ndx)`
pub(crate) unsafe fn leaf_move<E: Bpt>(node: *mut u8, new_node: *mut u8, ndx: usize) {
    E::leaf(node.add(ARR)).move_to(E::leaf(new_node.add(ARR)), ndx)
}
pub(crate) unsafe fn leaf_verify<E: Bpt>(node: *mut u8) {
    E::verify(node.add(ARR))
}

/// `BPlusTreeLeaf* cache_leaf(MemRef mem)`
pub(crate) unsafe fn cache_leaf<E: Bpt>(this: *mut u8, mem: MemRef) -> *mut u8 {
    E::init_from_mem(this.add(CACHE + ARR), mem);
    this.add(CACHE)
}

/// `std::make_unique<LeafNode>(this)`; the storage is freed if the
/// allocator check throws (the constructor itself does not).
unsafe fn new_leaf<E: Bpt>(this: *mut u8) -> *mut u8 {
    let n = operator_new(E::NODE_SIZE);
    let alloc: *mut u8 = rd(this, B_ALLOC);
    construct_leaf::<E>(n, this, alloc);
    n
}

/// Deletes a half-built leaf through its virtual destructor on unwind
/// (`std::unique_ptr<BPlusTreeLeaf>`'s destructor).
struct LeafGuard(*mut u8);
impl Drop for LeafGuard {
    fn drop(&mut self) {
        unsafe { n_delete(self.0) }
    }
}

/// `std::unique_ptr<BPlusTreeLeaf> create_leaf_node()` (sret)
pub(crate) unsafe fn create_leaf_node<E: Bpt>(ret: *mut *mut u8, this: *mut u8) -> *mut *mut u8 {
    let n = new_leaf::<E>(this);
    let g = LeafGuard(n);
    E::leaf(n.add(ARR)).create();
    core::mem::forget(g);
    *ret = n;
    ret
}

/// `std::unique_ptr<BPlusTreeLeaf> init_leaf_node(ref_type ref)` (sret)
pub(crate) unsafe fn init_leaf_node<E: Bpt>(ret: *mut *mut u8, this: *mut u8, r: usize) -> *mut *mut u8 {
    let n = new_leaf::<E>(this);
    leaf_init_from_ref::<E>(n, r);
    *ret = n;
    ret
}

/// `void replace_root(std::unique_ptr<BPlusTreeNode> new_root)`
pub(crate) unsafe fn replace_root(this: *mut u8, new_root: *mut *mut u8) {
    base_replace_root(TreeRef::from_ptr(this), &mut *new_root.cast())
}

// The lambdas, as their `FunctionRef` trampolines.

/// `insert`'s `[value](node, ndx) { leaf->LeafArray::insert(ndx, value); return leaf->size(); }`
pub(crate) unsafe extern "C-unwind" fn insert_fun<E: Bpt>(obj: *mut u8, node: *mut u8, ndx: usize) -> usize {
    let a = node.add(ARR);
    E::insert(a, ndx, (obj as *const E::V).read());
    E::size(a)
}
/// `erase`'s `[](node, ndx) { leaf->LeafArray::erase(ndx); return leaf->size(); }`
pub(crate) unsafe extern "C-unwind" fn erase_fun<E: Bpt>(_obj: *mut u8, node: *mut u8, ndx: usize) -> usize {
    let a = node.add(ARR);
    E::erase(a, ndx);
    E::size(a)
}
/// `get_uncached`'s `[&value](node, ndx) { value = leaf->get(ndx); }`
pub(crate) unsafe extern "C-unwind" fn get_fun<E: Bpt>(obj: *mut u8, node: *mut u8, ndx: usize) {
    let out: *mut E::V = rd(obj, 0);
    out.write(E::get(node.add(ARR), ndx));
}
/// `set`'s `[value](node, ndx) { leaf->set(ndx, value); }`
pub(crate) unsafe extern "C-unwind" fn set_fun<E: Bpt>(obj: *mut u8, node: *mut u8, ndx: usize) {
    E::set(node.add(ARR), ndx, (obj as *const E::V).read());
}
/// `find_first`'s `[&result, value](node, offset)`: the value is the second
/// capture, at 8.
pub(crate) unsafe extern "C-unwind" fn find_fun<E: Bpt>(obj: *mut u8, node: *mut u8, offset: usize) -> i32 {
    let a = node.add(ARR);
    let sz = E::size(a);
    let i = E::find_first(a, (obj.add(8) as *const E::V).read(), 0, sz);
    if i < sz {
        let result: *mut usize = rd(obj, 0);
        *result = i + offset;
        return STOP;
    }
    ADVANCE
}

/// Inserts `value` at `n` (`BPlusTree<T>::insert`, inline at its callers).
pub(crate) unsafe fn insert<E: Bpt>(this: *mut u8, n: usize, value: E::V) {
    let mut v = value;
    base_bptree_insert(TreeRef::from_ptr(this), n, NodeFn::from_raw((&raw mut v).cast(), insert_fun::<E> as *const u8));
    wr(this, B_SIZE, rd::<usize>(this, B_SIZE) + 1);
}
/// `void erase(size_t n) override`
pub(crate) unsafe fn erase<E: Bpt>(this: *mut u8, n: usize) {
    // The lambda has no captures; `FunctionRef` points at the closure object.
    let mut closure = 0u8;
    base_bptree_erase(TreeRef::from_ptr(this), n, NodeFn::from_raw(&raw mut closure, erase_fun::<E> as *const u8));
    wr(this, B_SIZE, rd::<usize>(this, B_SIZE) - 1);
}
/// `T get_uncached(size_t n) const`
pub(crate) unsafe fn get_uncached<E: Bpt>(this: *mut u8, n: usize) -> E::V {
    let mut value = core::mem::MaybeUninit::<E::V>::uninit();
    let mut closure: *mut E::V = value.as_mut_ptr();
    TreeRef::from_ptr(this).access(n, NodeFn::from_raw((&raw mut closure).cast(), get_fun::<E> as *const u8));
    value.assume_init()
}
/// `T get(size_t n) const` (inline): the cached leaf, else `get_uncached`.
pub(crate) unsafe fn get<E: Bpt>(this: *mut u8, n: usize) -> E::V {
    let b: usize = rd(this, B_BEGIN);
    let e: usize = rd(this, B_END);
    if b <= n && n < e {
        E::get(this.add(CACHE + ARR), n - b)
    } else {
        get_uncached::<E>(this, n)
    }
}
/// `void set(size_t n, T value)`
pub(crate) unsafe fn set<E: Bpt>(this: *mut u8, n: usize, value: E::V) {
    let mut v = value;
    TreeRef::from_ptr(this).access(n, NodeFn::from_raw((&raw mut v).cast(), set_fun::<E> as *const u8));
}
/// `size_t find_first(T value) const noexcept`
pub(crate) unsafe fn find_first<E: Bpt>(this: *mut u8, value: E::V) -> usize {
    #[repr(C)]
    struct Closure<V> {
        result: *mut usize,
        value: V,
    }
    let mut result = NPOS;
    let mut c = Closure { result: &raw mut result, value };
    TreeRef::from_ptr(this).traverse(NodeFn::from_raw((&raw mut c).cast(), find_fun::<E> as *const u8));
    result
}

/// `void clear() override`
pub(crate) unsafe fn clear<E: Bpt>(this: *mut u8) {
    let root: *mut u8 = rd(this, B_ROOT);
    if n_is_leaf(root) {
        E::clear(root.add(ARR));
    } else {
        base_destroy(TreeRef::from_ptr(this));
        base_create(TreeRef::from_ptr(this));
        let parent: *mut u8 = rd(this, B_PARENT);
        if !parent.is_null() {
            let f: unsafe extern "C-unwind" fn(*mut u8, usize, usize) = core::mem::transmute(vfn(parent, V_UPDATE_CHILD_REF));
            let r = n_get_ref(rd(this, B_ROOT));
            f(parent, rd(this, B_NDX), r);
        }
    }
    wr::<usize>(this, B_SIZE, 0);
}

/// `void swap(size_t ndx1, size_t ndx2) override` for the trivially copyable
/// element types.
pub(crate) unsafe fn swap_plain<E: Bpt>(this: *mut u8, a: usize, b: usize) {
    let tmp = get::<E>(this, a);
    set::<E>(this, a, get::<E>(this, b));
    set::<E>(this, b, tmp);
}

const _: () = assert!(core::mem::size_of::<Link>() == 16 && L::ObjLink_m_table_key == 8);

/// `tree.traverse(func)` with a leaf loop: `f(value, index)` for every value,
/// leaf by leaf (the aggregate helpers' lambdas in bplustree.hpp).
pub(crate) unsafe fn for_each<E: Bpt>(this: *mut u8, f: &mut dyn FnMut(E::V, usize)) {
    #[repr(C)]
    struct Cap<'a, V> {
        f: &'a mut dyn FnMut(V, usize),
    }
    unsafe extern "C-unwind" fn cb<E: Bpt>(obj: *mut u8, node: *mut u8, offset: usize) -> i32 {
        let c = &mut *(obj as *mut Cap<'_, E::V>);
        let a = node.add(ARR);
        let sz = E::size(a);
        for i in 0..sz {
            (c.f)(E::get(a, i), i + offset);
        }
        ADVANCE
    }
    let mut c = Cap::<E::V> { f };
    TreeRef::from_ptr(this).traverse(NodeFn::from_raw((&raw mut c).cast(), cb::<E> as *const u8));
}

/// `BPlusTree<T>::for_all(func)`: `func` returns `false` to stop.
pub(crate) unsafe fn for_all<E: Bpt>(this: *mut u8, f: &mut dyn FnMut(E::V) -> bool) {
    #[repr(C)]
    struct Cap<'a, V> {
        f: &'a mut dyn FnMut(V) -> bool,
    }
    unsafe extern "C-unwind" fn cb<E: Bpt>(obj: *mut u8, node: *mut u8, _offset: usize) -> i32 {
        let c = &mut *(obj as *mut Cap<'_, E::V>);
        let a = node.add(ARR);
        let sz = E::size(a);
        for i in 0..sz {
            if !(c.f)(E::get(a, i)) {
                return STOP;
            }
        }
        ADVANCE
    }
    let mut c = Cap::<E::V> { f };
    TreeRef::from_ptr(this).traverse(NodeFn::from_raw((&raw mut c).cast(), cb::<E> as *const u8));
}
