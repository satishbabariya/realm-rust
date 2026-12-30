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
use crate::obj::{mixed_decimal, mixed_int, mixed_key, mixed_null, mixed_string, mixed_timestamp};
use crate::types::{data_type, Mixed};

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
    ObjectId([u8; 12]),
    Uuid([u8; 16]),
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
            throw_text(QueryError::Argument, b"Attempt to retreive an argument when no arguments were given")
        };
        if let Some(argument) = args.get(ndx) {
            return argument;
        }
        if args.is_empty() {
            let fmt = c"Request for argument at index %1 but no arguments are provided";
            throw_fmt(QueryError::Argument, fmt, &[Printable::uint(ndx as u64)])
        }
        let verb: &[u8] = if args.len() == 1 { b" is" } else { b"s are" };
        let fmt = c"Request for argument at index %1 but only %2 argument%3 provided";
        let count = Printable::uint(args.len() as u64);
        throw_fmt(QueryError::Argument, fmt, &[Printable::uint(ndx as u64), count, Printable::bytes(verb)])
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
            RLM_TYPE_OBJECT_ID => Argument::ObjectId(unsafe { payload.cast::<[u8; 12]>().read_unaligned() }),
            // SAFETY: as above.
            RLM_TYPE_UUID => Argument::Uuid(unsafe { payload.cast::<[u8; 16]>().read_unaligned() }),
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
            Argument::Int(_) => data_type::INT,
            Argument::Bool(_) => data_type::BOOL,
            Argument::String(_) => data_type::STRING,
            Argument::Binary(_) => data_type::BINARY,
            Argument::Timestamp(_) => data_type::TIMESTAMP,
            Argument::Float(_) => data_type::FLOAT,
            Argument::Double(_) => data_type::DOUBLE,
            Argument::Decimal(_) => data_type::DECIMAL,
            Argument::Link(_) => data_type::LINK,
            Argument::ObjectId(_) => data_type::OBJECT_ID,
            Argument::Uuid(_) => data_type::UUID,
            Argument::List => data_type::LIST,
            Argument::Dictionary => data_type::DICTIONARY,
        }
    }

    /// `mixed_for_argument`. It is null for a collection, and for the null value of the type.
    pub(crate) fn to_mixed(&self) -> Mixed {
        match *self {
            Argument::Int(value) => mixed_int(value),
            Argument::Bool(value) => Mixed::from_bool(value),
            Argument::String(value) => mixed_string(value),
            Argument::Binary(value) if value.data.is_null() => mixed_null(),
            Argument::Binary(value) => Mixed::new(data_type::BINARY, [value.data as u64, value.size as u64]),
            Argument::Timestamp(value) => mixed_timestamp(value),
            Argument::Float(value) => crate::table::aggregates::mixed_float(value),
            Argument::Double(value) => crate::table::aggregates::mixed_double(value),
            Argument::Decimal(value) => mixed_decimal(value),
            Argument::Link(key) => mixed_key(key),
            Argument::ObjectId(value) => mixed_of_bytes(data_type::OBJECT_ID, &value),
            Argument::Uuid(value) => mixed_of_bytes(data_type::UUID, &value),
            Argument::List | Argument::Dictionary => mixed_null(),
        }
    }
}

/// A `Mixed` with an object id or a UUID.
pub(super) fn mixed_of_bytes(data_type: i32, bytes: &[u8]) -> Mixed {
    let mut payload = [0; 16];
    payload[..bytes.len()].copy_from_slice(bytes);
    let payload = u128::from_le_bytes(payload);
    Mixed::new(data_type, [payload as u64, (payload >> 64) as u64])
}

/// `size_t(strtol(text, nullptr, 10))`, for text that has only digits.
pub(super) fn parse_number(digits: &[u8]) -> usize {
    let value = digits.iter().map_while(|&c| char::from(c).to_digit(10)).fold(0i64, |value, digit| {
        value.saturating_mul(10).saturating_add(digit.into())
    });
    value as usize
}

impl Arguments<'_> {
    /// `get_arg_for_index(text)`, for text like `$0`.
    pub(super) fn get_path_item(&self, text: &[u8]) -> PathItem {
        let ndx = parse_number(&text[1..]);
        if self.is_null(ndx) || self.is_list(ndx) {
            throw_text(QueryError::Query, b"Invalid index parameter");
        }
        match self.get(ndx) {
            Argument::Int(index) => PathItem::Index(index as usize),
            Argument::String(key) => PathItem::Key(self.bytes(key).to_vec()),
            _ => throw_text(QueryError::Query, b"Invalid index type"),
        }
    }

    /// `get_arg_for_key_path(text)`, for text like `$K0`.
    pub(super) fn get_key_path(&self, text: &[u8]) -> &[u8] {
        let ndx = parse_number(&text[2..]);
        if self.is_null(ndx) || self.is_list(ndx) {
            let fmt = c"Null or list cannot be used for parameter '%1'";
            throw_fmt(QueryError::Argument, fmt, &[Printable::bytes(text)]);
        }
        let argument = self.get(ndx);
        let Argument::String(path) = argument else {
            let fmt = c"Invalid index type for '%1'. Expected a string, but found type '%2'";
            throw_fmt(QueryError::Argument, fmt, &[Printable::bytes(text), type_name(argument.data_type())]);
        };
        self.bytes(path)
    }

    /// `get_arg_for_coordinate(text)`, for text like `$0`.
    pub(super) fn get_coordinate(&self, text: &[u8]) -> f64 {
        let ndx = parse_number(&text[1..]);
        if self.is_null(ndx) {
            let fmt = c"NULL cannot be used in coordinate at argument '%1'";
            throw_fmt(QueryError::Query, fmt, &[Printable::bytes(text)]);
        }
        if self.is_list(ndx) {
            let fmt = c"A list cannot be used in a coordinate at argument '%1'";
            throw_fmt(QueryError::Query, fmt, &[Printable::bytes(text)]);
        }
        match self.get(ndx) {
            Argument::Int(value) => value as f64,
            Argument::Double(value) => value,
            Argument::Float(value) => value.into(),
            other => {
                let fmt = c"Invalid parameter '%1' used in coordinate at argument '%2'";
                throw_fmt(QueryError::Query, fmt, &[type_name(other.data_type()), Printable::bytes(text)])
            }
        }
    }

    /// The bytes of a string argument. Null has none.
    pub(super) fn bytes(&self, string: StringData) -> &[u8] {
        // SAFETY: the text of an argument can be read for as long as the arguments are borrowed.
        unsafe { string.as_bytes() }.unwrap_or_default()
    }
}
