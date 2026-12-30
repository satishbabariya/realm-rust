//! Header-inline members whose out-of-line copies query.o was the last
//! linked object to emit: `~DescriptorOrdering` and `Table::check_column`,
//! and the raw readers the query code still uses.

use crate::abi::layout as L;
use crate::cxx::operator_delete;

extern "C" {
    #[link_name = "_ZTVN5realm18DescriptorOrderingE"]
    static VT_DESCRIPTOR_ORDERING: [usize; 0];
}

const DO_DEPENDENCIES: usize = L::DescriptorOrdering_m_descriptors + 24;
const VS_D0: usize = 8;
const _: () = assert!(L::DescriptorOrdering_SIZE == 0x40 && DO_DEPENDENCIES == 0x28);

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

// --- Table -----------------------------------------------------------------

/// `void Table::check_column(ColKey) const`
///
/// # Safety
///
/// `t` points to a live `Table`.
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
