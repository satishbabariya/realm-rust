//! Throws an [`Error`], with a message that is formatted as in C++.

#![forbid(unsafe_code)]

use core::ffi::CStr;

pub(crate) use crate::error::Class;

use crate::error::Error;
use crate::error_codes::code;
use crate::to_string::with_format;
use crate::types::Printable;

/// `throw Class(code, message)`
#[cold]
pub(crate) fn throw(class: Class, code: i32, message: &[u8]) -> ! {
    Error::new(class, code, message).throw()
}

/// `util::format(fmt, args...)`. The format may use no more than `args`.
pub(crate) fn format(fmt: &CStr, args: &[Printable]) -> Vec<u8> {
    with_format(fmt, args, <[u8]>::to_vec) // Throws
}

/// `throw Class(code, util::format(fmt, args...))`. The format may use no more than `args`.
#[cold]
pub(crate) fn throw_format(class: Class, code: i32, fmt: &CStr, args: &[Printable]) -> ! {
    throw(class, code, &format(fmt, args))
}

/// `throw OutOfBounds(message, ndx, len)`
#[cold]
pub(crate) fn throw_out_of_bounds(message: &[u8], ndx: usize, len: usize) -> ! {
    let args = [Printable::uint(ndx as u64), Printable::bytes(message), Printable::uint((len as u64).wrapping_sub(1))];
    let (fmt, args) = match len {
        0 => (c"Requested index %1 calling %2 when empty", &args[..2]),
        _ => (c"Requested index %1 calling %2 when max is %3", &args[..]),
    };
    throw_format(Class::OutOfBounds, code::OutOfBounds, fmt, args)
}

/// `throw InvalidArgument(message)`
#[cold]
pub(crate) fn throw_invalid_argument(message: &[u8]) -> ! {
    throw(Class::InvalidArgument, code::InvalidArgument, message)
}

/// Throws an error of a class that is not a `realm::Exception`.
#[cold]
pub(crate) fn throw_foreign(class: Class, message: &[u8]) -> ! {
    Error::foreign(class, message).throw()
}

/// `throw std::bad_alloc()`
#[cold]
pub(crate) fn throw_bad_alloc() -> ! {
    throw_foreign(Class::StdBadAlloc, b"std::bad_alloc")
}

/// `std::__throw_length_error(message)`
#[cold]
pub(crate) fn throw_length_error(message: &[u8]) -> ! {
    throw_foreign(Class::StdLogicError, message)
}

/// `std::__throw_out_of_range_fmt(...)`. The format is for `util::format`.
#[cold]
pub(crate) fn throw_out_of_range(fmt: &CStr, ndx: usize, len: usize) -> ! {
    throw_foreign(Class::StdOutOfRange, &format(fmt, &[ndx, len].map(|value| Printable::uint(value as u64))))
}

/// `throw std::runtime_error(message)`
#[cold]
pub(crate) fn throw_runtime_error(message: &[u8]) -> ! {
    throw_foreign(Class::StdRuntimeError, message)
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

/// `throw FileAccessError(code, message, path, errno)`
#[cold]
pub(crate) fn throw_file_access_error(code: i32, message: &[u8], path: &[u8], errno: i32) -> ! {
    Error::file(Class::FileAccessError, code, message, path, errno).throw()
}

/// `throw InvalidDatabase(message, path)`
#[cold]
pub(crate) fn throw_invalid_database(message: &[u8], path: &[u8]) -> ! {
    let message = if path.is_empty() {
        [b"Failed to memory buffer:", message].concat()
    } else {
        format(c"Failed to open Realm file at path '%1': %2", &[path, message].map(Printable::bytes))
    };
    Error::file(Class::InvalidDatabase, code::InvalidDatabase, message, path, 0).throw()
}

/// `throw OutOfDiskSpace(message)`
#[cold]
pub(crate) fn throw_out_of_disk_space(message: &[u8]) -> ! {
    throw(Class::OutOfDiskSpace, code::OutOfDiskSpace, message)
}

/// `throw IncompatibleLockFile(path, message)`
#[cold]
pub(crate) fn throw_incompatible_lock_file(path: &[u8], message: &[u8]) -> ! {
    let fmt = c"Realm file '%1' is currently open in another process which cannot share access with this \
                process. This could either be due to the existing process being a different architecture or due \
                to the existing process using an incompatible version of Realm. If the other process is Realm \
                Studio, you may need to update it (or update Realm if your Studio version is too new), and if \
                using an iOS simulator, make sure that you are using a 64-bit simulator. Underlying problem: %2";
    let message = format(fmt, &[path, message].map(Printable::bytes));
    Error::file(Class::IncompatibleLockFile, code::IncompatibleLockFile, message, path, 0).throw()
}

/// `throw IncompatibleHistories(message, path)`
#[cold]
pub(crate) fn throw_incompatible_histories(message: &[u8], path: &[u8]) -> ! {
    let suffix = b" Synchronized Realms cannot be opened in non-sync mode, and vice versa.";
    let message = [message, suffix].concat();
    Error::file(Class::IncompatibleHistories, code::IncompatibleHistories, message, path, 0).throw()
}

/// `throw UnsupportedFileFormatVersion(version)`
#[cold]
pub(crate) fn throw_unsupported_file_format_version(version: i32) -> ! {
    let fmt = c"Database has an unsupported version (%1) and cannot be upgraded";
    let class = Class::UnsupportedFileFormatVersion;
    throw_format(class, code::UnsupportedFileFormatVersion, fmt, &[Printable::int(version.into())])
}

/// `throw FileFormatUpgradeRequired(path)`
#[cold]
pub(crate) fn throw_file_format_upgrade_required(path: &[u8]) -> ! {
    let message = b"Database upgrade required but prohibited.";
    Error::file(Class::FileFormatUpgradeRequired, code::FileFormatUpgradeRequired, message, path, 0).throw()
}

/// `throw DB::BadVersion(version)`
#[cold]
pub(crate) fn throw_db_bad_version(version: u64) -> ! {
    let fmt = c"Unable to lock version %1 as it does not exist or has been cleaned up.";
    throw_format(Class::BadVersion, code::BadVersion, fmt, &[Printable::uint(version)])
}
