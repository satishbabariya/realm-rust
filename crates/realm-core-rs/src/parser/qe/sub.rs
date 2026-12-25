//! Virtual calls on `Subexpr` and `Expression` objects (the slot offsets
//! from the oracle vtables), and a `ValueBase` local.

use crate::array_mixed::Mixed;
use crate::query_engine::{rd, TableRef};
use crate::query_expression::{vb_dealloc, vb_default, VB_BYTES};

// Subexpr slots (byte offsets from the vptr).
pub(crate) const S_CLONE: usize = 0x10;
pub(crate) const S_SET_BASE_TABLE: usize = 0x18;
pub(crate) const S_DESCRIPTION: usize = 0x20;
pub(crate) const S_SET_CLUSTER: usize = 0x28;
pub(crate) const S_GET_BASE_TABLE: usize = 0x30;
pub(crate) const S_COLLECT_DEPENDENCIES: usize = 0x38;
pub(crate) const S_HAS_CONSTANT_EVALUATION: usize = 0x40;
pub(crate) const S_HAS_SINGLE_VALUE: usize = 0x48;
pub(crate) const S_HAS_MULTIPLE_VALUES: usize = 0x50;
pub(crate) const S_HAS_SEARCH_INDEX: usize = 0x58;
pub(crate) const S_HAS_INDEXES_IN_LINK_MAP: usize = 0x60;
pub(crate) const S_FIND_ALL: usize = 0x68;
pub(crate) const S_GET_TARGET_TABLE: usize = 0x70;
pub(crate) const S_GET_TYPE: usize = 0x78;
pub(crate) const S_EVALUATE: usize = 0x80;
pub(crate) const S_GET_MIXED: usize = 0x88;
pub(crate) const S_GET_COMPARISON_TYPE: usize = 0x90;
const _: () = {
    use crate::abi::layout as L;
    assert!(L::Subexpr_clone_VSLOT == S_CLONE && L::Subexpr_set_base_table_VSLOT == S_SET_BASE_TABLE);
    assert!(L::Subexpr_description_VSLOT == S_DESCRIPTION && L::Subexpr_set_cluster_VSLOT == S_SET_CLUSTER);
    assert!(L::Subexpr_get_base_table_VSLOT == S_GET_BASE_TABLE && L::Subexpr_evaluate_VSLOT == S_EVALUATE);
    assert!(L::Subexpr_get_type_VSLOT == S_GET_TYPE);
    assert!(L::Expression_set_base_table_VSLOT == 0x20 && L::Expression_description_VSLOT == 0x40);
};

#[inline]
pub(crate) unsafe fn slot(obj: *const u8, off: usize) -> *const () {
    let vt: *const u8 = rd(obj, 0);
    rd(vt, off)
}

macro_rules! vcall {
    ($obj:expr, $off:expr, fn($($t:ty),*) $(-> $r:ty)?, $($a:expr),*) => {{
        let f: unsafe extern "C-unwind" fn($($t),*) $(-> $r)? = core::mem::transmute(slot($obj, $off));
        f($($a),*)
    }};
}

pub(crate) unsafe fn s_clone(e: *const u8) -> *mut u8 {
    let mut p: *mut u8 = core::ptr::null_mut();
    vcall!(e, S_CLONE, fn(*mut *mut u8, *const u8) -> *mut *mut u8, &mut p, e);
    p
}
/// `delete e` (the deleting destructor), if not null.
pub(crate) unsafe fn s_delete(e: *mut u8) {
    if !e.is_null() {
        vcall!(e, 8, fn(*mut u8), e);
    }
}
pub(crate) unsafe fn s_set_base_table(e: *mut u8, t: TableRef) {
    vcall!(e, S_SET_BASE_TABLE, fn(*mut u8, TableRef), e, t)
}
pub(crate) unsafe fn s_description(ret: *mut u8, e: *const u8, state: *mut u8) {
    vcall!(e, S_DESCRIPTION, fn(*mut u8, *const u8, *mut u8) -> *mut u8, ret, e, state);
}
pub(crate) unsafe fn s_set_cluster(e: *mut u8, c: *const u8) {
    vcall!(e, S_SET_CLUSTER, fn(*mut u8, *const u8), e, c)
}
pub(crate) unsafe fn s_get_base_table(e: *const u8) -> TableRef {
    vcall!(e, S_GET_BASE_TABLE, fn(*const u8) -> TableRef, e)
}
pub(crate) unsafe fn s_collect_dependencies(e: *const u8, v: *mut u8) {
    vcall!(e, S_COLLECT_DEPENDENCIES, fn(*const u8, *mut u8), e, v)
}
pub(crate) unsafe fn s_has_constant_evaluation(e: *const u8) -> bool {
    vcall!(e, S_HAS_CONSTANT_EVALUATION, fn(*const u8) -> bool, e)
}
pub(crate) unsafe fn s_has_single_value(e: *const u8) -> bool {
    vcall!(e, S_HAS_SINGLE_VALUE, fn(*const u8) -> bool, e)
}
pub(crate) unsafe fn s_has_multiple_values(e: *const u8) -> bool {
    vcall!(e, S_HAS_MULTIPLE_VALUES, fn(*const u8) -> bool, e)
}
pub(crate) unsafe fn s_has_search_index(e: *const u8) -> bool {
    vcall!(e, S_HAS_SEARCH_INDEX, fn(*const u8) -> bool, e)
}
pub(crate) unsafe fn s_has_indexes_in_link_map(e: *const u8) -> bool {
    vcall!(e, S_HAS_INDEXES_IN_LINK_MAP, fn(*const u8) -> bool, e)
}
/// `std::vector<ObjKey> find_all(Mixed) const` into `ret` (three words).
pub(crate) unsafe fn s_find_all(ret: *mut u8, e: *const u8, m: Mixed) {
    vcall!(e, S_FIND_ALL, fn(*mut u8, *const u8, Mixed) -> *mut u8, ret, e, m);
}
pub(crate) unsafe fn s_get_target_table(e: *const u8) -> TableRef {
    vcall!(e, S_GET_TARGET_TABLE, fn(*const u8) -> TableRef, e)
}
pub(crate) unsafe fn s_get_type(e: *const u8) -> i32 {
    vcall!(e, S_GET_TYPE, fn(*const u8) -> i32, e)
}
pub(crate) unsafe fn s_evaluate(e: *mut u8, index: *mut u8, dest: *mut u8) {
    vcall!(e, S_EVALUATE, fn(*mut u8, *mut u8, *mut u8), e, index, dest)
}
pub(crate) unsafe fn s_get_mixed(e: *const u8) -> Mixed {
    let mut m = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
    vcall!(e, S_GET_MIXED, fn(*mut Mixed, *const u8) -> *mut Mixed, &mut m, e);
    m
}
/// `util::Optional<ExpressionComparisonType>` as returned in a register: the
/// value in the low byte, engaged in the next.
pub(crate) unsafe fn s_get_comparison_type(e: *const u8) -> u16 {
    vcall!(e, S_GET_COMPARISON_TYPE, fn(*const u8) -> u16, e)
}

/// A `ValueBase` on the Rust stack. It points into itself once built, so it
/// is constructed in place by `init` and must not move afterwards.
#[repr(C, align(8))]
pub(crate) struct LocalVb([u8; VB_BYTES], bool);
impl LocalVb {
    pub(crate) fn new() -> Self {
        LocalVb([0; VB_BYTES], false)
    }
    /// `ValueBase()` in place.
    pub(crate) unsafe fn init(&mut self) -> *mut u8 {
        vb_default(self.0.as_mut_ptr());
        self.1 = true;
        self.0.as_mut_ptr()
    }
}
impl Drop for LocalVb {
    fn drop(&mut self) {
        if self.1 {
            unsafe { vb_dealloc(self.0.as_mut_ptr()) }
        }
    }
}

