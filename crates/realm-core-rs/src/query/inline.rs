//! Header-inline members whose out-of-line copies query.o was the last
//! linked object to emit: `TableView`'s copy constructor and destructor,
//! `~DescriptorOrdering`, and `Table::check_column`.

use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new};
use core::sync::atomic::{AtomicBool, Ordering};
use crate::obj_list::obj_list_d2;
use crate::query::q::{query_copy_c1 as query_copy, query_d1};
use crate::sort_descriptor::ordering_copy_c1 as ordering_copy;

extern "C-unwind" {
    #[link_name = "_ZSt28__throw_bad_array_new_lengthv"]
    fn throw_bad_array_new_length() -> !;
}
extern "C" {
    #[link_name = "_ZTVN5realm9TableViewE"]
    static VT_TABLE_VIEW: [usize; 0];
    #[link_name = "_ZTVN5realm18DescriptorOrderingE"]
    static VT_DESCRIPTOR_ORDERING: [usize; 0];
}

const TV_QUERY_ENGAGED: usize = L::TableView_m_query + L::Query_SIZE;
const TV_KEY_VALUES_FLAG: usize = L::TableView_m_key_values + 24;
const DO_DEPENDENCIES: usize = L::DescriptorOrdering_m_descriptors + 24;
const VS_D0: usize = 8;
const _: () = assert!(
    L::TableView_SIZE == 0x180
        && L::TableView_m_table == 8
        && L::TableView_m_collection_source == 0x60
        && L::TableView_m_descriptor_ordering == 0x68
        && L::TableView_m_query == 0xa8
        && TV_QUERY_ENGAGED == 0x130
        && L::TableView_m_limit == 0x138
        && L::TableView_m_last_seen_versions == 0x140
        && L::TableView_m_key_values == 0x158
        && TV_KEY_VALUES_FLAG == 0x170
        && L::TableView_m_race_detector == 0x178
        && L::DescriptorOrdering_SIZE == 0x40
        && DO_DEPENDENCIES == 0x28
);

/// # Safety
///
/// `p + off` holds a readable (maybe unaligned) `T`.
#[inline]
pub(crate) unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (p.add(off) as *const T).read_unaligned()
    }
}
/// # Safety
///
/// `p + off` holds a writable (maybe unaligned) `T`.
#[inline]
pub(crate) unsafe fn wr<T>(p: *mut u8, off: usize, v: T) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (p.add(off) as *mut T).write_unaligned(v)
    }
}
/// # Safety
///
/// `obj` points to a live polymorphic object whose vtable has slot `slot`.
#[inline]
pub(crate) unsafe fn vslot(obj: *const u8, slot: usize) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *(*(obj as *const *const u8)).add(slot).cast::<*const u8>()
    }
}
/// A virtual destructor call through slot `slot`.
///
/// # Safety
///
/// `obj` points to a live polymorphic object whose slot `slot` is a destructor; `obj` is not used again.
#[inline]
pub(crate) unsafe fn vdtor(obj: *mut u8, slot: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vslot(obj, slot));
        f(obj)
    }
}

/// `std::vector<T>` storage release (`_M_deallocate`).
///
/// # Safety
///
/// `v` points to a `std::vector` whose elements are already destroyed; its buffer is not used again.
pub(crate) unsafe fn vec_free(v: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let b: *mut u8 = rd(v, 0);
        if !b.is_null() {
            operator_delete(b, rd::<usize>(v, 16) - b as usize);
        }
    }
}
/// `std::vector<T>(const vector&)` for a trivially copyable `T` of `size`
/// bytes: one exact-size allocation (none when empty), then the copy.
///
/// # Safety
///
/// `dst` is storage for a `std::vector`; `src` points to a valid one of trivially copyable `size`-byte elements.
pub(crate) unsafe fn vec_copy(dst: *mut u8, src: *const u8, size: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let b: *const u8 = rd(src, 0);
        let n = rd::<usize>(src, 8) - b as usize;
        wr(dst, 0, core::ptr::null_mut::<u8>());
        wr(dst, 8, core::ptr::null_mut::<u8>());
        wr(dst, 16, core::ptr::null_mut::<u8>());
        let p = if n == 0 {
            core::ptr::null_mut()
        } else {
            if n > (isize::MAX as usize) - (size - 1) {
                throw_bad_array_new_length();
            }
            operator_new(n)
        };
        wr(dst, 0, p);
        wr(dst, 8, p);
        wr(dst, 16, p.wrapping_add(n));
        // Elements are re-read from `src` after the allocation, as GCC does.
        let b: *const u8 = rd(src, 0);
        let n = rd::<usize>(src, 8) - b as usize;
        if n != 0 {
            core::ptr::copy_nonoverlapping(b, p, n);
        }
        wr(dst, 8, p.wrapping_add(n));
    }
}

// --- DescriptorOrdering ----------------------------------------------------

/// `~DescriptorOrdering()`: `m_dependencies`, then each descriptor (virtual
/// deleting destructor), then `m_descriptors`' storage.
///
/// # Safety
///
/// `this` points to a live `DescriptorOrdering`, not used again.
pub(crate) unsafe fn ordering_d2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, (&raw const VT_DESCRIPTOR_ORDERING).cast::<u8>().wrapping_add(16));
        vec_free(this.add(DO_DEPENDENCIES));
        let v = this.add(L::DescriptorOrdering_m_descriptors);
        let e: *mut *mut u8 = rd(v, 8);
        let mut p: *mut *mut u8 = rd(v, 0);
        while p != e {
            let d = *p;
            if !d.is_null() {
                vdtor(d, VS_D0);
            }
            p = p.add(1);
        }
        vec_free(v);
    }
}
/// # Safety
///
/// `this` points to a live `DescriptorOrdering`, not used again.
#[export_name = "_ZN5realm18DescriptorOrderingD1Ev"]
pub unsafe extern "C-unwind" fn ordering_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ordering_d2(this)
    }
}
/// # Safety
///
/// `this` points to a live, `operator new`-allocated `DescriptorOrdering`, not used again.
#[export_name = "_ZN5realm18DescriptorOrderingD0Ev"]
pub unsafe extern "C-unwind" fn ordering_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ordering_d2(this);
        operator_delete(this, L::DescriptorOrdering_SIZE);
    }
}

// --- TableView -------------------------------------------------------------

/// Undoes a partly built `TableView` copy if a member's copy unwinds.
struct TvGuard {
    this: *mut u8,
    /// 0: base and plain members; 1: + collection source; 2: + ordering;
    /// 3: + optional query; 4: + last-seen versions.
    stage: u8,
}
impl Drop for TvGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only over members already copied.
        unsafe {
            let t = self.this;
            if self.stage >= 4 {
                vec_free(t.add(L::TableView_m_last_seen_versions));
            }
            if self.stage >= 3 && rd::<u8>(t, TV_QUERY_ENGAGED) != 0 {
                wr::<u8>(t, TV_QUERY_ENGAGED, 0);
                query_d1(t.add(L::TableView_m_query));
            }
            if self.stage >= 2 {
                ordering_d2(t.add(L::TableView_m_descriptor_ordering));
            }
            if self.stage >= 1 {
                let cs: *mut u8 = rd(t, L::TableView_m_collection_source);
                if !cs.is_null() {
                    vdtor(cs, VS_D0);
                }
            }
            obj_list_d2(t);
        }
    }
}

/// `TableView::TableView(const TableView&)`
///
/// # Safety
///
/// `this` is storage for a `TableView`; `tv` points to a live one.
#[export_name = "_ZN5realm9TableViewC1ERKS0_"]
pub unsafe extern "C-unwind" fn table_view_copy(this: *mut u8, tv: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // m_table, m_source_column_key, m_linked_obj: trivially copied.
        core::ptr::copy_nonoverlapping(tv.add(8), this.add(8), L::TableView_m_collection_source - 8);
        wr(this, 0, (&raw const VT_TABLE_VIEW).cast::<u8>().wrapping_add(16));
        let mut g = TvGuard { this, stage: 0 };
        let cs: *const u8 = rd(tv, L::TableView_m_collection_source);
        if cs.is_null() {
            wr(this, L::TableView_m_collection_source, core::ptr::null_mut::<u8>());
        } else {
            let clone: unsafe extern "C-unwind" fn(*mut *mut u8, *const u8) -> *mut *mut u8 =
                core::mem::transmute(vslot(cs, L::ObjList_clone_obj_list_VSLOT));
            clone(this.add(L::TableView_m_collection_source).cast(), cs);
        }
        g.stage = 1;
        ordering_copy(this.add(L::TableView_m_descriptor_ordering), tv.add(L::TableView_m_descriptor_ordering));
        g.stage = 2;
        let engaged = rd::<u8>(tv, TV_QUERY_ENGAGED);
        wr::<u8>(this, TV_QUERY_ENGAGED, 0);
        g.stage = 3;
        if engaged != 0 {
            query_copy(this.add(L::TableView_m_query), tv.add(L::TableView_m_query));
            wr::<u8>(this, TV_QUERY_ENGAGED, 1);
        }
        wr::<u64>(this, L::TableView_m_limit, rd(tv, L::TableView_m_limit));
        vec_copy(this.add(L::TableView_m_last_seen_versions), tv.add(L::TableView_m_last_seen_versions), 16);
        g.stage = 4;
        vec_copy(this.add(L::TableView_m_key_values), tv.add(L::TableView_m_key_values), 8);
        core::mem::forget(g);
        wr::<u8>(this, L::TableView_m_race_detector, 0);
        wr::<u8>(this, TV_KEY_VALUES_FLAG, rd(tv, TV_KEY_VALUES_FLAG));
        (*(this.add(L::TableView_m_race_detector) as *const AtomicBool)).store(false, Ordering::SeqCst);
    }
}

/// `TableView::TableView(const Query& query, size_t limit)` (inline in
/// `table_view.hpp`; the stores in the order `Query::find_all` makes them).
///
/// # Safety
///
/// `this` is storage for a `TableView`; `q` points to a live `Query`.
pub(crate) unsafe fn table_view_from_query(this: *mut u8, q: *const u8, limit: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, (&raw const VT_TABLE_VIEW).cast::<u8>().wrapping_add(16));
        // m_table(query.get_table())
        core::ptr::copy_nonoverlapping(q.add(L::Query_m_table), this.add(8), 16);
        // m_source_column_key = ColKey(); m_linked_obj = Obj()
        wr::<i64>(this, 0x18, i64::MAX);
        wr::<u64>(this, 0x20, 0);
        wr::<u64>(this, 0x28, 0);
        wr::<i64>(this, 0x30, -1);
        wr::<u64>(this, 0x38, 0);
        wr::<u64>(this, 0x40, 0);
        wr::<i64>(this, 0x48, -1);
        wr::<i64>(this, 0x50, -1);
        wr::<u32>(this, 0x58, 0);
        wr::<u8>(this, 0x5c, 0);
        // m_collection_source = nullptr; m_descriptor_ordering = {}
        wr::<u64>(this, L::TableView_m_collection_source, 0);
        let o = this.add(L::TableView_m_descriptor_ordering);
        wr(o, 0, (&raw const VT_DESCRIPTOR_ORDERING).cast::<u8>().wrapping_add(16));
        core::ptr::write_bytes(o.add(8), 0, L::DescriptorOrdering_SIZE - 8);
        let g = TvGuard { this, stage: 2 };
        // m_query(query)
        query_copy(this.add(L::TableView_m_query), q);
        core::mem::forget(g);
        wr::<u8>(this, TV_QUERY_ENGAGED, 1);
        wr::<u64>(this, L::TableView_m_limit, limit as u64);
        wr::<u8>(this, TV_KEY_VALUES_FLAG, 0);
        wr::<u8>(this, L::TableView_m_race_detector, 0);
        core::ptr::write_bytes(this.add(L::TableView_m_last_seen_versions), 0, 48);
        (*(this.add(L::TableView_m_race_detector) as *const AtomicBool)).store(false, Ordering::SeqCst);
        // m_key_values.create()
        wr::<u8>(this, TV_KEY_VALUES_FLAG, 1);
    }
}

/// A `TableView` built in place: destroyed on unwind unless released.
pub(crate) struct TvRet(pub(crate) *mut u8);
impl TvRet {
    pub(crate) fn release(self) {
        core::mem::forget(self)
    }
}
impl Drop for TvRet {
    fn drop(&mut self) {
        // SAFETY: a `TvRet` is made only over a built `TableView`, which it
        // destroys once.
        unsafe { table_view_d1(self.0) }
    }
}

/// `TableView::~TableView()`
///
/// # Safety
///
/// `this` points to a live `TableView`, not used again.
#[export_name = "_ZN5realm9TableViewD1Ev"]
pub unsafe extern "C-unwind" fn table_view_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, (&raw const VT_TABLE_VIEW).cast::<u8>().wrapping_add(16));
        vec_free(this.add(L::TableView_m_key_values));
        vec_free(this.add(L::TableView_m_last_seen_versions));
        if rd::<u8>(this, TV_QUERY_ENGAGED) != 0 {
            wr::<u8>(this, TV_QUERY_ENGAGED, 0);
            query_d1(this.add(L::TableView_m_query));
        }
        ordering_d2(this.add(L::TableView_m_descriptor_ordering));
        let cs: *mut u8 = rd(this, L::TableView_m_collection_source);
        if !cs.is_null() {
            vdtor(cs, VS_D0);
        }
        obj_list_d2(this);
    }
}
/// # Safety
///
/// `this` points to a live, `operator new`-allocated `TableView`, not used again.
#[export_name = "_ZN5realm9TableViewD0Ev"]
pub unsafe extern "C-unwind" fn table_view_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        table_view_d1(this);
        operator_delete(this, L::TableView_SIZE);
    }
}

// --- Table -----------------------------------------------------------------

/// `void Table::check_column(ColKey) const`
///
/// # Safety
///
/// `t` points to a live `Table`.
#[export_name = "_ZNK5realm5Table12check_columnENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn table_check_column(t: *const u8, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if col != i64::MAX {
            let v = t.add(L::Table_m_leaf_ndx2colkey);
            let b: *const i64 = rd(v, 0);
            let n = (rd::<usize>(v, 8) - b as usize) >> 3;
            let idx = (col as u64 & 0xffff) as usize;
            if idx < n && *b.add(idx) == col {
                return;
            }
        }
        crate::collection_parent::throw_invalid_column_key()
    }
}
