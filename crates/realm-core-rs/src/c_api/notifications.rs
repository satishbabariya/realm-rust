//! `object-store/c_api/notifications.cpp`: key path arrays, callbacks for changes, and the functions that read what a
//! callback gets.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, c_void, CStr};
use core::mem::MaybeUninit;
use core::ptr::null;
use std::sync::Arc;

use super::collection::{put, CollectionHandle};
use super::conversion::{to_capi, RealmValue};
use super::handles::{
    realm_rs_h_wrapc_clone, realm_rs_h_wrapc_equals, realm_rs_h_wrapc_get_tsr, realm_rs_h_wrapc_is_frozen, RealmHandle,
    ResultsHandle, WrapC, TI_WRAPC, WRAPC_COOKIE,
};
use super::object::ObjectHandle;
use super::wrap_err;
use crate::abi::vtable::{address_point, si_class_type_info, Slot};
use crate::object_store::collection::{Dictionary, List, Set};
use crate::object_store::collection_change_builder::{CollectionChangeSet, Move};
use crate::object_store::collection_notifier::{Callback, NotificationToken};
use crate::object_store::deep_change_checker::KeyPathArray;
use crate::object_store::dictionary::DictionaryChangeSet;
use crate::object_store::index_set::{IndexSet, Range};
use crate::object_store::results::results_add_notification_callback;
use crate::object_store::shared_realm::create_key_path_array;
use crate::types::{Mixed, StringData};

// ---------------------------------------------------------------------------
// The handles
// ---------------------------------------------------------------------------

/// A handle that only this file uses. The caller has its address. `realm_release()` and the other functions for all
/// kinds of handles call its virtual functions, so it starts with a vptr as the C++ class did.
#[repr(C)]
pub(crate) struct Handle<T> {
    base: WrapC,
    value: T,
}

/// What a [`Handle`] can have.
pub(crate) trait Content: 'static {
    const VTABLE: &'static [Slot; 8];
}

impl<T: Content> Handle<T> {
    fn new(value: T) -> Self {
        Handle { base: WrapC { vptr: address_point(T::VTABLE), cookie: WRAPC_COOKIE }, value }
    }
}

/// The destructor that keeps the memory.
///
/// # Safety
/// `this` must be a handle, which is not used again.
unsafe extern "C-unwind" fn handle_drop<T>(this: *mut Handle<T>) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

extern "C-unwind" fn handle_delete<T>(this: Box<Handle<T>>) {
    drop(this);
}

extern "C-unwind" fn handle_clone<T: Content + Clone>(this: &Handle<T>) -> Box<Handle<T>> {
    Box::new(Handle::new(this.value.clone()))
}

macro_rules! handle_content {
    ($type:ty, $name:literal, $clone:expr) => {
        impl Content for $type {
            const VTABLE: &'static [Slot; 8] = {
                static TYPE_INFO: [Slot; 3] = si_class_type_info($name, &raw const TI_WRAPC);
                static VTABLE: [Slot; 8] = [
                    Slot::new(null()),
                    Slot::new((&raw const TYPE_INFO).cast()),
                    Slot::new(handle_drop::<$type> as *const u8),
                    Slot::new(handle_delete::<$type> as *const u8),
                    Slot::new($clone as *const u8),
                    Slot::new(realm_rs_h_wrapc_is_frozen as *const u8),
                    Slot::new(realm_rs_h_wrapc_equals as *const u8),
                    Slot::new(realm_rs_h_wrapc_get_tsr as *const u8),
                ];
                &VTABLE
            };
        }
    };
}

/// The changes of one object. The deletions have an element if it was deleted.
#[derive(Clone)]
pub(crate) struct ObjectChangeSet(CollectionChangeSet);

/// `realm_key_path_array_t`
type KeyPathHandle = Handle<KeyPathArray>;
/// `realm_notification_token_t`
type TokenHandle = Handle<NotificationToken>;
/// `realm_object_changes_t`
type ObjectChanges = Handle<ObjectChangeSet>;
/// `realm_collection_changes_t`
type CollectionChanges = Handle<CollectionChangeSet>;
/// `realm_dictionary_changes_t`
type DictionaryChanges = Handle<DictionaryChangeSet>;

handle_content!(KeyPathArray, b"20realm_key_path_array\0", realm_rs_h_wrapc_clone);
handle_content!(NotificationToken, b"24realm_notification_token\0", realm_rs_h_wrapc_clone);
handle_content!(ObjectChangeSet, b"20realm_object_changes\0", handle_clone::<ObjectChangeSet>);
handle_content!(CollectionChangeSet, b"24realm_collection_changes\0", handle_clone::<CollectionChangeSet>);
handle_content!(DictionaryChangeSet, b"24realm_dictionary_changes\0", handle_clone::<DictionaryChangeSet>);

/// `realm_key_path_array_t* realm_create_key_path_array(realm, class_key, num_key_paths, user_key_paths)`
///
/// # Safety
/// `key_paths` must be null or have this number of C strings.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_create_key_path_array(
    realm: &RealmHandle,
    class_key: u32,
    num_key_paths: usize,
    key_paths: *const *const c_char,
) -> Option<Box<KeyPathHandle>> {
    wrap_err(|| {
        let len = if key_paths.is_null() { 0 } else { num_key_paths };
        // SAFETY: same contract. The handle has a realm.
        let key_paths = unsafe {
            let key_paths: Vec<_> = (0..len).map(|i| CStr::from_ptr(*key_paths.add(i)).to_bytes()).collect();
            create_key_path_array(realm.shared().get(), class_key, &key_paths) // Throws
        };
        Some(Box::new(Handle::new(key_paths)))
    })
}

// ---------------------------------------------------------------------------
// Adding callbacks
// ---------------------------------------------------------------------------

type FreeFn = unsafe extern "C-unwind" fn(*mut c_void);
type ChangeFn<T> = unsafe extern "C-unwind" fn(*mut c_void, &Handle<T>);

/// A function of the user with its data, which is freed when this is dropped.
struct UserCallback<T> {
    userdata: *mut c_void,
    free: Option<FreeFn>,
    on_change: Option<ChangeFn<T>>,
}

// SAFETY: the function is called on the thread of the realm only. The user must expect that the data is freed on any
// thread, as in C++.
unsafe impl<T> Send for UserCallback<T> {}
// SAFETY: as above.
unsafe impl<T> Sync for UserCallback<T> {}

impl<T: Content> UserCallback<T> {
    fn call(&self, changes: impl FnOnce() -> T) {
        if let Some(on_change) = self.on_change {
            // SAFETY: the user gave the function together with the data.
            unsafe { on_change(self.userdata, &Handle::new(changes())) } // Throws
        }
    }
}

impl<T> Drop for UserCallback<T> {
    fn drop(&mut self) {
        if let Some(free) = self.free.filter(|_| !self.userdata.is_null()) {
            // SAFETY: the user gave the function to free this data. It is called once.
            unsafe { free(self.userdata) }
        }
    }
}

impl UserCallback<ObjectChangeSet> {
    fn for_object(self) -> Callback {
        Arc::new(move |changes: &CollectionChangeSet| self.call(|| ObjectChangeSet(changes.clone())))
    }
}

impl UserCallback<CollectionChangeSet> {
    fn for_collection(self) -> Callback {
        Arc::new(move |changes: &CollectionChangeSet| self.call(|| changes.clone()))
    }
}

/// Adds a callback with `add`. The key paths are moved out of their handle.
fn add_callback<T>(
    callback: UserCallback<T>,
    key_paths: Option<&mut KeyPathHandle>,
    add: impl FnOnce(UserCallback<T>, Option<KeyPathArray>) -> NotificationToken,
) -> Option<Box<TokenHandle>> {
    wrap_err(move || {
        let key_paths = key_paths.map(|handle| core::mem::take(&mut handle.value));
        Some(Box::new(Handle::new(add(callback, key_paths)))) // Throws
    })
}

macro_rules! add_notification_callback {
    ($(#[$doc:meta])* $name:ident($handle:ident: $type:ty, $changes:ty) => $add:expr) => {
        $(#[$doc])*
        #[no_mangle]
        pub(crate) extern "C-unwind" fn $name(
            $handle: &mut $type,
            userdata: *mut c_void,
            free: Option<FreeFn>,
            key_paths: Option<&mut KeyPathHandle>,
            on_change: Option<ChangeFn<$changes>>,
        ) -> Option<Box<TokenHandle>> {
            add_callback(UserCallback { userdata, free, on_change }, key_paths, $add)
        }
    };
}

add_notification_callback! {
    /// `realm_object_add_notification_callback(object, userdata, free, key_paths, on_change)`
    realm_object_add_notification_callback(object: ObjectHandle, ObjectChangeSet) =>
        |callback, key_paths| object.value.add_notification_callback(callback.for_object(), key_paths) // Throws
}
add_notification_callback! {
    /// `realm_list_add_notification_callback(list, userdata, free, key_paths, on_change)`
    realm_list_add_notification_callback(list: CollectionHandle<List>, CollectionChangeSet) =>
        |callback, key_paths| list.value.add_notification_callback(callback.for_collection(), key_paths) // Throws
}
add_notification_callback! {
    /// `realm_set_add_notification_callback(set, userdata, free, key_paths, on_change)`
    realm_set_add_notification_callback(set: CollectionHandle<Set>, CollectionChangeSet) =>
        |callback, key_paths| set.value.add_notification_callback(callback.for_collection(), key_paths) // Throws
}
add_notification_callback! {
    /// `realm_dictionary_add_notification_callback(dictionary, userdata, free, key_paths, on_change)`
    realm_dictionary_add_notification_callback(dictionary: CollectionHandle<Dictionary>, DictionaryChangeSet) =>
        |callback, key_paths| {
            let callback = move |changes| callback.call(|| changes);
            dictionary.value.add_key_based_notification_callback(callback, key_paths) // Throws
        }
}
add_notification_callback! {
    /// `realm_results_add_notification_callback(results, userdata, free, key_paths, on_change)`
    realm_results_add_notification_callback(results: ResultsHandle, CollectionChangeSet) =>
        |callback, key_paths| {
            let results = results.results.as_mut_ptr().cast();
            // SAFETY: the handle has a `Results`.
            unsafe { results_add_notification_callback(results, callback.for_collection(), key_paths) } // Throws
        }
}

// ---------------------------------------------------------------------------
// Reading the changes
// ---------------------------------------------------------------------------

/// Copies the first values to an array with room for `max`, unless that is null. The result is their number.
///
/// # Safety
/// `out` must be null or have this room.
unsafe fn copy_to<T>(out: *mut T, max: usize, values: impl Iterator<Item = T>) -> usize {
    if out.is_null() {
        return 0;
    }
    // SAFETY: `i` is less than `max`.
    values.take(max).enumerate().map(|(i, value)| unsafe { out.add(i).write(value) }).count()
}

/// `realm_object_changes_is_deleted(changes)`
#[no_mangle]
pub(crate) extern "C" fn realm_object_changes_is_deleted(changes: &ObjectChanges) -> bool {
    !changes.value.0.deletions.is_empty()
}

/// `realm_object_changes_get_num_modified_properties(changes)`
#[no_mangle]
pub(crate) extern "C" fn realm_object_changes_get_num_modified_properties(changes: &ObjectChanges) -> usize {
    changes.value.0.columns.len()
}

/// `realm_object_changes_get_modified_properties(changes, out_properties, max)`: the number of properties that were
/// written, or of all if the array is null.
///
/// # Safety
/// `out_properties` must be null or have room for `max` keys.
#[no_mangle]
pub(crate) unsafe extern "C" fn realm_object_changes_get_modified_properties(
    changes: &ObjectChanges,
    out_properties: *mut i64,
    max: usize,
) -> usize {
    let columns = &changes.value.0.columns;
    if out_properties.is_null() {
        return columns.len();
    }
    // SAFETY: same contract.
    unsafe { copy_to(out_properties, max, columns.keys().copied()) }
}

/// `realm_collection_changes_get_num_ranges(changes, ...)`
#[no_mangle]
pub(crate) extern "C" fn realm_collection_changes_get_num_ranges(
    changes: &CollectionChanges,
    out_num_deletion_ranges: Option<&mut MaybeUninit<usize>>,
    out_num_insertion_ranges: Option<&mut MaybeUninit<usize>>,
    out_num_modification_ranges: Option<&mut MaybeUninit<usize>>,
    out_num_moves: Option<&mut MaybeUninit<usize>>,
) {
    let changes = &changes.value;
    put(out_num_deletion_ranges, changes.deletions.ranges().len());
    put(out_num_insertion_ranges, changes.insertions.ranges().len());
    put(out_num_modification_ranges, changes.modifications.ranges().len());
    put(out_num_moves, changes.moves.len());
}

/// `realm_collection_changes_get_num_changes(changes, ...)`
#[no_mangle]
pub(crate) extern "C" fn realm_collection_changes_get_num_changes(
    changes: &CollectionChanges,
    out_num_deletions: Option<&mut MaybeUninit<usize>>,
    out_num_insertions: Option<&mut MaybeUninit<usize>>,
    out_num_modifications: Option<&mut MaybeUninit<usize>>,
    out_num_moves: Option<&mut MaybeUninit<usize>>,
    out_collection_was_cleared: Option<&mut MaybeUninit<bool>>,
    out_collection_was_deleted: Option<&mut MaybeUninit<bool>>,
) {
    let changes = &changes.value;
    put(out_num_deletions, changes.deletions.len());
    put(out_num_insertions, changes.insertions.len());
    put(out_num_modifications, changes.modifications.len());
    put(out_num_moves, changes.moves.len());
    put(out_collection_was_cleared, changes.collection_was_cleared);
    put(out_collection_was_deleted, changes.collection_root_was_deleted);
}

/// `realm_index_range_t` or `realm_collection_move_t`: both have `from` and `to`.
type FromTo = [usize; 2];

fn ranges(set: &IndexSet) -> impl Iterator<Item = FromTo> + '_ {
    set.ranges().iter().map(|Range { start, end }| [*start, *end])
}

fn moves(changes: &CollectionChangeSet) -> impl Iterator<Item = FromTo> + '_ {
    changes.moves.iter().map(|Move { from, to }| [*from, *to])
}

/// `realm_collection_changes_get_ranges(changes, ...)`
///
/// # Safety
/// Each array must be null or have room for its maximum.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn realm_collection_changes_get_ranges(
    changes: &CollectionChanges,
    out_deletion_ranges: *mut FromTo,
    max_deletion_ranges: usize,
    out_insertion_ranges: *mut FromTo,
    max_insertion_ranges: usize,
    out_modification_ranges: *mut FromTo,
    max_modification_ranges: usize,
    out_modification_ranges_after: *mut FromTo,
    max_modification_ranges_after: usize,
    out_moves: *mut FromTo,
    max_moves: usize,
) {
    let changes = &changes.value;
    // SAFETY: same contract.
    unsafe {
        copy_to(out_deletion_ranges, max_deletion_ranges, ranges(&changes.deletions));
        copy_to(out_insertion_ranges, max_insertion_ranges, ranges(&changes.insertions));
        copy_to(out_modification_ranges, max_modification_ranges, ranges(&changes.modifications));
        copy_to(out_modification_ranges_after, max_modification_ranges_after, ranges(&changes.modifications_new));
        copy_to(out_moves, max_moves, moves(changes));
    }
}

/// `realm_collection_changes_get_changes(changes, ...)`
///
/// # Safety
/// Each array must be null or have room for its maximum.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn realm_collection_changes_get_changes(
    changes: &CollectionChanges,
    out_deletions: *mut usize,
    max_deletions: usize,
    out_insertions: *mut usize,
    max_insertions: usize,
    out_modifications: *mut usize,
    max_modifications: usize,
    out_modifications_after: *mut usize,
    max_modifications_after: usize,
    out_moves: *mut FromTo,
    max_moves: usize,
) {
    let changes = &changes.value;
    // SAFETY: same contract.
    unsafe {
        copy_to(out_deletions, max_deletions, changes.deletions.iter());
        copy_to(out_insertions, max_insertions, changes.insertions.iter());
        copy_to(out_modifications, max_modifications, changes.modifications.iter());
        copy_to(out_modifications_after, max_modifications_after, changes.modifications_new.iter());
        copy_to(out_moves, max_moves, moves(changes));
    }
}

/// `realm_dictionary_get_changes(changes, ...)`: the number of keys of each kind.
#[no_mangle]
pub(crate) extern "C" fn realm_dictionary_get_changes(
    changes: &DictionaryChanges,
    out_deletions_size: Option<&mut MaybeUninit<usize>>,
    out_insertion_size: Option<&mut MaybeUninit<usize>>,
    out_modification_size: Option<&mut MaybeUninit<usize>>,
    out_was_deleted: Option<&mut MaybeUninit<bool>>,
) {
    let changes = &changes.value;
    put(out_deletions_size, changes.deletions.len());
    put(out_insertion_size, changes.insertions.len());
    put(out_modification_size, changes.modifications.len());
    put(out_was_deleted, changes.collection_root_was_deleted);
}

/// Copies the keys to an array with room for `size` of them, and sets that to their number. That is 0 if there is not
/// enough room for all.
///
/// # Safety
/// `out` must be null or have this room.
unsafe fn copy_keys(keys: &[Vec<u8>], out: *mut RealmValue, size: Option<&mut usize>) {
    let Some(size) = size.filter(|_| !out.is_null()) else { return };
    let keys = if *size < keys.len() { &[] } else { keys };
    let values = keys.iter().map(|key| to_capi(&Mixed::from(StringData::of(key))));
    // SAFETY: same contract.
    *size = unsafe { copy_to(out, keys.len(), values) };
}

/// `realm_dictionary_get_changed_keys(changes, ...)`. The keys are valid until the changes are released.
///
/// # Safety
/// Each array must be null or have room for its size.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn realm_dictionary_get_changed_keys(
    changes: &DictionaryChanges,
    deletion_keys: *mut RealmValue,
    deletions_size: Option<&mut usize>,
    insertion_keys: *mut RealmValue,
    insertions_size: Option<&mut usize>,
    modification_keys: *mut RealmValue,
    modifications_size: Option<&mut usize>,
    collection_was_cleared: Option<&mut MaybeUninit<bool>>,
) {
    let changes = &changes.value;
    // SAFETY: same contract.
    unsafe {
        copy_keys(&changes.deletions, deletion_keys, deletions_size);
        copy_keys(&changes.insertions, insertion_keys, insertions_size);
        copy_keys(&changes.modifications, modification_keys, modifications_size);
    }
    put(collection_was_cleared, changes.collection_was_cleared);
}
