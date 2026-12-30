//! What the S2 geometry library needs from the classes `Logger` and `LogCategory`.
//!
//! S2 is still C++ (`src/external/s2/base/logging.h`). Each of its files makes a `CategoryLogger` when it first writes a
//! message: it asks for the default logger, copies the pointer to the thresholds, reads them itself, and calls the
//! virtual function `do_log` of the default logger. So these objects have the layout of C++, and nothing else does.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, size_of};
use core::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use crate::error::noexcept;
use crate::libstdcxx::StdString;
use crate::logger::{default_logger, LogCategory, Logger, Thresholds};

/// `LogCategory`, of which S2 reads only the index.
#[repr(C)]
pub struct CategoryObject {
    index: usize,
    /// The name, the default level and the children.
    _unused: [usize; 8],
}
const _: () = assert!(size_of::<CategoryObject>() == 72);

/// `LogCategory::query`
#[export_name = "_ZN5realm4util11LogCategory5queryE"]
pub static QUERY: CategoryObject = CategoryObject { index: LogCategory::Query as usize, _unused: [0; 8] };

type DoLog = unsafe extern "C-unwind" fn(&LoggerObject, *const CategoryObject, i32, &StdString);

/// The table of virtual functions of a [`LoggerObject`], from where its pointer goes.
#[repr(C)]
struct Methods {
    /// Nothing destroys the object.
    destructors: [usize; 2],
    do_log: DoLog,
}

static METHODS: Methods = Methods { destructors: [0; 2], do_log };

/// `Logger`, and the logger that it stands for.
#[repr(C)]
struct LoggerObject {
    methods: &'static Methods,
    owned_thresholds: *mut Thresholds,
    thresholds: &'static Thresholds,
    category: *const CategoryObject,
    logger: Weak<Logger>,
}
const _: () = {
    assert!(offset_of!(Methods, do_log) == 16);
    assert!(offset_of!(LoggerObject, owned_thresholds) == 8);
    assert!(offset_of!(LoggerObject, thresholds) == 16);
    assert!(offset_of!(LoggerObject, category) == 24);
};

/// `std::shared_ptr<Logger>` without an owner, so nothing frees the object.
#[repr(C)]
pub struct LoggerPointer {
    logger: *const LoggerObject,
    owner: *const u8,
}

/// The loggers that S2 has. As in C++ it keeps them until the process exits, also when the default logger changes.
static LOGGERS: Mutex<Vec<Arc<Logger>>> = Mutex::new(Vec::new());

/// `static std::shared_ptr<Logger>& Logger::get_default_logger() noexcept`. Each file of S2 calls this at most once, so it
/// is fine that this leaks a few small objects.
#[export_name = "_ZN5realm4util6Logger18get_default_loggerEv"]
pub extern "C" fn get_default_logger() -> &'static LoggerPointer {
    noexcept(|| {
        let logger = default_logger();
        let object: &LoggerObject = Box::leak(Box::new(LoggerObject {
            methods: &METHODS,
            owned_thresholds: null_mut(),
            thresholds: &**Box::leak(Box::new(logger.shared_thresholds().clone())),
            category: &raw const QUERY,
            logger: Arc::downgrade(&logger),
        }));
        LOGGERS.lock().unwrap_or_else(PoisonError::into_inner).push(logger);
        &*Box::leak(Box::new(LoggerPointer { logger: object, owner: null() }))
    })
}

/// `do_log(category, level, message)`
///
/// # Safety
/// `message` must be a string. It is called only by S2, so the category is [`QUERY`].
unsafe extern "C-unwind" fn do_log(this: &LoggerObject, _: *const CategoryObject, level: i32, message: &StdString) {
    if let Some(logger) = this.logger.upgrade() {
        logger.write(LogCategory::Query, level, message.as_bytes()) // Throws
    }
}

/// Releases the loggers that S2 has. This is for the exit of the process.
pub(crate) fn release_loggers() {
    let loggers = core::mem::take(&mut *LOGGERS.lock().unwrap_or_else(PoisonError::into_inner));
    // This can call a function of the user, so the lock is released before.
    drop(loggers);
}
