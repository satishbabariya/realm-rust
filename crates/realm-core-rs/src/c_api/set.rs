//! `object-store/c_api/set.cpp`: the `realm_set_*` entry points.
//!
//! An output argument can be null, except where the C++ function writes it without a check.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::MaybeUninit;

use super::collection::{from_reference, put, resolve_in, size, CollectionHandle};
use super::conversion::{check_value_assignable, from_capi, to_capi, RealmValue};
use super::handles::{RealmHandle, WrapC};
use super::wrap_err;
use crate::catch::{catch, catchable};
use crate::object_store::collection::Set;
use crate::terminate::terminate;
use crate::types::Mixed;

/// `realm_set_t`
type SetHandle = CollectionHandle<Set>;

const SET_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/set.cpp\0");

catchable! {
    /// `realm::NotNullable`
    struct NotNullable => realm_rs_capi_set_catch_not_nullable, "_ZTIN5realm11NotNullableE"
}
catchable! {
    /// `realm::PropertyTypeMismatch`
    struct PropertyTypeMismatch => realm_rs_capi_set_catch_type_mismatch, "_ZTIN5realm20PropertyTypeMismatchE"
}

/// Whether the set can have this value.
fn can_have(set: &Set, value: &Mixed) -> bool {
    let mut mismatch = false;
    let null = catch::<NotNullable>(
        || mismatch = catch::<PropertyTypeMismatch>(|| check_value_assignable(set, value), |_| ()),
        |_| (),
    ); // Throws
    !(null || mismatch)
}

/// `bool realm_set_size(const realm_set_t*, size_t* out_size)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_set_size(set: &SetHandle, out_size: Option<&mut MaybeUninit<usize>>) -> bool {
    size(&set.value, out_size)
}

/// `bool realm_set_get_property(const realm_set_t*, realm_property_info_t*)`:
/// `REALM_TERMINATE("Not implemented yet")`.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_set_get_property(_set: *const u8, _out: *mut u8) -> bool {
    // SAFETY: both strings end with a NUL, and there are no values.
    unsafe { terminate(c"Not implemented yet".as_ptr().cast(), SET_CPP.as_ptr(), 19, &mut [0; 2]) }
}

/// `bool realm_set_get(const realm_set_t*, size_t index, realm_value_t* out_value)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_set_get(
    set: &SetHandle,
    index: usize,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
) -> bool {
    wrap_err(|| {
        set.value.verify_attached(); // Throws
        let value = set.value.get_any(index); // Throws
        if let Some(out) = out_value {
            out.write(to_capi(&value));
        }
        true
    })
}

/// `bool realm_set_find(const realm_set_t*, realm_value_t, size_t* out_index, bool* out_found)`:
/// a value that the set cannot have is not found.
///
/// # Safety
/// The data of a string or binary in `value` must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_set_find(
    set: &SetHandle,
    value: RealmValue,
    out_index: Option<&mut MaybeUninit<usize>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    wrap_err(|| {
        set.value.verify_attached(); // Throws
        // SAFETY: same contract.
        let value = unsafe { from_capi(value) };
        if !can_have(&set.value, &value) {
            put(out_index, usize::MAX);
            put(out_found, false);
            return true;
        }
        // SAFETY: same contract.
        let index = unsafe { set.value.find_any(value) }; // Throws
        put(out_index, index);
        if let Some(found) = out_found {
            found.write(index < set.value.len()); // Throws
        }
        true
    })
}

/// `bool realm_set_insert(realm_set_t*, realm_value_t, size_t* out_index, bool* out_inserted)`
///
/// # Safety
/// The data of a string or binary in `value` must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_set_insert(
    set: &SetHandle,
    value: RealmValue,
    out_index: Option<&mut MaybeUninit<usize>>,
    out_inserted: Option<&mut MaybeUninit<bool>>,
) -> bool {
    // SAFETY: same contract.
    wrap_err(|| unsafe {
        let value = from_capi(value);
        check_value_assignable(&set.value, &value); // Throws
        let result = set.value.insert_any(value); // Throws
        put(out_index, result.ndx);
        put(out_inserted, result.ok);
        true
    })
}

/// `bool realm_set_erase(realm_set_t*, realm_value_t, bool* out_erased)`
///
/// # Safety
/// The data of a string or binary in `value` must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_set_erase(
    set: &SetHandle,
    value: RealmValue,
    out_erased: Option<&mut MaybeUninit<bool>>,
) -> bool {
    // SAFETY: same contract.
    wrap_err(|| unsafe {
        let value = from_capi(value);
        put(out_erased, can_have(&set.value, &value) && set.value.remove_any(value).ok); // Throws
        true
    })
}

/// `bool realm_set_clear(realm_set_t*)`: `Set::remove_all()`.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_set_clear(set: &SetHandle) -> bool {
    wrap_err(|| {
        set.value.remove_all(); // Throws
        true
    })
}

/// `bool realm_set_remove_all(realm_set_t*)`: `Set::delete_all()`.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_set_remove_all(set: &SetHandle) -> bool {
    wrap_err(|| {
        set.value.delete_all(); // Throws
        true
    })
}

/// `realm_set_t* realm_set_from_thread_safe_reference(const realm_t*, realm_thread_safe_reference_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_set_from_thread_safe_reference(
    realm: &RealmHandle,
    reference: Option<&WrapC>,
) -> Option<Box<SetHandle>> {
    from_reference(realm, reference)
}

/// `bool realm_set_resolve_in(const realm_set_t*, const realm_t*, realm_set_t** resolved)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_set_resolve_in(
    from_set: &SetHandle,
    target_realm: &RealmHandle,
    resolved: &mut MaybeUninit<Option<Box<SetHandle>>>,
) -> bool {
    resolve_in(from_set, target_realm, resolved)
}

/// `bool realm_set_is_valid(const realm_set_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_set_is_valid(set: Option<&SetHandle>) -> bool {
    set.is_some_and(|set| set.value.is_valid())
}
