//! Port of `realm/array.cpp`: the integer array that every node in a `.realm`
//! file is built from.
//!
//! The format decisions made here:
//! - **element width**: `bit_width(v)` picks 0/1/2/4/8/16/32/64 bits. Widths are
//!   signed above 4 bits. An array only widens, either when `insert`/`set`
//!   meet a value outside `[m_lbound, m_ubound]` or through
//!   `do_ensure_minimum_width`. Only `truncate(0)` drops the width back to 0.
//! - **bit packing**: widths below 8 pack little-endian within each byte.
//!   Widths of 8 bits and more are native little-endian integers
//!   (`get_direct`/`set_direct`).
//! - **create**: capacity is `max(calc_aligned_byte_size, initial_capacity)`.
//!   Data is filled only when the fill value is non-zero.
//! - **write**: `do_write_shallow` writes header and payload with the checksum
//!   `"AAAA"`. `do_write_deep` writes the children first, then a fresh copy of
//!   this array holding the new refs. This is the compaction path behind every
//!   commit.
//! - **clone**: a leaf is copied byte for byte with capacity set to its byte
//!   size. An array with refs is rebuilt by `add()`, so its width is
//!   recomputed.
//!
//! The per-width accessors (`get<W>`, `set<W>`, `get_chunk<W>`, and
//! `find_vtable<cond, W>` for Equal/NotEqual/Greater/Less) are reached through
//! `Array::m_getter` and `Array::m_vtable`. Those hold Itanium
//! pointer-to-member-functions (`{fnptr, 0}`) into one static `VTable` per
//! width, built here at compile time. In C++ they are function-local statics
//! guarded at runtime.
//!
//! Also here: the out-of-line `QueryState*::match` functions plus the vtables
//! and RTTI of `QueryStateBase`, `QueryStateCount` and `QueryStateFindFirst`.

use crate::cxx::operator_new;
use crate::abi::array::{get_hasrefs_from_header, stack_array, translate, ArrayPtr, MemRef, HEADER_SIZE};
use crate::abi::layout as L;
use crate::node::{
    allocator_alloc, calc_byte_size, get_width_from_header, get_wtype_from_header, init_header,
    set_capacity_in_header, set_width_in_header,
};

extern "C-unwind" {
    #[link_name = "_ZN5realm4Node5allocEmm"]
    fn node_alloc(this: *mut u8, init_size: usize, new_width: usize);
    #[link_name = "_ZN5realm4Node16do_copy_on_writeEm"]
    fn node_do_copy_on_write(this: *mut u8, minimum_size: usize);
    #[link_name = "_ZNSt14overflow_errorC1EPKc"]
    fn overflow_error_ctor(this: *mut u8, what: *const u8);
}
extern "C" {
    #[link_name = "_ZTISt14overflow_error"]
    static TYPEINFO_OVERFLOW_ERROR: u8;
    #[link_name = "_ZNSt14overflow_errorD1Ev"]
    fn overflow_error_dtor(this: *mut u8);
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZNK5realm13ArrayUnsigned3getEm"]
    fn array_unsigned_get(this: *const u8, ndx: usize) -> u64;
}

const TYPE_NORMAL: i32 = L::NodeHeader_type_Normal;
const TYPE_INNER_BPTREE_NODE: i32 = L::NodeHeader_type_InnerBptreeNode;
const TYPE_HAS_REFS: i32 = L::NodeHeader_type_HasRefs;
const NOT_FOUND: usize = usize::MAX;

// --- field access ----------------------------------------------------------

#[inline]
unsafe fn fld<T>(this: *const u8, off: usize) -> *mut T {
    (this as *mut u8).add(off).cast::<T>()
}
#[inline]
unsafe fn m_data(this: *const u8) -> *mut u8 {
    *fld::<*mut u8>(this, L::Array_m_data)
}
#[inline]
unsafe fn m_size(this: *const u8) -> usize {
    *fld::<usize>(this, L::Array_m_size)
}
#[inline]
unsafe fn m_width(this: *const u8) -> usize {
    *fld::<u8>(this, L::Array_m_width) as usize
}
#[inline]
unsafe fn m_alloc(this: *const u8) -> *const u8 {
    *fld::<*const u8>(this, L::Array_m_alloc)
}
#[inline]
unsafe fn m_lbound(this: *const u8) -> i64 {
    *fld::<i64>(this, L::Array_m_lbound)
}
#[inline]
unsafe fn m_ubound(this: *const u8) -> i64 {
    *fld::<i64>(this, L::Array_m_ubound)
}
#[inline]
unsafe fn m_has_refs(this: *const u8) -> bool {
    *fld::<bool>(this, L::Array_m_has_refs)
}
#[inline]
unsafe fn m_vtable(this: *const u8) -> *const ArrayVTable {
    *fld::<*const ArrayVTable>(this, L::Array_m_vtable)
}

/// `(this->*m_getter)(ndx)`
#[inline]
unsafe fn get(this: *const u8, ndx: usize) -> i64 {
    ArrayPtr(this as *mut u8).get(ndx)
}

/// Call a non-virtual pointer-to-member `{fn, 0}` getter or setter.
#[inline]
unsafe fn pmf_get(p: Pmf, this: *const u8, ndx: usize) -> i64 {
    let f: unsafe extern "C" fn(*const u8, usize) -> i64 = core::mem::transmute(p.ptr);
    f((this as *const u8).offset(p.adj), ndx)
}
#[inline]
unsafe fn pmf_set(p: Pmf, this: *mut u8, ndx: usize, value: i64) {
    let f: unsafe extern "C" fn(*mut u8, usize, i64) = core::mem::transmute(p.ptr);
    f(this.offset(p.adj), ndx, value)
}
#[inline]
unsafe fn vt_setter(this: *const u8) -> Pmf {
    (*m_vtable(this)).setter
}
#[inline]
unsafe fn m_getter(this: *const u8) -> Pmf {
    *fld::<Pmf>(this, L::Array_m_getter)
}

/// `Allocator::is_read_only(ref)`: `ref < m_baseline`.
#[inline]
pub(crate) unsafe fn alloc_is_read_only(alloc: *const u8, r#ref: usize) -> bool {
    let baseline = &*alloc.add(L::Allocator_m_baseline).cast::<core::sync::atomic::AtomicUsize>();
    r#ref < baseline.load(core::sync::atomic::Ordering::Relaxed)
}

/// `Node::copy_on_write()` (inline)
#[inline]
unsafe fn copy_on_write(this: *mut u8) {
    if alloc_is_read_only(m_alloc(this), *fld::<usize>(this, L::Array_m_ref)) {
        node_do_copy_on_write(this, 0);
    }
}

/// `Array::alloc(init_size, new_width)` (inline)
#[inline]
unsafe fn alloc(this: *mut u8, init_size: usize, new_width: usize) {
    node_alloc(this, init_size, new_width);
    update_width_cache_from_header(this);
}

/// `Array::ensure_minimum_width(value)` (inline)
#[inline]
pub(crate) unsafe fn ensure_minimum_width(this: *mut u8, value: i64) {
    if value >= m_lbound(this) && value <= m_ubound(this) {
        return;
    }
    do_ensure_minimum_width(this, value);
}

/// `Node::set_header_size(size)` (inline)
#[inline]
unsafe fn set_header_size(this: *mut u8, value: usize) {
    let h = m_data(this).sub(HEADER_SIZE);
    *h.add(5) = ((value >> 16) & 0xFF) as u8;
    *h.add(6) = ((value >> 8) & 0xFF) as u8;
    *h.add(7) = (value & 0xFF) as u8;
}

/// `Array::get_byte_size()` (inline)
#[inline]
pub(crate) unsafe fn get_byte_size(this: *const u8) -> usize {
    let header = m_data(this).sub(HEADER_SIZE);
    calc_byte_size(get_wtype_from_header(header), m_size(this), m_width(this))
}

// --- direct element access (array_direct.hpp) -------------------------------

#[inline(always)]
unsafe fn get_direct<const W: usize>(data: *const u8, ndx: usize) -> i64 {
    match W {
        0 => 0,
        1 => ((*data.add(ndx >> 3) >> (ndx & 7)) & 0x01) as i64,
        2 => ((*data.add(ndx >> 2) >> ((ndx & 3) << 1)) & 0x03) as i64,
        4 => ((*data.add(ndx >> 1) >> ((ndx & 1) << 2)) & 0x0F) as i64,
        8 => *(data.add(ndx) as *const i8) as i64,
        16 => (data.add(ndx * 2) as *const i16).read_unaligned() as i64,
        32 => (data.add(ndx * 4) as *const i32).read_unaligned() as i64,
        _ => (data.add(ndx * 8) as *const i64).read_unaligned(),
    }
}

#[inline(always)]
unsafe fn set_direct<const W: usize>(data: *mut u8, ndx: usize, value: i64) {
    match W {
        0 => {}
        1 => {
            let p = data.add(ndx / 8);
            let bit = ndx % 8;
            *p = ((*p as i32 & !(0x01 << bit)) | ((value as i32) & 0x01) << bit) as u8;
        }
        2 => {
            let p = data.add(ndx / 4);
            let bit = ndx % 4 * 2;
            *p = ((*p as i32 & !(0x03 << bit)) | ((value as i32) & 0x03) << bit) as u8;
        }
        4 => {
            let p = data.add(ndx / 2);
            let bit = ndx % 2 * 4;
            *p = ((*p as i32 & !(0x0F << bit)) | ((value as i32) & 0x0F) << bit) as u8;
        }
        8 => *(data.add(ndx) as *mut i8) = value as i8,
        16 => (data.add(ndx * 2) as *mut i16).write_unaligned(value as i16),
        32 => (data.add(ndx * 4) as *mut i32).write_unaligned(value as i32),
        _ => (data.add(ndx * 8) as *mut i64).write_unaligned(value),
    }
}

/// `get_direct(data, width, ndx)` (REALM_TEMPEX dispatch)
#[inline]
pub(crate) unsafe fn get_direct_w(data: *const u8, width: usize, ndx: usize) -> i64 {
    match width {
        0 => get_direct::<0>(data, ndx),
        1 => get_direct::<1>(data, ndx),
        2 => get_direct::<2>(data, ndx),
        4 => get_direct::<4>(data, ndx),
        8 => get_direct::<8>(data, ndx),
        16 => get_direct::<16>(data, ndx),
        32 => get_direct::<32>(data, ndx),
        _ => get_direct::<64>(data, ndx),
    }
}

#[inline]
unsafe fn set_direct_w(data: *mut u8, width: usize, ndx: usize, value: i64) {
    match width {
        0 => set_direct::<0>(data, ndx, value),
        1 => set_direct::<1>(data, ndx, value),
        2 => set_direct::<2>(data, ndx, value),
        4 => set_direct::<4>(data, ndx, value),
        8 => set_direct::<8>(data, ndx, value),
        16 => set_direct::<16>(data, ndx, value),
        32 => set_direct::<32>(data, ndx, value),
        _ => set_direct::<64>(data, ndx, value),
    }
}

/// `Array::lbound_for_width` / `ubound_for_width`
#[inline]
const fn bounds_for_width(width: usize) -> (i64, i64) {
    match width {
        0 => (0, 0),
        1 => (0, 1),
        2 => (0, 3),
        4 => (0, 15),
        8 => (-0x80, 0x7F),
        16 => (-0x8000, 0x7FFF),
        32 => (-0x8000_0000, 0x7FFF_FFFF),
        _ => (i64::MIN, i64::MAX),
    }
}

// --- per-width VTable -----------------------------------------------------

/// Itanium pointer-to-member-function: `{ptr, this-adjustment}`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Pmf {
    ptr: *const u8,
    adj: isize,
}

/// `struct Array::VTable`
#[repr(C)]
pub struct ArrayVTable {
    getter: Pmf,
    chunk_getter: Pmf,
    setter: Pmf,
    finder: [Pmf; L::cond_VTABLE_FINDER_COUNT],
}
unsafe impl Sync for ArrayVTable {}

const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<ArrayVTable>() == L::ArrayVTable_SIZE);
    assert!(offset_of!(ArrayVTable, getter) == L::ArrayVTable_getter);
    assert!(offset_of!(ArrayVTable, chunk_getter) == L::ArrayVTable_chunk_getter);
    assert!(offset_of!(ArrayVTable, setter) == L::ArrayVTable_setter);
    assert!(offset_of!(ArrayVTable, finder) == L::ArrayVTable_finder);
    assert!(size_of::<Pmf>() == 16);
    assert!(L::cond_Equal == 0 && L::cond_NotEqual == 1 && L::cond_Greater == 2 && L::cond_Less == 3);
};

const COND_EQUAL: usize = L::cond_Equal;
const COND_NOT_EQUAL: usize = L::cond_NotEqual;
const COND_GREATER: usize = L::cond_Greater;
const COND_LESS: usize = L::cond_Less;

/// `template <size_t w> void Array::get_chunk(size_t ndx, int64_t res[8]) const`:
/// up to 8 elements from `ndx`, zero past the end. The C++ reads bytes in bulk
/// for widths below 8; the values are the same as `get<w>`.
#[inline(always)]
unsafe fn get_chunk_impl<const W: usize>(this: *const u8, ndx: usize, res: *mut i64) {
    let size = m_size(this);
    let data = m_data(this);
    let mut i = 0;
    while i + ndx < size && i < 8 {
        *res.add(i) = get_direct::<W>(data, ndx + i);
        i += 1;
    }
    while i < 8 {
        *res.add(i) = 0;
        i += 1;
    }
}

/// `QueryStateBase::match(size_t)` (virtual)
#[inline]
unsafe fn state_match(state: *mut u8, index: usize) -> bool {
    let vptr = *(state as *const *const u8);
    let f: unsafe extern "C" fn(*mut u8, usize) -> bool =
        core::mem::transmute(*(vptr.add(L::QueryStateBase_match_VSLOT) as *const *const u8));
    f(state, index)
}

/// `Mixed`, passed by value (24 bytes, trivially copyable: on the stack).
#[repr(C)]
struct MixedRepr {
    m_type: i32,
    _pad: i32,
    int_val: i64,
    _rest: i64,
}
const _: () = assert!(core::mem::size_of::<MixedRepr>() == L::Mixed_SIZE);

/// `QueryStateBase::match(size_t, Mixed{int64_t(v)})` (virtual)
#[inline]
unsafe fn state_match_value(state: *mut u8, index: usize, v: i64) -> bool {
    let vptr = *(state as *const *const u8);
    let f: unsafe extern "C" fn(*mut u8, usize, MixedRepr) -> bool =
        core::mem::transmute(*(vptr.add(L::QueryStateBase_match_mixed_VSLOT) as *const *const u8));
    f(state, index, MixedRepr { m_type: L::Mixed_TYPE_INT, _pad: 0, int_val: v, _rest: 0 })
}

/// `ArrayWithFind::find_optimized<cond, bitwidth>()`, reached from
/// `Array::find_vtable<cond, bitwidth>`.
///
/// The C++ scans with SSE or 64-bit word bit hacks, but every path calls
/// `state->match` once for each matching index, in ascending order, and stops
/// when it returns false. That is what this scalar loop does.
/// - Equal/NotEqual (`compare_equality`) always use `match(index)`.
/// - Greater/Less (`compare_relation`) call `match(index, value)` on the head
///   and bit-hack paths, and `match(index)` on the tail and SSE paths. Only the
///   aggregate states read the value, and those read it from
///   `m_source_column` when it is set, which the one-argument form requires.
///   So `match(index, value)` behaves the same here on every path.
/// - `find_all_will_match` calls `match(index)` up to the state's limit.
#[inline(always)]
unsafe fn find_optimized<const C: usize, const W: usize>(
    this: *const u8,
    value: i64,
    start: usize,
    mut end: usize,
    baseindex: usize,
    state: *mut u8,
) -> bool {
    let size = m_size(this);
    if end == NOT_FOUND {
        end = size;
    }
    if !(size > start && start < end) {
        return true;
    }
    let (lbound, ubound) = bounds_for_width(W);
    let can_match = match C {
        COND_EQUAL => value >= lbound && value <= ubound,
        COND_NOT_EQUAL => !(value == 0 && ubound == 0 && lbound == 0),
        COND_GREATER => ubound > value,
        _ => lbound < value,
    };
    if !can_match {
        return true;
    }
    let will_match = match C {
        COND_EQUAL => value == 0 && ubound == 0 && lbound == 0,
        COND_NOT_EQUAL => value > ubound || value < lbound,
        COND_GREATER => lbound > value,
        _ => ubound < value,
    };
    if will_match {
        // find_all_will_match
        let match_count = *(state.add(L::QueryStateFindFirst_m_match_count) as *const usize);
        let limit = *(state.add(L::QueryStateFindFirst_m_limit) as *const usize);
        let process = limit.wrapping_sub(match_count);
        let end2 = if end - start > process { start + process } else { end };
        for i in start..end2 {
            if !state_match(state, i.wrapping_add(baseindex)) {
                return false;
            }
        }
        return true;
    }
    let data = m_data(this);
    for i in start..end {
        let v = get_direct::<W>(data, i);
        let hit = match C {
            COND_EQUAL => v == value,
            COND_NOT_EQUAL => v != value,
            COND_GREATER => v > value,
            _ => v < value,
        };
        if hit {
            let go_on = if C == COND_EQUAL || C == COND_NOT_EQUAL {
                state_match(state, i.wrapping_add(baseindex))
            } else {
                state_match_value(state, i.wrapping_add(baseindex), v)
            };
            if !go_on {
                return false;
            }
        }
    }
    true
}

macro_rules! width_impl {
    ($w:literal, $vt:ident, $get:literal, $set:literal, $chunk:literal,
     $feq:literal, $fne:literal, $fgt:literal, $flt:literal) => {
        pub mod $vt {
            use super::*;

            /// `template <size_t w> int64_t Array::get(size_t) const noexcept`
            #[export_name = $get]
            pub unsafe extern "C" fn get(this: *const u8, ndx: usize) -> i64 {
                get_direct::<$w>(m_data(this), ndx)
            }
            /// `template <size_t w> void Array::set(size_t, int64_t)`
            #[export_name = $set]
            pub unsafe extern "C" fn set(this: *mut u8, ndx: usize, value: i64) {
                set_direct::<$w>(m_data(this), ndx, value)
            }
            /// `template <size_t w> void Array::get_chunk(size_t, int64_t[8]) const`
            #[export_name = $chunk]
            pub unsafe extern "C" fn get_chunk(this: *const u8, ndx: usize, res: *mut i64) {
                get_chunk_impl::<$w>(this, ndx, res)
            }
            #[export_name = $feq]
            pub unsafe extern "C" fn find_eq(this: *const u8, v: i64, s: usize, e: usize, b: usize, st: *mut u8) -> bool {
                find_optimized::<COND_EQUAL, $w>(this, v, s, e, b, st)
            }
            #[export_name = $fne]
            pub unsafe extern "C" fn find_ne(this: *const u8, v: i64, s: usize, e: usize, b: usize, st: *mut u8) -> bool {
                find_optimized::<COND_NOT_EQUAL, $w>(this, v, s, e, b, st)
            }
            #[export_name = $fgt]
            pub unsafe extern "C" fn find_gt(this: *const u8, v: i64, s: usize, e: usize, b: usize, st: *mut u8) -> bool {
                find_optimized::<COND_GREATER, $w>(this, v, s, e, b, st)
            }
            #[export_name = $flt]
            pub unsafe extern "C" fn find_lt(this: *const u8, v: i64, s: usize, e: usize, b: usize, st: *mut u8) -> bool {
                find_optimized::<COND_LESS, $w>(this, v, s, e, b, st)
            }

            const fn pmf(f: *const u8) -> Pmf {
                Pmf { ptr: f, adj: 0 }
            }

            /// `Array::VTableForWidth<w>::vtable`
            pub static VTABLE: ArrayVTable = ArrayVTable {
                getter: pmf(get as *const u8),
                chunk_getter: pmf(get_chunk as *const u8),
                setter: pmf(set as *const u8),
                finder: [
                    pmf(find_eq as *const u8),
                    pmf(find_ne as *const u8),
                    pmf(find_gt as *const u8),
                    pmf(find_lt as *const u8),
                ],
            };
        }
    };
}

width_impl!(0, w0, "_ZNK5realm5Array3getILm0EEElm", "_ZN5realm5Array3setILm0EEEvml", "_ZNK5realm5Array9get_chunkILm0EEEvmPl",
    "_ZNK5realm5Array11find_vtableINS_5EqualELm0EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_8NotEqualELm0EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_7GreaterELm0EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_4LessELm0EEEblmmmPNS_14QueryStateBaseE");
width_impl!(1, w1, "_ZNK5realm5Array3getILm1EEElm", "_ZN5realm5Array3setILm1EEEvml", "_ZNK5realm5Array9get_chunkILm1EEEvmPl",
    "_ZNK5realm5Array11find_vtableINS_5EqualELm1EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_8NotEqualELm1EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_7GreaterELm1EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_4LessELm1EEEblmmmPNS_14QueryStateBaseE");
width_impl!(2, w2, "_ZNK5realm5Array3getILm2EEElm", "_ZN5realm5Array3setILm2EEEvml", "_ZNK5realm5Array9get_chunkILm2EEEvmPl",
    "_ZNK5realm5Array11find_vtableINS_5EqualELm2EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_8NotEqualELm2EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_7GreaterELm2EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_4LessELm2EEEblmmmPNS_14QueryStateBaseE");
width_impl!(4, w4, "_ZNK5realm5Array3getILm4EEElm", "_ZN5realm5Array3setILm4EEEvml", "_ZNK5realm5Array9get_chunkILm4EEEvmPl",
    "_ZNK5realm5Array11find_vtableINS_5EqualELm4EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_8NotEqualELm4EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_7GreaterELm4EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_4LessELm4EEEblmmmPNS_14QueryStateBaseE");
width_impl!(8, w8, "_ZNK5realm5Array3getILm8EEElm", "_ZN5realm5Array3setILm8EEEvml", "_ZNK5realm5Array9get_chunkILm8EEEvmPl",
    "_ZNK5realm5Array11find_vtableINS_5EqualELm8EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_8NotEqualELm8EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_7GreaterELm8EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_4LessELm8EEEblmmmPNS_14QueryStateBaseE");
width_impl!(16, w16, "_ZNK5realm5Array3getILm16EEElm", "_ZN5realm5Array3setILm16EEEvml", "_ZNK5realm5Array9get_chunkILm16EEEvmPl",
    "_ZNK5realm5Array11find_vtableINS_5EqualELm16EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_8NotEqualELm16EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_7GreaterELm16EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_4LessELm16EEEblmmmPNS_14QueryStateBaseE");
width_impl!(32, w32, "_ZNK5realm5Array3getILm32EEElm", "_ZN5realm5Array3setILm32EEEvml", "_ZNK5realm5Array9get_chunkILm32EEEvmPl",
    "_ZNK5realm5Array11find_vtableINS_5EqualELm32EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_8NotEqualELm32EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_7GreaterELm32EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_4LessELm32EEEblmmmPNS_14QueryStateBaseE");
width_impl!(64, w64, "_ZNK5realm5Array3getILm64EEElm", "_ZN5realm5Array3setILm64EEEvml", "_ZNK5realm5Array9get_chunkILm64EEEvmPl",
    "_ZNK5realm5Array11find_vtableINS_5EqualELm64EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_8NotEqualELm64EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_7GreaterELm64EEEblmmmPNS_14QueryStateBaseE",
    "_ZNK5realm5Array11find_vtableINS_4LessELm64EEEblmmmPNS_14QueryStateBaseE");

#[inline]
fn vtable_for_width(width: usize) -> &'static ArrayVTable {
    match width {
        0 => &w0::VTABLE,
        1 => &w1::VTABLE,
        2 => &w2::VTABLE,
        4 => &w4::VTABLE,
        8 => &w8::VTABLE,
        16 => &w16::VTABLE,
        32 => &w32::VTABLE,
        _ => &w64::VTABLE,
    }
}

// --- Array members ----------------------------------------------------------

/// `static size_t Array::bit_width(int64_t)`
#[export_name = "_ZN5realm5Array9bit_widthEl"]
pub extern "C" fn bit_width(v: i64) -> usize {
    if (v as u64 >> 4) == 0 {
        const BITS: [usize; 16] = [0, 1, 2, 2, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4, 4];
        return BITS[v as usize];
    }
    // Flip all bits if bit 63 is set (it is then always zero).
    let v = if v < 0 { !v } else { v } as u64;
    if v >> 31 != 0 {
        64
    } else if v >> 15 != 0 {
        32
    } else if v >> 7 != 0 {
        16
    } else {
        8
    }
}

/// `void Array::update_width_cache_from_header() noexcept`
#[export_name = "_ZN5realm5Array30update_width_cache_from_headerEv"]
pub unsafe extern "C" fn update_width_cache_from_header(this: *mut u8) {
    let width = get_width_from_header(m_data(this).sub(HEADER_SIZE));
    let (lbound, ubound) = bounds_for_width(width);
    *fld::<i64>(this, L::Array_m_lbound) = lbound;
    *fld::<i64>(this, L::Array_m_ubound) = ubound;
    *fld::<u8>(this, L::Array_m_width) = width as u8;
    let vt = vtable_for_width(width);
    *fld::<*const ArrayVTable>(this, L::Array_m_vtable) = vt;
    *fld::<Pmf>(this, L::Array_m_getter) = vt.getter;
}

/// `void Array::init_from_mem(MemRef) noexcept`
#[export_name = "_ZN5realm5Array13init_from_memENS_6MemRefE"]
pub unsafe extern "C" fn init_from_mem(this: *mut u8, mem: MemRef) {
    // Node::init_from_mem
    let header = mem.addr;
    *fld::<usize>(this, L::Array_m_ref) = mem.r#ref;
    *fld::<*mut u8>(this, L::Array_m_data) = header.add(HEADER_SIZE);
    *fld::<usize>(this, L::Array_m_size) = crate::abi::array::get_size_from_header(header);
    let b4 = *header.add(4);
    *fld::<bool>(this, L::Array_m_is_inner_bptree_node) = b4 & 0x80 != 0;
    *fld::<bool>(this, L::Array_m_has_refs) = b4 & 0x40 != 0;
    *fld::<bool>(this, L::Array_m_context_flag) = b4 & 0x20 != 0;
    update_width_cache_from_header(this);
}

/// `void Array::set_type(Type)`
#[export_name = "_ZN5realm5Array8set_typeENS_10NodeHeader4TypeE"]
pub unsafe extern "C-unwind" fn set_type(this: *mut u8, r#type: i32) {
    copy_on_write(this);
    let (inner, has_refs) = match r#type {
        TYPE_INNER_BPTREE_NODE => (true, true),
        TYPE_HAS_REFS => (false, true),
        _ => (false, false),
    };
    *fld::<bool>(this, L::Array_m_is_inner_bptree_node) = inner;
    *fld::<bool>(this, L::Array_m_has_refs) = has_refs;
    let h = m_data(this).sub(HEADER_SIZE);
    *h.add(4) = ((*h.add(4) as i32 & !0x80) | ((inner as i32) << 7)) as u8;
    *h.add(4) = ((*h.add(4) as i32 & !0x40) | ((has_refs as i32) << 6)) as u8;
}

/// `void Array::destroy_children(size_t offset) noexcept`
#[export_name = "_ZN5realm5Array16destroy_childrenEm"]
pub unsafe extern "C" fn destroy_children(this: *mut u8, offset: usize) {
    let mut i = offset;
    while i != m_size(this) {
        let value = get(this, i);
        i += 1;
        // Null refs are empty subtrees; an odd value is not a ref.
        if value == 0 || (value & 1) != 0 {
            continue;
        }
        crate::abi::array::destroy_deep_ref(value as usize, m_alloc(this));
    }
}

/// `ref_type Array::do_write_shallow(_impl::ArrayWriterBase&) const`
#[export_name = "_ZNK5realm5Array16do_write_shallowERNS_5_impl15ArrayWriterBaseE"]
pub unsafe extern "C-unwind" fn do_write_shallow(this: *const u8, out: *mut u8) -> usize {
    let header = m_data(this).sub(HEADER_SIZE);
    let byte_size = get_byte_size(this);
    let dummy_checksum: u32 = 0x4141_4141; // "AAAA"
    let vptr = *(out as *const *const u8);
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, u32) -> usize =
        core::mem::transmute(*(vptr.add(L::ArrayWriterBase_write_array_VSLOT) as *const *const u8));
    f(out, header, byte_size, dummy_checksum)
}

/// `static ref_type Array::write(ref_type, Allocator&, ArrayWriterBase&, bool)` (inline)
pub(crate) unsafe fn write_ref(r#ref: usize, alloc: *const u8, out: *mut u8, only_if_modified: bool) -> usize {
    if only_if_modified && alloc_is_read_only(alloc, r#ref) {
        return r#ref;
    }
    let mut array = stack_array(alloc);
    let a = array.ptr();
    a.init_from_ref(r#ref);
    if !m_has_refs(a.0) {
        return do_write_shallow(a.0, out);
    }
    do_write_deep(a.0, out, (only_if_modified) as u32)
}

/// `ref_type Array::do_write_deep(_impl::ArrayWriterBase&, bool) const`
#[export_name = "_ZNK5realm5Array13do_write_deepERNS_5_impl15ArrayWriterBaseEb"]
pub unsafe extern "C-unwind" fn do_write_deep(this: *const u8, out: *mut u8, only_if_modified: u32) -> usize {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let only_if_modified: bool = only_if_modified as u8 != 0;
    // Temp array for the updated refs, on the default (malloc) allocator.
    let mut new_array = stack_array(crate::alloc::get_default());
    let na = new_array.ptr();
    let r#type = if *fld::<bool>(this, L::Array_m_is_inner_bptree_node) {
        TYPE_INNER_BPTREE_NODE
    } else {
        TYPE_HAS_REFS
    };
    let mem = create(r#type, (*fld::<bool>(this, L::Array_m_context_flag)) as u32, L::NodeHeader_wtype_Bits, 0, 0, na.alloc_ptr());
    init_from_mem(na.0, mem);

    // First write out all sub-arrays.
    let n = m_size(this);
    for i in 0..n {
        let mut value = get(this, i);
        let is_ref = value != 0 && (value & 1) == 0;
        if is_ref {
            let new_subref = write_ref(value as usize, m_alloc(this), out, only_if_modified);
            value = new_subref as i64;
        }
        insert(na.0, m_size(na.0), value);
    }

    let new_ref = do_write_shallow(na.0, out);
    // ShallowArrayDestroyGuard: free the temporary.
    na.destroy();
    new_ref
}

/// `void Array::move(size_t begin, size_t end, size_t dest_begin)`
#[export_name = "_ZN5realm5Array4moveEmmm"]
pub unsafe extern "C-unwind" fn move_range(this: *mut u8, begin: usize, end: usize, mut dest_begin: usize) {
    copy_on_write(this);

    let mut bits_per_elem = m_width(this);
    let header = m_data(this).sub(HEADER_SIZE);
    if get_wtype_from_header(header) == L::NodeHeader_wtype_Multiply {
        bits_per_elem *= 8;
    }

    if bits_per_elem < 8 {
        let getter = m_getter(this);
        for i in begin..end {
            let v = pmf_get(getter, this, i);
            pmf_set(vt_setter(this), this, dest_begin, v);
            dest_begin += 1;
        }
        return;
    }

    let bytes_per_elem = bits_per_elem / 8;
    let data = m_data(this);
    let begin_2 = data.add(begin * bytes_per_elem);
    let end_2 = data.add(end * bytes_per_elem);
    let dest_begin_2 = data.add(dest_begin * bytes_per_elem);
    // realm::safe_copy_n: std::copy, or std::copy_backward when the ranges
    // overlap with dest after source. memmove gives the same bytes.
    core::ptr::copy(begin_2, dest_begin_2, end_2.offset_from(begin_2) as usize);
}

/// `void Array::move(Array& dst, size_t ndx)`
#[export_name = "_ZN5realm5Array4moveERS0_m"]
pub unsafe extern "C-unwind" fn move_to(this: *mut u8, dst: *mut u8, ndx: usize) {
    let mut dest_begin = m_size(dst);
    let nb_to_move = m_size(this) - ndx;
    copy_on_write(dst);
    ensure_minimum_width(dst, m_ubound(this));
    alloc(dst, m_size(dst) + nb_to_move, m_width(dst));

    let getter = m_getter(this);
    let setter = vt_setter(dst);
    let sz = m_size(this);
    for i in ndx..sz {
        let v = pmf_get(getter, this, i);
        pmf_set(setter, dst, dest_begin, v);
        dest_begin += 1;
    }

    truncate(this, ndx);
}

/// `void Array::set(size_t ndx, int64_t value)`
#[export_name = "_ZN5realm5Array3setEml"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: i64) {
    if pmf_get((*m_vtable(this)).getter, this, ndx) == value {
        return;
    }
    copy_on_write(this);
    ensure_minimum_width(this, value);
    pmf_set(vt_setter(this), this, ndx, value);
}

/// `void Array::set_as_ref(size_t ndx, ref_type ref)`
#[export_name = "_ZN5realm5Array10set_as_refEmm"]
pub unsafe extern "C-unwind" fn set_as_ref(this: *mut u8, ndx: usize, r#ref: usize) {
    set(this, ndx, r#ref as i64);
}

/// `size_t Array::blob_size() const noexcept`
#[export_name = "_ZNK5realm5Array9blob_sizeEv"]
pub unsafe extern "C" fn blob_size(this: *const u8) -> usize {
    if *fld::<bool>(this, L::Array_m_context_flag) {
        let mut total_size = 0usize;
        for i in 0..m_size(this) {
            let header = translate(m_alloc(this), get(this, i) as usize);
            total_size += crate::abi::array::get_size_from_header(header);
        }
        total_size
    } else {
        m_size(this)
    }
}

/// `void Array::insert(size_t ndx, int_fast64_t value)`
#[export_name = "_ZN5realm5Array6insertEml"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: i64) {
    let old_width = m_width(this);
    let old_size = m_size(this);
    let old_getter = m_getter(this); // before a possible width expansion

    let do_expand = value < m_lbound(this) || value > m_ubound(this);
    if do_expand {
        let width = bit_width(value);
        alloc(this, m_size(this) + 1, width);
    } else {
        alloc(this, m_size(this) + 1, m_width(this));
    }

    // Move the values above the insertion point (expanding them if needed).
    if do_expand || old_width < 8 {
        let mut i = old_size;
        while i > ndx {
            i -= 1;
            let v = pmf_get(old_getter, this, i);
            pmf_set(vt_setter(this), this, i + 1, v);
        }
    } else if ndx != old_size {
        // Byte-sized and not expanding: copy_backward.
        let w = match old_width {
            64 => 8,
            32 => 4,
            16 => 2,
            _ => 1,
        };
        // `std::copy_backward(src_begin, src_end, dst_end)`: a range with
        // `ndx > old_size` is negative and copies nothing. ArrayMixed's keys
        // array is only grown up to the last keyed row (`set_key`), so
        // `ArrayMixed::insert` reaches this with `ndx` past its end.
        if ndx < old_size {
            let data = m_data(this);
            let src_begin = data.add(ndx * w);
            let len = (old_size - ndx) * w;
            core::ptr::copy(src_begin, src_begin.add(w), len);
        }
    }

    // Insert the new value.
    pmf_set(vt_setter(this), this, ndx, value);

    // Expand the values below the insertion point.
    if do_expand {
        let mut i = ndx;
        while i != 0 {
            i -= 1;
            let v = pmf_get(old_getter, this, i);
            pmf_set(vt_setter(this), this, i, v);
        }
    }
}

/// `void Array::truncate(size_t new_size)`
#[export_name = "_ZN5realm5Array8truncateEm"]
pub unsafe extern "C-unwind" fn truncate(this: *mut u8, new_size: usize) {
    if new_size == m_size(this) {
        return;
    }
    copy_on_write(this);
    *fld::<usize>(this, L::Array_m_size) = new_size;
    set_header_size(this, new_size);
    // A fully cleared array drops back to width 0.
    if new_size == 0 {
        set_width_in_header(0, m_data(this).sub(HEADER_SIZE));
        update_width_cache_from_header(this);
    }
}

/// `void Array::truncate_and_destroy_children(size_t new_size)`
#[export_name = "_ZN5realm5Array29truncate_and_destroy_childrenEm"]
pub unsafe extern "C-unwind" fn truncate_and_destroy_children(this: *mut u8, new_size: usize) {
    if new_size == m_size(this) {
        return;
    }
    copy_on_write(this);
    if m_has_refs(this) {
        destroy_children(this, new_size);
    }
    *fld::<usize>(this, L::Array_m_size) = new_size;
    set_header_size(this, new_size);
    if new_size == 0 {
        set_width_in_header(0, m_data(this).sub(HEADER_SIZE));
        update_width_cache_from_header(this);
    }
}

/// `void Array::do_ensure_minimum_width(int_fast64_t value)`
#[export_name = "_ZN5realm5Array23do_ensure_minimum_widthEl"]
pub unsafe extern "C-unwind" fn do_ensure_minimum_width(this: *mut u8, value: i64) {
    let width = bit_width(value);
    let old_getter = m_getter(this); // before the width expansion
    alloc(this, m_size(this), width);
    let mut i = m_size(this);
    while i != 0 {
        i -= 1;
        let v = pmf_get(old_getter, this, i);
        pmf_set(vt_setter(this), this, i, v);
    }
}

/// `int64_t Array::sum(size_t start, size_t end) const`. The C++ sums in
/// SSE lanes and popcounts; the result is the same wrapping sum.
#[export_name = "_ZNK5realm5Array3sumEmm"]
pub unsafe extern "C" fn sum(this: *const u8, start: usize, mut end: usize) -> i64 {
    if end == NOT_FOUND {
        end = m_size(this);
    }
    let w = m_width(this);
    if w == 0 || start == end {
        return 0;
    }
    let data = m_data(this);
    let mut s = 0i64;
    for i in start..end {
        s = s.wrapping_add(get_direct_w(data, w, i));
    }
    s
}

/// `size_t Array::count(int64_t value) const noexcept`
#[export_name = "_ZNK5realm5Array5countEl"]
pub unsafe extern "C" fn count(this: *const u8, value: i64) -> usize {
    let size = m_size(this);
    if m_width(this) == 0 {
        return if value == 0 { size } else { 0 };
    }
    let mut n = 0;
    for i in 0..size {
        if get(this, i) == value {
            n += 1;
        }
    }
    n
}

/// `static size_t Array::calc_aligned_byte_size(size_t size, int width)`
#[export_name = "_ZN5realm5Array22calc_aligned_byte_sizeEmi"]
pub unsafe extern "C-unwind" fn calc_aligned_byte_size(size: usize, width: i32) -> usize {
    let max_2 = usize::MAX & !7usize; // room for upwards 8-byte alignment
    let (overflow, byte_size) = if width < 8 {
        let elems_per_byte = 8 / width as usize;
        let mut byte_size_0 = size / elems_per_byte;
        if size % elems_per_byte != 0 {
            byte_size_0 += 1;
        }
        (byte_size_0 > max_2 - HEADER_SIZE, HEADER_SIZE.wrapping_add(byte_size_0))
    } else {
        let bytes_per_elem = width as usize / 8;
        (
            size > (max_2 - HEADER_SIZE) / bytes_per_elem,
            HEADER_SIZE.wrapping_add(size.wrapping_mul(bytes_per_elem)),
        )
    };
    if overflow {
        let pe = crate::cxx::PendingException::new(16);
        let e = pe.ptr();
        overflow_error_ctor(e, c"Byte size overflow".as_ptr().cast());
        pe.throw(&raw const TYPEINFO_OVERFLOW_ERROR, overflow_error_dtor);
    }
    ((byte_size - 1) | 7) + 1
}

/// `static MemRef Array::clone(MemRef, Allocator& alloc, Allocator& target_alloc)`
#[export_name = "_ZN5realm5Array5cloneENS_6MemRefERNS_9AllocatorES3_"]
pub unsafe extern "C-unwind" fn clone(mem: MemRef, alloc: *const u8, target_alloc: *const u8) -> MemRef {
    let header = mem.addr;
    if !get_hasrefs_from_header(header) {
        // No subarrays: a byte-for-byte copy.
        let size = crate::alloc::get_byte_size_from_header(header);
        let clone_mem = allocator_alloc(target_alloc, size);
        let clone_header = clone_mem.addr;
        core::ptr::copy_nonoverlapping(header, clone_header, size);
        set_capacity_in_header(size, clone_header);
        return clone_mem;
    }

    let mut array = stack_array(alloc);
    let a = array.ptr();
    init_from_mem(a.0, mem);

    // New empty array of refs.
    let mut new_array = stack_array(target_alloc);
    let na = new_array.ptr();
    let b4 = *header.add(4);
    let r#type = if b4 & 0x80 != 0 {
        TYPE_INNER_BPTREE_NODE
    } else if b4 & 0x40 != 0 {
        TYPE_HAS_REFS
    } else {
        TYPE_NORMAL
    };
    let context_flag = b4 & 0x20 != 0;
    let m = create(r#type, (context_flag) as u32, L::NodeHeader_wtype_Bits, 0, 0, target_alloc);
    init_from_mem(na.0, m);

    let n = m_size(a.0);
    for i in 0..n {
        let mut value = get(a.0, i);
        // Null refs are empty subtrees; an odd value is not a ref.
        let is_subarray = value != 0 && (value & 1) == 0;
        if !is_subarray {
            insert(na.0, m_size(na.0), value);
            continue;
        }
        let r#ref = value as usize;
        let sub = MemRef { addr: translate(alloc, r#ref), r#ref };
        let new_mem = clone(sub, alloc, target_alloc);
        value = new_mem.r#ref as i64;
        insert(na.0, m_size(na.0), value);
    }

    na.get_mem()
}

/// `static MemRef Array::create(Type, bool context_flag, WidthType, size_t
/// size, int_fast64_t value, Allocator&)`
#[export_name = "_ZN5realm5Array6createENS_10NodeHeader4TypeEbNS1_9WidthTypeEmlRNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn create(
    r#type: i32,
    context_flag: u32,
    width_type: i32,
    size: usize,
    value: i64,
    alloc: *const u8,
) -> MemRef {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let context_flag: bool = context_flag as u8 != 0;
    let (inner, has_refs) = match r#type {
        TYPE_INNER_BPTREE_NODE => (true, true),
        TYPE_HAS_REFS => (false, true),
        _ => (false, false),
    };

    let mut width = 0i32;
    let mut byte_size_0 = HEADER_SIZE;
    if value != 0 {
        width = bit_width(value) as i32;
        byte_size_0 = calc_aligned_byte_size(size, width);
    }
    let byte_size = byte_size_0.max(L::Array_initial_capacity);
    let mem = allocator_alloc(alloc, byte_size);
    let header = mem.addr;

    init_header(header, inner, has_refs, context_flag, width_type, width, size, byte_size);

    if value != 0 {
        let data = header.add(HEADER_SIZE);
        for i in 0..size {
            set_direct_w(data, width as usize, i, value);
        }
    }
    mem
}

/// `static int_fast64_t Array::get(const char* header, size_t ndx) noexcept`
#[export_name = "_ZN5realm5Array3getEPKcm"]
pub unsafe extern "C" fn get_from_header(header: *const u8, ndx: usize) -> i64 {
    get_direct_w(header.add(HEADER_SIZE), get_width_from_header(header), ndx)
}

#[repr(C)]
pub struct PairI64(i64, i64);

/// `static std::pair<int64_t, int64_t> Array::get_two(const char* header, size_t ndx) noexcept`
#[export_name = "_ZN5realm5Array7get_twoEPKcm"]
pub unsafe extern "C" fn get_two(header: *const u8, ndx: usize) -> PairI64 {
    let data = header.add(HEADER_SIZE);
    let w = get_width_from_header(header);
    PairI64(get_direct_w(data, w, ndx), get_direct_w(data, w, ndx + 1))
}

/// `lower_bound<width>` / `upper_bound<width>` (array_direct.hpp): a binary
/// search whose shrinking is independent of the comparisons. The C++ unrolls
/// the loop three times; each step is the same, and on unsorted data the
/// probe sequence (so the result) is the same as here.
#[inline]
unsafe fn bound(this: *const u8, value: i64, upper: bool) -> usize {
    let data = m_data(this);
    let w = m_width(this);
    let mut size = m_size(this);
    let mut low = 0usize;
    while size > 0 {
        let half = size / 2;
        let other_half = size - half;
        let probe = low + half;
        let other_low = low + other_half;
        let v = get_direct_w(data, w, probe);
        size = half;
        let go_up = if upper { value >= v } else { v < value };
        low = if go_up { other_low } else { low };
    }
    low
}

/// `size_t Array::lower_bound_int(int64_t) const noexcept`
#[export_name = "_ZNK5realm5Array15lower_bound_intEl"]
pub unsafe extern "C" fn lower_bound_int(this: *const u8, value: i64) -> usize {
    bound(this, value, false)
}

/// `size_t Array::upper_bound_int(int64_t) const noexcept`
#[export_name = "_ZNK5realm5Array15upper_bound_intEl"]
pub unsafe extern "C" fn upper_bound_int(this: *const u8, value: i64) -> usize {
    bound(this, value, true)
}

/// `size_t Array::find_first(int64_t value, size_t start, size_t end) const`
/// → `find_first<Equal>`
#[export_name = "_ZNK5realm5Array10find_firstElmm"]
pub unsafe extern "C" fn find_first(this: *const u8, value: i64, start: usize, end: usize) -> usize {
    if end.wrapping_sub(start) == 1 {
        return if get(this, start) == value { start } else { NOT_FOUND };
    }
    let mut state = QueryStateFindFirstRepr {
        vptr: rtti::QUERY_STATE_FIND_FIRST_VTABLE.as_ptr().wrapping_add(2).cast(),
        m_minmax_key: -1,
        m_key_offset: 0,
        m_key_values: core::ptr::null(),
        m_match_count: 0,
        m_limit: 1,
        m_source_column: core::ptr::null_mut(),
        m_state: NOT_FOUND,
    };
    let finder = (*m_vtable(this)).finder[COND_EQUAL];
    let f: unsafe extern "C" fn(*const u8, i64, usize, usize, usize, *mut QueryStateFindFirstRepr) -> bool =
        core::mem::transmute(finder.ptr);
    f(this.offset(finder.adj), value, start, end, 0, &mut state);
    state.m_state
}

/// `void Array::verify() const`: debug-only checks, empty in this build.
#[export_name = "_ZNK5realm5Array6verifyEv"]
pub extern "C" fn verify(_this: *const u8) {}

/// `void Array::_mem_usage(size_t&) const noexcept`
#[export_name = "_ZNK5realm5Array10_mem_usageERm"]
pub unsafe extern "C" fn mem_usage(this: *const u8, mem: *mut usize) {
    *mem += get_byte_size(this);
    if m_has_refs(this) {
        for i in 0..m_size(this) {
            let val = get(this, i);
            if val != 0 && (val & 1) == 0 {
                let mut sub = stack_array(m_alloc(this));
                let s = sub.ptr();
                s.init_from_ref(val as usize);
                mem_usage(s.0, mem);
            }
        }
    }
}

// --- QueryState ---------------------------------------------------------------

#[repr(C)]
struct QueryStateFindFirstRepr {
    vptr: *const u8,
    m_minmax_key: i64,
    m_key_offset: u64,
    m_key_values: *const u8,
    m_match_count: usize,
    m_limit: usize,
    m_source_column: *mut u8,
    m_state: usize,
}
const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<QueryStateFindFirstRepr>() == L::QueryStateFindFirst_SIZE);
    assert!(offset_of!(QueryStateFindFirstRepr, m_minmax_key) == L::QueryStateFindFirst_m_minmax_key);
    assert!(offset_of!(QueryStateFindFirstRepr, m_key_offset) == L::QueryStateFindFirst_m_key_offset);
    assert!(offset_of!(QueryStateFindFirstRepr, m_key_values) == L::QueryStateFindFirst_m_key_values);
    assert!(offset_of!(QueryStateFindFirstRepr, m_match_count) == L::QueryStateFindFirst_m_match_count);
    assert!(offset_of!(QueryStateFindFirstRepr, m_limit) == L::QueryStateFindFirst_m_limit);
    assert!(offset_of!(QueryStateFindFirstRepr, m_source_column) == L::QueryStateFindFirst_m_source_column);
    assert!(offset_of!(QueryStateFindFirstRepr, m_state) == L::QueryStateFindFirst_m_state);
};

#[inline]
unsafe fn qs_bump(this: *mut u8) -> (usize, usize) {
    let mc = fld::<usize>(this, L::QueryStateFindFirst_m_match_count);
    *mc += 1;
    (*mc, *fld::<usize>(this, L::QueryStateFindFirst_m_limit))
}

/// `void QueryStateBase::dyncast()`
#[export_name = "_ZN5realm14QueryStateBase7dyncastEv"]
pub extern "C" fn query_state_base_dyncast(_this: *mut u8) {}

/// `virtual bool QueryStateBase::match_pattern(size_t, uint64_t) { return false; }`
/// (COMDAT; array.o is the first archive member that offers it).
#[export_name = "_ZN5realm14QueryStateBase13match_patternEmm"]
pub extern "C" fn query_state_base_match_pattern(_this: *mut u8, _i: usize, _p: u64) -> bool {
    false
}

/// `bool QueryStateCount::match(size_t) noexcept` (and the `Mixed` overload,
/// whose by-value `Mixed` is on the stack and unused)
#[export_name = "_ZN5realm15QueryStateCount5matchEm"]
pub unsafe extern "C" fn query_state_count_match(this: *mut u8, _index: usize) -> bool {
    let (mc, limit) = qs_bump(this);
    limit > mc
}
#[export_name = "_ZN5realm15QueryStateCount5matchEmNS_5MixedE"]
pub unsafe extern "C" fn query_state_count_match_mixed(this: *mut u8, _index: usize) -> bool {
    let (mc, limit) = qs_bump(this);
    limit > mc
}

/// `bool QueryStateFindFirst::match(size_t) noexcept` (and the `Mixed` overload)
#[export_name = "_ZN5realm19QueryStateFindFirst5matchEm"]
pub unsafe extern "C" fn query_state_find_first_match(this: *mut u8, index: usize) -> bool {
    qs_bump(this);
    *fld::<usize>(this, L::QueryStateFindFirst_m_state) = index;
    false
}
#[export_name = "_ZN5realm19QueryStateFindFirst5matchEmNS_5MixedE"]
pub unsafe extern "C" fn query_state_find_first_match_mixed(this: *mut u8, index: usize) -> bool {
    qs_bump(this);
    *fld::<usize>(this, L::QueryStateFindFirst_m_state) = index;
    false
}

/// `std::vector<ObjKey>::push_back` (libstdc++): grow to `size + max(size, 1)`.
unsafe fn vector_objkey_push_back(v: *mut u8, key: i64) {
    let begin = fld::<*mut i64>(v, 0);
    let end = fld::<*mut i64>(v, 8);
    let cap = fld::<*mut i64>(v, 16);
    if *end != *cap {
        **end = key;
        *end = (*end).add(1);
        return;
    }
    let size = (*end).offset_from(*begin) as usize;
    let len = size + size.max(1);
    let new_begin = operator_new(len * 8) as *mut i64;
    *new_begin.add(size) = key;
    if size > 0 {
        core::ptr::copy_nonoverlapping(*begin, new_begin, size);
    }
    if !(*begin).is_null() {
        operator_delete(*begin as *mut u8, ((*cap).offset_from(*begin) as usize) * 8);
    }
    *begin = new_begin;
    *end = new_begin.add(size + 1);
    *cap = new_begin.add(len);
}

#[inline]
unsafe fn find_all_key(this: *mut u8, index: usize) -> i64 {
    let key_values = *fld::<*const u8>(this, L::QueryStateFindFirst_m_key_values);
    let key_offset = *fld::<u64>(this, L::QueryStateFindFirst_m_key_offset);
    let base = if key_values.is_null() { index as u64 } else { array_unsigned_get(key_values, index) };
    base.wrapping_add(key_offset) as i64
}

/// `bool QueryStateFindAll<std::vector<ObjKey>>::match(size_t) noexcept`
#[export_name = "_ZN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEE5matchEm"]
pub unsafe extern "C" fn query_state_find_all_vec_match(this: *mut u8, index: usize) -> bool {
    let (mc, limit) = qs_bump(this);
    let key = find_all_key(this, index);
    vector_objkey_push_back(*fld::<*mut u8>(this, L::QueryStateFindAllVec_m_keys), key);
    limit > mc
}
#[export_name = "_ZN5realm17QueryStateFindAllISt6vectorINS_6ObjKeyESaIS2_EEE5matchEmNS_5MixedE"]
pub unsafe extern "C" fn query_state_find_all_vec_match_mixed(this: *mut u8, index: usize) -> bool {
    query_state_find_all_vec_match(this, index)
}

/// `bool QueryStateFindAll<IntegerColumn>::match(size_t) noexcept`
#[export_name = "_ZN5realm17QueryStateFindAllINS_13IntegerColumnEE5matchEm"]
pub unsafe extern "C-unwind" fn query_state_find_all_col_match(this: *mut u8, index: usize) -> bool {
    let (mc, limit) = qs_bump(this);
    crate::array_blobs_big::integer_column_add(*fld::<*mut u8>(this, L::QueryStateFindAllCol_m_keys), index as i64);
    limit > mc
}
#[export_name = "_ZN5realm17QueryStateFindAllINS_13IntegerColumnEE5matchEmNS_5MixedE"]
pub unsafe extern "C-unwind" fn query_state_find_all_col_match_mixed(this: *mut u8, index: usize) -> bool {
    query_state_find_all_col_match(this, index)
}

/// `QueryStateCount` / `QueryStateFindFirst` destructors: trivial; D0 deletes.
#[export_name = "_ZN5realm15QueryStateCountD1Ev"]
pub extern "C" fn query_state_count_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm15QueryStateCountD2Ev"]
pub extern "C" fn query_state_count_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm15QueryStateCountD0Ev"]
pub unsafe extern "C" fn query_state_count_d0(this: *mut u8) {
    operator_delete(this, L::QueryStateCount_SIZE);
}
#[export_name = "_ZN5realm19QueryStateFindFirstD1Ev"]
pub extern "C" fn query_state_find_first_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm19QueryStateFindFirstD2Ev"]
pub extern "C" fn query_state_find_first_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm19QueryStateFindFirstD0Ev"]
pub unsafe extern "C" fn query_state_find_first_d0(this: *mut u8) {
    operator_delete(this, L::QueryStateFindFirst_SIZE);
}

pub(crate) mod rtti {
    #[repr(transparent)]
    pub struct Slot(pub *const u8);
    unsafe impl Sync for Slot {}

    extern "C" {
        #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
        static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
        static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "__cxa_pure_virtual"]
        fn cxa_pure_virtual();
    }

    macro_rules! f {
        ($e:expr) => {
            Slot($e as *const u8)
        };
    }
    const NULL: Slot = Slot(core::ptr::null());
    const PURE: Slot = Slot(cxa_pure_virtual as *const u8);

    #[export_name = "_ZTSN5realm14QueryStateBaseE"]
    pub static TS_QUERY_STATE_BASE: [u8; 25] = *b"N5realm14QueryStateBaseE\0";
    #[export_name = "_ZTSN5realm15QueryStateCountE"]
    pub static TS_QUERY_STATE_COUNT: [u8; 26] = *b"N5realm15QueryStateCountE\0";
    #[export_name = "_ZTSN5realm19QueryStateFindFirstE"]
    pub static TS_QUERY_STATE_FIND_FIRST: [u8; 30] = *b"N5realm19QueryStateFindFirstE\0";

    #[export_name = "_ZTIN5realm14QueryStateBaseE"]
    pub static TI_QUERY_STATE_BASE: [Slot; 2] = [
        Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_QUERY_STATE_BASE.as_ptr()),
    ];
    #[export_name = "_ZTIN5realm15QueryStateCountE"]
    pub static TI_QUERY_STATE_COUNT: [Slot; 3] = [
        Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_QUERY_STATE_COUNT.as_ptr()),
        Slot(TI_QUERY_STATE_BASE.as_ptr().cast()),
    ];
    #[export_name = "_ZTIN5realm19QueryStateFindFirstE"]
    pub static TI_QUERY_STATE_FIND_FIRST: [Slot; 3] = [
        Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_QUERY_STATE_FIND_FIRST.as_ptr()),
        Slot(TI_QUERY_STATE_BASE.as_ptr().cast()),
    ];

    // Slots: D1, D0, match(size_t, Mixed), match(size_t), match_pattern,
    // dyncast. The abstract base's destructor slots are zero in the C++ too.
    #[export_name = "_ZTVN5realm14QueryStateBaseE"]
    pub static QUERY_STATE_BASE_VTABLE: [Slot; 8] = [
        NULL,
        Slot(TI_QUERY_STATE_BASE.as_ptr().cast()),
        NULL,
        NULL,
        PURE,
        PURE,
        f!(super::query_state_base_match_pattern),
        f!(super::query_state_base_dyncast),
    ];
    #[export_name = "_ZTVN5realm15QueryStateCountE"]
    pub static QUERY_STATE_COUNT_VTABLE: [Slot; 8] = [
        NULL,
        Slot(TI_QUERY_STATE_COUNT.as_ptr().cast()),
        f!(super::query_state_count_d1),
        f!(super::query_state_count_d0),
        f!(super::query_state_count_match_mixed),
        f!(super::query_state_count_match),
        f!(super::query_state_base_match_pattern),
        f!(super::query_state_base_dyncast),
    ];
    #[export_name = "_ZTVN5realm19QueryStateFindFirstE"]
    pub static QUERY_STATE_FIND_FIRST_VTABLE: [Slot; 8] = [
        NULL,
        Slot(TI_QUERY_STATE_FIND_FIRST.as_ptr().cast()),
        f!(super::query_state_find_first_d1),
        f!(super::query_state_find_first_d0),
        f!(super::query_state_find_first_match_mixed),
        f!(super::query_state_find_first_match),
        f!(super::query_state_base_match_pattern),
        f!(super::query_state_base_dyncast),
    ];

    const _: () = {
        assert!(crate::abi::layout::QueryStateBase_match_mixed_VSLOT == 16);
        assert!(crate::abi::layout::QueryStateBase_match_VSLOT == 24);
    };
}
