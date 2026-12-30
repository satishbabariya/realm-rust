//! `DBOptions`, and the callback for upgrades of the file format.

use core::mem::MaybeUninit;

use super::{sys_tmp_dir};
use std::sync::Arc;
use crate::logger::Logger;
use crate::libstdcxx::StdString;

/// `_Manager_operation`
const CLONE_FUNCTOR: i32 = 2;
const DESTROY_FUNCTOR: i32 = 3;

/// `std::function<void(int, int)>`: gets the version of the file format before and after an upgrade.
/// It is empty if there is no manager.
#[repr(C)]
pub(super) struct UpgradeCallback {
    functor: MaybeUninit<[u64; 2]>,
    manager: Option<unsafe extern "C-unwind" fn(*mut UpgradeCallback, *const UpgradeCallback, i32) -> bool>,
    invoker: Option<unsafe extern "C-unwind" fn(*const UpgradeCallback, &mut i32, &mut i32)>,
}
const _: () = assert!(size_of::<UpgradeCallback>() == 32);

impl UpgradeCallback {
    pub(super) const EMPTY: Self = UpgradeCallback { functor: MaybeUninit::zeroed(), manager: None, invoker: None };

    /// Makes this empty callback a copy of `other`.
    ///
    /// # Safety
    /// The callback must stay in place, because the functor can point to itself.
    pub(super) unsafe fn clone_from(&mut self, other: &UpgradeCallback) {
        debug_assert!(self.manager.is_none());
        if let Some(manager) = other.manager {
            // SAFETY: the manager is that of the other functor, and there is no functor here yet.
            unsafe { manager(self, other, CLONE_FUNCTOR) }; // Throws
            self.manager = other.manager;
            self.invoker = other.invoker;
        }
    }

    /// Calls the function, if there is one.
    pub(super) fn call(&self, mut old_version: i32, mut new_version: i32) {
        if let Some(invoker) = self.invoker {
            // SAFETY: the invoker is that of this functor.
            unsafe { invoker(self, &mut old_version, &mut new_version) } // Throws
        }
    }
}

impl Drop for UpgradeCallback {
    fn drop(&mut self) {
        if let Some(manager) = self.manager.take() {
            let this: *mut Self = self;
            // SAFETY: the manager is that of this functor, which is not used again.
            unsafe { manager(this, this, DESTROY_FUNCTOR) };
        }
    }
}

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
    pub(super) upgrade_callback: UpgradeCallback,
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
            (&raw mut (*this).upgrade_callback).write(UpgradeCallback::EMPTY);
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
            (&raw mut (*this).upgrade_callback).drop_in_place();
        }
    }

    /// Calls `f` with `DBOptions()`.
    pub(crate) fn with_new<R>(f: impl FnOnce(&mut DbOptions) -> R) -> R {
        // SAFETY: this constructs the options.
        unsafe { crate::cxx::with_object_mut(|this| Self::construct(this), Self::destroy, f) } // Throws
    }
}
