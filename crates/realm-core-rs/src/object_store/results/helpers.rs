//! C++ members of `Results`: pointers, vectors and views.


use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::cxx::{operator_delete};
use crate::db::sp_add_ref;

const OPT_ENGAGED: usize = 0x18;
const QUERY_SIZE: usize = L::Query_SIZE;
const TV_SIZE: usize = L::TableView_SIZE;
const TV_KEY_VALUES: usize = L::TableView_m_key_values;
const TV_KEY_VALUES_FLAG: usize = TV_KEY_VALUES + 24;
const TV_RACE: usize = L::TableView_m_race_detector;
const _: () = assert!(TV_SIZE == 0x180 && TV_KEY_VALUES_FLAG == 0x170 && TV_RACE == 0x178 && QUERY_SIZE == 0x88);

/// The virtual deleting destructor.
const VS_D0: usize = 0x8;

extern "C-unwind" {
}
extern "C" {
}

/// Frees the buffer of a `std::vector`, whose elements have no destructor.
///
/// # Safety
/// `v` must be a vector, which is not used again.
pub(crate) unsafe fn vec_free(v: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        let [begin, _, end_of_storage]: [*mut u8; 3] = rd(v, 0);
        if !begin.is_null() {
            operator_delete(begin, end_of_storage.addr() - begin.addr());
        }
    }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// # Safety
///
/// `p` plus `off` stays within one live object (the result is dereferenced by the caller).
#[inline]
pub(crate) unsafe fn f<T>(p: *mut u8, off: usize) -> *mut T {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        p.add(off).cast()
    }
}
/// # Safety
///
/// `p` points to a live object with a `T` at byte offset `off`.
#[inline]
pub(crate) unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *(p.add(off) as *const T)
    }
}

/// Deletes a polymorphic object through its virtual deleting destructor.
///
/// # Safety
///
/// `p` points to a live heap object with a virtual deleting destructor, not used again.
pub(crate) unsafe fn vdelete(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vtable_fn::<unsafe extern "C-unwind" fn(*mut u8)>(p, VS_D0)(p)
    }
}
/// `shared_ptr` copy construction.
///
/// # Safety
///
/// `dst` is storage for a `shared_ptr`; `src` points to a live one.
pub(crate) unsafe fn sp_copy(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v: [usize; 2] = rd(src, 0);
        *f::<[usize; 2]>(dst, 0) = v;
        if v[1] != 0 {
            sp_add_ref(v[1] as *mut u8);
        }
    }
}

// ---------------------------------------------------------------------------
// std::vector<8-byte> helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// std::optional<std::vector<size_t>>
// ---------------------------------------------------------------------------

/// # Safety
///
/// `o` points to a live `std::optional<std::vector<size_t>>`.
#[inline]
pub(crate) unsafe fn opt_engaged(o: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd::<u8>(o, OPT_ENGAGED) != 0
    }
}
/// `_M_reset()`: disengaged first, then the vector destroyed.
///
/// # Safety
///
/// `o` points to a live `std::optional<std::vector<size_t>>`.
pub(crate) unsafe fn opt_reset(o: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if opt_engaged(o) {
            *f::<u8>(o, OPT_ENGAGED) = 0;
            vec_free(o);
        }
    }
}

pub(crate) use crate::table_view::{table_view_default, table_view_from_query, table_view_move_assign, TvAt};

