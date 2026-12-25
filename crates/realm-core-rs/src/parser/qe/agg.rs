//! `CollectionColumnAggregate<T, Op>` for T = int64_t, float, double and
//! Decimal128 and the four `aggregate_operations` (aggregate_ops.hpp).
//! `CollectionColumnAggregate<Mixed, Op>` is in query_expression/columns.rs;
//! the layout (vptr, `ColumnsCollection<T>` at 8, the optional dictionary key
//! type after it) does not depend on `T`.

use super::coll::vptrs;
use super::elem::*;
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

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm13BPlusTreeBase13init_from_refEm"]
    fn bptree_init_from_ref(this: *mut u8, r: usize);
    #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
    fn util_terminate(msg: *const u8, file: *const u8, line: i64, list: *mut [usize; 2]) -> !;
    #[link_name = "_ZN5realm10DictionaryC1ERNS_9AllocatorENS_6ColKeyEm"]
    fn dictionary_c1(this: *mut u8, alloc: *mut u8, col: i64, r: usize);
    #[link_name = "_ZN5realm10DictionaryD1Ev"]
    fn dictionary_d1(this: *mut u8);
    #[link_name = "_ZNK5realm3Obj14get_dictionaryENS_6ColKeyE"]
    fn obj_get_dictionary(ret: *mut u8, obj: *const u8, col: i64) -> *mut u8;
    #[link_name = "_ZNK5realm10Dictionary4sizeEv"]
    fn dictionary_size(this: *const u8) -> usize;
    #[link_name = "_ZN5realm9ValueBase14init_for_linksEbm"]
    fn value_base_init_for_links(this: *mut u8, only_unary_links: u32, size: usize);
}

static QE_HPP: &[u8] = concat!(env!("REALM_UPSTREAM_SRC"), "/query_expression.hpp\0").as_bytes();

/// `REALM_UNREACHABLE()` in `do_dictionary_agg` (query_expression.hpp:3809):
/// only the `Mixed` operations aggregate dictionaries.
unsafe fn dictionary_agg_unreachable() -> ! {
    let mut list = [0usize, 0usize];
    util_terminate(c"Unreachable code".as_ptr().cast(), QE_HPP.as_ptr(), 3809, &mut list)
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
    unsafe fn plain(v: <Self::Plain as ce::Elem>::V) -> Option<Self::N>;
    unsafe fn opt(v: <Self::Opt as ce::Elem>::V) -> Option<Self::N>;
    /// `valid_for_agg(v)`
    unsafe fn valid(v: Self::N) -> bool;
    /// `std::less<>()(a, b)`
    unsafe fn lt(a: Self::N, b: Self::N) -> bool;
    /// `std::greater<>()(a, b)`
    unsafe fn gt(a: Self::N, b: Self::N) -> bool;
    unsafe fn mixed(v: Self::N) -> Mixed;
    unsafe fn sum_zero() -> Self::S;
    /// `Sum<T>::accumulate(v)`
    unsafe fn sum_add(s: &mut Self::S, v: Self::N) -> bool;
    unsafe fn sum_mixed(s: Self::S) -> Mixed;
    unsafe fn avg_zero() -> Self::A;
    /// `m_result += value` once valid.
    unsafe fn avg_add(a: &mut Self::A, v: Self::N);
    /// `Mixed(m_result / m_count)`
    unsafe fn avg_mixed(a: Self::A, count: usize) -> Mixed;
    /// `value.get<T>()` of a non-null `Mixed` holding a `T`.
    unsafe fn from_mixed(m: &Mixed) -> Self::N;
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
    unsafe fn plain(v: i64) -> Option<i64> {
        Some(v)
    }
    unsafe fn opt(v: ce::OptI64) -> Option<i64> {
        if v.e {
            Some(v.v)
        } else {
            None
        }
    }
    unsafe fn valid(_v: i64) -> bool {
        true
    }
    unsafe fn lt(a: i64, b: i64) -> bool {
        a < b
    }
    unsafe fn gt(a: i64, b: i64) -> bool {
        a > b
    }
    unsafe fn mixed(v: i64) -> Mixed {
        mixed_of(1, v as u64)
    }
    unsafe fn sum_zero() -> i64 {
        0
    }
    /// `m_result = std::make_unsigned_t<T>(m_result) + value`: wraps.
    unsafe fn sum_add(s: &mut i64, v: i64) -> bool {
        *s = (*s as u64).wrapping_add(v as u64) as i64;
        true
    }
    unsafe fn sum_mixed(s: i64) -> Mixed {
        mixed_of(1, s as u64)
    }
    unsafe fn avg_zero() -> f64 {
        0.0
    }
    unsafe fn avg_add(a: &mut f64, v: i64) {
        *a += v as f64;
    }
    unsafe fn avg_mixed(a: f64, count: usize) -> Mixed {
        mixed_double(a / count as f64)
    }
    unsafe fn from_mixed(m: &Mixed) -> i64 {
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
            unsafe fn plain(v: $t) -> Option<$t> {
                if $null(v.to_bits()) {
                    None
                } else {
                    Some(v)
                }
            }
            unsafe fn opt(v: $t) -> Option<$t> {
                Self::plain(v)
            }
            /// `!null::is_null_float(val) && !std::isnan(val)`
            unsafe fn valid(v: $t) -> bool {
                !$null(v.to_bits()) && !v.is_nan()
            }
            unsafe fn lt(a: $t, b: $t) -> bool {
                a < b
            }
            unsafe fn gt(a: $t, b: $t) -> bool {
                a > b
            }
            unsafe fn mixed(v: $t) -> Mixed {
                $mixed(v)
            }
            unsafe fn sum_zero() -> f64 {
                0.0
            }
            unsafe fn sum_add(s: &mut f64, v: $t) -> bool {
                if Self::valid(v) {
                    *s += v as f64;
                    true
                } else {
                    false
                }
            }
            unsafe fn sum_mixed(s: f64) -> Mixed {
                mixed_double(s)
            }
            unsafe fn avg_zero() -> f64 {
                0.0
            }
            unsafe fn avg_add(a: &mut f64, v: $t) {
                *a += v as f64;
            }
            unsafe fn avg_mixed(a: f64, count: usize) -> Mixed {
                mixed_double(a / count as f64)
            }
            unsafe fn from_mixed($m: &Mixed) -> $t {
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
    unsafe fn plain(v: Decimal128) -> Option<Decimal128> {
        if crate::decimal128::is_null(&v) {
            None
        } else {
            Some(v)
        }
    }
    unsafe fn opt(v: Decimal128) -> Option<Decimal128> {
        Self::plain(v)
    }
    unsafe fn valid(v: Decimal128) -> bool {
        !crate::decimal128::is_null(&v) && !crate::decimal128::is_nan(&v)
    }
    unsafe fn lt(a: Decimal128, b: Decimal128) -> bool {
        crate::decimal128::lt(&a, &b)
    }
    unsafe fn gt(a: Decimal128, b: Decimal128) -> bool {
        crate::decimal128::gt(&a, &b)
    }
    unsafe fn mixed(v: Decimal128) -> Mixed {
        mixed_decimal(v.w)
    }
    unsafe fn sum_zero() -> Decimal128 {
        let mut d = Decimal128 { w: [0; 2] };
        crate::decimal128::ctor_default_c1(&mut d);
        d
    }
    unsafe fn sum_add(s: &mut Decimal128, v: Decimal128) -> bool {
        if Self::valid(v) {
            crate::decimal128::add_assign(s, v);
            true
        } else {
            false
        }
    }
    unsafe fn sum_mixed(s: Decimal128) -> Mixed {
        mixed_decimal(s.w)
    }
    unsafe fn avg_zero() -> Decimal128 {
        Self::sum_zero()
    }
    unsafe fn avg_add(a: &mut Decimal128, v: Decimal128) {
        crate::decimal128::add_assign(a, v);
    }
    unsafe fn avg_mixed(a: Decimal128, count: usize) -> Mixed {
        mixed_decimal(crate::decimal128::div_usize(&a, count).w)
    }
    unsafe fn from_mixed(m: &Mixed) -> Decimal128 {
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
    pub(crate) unsafe fn new(op: AggOp) -> Self {
        Acc { op, best: None, sum: T::sum_zero(), avg: T::avg_zero(), count: 0 }
    }
    pub(crate) unsafe fn accumulate(&mut self, v: T::N) {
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
    pub(crate) unsafe fn result(&self) -> Mixed {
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
        unsafe { crate::bpt::tree_d1(self.0) }
    }
}
/// `accumulate<StorageType>(op, alloc, list_ref)`
unsafe fn accumulate<T: AggT, E: Bpt>(acc: &mut Acc<T>, alloc: *mut u8, r: usize, conv: unsafe fn(E::V) -> Option<T::N>) {
    assert!(E::TREE_SIZE <= L::BPlusTreeMixed_SIZE);
    let mut t = TreeBuf([0; L::BPlusTreeMixed_SIZE]);
    let tp = t.0.as_mut_ptr();
    crate::collection_parent::set_t::construct_tree::<E>(tp, alloc);
    let _g = TreeGuard(tp);
    bptree_init_from_ref(tp, r);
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

struct DictLocal([u64; L::Dictionary_SIZE / 8]);
struct DictGuard(*mut u8);
impl Drop for DictGuard {
    fn drop(&mut self) {
        unsafe { dictionary_d1(self.0) }
    }
}

#[inline]
unsafe fn cca_cc(this: *const u8) -> *mut u8 {
    this.add(CCA_CC) as *mut u8
}

/// `void CollectionColumnAggregate<T, Op>::evaluate(Subexpr::Index&, ValueBase&)`
pub(crate) unsafe fn evaluate<T: AggT>(op: AggOp, this: *mut u8, index: *mut u8, dest: *mut u8) {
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
                obj_get_dictionary(dp, obj.ptr(), col);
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

/// `make_subexpr<CollectionColumnAggregate>(*this)`; `vp` is the class's
/// vptr and `cc` that of `ColumnsCollection<T>`.
pub(crate) unsafe fn clone(ret: *mut *mut u8, this: *const u8, vp: *const u8, cc: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(CCA_SIZE);
    let p = g.p;
    wr::<*const u8>(p, 0, vp);
    cc_copy_construct(p.add(CCA_CC), cca_cc(this), vptrs(cc));
    wr::<u64>(p, CCA_KEY_TYPE, rd(this, CCA_KEY_TYPE));
    *ret = g.release();
    ret
}
/// `m_columns_collection.description(state) + "." + Operation::description()`
pub(crate) unsafe fn description(op: AggOp, ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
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
/// `DataType(m_columns_collection.m_column_key.get_type())`
pub(crate) unsafe fn get_type(this: *const u8) -> i32 {
    ((cc_col(cca_cc(this)) >> 16) & 0x3f) as i32
}
pub(crate) unsafe fn get_base_table(this: *const u8) -> TableRef {
    lm_base_table(cc_lm(cca_cc(this)))
}
pub(crate) unsafe fn set_base_table(this: *mut u8, t: TableRef) {
    crate::query_expression::columns::columns_collection_set_base_table(cca_cc(this), t)
}
pub(crate) unsafe fn set_cluster(this: *mut u8, cluster: *const u8) {
    crate::query_expression::columns::column_list_base_set_cluster(cc_clb(cca_cc(this)), cluster)
}
pub(crate) unsafe fn collect_dependencies(this: *const u8, tables: *mut crate::query_engine::CxxVec<4>) {
    crate::query_expression::link_map_collect_dependencies(cc_lm(cca_cc(this)), tables)
}
pub(crate) unsafe fn d1(this: *mut u8) {
    cc_destroy_members(cca_cc(this));
}
pub(crate) unsafe fn d0(this: *mut u8) {
    cc_destroy_members(cca_cc(this));
    operator_delete(this, CCA_SIZE);
}
