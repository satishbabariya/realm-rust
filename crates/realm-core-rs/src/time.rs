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

use crate::abi::layout as L;
use crate::thread::{EWB_BASE_VTABLE, TI_EWB_BASE};

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

extern "C" {
    fn localtime_r(t: *const i64, out: *mut u8) -> *mut u8;
    fn gmtime_r(t: *const i64, out: *mut u8) -> *mut u8;

    #[link_name = "_ZN5realm4util9BacktraceD1Ev"]
    fn backtrace_d1(this: *mut u8);
    /// `static Backtrace Backtrace::capture() noexcept` (sret).
    #[link_name = "_ZN5realm4util9Backtrace7captureEv"]
    fn backtrace_capture(out: *mut u8);
    #[link_name = "_ZNK5realm4util6detail26ExceptionWithBacktraceBase19materialize_messageEv"]
    fn materialize_message(base: *const u8) -> *const u8;
    #[link_name = "_ZNSt16invalid_argumentD2Ev"]
    fn std_invalid_argument_d2(this: *mut u8);
    #[link_name = "_ZNKSt11logic_error4whatEv"]
    fn std_logic_error_what(this: *const u8) -> *const u8;
    #[link_name = "_ZTISt16invalid_argument"]
    static TYPEINFO_STD_INVALID_ARGUMENT: u8;
    #[link_name = "_ZTVN10__cxxabiv121__vmi_class_type_infoE"]
    static VMI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
}

extern "C-unwind" {
    /// Builds the `std::logic_error` message string, which can throw.
    #[link_name = "_ZNSt16invalid_argumentC2EPKc"]
    fn std_invalid_argument_c2(this: *mut u8, what: *const u8);
}

const _: () = assert!(
    L::StdTm_SIZE == 56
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

#[inline(always)]
fn util_invalid_arg_vptrs() -> (*const u8, *const u8) {
    let vt = UTIL_INVALID_ARG_VTABLE.as_ptr() as *const u8;
    (vt.wrapping_add(L::UtilInvalidArg_vptr0), vt.wrapping_add(L::UtilInvalidArg_vptr1))
}

/// D2: most-derived vptr, the base vptr reset to the base's own vtable, then
/// `~std::string` (the materialized message), `~Backtrace`,
/// `~invalid_argument`.
#[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt16invalid_argumentED2Ev"]
pub unsafe extern "C" fn util_invalid_arg_d2(this: *mut u8) {
    let (vp0, _) = util_invalid_arg_vptrs();
    *(this as *mut *const u8) = vp0;
    *(this.add(L::UtilInvalidArg_base) as *mut *const u8) = (EWB_BASE_VTABLE.as_ptr() as *const u8).wrapping_add(16);
    crate::unicode::std_string_dispose(this.add(L::UtilInvalidArg_m_materialized_message));
    backtrace_d1(this.add(L::UtilInvalidArg_m_backtrace));
    std_invalid_argument_d2(this);
}

/// D1 (no virtual bases, so the same as D2).
#[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt16invalid_argumentED1Ev"]
pub unsafe extern "C" fn util_invalid_arg_d1(this: *mut u8) {
    util_invalid_arg_d2(this)
}

/// D0: D1, then `operator delete(this, sizeof(util::invalid_argument))`.
#[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt16invalid_argumentED0Ev"]
pub unsafe extern "C" fn util_invalid_arg_d0(this: *mut u8) {
    util_invalid_arg_d2(this);
    operator_delete(this, L::UtilInvalidArg_SIZE);
}

/// `what() const noexcept final`: `materialize_message()` on the base.
#[export_name = "_ZNK5realm4util22ExceptionWithBacktraceISt16invalid_argumentE4whatEv"]
pub unsafe extern "C" fn util_invalid_arg_what(this: *const u8) -> *const u8 {
    materialize_message(this.add(L::UtilInvalidArg_base))
}

/// `message() const noexcept`: `std::logic_error::what()`.
#[export_name = "_ZNK5realm4util22ExceptionWithBacktraceISt16invalid_argumentE7messageEv"]
pub unsafe extern "C" fn util_invalid_arg_message(this: *const u8) -> *const u8 {
    std_logic_error_what(this)
}

/// Non-virtual thunk: `message()` called through the base subobject.
#[export_name = "_ZThn16_NK5realm4util22ExceptionWithBacktraceISt16invalid_argumentE7messageEv"]
pub unsafe extern "C" fn util_invalid_arg_message_thunk(base: *const u8) -> *const u8 {
    std_logic_error_what(base.wrapping_sub(L::UtilInvalidArg_base))
}

/// `throw util::invalid_argument(what)`, built as GCC inlines the
/// constructor: `std::invalid_argument(what)` (which may throw, freeing the
/// exception), the base vptr, the captured backtrace,
/// `m_has_materialized_message = false`, an empty `m_materialized_message`,
/// then the most-derived vptrs. `what` is NUL-terminated.
#[cold]
pub(crate) unsafe fn throw_util_invalid_argument(what: &'static [u8]) -> ! {
    let pe = crate::cxx::PendingException::new(L::UtilInvalidArg_SIZE);
    let e = pe.ptr();
    std_invalid_argument_c2(e, what.as_ptr());
    *(e.add(L::UtilInvalidArg_base) as *mut *const u8) = (EWB_BASE_VTABLE.as_ptr() as *const u8).wrapping_add(16);
    backtrace_capture(e.add(L::UtilInvalidArg_m_backtrace));
    *e.add(L::UtilInvalidArg_m_has_materialized_message) = 0;
    let s = e.add(L::UtilInvalidArg_m_materialized_message);
    *(s as *mut *mut u8) = s.add(16);
    *(s.add(8) as *mut usize) = 0;
    *s.add(16) = 0;
    let (vp0, vp1) = util_invalid_arg_vptrs();
    *(e as *mut *const u8) = vp0;
    *(e.add(L::UtilInvalidArg_base) as *mut *const u8) = vp1;
    pe.throw(TI_UTIL_INVALID_ARG.as_ptr().cast(), util_invalid_arg_d1)
}

// --- the unit ------------------------------------------------------------------

/// `std::tm util::localtime(std::time_t)`.
#[export_name = "_ZN5realm4util9localtimeEl"]
pub unsafe extern "C-unwind" fn util_localtime(ret: *mut u8, time: i64) -> *mut u8 {
    if localtime_r(&time, ret).is_null() {
        throw_util_invalid_argument(b"localtime_r() failed\0");
    }
    ret
}

/// `std::tm util::gmtime(std::time_t)`.
#[export_name = "_ZN5realm4util6gmtimeEl"]
pub unsafe extern "C-unwind" fn util_gmtime(ret: *mut u8, time: i64) -> *mut u8 {
    if gmtime_r(&time, ret).is_null() {
        throw_util_invalid_argument(b"gmtime_r() failed\0");
    }
    ret
}
