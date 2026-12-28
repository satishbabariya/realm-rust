//! `InterRealmValueConverter` for the lists and dictionaries that a `Mixed` can be.

use super::{compare, nested_type, ValueConverter};
use crate::collection::base::CollectionType;
use crate::dictionary::{string_bytes, Dictionary};
use crate::libstdcxx::LocalVec;
use crate::lst::mixed::LstMixed;
use crate::path_element::PathElement;
use crate::shared_ptr::SharedPtr;
use crate::types::{data_type, Mixed, StringData};

/// The list that `list_at` returned.
fn list(list: &SharedPtr) -> &LstMixed {
    assert!(!list.get().is_null());
    // SAFETY: this is used only for pointers to a `Lst<Mixed>`.
    unsafe { LstMixed::from_ptr(list.get()) }
}

/// The dictionary that `dictionary_at` returned.
fn dictionary(dictionary: &SharedPtr) -> &Dictionary {
    assert!(!dictionary.get().is_null());
    // SAFETY: this is used only for pointers to a `Dictionary`.
    unsafe { Dictionary::from_ptr(dictionary.get()) }
}

/// Runs `f` with the element of a path for a key of a live dictionary.
fn with_element<R>(key: &Mixed, f: impl FnOnce(&PathElement) -> R) -> R {
    // SAFETY: the data of the key is in the dictionary.
    PathElement::with_key(unsafe { string_bytes(key) }, f) // Throws
}

fn is_link_to_deleted_object(src_value: &Mixed, converted: &Mixed) -> bool {
    converted.is_null() && src_value.is_type(data_type::TYPED_LINK)
}

/// `void handle_list_in_mixed(const Lst<Mixed>&, Lst<Mixed>&) const`: makes the second list equal the
/// first one.
#[export_name = "_ZNK5realm10converters24InterRealmValueConverter20handle_list_in_mixedERKNS_3LstINS_5MixedEEERS4_"]
pub(crate) extern "C-unwind" fn handle_list_in_mixed(this: &ValueConverter<'_>, src: &LstMixed, dst: &LstMixed) {
    let matches = |src_ndx, dst_ndx| check_if_list_elements_match(this, src, dst, src_ndx, dst_ndx);
    let dst_size = dst.len(); // Throws
    let src_size = src.len(); // Throws

    // The first mismatch from the start.
    let mut start = 0;
    while start < src_size.min(dst_size) && matches(start, start) {
        start += 1;
    }
    // The first mismatch from the end.
    let mut src_end = src.len(); // Throws
    let mut dst_end = dst.len(); // Throws
    while src_end > start && dst_end > start && matches(src_end - 1, dst_end - 1) {
        src_end -= 1;
        dst_end -= 1;
    }

    // Replace the differing elements.
    let common_end = src_end.min(dst_end);
    let mut dst_to_erase = LocalVec::<usize>::new();
    for ndx in start..common_end {
        let src_value = src.get(ndx); // Throws
        let dst_value = dst.get(ndx); // Throws
        // Throws
        if let Some(collection_type) = nested_type(&src_value) {
            if dst_value.data_type() != src_value.data_type() {
                // Primitive vs collection, or different collection types.
                dst.set_collection(ndx, collection_type);
                copy_list_in_mixed(this, src, dst, ndx, ndx, collection_type);
            } else if !matches(ndx, ndx) {
                // Same collection type, different contents.
                copy_list_in_mixed(this, src, dst, ndx, ndx, collection_type);
            }
        } else if compare(&dst_value, &src_value) != 0 {
            let (_, converted) = this.convert_for(src_value, dst_value, None);
            if is_link_to_deleted_object(&src_value, &converted.converted_value) {
                dst_to_erase.push(ndx);
            } else {
                // SAFETY: the data of the value is in the source.
                unsafe { dst.set(ndx, converted.converted_value) };
            }
        }
    }

    // Remove the dst elements not in src.
    for ndx in (src_end..dst_end).rev() {
        dst.remove(ndx); // Throws
    }

    // Append the remaining src elements to dst.
    for ndx in common_end..src_end {
        let src_value = src.get(ndx); // Throws
        // Throws
        if let Some(collection_type) = nested_type(&src_value) {
            dst.insert_collection(ndx, collection_type);
            copy_list_in_mixed(this, src, dst, ndx, ndx, collection_type);
        } else {
            let converted = this.convert(src_value, None);
            if !is_link_to_deleted_object(&src_value, &converted.converted_value) {
                // SAFETY: the data of the value is in the source.
                unsafe { dst.insert(ndx, converted.converted_value) };
            }
        }
    }

    while let Some(ndx) = dst_to_erase.pop() {
        dst.remove(ndx); // Throws
    }
}

/// `void handle_dictionary_in_mixed(Dictionary&, Dictionary&) const`: makes the second dictionary
/// equal the first one.
#[export_name = "_ZNK5realm10converters24InterRealmValueConverter26handle_dictionary_in_mixedERNS_10DictionaryES3_"]
pub extern "C-unwind" fn handle_dictionary_in_mixed(this: &ValueConverter<'_>, src: &Dictionary, dst: &Dictionary) {
    let mut to_insert = LocalVec::<usize>::new();
    let mut to_delete = LocalVec::<usize>::new();
    let mut src_ndx = 0;
    let mut dst_ndx = 0;
    while src_ndx < src.len() && dst_ndx < dst.len() {
        let (src_key, src_value) = src.get_pair(src_ndx); // Throws
        let (dst_key, dst_value) = dst.get_pair(dst_ndx); // Throws
        let cmp = compare(&src_key, &dst_key);
        if cmp > 0 {
            to_delete.push(dst_ndx); // Throws
            dst_ndx += 1;
            continue;
        }
        let is_same = || {
            compare(&src_value, &dst_value) == 0
                && (nested_type(&src_value).is_none() || dictionary_elements_match(this, src, dst, &src_key))
        };
        if cmp < 0 || !is_same() {
            to_insert.push(src_ndx); // Throws
        }
        src_ndx += 1;
        if cmp == 0 {
            dst_ndx += 1;
        }
    }
    // Append the rest of src.
    while src_ndx < src.len() {
        to_insert.push(src_ndx); // Throws
        src_ndx += 1;
    }
    // Delete what is left past src's end.
    while dst_ndx < dst.len() {
        to_delete.push(dst_ndx); // Throws
        dst_ndx += 1;
    }

    // Delete the keys that did not match.
    while let Some(ndx) = to_delete.pop() {
        dst.erase_at(ndx); // Throws
    }
    // Insert into dst.
    for &ndx in to_insert.iter() {
        let (key, value) = src.get_pair(ndx); // Throws
        // Throws
        if let Some(collection_type) = nested_type(&value) {
            with_element(&key, |element| dst.insert_collection(element, collection_type));
            copy_nested_in_dictionary(this, src, dst, &key, collection_type);
        } else {
            let mut is_converted = false;
            let converted = this.convert(value, Some(&mut is_converted));
            // SAFETY: the data of the key and the value is in the source.
            unsafe { dst.insert(key, if is_converted { converted.converted_value } else { value }) };
        }
    }
}

fn lists_match(this: &ValueConverter<'_>, src: &LstMixed, dst: &LstMixed) -> bool {
    let len = src.len(); // Throws
    len == dst.len() && (0..len).all(|ndx| check_if_list_elements_match(this, src, dst, ndx, ndx)) // Throws
}

fn dictionaries_match(this: &ValueConverter<'_>, src: &Dictionary, dst: &Dictionary) -> bool {
    let len = src.len(); // Throws
    let is_same = |ndx| {
        let src_key = src.get_key(ndx); // Throws
        let dst_key = dst.get_key(ndx); // Throws
        compare(&src_key, &dst_key) == 0 && dictionary_elements_match(this, src, dst, &src_key) // Throws
    };
    len == dst.len() && (0..len).all(is_same) // Throws
}

/// `bool check_if_list_elements_match(const Lst<Mixed>&, Lst<Mixed>&, size_t, size_t) const`
#[export_name = "_ZNK5realm10converters24InterRealmValueConverter28check_if_list_elements_matchERKNS_3LstINS_5MixedEEERS4_mm"]
pub(crate) extern "C-unwind" fn check_if_list_elements_match(
    this: &ValueConverter<'_>,
    src: &LstMixed,
    dst: &LstMixed,
    src_ndx: usize,
    dst_ndx: usize,
) -> bool {
    let src_value = src.get(src_ndx); // Throws
    let dst_value = dst.get(dst_ndx); // Throws
    if compare(&src_value, &dst_value) != 0 {
        return false;
    }
    // Throws
    match nested_type(&src_value) {
        Some(CollectionType::List) => {
            let (src, dst) = (src.list_at(src_ndx), dst.list_at(dst_ndx));
            lists_match(this, list(&src), list(&dst))
        }
        Some(_) => {
            let (src, dst) = (src.dictionary_at(src_ndx), dst.dictionary_at(dst_ndx));
            dictionaries_match(this, dictionary(&src), dictionary(&dst))
        }
        None => true,
    }
}

/// `check_if_dictionary_elements_match`, for the key of a live dictionary.
fn dictionary_elements_match(this: &ValueConverter<'_>, src: &Dictionary, dst: &Dictionary, key: &Mixed) -> bool {
    // SAFETY: the data of the key is in the dictionary.
    let (src_value, dst_value) = unsafe { (src.get(key), dst.get(key)) }; // Throws
    if compare(&src_value, &dst_value) != 0 {
        return false;
    }
    // Throws
    match nested_type(&src_value) {
        Some(CollectionType::List) => {
            let src = with_element(key, |element| src.list_at(element));
            let dst = with_element(key, |element| dst.list_at(element));
            lists_match(this, list(&src), list(&dst))
        }
        Some(_) => {
            let src = with_element(key, |element| src.dictionary_at(element));
            let dst = with_element(key, |element| dst.dictionary_at(element));
            dictionaries_match(this, dictionary(&src), dictionary(&dst))
        }
        None => true,
    }
}

/// `bool check_if_dictionary_elements_match(const Dictionary&, const Dictionary&, StringData) const`
///
/// # Safety
/// The key must be readable.
#[export_name = "_ZNK5realm10converters24InterRealmValueConverter34check_if_dictionary_elements_matchERKNS_10DictionaryES4_NS_10StringDataE"]
pub unsafe extern "C-unwind" fn check_if_dictionary_elements_match(
    this: &ValueConverter<'_>,
    src: &Dictionary,
    dst: &Dictionary,
    key: StringData,
) -> bool {
    dictionary_elements_match(this, src, dst, &key.into()) // Throws
}

/// `void copy_list_in_mixed(const Lst<Mixed>&, Lst<Mixed>&, size_t, size_t, CollectionType) const`:
/// copies a collection that is an element of the list.
#[export_name = "_ZNK5realm10converters24InterRealmValueConverter18copy_list_in_mixedERKNS_3LstINS_5MixedEEERS4_mmNS_14CollectionTypeE"]
pub(crate) extern "C-unwind" fn copy_list_in_mixed(
    this: &ValueConverter<'_>,
    src: &LstMixed,
    dst: &LstMixed,
    src_ndx: usize,
    dst_ndx: usize,
    collection_type: CollectionType,
) {
    // Throws
    match collection_type {
        CollectionType::List => {
            let (src, dst) = (src.list_at(src_ndx), dst.list_at(dst_ndx));
            handle_list_in_mixed(this, list(&src), list(&dst));
        }
        CollectionType::Dictionary => {
            let (src, dst) = (src.dictionary_at(src_ndx), dst.dictionary_at(dst_ndx));
            handle_dictionary_in_mixed(this, dictionary(&src), dictionary(&dst));
        }
        CollectionType::Set => {}
    }
}

/// `copy_dictionary_in_mixed`, for the key of a live dictionary.
fn copy_nested_in_dictionary(
    this: &ValueConverter<'_>,
    src: &Dictionary,
    dst: &Dictionary,
    key: &Mixed,
    collection_type: CollectionType,
) {
    // Throws
    match collection_type {
        CollectionType::List => {
            let src = with_element(key, |element| src.list_at(element));
            let dst = with_element(key, |element| dst.list_at(element));
            handle_list_in_mixed(this, list(&src), list(&dst));
        }
        CollectionType::Dictionary => {
            let src = with_element(key, |element| src.dictionary_at(element));
            let dst = with_element(key, |element| dst.dictionary_at(element));
            handle_dictionary_in_mixed(this, dictionary(&src), dictionary(&dst));
        }
        CollectionType::Set => {}
    }
}

/// `void copy_dictionary_in_mixed(const Dictionary&, Dictionary&, StringData, CollectionType) const`:
/// copies a collection that is a value of the dictionary.
///
/// # Safety
/// The key must be readable.
#[export_name = "_ZNK5realm10converters24InterRealmValueConverter24copy_dictionary_in_mixedERKNS_10DictionaryERS2_NS_10StringDataENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn copy_dictionary_in_mixed(
    this: &ValueConverter<'_>,
    src: &Dictionary,
    dst: &Dictionary,
    key: StringData,
    collection_type: CollectionType,
) {
    copy_nested_in_dictionary(this, src, dst, &key.into(), collection_type) // Throws
}
