//! Port of `realm/to_json.cpp`.
//!
//! Two halves:
//! - The writers: `Group::to_json`, `Group::schema_to_json`, `Table::to_json`,
//!   `Obj::to_json` and `Mixed::to_json` / `to_xjson` / `to_xjson_plus`. They
//!   only write to a `std::ostream`, but the strings they build on the way
//!   (escaped string pieces, base64 buffers, `to_string()` results) are
//!   mirrored so the heap sequence matches.
//! - `Obj::set_json` (in `parse.rs` and `insert.rs`): the C++ parses with
//!   nlohmann::json and walks the resulting DOM into the object's Mixed
//!   column. The nlohmann parser, its DOM and its destruction are mirrored
//!   allocation for allocation.
//!
//! Nothing here touches the file format: set_json writes through the
//! ordinary `Obj::set`, `Dictionary::insert` and `Lst<Mixed>::insert`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use core::mem::offset_of;

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::base64;
use crate::cluster::cluster_d1;
use crate::cluster_tree::{iterator_arrow, iterator_inc};
use crate::cxx::{noexcept, with_string, CxxObj, StdStringObj};
use crate::dictionary::json::{call_with_mixed, nested_to_json, FunctionRef};
use crate::group::{do_get_table, group_key2ndx_checked, group_size, table_keys_index};
use crate::libstdcxx::StdString;
use crate::memory_output_stream::Ios;
use crate::mixed_value::MixedValue;
use crate::obj::collections::get_collection_ptr;
use crate::obj::{get_any, get_target_table, table_get_object, Obj};
use crate::serializer::timestamp_to_string;
use crate::shared_ptr::SharedPtr;
use crate::spec::{get_key as spec_get_key, spec_of};
use crate::table::columns::get_parent_group;
use crate::table::index::get_column_name;
use crate::table::json::schema_to_json as table_schema_to_json;
use crate::table::objects::{
    begin as table_begin, end as table_end, get_class_name, get_name, get_primary_key, get_primary_key_column,
};
use crate::table::public_column_count;
use crate::table_ref::{const_table_ref_bool, table_ref_arrow, table_ref_unsafe_create};
use crate::to_string::{OStream, Ostream};
use crate::types::{data_type, Mixed, ObjLink, TableRef, Timestamp};

pub(crate) mod dom;
pub(crate) mod insert;
pub(crate) mod parse;

/// `JSONOutputMode`.
const MODE_JSON: i32 = 0;
const MODE_XJSON: i32 = 1;
const MODE_XJSON_PLUS: i32 = L::JSONOutputMode_xjson_plus;
const _: () = assert!(MODE_XJSON_PLUS == 2);

const NULL_COL_KEY: i64 = i64::MAX;
const COL_TYPE_SHIFT: u32 = 16;
const COL_TYPE_MASK: i64 = 0x3f;
const COL_TYPE_LINK: i64 = 12;
const COL_ATTR_COLLECTION: i64 = (L::ColAttr_Collection as i64) << 22;
const _: () = assert!(COL_ATTR_COLLECTION == 0x3800_0000);
const TABLE_TYPE_EMBEDDED: u8 = 1;

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

/// `std::numeric_limits<T>::digits10 + 1`
const FLOAT_PRECISION: i64 = 7;
const DOUBLE_PRECISION: i64 = 16;

/// `out_floats<T>(out, value)`: restores the precision, but as in C++ not `std::scientific`.
fn out_floats(out: &mut OStream, value: f64, precision: i64) {
    let old = out.ios().set_precision(precision);
    out.ios().set_flags(Ios::FLOATFIELD, Ios::SCIENTIFIC);
    out.double(value); // Throws
    out.ios().set_precision(old);
}

/// The characters that `out_string` escapes, and what it writes after the backslash.
const TO_BE_ESCAPED: &[u8; 7] = b"\"\n\r\t\x0c\\\x08";
const ENCODING: &[u8; 7] = b"\"nrtf\\b";

/// The first character of `text` to escape: its position and its escape.
fn find_escape(text: &[u8]) -> Option<(usize, u8)> {
    text.iter().enumerate().find_map(|(pos, c)| {
        let ndx = TO_BE_ESCAPED.iter().position(|escaped| escaped == c)?;
        Some((pos, ENCODING[ndx]))
    })
}

/// `out_string(out, std::string str)`: at each escape, writes the text before it from a new
/// string, and assigns the text after it to `str`.
fn out_string(out: &mut OStream, text: &[u8]) {
    with_string(text, |rest: &mut StdString| {
        while let Some((pos, escape)) = find_escape(rest.as_bytes()) {
            with_string(&rest.as_bytes()[..pos], |head| {
                out.write(head.as_bytes()).put(b'\\').put(escape); // Throws
            });
            let mut tail = StdStringObj::new();
            // SAFETY: the guard has room for the string, and stays in place.
            unsafe {
                tail.construct(|tail| StdString::construct_from(tail.cast(), &rest.as_bytes()[pos + 1..])); // Throws
            }
            rest.move_assign(tail.string());
        }
        out.write(rest.as_bytes()); // Throws
    })
}

/// `out_binary(out, bin)`
fn out_binary(out: &mut OStream, data: &[u8]) {
    with_string(b"", |encoded| {
        encoded.resize(4 * data.len().div_ceil(3), 0); // Throws
        base64::encode(data, encoded.as_bytes_mut());
        out.write(encoded.as_bytes()); // Throws
    })
}

/// `out << text`, where `text` is the result of a `to_string()`.
fn out_temporary(out: &mut OStream, text: &[u8]) {
    with_string(text, |text| {
        out.write(text.as_bytes()); // Throws
    })
}

/// `out << timestamp`
fn out_timestamp(out: &mut OStream, timestamp: &Timestamp) {
    let mut buffer = [0; 32];
    // SAFETY: the result is a C string: a literal, or in the buffer.
    let text = unsafe {
        let text = timestamp_to_string((&raw const *timestamp).cast(), &mut buffer);
        CStr::from_ptr(text.cast())
    };
    out.write(text.to_bytes()); // Throws
}

/// `out << TableKey`
fn out_table_key(out: &mut OStream, key: u32) {
    out.write(b"TableKey(").ulong(key.into()).write(b")"); // Throws
}

/// `out << ObjLink`
fn out_link(out: &mut OStream, link: ObjLink) {
    out.put(b'{'); // Throws
    out_table_key(out, link.table); // Throws
    out.put(b',').write(b"ObjKey(").long(link.key).write(b")").put(b'}'); // Throws
}

fn bool_text(value: bool) -> &'static [u8] {
    if value {
        b"true"
    } else {
        b"false"
    }
}

/// `out_mixed_json(out, value)`: null is up to the caller, and other values write nothing.
fn write_json(out: &mut OStream, value: MixedValue) {
    match value {
        MixedValue::Int(value) => {
            out.long(value); // Throws
        }
        MixedValue::Bool(value) => {
            out.write(bool_text(value)); // Throws
        }
        MixedValue::Float(value) => out_floats(out, value.into(), FLOAT_PRECISION), // Throws
        MixedValue::Double(value) => out_floats(out, value, DOUBLE_PRECISION),      // Throws
        MixedValue::Null | MixedValue::Link | MixedValue::Collection => {}
        quoted => {
            out.write(b"\""); // Throws
            match quoted {
                MixedValue::String(value) => out_string(out, value),       // Throws
                MixedValue::Binary(value) => out_binary(out, value),       // Throws
                MixedValue::Timestamp(value) => out_timestamp(out, &value), // Throws
                MixedValue::Decimal(value) => out_temporary(out, value.to_text().as_bytes()), // Throws
                MixedValue::ObjectId(value) => out_temporary(out, &value.format()), // Throws
                MixedValue::Uuid(value) => out_temporary(out, &value.format()), // Throws
                MixedValue::TypedLink(link) => out_link(out, link),        // Throws
                _ => {}
            }
            out.write(b"\""); // Throws
        }
    }
}

/// `Mixed::to_xjson(out)`. A typed link writes its object key as a `Mixed`. That is a link
/// without a table or a null, which write nothing.
fn write_xjson(out: &mut OStream, value: MixedValue) {
    match value {
        MixedValue::Int(value) => {
            out.write(b"{\"$numberLong\": \"").long(value).write(b"\"}"); // Throws
        }
        MixedValue::Bool(value) => {
            out.write(bool_text(value)); // Throws
        }
        MixedValue::Float(value) => {
            out.write(b"{\"$numberDouble\": \""); // Throws
            out_floats(out, value.into(), FLOAT_PRECISION); // Throws
            out.write(b"\"}"); // Throws
        }
        MixedValue::Double(value) => {
            out.write(b"{\"$numberDouble\": \""); // Throws
            out_floats(out, value, DOUBLE_PRECISION); // Throws
            out.write(b"\"}"); // Throws
        }
        MixedValue::String(value) => {
            out.write(b"\""); // Throws
            out_string(out, value); // Throws
            out.write(b"\""); // Throws
        }
        MixedValue::Binary(value) => {
            out.write(b"{\"$binary\": {\"base64\": \""); // Throws
            out_binary(out, value); // Throws
            out.write(b"\", \"subType\": \"00\"}}"); // Throws
        }
        MixedValue::Timestamp(value) => {
            let millis = value.seconds.wrapping_mul(1000).wrapping_add((value.nanoseconds / 1_000_000).into());
            out.write(b"{\"$date\": {\"$numberLong\": \"").long(millis).write(b"\"}}"); // Throws
        }
        MixedValue::Decimal(value) => {
            out.write(b"{\"$numberDecimal\": \""); // Throws
            out_temporary(out, value.to_text().as_bytes()); // Throws
            out.write(b"\"}"); // Throws
        }
        MixedValue::ObjectId(value) => {
            out.write(b"{\"$oid\": \""); // Throws
            out_temporary(out, &value.format()); // Throws
            out.write(b"\"}"); // Throws
        }
        MixedValue::Uuid(value) => {
            out.write(b"{\"$binary\": {\"base64\": \""); // Throws
            out_binary(out, &value.bytes); // Throws
            out.write(b"\", \"subType\": \"04\"}}"); // Throws
        }
        MixedValue::TypedLink(_) | MixedValue::Null | MixedValue::Link | MixedValue::Collection => {}
    }
}

/// `Mixed::to_xjson_plus(out)`, where a link writes its table too. As in [`write_xjson`], it
/// has no object key.
fn write_xjson_plus(out: &mut OStream, value: MixedValue) {
    if let MixedValue::TypedLink(link) = value {
        out.write(b"{ \"$link\": { \"table\": \""); // Throws
        out_table_key(out, link.table); // Throws
        out.write(b"\", \"key\": ").write(b"}}"); // Throws
    } else {
        write_xjson(out, value); // Throws
    }
}

fn write_mixed(out: &mut OStream, value: MixedValue, mode: i32) {
    match (value, mode) {
        (MixedValue::Null, _) => {
            out.write(b"null"); // Throws
        }
        (_, MODE_JSON) => write_json(out, value),            // Throws
        (_, MODE_XJSON) => write_xjson(out, value),          // Throws
        (_, MODE_XJSON_PLUS) => write_xjson_plus(out, value), // Throws
        _ => {}
    }
}

/// `void Mixed::to_xjson(std::ostream&) const noexcept`
///
/// # Safety
/// `this` must be a `Mixed` whose string or binary is readable, and `out` a constructed
/// `std::ostream`.
#[export_name = "_ZNK5realm5Mixed8to_xjsonERSo"]
pub unsafe extern "C" fn to_xjson(this: *const Mixed, out: *mut Ostream) {
    // SAFETY: same contract.
    let (value, out) = unsafe { (MixedValue::of(&*this), OStream::from_raw(out)) };
    noexcept(|| write_xjson(out, value))
}

/// `void Mixed::to_xjson_plus(std::ostream&) const noexcept`
///
/// # Safety
/// As for [`to_xjson`].
#[export_name = "_ZNK5realm5Mixed13to_xjson_plusERSo"]
pub unsafe extern "C" fn to_xjson_plus(this: *const Mixed, out: *mut Ostream) {
    // SAFETY: same contract.
    let (value, out) = unsafe { (MixedValue::of(&*this), OStream::from_raw(out)) };
    noexcept(|| write_xjson_plus(out, value))
}

/// `void Mixed::to_json(std::ostream&, JSONOutputMode) const noexcept`
///
/// # Safety
/// As for [`to_xjson`].
#[export_name = "_ZNK5realm5Mixed7to_jsonERSoNS_14JSONOutputModeE"]
pub unsafe extern "C" fn mixed_to_json(this: *const Mixed, out: *mut Ostream, mode: i32) {
    // SAFETY: same contract.
    let (value, out) = unsafe { (MixedValue::of(&*this), OStream::from_raw(out)) };
    noexcept(|| write_mixed(out, value, mode))
}

// ---------------------------------------------------------------------------
// Group, Table
// ---------------------------------------------------------------------------

/// `Group::check_attached()`
///
/// # Safety
/// `group` must be a constructed `Group`.
unsafe fn check_attached(group: *const u8) {
    // SAFETY: same contract.
    unsafe {
        if !group.add(L::Group_m_attached).cast::<bool>().read() {
            crate::serializer::throw_stale_accessor();
        }
    }
}

/// `Group::get_table(TableKey)` (inline).
///
/// # Safety
/// `group` must be a constructed `Group`.
unsafe fn group_get_table(group: *const u8, key: u32) -> TableRef {
    // SAFETY: same contract. The accessor of a table is made on first use, also by the const
    // overload.
    unsafe {
        check_attached(group); // Throws
        let ndx = group_key2ndx_checked(group, key); // Throws
        table_ref_unsafe_create(do_get_table(group.cast_mut(), ndx)) // Throws
    }
}

/// `Table::is_embedded()`
///
/// # Safety
/// `table` must be a constructed `Table`.
unsafe fn is_embedded(table: *const u8) -> bool {
    // SAFETY: same contract.
    unsafe { table.add(L::Table_m_table_type).read() == TABLE_TYPE_EMBEDDED }
}

/// `TableKeys`, which has an iterator to find `keys[i]`.
#[repr(C)]
struct TableKeys {
    group: *const u8,
    pos: usize,
    index_in_group: usize,
    table_key: u32,
}
const _: () = {
    assert!(size_of::<TableKeys>() == L::TableKeyIterator_SIZE);
    assert!(offset_of!(TableKeys, group) == L::TableKeyIterator_m_group);
    assert!(offset_of!(TableKeys, pos) == L::TableKeyIterator_m_pos);
    assert!(offset_of!(TableKeys, index_in_group) == L::TableKeyIterator_m_index_in_group);
    assert!(offset_of!(TableKeys, table_key) == L::TableKeyIterator_m_table_key);
};

impl TableKeys {
    fn new(group: *const u8) -> Self {
        TableKeys { group, pos: 0, index_in_group: 0, table_key: ObjLink::NULL.table }
    }
}

/// `void Group::schema_to_json(std::ostream& out) const`
///
/// # Safety
/// `this` must be a constructed `Group`, and `out` a constructed `std::ostream`.
#[export_name = "_ZNK5realm5Group14schema_to_jsonERSo"]
pub unsafe extern "C-unwind" fn group_schema_to_json(this: *const u8, out: *mut Ostream) {
    // SAFETY: same contract. The group has a table for each of the keys.
    unsafe {
        check_attached(this); // Throws
        let out = OStream::from_raw(out);
        out.write(b"[").endl(); // Throws
        let mut keys = TableKeys::new(this);
        let size = group_size(this);
        for i in 0..size {
            let key = table_keys_index((&raw mut keys).cast(), i);
            let table = group_get_table(this, key); // Throws
            table_schema_to_json(table_ref_arrow(&table), out.as_mut_ptr()); // Throws
            if i + 1 < size {
                out.write(b","); // Throws
            }
            out.endl(); // Throws
        }
        out.write(b"]").endl(); // Throws
    }
}

/// `void Group::to_json(std::ostream& out, JSONOutputMode output_mode) const`
///
/// # Safety
/// As for [`group_schema_to_json`].
#[export_name = "_ZNK5realm5Group7to_jsonERSoNS_14JSONOutputModeE"]
pub unsafe extern "C-unwind" fn group_to_json(this: *const u8, out: *mut Ostream, mode: i32) {
    // SAFETY: same contract. The group has a table for each of the keys, and a table has a
    // name.
    unsafe {
        check_attached(this); // Throws
        let out = OStream::from_raw(out);
        out.write(b"{").endl(); // Throws
        let mut keys = TableKeys::new(this);
        let mut first = true;
        for i in 0..group_size(this) {
            let key = table_keys_index((&raw mut keys).cast(), i);
            let table = group_get_table(this, key); // Throws
            if is_embedded(table_ref_arrow(&table)) {
                continue;
            }
            if !first {
                out.write(b","); // Throws
            }
            first = false;
            out.write(b"\""); // Throws
            out.string_data(get_class_name(table_ref_arrow(&table)).as_bytes()); // Throws
            out.write(b"\"").write(b":"); // Throws
            table_to_json(table_ref_arrow(&table), out.as_mut_ptr(), mode); // Throws
            out.endl(); // Throws
        }
        out.write(b"}").endl(); // Throws
    }
}

/// A local `Table::Iterator`.
type TableIterator = CxxObj<{ L::ClusterTreeIterator_SIZE / 8 }>;

impl TableIterator {
    /// `begin()` or `end()` of a table.
    ///
    /// # Safety
    /// `table` must be a constructed `Table`. The iterator must stay in place after this.
    unsafe fn init(
        &mut self,
        table: *const u8,
        begin_or_end: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> *mut u8,
    ) {
        /// `~Iterator()`: only the leaf needs a destructor.
        ///
        /// # Safety
        /// `this` must be a constructed iterator that is not used again.
        unsafe fn destroy(this: *mut u8) {
            // SAFETY: same contract.
            unsafe { cluster_d1(this.add(L::ClusterTreeIterator_m_leaf)) }
        }
        // SAFETY: same contract. There is room for the iterator.
        unsafe { begin_or_end(self.ptr(), table) }; // Throws
        self.constructed(destroy);
    }

    /// The key of the object at this position.
    fn key(&mut self) -> i64 {
        // SAFETY: the key is part of the storage, which is initialized.
        unsafe { self.ptr().add(L::ClusterTreeIterator_m_key).cast::<i64>().read() }
    }
}

/// `void Table::to_json(std::ostream& out, JSONOutputMode output_mode) const`: a list of the
/// objects.
///
/// # Safety
/// `this` must be a constructed `Table`, and `out` a constructed `std::ostream`.
#[export_name = "_ZNK5realm5Table7to_jsonERSoNS_14JSONOutputModeE"]
pub unsafe extern "C-unwind" fn table_to_json(this: *const u8, out: *mut Ostream, mode: i32) {
    // SAFETY: same contract. The iterators stay in place, and one that is not at the end has
    // an object.
    unsafe {
        let out = OStream::from_raw(out);
        out.write(b"["); // Throws
        {
            let mut it = TableIterator::new();
            it.init(this, table_begin); // Throws
            let mut end = TableIterator::new();
            end.init(this, table_end); // Throws
            let mut first = true;
            while it.key() != end.key() {
                let obj = iterator_arrow(it.ptr()); // Throws
                if !first {
                    out.write(b","); // Throws
                }
                first = false;
                obj_to_json(obj, out.as_mut_ptr(), mode); // Throws
                iterator_inc(it.ptr()); // Throws
            }
        }
        out.write(b"]"); // Throws
    }
}

// ---------------------------------------------------------------------------
// Obj
// ---------------------------------------------------------------------------

/// What the lambda `print_link` of `Obj::to_json` captures.
struct PrintLink<'a> {
    obj: &'a Obj,
    out: *mut Ostream,
    mode: i32,
    /// The table that the links of the column go to, or null.
    target_table: TableRef,
}

/// `print_link(value)`: writes an embedded object, or the primary key or object key of
/// another one.
///
/// # Safety
/// `link` must be a [`PrintLink`] for a valid object and a constructed stream. `value` must
/// be a link, to that table if there is one.
unsafe extern "C-unwind" fn print_link(link: *mut u8, value: *const Mixed) {
    // SAFETY: same contract. The target of a link exists.
    unsafe {
        let PrintLink { obj, out, mode, target_table } = &*link.cast::<PrintLink>();
        let (out, mode) = (OStream::from_raw(*out), *mode);
        // A link without a table has only the object key.
        let ObjLink { key: obj_key, table: table_key, .. } = ObjLink::from_payload((*value).w);
        // Without a table for the column, it must be a typed link.
        let is_typed_link = !const_table_ref_bool(target_table);
        let target_table = if is_typed_link {
            group_get_table(get_parent_group(table_ref_arrow(&obj.table)), table_key) // Throws
        } else {
            *target_table
        };

        if is_embedded(table_ref_arrow(&target_table)) {
            if mode == MODE_XJSON_PLUS {
                out.write(b"{ \"$embedded\": {").write(b"\"table\": \""); // Throws
                out.string_data(get_name(table_ref_arrow(&target_table)).as_bytes()); // Throws
                out.write(b"\", \"value\": "); // Throws
            }
            let target = table_get_object(table_ref_arrow(&target_table), obj_key); // Throws
            obj_to_json((&raw const target).cast(), out.as_mut_ptr(), mode); // Throws
            if mode == MODE_XJSON_PLUS {
                out.write(b"}}"); // Throws
            }
        } else {
            let pk_col_key = get_primary_key_column(table_ref_arrow(&target_table));
            let has_table = mode == MODE_XJSON_PLUS || is_typed_link;
            if has_table {
                out.write(b"{ \"$link\": {").write(b"\"table\": \""); // Throws
                out.string_data(get_class_name(table_ref_arrow(&target_table)).as_bytes()); // Throws
                out.write(b"\", \"key\": "); // Throws
            }
            if pk_col_key != NULL_COL_KEY {
                let mut primary_key = Mixed::NULL;
                get_primary_key(&mut primary_key, table_ref_arrow(&target_table), obj_key); // Throws
                mixed_to_json(&primary_key, out.as_mut_ptr(), mode);
            } else {
                out.long(obj_key); // Throws
            }
            if has_table {
                out.write(b"}}"); // Throws
            }
        }
    }
}

/// `void Obj::to_json(std::ostream& out, JSONOutputMode output_mode) const`
///
/// # Safety
/// `this` must be a constructed `Obj`, and `out` a constructed `std::ostream`.
#[export_name = "_ZNK5realm3Obj7to_jsonERSoNS_14JSONOutputModeE"]
pub unsafe extern "C-unwind" fn obj_to_json(this: *const u8, out: *mut Ostream, mode: i32) {
    // SAFETY: same contract. A `TableRef` checks that its table is still there.
    unsafe {
        let obj = &*this.cast::<Obj>();
        let out = OStream::from_raw(out);
        let mut first = true;
        out.write(b"{"); // Throws
        if mode == MODE_JSON
            && get_primary_key_column(table_ref_arrow(&obj.table)) == NULL_COL_KEY
            && !is_embedded(table_ref_arrow(&obj.table))
        {
            first = false;
            out.write(b"\"_key\":").long(obj.key); // Throws
        }

        // for (auto ck : m_table->get_column_keys())
        let table = table_ref_unsafe_create(table_ref_arrow(&obj.table));
        let size = public_column_count(table_ref_arrow(&table));
        for pos in 0..size {
            let col_key = if pos < public_column_count(table_ref_arrow(&table)) {
                spec_get_key(spec_of(table_ref_arrow(&table)), pos)
            } else {
                NULL_COL_KEY
            };
            if !first {
                out.write(b","); // Throws
            }
            first = false;
            out.write(b"\""); // Throws
            out.string_data(get_column_name(table_ref_arrow(&obj.table), col_key).as_bytes()); // Throws
            out.write(b"\":"); // Throws
            column_to_json(obj, col_key, out, mode); // Throws
        }
        out.write(b"}"); // Throws
    }
}

/// The value of a column, for `Obj::to_json`.
///
/// # Safety
/// `obj` must be valid, and have the column.
unsafe fn column_to_json(obj: &Obj, col_key: i64, out: &mut OStream, mode: i32) {
    // SAFETY: same contract. The callback gets the state that it needs, which stays alive.
    unsafe {
        let mut link = PrintLink { obj, out: out.as_mut_ptr(), mode, target_table: TableRef::NULL };
        if (col_key >> COL_TYPE_SHIFT) & COL_TYPE_MASK == COL_TYPE_LINK {
            link.target_table = get_target_table(obj, col_key); // Throws
            table_ref_arrow(&link.target_table); // Throws
        }
        let print_link = FunctionRef { obj: (&raw mut link).cast(), call: print_link as *const u8 };

        if col_key & COL_ATTR_COLLECTION != 0 {
            type ToJson = unsafe extern "C-unwind" fn(*const u8, *mut Ostream, i32, FunctionRef);
            let collection = SharedPtr::returned_by(|ret| {
                get_collection_ptr(ret, obj, col_key); // Throws
            });
            let to_json = vtable_fn::<ToJson>(collection.get(), L::CollectionBase_to_json_VSLOT);
            to_json(collection.get(), out.as_mut_ptr(), mode, print_link); // Throws
            return;
        }
        let mut value = Mixed::NULL;
        get_any(&mut value, obj, col_key); // Throws
        match value.data_type() {
            data_type::LINK | data_type::TYPED_LINK => call_with_mixed(print_link, &value), // Throws
            data_type::DICTIONARY | data_type::LIST => {
                nested_to_json(obj.table, 0, &value, out, mode, print_link); // Throws
            }
            _ => mixed_to_json(&value, out.as_mut_ptr(), mode),
        }
    }
}
