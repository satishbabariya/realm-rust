//! `object-store/c_api/dictionary.cpp`: the `realm_dictionary_*` entry points.
//!
//! Keys are `realm_value_t`s that must be strings. An output argument can be null, except where the
//! C++ function writes it without a check.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{size_of, MaybeUninit};

use super::collection::{from_reference, put, resolve_in, size, CollectionHandle};
use super::conversion::{check_value_assignable, from_capi, to_capi, RealmValue, RLM_TYPE_STRING};
use super::handles::{
    new_results_handle, NewHandle, RealmHandle, ResultsHandle, StackResults, WrapC,
};
use super::object::ObjectHandle;
use super::wrap_err;
use crate::array_string_short::StringData;
use crate::object_store::collection::{Accessor, Dictionary, List};
use crate::object_store::results::{results_copy_c1, results_size};
use crate::path_element::PathElement;
use crate::terminate::terminate;
use crate::tokenizer::throw_invalid_argument;

/// `realm_dictionary_t`
type DictionaryHandle = CollectionHandle<Dictionary>;
type ListHandle = CollectionHandle<List>;

const DICTIONARY_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/dictionary.cpp\0");

/// `StringData k{key.string.data, key.string.size}`, whatever the type.
fn key_string(key: &RealmValue) -> StringData {
    // SAFETY: a `realm_value_t` from C is plain bytes. Its first two words are the string.
    let w = unsafe { key.u.assume_init() };
    StringData { data: w[0] as *const u8, size: w[1] as usize }
}

/// The key, or an exception if it is not a string.
fn string_key(key: &RealmValue) -> StringData {
    if key.ty != RLM_TYPE_STRING {
        throw_invalid_argument(b"Only string keys are supported in dictionaries");
    }
    key_string(key)
}

/// `bool realm_dictionary_size(const realm_dictionary_t*, size_t* out_size)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_dictionary_size(
    dict: &DictionaryHandle,
    out_size: Option<&mut MaybeUninit<usize>>,
) -> bool {
    size(&dict.value, out_size)
}

/// `bool realm_dictionary_get_property(const realm_dictionary_t*, realm_property_info_t*)`:
/// `REALM_TERMINATE("Not implemented yet.")`.
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_dictionary_get_property(_dict: *const u8, _out: *mut u8) -> bool {
    // SAFETY: both strings end with a NUL, and there are no values.
    unsafe { terminate(c"Not implemented yet.".as_ptr().cast(), DICTIONARY_CPP.as_ptr(), 21, &mut [0; 2]) }
}

/// `bool realm_dictionary_find(const realm_dictionary_t*, realm_value_t key, realm_value_t* out_value, bool* out_found)`:
/// a key that is not a string is not found.
///
/// # Safety
/// The key must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_dictionary_find(
    dict: &DictionaryHandle,
    key: RealmValue,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
    out_found: Option<&mut MaybeUninit<bool>>,
) -> bool {
    if key.ty != RLM_TYPE_STRING {
        put(out_found, false);
        return true;
    }
    wrap_err(|| {
        dict.value.verify_attached(); // Throws
        // SAFETY: same contract.
        let value = unsafe { dict.value.try_get_any(key_string(&key)) }; // Throws
        if let (Some(value), Some(out)) = (&value, out_value) {
            out.write(to_capi(value));
        }
        put(out_found, value.is_some());
        true
    })
}

/// `bool realm_dictionary_get(const realm_dictionary_t*, size_t index, realm_value_t* out_key, realm_value_t* out_value)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_dictionary_get(
    dict: &DictionaryHandle,
    index: usize,
    out_key: Option<&mut MaybeUninit<RealmValue>>,
    out_value: Option<&mut MaybeUninit<RealmValue>>,
) -> bool {
    wrap_err(|| {
        let (key, value) = dict.value.pair(index); // Throws
        if let Some(out) = out_key {
            let key = MaybeUninit::new([key.data as u64, key.size as u64]);
            out.write(RealmValue { u: key, ty: RLM_TYPE_STRING, _pad: MaybeUninit::uninit() });
        }
        if let Some(out) = out_value {
            out.write(to_capi(&value));
        }
        true
    })
}

/// `bool realm_dictionary_insert(realm_dictionary_t*, realm_value_t key, realm_value_t value, size_t* out_index, bool* out_inserted)`
///
/// # Safety
/// The key and the data of a string or binary in `value` must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_dictionary_insert(
    dict: &DictionaryHandle,
    key: RealmValue,
    value: RealmValue,
    out_index: Option<&mut MaybeUninit<usize>>,
    out_inserted: Option<&mut MaybeUninit<bool>>,
) -> bool {
    // SAFETY: same contract.
    wrap_err(|| unsafe {
        let key = string_key(&key); // Throws
        let value = from_capi(value);
        check_value_assignable(&dict.value, &value); // Throws
        let (index, inserted) = dict.value.insert_any(key, value); // Throws
        put(out_index, index);
        put(out_inserted, inserted);
        true
    })
}

/// `realm_object_t* realm_dictionary_insert_embedded(realm_dictionary_t*, realm_value_t key)`
///
/// # Safety
/// The key must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_dictionary_insert_embedded(dict: &DictionaryHandle, key: RealmValue) -> Option<Box<ObjectHandle>> {
    // SAFETY: same contract. The object is one of this realm.
    wrap_err(|| unsafe {
        let obj = dict.value.insert_embedded(string_key(&key)); // Throws
        Some(ObjectHandle::for_object(dict.value.realm(), obj)) // Throws
    })
}

/// The nested collection at a key.
///
/// # Safety
/// The key must be readable.
unsafe fn nested<T: Accessor>(dict: &Dictionary, key: StringData) -> Option<Box<CollectionHandle<T>>> {
    // SAFETY: same contract.
    let key = unsafe { key.as_bytes().unwrap_or_default() };
    Some(CollectionHandle::new(PathElement::with_key(key, |element| dict.nested(element)))) // Throws
}

/// A new nested collection at a key.
///
/// # Safety
/// The key must be readable.
unsafe fn insert_nested<T: Accessor>(dict: &Dictionary, key: &RealmValue) -> Option<Box<CollectionHandle<T>>> {
    // SAFETY: same contract.
    wrap_err(|| unsafe {
        let key = string_key(key); // Throws
        PathElement::with_key(key.as_bytes().unwrap_or_default(), |element| dict.insert_collection(element, T::KIND)); // Throws
        nested(dict, key) // Throws
    })
}

/// `realm_list_t* realm_dictionary_insert_list(realm_dictionary_t*, realm_value_t key)`
///
/// # Safety
/// The key must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_dictionary_insert_list(
    dict: &DictionaryHandle,
    key: RealmValue,
) -> Option<Box<ListHandle>> {
    // SAFETY: same contract.
    unsafe { insert_nested(&dict.value, &key) }
}

/// `realm_dictionary_t* realm_dictionary_insert_dictionary(realm_dictionary_t*, realm_value_t key)`
///
/// # Safety
/// The key must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_dictionary_insert_dictionary(
    dict: &DictionaryHandle,
    key: RealmValue,
) -> Option<Box<DictionaryHandle>> {
    // SAFETY: same contract.
    unsafe { insert_nested(&dict.value, &key) }
}

/// `realm_list_t* realm_dictionary_get_list(realm_dictionary_t*, realm_value_t key)`
///
/// # Safety
/// The key must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_dictionary_get_list(
    dict: &DictionaryHandle,
    key: RealmValue,
) -> Option<Box<ListHandle>> {
    // SAFETY: same contract.
    wrap_err(|| unsafe { nested(&dict.value, string_key(&key)) })
}

/// `realm_dictionary_t* realm_dictionary_get_dictionary(realm_dictionary_t*, realm_value_t key)`
///
/// # Safety
/// The key must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_dictionary_get_dictionary(
    dict: &DictionaryHandle,
    key: RealmValue,
) -> Option<Box<DictionaryHandle>> {
    // SAFETY: same contract.
    wrap_err(|| unsafe { nested(&dict.value, string_key(&key)) })
}

/// `realm_object_t* realm_dictionary_get_linked_object(realm_dictionary_t*, realm_value_t key)`: null
/// for a null link.
///
/// # Safety
/// The key must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_dictionary_get_linked_object(dict: &DictionaryHandle, key: RealmValue) -> Option<Box<ObjectHandle>> {
    // SAFETY: same contract. The object is one of this realm.
    wrap_err(|| unsafe {
        let obj = dict.value.object(string_key(&key)); // Throws
        if obj.table_ref().table.is_null() {
            return None;
        }
        Some(ObjectHandle::for_object(dict.value.realm(), obj)) // Throws
    })
}

/// `bool realm_dictionary_erase(realm_dictionary_t*, realm_value_t key, bool* out_erased)`:
/// nothing to erase for a key that is not a string.
///
/// # Safety
/// The key must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_dictionary_erase(
    dict: &DictionaryHandle,
    key: RealmValue,
    out_erased: Option<&mut MaybeUninit<bool>>,
) -> bool {
    // SAFETY: same contract.
    wrap_err(|| unsafe {
        put(out_erased, key.ty == RLM_TYPE_STRING && dict.value.try_erase(key_string(&key))); // Throws
        true
    })
}

/// `bool realm_dictionary_get_keys(realm_dictionary_t*, size_t* out_size, realm_results_t** out_keys)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_dictionary_get_keys(
    dict: &DictionaryHandle,
    out_size: &mut MaybeUninit<usize>,
    out_keys: &mut MaybeUninit<*mut u8>,
) -> bool {
    // SAFETY: each `Results` is built in memory for one, where it stays.
    wrap_err(|| unsafe {
        let mut keys = StackResults::new();
        dict.value.keys(keys.ptr()); // Throws
        keys.built();
        out_size.write(results_size(keys.ptr())); // Throws
        let handle = NewHandle::alloc(size_of::<ResultsHandle>());
        let mut copy = StackResults::new();
        results_copy_c1(copy.ptr(), keys.ptr()); // Throws
        copy.built();
        out_keys.write(new_results_handle(handle, &mut copy));
        true
    })
}

/// `bool realm_dictionary_contains_key(const realm_dictionary_t*, realm_value_t key, bool* found)`:
/// this reads the string of the key whatever its type is.
///
/// # Safety
/// The key must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_dictionary_contains_key(
    dict: &DictionaryHandle,
    key: RealmValue,
    found: &mut MaybeUninit<bool>,
) -> bool {
    // SAFETY: same contract.
    wrap_err(|| unsafe {
        found.write(dict.value.contains(key_string(&key))); // Throws
        true
    })
}

/// `bool realm_dictionary_contains_value(const realm_dictionary_t*, realm_value_t value, size_t* index)`
///
/// # Safety
/// The data of a string or binary in `value` must be readable.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_dictionary_contains_value(
    dict: &DictionaryHandle,
    value: RealmValue,
    index: &mut MaybeUninit<usize>,
) -> bool {
    // SAFETY: same contract.
    wrap_err(|| unsafe {
        index.write(dict.value.find_any(from_capi(value))); // Throws
        true
    })
}

/// `bool realm_dictionary_clear(realm_dictionary_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_dictionary_clear(dict: &DictionaryHandle) -> bool {
    wrap_err(|| {
        dict.value.remove_all(); // Throws
        true
    })
}

/// `realm_dictionary_t* realm_dictionary_from_thread_safe_reference(const realm_t*, realm_thread_safe_reference_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_dictionary_from_thread_safe_reference(
    realm: &RealmHandle,
    reference: Option<&WrapC>,
) -> Option<Box<DictionaryHandle>> {
    from_reference(realm, reference)
}

/// `bool realm_dictionary_resolve_in(const realm_dictionary_t*, const realm_t*, realm_dictionary_t** resolved)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_dictionary_resolve_in(
    from_dict: &DictionaryHandle,
    target_realm: &RealmHandle,
    resolved: &mut MaybeUninit<Option<Box<DictionaryHandle>>>,
) -> bool {
    resolve_in(from_dict, target_realm, resolved)
}

/// `bool realm_dictionary_is_valid(const realm_dictionary_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_dictionary_is_valid(dict: Option<&DictionaryHandle>) -> bool {
    dict.is_some_and(|dict| dict.value.is_valid())
}
