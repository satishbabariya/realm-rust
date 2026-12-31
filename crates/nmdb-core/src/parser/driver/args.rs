//! The arguments of a query, and `ParserDriver::get_arg_for_*`.
//!
//! C++ has a class `Arguments` with a virtual function for each type. The C API is the only one that gives arguments, so
//! [`Arguments`] reads them from the array of its user.

use super::*;
use crate::c_api::conversion::{
    from_capi, RealmValue, RLM_TYPE_BINARY, RLM_TYPE_BOOL, RLM_TYPE_DECIMAL128, RLM_TYPE_DICTIONARY, RLM_TYPE_DOUBLE,
    RLM_TYPE_FLOAT, RLM_TYPE_INT, RLM_TYPE_LINK, RLM_TYPE_LIST, RLM_TYPE_NULL, RLM_TYPE_OBJECT_ID, RLM_TYPE_STRING,
    RLM_TYPE_TIMESTAMP, RLM_TYPE_UUID,
};
use crate::obj::mixed_key;
use crate::types::{data_type, Mixed};

/// `realm_query_arg_t`
#[repr(C)]
pub struct QueryArg {
    nb_args: usize,
    is_list: bool,
    arg: *const RealmValue,
}
const _: () = assert!(size_of::<QueryArg>() == 0x18 && core::mem::offset_of!(QueryArg, arg) == 0x10);

impl QueryArg {
    /// One value, which must stay where it is as long as this is used.
    pub(crate) fn of(value: &RealmValue) -> Self {
        QueryArg { nb_args: 1, is_list: false, arg: value }
    }
}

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
pub(crate) struct Argument<'a> {
    pub(crate) data_type: i32,
    /// The value. It is null for a collection, and for the null value of the type.
    pub(crate) value: Mixed<'a>,
}

impl<'a> Arguments<'a> {
    /// # Safety
    /// `args` must have `count` arguments, which stay as they are during `'a`. Each must have `nb_args` values, or one
    /// if it is not a list. What the type of a value says must be initialized, and its text or bytes must be readable.
    pub(crate) unsafe fn from_raw(args: *const QueryArg, count: usize) -> Self {
        // SAFETY: same contract.
        Arguments::Given(if count == 0 { &[] } else { unsafe { core::slice::from_raw_parts(args, count) } })
    }

    /// An error if there is no such argument.
    fn argument(&self, ndx: usize) -> Result<&'a QueryArg> {
        let Arguments::Given(args) = self else {
            return Err(error_text(
                QueryError::Argument,
                b"Attempt to retreive an argument when no arguments were given",
            ));
        };
        if let Some(argument) = args.get(ndx) {
            return Ok(argument);
        }
        if args.is_empty() {
            let fmt = c"Request for argument at index %1 but no arguments are provided";
            return Err(error_fmt(QueryError::Argument, fmt, &[Printable::uint(ndx as u64)]));
        }
        let verb: &[u8] = if args.len() == 1 { b" is" } else { b"s are" };
        let fmt = c"Request for argument at index %1 but only %2 argument%3 provided";
        let count = Printable::uint(args.len() as u64);
        Err(error_fmt(QueryError::Argument, fmt, &[Printable::uint(ndx as u64), count, Printable::bytes(verb)]))
    }

    pub(crate) fn is_list(&self, ndx: usize) -> Result<bool> {
        Ok(self.argument(ndx)?.is_list)
    }

    pub(crate) fn is_null(&self, ndx: usize) -> Result<bool> {
        let argument = self.argument(ndx)?;
        // SAFETY: an argument that is not a list has a value.
        Ok(!argument.is_list && unsafe { (*argument.arg).ty } == RLM_TYPE_NULL)
    }

    /// The values of a list.
    pub(crate) fn list(&self, ndx: usize) -> Result<Vec<Mixed<'a>>> {
        let argument = self.argument(ndx)?;
        if argument.nb_args > MIXED_VEC_MAX {
            return Err(Error::foreign(Class::StdLogicError, b"vector::reserve"));
        }
        // SAFETY: a list has `nb_args` values.
        Ok((0..argument.nb_args).map(|i| unsafe { from_capi(argument.arg.add(i).read()) }).collect())
    }

    /// The argument, which must not be null.
    pub(crate) fn get(&self, ndx: usize) -> Result<Argument<'a>> {
        // SAFETY: the argument has a value.
        let value = unsafe { *self.argument(ndx)?.arg };
        let data_type = match value.ty {
            RLM_TYPE_NULL => crate::terminate::terminate(
                c"Query parser did not call is_argument_null()",
                concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/query.cpp"),
                146,
            ),
            RLM_TYPE_INT => data_type::INT,
            RLM_TYPE_BOOL => data_type::BOOL,
            RLM_TYPE_STRING => data_type::STRING,
            RLM_TYPE_BINARY => data_type::BINARY,
            RLM_TYPE_TIMESTAMP => data_type::TIMESTAMP,
            RLM_TYPE_FLOAT => data_type::FLOAT,
            RLM_TYPE_DOUBLE => data_type::DOUBLE,
            RLM_TYPE_DECIMAL128 => data_type::DECIMAL,
            RLM_TYPE_LINK => data_type::LINK,
            RLM_TYPE_OBJECT_ID => data_type::OBJECT_ID,
            RLM_TYPE_UUID => data_type::UUID,
            RLM_TYPE_LIST => data_type::LIST,
            RLM_TYPE_DICTIONARY => data_type::DICTIONARY,
            _ => {
                let code = crate::error_codes::code::TypeMismatch;
                return Err(Error::new(Class::LogicError, code, b"Unsupported type"));
            }
        };
        let value = match data_type {
            data_type::LIST | data_type::DICTIONARY => Mixed::Null,
            // SAFETY: this is a link. Its table is not used.
            data_type::LINK => mixed_key(unsafe { value.value.link.target }),
            // SAFETY: the arguments have valid values as long as they are borrowed.
            _ => unsafe { from_capi(value) },
        };
        Ok(Argument { data_type, value })
    }
}

/// `size_t(strtol(text, nullptr, 10))`, for text that has only digits.
pub(super) fn parse_number(digits: &[u8]) -> usize {
    let value = digits.iter().map_while(|&c| char::from(c).to_digit(10)).fold(0i64, |value, digit| {
        value.saturating_mul(10).saturating_add(digit.into())
    });
    value as usize
}

impl<'a> Arguments<'a> {
    /// `get_arg_for_index(text)`, for text like `$0`.
    pub(super) fn get_path_item(&self, text: &[u8]) -> Result<PathItem> {
        let ndx = parse_number(&text[1..]);
        if self.is_null(ndx)? || self.is_list(ndx)? {
            return Err(error_text(QueryError::Query, b"Invalid index parameter"));
        }
        let argument = self.get(ndx)?;
        Ok(match argument.value {
            Mixed::Int(index) => PathItem::Index(index as usize),
            _ if argument.data_type == data_type::STRING => PathItem::Key(argument.value.bytes().unwrap_or_default().to_vec()),
            _ => return Err(error_text(QueryError::Query, b"Invalid index type")),
        })
    }

    /// `get_arg_for_key_path(text)`, for text like `$K0`.
    pub(super) fn get_key_path(&self, text: &[u8]) -> Result<&'a [u8]> {
        let ndx = parse_number(&text[2..]);
        if self.is_null(ndx)? || self.is_list(ndx)? {
            let fmt = c"Null or list cannot be used for parameter '%1'";
            return Err(error_fmt(QueryError::Argument, fmt, &[Printable::bytes(text)]));
        }
        let argument = self.get(ndx)?;
        if argument.data_type != data_type::STRING {
            let fmt = c"Invalid index type for '%1'. Expected a string, but found type '%2'";
            return Err(error_fmt(QueryError::Argument, fmt, &[Printable::bytes(text), type_name(argument.data_type)]));
        }
        Ok(argument.value.bytes().unwrap_or_default())
    }

    /// `get_arg_for_coordinate(text)`, for text like `$0`.
    pub(super) fn get_coordinate(&self, text: &[u8]) -> Result<f64> {
        let ndx = parse_number(&text[1..]);
        if self.is_null(ndx)? {
            let fmt = c"NULL cannot be used in coordinate at argument '%1'";
            return Err(error_fmt(QueryError::Query, fmt, &[Printable::bytes(text)]));
        }
        if self.is_list(ndx)? {
            let fmt = c"A list cannot be used in a coordinate at argument '%1'";
            return Err(error_fmt(QueryError::Query, fmt, &[Printable::bytes(text)]));
        }
        let argument = self.get(ndx)?;
        Ok(match argument.value {
            Mixed::Int(value) => value as f64,
            Mixed::Double(value) => value,
            Mixed::Float(value) => value.into(),
            Mixed::Null if argument.data_type == data_type::DOUBLE => f64::from_bits(crate::obj::NULL_DOUBLE),
            Mixed::Null if argument.data_type == data_type::FLOAT => f32::from_bits(crate::obj::NULL_FLOAT).into(),
            _ => {
                let fmt = c"Invalid parameter '%1' used in coordinate at argument '%2'";
                return Err(error_fmt(
                    QueryError::Query,
                    fmt,
                    &[type_name(argument.data_type), Printable::bytes(text)],
                ));
            }
        })
    }
}
