//! `Table::schema_to_json`.

use super::index::{get_column_name, search_index_type};
use super::*;
use crate::table_ref::{const_table_ref_arrow, table_ref_arrow, TableRefRepr};
use crate::to_string::insert_char;

/// `out << StringData`: `<null>` for a null string, otherwise one
/// character insert per byte (the oracle's inline loop).
unsafe fn put_sd(out: *mut Ostream, s: StringData) {
    if s.data.is_null() {
        ostream_insert(out, b"<null>".as_ptr(), 6);
        return;
    }
    for i in 0..s.size {
        insert_char(out, *s.data.add(i));
    }
}

unsafe fn put(out: *mut Ostream, s: &[u8]) {
    ostream_insert(out, s.as_ptr(), s.len() as isize);
}

unsafe fn put_cstr(out: *mut Ostream, s: *const u8) {
    ostream_insert(out, s, core::ffi::CStr::from_ptr(s.cast()).to_bytes().len() as isize);
}

/// `IndexType::General` and `IndexType::Fulltext`.
const INDEX_GENERAL: i32 = 1;
const INDEX_FULLTEXT: i32 = 2;
const ATTR_NULLABLE: u32 = 16;
const ATTR_LIST: u32 = 32;
const ATTR_DICTIONARY: u32 = 64;
const ATTR_SET: u32 = 128;

/// `void Table::schema_to_json(std::ostream&) const`
#[export_name = "_ZNK5realm5Table14schema_to_jsonERSo"]
pub unsafe extern "C-unwind" fn schema_to_json(t: *const u8, out: *mut Ostream) {
    put(out, b"{");
    let mut name = super::objects::get_name(t);
    put(out, b"\"name\":\"");
    put_sd(out, name);
    put(out, b"\"");
    let pk: i64 = rd(t, PRIMARY_KEY_COL);
    if pk != COLKEY_NULL {
        put(out, b",");
        put(out, b"\"primaryKey\":\"");
        put_sd(out, get_column_name(t, pk));
        put(out, b"\"");
    }
    put(out, b",\"tableType\":\"");
    let o = table_type_out(out, rd::<u8>(t, TABLE_TYPE).into());
    put(o, b"\"");
    put(out, b",\"properties\":[");
    // `get_column_keys()`: a lazy range over a `ConstTableRef`.
    let cref = TableRefRepr { m_table: t as *mut u8, m_instance_version: allocator_get_instance_version(t as *mut u8) };
    let sz = public_column_count(const_table_ref_arrow(&cref)) as i32;
    let mut i = 0i32;
    while i < sz {
        let tt = const_table_ref_arrow(&cref);
        let col_key = if (i as usize) < public_column_count(tt) { spec_ndx2colkey(tt, i as usize) } else { COLKEY_NULL };
        name = get_column_name(t, col_key);
        let ty = col_type(col_key);
        let attrs = col_attrs(col_key);
        put(out, b"{");
        put(out, b"\"name\":\"");
        put_sd(out, name);
        put(out, b"\"");
        if ty == 12 {
            put(out, b",\"type\":\"object\"");
            let r = get_opposite_table(t, col_key);
            let r = TableRefRepr { m_table: r.ptr as *mut u8, m_instance_version: r.ver };
            name = super::objects::get_name(table_ref_arrow(&r));
            put(out, b",\"objectType\":\"");
            put_sd(out, name);
            put(out, b"\"");
        } else {
            put(out, b",\"type\":\"");
            put_cstr(out, get_data_type_name(ty));
            put(out, b"\"");
        }
        if attrs & ATTR_LIST != 0 {
            put(out, b",\"isArray\":true");
        } else if attrs & ATTR_SET != 0 {
            put(out, b",\"isSet\":true");
        } else if attrs & ATTR_DICTIONARY != 0 {
            put(out, b",\"isMap\":true");
            let spec_ndx = colkey2spec_ndx(t, col_key);
            let key_type = (arr(t, SPEC_TYPES).get(spec_ndx) >> 16) as i32;
            put(out, b",\"keyType\":\"");
            put_cstr(out, get_data_type_name(key_type));
            put(out, b"\"");
        }
        if attrs & ATTR_NULLABLE != 0 {
            put(out, b",\"isOptional\":true");
        }
        let index_type = search_index_type(t, col_key);
        if index_type == INDEX_GENERAL {
            put(out, b",\"isIndexed\":true");
        }
        if index_type == INDEX_FULLTEXT {
            put(out, b",\"isFulltextIndexed\":true");
        }
        put(out, b"}");
        if i < sz - 1 {
            put(out, b",");
        }
        i += 1;
    }
    put(out, b"]}");
}
