//! `OrNode` (header-inline, emitted by query.o).

use crate::abi::layout as L;
use crate::cxx::operator_delete;
use crate::libstdcxx::{BitVec, StdVec};
use crate::query_engine::*;
use crate::serializer::{s_append, s_bytes, s_init_empty, s_len, s_move_assign, s_move_construct};
use crate::unicode::std_string_from_bytes;

/// `col_type_String`
const COL_TYPE_STRING: i64 = 2;
/// `realm::OrNode`
#[repr(C)]
pub(crate) struct OrNode {
    pub(crate) base: ParentNode,
    /// `std::vector<std::unique_ptr<ParentNode>> m_conditions`
    pub(crate) conditions: CxxVec<8>,
    /// `std::vector<size_t> m_start`
    start: StdVec<usize>,
    /// `std::vector<size_t> m_last`
    last: StdVec<usize>,
    /// `std::vector<bool> m_was_match`
    was_match: BitVec,
}
pub(crate) const OR_SIZE: usize = core::mem::size_of::<OrNode>();
const _: () = {
    use core::mem::offset_of;
    assert!(offset_of!(OrNode, conditions) == L::OrNode_m_conditions);
    assert!(offset_of!(OrNode, start) == L::OrNode_m_start);
    assert!(offset_of!(OrNode, last) == L::OrNode_m_last);
    assert!(offset_of!(OrNode, was_match) == L::OrNode_m_was_match);
    assert!(OR_SIZE == L::OrNode_SIZE);
};
/// An `OrNode*` as a pointer to its typed fields.
#[inline]
pub(crate) fn orn(p: *const u8) -> *mut OrNode {
    p.cast_mut().cast()
}
/// The bytes after the `ParentNode` base.
const OR_MEMBERS: usize = core::mem::offset_of!(OrNode, conditions);

extern "C" {
    #[link_name = "_ZTVN5realm6OrNodeE"]
    static OR_NODE_VTABLE: [usize; 0];
    #[link_name = "strcmp"]
    fn strcmp(a: *const core::ffi::c_char, b: *const core::ffi::c_char) -> i32;
}
#[inline]
pub(crate) fn or_vt() -> *const u8 {
    (&raw const OR_NODE_VTABLE).cast::<u8>().wrapping_add(16)
}

/// # Safety
///
/// `this` points to a live `OrNode`, its conditions not otherwise borrowed for `'a`.
#[inline]
unsafe fn conditions<'a>(this: *mut u8) -> &'a mut CxxVec<8> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        &mut (*orn(this)).conditions
    }
}
/// # Safety
///
/// `this` points to a live `OrNode`; `i` is less than its condition count.
#[inline]
unsafe fn cond_at(this: *mut u8, i: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *(conditions(this).begin as *mut *mut u8).add(i)
    }
}
/// # Safety
///
/// `this` points to a live `OrNode`, whose `m_start` and `m_last` are not otherwise borrowed for `'a`.
#[inline]
unsafe fn starts_and_lasts<'a>(this: *mut u8) -> (&'a mut [usize], &'a mut [usize]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`); the two vectors are distinct fields.
    unsafe {
        let n = &mut *orn(this);
        (n.start.as_mut_slice(), n.last.as_mut_slice())
    }
}
/// # Safety
///
/// `this` points to a live `OrNode`, its `m_was_match` not otherwise borrowed for `'a`.
#[inline]
unsafe fn was_match<'a>(this: *mut u8) -> &'a mut BitVec {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        &mut (*orn(this)).was_match
    }
}

/// `OrNode(std::unique_ptr<ParentNode> condition)` (the argument stays the
/// caller's; it is moved from).
///
/// # Safety
///
/// `this` is storage for an `OrNode`; `condition` points to a live `std::unique_ptr<ParentNode>`.
pub(crate) unsafe fn or_construct(this: *mut u8, condition: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_default_construct(this);
        core::ptr::write_bytes(this.add(OR_MEMBERS), 0, OR_SIZE - OR_MEMBERS);
        wr(this, 0, or_vt());
        (*pn(this)).dt = 50.0f64;
        if !(*condition).is_null() {
            let g = CtorGuard { this, dtor: |p| or_members_destroy(p) };
            conditions(this).push(&(*condition as usize).to_ne_bytes());
            *condition = core::ptr::null_mut();
            g.disarm();
        }
    }
}

/// Members in reverse order, then `~ParentNode`.
///
/// # Safety
///
/// `this` points to a live `OrNode`, not used again.
unsafe fn or_members_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        was_match(this).free();
        (*orn(this)).last.free();
        (*orn(this)).start.free();
        let c = conditions(this);
        let n = c.len();
        for i in 0..n {
            let p = cond_at(this, i);
            if !p.is_null() {
                v_delete(p);
            }
        }
        c.free_storage();
        parent_destroy(this);
    }
}
/// # Safety
///
/// `this` points to a live `OrNode`, not used again.
#[export_name = "_ZN5realm6OrNodeD2Ev"]
pub unsafe extern "C-unwind" fn or_node_d2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, or_vt());
        or_members_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live `OrNode`, not used again.
#[export_name = "_ZN5realm6OrNodeD1Ev"]
pub unsafe extern "C-unwind" fn or_node_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, or_vt());
        or_members_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live, `operator new`-allocated `OrNode`, not used again.
#[export_name = "_ZN5realm6OrNodeD0Ev"]
pub unsafe extern "C-unwind" fn or_node_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        or_node_d1(this);
        operator_delete(this, OR_SIZE);
    }
}

/// `std::unique_ptr<ParentNode>(new OrNode(*this))`: each condition cloned
/// and appended in turn.
///
/// # Safety
///
/// `ret` is storage for a `std::unique_ptr<ParentNode>`. `this` points to a live `OrNode`.
#[export_name = "_ZNK5realm6OrNode5cloneEv"]
pub unsafe extern "C-unwind" fn or_node_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = crate::cxx::operator_new(OR_SIZE);
        let hg = HeapGuard(p, OR_SIZE);
        parent_node_c1(p, this);
        core::ptr::write_bytes(p.add(OR_MEMBERS), 0, OR_SIZE - OR_MEMBERS);
        wr(p, 0, or_vt());
        let g = CtorGuard { this: p, dtor: |p| or_members_destroy(p) };
        let src = this.cast_mut();
        for i in 0..conditions(src).len() {
            let c = v_clone(cond_at(src, i));
            // The clone is a temporary unique_ptr until it is in the vector.
            struct Tmp(*mut u8);
            impl Drop for Tmp {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        // SAFETY: the guard is armed only while it owns what it releases.
                        unsafe { v_delete(self.0) }
                    }
                }
            }
            let mut t = Tmp(c);
            conditions(p).push(&(c as usize).to_ne_bytes());
            t.0 = core::ptr::null_mut();
        }
        g.disarm();
        core::mem::forget(hg);
        *ret = p;
        ret
    }
}

/// # Safety
///
/// `this` points to a live `OrNode` with a table set.
#[export_name = "_ZN5realm6OrNode13table_changedEv"]
pub unsafe extern "C-unwind" fn or_node_table_changed(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        for i in 0..conditions(this).len() {
            set_table(cond_at(this, i), table_ref(this));
        }
    }
}

/// `m_x.clear(); m_x.resize(m_conditions.size(), 0)` for the three caches.
///
/// # Safety
///
/// `this` points to a live `OrNode`.
unsafe fn reset_caches(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = conditions(this).len();
        for cache in [&raw mut (*orn(this)).start, &raw mut (*orn(this)).last] {
            let cache = &mut *cache;
            cache.clear();
            cache.resize(n, 0); // Throws
        }
        was_match(this).clear();
        was_match(this).resize(n); // Throws
    }
}

/// # Safety
///
/// `this` points to a live `OrNode` with a cluster set.
#[export_name = "_ZN5realm6OrNode15cluster_changedEv"]
pub unsafe extern "C-unwind" fn or_node_cluster_changed(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let cluster: *const u8 = (*pn(this)).cluster;
        for i in 0..conditions(this).len() {
            set_cluster(cond_at(this, i), cluster);
        }
        reset_caches(this);
    }
}

/// ```text
/// std::string s;
/// for each condition: s += c->describe_expression(state); if (not last) s += " or ";
/// if (size > 1) s = "(" + s + ")";
/// ```
///
/// # Safety
///
/// `ret` is storage for a `std::string`. `this` points to a live `OrNode`; `state` to a live `util::serializer::SerialisationState`.
#[export_name = "_ZNK5realm6OrNode8describeB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn or_node_describe(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let this = this.cast_mut();
        s_init_empty(ret);
        let gret = StringGuard(ret);
        let n = conditions(this).len();
        for i in 0..n {
            let c = cond_at(this, i);
            if !c.is_null() {
                let mut t = LocalString::new();
                v_describe_expression(t.ptr(), c, state);
                let gt = StringGuard(t.ptr());
                s_append(ret, s_bytes(t.ptr()));
                drop(gt);
                if i != n - 1 {
                    s_append(ret, b" or ");
                }
            }
        }
        if n > 1 {
            // "(" + s: __str_concat (reserve, append both), then + ")".
            let mut t = LocalString::new();
            crate::db::s_concat(t.ptr(), b"(", s_bytes(ret));
            let gt = StringGuard(t.ptr());
            s_append(t.ptr(), b")");
            let mut t2 = LocalString::new();
            s_move_construct(t2.ptr(), t.ptr());
            let g2 = StringGuard(t2.ptr());
            s_move_assign(ret, t2.ptr());
            drop(g2);
            drop(gt);
        }
        core::mem::forget(gret);
        ret
    }
}

/// # Safety
///
/// `this` points to a live `OrNode`; `versions` to a valid `std::vector<TableKey>`.
#[export_name = "_ZNK5realm6OrNode20collect_dependenciesERSt6vectorINS_8TableKeyESaIS2_EE"]
pub unsafe extern "C-unwind" fn or_node_collect_dependencies(this: *const u8, versions: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let this = this.cast_mut();
        for i in 0..conditions(this).len() {
            v_collect_dependencies(cond_at(this, i), versions);
        }
    }
}

/// # Safety
///
/// `this` points to a live `OrNode`.
#[export_name = "_ZN5realm6OrNode4initEb"]
pub unsafe extern "C-unwind" fn or_node_init(this: *mut u8, will_query_ranges: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let will_query_ranges: bool = will_query_ranges as u8 != 0;
        parent_init(this, will_query_ranges);
        or_node_combine_conditions(this, (!will_query_ranges) as u32);
        reset_caches(this);
        let mut v = LocalVec(CxxVec::new());
        for i in 0..conditions(this).len() {
            let c = cond_at(this, i);
            v_init(c, will_query_ranges);
            v.0.end = v.0.begin;
            gather_children(c, &mut v.0);
        }
    }
}

/// # Safety
///
/// `this` points to a live `OrNode`, initialized, with its cluster set; `start..end` is within the cluster.
#[export_name = "_ZN5realm6OrNode16find_first_localEmm"]
pub unsafe extern "C-unwind" fn or_node_find_first_local(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if start >= end {
            return NPOS;
        }
        let mut index = NPOS;
        for c in 0..conditions(this).len() {
            let (m_start, m_last) = starts_and_lasts(this);
            if start < m_start[c] {
                m_last[c] = 0;
                was_match(this).set(c, false);
            } else if m_last[c] >= end {
                continue;
            } else if was_match(this).get(c) && m_last[c] >= start {
                if index > m_last[c] {
                    index = m_last[c];
                }
                continue;
            }
            m_start[c] = start;
            let fmax = m_last[c].max(start);
            let f = parent_node_find_first(cond_at(this, c), fmax, end);
            // Re-borrow: find_first may not touch these vectors, but keep the
            // accesses fresh.
            let (_, m_last) = starts_and_lasts(this);
            was_match(this).set(c, f != NPOS);
            m_last[c] = if f == NPOS { end } else { f };
            if f != NPOS && index > m_last[c] {
                index = m_last[c];
            }
        }
        index
    }
}

/// `std::string OrNode::validate()`
///
/// # Safety
///
/// `ret` is storage for a `std::string`. `this` points to a live `OrNode`.
#[export_name = "_ZN5realm6OrNode8validateB5cxx11Ev"]
pub unsafe extern "C-unwind" fn or_node_validate(ret: *mut u8, this: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = conditions(this).len();
        if n == 0 {
            std_string_from_bytes(ret, b"Missing both arguments of OR");
            return ret;
        }
        if n == 1 {
            std_string_from_bytes(ret, b"Missing argument of OR");
            return ret;
        }
        let mut s = LocalString::new();
        s_init_empty(s.ptr());
        let gs = StringGuard(s.ptr());
        let child: *mut u8 = (*pn(this)).child;
        if !child.is_null() {
            let mut t = LocalString::new();
            crate::query::node::v_validate(t.ptr(), child);
            let gt = StringGuard(t.ptr());
            s_move_assign(s.ptr(), t.ptr());
            drop(gt);
        }
        if s_len(s.ptr()) != 0 {
            s_move_construct(ret, s.ptr());
            drop(gs);
            return ret;
        }
        for i in 0..n {
            let mut t = LocalString::new();
            crate::query::node::v_validate(t.ptr(), cond_at(this, i));
            let gt = StringGuard(t.ptr());
            s_move_assign(s.ptr(), t.ptr());
            drop(gt);
            if s_len(s.ptr()) != 0 {
                s_move_construct(ret, s.ptr());
                drop(gs);
                return ret;
            }
        }
        std_string_from_bytes(ret, b"");
        drop(gs);
        ret
    }
}

// ---------------------------------------------------------------------------
// combine_conditions
// ---------------------------------------------------------------------------

/// `ConditionType(node)`: the column key and `typeid(node)`'s name.
#[derive(Clone, Copy)]
struct ConditionType {
    col: i64,
    name: *const core::ffi::c_char,
}
/// # Safety
///
/// `node` points to a live `ParentNode`.
unsafe fn condition_type(node: *const u8) -> ConditionType {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // typeid(*node): the type_info pointer just before the address point.
        let vptr: *const *const u8 = rd(node, 0);
        let ti = *vptr.sub(1);
        ConditionType { col: cond_col(node), name: rd(ti, 8) }
    }
}
/// `std::type_info::before`: pointer order for two `*`-prefixed (local)
/// names, `strcmp` otherwise.
///
/// # Safety
///
/// `a` and `b` are NUL-terminated `type_info` names.
unsafe fn ti_before(a: *const core::ffi::c_char, b: *const core::ffi::c_char) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if *a == b'*' as core::ffi::c_char && *b == b'*' as core::ffi::c_char {
            a < b
        } else {
            strcmp(a, b) < 0
        }
    }
}
/// `std::type_info::operator==`
///
/// # Safety
///
/// `a` and `b` are NUL-terminated `type_info` names.
unsafe fn ti_eq(a: *const core::ffi::c_char, b: *const core::ffi::c_char) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        a == b || (*a != b'*' as core::ffi::c_char && strcmp(a, b) == 0)
    }
}
/// # Safety
///
/// Both names are NUL-terminated `type_info` names.
unsafe fn ct_less(a: &ConditionType, b: &ConditionType) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if a.col == b.col {
            ti_before(a.name, b.name)
        } else {
            a.col < b.col
        }
    }
}

/// `util::FlatMap<ConditionType, size_t>`: a sorted `std::vector<pair>`.
/// Element: `{int64_t col; const type_info* ti; size_t count}` (24 bytes).
struct FlatMap(CxxVec<24>);
impl FlatMap {
    /// # Safety
    ///
    /// `i` is less than the length; every entry's `type_info` is live.
    unsafe fn key(&self, i: usize) -> ConditionType {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let p = self.0.at(i);
            let ti: *const u8 = rd(p, 8);
            ConditionType { col: rd(p, 0), name: rd(ti, 8) }
        }
    }
    /// `at(key)`: `lower_bound`, then `emplace(it, key, 0)` when missing.
    ///
    /// # Safety
    ///
    /// `ti` and every entry's `type_info` are live, and `key.name` is `ti`'s name.
    unsafe fn at(&mut self, key: ConditionType, ti: *const u8) -> *mut usize {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let n = self.0.len();
            // std::lower_bound with `a.first < key`.
            let mut first = 0usize;
            let mut len = n;
            while len > 0 {
                let half = len >> 1;
                let mid = first + half;
                if ct_less(&self.key(mid), &key) {
                    first = mid + 1;
                    len = len - half - 1;
                } else {
                    len = half;
                }
            }
            // keys_equal: !(a < b) && !(b < a)
            let found = first != n && {
                let k = self.key(first);
                !ct_less(&k, &key) && !ct_less(&key, &k)
            };
            if !found {
                let mut e = [0u8; 24];
                e[0..8].copy_from_slice(&key.col.to_ne_bytes());
                e[8..16].copy_from_slice(&(ti as usize).to_ne_bytes());
                self.0.insert_at(first, &e);
            }
            self.0.at(first).add(16).cast()
        }
    }
}
impl Drop for FlatMap {
    fn drop(&mut self) {
        // SAFETY: the map always holds a valid (maybe empty) vector it owns.
        unsafe { self.0.free_storage() }
    }
}
/// # Safety
///
/// `node` points to a live polymorphic object.
unsafe fn type_info_of(node: *const u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let vptr: *const *const u8 = rd(node, 0);
        *vptr.sub(1)
    }
}

/// `bool ParentNode::consume_condition(ParentNode& other, bool ignore_indexes,
/// std::optional<size_t> num_identical_conditions)` (inline)
///
/// # Safety
///
/// `this` and `other` point to live `ParentNode`s.
unsafe fn consume_condition(this: *mut u8, other: *mut u8, ignore_indexes: bool, num: Option<usize>) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if cond_col(this) != cond_col(other) {
            return false;
        }
        if !(*pn(this)).child.is_null() || !(*pn(other)).child.is_null() {
            return false;
        }
        let (a, b) = (condition_type(this).name, condition_type(other).name);
        if !ti_eq(a, b) {
            return false;
        }
        if v_has_search_index(this)
            && !ignore_indexes
            && (col_type(cond_col(this)) == COL_TYPE_STRING || num.is_none() || num.unwrap() < 100)
        {
            return false;
        }
        let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8) -> bool =
            core::mem::transmute(vfn(this, L::ParentNode_do_consume_condition_VSLOT));
        f(this, other)
    }
}

/// # Safety
///
/// `this` points to a live `OrNode`.
#[export_name = "_ZN5realm6OrNode18combine_conditionsEb"]
pub unsafe extern "C-unwind" fn or_node_combine_conditions(this: *mut u8, ignore_indexes: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let ignore_indexes: bool = ignore_indexes as u8 != 0;
        let c = conditions(this);
        let first = c.begin as *mut *mut u8;
        let last = c.end as *mut *mut u8;
        crate::set::cxx_sort(first, last, &mut |a: &*mut u8, b: &*mut u8| {
            ct_less(&condition_type(*a), &condition_type(*b))
        });
        let n = c.len();
        let compute = n >= 100;
        let mut counts = FlatMap(CxxVec::new());
        if compute {
            let mut it = 0usize;
            while it < n {
                let node = *first.add(it);
                if cond_col(node) == 0 {
                    it += 1;
                    continue;
                }
                let cur = condition_type(node);
                // std::upper_bound(it, end, cur, cur < ConditionType(*b))
                let mut f = it;
                let mut len = n - it;
                while len > 0 {
                    let half = len >> 1;
                    let mid = f + half;
                    if ct_less(&cur, &condition_type(*first.add(mid))) {
                        len = half;
                    } else {
                        f = mid + 1;
                        len = len - half - 1;
                    }
                }
                *counts.at(cur, type_info_of(node)) = f - it;
                it = f;
            }
        }
        let mut prev = *first;
        let mut cur_type_count: Option<usize> = None;
        if compute {
            cur_type_count = Some(*counts.at(condition_type(prev), type_info_of(prev)));
        }
        let mut pred = |node: *mut u8| -> bool {
            if consume_condition(prev, node, ignore_indexes, cur_type_count) {
                return true;
            }
            prev = node;
            if compute {
                cur_type_count = Some(*counts.at(condition_type(prev), type_info_of(prev)));
            }
            false
        };
        // std::remove_if(begin() + 1, end(), pred): find_if, then move the kept
        // elements down (a move-assign deletes the overwritten node).
        let mut i = 1usize;
        while i < n && !pred(*first.add(i)) {
            i += 1;
        }
        let mut result = i;
        if i < n {
            i += 1;
            while i < n {
                let node = *first.add(i);
                if !pred(node) {
                    // *result = std::move(*i): reset(i.release())
                    *first.add(i) = core::ptr::null_mut();
                    let old = *first.add(result);
                    *first.add(result) = node;
                    if !old.is_null() {
                        v_delete(old);
                    }
                    result += 1;
                }
                i += 1;
            }
        }
        // erase(result, end()): destroy the tail in order.
        for k in result..n {
            let p = *first.add(k);
            if !p.is_null() {
                v_delete(p);
            }
        }
        c.end = first.add(result).cast();
    }
}
