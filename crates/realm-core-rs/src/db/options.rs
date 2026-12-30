//! `DBOptions`. There is no callback for upgrades of the file format, because `realm.h` cannot set one.

use std::sync::Arc;

use super::sys_tmp_dir;
use crate::logger::Logger;

/// `DBOptions::Durability`, a `uint16_t` enum.
pub(crate) mod durability {
    pub(crate) const FULL: u16 = 0;
    pub(crate) const MEM_ONLY: u16 = 1;
    pub(crate) const UNSAFE: u16 = 2;
}

/// `DBOptions`
pub struct DbOptions {
    pub(super) durability: u16,
    /// The 64 bytes of the key, or null.
    pub(super) encryption_key: *const u8,
    pub(super) allow_file_format_upgrade: bool,
    pub(super) logger: Option<Arc<Logger>>,
    pub(super) temp_dir: Vec<u8>,
    pub(super) is_immutable: bool,
    pub(super) backup_at_file_format_change: bool,
    pub(super) no_create: bool,
    pub(super) enable_async_writes: bool,
    pub(super) clear_on_invalid_file: bool,
}

impl DbOptions {
    /// `DBOptions()`
    pub(crate) fn new() -> Self {
        DbOptions {
            durability: durability::FULL,
            encryption_key: core::ptr::null(),
            allow_file_format_upgrade: true,
            logger: None,
            temp_dir: sys_tmp_dir().to_vec(),
            is_immutable: false,
            backup_at_file_format_change: true,
            no_create: false,
            enable_async_writes: false,
            clear_on_invalid_file: false,
        }
    }
}
