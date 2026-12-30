//! Header-inline members whose out-of-line copies query.o was the last
//! linked object to emit: `Table::check_column`,
//! and the raw readers the query code still uses.

use crate::cxx::operator_delete;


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

// --- Table -----------------------------------------------------------------

/// `void Table::check_column(ColKey) const`
///
/// # Safety
///
/// `t` points to a live `Table`.
pub unsafe extern "C-unwind" fn table_check_column(t: *const u8, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::table::Table::from_ptr(t).check_column(col) // Throws
    }
}
