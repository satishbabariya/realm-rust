//! `CompareBase` and `Compare<TCond>`: an `Expression` comparing two
//! subexpressions with one of the sixteen `query_conditions.hpp` functors
//! (`ValueBase::compare<TCond>` is inlined into `find_first`).
//!
//! Layout (0x60 bytes): Expression vptr 0, `m_left` 8, `m_right` 0x10,
//! `m_cluster` 0x18, `m_left_const_values` 0x20, `m_right_const_values`
//! 0x28, `m_has_matches` 0x30, `m_matches` (vector<ObjKey>) 0x38,
//! `m_index_get` 0x50, `m_index_end` 0x58.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::sub::*;
use crate::array_mixed::Mixed;
use crate::cxx::operator_delete;
use crate::libstdcxx::StdVec;
use core::mem::{offset_of, size_of};
use crate::db::{format_into, p_string};
use crate::query::cond::{self, Cond};
use crate::query_engine::{rd, wr, LocalString, StringGuard, TableRef};
use crate::query_expression::{s_plus_rr, vb_from_list, vb_size, NewGuard, IDX_SUB, IDX_SUB_SIZE, NPOS, QV_SIZE};
use crate::serializer::{s_append, s_bytes, s_move_construct};
use crate::table_ref::{const_table_ref_bool, TableRefRepr};
use crate::unicode::std_string_from_bytes;

/// `realm::CompareBase` (and every `Compare<TCond>`, which adds no members).
#[repr(C)]
struct CompareBase {
    vptr: *const u8,
    /// `std::unique_ptr<Subexpr> m_left`
    left: *mut u8,
    /// `std::unique_ptr<Subexpr> m_right`
    right: *mut u8,
    cluster: *const u8,
    /// `ValueBase* m_left_const_values`
    left_const: *mut u8,
    /// `ValueBase* m_right_const_values`
    right_const: *mut u8,
    has_matches: bool,
    /// `std::vector<ObjKey> m_matches`
    matches: StdVec<i64>,
    index_get: usize,
    index_end: usize,
}
pub(crate) const C_LEFT: usize = offset_of!(CompareBase, left);
pub(crate) const C_RIGHT: usize = offset_of!(CompareBase, right);
pub(crate) const C_SIZE: usize = size_of::<CompareBase>();
const _: () = assert!(C_LEFT == 0x08 && C_RIGHT == 0x10 && C_SIZE == 0x60);
const _: () = assert!(offset_of!(CompareBase, cluster) == 0x18);
const _: () = assert!(offset_of!(CompareBase, left_const) == 0x20);
const _: () = assert!(offset_of!(CompareBase, right_const) == 0x28);
const _: () = assert!(offset_of!(CompareBase, has_matches) == 0x30);
const _: () = assert!(offset_of!(CompareBase, matches) == 0x38);
const _: () = assert!(offset_of!(CompareBase, index_get) == 0x50);
const _: () = assert!(offset_of!(CompareBase, index_end) == 0x58);

/// The `CompareBase` at `this`.
///
/// # Safety
///
/// `this` points to a `CompareBase` (its fields may be uninitialized only if
/// the caller writes them before reading), and nothing else accesses it
/// during `'a`.
#[inline]
unsafe fn cb<'a>(this: *mut u8) -> &'a mut CompareBase {
    debug_assert!(this.cast::<CompareBase>().is_aligned());
    // SAFETY: the caller's contract.
    unsafe { &mut *this.cast::<CompareBase>() }
}
/// [`cb`], shared.
///
/// # Safety
///
/// `this` points to a constructed `CompareBase` that nothing mutates during
/// `'a`.
#[inline]
unsafe fn cb_ref<'a>(this: *const u8) -> &'a CompareBase {
    debug_assert!(this.cast::<CompareBase>().is_aligned());
    // SAFETY: the caller's contract.
    unsafe { &*this.cast::<CompareBase>() }
}

const CMP_ANY: u8 = 0;
const CMP_ALL: u8 = 1;
const CMP_NONE: u8 = 2;

extern "C" {
    #[link_name = "_ZTVN5realm11CompareBaseE"]
    static COMPARE_BASE_VT: [*const u8; 0];
    #[link_name = "_ZTIN5realm9ValueBaseE"]
    static TI_VALUE_BASE: u8;
    #[link_name = "_ZTIN5realm7SubexprE"]
    static TI_SUBEXPR: u8;
    #[link_name = "_ZTIN5realm15ObjPropertyBaseE"]
    static TI_OBJ_PROPERTY_BASE: u8;
    #[link_name = "__dynamic_cast"]
    fn dynamic_cast(p: *const u8, src: *const u8, dst: *const u8, hint: isize) -> *mut u8;
}

/// `CompareBase`'s vptr: its vtable + 16.
#[inline]
fn compare_base_vptr() -> *const u8 {
    (&raw const COMPARE_BASE_VT).cast::<u8>().wrapping_add(16)
}

/// `dynamic_cast<ValueBase*>(e)` (a cross cast from `Subexpr`).
///
/// # Safety
///
/// `e` is null or a live `Subexpr`.
unsafe fn as_value_base(e: *mut u8) -> *mut u8 {
    if e.is_null() {
        return e;
    }
    // SAFETY: a live polymorphic object and the two class typeinfos.
    unsafe { dynamic_cast(e, &raw const TI_SUBEXPR, &raw const TI_VALUE_BASE, -2) }
}

/// The constant-values pointers both constructors set after the operands.
///
/// # Safety
///
/// `c`'s operands are live expressions.
unsafe fn init_const_values(c: &mut CompareBase) {
    // SAFETY: the caller's contract; each operand is asked, then cast.
    unsafe {
        if s_has_constant_evaluation(c.left) {
            c.left_const = as_value_base(c.left);
        }
        if s_has_constant_evaluation(c.right) {
            c.right_const = as_value_base(c.right);
        }
    }
}

/// The members after the operands, value-initialized (`m_cluster` is left
/// unset, as in C++).
fn zero_members(c: &mut CompareBase) {
    c.has_matches = false;
    c.left_const = core::ptr::null_mut();
    c.right_const = core::ptr::null_mut();
    c.matches = StdVec::EMPTY;
    c.index_get = 0;
    c.index_end = 0;
}

/// Destroys what a constructor built if a virtual call throws.
struct BaseGuard(*mut u8);
impl Drop for BaseGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is made once the operands and members are set.
        unsafe { base_destroy(self.0) }
    }
}

/// `CompareBase(std::unique_ptr<Subexpr> left, std::unique_ptr<Subexpr> right)`
///
/// # Safety
///
/// `this` is writable `CompareBase` storage; `left` and `right` hold live
/// expressions, which are moved from.
#[export_name = "_ZN5realm11CompareBaseC2ESt10unique_ptrINS_7SubexprESt14default_deleteIS2_EES5_"]
pub unsafe extern "C-unwind" fn compare_base_c2(this: *mut u8, left: *mut *mut u8, right: *mut *mut u8) {
    // SAFETY: the caller's contract; every member is written before the
    // guard can destroy the object.
    unsafe {
        let c = cb(this);
        c.vptr = compare_base_vptr();
        c.left = core::mem::replace(&mut *left, core::ptr::null_mut());
        c.right = core::mem::replace(&mut *right, core::ptr::null_mut());
        zero_members(c);
        let g = BaseGuard(this);
        init_const_values(cb(this));
        core::mem::forget(g);
    }
}
/// # Safety
///
/// As [`compare_base_c2`].
#[export_name = "_ZN5realm11CompareBaseC1ESt10unique_ptrINS_7SubexprESt14default_deleteIS2_EES5_"]
pub unsafe extern "C-unwind" fn compare_base_c1(this: *mut u8, left: *mut *mut u8, right: *mut *mut u8) {
    // SAFETY: the same contract.
    unsafe { compare_base_c2(this, left, right) }
}

/// `CompareBase(const CompareBase& other)`: both operands cloned
/// (`m_cluster` is left unset, as in C++).
///
/// # Safety
///
/// `this` is writable `CompareBase` storage and `other` a live one.
#[export_name = "_ZN5realm11CompareBaseC2ERKS0_"]
pub unsafe extern "C-unwind" fn compare_base_copy_c2(this: *mut u8, other: *const u8) {
    /// Deletes the cloned left operand if the right clone throws.
    struct Left(*mut u8);
    impl Drop for Left {
        fn drop(&mut self) {
            // SAFETY: the guard holds the clone made just before it.
            unsafe { s_delete(self.0) }
        }
    }
    // SAFETY: the caller's contract; the left clone is guarded until the
    // right one exists, and every member is written before the base guard.
    unsafe {
        let o = cb_ref(other);
        let c = cb(this);
        c.vptr = compare_base_vptr();
        c.left = s_clone(o.left);
        let lg = Left(c.left);
        c.right = s_clone(o.right);
        core::mem::forget(lg);
        zero_members(c);
        let g = BaseGuard(this);
        init_const_values(cb(this));
        core::mem::forget(g);
    }
}
/// # Safety
///
/// As [`compare_base_copy_c2`].
#[export_name = "_ZN5realm11CompareBaseC1ERKS0_"]
pub unsafe extern "C-unwind" fn compare_base_copy_c1(this: *mut u8, other: *const u8) {
    // SAFETY: the same contract.
    unsafe { compare_base_copy_c2(this, other) }
}

/// `~CompareBase()`: `m_matches`, then `m_right`, then `m_left`.
///
/// # Safety
///
/// `this` is a constructed `CompareBase`, not used again.
pub(crate) unsafe fn base_destroy(this: *mut u8) {
    // SAFETY: the caller's contract; the matches vector owns its buffer and
    // each operand is null or owned.
    unsafe {
        let c = cb(this);
        c.vptr = compare_base_vptr();
        if !c.matches.begin().is_null() {
            operator_delete(c.matches.begin().cast(), c.matches.capacity_bytes());
        }
        s_delete(c.right);
        s_delete(c.left);
    }
}

/// # Safety
///
/// `this` is a live `CompareBase` and `t` a valid table.
#[export_name = "_ZN5realm11CompareBase14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn compare_base_set_base_table(this: *mut u8, t: TableRef) {
    // SAFETY: the caller's contract; both operands are live.
    unsafe {
        let c = cb_ref(this);
        s_set_base_table(c.left, t);
        s_set_base_table(c.right, t);
    }
}
/// # Safety
///
/// `this` is a live `CompareBase` and `cluster` a cluster of its table.
#[export_name = "_ZN5realm11CompareBase11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn compare_base_set_cluster(this: *mut u8, cluster: *const u8) {
    // SAFETY: the caller's contract; both operands are live.
    unsafe {
        let c = cb(this);
        if c.has_matches {
            c.cluster = cluster;
        } else {
            s_set_cluster(c.left, cluster);
            s_set_cluster(c.right, cluster);
        }
    }
}
/// # Safety
///
/// `this` is a live `CompareBase`.
#[export_name = "_ZNK5realm11CompareBase14get_base_tableEv"]
pub unsafe extern "C-unwind" fn compare_base_get_base_table(this: *const u8) -> TableRef {
    // SAFETY: the caller's contract; both operands are live.
    unsafe {
        let c = cb_ref(this);
        let l = s_get_base_table(c.left);
        let r = s_get_base_table(c.right);
        if const_table_ref_bool((&l as *const TableRef).cast::<TableRefRepr>()) {
            l
        } else {
            r
        }
    }
}
/// # Safety
///
/// `this` is a live `CompareBase` and `tables` a live `vector<TableKey>`.
#[export_name = "_ZNK5realm11CompareBase20collect_dependenciesERSt6vectorINS_8TableKeyESaIS2_EE"]
pub unsafe extern "C-unwind" fn compare_base_collect_dependencies(this: *const u8, tables: *mut u8) {
    // SAFETY: the caller's contract; both operands are live.
    unsafe {
        let c = cb_ref(this);
        s_collect_dependencies(c.left, tables);
        s_collect_dependencies(c.right, tables);
    }
}

/// `size_t find_first_with_matches(size_t start, size_t end) const`
///
/// # Safety
///
/// `this` is a live `CompareBase` whose matches are set, with its cluster.
#[export_name = "_ZNK5realm11CompareBase23find_first_with_matchesEmm"]
pub unsafe extern "C-unwind" fn compare_base_find_first_with_matches(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract.
    let c = unsafe { cb(this) };
    if c.index_end == 0 || start >= end {
        return NPOS;
    }
    // SAFETY: the cluster is live and `start < end` rows lie in it.
    let first_key = unsafe { crate::cluster::Cluster::from_ptr(c.cluster).key(start) };
    let matches = c.matches.as_slice();
    let actual_key = if c.index_get < c.index_end && matches[c.index_get] <= first_key {
        let mut k = matches[c.index_get];
        while first_key > k {
            c.index_get += 1;
            if c.index_get == c.index_end {
                return NPOS;
            }
            k = matches[c.index_get];
        }
        k
    } else {
        // std::lower_bound
        let first = matches.partition_point(|&k| k < first_key);
        if first == matches.len() {
            return NPOS;
        }
        matches[first]
    };
    let last_key = if start + 1 == end {
        first_key
    } else {
        // SAFETY: as above.
        unsafe { crate::cluster::Cluster::from_ptr(c.cluster).key(end - 1) }
    };
    if actual_key > last_key {
        return NPOS;
    }
    // SAFETY: as above.
    unsafe { crate::cluster::Cluster::from_ptr(c.cluster).lower_bound_key((actual_key as u64).wrapping_sub(crate::cluster::Cluster::from_ptr(c.cluster).offset())) }
}

// ---------------------------------------------------------------------------
// Compare<TCond>
// ---------------------------------------------------------------------------

/// What `Compare<TCond>` does differently per condition beyond the functor.
pub(crate) trait CmpCond: Cond {
    /// The string conditions (arguments reversed in `compare` and
    /// `description`).
    const STRING: bool = false;
    /// `Greater`, `GreaterEqual`, `Less`, `LessEqual`.
    const ORDER: bool = false;
    const EQUAL: bool = false;
    const NOT_EQUAL: bool = false;
}
impl CmpCond for cond::Equal {
    const EQUAL: bool = true;
}
impl CmpCond for cond::NotEqual {
    const NOT_EQUAL: bool = true;
}
impl CmpCond for cond::Greater {
    const ORDER: bool = true;
}
impl CmpCond for cond::GreaterEqual {
    const ORDER: bool = true;
}
impl CmpCond for cond::Less {
    const ORDER: bool = true;
}
impl CmpCond for cond::LessEqual {
    const ORDER: bool = true;
}
impl CmpCond for cond::EqualIns {}
impl CmpCond for cond::NotEqualIns {}
macro_rules! string_cond {
    ($($c:ident),*) => {$(impl CmpCond for cond::$c { const STRING: bool = true; })*};
}
string_cond!(BeginsWith, BeginsWithIns, EndsWith, EndsWithIns, Contains, ContainsIns, Like, LikeIns);

/// `~Compare()` (complete object).
///
/// # Safety
///
/// `this` is a constructed `Compare<TCond>`, not used again.
pub(crate) unsafe fn d1(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe {
        base_destroy(this);
    }
}
/// # Safety
///
/// `this` is a heap `Compare<TCond>` from `operator new(C_SIZE)`, not used again.
pub(crate) unsafe fn d0(this: *mut u8) {
    // SAFETY: the caller's contract: the members are destroyed, then the block freed.
    unsafe {
        base_destroy(this);
        operator_delete(this, C_SIZE);
    }
}

/// `std::unique_ptr<Expression> clone() const`: `new Compare(*this)`.
///
/// # Safety
///
/// `ret` is writable, `this` a live `Compare<TCond>` and `vptr` its vptr.
pub(crate) unsafe fn clone(ret: *mut *mut u8, this: *const u8, vptr: *const u8) -> *mut *mut u8 {
    // SAFETY: the copy is built in a fresh `C_SIZE` block that the guard frees if it
    // throws; `ret` is written once it is complete.
    unsafe {
        let g = NewGuard::new(C_SIZE);
        compare_base_copy_c2(g.p, this);
        let p = g.release();
        *ret = p;
        wr(p, 0, vptr);
        ret
    }
}

/// # Safety
///
/// `vb` is a constructed `ValueBase` with more than `i` values, none of them
/// mutated during `'a`.
#[inline]
unsafe fn m_ref<'a>(vb: *const u8, i: usize) -> &'a Mixed {
    // SAFETY: the caller's contract; values are `QV_SIZE` apart from `m_first`.
    unsafe {
        &*(crate::query_expression::vb_first(vb).add(i * QV_SIZE) as *const Mixed)
    }
}
/// # Safety
///
/// `vb` is a constructed `ValueBase` with more than `i` values.
#[inline]
unsafe fn m_ptr(vb: *const u8, i: usize) -> *mut Mixed {
    // SAFETY: the caller's contract; values are `QV_SIZE` apart from `m_first`.
    unsafe {
        crate::query_expression::vb_first(vb).add(i * QV_SIZE) as *mut Mixed
    }
}
fn mixed_less(a: &Mixed, b: &Mixed) -> bool {
    // SAFETY: both are borrowed `Mixed` values.
    unsafe { crate::mixed::compare(a, b) < 0 }
}
fn mixed_eq(a: &Mixed, b: &Mixed) -> bool {
    // SAFETY: both are borrowed `Mixed` values.
    unsafe { crate::mixed::compare(a, b) == 0 }
}

/// `ValueBase::sort()`
///
/// # Safety
///
/// `vb` is a constructed `ValueBase` that nothing else accesses meanwhile.
unsafe fn vb_sort(vb: *mut u8) {
    // SAFETY: the caller's contract; `[first, first + size)` are its values.
    unsafe {
        use crate::query_expression::VB_SORTED;
        if rd::<u8>(vb, VB_SORTED) == 0 {
            let first = m_ptr(vb, 0);
            crate::set::cxx_sort(first, first.add(vb_size(vb)), &mut |a: &Mixed, b: &Mixed| mixed_less(a, b));
            wr::<u8>(vb, VB_SORTED, 1);
        }
    }
}

/// `std::unique(vb.begin(), vb.end()) - vb.begin()`
///
/// # Safety
///
/// As [`vb_sort`].
unsafe fn vb_unique(vb: *mut u8) -> usize {
    // SAFETY: the caller's contract; every index read is below the size.
    unsafe {
        let first = m_ptr(vb, 0);
        let n = vb_size(vb);
        // __adjacent_find
        let mut i = 0;
        if n == 0 {
            return 0;
        }
        loop {
            if i + 1 == n {
                return n;
            }
            if mixed_eq(&*first.add(i), &*first.add(i + 1)) {
                break;
            }
            i += 1;
        }
        let mut dest = i;
        let mut j = i + 1;
        loop {
            j += 1;
            if j == n {
                break;
            }
            if !mixed_eq(&*first.add(dest), &*first.add(j)) {
                dest += 1;
                *first.add(dest) = *first.add(j);
            }
        }
        dest + 1
    }
}

/// `ValueBase::compare<TCond>(left, right, left_cmp_type, right_cmp_type)`
///
/// # Safety
///
/// `left` and `right` are constructed `ValueBase`s that nothing else accesses
/// meanwhile.
unsafe fn vb_compare<C: CmpCond>(left: *mut u8, right: *mut u8, lct: u16, rct: u16) -> usize {
    // SAFETY: the caller's contract; every index read is below the size of its side
    // (sizes above 1 only when the side is from a list).
    unsafe {
        let lfl = vb_from_list(left);
        let rfl = vb_from_list(right);
        if !lfl && !rfl {
            let min = vb_size(left).min(vb_size(right));
            for m in 0..min {
                if C::mixed(m_ref(left, m), m_ref(right, m)) {
                    return m;
                }
            }
            return NPOS;
        }
        let l_engaged = (lct >> 8) != 0;
        let r_engaged = (rct >> 8) != 0;
        if lfl && rfl && !l_engaged && !r_engaged {
            if vb_size(left) != vb_size(right) {
                return if C::NOT_EQUAL { 0 } else { NPOS };
            }
            for i in 0..vb_size(left) {
                if !C::mixed(m_ref(left, i), m_ref(right, i)) {
                    return NPOS;
                }
            }
            return 0;
        }
        let compare_left = if l_engaged { lct as u8 } else { CMP_ANY };
        let compare_right = if r_engaged { rct as u8 } else { CMP_ANY };
        let mut left_size = if lfl { vb_size(left) } else { 1 };
        let mut right_size = if rfl { vb_size(right) } else { 1 };

        if left_size > 2 && right_size > 2 {
            vb_sort(left);
            vb_sort(right);
            if C::EQUAL {
                if compare_left != CMP_NONE && compare_right == CMP_ANY {
                    let any = compare_left == CMP_ANY;
                    let mut li = 0usize;
                    let mut ri = 0usize;
                    while ri < right_size {
                        if C::mixed(m_ref(left, li), m_ref(right, ri)) {
                            li += 1;
                            ri += 1;
                            if any || li == left_size {
                                return 0;
                            }
                        } else if mixed_less(m_ref(left, li), m_ref(right, ri)) {
                            if any && li < left_size - 1 {
                                li += 1;
                            } else {
                                return NPOS;
                            }
                        } else {
                            ri += 1;
                        }
                    }
                    return NPOS;
                }
            } else if C::ORDER {
                *m_ptr(left, 1) = *m_ptr(left, left_size - 1);
                left_size = 2;
                *m_ptr(right, 1) = *m_ptr(right, right_size - 1);
                right_size = 2;
            } else {
                left_size = vb_unique(left);
                right_size = vb_unique(right);
            }
        }

        if C::STRING {
            let left_matches = |rv: &Mixed| -> bool {
                for i in 0..left_size {
                    if C::mixed(m_ref(left, i), rv) {
                        if compare_left == CMP_ANY {
                            return true;
                        }
                        if compare_left == CMP_NONE {
                            return false;
                        }
                    } else if compare_left == CMP_ALL {
                        return false;
                    }
                }
                compare_left == CMP_NONE || compare_left == CMP_ALL
            };
            for i in 0..right_size {
                if left_matches(m_ref(right, i)) {
                    if compare_right == CMP_ANY {
                        return 0;
                    }
                    if compare_right == CMP_NONE {
                        return NPOS;
                    }
                } else if compare_right == CMP_ALL {
                    return NPOS;
                }
            }
            if compare_right == CMP_NONE || compare_right == CMP_ALL {
                return 0;
            }
        } else {
            let right_matches = |lv: &Mixed| -> bool {
                for i in 0..right_size {
                    if C::mixed(lv, m_ref(right, i)) {
                        if compare_right == CMP_ANY {
                            return true;
                        }
                        if compare_right == CMP_NONE {
                            return false;
                        }
                    } else if compare_right == CMP_ALL {
                        return false;
                    }
                }
                compare_right == CMP_NONE || compare_right == CMP_ALL
            };
            for i in 0..left_size {
                if right_matches(m_ref(left, i)) {
                    if compare_left == CMP_ANY {
                        return 0;
                    }
                    if compare_left == CMP_NONE {
                        return NPOS;
                    }
                } else if compare_left == CMP_ALL {
                    return NPOS;
                }
            }
            if compare_left == CMP_NONE || compare_left == CMP_ALL {
                return 0;
            }
        }
        NPOS
    }
}

/// `size_t find_first(size_t start, size_t end) const`
///
/// # Safety
///
/// `this` is a live `Compare<TCond>` with its cluster set.
pub(crate) unsafe fn find_first<C: CmpCond>(this: *mut u8, mut start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract; both local values are initialized before use and
    // the index arrays are `Subexpr::Index`-sized (24 bytes).
    unsafe {
        if cb_ref(this).has_matches {
            return compare_base_find_first_with_matches(this, start, end);
        }
        let mut left_buf = LocalVb::new();
        let lb = left_buf.init();
        let mut right_buf = LocalVb::new();
        let rb = right_buf.init();
        let c = cb_ref(this);
        let lct = s_get_comparison_type(c.left);
        let rct = s_get_comparison_type(c.right);
        let lconst = c.left_const;
        let rconst = c.right_const;
        let left = if lconst.is_null() { lb } else { lconst };
        let right = if rconst.is_null() { rb } else { rconst };
        while start < end {
            let mut right_index = [start, 0usize, 0usize];
            loop {
                let mut left_index = [start, 0usize, 0usize];
                if rconst.is_null() {
                    s_evaluate(c.right, right_index.as_mut_ptr().cast(), rb);
                }
                loop {
                    if lconst.is_null() {
                        s_evaluate(c.left, left_index.as_mut_ptr().cast(), lb);
                    }
                    let m = vb_compare::<C>(left, right, lct, rct);
                    if m != NPOS && m.wrapping_add(start) < end {
                        return start + m;
                    }
                    if left_index[IDX_SUB / 8] >= left_index[IDX_SUB_SIZE / 8] {
                        break;
                    }
                }
                if right_index[IDX_SUB / 8] >= right_index[IDX_SUB_SIZE / 8] {
                    break;
                }
            }
            let rows = if vb_from_list(left) || vb_from_list(right) {
                1
            } else {
                vb_size(right).min(vb_size(left))
            };
            start += rows;
        }
        NPOS
    }
}

/// `double init()`
///
/// # Safety
///
/// `this` is a live `Compare<TCond>` with its base table set.
pub(crate) unsafe fn init<C: CmpCond>(this: *mut u8) -> f64 {
    // SAFETY: the caller's contract; `find_all` fills `found` as a `vector<ObjKey>`,
    // whose buffer the object then owns, and the old buffer is freed.
    unsafe {
        let mut dt = 50.0;
        let l: *mut u8 = rd(this, C_LEFT);
        let r: *mut u8 = rd(this, C_RIGHT);
        if s_has_single_value(l) || s_has_single_value(r) {
            dt = 10.0;
            if C::EQUAL {
                let const_value;
                let const_cmp;
                let column: *mut u8;
                if s_has_single_value(rd(this, C_LEFT)) {
                    const_value = s_get_mixed(rd(this, C_LEFT));
                    const_cmp = s_get_comparison_type(rd(this, C_LEFT));
                    column = rd(this, C_RIGHT);
                } else {
                    const_value = s_get_mixed(rd(this, C_RIGHT));
                    const_cmp = s_get_comparison_type(rd(this, C_RIGHT));
                    column = rd(this, C_LEFT);
                }
                if !s_has_search_index(column) || s_has_indexes_in_link_map(column) {
                    return dt;
                }
                let ct = s_get_comparison_type(column);
                if (ct >> 8) != 0 && (ct as u8) != CMP_ANY {
                    return dt;
                }
                if (const_cmp >> 8) != 0 && (const_cmp as u8) == CMP_NONE {
                    return dt;
                }
                let mut found = StdVec::<i64>::EMPTY;
                if const_value.m_type == 0 {
                    let right: *mut u8 = rd(this, C_RIGHT);
                    if right.is_null() {
                        return dt;
                    }
                    let prop = dynamic_cast(right, &raw const TI_SUBEXPR, &raw const TI_OBJ_PROPERTY_BASE, -2);
                    // `prop->links_exist()`: the link map's column keys are not empty.
                    if prop.is_null() || rd::<usize>(prop, 8) != rd::<usize>(prop, 16) {
                        return dt;
                    }
                    let null = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
                    s_find_all((&raw mut found).cast(), column, null);
                } else {
                    if s_get_type(column) != const_value.m_type as i32 - 1 {
                        return dt;
                    }
                    s_find_all((&raw mut found).cast(), column, const_value);
                }
                // m_matches = std::move(found); the former storage is freed.
                let c = cb(this);
                let old = core::mem::replace(&mut c.matches, found);
                if !old.begin().is_null() {
                    operator_delete(old.begin().cast(), old.capacity_bytes());
                }
                let s = c.matches.as_mut_slice();
                s.sort_unstable();
                // std::unique + erase
                let mut kept = s.len();
                if kept > 1 {
                    let mut d = 0;
                    for j in 1..s.len() {
                        if s[j] != s[d] {
                            d += 1;
                            s[d] = s[j];
                        }
                    }
                    kept = d + 1;
                }
                let (b, cap) = (c.matches.begin(), c.matches.capacity_bytes());
                // `erase(unique, end)`: the elements are trivial, so only `end`
                // moves; the buffer stays the vector's.
                c.matches = StdVec::from_raw_parts(b, b.wrapping_add(kept), b.wrapping_byte_add(cap));
                c.has_matches = true;
                c.index_get = 0;
                c.index_end = kept;
                dt = 0.0;
            }
        }
        dt
    }
}

/// `std::string description(SerialisationState&) const`
///
/// # Safety
///
/// `ret` is writable string storage, `this` a live `Compare<TCond>` and
/// `state` a live `SerialisationState`.
pub(crate) unsafe fn description<C: CmpCond>(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract; each local string is guarded until it is used,
    // in C++ temporary order, and `ret` is guarded once it is live.
    unsafe {
        use crate::abi::layout as L;
        if C::STRING {
            // print_value(util::format("%1 %2 %3", right, cond, left)); the
            // operands are evaluated left description first.
            let mut l = LocalString::new();
            s_description(l.ptr(), rd(this, C_LEFT), state);
            let lg = StringGuard(l.ptr());
            let mut c = LocalString::new();
            std_string_from_bytes(c.ptr(), C::DESC);
            let cg = StringGuard(c.ptr());
            let mut r = LocalString::new();
            s_description(r.ptr(), rd(this, C_RIGHT), state);
            let rg = StringGuard(r.ptr());
            let mut f = LocalString::new();
            format_into(f.ptr(), c"%1 %2 %3", &[p_string(r.ptr()), p_string(c.ptr()), p_string(l.ptr())]);
            let fg = StringGuard(f.ptr());
            print_value_string_by_value(ret, f.ptr());
            drop(fg);
            drop(rg);
            drop(cg);
            drop(lg);
        } else {
            let tt = state.add(L::SerialisationState_target_table) as *mut TableRef;
            *tt = s_get_target_table(rd(this, C_RIGHT));
            let mut c = LocalString::new();
            std_string_from_bytes(c.ptr(), C::DESC);
            let cg = StringGuard(c.ptr());
            let mut l = LocalString::new();
            s_description(l.ptr(), rd(this, C_LEFT), state);
            let lg = StringGuard(l.ptr());
            s_append(l.ptr(), b" ");
            let mut t1 = LocalString::new();
            s_move_construct(t1.ptr(), l.ptr());
            let t1g = StringGuard(t1.ptr());
            let mut t2 = LocalString::new();
            s_plus_rr(t2.ptr(), t1.ptr(), c.ptr());
            let t2g = StringGuard(t2.ptr());
            s_append(t2.ptr(), b" ");
            s_move_construct(ret, t2.ptr());
            drop(t2g);
            drop(t1g);
            drop(lg);
            drop(cg);
            // From here `ret` is live: a throw must destroy it.
            let retg = StringGuard(ret);
            *tt = s_get_target_table(rd(this, C_LEFT));
            let mut r = LocalString::new();
            s_description(r.ptr(), rd(this, C_RIGHT), state);
            let rg = StringGuard(r.ptr());
            s_append(ret, s_bytes(r.ptr()));
            drop(rg);
            core::mem::forget(retg);
        }
        ret
    }
}

/// `util::serializer::print_value<std::string>(std::string value)` with the
/// argument object at `arg` (owned by the caller): `std::stringstream ss;
/// ss << value; return ss.str();`. The oracle's out-of-line instantiation
/// calls the library `~basic_stringstream` (unsized free of the buffer), so
/// the guard destroys it that way rather than via release_stringstream_buf.
///
/// # Safety
///
/// `ret` is writable string storage and `arg` a constructed `std::string`.
pub(crate) unsafe fn print_value_string_by_value(ret: *mut u8, arg: *mut u8) {
    // SAFETY: the stringstream is local, constructed before its guard, and the string is
    // read out before the guard destroys it.
    unsafe {
        use crate::cxx::CxxObj;
        use crate::to_string::{
            destroy_stringstream, ostream_insert, stringstream_ctor, stringstream_str,
            STRINGSTREAM_WORDS,
        };
        let mut guard = CxxObj::<STRINGSTREAM_WORDS>::new();
        let ss = guard.ptr();
        stringstream_ctor(ss);
        guard.constructed(destroy_stringstream);
        ostream_insert(
            ss.add(crate::abi::layout::StdStringstream_ostream).cast(),
            crate::serializer::s_ptr(arg),
            crate::serializer::s_len(arg) as isize,
        );
        stringstream_str(ret, ss);
    }
}

/// # Safety
///
/// As [`print_value_string_by_value`].
#[export_name = "_ZN5realm4util10serializer11print_valueINSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEEES8_T_"]
pub unsafe extern "C-unwind" fn print_value_std_string(ret: *mut u8, arg: *mut u8) -> *mut u8 {
    // SAFETY: the same contract.
    unsafe {
        print_value_string_by_value(ret, arg);
        ret
    }
}
