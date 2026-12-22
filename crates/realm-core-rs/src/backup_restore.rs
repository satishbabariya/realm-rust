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
//! - `std::ostream`'s and `File::Streambuf`'s inline constructors are
//!   mirrored store by store. The destructor calls the out-of-line
//!   `File::Streambuf::~Streambuf()` (a weak copy from an s2 object) instead
//!   of an inline copy of it.

use crate::cxx::{operator_new, operator_new_array};
use crate::abi::layout as L;
use crate::cxx::{try_catch_all, StdStringObj};
use crate::unicode::{std_string_dispose, std_string_from_bytes};

// --- layout ---------------------------------------------------------------------

const BH_PATH: usize = L::BackupHandler_m_path;
const BH_PREFIX: usize = L::BackupHandler_m_prefix;
const BH_TIME_BUF: usize = L::BackupHandler_m_time_buf;
const BH_ACCEPTED: usize = L::BackupHandler_m_accepted_versions;
const BH_DELETE: usize = L::BackupHandler_m_delete_versions;
const BH_LOGGER: usize = L::BackupHandler_m_logger;
const _: () = assert!(
    BH_PATH == 0 && BH_PREFIX == 0x20 && BH_TIME_BUF == 0x40 && BH_ACCEPTED == 0xa8 && BH_DELETE == 0xc0 && BH_LOGGER == 0xd8
);
const _: () = assert!(L::BackupHandler_m_time_buf_SIZE == 100 && L::BackupHandler_SIZE == 0xe0);

// AppendToFileLogger
const AL_SIZE: usize = L::AppendToFileLogger_SIZE;
const AL_THRESHOLD_BASE: usize = L::Logger_m_threshold_base;
const AL_LEVEL_THRESHOLDS: usize = L::Logger_m_level_thresholds;
const AL_CATEGORY: usize = L::Logger_m_category;
const AL_STREAM_OUT: usize = L::StreamLogger_m_out;
const AL_FILE: usize = L::AppendToFileLogger_m_file;
const AL_SB: usize = L::AppendToFileLogger_m_streambuf;
const AL_OUT: usize = L::AppendToFileLogger_m_out;
const THRESHOLDS_SIZE: usize = L::Logger_ThresholdLevels_SIZE;
const _: () = assert!(AL_SIZE == 0x1b8 && AL_FILE == 0x28 && AL_SB == 0x58 && AL_OUT == 0xa8 && THRESHOLDS_SIZE == 0x3c);
const _: () = assert!(AL_OUT + L::StdOstream_SIZE == AL_SIZE);

// std::basic_streambuf<char> (libstdc++): vptr, 6 pointers, locale.
const SB_EBACK: usize = 0x08;
const SB_PBASE: usize = 0x20;
const SB_PPTR: usize = 0x28;
const SB_EPPTR: usize = 0x30;
const SB_LOCALE: usize = 0x38;
const SB_FILE: usize = L::FileStreambuf_m_file;
const SB_BUFFER: usize = L::FileStreambuf_m_buffer;
const _: () = assert!(SB_FILE == 0x40 && SB_BUFFER == 0x48 && L::FileStreambuf_SIZE == 0x50);
/// `File::Streambuf(File*, size_t = 4096)`
const SB_BUFFER_SIZE: usize = 4096;

// std::ostream (libstdc++): vptr, then the virtual base basic_ios<char>
// (ios_base first). Offsets of the basic_ios members the inline constructor
// stores, relative to the ostream.
const OS_IOS: usize = 0x08;
const IOS_TIE: usize = 0xe0; // _M_tie (relative to the ostream)
const IOS_FILL: usize = 0xe8; // _M_fill, _M_fill_init
const IOS_STREAMBUF: usize = 0xf0; // _M_streambuf, _M_ctype, _M_num_put, _M_num_get
/// Address points in `vtable for std::basic_ostream<char>` (`_ZTVSo`).
const OSTREAM_VT_PRIMARY: usize = 0x18;
const OSTREAM_VT_IOS: usize = 0x40;

const TM_SIZE: usize = L::StdTm_SIZE;

// --- externs --------------------------------------------------------------------

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    fn __cxa_atexit(f: unsafe extern "C" fn(*mut u8), obj: *mut u8, dso: *mut u8) -> i32;
    static __dso_handle: u8;
    fn time(t: *mut i64) -> i64;
    fn difftime(a: i64, b: i64) -> f64;
    fn strftime(s: *mut u8, max: usize, fmt: *const u8, tm: *const u8) -> usize;
    fn strlen(s: *const u8) -> usize;

    #[link_name = "_ZN5realm4util11LogCategory5realmE"]
    static LOG_CATEGORY_REALM: u8;
    #[link_name = "_ZN5realm4util11LogCategory7storageE"]
    static LOG_CATEGORY_STORAGE: u8;

    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm4util12StreamLoggerE"]
    static TYPEINFO_STREAM_LOGGER: u8;
    #[link_name = "_ZTVN5realm4util6LoggerE"]
    static VTABLE_LOGGER: [*const u8; 0];
    #[link_name = "_ZTVN5realm4util4File9StreambufE"]
    static VTABLE_FILE_STREAMBUF: [*const u8; 0];
    #[link_name = "_ZTVSt15basic_streambufIcSt11char_traitsIcEE"]
    static VTABLE_BASIC_STREAMBUF: [*const u8; 0];
    #[link_name = "_ZTVSo"]
    static VTABLE_OSTREAM: [*const u8; 0];
    #[link_name = "_ZTVSt9basic_iosIcSt11char_traitsIcEE"]
    static VTABLE_BASIC_IOS: [*const u8; 0];

    #[link_name = "_ZN5realm4util12StreamLogger6do_logERKNS0_11LogCategoryENS2_5LevelERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn stream_logger_do_log();
}

extern "C" {
    #[link_name = "_ZNSt6localeD1Ev"]
    fn locale_dtor(this: *mut u8);
}

extern "C-unwind" {
    #[link_name = "_ZN5realm4util6formatB5cxx11EPKcSt16initializer_listINS0_9PrintableEE"]
    fn util_format(out: *mut u8, fmt: *const u8, list: *const u8, len: usize);
    #[link_name = "_ZN5realm4util4File6existsERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn file_exists(path: *const u8) -> bool;
    #[link_name = "_ZN5realm4util4File15last_write_timeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn file_last_write_time(path: *const u8) -> i64;
    #[link_name = "_ZN5realm4util4File6removeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn file_remove(path: *const u8);
    #[link_name = "_ZN5realm4util4File10try_removeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn file_try_remove(path: *const u8) -> bool;
    #[link_name = "_ZN5realm4util4File4moveERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES9_"]
    fn file_move(from: *const u8, to: *const u8);
    #[link_name = "_ZN5realm4util4File4copyERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES9_b"]
    fn file_copy(from: *const u8, to: *const u8, overwrite: bool);
    #[link_name = "_ZN5realm4util4File14get_free_spaceERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn file_get_free_space(path: *const u8) -> i64;
    #[link_name = "_ZN5realm4util4File15get_size_staticERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn file_get_size_static(path: *const u8) -> i64;
    #[link_name = "_ZN5realm4util4FileC1ESt17basic_string_viewIcSt11char_traitsIcEENS1_4ModeE"]
    fn file_ctor(this: *mut u8, len: usize, data: *const u8, mode: i32);
    #[link_name = "_ZN5realm4util4FileD1Ev"]
    fn file_dtor(this: *mut u8);
    #[link_name = "_ZN5realm4util4File9StreambufD2Ev"]
    fn file_streambuf_d2(this: *mut u8);
    #[link_name = "_ZN5realm4util6gmtimeEl"]
    fn util_gmtime(ret: *mut u8, t: i64) -> *mut u8;
    #[link_name = "_ZNK5realm4util11LogCategory27set_default_level_thresholdEPNS0_6LoggerE"]
    fn log_category_set_default_level_threshold(this: *const u8, logger: *mut u8);
    #[link_name = "_ZNSt6localeC1Ev"]
    fn locale_ctor(this: *mut u8);
    #[link_name = "_ZNSt8ios_baseC2Ev"]
    fn ios_base_ctor(this: *mut u8);
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZNSt8ios_baseD2Ev"]
    fn ios_base_dtor(this: *mut u8);
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE4initEPSt15basic_streambufIcS1_E"]
    fn basic_ios_init(this: *mut u8, sb: *mut u8);
}

// --- helpers --------------------------------------------------------------------

#[inline]
unsafe fn fld<T>(base: *mut u8, off: usize) -> *mut T {
    base.add(off) as *mut T
}

#[inline]
fn vt_point(vtable: *const [*const u8; 0], off: usize) -> *const u8 {
    vtable.cast::<u8>().wrapping_add(off)
}

#[inline]
unsafe fn s_data(s: *const u8) -> *const u8 {
    *(s.add(L::StdString_ptr) as *const *const u8)
}
#[inline]
unsafe fn s_len(s: *const u8) -> usize {
    *(s.add(L::StdString_len) as *const usize)
}
#[inline]
unsafe fn s_bytes<'a>(s: *const u8) -> &'a [u8] {
    core::slice::from_raw_parts(s_data(s), s_len(s))
}

/// An empty `std::string` (SSO) at `s`.
unsafe fn s_init_empty(s: *mut u8) {
    let local = s.add(L::StdString_local_buf);
    *local = 0;
    *fld::<*mut u8>(s, L::StdString_ptr) = local;
    *fld::<usize>(s, L::StdString_len) = 0;
}

/// libstdc++ `_M_create(n, old_capacity)` from an SSO string: a capacity below
/// twice the old one is rounded up to twice the old one.
#[inline]
fn grown_capacity(n: usize) -> usize {
    let old = L::StdString_local_capacity;
    if n < 2 * old {
        2 * old
    } else {
        n
    }
}

/// `dst = src` for a `dst` that is still an empty SSO string (`_M_assign`).
unsafe fn s_assign_into_empty(dst: *mut u8, src: &[u8]) {
    let n = src.len();
    let p = if n > L::StdString_local_capacity {
        let cap = grown_capacity(n);
        let p = operator_new(cap + 1);
        *fld::<*mut u8>(dst, L::StdString_ptr) = p;
        *fld::<usize>(dst, L::StdString_heap_capacity) = cap;
        p
    } else {
        s_data(dst) as *mut u8
    };
    core::ptr::copy_nonoverlapping(src.as_ptr(), p, n);
    *fld::<usize>(dst, L::StdString_len) = n;
    *p.add(n) = 0;
}

/// `std::operator+(const std::string& lhs, const char* rhs)` into `ret`:
/// `reserve(lhs.size() + strlen(rhs))`, then two appends.
unsafe fn s_concat(ret: *mut u8, lhs: &[u8], rhs: &[u8]) {
    s_init_empty(ret);
    let n = lhs.len() + rhs.len();
    let p = if n > L::StdString_local_capacity {
        let cap = grown_capacity(n);
        let p = operator_new(cap + 1);
        *fld::<*mut u8>(ret, L::StdString_ptr) = p;
        *fld::<usize>(ret, L::StdString_heap_capacity) = cap;
        p
    } else {
        s_data(ret) as *mut u8
    };
    core::ptr::copy_nonoverlapping(lhs.as_ptr(), p, lhs.len());
    core::ptr::copy_nonoverlapping(rhs.as_ptr(), p.add(lhs.len()), rhs.len());
    *fld::<usize>(ret, L::StdString_len) = n;
    *p.add(n) = 0;
}

/// `dst = std::move(src)` for a `dst` that is still an empty SSO string.
unsafe fn s_move_into_empty(dst: *mut u8, src: *mut u8) {
    let src_local = src.add(L::StdString_local_buf);
    let n = s_len(src);
    if s_data(src) as *mut u8 == src_local {
        let d = s_data(dst) as *mut u8;
        core::ptr::copy_nonoverlapping(src_local, d, n + 1);
        *fld::<usize>(dst, L::StdString_len) = n;
    } else {
        *fld::<*const u8>(dst, L::StdString_ptr) = s_data(src);
        *fld::<usize>(dst, L::StdString_len) = n;
        *fld::<usize>(dst, L::StdString_heap_capacity) = *fld::<usize>(src, L::StdString_heap_capacity);
        *fld::<*mut u8>(src, L::StdString_ptr) = src_local;
    }
    *fld::<usize>(src, L::StdString_len) = 0;
    *src_local = 0;
}

/// `util::Printable` (24 bytes): type, then the value.
#[repr(C)]
struct Printable {
    kind: i32,
    _pad: u32,
    a: u64,
    b: u64,
}
const _: () = assert!(core::mem::size_of::<Printable>() == L::Printable_SIZE);
const _: () = assert!(L::Printable_m_uint == 8 && L::Printable_m_string_len == 8 && L::StringView_len_then_ptr);

fn p_string(data: *const u8, len: usize) -> Printable {
    Printable { kind: L::Printable_Type_String, _pad: 0, a: len as u64, b: data as u64 }
}
fn p_int(v: i64) -> Printable {
    Printable { kind: L::Printable_Type_Int, _pad: 0, a: v as u64, b: 0 }
}
fn p_double(v: f64) -> Printable {
    Printable { kind: L::Printable_Type_Double, _pad: 0, a: v.to_bits(), b: 0 }
}

/// `util::format(fmt, {args...})` into a guarded string.
unsafe fn format_into(out: &mut StdStringObj, fmt: &[u8], args: &[Printable]) {
    util_format(out.ptr(), fmt.as_ptr(), args.as_ptr().cast(), args.len());
    out.constructed(std_string_dispose);
}

/// `static std::string backup_name(const std::string& prefix, int version)`
unsafe fn backup_name(out: &mut StdStringObj, prefix: *const u8, version: i32) {
    let args = [p_string(s_data(prefix), s_len(prefix)), p_int(version as i64)];
    format_into(out, b"%1v%2.backup.realm\0", &args);
}

/// `static bool backup_exists(const std::string& prefix, int version)`
unsafe fn backup_exists(prefix: *const u8, version: i32) -> bool {
    let mut name = StdStringObj::new();
    backup_name(&mut name, prefix, version);
    let e = file_exists(name.ptr());
    name.destroy();
    e
}

/// `std::vector<T>` as three pointers.
#[inline]
unsafe fn vec_bounds(v: *mut u8) -> (*mut u8, *mut u8) {
    (*fld::<*mut u8>(v, 0), *fld::<*mut u8>(v, 8))
}

/// `dst = src` for an empty `std::vector` of trivially copyable elements:
/// one allocation of exactly the source's size (nothing for an empty source).
unsafe fn vec_assign_into_empty(dst: *mut u8, src: *const u8) {
    let begin = *(src as *const *const u8);
    let end = *(src.add(8) as *const *const u8);
    let bytes = end as usize - begin as usize;
    if bytes > 0 {
        let p = operator_new(bytes);
        core::ptr::copy(begin, p, bytes);
        *fld::<*mut u8>(dst, 0) = p;
        *fld::<*mut u8>(dst, 8) = p.add(bytes);
        *fld::<*mut u8>(dst, 16) = p.add(bytes);
    }
}

/// `~vector()` of trivially destructible elements.
unsafe fn vec_dispose(v: *mut u8) {
    let p = *fld::<*mut u8>(v, 0);
    if !p.is_null() {
        operator_delete(p, *fld::<*mut u8>(v, 16) as usize - p as usize);
    }
}

// --- logging --------------------------------------------------------------------

/// `m_logger->would_log(LogCategory::storage, level)`: the category's
/// threshold (a relaxed atomic load) is at or below `level`.
unsafe fn would_log(this: *mut u8, level: i32) -> bool {
    let logger = *fld::<*mut u8>(this, BH_LOGGER);
    let thresholds = *fld::<*const i32>(logger, AL_LEVEL_THRESHOLDS);
    let index = *((&raw const LOG_CATEGORY_STORAGE).cast::<usize>().add(L::LogCategory_m_index / 8));
    *thresholds.add(index) <= level
}

/// `Logger::do_log(LogCategory::storage, level, fmt, m_time_buf, name[, age])`:
/// format, then the virtual `do_log(const LogCategory&, Level, const std::string&)`.
unsafe fn log(this: *mut u8, level: i32, fmt: &[u8], name: *const u8, age: Option<f64>) {
    let logger = *fld::<*mut u8>(this, BH_LOGGER);
    let tb = this.add(BH_TIME_BUF);
    let mut msg = StdStringObj::new();
    match age {
        Some(a) => {
            let args = [p_string(tb, strlen(tb)), p_string(s_data(name), s_len(name)), p_double(a)];
            format_into(&mut msg, fmt, &args);
        }
        None => {
            let args = [p_string(tb, strlen(tb)), p_string(s_data(name), s_len(name))];
            format_into(&mut msg, fmt, &args);
        }
    }
    let vt = *(logger as *const *const usize);
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i32, *const u8) = core::mem::transmute(*vt.add(2));
    f(logger, &raw const LOG_CATEGORY_STORAGE, level, msg.ptr());
    msg.destroy();
}

/// `void BackupHandler::ensure_logger()`:
/// `m_logger = std::make_unique<util::AppendToFileLogger>(m_path + ".backup-log")`,
/// with the inline constructor chain Logger -> StreamLogger ->
/// AppendToFileLogger(std::string) (File, File::Streambuf, std::ostream).
#[export_name = "_ZN5realm13BackupHandler13ensure_loggerEv"]
pub unsafe extern "C-unwind" fn ensure_logger(this: *mut u8) {
    let mut path = StdStringObj::new();
    s_concat(path.ptr(), s_bytes(this.add(BH_PATH)), b".backup-log");
    path.constructed(std_string_dispose);

    let obj = operator_new(AL_SIZE);
    // The constructor's by-value parameter, moved from `path`.
    let mut param = StdStringObj::new();
    s_init_empty(param.ptr());
    s_move_into_empty(param.ptr(), path.ptr());
    param.constructed(std_string_dispose);

    // Undo a partially built logger if a constructor throws, in the order of
    // the oracle's landing pads.
    struct Partial {
        obj: *mut u8,
        stage: u8, // 1: Logger; 2: + File; 3: + streambuf/locale; 4: + Streambuf; 5: + ios_base
    }
    impl Drop for Partial {
        fn drop(&mut self) {
            unsafe {
                let o = self.obj;
                if self.stage >= 5 {
                    *fld::<*const u8>(o, AL_OUT + OS_IOS) = vt_point(&raw const VTABLE_BASIC_IOS, 16);
                    ios_base_dtor(o.add(AL_OUT + OS_IOS));
                }
                if self.stage >= 4 {
                    file_streambuf_d2(o.add(AL_SB));
                } else if self.stage >= 3 {
                    *fld::<*const u8>(o, AL_SB) = vt_point(&raw const VTABLE_BASIC_STREAMBUF, 16);
                    locale_dtor(o.add(AL_SB + SB_LOCALE));
                }
                if self.stage >= 3 {
                    file_dtor(o.add(AL_FILE));
                }
                if self.stage >= 1 {
                    logger_base_dtor(o);
                }
                operator_delete(o, AL_SIZE);
            }
        }
    }
    let mut partial = Partial { obj, stage: 0 };

    // Logger() noexcept
    *fld::<*const u8>(obj, 0) = vt_point(&raw const VTABLE_LOGGER, 16);
    let thresholds = operator_new(THRESHOLDS_SIZE);
    core::ptr::write_bytes(thresholds, 0, THRESHOLDS_SIZE);
    *fld::<*mut u8>(obj, AL_THRESHOLD_BASE) = thresholds;
    *fld::<*mut u8>(obj, AL_LEVEL_THRESHOLDS) = thresholds;
    *fld::<*const u8>(obj, AL_CATEGORY) = &raw const LOG_CATEGORY_REALM;
    log_category_set_default_level_threshold(&raw const LOG_CATEGORY_REALM, obj);
    partial.stage = 1;
    // StreamLogger(m_out)
    *fld::<*mut u8>(obj, AL_STREAM_OUT) = obj.add(AL_OUT);
    *fld::<*const u8>(obj, 0) = APPEND_TO_FILE_LOGGER_VTABLE.as_ptr().cast::<u8>().wrapping_add(16);
    // m_file(path, util::File::mode_Append)
    file_ctor(obj.add(AL_FILE), s_len(param.ptr()), s_data(param.ptr()), L::File_mode_Append);
    partial.stage = 2;
    // m_streambuf(&m_file): std::basic_streambuf<char>(), then Streambuf.
    let sb = obj.add(AL_SB);
    *fld::<*const u8>(sb, 0) = vt_point(&raw const VTABLE_BASIC_STREAMBUF, 16);
    core::ptr::write_bytes(sb.add(SB_EBACK), 0, SB_LOCALE - SB_EBACK);
    locale_ctor(sb.add(SB_LOCALE));
    partial.stage = 3;
    *fld::<*const u8>(sb, 0) = vt_point(&raw const VTABLE_FILE_STREAMBUF, 16);
    *fld::<*mut u8>(sb, SB_FILE) = obj.add(AL_FILE);
    let buf = operator_new_array(SB_BUFFER_SIZE);
    *fld::<*mut u8>(sb, SB_BUFFER) = buf;
    *fld::<*mut u8>(sb, SB_PBASE) = buf;
    *fld::<*mut u8>(sb, SB_PPTR) = buf;
    *fld::<*mut u8>(sb, SB_EPPTR) = buf.add(SB_BUFFER_SIZE);
    partial.stage = 4;
    // m_out(&m_streambuf): std::ostream(std::streambuf*), virtual base first.
    let os = obj.add(AL_OUT);
    ios_base_ctor(os.add(OS_IOS));
    partial.stage = 5;
    *fld::<usize>(os, IOS_TIE) = 0;
    *fld::<u16>(os, IOS_FILL) = 0;
    core::ptr::write_bytes(os.add(IOS_STREAMBUF), 0, 32);
    *fld::<*const u8>(os, 0) = vt_point(&raw const VTABLE_OSTREAM, OSTREAM_VT_PRIMARY);
    *fld::<*const u8>(os, OS_IOS) = vt_point(&raw const VTABLE_OSTREAM, OSTREAM_VT_IOS);
    basic_ios_init(os.add(OS_IOS), sb);
    core::mem::forget(partial);
    param.destroy();

    // m_logger = std::move(new_logger)
    let old = *fld::<*mut u8>(this, BH_LOGGER);
    *fld::<*mut u8>(this, BH_LOGGER) = obj;
    if !old.is_null() {
        let vt = *(old as *const *const usize);
        let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(*vt.add(1));
        d0(old);
    }
    path.destroy();
}

/// `~Logger()`: store its vptr, free `m_threshold_base`.
unsafe fn logger_base_dtor(o: *mut u8) {
    let t = *fld::<*mut u8>(o, AL_THRESHOLD_BASE);
    *fld::<*const u8>(o, 0) = vt_point(&raw const VTABLE_LOGGER, 16);
    if !t.is_null() {
        operator_delete(t, THRESHOLDS_SIZE);
    }
}

/// `void BackupHandler::prep_logging()`
#[export_name = "_ZN5realm13BackupHandler12prep_loggingEv"]
pub unsafe extern "C-unwind" fn prep_logging(this: *mut u8) {
    ensure_logger(this);
    let t = time(core::ptr::null_mut());
    let mut tm = [0u64; TM_SIZE / 8];
    util_gmtime(tm.as_mut_ptr().cast(), t);
    strftime(this.add(BH_TIME_BUF), L::BackupHandler_m_time_buf_SIZE, b"%c\0".as_ptr(), tm.as_ptr().cast());
}

// --- AppendToFileLogger destructors, vtable, RTTI --------------------------------

/// `AppendToFileLogger::~AppendToFileLogger()` (D1 = D2): `m_out`,
/// `m_streambuf` (flushes into the file), `m_file`, then `~Logger`.
#[export_name = "_ZN5realm4util18AppendToFileLoggerD2Ev"]
pub unsafe extern "C-unwind" fn append_to_file_logger_d2(this: *mut u8) {
    *fld::<*const u8>(this, 0) = APPEND_TO_FILE_LOGGER_VTABLE.as_ptr().cast::<u8>().wrapping_add(16);
    let os = this.add(AL_OUT);
    *fld::<*const u8>(os, 0) = vt_point(&raw const VTABLE_OSTREAM, OSTREAM_VT_PRIMARY);
    *fld::<*const u8>(os, OS_IOS) = vt_point(&raw const VTABLE_BASIC_IOS, 16);
    ios_base_dtor(os.add(OS_IOS));
    file_streambuf_d2(this.add(AL_SB));
    file_dtor(this.add(AL_FILE));
    logger_base_dtor(this);
}
#[export_name = "_ZN5realm4util18AppendToFileLoggerD1Ev"]
pub unsafe extern "C-unwind" fn append_to_file_logger_d1(this: *mut u8) {
    append_to_file_logger_d2(this)
}
#[export_name = "_ZN5realm4util18AppendToFileLoggerD0Ev"]
pub unsafe extern "C-unwind" fn append_to_file_logger_d0(this: *mut u8) {
    append_to_file_logger_d2(this);
    operator_delete(this, AL_SIZE);
}

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

#[export_name = "_ZTSN5realm4util18AppendToFileLoggerE"]
pub static APPEND_TO_FILE_LOGGER_TYPEINFO_NAME: [u8; 34] = *b"N5realm4util18AppendToFileLoggerE\0";

#[export_name = "_ZTIN5realm4util18AppendToFileLoggerE"]
pub static APPEND_TO_FILE_LOGGER_TYPEINFO: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(APPEND_TO_FILE_LOGGER_TYPEINFO_NAME.as_ptr()),
    Slot(&raw const TYPEINFO_STREAM_LOGGER),
];

#[export_name = "_ZTVN5realm4util18AppendToFileLoggerE"]
pub static APPEND_TO_FILE_LOGGER_VTABLE: [Slot; 5] = [
    Slot(core::ptr::null()),
    Slot(APPEND_TO_FILE_LOGGER_TYPEINFO.as_ptr().cast()),
    Slot(append_to_file_logger_d1 as *const u8),
    Slot(append_to_file_logger_d0 as *const u8),
    Slot(stream_logger_do_log as *const u8),
];

// --- BackupHandler --------------------------------------------------------------

/// `static std::string BackupHandler::get_prefix_from_path(const std::string&)` (sret)
#[export_name = "_ZN5realm13BackupHandler20get_prefix_from_pathERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn get_prefix_from_path(ret: *mut u8, path: *const u8) -> *mut u8 {
    let size = s_len(path);
    let data = s_data(path);
    let bytes = core::slice::from_raw_parts(data, size);
    if size > 6 && &bytes[size - 6..] == b".realm" {
        // path.substr(0, size - 5): include '.'
        std_string_from_bytes(ret, &bytes[..size - 5]);
        return ret;
    }
    // path[size - 1] (for an empty path this reads the byte before the data,
    // as the C++ does)
    if *data.wrapping_sub(1).wrapping_add(size) == b'.' {
        std_string_from_bytes(ret, bytes);
        return ret;
    }
    s_concat(ret, bytes, b".");
    ret
}

/// Releases the members built so far if a constructor step throws.
struct CtorGuard(*mut u8);
impl Drop for CtorGuard {
    fn drop(&mut self) {
        unsafe {
            let this = self.0;
            vec_dispose(this.add(BH_DELETE));
            vec_dispose(this.add(BH_ACCEPTED));
            std_string_dispose(this.add(BH_PREFIX));
            std_string_dispose(this.add(BH_PATH));
        }
    }
}

/// `BackupHandler(const std::string& path, const VersionList&, const VersionTimeList&)` (C2)
#[export_name = "_ZN5realm13BackupHandlerC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKSt6vectorIiSaIiEERKS9_ISt4pairIiiESaISF_EE"]
pub unsafe extern "C-unwind" fn ctor_c2(this: *mut u8, path: *const u8, accepted: *const u8, to_be_deleted: *const u8) {
    s_init_empty(this.add(BH_PATH));
    s_init_empty(this.add(BH_PREFIX));
    core::ptr::write_bytes(this.add(BH_ACCEPTED), 0, L::BackupHandler_SIZE - BH_ACCEPTED);
    let guard = CtorGuard(this);
    // m_path = path
    if this as *const u8 != path {
        s_assign_into_empty(this.add(BH_PATH), s_bytes(path));
    }
    // m_prefix = get_prefix_from_path(path)
    let mut tmp = StdStringObj::new();
    get_prefix_from_path(tmp.ptr(), path);
    tmp.constructed(std_string_dispose);
    s_move_into_empty(this.add(BH_PREFIX), tmp.ptr());
    tmp.destroy();
    // m_accepted_versions = accepted; m_delete_versions = to_be_deleted
    if this.add(BH_ACCEPTED) as *const u8 != accepted {
        vec_assign_into_empty(this.add(BH_ACCEPTED), accepted);
    }
    if this.add(BH_DELETE) as *const u8 != to_be_deleted {
        vec_assign_into_empty(this.add(BH_DELETE), to_be_deleted);
    }
    core::mem::forget(guard);
}
#[export_name = "_ZN5realm13BackupHandlerC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKSt6vectorIiSaIiEERKS9_ISt4pairIiiESaISF_EE"]
pub unsafe extern "C-unwind" fn ctor_c1(this: *mut u8, path: *const u8, accepted: *const u8, to_be_deleted: *const u8) {
    ctor_c2(this, path, accepted, to_be_deleted)
}

/// `std::string BackupHandler::get_prefix() const` (sret)
#[export_name = "_ZNK5realm13BackupHandler10get_prefixB5cxx11Ev"]
pub unsafe extern "C-unwind" fn get_prefix(ret: *mut u8, this: *const u8) -> *mut u8 {
    std_string_from_bytes(ret, s_bytes(this.add(BH_PREFIX)));
    ret
}

unsafe fn accepted_versions<'a>(this: *mut u8) -> &'a [i32] {
    let (b, e) = vec_bounds(this.add(BH_ACCEPTED));
    if b.is_null() {
        return &[];
    }
    core::slice::from_raw_parts(b as *const i32, (e as usize - b as usize) / 4)
}

/// `bool BackupHandler::is_accepted_file_format(int) const noexcept`
#[export_name = "_ZNK5realm13BackupHandler23is_accepted_file_formatEi"]
pub unsafe extern "C" fn is_accepted_file_format(this: *mut u8, version: i32) -> bool {
    accepted_versions(this).contains(&version)
}

/// `bool BackupHandler::must_restore_from_backup(int) const`
#[export_name = "_ZNK5realm13BackupHandler24must_restore_from_backupEi"]
pub unsafe extern "C-unwind" fn must_restore_from_backup(this: *mut u8, current_file_format_version: i32) -> bool {
    if current_file_format_version == 0 {
        return false;
    }
    if is_accepted_file_format(this, current_file_format_version) {
        return false;
    }
    for &v in accepted_versions(this) {
        if backup_exists(this.add(BH_PREFIX), v) {
            return true;
        }
    }
    false
}

/// `void BackupHandler::restore_from_backup()`
#[export_name = "_ZN5realm13BackupHandler19restore_from_backupEv"]
pub unsafe extern "C-unwind" fn restore_from_backup(this: *mut u8) {
    for &v in accepted_versions(this) {
        if backup_exists(this.add(BH_PREFIX), v) {
            prep_logging(this);
            let mut name = StdStringObj::new();
            backup_name(&mut name, this.add(BH_PREFIX), v);
            if would_log(this, L::LogLevel_info) {
                log(this, L::LogLevel_info, b"%1 : Restoring from backup: %2\0", name.ptr(), None);
            }
            file_move(name.ptr(), this.add(BH_PATH));
            name.destroy();
            return;
        }
    }
}

/// `void BackupHandler::cleanup_backups()`: every failure is swallowed.
#[export_name = "_ZN5realm13BackupHandler15cleanup_backupsEv"]
pub unsafe extern "C-unwind" fn cleanup_backups(this: *mut u8) {
    let now = time(core::ptr::null_mut());
    let (b, e) = vec_bounds(this.add(BH_DELETE));
    let mut p = b as *const [i32; 2];
    while p as *mut u8 != e {
        let [version, max_age] = *p;
        try_catch_all(|| {
            if backup_exists(this.add(BH_PREFIX), version) {
                let mut name = StdStringObj::new();
                backup_name(&mut name, this.add(BH_PREFIX), version);
                let last_modified = file_last_write_time(name.ptr());
                let diff = difftime(now, last_modified);
                if diff > max_age as f64 {
                    prep_logging(this);
                    if would_log(this, L::LogLevel_info) {
                        log(this, L::LogLevel_info, b"%1 : Removing old backup: %2   (age %3)\0", name.ptr(), Some(diff));
                    }
                    file_remove(name.ptr());
                }
                name.destroy();
            }
        });
        p = p.add(1);
    }
}

/// `void BackupHandler::backup_realm_if_needed(int current, int target)`
#[export_name = "_ZN5realm13BackupHandler22backup_realm_if_neededEii"]
pub unsafe extern "C-unwind" fn backup_realm_if_needed(this: *mut u8, current: i32, target: i32) {
    if current == 0 || current >= target {
        return;
    }
    let path = this.add(BH_PATH);
    let mut name = StdStringObj::new();
    backup_name(&mut name, this.add(BH_PREFIX), current);
    if file_exists(name.ptr()) {
        return;
    }
    let mut insufficient = false;
    try_catch_all(|| {
        let free = file_get_free_space(path);
        if free < file_get_size_static(path).wrapping_mul(2) {
            prep_logging(this);
            if would_log(this, L::LogLevel_error) {
                log(this, L::LogLevel_error, b"%1 : Insufficient free space for backup: %2\0", name.ptr(), None);
            }
            insufficient = true;
        }
    });
    if insufficient {
        return;
    }
    prep_logging(this);
    if would_log(this, L::LogLevel_info) {
        log(this, L::LogLevel_info, b"%1 : Creating backup: %2\0", name.ptr(), None);
    }
    let mut part = StdStringObj::new();
    s_concat(part.ptr(), s_bytes(name.ptr()), b".part");
    part.constructed(std_string_dispose);
    let failed = try_catch_all(|| {
        file_copy(path, part.ptr(), true);
        file_move(part.ptr(), name.ptr());
        prep_logging(this);
        if would_log(this, L::LogLevel_info) {
            log(this, L::LogLevel_info, b"%1 : Completed backup: %2\0", name.ptr(), None);
        }
    });
    if failed {
        try_catch_all(|| {
            file_try_remove(part.ptr());
            file_try_remove(name.ptr());
        });
    }
    part.destroy();
    name.destroy();
}

// --- static members -------------------------------------------------------------

/// `std::vector` storage for the two static lists (filled by `init_statics`).
#[repr(C)]
pub struct StaticVec(core::cell::UnsafeCell<[usize; 3]>);
unsafe impl Sync for StaticVec {}
impl StaticVec {
    /// The `std::vector` object itself.
    pub(crate) fn as_ptr(&self) -> *const u8 {
        self.0.get().cast()
    }
}

#[export_name = "_ZN5realm13BackupHandler18accepted_versions_E"]
pub static ACCEPTED_VERSIONS: StaticVec = StaticVec(core::cell::UnsafeCell::new([0; 3]));
#[export_name = "_ZN5realm13BackupHandler16delete_versions_E"]
pub static DELETE_VERSIONS: StaticVec = StaticVec(core::cell::UnsafeCell::new([0; 3]));

const ACCEPTED: [i32; 7] = [24, 23, 22, 21, 20, 11, 10];
const THREE_MONTHS: i32 = 3 * 31 * 24 * 60 * 60;
const DELETE: [[i32; 2]; 6] =
    [[23, THREE_MONTHS], [22, THREE_MONTHS], [21, THREE_MONTHS], [20, THREE_MONTHS], [11, THREE_MONTHS], [10, THREE_MONTHS]];

unsafe extern "C" fn vec_atexit(v: *mut u8) {
    vec_dispose(v);
}

/// Fill a static vector with one exact allocation and register its
/// destructor, as `_GLOBAL__sub_I_backup_restore.cpp` does.
unsafe fn init_static(v: &StaticVec, bytes: *const u8, n: usize) {
    let p = operator_new(n);
    core::ptr::copy_nonoverlapping(bytes, p, n);
    let s = v.0.get();
    (*s)[0] = p as usize;
    (*s)[1] = p as usize + n;
    (*s)[2] = p as usize + n;
    __cxa_atexit(vec_atexit, s.cast(), (&raw const __dso_handle).cast_mut());
}

extern "C" fn init_statics() {
    unsafe {
        init_static(&ACCEPTED_VERSIONS, ACCEPTED.as_ptr().cast(), core::mem::size_of_val(&ACCEPTED));
        init_static(&DELETE_VERSIONS, DELETE.as_ptr().cast(), core::mem::size_of_val(&DELETE));
    }
}

#[used]
#[link_section = ".init_array"]
static INIT_STATICS: extern "C" fn() = init_statics;
