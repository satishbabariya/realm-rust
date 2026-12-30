//! The arguments of a query, and `ParserDriver::get_arg_for_*`.
//!
//! C++ has a class `Arguments` with a virtual function for each type. The C API is the only one that gives arguments, so
//! [`Arguments`] reads them from the array of its user.

use super::*;
use crate::abi::decimal::Decimal128;
use crate::array_timestamp::Timestamp;
use crate::c_api::conversion::{
    from_capi, RealmValue, RLM_TYPE_BINARY, RLM_TYPE_BOOL, RLM_TYPE_DECIMAL128, RLM_TYPE_DICTIONARY, RLM_TYPE_DOUBLE,
    RLM_TYPE_FLOAT, RLM_TYPE_INT, RLM_TYPE_LINK, RLM_TYPE_LIST, RLM_TYPE_NULL, RLM_TYPE_OBJECT_ID, RLM_TYPE_STRING,
    RLM_TYPE_TIMESTAMP, RLM_TYPE_UUID,
};
use crate::obj::{mixed_int, mixed_key, mixed_null, mixed_string, mixed_timestamp};
use crate::query::q_build::{ObjectIdArg, UuidArg};
use crate::types::StringData;

pub(crate) const TYPE_INT: i32 = 0;
pub(crate) const TYPE_BOOL: i32 = 1;
pub(crate) const TYPE_STRING: i32 = 2;
pub(crate) const TYPE_BINARY: i32 = 4;
pub(crate) const TYPE_TIMESTAMP: i32 = 8;
pub(crate) const TYPE_FLOAT: i32 = 9;
pub(crate) const TYPE_DOUBLE: i32 = 10;
pub(crate) const TYPE_DECIMAL: i32 = 11;
pub(crate) const TYPE_LINK: i32 = 12;
pub(crate) const TYPE_OBJECTID: i32 = 15;
pub(crate) const TYPE_UUID: i32 = 17;
const TYPE_LIST: i32 = 19;
const TYPE_DICTIONARY: i32 = 21;

/// `realm_query_arg_t`
#[repr(C)]
pub struct QueryArg {
    nb_args: usize,
    is_list: bool,
    arg: *const RealmValue,
}
const _: () = assert!(size_of::<QueryArg>() == 0x18 && core::mem::offset_of!(QueryArg, arg) == 0x10);

/// `std::vector<Mixed>::max_size()`.
const MIXED_VEC_MAX: usize = isize::MAX as usize / size_of::<Mixed>();

/// What a query string can use as `$0`, `$1`, ...
///
/// Every value in them can be read (see [`Arguments::from_raw`]).
#[derive(Clone, Copy)]
pub(crate) enum Arguments<'a> {
    /// The string cannot have arguments (`NoArguments`).
    NotAllowed,
    Given(&'a [QueryArg]),
}

/// An argument that is not null and not a list.
pub(crate) enum Argument {
    Int(i64),
    Bool(bool),
    String(StringData),
    Binary(StringData),
    Timestamp(Timestamp),
    Float(f32),
    Double(f64),
    Decimal(Decimal128),
    /// The key of the object. Its table is not used.
    Link(i64),
    ObjectId(ObjectIdArg),
    Uuid(UuidArg),
    List,
    Dictionary,
}

impl Arguments<'_> {
    /// # Safety
    /// `args` must have `count` arguments, which stay as they are during `'a`. Each must have `nb_args` values, or one
    /// if it is not a list. What the type of a value says must be initialized, and its text or bytes must be readable.
    pub(crate) unsafe fn from_raw(args: *const QueryArg, count: usize) -> Self {
        // SAFETY: same contract.
        Arguments::Given(if count == 0 { &[] } else { unsafe { core::slice::from_raw_parts(args, count) } })
    }

    /// Throws if there is no such argument.
    fn argument(&self, ndx: usize) -> &QueryArg {
        let Arguments::Given(args) = self else {
            throw_lit(QErr::Arg, b"Attempt to retreive an argument when no arguments were given")
        };
        if let Some(argument) = args.get(ndx) {
            return argument;
        }
        if args.is_empty() {
            let fmt = c"Request for argument at index %1 but no arguments are provided";
            throw_fmt(QErr::Arg, fmt, || [p_u(ndx as u64)])
        }
        let verb: &[u8] = if args.len() == 1 { b" is" } else { b"s are" };
        let fmt = c"Request for argument at index %1 but only %2 argument%3 provided";
        throw_fmt(QErr::Arg, fmt, || [p_u(ndx as u64), p_u(args.len() as u64), p_sv(verb)])
    }

    pub(crate) fn is_list(&self, ndx: usize) -> bool {
        self.argument(ndx).is_list
    }

    pub(crate) fn is_null(&self, ndx: usize) -> bool {
        let argument = self.argument(ndx);
        // SAFETY: an argument that is not a list has a value.
        !argument.is_list && unsafe { (*argument.arg).ty } == RLM_TYPE_NULL
    }

    /// The values of a list.
    pub(crate) fn list(&self, ndx: usize) -> Vec<Mixed> {
        let argument = self.argument(ndx);
        if argument.nb_args > MIXED_VEC_MAX {
            crate::throw::throw_length_error(b"vector::reserve")
        }
        // SAFETY: a list has `nb_args` values.
        (0..argument.nb_args).map(|i| unsafe { from_capi(argument.arg.add(i).read()) }).collect()
    }

    /// The argument, which must not be null.
    pub(crate) fn get(&self, ndx: usize) -> Argument {
        // SAFETY: the argument has a value.
        let value = unsafe { &*self.argument(ndx).arg };
        let payload = value.u.as_ptr().cast::<u8>();
        // SAFETY: (all readers) the type says that the bytes that are read are initialized. They are in the payload.
        let u64_at = |offset| unsafe { payload.add(offset).cast::<u64>().read_unaligned() };
        // SAFETY: as above.
        let u32_at = |offset| unsafe { payload.add(offset).cast::<u32>().read_unaligned() };
        let bytes = || StringData { data: u64_at(0) as *const u8, size: u64_at(8) as usize };
        match value.ty {
            RLM_TYPE_NULL => crate::terminate::terminate(
                c"Query parser did not call is_argument_null()",
                concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/query.cpp"),
                146,
            ),
            RLM_TYPE_INT => Argument::Int(u64_at(0) as i64),
            // SAFETY: as above.
            RLM_TYPE_BOOL => Argument::Bool(unsafe { *payload } != 0),
            RLM_TYPE_STRING => Argument::String(bytes()),
            RLM_TYPE_BINARY => Argument::Binary(bytes()),
            RLM_TYPE_TIMESTAMP => Argument::Timestamp(Timestamp {
                seconds: u64_at(0) as i64,
                nanoseconds: u32_at(8) as i32,
                is_null: false,
            }),
            RLM_TYPE_FLOAT => Argument::Float(f32::from_bits(u32_at(0))),
            RLM_TYPE_DOUBLE => Argument::Double(f64::from_bits(u64_at(0))),
            RLM_TYPE_DECIMAL128 => Argument::Decimal(Decimal128 { w: [u64_at(0), u64_at(8)] }),
            RLM_TYPE_LINK => Argument::Link(u64_at(8) as i64),
            // SAFETY: as above.
            RLM_TYPE_OBJECT_ID => Argument::ObjectId(unsafe { payload.cast::<ObjectIdArg>().read_unaligned() }),
            // SAFETY: as above.
            RLM_TYPE_UUID => Argument::Uuid(unsafe { payload.cast::<UuidArg>().read_unaligned() }),
            RLM_TYPE_LIST => Argument::List,
            RLM_TYPE_DICTIONARY => Argument::Dictionary,
            _ => crate::obj::throw_logic_error(crate::error_codes::code::TypeMismatch, b"Unsupported type"),
        }
    }
}

impl Argument {
    /// The `DataType`.
    pub(crate) fn data_type(&self) -> i32 {
        match self {
            Argument::Int(_) => TYPE_INT,
            Argument::Bool(_) => TYPE_BOOL,
            Argument::String(_) => TYPE_STRING,
            Argument::Binary(_) => TYPE_BINARY,
            Argument::Timestamp(_) => TYPE_TIMESTAMP,
            Argument::Float(_) => TYPE_FLOAT,
            Argument::Double(_) => TYPE_DOUBLE,
            Argument::Decimal(_) => TYPE_DECIMAL,
            Argument::Link(_) => TYPE_LINK,
            Argument::ObjectId(_) => TYPE_OBJECTID,
            Argument::Uuid(_) => TYPE_UUID,
            Argument::List => TYPE_LIST,
            Argument::Dictionary => TYPE_DICTIONARY,
        }
    }

    /// `mixed_for_argument`. It is null for a collection, and for the null value of the type.
    pub(crate) fn to_mixed(&self) -> Mixed {
        match *self {
            Argument::Int(value) => mixed_int(value),
            Argument::Bool(value) => Mixed::from_bool(value),
            Argument::String(value) => mixed_string(value),
            Argument::Binary(value) if value.data.is_null() => mixed_null(),
            Argument::Binary(value) => Mixed::new(TYPE_BINARY, [value.data as u64, value.size as u64]),
            Argument::Timestamp(value) => mixed_timestamp(value),
            Argument::Float(value) => crate::table::aggregates::mixed_float(value),
            Argument::Double(value) => crate::table::aggregates::mixed_double(value),
            Argument::Decimal(value) => mixed_dec(value),
            Argument::Link(key) => mixed_key(key),
            Argument::ObjectId(value) => mixed_objectid(value),
            Argument::Uuid(value) => mixed_uuid(value),
            Argument::List | Argument::Dictionary => mixed_null(),
        }
    }
}

pub(crate) fn mixed_objectid(o: ObjectIdArg) -> Mixed {
    let mut m = Mixed { m_type: (TYPE_OBJECTID + 1) as u32, _pad: 0, w: [0; 2] };
    // SAFETY: the 12 bytes of an ObjectId fit in the 16-byte payload.
    unsafe { core::ptr::write_unaligned(m.w.as_mut_ptr().cast::<ObjectIdArg>(), o) };
    m
}
pub(crate) fn mixed_uuid(u: UuidArg) -> Mixed {
    let mut m = Mixed { m_type: (TYPE_UUID + 1) as u32, _pad: 0, w: [0; 2] };
    // SAFETY: the 16 bytes of a UUID fill the payload.
    unsafe { core::ptr::write_unaligned(m.w.as_mut_ptr().cast::<UuidArg>(), u) };
    m
}
pub(crate) fn mixed_dec(d: Decimal128) -> Mixed {
    crate::query_expression::columns::mixed_decimal(d.w)
}
// --- ParserDriver::get_arg_for_* ---------------------------------------------

/// `PathElement ParserDriver::get_arg_for_index(const std::string& i)`
///
/// # Safety
///
/// `ret` is storage for the returned `PathElement`, `drv` points to a live
/// `ParserDriver` and `i` to a live `std::string` naming an argument.
pub unsafe extern "C-unwind" fn get_arg_for_index(ret: *mut u8, drv: *mut u8, i: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let n = arg_number(i, 1);
        let a = drv_args(drv);
        if a.is_null(n) || a.is_list(n) {
            throw_lit(QErr::Query, b"Invalid index parameter");
        }
        match a.get(n) {
            Argument::Int(index) => {
                wr(ret, 0, index as usize);
                wr::<i32>(ret, L::PathElement_m_type, L::PathElement_Type_index);
            }
            Argument::String(key) => {
                std_string_from_bytes(ret, key.as_bytes().unwrap_or_default());
                wr::<i32>(ret, L::PathElement_m_type, L::PathElement_Type_key);
            }
            _ => throw_lit(QErr::Query, b"Invalid index type"),
        }
        ret
    }
}

/// `std::string ParserDriver::get_arg_for_key_path(const std::string& i)`
///
/// # Safety
///
/// `ret` is storage for the returned `std::string`, `drv` points to a live
/// `ParserDriver` and `i` to a live `std::string` naming an argument.
pub unsafe extern "C-unwind" fn get_arg_for_key_path(ret: *mut u8, drv: *mut u8, i: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let n = arg_number(i, 2);
        let a = drv_args(drv);
        if a.is_null(n) || a.is_list(n) {
            throw_fmt(QErr::Arg, c"Null or list cannot be used for parameter '%1'", || [p_str(i)]);
        }
        let argument = a.get(n);
        let Argument::String(path) = argument else {
            throw_fmt(QErr::Arg, c"Invalid index type for '%1'. Expected a string, but found type '%2'", || {
                [p_str(i), p_cstr(type_name(argument.data_type()))]
            });
        };
        std_string_from_bytes(ret, path.as_bytes().unwrap_or_default());
        ret
    }
}

/// `double ParserDriver::get_arg_for_coordinate(const std::string& str)`
///
/// # Safety
///
/// `drv` points to a live `ParserDriver` and `s` to a live `std::string`
/// naming an argument.
pub unsafe extern "C-unwind" fn get_arg_for_coordinate(drv: *mut u8, s: *const u8) -> f64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let n = arg_number(s, 1);
        let a = drv_args(drv);
        if a.is_null(n) {
            throw_fmt(QErr::Query, c"NULL cannot be used in coordinate at argument '%1'", || [p_str(s)]);
        }
        if a.is_list(n) {
            throw_fmt(QErr::Query, c"A list cannot be used in a coordinate at argument '%1'", || [p_str(s)]);
        }
        match a.get(n) {
            Argument::Int(value) => value as f64,
            Argument::Double(value) => value,
            Argument::Float(value) => value.into(),
            other => throw_fmt(QErr::Query, c"Invalid parameter '%1' used in coordinate at argument '%2'", || {
                [p_cstr(type_name(other.data_type())), p_str(s)]
            }),
        }
    }
}
