//! The categories and levels of log messages.

#![forbid(unsafe_code)]

use core::ffi::CStr;
use core::sync::atomic::{AtomicI32, Ordering::Relaxed};

/// The levels, from `realm_log_level_e`. A logger ignores a message with a level below its threshold.
pub(crate) mod level {
    pub(crate) const TRACE: i32 = 1;
    pub(crate) const DEBUG: i32 = 2;
    pub(crate) const DETAIL: i32 = 3;
    pub(crate) const INFO: i32 = 4;
    pub(crate) const WARN: i32 = 5;
    pub(crate) const ERROR: i32 = 6;
    pub(crate) const FATAL: i32 = 7;
}

/// `LogCategory`: what a message is about.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
pub(crate) enum LogCategory {
    Database,
    Storage,
    Transaction,
    Query,
    Object,
    Notification,
    Sync,
    Client,
    Session,
    Changeset,
    Network,
    Reset,
    Server,
    App,
    Sdk,
}

/// The default threshold of each category.
static DEFAULT_LEVELS: [AtomicI32; LogCategory::COUNT] = [const { AtomicI32::new(level::INFO) }; _];

impl LogCategory {
    pub(crate) const COUNT: usize = 15;

    /// All of them, in the order of their names.
    pub(crate) const ALL: [Self; Self::COUNT] = [
        Self::Database,
        Self::App,
        Self::Sdk,
        Self::Storage,
        Self::Notification,
        Self::Object,
        Self::Query,
        Self::Transaction,
        Self::Sync,
        Self::Client,
        Self::Changeset,
        Self::Network,
        Self::Reset,
        Self::Session,
        Self::Server,
    ];

    /// The name, which starts with that of the category that this is a part of.
    pub(crate) const fn name(self) -> &'static CStr {
        match self {
            Self::Database => c_text!("nmdb"),
            Self::Storage => c_text!("nmdb.Storage"),
            Self::Transaction => c_text!("nmdb.Storage.Transaction"),
            Self::Query => c_text!("nmdb.Storage.Query"),
            Self::Object => c_text!("nmdb.Storage.Object"),
            Self::Notification => c_text!("nmdb.Storage.Notification"),
            Self::Sync => c_text!("nmdb.Sync"),
            Self::Client => c_text!("nmdb.Sync.Client"),
            Self::Session => c_text!("nmdb.Sync.Client.Session"),
            Self::Changeset => c_text!("nmdb.Sync.Client.Changeset"),
            Self::Network => c_text!("nmdb.Sync.Client.Network"),
            Self::Reset => c_text!("nmdb.Sync.Client.Reset"),
            Self::Server => c_text!("nmdb.Sync.Server"),
            Self::App => c_text!("nmdb.App"),
            Self::Sdk => c_text!("nmdb.SDK"),
        }
    }

    pub(crate) fn by_name(name: &CStr) -> Option<Self> {
        Self::ALL.into_iter().find(|category| category.name() == name)
    }

    /// Whether `other` is this category or a part of it.
    fn contains(self, other: Self) -> bool {
        let rest = other.name().to_bytes().strip_prefix(self.name().to_bytes());
        rest.is_some_and(|rest| rest.is_empty() || rest[0] == b'.')
    }

    pub(crate) fn default_level(self) -> i32 {
        DEFAULT_LEVELS[self as usize].load(Relaxed)
    }

    pub(crate) fn set_default_level(self, level: i32) {
        DEFAULT_LEVELS[self as usize].store(level, Relaxed);
    }

    /// This category and its parts.
    pub(crate) fn parts(self) -> impl Iterator<Item = Self> {
        Self::ALL.into_iter().filter(move |category| self.contains(*category))
    }
}

#[cfg(test)]
mod tests {
    use super::LogCategory;

    #[test]
    fn all_categories_are_sorted_by_name() {
        assert!(LogCategory::ALL.is_sorted_by_key(|category| category.name()));
        for (n, category) in LogCategory::ALL.into_iter().enumerate() {
            assert!(!LogCategory::ALL[..n].contains(&category));
            assert_eq!(LogCategory::by_name(category.name()), Some(category));
        }
        assert_eq!(LogCategory::by_name(c_text!("nmdb.Storag")), None);
    }

    #[test]
    fn a_category_contains_its_parts() {
        assert_eq!(LogCategory::Database.parts().count(), LogCategory::COUNT);
        let parts: Vec<_> = LogCategory::Client.parts().collect();
        use LogCategory::{Changeset, Client, Network, Reset, Session};
        assert_eq!(parts, [Client, Changeset, Network, Reset, Session]);
        assert_eq!(LogCategory::App.parts().collect::<Vec<_>>(), [LogCategory::App]);
    }
}
