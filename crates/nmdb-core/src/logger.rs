//! The loggers (`realm/util/logger.cpp`).
//!
//! C++ has a class for each kind of logger. The C API can make only the three kinds in [`Output`].

#![forbid(unsafe_code)]

use core::ffi::CStr;
use core::sync::atomic::{AtomicI32, Ordering::Relaxed};
use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub(crate) use crate::log_category::{level, LogCategory};
use crate::to_string::with_format;
use crate::types::Printable;

/// The threshold of each category.
pub(crate) type Thresholds = [AtomicI32; LogCategory::COUNT];

/// A function of the user. It gets the name of the category, the level and the message.
pub(crate) type Callback = Box<dyn Fn(&CStr, i32, &CStr) + Send + Sync>;

/// Where the messages go.
enum Output {
    Stderr,
    Callback(Callback),
    /// To another logger, with the number of the database and the thread in front (`DBLogger`).
    Database { id: u32, base: Arc<Logger> },
}

/// `util::Logger`
pub(crate) struct Logger {
    thresholds: Arc<Thresholds>,
    /// The category of the messages that have none.
    category: LogCategory,
    output: Output,
}

impl Logger {
    fn new(output: Output) -> Arc<Self> {
        let thresholds: Thresholds = core::array::from_fn(|_| AtomicI32::new(0));
        for category in LogCategory::ALL {
            thresholds[category as usize].store(category.default_level(), Relaxed);
        }
        Arc::new(Logger { thresholds: Arc::new(thresholds), category: LogCategory::Database, output })
    }

    pub(crate) fn with_callback(callback: Callback) -> Arc<Self> {
        Self::new(Output::Callback(callback))
    }

    /// The logger of the database with this number. It has the thresholds of `base`, also when they change.
    pub(crate) fn for_database(base: &Arc<Logger>, id: u32) -> Arc<Self> {
        Arc::new(Logger {
            thresholds: base.thresholds.clone(),
            category: LogCategory::Storage,
            output: Output::Database { id, base: base.clone() },
        })
    }

    pub(crate) fn category(&self) -> LogCategory {
        self.category
    }

    pub(crate) fn threshold(&self, category: LogCategory) -> i32 {
        self.thresholds[category as usize].load(Relaxed)
    }

    pub(crate) fn would_log(&self, category: LogCategory, level: i32) -> bool {
        level >= self.threshold(category)
    }

    /// `log(category, level, fmt, args...)`: does nothing if the threshold is higher.
    pub(crate) fn log_format(&self, category: LogCategory, level: i32, fmt: &CStr, args: &[Printable]) {
        if self.would_log(category, level) {
            with_format(fmt, args, |message| self.write(category, level, message)) // Throws
        }
    }

    /// Writes a message, whatever the threshold.
    pub(crate) fn write(&self, category: LogCategory, level: i32, message: &[u8]) {
        match &self.output {
            Output::Stderr => {
                let name = category.name().to_bytes();
                let line = [name, b" - ", level_prefix(level).as_bytes(), message, b"\n"].concat();
                // There is nobody to tell that this failed.
                let _ = std::io::stderr().write_all(&line);
            }
            Output::Callback(callback) => {
                // The user gets the message up to a zero in it, as with `c_str()`.
                let message = [message, b"\0"].concat();
                let message = CStr::from_bytes_until_nul(&message).expect("the message ends with a zero");
                callback(category.name(), level, message) // Throws
            }
            Output::Database { id, base } => {
                let prefix = format!("DB: {id} Thread {}: ", current_thread_id());
                base.write(category, level, &[prefix.as_bytes(), message].concat()) // Throws
            }
        }
    }
}

pub(crate) fn level_prefix(level: i32) -> &'static str {
    match level {
        level::WARN => "WARNING: ",
        level::ERROR => "ERROR: ",
        level::FATAL => "FATAL: ",
        _ => "",
    }
}

/// `Logger::s_default_logger`
static DEFAULT_LOGGER: Mutex<Option<Arc<Logger>>> = Mutex::new(None);

fn lock_default_logger() -> MutexGuard<'static, Option<Arc<Logger>>> {
    // It always has a whole value, also after a panic.
    DEFAULT_LOGGER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sets the logger of the databases that are opened later. With `None` they get one for `stderr`.
pub(crate) fn set_default_logger(logger: Option<Arc<Logger>>) {
    let old = core::mem::replace(&mut *lock_default_logger(), logger);
    // This can call a function of the user, so the lock is released before.
    drop(old);
}

/// The default logger, which is one for `stderr` unless another one is set.
pub(crate) fn default_logger() -> Arc<Logger> {
    lock_default_logger().get_or_insert_with(|| Logger::new(Output::Stderr)).clone()
}

/// Sets the threshold of a category and its parts, for new loggers and for the default one.
pub(crate) fn set_default_level(category: LogCategory, level: i32) {
    let default = lock_default_logger();
    for part in category.parts() {
        part.set_default_level(level);
        if let Some(logger) = &*default {
            logger.thresholds[part as usize].store(level, Relaxed);
        }
    }
}

/// The number of this thread.
fn current_thread_id() -> String {
    // The standard library shows the number only as `ThreadId(1)`.
    format!("{:?}", std::thread::current().id()).chars().filter(char::is_ascii_digit).collect()
}
