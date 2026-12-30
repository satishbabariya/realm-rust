//! `object-store/c_api/realm.cpp`: the functions of the C API for a realm.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, c_void, CStr};
use core::mem::MaybeUninit;
use core::ptr::{null, null_mut};
use std::rc::Rc;

use super::collection::{put, throw_tsr_mismatch};
use super::config::ConfigHandle;
use super::handle::{handle_content, Handle};
use super::handles::{realm_rs_h_wrapc_clone, RealmHandle};
use super::schema::SchemaHandle;
use super::wrap_err;
use crate::callback_registry::Notify;
use crate::catch::{catch, ExceptionPtr, StdException};
use crate::cxx::{noexcept, with_string};
use crate::error_codes::code;
use crate::group::Group;
use crate::object_store::binding_context::BindingContext;
use crate::object_store::object_store::find_table;
use crate::object_store::schema::Schema;
use crate::object_store::shared_realm::{self as R, writes as W, OptVersionId, RealmConfig};
use crate::object_store::thread_safe_reference::{tsr_c1_move, ThreadSafeReference};
use crate::shared_ptr::{SharedPtr, WeakPtr};
use crate::throw::{throw, Class};

extern "C" {
    #[link_name = "_ZTI27realm_thread_safe_reference"]
    static TI_TSR: u8;
    #[link_name = "_ZTIN12shared_realm21thread_safe_referenceE"]
    static TI_REALM_TSR: u8;

    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
}

extern "C-unwind" {
    #[link_name = "_ZSt19__throw_logic_errorPKc"]
    fn throw_logic_error(what: *const u8) -> !;
}

/// `REALM_ASSERT_RELEASE(n == sizeof(SharedRealm))` lines in realm.cpp.
const LINE_FROM_NATIVE: i64 = 109;
const LINE_GET_NATIVE: i64 = 116;
const REALM_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/realm.cpp\0");
const NATIVE_SIZE_ASSERT: &[u8] = b"Assertion failed: n == sizeof(SharedRealm)\0";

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
        unsafe { (self.function)(self.userdata) } // Throws
    }
}

impl UserCallback<SchemaChangeFn> {
    fn call(&self, schema: &Schema) {
        // SAFETY: the handle does not leave this function, and the user gave the function together with the data.
        unsafe { (self.function)(self.userdata, &SchemaHandle::borrowed(schema)) } // Throws
    }
}

impl UserCallback<CommitFn> {
    fn call(&self, error: &ExceptionPtr) {
        // SAFETY: the user gave the function together with the data.
        let call = |message: Option<&CStr>| unsafe {
            (self.function)(self.userdata, message.is_some(), message.map_or(null(), CStr::as_ptr)) // Throws
        };
        if error.is_null() {
            call(None);
        } else {
            catch::<StdException>(|| error.rethrow(), |exception| call(Some(exception.what())));
        }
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
    realm: WeakPtr,
    kind: CallbackKind,
    token: u64,
}

/// A handle of a [`CallbackToken`].
type CallbackTokenHandle = Handle<CallbackToken>;

handle_content!(CallbackToken, b"20realm_callback_token\0", realm_rs_h_wrapc_clone);

impl CallbackToken {
    fn new_handle(realm: &RealmHandle, kind: CallbackKind, token: u64) -> Box<CallbackTokenHandle> {
        Box::new(Handle::new(CallbackToken { realm: WeakPtr::new(realm.shared()), kind, token }))
    }
}

impl Drop for CallbackToken {
    fn drop(&mut self) {
        let Some(realm) = self.realm.lock() else { return };
        // SAFETY: this is a realm. A closed one has no callbacks.
        let Some(context) = (unsafe { R::binding_context(realm.get()) }) else { return };
        match self.kind {
            CallbackKind::RealmChanged => context.realm_changed.remove(self.token),
            CallbackKind::Refreshed => context.refreshed.remove(self.token),
            CallbackKind::SchemaChanged => context.schema_changed.remove(self.token),
        }
    }
}

/// The callbacks of a realm, to add one.
fn callbacks(realm: &RealmHandle) -> Rc<BindingContext> {
    // SAFETY: the handle has a realm.
    unsafe { R::binding_context_or_new(realm.get()) }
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
    let token = callbacks(realm).realm_changed.add(Rc::new(move || callback.call()));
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
    let token = callbacks(realm).schema_changed.add(Rc::new(move |schema: &Schema| callback.call(schema)));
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
    // SAFETY: the handle has a realm.
    let (is_frozen, latest, current) =
        unsafe { (R::is_frozen(realm.get()), R::latest_snapshot_version(realm.get()), current_version(realm)) };
    let latest = (!is_frozen && latest.engaged as u8 != 0).then_some(latest.value)?;
    if latest <= current?.version {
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

/// The version that the realm reads, if there is one.
fn current_version(realm: &RealmHandle) -> Option<VersionIdC> {
    let mut version = OptVersionId { version: 0, index: 0, engaged: 0 };
    // SAFETY: the handle has a realm.
    unsafe { R::current_transaction_version(&mut version, realm.get()) };
    (version.engaged as u8 != 0).then_some(VersionIdC { version: version.version, index: version.index })
}

/// `bool realm_get_version_id(const realm_t*, bool* out_found, realm_version_id_t* out_version)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_get_version_id(
    realm: &RealmHandle,
    out_found: Option<&mut MaybeUninit<bool>>,
    out_version: Option<&mut MaybeUninit<VersionIdC>>,
) -> bool {
    wrap_err(|| {
        let version = current_version(realm);
        put(out_found, version.is_some());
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
            // SAFETY: the handle has a realm.
            put(out_versions_count, unsafe { R::get_number_of_versions(realm.get()) }); // Throws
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
    wrap_err(|| {
        let mut realm = [null_mut(); 2];
        // SAFETY: the function makes a `shared_ptr` there.
        unsafe { R::get_shared_realm(&mut realm, config.config.clone()) }; // Throws
        // SAFETY: the reference is that of `realm`.
        Some(Box::new(RealmHandle::new(unsafe { SharedPtr::from_raw(realm) })))
    })
}

/// `bool realm_convert_with_config(const realm_t*, const realm_config_t*, bool merge_with_existing)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_convert_with_config(
    realm: &RealmHandle,
    config: &ConfigHandle,
    merge_with_existing: bool,
) -> bool {
    wrap_err(|| {
        // SAFETY: the handle keeps the realm alive.
        unsafe { R::convert(realm.get(), &config.config, merge_with_existing) }; // Throws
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
        let mut config = RealmConfig { path, ..RealmConfig::default() };
        if !encryption_key.data.is_null() {
            // SAFETY: same contract.
            config.encryption_key = unsafe { core::slice::from_raw_parts(encryption_key.data, encryption_key.size) }.to_vec();
        }
        // SAFETY: the handle keeps the realm alive.
        unsafe { R::convert(realm.get(), &config, merge_with_existing) }; // Throws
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
            // SAFETY: the text is a C string.
            unsafe { throw_logic_error(c"basic_string: construction from null is not valid".as_ptr().cast()) }
        }
        // SAFETY: same contract.
        let path = unsafe { CStr::from_ptr(path) }.to_bytes();
        let did_delete_realm = did_delete_realm.map_or(null_mut(), |out| &raw mut *out);
        // SAFETY: the pointers are to a string and to the output, or null.
        with_string(path, |path| unsafe { R::delete_files((&raw const *path).cast(), did_delete_realm) }); // Throws
        true
    })
}

/// `realm_t* _realm_from_native_ptr(const void* pshared_ptr, size_t n)`
#[no_mangle]
pub(crate) extern "C-unwind" fn _realm_from_native_ptr(pshared_ptr: &SharedPtr, n: usize) -> Box<RealmHandle> {
    check_native_size(n, LINE_FROM_NATIVE);
    Box::new(RealmHandle::new(pshared_ptr.clone()))
}

/// `void _realm_get_native_ptr(const realm_t*, void* pshared_ptr, size_t n)`
#[no_mangle]
pub(crate) extern "C-unwind" fn _realm_get_native_ptr(realm: &RealmHandle, pshared_ptr: &mut SharedPtr, n: usize) {
    check_native_size(n, LINE_GET_NATIVE);
    pshared_ptr.clone_from(realm.shared());
}

/// `REALM_ASSERT_RELEASE(n == sizeof(SharedRealm))`
fn check_native_size(n: usize, line: i64) {
    if n != size_of::<SharedPtr>() {
        let mut values = [0usize; 2];
        // SAFETY: the texts are C strings, and there are no values to print.
        unsafe {
            crate::terminate::terminate(NATIVE_SIZE_ASSERT.as_ptr(), REALM_CPP.as_ptr(), line, (&raw mut values).cast())
        }
    }
}

// ---------------------------------------------------------------------------
// Transactions
// ---------------------------------------------------------------------------

/// `bool realm_is_closed(realm_t*)`
#[no_mangle]
pub(crate) extern "C" fn realm_is_closed(realm: &RealmHandle) -> bool {
    // SAFETY: the handle has a realm.
    unsafe { R::is_closed(realm.get()) }
}

/// `bool realm_is_writable(const realm_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_is_writable(realm: &RealmHandle) -> bool {
    // SAFETY: the handle has a realm.
    unsafe { R::is_in_transaction(realm.get()) || R::is_in_async_transaction(realm.get()) }
}

macro_rules! realm_call {
    ($($(#[$doc:meta])* $name:ident => $f:path;)*) => {$(
        $(#[$doc])*
        #[no_mangle]
        pub(crate) extern "C-unwind" fn $name(realm: &RealmHandle) -> bool {
            wrap_err(|| {
                // SAFETY: the handle has a realm.
                unsafe { $f(realm.get()) }; // Throws
                true
            })
        }
    )*};
}

realm_call! {
    /// `bool realm_close(realm_t*)`
    realm_close => R::close;
    /// `bool realm_begin_read(realm_t*)`
    realm_begin_read => R::read_group;
    /// `bool realm_begin_write(realm_t*)`
    realm_begin_write => W::begin_transaction;
    /// `bool realm_commit(realm_t*)`
    realm_commit => W::commit_transaction;
    /// `bool realm_rollback(realm_t*)`
    realm_rollback => W::cancel_transaction;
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
        // SAFETY: the handle has a realm.
        let id = unsafe { W::async_begin_transaction(realm.get(), Box::new(move || callback.call()), notify_only) }; // Throws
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
        let when_completed = Box::new(move |error: &ExceptionPtr| callback.call(error));
        // SAFETY: the handle has a realm.
        let id = unsafe { W::async_commit_transaction(realm.get(), when_completed, allow_grouping) }; // Throws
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
        // SAFETY: the handle has a realm.
        put(cancelled, unsafe { W::async_cancel_transaction(realm.get(), token) }); // Throws
        true
    })
}

/// `bool realm_refresh(realm_t*, bool* did_refresh)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_refresh(realm: &RealmHandle, did_refresh: Option<&mut MaybeUninit<bool>>) -> bool {
    wrap_err(|| {
        // SAFETY: the handle has a realm.
        put(did_refresh, unsafe { W::refresh(realm.get()) }); // Throws
        true
    })
}

/// `realm_t* realm_freeze(const realm_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_freeze(live_realm: &RealmHandle) -> Option<Box<RealmHandle>> {
    wrap_err(|| {
        let mut realm = [null_mut(); 2];
        // SAFETY: the handle keeps the realm alive, and the function makes a `shared_ptr` there.
        unsafe { R::freeze(&mut realm, live_realm.get()) }; // Throws
        // SAFETY: the reference is that of `realm`.
        Some(Box::new(RealmHandle::new(unsafe { SharedPtr::from_raw(realm) })))
    })
}

/// `bool realm_compact(realm_t*, bool* did_compact)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_compact(realm: &RealmHandle, did_compact: Option<&mut MaybeUninit<bool>>) -> bool {
    wrap_err(|| {
        // SAFETY: the handle has a realm.
        put(did_compact, unsafe { R::compact(realm.get()) }); // Throws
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
        // SAFETY: the handle has a realm.
        let group = unsafe { Group::at(R::read_group(realm.get())) }; // Throws
        if let Some(table) = find_table(group, name) {
            // SAFETY: as above.
            if unsafe { R::schema_of(realm.get()) }.find(name).is_some() {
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
///
/// # Safety
/// `reference` must be null or a `realm_thread_safe_reference_t`, and `scheduler` null or a `realm_scheduler_t`.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_from_thread_safe_reference(
    reference: *mut u8,
    scheduler: *const u8,
) -> Option<Box<RealmHandle>> {
    wrap_err(|| {
        // SAFETY: same contract. The class has virtual functions.
        let reference = if reference.is_null() { null_mut() } else { unsafe { __dynamic_cast(reference, &TI_TSR, &TI_REALM_TSR, 0) } };
        if reference.is_null() {
            throw_tsr_mismatch() // Throws
        }
        // SAFETY: same contract. Both classes have their value after the `WrapC`. The reference is moved out, and the
        // result has its own reference to the realm.
        let realm = unsafe {
            let mut scheduler =
                if scheduler.is_null() { SharedPtr::null() } else { (*scheduler.add(0x10).cast::<SharedPtr>()).clone() };
            let mut moved = MaybeUninit::uninit();
            tsr_c1_move(&mut moved, &mut *reference.add(0x10).cast());
            let mut moved: ThreadSafeReference = moved.assume_init();
            let mut realm = [null_mut(); 2];
            R::get_shared_realm_tsr(&mut realm, (&raw mut moved).cast(), &mut scheduler.0); // Throws
            SharedPtr::from_raw(realm)
        };
        Some(Box::new(RealmHandle::new(realm)))
    })
}
