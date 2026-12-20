//! Port of `upstream/src/realm/util/backtrace.cpp`: `util::Backtrace` (the
//! destructor, copy / move construction and assignment, `capture`, `print`)
//! and `detail::ExceptionWithBacktraceBase::materialize_message`.
//!
//! `Backtrace` is `{ void* m_memory; const char* const* m_strs; size_t m_len; }`
//! (24 bytes). `m_memory` is the one block it owns (from `backtrace_symbols`
//! or the copy assignment's `malloc`); `m_strs` points into it, or at one of
//! the file's static error-string pointers.
//!
//! `materialize_message` builds `message() + "\n" + "Exception backtrace:\n"
//! + backtrace` in a `std::stringstream` inside `try { } catch (...)`, move
//! assigns `ss.str()` to `m_materialized_message` and sets the flag. GCC
//! inlines the stream constructor and `str()`; the library functions called
//! here are the same code (libstdc++'s explicit instantiations), so the
//! string's capacity follows the same rules (`str()` assigns into an empty
//! local string, so a 16..29-byte result gets capacity 30).

use crate::abi::layout as L;
use crate::cxx::{try_catch_all, CxxObj};

const STRINGSTREAM_WORDS: usize = L::StdStringstream_SIZE / 8;
const STRING_WORDS: usize = L::StdString_SIZE / 8;

const _: () = assert!(L::Backtrace_SIZE == 24);

// Field offsets of `Backtrace`.
const M_MEMORY: usize = 0;
const M_STRS: usize = 8;
const M_LEN: usize = 16;

/// A `static const char*` whose address goes into `m_strs`.
#[repr(transparent)]
pub struct CStrSlot(*const u8);
unsafe impl Sync for CStrSlot {}

static G_BACKTRACE_ERROR: CStrSlot = CStrSlot(c"<error calculating backtrace>".as_ptr() as *const u8);
static G_BACKTRACE_ALLOC_ERROR: CStrSlot = CStrSlot(c"<error allocating backtrace>".as_ptr() as *const u8);
static G_BACKTRACE_SYMBOLICATE_ERROR: CStrSlot =
    CStrSlot(c"<error symbolicating backtrace>".as_ptr() as *const u8);

const G_BACKTRACE_DEPTH: usize = 128;

extern "C" {
    fn backtrace(buf: *mut *mut u8, size: i32) -> i32;
    fn backtrace_symbols(buf: *const *mut u8, size: i32) -> *mut u8;
    fn malloc(n: usize) -> *mut u8;
    fn free(p: *mut u8);
    fn strlen(s: *const u8) -> usize;
}

extern "C-unwind" {
    #[link_name = "_ZStlsISt11char_traitsIcEERSt13basic_ostreamIcT_ES5_PKc"]
    fn insert_cstr(out: *mut u8, s: *const u8) -> *mut u8;
    #[link_name = "_ZSt16__ostream_insertIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_PKS3_l"]
    fn ostream_insert(out: *mut u8, s: *const u8, n: isize) -> *mut u8;
    #[link_name = "_ZNSt7__cxx1118basic_stringstreamIcSt11char_traitsIcESaIcEEC1Ev"]
    fn stringstream_ctor(ss: *mut u8);
    #[link_name = "_ZNSt7__cxx1118basic_stringstreamIcSt11char_traitsIcESaIcEED1Ev"]
    fn stringstream_dtor(ss: *mut u8);
    #[link_name = "_ZNKSt7__cxx1118basic_stringstreamIcSt11char_traitsIcESaIcEE3strEv"]
    fn stringstream_str(ret: *mut u8, ss: *const u8);
    #[link_name = "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEaSEOS4_"]
    fn string_move_assign(this: *mut u8, other: *mut u8) -> *mut u8;
}

unsafe fn destroy_stringstream(p: *mut u8) {
    stringstream_dtor(p)
}
unsafe fn destroy_string(p: *mut u8) {
    crate::unicode::std_string_dispose(p)
}

#[inline(always)]
unsafe fn field<T>(bt: *const u8, off: usize) -> *mut T {
    bt.add(off) as *mut T
}

unsafe fn set(bt: *mut u8, memory: *mut u8, strs: *const *const u8, len: usize) {
    *field::<*mut u8>(bt, M_MEMORY) = memory;
    *field::<*const *const u8>(bt, M_STRS) = strs;
    *field::<usize>(bt, M_LEN) = len;
}

/// `Backtrace::~Backtrace()` (D1 / D2): `std::free(m_memory)`.
#[export_name = "_ZN5realm4util9BacktraceD1Ev"]
pub unsafe extern "C" fn backtrace_d1(this: *mut u8) {
    free(*field::<*mut u8>(this, M_MEMORY));
}
#[export_name = "_ZN5realm4util9BacktraceD2Ev"]
pub unsafe extern "C" fn backtrace_d2(this: *mut u8) {
    free(*field::<*mut u8>(this, M_MEMORY));
}

/// `Backtrace& Backtrace::operator=(Backtrace&&) noexcept`: swap the three
/// fields.
#[export_name = "_ZN5realm4util9BacktraceaSEOS1_"]
pub unsafe extern "C" fn backtrace_move_assign(this: *mut u8, other: *mut u8) -> *mut u8 {
    for off in [M_MEMORY, M_STRS, M_LEN] {
        core::ptr::swap(field::<usize>(this, off), field::<usize>(other, off));
    }
    this
}

/// `Backtrace(Backtrace&&) noexcept : Backtrace() { *this = std::move(other); }`
#[export_name = "_ZN5realm4util9BacktraceC1EOS1_"]
pub unsafe extern "C" fn backtrace_move_c1(this: *mut u8, other: *mut u8) {
    set(this, core::ptr::null_mut(), core::ptr::null(), 0);
    backtrace_move_assign(this, other);
}
#[export_name = "_ZN5realm4util9BacktraceC2EOS1_"]
pub unsafe extern "C" fn backtrace_move_c2(this: *mut u8, other: *mut u8) {
    backtrace_move_c1(this, other)
}

/// `Backtrace& Backtrace::operator=(const Backtrace&) noexcept`: one
/// `malloc` holding the pointer array followed by the strings. `m_len` is
/// stored first and re-read from `other` at the end, as in the C++.
#[export_name = "_ZN5realm4util9BacktraceaSERKS1_"]
pub unsafe extern "C" fn backtrace_copy_assign(this: *mut u8, other: *const u8) -> *mut u8 {
    let len = *field::<usize>(other, M_LEN);
    *field::<usize>(this, M_LEN) = len;
    let other_strs = *field::<*const *const u8>(other, M_STRS);
    let mut required = len.wrapping_mul(8);
    for i in 0..len {
        required = required.wrapping_add(strlen(*other_strs.add(i)).wrapping_add(1));
    }
    let new_memory = malloc(required);
    if new_memory.is_null() {
        free(*field::<*mut u8>(this, M_MEMORY));
        set(this, core::ptr::null_mut(), &G_BACKTRACE_ALLOC_ERROR.0, 1);
        return this;
    }
    let new_strs = new_memory as *mut *mut u8;
    let mut p = new_memory.add(8 * len);
    for i in 0..len {
        *new_strs.add(i) = p;
        let s = *other_strs.add(i);
        let n = strlen(s);
        core::ptr::copy_nonoverlapping(s, p, n);
        *p.add(n) = 0;
        p = p.add(n + 1);
    }
    free(*field::<*mut u8>(this, M_MEMORY));
    *field::<*mut u8>(this, M_MEMORY) = new_memory;
    *field::<*const u8>(this, M_STRS) = new_memory;
    *field::<usize>(this, M_LEN) = *field::<usize>(other, M_LEN);
    this
}

/// `Backtrace(const Backtrace&) noexcept : Backtrace() { *this = other; }`
#[export_name = "_ZN5realm4util9BacktraceC1ERKS1_"]
pub unsafe extern "C" fn backtrace_copy_c1(this: *mut u8, other: *const u8) {
    set(this, core::ptr::null_mut(), core::ptr::null(), 0);
    backtrace_copy_assign(this, other);
}
#[export_name = "_ZN5realm4util9BacktraceC2ERKS1_"]
pub unsafe extern "C" fn backtrace_copy_c2(this: *mut u8, other: *const u8) {
    backtrace_copy_c1(this, other)
}

/// `static Backtrace Backtrace::capture() noexcept` (sret). The frame of
/// `capture` itself is left out of the symbols.
#[export_name = "_ZN5realm4util9Backtrace7captureEv"]
#[inline(never)]
pub unsafe extern "C" fn backtrace_capture(ret: *mut u8) {
    let mut callstack = [core::ptr::null_mut::<u8>(); G_BACKTRACE_DEPTH];
    let frames = backtrace(callstack.as_mut_ptr(), G_BACKTRACE_DEPTH as i32);
    if frames <= 1 {
        set(ret, core::ptr::null_mut(), &G_BACKTRACE_ERROR.0, 1);
        return;
    }
    let frames = frames - 1;
    let memory = backtrace_symbols(callstack.as_ptr().add(1), frames);
    if memory.is_null() {
        set(ret, core::ptr::null_mut(), &G_BACKTRACE_SYMBOLICATE_ERROR.0, 1);
    } else {
        set(ret, memory, memory as *const *const u8, frames as isize as usize);
    }
}

/// `void Backtrace::print(std::ostream&) const`: the strings separated by
/// `"\n"`. A null string sets badbit, as `os << (const char*)nullptr` does.
#[export_name = "_ZNK5realm4util9Backtrace5printERSo"]
pub unsafe extern "C-unwind" fn backtrace_print(this: *const u8, os: *mut u8) {
    let len = *field::<usize>(this, M_LEN);
    let mut i = 0;
    while i < len {
        let strs = *field::<*const *const u8>(this, M_STRS);
        insert_cstr(os, *strs.add(i));
        i += 1;
        if i != *field::<usize>(this, M_LEN) {
            ostream_insert(os, c"\n".as_ptr() as *const u8, 1);
        }
    }
}

// `detail::ExceptionWithBacktraceBase` layout: vptr, then
// `Backtrace m_backtrace`, `bool m_has_materialized_message`,
// `std::string m_materialized_message`.
const EWBB_M_BACKTRACE: usize = 8;
const EWBB_M_HAS_MATERIALIZED: usize = 32;
const EWBB_M_MATERIALIZED: usize = 40;

const _: () = assert!(
    L::UtilBadAlloc_m_backtrace - L::UtilBadAlloc_base == EWBB_M_BACKTRACE
        && L::UtilBadAlloc_m_has_materialized_message - L::UtilBadAlloc_base == EWBB_M_HAS_MATERIALIZED
        && L::UtilBadAlloc_m_materialized_message - L::UtilBadAlloc_base == EWBB_M_MATERIALIZED
);

/// `const char* ExceptionWithBacktraceBase::materialize_message() const noexcept`.
#[export_name = "_ZNK5realm4util6detail26ExceptionWithBacktraceBase19materialize_messageEv"]
pub unsafe extern "C" fn materialize_message(this: *const u8) -> *const u8 {
    let this = this as *mut u8;
    let materialized = this.add(EWBB_M_MATERIALIZED);
    if *this.add(EWBB_M_HAS_MATERIALIZED) != 0 {
        return *(materialized.add(L::StdString_ptr) as *const *const u8);
    }

    // `message()` is the first slot of this base's vtable.
    let vtbl = *(this as *const *const unsafe extern "C" fn(*const u8) -> *const u8);
    let msg = (*vtbl)(this);

    let caught = try_catch_all(|| {
        let mut ss = CxxObj::<STRINGSTREAM_WORDS>::new();
        stringstream_ctor(ss.ptr());
        ss.constructed(destroy_stringstream);
        let o = ss.ptr().add(L::StdStringstream_ostream);
        insert_cstr(o, msg);
        ostream_insert(o, c"\n".as_ptr() as *const u8, 1);
        let head = b"Exception backtrace:\n";
        ostream_insert(o, head.as_ptr(), head.len() as isize);
        backtrace_print(this.add(EWBB_M_BACKTRACE), o);
        let mut tmp = CxxObj::<STRING_WORDS>::new();
        stringstream_str(tmp.ptr(), ss.ptr());
        tmp.constructed(destroy_string);
        string_move_assign(materialized, tmp.ptr());
        tmp.destroy();
        *this.add(EWBB_M_HAS_MATERIALIZED) = 1;
        crate::to_string::release_stringstream_buf(ss.ptr());
        ss.destroy();
    });
    if caught {
        return msg;
    }
    *(materialized.add(L::StdString_ptr) as *const *const u8)
}
