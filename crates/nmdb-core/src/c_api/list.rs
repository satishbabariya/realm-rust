//! `object-store/c_api/list.cpp`: the `realm_list_*` entry points.
//!
//! An output argument can be null, except where the C++ function writes it without a check.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::error::OrThrow;
use core::mem::MaybeUninit;

use super::collection::{from_reference, put, resolve_in, size, CollectionHandle};
use super::conversion::{from_capi, to_capi, RealmValue};
use super::handle::{AnyHandle, Content};
use super::handles::RealmHandle;
use super::object::ObjectHandle;
use super::wrap_err;
use crate::object_store::collection::{Accessor, Dictionary, List};
use crate::object_store::values::{check_value_assignable};
use crate::path_element::PathElement;
use crate::terminate::terminate;

/// `realm_list_t`
type ListHandle = CollectionHandle<List>;
type DictionaryHandle = CollectionHandle<Dictionary>;

const LIST_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/list.cpp");

/// `bool realm_list_size(const realm_list_t*, size_t* out_size)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_size(list: &ListHandle, out_size: Option<&mut MaybeUninit<usize>>) -> bool {
    size(&list.value, out_size)
}

/// `bool realm_list_get_property(const realm_list_t*, realm_property_info_t*)`:
/// `REALM_TERMINATE("Not implemented yet.")`.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_get_property(_list: *const u8, _out: *mut u8) -> bool {
    terminate(c"Not implemented yet.", LIST_CPP, 38)
}

/// `bool realm_list_get(const realm_list_t*, size_t index, realm_value_t* out_value)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_get(
    list: &ListHandle,
    index: usize,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
) -> bool {
    wrap_err(|| {
        list.value.verify_attached(); // Throws
        let value = list.value.get_any(index).or_throw(); // Throws
        if let Some(out) = out_value {
            out.write(to_capi(&value));
        }
        true
    })
}

/// `bool realm_list_find(const realm_list_t*, const realm_value_t*, size_t* out_index, bool* out_found)`:
/// an error for a value that the list cannot have, unlike `realm_set_find`.
///
/// # Safety
/// The data of a string or binary in `value` must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_list_find(
    list: &ListHandle,
    value: &RealmValue,
    mut out_index: Option<&mut MaybeUninit<usize>>,
    mut out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    put(out_index.as_deref_mut(), usize::MAX);
    put(out_found.as_deref_mut(), false);
    wrap_err(|| {
        list.value.verify_attached(); // Throws
        // SAFETY: same contract.
        let index = unsafe {
            let value = from_capi(*value);
            check_value_assignable(&list.value, &value).or_throw(); // Throws
            list.value.find_any(value) // Throws
        };
        put(out_index, index);
        if let Some(found) = out_found {
            found.write(index < list.value.len()); // Throws
        }
        true
    })
}

/// `bool realm_list_insert(realm_list_t*, size_t index, realm_value_t)`
///
/// # Safety
/// The data of a string or binary in `value` must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_list_insert(list: &ListHandle, index: usize, value: RealmValue) -> bool {
    // SAFETY: same contract.
    wrap_err(|| unsafe {
        let value = from_capi(value);
        check_value_assignable(&list.value, &value).or_throw(); // Throws
        list.value.insert_any(index, value).or_throw(); // Throws
        true
    })
}

/// `bool realm_list_set(realm_list_t*, size_t index, realm_value_t)`
///
/// # Safety
/// The data of a string or binary in `value` must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_list_set(list: &ListHandle, index: usize, value: RealmValue) -> bool {
    // SAFETY: same contract.
    wrap_err(|| unsafe {
        let value = from_capi(value);
        check_value_assignable(&list.value, &value).or_throw(); // Throws
        list.value.set_any(index, value).or_throw(); // Throws
        true
    })
}

fn nested<T: Accessor + Content>(list: &List, index: usize) -> Option<Box<CollectionHandle<T>>> {
    Some(CollectionHandle::new(list.nested(&PathElement::index(index)))) // Throws
}

fn insert_nested<T: Accessor + Content>(list: &List, index: usize) -> Option<Box<CollectionHandle<T>>> {
    wrap_err(|| {
        list.insert_collection(&PathElement::index(index), T::KIND).or_throw(); // Throws
        nested(list, index) // Throws
    })
}

fn set_nested<T: Accessor + Content>(list: &List, index: usize) -> Option<Box<CollectionHandle<T>>> {
    wrap_err(|| {
        list.set_collection(&PathElement::index(index), T::KIND).or_throw(); // Throws
        nested(list, index) // Throws
    })
}

/// `realm_list_t* realm_list_insert_list(realm_list_t*, size_t index)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_insert_list(list: &ListHandle, index: usize) -> Option<Box<ListHandle>> {
    insert_nested(&list.value, index)
}

/// `realm_dictionary_t* realm_list_insert_dictionary(realm_list_t*, size_t index)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_insert_dictionary(list: &ListHandle, index: usize) -> Option<Box<DictionaryHandle>> {
    insert_nested(&list.value, index)
}

/// `realm_list_t* realm_list_set_list(realm_list_t*, size_t index)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_set_list(list: &ListHandle, index: usize) -> Option<Box<ListHandle>> {
    set_nested(&list.value, index)
}

/// `realm_dictionary_t* realm_list_set_dictionary(realm_list_t*, size_t index)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_set_dictionary(list: &ListHandle, index: usize) -> Option<Box<DictionaryHandle>> {
    set_nested(&list.value, index)
}

/// `realm_list_t* realm_list_get_list(realm_list_t*, size_t index)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_get_list(list: &ListHandle, index: usize) -> Option<Box<ListHandle>> {
    wrap_err(|| nested(&list.value, index))
}

/// `realm_dictionary_t* realm_list_get_dictionary(realm_list_t*, size_t index)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_get_dictionary(list: &ListHandle, index: usize) -> Option<Box<DictionaryHandle>> {
    wrap_err(|| nested(&list.value, index))
}

/// `bool realm_list_move(realm_list_t*, size_t from_index, size_t to_index)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_move(list: &ListHandle, from_index: usize, to_index: usize) -> bool {
    wrap_err(|| {
        list.value.move_element(from_index, to_index).or_throw(); // Throws
        true
    })
}

/// `realm_object_t* realm_list_insert_embedded(realm_list_t*, size_t index)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_insert_embedded(list: &ListHandle, index: usize) -> Option<Box<ObjectHandle>> {
    wrap_err(|| {
        let obj = list.value.insert_embedded(index).or_throw(); // Throws
        // SAFETY: the object is one of this realm.
        Some(unsafe { ObjectHandle::for_object(list.value.realm(), obj) }) // Throws
    })
}

/// `realm_object_t* realm_list_set_embedded(realm_list_t*, size_t index)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_set_embedded(list: &ListHandle, index: usize) -> Option<Box<ObjectHandle>> {
    wrap_err(|| {
        list.value.verify_attached(); // Throws
        let obj = list.value.set_embedded(index).or_throw(); // Throws
        // SAFETY: the object is one of this realm.
        Some(unsafe { ObjectHandle::for_object(list.value.realm(), obj) }) // Throws
    })
}

/// `realm_object_t* realm_list_get_linked_object(realm_list_t*, size_t index)`: null for a null link.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_get_linked_object(list: &ListHandle, index: usize) -> Option<Box<ObjectHandle>> {
    wrap_err(|| {
        list.value.verify_attached(); // Throws
        // SAFETY: the object is one of this realm.
        let handle = |obj| unsafe { ObjectHandle::for_object(list.value.realm(), obj) }; // Throws
        list.value.object(index).or_throw().map(handle) // Throws
    })
}

/// `bool realm_list_erase(realm_list_t*, size_t index)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_erase(list: &ListHandle, index: usize) -> bool {
    wrap_err(|| {
        list.value.remove(index).or_throw(); // Throws
        true
    })
}

/// `bool realm_list_clear(realm_list_t*)`: `List::remove_all()`.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_clear(list: &ListHandle) -> bool {
    wrap_err(|| {
        list.value.remove_all(); // Throws
        true
    })
}

/// `bool realm_list_remove_all(realm_list_t*)`: `List::delete_all()`.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_remove_all(list: &ListHandle) -> bool {
    wrap_err(|| {
        list.value.delete_all(); // Throws
        true
    })
}

/// `realm_list_t* realm_list_from_thread_safe_reference(const realm_t*, realm_thread_safe_reference_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_from_thread_safe_reference(
    realm: &RealmHandle,
    reference: Option<AnyHandle>,
) -> Option<Box<ListHandle>> {
    from_reference(realm, reference)
}

/// `bool realm_list_resolve_in(const realm_list_t*, const realm_t*, realm_list_t** resolved)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_resolve_in(
    from_list: &ListHandle,
    target_realm: &RealmHandle,
    resolved: &mut MaybeUninit<Option<Box<ListHandle>>>,
) -> bool {
    resolve_in(from_list, target_realm, resolved)
}

/// `bool realm_list_is_valid(const realm_list_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_list_is_valid(list: Option<&ListHandle>) -> bool {
    list.is_some_and(|list| list.value.is_valid())
}
