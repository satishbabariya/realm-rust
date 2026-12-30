//! `object-store/c_api/config.cpp`: `realm_config_t` and the functions that read and change it, and the exception
//! `CallbackFailed`.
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
use super::error::{es_get_and_clear_user_code_error, es_get_thread_local};
use super::handles::{
    realm_rs_h_wrapc_clone, realm_rs_h_wrapc_equals, realm_rs_h_wrapc_get_tsr, realm_rs_h_wrapc_is_frozen, RealmHandle,
    WrapC, TI_WRAPC, WRAPC_COOKIE,
};
use super::schema::SchemaHandle;
use super::wrap_err;
use crate::abi::vtable::{address_point, si_class_type_info, Slot};
use crate::cxx::{noexcept, operator_delete, PendingException};
use crate::object_store::schema::{Schema, SubsetMode};
use crate::object_store::shared_realm::writes::throw_invalid_encryption_key;
use crate::object_store::shared_realm::RealmConfig;
use crate::shared_ptr::SharedPtr;

core::arch::global_asm!(include_str!("config_rtti.s"), options(att_syntax));
// The crate references 263 header-inline members (collection templates,
// `LnkLst`/`LnkSet`, stream buffers, ...) whose first archive definer was
// config.o, the first member of librealm-ffi-static.a. Strong undefined
// references would extract config.o again; weak ones never extract a member
// and bind to the copy in whichever linked object (dictionary.o, list.o,
// object.o, ...) defines them next. The crate is one codegen unit, so the
// directives apply to every reference in it.
core::arch::global_asm!(include_str!("config_weak.s"), options(att_syntax));


/// `sizeof(CallbackFailed)`: `RuntimeError` (0x10), then `user_code_error`.
const CF_SIZE: usize = 0x18;
const CF_USER_CODE_ERROR: usize = 0x10;
const CF_MESSAGE: &[u8] = b"User-provided callback failed";

#[allow(improper_ctypes)]
extern "C-unwind" {
    #[link_name = "_ZN5realm12RuntimeErrorD2Ev"]
    fn runtime_error_d2(this: *mut u8);
}

extern "C" {
    #[link_name = "_ZTVN5realm5c_api14CallbackFailedE"]
    static VT_CALLBACK_FAILED: [*const u8; 5];
    #[link_name = "_ZTIN5realm5c_api14CallbackFailedE"]
    static TI_CALLBACK_FAILED: u8;
}

// ---------------------------------------------------------------------------
// CallbackFailed
// ---------------------------------------------------------------------------

/// `~CallbackFailed()`: no members of its own beyond `RuntimeError`'s.
///
/// # Safety
///
/// `this` points to a live `CallbackFailed`, not used again.
pub unsafe extern "C" fn callback_failed_d2(this: *mut u8) {
    // SAFETY: the caller guarantees `this`.
    unsafe {
        *(this as *mut *const u8) = VT_CALLBACK_FAILED.as_ptr().add(2).cast();
        runtime_error_d2(this)
    }
}
/// # Safety
///
/// `this` points to a live `CallbackFailed`, not used again.
#[export_name = "_ZN5realm5c_api14CallbackFailedD1Ev"]
pub unsafe extern "C" fn callback_failed_d1(this: *mut u8) {
    // SAFETY: the caller guarantees `this`.
    unsafe {
        callback_failed_d2(this)
    }
}
/// # Safety
///
/// `this` points to a live heap `CallbackFailed`, not used again.
#[export_name = "_ZN5realm5c_api14CallbackFailedD0Ev"]
pub unsafe extern "C" fn callback_failed_d0(this: *mut u8) {
    // SAFETY: the caller guarantees `this`; it is CF_SIZE bytes from `operator new`.
    unsafe {
        callback_failed_d2(this);
        operator_delete(this, CF_SIZE);
    }
}

/// `throw CallbackFailed{user_code_error}`, with the exception storage
/// allocated before `user_code_error` is evaluated when `uce` is `None`
/// (`throw CallbackFailed{ErrorStorage::get_thread_local()->get_and_clear_user_code_error()}`).
///
/// # Safety
///
/// `uce`, if set, is a user code error pointer or null.
#[cold]
unsafe fn throw_callback_failed(uce: Option<*mut u8>) -> ! {
    // SAFETY: `pe` holds room for a `CallbackFailed`; its typeinfo and destructor match.
    unsafe {
        let pe = PendingException::new(CF_SIZE);
        let e = pe.ptr();
        let uce = match uce {
            Some(u) => u,
            None => es_get_and_clear_user_code_error(es_get_thread_local()),
        };
        crate::exceptions::runtime_error_c1(e, crate::error_codes::code::CallbackFailed, CF_MESSAGE.len(), CF_MESSAGE.as_ptr());
        *(e as *mut *const u8) = VT_CALLBACK_FAILED.as_ptr().add(2).cast();
        e.add(CF_USER_CODE_ERROR).cast::<*mut u8>().write(uce);
        pe.throw(&raw const TI_CALLBACK_FAILED, callback_failed_d1)
    }
}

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
        base: WrapC { vptr: address_point(&HANDLE_VTABLE), cookie: WRAPC_COOKIE },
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
    wrap_err(|| config.config.schema.clone().map(SchemaHandle::new))
}

/// `void realm_config_set_schema(realm_config_t*, const realm_schema_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_config_set_schema(config: &mut ConfigHandle, schema: Option<&SchemaHandle>) {
    config.config.schema = schema.map(|handle| handle.schema().clone());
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
///
/// # Safety
/// `scheduler` must be a `realm_scheduler_t`.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_config_set_scheduler(config: &mut ConfigHandle, scheduler: *const u8) {
    // SAFETY: the `shared_ptr` of the handle comes after its `WrapC`.
    let scheduler = unsafe { &*scheduler.add(size_of::<WrapC>()).cast::<SharedPtr>() };
    config.config.scheduler = scheduler.clone();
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
    fn call(&self, old_realm: &SharedPtr, realm: &SharedPtr, schema: &Schema) {
        let (old_realm, realm) = (RealmHandle::new(old_realm.clone()), RealmHandle::new(realm.clone()));
        // SAFETY: the handle does not leave this function.
        let schema = unsafe { SchemaHandle::borrowed(schema) };
        // SAFETY: the user gave the function for this `userdata`.
        if !unsafe { (self.function)(self.userdata, &old_realm, &realm, &schema) } {
            // SAFETY: there is no error to pass.
            unsafe { throw_callback_failed(None) }
        }
    }
}

impl Callback<InitializationFn> {
    fn call(&self, realm: &SharedPtr) {
        // SAFETY: the user gave the function for this `userdata`.
        if !unsafe { (self.function)(self.userdata, &RealmHandle::new(realm.clone())) } {
            // SAFETY: there is no error to pass.
            unsafe { throw_callback_failed(None) }
        }
    }
}

impl Callback<ShouldCompactFn> {
    /// This cannot fail with its result, so only an error that the user registered counts.
    fn call(&self, total_bytes: usize, used_bytes: usize) -> bool {
        // SAFETY: the user gave the function for this `userdata`.
        let result = unsafe { (self.function)(self.userdata, total_bytes as u64, used_bytes as u64) };
        // SAFETY: this is the error storage of the thread.
        let error = unsafe { es_get_and_clear_user_code_error(es_get_thread_local()) };
        if !error.is_null() {
            // SAFETY: this is an error of the user.
            unsafe { throw_callback_failed(Some(error)) }
        }
        result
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
        Arc::new(move |old_realm: &SharedPtr, realm: &SharedPtr, schema: &Schema| callback.call(old_realm, realm, schema)) as _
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
        Arc::new(move |realm: &SharedPtr| callback.call(realm)) as _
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

// ---------------------------------------------------------------------------
// ~Array()
// ---------------------------------------------------------------------------
//
// Header-inline and emitted weakly by every user. config.o was its first
// archive definer in the hybrid link, so it is defined here, beside the other
// symbols this unit had to take over (see config_weak.s). `Array` has no
// members needing destruction; D0 frees the 0x70-byte object.

/// # Safety
/// As `array_d2`.
#[export_name = "_ZN5realm5ArrayD1Ev"]
pub extern "C" fn array_d1(_this: *mut u8) {}
/// # Safety
/// `this` must be a heap `Array` allocated with `operator new(sizeof(Array))`.
#[export_name = "_ZN5realm5ArrayD0Ev"]
pub unsafe extern "C" fn array_d0(this: *mut u8) {
    // SAFETY: the caller passes an `Array` of `Array_SIZE` bytes from `operator new`.
    unsafe { operator_delete(this, crate::abi::layout::Array_SIZE) }
}
#[export_name = "_ZThn56_N5realm5ArrayD1Ev"]
pub extern "C" fn array_thunk56_d1(_this: *mut u8) {}
/// # Safety
/// `this` must point at the `ArrayParent` base (+56) of a heap `Array`.
#[export_name = "_ZThn56_N5realm5ArrayD0Ev"]
pub unsafe extern "C" fn array_thunk56_d0(this: *mut u8) {
    // SAFETY: adjusting back from the `ArrayParent` subobject gives the `Array`.
    unsafe { array_d0(this.sub(crate::abi::layout::Array_ARRAYPARENT_BASE)) }
}
const _: () = assert!(crate::abi::layout::Array_ARRAYPARENT_BASE == 56);
