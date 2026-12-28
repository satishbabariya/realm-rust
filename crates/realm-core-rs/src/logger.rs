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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::ffi::{c_char, CStr};
use core::mem::{offset_of, replace, size_of, MaybeUninit};
use core::sync::atomic::Ordering::Relaxed;
use core::sync::atomic::{AtomicI32, AtomicPtr, AtomicUsize, Ordering};
use std::sync::OnceLock;

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::abi::vtable::{address_point, name_bytes, si_class_type_info, Slot};
use crate::cxx::{noexcept, operator_delete, with_string};
use crate::libstdcxx::{CxxBox, LocalVec, StdString, StdVec};
use crate::mutex::{Locked, Mutex};
use crate::rb_tree::RbTree;
use crate::shared_ptr::{InPlaceBlock, SharedPtr};
use crate::to_string::{format_into, with_built, OStream, Ostream};
use crate::types::{Printable, StringView};

extern "C" {
    fn __cxa_atexit(f: unsafe extern "C" fn(*mut u8), obj: *mut u8, dso: *mut u8) -> i32;
    static __dso_handle: u8;

    #[link_name = "_ZTIN5realm4util6LoggerE"]
    static TYPEINFO_LOGGER: u8;
    #[link_name = "_ZTVN5realm4util6LoggerE"]
    static VTABLE_LOGGER: [Slot; 5];
    #[link_name = "_ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE"]
    static TYPEINFO_SP_COUNTED_BASE: u8;
}

// --- mutexes -------------------------------------------------------------------------

/// A global `auto& mutex = *new std::mutex;`.
struct GlobalMutex(AtomicPtr<Mutex>);

impl GlobalMutex {
    const fn new() -> Self {
        GlobalMutex(AtomicPtr::new(core::ptr::null_mut()))
    }

    fn init(&self) {
        // SAFETY: this constructs the mutex.
        let mutex = unsafe { CxxBox::construct(|this: *mut Mutex| this.write(Mutex::new())) };
        self.0.store(mutex.into_raw(), Ordering::Release);
    }

    /// `std::mutex::lock()`
    fn lock(&self) -> Locked<'static> {
        // SAFETY: the static initializer has made the mutex, which is never freed.
        let mutex = unsafe { &*self.0.load(Ordering::Acquire) };
        mutex.lock() // Throws
    }
}

static LOGGER_MUTEX: GlobalMutex = GlobalMutex::new();
static STDERR_LOGGER_MUTEX: GlobalMutex = GlobalMutex::new();

// --- LogCategory ---------------------------------------------------------------------

/// `LogCategory`. All of them are static, and only the static initializer changes the children.
#[repr(C)]
pub struct LogCategory {
    index: usize,
    name: StdString,
    default_level: AtomicI32,
    children: StdVec<*const LogCategory>,
}
const _: () = {
    assert!(size_of::<LogCategory>() == L::LogCategory_SIZE);
    assert!(offset_of!(LogCategory, index) == L::LogCategory_m_index);
    assert!(offset_of!(LogCategory, name) == L::LogCategory_m_name);
    assert!(offset_of!(LogCategory, default_level) == L::LogCategory_m_default_level);
    assert!(offset_of!(LogCategory, children) == L::LogCategory_m_children);
};

/// The memory of a static category, which is all zero before the static initializer.
#[repr(transparent)]
pub struct StaticCategory(UnsafeCell<MaybeUninit<LogCategory>>);
// SAFETY: after the static initializer, only the atomic level changes.
unsafe impl Sync for StaticCategory {}

impl StaticCategory {
    pub(crate) fn get(&'static self) -> &'static LogCategory {
        // SAFETY: the static initializer runs before the code that uses categories.
        unsafe { &*self.as_mut_ptr() }
    }

    fn as_mut_ptr(&self) -> *mut LogCategory {
        self.0.get().cast()
    }
}

macro_rules! categories {
    ($($name:ident = $symbol:literal,)*) => {$(
        #[export_name = concat!("_ZN5realm4util11LogCategory", $symbol, "E")]
        pub static $name: StaticCategory = StaticCategory(UnsafeCell::new(MaybeUninit::zeroed()));
    )*};
}
categories! {
    CAT_REALM = "5realm",
    CAT_STORAGE = "7storage",
    CAT_TRANSACTION = "11transaction",
    CAT_QUERY = "5query",
    CAT_OBJECT = "6object",
    CAT_NOTIFICATION = "12notification",
    CAT_SYNC = "4sync",
    CAT_CLIENT = "6client",
    CAT_SESSION = "7session",
    CAT_CHANGESET = "9changeset",
    CAT_NETWORK = "7network",
    CAT_RESET = "5reset",
    CAT_SERVER = "6server",
    CAT_APP = "3app",
    CAT_SDK = "3sdk",
}

/// `size_t LogCategory::s_next_index`
#[export_name = "_ZN5realm4util11LogCategory12s_next_indexE"]
pub static NEXT_INDEX: AtomicUsize = AtomicUsize::new(0);

/// A category by its name, which is that of the category itself.
type Entry = (StringView, *const LogCategory);

/// `std::map<std::string_view, LogCategory*> log_category_map;`
struct CategoryMap(UnsafeCell<MaybeUninit<RbTree<Entry>>>);
// SAFETY: after the static initializer, nothing changes the map.
unsafe impl Sync for CategoryMap {}
static CATEGORY_MAP: CategoryMap = CategoryMap(UnsafeCell::new(MaybeUninit::zeroed()));

impl CategoryMap {
    fn as_mut_ptr(&self) -> *mut RbTree<Entry> {
        self.0.get().cast()
    }

    fn get(&self) -> &RbTree<Entry> {
        // SAFETY: the static initializer has made the map.
        unsafe { &*self.as_mut_ptr() }
    }

    fn name(entry: &Entry) -> &[u8] {
        // SAFETY: the category is static.
        unsafe { (*entry.1).name() }
    }

    /// Does nothing: an entry has no destructor.
    unsafe fn destroy_entry(_entry: *mut Entry) {}

    /// `log_category_map.emplace(category->m_name, category)`
    fn emplace(&self, category: &LogCategory) {
        let name = category.name();
        let entry = (StringView { len: name.len(), data: name.as_ptr() }, &raw const *category);
        let order = |a: &Entry, b: &Entry| Self::name(a).cmp(Self::name(b));
        // SAFETY: only the static initializer calls this, in one thread, after it has made the map.
        unsafe { RbTree::emplace_unique(self.as_mut_ptr(), order, |new| new.write(entry), Self::destroy_entry) }
        // Throws
    }
}

impl LogCategory {
    pub(crate) fn name(&self) -> &[u8] {
        self.name.as_bytes()
    }

    fn children(&self) -> impl Iterator<Item = &LogCategory> {
        // SAFETY: the children are static.
        self.children.as_slice().iter().map(|child| unsafe { &**child })
    }

    /// `LogCategory(name, parent)`
    ///
    /// # Safety
    /// `this` must be writable, and the category must stay in place. `parent` must be null or a
    /// category that nothing else uses.
    unsafe fn construct(this: *mut Self, name: &[u8], parent: *mut LogCategory) {
        // SAFETY: same contract.
        unsafe {
            (&raw mut (*this).index).write(NEXT_INDEX.fetch_add(1, Ordering::Relaxed));
            StdString::construct_from(&raw mut (*this).name, b"");
            (&raw mut (*this).default_level).write(AtomicI32::new(L::LogLevel_info));
            (&raw mut (*this).children).write(StdVec::EMPTY);
            let this = &mut *this;
            if let Some(parent) = parent.as_mut() {
                // m_name = parent->get_name() + ".";
                with_string(b"", |prefix| {
                    prefix.reserve(parent.name().len() + 1); // Throws
                    prefix.append(parent.name());
                    prefix.append(b".");
                    this.name.move_assign(prefix);
                });
                parent.children.push(this); // Throws
            }
            this.name.append(name); // Throws
            CATEGORY_MAP.emplace(this); // Throws
        }
    }

    /// `void set_default_level_threshold(Level)`, which is also set in the default logger.
    #[export_name = "_ZN5realm4util11LogCategory27set_default_level_thresholdENS1_5LevelE"]
    pub extern "C-unwind" fn set_default_level_threshold(&self, level: i32) {
        self.default_level.store(level, Ordering::SeqCst);
        for child in self.children() {
            child.set_default_level_threshold(level); // Throws
        }
        // Throws
        DEFAULT_LOGGER.with(|logger| {
            // SAFETY: the pointer is null or a logger that the `shared_ptr` keeps alive.
            if let Some(logger) = unsafe { logger.get().cast::<Logger>().as_ref() } {
                self.reset_level_threshold(logger);
            }
        });
    }

    /// `Level get_default_level_threshold() const noexcept`
    #[export_name = "_ZNK5realm4util11LogCategory27get_default_level_thresholdEv"]
    pub extern "C" fn default_level_threshold(&self) -> i32 {
        self.default_level.load(Ordering::Relaxed)
    }

    /// `void set_level_threshold(Logger* root, Level) const`
    #[export_name = "_ZNK5realm4util11LogCategory19set_level_thresholdEPNS0_6LoggerENS1_5LevelE"]
    pub extern "C" fn set_level_threshold(&self, root: &Logger, level: i32) {
        root.threshold(self).store(level, Ordering::Relaxed);
        for child in self.children() {
            child.set_level_threshold(root, level);
        }
    }

    /// `void set_default_level_threshold(Logger* root) const`
    #[export_name = "_ZNK5realm4util11LogCategory27set_default_level_thresholdEPNS0_6LoggerE"]
    pub extern "C" fn reset_level_threshold(&self, root: &Logger) {
        root.threshold(self).store(self.default_level_threshold(), Ordering::Relaxed);
        for child in self.children() {
            child.reset_level_threshold(root);
        }
    }

    /// `log_category_map.at(name)`
    pub(crate) fn by_name(name: &[u8]) -> &'static LogCategory {
        extern "C-unwind" {
            #[link_name = "_ZSt20__throw_out_of_rangePKc"]
            fn throw_out_of_range(what: *const c_char) -> !;
        }
        let entry = CATEGORY_MAP.get().find(|entry| CategoryMap::name(entry).cmp(name));
        // SAFETY: the category is static. The other call only throws.
        unsafe {
            match entry {
                Some(entry) => &*entry.1,
                None => throw_out_of_range(c"map::at".as_ptr()),
            }
        }
    }

    /// The names of all categories, in their order.
    pub(crate) fn names() -> LocalVec<StringView> {
        let map = CATEGORY_MAP.get();
        let mut names = LocalVec::new();
        names.reserve(map.len()); // Throws
        for &(name, _) in map.iter() {
            names.push(name);
        }
        names
    }
}

/// `LogCategory(std::string_view name, LogCategory* parent)`
///
/// # Safety
/// `this` must be writable, the name readable, and the parent null or a category that nothing else
/// uses. The category must stay in place.
#[export_name = "_ZN5realm4util11LogCategoryC1ESt17basic_string_viewIcSt11char_traitsIcEEPS1_"]
pub unsafe extern "C-unwind" fn category_c1(this: *mut LogCategory, name: StringView, parent: *mut LogCategory) {
    // SAFETY: same contract.
    unsafe { LogCategory::construct(this, name.as_bytes(), parent) } // Throws
}

/// # Safety
/// As for [`category_c1`].
#[export_name = "_ZN5realm4util11LogCategoryC2ESt17basic_string_viewIcSt11char_traitsIcEEPS1_"]
pub unsafe extern "C-unwind" fn category_c2(this: *mut LogCategory, name: StringView, parent: *mut LogCategory) {
    // SAFETY: same contract.
    unsafe { category_c1(this, name, parent) } // Throws
}

/// `~LogCategory()`
///
/// # Safety
/// `this` must be a category that is not used again.
#[export_name = "_ZN5realm4util11LogCategoryD2Ev"]
pub unsafe extern "C" fn category_d2(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        let this = this.cast::<LogCategory>();
        (*this).children.free();
        StdString::destroy(&raw mut (*this).name);
    }
}

/// # Safety
/// As for [`category_d2`].
#[export_name = "_ZN5realm4util11LogCategoryD1Ev"]
pub unsafe extern "C" fn category_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { category_d2(this) }
}

/// `static LogCategory& LogCategory::get_category(std::string_view)`
///
/// # Safety
/// The name must be readable.
#[export_name = "_ZN5realm4util11LogCategory12get_categoryESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn get_category(name: StringView) -> &'static LogCategory {
    // SAFETY: same contract.
    LogCategory::by_name(unsafe { name.as_bytes() }) // Throws
}

/// `static std::vector<std::string_view> LogCategory::get_category_names()`
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZN5realm4util11LogCategory18get_category_namesEv"]
pub unsafe extern "C-unwind" fn get_category_names(ret: *mut StdVec<StringView>) -> *mut StdVec<StringView> {
    // SAFETY: same contract.
    unsafe { ret.write(LogCategory::names().into_inner()) }; // Throws
    ret
}

/// The destructor of the map.
///
/// # Safety
/// `this` must be such a map that is not used again.
#[export_name = "_ZNSt3mapISt17basic_string_viewIcSt11char_traitsIcEEPN5realm4util11LogCategoryESt4lessIS3_ESaISt4pairIKS3_S7_EEED2Ev"]
pub unsafe extern "C" fn category_map_d2(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { RbTree::destroy(this.cast::<RbTree<Entry>>(), CategoryMap::destroy_entry) }
}

/// # Safety
/// As for [`category_map_d2`].
#[export_name = "_ZNSt3mapISt17basic_string_viewIcSt11char_traitsIcEEPN5realm4util11LogCategoryESt4lessIS3_ESaISt4pairIKS3_S7_EEED1Ev"]
pub unsafe extern "C" fn category_map_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { category_map_d2(this) }
}

// --- Logger --------------------------------------------------------------------------

/// `Logger::ThresholdLevels`: the threshold of each category.
type Thresholds = [AtomicI32; L::LogCategory_nb_categories];

/// `Logger`
#[repr(C)]
pub struct Logger {
    pub(crate) vptr: *const u8,
    /// The thresholds that this logger owns, or null.
    owned_thresholds: *mut Thresholds,
    /// The thresholds that it uses, which can be those of another logger.
    thresholds: *const Thresholds,
    pub(crate) category: *const LogCategory,
}
const _: () = {
    assert!(size_of::<Logger>() == L::Logger_SIZE && size_of::<Thresholds>() == L::Logger_ThresholdLevels_SIZE);
    assert!(offset_of!(Logger, owned_thresholds) == L::Logger_m_threshold_base);
    assert!(offset_of!(Logger, thresholds) == L::Logger_m_level_thresholds);
    assert!(offset_of!(Logger, category) == L::Logger_m_category);
};

impl Logger {
    /// `Logger() noexcept`: the category is `realm`, and the thresholds are the default ones.
    ///
    /// # Safety
    /// `this` must be writable.
    pub(crate) unsafe fn construct(this: *mut Self) {
        // SAFETY: same contract. This constructs the thresholds.
        unsafe {
            let thresholds =
                CxxBox::construct(|new: *mut Thresholds| new.write([const { AtomicI32::new(0) }; _])).into_raw();
            let vptr = (&raw const VTABLE_LOGGER).cast::<Slot>().add(2).cast();
            let category = CAT_REALM.get();
            this.write(Logger { vptr, owned_thresholds: thresholds, thresholds, category });
            category.reset_level_threshold(&*this);
        }
    }

    /// `Logger(category, base_logger)`: has the thresholds of another logger, which must exist for
    /// longer. The vptr is that of the class with this base.
    pub(crate) fn with_thresholds_of(base: &Logger, vptr: *const u8, category: &'static LogCategory) -> Self {
        Logger { vptr, owned_thresholds: core::ptr::null_mut(), thresholds: base.thresholds, category }
    }

    /// `~Logger()`
    ///
    /// # Safety
    /// `this` must be a logger that is not used again. Its members are destroyed already.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            (*this).vptr = (&raw const VTABLE_LOGGER).cast::<Slot>().add(2).cast();
            if !(*this).owned_thresholds.is_null() {
                operator_delete((*this).owned_thresholds.cast(), size_of::<Thresholds>());
            }
        }
    }

    pub(crate) fn threshold(&self, category: &LogCategory) -> &AtomicI32 {
        // SAFETY: the thresholds live as long as the logger.
        unsafe { &(&(*self.thresholds))[category.index] }
    }

    /// `m_category`: the category of the messages that have none.
    pub(crate) fn category(&self) -> &'static LogCategory {
        // SAFETY: all of the categories are static.
        unsafe { &*self.category }
    }

    /// `would_log(category, level)`
    pub(crate) fn would_log(&self, category: &LogCategory, level: i32) -> bool {
        level >= self.threshold(category).load(Relaxed)
    }

    /// `log(category, level, fmt, args...)`: does nothing if the threshold is higher.
    pub(crate) fn log_format(&self, category: &LogCategory, level: i32, fmt: &CStr, args: &[Printable]) {
        if !self.would_log(category, level) {
            return;
        }
        // SAFETY: the first function constructs the string. This is a logger.
        unsafe {
            let this = (&raw const *self).cast_mut();
            with_built(|text| format_into(text, fmt, args), |text| Self::log(this, category, level, text)); // Throws
        }
    }

    /// `do_log(category, level, message)`, which is virtual.
    ///
    /// # Safety
    /// `this` must be a logger.
    pub(crate) unsafe fn log(this: *mut Self, category: &LogCategory, level: i32, message: &StdString) {
        type DoLog = unsafe extern "C-unwind" fn(*mut Logger, &LogCategory, i32, &StdString);
        // SAFETY: same contract. This is the slot of the function.
        unsafe { vtable_fn::<DoLog>(this.cast(), L::Logger_do_log_VSLOT)(this, category, level, message) } // Throws
    }
}

/// `std::shared_ptr<util::Logger> s_default_logger;`
struct DefaultLogger(UnsafeCell<SharedPtr>);
// SAFETY: only the functions that have the lock use the pointer.
unsafe impl Sync for DefaultLogger {}
static DEFAULT_LOGGER: DefaultLogger = DefaultLogger(UnsafeCell::new(SharedPtr::null()));

impl DefaultLogger {
    /// Calls `f` with the pointer to the default logger, which is locked. Throws if the lock fails.
    fn with<R>(&self, f: impl FnOnce(&mut SharedPtr) -> R) -> R {
        let _lock = LOGGER_MUTEX.lock(); // Throws
        // SAFETY: this has the lock.
        f(unsafe { &mut *self.0.get() })
    }
}

/// `static void Logger::set_default_logger(std::shared_ptr<Logger>) noexcept`. The caller destroys
/// the argument.
#[export_name = "_ZN5realm4util6Logger18set_default_loggerESt10shared_ptrIS1_E"]
pub extern "C" fn set_default_logger(logger: &SharedPtr) {
    // The old one is released when it is no longer the default.
    noexcept(|| DEFAULT_LOGGER.with(|default| drop(replace(default, logger.clone()))))
}

/// `static std::shared_ptr<Logger>& Logger::get_default_logger() noexcept`: a `StderrLogger`, unless
/// another one is set.
#[export_name = "_ZN5realm4util6Logger18get_default_loggerEv"]
pub extern "C" fn default_logger() -> *mut SharedPtr {
    noexcept(|| {
        DEFAULT_LOGGER.with(|default| {
            if default.get().is_null() {
                // SAFETY: this constructs the logger, and the vtable is that of the control block.
                let new = unsafe {
                    StderrBlock::make_shared(STDERR_BLOCK_VTABLE.as_ptr().cast(), |new| {
                        let base = &raw mut (*new).base;
                        Logger::construct(base);
                        (*base).vptr = address_point(&stderr_logger::VTABLE);
                    })
                };
                drop(replace(default, new));
            }
        })
    });
    DEFAULT_LOGGER.0.get().cast()
}

/// `static const char* Logger::get_level_prefix(Level) noexcept`
#[export_name = "_ZN5realm4util6Logger16get_level_prefixENS0_11LogCategory5LevelE"]
pub extern "C" fn get_level_prefix(level: i32) -> *const c_char {
    level_prefix(level).as_ptr()
}

pub(crate) fn level_prefix(level: i32) -> &'static CStr {
    match level {
        L::LogLevel_warn => c"WARNING: ",
        L::LogLevel_error => c"ERROR: ",
        L::LogLevel_fatal => c"FATAL: ",
        _ => c"",
    }
}

/// `static const std::string_view Logger::level_to_string(Level) noexcept`.
/// The final `REALM_ASSERT(false)` is compiled out: an out-of-range level
/// gives "".
#[export_name = "_ZN5realm4util6Logger15level_to_stringENS0_11LogCategory5LevelE"]
pub extern "C" fn level_to_string(level: i32) -> StringView {
    const NAMES: [&str; 9] = ["all", "trace", "debug", "detail", "info", "warn", "error", "fatal", "off"];
    let name = usize::try_from(level).ok().and_then(|level| NAMES.get(level)).copied().unwrap_or_default();
    StringView { len: name.len(), data: name.as_ptr() }
}

/// `std::shared_ptr<Logger>::~shared_ptr()`
///
/// # Safety
/// `this` must be such a pointer that is not used again.
#[export_name = "_ZNSt10shared_ptrIN5realm4util6LoggerEED2Ev"]
pub unsafe extern "C" fn shared_ptr_logger_d2(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { this.cast::<SharedPtr>().drop_in_place() }
}

/// # Safety
/// As for [`shared_ptr_logger_d2`].
#[export_name = "_ZNSt10shared_ptrIN5realm4util6LoggerEED1Ev"]
pub unsafe extern "C" fn shared_ptr_logger_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { shared_ptr_logger_d2(this) }
}

// --- the classes of loggers ------------------------------------------------------------

/// What the classes do in their own way.
pub(crate) trait DoLog {
    /// The body of `do_log`. Throws.
    fn do_log(&self, category: &LogCategory, level: i32, message: &StdString);

    /// Destroys the members after the base.
    ///
    /// # Safety
    /// The members are not used again.
    unsafe fn destroy_members(&mut self) {}
}

pub(crate) const fn typeinfo_logger() -> *const u8 {
    &raw const TYPEINFO_LOGGER
}

/// Emits a class's name, typeinfo and vtable, its destructors and `do_log`, in a module. `$class`
/// starts with a [`Logger`] named `base`. `$nested` is its mangled name without the closing `E`, and
/// `$category` the start of that of `LogCategory` in `do_log`.
macro_rules! logger_class {
    ($module:ident, $class:ident, $nested:literal, $size:expr) => {
        crate::logger::logger_class!($module, $class, $nested, "NS0_11Log", $size);
    };
    ($module:ident, $class:ident, $nested:literal, $category:literal, $size:expr) => {
        const _: () = assert!(size_of::<$class>() == $size && core::mem::offset_of!($class, base) == 0);

        pub mod $module {
            use super::*;

            const NAME: &str = concat!($nested, "E\0");
            #[export_name = concat!("_ZTS", $nested, "E")]
            pub static TS: [u8; NAME.len()] = name_bytes(NAME);
            #[export_name = concat!("_ZTI", $nested, "E")]
            pub static TI: [Slot; 3] = si_class_type_info(&TS, crate::logger::typeinfo_logger());
            #[export_name = concat!("_ZTV", $nested, "E")]
            pub static VTABLE: [Slot; 5] = [
                Slot(core::ptr::null()),
                Slot(TI.as_ptr().cast()),
                Slot(d1 as *const u8),
                Slot(d0 as *const u8),
                Slot(do_log as *const u8),
            ];

            /// The destructor.
            ///
            /// # Safety
            /// `this` must be an object of this class that is not used again.
            #[export_name = concat!("_Z", $nested, "D2Ev")]
            pub unsafe extern "C" fn d2(this: *mut $class) {
                // SAFETY: same contract.
                unsafe {
                    (*this).base.vptr = address_point(&VTABLE);
                    (*this).destroy_members();
                    Logger::destroy(&raw mut (*this).base);
                }
            }

            /// # Safety
            /// As for [`d2`].
            #[export_name = concat!("_Z", $nested, "D1Ev")]
            pub unsafe extern "C" fn d1(this: *mut $class) {
                // SAFETY: same contract.
                unsafe { d2(this) }
            }

            /// # Safety
            /// As for [`d2`], and `this` must be from `new`.
            #[export_name = concat!("_Z", $nested, "D0Ev")]
            pub unsafe extern "C" fn d0(this: *mut $class) {
                // SAFETY: same contract.
                unsafe {
                    d2(this);
                    crate::cxx::operator_delete(this.cast(), $size);
                }
            }

            /// `void do_log(const LogCategory&, Level, const std::string&) final`
            #[export_name = concat!(
                "_Z", $nested,
                "6do_logERK", $category, "CategoryENS2_5LevelERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"
            )]
            pub extern "C-unwind" fn do_log(this: &$class, category: &LogCategory, level: i32, message: &crate::libstdcxx::StdString) {
                this.do_log(category, level, message) // Throws
            }
        }
    };
}

pub(crate) use logger_class;

/// `StderrLogger`: writes to `std::cerr`.
#[repr(C)]
pub struct StderrLogger {
    base: Logger,
}
logger_class!(stderr_logger, StderrLogger, "N5realm4util12StderrLogger", L::StderrLogger_SIZE);

impl DoLog for StderrLogger {
    fn do_log(&self, category: &LogCategory, level: i32, message: &StdString) {
        let _lock = STDERR_LOGGER_MUTEX.lock(); // Throws
        // Throws
        OStream::with_cerr(|out| {
            out.write(category.name()).write(b" - ").write(level_prefix(level).to_bytes());
            out.write(message.as_bytes()).put(b'\n');
        });
    }
}

/// `StreamLogger`: writes to a stream of the caller.
#[repr(C)]
pub struct StreamLogger {
    pub(crate) base: Logger,
    pub(crate) out: *mut Ostream,
}
const _: () = assert!(offset_of!(StreamLogger, out) == L::StreamLogger_m_out);
logger_class!(stream_logger, StreamLogger, "N5realm4util12StreamLogger", L::StreamLogger_SIZE);

impl DoLog for StreamLogger {
    fn do_log(&self, _category: &LogCategory, level: i32, message: &StdString) {
        // SAFETY: the stream lives as long as the logger, and its user does not log from two threads.
        let out = unsafe { OStream::from_raw(self.out) };
        out.write(level_prefix(level).to_bytes()).write(message.as_bytes()).endl(); // Throws
    }
}

/// `ThreadSafeLogger`: locks a mutex to use another logger.
#[repr(C)]
pub struct ThreadSafeLogger {
    base: Logger,
    mutex: Mutex,
    base_logger: SharedPtr,
}
const _: () = assert!(offset_of!(ThreadSafeLogger, mutex) == L::ThreadSafeLogger_m_mutex);
const _: () = assert!(offset_of!(ThreadSafeLogger, base_logger) == L::ThreadSafeLogger_m_base_logger_ptr);
logger_class!(thread_safe_logger, ThreadSafeLogger, "N5realm4util16ThreadSafeLogger", L::ThreadSafeLogger_SIZE);

impl DoLog for ThreadSafeLogger {
    fn do_log(&self, category: &LogCategory, level: i32, message: &StdString) {
        let _lock = self.mutex.lock_or_terminate();
        // SAFETY: the `shared_ptr` keeps the logger alive.
        unsafe { Logger::log(self.base_logger.get().cast(), category, level, message) } // Throws
    }

    unsafe fn destroy_members(&mut self) {
        self.base_logger.reset();
        self.mutex.destroy();
    }
}

/// `PrefixLogger`: puts a prefix in front of the messages for another logger.
#[repr(C)]
pub struct PrefixLogger {
    base: Logger,
    prefix: StdString,
    /// The next logger, if this keeps it alive.
    owned_logger: SharedPtr,
    chained_logger: *mut Logger,
}
const _: () = {
    assert!(offset_of!(PrefixLogger, prefix) == L::PrefixLogger_m_prefix);
    assert!(offset_of!(PrefixLogger, owned_logger) == L::PrefixLogger_m_owned_logger);
    assert!(offset_of!(PrefixLogger, chained_logger) == L::PrefixLogger_m_chained_logger);
};
logger_class!(prefix_logger, PrefixLogger, "N5realm4util12PrefixLogger", L::PrefixLogger_SIZE);

impl DoLog for PrefixLogger {
    fn do_log(&self, category: &LogCategory, level: i32, message: &StdString) {
        let (prefix, message) = (self.prefix.as_bytes(), message.as_bytes());
        with_string(b"", |text| {
            text.reserve(prefix.len() + message.len()); // Throws
            text.append(prefix);
            text.append(message);
            // SAFETY: the next logger lives longer than this one.
            unsafe { Logger::log(self.chained_logger, category, level, text) } // Throws
        })
    }

    unsafe fn destroy_members(&mut self) {
        self.owned_logger.reset();
        // SAFETY: same contract.
        unsafe { StdString::destroy(&mut self.prefix) }
    }
}

/// `LocalThresholdLogger`: another logger, with other thresholds.
#[repr(C)]
pub struct LocalThresholdLogger {
    base: Logger,
    chained_logger: SharedPtr,
}
const _: () = assert!(offset_of!(LocalThresholdLogger, chained_logger) == L::LocalThresholdLogger_m_chained_logger);
logger_class!(
    local_threshold_logger,
    LocalThresholdLogger,
    "N5realm4util20LocalThresholdLogger",
    L::LocalThresholdLogger_SIZE
);

impl DoLog for LocalThresholdLogger {
    fn do_log(&self, category: &LogCategory, level: i32, message: &StdString) {
        // SAFETY: the `shared_ptr` keeps the logger alive.
        unsafe { Logger::log(self.chained_logger.get().cast(), category, level, message) } // Throws
    }

    unsafe fn destroy_members(&mut self) {
        self.chained_logger.reset();
    }
}

// --- _Sp_counted_ptr_inplace<StderrLogger> -----------------------------------------------

/// The control block of `std::make_shared<StderrLogger>()`.
type StderrBlock = InPlaceBlock<StderrLogger>;
const _: () = assert!(size_of::<StderrBlock>() == L::SpInplaceStderr_SIZE);

macro_rules! block_symbol {
    ($prefix:literal, $suffix:literal) => {
        concat!(
            $prefix,
            "St23_Sp_counted_ptr_inplaceIN5realm4util12StderrLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE",
            $suffix
        )
    };
}

/// The destructor, which does nothing: `_M_dispose` destroys the logger.
#[export_name = block_symbol!("_ZN", "D2Ev")]
pub extern "C" fn stderr_block_d2(_this: *mut StderrBlock) {}

/// As [`stderr_block_d2`].
#[export_name = block_symbol!("_ZN", "D1Ev")]
pub extern "C" fn stderr_block_d1(_this: *mut StderrBlock) {}

/// # Safety
/// `this` must be such a block, which is not used again.
#[export_name = block_symbol!("_ZN", "D0Ev")]
pub unsafe extern "C" fn stderr_block_d0(this: *mut StderrBlock) {
    // SAFETY: same contract.
    unsafe { StderrBlock::free(this) }
}

/// `_M_dispose()`: the virtual destructor of the logger.
///
/// # Safety
/// `this` must be such a block, with a logger that is not used again.
#[export_name = block_symbol!("_ZN", "10_M_disposeEv")]
pub unsafe extern "C-unwind" fn stderr_block_dispose(this: *mut StderrBlock) {
    type Destroy = unsafe extern "C-unwind" fn(*mut StderrLogger);
    // SAFETY: same contract. The destructor is the first function.
    unsafe {
        let logger = StderrBlock::object(this);
        vtable_fn::<Destroy>(logger.cast(), 0)(logger)
    }
}

/// `_M_destroy()`
///
/// # Safety
/// As for [`stderr_block_d0`].
#[export_name = block_symbol!("_ZN", "10_M_destroyEv")]
pub unsafe extern "C" fn stderr_block_destroy(this: *mut StderrBlock) {
    // SAFETY: same contract.
    unsafe { StderrBlock::free(this) }
}

/// `_M_get_deleter(const std::type_info&)`
///
/// # Safety
/// `this` must be such a block, and `type_info` a `std::type_info`.
#[export_name = block_symbol!("_ZN", "14_M_get_deleterERKSt9type_info")]
pub unsafe extern "C" fn stderr_block_get_deleter(this: *mut StderrBlock, type_info: *const u8) -> *mut StderrLogger {
    // SAFETY: same contract.
    unsafe { StderrBlock::get_deleter(this, type_info) }
}

const STDERR_BLOCK_NAME: &str = block_symbol!("", "\0");
#[export_name = block_symbol!("_ZTS", "")]
pub static STDERR_BLOCK_TS: [u8; STDERR_BLOCK_NAME.len()] = name_bytes(STDERR_BLOCK_NAME);
#[export_name = block_symbol!("_ZTI", "")]
pub static STDERR_BLOCK_TI: [Slot; 3] = si_class_type_info(&STDERR_BLOCK_TS, &raw const TYPEINFO_SP_COUNTED_BASE);
#[export_name = block_symbol!("_ZTV", "")]
pub static STDERR_BLOCK_VTABLE: [Slot; 7] = [
    Slot(core::ptr::null()),
    Slot(STDERR_BLOCK_TI.as_ptr().cast()),
    Slot(stderr_block_d1 as *const u8),
    Slot(stderr_block_d0 as *const u8),
    Slot(stderr_block_dispose as *const u8),
    Slot(stderr_block_destroy as *const u8),
    Slot(stderr_block_get_deleter as *const u8),
];

// --- static initialization -----------------------------------------------------------------

type InitFn = unsafe extern "C" fn(i32, *mut *mut u8, *mut *mut u8);

#[used]
#[link_section = ".init_array"]
static DEFER_INIT: InitFn = defer_init_statics;

/// The executable's last initializer, replaced by `run_last_then_logger`.
static LAST_INIT: OnceLock<InitFn> = OnceLock::new();

/// Runs from Rust's own (early) `.init_array` entry: point the last slot of
/// the executable's `.init_array` at `run_last_then_logger`. glibc's
/// `call_init` reads each slot just before calling it, so the change takes
/// effect in this same pass. The array is in RELRO (already read-only), so it
/// is made writable for the store and read-only again.
///
/// # Safety
/// Only the C library may call this, when it starts the process.
unsafe extern "C" fn defer_init_statics(_argc: i32, _argv: *mut *mut u8, _envp: *mut *mut u8) {
    extern "C" {
        static __init_array_start: [InitFn; 0];
        static __init_array_end: [InitFn; 0];
        fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
        fn sysconf(name: i32) -> i64;
    }
    const PROT_READ: i32 = 1;
    const PROT_WRITE: i32 = 2;
    const SC_PAGESIZE: i32 = 30;

    // SAFETY: the linker puts the array between the two symbols. No other thread exists yet, and only
    // the page of the last slot is writable while it is changed.
    unsafe {
        let start = (&raw const __init_array_start).cast::<InitFn>().cast_mut();
        let end = (&raw const __init_array_end).cast::<InitFn>().cast_mut();
        if end <= start || *end.sub(1) as usize == DEFER_INIT as usize {
            init_statics();
            return;
        }
        let last = end.sub(1);
        let page = last.map_addr(|addr| addr & !(sysconf(SC_PAGESIZE) as usize - 1)).cast::<u8>();
        let len = end.addr() - page.addr();
        if LAST_INIT.set(*last).is_err() || mprotect(page, len, PROT_READ | PROT_WRITE) != 0 {
            std::process::abort();
        }
        *last = run_last_then_logger;
        if mprotect(page, len, PROT_READ) != 0 {
            std::process::abort();
        }
    }
}

/// # Safety
/// As for [`defer_init_statics`], after that.
unsafe extern "C" fn run_last_then_logger(argc: i32, argv: *mut *mut u8, envp: *mut *mut u8) {
    // SAFETY: same contract. This is the place of the last initializer.
    unsafe {
        if let Some(last) = LAST_INIT.get() {
            last(argc, argv, envp);
        }
        init_statics();
    }
}

/// `_GLOBAL__sub_I_logger.cpp`
///
/// # Safety
/// Only the start of the process may call this, once.
unsafe fn init_statics() {
    let table: [(&StaticCategory, &str, Option<&StaticCategory>); L::LogCategory_nb_categories] = [
        (&CAT_REALM, "Realm", None),
        (&CAT_STORAGE, "Storage", Some(&CAT_REALM)),
        (&CAT_TRANSACTION, "Transaction", Some(&CAT_STORAGE)),
        (&CAT_QUERY, "Query", Some(&CAT_STORAGE)),
        (&CAT_OBJECT, "Object", Some(&CAT_STORAGE)),
        (&CAT_NOTIFICATION, "Notification", Some(&CAT_STORAGE)),
        (&CAT_SYNC, "Sync", Some(&CAT_REALM)),
        (&CAT_CLIENT, "Client", Some(&CAT_SYNC)),
        (&CAT_SESSION, "Session", Some(&CAT_CLIENT)),
        (&CAT_CHANGESET, "Changeset", Some(&CAT_CLIENT)),
        (&CAT_NETWORK, "Network", Some(&CAT_CLIENT)),
        (&CAT_RESET, "Reset", Some(&CAT_CLIENT)),
        (&CAT_SERVER, "Server", Some(&CAT_SYNC)),
        (&CAT_APP, "App", Some(&CAT_REALM)),
        (&CAT_SDK, "SDK", Some(&CAT_REALM)),
    ];
    // SAFETY: nothing uses the statics yet. Each is destroyed once, when the process exits.
    unsafe {
        let dso = (&raw const __dso_handle).cast_mut();
        LOGGER_MUTEX.init();
        STDERR_LOGGER_MUTEX.init();
        __cxa_atexit(shared_ptr_logger_d1, DEFAULT_LOGGER.0.get().cast(), dso);
        RbTree::construct(CATEGORY_MAP.as_mut_ptr());
        __cxa_atexit(category_map_d1, CATEGORY_MAP.as_mut_ptr().cast(), dso);
        for (category, name, parent) in table {
            let category = category.as_mut_ptr();
            let parent = parent.map_or(core::ptr::null_mut(), StaticCategory::as_mut_ptr);
            LogCategory::construct(category, name.as_bytes(), parent);
            __cxa_atexit(category_d1, category.cast(), dso);
        }
    }
}
