//! Port of `realm/util/logger.cpp`: the `LogCategory` tree (its fifteen
//! static categories, the name -> category map), the process-wide default
//! logger, and the out-of-line members of `StderrLogger`, `StreamLogger`,
//! `ThreadSafeLogger`, `PrefixLogger` and `LocalThresholdLogger`.
//!
//! logger.o is the first archive member to emit those five classes' vtables,
//! typeinfo and destructors, and the `_Sp_counted_ptr_inplace<StderrLogger>`
//! control block of `make_shared<StderrLogger>()`, so Rust defines them all;
//! any of them left to C++ would pull logger.o back into the link.
//!
//! The static initializer (`_GLOBAL__sub_I_logger.cpp`) runs from Rust's
//! `.init_array`, mirroring the C++ step by step: two `new std::mutex`
//! (40 zeroed bytes each, never freed), `__cxa_atexit` for the default logger
//! `shared_ptr`, the empty map and its `__cxa_atexit`, then each category's
//! constructor followed by its `__cxa_atexit(~LogCategory)`.
//!
//! Init order. In the oracle logger.o's initializer is the last C++ one that
//! is still C++ in the hybrid (after s2edgeutil.o's), and the startup heap
//! history reaches the file: format-compat's upgraded realms carry recycled
//! heap bytes (pointer material) in padding. Rust's `.init_array` entry runs
//! before every C++ initializer, so it does not build the categories itself:
//! it rewrites the executable's last `.init_array` slot to a trampoline that
//! calls the original last initializer and then this one, which puts the
//! categories exactly where the oracle builds them (see JOURNAL).
//!
//! Heap use is mirrored exactly, because the oracle's file bytes depend on
//! the heap history: `parent->get_name() + "."` is `reserve(len + 1)` (the
//! 30-capacity rule), two appends and a move-assignment into `m_name`; the
//! parent's `m_children` grows by `_M_realloc_append` (`max(2n, 1)`);
//! `m_name += name` is `_M_append`; the map node (56 bytes) is allocated
//! before the lookup and freed again when the key already exists.

use crate::abi::layout as L;
use crate::cxx::operator_new;
use crate::serializer::{s_append, s_bytes, s_init_empty, s_move_assign, string_reserve};
use crate::to_string::{insert_char, ostream_insert, Ostream};
use crate::unicode::std_string_dispose;
use core::sync::atomic::{AtomicI32, AtomicU32, Ordering};

// --- layout ------------------------------------------------------------------------

const CAT_SIZE: usize = L::LogCategory_SIZE;
const CAT_INDEX: usize = L::LogCategory_m_index;
const CAT_NAME: usize = L::LogCategory_m_name;
const CAT_LEVEL: usize = L::LogCategory_m_default_level;
const CAT_CHILDREN: usize = L::LogCategory_m_children;
const _: () = assert!(CAT_SIZE == 72 && CAT_NAME == 8 && CAT_LEVEL == 40 && CAT_CHILDREN == 48);

const LG_THRESHOLD_BASE: usize = L::Logger_m_threshold_base;
const LG_LEVEL_THRESHOLDS: usize = L::Logger_m_level_thresholds;
const LG_CATEGORY: usize = L::Logger_m_category;
const THRESHOLDS_SIZE: usize = L::Logger_ThresholdLevels_SIZE;
const _: () = assert!(L::Logger_SIZE == 32 && THRESHOLDS_SIZE == 60);
const _: () = assert!(L::LogCategory_nb_categories * 4 == THRESHOLDS_SIZE);

const STREAM_OUT: usize = L::StreamLogger_m_out;
const TS_MUTEX: usize = L::ThreadSafeLogger_m_mutex;
const TS_BASE: usize = L::ThreadSafeLogger_m_base_logger_ptr;
const PL_PREFIX: usize = L::PrefixLogger_m_prefix;
const PL_OWNED: usize = L::PrefixLogger_m_owned_logger;
const PL_CHAINED: usize = L::PrefixLogger_m_chained_logger;
const LT_CHAINED: usize = L::LocalThresholdLogger_m_chained_logger;

/// `std::_Sp_counted_ptr_inplace<StderrLogger, allocator<void>, _S_atomic>`:
/// vptr, use count, weak count, then the object.
const SP_INPLACE_SIZE: usize = L::SpInplaceStderr_SIZE;
const SP_OBJECT: usize = 16;
const _: () = assert!(SP_INPLACE_SIZE == SP_OBJECT + L::StderrLogger_SIZE);

const MUTEX_SIZE: usize = L::StdMutex_SIZE;

/// `Logger::do_log(const LogCategory&, Level, const std::string&)`, a byte
/// offset into the vtable.
const DO_LOG_VSLOT: usize = L::Logger_do_log_VSLOT;

// std::_Rb_tree_node<pair<const string_view, LogCategory*>>
const RB_PARENT: usize = 8;
const RB_LEFT: usize = 16;
const RB_RIGHT: usize = 24;
const NODE_KEY_LEN: usize = 32;
const NODE_KEY_PTR: usize = 40;
const NODE_VALUE: usize = 48;
const NODE_SIZE: usize = 56;

const LEVEL_INFO: i32 = L::LogLevel_info;
const LEVEL_WARN: i32 = L::LogLevel_warn;
const LEVEL_ERROR: i32 = L::LogLevel_error;
const LEVEL_FATAL: i32 = L::LogLevel_fatal;

// --- externs -----------------------------------------------------------------------

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    fn __cxa_atexit(f: unsafe extern "C" fn(*mut u8), obj: *mut u8, dso: *mut u8) -> i32;
    static __dso_handle: u8;
    static __libc_single_threaded: u8;
    fn pthread_mutex_lock(m: *mut u8) -> i32;
    fn pthread_mutex_unlock(m: *mut u8) -> i32;
    fn pthread_mutex_destroy(m: *mut u8) -> i32;
    fn strcmp(a: *const u8, b: *const u8) -> i32;

    #[link_name = "_ZSt4cerr"]
    static mut STD_CERR: u8;

    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm4util6LoggerE"]
    static TYPEINFO_LOGGER: u8;
    #[link_name = "_ZTVN5realm4util6LoggerE"]
    static VTABLE_LOGGER: [*const u8; 0];
    #[link_name = "_ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE"]
    static TYPEINFO_SP_COUNTED_BASE: u8;
    #[link_name = "_ZZNSt19_Sp_make_shared_tag5_S_tiEvE5__tag"]
    static SP_MAKE_SHARED_TAG_TI: u8;
    #[link_name = "_ZTSSt19_Sp_make_shared_tag"]
    static SP_MAKE_SHARED_TAG_NAME: u8;
}

// Some of these are declared elsewhere with other pointer types.
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn rb_tree_insert_and_rebalance(left: bool, z: *mut u8, p: *mut u8, header: *mut u8);
    #[link_name = "_ZSt18_Rb_tree_decrementPSt18_Rb_tree_node_base"]
    fn rb_tree_decrement(n: *mut u8) -> *mut u8;
    #[link_name = "_ZSt18_Rb_tree_incrementPSt18_Rb_tree_node_base"]
    fn rb_tree_increment(n: *mut u8) -> *mut u8;
    #[link_name = "_ZSt20__throw_out_of_rangePKc"]
    fn throw_out_of_range(what: *const u8) -> !;
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
    #[link_name = "_ZSt20__throw_system_errori"]
    fn throw_system_error(e: i32) -> !;
    #[link_name = "_ZSt4endlIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_"]
    fn std_endl(out: *mut Ostream) -> *mut Ostream;
    #[link_name = "_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE10_M_releaseEv"]
    fn sp_release(ctrl: *mut u8);
}

#[inline]
unsafe fn fld<T>(p: *const u8, off: usize) -> *mut T {
    p.add(off) as *mut T
}

#[inline]
fn vt_point(vt: *const [*const u8; 0], off: usize) -> *const u8 {
    vt.cast::<u8>().wrapping_add(off)
}

// --- statics -----------------------------------------------------------------------

macro_rules! category {
    ($rust:ident, $sym:literal) => {
        #[export_name = $sym]
        pub static mut $rust: [u64; CAT_SIZE / 8] = [0; CAT_SIZE / 8];
    };
}
category!(CAT_REALM, "_ZN5realm4util11LogCategory5realmE");
category!(CAT_STORAGE, "_ZN5realm4util11LogCategory7storageE");
category!(CAT_TRANSACTION, "_ZN5realm4util11LogCategory11transactionE");
category!(CAT_QUERY, "_ZN5realm4util11LogCategory5queryE");
category!(CAT_OBJECT, "_ZN5realm4util11LogCategory6objectE");
category!(CAT_NOTIFICATION, "_ZN5realm4util11LogCategory12notificationE");
category!(CAT_SYNC, "_ZN5realm4util11LogCategory4syncE");
category!(CAT_CLIENT, "_ZN5realm4util11LogCategory6clientE");
category!(CAT_SESSION, "_ZN5realm4util11LogCategory7sessionE");
category!(CAT_CHANGESET, "_ZN5realm4util11LogCategory9changesetE");
category!(CAT_NETWORK, "_ZN5realm4util11LogCategory7networkE");
category!(CAT_RESET, "_ZN5realm4util11LogCategory5resetE");
category!(CAT_SERVER, "_ZN5realm4util11LogCategory6serverE");
category!(CAT_APP, "_ZN5realm4util11LogCategory3appE");
category!(CAT_SDK, "_ZN5realm4util11LogCategory3sdkE");

/// `size_t LogCategory::s_next_index`
#[export_name = "_ZN5realm4util11LogCategory12s_next_indexE"]
pub static mut S_NEXT_INDEX: usize = 0;

/// `auto& s_logger_mutex = *new std::mutex;`
static mut S_LOGGER_MUTEX: *mut u8 = core::ptr::null_mut();
/// `auto& s_stderr_logger_mutex = *new std::mutex;`
static mut S_STDERR_LOGGER_MUTEX: *mut u8 = core::ptr::null_mut();
/// `std::shared_ptr<util::Logger> s_default_logger;` (pointer, control block)
static mut S_DEFAULT_LOGGER: [*mut u8; 2] = [core::ptr::null_mut(); 2];
/// `std::map<std::string_view, LogCategory*> log_category_map;`: the empty
/// comparator, the header node (color, parent, left, right), the count.
static mut LOG_CATEGORY_MAP: [u64; 6] = [0; 6];

#[inline]
fn map_header() -> *mut u8 {
    (&raw mut LOG_CATEGORY_MAP).cast::<u8>().wrapping_add(8)
}

#[inline]
unsafe fn cat(p: *mut [u64; CAT_SIZE / 8]) -> *mut u8 {
    p.cast()
}

// --- std::mutex / shared_ptr -------------------------------------------------------

/// `std::mutex::lock()`
unsafe fn std_mutex_lock(m: *mut u8) {
    let r = pthread_mutex_lock(m);
    if r != 0 {
        throw_system_error(r);
    }
}

/// The inline `_M_add_ref_copy`.
unsafe fn sp_add_ref(ctrl: *mut u8) {
    let use_count = ctrl.add(8);
    if core::ptr::read_volatile(&raw const __libc_single_threaded) != 0 {
        *(use_count as *mut u32) += 1;
    } else {
        (*(use_count as *const AtomicU32)).fetch_add(1, Ordering::AcqRel);
    }
}

// --- LogCategory -------------------------------------------------------------------

#[inline]
pub(crate) unsafe fn cat_name(c: *const u8) -> &'static [u8] {
    s_bytes(c.add(CAT_NAME))
}

#[inline]
unsafe fn cat_level(c: *const u8) -> i32 {
    (*(c.add(CAT_LEVEL) as *const AtomicI32)).load(Ordering::Relaxed)
}

#[inline]
unsafe fn cat_children(c: *const u8) -> (*mut *mut u8, *mut *mut u8) {
    (
        *fld::<*mut *mut u8>(c, CAT_CHILDREN + L::StdVector_start),
        *fld::<*mut *mut u8>(c, CAT_CHILDREN + L::StdVector_finish),
    )
}

/// `logger.m_level_thresholds[index].store(level, relaxed)`
#[inline]
unsafe fn set_threshold(logger: *mut u8, index: usize, level: i32) {
    let base = *fld::<*mut u8>(logger, LG_LEVEL_THRESHOLDS);
    (*(base.add(index * 4) as *const AtomicI32)).store(level, Ordering::Relaxed);
}

/// `vector<LogCategory*>::push_back(c)` (`_M_realloc_append` when full)
unsafe fn children_push_back(v: *mut u8, c: *mut u8) {
    let start = *fld::<*mut *mut u8>(v, L::StdVector_start);
    let finish = *fld::<*mut *mut u8>(v, L::StdVector_finish);
    let end = *fld::<*mut *mut u8>(v, L::StdVector_end_of_storage);
    if finish != end {
        *finish = c;
        *fld::<*mut *mut u8>(v, L::StdVector_finish) = finish.add(1);
        return;
    }
    let n = finish.offset_from(start) as usize;
    if n == usize::MAX / 16 {
        throw_length_error(c"vector::_M_realloc_append".as_ptr().cast());
    }
    let mut len = n + n.max(1);
    if len < n || len > usize::MAX / 16 {
        len = usize::MAX / 16;
    }
    let new_start = operator_new(len * 8) as *mut *mut u8;
    *new_start.add(n) = c;
    if n > 0 {
        core::ptr::copy_nonoverlapping(start, new_start, n);
    }
    if !start.is_null() {
        operator_delete(start.cast(), (end as usize) - (start as usize));
    }
    *fld::<*mut *mut u8>(v, L::StdVector_start) = new_start;
    *fld::<*mut *mut u8>(v, L::StdVector_finish) = new_start.add(n + 1);
    *fld::<*mut *mut u8>(v, L::StdVector_end_of_storage) = new_start.add(len);
}

#[inline]
unsafe fn node_key(n: *const u8) -> &'static [u8] {
    let len = *fld::<usize>(n, NODE_KEY_LEN);
    let ptr = *fld::<*const u8>(n, NODE_KEY_PTR);
    if len == 0 {
        &[]
    } else {
        core::slice::from_raw_parts(ptr, len)
    }
}

/// `string_view::compare(a, b) < 0` (memcmp of the common prefix, then the
/// length difference).
#[inline]
fn sv_less(a: &[u8], b: &[u8]) -> bool {
    a < b
}

/// `log_category_map.emplace(m_name, this)`: the node first, then
/// `_M_get_insert_unique_pos`; an existing key frees the node again.
unsafe fn map_emplace(key: &[u8], value: *mut u8) {
    let node = operator_new(NODE_SIZE);
    *fld::<usize>(node, NODE_KEY_LEN) = key.len();
    *fld::<*const u8>(node, NODE_KEY_PTR) = key.as_ptr();
    *fld::<*mut u8>(node, NODE_VALUE) = value;
    let header = map_header();
    let mut x = *fld::<*mut u8>(header, RB_PARENT);
    let mut y = header;
    let mut comp = true;
    while !x.is_null() {
        y = x;
        comp = sv_less(key, node_key(x));
        x = *fld::<*mut u8>(x, if comp { RB_LEFT } else { RB_RIGHT });
    }
    let mut j = y;
    let mut insert = false;
    if comp {
        if j == *fld::<*mut u8>(header, RB_LEFT) {
            insert = true;
        } else {
            j = rb_tree_decrement(j);
        }
    }
    if !insert && sv_less(node_key(j), key) {
        insert = true;
    }
    if !insert {
        operator_delete(node, NODE_SIZE);
        return;
    }
    let left = y == header || sv_less(key, node_key(y));
    rb_tree_insert_and_rebalance(left, node, y, header);
    *fld::<usize>(header, 32) += 1;
}

/// `LogCategory::LogCategory(std::string_view name, LogCategory* parent)`
#[export_name = "_ZN5realm4util11LogCategoryC2ESt17basic_string_viewIcSt11char_traitsIcEEPS1_"]
pub unsafe extern "C-unwind" fn log_category_c2(this: *mut u8, name_len: usize, name_ptr: *const u8, parent: *mut u8) {
    *fld::<usize>(this, CAT_INDEX) = S_NEXT_INDEX;
    S_NEXT_INDEX += 1;
    s_init_empty(this.add(CAT_NAME));
    *fld::<i32>(this, CAT_LEVEL) = LEVEL_INFO;
    let children = this.add(CAT_CHILDREN);
    *fld::<usize>(children, L::StdVector_start) = 0;
    *fld::<usize>(children, L::StdVector_finish) = 0;
    *fld::<usize>(children, L::StdVector_end_of_storage) = 0;
    if !parent.is_null() {
        // m_name = parent->get_name() + ".";
        let mut tmp = [0u64; L::StdString_SIZE / 8];
        let t = tmp.as_mut_ptr().cast::<u8>();
        s_init_empty(t);
        let pname = cat_name(parent);
        string_reserve(t, pname.len() + 1);
        s_append(t, pname);
        s_append(t, b".");
        s_move_assign(this.add(CAT_NAME), t);
        std_string_dispose(t);
        children_push_back(parent.add(CAT_CHILDREN), this);
    }
    let name = if name_len == 0 { &[][..] } else { core::slice::from_raw_parts(name_ptr, name_len) };
    s_append(this.add(CAT_NAME), name);
    map_emplace(cat_name(this), this);
}

#[export_name = "_ZN5realm4util11LogCategoryC1ESt17basic_string_viewIcSt11char_traitsIcEEPS1_"]
pub unsafe extern "C-unwind" fn log_category_c1(this: *mut u8, name_len: usize, name_ptr: *const u8, parent: *mut u8) {
    log_category_c2(this, name_len, name_ptr, parent)
}

/// `LogCategory::~LogCategory()` (implicit): `m_children`, then `m_name`.
#[export_name = "_ZN5realm4util11LogCategoryD2Ev"]
pub unsafe extern "C" fn log_category_d2(this: *mut u8) {
    let v = this.add(CAT_CHILDREN);
    let start = *fld::<*mut u8>(v, L::StdVector_start);
    if !start.is_null() {
        let end = *fld::<*mut u8>(v, L::StdVector_end_of_storage);
        operator_delete(start, end as usize - start as usize);
    }
    std_string_dispose(this.add(CAT_NAME));
}
#[export_name = "_ZN5realm4util11LogCategoryD1Ev"]
pub unsafe extern "C" fn log_category_d1(this: *mut u8) {
    log_category_d2(this)
}

/// `static LogCategory& LogCategory::get_category(std::string_view)`:
/// `log_category_map.at(name)`.
#[export_name = "_ZN5realm4util11LogCategory12get_categoryESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn log_category_get_category(name_len: usize, name_ptr: *const u8) -> *mut u8 {
    let key = if name_len == 0 { &[][..] } else { core::slice::from_raw_parts(name_ptr, name_len) };
    let header = map_header();
    let mut x = *fld::<*mut u8>(header, RB_PARENT);
    let mut y = header;
    while !x.is_null() {
        if !sv_less(node_key(x), key) {
            y = x;
            x = *fld::<*mut u8>(x, RB_LEFT);
        } else {
            x = *fld::<*mut u8>(x, RB_RIGHT);
        }
    }
    if y == header || sv_less(key, node_key(y)) {
        throw_out_of_range(c"map::at".as_ptr().cast());
    }
    *fld::<*mut u8>(y, NODE_VALUE)
}

/// `static std::vector<std::string_view> LogCategory::get_category_names()`
/// (sret): `reserve(map.size())`, then one `push_back` per category, in key
/// order.
#[export_name = "_ZN5realm4util11LogCategory18get_category_namesEv"]
pub unsafe extern "C-unwind" fn log_category_get_category_names(ret: *mut u8) -> *mut u8 {
    *fld::<usize>(ret, L::StdVector_start) = 0;
    *fld::<usize>(ret, L::StdVector_finish) = 0;
    *fld::<usize>(ret, L::StdVector_end_of_storage) = 0;
    let header = map_header();
    let count = *fld::<usize>(header, 32);
    if count > usize::MAX / 32 {
        throw_length_error(c"vector::reserve".as_ptr().cast());
    }
    let mut out: *mut usize = core::ptr::null_mut();
    if count != 0 {
        out = operator_new(count * 16) as *mut usize;
        *fld::<*mut usize>(ret, L::StdVector_start) = out;
        *fld::<*mut usize>(ret, L::StdVector_end_of_storage) = out.add(count * 2);
    }
    let start = out;
    let mut n = *fld::<*mut u8>(header, RB_LEFT);
    while n != header {
        // The map holds exactly `count` nodes, so the reserved buffer is never
        // outgrown.
        let c = *fld::<*mut u8>(n, NODE_VALUE);
        *out = *fld::<usize>(c, CAT_NAME + L::StdString_len);
        *out.add(1) = *fld::<usize>(c, CAT_NAME + L::StdString_ptr);
        out = out.add(2);
        n = rb_tree_increment(n);
    }
    if !start.is_null() {
        *fld::<*mut usize>(ret, L::StdVector_finish) = out;
    }
    ret
}

/// `void LogCategory::set_default_level_threshold(Level)`
#[export_name = "_ZN5realm4util11LogCategory27set_default_level_thresholdENS1_5LevelE"]
pub unsafe extern "C-unwind" fn log_category_set_default_level_threshold(this: *mut u8, level: i32) {
    (*(this.add(CAT_LEVEL) as *const AtomicI32)).store(level, Ordering::SeqCst);
    let (mut b, e) = cat_children(this);
    while b != e {
        log_category_set_default_level_threshold(*b, level);
        b = b.add(1);
    }
    let m = S_LOGGER_MUTEX;
    std_mutex_lock(m);
    let logger = S_DEFAULT_LOGGER[0];
    if !logger.is_null() {
        log_category_set_default_level_threshold_logger(this, logger);
    }
    pthread_mutex_unlock(m);
}

/// `LogCategory::Level LogCategory::get_default_level_threshold() const noexcept`
#[export_name = "_ZNK5realm4util11LogCategory27get_default_level_thresholdEv"]
pub unsafe extern "C" fn log_category_get_default_level_threshold(this: *const u8) -> i32 {
    cat_level(this)
}

/// `void LogCategory::set_level_threshold(Logger* root, Level) const`
#[export_name = "_ZNK5realm4util11LogCategory19set_level_thresholdEPNS0_6LoggerENS1_5LevelE"]
pub unsafe extern "C" fn log_category_set_level_threshold(this: *const u8, root: *mut u8, level: i32) {
    set_threshold(root, *fld::<usize>(this, CAT_INDEX), level);
    let (mut b, e) = cat_children(this);
    while b != e {
        log_category_set_level_threshold(*b, root, level);
        b = b.add(1);
    }
}

/// `void LogCategory::set_default_level_threshold(Logger* root) const`
#[export_name = "_ZNK5realm4util11LogCategory27set_default_level_thresholdEPNS0_6LoggerE"]
pub unsafe extern "C" fn log_category_set_default_level_threshold_logger(this: *const u8, root: *mut u8) {
    set_threshold(root, *fld::<usize>(this, CAT_INDEX), cat_level(this));
    let (mut b, e) = cat_children(this);
    while b != e {
        log_category_set_default_level_threshold_logger(*b, root);
        b = b.add(1);
    }
}

// --- Logger statics ----------------------------------------------------------------

/// `static void Logger::set_default_logger(std::shared_ptr<Logger>) noexcept`
/// (the by-value `shared_ptr` is passed by address; the caller destroys it).
#[export_name = "_ZN5realm4util6Logger18set_default_loggerESt10shared_ptrIS1_E"]
pub unsafe extern "C" fn logger_set_default_logger(logger: *const [*mut u8; 2]) {
    let m = S_LOGGER_MUTEX;
    let r = pthread_mutex_lock(m);
    if r != 0 {
        // noexcept: the throw terminates.
        throw_system_error_noexcept(r);
    }
    let [ptr, ctrl] = *logger;
    let old = S_DEFAULT_LOGGER[1];
    S_DEFAULT_LOGGER[0] = ptr;
    if ctrl != old {
        if !ctrl.is_null() {
            sp_add_ref(ctrl);
        }
        if !old.is_null() {
            sp_release(old);
        }
        S_DEFAULT_LOGGER[1] = ctrl;
    }
    pthread_mutex_unlock(m);
}

/// A throw out of a `noexcept` function: `std::terminate` via the
/// personality routine in C++; the same outcome here.
unsafe fn throw_system_error_noexcept(e: i32) -> ! {
    extern "C" {
        #[link_name = "_ZSt9terminatev"]
        fn std_terminate() -> !;
    }
    let _ = e;
    std_terminate()
}

/// `Logger::Logger() noexcept`: thresholds `new` (value-initialized),
/// `m_category = LogCategory::realm`, then
/// `m_category.set_default_level_threshold(this)`.
pub(crate) unsafe fn logger_base_ctor(o: *mut u8) {
    *fld::<*const u8>(o, 0) = vt_point(&raw const VTABLE_LOGGER, 16);
    let t = operator_new(THRESHOLDS_SIZE);
    core::ptr::write_bytes(t, 0, THRESHOLDS_SIZE);
    *fld::<*mut u8>(o, LG_THRESHOLD_BASE) = t;
    *fld::<*mut u8>(o, LG_LEVEL_THRESHOLDS) = t;
    let realm = cat(&raw mut CAT_REALM);
    *fld::<*mut u8>(o, LG_CATEGORY) = realm;
    log_category_set_default_level_threshold_logger(realm, o);
}

/// `static std::shared_ptr<Logger>& Logger::get_default_logger() noexcept`:
/// `make_shared<StderrLogger>()` on first use.
#[export_name = "_ZN5realm4util6Logger18get_default_loggerEv"]
pub unsafe extern "C" fn logger_get_default_logger() -> *mut [*mut u8; 2] {
    let m = S_LOGGER_MUTEX;
    let r = pthread_mutex_lock(m);
    if r != 0 {
        throw_system_error_noexcept(r);
    }
    if S_DEFAULT_LOGGER[0].is_null() {
        let cb = operator_new(SP_INPLACE_SIZE);
        *fld::<*const u8>(cb, 0) = SP_INPLACE_VTABLE.as_ptr().cast::<u8>().wrapping_add(16);
        *fld::<u64>(cb, 8) = 0x1_0000_0001;
        let obj = cb.add(SP_OBJECT);
        logger_base_ctor(obj);
        *fld::<*const u8>(obj, 0) = STDERR_LOGGER_VTABLE.as_ptr().cast::<u8>().wrapping_add(16);
        let old = S_DEFAULT_LOGGER[1];
        S_DEFAULT_LOGGER = [obj, cb];
        if !old.is_null() {
            sp_release(old);
        }
    }
    pthread_mutex_unlock(m);
    &raw mut S_DEFAULT_LOGGER
}

/// `static const char* Logger::get_level_prefix(Level) noexcept`
#[export_name = "_ZN5realm4util6Logger16get_level_prefixENS0_11LogCategory5LevelE"]
pub extern "C" fn logger_get_level_prefix(level: i32) -> *const u8 {
    level_prefix(level).as_ptr().cast()
}

fn level_prefix(level: i32) -> &'static core::ffi::CStr {
    match level {
        LEVEL_WARN => c"WARNING: ",
        LEVEL_ERROR => c"ERROR: ",
        LEVEL_FATAL => c"FATAL: ",
        _ => c"",
    }
}

#[repr(C)]
pub struct StringView {
    len: usize,
    ptr: *const u8,
}

/// `static const std::string_view Logger::level_to_string(Level) noexcept`.
/// The final `REALM_ASSERT(false)` is compiled out: an out-of-range level
/// gives "".
#[export_name = "_ZN5realm4util6Logger15level_to_stringENS0_11LogCategory5LevelE"]
pub extern "C" fn logger_level_to_string(level: i32) -> StringView {
    let s: &'static [u8] = match level {
        0 => b"all",
        1 => b"trace",
        2 => b"debug",
        3 => b"detail",
        4 => b"info",
        5 => b"warn",
        6 => b"error",
        7 => b"fatal",
        8 => b"off",
        _ => b"",
    };
    StringView { len: s.len(), ptr: s.as_ptr() }
}

// --- do_log ------------------------------------------------------------------------

/// `Logger::do_log(logger, category, level, message)`: the virtual call.
unsafe fn virtual_do_log(logger: *mut u8, category: *const u8, level: i32, message: *const u8) {
    let vptr = *(logger as *const *const unsafe extern "C-unwind" fn(*mut u8, *const u8, i32, *const u8));
    let f = *vptr.byte_add(DO_LOG_VSLOT);
    f(logger, category, level, message)
}

/// `StderrLogger::do_log`: under `s_stderr_logger_mutex`,
/// `std::cerr << cat.get_name() << " - " << get_level_prefix(level) << message << '\n'`.
#[export_name = "_ZN5realm4util12StderrLogger6do_logERKNS0_11LogCategoryENS2_5LevelERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn stderr_logger_do_log(_this: *mut u8, category: *const u8, level: i32, message: *const u8) {
    let m = S_STDERR_LOGGER_MUTEX;
    std_mutex_lock(m);
    let cerr = &raw mut STD_CERR;
    let name = cat_name(category);
    let out = ostream_insert(cerr, name.as_ptr(), name.len() as isize);
    ostream_insert(out, b" - ".as_ptr(), 3);
    let pre = level_prefix(level).to_bytes();
    ostream_insert(out, pre.as_ptr(), pre.len() as isize);
    let msg = s_bytes(message);
    let out = ostream_insert(out, msg.as_ptr(), msg.len() as isize);
    insert_char(out, b'\n');
    pthread_mutex_unlock(m);
}

/// `StreamLogger::do_log`: `m_out << get_level_prefix(level) << message << std::endl`.
#[export_name = "_ZN5realm4util12StreamLogger6do_logERKNS0_11LogCategoryENS2_5LevelERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn stream_logger_do_log(this: *mut u8, _category: *const u8, level: i32, message: *const u8) {
    let out = *fld::<*mut Ostream>(this, STREAM_OUT);
    let pre = level_prefix(level).to_bytes();
    ostream_insert(out, pre.as_ptr(), pre.len() as isize);
    let msg = s_bytes(message);
    let out = ostream_insert(out, msg.as_ptr(), msg.len() as isize);
    std_endl(out);
}

/// `ThreadSafeLogger::do_log`: under `m_mutex` (`util::Mutex`), forward to
/// `*m_base_logger_ptr`.
#[export_name = "_ZN5realm4util16ThreadSafeLogger6do_logERKNS0_11LogCategoryENS2_5LevelERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn thread_safe_logger_do_log(this: *mut u8, category: *const u8, level: i32, message: *const u8) {
    let m = this.add(TS_MUTEX);
    let r = pthread_mutex_lock(m);
    if r != 0 {
        crate::thread::mutex_lock_failed(r);
    }
    virtual_do_log(*fld::<*mut u8>(this, TS_BASE), category, level, message);
    pthread_mutex_unlock(m);
}

/// `PrefixLogger::do_log`: forward `m_prefix + message` to the chained
/// logger (`reserve(size + size)`, two appends; freed afterwards).
#[export_name = "_ZN5realm4util12PrefixLogger6do_logERKNS0_11LogCategoryENS2_5LevelERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn prefix_logger_do_log(this: *mut u8, category: *const u8, level: i32, message: *const u8) {
    let prefix = s_bytes(this.add(PL_PREFIX));
    let msg = s_bytes(message);
    let mut tmp = crate::cxx::StdStringObj::new();
    let t = tmp.ptr();
    s_init_empty(t);
    tmp.constructed(std_string_dispose);
    string_reserve(t, prefix.len() + msg.len());
    s_append(t, prefix);
    s_append(t, msg);
    virtual_do_log(*fld::<*mut u8>(this, PL_CHAINED), category, level, t);
    tmp.destroy();
}

/// `LocalThresholdLogger::do_log`: forward to `*m_chained_logger`.
#[export_name = "_ZN5realm4util20LocalThresholdLogger6do_logERKNS0_11LogCategoryENS2_5LevelERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn local_threshold_logger_do_log(this: *mut u8, category: *const u8, level: i32, message: *const u8) {
    virtual_do_log(*fld::<*mut u8>(this, LT_CHAINED), category, level, message)
}

// --- destructors -------------------------------------------------------------------

/// `~Logger()`: its vptr, then `m_threshold_base` freed.
pub(crate) unsafe fn logger_base_dtor(o: *mut u8) {
    *fld::<*const u8>(o, 0) = vt_point(&raw const VTABLE_LOGGER, 16);
    let t = *fld::<*mut u8>(o, LG_THRESHOLD_BASE);
    if !t.is_null() {
        operator_delete(t, THRESHOLDS_SIZE);
    }
}

/// The inline `~shared_ptr()` on the pair at `sp`.
unsafe fn shared_ptr_dtor_at(sp: *mut u8) {
    let ctrl = *fld::<*mut u8>(sp, 8);
    if !ctrl.is_null() {
        sp_release(ctrl);
    }
}

macro_rules! dtors {
    ($d2:ident, $d1:ident, $d0:ident, $s2:literal, $s1:literal, $s0:literal, $size:expr, $vt:ident, |$this:ident| $body:block) => {
        #[export_name = $s2]
        pub unsafe extern "C" fn $d2($this: *mut u8) {
            *fld::<*const u8>($this, 0) = $vt.as_ptr().cast::<u8>().wrapping_add(16);
            $body
            logger_base_dtor($this);
        }
        #[export_name = $s1]
        pub unsafe extern "C" fn $d1(this: *mut u8) {
            $d2(this)
        }
        #[export_name = $s0]
        pub unsafe extern "C" fn $d0(this: *mut u8) {
            $d2(this);
            operator_delete(this, $size);
        }
    };
}

dtors!(stderr_logger_d2, stderr_logger_d1, stderr_logger_d0,
    "_ZN5realm4util12StderrLoggerD2Ev", "_ZN5realm4util12StderrLoggerD1Ev", "_ZN5realm4util12StderrLoggerD0Ev",
    L::StderrLogger_SIZE, STDERR_LOGGER_VTABLE, |this| { let _ = this; });
dtors!(stream_logger_d2, stream_logger_d1, stream_logger_d0,
    "_ZN5realm4util12StreamLoggerD2Ev", "_ZN5realm4util12StreamLoggerD1Ev", "_ZN5realm4util12StreamLoggerD0Ev",
    L::StreamLogger_SIZE, STREAM_LOGGER_VTABLE, |this| { let _ = this; });
dtors!(thread_safe_logger_d2, thread_safe_logger_d1, thread_safe_logger_d0,
    "_ZN5realm4util16ThreadSafeLoggerD2Ev", "_ZN5realm4util16ThreadSafeLoggerD1Ev", "_ZN5realm4util16ThreadSafeLoggerD0Ev",
    L::ThreadSafeLogger_SIZE, THREAD_SAFE_LOGGER_VTABLE, |this| {
        shared_ptr_dtor_at(this.add(TS_BASE));
        let r = pthread_mutex_destroy(this.add(TS_MUTEX));
        if r != 0 {
            crate::thread::mutex_destroy_failed(r);
        }
    });
dtors!(prefix_logger_d2, prefix_logger_d1, prefix_logger_d0,
    "_ZN5realm4util12PrefixLoggerD2Ev", "_ZN5realm4util12PrefixLoggerD1Ev", "_ZN5realm4util12PrefixLoggerD0Ev",
    L::PrefixLogger_SIZE, PREFIX_LOGGER_VTABLE, |this| {
        shared_ptr_dtor_at(this.add(PL_OWNED));
        std_string_dispose(this.add(PL_PREFIX));
    });
dtors!(local_threshold_logger_d2, local_threshold_logger_d1, local_threshold_logger_d0,
    "_ZN5realm4util20LocalThresholdLoggerD2Ev", "_ZN5realm4util20LocalThresholdLoggerD1Ev", "_ZN5realm4util20LocalThresholdLoggerD0Ev",
    L::LocalThresholdLogger_SIZE, LOCAL_THRESHOLD_LOGGER_VTABLE, |this| {
        shared_ptr_dtor_at(this.add(LT_CHAINED));
    });

/// `std::shared_ptr<Logger>::~shared_ptr()`
#[export_name = "_ZNSt10shared_ptrIN5realm4util6LoggerEED2Ev"]
pub unsafe extern "C" fn shared_ptr_logger_d2(this: *mut u8) {
    shared_ptr_dtor_at(this)
}
#[export_name = "_ZNSt10shared_ptrIN5realm4util6LoggerEED1Ev"]
pub unsafe extern "C" fn shared_ptr_logger_d1(this: *mut u8) {
    shared_ptr_dtor_at(this)
}

/// `std::map<std::string_view, LogCategory*>::~map()`: `_M_erase(root)`
/// (right subtrees recursively, then the node, then down the left).
#[export_name = "_ZNSt3mapISt17basic_string_viewIcSt11char_traitsIcEEPN5realm4util11LogCategoryESt4lessIS3_ESaISt4pairIKS3_S7_EEED2Ev"]
pub unsafe extern "C" fn category_map_d2(this: *mut u8) {
    rb_erase(*fld::<*mut u8>(this, 8 + RB_PARENT));
}
#[export_name = "_ZNSt3mapISt17basic_string_viewIcSt11char_traitsIcEEPN5realm4util11LogCategoryESt4lessIS3_ESaISt4pairIKS3_S7_EEED1Ev"]
pub unsafe extern "C" fn category_map_d1(this: *mut u8) {
    category_map_d2(this)
}
unsafe fn rb_erase(mut x: *mut u8) {
    while !x.is_null() {
        rb_erase(*fld::<*mut u8>(x, RB_RIGHT));
        let y = *fld::<*mut u8>(x, RB_LEFT);
        operator_delete(x, NODE_SIZE);
        x = y;
    }
}

// --- _Sp_counted_ptr_inplace<StderrLogger> -----------------------------------------

#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm4util12StderrLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev"]
pub extern "C" fn sp_inplace_d2(_this: *mut u8) {}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm4util12StderrLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev"]
pub extern "C" fn sp_inplace_d1(_this: *mut u8) {}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm4util12StderrLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev"]
pub unsafe extern "C" fn sp_inplace_d0(this: *mut u8) {
    operator_delete(this, SP_INPLACE_SIZE);
}
/// `_M_dispose()`: the object's virtual destructor (slot 0).
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm4util12StderrLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv"]
pub unsafe extern "C-unwind" fn sp_inplace_dispose(this: *mut u8) {
    let obj = this.add(SP_OBJECT);
    let vptr = *(obj as *const *const unsafe extern "C-unwind" fn(*mut u8));
    (*vptr)(obj)
}
/// `_M_destroy()`: free the block.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm4util12StderrLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv"]
pub unsafe extern "C" fn sp_inplace_destroy(this: *mut u8) {
    operator_delete(this, SP_INPLACE_SIZE);
}
/// `_M_get_deleter(const type_info& ti)`: the object for `_Sp_make_shared_tag`
/// (by `_S_ti()` address or, for a name not starting with '*', `strcmp`).
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm4util12StderrLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info"]
pub unsafe extern "C" fn sp_inplace_get_deleter(this: *mut u8, ti: *const u8) -> *mut u8 {
    let obj = this.add(SP_OBJECT);
    if ti == &raw const SP_MAKE_SHARED_TAG_TI {
        return obj;
    }
    let name = *fld::<*const u8>(ti, 8);
    let tag_name = &raw const SP_MAKE_SHARED_TAG_NAME;
    if name == tag_name {
        return obj;
    }
    if *name == b'*' {
        return core::ptr::null_mut();
    }
    if strcmp(name, tag_name) == 0 {
        obj
    } else {
        core::ptr::null_mut()
    }
}

// --- vtables and typeinfo ----------------------------------------------------------

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}
impl Slot {
    pub(crate) const fn new(p: *const u8) -> Self {
        Slot(p)
    }
}

macro_rules! logger_rtti {
    ($ts:ident, $ts_sym:literal, $name:literal, $ti:ident, $ti_sym:literal, $base:expr,
     $vt:ident, $vt_sym:literal, $n:literal, [$($slot:expr),*]) => {
        #[export_name = $ts_sym]
        pub static $ts: [u8; $name.len()] = *$name;
        #[export_name = $ti_sym]
        pub static $ti: [Slot; 3] = [
            Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
            Slot($ts.as_ptr()),
            Slot($base),
        ];
        #[export_name = $vt_sym]
        pub static $vt: [Slot; $n] = [
            Slot(core::ptr::null()),
            Slot($ti.as_ptr().cast()),
            $(Slot($slot)),*
        ];
    };
}

logger_rtti!(TS_STDERR_LOGGER, "_ZTSN5realm4util12StderrLoggerE", b"N5realm4util12StderrLoggerE\0",
    TI_STDERR_LOGGER, "_ZTIN5realm4util12StderrLoggerE", &raw const TYPEINFO_LOGGER,
    STDERR_LOGGER_VTABLE, "_ZTVN5realm4util12StderrLoggerE", 5,
    [stderr_logger_d1 as *const u8, stderr_logger_d0 as *const u8, stderr_logger_do_log as *const u8]);
logger_rtti!(TS_STREAM_LOGGER, "_ZTSN5realm4util12StreamLoggerE", b"N5realm4util12StreamLoggerE\0",
    TI_STREAM_LOGGER, "_ZTIN5realm4util12StreamLoggerE", &raw const TYPEINFO_LOGGER,
    STREAM_LOGGER_VTABLE, "_ZTVN5realm4util12StreamLoggerE", 5,
    [stream_logger_d1 as *const u8, stream_logger_d0 as *const u8, stream_logger_do_log as *const u8]);
logger_rtti!(TS_THREAD_SAFE_LOGGER, "_ZTSN5realm4util16ThreadSafeLoggerE", b"N5realm4util16ThreadSafeLoggerE\0",
    TI_THREAD_SAFE_LOGGER, "_ZTIN5realm4util16ThreadSafeLoggerE", &raw const TYPEINFO_LOGGER,
    THREAD_SAFE_LOGGER_VTABLE, "_ZTVN5realm4util16ThreadSafeLoggerE", 5,
    [thread_safe_logger_d1 as *const u8, thread_safe_logger_d0 as *const u8, thread_safe_logger_do_log as *const u8]);
logger_rtti!(TS_PREFIX_LOGGER, "_ZTSN5realm4util12PrefixLoggerE", b"N5realm4util12PrefixLoggerE\0",
    TI_PREFIX_LOGGER, "_ZTIN5realm4util12PrefixLoggerE", &raw const TYPEINFO_LOGGER,
    PREFIX_LOGGER_VTABLE, "_ZTVN5realm4util12PrefixLoggerE", 5,
    [prefix_logger_d1 as *const u8, prefix_logger_d0 as *const u8, prefix_logger_do_log as *const u8]);
logger_rtti!(TS_LOCAL_THRESHOLD_LOGGER, "_ZTSN5realm4util20LocalThresholdLoggerE", b"N5realm4util20LocalThresholdLoggerE\0",
    TI_LOCAL_THRESHOLD_LOGGER, "_ZTIN5realm4util20LocalThresholdLoggerE", &raw const TYPEINFO_LOGGER,
    LOCAL_THRESHOLD_LOGGER_VTABLE, "_ZTVN5realm4util20LocalThresholdLoggerE", 5,
    [local_threshold_logger_d1 as *const u8, local_threshold_logger_d0 as *const u8, local_threshold_logger_do_log as *const u8]);
logger_rtti!(TS_SP_INPLACE, "_ZTSSt23_Sp_counted_ptr_inplaceIN5realm4util12StderrLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE",
    b"St23_Sp_counted_ptr_inplaceIN5realm4util12StderrLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE\0",
    TI_SP_INPLACE, "_ZTISt23_Sp_counted_ptr_inplaceIN5realm4util12StderrLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE",
    &raw const TYPEINFO_SP_COUNTED_BASE,
    SP_INPLACE_VTABLE, "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm4util12StderrLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE", 7,
    [sp_inplace_d1 as *const u8, sp_inplace_d0 as *const u8, sp_inplace_dispose as *const u8,
     sp_inplace_destroy as *const u8, sp_inplace_get_deleter as *const u8]);

// --- static initialization -----------------------------------------------------------

#[used]
#[link_section = ".init_array"]
static DEFER_INIT: unsafe extern "C" fn(i32, *mut *mut u8, *mut *mut u8) = defer_init_statics;

type InitFn = unsafe extern "C" fn(i32, *mut *mut u8, *mut *mut u8);

/// The executable's last initializer, replaced by `run_last_then_logger`.
static mut LAST_INIT: Option<InitFn> = None;

extern "C" {
    static __init_array_start: [InitFn; 0];
    static __init_array_end: [InitFn; 0];
    fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
    fn sysconf(name: i32) -> i64;
    fn abort() -> !;
}
const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const SC_PAGESIZE: i32 = 30;

/// Runs from Rust's own (early) `.init_array` entry: point the last slot of
/// the executable's `.init_array` at `run_last_then_logger`. glibc's
/// `call_init` reads each slot just before calling it, so the change takes
/// effect in this same pass. The array is in RELRO (already read-only), so it
/// is made writable for the store and read-only again.
unsafe extern "C" fn defer_init_statics(_argc: i32, _argv: *mut *mut u8, _envp: *mut *mut u8) {
    let start = (&raw const __init_array_start).cast::<InitFn>().cast_mut();
    let end = (&raw const __init_array_end).cast::<InitFn>();
    let n = end.offset_from(start);
    if n <= 0 || *start.offset(n - 1) as usize == defer_init_statics as InitFn as usize {
        init_statics();
        return;
    }
    let last = start.offset(n - 1);
    LAST_INIT = Some(*last);
    let page = sysconf(SC_PAGESIZE) as usize;
    let base = (last as usize) & !(page - 1);
    let len = (last as usize) + core::mem::size_of::<InitFn>() - base;
    if mprotect(base as *mut u8, len, PROT_READ | PROT_WRITE) != 0 {
        abort();
    }
    *last = run_last_then_logger;
    if mprotect(base as *mut u8, len, PROT_READ) != 0 {
        abort();
    }
}

unsafe extern "C" fn run_last_then_logger(argc: i32, argv: *mut *mut u8, envp: *mut *mut u8) {
    if let Some(f) = LAST_INIT {
        f(argc, argv, envp);
    }
    init_statics();
}

/// `_GLOBAL__sub_I_logger.cpp`
unsafe fn init_statics() {
    let dso = (&raw const __dso_handle).cast_mut();
    for slot in [&raw mut S_LOGGER_MUTEX, &raw mut S_STDERR_LOGGER_MUTEX] {
        let m = operator_new(MUTEX_SIZE);
        core::ptr::write_bytes(m, 0, MUTEX_SIZE);
        *slot = m;
    }
    __cxa_atexit(shared_ptr_logger_d1, (&raw mut S_DEFAULT_LOGGER).cast(), dso);
    let header = map_header();
    *fld::<u32>(header, 0) = 0; // _S_red
    *fld::<*mut u8>(header, RB_PARENT) = core::ptr::null_mut();
    *fld::<*mut u8>(header, RB_LEFT) = header;
    *fld::<*mut u8>(header, RB_RIGHT) = header;
    *fld::<usize>(header, 32) = 0;
    __cxa_atexit(category_map_d1, (&raw mut LOG_CATEGORY_MAP).cast(), dso);

    let realm = cat(&raw mut CAT_REALM);
    let storage = cat(&raw mut CAT_STORAGE);
    let sync = cat(&raw mut CAT_SYNC);
    let client = cat(&raw mut CAT_CLIENT);
    let null = core::ptr::null_mut();
    let table: [(*mut u8, &[u8], *mut u8); 15] = [
        (realm, b"Realm", null),
        (storage, b"Storage", realm),
        (cat(&raw mut CAT_TRANSACTION), b"Transaction", storage),
        (cat(&raw mut CAT_QUERY), b"Query", storage),
        (cat(&raw mut CAT_OBJECT), b"Object", storage),
        (cat(&raw mut CAT_NOTIFICATION), b"Notification", storage),
        (sync, b"Sync", realm),
        (client, b"Client", sync),
        (cat(&raw mut CAT_SESSION), b"Session", client),
        (cat(&raw mut CAT_CHANGESET), b"Changeset", client),
        (cat(&raw mut CAT_NETWORK), b"Network", client),
        (cat(&raw mut CAT_RESET), b"Reset", client),
        (cat(&raw mut CAT_SERVER), b"Server", sync),
        (cat(&raw mut CAT_APP), b"App", realm),
        (cat(&raw mut CAT_SDK), b"SDK", realm),
    ];
    for (c, name, parent) in table {
        log_category_c1(c, name.len(), name.as_ptr(), parent);
        __cxa_atexit(log_category_d1, c, dso);
    }
}
