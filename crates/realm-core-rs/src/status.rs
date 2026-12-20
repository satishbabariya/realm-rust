//! Port of `upstream/src/realm/status.cpp`: `Status::ErrorInfo`'s
//! constructor, `Status::ErrorInfo::create`, and `operator<<(ostream&,
//! const Status&)`.
//!
//! `ErrorInfo` is `{ atomic<uint32_t> m_refs; ErrorCodes::Error m_code;
//! std::string m_reason; }` (40 bytes). The reason is move-constructed, as
//! libstdc++ does it: a heap string's pointer and capacity are stolen; a
//! short (SSO) one has `len + 1` bytes copied into the local buffer. The
//! source is left empty either way.
//!
//! `create` allocates the `ErrorInfo` (`new(40)`) and binds it to the
//! returned `bind_ptr`, which bumps `m_refs` to 1 with a locked add.
//! `REALM_ASSERT(code != OK)` is compiled out (assertions off).
//!
//! `operator<<` writes `code_string()`, `": "`, `reason()`. The header-inline
//! `reason()` returns a function-local `static const std::string empty` for
//! an OK status; that object is constant-initialized and first emitted by
//! exceptions.o (a `STB_GNU_UNIQUE` symbol), so only its guard / `atexit`
//! registration is mirrored here.

use crate::abi::layout as L;
use core::sync::atomic::{AtomicU32, AtomicU8, Ordering};

extern "C" {
    fn __cxa_guard_acquire(g: *mut u64) -> i32;
    fn __cxa_guard_release(g: *mut u64);
    fn __cxa_atexit(f: unsafe extern "C" fn(*mut u8), obj: *mut u8, dso: *mut u8) -> i32;
    static __dso_handle: u8;

    #[link_name = "_ZN5realm10ErrorCodes12error_stringENS0_5ErrorE"]
    fn error_string(code: i32) -> StrView;
    #[link_name = "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEED1Ev"]
    fn std_string_d1(s: *mut u8);
    #[link_name = "_ZZNK5realm6Status6reasonB5cxx11EvE5empty"]
    static mut REASON_EMPTY: [u64; 4];
    #[link_name = "_ZGVZNK5realm6Status6reasonB5cxx11EvE5empty"]
    static mut REASON_EMPTY_GUARD: u64;
}

extern "C-unwind" {
    #[link_name = "_ZSt16__ostream_insertIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_PKS3_l"]
    fn ostream_insert(out: *mut u8, s: *const u8, n: isize) -> *mut u8;
}

/// `std::string_view` returned in RAX (size) / RDX (data).
#[repr(C)]
pub struct StrView {
    len: usize,
    data: *const u8,
}

const ERRORINFO_M_CODE: usize = 4;

const _: () = assert!(
    L::StatusErrorInfo_SIZE == 40
        && L::StatusErrorInfo_m_refs == 0
        && L::StatusErrorInfo_m_reason == 8
        && L::StdString_SIZE == 32
        && L::StdString_ptr == 0
        && L::StdString_len == 8
        && L::StdString_local_buf == 16
        && L::StdString_heap_capacity == 16
);

/// libstdc++'s `basic_string(basic_string&&)` from `src` into `dst`.
unsafe fn std_string_move_construct(dst: *mut u8, src: *mut u8) {
    let dst_local = dst.add(L::StdString_local_buf);
    let src_local = src.add(L::StdString_local_buf);
    let src_ptr = *(src as *const *mut u8);
    let len = *(src.add(L::StdString_len) as *const usize);
    *(dst as *mut *mut u8) = dst_local;
    if src_ptr == src_local {
        core::ptr::copy_nonoverlapping(src_local, dst_local, len + 1);
    } else {
        *(dst as *mut *mut u8) = src_ptr;
        *(dst.add(L::StdString_heap_capacity) as *mut usize) =
            *(src.add(L::StdString_heap_capacity) as *const usize);
    }
    *(dst.add(L::StdString_len) as *mut usize) = len;
    *(src as *mut *mut u8) = src_local;
    *(src.add(L::StdString_len) as *mut usize) = 0;
    *src_local = 0;
}

/// `Status::ErrorInfo::ErrorInfo(ErrorCodes::Error, std::string&&)`.
#[export_name = "_ZN5realm6Status9ErrorInfoC1ENS_10ErrorCodes5ErrorEONSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C" fn error_info_c1(this: *mut u8, code: i32, reason: *mut u8) {
    *(this.add(ERRORINFO_M_CODE) as *mut i32) = code;
    *(this.add(L::StatusErrorInfo_m_refs) as *mut u32) = 0;
    std_string_move_construct(this.add(L::StatusErrorInfo_m_reason), reason);
}

/// Base-object constructor: identical.
#[export_name = "_ZN5realm6Status9ErrorInfoC2ENS_10ErrorCodes5ErrorEONSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C" fn error_info_c2(this: *mut u8, code: i32, reason: *mut u8) {
    error_info_c1(this, code, reason)
}

/// `static bind_ptr<ErrorInfo> create(ErrorCodes::Error, std::string&&)`
/// (sret: the `bind_ptr` is one pointer).
#[export_name = "_ZN5realm6Status9ErrorInfo6createENS_10ErrorCodes5ErrorEONSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn error_info_create(ret: *mut *mut u8, code: i32, reason: *mut u8) -> *mut *mut u8 {
    let info = crate::cxx::operator_new(L::StatusErrorInfo_SIZE);
    error_info_c1(info, code, reason);
    (*(info.add(L::StatusErrorInfo_m_refs) as *const AtomicU32)).fetch_add(1, Ordering::SeqCst);
    *ret = info;
    ret
}

/// `std::ostream& operator<<(std::ostream&, const Status&)`. A `Status` is
/// one `bind_ptr<ErrorInfo>` (null for OK).
#[export_name = "_ZN5realmlsERSoRKNS_6StatusE"]
pub unsafe extern "C-unwind" fn status_insert(out: *mut u8, status: *const *const u8) -> *mut u8 {
    let info = *status;
    let code = if info.is_null() { 0 } else { *(info.add(ERRORINFO_M_CODE) as *const i32) };
    let name = error_string(code);
    ostream_insert(out, name.data, name.len as isize);
    let o = ostream_insert(out, b": ".as_ptr(), 2);
    let guard = &raw mut REASON_EMPTY_GUARD;
    if AtomicU8::from_ptr(guard as *mut u8).load(Ordering::Acquire) == 0 && __cxa_guard_acquire(guard) != 0 {
        __cxa_atexit(std_string_d1, (&raw mut REASON_EMPTY).cast(), (&raw const __dso_handle).cast_mut());
        __cxa_guard_release(guard);
    }
    let s: *const u8 = if info.is_null() { (&raw const REASON_EMPTY).cast() } else { info.add(L::StatusErrorInfo_m_reason) };
    ostream_insert(o, *(s as *const *const u8), *(s.add(L::StdString_len) as *const usize) as isize);
    out
}
