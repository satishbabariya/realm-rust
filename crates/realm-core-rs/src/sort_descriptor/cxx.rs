//! `ExtendedColumnKey` and `std::vector<bool>` of C++ layout, which the parser nodes and the link chains
//! of query expressions still use: copying, destroying and describing a column key, growing a vector of
//! them, and `vector<bool>::push_back`. Every vector grows with libstdc++'s `size + max(size, n)` rule.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

#![allow(clashing_extern_declarations)]

use crate::abi::layout as L;
use crate::cxx::{CxxObj};
use crate::serializer::{s_append, s_bytes};
use crate::table_ref::{TableRefRepr};
use crate::to_string::{format_into, written_into};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use crate::path_element::PathElement;
use crate::printable::Print;
use crate::serializer::get_column_name as state_get_column_name_raw;

const PE_OFF: usize = L::ExtendedColumnKey_m_index;
const PE_TYPE: usize = L::PathElement_m_type;
const PE_KEY: i32 = L::PathElement_Type_key;
const PE_ALL: i32 = L::PathElement_Type_all;
const STR_WORDS: usize = L::StdString_SIZE / 8;

const _: () = assert!(L::ExtendedColumnKey_SIZE == 48 && L::PathElement_SIZE == 40);

// ---- std::vector helpers (libstdc++: start, finish, end_of_storage) ----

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
}

// ---- small helpers ----

#[inline]
fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.wrapping_add(off) as *mut T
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
            format_into(formatted.ptr().cast(), c"[%1]", &[crate::types::Printable::bytes(s_bytes(s))]);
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
        written_into(ret.cast(), |out| (*pe.cast::<PathElement>()).print(out));
    }
}
