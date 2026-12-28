//! `MixedNode<Equal>` and `MixedNode<EqualIns>`: the out-of-line `init` and
//! `find_first_local`, and the header-inline members whose first linked
//! definer was query_engine.o (copy construction via `clone`, destructors,
//! `table_changed`, `cluster_changed`, `has_search_index`,
//! `index_based_keys`, `describe_condition`).

use crate::table::Table;
use super::strings::{equal_ins, search_index_find_all, util_format_printables};
use super::*;
use crate::cxx::operator_new_array;
use crate::unicode::StringDataV;

// MixedNodeBase
pub(crate) const MB_VALUE: usize = L::MixedNodeBase_m_value;
pub(crate) const MB_BUFFER: usize = L::MixedNodeBase_m_buffer;
pub(crate) const MB_LEAF: usize = L::MixedNodeBase_m_leaf;
pub(crate) const MB_LEAF_ENGAGED: usize = MB_LEAF + L::ArrayMixed_SIZE;
pub(crate) const MB_VALUE_IS_NULL: usize = L::MixedNodeBase_m_value_is_null;
const _: () = assert!(MB_VALUE == 112 && MB_BUFFER == 136 && MB_LEAF == 152 && MB_LEAF_ENGAGED == 0x4d0);
const _: () = assert!(MB_VALUE_IS_NULL == 0x4d8 && L::MixedNodeBase_SIZE == 1248 && L::OptArrayMixed_SIZE == 1088);

// MixedNode<Equal>
const EQ_IE: usize = L::MixedNodeEqual_m_index_evaluator;
const EQ_SIZE: usize = L::MixedNodeEqual_SIZE;
const _: () = assert!(EQ_IE == 1248 && EQ_SIZE == 0x528);

// MixedNode<EqualIns>
const EI_UCASE: usize = L::MixedNodeEqualIns_m_ucase;
const EI_LCASE: usize = L::MixedNodeEqualIns_m_lcase;
const EI_IE: usize = L::MixedNodeEqualIns_m_index_evaluator;
const EI_MATCHES: usize = L::MixedNodeEqualIns_m_index_matches;
const EI_SIZE: usize = L::MixedNodeEqualIns_SIZE;
const _: () = assert!(EI_UCASE == 1248 && EI_LCASE == 1280 && EI_IE == 1312 && EI_MATCHES == 1384 && EI_SIZE == 1408);

/// `Mixed::m_type` is `DataType + 1`, 0 for null.
pub(crate) const MT_NULL: u32 = 0;
pub(crate) const MT_STRING: u32 = 3;
pub(crate) const MT_BINARY: u32 = 5;
pub(crate) const MT_TYPED_LINK: u32 = 17;

/// `std::optional<std::string>` as `case_map` returns it.
const OPT_STRING_ENGAGED: usize = L::StdString_SIZE;
const _: () = assert!(L::StdString_SIZE == 32);
const ERROR_INVALID_QUERY: i32 = 1009;

extern "C-unwind" {
    #[link_name = "_ZN5realm10ArrayMixedD1Ev"]
    fn array_mixed_d1(this: *mut u8);
}
extern "C" {
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
}

#[inline]
pub(crate) fn value(this: *const u8) -> *mut Mixed {
    this.wrapping_add(MB_VALUE).cast_mut().cast()
}
#[inline]
fn leaf(this: *mut u8) -> *mut u8 {
    this.wrapping_add(MB_LEAF)
}

// ---------------------------------------------------------------------------
// MixedNodeBase (inline parts)
// ---------------------------------------------------------------------------

/// `MixedNodeBase(const MixedNodeBase&)` including `get_ownership()`.
///
/// # Safety
///
/// `this` is uninitialized storage for a `MixedNodeBase`; `from` points to a
/// live one.
pub(crate) unsafe fn base_copy_construct(this: *mut u8, from: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        parent_copy_construct(this, from);
        *value(this) = *value(from);
        wr::<usize>(this, MB_BUFFER, 0);
        wr::<usize>(this, MB_BUFFER + 8, 0);
        wr::<u8>(this, MB_LEAF_ENGAGED, 0);
        wr::<u8>(this, MB_VALUE_IS_NULL, rd::<u8>(from, MB_VALUE_IS_NULL));
        let g = CtorGuard { this, dtor: base_destroy };
        get_ownership(this);
        g.disarm();
    }
}

/// `MixedNodeBase::get_ownership()`: strings and binaries are copied into
/// `m_buffer` and `m_value` is pointed at the copy.
///
/// # Safety
///
/// `this` points to a live `MixedNodeBase`.
pub(crate) unsafe fn get_ownership(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t = (*value(this)).m_type;
        if t != MT_STRING && t != MT_BINARY {
            return;
        }
        let bin = crate::mixed::export_to_binary(&*value(this));
        // OwnedBinaryData(bin.data(), bin.size()), move-assigned into m_buffer.
        let mut data: *mut u8 = core::ptr::null_mut();
        if !bin.data.is_null() {
            data = operator_new_array(bin.size);
            core::ptr::copy_nonoverlapping(bin.data, data, bin.size);
        }
        let old: *mut u8 = rd(this, MB_BUFFER);
        wr(this, MB_BUFFER, data);
        if !old.is_null() {
            operator_delete_array(old);
        }
        wr::<usize>(this, MB_BUFFER + 8, bin.size);
        // Mixed(StringData) / Mixed(BinaryData): null data gives a null Mixed.
        let v = &mut *value(this);
        let new_type = if data.is_null() { MT_NULL } else { t };
        v.m_type = new_type;
        v.w = [data as u64, bin.size as u64];
    }
}

/// `~MixedNodeBase()` (members, then `~ParentNode`).
///
/// # Safety
///
/// `this` points to a live `MixedNodeBase`, which is dead afterwards.
pub(crate) unsafe fn base_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if rd::<u8>(this, MB_LEAF_ENGAGED) != 0 {
            array_mixed_d1(leaf(this));
        }
        let buf: *mut u8 = rd(this, MB_BUFFER);
        if !buf.is_null() {
            operator_delete_array(buf);
        }
        parent_destroy(this);
    }
}

/// `MixedNodeBase::cluster_changed()`: `m_leaf.emplace(alloc)` and
/// `init_leaf`.
///
/// # Safety
///
/// `this` points to a live `MixedNodeBase` whose cluster is set.
pub(crate) unsafe fn base_cluster_changed(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if rd::<u8>(this, MB_LEAF_ENGAGED) != 0 {
            wr::<u8>(this, MB_LEAF_ENGAGED, 0);
            array_mixed_d1(leaf(this));
        }
        crate::array_mixed::ctor_complete(leaf(this), table_alloc(table_ptr(this)));
        wr::<u8>(this, MB_LEAF_ENGAGED, 1);
        crate::cluster::Cluster::from_ptr(cluster_of(this)).init_leaf(cond_col(this), leaf(this));
    }
}

/// `MixedNodeBase::init(bool)`
///
/// # Safety
///
/// `this` points to a live `MixedNodeBase`.
pub(crate) unsafe fn base_init(this: *mut u8, will_query_ranges: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        parent_init(this, will_query_ranges);
        wr::<f64>(this, PN_DD, 100.0);
    }
}

/// `m_index_evaluator = has_index ? optional(IndexEvaluator{}) : nullopt`
///
/// # Safety
///
/// `this` points to a live `MixedNodeBase` whose table is set; `ie` points to its
/// `std::optional<IndexEvaluator>`.
unsafe fn table_changed_ie(this: *mut u8, ie: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if table_search_index_type(Table::from_ptr(table_ptr(this)), cond_col(this)) == INDEX_TYPE_GENERAL {
            opt_ie_assign_default(ie);
        } else {
            opt_ie_reset(ie);
        }
    }
}

/// `m_leaf->get(i)` as a `QueryValue`.
///
/// # Safety
///
/// `this` points to a live `MixedNodeBase` whose leaf is set; `i` is a row of it.
pub(crate) unsafe fn leaf_get(this: *mut u8, i: usize) -> Mixed {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut m = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
        crate::array_mixed::get(&mut m, leaf(this), i);
        m
    }
}

#[inline]
fn sd_of(m: &Mixed) -> StringData {
    StringData { data: m.w[0] as *const u8, size: m.w[1] as usize }
}

// ---------------------------------------------------------------------------
// MixedNode<Equal>
// ---------------------------------------------------------------------------

/// `void MixedNode<Equal>::init(bool)`
///
/// # Safety
///
/// `this` points to a live `MixedNode<Equal>`.
#[export_name = "_ZN5realm9MixedNodeINS_5EqualEE4initEb"]
pub unsafe extern "C-unwind" fn mixed_node_equal_init(this: *mut u8, will_query_ranges: u32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let will_query_ranges: bool = will_query_ranges as u8 != 0;
        base_init(this, will_query_ranges);
        let ie = this.add(EQ_IE);
        if opt_ie_engaged(ie) {
            let t = const_table_ref_arrow(this.add(PN_TABLE).cast());
            let index = table_get_search_index(Table::from_ptr(t), cond_col(this));
            index_evaluator_init(ie, index, *value(this));
            wr::<f64>(this, PN_DT, 0.0);
        } else {
            wr::<f64>(this, PN_DT, 10.0);
        }
    }
}

/// `size_t MixedNode<Equal>::find_first_local(size_t, size_t)`
///
/// # Safety
///
/// `this` points to a live `MixedNode<Equal>` whose cluster is set, and `start <= end`
/// lie within the cluster.
#[export_name = "_ZN5realm9MixedNodeINS_5EqualEE16find_first_localEmm"]
pub unsafe extern "C-unwind" fn mixed_node_equal_find_first_local(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let ie = this.add(EQ_IE);
        if opt_ie_engaged(ie) {
            return index_evaluator_do_search_index(ie, cluster_of(this), start, end);
        }
        crate::array_mixed::find_first(leaf(this), *value(this), start, end)
    }
}

/// # Safety
///
/// `this` points to a live `MixedNode<Equal>` whose cluster is set.
#[export_name = "_ZN5realm9MixedNodeINS_5EqualEE15cluster_changedEv"]
pub unsafe extern "C-unwind" fn mixed_node_equal_cluster_changed(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if !v_has_search_index(this) {
            base_cluster_changed(this);
        }
    }
}

/// # Safety
///
/// `this` points to a live `MixedNode<Equal>` whose table is set.
#[export_name = "_ZN5realm9MixedNodeINS_5EqualEE13table_changedEv"]
pub unsafe extern "C-unwind" fn mixed_node_equal_table_changed(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        table_changed_ie(this, this.add(EQ_IE));
    }
}

/// # Safety
///
/// `this` points to a live `MixedNode<Equal>`.
#[export_name = "_ZNK5realm9MixedNodeINS_5EqualEE16has_search_indexEv"]
pub unsafe extern "C" fn mixed_node_equal_has_search_index(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        opt_ie_engaged(this.add(EQ_IE))
    }
}

/// # Safety
///
/// `this` points to a live `MixedNode<Equal>`.
#[export_name = "_ZN5realm9MixedNodeINS_5EqualEE16index_based_keysEv"]
pub unsafe extern "C" fn mixed_node_equal_index_based_keys(this: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        opt_ie_ptr(this.add(EQ_IE))
    }
}

/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`.
#[export_name = "_ZNK5realm9MixedNodeINS_5EqualEE18describe_conditionB5cxx11Ev"]
pub unsafe extern "C-unwind" fn mixed_node_equal_describe_condition(ret: *mut u8, _this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        std_string_from_bytes(ret, b"==");
        ret
    }
}

/// # Safety
///
/// `this` points to a live `MixedNode<Equal>`, which is dead afterwards.
unsafe fn equal_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, mixed_node_equal_vptr());
        opt_ie_destroy(this.add(EQ_IE));
        base_destroy(this);
    }
}

/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<ParentNode>`; `this` points to a live `MixedNode<Equal>`.
#[export_name = "_ZNK5realm9MixedNodeINS_5EqualEE5cloneEv"]
pub unsafe extern "C-unwind" fn mixed_node_equal_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(EQ_SIZE);
        let hg = HeapGuard(p, EQ_SIZE);
        base_copy_construct(p, this);
        wr::<u8>(p, EQ_IE + IE_SIZE, 0);
        wr(p, 0, mixed_node_equal_vptr());
        opt_ie_copy_construct(p.add(EQ_IE), this.add(EQ_IE));
        core::mem::forget(hg);
        *ret = p;
        ret
    }
}

/// # Safety
///
/// `this` points to a live `MixedNode<Equal>`, which is dead afterwards.
#[export_name = "_ZN5realm9MixedNodeINS_5EqualEED2Ev"]
pub unsafe extern "C" fn mixed_node_equal_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        equal_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live `MixedNode<Equal>`, which is dead afterwards.
#[export_name = "_ZN5realm9MixedNodeINS_5EqualEED1Ev"]
pub unsafe extern "C" fn mixed_node_equal_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        equal_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a heap-allocated `MixedNode<Equal>`, which is destroyed and freed.
#[export_name = "_ZN5realm9MixedNodeINS_5EqualEED0Ev"]
pub unsafe extern "C" fn mixed_node_equal_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        equal_destroy(this);
        operator_delete(this, EQ_SIZE);
    }
}

// ---------------------------------------------------------------------------
// MixedNode<EqualIns>
// ---------------------------------------------------------------------------

#[inline]
fn matches(this: *mut u8) -> *mut CxxVec<8> {
    this.wrapping_add(EI_MATCHES).cast()
}

/// Destroys an `optional<std::string>` local.
struct OptStringGuard(*mut u8);
impl Drop for OptStringGuard {
    fn drop(&mut self) {
        // SAFETY: an `OptStringGuard` is made only over a built `std::optional<std::string>`.
        unsafe {
            if rd::<u8>(self.0, OPT_STRING_ENGAGED) != 0 {
                std_string_dispose(self.0);
            }
        }
    }
}

/// `void MixedNode<EqualIns>::init(bool)`
///
/// # Safety
///
/// `this` points to a live `MixedNode<EqualIns>`.
#[export_name = "_ZN5realm9MixedNodeINS_8EqualInsEE4initEb"]
pub unsafe extern "C-unwind" fn mixed_node_equal_ins_init(this: *mut u8, will_query_ranges: u32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let will_query_ranges: bool = will_query_ranges as u8 != 0;
        base_init(this, will_query_ranges);

        let v = *value(this);
        let mut val_as_string = StringData { data: core::ptr::null(), size: 0 };
        if v.m_type == MT_STRING || v.m_type == MT_BINARY {
            val_as_string = sd_of(&v);
        }
        let ie = this.add(EI_IE);
        if opt_ie_engaged(ie) {
            let t = const_table_ref_arrow(this.add(PN_TABLE).cast());
            let index = table_get_search_index(Table::from_ptr(t), cond_col(this));
            if !val_as_string.data.is_null() {
                let m = matches(this);
                (*m).end = (*m).begin;
                search_index_find_all(index, m, super::strings::mixed_from_string(val_as_string), true);
                // std::remove_if + erase: the predicate runs once per element, in order.
                let n = (*m).len();
                let base = (*m).begin;
                let mut out = 0usize;
                for i in 0..n {
                    let key: i64 = rd(base, i * 8);
                    let keep = types_comparable_with_value(this, key);
                    if keep {
                        if out != i {
                            wr::<i64>(base, out * 8, key);
                        }
                        out += 1;
                    }
                }
                (*m).end = base.add(out * 8);
                index_evaluator_init_storage(ie, m.cast());
            } else {
                index_evaluator_init(ie, index, v);
            }
            wr::<f64>(this, PN_DT, 0.0);
        } else {
            wr::<f64>(this, PN_DT, 10.0);
            if !val_as_string.data.is_null() {
                let sv = StringDataV { data: val_as_string.data, size: val_as_string.size };
                let mut upper = [0u64; 5];
                let up = upper.as_mut_ptr().cast::<u8>();
                crate::unicode::case_map(up, sv, 1);
                let _ug = OptStringGuard(up);
                let mut lower = [0u64; 5];
                let lp = lower.as_mut_ptr().cast::<u8>();
                crate::unicode::case_map(lp, sv, 0);
                let _lg = OptStringGuard(lp);
                if rd::<u8>(up, OPT_STRING_ENGAGED) == 0 || rd::<u8>(lp, OPT_STRING_ENGAGED) == 0 {
                    throw_malformed_utf8(val_as_string);
                }
                crate::serializer::s_move_assign(this.add(EI_UCASE), up);
                crate::serializer::s_move_assign(this.add(EI_LCASE), lp);
            }
        }
    }
}

/// The `remove_if` predicate, negated: `types_are_comparable(
/// m_table->get_object(key).get_any(col), m_value)`.
///
/// # Safety
///
/// `this` points to a live `MixedNodeBase` whose table is set; `key` is an object of it.
unsafe fn types_comparable_with_value(this: *mut u8, key: i64) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t = const_table_ref_arrow(this.add(PN_TABLE).cast());
        let mut obj = [0u64; L::Obj_SIZE / 8];
        crate::replication::table_get_object(obj.as_mut_ptr().cast(), t, key);
        let mut to_check = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
        crate::serializer::obj_get_any(&mut to_check, obj.as_ptr().cast(), cond_col(this));
        crate::mixed::types_are_comparable(&to_check, &*value(this))
    }
}

/// `throw query_parser::InvalidQueryError(util::format("Malformed UTF-8: %1", s))`
///
/// # Safety
///
/// `s` is a `StringData` whose non-null data points to `size` readable bytes.
pub(crate) unsafe fn throw_malformed_utf8(s: StringData) -> ! {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let pe = crate::cxx::PendingException::new(L::Exception_SIZE);
        let mut printable = [0u64; L::Printable_SIZE / 8];
        crate::to_string::printable_ctor_c1(printable.as_mut_ptr().cast(), s.data, s.size);
        let mut msg = LocalString::new();
        util_format_printables(msg.ptr(), c"Malformed UTF-8: %1", printable.as_ptr().cast(), 1);
        let mg = StringGuard(msg.ptr());
        crate::exceptions::invalid_argument_c1(
            pe.ptr(),
            ERROR_INVALID_QUERY,
            crate::serializer::s_len(msg.ptr()),
            crate::serializer::s_ptr(msg.ptr()),
        );
        wr(pe.ptr(), 0, crate::exceptions::InvalidQueryError::VTABLE.as_ptr().cast::<u8>().add(16));
        drop(mg);
        pe.throw(crate::exceptions::InvalidQueryError::TI.as_ptr().cast(), invalid_query_error_d1)
    }
}
/// # Safety
///
/// `p` points to a live `InvalidQueryError`, which is dead afterwards.
unsafe extern "C" fn invalid_query_error_d1(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        crate::exceptions::InvalidQueryError::d1(p)
    }
}

/// `EqualIns()(StringData v1, StringData v2)` (the slow version).
///
/// # Safety
///
/// `v1` and `v2` are each a `StringData` whose non-null data points to `size` readable bytes.
unsafe fn equal_ins_slow(v1: StringData, v2: StringData) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if v1.data.is_null() != v2.data.is_null() {
            return false;
        }
        if v1.size != v2.size {
            return false;
        }
        let sv = StringDataV { data: v1.data, size: v1.size };
        let mut upper = LocalString::new();
        crate::unicode::case_map_ignore_errors(upper.ptr(), sv, 1, 0);
        let _ug = StringGuard(upper.ptr());
        let mut lower = LocalString::new();
        crate::unicode::case_map_ignore_errors(lower.ptr(), sv, 0, 0);
        let _lg = StringGuard(lower.ptr());
        crate::unicode::equal_case_fold(
            StringDataV { data: v2.data, size: v2.size },
            crate::serializer::s_ptr(upper.ptr()),
            crate::serializer::s_ptr(lower.ptr()),
        )
    }
}

/// `EqualIns()(const QueryValue& m1, const QueryValue& m2)`
///
/// # Safety
///
/// A string or binary `m1` or `m2` points to live bytes.
unsafe fn equal_ins_mixed(m1: &Mixed, m2: &Mixed) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if m1.m_type == MT_NULL && m2.m_type == MT_NULL {
            return true;
        }
        if crate::mixed::types_are_comparable(m1, m2) {
            if m1.m_type == MT_STRING && m2.m_type == MT_STRING {
                return equal_ins_slow(sd_of(m1), sd_of(m2));
            }
            if m1.m_type == MT_BINARY && m2.m_type == MT_BINARY {
                return equal_ins_slow(sd_of(m1), sd_of(m2));
            }
            return crate::mixed::compare(m1, m2) == 0;
        }
        false
    }
}

/// `size_t MixedNode<EqualIns>::find_first_local(size_t, size_t)`
///
/// # Safety
///
/// `this` points to a live `MixedNode<EqualIns>` whose cluster is set, and `start <= end`
/// lie within the cluster.
#[export_name = "_ZN5realm9MixedNodeINS_8EqualInsEE16find_first_localEmm"]
pub unsafe extern "C-unwind" fn mixed_node_equal_ins_find_first_local(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let v = value(this);
        let t = (*v).m_type;
        if t == MT_STRING || t == MT_BINARY {
            for i in start..end {
                let val = leaf_get(this, i);
                if !crate::mixed::types_are_comparable(&*v, &val) {
                    continue;
                }
                let val_as_str = crate::mixed::export_to_string(&val);
                let mine = crate::mixed::export_to_string(&*v);
                let upper = crate::serializer::s_ptr(this.add(EI_UCASE));
                let lower = crate::serializer::s_ptr(this.add(EI_LCASE));
                if equal_ins(
                    StringData { data: mine.data, size: mine.size },
                    upper,
                    lower,
                    StringData { data: val_as_str.data, size: val_as_str.size },
                ) {
                    return i;
                }
            }
        } else {
            for i in start..end {
                let val = leaf_get(this, i);
                if equal_ins_mixed(&val, &*v) {
                    return i;
                }
            }
        }
        NPOS
    }
}

/// # Safety
///
/// `this` points to a live `MixedNode<EqualIns>` whose cluster is set.
#[export_name = "_ZN5realm9MixedNodeINS_8EqualInsEE15cluster_changedEv"]
pub unsafe extern "C-unwind" fn mixed_node_equal_ins_cluster_changed(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if !v_has_search_index(this) {
            base_cluster_changed(this);
        }
    }
}

/// # Safety
///
/// `this` points to a live `MixedNode<EqualIns>` whose table is set.
#[export_name = "_ZN5realm9MixedNodeINS_8EqualInsEE13table_changedEv"]
pub unsafe extern "C-unwind" fn mixed_node_equal_ins_table_changed(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        table_changed_ie(this, this.add(EI_IE));
    }
}

/// # Safety
///
/// `this` points to a live `MixedNode<EqualIns>`.
#[export_name = "_ZNK5realm9MixedNodeINS_8EqualInsEE16has_search_indexEv"]
pub unsafe extern "C" fn mixed_node_equal_ins_has_search_index(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        opt_ie_engaged(this.add(EI_IE))
    }
}

/// # Safety
///
/// `this` points to a live `MixedNode<EqualIns>`.
#[export_name = "_ZN5realm9MixedNodeINS_8EqualInsEE16index_based_keysEv"]
pub unsafe extern "C" fn mixed_node_equal_ins_index_based_keys(this: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        opt_ie_ptr(this.add(EI_IE))
    }
}

/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`.
#[export_name = "_ZNK5realm9MixedNodeINS_8EqualInsEE18describe_conditionB5cxx11Ev"]
pub unsafe extern "C-unwind" fn mixed_node_equal_ins_describe_condition(ret: *mut u8, _this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        std_string_from_bytes(ret, b"==[c]");
        ret
    }
}

/// # Safety
///
/// `this` points to a live `MixedNode<EqualIns>`, whose own members are dead
/// afterwards.
unsafe fn ins_members_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*matches(this)).free_storage();
        opt_ie_destroy(this.add(EI_IE));
        std_string_dispose(this.add(EI_LCASE));
        std_string_dispose(this.add(EI_UCASE));
    }
}
/// # Safety
///
/// `this` points to a live `MixedNode<EqualIns>`, which is dead afterwards.
unsafe fn ins_destroy(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, mixed_node_equal_ins_vptr());
        ins_members_destroy(this);
        base_destroy(this);
    }
}

/// `MixedNode<EqualIns>(const MixedNode&)`: the case strings and the match
/// vector are default-constructed, only the evaluator is copied.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr<ParentNode>`; `this` points to a live `MixedNode<EqualIns>`.
#[export_name = "_ZNK5realm9MixedNodeINS_8EqualInsEE5cloneEv"]
pub unsafe extern "C-unwind" fn mixed_node_equal_ins_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(EI_SIZE);
        let hg = HeapGuard(p, EI_SIZE);
        base_copy_construct(p, this);
        crate::serializer::s_init_empty(p.add(EI_UCASE));
        crate::serializer::s_init_empty(p.add(EI_LCASE));
        wr::<u8>(p, EI_IE + IE_SIZE, 0);
        wr(p, 0, mixed_node_equal_ins_vptr());
        opt_ie_copy_construct(p.add(EI_IE), this.add(EI_IE));
        *matches(p) = CxxVec::new();
        core::mem::forget(hg);
        *ret = p;
        ret
    }
}

/// # Safety
///
/// `this` points to a live `MixedNode<EqualIns>`, which is dead afterwards.
#[export_name = "_ZN5realm9MixedNodeINS_8EqualInsEED2Ev"]
pub unsafe extern "C" fn mixed_node_equal_ins_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ins_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live `MixedNode<EqualIns>`, which is dead afterwards.
#[export_name = "_ZN5realm9MixedNodeINS_8EqualInsEED1Ev"]
pub unsafe extern "C" fn mixed_node_equal_ins_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ins_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a heap-allocated `MixedNode<EqualIns>`, which is destroyed and freed.
#[export_name = "_ZN5realm9MixedNodeINS_8EqualInsEED0Ev"]
pub unsafe extern "C" fn mixed_node_equal_ins_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ins_destroy(this);
        operator_delete(this, EI_SIZE);
    }
}

/// `new MixedNode<Equal>(Mixed v, ColKey column)` (header inline).
///
/// # Safety
///
/// A string or binary `v` points to live bytes.
pub(crate) unsafe fn new_mixed_node_equal(v: Mixed, column: i64) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(EQ_SIZE);
        let hg = HeapGuard(p, EQ_SIZE);
        crate::query::mixed_node::mb_construct(p, v, column);
        wr::<u8>(p, EQ_IE + IE_SIZE, 0);
        wr(p, 0, mixed_node_equal_vptr());
        core::mem::forget(hg);
        p
    }
}

/// `new MixedNode<EqualIns>(Mixed v, ColKey column)` (header inline).
///
/// # Safety
///
/// A string or binary `v` points to live bytes.
pub(crate) unsafe fn new_mixed_node_equal_ins(v: Mixed, column: i64) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(EI_SIZE);
        let hg = HeapGuard(p, EI_SIZE);
        crate::query::mixed_node::mb_construct(p, v, column);
        crate::serializer::s_init_empty(p.add(EI_UCASE));
        crate::serializer::s_init_empty(p.add(EI_LCASE));
        wr::<u8>(p, EI_IE + IE_SIZE, 0);
        *matches(p) = CxxVec::new();
        wr(p, 0, mixed_node_equal_ins_vptr());
        core::mem::forget(hg);
        p
    }
}
