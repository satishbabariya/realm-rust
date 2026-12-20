//! Port of `upstream/src/realm/util/memory_stream.cpp`: the out-of-line
//! virtuals of `MemoryInputStreambuf` (`underflow`, `uflow`, `pbackfail`,
//! `showmanyc`, `seekoff`, `seekpos`) and `do_seekoff`.
//!
//! Everything else in memory_stream.o (the stream classes' vtables, VTTs,
//! construction vtables, typeinfo and inline destructors) is weak and first
//! emitted by group.o, which stays C++, so nothing more is defined here. The
//! vtables there point at these functions by symbol.
//!
//! `pos_type` is `std::fpos<mbstate_t>` (16 bytes, trivially copyable): it is
//! returned in RAX/RDX and passed by value in two registers. Every result
//! here has a zero `mbstate_t`, as `pos_type(off_type)` gives.

use crate::abi::layout as L;

const EOF: i32 = -1;

const _: () = assert!(
    L::StdFpos_SIZE == 16
        && L::IosBase_beg == 0
        && L::IosBase_cur == 1
        && L::IosBase_end == 2
        && L::MemoryInputStreambuf_SIZE == 88
);

#[repr(C)]
pub struct Fpos {
    off: i64,
    state: u64,
}

#[inline(always)]
unsafe fn ptr_at(this: *const u8, off: usize) -> *const u8 {
    *(this.add(off) as *const *const u8)
}

#[inline(always)]
unsafe fn set_curr(this: *mut u8, p: *const u8) {
    *(this.add(L::MemoryInputStreambuf_m_curr) as *mut *const u8) = p;
}

#[inline(always)]
fn diff(a: *const u8, b: *const u8) -> i64 {
    (a as i64).wrapping_sub(b as i64)
}

/// `int_type underflow()`: the current char without consuming it, or EOF.
#[export_name = "_ZN5realm4util20MemoryInputStreambuf9underflowEv"]
pub unsafe extern "C" fn underflow(this: *mut u8) -> i32 {
    let curr = ptr_at(this, L::MemoryInputStreambuf_m_curr);
    if curr == ptr_at(this, L::MemoryInputStreambuf_m_end) {
        return EOF;
    }
    *curr as i32
}

/// `int_type uflow()`: the current char, consumed, or EOF.
#[export_name = "_ZN5realm4util20MemoryInputStreambuf5uflowEv"]
pub unsafe extern "C" fn uflow(this: *mut u8) -> i32 {
    let curr = ptr_at(this, L::MemoryInputStreambuf_m_curr);
    if curr == ptr_at(this, L::MemoryInputStreambuf_m_end) {
        return EOF;
    }
    set_curr(this, curr.wrapping_add(1));
    *curr as i32
}

/// `int_type pbackfail(int_type ch)`: step back one char if at least one was
/// read and `ch` is EOF or matches it. The comparison is against the char
/// as a *signed* `char` promoted to int, as the C++ `ch != m_curr[-1]` is;
/// the returned value is the unsigned `to_int_type`.
#[export_name = "_ZN5realm4util20MemoryInputStreambuf9pbackfailEi"]
pub unsafe extern "C" fn pbackfail(this: *mut u8, ch: i32) -> i32 {
    let curr = ptr_at(this, L::MemoryInputStreambuf_m_curr);
    if curr == ptr_at(this, L::MemoryInputStreambuf_m_begin) {
        return EOF;
    }
    let prev = *curr.wrapping_sub(1);
    if ch != EOF && ch != prev as i8 as i32 {
        return EOF;
    }
    set_curr(this, curr.wrapping_sub(1));
    prev as i32
}

/// `std::streamsize showmanyc()`: chars left (`ptrdiff_t` fits `streamsize`).
#[export_name = "_ZN5realm4util20MemoryInputStreambuf9showmanycEv"]
pub unsafe extern "C" fn showmanyc(this: *mut u8) -> i64 {
    diff(ptr_at(this, L::MemoryInputStreambuf_m_end), ptr_at(this, L::MemoryInputStreambuf_m_curr))
}

/// `pos_type do_seekoff(off_type, seekdir, openmode)`. Only `which == in`
/// exactly is accepted; the anchor is begin/cur/end, and the new position
/// must stay within `[begin, end]`. Failure is `pos_type(-1)`.
#[export_name = "_ZN5realm4util20MemoryInputStreambuf10do_seekoffElSt12_Ios_SeekdirSt13_Ios_Openmode"]
pub unsafe extern "C" fn do_seekoff(this: *mut u8, offset: i64, dir: i32, which: i32) -> Fpos {
    let bad = Fpos { off: -1, state: 0 };
    if which != L::IosBase_in {
        return bad;
    }
    let begin = ptr_at(this, L::MemoryInputStreambuf_m_begin);
    let end = ptr_at(this, L::MemoryInputStreambuf_m_end);
    let anchor = match dir {
        d if d == L::IosBase_beg => begin,
        d if d == L::IosBase_cur => ptr_at(this, L::MemoryInputStreambuf_m_curr),
        d if d == L::IosBase_end => end,
        _ => return bad,
    };
    if offset >= diff(begin, anchor) && offset <= diff(end, anchor) {
        let curr = anchor.wrapping_offset(offset as isize);
        set_curr(this, curr);
        return Fpos { off: diff(curr, begin), state: 0 };
    }
    bad
}

/// `pos_type seekoff(off_type, seekdir, openmode)`: `do_seekoff`.
#[export_name = "_ZN5realm4util20MemoryInputStreambuf7seekoffElSt12_Ios_SeekdirSt13_Ios_Openmode"]
pub unsafe extern "C" fn seekoff(this: *mut u8, offset: i64, dir: i32, which: i32) -> Fpos {
    do_seekoff(this, offset, dir, which)
}

/// `pos_type seekpos(pos_type, openmode)`: `do_seekoff(off_type(pos), beg)`.
#[export_name = "_ZN5realm4util20MemoryInputStreambuf7seekposESt4fposI11__mbstate_tESt13_Ios_Openmode"]
pub unsafe extern "C" fn seekpos(this: *mut u8, pos: Fpos, which: i32) -> Fpos {
    do_seekoff(this, pos.off, L::IosBase_beg, which)
}
