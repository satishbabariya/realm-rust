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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::offset_of;

use crate::abi::layout as L;

const EOF: i32 = -1;

const _: () = assert!(
    L::StdFpos_SIZE == 16
        && L::IosBase_beg == 0
        && L::IosBase_cur == 1
        && L::IosBase_end == 2
        && L::MemoryInputStreambuf_SIZE == size_of::<Streambuf>()
        && L::MemoryInputStreambuf_m_begin == offset_of!(Streambuf, begin)
        && L::MemoryInputStreambuf_m_end == offset_of!(Streambuf, end)
        && L::MemoryInputStreambuf_m_curr == offset_of!(Streambuf, curr)
);

#[repr(C)]
pub struct Fpos {
    off: i64,
    state: u64,
}

/// `MemoryInputStreambuf`: a `std::streambuf`, then the buffer and the position in it.
/// `curr` is always from `begin` to `end`.
#[repr(C)]
pub struct Streambuf {
    base: [u64; 8],
    begin: *const u8,
    end: *const u8,
    curr: *const u8,
}

fn diff(a: *const u8, b: *const u8) -> i64 {
    a.addr().wrapping_sub(b.addr()) as i64
}

/// `int_type underflow()`: the current char without consuming it, or EOF.
///
/// # Safety
/// `this` must be a constructed `MemoryInputStreambuf` whose buffer is still there.
#[export_name = "_ZN5realm4util20MemoryInputStreambuf9underflowEv"]
pub unsafe extern "C" fn underflow(this: *mut Streambuf) -> i32 {
    // SAFETY: a position before the end is readable.
    unsafe {
        let Streambuf { curr, end, .. } = *this;
        if curr == end { EOF } else { i32::from(*curr) }
    }
}

/// `int_type uflow()`: the current char, consumed, or EOF.
///
/// # Safety
/// `this` must be a constructed `MemoryInputStreambuf` whose buffer is still there.
#[export_name = "_ZN5realm4util20MemoryInputStreambuf5uflowEv"]
pub unsafe extern "C" fn uflow(this: *mut Streambuf) -> i32 {
    // SAFETY: only a position before the end moves forward.
    unsafe {
        let ch = underflow(this);
        if ch != EOF {
            (*this).curr = (*this).curr.add(1);
        }
        ch
    }
}

/// `int_type pbackfail(int_type ch)`: step back one char if at least one was
/// read and `ch` is EOF or matches it. The comparison is against the char
/// as a *signed* `char` promoted to int, as the C++ `ch != m_curr[-1]` is;
/// the returned value is the unsigned `to_int_type`.
///
/// # Safety
/// `this` must be a constructed `MemoryInputStreambuf` whose buffer is still there.
#[export_name = "_ZN5realm4util20MemoryInputStreambuf9pbackfailEi"]
pub unsafe extern "C" fn pbackfail(this: *mut Streambuf, ch: i32) -> i32 {
    // SAFETY: only a position after the start moves back.
    unsafe {
        let Streambuf { begin, curr, .. } = *this;
        if curr == begin {
            return EOF;
        }
        let prev = *curr.sub(1);
        if ch != EOF && ch != i32::from(prev as i8) {
            return EOF;
        }
        (*this).curr = curr.sub(1);
        i32::from(prev)
    }
}

/// `std::streamsize showmanyc()`: chars left (`ptrdiff_t` fits `streamsize`).
///
/// # Safety
/// `this` must be a constructed `MemoryInputStreambuf` whose buffer is still there.
#[export_name = "_ZN5realm4util20MemoryInputStreambuf9showmanycEv"]
pub unsafe extern "C" fn showmanyc(this: *mut Streambuf) -> i64 {
    // SAFETY: same contract.
    unsafe { diff((*this).end, (*this).curr) }
}

/// `pos_type do_seekoff(off_type, seekdir, openmode)`. Only `which == in`
/// exactly is accepted; the anchor is begin/cur/end, and the new position
/// must stay within `[begin, end]`. Failure is `pos_type(-1)`.
///
/// # Safety
/// `this` must be a constructed `MemoryInputStreambuf` whose buffer is still there.
#[export_name = "_ZN5realm4util20MemoryInputStreambuf10do_seekoffElSt12_Ios_SeekdirSt13_Ios_Openmode"]
pub unsafe extern "C" fn do_seekoff(this: *mut Streambuf, offset: i64, dir: i32, which: i32) -> Fpos {
    const BAD: Fpos = Fpos { off: -1, state: 0 };
    // SAFETY: same contract.
    let Streambuf { begin, end, curr, .. } = unsafe { &mut *this };
    let anchor = match dir {
        _ if which != L::IosBase_in => return BAD,
        L::IosBase_beg => *begin,
        L::IosBase_cur => *curr,
        L::IosBase_end => *end,
        _ => return BAD,
    };
    if offset < diff(*begin, anchor) || offset > diff(*end, anchor) {
        return BAD;
    }
    *curr = anchor.wrapping_offset(offset as isize);
    Fpos { off: diff(*curr, *begin), state: 0 }
}

/// `pos_type seekoff(off_type, seekdir, openmode)`: `do_seekoff`.
///
/// # Safety
/// `this` must be a constructed `MemoryInputStreambuf` whose buffer is still there.
#[export_name = "_ZN5realm4util20MemoryInputStreambuf7seekoffElSt12_Ios_SeekdirSt13_Ios_Openmode"]
pub unsafe extern "C" fn seekoff(this: *mut Streambuf, offset: i64, dir: i32, which: i32) -> Fpos {
    // SAFETY: same contract.
    unsafe { do_seekoff(this, offset, dir, which) }
}

/// `pos_type seekpos(pos_type, openmode)`: `do_seekoff(off_type(pos), beg)`.
///
/// # Safety
/// `this` must be a constructed `MemoryInputStreambuf` whose buffer is still there.
#[export_name = "_ZN5realm4util20MemoryInputStreambuf7seekposESt4fposI11__mbstate_tESt13_Ios_Openmode"]
pub unsafe extern "C" fn seekpos(this: *mut Streambuf, pos: Fpos, which: i32) -> Fpos {
    // SAFETY: same contract.
    unsafe { do_seekoff(this, pos.off, L::IosBase_beg, which) }
}
