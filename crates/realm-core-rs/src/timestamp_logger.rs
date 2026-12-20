//! Port of `upstream/src/realm/util/timestamp_logger.cpp`:
//! `TimestampStderrLogger(Config, Level)` (C1 = C2) and `do_log`, plus the
//! class's vtable, typeinfo and destructors (header-only, emitted only by
//! timestamp_logger.o).
//!
//! Layout (480 bytes): the `Logger` base (32 bytes) then
//! `TimestampFormatter m_formatter` @32 (its `MemoryOutputStream` @144:
//! streambuf @152, virtual `basic_ios` @216).
//!
//! The constructor is the inlined `Logger()` (logger.rs), the final vptr,
//! `TimestampFormatter(Config)` (timestamp_formatter.rs; if it throws the
//! Logger part is destroyed), then `LogCategory::realm.set_level_threshold`.
//! The destructor mirrors GCC's inlined `~TimestampFormatter`: the
//! MemoryOutputStream's final vptrs and `basic_streambuf`'s, `~locale` of the
//! streambuf, the construction vtable and `basic_ios`'s vptr, `~ios_base`,
//! the format-segment string, then `~Logger`.
//!
//! `do_log` takes `system_clock::now()` first, then locks the function-local
//! `static Mutex` and writes `format(now) << ": " << category name << ": " <<
//! level prefix << message << '\n'` to `std::cerr`. DEVIATION: the static
//! mutex is a zero-initialised Rust static (what `pthread_mutex_init(m,
//! nullptr)` produces on glibc) with no guard variable and no atexit
//! destructor - neither is observable.

#![allow(clashing_extern_declarations)]

use crate::abi::layout as L;
use crate::logger::{cat_name, logger_base_ctor, logger_base_dtor, Slot};
use crate::to_string::{insert_char, ostream_insert};

const FORMATTER: usize = L::Logger_SIZE;
const SEGMENT_STRING: usize = FORMATTER + 8;
const OUT: usize = FORMATTER + 112;
const STREAMBUF: usize = OUT + 8;
const SB_LOCALE: usize = STREAMBUF + 56;
const IOS: usize = STREAMBUF + L::MemoryOutputStreambuf_SIZE;
const SIZE: usize = FORMATTER + L::TimestampFormatter_SIZE;

const _: () = assert!(L::Logger_SIZE == 32 && L::TimestampFormatter_SIZE == 448 && IOS == 216 && SIZE == 480);

extern "C" {
    fn pthread_mutex_lock(m: *mut u8) -> i32;
    fn pthread_mutex_unlock(m: *mut u8) -> i32;
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZNSt6localeD1Ev"]
    fn locale_d1(l: *mut u8);
    #[link_name = "_ZNSt8ios_baseD2Ev"]
    fn ios_base_d2(this: *mut u8);
    #[link_name = "_ZSt4cerr"]
    static mut STD_CERR: u8;
    #[link_name = "_ZTCN5realm4util18MemoryOutputStreamE0_So"]
    static CV_OSTREAM_IN_MOS: [u8; 0];
    #[link_name = "_ZTVN5realm4util18MemoryOutputStreamE"]
    static VT_MOS: [u8; 0];
    #[link_name = "_ZTVSt15basic_streambufIcSt11char_traitsIcEE"]
    static VT_BASIC_STREAMBUF: [u8; 0];
    #[link_name = "_ZTVSt9basic_iosIcSt11char_traitsIcEE"]
    static VT_BASIC_IOS: [u8; 0];
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm4util6LoggerE"]
    static TYPEINFO_LOGGER: u8;
}

extern "C-unwind" {
    #[link_name = "_ZNSt6chrono3_V212system_clock3nowEv"]
    fn system_clock_now() -> i64;
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE5clearESt12_Ios_Iostate"]
    fn ios_clear(ios: *mut u8, state: i32);
}

#[inline]
unsafe fn fld<T>(p: *mut u8, off: usize) -> *mut T {
    p.add(off) as *mut T
}

// --- RTTI and vtable -------------------------------------------------------------

#[export_name = "_ZTSN5realm4util21TimestampStderrLoggerE"]
pub static TS_TIMESTAMP_STDERR_LOGGER: [u8; 37] = *b"N5realm4util21TimestampStderrLoggerE\0";

#[export_name = "_ZTIN5realm4util21TimestampStderrLoggerE"]
pub static TI_TIMESTAMP_STDERR_LOGGER: [Slot; 3] = [
    Slot::new((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot::new(TS_TIMESTAMP_STDERR_LOGGER.as_ptr()),
    Slot::new(&raw const TYPEINFO_LOGGER),
];

#[export_name = "_ZTVN5realm4util21TimestampStderrLoggerE"]
pub static VT_TIMESTAMP_STDERR_LOGGER: [Slot; 5] = [
    Slot::new(core::ptr::null()),
    Slot::new(TI_TIMESTAMP_STDERR_LOGGER.as_ptr().cast()),
    Slot::new(d1 as *const u8),
    Slot::new(d0 as *const u8),
    Slot::new(do_log as *const u8),
];

fn own_vptr() -> *const u8 {
    VT_TIMESTAMP_STDERR_LOGGER.as_ptr().cast::<u8>().wrapping_add(16)
}

// --- constructor -----------------------------------------------------------------

/// Destroys the `Logger` base if the formatter's constructor unwinds.
struct BaseGuard(*mut u8);
impl Drop for BaseGuard {
    fn drop(&mut self) {
        unsafe { logger_base_dtor(self.0) }
    }
}

unsafe fn construct(this: *mut u8, config_a: u64, config_format: *const u8, level: i32) {
    logger_base_ctor(this);
    let guard = BaseGuard(this);
    *fld::<*const u8>(this, 0) = own_vptr();
    crate::timestamp_formatter::timestamp_formatter_c1(this.add(FORMATTER), config_a, config_format);
    core::mem::forget(guard);
    // set_level_threshold(level): m_category.set_level_threshold(this, level)
    let category = *fld::<*const u8>(this, L::Logger_m_category);
    crate::logger::log_category_set_level_threshold(category, this, level);
}

#[export_name = "_ZN5realm4util21TimestampStderrLoggerC1ENS0_18TimestampFormatter6ConfigENS0_11LogCategory5LevelE"]
pub unsafe extern "C-unwind" fn c1(this: *mut u8, config_a: u64, config_format: *const u8, level: i32) {
    construct(this, config_a, config_format, level)
}

#[export_name = "_ZN5realm4util21TimestampStderrLoggerC2ENS0_18TimestampFormatter6ConfigENS0_11LogCategory5LevelE"]
pub unsafe extern "C-unwind" fn c2(this: *mut u8, config_a: u64, config_format: *const u8, level: i32) {
    construct(this, config_a, config_format, level)
}

// --- destructors -----------------------------------------------------------------

#[export_name = "_ZN5realm4util21TimestampStderrLoggerD2Ev"]
pub unsafe extern "C" fn d2(this: *mut u8) {
    *fld::<*const u8>(this, 0) = own_vptr();
    // ~MemoryOutputStream(), inlined.
    let mos = (&raw const VT_MOS).cast::<u8>();
    *fld::<*const u8>(this, OUT) = mos.add(24);
    *fld::<*const u8>(this, IOS) = mos.add(64);
    *fld::<*const u8>(this, STREAMBUF) = (&raw const VT_BASIC_STREAMBUF).cast::<u8>().add(16);
    locale_d1(this.add(SB_LOCALE));
    *fld::<*const u8>(this, OUT) = (&raw const CV_OSTREAM_IN_MOS).cast::<u8>().add(24);
    *fld::<*const u8>(this, IOS) = (&raw const VT_BASIC_IOS).cast::<u8>().add(16);
    ios_base_d2(this.add(IOS));
    // m_format_segments.first
    crate::unicode::std_string_dispose(this.add(SEGMENT_STRING));
    logger_base_dtor(this);
}

#[export_name = "_ZN5realm4util21TimestampStderrLoggerD1Ev"]
pub unsafe extern "C" fn d1(this: *mut u8) {
    d2(this)
}

#[export_name = "_ZN5realm4util21TimestampStderrLoggerD0Ev"]
pub unsafe extern "C" fn d0(this: *mut u8) {
    d2(this);
    operator_delete(this, SIZE);
}

// --- do_log ----------------------------------------------------------------------

static mut DO_LOG_MUTEX: [u64; 5] = [0; 5];

struct Unlock(*mut u8);
impl Drop for Unlock {
    fn drop(&mut self) {
        unsafe {
            pthread_mutex_unlock(self.0);
        }
    }
}

/// `void TimestampStderrLogger::do_log(const LogCategory&, Level, const
/// std::string&) final`
#[export_name = "_ZN5realm4util21TimestampStderrLogger6do_logERKNS0_11LogCategoryENS2_5LevelERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn do_log(this: *mut u8, category: *const u8, level: i32, message: *const u8) {
    let now = system_clock_now();
    let m = (&raw mut DO_LOG_MUTEX).cast::<u8>();
    let r = pthread_mutex_lock(m);
    if r != 0 {
        crate::thread::mutex_lock_failed(r);
    }
    let _unlock = Unlock(m);
    // TimestampFormatter::format(time_point): whole seconds rounded down.
    let mut secs = now / 1_000_000_000;
    if secs * 1_000_000_000 > now {
        secs -= 1;
    }
    let nanos = now - secs * 1_000_000_000;
    let sv = crate::timestamp_formatter::format(this.add(FORMATTER), secs, nanos);
    let cerr = &raw mut STD_CERR;
    let out = ostream_insert(cerr, sv.ptr, sv.len as isize);
    ostream_insert(out, b": ".as_ptr(), 2);
    let name = cat_name(category);
    let out = ostream_insert(out, name.as_ptr(), name.len() as isize);
    ostream_insert(out, b": ".as_ptr(), 2);
    let prefix = crate::logger::logger_get_level_prefix(level);
    if prefix.is_null() {
        let ios = crate::global_key::ios_of(out);
        let state = *fld::<i32>(ios, L::IosBase_M_streambuf_state);
        ios_clear(ios, state | 1);
    } else {
        ostream_insert(out, prefix, core::ffi::CStr::from_ptr(prefix.cast()).to_bytes().len() as isize);
    }
    let msg = crate::serializer::s_bytes(message);
    let out = ostream_insert(out, msg.as_ptr(), msg.len() as isize);
    insert_char(out, b'\n');
}
