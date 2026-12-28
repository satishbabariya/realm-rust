//! `DBOptions`, and the callback for upgrades of the file format.

use core::mem::{offset_of, MaybeUninit};

use super::{SharedPtr, DBOPTIONS_SYS_TMP_DIR};
use crate::abi::layout as L;
use crate::backup_restore::{VersionTime, ACCEPTED_VERSIONS, DELETE_VERSIONS};
use crate::cxx::noexcept;
use crate::libstdcxx::{StdString, StdVec};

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
pub(super) mod durability {
    pub(in crate::db) const FULL: u16 = 0;
    pub(in crate::db) const MEM_ONLY: u16 = 1;
    pub(in crate::db) const UNSAFE: u16 = 2;
}

/// `DBOptions`
#[repr(C)]
pub struct DbOptions {
    pub(super) durability: u16,
    /// The 64 bytes of the key, or null.
    pub(super) encryption_key: *const u8,
    pub(super) allow_file_format_upgrade: bool,
    pub(super) upgrade_callback: UpgradeCallback,
    pub(super) logger: SharedPtr,
    pub(super) temp_dir: StdString,
    pub(super) is_immutable: bool,
    pub(super) backup_at_file_format_change: bool,
    pub(super) no_create: bool,
    pub(super) accepted_versions: StdVec<i32>,
    pub(super) to_be_deleted: StdVec<VersionTime>,
    pub(super) enable_async_writes: bool,
    pub(super) clear_on_invalid_file: bool,
}
const _: () = {
    assert!(size_of::<DbOptions>() == L::DBOptions_SIZE);
    assert!(offset_of!(DbOptions, durability) == L::DBOptions_durability);
    assert!(offset_of!(DbOptions, encryption_key) == L::DBOptions_encryption_key);
    assert!(offset_of!(DbOptions, allow_file_format_upgrade) == L::DBOptions_allow_file_format_upgrade);
    assert!(offset_of!(DbOptions, upgrade_callback) == L::DBOptions_upgrade_callback);
    assert!(offset_of!(DbOptions, logger) == L::DBOptions_logger);
    assert!(offset_of!(DbOptions, temp_dir) == L::DBOptions_temp_dir);
    assert!(offset_of!(DbOptions, is_immutable) == L::DBOptions_is_immutable);
    assert!(offset_of!(DbOptions, backup_at_file_format_change) == L::DBOptions_backup_at_file_format_change);
    assert!(offset_of!(DbOptions, no_create) == L::DBOptions_no_create);
    assert!(offset_of!(DbOptions, accepted_versions) == L::DBOptions_accepted_versions);
    assert!(offset_of!(DbOptions, to_be_deleted) == L::DBOptions_to_be_deleted);
    assert!(offset_of!(DbOptions, enable_async_writes) == L::DBOptions_enable_async_writes);
    assert!(offset_of!(DbOptions, clear_on_invalid_file) == L::DBOptions_clear_on_invalid_file);
};

impl DbOptions {
    /// `DBOptions()`
    ///
    /// # Safety
    /// `this` must be writable. The options must stay in place.
    unsafe fn construct(this: *mut Self) {
        // SAFETY: same contract. The strings and lists come first, because they allocate.
        unsafe {
            StdString::construct_from(&raw mut (*this).temp_dir, DBOPTIONS_SYS_TMP_DIR.get().as_bytes()); // Throws
            let accepted_versions = StdVec::copy_of(ACCEPTED_VERSIONS.get().as_slice()); // Throws
            (&raw mut (*this).accepted_versions).write(accepted_versions);
            let to_be_deleted = StdVec::copy_of(DELETE_VERSIONS.get().as_slice()); // Throws
            (&raw mut (*this).to_be_deleted).write(to_be_deleted);
            (&raw mut (*this).durability).write(durability::FULL);
            (&raw mut (*this).encryption_key).write(core::ptr::null());
            (&raw mut (*this).allow_file_format_upgrade).write(true);
            (&raw mut (*this).upgrade_callback).write(UpgradeCallback::EMPTY);
            (&raw mut (*this).logger).write(SharedPtr::null());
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
            (*this).to_be_deleted.free();
            (*this).accepted_versions.free();
            StdString::destroy(&raw mut (*this).temp_dir);
            (*this).logger.reset();
            (&raw mut (*this).upgrade_callback).drop_in_place();
        }
    }

    /// Calls `f` with `DBOptions()`.
    pub(super) fn with_new<R>(f: impl FnOnce(&mut DbOptions) -> R) -> R {
        // SAFETY: this constructs the options.
        unsafe { crate::cxx::with_object_mut(|this| Self::construct(this), Self::destroy, f) } // Throws
    }
}

/// `DBOptions::~DBOptions()`
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm9DBOptionsD2Ev"]
pub unsafe extern "C" fn dboptions_d2(this: *mut DbOptions) {
    // SAFETY: same contract.
    noexcept(|| unsafe { DbOptions::destroy(this) })
}

/// # Safety
/// As for [`dboptions_d2`].
#[export_name = "_ZN5realm9DBOptionsD1Ev"]
pub unsafe extern "C" fn dboptions_d1(this: *mut DbOptions) {
    // SAFETY: same contract.
    unsafe { dboptions_d2(this) }
}

/// `DBOptions options;` for files that are not converted yet. Create it with `new`, then call `init` in
/// place: the `temp_dir` string can point into itself.
pub(crate) struct LocalOptions {
    options: MaybeUninit<DbOptions>,
    is_constructed: bool,
}

impl LocalOptions {
    pub(crate) fn new() -> Self {
        LocalOptions { options: MaybeUninit::uninit(), is_constructed: false }
    }

    /// `DBOptions()`
    pub(crate) fn init(&mut self) {
        self.destroy();
        // SAFETY: there is room for the options, which stay in place.
        unsafe { DbOptions::construct(self.options.as_mut_ptr()) } // Throws
        self.is_constructed = true;
    }

    pub(crate) fn ptr(&mut self) -> *mut u8 {
        self.options.as_mut_ptr().cast()
    }

    /// The options, after `init`.
    pub(crate) fn get(&self) -> &DbOptions {
        assert!(self.is_constructed);
        // SAFETY: `init` constructed them.
        unsafe { self.options.assume_init_ref() }
    }

    /// `~DBOptions()` now, in place.
    pub(crate) fn destroy(&mut self) {
        if core::mem::replace(&mut self.is_constructed, false) {
            // SAFETY: the options were constructed, and this happens once.
            unsafe { DbOptions::destroy(self.options.as_mut_ptr()) }
        }
    }
}

impl Drop for LocalOptions {
    fn drop(&mut self) {
        self.destroy()
    }
}
