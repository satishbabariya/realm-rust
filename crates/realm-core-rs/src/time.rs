//! Port of `upstream/src/realm/util/time.cpp`: `util::localtime` and
//! `util::gmtime`, the thread-safe wrappers over `localtime_r` / `gmtime_r`
//! that throw `util::invalid_argument` when the conversion fails.
//!
//! Both return `std::tm` (56 bytes) through a hidden return pointer, and the
//! oracle passes that pointer straight to the `_r` function as its output, so
//! the result is written in place.
//!
//! `util::invalid_argument` is `ExceptionWithBacktrace<std::invalid_argument>`.
//! time.o is the first archive member to emit its vtable, RTTI, destructors,
//! `what`, `message` and the `message` thunk (uri.o is the other), so they are
//! defined here strongly; otherwise referencing them would pull time.o back in.
//! `detail::ExceptionWithBacktraceBase`'s vtable and RTTI are already defined
//! in `thread.rs`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;

use crate::abi::layout as L;
use crate::abi::vtable::address_point;
use crate::backtrace::{backtrace_capture, backtrace_d1, materialize_message};
use crate::cxx::{operator_delete, PendingException};
use crate::thread::{EWB_BASE_VTABLE, TI_EWB_BASE};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use crate::utilities::Tm;

pub use crate::abi::vtable::Slot;

extern "C" {
    fn localtime_r(t: &i64, out: *mut Tm) -> *mut Tm;
    fn gmtime_r(t: &i64, out: *mut Tm) -> *mut Tm;
    #[link_name = "_ZNSt16invalid_argumentD2Ev"]
    fn std_invalid_argument_d2(this: *mut u8);
    #[link_name = "_ZNKSt11logic_error4whatEv"]
    fn std_logic_error_what(this: *const u8) -> *const u8;
    #[link_name = "_ZTISt16invalid_argument"]
    static TYPEINFO_STD_INVALID_ARGUMENT: u8;
    #[link_name = "_ZTVN10__cxxabiv121__vmi_class_type_infoE"]
    static VMI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
}

extern "C-unwind" {
    /// Builds the `std::logic_error` message string, which can throw.
    #[link_name = "_ZNSt16invalid_argumentC2EPKc"]
    fn std_invalid_argument_c2(this: *mut u8, what: *const u8);
}

const _: () = assert!(
    L::StdTm_SIZE == size_of::<Tm>()
        && L::StdLogicError_SIZE == 16
        && L::UtilInvalidArg_SIZE == 88
        && L::UtilInvalidArg_base == 16
        && L::UtilInvalidArg_vptr0 == 16
        && L::UtilInvalidArg_vptr1 == 64
);

// --- util::invalid_argument = ExceptionWithBacktrace<std::invalid_argument> ---

#[export_name = "_ZTSN5realm4util22ExceptionWithBacktraceISt16invalid_argumentEE"]
pub static TS_UTIL_INVALID_ARG: [u8; 60] = *b"N5realm4util22ExceptionWithBacktraceISt16invalid_argumentEE\0";

/// `__vmi_class_type_info`: flags 0, two public non-virtual bases,
/// `std::invalid_argument` at 0 and `ExceptionWithBacktraceBase` at 16.
#[export_name = "_ZTIN5realm4util22ExceptionWithBacktraceISt16invalid_argumentEE"]
pub static TI_UTIL_INVALID_ARG: [Slot; 7] = [
    Slot((&raw const VMI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_UTIL_INVALID_ARG.as_ptr()),
    Slot(0x2_0000_0000usize as *const u8),
    Slot(&raw const TYPEINFO_STD_INVALID_ARGUMENT),
    Slot(0x2usize as *const u8),
    Slot(TI_EWB_BASE.as_ptr().cast()),
    Slot(((L::UtilInvalidArg_base << 8) | 0x2) as *const u8),
];

/// Primary group: offset-to-top, typeinfo, D1, D0, `what`, `message`.
/// Secondary group (`ExceptionWithBacktraceBase` at 16): -16, typeinfo,
/// `message` thunk.
#[export_name = "_ZTVN5realm4util22ExceptionWithBacktraceISt16invalid_argumentEE"]
pub static UTIL_INVALID_ARG_VTABLE: [Slot; 9] = [
    Slot(core::ptr::null()),
    Slot(TI_UTIL_INVALID_ARG.as_ptr().cast()),
    Slot(util_invalid_arg_d1 as *const u8),
    Slot(util_invalid_arg_d0 as *const u8),
    Slot(util_invalid_arg_what as *const u8),
    Slot(util_invalid_arg_message as *const u8),
    Slot((L::UtilInvalidArg_base as isize).wrapping_neg() as usize as *const u8),
    Slot(TI_UTIL_INVALID_ARG.as_ptr().cast()),
    Slot(util_invalid_arg_message_thunk as *const u8),
];

/// Sets the vptrs of the object and of its `ExceptionWithBacktraceBase`.
///
/// # Safety
/// `this` must be writable for a `util::invalid_argument`.
unsafe fn set_vptrs(this: *mut u8, primary: *const u8, base: *const u8) {
    // SAFETY: same contract.
    unsafe {
        this.cast::<*const u8>().write(primary);
        this.add(L::UtilInvalidArg_base).cast::<*const u8>().write(base);
    }
}

/// D2: most-derived vptr, the base vptr reset to the base's own vtable, then
/// `~std::string` (the materialized message), `~Backtrace`,
/// `~invalid_argument`.
///
/// # Safety
/// `this` must be a `util::invalid_argument` that is not used again.
#[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt16invalid_argumentED2Ev"]
pub unsafe extern "C" fn util_invalid_arg_d2(this: *mut u8) {
    // SAFETY: the members are constructed, and each is destroyed once.
    unsafe {
        set_vptrs(this, address_point(&UTIL_INVALID_ARG_VTABLE), address_point(&EWB_BASE_VTABLE));
        std_string_dispose(this.add(L::UtilInvalidArg_m_materialized_message));
        backtrace_d1(this.add(L::UtilInvalidArg_m_backtrace));
        std_invalid_argument_d2(this);
    }
}

/// D1 (no virtual bases, so the same as D2).
///
/// # Safety
/// As for [`util_invalid_arg_d2`].
#[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt16invalid_argumentED1Ev"]
pub unsafe extern "C" fn util_invalid_arg_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { util_invalid_arg_d2(this) }
}

/// D0: D1, then `operator delete(this, sizeof(util::invalid_argument))`.
///
/// # Safety
/// As for [`util_invalid_arg_d2`], and `this` must come from `operator new`.
#[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt16invalid_argumentED0Ev"]
pub unsafe extern "C" fn util_invalid_arg_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        util_invalid_arg_d2(this);
        operator_delete(this, L::UtilInvalidArg_SIZE);
    }
}

/// `what() const noexcept final`: `materialize_message()` on the base.
///
/// # Safety
/// `this` must be a constructed `util::invalid_argument`.
#[export_name = "_ZNK5realm4util22ExceptionWithBacktraceISt16invalid_argumentE4whatEv"]
pub unsafe extern "C" fn util_invalid_arg_what(this: *const u8) -> *const u8 {
    // SAFETY: same contract.
    unsafe { materialize_message(this.add(L::UtilInvalidArg_base)) }
}

/// `message() const noexcept`: `std::logic_error::what()`.
///
/// # Safety
/// `this` must be a constructed `util::invalid_argument`.
#[export_name = "_ZNK5realm4util22ExceptionWithBacktraceISt16invalid_argumentE7messageEv"]
pub unsafe extern "C" fn util_invalid_arg_message(this: *const u8) -> *const u8 {
    // SAFETY: same contract.
    unsafe { std_logic_error_what(this) }
}

/// Non-virtual thunk: `message()` called through the base subobject.
///
/// # Safety
/// `base` must be the `ExceptionWithBacktraceBase` of a constructed
/// `util::invalid_argument`.
#[export_name = "_ZThn16_NK5realm4util22ExceptionWithBacktraceISt16invalid_argumentE7messageEv"]
pub unsafe extern "C" fn util_invalid_arg_message_thunk(base: *const u8) -> *const u8 {
    // SAFETY: same contract.
    unsafe { std_logic_error_what(base.sub(L::UtilInvalidArg_base)) }
}

/// `throw util::invalid_argument(what)`, built as GCC inlines the
/// constructor: `std::invalid_argument(what)` (which may throw, freeing the
/// exception), the captured backtrace,
/// `m_has_materialized_message = false`, an empty `m_materialized_message`,
/// then the most-derived vptrs.
#[cold]
pub(crate) fn throw_util_invalid_argument(what: &'static CStr) -> ! {
    // SAFETY: the storage has the size of the exception that is built in it, and the
    // typeinfo and destructor are those of its class.
    unsafe {
        let pe = PendingException::new(L::UtilInvalidArg_SIZE);
        let e = pe.ptr();
        std_invalid_argument_c2(e, what.as_ptr().cast());
        backtrace_capture(e.add(L::UtilInvalidArg_m_backtrace));
        e.add(L::UtilInvalidArg_m_has_materialized_message).write(0);
        std_string_from_bytes(e.add(L::UtilInvalidArg_m_materialized_message), b"");
        let vtable = UTIL_INVALID_ARG_VTABLE.as_ptr().cast::<u8>();
        set_vptrs(e, address_point(&UTIL_INVALID_ARG_VTABLE), vtable.wrapping_add(L::UtilInvalidArg_vptr1));
        pe.throw(TI_UTIL_INVALID_ARG.as_ptr().cast(), util_invalid_arg_d1)
    }
}

// --- the unit ------------------------------------------------------------------

/// `std::tm util::localtime(std::time_t)`.
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZN5realm4util9localtimeEl"]
pub unsafe extern "C-unwind" fn util_localtime(ret: *mut Tm, time: i64) -> *mut Tm {
    // SAFETY: same contract.
    if unsafe { localtime_r(&time, ret) }.is_null() {
        throw_util_invalid_argument(c"localtime_r() failed");
    }
    ret
}

/// `std::tm util::gmtime(std::time_t)`.
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZN5realm4util6gmtimeEl"]
pub unsafe extern "C-unwind" fn util_gmtime(ret: *mut Tm, time: i64) -> *mut Tm {
    // SAFETY: same contract.
    if unsafe { gmtime_r(&time, ret) }.is_null() {
        throw_util_invalid_argument(c"gmtime_r() failed");
    }
    ret
}
