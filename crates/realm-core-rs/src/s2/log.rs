//! The messages of S2 for the log.

#[cfg(not(test))]
pub(crate) use self::to_logger::release_loggers;
use crate::log_category::level;

/// The files of S2 that write messages.
#[derive(Clone, Copy)]
pub(super) enum Source {
    Loop,
    Polygon,
    EdgeUtil,
    EdgeIndex,
}

#[derive(Clone, Copy)]
pub(super) enum Level {
    Trace = level::TRACE as isize,
    Warn = level::WARN as isize,
    Error = level::ERROR as isize,
}

/// Writes a message, if the threshold is not higher.
pub(super) fn log(source: Source, level: Level, message: impl FnOnce() -> String) {
    #[cfg(not(test))]
    to_logger::log(source, level as i32, message); // Throws
    // The logger is not in the tests of this crate, because it needs parts that only the hybrid has.
    #[cfg(test)]
    let _ = (source, level as i32, message);
}

#[cfg(not(test))]
mod to_logger {
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

    use super::Source;
    use crate::logger::{default_logger, LogCategory, Logger};

    /// The logger of each [`Source`]. As in C++ it is the one that was the default when the file wrote its first message, and it
    /// stays the same also when the default logger changes.
    static LOGGERS: [Mutex<Option<Arc<Logger>>>; 4] = [const { Mutex::new(None) }; 4];

    fn lock(logger: &Mutex<Option<Arc<Logger>>>) -> MutexGuard<'_, Option<Arc<Logger>>> {
        // It always has a whole value, also after a panic.
        logger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes a message to the logger of its source.
    pub(super) fn log(source: Source, level: i32, message: impl FnOnce() -> String) {
        // The logger can call a function of the user, so the lock is released before.
        let logger = lock(&LOGGERS[source as usize]).get_or_insert_with(default_logger).clone();
        if logger.would_log(LogCategory::Query, level) {
            logger.write(LogCategory::Query, level, message().as_bytes()); // Throws
        }
    }

    /// Releases the loggers. This is for the exit of the process.
    pub(crate) fn release_loggers() {
        for logger in &LOGGERS {
            let logger = lock(logger).take();
            // This can call a function of the user, so the lock is released before.
            drop(logger);
        }
    }
}
