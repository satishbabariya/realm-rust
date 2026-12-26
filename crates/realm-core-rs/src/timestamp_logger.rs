//! Port of `upstream/src/realm/util/timestamp_logger.cpp`:
//! `TimestampStderrLogger(Config, Level)` (C1 = C2) and `do_log`, plus the
//! class's vtable, typeinfo and destructors (header-only, emitted only by
//! timestamp_logger.o).
//!
//! The constructor is the inlined `Logger()` (logger.rs), the final vptr,
//! `TimestampFormatter(Config)` (timestamp_formatter.rs; if it throws the
//! Logger part is destroyed), then `LogCategory::realm.set_level_threshold`.
//!
//! `do_log` takes `system_clock::now()` first, then locks the function-local
//! `static Mutex` and writes `format(now) << ": " << category name << ": " <<
//! level prefix << message << '\n'` to `std::cerr`. DEVIATION: the static
//! mutex is a Rust one, with no guard variable and no atexit destructor -
//! neither is observable.

#![allow(clashing_extern_declarations)]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use core::mem::offset_of;
use std::sync::{Mutex, PoisonError};

use crate::abi::layout as L;
use crate::abi::vtable::{address_point, Slot};
use crate::cxx::operator_delete;
use crate::libstdcxx::StdString;
use crate::logger::{
    cat_name, log_category_set_level_threshold, logger_base_ctor, logger_base_dtor, logger_get_level_prefix,
};
use crate::timestamp_formatter::{format, Config, TimestampFormatter};
use crate::to_string::{insert_char, ostream_insert};

extern "C" {
    #[link_name = "_ZSt4cerr"]
    static mut STD_CERR: u8;
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm4util6LoggerE"]
    static TYPEINFO_LOGGER: u8;
}

extern "C-unwind" {
    #[link_name = "_ZNSt6chrono3_V212system_clock3nowEv"]
    fn system_clock_now() -> i64;
}

/// A C++ `util::Logger`.
#[repr(C)]
struct Logger {
    vptr: *const u8,
    thresholds: [*mut u8; 2],
    category: *const u8,
}
const _: () = assert!(size_of::<Logger>() == L::Logger_SIZE);
const _: () = assert!(offset_of!(Logger, category) == L::Logger_m_category);

/// A C++ `util::TimestampStderrLogger`.
#[repr(C)]
pub struct TimestampStderrLogger {
    base: Logger,
    formatter: TimestampFormatter,
}
const _: () = assert!(size_of::<TimestampStderrLogger>() == 480);

// --- RTTI and vtable -------------------------------------------------------------

#[export_name = "_ZTSN5realm4util21TimestampStderrLoggerE"]
pub static TS_TIMESTAMP_STDERR_LOGGER: [u8; 37] = *b"N5realm4util21TimestampStderrLoggerE\0";

#[export_name = "_ZTIN5realm4util21TimestampStderrLoggerE"]
pub static TI_TIMESTAMP_STDERR_LOGGER: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_TIMESTAMP_STDERR_LOGGER.as_ptr()),
    Slot(&raw const TYPEINFO_LOGGER),
];

#[export_name = "_ZTVN5realm4util21TimestampStderrLoggerE"]
pub static VT_TIMESTAMP_STDERR_LOGGER: [Slot; 5] = [
    Slot(core::ptr::null()),
    Slot(TI_TIMESTAMP_STDERR_LOGGER.as_ptr().cast()),
    Slot(d1 as *const u8),
    Slot(d0 as *const u8),
    Slot(do_log as *const u8),
];

// --- constructor -----------------------------------------------------------------

/// Destroys the `Logger` base if the formatter's constructor unwinds.
struct BaseGuard(*mut Logger);
impl Drop for BaseGuard {
    fn drop(&mut self) {
        // SAFETY: the base is constructed, and nothing else destroys it.
        unsafe { logger_base_dtor(self.0.cast()) }
    }
}

/// # Safety
/// `this` must be writable, and the format a C string that outlives the logger, which
/// must stay in place.
unsafe fn construct(this: *mut TimestampStderrLogger, config: Config, level: i32) {
    // SAFETY: same contract.
    unsafe {
        let base = &raw mut (*this).base;
        logger_base_ctor(base.cast()); // Throws
        let guard = BaseGuard(base);
        (*base).vptr = address_point(&VT_TIMESTAMP_STDERR_LOGGER);
        TimestampFormatter::construct(&raw mut (*this).formatter, config); // Throws
        core::mem::forget(guard);
        // set_level_threshold(level): m_category.set_level_threshold(this, level)
        log_category_set_level_threshold((*base).category, base.cast(), level);
    }
}

/// The complete object constructor.
///
/// # Safety
/// `this` must be writable, and the format a C string that outlives the logger, which
/// must stay in place.
#[export_name = "_ZN5realm4util21TimestampStderrLoggerC1ENS0_18TimestampFormatter6ConfigENS0_11LogCategory5LevelE"]
pub unsafe extern "C-unwind" fn c1(this: *mut TimestampStderrLogger, config: Config, level: i32) {
    // SAFETY: same contract.
    unsafe { construct(this, config, level) } // Throws
}

/// The base object constructor, which is the same.
///
/// # Safety
/// As for [`c1`].
#[export_name = "_ZN5realm4util21TimestampStderrLoggerC2ENS0_18TimestampFormatter6ConfigENS0_11LogCategory5LevelE"]
pub unsafe extern "C-unwind" fn c2(this: *mut TimestampStderrLogger, config: Config, level: i32) {
    // SAFETY: same contract.
    unsafe { construct(this, config, level) } // Throws
}

// --- destructors -----------------------------------------------------------------

/// The base object destructor.
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm4util21TimestampStderrLoggerD2Ev"]
pub unsafe extern "C" fn d2(this: *mut TimestampStderrLogger) {
    // SAFETY: same contract.
    unsafe {
        TimestampFormatter::destroy(&raw mut (*this).formatter);
        logger_base_dtor((&raw mut (*this).base).cast());
    }
}

/// The complete object destructor, which is the same.
///
/// # Safety
/// As for [`d2`].
#[export_name = "_ZN5realm4util21TimestampStderrLoggerD1Ev"]
pub unsafe extern "C" fn d1(this: *mut TimestampStderrLogger) {
    // SAFETY: same contract.
    unsafe { d2(this) }
}

/// The deleting destructor.
///
/// # Safety
/// As for [`d2`], and `this` must come from `operator new`.
#[export_name = "_ZN5realm4util21TimestampStderrLoggerD0Ev"]
pub unsafe extern "C" fn d0(this: *mut TimestampStderrLogger) {
    // SAFETY: same contract.
    unsafe {
        d2(this);
        operator_delete(this.cast(), size_of::<TimestampStderrLogger>());
    }
}

// --- do_log ----------------------------------------------------------------------

/// `void TimestampStderrLogger::do_log(const LogCategory&, Level, const
/// std::string&) final`
///
/// # Safety
/// `this`, `category` and `message` must be constructed, and the format of the logger
/// must still exist.
#[export_name = "_ZN5realm4util21TimestampStderrLogger6do_logERKNS0_11LogCategoryENS2_5LevelERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn do_log(
    this: *mut TimestampStderrLogger,
    category: *const u8,
    level: i32,
    message: &StdString,
) {
    static MUTEX: Mutex<()> = Mutex::new(());
    // SAFETY: this only reads the clock.
    let now = unsafe { system_clock_now() };
    let _lock = MUTEX.lock().unwrap_or_else(PoisonError::into_inner);
    // TimestampFormatter::format(time_point): whole seconds rounded down.
    let (secs, nanos) = (now.div_euclid(1_000_000_000), now.rem_euclid(1_000_000_000));
    // SAFETY: same contract. The lock makes this the only use of the formatter.
    let (time, name) = unsafe {
        let time = format(&mut (*this).formatter, secs, nanos); // Throws
        (time.as_bytes(), cat_name(category))
    };
    // SAFETY: the prefix is a constant C string.
    let prefix = unsafe { CStr::from_ptr(logger_get_level_prefix(level).cast()) }.to_bytes();
    let cerr = &raw mut STD_CERR;
    for s in [time, b": ", name, b": ", prefix, message.as_bytes()] {
        // SAFETY: `cerr` is constructed when the process starts.
        unsafe { ostream_insert(cerr, s.as_ptr(), s.len() as isize) }; // Throws
    }
    // SAFETY: as above.
    unsafe { insert_char(cerr, b'\n') }; // Throws
}
