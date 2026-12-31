//! `object-store/c_api/realm.cpp`: the functions of the C API for a realm.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, c_void, CStr};
use core::mem::MaybeUninit;
use core::ptr::null;
use std::rc::Rc;
use std::sync::Arc;

use super::collection::{put, throw_tsr_mismatch};
use super::config::ConfigHandle;
use super::handle::{AnyHandle, Content, Handle};
use super::handles::RealmHandle;
use super::scheduler::SchedulerHandle;
use super::schema::{SchemaHandle, SchemaSource};
use super::{user_code, wrap_err};
use crate::callback_registry::Notify;
use crate::error::{noexcept, Error, OrThrow};
use crate::error_codes::code;
use crate::object_store::binding_context::BindingContext;
use crate::object_store::object_store::find_table;
use crate::object_store::schema::Schema;
use crate::object_store::shared_database::{
    delete_files, Database, DatabaseConfig, DatabaseRef, VersionId, WeakDatabaseRef,
};
use crate::object_store::thread_safe_reference::DatabaseReference;
use crate::throw::{throw, throw_foreign, Class};
use super::shared_ptr::SharedPtr;

/// `REALM_ASSERT_RELEASE(n == sizeof(SharedRealm))` lines in realm.cpp.
const LINE_FROM_NATIVE: i64 = 109;
const LINE_GET_NATIVE: i64 = 116;
const REALM_CPP: &str = cpp_file!("/object-store/c_api/realm.cpp");
const NATIVE_SIZE_ASSERT: &core::ffi::CStr = c"Assertion failed: n == sizeof(SharedRealm)";

// ---------------------------------------------------------------------------
// The callbacks
// ---------------------------------------------------------------------------

/// `realm_free_userdata_func_t`
type FreeFn = unsafe extern "C-unwind" fn(*mut c_void);
/// `realm_async_begin_write_func_t`, `realm_on_realm_change_func_t` or `realm_on_realm_refresh_func_t`
type NotifyFn = unsafe extern "C-unwind" fn(*mut c_void);
/// `realm_async_commit_func_t`
type CommitFn = unsafe extern "C-unwind" fn(*mut c_void, bool, *const c_char);
/// `realm_on_schema_change_func_t`
type SchemaChangeFn = unsafe extern "C-unwind" fn(*mut c_void, &SchemaHandle);

/// A function of the user with its data, which is freed when this is dropped.
struct UserCallback<F> {
    function: F,
    userdata: *mut c_void,
    free: Option<FreeFn>,
}

impl<F> Drop for UserCallback<F> {
    fn drop(&mut self) {
        if let Some(free) = self.free.filter(|_| !self.userdata.is_null()) {
            // SAFETY: the user gave the function to free this data. It is called once.
            noexcept(|| unsafe { free(self.userdata) });
        }
    }
}

impl UserCallback<NotifyFn> {
    fn call(&self) {
        // SAFETY: the user gave the function together with the data.
        user_code::call(|| unsafe { (self.function)(self.userdata) }) // Throws
    }
}

impl UserCallback<SchemaChangeFn> {
    fn call(&self, schema: &Arc<Schema>) {
        let schema = SchemaHandle::new(SchemaSource::Owned(schema.clone()));
        // SAFETY: the user gave the function together with the data.
        user_code::call(|| unsafe { (self.function)(self.userdata, &schema) }) // Throws
    }
}

impl UserCallback<CommitFn> {
    fn call(&self, error: Option<&Error>) {
        let message = error.map(|error| [error.what(), b"\0"].concat());
        let text = message.as_ref().map_or(null(), |message| message.as_ptr().cast());
        // SAFETY: the user gave the function together with the data.
        user_code::call(|| unsafe { (self.function)(self.userdata, error.is_some(), text) }) // Throws
    }
}

/// Which callbacks of a realm a [`CallbackToken`] belongs to.
#[derive(Clone, Copy)]
enum CallbackKind {
    RealmChanged,
    Refreshed,
    SchemaChanged,
}

/// `realm_callback_token_t` or `realm_refresh_callback_token_t`: removes the callback when it is dropped.
pub(crate) struct CallbackToken {
    realm: WeakDatabaseRef,
    kind: CallbackKind,
    token: u64,
}

/// A handle of a [`CallbackToken`].
type CallbackTokenHandle = Handle<CallbackToken>;

impl Content for CallbackToken {}

impl CallbackToken {
    fn new_handle(realm: &RealmHandle, kind: CallbackKind, token: u64) -> Box<CallbackTokenHandle> {
        Handle::new(CallbackToken { realm: realm.database().downgrade(), kind, token })
    }
}

impl Drop for CallbackToken {
    fn drop(&mut self) {
        // A closed realm has no callbacks.
        let Some(context) = self.realm.upgrade().and_then(|realm| realm.binding_context()) else { return };
        match self.kind {
            CallbackKind::RealmChanged => context.database_changed.remove(self.token),
            CallbackKind::Refreshed => context.refreshed.remove(self.token),
            CallbackKind::SchemaChanged => context.schema_changed.remove(self.token),
        }
    }
}

/// The callbacks of a realm, to add one.
fn callbacks(realm: &RealmHandle) -> Rc<BindingContext> {
    realm.database().binding_context_or_new()
}

/// `realm_callback_token_t* realm_add_realm_changed_callback(realm_t*, realm_on_realm_change_func_t, realm_userdata_t, realm_free_userdata_func_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_add_realm_changed_callback(
    realm: &RealmHandle,
    function: NotifyFn,
    userdata: *mut c_void,
    free: Option<FreeFn>,
) -> Box<CallbackTokenHandle> {
    let callback = UserCallback { function, userdata, free };
    let token = callbacks(realm).database_changed.add(Rc::new(move || callback.call()));
    CallbackToken::new_handle(realm, CallbackKind::RealmChanged, token)
}

/// `realm_callback_token_t* realm_add_schema_changed_callback(realm_t*, realm_on_schema_change_func_t, realm_userdata_t, realm_free_userdata_func_t)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_add_schema_changed_callback(
    realm: &RealmHandle,
    function: SchemaChangeFn,
    userdata: *mut c_void,
    free: Option<FreeFn>,
) -> Box<CallbackTokenHandle> {
    let callback = UserCallback { function, userdata, free };
    let token = callbacks(realm).schema_changed.add(Rc::new(move |schema: &Arc<Schema>| callback.call(schema)));
    CallbackToken::new_handle(realm, CallbackKind::SchemaChanged, token)
}

/// `realm_refresh_callback_token_t* realm_add_realm_refresh_callback(realm_t*, realm_on_realm_refresh_func_t, realm_userdata_t, realm_free_userdata_func_t)`:
/// null if the realm is frozen, or if there is no later version to wait for.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_add_realm_refresh_callback(
    realm: &RealmHandle,
    function: NotifyFn,
    userdata: *mut c_void,
    free: Option<FreeFn>,
) -> Option<Box<CallbackTokenHandle>> {
    let callback = UserCallback { function, userdata, free };
    let realm_ref = realm.database();
    let latest = realm_ref.latest_snapshot_version().filter(|_| !realm_ref.is_frozen())?;
    if latest <= realm_ref.current_transaction_version()?.version {
        return None;
    }
    let callback: Notify = Rc::new(move || callback.call());
    let token = callbacks(realm).refreshed.add((latest, callback));
    Some(CallbackToken::new_handle(realm, CallbackKind::Refreshed, token))
}

// ---------------------------------------------------------------------------
// The versions
// ---------------------------------------------------------------------------

/// `realm_version_id_t`.
#[repr(C)]
#[derive(Default)]
pub(crate) struct VersionIdC {
    version: u64,
    index: u64,
}

/// `bool realm_get_version_id(const realm_t*, bool* out_found, realm_version_id_t* out_version)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_version_id(
    realm: &RealmHandle,
    out_found: Option<&mut MaybeUninit<bool>>,
    out_version: Option<&mut MaybeUninit<VersionIdC>>,
) -> bool {
    wrap_err(|| {
        let version = realm.database().current_transaction_version();
        put(out_found, version.is_some());
        let version = version.map(|VersionId { version, index }| VersionIdC { version, index });
        put(out_version, version.unwrap_or_default());
        true
    })
}

/// `bool realm_get_num_versions(const realm_t*, uint64_t* out_versions_count)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_num_versions(
    realm: &RealmHandle,
    out_versions_count: Option<&mut MaybeUninit<u64>>,
) -> bool {
    wrap_err(|| {
        if out_versions_count.is_some() {
            put(out_versions_count, realm.database().get_number_of_versions()); // Throws
        }
        true
    })
}

/// `const char* realm_get_library_version()`: `REALM_VERSION_STRING`.
#[no_mangle]
pub extern "C" fn realm_get_library_version() -> *const c_char {
    c"14.14.0".as_ptr()
}

/// `void realm_get_library_version_numbers(int*, int*, int*, const char**)`
#[no_mangle]
pub extern "C" fn realm_get_library_version_numbers(
    out_major: &mut MaybeUninit<i32>,
    out_minor: &mut MaybeUninit<i32>,
    out_patch: &mut MaybeUninit<i32>,
    out_extra: &mut MaybeUninit<*const c_char>,
) {
    out_major.write(14);
    out_minor.write(14);
    out_patch.write(0);
    out_extra.write(c"".as_ptr());
}

// ---------------------------------------------------------------------------
// Opening, converting and deleting
// ---------------------------------------------------------------------------

/// `realm_t* realm_open(const realm_config_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_open(config: &ConfigHandle) -> Option<Box<RealmHandle>> {
    wrap_err(|| Some(Handle::new(Database::open(config.config.clone()).or_throw())))
}

/// `bool realm_convert_with_config(const realm_t*, const realm_config_t*, bool merge_with_existing)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_convert_with_config(
    realm: &RealmHandle,
    config: &ConfigHandle,
    merge_with_existing: bool,
) -> bool {
    wrap_err(|| {
        realm.database().clone().convert(&config.config, merge_with_existing).or_throw(); // Throws
        true
    })
}

/// `realm_binary_t`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BinaryC {
    data: *const u8,
    size: usize,
}

/// `bool realm_convert_with_path(const realm_t*, const char* path, realm_binary_t encryption_key, bool merge_with_existing)`
///
/// # Safety
/// `path` must be a C string, and `encryption_key` must have its size, or be null.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_convert_with_path(
    realm: &RealmHandle,
    path: *const c_char,
    encryption_key: BinaryC,
    merge_with_existing: bool,
) -> bool {
    wrap_err(|| {
        // SAFETY: same contract.
        let path = unsafe { CStr::from_ptr(path) }.to_bytes().into();
        let mut config = DatabaseConfig { path, ..DatabaseConfig::default() };
        if !encryption_key.data.is_null() {
            // SAFETY: same contract.
            config.encryption_key = unsafe { core::slice::from_raw_parts(encryption_key.data, encryption_key.size) }.to_vec();
        }
        realm.database().clone().convert(&config, merge_with_existing).or_throw(); // Throws
        true
    })
}

/// `bool realm_delete_files(const char* realm_file_path, bool* did_delete_realm)`
///
/// # Safety
/// `path` must be null, which is an error, or a C string.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_delete_files(path: *const c_char, did_delete_realm: Option<&mut bool>) -> bool {
    wrap_err(|| {
        if path.is_null() {
            throw_foreign(Class::StdLogicError, b"basic_string: construction from null is not valid")
        }
        // SAFETY: same contract.
        delete_files(unsafe { CStr::from_ptr(path) }.to_bytes(), did_delete_realm).or_throw();
        true
    })
}

/// `realm_t* _realm_from_native_ptr(const void* pshared_ptr, size_t n)`
#[no_mangle]
pub(crate) extern "C-unwind" fn _realm_from_native_ptr(
    pshared_ptr: &SharedPtr<DatabaseRef>,
    n: usize,
) -> Box<RealmHandle> {
    check_native_size(n, LINE_FROM_NATIVE);
    Handle::new(pshared_ptr.get().clone())
}

/// `void _realm_get_native_ptr(const realm_t*, void* pshared_ptr, size_t n)`: a `std::shared_ptr` that keeps the realm open. C++
/// can't use the object in it.
#[no_mangle]
pub(crate) extern "C-unwind" fn _realm_get_native_ptr(realm: &RealmHandle, pshared_ptr: &mut [*mut u8; 2], n: usize) {
    check_native_size(n, LINE_GET_NATIVE);
    SharedPtr::new(realm.database().clone()).assign_to(pshared_ptr);
}

/// `REALM_ASSERT_RELEASE(n == sizeof(SharedRealm))`
fn check_native_size(n: usize, line: i64) {
    if n != size_of::<SharedPtr<DatabaseRef>>() {
        crate::terminate::terminate(NATIVE_SIZE_ASSERT, REALM_CPP, line)
    }
}

// ---------------------------------------------------------------------------
// Transactions
// ---------------------------------------------------------------------------

/// `bool realm_is_closed(realm_t*)`
#[no_mangle]
pub(crate) extern "C" fn realm_is_closed(realm: &RealmHandle) -> bool {
    realm.database().is_closed()
}

/// `bool realm_is_writable(const realm_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_is_writable(realm: &RealmHandle) -> bool {
    realm.database().is_in_transaction() || realm.database().is_in_async_transaction()
}

macro_rules! realm_call {
    ($($(#[$doc:meta])* $name:ident => $method:ident;)*) => {$(
        $(#[$doc])*
        #[no_mangle]
        pub(crate) extern "C-unwind" fn $name(realm: &RealmHandle) -> bool {
            wrap_err(|| {
                // The user can release the handle in a callback.
                realm.database().clone().$method(); // Throws
                true
            })
        }
    )*};
}

realm_call! {
    /// `bool realm_close(realm_t*)`
    realm_close => close;
    /// `bool realm_begin_read(realm_t*)`
    realm_begin_read => transaction;
    /// `bool realm_rollback(realm_t*)`
    realm_rollback => cancel_transaction;
}

/// `bool realm_begin_write(realm_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_begin_write(realm: &RealmHandle) -> bool {
    wrap_err(|| {
        realm.database().clone().begin_transaction().or_throw(); // Throws
        true
    })
}

/// `bool realm_commit(realm_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_commit(realm: &RealmHandle) -> bool {
    wrap_err(|| {
        realm.database().clone().commit_transaction().or_throw(); // Throws
        true
    })
}

/// `bool realm_async_begin_write(realm_t*, realm_async_begin_write_func_t, realm_userdata_t, realm_free_userdata_func_t, bool notify_only, unsigned* transaction_id)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_async_begin_write(
    realm: &RealmHandle,
    function: NotifyFn,
    userdata: *mut c_void,
    free: Option<FreeFn>,
    notify_only: bool,
    transaction_id: Option<&mut MaybeUninit<u32>>,
) -> bool {
    let callback = UserCallback { function, userdata, free };
    wrap_err(|| {
        let id = realm.database().clone().async_begin_transaction(Box::new(move || callback.call()), notify_only); // Throws
        put(transaction_id, id);
        true
    })
}

/// `bool realm_async_commit(realm_t*, realm_async_commit_func_t, realm_userdata_t, realm_free_userdata_func_t, bool allow_grouping, unsigned* transaction_id)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_async_commit(
    realm: &RealmHandle,
    function: CommitFn,
    userdata: *mut c_void,
    free: Option<FreeFn>,
    allow_grouping: bool,
    transaction_id: Option<&mut MaybeUninit<u32>>,
) -> bool {
    let callback = UserCallback { function, userdata, free };
    wrap_err(|| {
        let when_completed = Box::new(move |error: Option<&Error>| callback.call(error));
        let id = realm.database().clone().async_commit_transaction(when_completed, allow_grouping); // Throws
        put(transaction_id, id);
        true
    })
}

/// `bool realm_async_cancel(realm_t*, unsigned int token, bool* cancelled)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_async_cancel(
    realm: &RealmHandle,
    token: u32,
    cancelled: Option<&mut MaybeUninit<bool>>,
) -> bool {
    wrap_err(|| {
        put(cancelled, realm.database().clone().async_cancel_transaction(token)); // Throws
        true
    })
}

/// `bool realm_refresh(realm_t*, bool* did_refresh)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_refresh(realm: &RealmHandle, did_refresh: Option<&mut MaybeUninit<bool>>) -> bool {
    wrap_err(|| {
        put(did_refresh, realm.database().clone().refresh().or_throw()); // Throws
        true
    })
}

/// `realm_t* realm_freeze(const realm_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_freeze(live_realm: &RealmHandle) -> Option<Box<RealmHandle>> {
    wrap_err(|| Some(Handle::new(live_realm.database().freeze().or_throw()))) // Throws
}

/// `bool realm_compact(realm_t*, bool* did_compact)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_compact(realm: &RealmHandle, did_compact: Option<&mut MaybeUninit<bool>>) -> bool {
    wrap_err(|| {
        put(did_compact, realm.database().clone().compact().or_throw()); // Throws
        true
    })
}

/// `bool realm_remove_table(realm_t*, const char* table_name, bool* table_deleted)`: a table that is part of the schema
/// cannot be removed.
///
/// # Safety
/// `table_name` must be null or a C string.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_remove_table(
    realm: &RealmHandle,
    table_name: *const c_char,
    table_deleted: Option<&mut bool>,
) -> bool {
    let mut is_deleted = false;
    let result = wrap_err(|| {
        // SAFETY: same contract.
        let name = if table_name.is_null() { &[][..] } else { unsafe { CStr::from_ptr(table_name) }.to_bytes() };
        let transaction = realm.database().transaction(); // Throws
        let group = transaction.group();
        if let Some(table) = find_table(group, name) {
            if realm.database().schema().find(name).is_some() {
                let message = b"Attempt to remove a table that is currently part of the schema";
                throw(Class::LogicError, code::InvalidSchemaChange, message);
            }
            group.remove_table(table.key()); // Throws
            is_deleted = true;
        }
        true
    });
    if let Some(table_deleted) = table_deleted {
        *table_deleted = is_deleted;
    }
    result
}

/// `realm_t* realm_from_thread_safe_reference(realm_thread_safe_reference_t*, realm_scheduler_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_from_thread_safe_reference(
    reference: Option<AnyHandle>,
    scheduler: Option<&SchedulerHandle>,
) -> Option<Box<RealmHandle>> {
    wrap_err(|| {
        let reference: Option<&DatabaseReference> = reference.and_then(AnyHandle::get);
        // The first call takes the realm out of the reference.
        let realm = reference.and_then(DatabaseReference::take).unwrap_or_else(|| throw_tsr_mismatch());
        let realm = Database::bind_to_thread(realm, scheduler.map(|scheduler| scheduler.value.clone())).or_throw();
        Some(Handle::new(realm))
    })
}
