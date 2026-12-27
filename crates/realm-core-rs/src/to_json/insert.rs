//! `Obj::set_json`, `Dictionary::insert_json<Json>` and
//! `Lst<Mixed>::add_json<Json>`: walk the parsed DOM into a Mixed column.
//!
//! Of what the C++ inlines, the copies of strings show in the sequence of allocations: a
//! dictionary key is copied to a `PathElement`, and `value.get<std::string>()` assigns the
//! text to an empty string, so that one with 16 to 29 bytes gets room for 30.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::slice;

use super::dom::{Json, StdMap};
use super::parse::parse;
use crate::abi::layout as L;
use crate::collection::base::CollectionType;
use crate::cxx::with_string;
use crate::dictionary::Dictionary;
use crate::lst::mixed::LstMixed;
use crate::obj::set::{set_collection, set_mixed};
use crate::obj::{throw_invalid_argument, Obj};
use crate::path_element::PathElement;
use crate::types::{data_type, Mixed, StringData};

const TO_JSON_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/to_json.cpp\0");

/// Runs `f` with a scalar as a `Mixed`, which is an `int64_t` for both types of integer.
/// Panics if `value` is no scalar.
fn with_scalar<R>(value: &Json<StdMap>, f: impl FnOnce(Mixed) -> R) -> R {
    let value = match value {
        Json::Null => Mixed::NULL,
        // `value.get<std::string>()` assigns the string to an empty one.
        Json::String(text) => {
            return with_string(b"", |copy| {
                copy.copy_assign(text); // Throws
                f(Mixed::from_text(copy.as_bytes())) // Throws
            })
        }
        Json::Boolean(value) => Mixed::from_bool(*value),
        Json::Integer(value) => Mixed::from_int(*value),
        Json::Unsigned(value) => Mixed::from_int(*value as i64),
        Json::Float(value) => Mixed::from_double(*value),
        Json::Object(_) | Json::Array(_) | Json::Discarded => unreachable!(),
    };
    f(value)
}

/// `REALM_TERMINATE("should never see discarded or binary")`
#[cold]
fn terminate_discarded(line: i64) -> ! {
    let message = c"should never see discarded or binary";
    let mut empty = [0usize; 2];
    // SAFETY: both are C strings, and there are no values.
    unsafe { crate::terminate::terminate(message.as_ptr().cast(), TO_JSON_CPP.as_ptr(), line, &mut empty) }
}

/// `void Dictionary::insert_json<Json>(const std::string& key, const Json& value)`
fn dictionary_insert_json(dict: &Dictionary, key: &[u8], value: &Json<StdMap>) {
    let insert_collection = |collection_type| {
        PathElement::with_key(key, |key| dict.insert_collection(key, collection_type)); // Throws
    };
    match value {
        Json::Object(members) => {
            insert_collection(CollectionType::Dictionary); // Throws
            let nested = PathElement::with_key(key, |key| dict.dictionary_at(key)); // Throws
            // SAFETY: this is such a dictionary, which `nested` keeps alive.
            let nested_dictionary = unsafe { Dictionary::from_ptr(nested.get()) };
            for member in members.iter() {
                dictionary_insert_json(nested_dictionary, member.key(), &member.value); // Throws
            }
        }
        Json::Array(elements) => {
            insert_collection(CollectionType::List); // Throws
            let nested = PathElement::with_key(key, |key| dict.list_at(key)); // Throws
            // SAFETY: this is such a list, which `nested` keeps alive.
            let nested_list = unsafe { LstMixed::from_ptr(nested.get()) };
            for element in elements.iter() {
                lst_add_json(nested_list, element); // Throws
            }
        }
        Json::Discarded => terminate_discarded(134),
        scalar => with_scalar(scalar, |value| {
            // SAFETY: the key and the scalar have their own data.
            unsafe { dict.insert(Mixed::from_text(key), value) }; // Throws
        }),
    }
}

/// `void Lst<Mixed>::add_json<Json>(const Json& value)`
fn lst_add_json(list: &LstMixed, value: &Json<StdMap>) {
    let ndx = list.len(); // Throws
    match value {
        Json::Object(members) => {
            list.insert_collection(ndx, CollectionType::Dictionary); // Throws
            let nested = list.dictionary_at(ndx); // Throws
            // SAFETY: this is such a dictionary, which `nested` keeps alive.
            let nested_dictionary = unsafe { Dictionary::from_ptr(nested.get()) };
            for member in members.iter() {
                dictionary_insert_json(nested_dictionary, member.key(), &member.value); // Throws
            }
        }
        Json::Array(elements) => {
            list.insert_collection(ndx, CollectionType::List); // Throws
            let nested = list.list_at(ndx); // Throws
            // SAFETY: this is such a list, which `nested` keeps alive.
            let nested_list = unsafe { LstMixed::from_ptr(nested.get()) };
            for element in elements.iter() {
                lst_add_json(nested_list, element); // Throws
            }
        }
        Json::Discarded => terminate_discarded(178),
        // SAFETY: the scalar has its own data.
        scalar => with_scalar(scalar, |value| unsafe { list.insert(ndx, value) }), // Throws
    }
}

/// `Obj& Obj::set_json(ColKey col_key, StringData json)`
///
/// # Safety
/// `this` must be a constructed `Obj`, and `json` readable.
#[export_name = "_ZN5realm3Obj8set_jsonENS_6ColKeyENS_10StringDataE"]
pub unsafe extern "C-unwind" fn obj_set_json(this: *mut u8, col: i64, json: StringData) -> *mut u8 {
    // SAFETY: same contract.
    unsafe {
        let obj = this.cast::<Obj>();
        let text = if json.size == 0 { &[] } else { slice::from_raw_parts(json.data, json.size) };
        let document = parse::<StdMap>(text, false); // Throws
        match &document {
            Json::Object(members) => {
                set_collection(obj, col, data_type::DICTIONARY); // Throws
                Dictionary::with_owner(&*obj, col, |dict| {
                    for member in members.iter() {
                        dictionary_insert_json(dict, member.key(), &member.value); // Throws
                    }
                });
            }
            Json::Array(elements) => {
                set_collection(obj, col, data_type::LIST); // Throws
                LstMixed::with_owner(&*obj, col, |list| {
                    list.clear(); // Throws
                    for element in elements.iter() {
                        lst_add_json(list, element); // Throws
                    }
                });
            }
            Json::Discarded => throw_invalid_argument(L::ErrorCodes_MalformedJson, b"Illegal json"),
            scalar => with_scalar(scalar, |value| {
                set_mixed(obj, col, value, u32::from(false)); // Throws
            }),
        }
    }
    this
}
