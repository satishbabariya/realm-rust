//! `Table::schema_to_json`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;

use super::columns::get_opposite_table;
use super::index::{get_column_name, search_index_type};
use super::objects::{get_name, get_primary_key_column};
use super::{
    col_attrs, col_type, colkey2spec_ndx, get_data_type_name, public_column_count, spec_ndx2colkey, table_type_out,
    COLKEY_NULL, TABLE_TYPE,
};
use crate::spec::spec_of;
use crate::table_ref::{table_ref_arrow, table_ref_unsafe_create};
use crate::to_string::{OStream, Ostream};

/// `IndexType::General` and `IndexType::Fulltext`.
const INDEX_GENERAL: i32 = 1;
const INDEX_FULLTEXT: i32 = 2;
const COL_TYPE_LINK: i32 = 12;
const ATTR_NULLABLE: u32 = 16;
const ATTR_LIST: u32 = 32;
const ATTR_DICTIONARY: u32 = 64;
const ATTR_SET: u32 = 128;

/// `out << get_data_type_name(data_type)`
fn out_type_name(out: &mut OStream, data_type: i32) {
    // SAFETY: the name is a literal C string.
    let name = unsafe { CStr::from_ptr(get_data_type_name(data_type).cast()) };
    out.write(name.to_bytes()); // Throws
}

/// `void Table::schema_to_json(std::ostream&) const`
///
/// # Safety
/// `t` must be a constructed `Table`, and `out` a constructed `std::ostream`.
#[export_name = "_ZNK5realm5Table14schema_to_jsonERSo"]
pub unsafe extern "C-unwind" fn schema_to_json(t: *const u8, out: *mut Ostream) {
    // SAFETY: same contract. The column keys are those of the table.
    unsafe {
        let out = OStream::from_raw(out);
        out.write(b"{"); // Throws
        let name = get_name(t).as_bytes(); // Throws
        out.write(b"\"name\":\"").string_data(name).write(b"\""); // Throws
        let primary_key = get_primary_key_column(t);
        if primary_key != COLKEY_NULL {
            out.write(b",").write(b"\"primaryKey\":\""); // Throws
            out.string_data(get_column_name(t, primary_key).as_bytes()).write(b"\""); // Throws
        }
        out.write(b",\"tableType\":\""); // Throws
        table_type_out(out.as_mut_ptr(), t.add(TABLE_TYPE).read().into()); // Throws
        out.write(b"\"").write(b",\"properties\":["); // Throws
        // for (auto col_key : get_column_keys())
        let table = table_ref_unsafe_create(t.cast_mut());
        let size = public_column_count(table_ref_arrow(&table));
        for i in 0..size {
            let table = table_ref_arrow(&table); // Throws
            let col_key = if i < public_column_count(table) { spec_ndx2colkey(table, i) } else { COLKEY_NULL };
            property_to_json(t, col_key, out); // Throws
            if i + 1 < size {
                out.write(b","); // Throws
            }
        }
        out.write(b"]}"); // Throws
    }
}

/// The description of a column, for `Table::schema_to_json`.
///
/// # Safety
/// `t` must be a constructed `Table` that has the column.
unsafe fn property_to_json(t: *const u8, col_key: i64, out: &mut OStream) {
    // SAFETY: same contract. The target of a link column has an accessor.
    unsafe {
        let attrs = col_attrs(col_key);
        let name = get_column_name(t, col_key).as_bytes();
        out.write(b"{").write(b"\"name\":\"").string_data(name).write(b"\""); // Throws
        if col_type(col_key) == COL_TYPE_LINK {
            out.write(b",\"type\":\"object\""); // Throws
            let target = get_opposite_table(t, col_key); // Throws
            let target_name = get_name(table_ref_arrow(&target)).as_bytes(); // Throws
            out.write(b",\"objectType\":\"").string_data(target_name).write(b"\""); // Throws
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
            let key_type = spec_of(t).dictionary_key_type(colkey2spec_ndx(t, col_key));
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
}
