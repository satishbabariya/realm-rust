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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};
use core::mem::{offset_of, size_of};

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::cxx::{operator_delete, with_string, PendingException, StdStringObj};
use crate::demangle::util_demangle;
use crate::error_codes::{code, error_categories, error_string};
use crate::libstdcxx::StdString;
use crate::status::Status;
use crate::to_string::with_format;
use crate::types::{Printable, StringView};

use crate::abi::vtable::{address_point, name_bytes, si_class_type_info};

pub use crate::abi::vtable::Slot;

extern "C" {
    #[link_name = "_ZTISt9exception"]
    static STD_EXCEPTION_TI: u8;
}

/// `__FILE__` of exceptions.cpp as the oracle was compiled.
const EXCEPTIONS_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/exceptions.cpp\0");

/// `realm::Exception`, and the start of every class here.
#[repr(C)]
pub struct Base {
    vptr: *const u8,
    status: Status,
}

/// `UnsupportedFileFormatVersion`
#[repr(C)]
struct UnsupportedVersion {
    base: Base,
    source_version: i32,
}

/// `OutOfBounds`
#[repr(C)]
struct Bounds {
    base: Base,
    index: usize,
    size: usize,
}

/// `FileAccessError`, and the classes that are derived from it.
#[repr(C)]
pub(crate) struct FileError {
    base: Base,
    path: StdString,
    errno: i32,
}

impl FileError {
    pub(crate) fn code(&self) -> i32 {
        self.base.status.code()
    }

    pub(crate) fn errno(&self) -> i32 {
        self.errno
    }
}

const _: () = {
    assert!(size_of::<Base>() == L::Exception_SIZE && offset_of!(Base, status) == L::Exception_m_status);
    assert!(size_of::<UnsupportedVersion>() == L::UnsupportedFileFormatVersion_SIZE);
    assert!(offset_of!(UnsupportedVersion, source_version) == L::UnsupportedFileFormatVersion_source_version);
    assert!(size_of::<Bounds>() == L::OutOfBounds_SIZE);
    assert!(offset_of!(Bounds, index) == L::OutOfBounds_index && offset_of!(Bounds, size) == L::OutOfBounds_size);
    assert!(size_of::<FileError>() == L::FileAccessError_SIZE && L::InvalidDatabase_SIZE == L::FileAccessError_SIZE);
    assert!(offset_of!(FileError, path) == L::FileAccessError_m_path);
    assert!(offset_of!(FileError, errno) == L::FileAccessError_m_errno);
    assert!(L::LogicError_SIZE == L::Exception_SIZE && L::InvalidArgument_SIZE == L::Exception_SIZE);
    assert!(L::InvalidTableRef_SIZE == L::Exception_SIZE && L::InvalidQueryArgError_SIZE == L::Exception_SIZE);
    assert!(L::SystemError_SIZE == L::Exception_SIZE && L::AddressSpaceExhausted_SIZE == L::Exception_SIZE);
};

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
            pub static TI: [Slot; 3] = si_class_type_info(&TS, $base_ti);

            #[export_name = concat!("_ZTV", $nested, "E")]
            pub static VTABLE: [Slot; 5] = [
                Slot(core::ptr::null()),
                Slot(TI.as_ptr().cast()),
                Slot(d1 as *const u8),
                Slot(d0 as *const u8),
                Slot(exception_what as *const u8),
            ];

            /// The destructor of the class.
            ///
            /// # Safety
            /// `this` must be an object of this class that is not used again.
            #[export_name = concat!("_Z", $nested, "D2Ev")]
            pub unsafe extern "C" fn d2(this: *mut u8) {
                // SAFETY: same contract.
                unsafe { $d2(this) }
            }

            /// # Safety
            /// As for [`d2`].
            #[export_name = concat!("_Z", $nested, "D1Ev")]
            pub unsafe extern "C" fn d1(this: *mut u8) {
                // SAFETY: same contract.
                unsafe { $d2(this) }
            }

            /// # Safety
            /// As for [`d2`], and `this` must be from `new`.
            #[export_name = concat!("_Z", $nested, "D0Ev")]
            pub unsafe extern "C" fn d0(this: *mut u8) {
                // SAFETY: same contract.
                unsafe {
                    $d2(this);
                    operator_delete(this, $size);
                }
            }
        }
    };
}

macro_rules! ti {
    ($m:ident) => {
        $m::TI.as_ptr().cast::<u8>()
    };
}

exception_class!(
    Exception,
    "N5realm9Exception",
    (&raw const STD_EXCEPTION_TI).cast::<u8>(),
    L::Exception_SIZE,
    exception_d2
);

exception_class!(
    UnsupportedFileFormatVersion,
    "N5realm28UnsupportedFileFormatVersion",
    ti!(Exception),
    L::UnsupportedFileFormatVersion_SIZE,
    exception_d2
);
exception_class!(KeyAlreadyUsed, "N5realm14KeyAlreadyUsed", ti!(Exception), L::Exception_SIZE, exception_d2);
exception_class!(LogicError, "N5realm10LogicError", ti!(Exception), L::Exception_SIZE, exception_d2);
exception_class!(RuntimeError, "N5realm12RuntimeError", ti!(Exception), L::Exception_SIZE, exception_d2);
// `c_api::NotClonable` (c_api/types.hpp), thrown by `WrapC::clone()`.
exception_class!(NotClonable, "N5realm5c_api11NotClonable", ti!(RuntimeError), L::Exception_SIZE, exception_d2);

exception_class!(
    MaximumFileSizeExceeded,
    "N5realm23MaximumFileSizeExceeded",
    ti!(RuntimeError),
    L::Exception_SIZE,
    exception_d2
);
exception_class!(OutOfDiskSpace, "N5realm14OutOfDiskSpace", ti!(RuntimeError), L::Exception_SIZE, exception_d2);
exception_class!(MultipleSyncAgents, "N5realm18MultipleSyncAgents", ti!(RuntimeError), L::Exception_SIZE, exception_d2);
exception_class!(
    AddressSpaceExhausted,
    "N5realm21AddressSpaceExhausted",
    ti!(RuntimeError),
    L::Exception_SIZE,
    exception_d2
);
exception_class!(
    NoSubscriptionForWrite,
    "N5realm22NoSubscriptionForWrite",
    ti!(RuntimeError),
    L::Exception_SIZE,
    exception_d2
);
exception_class!(
    ObjectAlreadyExists,
    "N5realm19ObjectAlreadyExists",
    ti!(RuntimeError),
    L::Exception_SIZE,
    exception_d2
);
exception_class!(
    FileAccessError,
    "N5realm15FileAccessError",
    ti!(RuntimeError),
    L::FileAccessError_SIZE,
    file_access_error_d2
);
// Emitted (weak) only by encrypted_file_mapping.o; alloc_slab.o has the typeinfo.
exception_class!(
    DecryptionFailed,
    "N5realm4util16DecryptionFailed",
    ti!(FileAccessError),
    L::FileAccessError_SIZE,
    file_access_error_d2
);
// Header-only; alloc_slab.o was the first object to emit it (also db.o,
// group.o).
exception_class!(
    InvalidDatabase,
    "N5realm15InvalidDatabase",
    ti!(FileAccessError),
    L::InvalidDatabase_SIZE,
    file_access_error_d2
);
// Header-only (db.hpp); db.o was the first object to emit them.
exception_class!(
    IncompatibleLockFile,
    "N5realm20IncompatibleLockFile",
    ti!(FileAccessError),
    L::FileAccessError_SIZE,
    file_access_error_d2
);
exception_class!(
    IncompatibleHistories,
    "N5realm21IncompatibleHistories",
    ti!(FileAccessError),
    L::FileAccessError_SIZE,
    file_access_error_d2
);
exception_class!(
    FileFormatUpgradeRequired,
    "N5realm25FileFormatUpgradeRequired",
    ti!(FileAccessError),
    L::FileAccessError_SIZE,
    file_access_error_d2
);
exception_class!(DbBadVersion, "N5realm2DB10BadVersion", ti!(Exception), L::Exception_SIZE, exception_d2);
exception_class!(SystemError, "N5realm11SystemError", ti!(RuntimeError), L::Exception_SIZE, exception_d2);

exception_class!(InvalidArgument, "N5realm15InvalidArgument", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(InvalidColumnKey, "N5realm16InvalidColumnKey", ti!(InvalidArgument), L::Exception_SIZE, exception_d2);
exception_class!(NoSuchTable, "N5realm11NoSuchTable", ti!(InvalidArgument), L::Exception_SIZE, exception_d2);
exception_class!(TableNameInUse, "N5realm14TableNameInUse", ti!(InvalidArgument), L::Exception_SIZE, exception_d2);
exception_class!(KeyNotFound, "N5realm11KeyNotFound", ti!(InvalidArgument), L::Exception_SIZE, exception_d2);
exception_class!(NotNullable, "N5realm11NotNullable", ti!(InvalidArgument), L::Exception_SIZE, exception_d2);
exception_class!(
    PropertyTypeMismatch,
    "N5realm20PropertyTypeMismatch",
    ti!(InvalidArgument),
    L::Exception_SIZE,
    exception_d2
);
exception_class!(OutOfBounds, "N5realm11OutOfBounds", ti!(InvalidArgument), L::OutOfBounds_SIZE, exception_d2);
exception_class!(
    InvalidEncryptionKey,
    "N5realm20InvalidEncryptionKey",
    ti!(InvalidArgument),
    L::Exception_SIZE,
    exception_d2
);
exception_class!(
    SyntaxError,
    "N5realm12query_parser11SyntaxError",
    ti!(InvalidArgument),
    L::Exception_SIZE,
    exception_d2
);
exception_class!(
    InvalidQueryError,
    "N5realm12query_parser17InvalidQueryError",
    ti!(InvalidArgument),
    L::Exception_SIZE,
    exception_d2
);
exception_class!(
    InvalidQueryArgError,
    "N5realm12query_parser20InvalidQueryArgError",
    ti!(InvalidArgument),
    L::Exception_SIZE,
    exception_d2
);
// Header-only (query_parser.hpp); driver.o was the only object to emit it.
exception_class!(
    NoArgsError,
    "N5realm12query_parser11NoArgsError",
    ti!(InvalidQueryArgError),
    L::Exception_SIZE,
    exception_d2
);

exception_class!(StaleAccessor, "N5realm13StaleAccessor", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(IllegalOperation, "N5realm16IllegalOperation", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(
    WrongTransactionState,
    "N5realm21WrongTransactionState",
    ti!(LogicError),
    L::Exception_SIZE,
    exception_d2
);
exception_class!(InvalidTableRef, "N5realm15InvalidTableRef", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(SerializationError, "N5realm18SerializationError", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(NotImplemented, "N5realm14NotImplemented", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(MigrationFailed, "N5realm15MigrationFailed", ti!(LogicError), L::Exception_SIZE, exception_d2);
exception_class!(
    SyncSchemaMigrationFailed,
    "N5realm25SyncSchemaMigrationFailed",
    ti!(LogicError),
    L::Exception_SIZE,
    exception_d2
);
exception_class!(
    CrossTableLinkTarget,
    "N5realm20CrossTableLinkTarget",
    ti!(LogicError),
    L::Exception_SIZE,
    exception_d2
);

// object-store/object_store.cpp's schema exceptions (constructors in
// object_store/object_store.rs).
exception_class!(
    SchemaValidationException,
    "N5realm25SchemaValidationException",
    ti!(LogicError),
    L::Exception_SIZE,
    exception_d2
);
exception_class!(
    SchemaMismatchException,
    "N5realm23SchemaMismatchException",
    ti!(LogicError),
    L::Exception_SIZE,
    exception_d2
);
exception_class!(
    InvalidReadOnlySchemaChangeException,
    "N5realm36InvalidReadOnlySchemaChangeException",
    ti!(LogicError),
    L::Exception_SIZE,
    exception_d2
);
exception_class!(
    InvalidAdditiveSchemaChangeException,
    "N5realm36InvalidAdditiveSchemaChangeException",
    ti!(LogicError),
    L::Exception_SIZE,
    exception_d2
);
exception_class!(
    InvalidExternalSchemaChangeException,
    "N5realm36InvalidExternalSchemaChangeException",
    ti!(LogicError),
    L::Exception_SIZE,
    exception_d2
);
// LogicError plus m_old_version and m_new_version.
exception_class!(
    InvalidSchemaVersionException,
    "N5realm29InvalidSchemaVersionException",
    ti!(LogicError),
    L::Exception_SIZE + 16,
    exception_d2
);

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

// --- Exception's members ---

/// `const char* Exception::what() const noexcept`: `reason().data()`.
#[export_name = "_ZNK5realm9Exception4whatEv"]
pub extern "C" fn exception_what(this: &Base) -> *const u8 {
    // A `std::string` ends with a NUL.
    this.status.reason().as_bytes().as_ptr()
}

/// `const Status& Exception::to_status() const`.
#[export_name = "_ZNK5realm9Exception9to_statusEv"]
pub extern "C" fn exception_to_status_member(this: &Base) -> *const u8 {
    (&raw const this.status).cast()
}

/// `std::string_view Exception::reason() const noexcept`.
#[export_name = "_ZNK5realm9Exception6reasonEv"]
pub extern "C" fn exception_reason(this: &Base) -> StringView {
    let reason = this.status.reason().as_bytes();
    StringView { len: reason.len(), data: reason.as_ptr() }
}

/// `ErrorCodes::Error Exception::code() const noexcept` (OK for a null status).
#[export_name = "_ZNK5realm9Exception4codeEv"]
pub extern "C" fn exception_code(this: &Base) -> i32 {
    this.status.code()
}

/// `ErrorCategory Exception::category() const noexcept`.
#[export_name = "_ZNK5realm9Exception8categoryEv"]
pub extern "C" fn exception_category(this: &Base) -> u32 {
    error_categories(this.status.code())
}

/// `std::string_view Exception::code_string() const noexcept`.
#[export_name = "_ZNK5realm9Exception11code_stringEv"]
pub extern "C" fn exception_code_string(this: &Base) -> StringView {
    error_string(this.status.code())
}

// --- destructors ---

/// `~Exception()`, which is also that of the classes without members to destroy.
///
/// # Safety
/// `this` must be an exception that is not used again.
pub unsafe extern "C" fn exception_d2(this: *mut u8) {
    // SAFETY: same contract. `~exception()` does nothing.
    unsafe { this.cast::<Base>().drop_in_place() }
}

/// `~FileAccessError()`, which is also that of the classes derived from it.
///
/// # Safety
/// `this` must be such an exception that is not used again.
pub unsafe extern "C" fn file_access_error_d2(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        StdString::destroy(&raw mut (*this.cast::<FileError>()).path);
        exception_d2(this);
    }
}

// --- constructors ---

/// The bytes of a `std::string_view`. Throws what `std::string(view)` throws for a null pointer.
///
/// # Safety
/// `data` must be null or readable for `len` bytes during `'a`.
unsafe fn view_bytes<'a>(len: usize, data: *const u8) -> &'a [u8] {
    extern "C-unwind" {
        #[link_name = "_ZSt19__throw_logic_errorPKc"]
        fn throw_logic_error(what: *const c_char) -> !;
    }
    // SAFETY: same contract.
    unsafe {
        match (data.is_null(), len) {
            (_, 0) => &[],
            (true, _) => throw_logic_error(c"basic_string: construction from null is not valid".as_ptr()),
            (false, _) => core::slice::from_raw_parts(data, len),
        }
    }
}

/// `Class(ErrorCodes::Error, std::string_view)` for a class that adds nothing to `Exception`.
///
/// # Safety
/// `this` must be writable.
unsafe fn construct(this: *mut u8, vtable: &'static [Slot; 5], code: i32, message: &[u8]) {
    let base = Base { vptr: address_point(vtable), status: Status::new(code, message) }; // Throws
    // SAFETY: same contract.
    unsafe { this.cast::<Base>().write(base) }
}

/// `FileAccessError(code, message, path, errno)`, with the vtable of a derived class.
///
/// # Safety
/// `this` must be writable, and the exception must stay in place.
pub(crate) unsafe fn construct_file_error(
    this: *mut u8,
    vtable: &'static [Slot; 5],
    code: i32,
    message: &[u8],
    path: &[u8],
    errno: i32,
) {
    let status = Status::new(code, message); // Throws
    let this = this.cast::<FileError>();
    // SAFETY: same contract. The status is dropped if copying the path throws.
    unsafe {
        StdString::construct_from(&raw mut (*this).path, path); // Throws
        (&raw mut (*this).base).write(Base { vptr: address_point(vtable), status });
        (&raw mut (*this).errno).write(errno);
    }
}

/// Exports a constructor under its two names.
macro_rules! constructors {
    ($($(#[$doc:meta])* $class:literal, $params:literal, $abi:literal:
       $c1:ident, $c2:ident($this:ident $(, $arg:ident: $type:ty)*) $body:block)*) => {$(
        $(#[$doc])*
        ///
        /// # Safety
        /// `this` must be writable for the class, and the exception must stay in place. A `std::string_view`
        /// must be readable.
        #[export_name = concat!("_ZN5realm", $class, "C1E", $params)]
        pub unsafe extern $abi fn $c1($this: *mut u8 $(, $arg: $type)*) $body

        /// # Safety
        #[doc = concat!("As for [`", stringify!($c1), "`].")]
        #[export_name = concat!("_ZN5realm", $class, "C2E", $params)]
        pub unsafe extern $abi fn $c2($this: *mut u8 $(, $arg: $type)*) {
            // SAFETY: same contract.
            unsafe { $c1($this $(, $arg)*) } // Throws
        }
    )*};
}

/// Gives `status` to a new exception, and leaves it null.
///
/// # Safety
/// `this` must be writable.
unsafe fn construct_from_status(this: *mut u8, vtable: &'static [Slot; 5], status: &mut Status) {
    let base = Base { vptr: address_point(vtable), status: core::mem::replace(status, Status::OK) };
    // SAFETY: same contract.
    unsafe { this.cast::<Base>().write(base) }
}

constructors! {
    /// `Exception(ErrorCodes::Error, std::string_view)`
    "9Exception", "NS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE", "C-unwind":
    exception_c1, exception_c2(this, code: i32, len: usize, data: *const u8) {
        // SAFETY: same contract.
        unsafe { construct(this, &Exception::VTABLE, code, view_bytes(len, data)) } // Throws
    }
    /// `LogicError(ErrorCodes::Error, std::string_view)`
    "10LogicError", "NS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE", "C-unwind":
    logic_error_c1, logic_error_c2(this, code: i32, len: usize, data: *const u8) {
        // SAFETY: same contract.
        unsafe { construct(this, &LogicError::VTABLE, code, view_bytes(len, data)) } // Throws
    }
    /// `RuntimeError(ErrorCodes::Error, std::string_view)`
    "12RuntimeError", "NS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE", "C-unwind":
    runtime_error_c1, runtime_error_c2(this, code: i32, len: usize, data: *const u8) {
        // SAFETY: same contract.
        unsafe { construct(this, &RuntimeError::VTABLE, code, view_bytes(len, data)) } // Throws
    }
    /// `InvalidArgument(ErrorCodes::Error, std::string_view)`
    "15InvalidArgument", "NS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE", "C-unwind":
    invalid_argument_c1, invalid_argument_c2(this, code: i32, len: usize, data: *const u8) {
        // SAFETY: same contract.
        unsafe { construct(this, &InvalidArgument::VTABLE, code, view_bytes(len, data)) } // Throws
    }
    /// `InvalidArgument(std::string_view)`: code `InvalidArgument`.
    "15InvalidArgument", "St17basic_string_viewIcSt11char_traitsIcEE", "C-unwind":
    invalid_argument_msg_c1, invalid_argument_msg_c2(this, len: usize, data: *const u8) {
        // SAFETY: same contract.
        unsafe { invalid_argument_c1(this, code::InvalidArgument, len, data) } // Throws
    }

    /// `Exception(Status)`. The caller destroys the argument, which is OK then.
    "9Exception", "NS_6StatusE", "C":
    exception_from_status_c1, exception_from_status_c2(this, status: &mut Status) {
        // SAFETY: same contract.
        unsafe { construct_from_status(this, &Exception::VTABLE, status) }
    }
    /// `RuntimeError(Status&&)`
    "12RuntimeError", "ONS_6StatusE", "C":
    runtime_error_from_status_c1, runtime_error_from_status_c2(this, status: &mut Status) {
        // SAFETY: same contract.
        unsafe { construct_from_status(this, &RuntimeError::VTABLE, status) }
    }

    /// `UnsupportedFileFormatVersion(int version)`
    "28UnsupportedFileFormatVersion", "i", "C-unwind":
    unsupported_file_format_version_c1, unsupported_file_format_version_c2(this, version: i32) {
        let fmt = c"Database has an unsupported version (%1) and cannot be upgraded";
        with_format(fmt, &[Printable::int(version.into())], |message| {
            // SAFETY: same contract.
            unsafe {
                let vtable = &UnsupportedFileFormatVersion::VTABLE;
                construct(this, vtable, code::UnsupportedFileFormatVersion, message); // Throws
                (&raw mut (*this.cast::<UnsupportedVersion>()).source_version).write(version);
            }
        }) // Throws
    }
    /// `OutOfBounds(std::string_view msg, size_t idx, size_t sz)`
    "11OutOfBounds", "St17basic_string_viewIcSt11char_traitsIcEEmm", "C-unwind":
    out_of_bounds_c1, out_of_bounds_c2(this, len: usize, data: *const u8, index: usize, size: usize) {
        // SAFETY: same contract.
        let called = Printable::bytes(unsafe { view_bytes(len, data) });
        let args = [Printable::uint(index as u64), called, Printable::uint((size as u64).wrapping_sub(1))];
        let (fmt, args) = match size {
            0 => (c"Requested index %1 calling %2 when empty", &args[..2]),
            _ => (c"Requested index %1 calling %2 when max is %3", &args[..]),
        };
        with_format(fmt, args, |message| {
            // SAFETY: same contract.
            unsafe {
                construct(this, &OutOfBounds::VTABLE, code::OutOfBounds, message); // Throws
                let this = this.cast::<Bounds>();
                (&raw mut (*this).index).write(index);
                (&raw mut (*this).size).write(size);
            }
        }) // Throws
    }

    /// `FileAccessError(ErrorCodes::Error, std::string_view msg, std::string_view path, int err)`
    "15FileAccessError", "NS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEES6_i", "C-unwind":
    file_access_error_c1, file_access_error_c2(
        this, code: i32, len: usize, data: *const u8, path_len: usize, path: *const u8, errno: i32
    ) {
        // SAFETY: same contract.
        unsafe {
            let (message, path) = (view_bytes(len, data), view_bytes(path_len, path)); // Throws
            construct_file_error(this, &FileAccessError::VTABLE, code, message, path, errno) // Throws
        }
    }
    /// `InvalidDatabase(const std::string& msg, const std::string& path)`
    "15InvalidDatabase", "RKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_", "C-unwind":
    invalid_database_c1, invalid_database_c2(this, message: &StdString, path: &StdString) {
        // SAFETY: same contract.
        unsafe { invalid_database_construct(this, message.as_bytes(), path) } // Throws
    }
    /// `IncompatibleLockFile(const std::string& path, const std::string& msg)`
    "20IncompatibleLockFile", "RKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_", "C-unwind":
    incompatible_lock_file_c1, incompatible_lock_file_c2(this, path: &StdString, message: &StdString) {
        let fmt = c"Realm file '%1' is currently open in another process which cannot share access with this \
                    process. This could either be due to the existing process being a different architecture or due \
                    to the existing process using an incompatible version of Realm. If the other process is Realm \
                    Studio, you may need to update it (or update Realm if your Studio version is too new), and if \
                    using an iOS simulator, make sure that you are using a 64-bit simulator. Underlying problem: %2";
        let path = path.as_bytes();
        with_format(fmt, &[path, message.as_bytes()].map(Printable::bytes), |message| {
            // SAFETY: same contract.
            unsafe {
                let vtable = &IncompatibleLockFile::VTABLE;
                construct_file_error(this, vtable, code::IncompatibleLockFile, message, path, 0) // Throws
            }
        }) // Throws
    }
    /// `IncompatibleHistories(const std::string& msg, const std::string& path)`
    "21IncompatibleHistories", "RKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_", "C-unwind":
    incompatible_histories_c1, incompatible_histories_c2(this, message: &StdString, path: &StdString) {
        let suffix = b" Synchronized Realms cannot be opened in non-sync mode, and vice versa.";
        with_concat(message.as_bytes(), suffix, |message| {
            // SAFETY: same contract.
            unsafe {
                let vtable = &IncompatibleHistories::VTABLE;
                let code = code::IncompatibleHistories;
                construct_file_error(this, vtable, code, message, path.as_bytes(), 0) // Throws
            }
        }) // Throws
    }
    /// `FileFormatUpgradeRequired(const std::string& path)`
    "25FileFormatUpgradeRequired", "RKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE", "C-unwind":
    file_format_upgrade_required_c1, file_format_upgrade_required_c2(this, path: &StdString) {
        let message = b"Database upgrade required but prohibited.";
        // SAFETY: same contract.
        unsafe {
            let vtable = &FileFormatUpgradeRequired::VTABLE;
            let code = code::FileFormatUpgradeRequired;
            construct_file_error(this, vtable, code, message, path.as_bytes(), 0) // Throws
        }
    }
}

/// Calls `f` with `lhs + rhs`, which is allocated once.
fn with_concat(lhs: &[u8], rhs: &[u8], f: impl FnOnce(&[u8])) {
    with_string(b"", |text| {
        text.reserve(lhs.len() + rhs.len()); // Throws
        text.append(lhs);
        text.append(rhs);
        f(text.as_bytes()) // Throws
    })
}

/// The body of [`invalid_database_c1`].
///
/// # Safety
/// As for that.
pub(crate) unsafe fn invalid_database_construct(this: *mut u8, message: &[u8], path: &StdString) {
    let path = path.as_bytes();
    let construct = |message: &[u8]| {
        let vtable = &InvalidDatabase::VTABLE;
        // SAFETY: same contract.
        unsafe { construct_file_error(this, vtable, code::InvalidDatabase, message, path, 0) } // Throws
    };
    if path.is_empty() {
        with_concat(b"Failed to memory buffer:", message, construct) // Throws
    } else {
        let args = [path, message].map(Printable::bytes);
        with_format(c"Failed to open Realm file at path '%1': %2", &args, construct) // Throws
    }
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
///
/// # Safety
/// `out` must be writable. `exception` must be of the class for the selector.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_exception_to_status_handler(
    out: *mut Status,
    selector: i32,
    exception: *const u8,
) {
    // SAFETY: same contract.
    unsafe {
        out.write(match selector {
            // catch (const Exception& e): return e.to_status();
            1 => (*exception.cast::<Base>()).status.clone(),
            // catch (const std::exception& e)
            2 => describe_std_exception(exception),
            // catch (...): REALM_UNREACHABLE();
            _ => {
                let mut values = [0; 2];
                let message = c"Unreachable code".as_ptr().cast();
                crate::terminate::terminate(message, EXCEPTIONS_CPP.as_ptr(), 82, &mut values)
            }
        })
    }
}

/// `Status(UnknownError, format("Caught std::exception of type %1: %2", get_type_name(e), e.what()))`
///
/// # Safety
/// `exception` must be a `std::exception`.
unsafe fn describe_std_exception(exception: *const u8) -> Status {
    type What = unsafe extern "C-unwind" fn(*const u8) -> *const c_char;
    const WHAT: usize = 0x10;
    const TYPE_INFO_NAME: usize = 1;
    // SAFETY: same contract. The type info is in front of the address point, and has a pointer to its name.
    unsafe {
        let what = vtable_fn::<What>(exception, WHAT)(exception); // Throws
        let type_info = *exception.cast::<*const *const *const c_char>().read().sub(1);
        let name = CStr::from_ptr(*type_info.add(TYPE_INFO_NAME)).to_bytes();
        // The name of a local class starts with an asterisk.
        let name = name.strip_prefix(b"*").unwrap_or(name);
        let mut type_name = StdStringObj::new();
        with_string(name, |mangled| {
            type_name.construct(|type_name| {
                util_demangle(type_name, (&raw const *mangled).cast()); // Throws
            })
        });
        let args = [type_name.string().as_bytes(), CStr::from_ptr(what).to_bytes()].map(Printable::bytes);
        Status::format(code::UnknownError, c"Caught std::exception of type %1: %2", &args) // Throws
    }
}

// --- throwing the classes with a constructor of their own ---

/// `throw Class(..)`
///
/// # Safety
/// `build` must construct an object of the class at its argument, which has room for `T`. The type info and
/// destructor must be those of the class.
pub(crate) unsafe fn throw_new<T>(type_info: &[Slot; 3], d1: unsafe extern "C" fn(*mut u8), build: impl FnOnce(*mut u8)) -> ! {
    let pending = PendingException::new(size_of::<T>()); // Throws
    build(pending.ptr()); // Throws
    // SAFETY: same contract.
    unsafe { pending.throw(type_info.as_ptr().cast(), d1) }
}

/// `throw FileAccessError(code, message, path, errno)`
#[cold]
pub(crate) fn throw_file_access_error(code: i32, message: &[u8], path: &[u8], errno: i32) -> ! {
    use FileAccessError::{d1, TI, VTABLE};
    // SAFETY: this constructs the class.
    unsafe { throw_new::<FileError>(&TI, d1, |this| construct_file_error(this, &VTABLE, code, message, path, errno)) }
}
/// `throw OutOfDiskSpace(message)`
#[cold]
pub(crate) fn throw_out_of_disk_space(message: &[u8]) -> ! {
    use OutOfDiskSpace::{d1, TI, VTABLE};
    // SAFETY: this constructs the class.
    unsafe { throw_new::<Base>(&TI, d1, |this| construct(this, &VTABLE, code::OutOfDiskSpace, message)) }
}
/// `throw IncompatibleLockFile(path, message)`
#[cold]
pub(crate) fn throw_incompatible_lock_file(path: &StdString, message: &StdString) -> ! {
    use IncompatibleLockFile::{d1, TI};
    // SAFETY: this constructs the class.
    unsafe { throw_new::<FileError>(&TI, d1, |this| incompatible_lock_file_c1(this, path, message)) }
}
/// `throw IncompatibleHistories(message, path)`
#[cold]
pub(crate) fn throw_incompatible_histories(message: &StdString, path: &StdString) -> ! {
    use IncompatibleHistories::{d1, TI};
    // SAFETY: this constructs the class.
    unsafe { throw_new::<FileError>(&TI, d1, |this| incompatible_histories_c1(this, message, path)) }
}
/// `throw UnsupportedFileFormatVersion(version)`
#[cold]
pub(crate) fn throw_unsupported_file_format_version(version: i32) -> ! {
    use UnsupportedFileFormatVersion::{d1, TI};
    // SAFETY: this constructs the class.
    unsafe { throw_new::<UnsupportedVersion>(&TI, d1, |this| unsupported_file_format_version_c1(this, version)) }
}
/// `throw FileFormatUpgradeRequired(path)`
#[cold]
pub(crate) fn throw_file_format_upgrade_required(path: &StdString) -> ! {
    use FileFormatUpgradeRequired::{d1, TI};
    // SAFETY: this constructs the class.
    unsafe { throw_new::<FileError>(&TI, d1, |this| file_format_upgrade_required_c1(this, path)) }
}
/// `throw DB::BadVersion(version)`
#[cold]
pub(crate) fn throw_db_bad_version(version: u64) -> ! {
    use DbBadVersion::{d1, TI, VTABLE};
    let build = |this| {
        let fmt = c"Unable to lock version %1 as it does not exist or has been cleaned up.";
        with_format(fmt, &[Printable::uint(version)], |message| {
            // SAFETY: the storage is that of the exception.
            unsafe { construct(this, &VTABLE, code::BadVersion, message) } // Throws
        })
    };
    // SAFETY: this constructs the class.
    unsafe { throw_new::<Base>(&TI, d1, build) }
}
