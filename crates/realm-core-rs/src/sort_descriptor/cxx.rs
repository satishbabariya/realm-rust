//! `ExtendedColumnKey` and `std::vector<bool>` of C++ layout, which the parser nodes and the link chains
//! of query expressions still use: copying, destroying and describing a column key, growing a vector of
//! them, and `vector<bool>::push_back`. Every vector grows with libstdc++'s `size + max(size, n)` rule.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

#![allow(clashing_extern_declarations)]

use crate::abi::layout as L;
use crate::cxx::{operator_new, CxxObj};
use crate::serializer::{s_append, s_bytes};
use crate::table_ref::{TableRefRepr};
use crate::to_string::{
    destroy_stringstream, stringstream_ctor, stringstream_str, STRINGSTREAM_WORDS,
};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use crate::collection_parent::ostream_path_element as ostream_insert_path_element;
use crate::serializer::get_column_name as state_get_column_name_raw;
use crate::to_string::format as util_format;

const ECK: usize = L::ExtendedColumnKey_SIZE;
const PE_OFF: usize = L::ExtendedColumnKey_m_index;
const PE_TYPE: usize = L::PathElement_m_type;
const PE_KEY: i32 = L::PathElement_Type_key;
const PE_ALL: i32 = L::PathElement_Type_all;
const STR_WORDS: usize = L::StdString_SIZE / 8;

const _: () = assert!(L::ExtendedColumnKey_SIZE == 48 && L::PathElement_SIZE == 40);

// ---- std::vector helpers (libstdc++: start, finish, end_of_storage) ----

/// # Safety
/// `v` points to a live `std::vector`.
#[inline]
unsafe fn vbegin(v: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract.
    unsafe { *(v as *const *mut u8) }
}
/// # Safety
/// As for [`vbegin`].
#[inline]
unsafe fn vend(v: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract.
    unsafe { *(v.add(8) as *const *mut u8) }
}
/// # Safety
/// As for [`vbegin`].
#[inline]
unsafe fn vcap(v: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract.
    unsafe { *(v.add(16) as *const *mut u8) }
}
/// # Safety
/// `v` is writable for a `std::vector`; the pointers are those of its new buffer.
#[inline]
unsafe fn vset(v: *mut u8, b: *mut u8, e: *mut u8, c: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { v.cast::<[*mut u8; 3]>().write([b, e, c]) }
}
/// `~vector()` of trivially destructible elements.
///
/// # Safety
/// As for [`vbegin`]. The vector is not used again.
#[inline]
unsafe fn vfree(v: *mut u8) {
    // SAFETY: the caller's contract. The buffer has this size.
    unsafe {
        let b = vbegin(v);
        if !b.is_null() {
            operator_delete(b, vcap(v) as usize - b as usize);
        }
    }
}

/// `std::__throw_length_error(what)`. The text ends with a NUL.
#[cold]
pub(crate) fn throw_length_error(what: &'static [u8]) -> ! {
    extern "C-unwind" {
        #[link_name = "_ZSt20__throw_length_errorPKc"]
        fn throw_length_error_c(what: *const u8) -> !;
    }
    assert!(what.ends_with(b"\0"));
    // SAFETY: the text ends with a NUL.
    unsafe { throw_length_error_c(what.as_ptr()) }
}

/// `_M_check_len(1, ...)` for `_M_realloc_insert`: `size + max(size, 1)`, at most `max`.
fn grow_len(n: usize, max: usize) -> usize {
    if n >= max {
        throw_length_error(b"vector::_M_realloc_insert\0");
    }
    (n + n.max(1)).min(max)
}

// Thin adapters from this module's raw pointers to the ported Rust
// functions; each passes its arguments through unchanged.

/// # Safety
/// `ret` is uninitialised storage for a `std::string`; `state` is a valid
/// `SerialisationState` and `t`/`ver` a live table.
unsafe fn state_get_column_name(ret: *mut u8, state: *mut u8, t: *mut u8, ver: u64, col: i64) -> *mut u8 {
    // SAFETY: caller contract.
    unsafe { state_get_column_name_raw(ret, state, TableRefRepr { table: t, version: ver }, col) }
}


extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
}

extern "C-unwind" {
}

// ---- small helpers ----

#[inline]
fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.wrapping_add(off) as *mut T
}

/// # Safety
///
/// `v` points to a live `std::vector` whose elements are `elem` bytes.
#[inline]
unsafe fn vlen(v: *const u8, elem: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (vend(v) as usize - vbegin(v) as usize) / elem
    }
}

// ---- ColKey ----

// ---- Table / Obj ----

// ---- PathElement / ExtendedColumnKey / their vectors ----

/// # Safety
///
/// `pe` points to a live `PathElement`.
#[inline]
unsafe fn pe_type(pe: *const u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *fld::<i32>(pe, PE_TYPE)
    }
}

/// `PathElement(const PathElement&)`
///
/// # Safety
///
/// `dst` is uninitialized storage for a `PathElement`; `src` points to a live `PathElement`.
unsafe fn pe_copy(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t = pe_type(src);
        *fld::<i32>(dst, PE_TYPE) = t;
        if t == PE_KEY {
            std_string_from_bytes(dst, s_bytes(src));
        } else {
            *fld::<i64>(dst, L::PathElement_int_val) = *fld::<i64>(src, L::PathElement_int_val);
        }
    }
}

/// `~PathElement()`
///
/// # Safety
///
/// `pe` points to a live `PathElement`, which is dead afterwards.
unsafe fn pe_destroy(pe: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if pe_type(pe) == PE_KEY {
            std_string_dispose(pe);
        }
    }
}

/// `ExtendedColumnKey(const ExtendedColumnKey&)`
///
/// # Safety
///
/// `dst` is uninitialized storage for an `ExtendedColumnKey`; `src` points to a live `ExtendedColumnKey`.
pub(crate) unsafe fn eck_copy(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *fld::<i64>(dst, 0) = *fld::<i64>(src, 0);
        pe_copy(dst.add(PE_OFF), src.add(PE_OFF));
    }
}

/// # Safety
///
/// `p` points to a live `ExtendedColumnKey`, which is dead afterwards.
pub(crate) unsafe fn eck_destroy(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        pe_destroy(p.add(PE_OFF));
    }
}

/// # Safety
///
/// `p` points to a live `ExtendedColumnKey`.
#[inline]
unsafe fn eck_colkey(p: *const u8) -> i64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *fld::<i64>(p, 0)
    }
}

/// # Safety
///
/// `p` points to a live `ExtendedColumnKey`.
#[inline]
unsafe fn eck_has_index(p: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        pe_type(p.add(PE_OFF)) != PE_ALL
    }
}

// ---- std::vector<bool> ----
//
// _M_start {word*, offset}, _M_finish {word*, offset}, _M_end_of_storage.

const BV_START: usize = 0;
const BV_FINISH: usize = 16;
const BV_EOS: usize = 32;

/// # Safety
///
/// `bv` points to a live `std::vector<bool>`.
#[inline]
unsafe fn bv_words(bv: *const u8) -> *mut u64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *fld::<*mut u64>(bv, BV_START)
    }
}
/// # Safety
///
/// `bv` points to a live `std::vector<bool>`.
#[inline]
unsafe fn bv_size(bv: *const u8) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let start = bv_words(bv);
        let fp = *fld::<*mut u64>(bv, BV_FINISH);
        let fo = *fld::<u32>(bv, BV_FINISH + 8) as usize;
        (fp as usize - start as usize) * 8 + fo
    }
}
/// # Safety
///
/// `bv` points to a live `std::vector<bool>`.
#[inline]
unsafe fn bv_capacity(bv: *const u8) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*fld::<*mut u64>(bv, BV_EOS) as usize - bv_words(bv) as usize) * 8
    }
}
/// # Safety
///
/// `w` points to at least `i / 64 + 1` initialized words.
#[inline]
unsafe fn bit_get(w: *const u64, i: usize) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *w.add(i / 64) & (1u64 << (i % 64)) != 0
    }
}
/// # Safety
///
/// `w` points to at least `i / 64 + 1` initialized, writable words.
#[inline]
unsafe fn bit_set(w: *mut u64, i: usize, v: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = w.add(i / 64);
        if v {
            *p |= 1u64 << (i % 64);
        } else {
            *p &= !(1u64 << (i % 64));
        }
    }
}
/// # Safety
///
/// `bv` points to a live `std::vector<bool>` whose capacity is at least `n` bits.
unsafe fn bv_set_finish(bv: *mut u8, n: usize) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *fld::<*mut u64>(bv, BV_FINISH) = bv_words(bv).add(n / 64);
        *fld::<u32>(bv, BV_FINISH + 8) = (n % 64) as u32;
    }
}

/// `_Bvector_base::_M_deallocate()`
///
/// # Safety
///
/// `bv` points to a `std::vector<bool>` base whose words, if any, are its own.
pub unsafe extern "C" fn bv_deallocate(bv: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let w = bv_words(bv);
        if !w.is_null() {
            operator_delete(w as *mut u8, *fld::<*mut u64>(bv, BV_EOS) as usize - w as usize);
            core::ptr::write_bytes(bv, 0, 40);
        }
    }
}
/// `std::fill` over a bit range (`__fill_bvector` masks, whole words by memset).
///
/// # Safety
///
/// `w` points to at least `last.div_ceil(64)` initialized, writable words and
/// `first <= last`.
unsafe fn bv_fill(w: *mut u64, first: usize, last: usize, x: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let fill_mask = |p: *mut u64, f: u32, l: u32| {
            let fmask = !0u64 << f;
            let lmask = !0u64 >> (64 - l);
            let mask = fmask & lmask;
            if x {
                *p |= mask;
            } else {
                *p &= !mask;
            }
        };
        let (mut fp, fo) = (w.add(first / 64), (first % 64) as u32);
        let (lp, lo) = (w.add(last / 64), (last % 64) as u32);
        if fp != lp {
            if fo != 0 {
                fill_mask(fp, fo, 64);
                fp = fp.add(1);
            }
            core::ptr::write_bytes(fp as *mut u8, if x { 0xff } else { 0 }, lp as usize - fp as usize);
            if lo != 0 {
                fill_mask(lp, 0, lo);
            }
        } else if fo != lo {
            fill_mask(fp, fo, lo);
        }
    }
}
/// `_M_check_len(n, s)`. `what` is the message of the `length_error`, and ends with a NUL.
fn bv_check_len(size: usize, n: usize, what: &'static [u8]) -> usize {
    let max = (isize::MAX as usize - 63) & !63;
    if max - size < n {
        throw_length_error(what);
    }
    (size + size.max(n)).min(max)
}
/// `_M_allocate(len)`: `_S_nword(len)` words. libstdc++ leaves them
/// uninitialized; they are zeroed here because the partial-word writers
/// (`bit_set`, `bv_fill`) read the word before updating it, and reading
/// uninitialized memory is UB in Rust. Bits past `size()` are never read, so
/// the zeroes are not observable.
fn bv_allocate(len: usize) -> *mut u64 {
    let words = len.div_ceil(64);
    // SAFETY: `operator new` takes any size (it throws on failure), and the
    // fresh block has room for `words` words.
    unsafe {
        let p = operator_new(words * 8) as *mut u64;
        core::ptr::write_bytes(p, 0, words);
        p
    }
}
/// `_M_copy_aligned(begin, pos, q)`: whole words, then bit by bit.
///
/// # Safety
///
/// `src` holds `n` initialized bits and `dst` room for `n` bits; the two
/// do not overlap.
unsafe fn bv_copy_aligned(src: *const u64, n: usize, dst: *mut u64) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let words = n / 64;
        core::ptr::copy(src, dst, words);
        for i in words * 64..n {
            bit_set(dst, i, bit_get(src, i));
        }
    }
}
/// `resize(n, x)` (growing) / `insert(end(), n, x)` (`_M_fill_insert` at end).
///
/// # Safety
///
/// `bv` points to a live `std::vector<bool>`.
unsafe fn bv_fill_append(bv: *mut u8, n: usize, x: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if n == 0 {
            return;
        }
        let size = bv_size(bv);
        if bv_capacity(bv) - size >= n {
            bv_fill(bv_words(bv), size, size + n, x);
            bv_set_finish(bv, size + n);
            return;
        }
        let len = bv_check_len(size, n, b"vector<bool>::_M_fill_insert\0");
        let q = bv_allocate(len);
        bv_copy_aligned(bv_words(bv), size, q);
        bv_fill(q, size, size + n, x);
        bv_deallocate(bv);
        *fld::<*mut u64>(bv, BV_EOS) = q.add(len.div_ceil(64));
        *fld::<*mut u64>(bv, BV_START) = q;
        *fld::<u32>(bv, BV_START + 8) = 0;
        bv_set_finish(bv, size + n);
    }
}
/// `std::vector<bool>::push_back(x)`
///
/// # Safety
///
/// `bv` points to a live `std::vector<bool>`.
pub(crate) unsafe fn bv_push_back(bv: *mut u8, x: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        bv_fill_append(bv, 1, x)
    }
}

// ---- ExtendedColumnKey ----

/// `description += util::format("[%1]", util::serializer::print_value(m_index))`
///
/// # Safety
///
/// `description` points to a live `std::string`; `this` points to a live `ExtendedColumnKey`
/// that has an index.
unsafe fn append_index_description(description: *mut u8, this: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        // print_value takes the PathElement by value: a copy, destroyed last.
        let mut pe_copy_buf = [0u64; L::PathElement_SIZE / 8];
        let pe = pe_copy_buf.as_mut_ptr() as *mut u8;
        pe_copy(pe, this.add(PE_OFF));
        struct PeGuard(*mut u8);
        impl Drop for PeGuard {
            fn drop(&mut self) {
                // SAFETY: the guard is made once the copy is built.
                unsafe { pe_destroy(self.0) }
            }
        }
        let _pe_guard = PeGuard(pe);
        let mut printed = CxxObj::<STR_WORDS>::new();
        print_value_path_element(printed.ptr(), pe);
        printed.constructed(std_string_dispose);
        let mut formatted = CxxObj::<STR_WORDS>::new();
        {
            let s = printed.ptr();
            let printable: [u64; 3] = [
                L::Printable_Type_String as u64,
                *fld::<usize>(s, L::StdString_len) as u64,
                *fld::<*const u8>(s, L::StdString_ptr) as u64,
            ];
            util_format(formatted.ptr(), b"[%1]\0".as_ptr(), printable.as_ptr().cast(), 1);
        }
        formatted.constructed(std_string_dispose);
        s_append(description, s_bytes(formatted.ptr()));
        formatted.destroy();
        printed.destroy();
    }
}

/// `std::string ExtendedColumnKey::get_description(ConstTableRef,
/// util::serializer::SerialisationState&) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `this` points to
/// a live `ExtendedColumnKey`; `t`/`ver` are a live `ConstTableRef`; `state` points
/// to a live `SerialisationState`.
pub unsafe extern "C-unwind" fn eck_get_description_state(
    ret: *mut u8,
    this: *const u8,
    t: *mut u8,
    ver: u64,
    state: *mut u8,
) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        state_get_column_name(ret, state, t, ver, eck_colkey(this));
        if eck_has_index(this) {
            struct G(*mut u8);
            impl Drop for G {
                fn drop(&mut self) {
                    // SAFETY: the guard is made once the string at `ret` is built.
                    unsafe { std_string_dispose(self.0) }
                }
            }
            let g = G(ret);
            append_index_description(ret, this);
            core::mem::forget(g);
        }
        ret
    }
}

/// `util::serializer::print_value<PathElement>(PathElement)`:
/// `std::stringstream ss; ss << value; return ss.str();`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `pe` points to a live `PathElement`.
unsafe fn print_value_path_element(ret: *mut u8, pe: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut ss = CxxObj::<STRINGSTREAM_WORDS>::new();
        stringstream_ctor(ss.ptr());
        ss.constructed(destroy_stringstream);
        ostream_insert_path_element(ss.ptr().add(L::StdStringstream_ostream), pe);
        stringstream_str(ret, ss.ptr());
        ss.destroy();
    }
}

/// `std::vector<ExtendedColumnKey>::_M_realloc_insert(pos, ExtendedColumnKey&&)`.
/// `ExtendedColumnKey` declares a copy constructor and no move constructor,
/// so the inserted value and both halves of the old range are copied.
///
/// # Safety
///
/// `v` points to a live `std::vector<ExtendedColumnKey>`, `pos` into it (or its end), and `val`
/// to a live `ExtendedColumnKey` outside it.
pub unsafe extern "C-unwind" fn veck_realloc_insert(v: *mut u8, pos: *mut u8, val: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let old_b = vbegin(v);
        let old_e = vend(v);
        let n = vlen(v, ECK);
        let len = grow_len(n, (isize::MAX as usize) / ECK);
        let before = (pos as usize - old_b as usize) / ECK;
        let nb = operator_new(len * ECK);
        // Covers everything constructed in the new buffer so far; the elements
        // are contiguous except for the gap before the inserted one, which the
        // guard closes by construction order (inserted first, then the halves).
        struct Guard {
            nb: *mut u8,
            bytes: usize,
            ins: *mut u8,
            ins_done: bool,
            lo_end: *mut u8,
            hi_end: *mut u8,
        }
        impl Drop for Guard {
            fn drop(&mut self) {
                // SAFETY: the guard covers the built elements `[nb, lo_end)` and the upper range, and the new buffer.
                unsafe {
                    let mut p = self.nb;
                    while p != self.lo_end {
                        eck_destroy(p);
                        p = p.add(ECK);
                    }
                    if self.ins_done {
                        eck_destroy(self.ins);
                    }
                    let mut p = self.ins.add(ECK);
                    while p != self.hi_end {
                        eck_destroy(p);
                        p = p.add(ECK);
                    }
                    operator_delete(self.nb, self.bytes);
                }
            }
        }
        let ins = nb.add(before * ECK);
        let mut g = Guard { nb, bytes: len * ECK, ins, ins_done: false, lo_end: nb, hi_end: ins.add(ECK) };
        eck_copy(ins, val);
        g.ins_done = true;
        let mut s = old_b;
        while s != pos {
            eck_copy(g.lo_end, s);
            g.lo_end = g.lo_end.add(ECK);
            s = s.add(ECK);
        }
        while s != old_e {
            eck_copy(g.hi_end, s);
            g.hi_end = g.hi_end.add(ECK);
            s = s.add(ECK);
        }
        let fin = g.hi_end;
        core::mem::forget(g);
        let mut p = old_b;
        while p != old_e {
            eck_destroy(p);
            p = p.add(ECK);
        }
        vfree(v);
        vset(v, nb, fin, nb.add(len * ECK));
    }
}
