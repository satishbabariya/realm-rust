//! Port of `upstream/src/realm/util/sha_crypto.cpp` (the OpenSSL branch,
//! which is the Linux build): `util::sha1`, `util::sha256`,
//! `util::hmac_sha224`, `util::hmac_sha256`.
//!
//! `sha1` / `sha256` run `message_digest`: `EVP_sha*()` is fetched first,
//! then `EVP_MD_CTX_new`, `EVP_DigestInit_ex(ctx, md, nullptr)`,
//! `EVP_DigestUpdate`, `EVP_DigestFinal_ex`, `EVP_MD_CTX_free`. A zero
//! return from any step frees the context and throws `util::runtime_error`
//! naming the step. The `REALM_ASSERT` on the output size is compiled out.
//! The HMACs are one `HMAC(EVP_sha2xx(), key, 32, in, in_len, out, &len)`.
//!
//! `Span<const uint8_t>` (dynamic extent) is passed as (data, size); the
//! fixed-extent spans are a bare pointer.
//!
//! `util::runtime_error` is `ExceptionWithBacktrace<std::runtime_error>`.
//! sha_crypto.o is the first archive member to emit its vtable, RTTI,
//! destructors, `what`, `message` and the `message` thunk (uri.o is the
//! other), so they are defined here strongly, as time.rs does for
//! `util::invalid_argument`.

use crate::abi::layout as L;
use crate::thread::{EWB_BASE_VTABLE, TI_EWB_BASE};

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

extern "C" {
    fn EVP_sha1() -> *const u8;
    fn EVP_sha224() -> *const u8;
    fn EVP_sha256() -> *const u8;
    fn EVP_MD_CTX_new() -> *mut u8;
    fn EVP_MD_CTX_free(ctx: *mut u8);
    fn EVP_DigestInit_ex(ctx: *mut u8, md: *const u8, engine: *mut u8) -> i32;
    fn EVP_DigestUpdate(ctx: *mut u8, d: *const u8, n: usize) -> i32;
    fn EVP_DigestFinal_ex(ctx: *mut u8, out: *mut u8, n: *mut u32) -> i32;
    fn HMAC(
        md: *const u8,
        key: *const u8,
        key_len: i32,
        d: *const u8,
        n: usize,
        out: *mut u8,
        out_len: *mut u32,
    ) -> *mut u8;

    #[link_name = "_ZN5realm4util9BacktraceD1Ev"]
    fn backtrace_d1(this: *mut u8);
    #[link_name = "_ZN5realm4util9Backtrace7captureEv"]
    fn backtrace_capture(out: *mut u8);
    #[link_name = "_ZNK5realm4util6detail26ExceptionWithBacktraceBase19materialize_messageEv"]
    fn materialize_message(base: *const u8) -> *const u8;
    #[link_name = "_ZNSt13runtime_errorD2Ev"]
    fn std_runtime_error_d2(this: *mut u8);
    #[link_name = "_ZNKSt13runtime_error4whatEv"]
    fn std_runtime_error_what(this: *const u8) -> *const u8;
    #[link_name = "_ZTISt13runtime_error"]
    static TYPEINFO_STD_RUNTIME_ERROR: u8;
    #[link_name = "_ZTVN10__cxxabiv121__vmi_class_type_infoE"]
    static VMI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
}

extern "C-unwind" {
    /// Copies the message into a COW string, which can throw.
    #[link_name = "_ZNSt13runtime_errorC1EPKc"]
    fn std_runtime_error_c1(this: *mut u8, what: *const u8);
    #[link_name = "_ZNSt13runtime_errorC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn std_runtime_error_c1_string(this: *mut u8, what: *const u8);
}

const _: () = assert!(
    L::StdRuntimeError_SIZE == 16
        && L::UtilRuntimeError_SIZE == 88
        && L::UtilRuntimeError_base == 16
        && L::UtilRuntimeError_vptr0 == 16
        && L::UtilRuntimeError_vptr1 == 64
);

// --- util::runtime_error = ExceptionWithBacktrace<std::runtime_error> ---

#[export_name = "_ZTSN5realm4util22ExceptionWithBacktraceISt13runtime_errorEE"]
pub static TS_UTIL_RUNTIME_ERROR: [u8; 57] = *b"N5realm4util22ExceptionWithBacktraceISt13runtime_errorEE\0";

/// `__vmi_class_type_info`: flags 0, two public non-virtual bases,
/// `std::runtime_error` at 0 and `ExceptionWithBacktraceBase` at 16.
#[export_name = "_ZTIN5realm4util22ExceptionWithBacktraceISt13runtime_errorEE"]
pub static TI_UTIL_RUNTIME_ERROR: [Slot; 7] = [
    Slot((&raw const VMI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_UTIL_RUNTIME_ERROR.as_ptr()),
    Slot(0x2_0000_0000usize as *const u8),
    Slot(&raw const TYPEINFO_STD_RUNTIME_ERROR),
    Slot(0x2usize as *const u8),
    Slot(TI_EWB_BASE.as_ptr().cast()),
    Slot(((L::UtilRuntimeError_base << 8) | 0x2) as *const u8),
];

/// Primary group: offset-to-top, typeinfo, D1, D0, `what`, `message`.
/// Secondary group (`ExceptionWithBacktraceBase` at 16): -16, typeinfo,
/// `message` thunk.
#[export_name = "_ZTVN5realm4util22ExceptionWithBacktraceISt13runtime_errorEE"]
pub static UTIL_RUNTIME_ERROR_VTABLE: [Slot; 9] = [
    Slot(core::ptr::null()),
    Slot(TI_UTIL_RUNTIME_ERROR.as_ptr().cast()),
    Slot(util_runtime_error_d1 as *const u8),
    Slot(util_runtime_error_d0 as *const u8),
    Slot(util_runtime_error_what as *const u8),
    Slot(util_runtime_error_message as *const u8),
    Slot((L::UtilRuntimeError_base as isize).wrapping_neg() as usize as *const u8),
    Slot(TI_UTIL_RUNTIME_ERROR.as_ptr().cast()),
    Slot(util_runtime_error_message_thunk as *const u8),
];

#[inline(always)]
fn util_runtime_error_vptrs() -> (*const u8, *const u8) {
    let vt = UTIL_RUNTIME_ERROR_VTABLE.as_ptr() as *const u8;
    (vt.wrapping_add(L::UtilRuntimeError_vptr0), vt.wrapping_add(L::UtilRuntimeError_vptr1))
}

/// D2: most-derived vptr, the base vptr reset to the base's own vtable, then
/// `~std::string` (the materialized message), `~Backtrace`,
/// `~runtime_error`.
#[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt13runtime_errorED2Ev"]
pub unsafe extern "C" fn util_runtime_error_d2(this: *mut u8) {
    let (vp0, _) = util_runtime_error_vptrs();
    *(this as *mut *const u8) = vp0;
    *(this.add(L::UtilRuntimeError_base) as *mut *const u8) =
        (EWB_BASE_VTABLE.as_ptr() as *const u8).wrapping_add(16);
    crate::unicode::std_string_dispose(this.add(L::UtilRuntimeError_m_materialized_message));
    backtrace_d1(this.add(L::UtilRuntimeError_m_backtrace));
    std_runtime_error_d2(this);
}

/// D1 (no virtual bases, so the same as D2).
#[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt13runtime_errorED1Ev"]
pub unsafe extern "C" fn util_runtime_error_d1(this: *mut u8) {
    util_runtime_error_d2(this)
}

/// D0: D1, then `operator delete(this, sizeof(util::runtime_error))`.
#[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt13runtime_errorED0Ev"]
pub unsafe extern "C" fn util_runtime_error_d0(this: *mut u8) {
    util_runtime_error_d2(this);
    operator_delete(this, L::UtilRuntimeError_SIZE);
}

/// `what() const noexcept final`: `materialize_message()` on the base.
#[export_name = "_ZNK5realm4util22ExceptionWithBacktraceISt13runtime_errorE4whatEv"]
pub unsafe extern "C" fn util_runtime_error_what(this: *const u8) -> *const u8 {
    materialize_message(this.add(L::UtilRuntimeError_base))
}

/// `message() const noexcept`: `std::runtime_error::what()`.
#[export_name = "_ZNK5realm4util22ExceptionWithBacktraceISt13runtime_errorE7messageEv"]
pub unsafe extern "C" fn util_runtime_error_message(this: *const u8) -> *const u8 {
    std_runtime_error_what(this)
}

/// Non-virtual thunk: `message()` called through the base subobject.
#[export_name = "_ZThn16_NK5realm4util22ExceptionWithBacktraceISt13runtime_errorE7messageEv"]
pub unsafe extern "C" fn util_runtime_error_message_thunk(base: *const u8) -> *const u8 {
    std_runtime_error_what(base.wrapping_sub(L::UtilRuntimeError_base))
}

/// The body of `util::runtime_error`'s constructors, after the
/// `std::runtime_error` base has been built at `e`: the base vptr, the
/// captured backtrace, `m_has_materialized_message = false`, an empty
/// `m_materialized_message`, then the most-derived vptrs.
unsafe fn util_runtime_error_finish(e: *mut u8) {
    *(e.add(L::UtilRuntimeError_base) as *mut *const u8) = (EWB_BASE_VTABLE.as_ptr() as *const u8).wrapping_add(16);
    backtrace_capture(e.add(L::UtilRuntimeError_m_backtrace));
    *e.add(L::UtilRuntimeError_m_has_materialized_message) = 0;
    let s = e.add(L::UtilRuntimeError_m_materialized_message);
    *(s.add(L::StdString_ptr) as *mut *mut u8) = s.add(L::StdString_local_buf);
    *(s.add(L::StdString_len) as *mut usize) = 0;
    *s.add(L::StdString_local_buf) = 0;
    let (vp0, vp1) = util_runtime_error_vptrs();
    *(e as *mut *const u8) = vp0;
    *(e.add(L::UtilRuntimeError_base) as *mut *const u8) = vp1;
}

/// `throw util::runtime_error(what)`, built as GCC inlines the constructor:
/// `std::runtime_error(what)` (which may throw, freeing the exception), then
/// the rest of the body. `what` is NUL-terminated.
#[cold]
pub(crate) unsafe fn throw_util_runtime_error(what: &'static core::ffi::CStr) -> ! {
    let pe = crate::cxx::PendingException::new(L::UtilRuntimeError_SIZE);
    let e = pe.ptr();
    std_runtime_error_c1(e, what.as_ptr() as *const u8);
    util_runtime_error_finish(e);
    pe.throw(TI_UTIL_RUNTIME_ERROR.as_ptr().cast(), util_runtime_error_d1)
}

/// `ExceptionWithBacktrace<std::runtime_error>(std::string&&)` into the
/// allocated exception `e`: `std::runtime_error(const std::string&)` (a copy;
/// the argument is left as it is), then the rest of the body.
pub(crate) unsafe fn util_runtime_error_ctor_string(e: *mut u8, what: *const u8) {
    std_runtime_error_c1_string(e, what);
    util_runtime_error_finish(e);
}

/// `__cxa_throw` of a `util::runtime_error` constructed in `pe`.
pub(crate) unsafe fn throw_constructed_util_runtime_error(pe: crate::cxx::PendingException) -> ! {
    pe.throw(TI_UTIL_RUNTIME_ERROR.as_ptr().cast(), util_runtime_error_d1)
}

// --- the unit ------------------------------------------------------------------

/// `message_digest` (unnamed namespace), inlined into `sha1` / `sha256`.
unsafe fn message_digest(md: *const u8, input: *const u8, n: usize, out: *mut u8) {
    let ctx = EVP_MD_CTX_new();
    if EVP_DigestInit_ex(ctx, md, core::ptr::null_mut()) == 0 {
        EVP_MD_CTX_free(ctx);
        throw_util_runtime_error(c"EVP_DigestInit() failed");
    }
    if EVP_DigestUpdate(ctx, input, n) == 0 {
        EVP_MD_CTX_free(ctx);
        throw_util_runtime_error(c"EVP_DigestUpdate() failed");
    }
    let mut output_size: u32 = 0;
    let rc = EVP_DigestFinal_ex(ctx, out, &mut output_size);
    EVP_MD_CTX_free(ctx);
    if rc == 0 {
        throw_util_runtime_error(c"EVP_DigestFinal_ex() failed");
    }
}

/// `void sha1(const char* in_buffer, size_t in_buffer_size, unsigned char* out_buffer)`.
#[export_name = "_ZN5realm4util4sha1EPKcmPh"]
pub unsafe extern "C-unwind" fn sha1(input: *const u8, n: usize, out: *mut u8) {
    let md = EVP_sha1();
    message_digest(md, input, n, out)
}

/// `void sha256(const char* in_buffer, size_t in_buffer_size, unsigned char* out_buffer)`.
#[export_name = "_ZN5realm4util6sha256EPKcmPh"]
pub unsafe extern "C-unwind" fn sha256(input: *const u8, n: usize, out: *mut u8) {
    let md = EVP_sha256();
    message_digest(md, input, n, out)
}

/// `void hmac_sha224(Span<const uint8_t> in, Span<uint8_t, 28> out, Span<const uint8_t, 32> key)`.
#[export_name = "_ZN5realm4util11hmac_sha224ENS0_4SpanIKhLm18446744073709551615EEENS1_IhLm28EEENS1_IS2_Lm32EEE"]
pub unsafe extern "C" fn hmac_sha224(input: *const u8, n: usize, out: *mut u8, key: *const u8) {
    let mut len: u32 = 0;
    HMAC(EVP_sha224(), key, 32, input, n, out, &mut len);
}

/// `void hmac_sha256(Span<const uint8_t> in, Span<uint8_t, 32> out, Span<const uint8_t, 32> key)`.
#[export_name = "_ZN5realm4util11hmac_sha256ENS0_4SpanIKhLm18446744073709551615EEENS1_IhLm32EEENS1_IS2_Lm32EEE"]
pub unsafe extern "C" fn hmac_sha256(input: *const u8, n: usize, out: *mut u8, key: *const u8) {
    let mut len: u32 = 0;
    HMAC(EVP_sha256(), key, 32, input, n, out, &mut len);
}
