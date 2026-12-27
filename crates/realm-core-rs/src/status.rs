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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::offset_of;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new, StdStringObj};
use crate::error_codes::error_string;
use crate::libstdcxx::StdString;

extern "C" {
    fn __cxa_guard_acquire(g: *mut u64) -> i32;
    fn __cxa_guard_release(g: *mut u64);
    fn __cxa_atexit(f: unsafe extern "C" fn(*mut u8), obj: *mut u8, dso: *mut u8) -> i32;
    static __dso_handle: u8;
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

/// A C++ `Status::ErrorInfo`.
#[repr(C)]
pub struct ErrorInfo {
    refs: AtomicU32,
    code: i32,
    reason: StdString,
}
const _: () = assert!(size_of::<ErrorInfo>() == L::StatusErrorInfo_SIZE);
const _: () = assert!(offset_of!(ErrorInfo, refs) == L::StatusErrorInfo_m_refs);
const _: () = assert!(offset_of!(ErrorInfo, reason) == L::StatusErrorInfo_m_reason);

/// `Status::ErrorInfo::ErrorInfo(ErrorCodes::Error, std::string&&)`.
///
/// # Safety
/// `this` must be writable, and `reason` a constructed `std::string`. It is left empty.
#[export_name = "_ZN5realm6Status9ErrorInfoC1ENS_10ErrorCodes5ErrorEONSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C" fn error_info_c1(this: *mut ErrorInfo, code: i32, reason: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        (&raw mut (*this).refs).write(AtomicU32::new(0));
        (&raw mut (*this).code).write(code);
        StdString::move_construct(&raw mut (*this).reason, reason.cast());
    }
}

/// Base-object constructor: identical.
///
/// # Safety
/// As for [`error_info_c1`].
#[export_name = "_ZN5realm6Status9ErrorInfoC2ENS_10ErrorCodes5ErrorEONSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C" fn error_info_c2(this: *mut ErrorInfo, code: i32, reason: *mut u8) {
    // SAFETY: same contract.
    unsafe { error_info_c1(this, code, reason) }
}

/// `static bind_ptr<ErrorInfo> create(ErrorCodes::Error, std::string&&)`
/// (sret: the `bind_ptr` is one pointer).
///
/// # Safety
/// `ret` must be writable, and `reason` a constructed `std::string`. It is left empty.
#[export_name = "_ZN5realm6Status9ErrorInfo6createENS_10ErrorCodes5ErrorEONSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn error_info_create(ret: *mut *mut u8, code: i32, reason: *mut u8) -> *mut *mut u8 {
    // SAFETY: same contract. The new block has room for the object.
    unsafe {
        let info = operator_new(size_of::<ErrorInfo>()).cast::<ErrorInfo>(); // Throws
        error_info_c1(info, code, reason);
        (*info).refs.fetch_add(1, Ordering::SeqCst);
        ret.write(info.cast());
    }
    ret
}

/// A C++ `Status` that Rust owns: null for OK.
#[repr(transparent)]
pub(crate) struct Status(*mut u8);

impl Status {
    pub(crate) const OK: Self = Status(null_mut());

    pub(crate) fn is_ok(&self) -> bool {
        self.0.is_null()
    }

    /// `Status(code, reason)`.
    pub(crate) fn new(code: i32, reason: &[u8]) -> Self {
        let mut status = Status(null_mut());
        let mut text = StdStringObj::new();
        // SAFETY: the string stays in place, and is empty after the call.
        unsafe {
            text.construct(|text| StdString::construct_from(text.cast(), reason)); // Throws
            error_info_create(&mut status.0, code, text.ptr()); // Throws
        }
        status
    }

    /// The status as C++ sees it. It can be moved from.
    pub(crate) fn as_mut_ptr(&mut self) -> *mut *mut u8 {
        &mut self.0
    }
}

impl Clone for Status {
    fn clone(&self) -> Self {
        // SAFETY: the status has a reference to the object, unless it is null.
        if let Some(info) = unsafe { self.0.cast::<ErrorInfo>().as_ref() } {
            info.refs.fetch_add(1, Ordering::Relaxed);
        }
        Status(self.0)
    }
}

impl Drop for Status {
    /// `~bind_ptr<ErrorInfo>()`.
    fn drop(&mut self) {
        let info = self.0.cast::<ErrorInfo>();
        // SAFETY: the status has a reference to the object, which is not null. The last
        // one deletes it.
        unsafe {
            if !info.is_null() && (*info).refs.fetch_sub(1, Ordering::AcqRel) == 1 {
                StdString::destroy(&raw mut (*info).reason);
                operator_delete(info.cast(), size_of::<ErrorInfo>());
            }
        }
    }
}

/// `static const std::string empty` of `Status::reason()`. The first call
/// registers its destructor.
fn empty_reason() -> &'static StdString {
    // SAFETY: the guard makes one thread do the registration. The string is constant until
    // the process exits.
    unsafe {
        let guard = &raw mut REASON_EMPTY_GUARD;
        let initialized = AtomicU8::from_ptr(guard.cast()).load(Ordering::Acquire) != 0;
        if !initialized && __cxa_guard_acquire(guard) != 0 {
            __cxa_atexit(std_string_d1, (&raw mut REASON_EMPTY).cast(), (&raw const __dso_handle).cast_mut());
            __cxa_guard_release(guard);
        }
        &*(&raw const REASON_EMPTY).cast()
    }
}

/// `std::ostream& operator<<(std::ostream&, const Status&)`. A `Status` is
/// one `bind_ptr<ErrorInfo>` (null for OK).
///
/// # Safety
/// `out` must be a constructed `std::ostream`.
#[export_name = "_ZN5realmlsERSoRKNS_6StatusE"]
pub unsafe extern "C-unwind" fn status_insert(out: *mut u8, status: &Option<&ErrorInfo>) -> *mut u8 {
    let code = status.map_or(0, |info| info.code);
    let name = error_string(code);
    // SAFETY: same contract. The name of a code is a constant.
    unsafe {
        ostream_insert(out, name.data, name.len as isize); // Throws
        ostream_insert(out, b": ".as_ptr(), 2); // Throws
        let empty = empty_reason();
        let reason = status.map_or(empty, |info| &info.reason).as_bytes();
        ostream_insert(out, reason.as_ptr(), reason.len() as isize); // Throws
    }
    out
}
