//! Port of `realm/backup_restore.cpp`: `BackupHandler`, which `DB::open` runs on
//! every open (`must_restore_from_backup`, `cleanup_backups`) and on a file
//! format upgrade (`backup_realm_if_needed`).
//!
//! Nothing here writes the `.realm` file, but all of it runs before the first
//! commit, so its heap traffic is mirrored allocation by allocation (the oracle
//! heap-leak hazard, JOURNAL): every `std::string` gets the capacity libstdc++
//! would give it. A copy-assign into an empty string doubles 15 -> 30,
//! `operator+(const string&, const char*)` reserves the same way, and a
//! constructed copy or substring is exact.
//!
//! Also defined here, because `backup_restore.cpp.o` is the first archive
//! member to emit them: the two static version lists (built from
//! `.init_array`; see "Deviation" below), and `util::AppendToFileLogger`'s
//! destructors, vtable and RTTI. Its constructor is inline in `logger.hpp`
//! and is mirrored in `ensure_logger`.
//!
//! The `catch (...)` blocks of `cleanup_backups` and `backup_realm_if_needed`
//! use `cxx::try_catch_all`.
//!
//! Deviations (unobservable in the file and in the probe):
//! - The static vectors are built by a Rust `.init_array` entry, which runs
//!   before the C++ static initializers instead of at this object's place
//!   among them. They are the same two allocations (28 and 48 bytes) with the
//!   same `__cxa_atexit` destruction.
//! - The prefix of an empty path is `.`. C++ reads the byte before the path to
//!   decide that.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::ffi::{c_char, CStr};
use core::mem::offset_of;
use core::ptr::null_mut;
use core::sync::atomic::Ordering;

use crate::abi::layout as L;
use crate::abi::vtable::{address_point, name_bytes, si_class_type_info, Slot};
use crate::cxx::{operator_delete, try_catch_all, OnUnwind, StdStringObj};
use crate::file::{
    file_copy, file_exists, file_move, file_remove, file_try_remove, get_free_space, get_size_static_path,
    last_write_time, File,
};
use crate::file_stream::FileStreambuf;
use crate::libstdcxx::{CxxBox, StdString, StdVec};
use crate::logger::{stream_logger, Logger, StreamLogger, CAT_STORAGE};
use crate::memory_output_stream::Ostream;
use crate::time::util_gmtime;
use crate::to_string::{format_into, with_built};
use crate::types::Printable;
use crate::utilities::Tm;

extern "C" {
    fn __cxa_atexit(f: unsafe extern "C" fn(*mut u8), obj: *mut u8, dso: *mut u8) -> i32;
    static __dso_handle: u8;
    fn time(t: *mut i64) -> i64;
    fn strftime(s: *mut u8, max: usize, fmt: *const c_char, tm: *const Tm) -> usize;
}

/// The current time.
fn now() -> i64 {
    // SAFETY: the result needs no place.
    unsafe { time(null_mut()) }
}

// --- AppendToFileLogger ----------------------------------------------------------

/// `util::AppendToFileLogger`: a `StreamLogger` with its own stream. It must stay in place.
#[repr(C)]
pub struct AppendToFileLogger {
    base: StreamLogger,
    file: File,
    streambuf: FileStreambuf,
    out: Ostream,
}

const _: () = {
    assert!(size_of::<AppendToFileLogger>() == L::AppendToFileLogger_SIZE);
    assert!(offset_of!(AppendToFileLogger, base) == 0);
    assert!(offset_of!(AppendToFileLogger, file) == L::AppendToFileLogger_m_file);
    assert!(offset_of!(AppendToFileLogger, streambuf) == L::AppendToFileLogger_m_streambuf);
    assert!(offset_of!(AppendToFileLogger, out) == L::AppendToFileLogger_m_out);
};

const APPEND_TO_FILE_LOGGER_NAME: &str = "N5realm4util18AppendToFileLoggerE\0";
#[export_name = "_ZTSN5realm4util18AppendToFileLoggerE"]
pub static APPEND_TO_FILE_LOGGER_TS: [u8; APPEND_TO_FILE_LOGGER_NAME.len()] = name_bytes(APPEND_TO_FILE_LOGGER_NAME);
#[export_name = "_ZTIN5realm4util18AppendToFileLoggerE"]
pub static APPEND_TO_FILE_LOGGER_TI: [Slot; 3] =
    si_class_type_info(&APPEND_TO_FILE_LOGGER_TS, stream_logger::TI.as_ptr().cast());
#[export_name = "_ZTVN5realm4util18AppendToFileLoggerE"]
pub static APPEND_TO_FILE_LOGGER_VTABLE: [Slot; 5] = [
    Slot(core::ptr::null()),
    Slot(APPEND_TO_FILE_LOGGER_TI.as_ptr().cast()),
    Slot(append_to_file_logger_d1 as *const u8),
    Slot(append_to_file_logger_d0 as *const u8),
    Slot(stream_logger::do_log as *const u8),
];

impl AppendToFileLogger {
    /// The size of the buffer of a `File::Streambuf`, unless its owner chooses another.
    const BUFFER_SIZE: usize = 4096;

    /// `AppendToFileLogger(path)`
    ///
    /// # Safety
    /// `this` must be writable, and the logger must stay in place.
    unsafe fn construct(this: *mut Self, path: &[u8]) {
        // SAFETY: same contract. The members are constructed in their order, and each one is
        // destroyed if a later one throws.
        unsafe {
            let logger = &raw mut (*this).base.base;
            Logger::construct(logger); // Throws
            let logger_guard = OnUnwind::new(logger, Logger::destroy);
            (*logger).vptr = address_point(&APPEND_TO_FILE_LOGGER_VTABLE);
            let out = &raw mut (*this).out;
            (&raw mut (*this).base.out).write(out.cast());

            let file = &raw mut (*this).file;
            File::construct_open(file, path, L::File_mode_Append); // Throws
            let file_guard = OnUnwind::new(file, File::destroy);

            let streambuf = &raw mut (*this).streambuf;
            FileStreambuf::construct(streambuf, file, Self::BUFFER_SIZE); // Throws
            let streambuf_guard = OnUnwind::new(streambuf, FileStreambuf::destroy);

            Ostream::construct(out, streambuf.cast()); // Throws
            streambuf_guard.disarm();
            file_guard.disarm();
            logger_guard.disarm();
        }
    }
}

/// `AppendToFileLogger::~AppendToFileLogger()`: the stream, its buffer (which writes what is left to
/// the file), the file, then `~Logger`.
///
/// # Safety
/// `this` must be such a logger that is not used again.
#[export_name = "_ZN5realm4util18AppendToFileLoggerD2Ev"]
pub unsafe extern "C-unwind" fn append_to_file_logger_d2(this: *mut AppendToFileLogger) {
    // SAFETY: same contract.
    unsafe {
        (*this).base.base.vptr = address_point(&APPEND_TO_FILE_LOGGER_VTABLE);
        Ostream::destroy(&raw mut (*this).out);
        FileStreambuf::destroy(&raw mut (*this).streambuf);
        File::destroy(&raw mut (*this).file);
        Logger::destroy(&raw mut (*this).base.base);
    }
}

/// # Safety
/// As for [`append_to_file_logger_d2`].
#[export_name = "_ZN5realm4util18AppendToFileLoggerD1Ev"]
pub unsafe extern "C-unwind" fn append_to_file_logger_d1(this: *mut AppendToFileLogger) {
    // SAFETY: same contract.
    unsafe { append_to_file_logger_d2(this) }
}

/// # Safety
/// As for [`append_to_file_logger_d2`], and `this` must be from `new`.
#[export_name = "_ZN5realm4util18AppendToFileLoggerD0Ev"]
pub unsafe extern "C-unwind" fn append_to_file_logger_d0(this: *mut AppendToFileLogger) {
    // SAFETY: same contract.
    unsafe {
        append_to_file_logger_d2(this);
        operator_delete(this.cast(), size_of::<AppendToFileLogger>());
    }
}

// --- BackupHandler ---------------------------------------------------------------

/// A version, and the age in seconds from which its backup is deleted.
pub(crate) type VersionTime = [i32; 2];

/// `BackupHandler`. It has strings, so it must stay in place.
#[repr(C)]
pub struct BackupHandler {
    path: StdString,
    prefix: StdString,
    time_buf: [u8; L::BackupHandler_m_time_buf_SIZE],
    accepted_versions: StdVec<i32>,
    delete_versions: StdVec<VersionTime>,
    /// The logger that this owns, or null.
    logger: *mut AppendToFileLogger,
}

const _: () = {
    assert!(size_of::<BackupHandler>() == L::BackupHandler_SIZE);
    assert!(offset_of!(BackupHandler, path) == L::BackupHandler_m_path);
    assert!(offset_of!(BackupHandler, prefix) == L::BackupHandler_m_prefix);
    assert!(offset_of!(BackupHandler, time_buf) == L::BackupHandler_m_time_buf);
    assert!(offset_of!(BackupHandler, accepted_versions) == L::BackupHandler_m_accepted_versions);
    assert!(offset_of!(BackupHandler, delete_versions) == L::BackupHandler_m_delete_versions);
    assert!(offset_of!(BackupHandler, logger) == L::BackupHandler_m_logger);
};

/// `to = from` for an empty vector: one allocation of the exact size.
fn copy_into_empty<T: Copy>(to: &mut StdVec<T>, from: &StdVec<T>) {
    to.reserve(from.len()); // Throws
    for &value in from.as_slice() {
        to.push(value);
    }
}

impl BackupHandler {
    /// `BackupHandler(path, accepted, to_be_deleted)`
    ///
    /// # Safety
    /// `this` must be writable, and the handler must stay in place.
    unsafe fn construct(
        this: *mut Self,
        path: &StdString,
        accepted: &StdVec<i32>,
        to_be_deleted: &StdVec<VersionTime>,
    ) {
        // SAFETY: same contract. The strings and vectors are empty at first, which needs no memory.
        let (this, on_unwind) = unsafe {
            StdString::construct_from(&raw mut (*this).path, b"");
            StdString::construct_from(&raw mut (*this).prefix, b"");
            (&raw mut (*this).time_buf).write([0; _]);
            (&raw mut (*this).accepted_versions).write(StdVec::EMPTY);
            (&raw mut (*this).delete_versions).write(StdVec::EMPTY);
            (&raw mut (*this).logger).write(null_mut());
            (&mut *this, OnUnwind::new(this, Self::destroy))
        };
        this.path.copy_assign(path); // Throws
        // SAFETY: this constructs the string.
        unsafe {
            with_built(
                |prefix| {
                    get_prefix_from_path(prefix, path); // Throws
                },
                |prefix| this.prefix.move_assign(prefix),
            )
        };
        copy_into_empty(&mut this.accepted_versions, accepted); // Throws
        copy_into_empty(&mut this.delete_versions, to_be_deleted); // Throws
        on_unwind.disarm();
    }

    /// `~BackupHandler()`
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            (*this).set_logger(null_mut());
            (*this).delete_versions.free();
            (*this).accepted_versions.free();
            StdString::destroy(&raw mut (*this).prefix);
            StdString::destroy(&raw mut (*this).path);
        }
    }

    /// Owns `logger` from now on, and deletes the old one.
    fn set_logger(&mut self, logger: *mut AppendToFileLogger) {
        let old = core::mem::replace(&mut self.logger, logger);
        if !old.is_null() {
            // SAFETY: this owns the old logger, which is of this very class.
            unsafe { append_to_file_logger_d0(old) }
        }
    }

    /// Calls `f` with `backup_name(prefix, version)`.
    fn with_backup_name<R>(&mut self, version: i32, f: impl FnOnce(&mut Self, &StdString) -> R) -> R {
        let mut name = StdStringObj::new();
        let args = [Printable::bytes(self.prefix.as_bytes()), Printable::int(version.into())];
        // SAFETY: this constructs the string, which stays in place.
        unsafe { name.construct(|name| format_into(name.cast(), c"%1v%2.backup.realm", &args)) }; // Throws
        f(self, name.string()) // Throws
    }

    /// `backup_exists(prefix, version)`
    fn backup_exists(&mut self, version: i32) -> bool {
        self.with_backup_name(version, |_, name| file_exists(name)) // Throws
    }

    /// The first accepted version that has a backup.
    fn accepted_backup(&mut self) -> Option<i32> {
        for i in 0..self.accepted_versions.len() {
            let version = self.accepted_versions.as_slice()[i];
            // Throws
            if self.backup_exists(version) {
                return Some(version);
            }
        }
        None
    }

    /// `m_logger->log(LogCategory::storage, level, fmt, m_time_buf, name[, age])`, if the logger logs
    /// that level.
    fn log(&self, level: i32, fmt: &CStr, name: &StdString, age: Option<f64>) {
        let (logger, category) = (self.logger.cast::<Logger>(), CAT_STORAGE.get());
        // SAFETY: this owns the logger.
        if unsafe { (*logger).threshold(category) }.load(Ordering::Relaxed) > level {
            return;
        }
        let time = CStr::from_bytes_until_nul(&self.time_buf).map_or(&[][..], CStr::to_bytes);
        let age_arg = age.map_or(Printable::EMPTY, Printable::double);
        let args = [Printable::bytes(time), Printable::bytes(name.as_bytes()), age_arg];
        let args = if age.is_some() { &args[..] } else { &args[..2] };
        // SAFETY: this constructs the string, and owns the logger.
        unsafe {
            with_built(
                |message| format_into(message, fmt, args),
                |message| Logger::log(logger, category, level, message),
            )
        } // Throws
    }

    /// `ensure_logger()`: a new logger that appends to `<path>.backup-log`.
    fn ensure_logger(&mut self) {
        let path = self.path.as_bytes();
        // SAFETY: this constructs the string, and then the logger.
        let logger = unsafe {
            with_built(
                |log_path| StdString::construct_concat(log_path, path, b".backup-log"),
                |log_path| CxxBox::construct(|new| AppendToFileLogger::construct(new, log_path.as_bytes())),
            )
        }; // Throws
        self.set_logger(logger.into_raw());
    }

    /// `prep_logging()`
    fn prep_logging(&mut self) {
        self.ensure_logger(); // Throws
        let mut tm = core::mem::MaybeUninit::uninit();
        // SAFETY: `util_gmtime` writes the time, and the buffer has room for its size.
        unsafe {
            util_gmtime(tm.as_mut_ptr(), now()); // Throws
            strftime(self.time_buf.as_mut_ptr(), self.time_buf.len(), c"%c".as_ptr(), tm.as_ptr());
        }
    }
}

/// `void BackupHandler::ensure_logger()`
#[export_name = "_ZN5realm13BackupHandler13ensure_loggerEv"]
pub extern "C-unwind" fn ensure_logger(this: &mut BackupHandler) {
    this.ensure_logger() // Throws
}

/// `void BackupHandler::prep_logging()`
#[export_name = "_ZN5realm13BackupHandler12prep_loggingEv"]
pub extern "C-unwind" fn prep_logging(this: &mut BackupHandler) {
    this.prep_logging() // Throws
}

/// `static std::string BackupHandler::get_prefix_from_path(const std::string&)`
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
#[export_name = "_ZN5realm13BackupHandler20get_prefix_from_pathERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn get_prefix_from_path(ret: *mut StdString, path: &StdString) -> *mut StdString {
    let path = path.as_bytes();
    // SAFETY: same contract.
    unsafe {
        if path.len() > 6 && path.ends_with(b".realm") {
            StdString::construct_from(ret, &path[..path.len() - 5]); // Throws; with the '.'
        } else if path.ends_with(b".") {
            StdString::construct_from(ret, path); // Throws
        } else {
            StdString::construct_concat(ret, path, b"."); // Throws
        }
    }
    ret
}

/// `BackupHandler(const std::string& path, const VersionList&, const VersionTimeList&)`
///
/// # Safety
/// `this` must be writable, and the handler must stay in place.
#[export_name = "_ZN5realm13BackupHandlerC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKSt6vectorIiSaIiEERKS9_ISt4pairIiiESaISF_EE"]
pub unsafe extern "C-unwind" fn ctor_c2(
    this: *mut BackupHandler,
    path: &StdString,
    accepted: &StdVec<i32>,
    to_be_deleted: &StdVec<VersionTime>,
) {
    // SAFETY: same contract.
    unsafe { BackupHandler::construct(this, path, accepted, to_be_deleted) } // Throws
}

/// # Safety
/// As for [`ctor_c2`].
#[export_name = "_ZN5realm13BackupHandlerC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKSt6vectorIiSaIiEERKS9_ISt4pairIiiESaISF_EE"]
pub unsafe extern "C-unwind" fn ctor_c1(
    this: *mut BackupHandler,
    path: &StdString,
    accepted: &StdVec<i32>,
    to_be_deleted: &StdVec<VersionTime>,
) {
    // SAFETY: same contract.
    unsafe { BackupHandler::construct(this, path, accepted, to_be_deleted) } // Throws
}

/// The implicit `~BackupHandler()`.
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm13BackupHandlerD2Ev"]
pub unsafe extern "C" fn backup_handler_d2(this: *mut BackupHandler) {
    // SAFETY: same contract.
    unsafe { BackupHandler::destroy(this) }
}

/// # Safety
/// As for [`backup_handler_d2`].
#[export_name = "_ZN5realm13BackupHandlerD1Ev"]
pub unsafe extern "C" fn backup_handler_d1(this: *mut BackupHandler) {
    // SAFETY: same contract.
    unsafe { BackupHandler::destroy(this) }
}

/// `std::string BackupHandler::get_prefix() const`
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
#[export_name = "_ZNK5realm13BackupHandler10get_prefixB5cxx11Ev"]
pub unsafe extern "C-unwind" fn get_prefix(ret: *mut StdString, this: &BackupHandler) -> *mut StdString {
    // SAFETY: same contract.
    unsafe { StdString::construct_from(ret, this.prefix.as_bytes()) }; // Throws
    ret
}

/// `bool BackupHandler::is_accepted_file_format(int) const noexcept`
#[export_name = "_ZNK5realm13BackupHandler23is_accepted_file_formatEi"]
pub extern "C" fn is_accepted_file_format(this: &BackupHandler, version: i32) -> bool {
    this.accepted_versions.as_slice().contains(&version)
}

/// `bool BackupHandler::must_restore_from_backup(int) const`
#[export_name = "_ZNK5realm13BackupHandler24must_restore_from_backupEi"]
pub extern "C-unwind" fn must_restore_from_backup(this: &mut BackupHandler, current_version: i32) -> bool {
    if current_version == 0 || is_accepted_file_format(this, current_version) {
        return false;
    }
    this.accepted_backup().is_some() // Throws
}

/// `void BackupHandler::restore_from_backup()`
#[export_name = "_ZN5realm13BackupHandler19restore_from_backupEv"]
pub extern "C-unwind" fn restore_from_backup(this: &mut BackupHandler) {
    // Throws
    if let Some(version) = this.accepted_backup() {
        this.prep_logging(); // Throws
        this.with_backup_name(version, |this, name| {
            this.log(L::LogLevel_info, c"%1 : Restoring from backup: %2", name, None); // Throws
            file_move(name, &this.path); // Throws
        });
    }
}

/// `void BackupHandler::cleanup_backups()`: every failure is swallowed.
#[export_name = "_ZN5realm13BackupHandler15cleanup_backupsEv"]
pub extern "C-unwind" fn cleanup_backups(this: &mut BackupHandler) {
    let now = now();
    for i in 0..this.delete_versions.len() {
        let [version, max_age] = this.delete_versions.as_slice()[i];
        try_catch_all(|| {
            if !this.backup_exists(version) {
                return;
            }
            this.with_backup_name(version, |this, name| {
                let age = now.wrapping_sub(last_write_time(name)) as f64; // Throws
                if age > max_age.into() {
                    this.prep_logging(); // Throws
                    let fmt = c"%1 : Removing old backup: %2   (age %3)";
                    this.log(L::LogLevel_info, fmt, name, Some(age)); // Throws
                    file_remove(name); // Throws
                }
            });
        });
    }
}

/// `void BackupHandler::backup_realm_if_needed(int current, int target)`
#[export_name = "_ZN5realm13BackupHandler22backup_realm_if_neededEii"]
pub extern "C-unwind" fn backup_realm_if_needed(this: &mut BackupHandler, current: i32, target: i32) {
    if current == 0 || current >= target {
        return;
    }
    this.with_backup_name(current, |this, name| {
        // Throws
        if file_exists(name) {
            return;
        }
        let mut insufficient = false;
        try_catch_all(|| {
            let free = get_free_space(&this.path); // Throws
            if free < get_size_static_path(&this.path).wrapping_mul(2) {
                this.prep_logging(); // Throws
                this.log(L::LogLevel_error, c"%1 : Insufficient free space for backup: %2", name, None); // Throws
                insufficient = true;
            }
        });
        if insufficient {
            return;
        }
        this.prep_logging(); // Throws
        this.log(L::LogLevel_info, c"%1 : Creating backup: %2", name, None); // Throws
        let copy = |part: &mut StdString| {
            let failed = try_catch_all(|| {
                file_copy(&this.path, part, 1); // Throws
                file_move(part, name); // Throws
                this.prep_logging(); // Throws
                this.log(L::LogLevel_info, c"%1 : Completed backup: %2", name, None); // Throws
            });
            if failed {
                try_catch_all(|| {
                    file_try_remove(part); // Throws
                    file_try_remove(name); // Throws
                });
            }
        };
        // SAFETY: this constructs the string.
        unsafe { with_built(|part| StdString::construct_concat(part, name.as_bytes(), b".part"), copy) } // Throws
    })
}

// --- static members ---------------------------------------------------------------

/// The `std::vector` of a static list, which `init_statics` fills.
#[repr(transparent)]
pub struct StaticVec<T>(UnsafeCell<StdVec<T>>);
// SAFETY: `init_statics` runs before there is another thread. After that, the vector is only read,
// until the process exits.
unsafe impl<T: Sync> Sync for StaticVec<T> {}

impl<T: Copy> StaticVec<T> {
    pub(crate) fn get(&'static self) -> &'static StdVec<T> {
        // SAFETY: nothing changes the vector any more.
        unsafe { &*self.0.get() }
    }

    /// Fills the vector with one allocation of the exact size and registers its destructor, as
    /// `_GLOBAL__sub_I_backup_restore.cpp` does.
    ///
    /// # Safety
    /// Nothing may use the vector meanwhile.
    unsafe fn init(&'static self, values: &[T]) {
        /// # Safety
        /// `vector` must be a `std::vector<T>` that is not used again.
        unsafe extern "C" fn free<T: Copy>(vector: *mut u8) {
            // SAFETY: same contract.
            unsafe { (*vector.cast::<StdVec<T>>()).free() }
        }
        // SAFETY: same contract. The destructor is that of the vector.
        unsafe {
            let vector = &mut *self.0.get();
            vector.reserve(values.len()); // Throws
            for &value in values {
                vector.push(value);
            }
            __cxa_atexit(free::<T>, self.0.get().cast(), (&raw const __dso_handle).cast_mut());
        }
    }
}

#[export_name = "_ZN5realm13BackupHandler18accepted_versions_E"]
pub static ACCEPTED_VERSIONS: StaticVec<i32> = StaticVec(UnsafeCell::new(StdVec::EMPTY));
#[export_name = "_ZN5realm13BackupHandler16delete_versions_E"]
pub static DELETE_VERSIONS: StaticVec<VersionTime> = StaticVec(UnsafeCell::new(StdVec::EMPTY));

const ACCEPTED: [i32; 7] = [24, 23, 22, 21, 20, 11, 10];
const THREE_MONTHS: i32 = 3 * 31 * 24 * 60 * 60;
const DELETE: [VersionTime; 6] = [
    [23, THREE_MONTHS],
    [22, THREE_MONTHS],
    [21, THREE_MONTHS],
    [20, THREE_MONTHS],
    [11, THREE_MONTHS],
    [10, THREE_MONTHS],
];

extern "C" fn init_statics() {
    // SAFETY: this runs before `main`.
    unsafe {
        ACCEPTED_VERSIONS.init(&ACCEPTED);
        DELETE_VERSIONS.init(&DELETE);
    }
}

#[used]
#[link_section = ".init_array"]
static INIT_STATICS: extern "C" fn() = init_statics;
