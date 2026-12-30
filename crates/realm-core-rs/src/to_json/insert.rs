//! `Obj::set_json`: puts a JSON document into a Mixed column.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use std::collections::BTreeMap;

use crate::abi::layout as L;
use crate::collection::base::CollectionType;
use crate::dictionary::Dictionary;
use crate::json::Json;
use crate::lst::mixed::LstMixed;
use crate::obj::{throw_invalid_argument, Obj};
use crate::path_element::PathElement;
use crate::types::Mixed;

/// A value that is no container.
fn scalar(value: &Json) -> Option<Mixed> {
    Some(match value {
        Json::Null => Mixed::NULL,
        Json::Boolean(value) => Mixed::from_bool(*value),
        Json::Integer(value) => Mixed::from_int(*value),
        Json::Double(value) => Mixed::from_double(*value),
        Json::String(text) => Mixed::from_text(text.as_bytes()),
        Json::Array(_) | Json::Object(_) => return None,
    })
}

fn insert_members(dict: &Dictionary, members: &BTreeMap<String, Json>) {
    for (key, value) in members {
        let key = key.as_bytes();
        if let Some(value) = scalar(value) {
            // SAFETY: the document has the data of both.
            unsafe { dict.insert(Mixed::from_text(key), value) }; // Throws
            continue;
        }
        PathElement::with_key(key, |key| match value {
            Json::Object(members) => {
                dict.insert_collection(key, CollectionType::Dictionary); // Throws
                let nested = dict.dictionary_at(key); // Throws
                // SAFETY: this is such a dictionary, which `nested` keeps alive.
                insert_members(unsafe { Dictionary::from_ptr(nested.get()) }, members); // Throws
            }
            Json::Array(elements) => {
                dict.insert_collection(key, CollectionType::List); // Throws
                let nested = dict.list_at(key); // Throws
                // SAFETY: this is such a list, which `nested` keeps alive.
                add_elements(unsafe { LstMixed::from_ptr(nested.get()) }, elements); // Throws
            }
            _ => {}
        });
    }
}

fn add_elements(list: &LstMixed, elements: &[Json]) {
    for value in elements {
        let ndx = list.len(); // Throws
        match value {
            Json::Object(members) => {
                list.insert_collection(ndx, CollectionType::Dictionary); // Throws
                let nested = list.dictionary_at(ndx); // Throws
                // SAFETY: this is such a dictionary, which `nested` keeps alive.
                insert_members(unsafe { Dictionary::from_ptr(nested.get()) }, members); // Throws
            }
            Json::Array(elements) => {
                list.insert_collection(ndx, CollectionType::List); // Throws
                let nested = list.list_at(ndx); // Throws
                // SAFETY: this is such a list, which `nested` keeps alive.
                add_elements(unsafe { LstMixed::from_ptr(nested.get()) }, elements); // Throws
            }
            value => {
                if let Some(value) = scalar(value) {
                    // SAFETY: the document has the data of the value.
                    unsafe { list.insert(ndx, value) }; // Throws
                }
            }
        }
    }
}

/// `Obj& Obj::set_json(ColKey col_key, StringData json)`
///
/// # Safety
/// The column must be one of the table of the object.
pub(crate) unsafe fn obj_set_json(obj: &mut Obj, col: i64, json: &[u8]) {
    let Some(document) = Json::parse(json) else {
        throw_invalid_argument(L::ErrorCodes_MalformedJson, b"Illegal json");
    };
    match &document {
        Json::Object(members) => {
            obj.set_collection(col, CollectionType::Dictionary); // Throws
            Dictionary::with_owner(obj, col, |dict| insert_members(dict, members)); // Throws
        }
        Json::Array(elements) => {
            obj.set_collection(col, CollectionType::List); // Throws
            LstMixed::with_owner(obj, col, |list| {
                list.clear(); // Throws
                add_elements(list, elements); // Throws
            });
        }
        value => {
            if let Some(value) = scalar(value) {
                obj.set_mixed(col, value, false); // Throws
            }
        }
    }
}
