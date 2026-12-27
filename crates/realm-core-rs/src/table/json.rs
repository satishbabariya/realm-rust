//! `Table::schema_to_json`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;

use super::columns::get_opposite_table;
use super::index::{search_index_type, INDEX_FULLTEXT, INDEX_GENERAL};
use super::objects::get_name;
use super::*;
use crate::to_string::OStream;

/// `out << get_data_type_name(data_type)`
fn out_type_name(out: &mut OStream, data_type: i32) {
    // SAFETY: the name is a literal C string.
    let name = unsafe { CStr::from_ptr(get_data_type_name(data_type).cast()) };
    out.write(name.to_bytes()); // Throws
}

/// `out << "\"" << string << "\""`
fn out_quoted(out: &mut OStream, string: StringData) {
    // SAFETY: the names of a table that is alive can be read.
    let bytes = unsafe { string.as_bytes() };
    out.write(b"\"").string_data(bytes).write(b"\""); // Throws
}

/// `void Table::schema_to_json(std::ostream&) const`
///
/// # Safety
/// `out` must be a constructed `std::ostream`.
#[export_name = "_ZNK5realm5Table14schema_to_jsonERSo"]
pub unsafe extern "C-unwind" fn schema_to_json(t: &Table, out: *mut Ostream) {
    // SAFETY: same contract.
    let out = unsafe { OStream::from_raw(out) };
    out.write(b"{").write(b"\"name\":"); // Throws
    out_quoted(out, get_name(t)); // Throws
    let primary_key = t.primary_key_col();
    if primary_key != COLKEY_NULL {
        out.write(b",").write(b"\"primaryKey\":"); // Throws
        out_quoted(out, t.column_name(primary_key)); // Throws
    }
    out.write(b",\"tableType\":\""); // Throws
    // SAFETY: same contract.
    unsafe { table_type_out(out.as_mut_ptr(), t.table_type().into()) }; // Throws
    out.write(b"\"").write(b",\"properties\":["); // Throws
    for spec_ndx in 0..t.public_column_count() {
        if spec_ndx != 0 {
            out.write(b","); // Throws
        }
        property_to_json(t, t.spec_ndx2colkey(spec_ndx), out); // Throws
    }
    out.write(b"]}"); // Throws
}

/// The description of a column, for `Table::schema_to_json`.
fn property_to_json(t: &Table, col_key: i64, out: &mut OStream) {
    let attrs = col_attrs(col_key);
    out.write(b"{").write(b"\"name\":"); // Throws
    out_quoted(out, t.column_name(col_key)); // Throws
    if col_type(col_key) == COL_TYPE_LINK {
        out.write(b",\"type\":\"object\""); // Throws
        let target = get_opposite_table(t, col_key); // Throws
        // SAFETY: the group owns the target.
        let target = unsafe { Table::from_ref(&target) }; // Throws
        out.write(b",\"objectType\":"); // Throws
        out_quoted(out, get_name(target)); // Throws
    } else {
        out.write(b",\"type\":\""); // Throws
        out_type_name(out, col_type(col_key)); // Throws
        out.write(b"\""); // Throws
    }
    if attrs & ATTR_LIST != 0 {
        out.write(b",\"isArray\":true"); // Throws
    } else if attrs & ATTR_SET != 0 {
        out.write(b",\"isSet\":true"); // Throws
    } else if attrs & ATTR_DICTIONARY != 0 {
        out.write(b",\"isMap\":true"); // Throws
        let spec_ndx = t.colkey2spec_ndx(col_key);
        let key_type = t.with_spec(|spec| spec.dictionary_key_type(spec_ndx));
        out.write(b",\"keyType\":\""); // Throws
        out_type_name(out, key_type); // Throws
        out.write(b"\""); // Throws
    }
    if attrs & ATTR_NULLABLE != 0 {
        out.write(b",\"isOptional\":true"); // Throws
    }
    match search_index_type(t, col_key) {
        INDEX_GENERAL => {
            out.write(b",\"isIndexed\":true"); // Throws
        }
        INDEX_FULLTEXT => {
            out.write(b",\"isFulltextIndexed\":true"); // Throws
        }
        _ => {}
    }
    out.write(b"}"); // Throws
}
