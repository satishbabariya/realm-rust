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

use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::array_string_short::StringData;
use crate::dictionary::json::{DummyParent, FunctionRef};
use crate::dictionary::TableRef;
use crate::table_ref::TableRefRepr;
use crate::to_string::{ostream_insert, ostream_insert_long, ostream_insert_ulong, ostream_put, Ostream};
use crate::unicode::{std_string_dispose, std_string_from_bytes};

pub(crate) mod dom;
pub(crate) mod insert;
pub(crate) mod parse;

// ---------------------------------------------------------------------------
// Externals
// ---------------------------------------------------------------------------

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZSt4endlIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_"]
    fn std_endl(out: *mut Ostream) -> *mut Ostream;
    #[link_name = "_ZNSo9_M_insertIdEERSoT_"]
    fn ostream_insert_f64(out: *mut Ostream, v: f64) -> *mut Ostream;

    #[link_name = "_ZNK5realm5Group15key2ndx_checkedENS_8TableKeyE"]
    fn group_key2ndx_checked(g: *const u8, key: u32) -> usize;
    #[link_name = "_ZN5realm5Group12do_get_tableEm"]
    fn group_do_get_table(g: *mut u8, ndx: usize) -> *mut u8;
    #[link_name = "_ZNK5realm9TableKeysixEm"]
    fn table_keys_index(this: *mut u8, p: usize) -> u32;
    #[link_name = "_ZNK5realm5Group4sizeEv"]
    fn group_size(g: *const u8) -> usize;

    #[link_name = "_ZNK5realm5Table14schema_to_jsonERSo"]
    fn table_schema_to_json(t: *const u8, out: *mut Ostream);
    #[link_name = "_ZNK5realm5Table14get_class_nameEv"]
    fn table_get_class_name(t: *const u8) -> StringData;
    #[link_name = "_ZNK5realm5Table8get_nameEv"]
    fn table_get_name(t: *const u8) -> StringData;
    #[link_name = "_ZNK5realm5Table22get_primary_key_columnEv"]
    fn table_get_primary_key_column(t: *const u8) -> i64;
    #[link_name = "_ZNK5realm5Table15get_primary_keyENS_6ObjKeyE"]
    fn table_get_primary_key(ret: *mut Mixed, t: *const u8, key: i64) -> *mut Mixed;
    #[link_name = "_ZNK5realm5Table16get_parent_groupEv"]
    fn table_get_parent_group(t: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm5Table5beginEv"]
    fn table_begin(ret: *mut u8, t: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm5Table3endEv"]
    fn table_end(ret: *mut u8, t: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm4Spec7get_keyEm"]
    fn spec_get_key(spec: *const u8, ndx: usize) -> i64;

    #[link_name = "_ZNK5realm11ClusterTree8IteratorptEv"]
    fn ct_iterator_arrow(it: *const u8) -> *const u8;
    #[link_name = "_ZN5realm11ClusterTree8IteratorppEv"]
    fn ct_iterator_inc(it: *mut u8) -> *mut u8;
    #[link_name = "_ZN5realm7ClusterD1Ev"]
    fn cluster_d1(c: *mut u8);
    #[link_name = "_ZNK5realm11ClusterNode3getENS_6ObjKeyERNS0_5StateE"]
    fn cluster_node_get(node: *const u8, key: i64, st: *mut crate::table_view::ClusterState);
    #[link_name = "_ZNK5realm11ClusterTree13get_table_refEv"]
    fn cluster_tree_get_table_ref(tree: *const u8) -> TableRefRepr;
    #[link_name = "_ZN5realm3ObjC1ENS_8TableRefENS_6MemRefENS_6ObjKeyEm"]
    fn obj_c1(this: *mut u8, t: *mut u8, ver: u64, addr: *mut u8, r: u64, key: i64, row: usize);

    #[link_name = "_ZNK5realm3Obj16get_target_tableENS_6ColKeyE"]
    fn obj_get_target_table(obj: *const u8, col: i64) -> TableRefRepr;
    #[link_name = "_ZNK5realm3Obj18get_collection_ptrENS_6ColKeyE"]
    fn obj_get_collection_ptr(ret: *mut [*mut u8; 2], obj: *const u8, col: i64) -> *mut [*mut u8; 2];
    #[link_name = "_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE10_M_releaseEv"]
    fn sp_counted_base_release(ctrl: *mut u8);
    #[link_name = "_ZNK5realm3Obj7get_anyENS_6ColKeyE"]
    fn obj_get_any(ret: *mut Mixed, obj: *const u8, col: i64) -> *mut Mixed;

    #[link_name = "_ZNK5realm10Decimal1289to_stringB5cxx11Ev"]
    fn decimal_to_string(ret: *mut u8, d: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm8ObjectId9to_stringB5cxx11Ev"]
    fn object_id_to_string(ret: *mut u8, id: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm4UUID9to_stringB5cxx11Ev"]
    fn uuid_to_string(ret: *mut u8, id: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm4UUID9to_base64B5cxx11Ev"]
    fn uuid_to_base64(ret: *mut u8, id: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm9Timestamp9to_stringERSt5arrayIcLm32EE"]
    fn timestamp_to_string(ts: *const u8, buf: *mut [u8; 32]) -> *const u8;

    #[link_name = "_ZNK5realm3LstINS_5MixedEE7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKS1_EEE"]
    fn lst_mixed_to_json(l: *const u8, out: *mut Ostream, mode: i32, f: FunctionRef);
    #[link_name = "_ZNK5realm10Dictionary7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE"]
    fn dictionary_to_json(d: *const u8, out: *mut Ostream, mode: i32, f: FunctionRef);
}


// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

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

/// `Mixed::m_type` values (`DataType + 1`; 0 is null).
const MT_INT: u32 = L::DataType_Int as u32 + 1;
const MT_BOOL: u32 = L::DataType_Bool as u32 + 1;
const MT_STRING: u32 = L::DataType_String as u32 + 1;
const MT_BINARY: u32 = L::DataType_Binary as u32 + 1;
const MT_TIMESTAMP: u32 = L::DataType_Timestamp as u32 + 1;
const MT_FLOAT: u32 = L::DataType_Float as u32 + 1;
const MT_DOUBLE: u32 = L::DataType_Double as u32 + 1;
const MT_DECIMAL: u32 = L::DataType_Decimal as u32 + 1;
const MT_LINK: u32 = L::DataType_Link as u32 + 1;
const MT_OBJECT_ID: u32 = L::DataType_ObjectId as u32 + 1;
const MT_TYPED_LINK: u32 = L::DataType_TypedLink as u32 + 1;
const MT_UUID: u32 = L::DataType_UUID as u32 + 1;
const MT_LIST: u32 = L::DataType_List as u32 + 1;
const MT_DICTIONARY: u32 = L::DataType_Dictionary as u32 + 1;

/// `std::ios_base::_M_precision` (libstdc++: precision, width, flags).
const IOS_PRECISION: usize = 8;
const _: () = assert!(L::IosBase_M_width == 16 && L::IosBase_M_flags == 24);
const IOS_FLOATFIELD: u32 = 0x104;
const IOS_SCIENTIFIC: u32 = 0x100;

#[inline(always)]
unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    (p.add(off) as *const T).read_unaligned()
}
#[inline(always)]
unsafe fn wr<T>(p: *mut u8, off: usize, v: T) {
    (p.add(off) as *mut T).write_unaligned(v)
}

/// `out << "literal"` (`__ostream_insert(out, s, strlen(s))`).
#[inline]
unsafe fn put(out: *mut Ostream, s: &[u8]) {
    ostream_insert(out, s.as_ptr(), s.len() as isize);
}

/// `out << c` for a `char`: libstdc++ inserts through `__ostream_insert` when a
/// field width is set and `put`s the character otherwise.
unsafe fn put_char(out: *mut Ostream, c: u8) {
    let ios = crate::global_key::ios_of(out);
    if rd::<i64>(ios, L::IosBase_M_width) != 0 {
        ostream_insert(out, &c, 1);
    } else {
        ostream_put(out, c as i8 as i32);
    }
}

/// `out << StringData`: `"<null>"`, or the bytes one `char` at a time.
unsafe fn put_string_data(out: *mut Ostream, d: StringData) {
    if d.data.is_null() {
        put(out, b"<null>");
    } else {
        for i in 0..d.size {
            put_char(out, *d.data.add(i));
        }
    }
}

/// `out << s` for a `std::string`.
unsafe fn put_std_string(out: *mut Ostream, s: *const u8) {
    ostream_insert(out, crate::serializer::s_ptr(s), crate::serializer::s_len(s) as isize);
}

/// A local `std::string` returned by value from a C++ function, disposed on
/// scope exit (also on unwind).
struct LocalString([u64; 4]);
impl LocalString {
    fn uninit() -> Self {
        LocalString([0; 4])
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for LocalString {
    fn drop(&mut self) {
        unsafe { std_string_dispose(self.ptr()) }
    }
}

/// `out << x.to_string()` for the value types whose `operator<<` builds a
/// temporary string.
unsafe fn put_via_string(out: *mut Ostream, f: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> *mut u8, v: *const u8) {
    let mut s = LocalString::uninit();
    f(s.ptr(), v);
    put_std_string(out, s.ptr());
}

/// `out << Timestamp`: `std::array<char, 32> buffer = {}; out << ts.to_string(buffer)`.
unsafe fn put_timestamp(out: *mut Ostream, ts: *const u8) {
    let mut buf = [0u8; 32];
    let s = timestamp_to_string(ts, &mut buf);
    ostream_insert(out, s, core::ffi::CStr::from_ptr(s.cast()).to_bytes().len() as isize);
}

/// `out_floats<T>(out, value)`: precision `digits10 + 1`, `std::scientific`
/// (left set afterwards, as in the C++), the old precision restored.
unsafe fn out_floats(out: *mut Ostream, value: f64, precision: i64) {
    let ios = crate::global_key::ios_of(out);
    let old: i64 = rd(ios, IOS_PRECISION);
    wr::<i64>(ios, IOS_PRECISION, precision);
    let flags: u32 = rd(ios, L::IosBase_M_flags);
    wr::<u32>(ios, L::IosBase_M_flags, (flags & !IOS_FLOATFIELD) | IOS_SCIENTIFIC);
    ostream_insert_f64(out, value);
    let ios = crate::global_key::ios_of(out);
    wr::<i64>(ios, IOS_PRECISION, old);
}
const FLOAT_PRECISION: i64 = 7; // std::numeric_limits<float>::digits10 + 1
const DOUBLE_PRECISION: i64 = 16; // std::numeric_limits<double>::digits10 + 1

const TO_BE_ESCAPED: &[u8; 7] = b"\"\n\r\t\x0c\\\x08";
const ENCODING: &[u8; 7] = b"\"nrtf\\b";

/// `str.find_first_of(to_be_escaped)`
fn find_first_escaped(s: &[u8]) -> Option<usize> {
    s.iter().position(|c| TO_BE_ESCAPED.contains(c))
}

/// `out_string(out, std::string str)`. The caller has built the by-value
/// copy at `str`; each escape cuts `str.substr(0, p)` (printed and dropped)
/// and moves `str.substr(p + 1)` into `str`.
unsafe fn out_string(out: *mut Ostream, s: *mut u8) {
    use crate::serializer::{s_bytes, s_move_assign};
    let mut p = find_first_escaped(s_bytes(s));
    while let Some(pos) = p {
        let c = s_bytes(s)[pos];
        let idx = TO_BE_ESCAPED.iter().position(|&e| e == c).unwrap_or(0);
        {
            let mut head = LocalString::uninit();
            std_string_from_bytes(head.ptr(), &s_bytes(s)[..pos]);
            put_std_string(out, head.ptr());
            put_char(out, b'\\');
            put_char(out, ENCODING[idx]);
        }
        {
            let mut tail = LocalString::uninit();
            std_string_from_bytes(tail.ptr(), &s_bytes(s)[pos + 1..]);
            s_move_assign(s, tail.ptr());
            // `tail` is disposed here, in place (dropping by value would move it).
        }
        p = find_first_escaped(s_bytes(s));
    }
    put_std_string(out, s);
}

/// `out_string(out, std::string(string_val))`
unsafe fn out_string_data(out: *mut Ostream, d: StringData) {
    let mut s = LocalString::uninit();
    let bytes: &[u8] = if d.size == 0 { &[] } else { core::slice::from_raw_parts(d.data, d.size) };
    std_string_from_bytes(s.ptr(), bytes);
    out_string(out, s.ptr());
}

/// `out_binary(out, bin)`: `std::string encode_buffer;
/// encode_buffer.resize(base64_encoded_size(n)); base64_encode(bin, buffer);
/// out << encode_buffer;`
unsafe fn out_binary(out: *mut Ostream, data: *const u8, size: usize) {
    let mut buf = LocalString::uninit();
    let n = 4 * ((size + 2) / 3);
    // resize() from an empty string: _M_replace_aux(0, 0, n, '\0'), which goes
    // through _M_create(n, 15) (SSO doubling) when n exceeds the local buffer.
    crate::unicode::std_string_init_resized(buf.ptr(), n);
    let p = crate::serializer::s_ptr(buf.ptr());
    crate::base64::base64_encode(data, size, p, n);
    put_std_string(out, buf.ptr());
}

// ---------------------------------------------------------------------------
// Mixed
// ---------------------------------------------------------------------------

#[inline]
fn payload(m: &Mixed) -> *const u8 {
    (m as *const Mixed).cast::<u8>().wrapping_add(8)
}
#[inline]
fn string_val(m: &Mixed) -> StringData {
    StringData { data: m.w[0] as *const u8, size: m.w[1] as usize }
}
#[inline]
fn typed_link_obj_key(m: &Mixed) -> i64 {
    m.w[0] as i64
}
#[inline]
fn typed_link_table_key(m: &Mixed) -> u32 {
    m.w[1] as u32
}
/// `Mixed(ObjKey)`: a link, or null for a null key.
fn mixed_from_obj_key(k: i64) -> Mixed {
    if k != -1 {
        Mixed { m_type: MT_LINK, _pad: 0, w: [k as u64, 0] }
    } else {
        Mixed { m_type: 0, _pad: 0, w: [0, 0] }
    }
}

/// `out << TableKey`: `"TableKey(" << value << ")"`.
unsafe fn put_table_key(out: *mut Ostream, k: u32) {
    put(out, b"TableKey(");
    let o = ostream_insert_ulong(out, k as u64);
    put(o, b")");
}

unsafe fn to_xjson_impl(m: &Mixed, out: *mut Ostream) {
    match m.m_type {
        MT_INT => {
            put(out, b"{\"$numberLong\": \"");
            ostream_insert_long(out, m.w[0] as i64);
            put(out, b"\"}");
        }
        MT_BOOL => put(out, if m.w[0] as u8 != 0 { b"true" } else { b"false" }),
        MT_FLOAT => {
            put(out, b"{\"$numberDouble\": \"");
            out_floats(out, f32::from_bits(m.w[0] as u32) as f64, FLOAT_PRECISION);
            put(out, b"\"}");
        }
        MT_DOUBLE => {
            put(out, b"{\"$numberDouble\": \"");
            out_floats(out, f64::from_bits(m.w[0]), DOUBLE_PRECISION);
            put(out, b"\"}");
        }
        MT_STRING => {
            put(out, b"\"");
            out_string_data(out, string_val(m));
            put(out, b"\"");
        }
        MT_BINARY => {
            put(out, b"{\"$binary\": {\"base64\": \"");
            out_binary(out, m.w[0] as *const u8, m.w[1] as usize);
            put(out, b"\", \"subType\": \"00\"}}");
        }
        MT_TIMESTAMP => {
            put(out, b"{\"$date\": {\"$numberLong\": \"");
            let seconds = m.w[0] as i64;
            let nanoseconds = m.w[1] as u32 as i32;
            let millis = seconds.wrapping_mul(1000).wrapping_add((nanoseconds / 1_000_000) as i64);
            ostream_insert_long(out, millis);
            put(out, b"\"}}");
        }
        MT_DECIMAL => {
            put(out, b"{\"$numberDecimal\": \"");
            put_via_string(out, decimal_to_string, payload(m));
            put(out, b"\"}");
        }
        MT_OBJECT_ID => {
            put(out, b"{\"$oid\": \"");
            put_via_string(out, object_id_to_string, payload(m));
            put(out, b"\"}");
        }
        MT_UUID => {
            put(out, b"{\"$binary\": {\"base64\": \"");
            put_via_string(out, uuid_to_base64, payload(m));
            put(out, b"\", \"subType\": \"04\"}}");
        }
        MT_TYPED_LINK => {
            let val = mixed_from_obj_key(typed_link_obj_key(m));
            to_xjson(&val, out);
        }
        _ => {}
    }
}

/// `void Mixed::to_xjson(std::ostream&) const noexcept`
#[export_name = "_ZNK5realm5Mixed8to_xjsonERSo"]
pub unsafe extern "C" fn to_xjson(this: *const Mixed, out: *mut Ostream) {
    crate::cxx::noexcept(|| to_xjson_impl(&*this, out))
}

unsafe fn to_xjson_plus_impl(m: &Mixed, out: *mut Ostream) {
    // Special case for outputing a typedLink, otherwise just us out_mixed_xjson
    if m.m_type == MT_TYPED_LINK {
        put(out, b"{ \"$link\": { \"table\": \"");
        put_table_key(out, typed_link_table_key(m));
        put(out, b"\", \"key\": ");
        let val = mixed_from_obj_key(typed_link_obj_key(m));
        to_xjson(&val, out);
        put(out, b"}}");
        return;
    }
    to_xjson(m, out);
}

/// `void Mixed::to_xjson_plus(std::ostream&) const noexcept`
#[export_name = "_ZNK5realm5Mixed13to_xjson_plusERSo"]
pub unsafe extern "C" fn to_xjson_plus(this: *const Mixed, out: *mut Ostream) {
    crate::cxx::noexcept(|| to_xjson_plus_impl(&*this, out))
}

unsafe fn mixed_to_json_impl(m: &Mixed, out: *mut Ostream, mode: i32) {
    if m.m_type == 0 {
        put(out, b"null");
        return;
    }
    match mode {
        MODE_XJSON => to_xjson(m, out),
        MODE_XJSON_PLUS => to_xjson_plus(m, out),
        MODE_JSON => match m.m_type {
            MT_INT => {
                ostream_insert_long(out, m.w[0] as i64);
            }
            MT_BOOL => put(out, if m.w[0] as u8 != 0 { b"true" } else { b"false" }),
            MT_FLOAT => out_floats(out, f32::from_bits(m.w[0] as u32) as f64, FLOAT_PRECISION),
            MT_DOUBLE => out_floats(out, f64::from_bits(m.w[0]), DOUBLE_PRECISION),
            MT_STRING => {
                put(out, b"\"");
                out_string_data(out, string_val(m));
                put(out, b"\"");
            }
            MT_BINARY => {
                put(out, b"\"");
                out_binary(out, m.w[0] as *const u8, m.w[1] as usize);
                put(out, b"\"");
            }
            MT_TIMESTAMP => {
                put(out, b"\"");
                put_timestamp(out, payload(m));
                put(out, b"\"");
            }
            MT_DECIMAL => {
                put(out, b"\"");
                put_via_string(out, decimal_to_string, payload(m));
                put(out, b"\"");
            }
            MT_OBJECT_ID => {
                put(out, b"\"");
                put_via_string(out, object_id_to_string, payload(m));
                put(out, b"\"");
            }
            MT_UUID => {
                put(out, b"\"");
                put_via_string(out, uuid_to_string, payload(m));
                put(out, b"\"");
            }
            MT_TYPED_LINK => {
                // out << link_val: '{' << TableKey << ',' << ObjKey << '}'
                put(out, b"\"");
                put_char(out, b'{');
                put_table_key(out, typed_link_table_key(m));
                put_char(out, b',');
                put(out, b"ObjKey(");
                let o = ostream_insert_long(out, typed_link_obj_key(m));
                put(o, b")");
                put_char(out, b'}');
                put(out, b"\"");
            }
            _ => {}
        },
        _ => {}
    }
}

/// `void Mixed::to_json(std::ostream&, JSONOutputMode) const noexcept`
#[export_name = "_ZNK5realm5Mixed7to_jsonERSoNS_14JSONOutputModeE"]
pub unsafe extern "C" fn mixed_to_json(this: *const Mixed, out: *mut Ostream, mode: i32) {
    crate::cxx::noexcept(|| mixed_to_json_impl(&*this, out, mode))
}

// ---------------------------------------------------------------------------
// Group, Table
// ---------------------------------------------------------------------------

/// `Group::check_attached()`
unsafe fn check_attached(g: *const u8) {
    if !rd::<bool>(g, L::Group_m_attached) {
        crate::serializer::throw_stale_accessor();
    }
}

/// `ConstTableRef Group::get_table(TableKey) const` (inline).
unsafe fn group_get_table(g: *const u8, key: u32) -> TableRefRepr {
    check_attached(g);
    let ndx = group_key2ndx_checked(g, key);
    let t = group_do_get_table(g as *mut u8, ndx);
    crate::table_ref::const_table_ref_unsafe_create(t)
}

/// `TableKeys keys = get_table_keys();` (the iterator state `keys[i]` updates).
struct TableKeys([u64; L::TableKeyIterator_SIZE / 8]);
impl TableKeys {
    fn new(g: *const u8) -> Self {
        let mut k = TableKeys([0; L::TableKeyIterator_SIZE / 8]);
        let p = k.0.as_mut_ptr().cast::<u8>();
        unsafe {
            wr(p, L::TableKeyIterator_m_group, g);
            wr::<usize>(p, L::TableKeyIterator_m_pos, 0);
            wr::<usize>(p, L::TableKeyIterator_m_index_in_group, 0);
            wr::<u32>(p, L::TableKeyIterator_m_table_key, 0x7fff_ffff);
        }
        k
    }
    unsafe fn get(&mut self, i: usize) -> u32 {
        table_keys_index(self.0.as_mut_ptr().cast(), i)
    }
}

/// `void Group::schema_to_json(std::ostream& out) const`
#[export_name = "_ZNK5realm5Group14schema_to_jsonERSo"]
pub unsafe extern "C-unwind" fn group_schema_to_json(this: *const u8, out: *mut Ostream) {
    check_attached(this);
    put(out, b"[");
    std_endl(out);
    let mut keys = TableKeys::new(this);
    let sz = group_size(this) as i32;
    for i in 0..sz {
        let key = keys.get(i as usize);
        let table = group_get_table(this, key);
        table_schema_to_json(crate::table_ref::const_table_ref_arrow(&table), out);
        if i < sz - 1 {
            put(out, b",");
        }
        std_endl(out);
    }
    put(out, b"]");
    std_endl(out);
}

/// `void Group::to_json(std::ostream& out, JSONOutputMode output_mode) const`
#[export_name = "_ZNK5realm5Group7to_jsonERSoNS_14JSONOutputModeE"]
pub unsafe extern "C-unwind" fn group_to_json(this: *const u8, out: *mut Ostream, mode: i32) {
    check_attached(this);
    put(out, b"{");
    std_endl(out);
    let mut keys = TableKeys::new(this);
    let mut first = true;
    let mut i = 0usize;
    while i < group_size(this) {
        let key = keys.get(i);
        let table = group_get_table(this, key);
        let t = crate::table_ref::const_table_ref_arrow(&table);
        if rd::<u8>(t, L::Table_m_table_type) != TABLE_TYPE_EMBEDDED {
            if !first {
                put(out, b",");
            }
            put(out, b"\"");
            put_string_data(out, table_get_class_name(crate::table_ref::const_table_ref_arrow(&table)));
            put(out, b"\"");
            put(out, b":");
            table_to_json(crate::table_ref::const_table_ref_arrow(&table), out, mode);
            std_endl(out);
            first = false;
        }
        i += 1;
    }
    put(out, b"}");
    std_endl(out);
}

const ITER_SIZE: usize = L::ClusterTreeIterator_SIZE;
const ITER_LEAF: usize = L::ClusterTreeIterator_m_leaf;
const ITER_KEY: usize = L::ClusterTreeIterator_m_key;

/// A local `ClusterTree::Iterator`; its leaf (a `Cluster` holding pointers into
/// the iterator) is destroyed in place on scope exit.
struct CtIter([u64; ITER_SIZE / 8]);
impl CtIter {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    fn key(&self) -> u64 {
        self.0[ITER_KEY / 8]
    }
}
impl Drop for CtIter {
    fn drop(&mut self) {
        unsafe { cluster_d1(self.ptr().add(ITER_LEAF)) }
    }
}

/// `void Table::to_json(std::ostream& out, JSONOutputMode output_mode) const`
#[export_name = "_ZNK5realm5Table7to_jsonERSoNS_14JSONOutputModeE"]
pub unsafe extern "C-unwind" fn table_to_json(this: *const u8, out: *mut Ostream, mode: i32) {
    // Represent table as list of objects
    put(out, b"[");
    let mut first = true;
    {
        let mut it = CtIter([0; ITER_SIZE / 8]);
        table_begin(it.ptr(), this);
        let mut end = CtIter([0; ITER_SIZE / 8]);
        table_end(end.ptr(), this);
        while it.key() != end.key() {
            let obj = ct_iterator_arrow(it.ptr());
            if first {
                first = false;
            } else {
                put(out, b",");
            }
            obj_to_json(obj, out, mode);
            ct_iterator_inc(it.ptr());
        }
        // the iterators are destroyed here, in place
    }
    put(out, b"]");
}

// ---------------------------------------------------------------------------
// Obj
// ---------------------------------------------------------------------------

/// A local `Obj`.
#[repr(C, align(8))]
struct ObjBuf([u8; L::Obj_SIZE]);

/// `Table::get_object(key)` (inline `ClusterTree::get`).
unsafe fn table_get_object(t: *const u8, key: i64) -> ObjBuf {
    let mut st = crate::table_view::ClusterState { split_key: 0, mem_addr: core::ptr::null_mut(), mem_ref: 0, index: usize::MAX };
    let root: *const u8 = rd(t, L::Table_m_clusters + L::ClusterTree_m_root);
    cluster_node_get(root, key, &mut st);
    let tr = cluster_tree_get_table_ref(t.add(L::Table_m_clusters));
    let mut obj = ObjBuf([0; L::Obj_SIZE]);
    obj_c1(obj.0.as_mut_ptr(), tr.m_table, tr.m_instance_version, st.mem_addr, st.mem_ref, key, st.index);
    obj
}

/// `Table::get_column_name(col)`: `m_spec.get_column_name(colkey2spec_ndx(col))`.
unsafe fn column_name(t: *const u8, col: i64) -> StringData {
    let leaf = (col as u64 & 0xffff) as usize;
    let spec_ndx = *(rd::<*const usize>(t, L::Table_m_leaf_ndx2spec_ndx)).add(leaf);
    crate::array_string_short::get(t.add(L::Table_m_spec + L::Spec_m_names), spec_ndx)
}

/// State captured by the `print_link` lambda.
struct PrintLink {
    this: *const u8,
    out: *mut Ostream,
    mode: i32,
    target_table: TableRefRepr,
    pk_col_key: i64,
}

/// `Obj::to_json(...)::{lambda(const Mixed&)#1}::operator()`
unsafe extern "C-unwind" fn print_link_cb(obj: *mut u8, val: *const Mixed) {
    let c = &mut *(obj as *mut PrintLink);
    let out = c.out;
    let val = &*val;
    let mut tt = c.target_table;
    let mut typed_link = false;
    if !crate::table_ref::const_table_ref_bool(&tt) {
        // It must be a typed link
        let my_table = crate::table_ref::table_ref_arrow(c.this as *const TableRefRepr);
        let g = table_get_parent_group(my_table);
        tt = group_get_table_mut(g, typed_link_table_key(val));
        typed_link = true;
    }
    let obj_key = if val.m_type == MT_TYPED_LINK { typed_link_obj_key(val) } else { val.w[0] as i64 };
    let mut closing: &[u8] = b"";

    let t = crate::table_ref::table_ref_arrow(&tt);
    if rd::<u8>(t, L::Table_m_table_type) == TABLE_TYPE_EMBEDDED {
        if c.mode == MODE_XJSON_PLUS {
            put(out, b"{ \"$embedded\": {");
            put(out, b"\"table\": \"");
            put_string_data(out, table_get_name(crate::table_ref::table_ref_arrow(&tt)));
            put(out, b"\", \"value\": ");
            closing = b"}}";
        }
        let o = table_get_object(crate::table_ref::table_ref_arrow(&tt), obj_key);
        obj_to_json(o.0.as_ptr(), out, c.mode);
    } else {
        c.pk_col_key = table_get_primary_key_column(crate::table_ref::table_ref_arrow(&tt));
        if c.mode == MODE_XJSON_PLUS || typed_link {
            put(out, b"{ \"$link\": {");
            put(out, b"\"table\": \"");
            put_string_data(out, table_get_class_name(crate::table_ref::table_ref_arrow(&tt)));
            put(out, b"\", \"key\": ");
            closing = b"}}";
        }
        if c.pk_col_key != NULL_COL_KEY {
            let mut pk = Mixed { m_type: 0, _pad: 0, w: [0, 0] };
            table_get_primary_key(&mut pk, crate::table_ref::table_ref_arrow(&tt), obj_key);
            mixed_to_json(&pk, out, c.mode);
        } else {
            ostream_insert_long(out, obj_key);
        }
    }
    put(out, closing);
}

/// `TableRef Group::get_table(TableKey)` (inline, non-const).
unsafe fn group_get_table_mut(g: *mut u8, key: u32) -> TableRefRepr {
    check_attached(g);
    let ndx = group_key2ndx_checked(g, key);
    let t = group_do_get_table(g, ndx);
    crate::table_ref::table_ref_unsafe_create(t)
}

/// `void Obj::to_json(std::ostream& out, JSONOutputMode output_mode) const`
#[export_name = "_ZNK5realm3Obj7to_jsonERSoNS_14JSONOutputModeE"]
pub unsafe extern "C-unwind" fn obj_to_json(this: *const u8, out: *mut Ostream, mode: i32) {
    let m_table = this.add(L::Obj_m_table) as *const TableRefRepr;
    let m_key: i64 = rd(this, L::Obj_m_key);
    let mut prefix_comma = false;
    put(out, b"{");
    if mode == MODE_JSON
        && table_get_primary_key_column(crate::table_ref::table_ref_arrow(m_table)) == NULL_COL_KEY
        && rd::<u8>(crate::table_ref::table_ref_arrow(m_table), L::Table_m_table_type) != TABLE_TYPE_EMBEDDED
    {
        prefix_comma = true;
        put(out, b"\"_key\":");
        ostream_insert_long(out, m_key);
    }

    // auto col_keys = m_table->get_column_keys(); for (auto ck : col_keys)
    let ct = crate::table_ref::const_table_ref_unsafe_create(crate::table_ref::table_ref_arrow(m_table));
    let col_count = |r: &TableRefRepr| -> usize {
        rd(crate::table_ref::const_table_ref_arrow(r), L::Table_m_spec + L::Spec_m_num_public_columns)
    };
    let end = col_count(&ct);
    let mut pos = 0usize;
    while pos != end {
        let ck = if pos < col_count(&ct) {
            spec_get_key(crate::table_ref::const_table_ref_arrow(&ct).add(L::Table_m_spec), pos)
        } else {
            NULL_COL_KEY
        };
        pos += 1;
        let ty = (ck >> COL_TYPE_SHIFT) & COL_TYPE_MASK;

        if prefix_comma {
            put(out, b",");
        }
        put(out, b"\"");
        put_string_data(out, column_name(crate::table_ref::table_ref_arrow(m_table), ck));
        put(out, b"\":");
        prefix_comma = true;

        let mut pl = PrintLink {
            this,
            out,
            mode,
            target_table: TableRefRepr { m_table: core::ptr::null_mut(), m_instance_version: 0 },
            pk_col_key: NULL_COL_KEY,
        };
        if ty == COL_TYPE_LINK {
            pl.target_table = obj_get_target_table(this, ck);
            pl.pk_col_key = table_get_primary_key_column(crate::table_ref::table_ref_arrow(&pl.target_table));
        }
        let f = FunctionRef { obj: (&mut pl as *mut PrintLink).cast(), call: print_link_cb as *const u8 };

        if ck & COL_ATTR_COLLECTION != 0 {
            // CollectionBasePtr is a std::shared_ptr<CollectionBase>.
            struct Shared([*mut u8; 2]);
            impl Drop for Shared {
                fn drop(&mut self) {
                    if !self.0[1].is_null() {
                        unsafe { sp_counted_base_release(self.0[1]) }
                    }
                }
            }
            let mut coll = Shared([core::ptr::null_mut(); 2]);
            obj_get_collection_ptr(&mut coll.0, this, ck);
            let c = coll.0[0];
            let to_json: unsafe extern "C-unwind" fn(*const u8, *mut Ostream, i32, FunctionRef) =
                core::mem::transmute(vfn(c, L::CollectionBase_to_json_VSLOT));
            to_json(c, out, mode, f);
            drop(coll);
        } else {
            let mut val = Mixed { m_type: 0, _pad: 0, w: [0, 0] };
            obj_get_any(&mut val, this, ck);
            if val.m_type != 0 {
                if val.m_type == MT_LINK || val.m_type == MT_TYPED_LINK {
                    print_link_cb(f.obj, &val);
                } else if val.m_type == MT_DICTIONARY {
                    let tr = *(m_table as *const TableRef);
                    let mut parent = DummyParent::new(tr, val.w[0] as usize);
                    let mut d = [0u64; crate::dictionary::SIZE / 8];
                    let dp = d.as_mut_ptr().cast::<u8>();
                    crate::dictionary::nested::ctor_parent(dp, parent.ptr(), 0);
                    struct D(*mut u8);
                    impl Drop for D {
                        fn drop(&mut self) {
                            unsafe { crate::dictionary::d2(self.0) }
                        }
                    }
                    let _g = D(dp);
                    dictionary_to_json(dp, out, mode, f);
                } else if val.m_type == MT_LIST {
                    let tr = *(m_table as *const TableRef);
                    let mut parent = DummyParent::new(tr, val.w[0] as usize);
                    let mut l = [0u64; crate::dictionary::nested::LST_SIZE / 8];
                    let lp = l.as_mut_ptr().cast::<u8>();
                    crate::dictionary::nested::lst_ctor_parent(lp, parent.ptr(), 0);
                    struct Lg(*mut u8);
                    impl Drop for Lg {
                        fn drop(&mut self) {
                            unsafe { crate::dictionary::nested::lst_mixed_d1(self.0) }
                        }
                    }
                    let _g = Lg(lp);
                    lst_mixed_to_json(lp, out, mode, f);
                } else {
                    mixed_to_json(&val, out, mode);
                }
            } else {
                put(out, b"null");
            }
        }
    }
    put(out, b"}");
}

#[inline]
unsafe fn vfn(obj: *const u8, byte_off: usize) -> *const u8 {
    let vt: *const u8 = rd(obj, 0);
    rd(vt, byte_off)
}
