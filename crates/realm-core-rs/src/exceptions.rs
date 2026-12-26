//! Port of `realm/exceptions.cpp`: realm's exception hierarchy.
//!
//! Every class derives (singly) from `std::exception` through
//! `realm::Exception`, whose only member is a `Status` (one
//! `bind_ptr<Status::ErrorInfo>`, null for OK) at offset 8. exceptions.o
//! anchors the vtables, RTTI and destructors of 34 classes; they are defined
//! here with GCC's layout:
//!
//! * typeinfo: `__si_class_type_info` `{vptr, name, base typeinfo}`;
//! * vtable: `{offset-to-top 0, typeinfo, D1, D0, Exception::what}` (no class
//!   overrides `what`);
//! * D2 (= D1): reset the vptr to `Exception`'s, unbind the status (a locked
//!   decrement; the last reference disposes the reason string and deletes
//!   the 40-byte `ErrorInfo`), then `std::exception::~exception`. D0 adds a
//!   sized delete. `FileAccessError` first disposes its `m_path`.
//!
//! The constructors build the status as the C++ does, including the
//! temporary `std::string` that `Status(code, string_view)` makes and moves
//! into `ErrorInfo::create`, so allocation sizes and order match.
//! `exception_to_status()` must rethrow and catch C++ exceptions by type,
//! which Rust cannot do; its frame is the GCC code for the `try`/`catch`
//! (in `global_asm!`, with its LSDA), and each handler's body is Rust.
//!
//! The function-local `static const std::string empty` of the header-inline
//! `Status::reason()` (and its guard) are comdat objects that exceptions.o
//! is the first archive member to emit; they are emitted here the same way.

use crate::abi::layout as L;
use crate::cxx::{operator_new, StdStringObj};
use crate::file_mapper::{printable_int, printable_str};
use crate::status::error_info_create;
use crate::unicode::std_string_dispose;
use core::sync::atomic::{AtomicU32, AtomicU8, Ordering};

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZNSt9exceptionD2Ev"]
    fn std_exception_d2(this: *mut u8);
    #[link_name = "_ZTISt9exception"]
    static STD_EXCEPTION_TI: u8;
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];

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

    #[link_name = "_ZN5realm10ErrorCodes12error_stringENS0_5ErrorE"]
    fn error_string(code: i32) -> StrView;
    #[link_name = "_ZN5realm10ErrorCodes16error_categoriesENS0_5ErrorE"]
    fn error_categories(code: i32) -> u32;
    fn strlen(s: *const u8) -> usize;
}

extern "C-unwind" {
    #[link_name = "_ZSt19__throw_logic_errorPKc"]
    fn throw_logic_error(what: *const u8) -> !;
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
    #[link_name = "_ZSt17__throw_bad_allocv"]
    fn throw_bad_alloc() -> !;
    #[link_name = "_ZN5realm4util6formatB5cxx11EPKcSt16initializer_listINS0_9PrintableEE"]
    fn util_format(out: *mut u8, fmt: *const u8, list: *const u8, len: usize);
    #[link_name = "_ZN5realm4util8demangleERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn util_demangle(ret: *mut u8, mangled: *const u8) -> *mut u8;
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
const UNREACHABLE_LINE: i64 = 82;
const EXCEPTIONS_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/exceptions.cpp\0");

const _: () = assert!(
    L::Exception_SIZE == 16
        && L::Exception_m_status == 8
        && L::LogicError_SIZE == L::Exception_SIZE
        && L::InvalidArgument_SIZE == L::Exception_SIZE
        && L::InvalidTableRef_SIZE == L::Exception_SIZE
        && L::InvalidQueryArgError_SIZE == L::Exception_SIZE
        && L::SystemError_SIZE == L::Exception_SIZE
        && L::AddressSpaceExhausted_SIZE == L::Exception_SIZE
        && L::UnsupportedFileFormatVersion_SIZE == 24
        && L::UnsupportedFileFormatVersion_source_version == 16
        && L::OutOfBounds_SIZE == 32
        && L::OutOfBounds_index == 16
        && L::OutOfBounds_size == 24
        && L::FileAccessError_SIZE == 56
        && L::FileAccessError_m_path == 16
        && L::FileAccessError_m_errno == 48
        && L::StatusErrorInfo_SIZE == 40
        && L::StatusErrorInfo_m_refs == 0
        && L::StatusErrorInfo_m_reason == 8
        && L::StdString_SIZE == 32
        && L::StdString_ptr == 0
        && L::StdString_len == 8
        && L::StdString_local_buf == 16
        && L::StdString_heap_capacity == 16
        && L::StdString_local_capacity == 15
        && L::ErrorCategory_SIZE == 4
        && L::Printable_SIZE == 24
        && L::Printable_m_type == 0
        && L::Printable_m_uint == 8
        && L::Printable_m_callback_data == 8
        && L::Printable_m_callback_fn == 16
        && L::StringView_len_then_ptr
);

const fn name_bytes<const N: usize>(s: &str) -> [u8; N] {
    let b = s.as_bytes();
    let mut out = [0u8; N];
    let mut i = 0;
    while i < N {
        out[i] = b[i];
        i += 1;
    }
    out
}

/// `vptr` value for a vtable: its address point, past offset-to-top and
/// typeinfo.
fn vptr(vtable: &[Slot; 5]) -> *const u8 {
    (vtable.as_ptr() as *const u8).wrapping_add(16)
}

unsafe fn set_vptr(this: *mut u8, vtable: &[Slot; 5]) {
    *(this as *mut *const u8) = vptr(vtable);
}

/// Emits a class's name, typeinfo and vtable and its D2/D1/D0, in a module
/// named after the class. `$nested` is the mangled nested name without the
/// closing `E` (e.g. `"N5realm11KeyNotFound"`).
macro_rules! exception_class {
    ($m:ident, $nested:literal, $base_ti:expr, $size:expr, $d2:path) => {
        #[allow(non_snake_case)]
        pub mod $m {
            use super::*;

            const NAME: &str = concat!($nested, "E\0");
            #[export_name = concat!("_ZTS", $nested, "E")]
            pub static TS: [u8; NAME.len()] = name_bytes(NAME);

            #[export_name = concat!("_ZTI", $nested, "E")]
            pub static TI: [Slot; 3] = [
                Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
                Slot(TS.as_ptr()),
                Slot($base_ti),
            ];

            #[export_name = concat!("_ZTV", $nested, "E")]
            pub static VTABLE: [Slot; 5] = [
                Slot(core::ptr::null()),
                Slot(TI.as_ptr().cast()),
                Slot(d1 as *const u8),
                Slot(d0 as *const u8),
                Slot(exception_what as *const u8),
            ];

            #[export_name = concat!("_Z", $nested, "D2Ev")]
            pub unsafe extern "C" fn d2(this: *mut u8) {
                $d2(this)
            }

            #[export_name = concat!("_Z", $nested, "D1Ev")]
            pub unsafe extern "C" fn d1(this: *mut u8) {
                $d2(this)
            }

            #[export_name = concat!("_Z", $nested, "D0Ev")]
            pub unsafe extern "C" fn d0(this: *mut u8) {
                $d2(this);
                operator_delete(this, $size);
            }
        }
    };
}

macro_rules! ti {
    ($m:ident) => {
        $m::TI.as_ptr().cast::<u8>()
    };
}

exception_class!(Exception, "N5realm9Exception", (&raw const STD_EXCEPTION_TI).cast::<u8>(), L::Exception_SIZE, exception_d2);

exception_class!(UnsupportedFileFormatVersion, "N5realm28UnsupportedFileFormatVersion", ti!(Exception), L::UnsupportedFileFormatVersion_SIZE, exception_d2);
exception_class!(KeyAlreadyUsed, "N5realm14KeyAlreadyUsed", ti!(Exception), L::Exception_SIZE, exception_d2);
exception_class!(LogicError, "N5realm10LogicError", ti!(Exception), L::Exception_SIZE, exception_d2);
exception_class!(RuntimeError, "N5realm12RuntimeError", ti!(Exception), L::Exception_SIZE, exception_d2);
// `c_api::NotClonable` (c_api/types.hpp), thrown by `WrapC::clone()`.
exception_class!(NotClonable, "N5realm5c_api11NotClonable", ti!(RuntimeError), L::Exception_SIZE, exception_d2);

exception_class!(MaximumFileSizeExceeded, "N5realm23MaximumFileSizeExceeded", ti!(RuntimeError), L::Exception_SIZE, exception_d2);
exception_class!(OutOfDiskSpace, "N5realm14OutOfDiskSpace", ti!(RuntimeError), L::Exception_SIZE, exception_d2);
exception_class!(MultipleSyncAgents, "N5realm18MultipleSyncAgents", ti!(RuntimeError), L::Exception_SIZE, exception_d2);
exception_class!(AddressSpaceExhausted, "N5realm21AddressSpaceExhausted", ti!(RuntimeError), L::Exception_SIZE, exception_d2);
exception_class!(NoSubscriptionForWrite, "N5realm22NoSubscriptionForWrite", ti!(RuntimeError), L::Exception_SIZE, exception_d2);
exception_class!(ObjectAlreadyExists, "N5realm19ObjectAlreadyExists", ti!(RuntimeError), L::Exception_SIZE, exception_d2);
exception_class!(FileAccessError, "N5realm15FileAccessError", ti!(RuntimeError), L::FileAccessError_SIZE, file_access_error_d2);
// Emitted (weak) only by encrypted_file_mapping.o; alloc_slab.o has the typeinfo.
exception_class!(DecryptionFailed, "N5realm4util16DecryptionFailed", ti!(FileAccessError), L::FileAccessError_SIZE, file_access_error_d2);
// Header-only; alloc_slab.o was the first object to emit it (also db.o,
// group.o).
exception_class!(InvalidDatabase, "N5realm15InvalidDatabase", ti!(FileAccessError), L::InvalidDatabase_SIZE, invalid_database_d2);
// Header-only (db.hpp); db.o was the first object to emit them.
exception_class!(IncompatibleLockFile, "N5realm20IncompatibleLockFile", ti!(FileAccessError), L::FileAccessError_SIZE, incompatible_lock_file_d2);
exception_class!(IncompatibleHistories, "N5realm21IncompatibleHistories", ti!(FileAccessError), L::FileAccessError_SIZE, incompatible_histories_d2);
exception_class!(FileFormatUpgradeRequired, "N5realm25FileFormatUpgradeRequired", ti!(FileAccessError), L::FileAccessError_SIZE, file_format_upgrade_required_d2);
exception_class!(DbBadVersion, "N5realm2DB10BadVersion", ti!(Exception), L::Exception_SIZE, db_bad_version_d2);
exception_class!(SystemError, "N5realm11SystemError", ti!(RuntimeError), L::Exception_SIZE, exception_d2);

exception_class!(InvalidArgument, "N5realm15InvalidArgument", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(InvalidColumnKey, "N5realm16InvalidColumnKey", ti!(InvalidArgument), L::Exception_SIZE, exception_d2);
exception_class!(NoSuchTable, "N5realm11NoSuchTable", ti!(InvalidArgument), L::Exception_SIZE, exception_d2);
exception_class!(TableNameInUse, "N5realm14TableNameInUse", ti!(InvalidArgument), L::Exception_SIZE, exception_d2);
exception_class!(KeyNotFound, "N5realm11KeyNotFound", ti!(InvalidArgument), L::Exception_SIZE, exception_d2);
exception_class!(NotNullable, "N5realm11NotNullable", ti!(InvalidArgument), L::Exception_SIZE, exception_d2);
exception_class!(PropertyTypeMismatch, "N5realm20PropertyTypeMismatch", ti!(InvalidArgument), L::Exception_SIZE, exception_d2);
exception_class!(OutOfBounds, "N5realm11OutOfBounds", ti!(InvalidArgument), L::OutOfBounds_SIZE, exception_d2);
exception_class!(InvalidEncryptionKey, "N5realm20InvalidEncryptionKey", ti!(InvalidArgument), L::Exception_SIZE, exception_d2);
exception_class!(SyntaxError, "N5realm12query_parser11SyntaxError", ti!(InvalidArgument), L::Exception_SIZE, exception_d2);
exception_class!(InvalidQueryError, "N5realm12query_parser17InvalidQueryError", ti!(InvalidArgument), L::Exception_SIZE, exception_d2);
exception_class!(InvalidQueryArgError, "N5realm12query_parser20InvalidQueryArgError", ti!(InvalidArgument), L::Exception_SIZE, exception_d2);
// Header-only (query_parser.hpp); driver.o was the only object to emit it.
exception_class!(NoArgsError, "N5realm12query_parser11NoArgsError", ti!(InvalidQueryArgError), L::Exception_SIZE, exception_d2);

exception_class!(StaleAccessor, "N5realm13StaleAccessor", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(IllegalOperation, "N5realm16IllegalOperation", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(WrongTransactionState, "N5realm21WrongTransactionState", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(InvalidTableRef, "N5realm15InvalidTableRef", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(SerializationError, "N5realm18SerializationError", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(NotImplemented, "N5realm14NotImplemented", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(MigrationFailed, "N5realm15MigrationFailed", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(SyncSchemaMigrationFailed, "N5realm25SyncSchemaMigrationFailed", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(CrossTableLinkTarget, "N5realm20CrossTableLinkTarget", ti!(LogicError), L::Exception_SIZE, exception_d2);

// object-store/object_store.cpp's schema exceptions (constructors in
// object_store/object_store.rs).
exception_class!(SchemaValidationException, "N5realm25SchemaValidationException", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(SchemaMismatchException, "N5realm23SchemaMismatchException", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(InvalidReadOnlySchemaChangeException, "N5realm36InvalidReadOnlySchemaChangeException", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(InvalidAdditiveSchemaChangeException, "N5realm36InvalidAdditiveSchemaChangeException", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(InvalidExternalSchemaChangeException, "N5realm36InvalidExternalSchemaChangeException", ti!(LogicError), L::Exception_SIZE, exception_d2);
// LogicError plus m_old_version and m_new_version.
exception_class!(InvalidSchemaVersionException, "N5realm29InvalidSchemaVersionException", ti!(LogicError), L::Exception_SIZE + 16, exception_d2);

// --- Status::reason()'s `static const std::string empty` and its guard ---
//
// GCC's -fPIC output for the constant-initialized local static: hidden,
// STB_GNU_UNIQUE, each in its own comdat group, the string pointing at its
// own local buffer.
core::arch::global_asm!(
    ".hidden _ZGVZNK5realm6Status6reasonB5cxx11EvE5empty",
    ".weak _ZGVZNK5realm6Status6reasonB5cxx11EvE5empty",
    ".section .bss._ZGVZNK5realm6Status6reasonB5cxx11EvE5empty,\"awG\",@nobits,_ZGVZNK5realm6Status6reasonB5cxx11EvE5empty,comdat",
    ".p2align 3",
    ".type _ZGVZNK5realm6Status6reasonB5cxx11EvE5empty, @gnu_unique_object",
    ".size _ZGVZNK5realm6Status6reasonB5cxx11EvE5empty, 8",
    "_ZGVZNK5realm6Status6reasonB5cxx11EvE5empty:",
    ".zero 8",
    ".hidden _ZZNK5realm6Status6reasonB5cxx11EvE5empty",
    ".weak _ZZNK5realm6Status6reasonB5cxx11EvE5empty",
    ".section .data.rel.local._ZZNK5realm6Status6reasonB5cxx11EvE5empty,\"awG\",@progbits,_ZZNK5realm6Status6reasonB5cxx11EvE5empty,comdat",
    ".p2align 5",
    ".type _ZZNK5realm6Status6reasonB5cxx11EvE5empty, @gnu_unique_object",
    ".size _ZZNK5realm6Status6reasonB5cxx11EvE5empty, 32",
    "_ZZNK5realm6Status6reasonB5cxx11EvE5empty:",
    ".quad _ZZNK5realm6Status6reasonB5cxx11EvE5empty+16",
    ".zero 24",
    ".text",
    options(att_syntax)
);

/// `m_status.reason()` as a `std::string*`: the `ErrorInfo`'s reason, or
/// the (lazily registered) static empty string for an OK status.
unsafe fn reason_string(this: *const u8) -> *const u8 {
    let guard = &raw mut REASON_EMPTY_GUARD;
    if AtomicU8::from_ptr(guard as *mut u8).load(Ordering::Acquire) == 0 && __cxa_guard_acquire(guard) != 0 {
        __cxa_atexit(std_string_d1, (&raw mut REASON_EMPTY).cast(), (&raw const __dso_handle).cast_mut());
        __cxa_guard_release(guard);
    }
    let info = status_info(this);
    if info.is_null() {
        (&raw const REASON_EMPTY).cast()
    } else {
        info.add(L::StatusErrorInfo_m_reason)
    }
}

unsafe fn status_info(this: *const u8) -> *mut u8 {
    *(this.add(L::Exception_m_status) as *const *mut u8)
}

unsafe fn status_code(this: *const u8) -> i32 {
    let info = status_info(this);
    if info.is_null() {
        0
    } else {
        *(info.add(ERRORINFO_M_CODE) as *const i32)
    }
}

// --- Exception's members ---

/// `const char* Exception::what() const noexcept`: `reason().data()`.
#[export_name = "_ZNK5realm9Exception4whatEv"]
pub unsafe extern "C" fn exception_what(this: *const u8) -> *const u8 {
    *(reason_string(this) as *const *const u8)
}

/// `const Status& Exception::to_status() const`.
#[export_name = "_ZNK5realm9Exception9to_statusEv"]
pub unsafe extern "C" fn exception_to_status_member(this: *const u8) -> *const u8 {
    this.add(L::Exception_m_status)
}

/// `std::string_view Exception::reason() const noexcept`.
#[export_name = "_ZNK5realm9Exception6reasonEv"]
pub unsafe extern "C" fn exception_reason(this: *const u8) -> StrView {
    let s = reason_string(this);
    StrView { len: *(s.add(L::StdString_len) as *const usize), data: *(s as *const *const u8) }
}

/// `ErrorCodes::Error Exception::code() const noexcept` (OK for a null status).
#[export_name = "_ZNK5realm9Exception4codeEv"]
pub unsafe extern "C" fn exception_code(this: *const u8) -> i32 {
    status_code(this)
}

/// `ErrorCategory Exception::category() const noexcept`.
#[export_name = "_ZNK5realm9Exception8categoryEv"]
pub unsafe extern "C" fn exception_category(this: *const u8) -> u32 {
    error_categories(status_code(this))
}

/// `std::string_view Exception::code_string() const noexcept`.
#[export_name = "_ZNK5realm9Exception11code_stringEv"]
pub unsafe extern "C" fn exception_code_string(this: *const u8) -> StrView {
    error_string(status_code(this))
}

// --- destructors ---

/// `~Exception()`: unbind the status, then `~exception()`.
pub unsafe extern "C" fn exception_d2(this: *mut u8) {
    set_vptr(this, &Exception::VTABLE);
    let info = status_info(this);
    if !info.is_null() && (*(info.add(L::StatusErrorInfo_m_refs) as *const AtomicU32)).fetch_sub(1, Ordering::AcqRel) == 1 {
        std_string_dispose(info.add(L::StatusErrorInfo_m_reason));
        operator_delete(info, L::StatusErrorInfo_SIZE);
    }
    std_exception_d2(this);
}

/// `~FileAccessError()`: `m_path`, then the `Exception` part.
pub unsafe extern "C" fn file_access_error_d2(this: *mut u8) {
    set_vptr(this, &FileAccessError::VTABLE);
    std_string_dispose(this.add(L::FileAccessError_m_path));
    exception_d2(this);
}

// --- constructors ---

/// Runs `f` if dropped while armed: the cleanup of a partly built object
/// while a C++ exception unwinds out of its constructor.
struct OnUnwind<F: FnMut()>(F);
impl<F: FnMut()> Drop for OnUnwind<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}

/// libstdc++'s `std::string(const char* p, size_t n)` (from a
/// `string_view`) on the uninitialized 32 bytes at `s`, with its checks.
unsafe fn std_string_from_view(s: *mut u8, len: usize, data: *const u8) {
    if data.is_null() && len != 0 {
        throw_logic_error(c"basic_string: construction from null is not valid".as_ptr().cast());
    }
    let p: *mut u8 = if len <= L::StdString_local_capacity {
        s.add(L::StdString_local_buf)
    } else {
        if (len as isize) < 0 {
            throw_length_error(c"basic_string::_M_create".as_ptr().cast());
        }
        if (len.wrapping_add(1) as isize) < 0 {
            throw_bad_alloc();
        }
        let p = operator_new(len + 1);
        (s.add(L::StdString_heap_capacity) as *mut usize).write(len);
        p
    };
    if len != 0 {
        core::ptr::copy_nonoverlapping(data, p, len);
    }
    *p.add(len) = 0;
    (s.add(L::StdString_ptr) as *mut *mut u8).write(p);
    (s.add(L::StdString_len) as *mut usize).write(len);
}

/// `Exception(ErrorCodes::Error, std::string_view)`: `m_status(code, str)`,
/// i.e. `ErrorInfo::create(code, std::string{str})`. If that throws, the
/// temporary and then the `std::exception` base are destroyed.
unsafe fn exception_construct(this: *mut u8, code: i32, len: usize, data: *const u8) {
    set_vptr(this, &Exception::VTABLE);
    let base = OnUnwind(|| std_exception_d2(this));
    let mut tmp = StdStringObj::new();
    std_string_from_view(tmp.ptr(), len, data);
    tmp.constructed(std_string_dispose);
    error_info_create(this.add(L::Exception_m_status) as *mut *mut u8, code, tmp.ptr());
    tmp.destroy();
    core::mem::forget(base);
}

#[export_name = "_ZN5realm9ExceptionC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn exception_c1(this: *mut u8, code: i32, len: usize, data: *const u8) {
    exception_construct(this, code, len, data)
}

#[export_name = "_ZN5realm9ExceptionC2ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn exception_c2(this: *mut u8, code: i32, len: usize, data: *const u8) {
    exception_construct(this, code, len, data)
}

/// `Exception(Status)`: the by-value `Status` (passed by address) is moved
/// in, leaving it null.
#[export_name = "_ZN5realm9ExceptionC1ENS_6StatusE"]
pub unsafe extern "C" fn exception_from_status_c1(this: *mut u8, status: *mut *mut u8) {
    set_vptr(this, &Exception::VTABLE);
    *(this.add(L::Exception_m_status) as *mut *mut u8) = *status;
    *status = core::ptr::null_mut();
}

#[export_name = "_ZN5realm9ExceptionC2ENS_6StatusE"]
pub unsafe extern "C" fn exception_from_status_c2(this: *mut u8, status: *mut *mut u8) {
    exception_from_status_c1(this, status)
}

#[export_name = "_ZN5realm10LogicErrorC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn logic_error_c1(this: *mut u8, code: i32, len: usize, data: *const u8) {
    exception_construct(this, code, len, data);
    set_vptr(this, &LogicError::VTABLE);
}

#[export_name = "_ZN5realm10LogicErrorC2ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn logic_error_c2(this: *mut u8, code: i32, len: usize, data: *const u8) {
    logic_error_c1(this, code, len, data)
}

#[export_name = "_ZN5realm12RuntimeErrorC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn runtime_error_c1(this: *mut u8, code: i32, len: usize, data: *const u8) {
    exception_construct(this, code, len, data);
    set_vptr(this, &RuntimeError::VTABLE);
}

#[export_name = "_ZN5realm12RuntimeErrorC2ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn runtime_error_c2(this: *mut u8, code: i32, len: usize, data: *const u8) {
    runtime_error_c1(this, code, len, data)
}

/// `RuntimeError(Status&&)`.
#[export_name = "_ZN5realm12RuntimeErrorC1EONS_6StatusE"]
pub unsafe extern "C" fn runtime_error_from_status_c1(this: *mut u8, status: *mut *mut u8) {
    *(this.add(L::Exception_m_status) as *mut *mut u8) = *status;
    *status = core::ptr::null_mut();
    set_vptr(this, &RuntimeError::VTABLE);
}

#[export_name = "_ZN5realm12RuntimeErrorC2EONS_6StatusE"]
pub unsafe extern "C" fn runtime_error_from_status_c2(this: *mut u8, status: *mut *mut u8) {
    runtime_error_from_status_c1(this, status)
}

#[export_name = "_ZN5realm15InvalidArgumentC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn invalid_argument_c1(this: *mut u8, code: i32, len: usize, data: *const u8) {
    exception_construct(this, code, len, data);
    set_vptr(this, &InvalidArgument::VTABLE);
}

#[export_name = "_ZN5realm15InvalidArgumentC2ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn invalid_argument_c2(this: *mut u8, code: i32, len: usize, data: *const u8) {
    invalid_argument_c1(this, code, len, data)
}

/// `InvalidArgument(std::string_view)`: code `InvalidArgument`.
#[export_name = "_ZN5realm15InvalidArgumentC1ESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn invalid_argument_msg_c1(this: *mut u8, len: usize, data: *const u8) {
    invalid_argument_c1(this, L::ErrorCodes_InvalidArgument, len, data)
}

#[export_name = "_ZN5realm15InvalidArgumentC2ESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn invalid_argument_msg_c2(this: *mut u8, len: usize, data: *const u8) {
    invalid_argument_c1(this, L::ErrorCodes_InvalidArgument, len, data)
}

/// `util::format(fmt, values)` into the uninitialized string at `s`.
unsafe fn format_into(s: &mut StdStringObj, fmt: &core::ffi::CStr, values: &[[u64; 3]]) {
    util_format(s.ptr(), fmt.as_ptr().cast(), values.as_ptr().cast(), values.len());
    s.constructed(std_string_dispose);
}

unsafe fn string_parts(s: *mut u8) -> (usize, *const u8) {
    (*(s.add(L::StdString_len) as *const usize), *(s as *const *const u8))
}

/// `UnsupportedFileFormatVersion(int version)`.
#[export_name = "_ZN5realm28UnsupportedFileFormatVersionC1Ei"]
pub unsafe extern "C-unwind" fn unsupported_file_format_version_c1(this: *mut u8, version: i32) {
    let mut msg = StdStringObj::new();
    format_into(
        &mut msg,
        c"Database has an unsupported version (%1) and cannot be upgraded",
        &[printable_int(version as i64)],
    );
    let (len, data) = string_parts(msg.ptr());
    exception_construct(this, L::ErrorCodes_UnsupportedFileFormatVersion, len, data);
    msg.destroy();
    *(this.add(L::UnsupportedFileFormatVersion_source_version) as *mut i32) = version;
    set_vptr(this, &UnsupportedFileFormatVersion::VTABLE);
}

#[export_name = "_ZN5realm28UnsupportedFileFormatVersionC2Ei"]
pub unsafe extern "C-unwind" fn unsupported_file_format_version_c2(this: *mut u8, version: i32) {
    unsupported_file_format_version_c1(this, version)
}

/// `Printable(std::string_view)`'s callback: writes the view to the stream.
unsafe extern "C-unwind" fn print_string_view(out: *mut u8, sv: *const u8) {
    let sv = sv as *const usize;
    ostream_insert(out, *sv.add(1) as *const u8, *sv as isize);
}

fn printable_uint(v: u64) -> [u64; 3] {
    [L::Printable_Type_Uint as u32 as u64, v, 0]
}

/// `OutOfBounds(std::string_view msg, size_t idx, size_t sz)`.
#[export_name = "_ZN5realm11OutOfBoundsC1ESt17basic_string_viewIcSt11char_traitsIcEEmm"]
pub unsafe extern "C-unwind" fn out_of_bounds_c1(this: *mut u8, len: usize, data: *const u8, idx: usize, sz: usize) {
    let sv: [usize; 2] = [len, data as usize];
    let msg_arg = [L::Printable_Type_Callback as u32 as u64, (&raw const sv) as u64, print_string_view as *const () as u64];
    let mut msg = StdStringObj::new();
    if sz == 0 {
        format_into(&mut msg, c"Requested index %1 calling %2 when empty", &[printable_uint(idx as u64), msg_arg]);
    } else {
        format_into(
            &mut msg,
            c"Requested index %1 calling %2 when max is %3",
            &[printable_uint(idx as u64), msg_arg, printable_uint(sz as u64 - 1)],
        );
    }
    let (mlen, mdata) = string_parts(msg.ptr());
    exception_construct(this, L::ErrorCodes_OutOfBounds, mlen, mdata);
    set_vptr(this, &InvalidArgument::VTABLE);
    msg.destroy();
    *(this.add(L::OutOfBounds_index) as *mut usize) = idx;
    *(this.add(L::OutOfBounds_size) as *mut usize) = sz;
    set_vptr(this, &OutOfBounds::VTABLE);
}

#[export_name = "_ZN5realm11OutOfBoundsC2ESt17basic_string_viewIcSt11char_traitsIcEEmm"]
pub unsafe extern "C-unwind" fn out_of_bounds_c2(this: *mut u8, len: usize, data: *const u8, idx: usize, sz: usize) {
    out_of_bounds_c1(this, len, data, idx, sz)
}

/// `FileAccessError(code, msg, path, err)`. If copying `path` throws, the
/// `RuntimeError` part is destroyed.
#[export_name = "_ZN5realm15FileAccessErrorC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEES6_i"]
pub unsafe extern "C-unwind" fn file_access_error_c1(
    this: *mut u8,
    code: i32,
    mlen: usize,
    mdata: *const u8,
    plen: usize,
    pdata: *const u8,
    err: i32,
) {
    exception_construct(this, code, mlen, mdata);
    set_vptr(this, &FileAccessError::VTABLE);
    let base = OnUnwind(|| {
        set_vptr(this, &RuntimeError::VTABLE);
        exception_d2(this)
    });
    std_string_from_view(this.add(L::FileAccessError_m_path), plen, pdata);
    core::mem::forget(base);
    *(this.add(L::FileAccessError_m_errno) as *mut i32) = err;
}

#[export_name = "_ZN5realm15FileAccessErrorC2ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEES6_i"]
pub unsafe extern "C-unwind" fn file_access_error_c2(
    this: *mut u8,
    code: i32,
    mlen: usize,
    mdata: *const u8,
    plen: usize,
    pdata: *const u8,
    err: i32,
) {
    file_access_error_c1(this, code, mlen, mdata, plen, pdata, err)
}

/// `~InvalidDatabase()`: the `FileAccessError` part.
pub unsafe extern "C" fn invalid_database_d2(this: *mut u8) {
    set_vptr(this, &InvalidDatabase::VTABLE);
    file_access_error_d2(this)
}

/// `InvalidDatabase(const std::string& msg, const std::string& path)`:
/// `FileAccessError(ErrorCodes::InvalidDatabase, path.empty() ? "Failed to
/// memory buffer:" + msg : util::format("Failed to open Realm file at path
/// '%1': %2", path, msg), path)`. The message temporary is destroyed after
/// the base is constructed (and if constructing it throws).
pub(crate) unsafe fn invalid_database_construct(this: *mut u8, msg: &[u8], path: *const u8) {
    let path_bytes = crate::serializer::s_bytes(path);
    let mut tmp = StdStringObj::new();
    if path_bytes.is_empty() {
        let prefix: &[u8] = b"Failed to memory buffer:";
        crate::serializer::s_init_empty(tmp.ptr());
        tmp.constructed(std_string_dispose);
        crate::serializer::string_reserve(tmp.ptr(), prefix.len() + msg.len());
        crate::serializer::s_append(tmp.ptr(), prefix);
        crate::serializer::s_append(tmp.ptr(), msg);
    } else {
        let values = [printable_str(path_bytes), printable_str(msg)];
        util_format(
            tmp.ptr(),
            c"Failed to open Realm file at path '%1': %2".as_ptr().cast(),
            values.as_ptr().cast(),
            values.len(),
        );
        tmp.constructed(std_string_dispose);
    }
    let m = crate::serializer::s_bytes(tmp.ptr());
    file_access_error_c1(
        this,
        crate::error_codes::code::InvalidDatabase,
        m.len(),
        m.as_ptr(),
        path_bytes.len(),
        path_bytes.as_ptr(),
        0,
    );
    tmp.destroy();
    set_vptr(this, &InvalidDatabase::VTABLE);
}

#[export_name = "_ZN5realm15InvalidDatabaseC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_"]
pub unsafe extern "C-unwind" fn invalid_database_c1(this: *mut u8, msg: *const u8, path: *const u8) {
    invalid_database_construct(this, crate::serializer::s_bytes(msg), path)
}

#[export_name = "_ZN5realm15InvalidDatabaseC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_"]
pub unsafe extern "C-unwind" fn invalid_database_c2(this: *mut u8, msg: *const u8, path: *const u8) {
    invalid_database_construct(this, crate::serializer::s_bytes(msg), path)
}

// --- exception_to_status() ---
//
// `Status exception_to_status() noexcept` (sret in RDI) rethrows the current
// exception and catches it. This frame is laid out as GCC emits the try
// block: one call site (the `__cxa_rethrow`) whose action chain is
// `catch (const Exception&)` (selector 1), `catch (const std::exception&)`
// (2), `catch (...)` (3). The handler bodies run in
// `realm_rs_exception_to_status_handler` between `__cxa_begin_catch` and
// `__cxa_end_catch`. Those calls are outside the call-site table, so an
// exception escaping a handler reaches `std::terminate`, as `noexcept`
// requires.
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl _ZN5realm19exception_to_statusEv",
    ".type _ZN5realm19exception_to_statusEv, @function",
    "_ZN5realm19exception_to_statusEv:",
    ".Lrrets_fb:",
    ".cfi_startproc",
    ".cfi_personality 0x9b, DW.ref.__gxx_personality_v0",
    ".cfi_lsda 0x1b, .Lrrets_lsda",
    "endbr64",
    "pushq %rbx",
    ".cfi_def_cfa_offset 16",
    ".cfi_offset %rbx, -16",
    "pushq %r12",
    ".cfi_def_cfa_offset 24",
    ".cfi_offset %r12, -24",
    "subq $8, %rsp",
    ".cfi_def_cfa_offset 32",
    "movq %rdi, %rbx",
    ".Lrrets_b0:",
    "call __cxa_rethrow@PLT",
    ".Lrrets_e0:",
    ".Lrrets_pad:",
    "endbr64",
    "movq %rdx, %r12",
    "movq %rax, %rdi",
    "call __cxa_begin_catch@PLT",
    "movq %rbx, %rdi",
    "movl %r12d, %esi",
    "movq %rax, %rdx",
    "call realm_rs_exception_to_status_handler",
    "call __cxa_end_catch@PLT",
    "movq %rbx, %rax",
    "addq $8, %rsp",
    ".cfi_def_cfa_offset 24",
    "popq %r12",
    ".cfi_def_cfa_offset 16",
    "popq %rbx",
    ".cfi_def_cfa_offset 8",
    "ret",
    ".cfi_endproc",
    ".size _ZN5realm19exception_to_statusEv, .-_ZN5realm19exception_to_statusEv",
    ".section .gcc_except_table,\"a\",@progbits",
    ".p2align 2",
    ".Lrrets_lsda:",
    ".byte 0xff",
    ".byte 0x9b",
    ".uleb128 .Lrrets_tt-.Lrrets_ttd",
    ".Lrrets_ttd:",
    ".byte 0x1",
    ".uleb128 .Lrrets_cse-.Lrrets_csb",
    ".Lrrets_csb:",
    ".uleb128 .Lrrets_b0-.Lrrets_fb",
    ".uleb128 .Lrrets_e0-.Lrrets_b0",
    ".uleb128 .Lrrets_pad-.Lrrets_fb",
    ".uleb128 0x5",
    ".Lrrets_cse:",
    // action 1: catch (...); action 3: std::exception, then 1;
    // action 5: Exception, then 3.
    ".byte 0x3",
    ".byte 0",
    ".byte 0x2",
    ".byte 0x7d",
    ".byte 0x1",
    ".byte 0x7d",
    ".p2align 2",
    ".long 0",
    ".long DW.ref._ZTISt9exception-.",
    ".long DW.ref._ZTIN5realm9ExceptionE-.",
    ".Lrrets_tt:",
    ".hidden DW.ref._ZTISt9exception",
    ".weak DW.ref._ZTISt9exception",
    ".section .data.rel.local.DW.ref._ZTISt9exception,\"awG\",@progbits,DW.ref._ZTISt9exception,comdat",
    ".p2align 3",
    ".type DW.ref._ZTISt9exception, @object",
    ".size DW.ref._ZTISt9exception, 8",
    "DW.ref._ZTISt9exception:",
    ".quad _ZTISt9exception",
    ".hidden DW.ref._ZTIN5realm9ExceptionE",
    ".weak DW.ref._ZTIN5realm9ExceptionE",
    ".section .data.rel.local.DW.ref._ZTIN5realm9ExceptionE,\"awG\",@progbits,DW.ref._ZTIN5realm9ExceptionE,comdat",
    ".p2align 3",
    ".type DW.ref._ZTIN5realm9ExceptionE, @object",
    ".size DW.ref._ZTIN5realm9ExceptionE, 8",
    "DW.ref._ZTIN5realm9ExceptionE:",
    ".quad _ZTIN5realm9ExceptionE",
    ".text",
    options(att_syntax)
);

/// The handlers of `exception_to_status`, given the sret `Status`, the
/// catch selector and the caught object.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_exception_to_status_handler(out: *mut *mut u8, selector: i32, obj: *mut u8) {
    match selector {
        // catch (const Exception& e): return e.to_status() (a copy).
        1 => {
            let info = status_info(obj);
            if !info.is_null() {
                (*(info.add(L::StatusErrorInfo_m_refs) as *const AtomicU32)).fetch_add(1, Ordering::SeqCst);
            }
            *out = info;
        }
        // catch (const std::exception& e): Status(UnknownError,
        // format("Caught std::exception of type %1: %2",
        //        get_type_name(e), e.what())).
        2 => {
            let vtable = *(obj as *const *const usize);
            let what_fn: unsafe extern "C-unwind" fn(*mut u8) -> *const u8 = core::mem::transmute(*vtable.add(2));
            let what = what_fn(obj);
            let ti = *vtable.sub(1) as *const u8;
            let mut name = *(ti.add(8) as *const *const u8);
            if *name == b'*' {
                name = name.add(1);
            }
            let mut mangled = StdStringObj::new();
            std_string_from_view(mangled.ptr(), strlen(name), name);
            mangled.constructed(std_string_dispose);
            let mut type_name = StdStringObj::new();
            util_demangle(type_name.ptr(), mangled.ptr());
            type_name.constructed(std_string_dispose);
            mangled.destroy();
            let (tlen, tdata) = string_parts(type_name.ptr());
            let what_str = core::slice::from_raw_parts(what, strlen(what));
            let mut msg = StdStringObj::new();
            format_into(
                &mut msg,
                c"Caught std::exception of type %1: %2",
                &[[L::Printable_Type_String as u32 as u64, tlen as u64, tdata as u64], printable_str(what_str)],
            );
            error_info_create(out, L::ErrorCodes_UnknownError, msg.ptr());
            msg.destroy();
            type_name.destroy();
        }
        // catch (...): REALM_UNREACHABLE().
        _ => {
            let mut values: [usize; 2] = [0, 0];
            crate::terminate::terminate(
                c"Unreachable code".as_ptr().cast(),
                EXCEPTIONS_CPP.as_ptr(),
                UNREACHABLE_LINE,
                &mut values,
            )
        }
    }
}


// --- db.hpp exception classes ---

pub unsafe extern "C" fn incompatible_lock_file_d2(this: *mut u8) {
    set_vptr(this, &IncompatibleLockFile::VTABLE);
    file_access_error_d2(this)
}
pub unsafe extern "C" fn incompatible_histories_d2(this: *mut u8) {
    set_vptr(this, &IncompatibleHistories::VTABLE);
    file_access_error_d2(this)
}
pub unsafe extern "C" fn file_format_upgrade_required_d2(this: *mut u8) {
    set_vptr(this, &FileFormatUpgradeRequired::VTABLE);
    file_access_error_d2(this)
}
pub unsafe extern "C" fn db_bad_version_d2(this: *mut u8) {
    set_vptr(this, &DbBadVersion::VTABLE);
    exception_d2(this)
}

/// `IncompatibleLockFile(const std::string& path, const std::string& msg)`
unsafe fn incompatible_lock_file_construct(this: *mut u8, path: *const u8, msg: *const u8) {
    let path_bytes = crate::serializer::s_bytes(path);
    let mut tmp = StdStringObj::new();
    let values = [printable_str(path_bytes), printable_str(crate::serializer::s_bytes(msg))];
    util_format(
        tmp.ptr(),
        c"Realm file '%1' is currently open in another process which cannot share access with this process. This could either be due to the existing process being a different architecture or due to the existing process using an incompatible version of Realm. If the other process is Realm Studio, you may need to update it (or update Realm if your Studio version is too new), and if using an iOS simulator, make sure that you are using a 64-bit simulator. Underlying problem: %2".as_ptr().cast(),
        values.as_ptr().cast(),
        values.len(),
    );
    tmp.constructed(std_string_dispose);
    let m = crate::serializer::s_bytes(tmp.ptr());
    file_access_error_c1(this, crate::error_codes::code::IncompatibleLockFile, m.len(), m.as_ptr(), path_bytes.len(), path_bytes.as_ptr(), 0);
    tmp.destroy();
    set_vptr(this, &IncompatibleLockFile::VTABLE);
}
#[export_name = "_ZN5realm20IncompatibleLockFileC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_"]
pub unsafe extern "C-unwind" fn incompatible_lock_file_c1(this: *mut u8, path: *const u8, msg: *const u8) {
    incompatible_lock_file_construct(this, path, msg)
}
#[export_name = "_ZN5realm20IncompatibleLockFileC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_"]
pub unsafe extern "C-unwind" fn incompatible_lock_file_c2(this: *mut u8, path: *const u8, msg: *const u8) {
    incompatible_lock_file_construct(this, path, msg)
}

/// `IncompatibleHistories(const std::string& msg, const std::string& path)`
unsafe fn incompatible_histories_construct(this: *mut u8, msg: *const u8, path: *const u8) {
    let path_bytes = crate::serializer::s_bytes(path);
    let msg_bytes = crate::serializer::s_bytes(msg);
    let suffix: &[u8] = b" Synchronized Realms cannot be opened in non-sync mode, and vice versa.";
    let mut tmp = StdStringObj::new();
    crate::serializer::s_init_empty(tmp.ptr());
    tmp.constructed(std_string_dispose);
    crate::serializer::string_reserve(tmp.ptr(), msg_bytes.len() + suffix.len());
    crate::serializer::s_append(tmp.ptr(), msg_bytes);
    crate::serializer::s_append(tmp.ptr(), suffix);
    let m = crate::serializer::s_bytes(tmp.ptr());
    file_access_error_c1(this, crate::error_codes::code::IncompatibleHistories, m.len(), m.as_ptr(), path_bytes.len(), path_bytes.as_ptr(), 0);
    tmp.destroy();
    set_vptr(this, &IncompatibleHistories::VTABLE);
}
#[export_name = "_ZN5realm21IncompatibleHistoriesC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_"]
pub unsafe extern "C-unwind" fn incompatible_histories_c1(this: *mut u8, msg: *const u8, path: *const u8) {
    incompatible_histories_construct(this, msg, path)
}
#[export_name = "_ZN5realm21IncompatibleHistoriesC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_"]
pub unsafe extern "C-unwind" fn incompatible_histories_c2(this: *mut u8, msg: *const u8, path: *const u8) {
    incompatible_histories_construct(this, msg, path)
}

/// `FileFormatUpgradeRequired(const std::string& path)`
unsafe fn file_format_upgrade_required_construct(this: *mut u8, path: *const u8) {
    let path_bytes = crate::serializer::s_bytes(path);
    let m: &[u8] = b"Database upgrade required but prohibited.";
    file_access_error_c1(this, crate::error_codes::code::FileFormatUpgradeRequired, m.len(), m.as_ptr(), path_bytes.len(), path_bytes.as_ptr(), 0);
    set_vptr(this, &FileFormatUpgradeRequired::VTABLE);
}
#[export_name = "_ZN5realm25FileFormatUpgradeRequiredC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn file_format_upgrade_required_c1(this: *mut u8, path: *const u8) {
    file_format_upgrade_required_construct(this, path)
}
#[export_name = "_ZN5realm25FileFormatUpgradeRequiredC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn file_format_upgrade_required_c2(this: *mut u8, path: *const u8) {
    file_format_upgrade_required_construct(this, path)
}

macro_rules! throw_with {
    ($size:expr, $class:ident, $build:expr) => {{
        unsafe extern "C" fn d1(p: *mut u8) {
            $class::d1(p)
        }
        let pe = crate::cxx::PendingException::new($size);
        let e = pe.ptr();
        $build(e);
        pe.throw($class::TI.as_ptr().cast(), d1)
    }};
}

/// `throw IncompatibleLockFile(path, msg)`
pub(crate) unsafe fn throw_incompatible_lock_file(path: *const u8, msg: *const u8) -> ! {
    throw_with!(L::FileAccessError_SIZE, IncompatibleLockFile, |e| incompatible_lock_file_construct(e, path, msg))
}
/// `throw IncompatibleHistories(msg, path)`
pub(crate) unsafe fn throw_incompatible_histories(msg: *const u8, path: *const u8) -> ! {
    throw_with!(L::FileAccessError_SIZE, IncompatibleHistories, |e| incompatible_histories_construct(e, msg, path))
}
/// `throw UnsupportedFileFormatVersion(version)`
pub(crate) unsafe fn throw_unsupported_file_format_version(version: i32) -> ! {
    throw_with!(L::UnsupportedFileFormatVersion_SIZE, UnsupportedFileFormatVersion, |e| unsupported_file_format_version_c1(e, version))
}
/// `throw FileFormatUpgradeRequired(path)`
pub(crate) unsafe fn throw_file_format_upgrade_required(path: *const u8) -> ! {
    throw_with!(L::FileAccessError_SIZE, FileFormatUpgradeRequired, |e| file_format_upgrade_required_construct(e, path))
}
/// `throw DB::BadVersion(version)`: `Exception(BadVersion, util::format(...))`.
pub(crate) unsafe fn throw_db_bad_version(version: u64) -> ! {
    throw_with!(L::Exception_SIZE, DbBadVersion, |e: *mut u8| {
        let mut tmp = StdStringObj::new();
        let values = [printable_uint(version)];
        util_format(
            tmp.ptr(),
            c"Unable to lock version %1 as it does not exist or has been cleaned up.".as_ptr().cast(),
            values.as_ptr().cast(),
            values.len(),
        );
        tmp.constructed(std_string_dispose);
        let m = crate::serializer::s_bytes(tmp.ptr());
        exception_construct(e, crate::error_codes::code::BadVersion, m.len(), m.as_ptr());
        tmp.destroy();
        set_vptr(e, &DbBadVersion::VTABLE);
    })
}
