//! `object-store/c_api/config.cpp`: `realm_config_t` and the functions that read and change it.
//!
//! The functions of the user are closures in the [`RealmConfig`], so an open realm can call them after the config is
//! released. The user must keep their `userdata` alive for that.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, c_void, CStr};
use core::ptr::null;
use std::collections::BTreeMap;
use std::sync::Arc;

use super::conversion::conversion_terminate;
use super::error::take_user_error;
use super::handles::{
    realm_rs_h_wrapc_clone, realm_rs_h_wrapc_equals, realm_rs_h_wrapc_get_tsr, realm_rs_h_wrapc_is_frozen, RealmHandle,
    WrapC, TI_WRAPC,
};
use super::schema::{SchemaHandle, SchemaSource};
use super::{user_code, wrap_err};
use crate::abi::vtable::{address_point, si_class_type_info, Slot};
use crate::error::{noexcept, Error};
use crate::object_store::schema::{Schema, SubsetMode};
use super::scheduler::SchedulerHandle;
use crate::object_store::shared_realm::{throw_invalid_encryption_key, RealmConfig, RealmRef};

// ---------------------------------------------------------------------------
// The handle
// ---------------------------------------------------------------------------

/// `realm_free_userdata_func_t`
type FreeFn = unsafe extern "C-unwind" fn(*mut c_void);

/// `realm_config_t`
#[repr(C)]
pub(crate) struct ConfigHandle {
    base: WrapC,
    pub(super) config: RealmConfig,
    /// The functions that free the `userdata` of the callbacks, by that `userdata`.
    free_functions: BTreeMap<*mut c_void, FreeFn>,
}

static HANDLE_TYPE_INFO: [Slot; 3] = si_class_type_info(b"12realm_config\0", &raw const TI_WRAPC);
static HANDLE_VTABLE: [Slot; 8] = [
    Slot::new(null()),
    Slot::new((&raw const HANDLE_TYPE_INFO).cast()),
    Slot::new(handle_drop as *const u8),
    Slot::new(handle_delete as *const u8),
    Slot::new(realm_rs_h_wrapc_clone as *const u8),
    Slot::new(realm_rs_h_wrapc_is_frozen as *const u8),
    Slot::new(realm_rs_h_wrapc_equals as *const u8),
    Slot::new(realm_rs_h_wrapc_get_tsr as *const u8),
];

impl ConfigHandle {
    /// If two callbacks have the same `userdata`, it is freed once, with the first function.
    fn free_later(&mut self, userdata: *mut c_void, free: Option<FreeFn>) {
        if let Some(free) = free {
            self.free_functions.entry(userdata).or_insert(free);
        }
    }
}

impl Drop for ConfigHandle {
    fn drop(&mut self) {
        for (&userdata, free) in &self.free_functions {
            // SAFETY: the user gave the function for this `userdata`, and it is called once.
            noexcept(|| unsafe { free(userdata) });
        }
    }
}

/// The destructor that keeps the memory.
///
/// # Safety
/// `this` must be a handle, which is not used again.
unsafe extern "C-unwind" fn handle_drop(this: *mut ConfigHandle) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

extern "C-unwind" fn handle_delete(this: Box<ConfigHandle>) {
    drop(this);
}

/// `realm_config_t* realm_config_new()`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_config_new() -> Box<ConfigHandle> {
    Box::new(ConfigHandle {
        base: WrapC::new(address_point(&HANDLE_VTABLE)),
        config: RealmConfig::default(),
        free_functions: BTreeMap::new(),
    })
}

// ---------------------------------------------------------------------------
// The values
// ---------------------------------------------------------------------------

/// The result is valid until the path changes.
#[no_mangle]
pub(crate) extern "C" fn realm_config_get_path(config: &ConfigHandle) -> *const c_char {
    config.config.path.as_ptr().cast()
}

/// # Safety
/// `path` must be a C string.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_config_set_path(config: &mut ConfigHandle, path: *const c_char) {
    // SAFETY: same contract.
    config.config.path = unsafe { CStr::from_ptr(path) }.to_bytes().into();
}

/// The result is valid until the path changes.
#[no_mangle]
pub(crate) extern "C" fn realm_config_get_fifo_path(config: &ConfigHandle) -> *const c_char {
    config.config.fifo_files_fallback_path.as_ptr().cast()
}

/// # Safety
/// `path` must be a C string.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_config_set_fifo_path(config: &mut ConfigHandle, path: *const c_char) {
    // SAFETY: same contract.
    config.config.fifo_files_fallback_path = unsafe { CStr::from_ptr(path) }.to_bytes().into();
}

/// `size_t realm_config_get_encryption_key(const realm_config_t*, uint8_t* out_key)`: the length of the key.
///
/// # Safety
/// `out_key` must be null, or have room for the key.
#[no_mangle]
pub(crate) unsafe extern "C" fn realm_config_get_encryption_key(config: &ConfigHandle, out_key: *mut u8) -> usize {
    let key = &config.config.encryption_key;
    if !out_key.is_null() {
        // SAFETY: same contract.
        unsafe { out_key.copy_from_nonoverlapping(key.as_ptr(), key.len()) };
    }
    key.len()
}

/// `bool realm_config_set_encryption_key(realm_config_t*, const uint8_t* key, size_t key_size)`
///
/// # Safety
/// `key` must have `key_size` bytes. It can be null if there are none.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_config_set_encryption_key(
    config: &mut ConfigHandle,
    key: *const u8,
    key_size: usize,
) -> bool {
    wrap_err(|| {
        config.config.encryption_key = match key_size {
            0 => Vec::new(),
            // SAFETY: same contract.
            64 => unsafe { core::slice::from_raw_parts(key, key_size) }.to_vec(),
            _ => throw_invalid_encryption_key(),
        };
        true
    })
}

/// `realm_schema_t* realm_config_get_schema(const realm_config_t*)`: a handle with a copy of the schema, or
/// null if there is none.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_config_get_schema(config: &ConfigHandle) -> Option<Box<SchemaHandle>> {
    wrap_err(|| config.config.schema.clone().map(|schema| Box::new(SchemaHandle::new(SchemaSource::Owned(Arc::new(schema))))))
}

/// `void realm_config_set_schema(realm_config_t*, const realm_schema_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_config_set_schema(config: &mut ConfigHandle, schema: Option<&SchemaHandle>) {
    config.config.schema = schema.map(|handle| Schema::clone(&handle.value.get()));
}

/// `realm_schema_mode_e realm_config_get_schema_mode(const realm_config_t*)`: the modes have the same numbers in C.
#[no_mangle]
pub(crate) extern "C" fn realm_config_get_schema_mode(config: &ConfigHandle) -> u32 {
    config.config.schema_mode.into()
}

/// `void realm_config_set_schema_mode(realm_config_t*, realm_schema_mode_e)`
#[no_mangle]
pub(crate) extern "C" fn realm_config_set_schema_mode(config: &mut ConfigHandle, mode: u32) {
    config.config.schema_mode = match mode {
        0..=7 => mode as u8,
        _ => conversion_terminate(c"Invalid schema mode.", 0x105),
    };
}

/// `realm_schema_subset_mode_e realm_config_get_schema_subset_mode(const realm_config_t*)`: the modes have the same
/// numbers in C.
#[no_mangle]
pub(crate) extern "C" fn realm_config_get_schema_subset_mode(config: &ConfigHandle) -> u32 {
    config.config.schema_subset_mode.0.into()
}

/// `void realm_config_set_schema_subset_mode(realm_config_t*, realm_schema_subset_mode_e)`
#[no_mangle]
pub(crate) extern "C" fn realm_config_set_schema_subset_mode(config: &mut ConfigHandle, mode: u32) {
    config.config.schema_subset_mode = match mode {
        0..=3 => SubsetMode(mode as u8),
        _ => conversion_terminate(c"Invalid subset schema mode.", 0x12b),
    };
}

/// `bool realm_config_needs_file_format_upgrade(const realm_config_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_config_needs_file_format_upgrade(config: &ConfigHandle) -> bool {
    config.config.needs_file_format_upgrade() // Throws
}

/// `void realm_config_set_scheduler(realm_config_t*, const realm_scheduler_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_config_set_scheduler(config: &mut ConfigHandle, scheduler: &SchedulerHandle) {
    config.config.scheduler = Some(scheduler.value.clone());
}

#[no_mangle]
pub(crate) extern "C" fn realm_config_get_schema_version(config: &ConfigHandle) -> u64 {
    config.config.schema_version
}

#[no_mangle]
pub(crate) extern "C" fn realm_config_set_schema_version(config: &mut ConfigHandle, value: u64) {
    config.config.schema_version = value;
}

#[no_mangle]
pub(crate) extern "C" fn realm_config_get_max_number_of_active_versions(config: &ConfigHandle) -> u64 {
    config.config.max_number_of_active_versions
}

#[no_mangle]
pub(crate) extern "C" fn realm_config_set_max_number_of_active_versions(config: &mut ConfigHandle, value: u64) {
    config.config.max_number_of_active_versions = value;
}

#[no_mangle]
pub(crate) extern "C" fn realm_config_get_disable_format_upgrade(config: &ConfigHandle) -> bool {
    config.config.disable_format_upgrade
}

#[no_mangle]
pub(crate) extern "C" fn realm_config_set_disable_format_upgrade(config: &mut ConfigHandle, value: bool) {
    config.config.disable_format_upgrade = value;
}

#[no_mangle]
pub(crate) extern "C" fn realm_config_get_force_sync_history(config: &ConfigHandle) -> bool {
    config.config.force_sync_history
}

#[no_mangle]
pub(crate) extern "C" fn realm_config_set_force_sync_history(config: &mut ConfigHandle, value: bool) {
    config.config.force_sync_history = value;
}

#[no_mangle]
pub(crate) extern "C" fn realm_config_get_automatic_change_notifications(config: &ConfigHandle) -> bool {
    config.config.automatic_change_notifications
}

#[no_mangle]
pub(crate) extern "C" fn realm_config_set_automatic_change_notifications(config: &mut ConfigHandle, value: bool) {
    config.config.automatic_change_notifications = value;
}

#[no_mangle]
pub(crate) extern "C" fn realm_config_get_in_memory(config: &ConfigHandle) -> bool {
    config.config.in_memory
}

#[no_mangle]
pub(crate) extern "C" fn realm_config_set_in_memory(config: &mut ConfigHandle, value: bool) {
    config.config.in_memory = value;
}

#[no_mangle]
pub(crate) extern "C" fn realm_config_get_cached(config: &ConfigHandle) -> bool {
    config.config.cache
}

#[no_mangle]
pub(crate) extern "C" fn realm_config_set_cached(config: &mut ConfigHandle, value: bool) {
    config.config.cache = value;
}

#[no_mangle]
pub(crate) extern "C" fn realm_config_set_automatic_backlink_handling(config: &mut ConfigHandle, value: bool) {
    config.config.automatically_handle_backlinks_in_migrations = value;
}

// ---------------------------------------------------------------------------
// The callbacks
// ---------------------------------------------------------------------------

/// `realm_migration_func_t`
type MigrationFn = unsafe extern "C-unwind" fn(*mut c_void, &RealmHandle, &RealmHandle, &SchemaHandle) -> bool;
/// `realm_data_initialization_func_t`
type InitializationFn = unsafe extern "C-unwind" fn(*mut c_void, &RealmHandle) -> bool;
/// `realm_should_compact_on_launch_func_t`
type ShouldCompactFn = unsafe extern "C-unwind" fn(*mut c_void, u64, u64) -> bool;

/// A function of the user, and what it gets.
struct Callback<F> {
    function: F,
    userdata: *mut c_void,
}

// SAFETY: the C API requires `userdata` that every thread that opens the realm can use.
unsafe impl<F: Send> Send for Callback<F> {}
// SAFETY: as above.
unsafe impl<F: Sync> Sync for Callback<F> {}

impl Callback<MigrationFn> {
    fn call(&self, old_realm: &RealmRef, realm: &RealmRef, schema: &Arc<Schema>) {
        let (old_realm, realm) = (RealmHandle::new(old_realm.clone()), RealmHandle::new(realm.clone()));
        let schema = SchemaHandle::new(SchemaSource::Owned(schema.clone()));
        // SAFETY: the user gave the function for this `userdata`.
        if !user_code::call(|| unsafe { (self.function)(self.userdata, &old_realm, &realm, &schema) }) {
            Error::callback_failed(take_user_error()).throw()
        }
    }
}

impl Callback<InitializationFn> {
    fn call(&self, realm: &RealmRef) {
        // SAFETY: the user gave the function for this `userdata`.
        if !user_code::call(|| unsafe { (self.function)(self.userdata, &RealmHandle::new(realm.clone())) }) {
            Error::callback_failed(take_user_error()).throw()
        }
    }
}

impl Callback<ShouldCompactFn> {
    /// This cannot fail with its result, so only an error that the user registered counts.
    fn call(&self, total_bytes: usize, used_bytes: usize) -> bool {
        // SAFETY: the user gave the function for this `userdata`.
        let call = || unsafe { (self.function)(self.userdata, total_bytes as u64, used_bytes as u64) };
        let result = user_code::call(call); // Throws
        match take_user_error() {
            0 => result,
            error => Error::callback_failed(error).throw(),
        }
    }
}

/// `void realm_config_set_migration_function(realm_config_t*, realm_migration_func_t, realm_userdata_t, realm_free_userdata_func_t)`
///
/// # Safety
/// Any thread must be able to call `function` with `userdata`, until nothing uses the config or a realm that was opened
/// with it. `free` must free `userdata`.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_config_set_migration_function(
    config: &mut ConfigHandle,
    function: Option<MigrationFn>,
    userdata: *mut c_void,
    free: Option<FreeFn>,
) {
    config.config.migration_function = function.map(|function| {
        let callback = Callback { function, userdata };
        Arc::new(move |old_realm: &RealmRef, realm: &RealmRef, schema: &Arc<Schema>| callback.call(old_realm, realm, schema)) as _
    });
    config.free_later(userdata, free);
}

/// `void realm_config_set_data_initialization_function(realm_config_t*, realm_data_initialization_func_t, realm_userdata_t, realm_free_userdata_func_t)`
///
/// # Safety
/// Any thread must be able to call `function` with `userdata`, until nothing uses the config or a realm that was opened
/// with it. `free` must free `userdata`.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_config_set_data_initialization_function(
    config: &mut ConfigHandle,
    function: Option<InitializationFn>,
    userdata: *mut c_void,
    free: Option<FreeFn>,
) {
    config.config.initialization_function = function.map(|function| {
        let callback = Callback { function, userdata };
        Arc::new(move |realm: &RealmRef| callback.call(realm)) as _
    });
    config.free_later(userdata, free);
}

/// `void realm_config_set_should_compact_on_launch_function(realm_config_t*, realm_should_compact_on_launch_func_t, realm_userdata_t, realm_free_userdata_func_t)`
///
/// # Safety
/// Any thread must be able to call `function` with `userdata`, until nothing uses the config or a realm that was opened
/// with it. `free` must free `userdata`.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_config_set_should_compact_on_launch_function(
    config: &mut ConfigHandle,
    function: Option<ShouldCompactFn>,
    userdata: *mut c_void,
    free: Option<FreeFn>,
) {
    config.config.should_compact_on_launch_function = function.map(|function| {
        let callback = Callback { function, userdata };
        Arc::new(move |total, used| callback.call(total, used)) as _
    });
    config.free_later(userdata, free);
}
