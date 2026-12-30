//! `MixedNodeBase`'s out-of-line members and the generic `MixedNode<C>`
//! instantiations of query.o (`Equal` / `EqualIns` are query_engine.o's).

use super::cond::*;
use super::node::{clone_with, desc, describe_col, print_value_mixed, v_describe_condition, Str, Vt};
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::cxx::operator_delete;
use crate::query_engine::mixed::*;
use crate::query_engine::*;
use crate::serializer::{s_append, s_bytes, s_init_empty, s_move_assign, s_move_construct};

extern "C" {
    #[link_name = "_ZTVN5realm13MixedNodeBaseE"]
    static MIXED_NODE_BASE_VTABLE: [usize; 0];
}
#[inline]
fn base_vt() -> *const u8 {
    (&raw const MIXED_NODE_BASE_VTABLE).cast::<u8>().wrapping_add(16)
}
pub(crate) const MN_SIZE: usize = L::MixedNodeGreater_SIZE;
const _: () = assert!(MN_SIZE == L::MixedNodeBase_SIZE);
const MB_LEAF_ENGAGED: usize = MB_LEAF + L::ArrayMixed_SIZE;

/// `MixedNodeBase(Mixed v, ColKey column)`: leaves the base vptr.
///
/// # Safety
///
/// `this` is storage for a `MixedNodeBase`; `v`'s string or binary payload, if any, is readable.
pub(crate) unsafe fn mb_construct(this: *mut u8, v: Mixed, column: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_default_construct(this);
        *value(this) = v;
        wr::<usize>(this, MB_BUFFER, 0);
        wr::<usize>(this, MB_BUFFER + 8, 0);
        wr::<u8>(this, MB_LEAF_ENGAGED, 0);
        wr::<u8>(this, MB_VALUE_IS_NULL, (v.m_type == MT_NULL) as u8);
        wr(this, 0, base_vt());
        let g = CtorGuard { this, dtor: base_destroy };
        get_ownership(this);
        g.disarm();
        (*pn(this)).condition_column_key = column;
    }
}
/// # Safety
///
/// `this` is storage for a `MixedNodeBase`; `v`'s string or binary payload, if any, is readable.
#[export_name = "_ZN5realm13MixedNodeBaseC2ENS_5MixedENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn mixed_node_base_c2(this: *mut u8, v: Mixed, column: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        mb_construct(this, v, column)
    }
}
/// `MixedNodeBase(const MixedNodeBase&)`
///
/// # Safety
///
/// `this` is storage for a `MixedNodeBase`; `from` points to a live one.
#[export_name = "_ZN5realm13MixedNodeBaseC2ERKS0_"]
pub unsafe extern "C-unwind" fn mixed_node_base_copy_c2(this: *mut u8, from: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        base_copy_construct(this, from);
        wr(this, 0, base_vt());
    }
}
/// # Safety
///
/// `this` points to a live `MixedNodeBase` with a cluster set.
#[export_name = "_ZN5realm13MixedNodeBase15cluster_changedEv"]
pub unsafe extern "C-unwind" fn mixed_node_base_cluster_changed(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        base_cluster_changed(this)
    }
}
/// # Safety
///
/// `this` points to a live `MixedNodeBase`.
#[export_name = "_ZN5realm13MixedNodeBase4initEb"]
pub unsafe extern "C-unwind" fn mixed_node_base_init(this: *mut u8, will_query_ranges: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let will_query_ranges: bool = will_query_ranges as u8 != 0;
        base_init(this, will_query_ranges)
    }
}
/// ```text
/// std::string value;
/// value = m_value.is_type(type_TypedLink) ? print_value(link, state.group) : print_value(m_value);
/// return col + " " + describe_condition() + " " + value;
/// ```
///
/// # Safety
///
/// `ret` is storage for a `std::string`. `this` points to a live `MixedNodeBase`; `state` to a live `util::serializer::SerialisationState`.
#[export_name = "_ZNK5realm13MixedNodeBase8describeB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn mixed_node_base_describe(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut value_s = Str::new();
        s_init_empty(value_s.ptr());
        let gv = StringGuard(value_s.ptr());
        {
            let mut t = Str::new();
            let m = &*value(this);
            if m.m_type == MT_TYPED_LINK {
                // ObjLink { ObjKey (i64), TableKey (u32) } in the Mixed payload.
                let group: *mut u8 = rd(state, L::SerialisationState_group);
                crate::serializer::print_value_obj_link(t.ptr(), m.w[0] as i64, m.w[1], group);
            } else {
                print_value_mixed(t.ptr(), m);
            }
            let gt = StringGuard(t.ptr());
            s_move_assign(value_s.ptr(), t.ptr());
            drop(gt);
        }
        let mut c = Str::new();
        v_describe_condition(c.ptr(), this);
        let gc = StringGuard(c.ptr());
        let mut k = Str::new();
        describe_col(k.ptr(), this, state);
        let gk = StringGuard(k.ptr());
        s_append(k.ptr(), b" ");
        let mut t1 = Str::new();
        s_move_construct(t1.ptr(), k.ptr());
        let g1 = StringGuard(t1.ptr());
        let mut t2 = Str::new();
        crate::query_expression::s_plus_rr(t2.ptr(), t1.ptr(), c.ptr());
        let g2 = StringGuard(t2.ptr());
        s_append(t2.ptr(), b" ");
        let mut t3 = Str::new();
        s_move_construct(t3.ptr(), t2.ptr());
        let g3 = StringGuard(t3.ptr());
        // operator+(string&&, const string&): append, then move out.
        s_append(t3.ptr(), s_bytes(value_s.ptr()));
        s_move_construct(ret, t3.ptr());
        drop(g3);
        drop(g2);
        drop(g1);
        drop(gk);
        drop(gc);
        drop(gv);
        ret
    }
}

/// The conditions whose `find_first_local` passes `(m_value, val)`; the
/// rest pass `(val, m_value)`.
pub(crate) trait MixedCond: Cond {
    const SWAPPED: bool = false;
}
macro_rules! mixed_cond {
    ($($c:ty),*; $($s:ty),*) => {
        $(impl MixedCond for $c {})*
        $(impl MixedCond for $s { const SWAPPED: bool = true; })*
    };
}
mixed_cond!(NotEqual, Greater, GreaterEqual, Less, LessEqual;
            BeginsWith, BeginsWithIns, EndsWith, EndsWithIns, Like, LikeIns, NotEqualIns, Contains, ContainsIns);

/// # Safety
///
/// `this` points to a live `MixedNode` of this instantiation, not used again.
unsafe fn mn_destroy<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, V::vt());
        base_destroy(this);
    }
}
/// # Safety
///
/// `this` points to a live `MixedNode` of this instantiation, not used again.
pub(crate) unsafe fn mn_d1<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        mn_destroy::<V>(this)
    }
}
/// # Safety
///
/// `this` points to a live, `operator new`-allocated `MixedNode` of this instantiation, not used again.
pub(crate) unsafe fn mn_d0<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        mn_destroy::<V>(this);
        operator_delete(this, MN_SIZE);
    }
}
/// # Safety
///
/// `this` is storage for a `MixedNode`; `v`'s string or binary payload, if any, is readable.
pub(crate) unsafe fn mn_construct<V: Vt>(this: *mut u8, v: Mixed, column: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        mb_construct(this, v, column);
        wr(this, 0, V::vt());
    }
}
/// # Safety
///
/// `this` points to a live `MixedNode` with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn mn_find_first_local<C: MixedCond>(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let m = *value(this);
        for i in start..end {
            let val = leaf_get(this, i);
            let hit = if C::SWAPPED { C::mixed(&m, &val) } else { C::mixed(&val, &m) };
            if hit {
                return i;
            }
        }
        NPOS
    }
}
/// # Safety
///
/// `ret` is storage for a `std::string`.
pub(crate) unsafe fn mn_describe_condition<C: Cond>(ret: *mut u8, _this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        desc::<C>(ret)
    }
}
/// # Safety
///
/// `ret` is storage for a `std::unique_ptr<ParentNode>`. `this` points to a live `MixedNode` of this instantiation.
pub(crate) unsafe fn mn_clone<V: Vt>(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        clone_with(ret, MN_SIZE, |p| {
            base_copy_construct(p, this);
            wr(p, 0, V::vt());
        })
    }
}
