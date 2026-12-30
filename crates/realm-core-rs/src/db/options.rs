//! `DBOptions`. There is no callback for upgrades of the file format, because `realm.h` cannot set one.

use std::sync::Arc;

use super::sys_tmp_dir;
use crate::libstdcxx::StdString;
use crate::logger::Logger;

/// `DBOptions::Durability`, a `uint16_t` enum.
pub(crate) mod durability {
    pub(crate) const FULL: u16 = 0;
    pub(crate) const MEM_ONLY: u16 = 1;
    pub(crate) const UNSAFE: u16 = 2;
}

/// `DBOptions`
#[repr(C)]
pub struct DbOptions {
    pub(super) durability: u16,
    /// The 64 bytes of the key, or null.
    pub(super) encryption_key: *const u8,
    pub(super) allow_file_format_upgrade: bool,
    pub(super) logger: Option<Arc<Logger>>,
    pub(super) temp_dir: StdString,
    pub(super) is_immutable: bool,
    pub(super) backup_at_file_format_change: bool,
    pub(super) no_create: bool,
    pub(super) enable_async_writes: bool,
    pub(super) clear_on_invalid_file: bool,
}

impl DbOptions {
    /// `DBOptions()`
    ///
    /// # Safety
    /// `this` must be writable. The options must stay in place.
    unsafe fn construct(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            StdString::construct_from(&raw mut (*this).temp_dir, sys_tmp_dir()); // Throws
            (&raw mut (*this).durability).write(durability::FULL);
            (&raw mut (*this).encryption_key).write(core::ptr::null());
            (&raw mut (*this).allow_file_format_upgrade).write(true);
            (&raw mut (*this).logger).write(None);
            (&raw mut (*this).is_immutable).write(false);
            (&raw mut (*this).backup_at_file_format_change).write(true);
            (&raw mut (*this).no_create).write(false);
            (&raw mut (*this).enable_async_writes).write(false);
            (&raw mut (*this).clear_on_invalid_file).write(false);
        }
    }

    /// `~DBOptions()`
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract. The last member comes first.
        unsafe {
            StdString::destroy(&raw mut (*this).temp_dir);
            (*this).logger = None;
        }
    }

    /// Calls `f` with `DBOptions()`.
    pub(crate) fn with_new<R>(f: impl FnOnce(&mut DbOptions) -> R) -> R {
        // SAFETY: this constructs the options.
        unsafe { crate::cxx::with_object_mut(|this| Self::construct(this), Self::destroy, f) } // Throws
    }
}
