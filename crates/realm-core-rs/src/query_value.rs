//! Port of `realm/query_value.cpp`: `TypeOfValue`, the value behind RQL's
//! `@type` operator (`mix.@type == 'int'`, `oi.@type == 'numeric'`).
//!
//! `TypeOfValue` is `{ int64_t m_attributes; }`, a bit set of `Attribute`s.
//! Results reach only query output, which the harness judges by stdout
//! (trace `queries_type`).
//!
//! Deviations, all off the traced paths:
//! * `attribute_map` is a Rust `static` table, not a `std::vector` built by a
//!   static initializer, so startup makes no heap allocation for it. During
//!   queries the heap use matches the C++: `get_single_from` resizes a
//!   `std::string` exactly as the C++ does.
//! * `to_string` builds its result in Rust and copies it into a fresh
//!   `std::string`. It skips the C++ temporaries (`std::vector`,
//!   `std::accumulate`, `util::format`), which are heap-visible, but no trace
//!   reaches it.
//! * `REALM_ASSERT_RELEASE` failures abort with no message
//!   (`util::terminate` prints one first).

use crate::abi::layout as L;
use crate::unicode::{std_string_dispose, std_string_from_bytes, std_string_init_resized};

#[repr(C)]
pub struct TypeOfValue {
    pub m_attributes: i64,
}
const _: () = assert!(core::mem::size_of::<TypeOfValue>() == L::TypeOfValue_SIZE);

// enum TypeOfValue::Attribute
const NULL: i64 = 0x0001;
const INT: i64 = 0x0002;
const DOUBLE: i64 = 0x0004;
const FLOAT: i64 = 0x0008;
const BOOL: i64 = 0x0010;
const TIMESTAMP: i64 = 0x0020;
const STRING: i64 = 0x0040;
const BINARY: i64 = 0x0080;
const UUID: i64 = 0x0100;
const OBJECT_ID: i64 = 0x0200;
const DECIMAL128: i64 = 0x0400;
const OBJECT_LINK: i64 = 0x0800;
const OBJECT: i64 = 0x1000;
const ARRAY: i64 = 0x2000;
const NUMERIC: i64 = INT + DOUBLE + FLOAT + DECIMAL128;
const COLLECTION: i64 = ARRAY + OBJECT;

/// `attribute_map`, in the C++ order (lookups and `to_string` take the first match).
static ATTRIBUTE_MAP: &[(&[u8], i64)] = &[
    (b"null", NULL),
    (b"int", INT),
    (b"integer", INT),
    (b"int16", INT),
    (b"int32", INT),
    (b"int64", INT),
    (b"short", INT),
    (b"long", INT),
    (b"byte", INT),
    (b"char", INT),
    (b"bool", BOOL),
    (b"boolean", BOOL),
    (b"string", STRING),
    (b"binary", BINARY),
    (b"data", BINARY),
    (b"bytearray", BINARY),
    (b"byte[]", BINARY),
    (b"date", TIMESTAMP),
    (b"datetimeoffset", TIMESTAMP),
    (b"timestamp", TIMESTAMP),
    (b"float", FLOAT),
    (b"double", DOUBLE),
    (b"decimal128", DECIMAL128),
    (b"decimal", DECIMAL128),
    (b"objectlink", OBJECT_LINK),
    (b"link", OBJECT_LINK),
    (b"objectid", OBJECT_ID),
    (b"uuid", UUID),
    (b"guid", UUID),
    (b"numeric", NUMERIC),
    (b"bindata", BINARY),
    (b"object", OBJECT),
    (b"dictionary", OBJECT),
    (b"array", ARRAY),
    (b"list", ARRAY),
    (b"collection", COLLECTION),
];

// DataType::Type (data_type.hpp)
const DT_INT: i32 = 0;
const DT_BOOL: i32 = 1;
const DT_STRING: i32 = 2;
const DT_BINARY: i32 = 4;
const DT_MIXED: i32 = 6;
const DT_TIMESTAMP: i32 = 8;
const DT_FLOAT: i32 = 9;
const DT_DOUBLE: i32 = 10;
const DT_DECIMAL: i32 = 11;
const DT_LINK: i32 = 12;
const DT_OBJECT_ID: i32 = 15;
const DT_TYPED_LINK: i32 = 16;
const DT_UUID: i32 = 17;

/// `DataType::is_valid()`
fn data_type_is_valid(t: i32) -> bool {
    matches!(
        t,
        DT_INT
            | DT_BOOL
            | DT_STRING
            | DT_BINARY
            | DT_MIXED
            | DT_TIMESTAMP
            | DT_FLOAT
            | DT_DOUBLE
            | DT_DECIMAL
            | DT_LINK
            | DT_OBJECT_ID
            | DT_TYPED_LINK
            | DT_UUID
    )
}

/// `DataType::operator util::Printable()` names (only for the error message).
fn data_type_name(t: i32) -> &'static [u8] {
    match t {
        DT_INT => b"type_Int",
        DT_BOOL => b"type_Bool",
        DT_STRING => b"type_String",
        DT_BINARY => b"type_Binary",
        DT_MIXED => b"type_Mixed",
        DT_TIMESTAMP => b"type_Timestamp",
        DT_FLOAT => b"type_Float",
        DT_DOUBLE => b"type_Double",
        DT_DECIMAL => b"type_Decimal",
        DT_LINK => b"type_Link",
        DT_OBJECT_ID => b"type_ObjectId",
        DT_TYPED_LINK => b"type_TypedLink",
        DT_UUID => b"type_UUID",
        3 => b"type_OldTable",
        7 => b"type_OldDateTime",
        18 => b"type_TypeOfValue",
        19 => b"type_List",
        20 => b"type_Set",
        21 => b"type_Dictionary",
        22 => b"type_Geospatial",
        _ => b"type_UNKNOWN",
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct StringData {
    data: *const u8,
    size: usize,
}

extern "C-unwind" {
    #[link_name = "_ZN5realm15InvalidArgumentC2ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
    fn invalid_argument_ctor_c2(this: *mut u8, code: i32, len: usize, ptr: *const u8);
    #[link_name = "_ZN5realm4util6formatB5cxx11EPKcSt16initializer_listINS0_9PrintableEE"]
    fn util_format(out: *mut u8, fmt: *const u8, list: *const u8, len: usize);
    #[link_name = "__cxa_throw"]
    fn cxa_throw(obj: *mut u8, tinfo: *const u8, dtor: unsafe extern "C" fn(*mut u8)) -> !;
}
extern "C" {
    #[link_name = "_ZN5realm4util9PrintableC1ENS_10StringDataE"]
    fn printable_from_string_data(this: *mut u8, s: StringData);
    #[link_name = "__cxa_allocate_exception"]
    fn cxa_allocate_exception(size: usize) -> *mut u8;
    #[link_name = "_ZTIN5realm12query_parser20InvalidQueryArgErrorE"]
    static TYPEINFO_INVALID_QUERY_ARG_ERROR: u8;
    #[link_name = "_ZTVN5realm12query_parser20InvalidQueryArgErrorE"]
    static VTABLE_INVALID_QUERY_ARG_ERROR: [*const u8; 0];
    #[link_name = "_ZN5realm12query_parser20InvalidQueryArgErrorD1Ev"]
    fn invalid_query_arg_error_d1(this: *mut u8);
}

/// `throw query_parser::InvalidQueryArgError(msg)`.
#[cold]
unsafe fn throw_invalid_query_arg(msg: &[u8]) -> ! {
    let e = cxa_allocate_exception(L::InvalidQueryArgError_SIZE);
    invalid_argument_ctor_c2(e, L::ErrorCodes_InvalidQueryArg, msg.len(), msg.as_ptr());
    *(e as *mut *const u8) = (&raw const VTABLE_INVALID_QUERY_ARG_ERROR).cast::<u8>().wrapping_add(16);
    cxa_throw(e, &raw const TYPEINFO_INVALID_QUERY_ARG_ERROR, invalid_query_arg_error_d1)
}

/// `throw InvalidQueryArgError(util::format(fmt, args...))` with StringData arguments.
#[cold]
unsafe fn throw_invalid_query_arg_fmt(fmt: &core::ffi::CStr, args: &[&[u8]]) -> ! {
    let mut printables = [[0u64; 4]; 2];
    for (i, a) in args.iter().enumerate() {
        printable_from_string_data(printables[i].as_mut_ptr().cast(), StringData { data: a.as_ptr(), size: a.len() });
    }
    let mut s = [0u64; L::StdString_SIZE / 8];
    let sp = s.as_mut_ptr().cast::<u8>();
    util_format(sp, fmt.as_ptr().cast(), printables.as_ptr().cast(), args.len());
    let ptr = *(sp.add(L::StdString_ptr) as *const *const u8);
    let len = *(sp.add(L::StdString_len) as *const usize);
    let msg = core::slice::from_raw_parts(ptr, len).to_vec();
    std_string_dispose(sp);
    throw_invalid_query_arg(&msg)
}

/// `get_single_from(std::string_view)`: case-insensitive (ASCII) lookup.
unsafe fn get_single_from(str_: &[u8]) -> i64 {
    // std::string lower_str; lower_str.resize(str.size()); std::transform(toLowerAscii)
    let mut lower = [0u8; L::StdString_SIZE];
    let p = std_string_init_resized(lower.as_mut_ptr(), str_.len());
    for (i, &c) in str_.iter().enumerate() {
        // toLowerAscii: isascii(c) && isupper(c) ? _tolower(c) : c ("C" locale)
        *p.add(i) = if c < 0x80 && c.is_ascii_uppercase() { c + 0x20 } else { c };
    }
    let lower_str = core::slice::from_raw_parts(p, str_.len());
    let found = ATTRIBUTE_MAP.iter().find(|(name, _)| *name == lower_str).map(|&(_, a)| a);
    std_string_dispose(lower.as_mut_ptr());
    match found {
        Some(a) => a,
        None => {
            let mut all_keys: Vec<u8> = ATTRIBUTE_MAP[0].0.to_vec();
            for (name, _) in &ATTRIBUTE_MAP[1..] {
                all_keys.extend_from_slice(b", ");
                all_keys.extend_from_slice(name);
            }
            throw_invalid_query_arg_fmt(
                c"Unable to parse the type attribute string '%1', supported case insensitive values are: [%2]",
                &[str_, &all_keys],
            )
        }
    }
}

/// `attribute_from(DataType)`
unsafe fn attribute_from(t: i32) -> i64 {
    match t {
        DT_INT => return INT,
        DT_BOOL => return BOOL,
        DT_STRING => return STRING,
        DT_BINARY => return BINARY,
        DT_MIXED => throw_invalid_query_arg(b"Cannot construct a strongly typed 'TypeOfValue' from ambiguous 'mixed'"),
        DT_TIMESTAMP => return TIMESTAMP,
        DT_FLOAT => return FLOAT,
        DT_DOUBLE => return DOUBLE,
        DT_DECIMAL => return DECIMAL128,
        DT_LINK => return OBJECT_LINK,
        DT_OBJECT_ID => return OBJECT_ID,
        DT_TYPED_LINK => return OBJECT_LINK,
        DT_UUID => return UUID,
        _ => {
            if t == L::DataType_Dictionary {
                return OBJECT;
            }
            if t == L::DataType_List {
                return ARRAY;
            }
        }
    }
    throw_invalid_query_arg_fmt(c"Invalid value '%1' cannot be converted to 'TypeOfValue'", &[data_type_name(t)])
}

/// `TypeOfValue::TypeOfValue(int64_t attributes)`
#[export_name = "_ZN5realm11TypeOfValueC1El"]
pub unsafe extern "C-unwind" fn ctor_attributes_c1(this: *mut TypeOfValue, attributes: i64) {
    ctor_attributes_c2(this, attributes)
}
#[export_name = "_ZN5realm11TypeOfValueC2El"]
pub unsafe extern "C-unwind" fn ctor_attributes_c2(this: *mut TypeOfValue, attributes: i64) {
    (*this).m_attributes = attributes;
    if attributes == 0 {
        throw_invalid_query_arg(b"Invalid value 0 found when converting to TypeOfValue; a type must be specified");
    }
}

/// `TypeOfValue::TypeOfValue(std::string_view attribute_tags)`. A string_view
/// is `{size_t len, const char* ptr}`, passed in two registers.
#[export_name = "_ZN5realm11TypeOfValueC1ESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn ctor_tags_c1(this: *mut TypeOfValue, len: usize, ptr: *const u8) {
    ctor_tags_c2(this, len, ptr)
}
#[export_name = "_ZN5realm11TypeOfValueC2ESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn ctor_tags_c2(this: *mut TypeOfValue, len: usize, ptr: *const u8) {
    let s = if len == 0 { &[][..] } else { core::slice::from_raw_parts(ptr, len) };
    (*this).m_attributes = get_single_from(s);
}

/// `TypeOfValue(const Mixed&)`: null, or `attribute_from(value.get_type())`
/// where `get_type()` is `DataType(m_type - 1)`.
unsafe fn from_mixed(value: *const u8) -> i64 {
    let m_type = *(value.add(L::Mixed_m_type) as *const i32);
    if m_type == 0 {
        return NULL;
    }
    attribute_from(m_type - 1)
}

#[export_name = "_ZN5realm11TypeOfValueC1ERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn ctor_mixed_c1(this: *mut TypeOfValue, value: *const u8) {
    (*this).m_attributes = from_mixed(value);
}
#[export_name = "_ZN5realm11TypeOfValueC2ERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn ctor_mixed_c2(this: *mut TypeOfValue, value: *const u8) {
    (*this).m_attributes = from_mixed(value);
}

/// `TypeOfValue(const ColKey&)`: `DataType(col_key.get_type())`, where the
/// column type is `(unsigned(value) >> 16) & 0x3F`.
unsafe fn from_col_key(col_key: *const i64) -> i64 {
    let col_type = ((*col_key as u64 as u32) >> 16) as i32 & 0x3F;
    if col_type == DT_MIXED || !data_type_is_valid(col_type) {
        // REALM_ASSERT_RELEASE(col_type != col_type_Mixed / data_type.is_valid())
        std::process::abort();
    }
    attribute_from(col_type)
}

#[export_name = "_ZN5realm11TypeOfValueC1ERKNS_6ColKeyE"]
pub unsafe extern "C-unwind" fn ctor_col_key_c1(this: *mut TypeOfValue, col_key: *const i64) {
    (*this).m_attributes = from_col_key(col_key);
}
#[export_name = "_ZN5realm11TypeOfValueC2ERKNS_6ColKeyE"]
pub unsafe extern "C-unwind" fn ctor_col_key_c2(this: *mut TypeOfValue, col_key: *const i64) {
    (*this).m_attributes = from_col_key(col_key);
}

unsafe fn from_data_type(t: *const i32) -> i64 {
    if !data_type_is_valid(*t) {
        std::process::abort(); // REALM_ASSERT_RELEASE(data_type.is_valid())
    }
    attribute_from(*t)
}

#[export_name = "_ZN5realm11TypeOfValueC1ERKNS_8DataTypeE"]
pub unsafe extern "C-unwind" fn ctor_data_type_c1(this: *mut TypeOfValue, t: *const i32) {
    (*this).m_attributes = from_data_type(t);
}
#[export_name = "_ZN5realm11TypeOfValueC2ERKNS_8DataTypeE"]
pub unsafe extern "C-unwind" fn ctor_data_type_c2(this: *mut TypeOfValue, t: *const i32) {
    (*this).m_attributes = from_data_type(t);
}

/// `bool TypeOfValue::matches(const Mixed& value) const`
#[export_name = "_ZNK5realm11TypeOfValue7matchesERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn matches(this: *const TypeOfValue, value: *const u8) -> bool {
    ((*this).m_attributes & from_mixed(value)) != 0
}

fn attribute_name_of(att: i64) -> Option<&'static [u8]> {
    ATTRIBUTE_MAP.iter().find(|&&(_, a)| a == att).map(|&(n, _)| n)
}

/// `std::string TypeOfValue::to_string() const` (sret). See the module doc
/// for the heap deviation.
#[export_name = "_ZNK5realm11TypeOfValue9to_stringB5cxx11Ev"]
pub unsafe extern "C" fn to_string(out: *mut u8, this: *const TypeOfValue) -> *mut u8 {
    let att = (*this).m_attributes;
    if let Some(v) = attribute_name_of(att) {
        std_string_from_bytes(out, v);
        return out;
    }
    let mut values: Vec<&[u8]> = Vec::new();
    let mut bit_to_check: i64 = 1;
    while bit_to_check <= att {
        if att & bit_to_check != 0 {
            match attribute_name_of(bit_to_check) {
                Some(v) => values.push(v),
                None => std::process::abort(), // REALM_ASSERT_RELEASE_EX(val, bit_to_check)
            }
        }
        bit_to_check = bit_to_check.wrapping_shl(1);
    }
    if values.is_empty() {
        std::process::abort(); // REALM_ASSERT_RELEASE(values.size() > 0)
    }
    if values.len() == 1 {
        std_string_from_bytes(out, values[0]);
    } else {
        let mut s: Vec<u8> = b"{".to_vec();
        s.extend_from_slice(values[0]);
        for v in &values[1..] {
            s.extend_from_slice(b", ");
            s.extend_from_slice(v);
        }
        s.push(b'}');
        std_string_from_bytes(out, &s);
    }
    out
}
