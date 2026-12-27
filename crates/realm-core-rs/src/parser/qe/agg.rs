//! `CollectionColumnAggregate<T, Op>` for T = int64_t, float, double and
//! Decimal128 and the four `aggregate_operations` (aggregate_ops.hpp).
//! `CollectionColumnAggregate<Mixed, Op>` is in query_expression/columns.rs;
//! the layout (vptr, `ColumnsCollection<T>` at 8, the optional dictionary key
//! type after it) does not depend on `T`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::coll::vptrs;
use super::elem::*;
use crate::bplustree::TreeRef;
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::bpt::Bpt;
use crate::collection_parent::elem as ce;
use crate::cxx::operator_delete;
use crate::query_engine::{rd, wr, LocalString, TableRef};
use crate::query_expression::columns::{
    append_and_move, arrow, cc_alloc, cc_clb, cc_col, cc_copy_construct, cc_destroy_members, cc_lm,
    column_list_base_get_lists, columns_collection_description, get_links, idx_row, key_at, mixed_decimal, mixed_null,
    vb_set_value, CCA_CC, CCA_KEY_TYPE, CCA_KEY_TYPE_ENGAGED, CCA_SIZE, CC_LEAF,
};
use crate::query_expression::{
    lm_base_table, lm_nb_hops, lm_only_unary, lm_target_table, local_value_int, vb_from_list, vb_get_int,
    vb_set_null, vb_size, LocalObj, NewGuard, AggOp, VALUE_SEPARATOR,
};
use crate::bplustree::base_init_from_ref as bptree_init_from_ref;
use crate::dictionary::{ctor_alloc as dictionary_c1, d1 as dictionary_d1, size as dictionary_size};
use crate::obj::collections::get_dictionary as obj_get_dictionary;
use crate::query_expression::value_base_init_for_links;
use crate::terminate::terminate as util_terminate;

static QE_HPP: &[u8] = concat!(env!("REALM_UPSTREAM_SRC"), "/query_expression.hpp\0").as_bytes();

/// `REALM_UNREACHABLE()` in `do_dictionary_agg` (query_expression.hpp:3809):
/// only the `Mixed` operations aggregate dictionaries.
///
/// # Safety
///
/// None beyond `util::terminate`'s: it never returns.
unsafe fn dictionary_agg_unreachable() -> ! {
    // SAFETY: `terminate` takes a message, a file name and a line, all valid C strings
    // or integers, and an empty argument list.
    unsafe {
        let mut list = [0usize, 0usize];
        util_terminate(c"Unreachable code".as_ptr().cast(), QE_HPP.as_ptr(), 3809, &mut list)
    }
}

// ---------------------------------------------------------------------------
// Per element type
// ---------------------------------------------------------------------------

/// What the four operations need of `T`.
pub(crate) trait AggT {
    type Plain: Bpt;
    type Opt: Bpt;
    /// `m_is_nullable_storage` selects `BPlusTree<util::Optional<T>>`.
    const HAS_OPT: bool;
    /// The value type.
    type N: Copy;
    /// `ColumnSumType<T>`
    type S: Copy;
    /// `Average<T>::ResultType`
    type A: Copy;
    /// `value_is_null(v) ? None : v` for a `BPlusTree<StorageType>` element.
    fn plain(v: <Self::Plain as ce::Elem>::V) -> Option<Self::N>;
    fn opt(v: <Self::Opt as ce::Elem>::V) -> Option<Self::N>;
    /// `valid_for_agg(v)`
    fn valid(v: Self::N) -> bool;
    /// `std::less<>()(a, b)`
    fn lt(a: Self::N, b: Self::N) -> bool;
    /// `std::greater<>()(a, b)`
    fn gt(a: Self::N, b: Self::N) -> bool;
    fn mixed(v: Self::N) -> Mixed;
    fn sum_zero() -> Self::S;
    /// `Sum<T>::accumulate(v)`
    fn sum_add(s: &mut Self::S, v: Self::N) -> bool;
    fn sum_mixed(s: Self::S) -> Mixed;
    fn avg_zero() -> Self::A;
    /// `m_result += value` once valid.
    fn avg_add(a: &mut Self::A, v: Self::N);
    /// `Mixed(m_result / m_count)`
    fn avg_mixed(a: Self::A, count: usize) -> Mixed;
    /// `value.get<T>()` of a non-null `Mixed` holding a `T`.
    fn from_mixed(m: &Mixed) -> Self::N;
}

#[inline]
fn mixed_of(t: u32, w0: u64) -> Mixed {
    Mixed { m_type: t, _pad: 0, w: [w0, 0] }
}
#[inline]
fn mixed_float(v: f32) -> Mixed {
    if crate::obj::is_null_float_bits(v.to_bits()) {
        mixed_null()
    } else {
        mixed_of(10, v.to_bits() as u64)
    }
}
#[inline]
fn mixed_double(v: f64) -> Mixed {
    if crate::obj::is_null_double_bits(v.to_bits()) {
        mixed_null()
    } else {
        mixed_of(11, v.to_bits())
    }
}

impl AggT for EInt {
    type Plain = ce::I64;
    type Opt = ce::OptI64E;
    const HAS_OPT: bool = true;
    type N = i64;
    type S = i64;
    type A = f64;
    fn plain(v: i64) -> Option<i64> {
        Some(v)
    }
    fn opt(v: ce::OptI64) -> Option<i64> {
        if v.engaged {
            Some(v.v)
        } else {
            None
        }
    }
    fn valid(_v: i64) -> bool {
        true
    }
    fn lt(a: i64, b: i64) -> bool {
        a < b
    }
    fn gt(a: i64, b: i64) -> bool {
        a > b
    }
    fn mixed(v: i64) -> Mixed {
        mixed_of(1, v as u64)
    }
    fn sum_zero() -> i64 {
        0
    }
    /// `m_result = std::make_unsigned_t<T>(m_result) + value`: wraps.
    fn sum_add(s: &mut i64, v: i64) -> bool {
        *s = (*s as u64).wrapping_add(v as u64) as i64;
        true
    }
    fn sum_mixed(s: i64) -> Mixed {
        mixed_of(1, s as u64)
    }
    fn avg_zero() -> f64 {
        0.0
    }
    fn avg_add(a: &mut f64, v: i64) {
        *a += v as f64;
    }
    fn avg_mixed(a: f64, count: usize) -> Mixed {
        mixed_double(a / count as f64)
    }
    fn from_mixed(m: &Mixed) -> i64 {
        m.w[0] as i64
    }
}

macro_rules! agg_float {
    ($e:ty, $leaf:ty, $t:ty, $null:path, $mixed:ident, |$m:ident| $from:expr) => {
        impl AggT for $e {
            type Plain = $leaf;
            type Opt = $leaf;
            const HAS_OPT: bool = false;
            type N = $t;
            type S = f64;
            type A = f64;
            /// `value_is_null(float)`: the null bit pattern only.
            fn plain(v: $t) -> Option<$t> {
                if $null(v.to_bits()) {
                    None
                } else {
                    Some(v)
                }
            }
            fn opt(v: $t) -> Option<$t> {
                Self::plain(v)
            }
            /// `!null::is_null_float(val) && !std::isnan(val)`
            fn valid(v: $t) -> bool {
                !$null(v.to_bits()) && !v.is_nan()
            }
            fn lt(a: $t, b: $t) -> bool {
                a < b
            }
            fn gt(a: $t, b: $t) -> bool {
                a > b
            }
            fn mixed(v: $t) -> Mixed {
                $mixed(v)
            }
            fn sum_zero() -> f64 {
                0.0
            }
            fn sum_add(s: &mut f64, v: $t) -> bool {
                if Self::valid(v) {
                    *s += v as f64;
                    true
                } else {
                    false
                }
            }
            fn sum_mixed(s: f64) -> Mixed {
                mixed_double(s)
            }
            fn avg_zero() -> f64 {
                0.0
            }
            fn avg_add(a: &mut f64, v: $t) {
                *a += v as f64;
            }
            fn avg_mixed(a: f64, count: usize) -> Mixed {
                mixed_double(a / count as f64)
            }
            fn from_mixed($m: &Mixed) -> $t {
                $from
            }
        }
    };
}
agg_float!(EFloat, ce::F32, f32, crate::obj::is_null_float_bits, mixed_float, |m| f32::from_bits(m.w[0] as u32));
agg_float!(EDouble, ce::F64, f64, crate::obj::is_null_double_bits, mixed_double, |m| f64::from_bits(m.w[0]));

impl AggT for EDecimal {
    type Plain = ce::Dec;
    type Opt = ce::Dec;
    const HAS_OPT: bool = false;
    type N = Decimal128;
    type S = Decimal128;
    type A = Decimal128;
    fn plain(v: Decimal128) -> Option<Decimal128> {
        if crate::decimal128::is_null(&v) {
            None
        } else {
            Some(v)
        }
    }
    fn opt(v: Decimal128) -> Option<Decimal128> {
        Self::plain(v)
    }
    fn valid(v: Decimal128) -> bool {
        !crate::decimal128::is_null(&v) && !crate::decimal128::is_nan(&v)
    }
    fn lt(a: Decimal128, b: Decimal128) -> bool {
        crate::decimal128::lt(&a, &b)
    }
    fn gt(a: Decimal128, b: Decimal128) -> bool {
        crate::decimal128::gt(&a, &b)
    }
    fn mixed(v: Decimal128) -> Mixed {
        mixed_decimal(v.w)
    }
    fn sum_zero() -> Decimal128 {
        Decimal128::new()
    }
    fn sum_add(s: &mut Decimal128, v: Decimal128) -> bool {
        if Self::valid(v) {
            crate::decimal128::add_assign(s, v);
            true
        } else {
            false
        }
    }
    fn sum_mixed(s: Decimal128) -> Mixed {
        mixed_decimal(s.w)
    }
    fn avg_zero() -> Decimal128 {
        Self::sum_zero()
    }
    fn avg_add(a: &mut Decimal128, v: Decimal128) {
        crate::decimal128::add_assign(a, v);
    }
    fn avg_mixed(a: Decimal128, count: usize) -> Mixed {
        mixed_decimal(crate::decimal128::div_usize(&a, count).w)
    }
    fn from_mixed(m: &Mixed) -> Decimal128 {
        Decimal128 { w: m.w }
    }
}

/// One operation's state (`Operation op;`).
pub(crate) struct Acc<T: AggT> {
    op: AggOp,
    best: Option<T::N>,
    sum: T::S,
    avg: T::A,
    count: usize,
}
impl<T: AggT> Acc<T> {
    pub(crate) fn new(op: AggOp) -> Self {
        Acc { op, best: None, sum: T::sum_zero(), avg: T::avg_zero(), count: 0 }
    }
    pub(crate) fn accumulate(&mut self, v: T::N) {
        match self.op {
            AggOp::Min | AggOp::Max => {
                if T::valid(v) {
                    let better = match self.best {
                        None => true,
                        Some(b) => {
                            if self.op == AggOp::Min {
                                T::lt(v, b)
                            } else {
                                T::gt(v, b)
                            }
                        }
                    };
                    if better {
                        self.best = Some(v);
                    }
                }
            }
            AggOp::Sum => {
                if T::sum_add(&mut self.sum, v) {
                    self.count += 1;
                }
            }
            AggOp::Avg => {
                if T::valid(v) {
                    self.count += 1;
                    T::avg_add(&mut self.avg, v);
                }
            }
        }
    }
    pub(crate) fn is_null(&self) -> bool {
        match self.op {
            AggOp::Min | AggOp::Max => self.best.is_none(),
            AggOp::Sum => false,
            AggOp::Avg => self.count == 0,
        }
    }
    pub(crate) fn result(&self) -> Mixed {
        match self.op {
            AggOp::Min | AggOp::Max => T::mixed(self.best.unwrap()),
            AggOp::Sum => T::sum_mixed(self.sum),
            AggOp::Avg => T::avg_mixed(self.avg, self.count),
        }
    }
}

/// Storage for a `BPlusTree<T>` local.
#[repr(C, align(16))]
struct TreeBuf([u8; L::BPlusTreeMixed_SIZE]);
struct TreeGuard(*mut u8);
impl Drop for TreeGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is made right after what it destroys is constructed.
        unsafe { crate::bpt::tree_d1(self.0) }
    }
}
/// `accumulate<StorageType>(op, alloc, list_ref)`
///
/// # Safety
///
/// `alloc` is the column's allocator and `r` a valid ref to a `BPlusTree<E>`
/// root in it.
unsafe fn accumulate<T: AggT, E: Bpt>(acc: &mut Acc<T>, alloc: *mut u8, r: usize, conv: fn(E::V) -> Option<T::N>) {
    // SAFETY: the tree is built in storage large enough for any `BPlusTree<E>`
    // (asserted), initialized from the caller's ref and destroyed by the guard;
    // every index read is below its size.
    unsafe {
        assert!(E::TREE_SIZE <= L::BPlusTreeMixed_SIZE);
        let mut t = TreeBuf([0; L::BPlusTreeMixed_SIZE]);
        let tp = t.0.as_mut_ptr();
        crate::collection_parent::set_t::construct_tree::<E>(tp, alloc);
        let _g = TreeGuard(tp);
        bptree_init_from_ref(TreeRef::from_ptr(tp), r);
        let s: usize = rd(tp, L::BPlusTreeBase_m_size);
        // `for (unsigned j = 0; j < s; j++)`
        let mut j: u32 = 0;
        while (j as usize) < s {
            if let Some(v) = conv(crate::bpt::get::<E>(tp, j as usize)) {
                acc.accumulate(v);
            }
            j = j.wrapping_add(1);
        }
    }
}

struct DictLocal([u64; L::Dictionary_SIZE / 8]);
struct DictGuard(*mut u8);
impl Drop for DictGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is made right after what it destroys is constructed.
        unsafe { dictionary_d1(self.0) }
    }
}

/// `&m_columns_collection` (address arithmetic only).
#[inline]
fn cca_cc(this: *const u8) -> *mut u8 {
    this.wrapping_add(CCA_CC).cast_mut()
}

/// `void CollectionColumnAggregate<T, Op>::evaluate(Subexpr::Index&, ValueBase&)`
///
/// # Safety
///
/// `this` is a live `CollectionColumnAggregate<T, Op>` with its cluster set,
/// `index` a live `Subexpr::Index` and `dest` a constructed `ValueBase`.
pub(crate) unsafe fn evaluate<T: AggT>(op: AggOp, this: *mut u8, index: *mut u8, dest: *mut u8) {
    // SAFETY: the caller's contract; links, objects and dictionaries are locals that
    // outlive their use, list refs come from the column's own leaf, and every
    // index written to `dest` is below the size it was given.
    unsafe {
        let cc = cca_cc(this);
        let lm = cc_lm(cc);
        let col = cc_col(cc);
        if rd::<u8>(this, CCA_KEY_TYPE_ENGAGED) != 0 {
            // set_value_for_empty_dictionary() is set_null() for every non-Mixed
            // operation; do_dictionary_agg() is unreachable.
            if lm_nb_hops(lm) > 0 {
                let links = get_links(lm, idx_row(index));
                let sz = links.0.len();
                value_base_init_for_links(dest, lm_only_unary(lm) as u32, sz);
                if sz == 0 && lm_only_unary(lm) {
                    vb_set_null(dest, 0);
                }
                for t in 0..sz {
                    let target = lm_target_table(lm);
                    let obj = LocalObj::get(arrow(&target), key_at(&links, t));
                    let mut d = DictLocal([0; L::Dictionary_SIZE / 8]);
                    let dp = d.0.as_mut_ptr().cast::<u8>();
                    obj_get_dictionary(dp, obj.ptr().cast(), col);
                    let _g = DictGuard(dp);
                    if dictionary_size(dp) > 0 {
                        dictionary_agg_unreachable();
                    }
                    vb_set_null(dest, t);
                }
            } else {
                let r = crate::abi::array::ArrayPtr(cc.add(CC_LEAF)).get(idx_row(index));
                if r != 0 {
                    let base = lm_base_table(lm);
                    let mut d = DictLocal([0; L::Dictionary_SIZE / 8]);
                    let dp = d.0.as_mut_ptr().cast::<u8>();
                    dictionary_c1(dp, arrow(&base), col, r as usize);
                    let _g = DictGuard(dp);
                    dictionary_agg_unreachable();
                }
                vb_set_null(dest, 0);
            }
            return;
        }
        let alloc = cc_alloc(cc);
        let mut refs = local_value_int();
        refs.init();
        column_list_base_get_lists(cc_clb(cc), idx_row(index), refs.ptr());
        let rv = refs.vb();
        let sz = vb_size(rv);
        value_base_init_for_links(dest, (!vb_from_list(rv)) as u32, sz);
        let nullable = rd::<u8>(cc, crate::query_expression::columns::CC_NULLABLE) != 0;
        for i in 0..vb_size(rv) {
            let r = vb_get_int(rv, i) as usize;
            let mut acc = Acc::<T>::new(op);
            if r != 0 {
                if T::HAS_OPT && nullable {
                    accumulate::<T, T::Opt>(&mut acc, alloc, r, T::opt);
                } else {
                    accumulate::<T, T::Plain>(&mut acc, alloc, r, T::plain);
                }
            }
            if acc.is_null() {
                vb_set_null(dest, i);
            } else {
                let m = acc.result();
                vb_set_value(dest, i, &m);
            }
        }
    }
}

/// `make_subexpr<CollectionColumnAggregate>(*this)`; `vp` is the class's
/// vptr and `cc` that of `ColumnsCollection<T>`.
///
/// # Safety
///
/// `ret` is writable, `this` a live `CollectionColumnAggregate<T, Op>`, and
/// `vp`/`cc` the vptrs of that class and of `ColumnsCollection<T>`.
pub(crate) unsafe fn clone(ret: *mut *mut u8, this: *const u8, vp: *const u8, cc: *const u8) -> *mut *mut u8 {
    // SAFETY: the copy is built in a fresh `CCA_SIZE` block that the guard frees if it
    // throws; `ret` is written once it is complete.
    unsafe {
        let g = NewGuard::new(CCA_SIZE);
        let p = g.p;
        wr::<*const u8>(p, 0, vp);
        cc_copy_construct(p.add(CCA_CC), cca_cc(this), vptrs(cc));
        wr::<u64>(p, CCA_KEY_TYPE, rd(this, CCA_KEY_TYPE));
        *ret = g.release();
        ret
    }
}
/// `m_columns_collection.description(state) + "." + Operation::description()`
///
/// # Safety
///
/// `ret` is writable string storage, `this` a live
/// `CollectionColumnAggregate<T, Op>` and `state` a live `SerialisationState`.
pub(crate) unsafe fn description(op: AggOp, ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract; the local string is moved into `ret`.
    unsafe {
        let mut s = LocalString::new();
        columns_collection_description(s.ptr(), cca_cc(this), state);
        let name: &[u8] = match op {
            AggOp::Min => b"@min",
            AggOp::Max => b"@max",
            AggOp::Sum => b"@sum",
            AggOp::Avg => b"@avg",
        };
        append_and_move(ret, &mut s, &[VALUE_SEPARATOR, name]);
        ret
    }
}
/// `DataType(m_columns_collection.m_column_key.get_type())`
///
/// # Safety
///
/// `this` is a live `CollectionColumnAggregate<T, Op>`.
pub(crate) unsafe fn get_type(this: *const u8) -> i32 {
    // SAFETY: the caller's contract.
    unsafe {
        ((cc_col(cca_cc(this)) >> 16) & 0x3f) as i32
    }
}
/// # Safety
///
/// `this` is a live `CollectionColumnAggregate<T, Op>`.
pub(crate) unsafe fn get_base_table(this: *const u8) -> TableRef {
    // SAFETY: the caller's contract.
    unsafe {
        lm_base_table(cc_lm(cca_cc(this)))
    }
}
/// # Safety
///
/// `this` is a live `CollectionColumnAggregate<T, Op>` and `t` a valid table.
pub(crate) unsafe fn set_base_table(this: *mut u8, t: TableRef) {
    // SAFETY: the caller's contract.
    unsafe {
        crate::query_expression::columns::columns_collection_set_base_table(cca_cc(this), t)
    }
}
/// # Safety
///
/// `this` is a live `CollectionColumnAggregate<T, Op>` and `cluster` a cluster
/// of its table.
pub(crate) unsafe fn set_cluster(this: *mut u8, cluster: *const u8) {
    // SAFETY: the caller's contract.
    unsafe {
        crate::query_expression::columns::column_list_base_set_cluster(cc_clb(cca_cc(this)), cluster)
    }
}
/// # Safety
///
/// `this` is a live `CollectionColumnAggregate<T, Op>` and `tables` a live
/// vector.
pub(crate) unsafe fn collect_dependencies(this: *const u8, tables: *mut crate::query_engine::CxxVec<4>) {
    // SAFETY: the caller's contract.
    unsafe {
        crate::query_expression::link_map_collect_dependencies(cc_lm(cca_cc(this)), tables)
    }
}
/// # Safety
///
/// `this` is a constructed `CollectionColumnAggregate<T, Op>`, not used again.
pub(crate) unsafe fn d1(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe {
        cc_destroy_members(cca_cc(this));
    }
}
/// # Safety
///
/// `this` is a heap `CollectionColumnAggregate<T, Op>` from
/// `operator new(CCA_SIZE)`, not used again.
pub(crate) unsafe fn d0(this: *mut u8) {
    // SAFETY: the caller's contract: the members are destroyed, then the block freed.
    unsafe {
        cc_destroy_members(cca_cc(this));
        operator_delete(this, CCA_SIZE);
    }
}
