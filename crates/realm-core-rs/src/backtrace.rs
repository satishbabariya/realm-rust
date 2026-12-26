//! Port of `upstream/src/realm/util/backtrace.cpp`: `util::Backtrace` (the
//! destructor, copy / move construction and assignment, `capture`, `print`)
//! and `detail::ExceptionWithBacktraceBase::materialize_message`.
//!
//! `Backtrace` is `{ void* m_memory; const char* const* m_strs; size_t m_len; }`
//! (24 bytes). `m_memory` is the one block it owns (from `backtrace_symbols`
//! or the copy assignment's `malloc`); `m_strs` points into it, or at one of
//! the file's static error-string pointers.
//!
//! `materialize_message` builds the message, "\nException backtrace:\n"
//! and the backtrace in a `std::stringstream` inside `try { } catch (...)`, move
//! assigns `ss.str()` to `m_materialized_message` and sets the flag. GCC
//! inlines the stream constructor and `str()`; the library functions called
//! here are the same code (libstdc++'s explicit instantiations), so the
//! string's capacity follows the same rules (`str()` assigns into an empty
//! local string, so a 16..29-byte result gets capacity 30).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, c_void, CStr};
use core::mem::offset_of;
use core::ptr::{null, null_mut};

use crate::abi::layout as L;
use crate::cxx::{try_catch_all, CxxObj, StdStringObj};
use crate::libstdcxx::StdString;
use crate::unicode::{std_string_dispose, std_string_from_bytes};

const STRINGSTREAM_WORDS: usize = L::StdStringstream_SIZE / 8;

/// The most frames that `capture` records.
const MAX_FRAMES: usize = 128;

extern "C" {
    fn backtrace(buf: *mut *mut c_void, size: i32) -> i32;
    fn backtrace_symbols(buf: *const *mut c_void, size: i32) -> *mut *mut c_char;
    fn malloc(n: usize) -> *mut c_void;
    fn free(p: *mut c_void);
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

/// # Safety
/// `p` must be a constructed `std::stringstream` that is not used again.
unsafe fn destroy_stringstream(p: *mut u8) {
    // SAFETY: same contract.
    unsafe { stringstream_dtor(p) }
}

// --- util::Backtrace ------------------------------------------------------------

/// The one string of a backtrace that could not be made.
struct ErrorText([*const c_char; 1]);
// SAFETY: it points to a constant string.
unsafe impl Sync for ErrorText {}

static CALCULATE_ERROR: ErrorText = ErrorText([c"<error calculating backtrace>".as_ptr()]);
static ALLOC_ERROR: ErrorText = ErrorText([c"<error allocating backtrace>".as_ptr()]);
static SYMBOLICATE_ERROR: ErrorText = ErrorText([c"<error symbolicating backtrace>".as_ptr()]);

/// A C++ `util::Backtrace`.
///
/// `strs` points to `len` C strings, which live as long as `memory` or are static.
/// `memory` is null or from `malloc`, and this frees it.
#[repr(C)]
pub struct Backtrace {
    memory: *mut u8,
    strs: *const *const c_char,
    len: usize,
}
const _: () = assert!(size_of::<Backtrace>() == L::Backtrace_SIZE);

impl Drop for Backtrace {
    fn drop(&mut self) {
        // SAFETY: `memory` is null or from `malloc`, and nothing uses it after this.
        unsafe { free(self.memory.cast()) }
    }
}

impl Backtrace {
    const EMPTY: Self = Backtrace { memory: null_mut(), strs: null(), len: 0 };

    fn error(text: &'static ErrorText) -> Self {
        Backtrace { memory: null_mut(), strs: text.0.as_ptr(), len: 1 }
    }

    fn strings(&self) -> &[*const c_char] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: the type's invariant.
        unsafe { core::slice::from_raw_parts(self.strs, self.len) }
    }

    /// Writes the strings, with a newline between two, to an `std::ostream`.
    ///
    /// # Safety
    /// `out` must be constructed.
    pub(crate) unsafe fn print(&self, out: *mut u8) {
        for (i, &s) in self.strings().iter().enumerate() {
            // SAFETY: `s` is a C string. For a null one, the stream sets its badbit.
            unsafe {
                if i != 0 {
                    ostream_insert(out, c"\n".as_ptr().cast(), 1); // Throws
                }
                insert_cstr(out, s.cast()); // Throws
            }
        }
    }
}

impl Clone for Backtrace {
    /// One block has the array of pointers and then the strings.
    fn clone(&self) -> Self {
        // SAFETY: the type's invariant. The strings of a captured backtrace are not null.
        let strings = || self.strings().iter().map(|&s| unsafe { CStr::from_ptr(s) }.to_bytes_with_nul());
        let array_size = self.len * size_of::<*const c_char>();
        let size = array_size + strings().map(<[u8]>::len).sum::<usize>();
        // SAFETY: any size is valid.
        let memory = unsafe { malloc(size) }.cast::<u8>();
        if memory.is_null() {
            return Backtrace::error(&ALLOC_ERROR);
        }
        let strs = memory.cast::<*const c_char>();
        let mut offset = array_size;
        for (i, s) in strings().enumerate() {
            // SAFETY: the block has room for `len` pointers and all strings, and
            // `malloc` aligns it for a pointer.
            unsafe {
                let copy = memory.add(offset);
                copy.copy_from_nonoverlapping(s.as_ptr(), s.len());
                strs.add(i).write(copy.cast());
            }
            offset += s.len();
        }
        Backtrace { memory, strs, len: self.len }
    }
}

/// `static Backtrace Backtrace::capture() noexcept`. The result leaves out the
/// frame of this function, so it is not inlined.
#[export_name = "_ZN5realm4util9Backtrace7captureEv"]
#[inline(never)]
pub extern "C" fn capture() -> Backtrace {
    let mut frames = [null_mut(); MAX_FRAMES];
    // SAFETY: `frames` has room for this many.
    let count = unsafe { backtrace(frames.as_mut_ptr(), MAX_FRAMES as i32) };
    let callers = frames.get(1..count as usize).unwrap_or(&[]);
    if callers.is_empty() {
        return Backtrace::error(&CALCULATE_ERROR);
    }
    // SAFETY: `callers` are return addresses from `backtrace`.
    let strs = unsafe { backtrace_symbols(callers.as_ptr(), callers.len() as i32) };
    if strs.is_null() {
        return Backtrace::error(&SYMBOLICATE_ERROR);
    }
    Backtrace { memory: strs.cast(), strs: strs.cast_const().cast(), len: callers.len() }
}

/// `Backtrace::~Backtrace()`.
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm4util9BacktraceD1Ev"]
pub unsafe extern "C" fn backtrace_d1(this: *mut Backtrace) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

/// The base object destructor, which is the same.
///
/// # Safety
/// As for [`backtrace_d1`].
#[export_name = "_ZN5realm4util9BacktraceD2Ev"]
pub unsafe extern "C" fn backtrace_d2(this: *mut Backtrace) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

/// `Backtrace& Backtrace::operator=(Backtrace&&) noexcept`: a swap.
///
/// # Safety
/// Both must be constructed. They can be the same object.
#[export_name = "_ZN5realm4util9BacktraceaSEOS1_"]
pub unsafe extern "C" fn backtrace_move_assign(this: *mut Backtrace, other: *mut Backtrace) -> *mut Backtrace {
    // SAFETY: same contract.
    unsafe { core::ptr::swap(this, other) };
    this
}

/// `Backtrace(Backtrace&&) noexcept`.
///
/// # Safety
/// `this` must be writable, and `other` constructed.
#[export_name = "_ZN5realm4util9BacktraceC1EOS1_"]
pub unsafe extern "C" fn backtrace_move_c1(this: *mut Backtrace, other: &mut Backtrace) {
    // SAFETY: same contract.
    unsafe { this.write(core::mem::replace(other, Backtrace::EMPTY)) }
}

/// The base object constructor, which is the same.
///
/// # Safety
/// As for [`backtrace_move_c1`].
#[export_name = "_ZN5realm4util9BacktraceC2EOS1_"]
pub unsafe extern "C" fn backtrace_move_c2(this: *mut Backtrace, other: &mut Backtrace) {
    // SAFETY: same contract.
    unsafe { backtrace_move_c1(this, other) }
}

/// `Backtrace& Backtrace::operator=(const Backtrace&) noexcept`.
///
/// # Safety
/// Both must be constructed. They can be the same object.
#[export_name = "_ZN5realm4util9BacktraceaSERKS1_"]
pub unsafe extern "C" fn backtrace_copy_assign(this: *mut Backtrace, other: *const Backtrace) -> *mut Backtrace {
    // SAFETY: same contract. The copy is complete before `*this` is dropped.
    unsafe {
        let copy = (*other).clone();
        *this = copy;
    }
    this
}

/// `Backtrace(const Backtrace&) noexcept`.
///
/// # Safety
/// `this` must be writable.
#[export_name = "_ZN5realm4util9BacktraceC1ERKS1_"]
pub unsafe extern "C" fn backtrace_copy_c1(this: *mut Backtrace, other: &Backtrace) {
    // SAFETY: same contract.
    unsafe { this.write(other.clone()) }
}

/// The base object constructor, which is the same.
///
/// # Safety
/// As for [`backtrace_copy_c1`].
#[export_name = "_ZN5realm4util9BacktraceC2ERKS1_"]
pub unsafe extern "C" fn backtrace_copy_c2(this: *mut Backtrace, other: &Backtrace) {
    // SAFETY: same contract.
    unsafe { this.write(other.clone()) }
}

/// `void Backtrace::print(std::ostream&) const`.
///
/// # Safety
/// `out` must be a constructed `std::ostream`.
#[export_name = "_ZNK5realm4util9Backtrace5printERSo"]
pub unsafe extern "C-unwind" fn backtrace_print(this: &Backtrace, out: *mut u8) {
    // SAFETY: same contract.
    unsafe { this.print(out) } // Throws
}

// --- detail::ExceptionWithBacktraceBase -------------------------------------------

/// The virtual functions of an `ExceptionWithBacktraceBase`.
#[repr(C)]
pub struct ExceptionBaseMethods {
    message: unsafe extern "C" fn(*const ExceptionBase) -> *const u8,
}

/// A C++ `detail::ExceptionWithBacktraceBase`.
#[repr(C)]
pub struct ExceptionBase {
    methods: *const ExceptionBaseMethods,
    backtrace: Backtrace,
    has_materialized_message: bool,
    materialized_message: StdString,
}
const _: () = {
    const BASE: usize = L::UtilBadAlloc_base;
    assert!(offset_of!(ExceptionBase, backtrace) == L::UtilBadAlloc_m_backtrace - BASE);
    assert!(
        offset_of!(ExceptionBase, has_materialized_message) == L::UtilBadAlloc_m_has_materialized_message - BASE
    );
    assert!(offset_of!(ExceptionBase, materialized_message) == L::UtilBadAlloc_m_materialized_message - BASE);
};

impl ExceptionBase {
    /// Captures the backtrace. The message is made when it is first read.
    ///
    /// # Safety
    /// `this` must be writable, and `methods` the functions of its class.
    pub(crate) unsafe fn construct(this: *mut Self, methods: *const ExceptionBaseMethods) {
        // SAFETY: same contract.
        unsafe {
            (&raw mut (*this).methods).write(methods);
            (&raw mut (*this).backtrace).write(capture());
            (&raw mut (*this).has_materialized_message).write(false);
            std_string_from_bytes((&raw mut (*this).materialized_message).cast(), b"");
        }
    }

    /// Destroys the message, then the backtrace.
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            std_string_dispose((&raw mut (*this).materialized_message).cast());
            (&raw mut (*this).backtrace).drop_in_place();
        }
    }
}

/// `const char* ExceptionWithBacktraceBase::materialize_message() const noexcept`.
/// If making the message fails, the result is the message without a backtrace.
///
/// # Safety
/// `this` must be constructed. C++ declares the members that this changes `mutable`.
#[export_name = "_ZNK5realm4util6detail26ExceptionWithBacktraceBase19materialize_messageEv"]
pub unsafe extern "C" fn materialize_message(this: *const ExceptionBase) -> *const u8 {
    let this = this.cast_mut();
    // SAFETY: same contract.
    let text = || unsafe { (*this).materialized_message.as_bytes().as_ptr() };
    // SAFETY: same contract.
    if unsafe { (*this).has_materialized_message } {
        return text();
    }
    // SAFETY: same contract, so `methods` are the functions of the object's class.
    let msg = unsafe { ((*(*this).methods).message)(this) };

    let caught = try_catch_all(|| {
        let mut ss = CxxObj::<STRINGSTREAM_WORDS>::new();
        let mut whole = StdStringObj::new();
        // SAFETY: the stream and the string are constructed in room of their size and
        // stay there. `msg` is a C string.
        unsafe {
            stringstream_ctor(ss.ptr()); // Throws
            ss.constructed(destroy_stringstream);
            let out = ss.ptr().add(L::StdStringstream_ostream);
            insert_cstr(out, msg); // Throws
            ostream_insert(out, c"\n".as_ptr().cast(), 1); // Throws
            let head = b"Exception backtrace:\n";
            ostream_insert(out, head.as_ptr(), head.len() as isize); // Throws
            (*this).backtrace.print(out); // Throws
            stringstream_str(whole.ptr(), ss.ptr()); // Throws
            whole.constructed(std_string_dispose);
            string_move_assign((&raw mut (*this).materialized_message).cast(), whole.ptr());
            whole.destroy();
            (*this).has_materialized_message = true;
            crate::to_string::release_stringstream_buf(ss.ptr());
        }
        ss.destroy();
    });
    if caught {
        msg
    } else {
        text()
    }
}
