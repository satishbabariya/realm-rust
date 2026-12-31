//! The arguments of a query, and `ParserDriver::get_arg_for_*`.
//!
//! C++ has a class `Arguments` with a virtual function for each type. Here, whoever has the arguments makes a [`QueryArg`] of each.

use super::*;
use crate::obj::mixed_key;
use crate::table::aggregates::{mixed_decimal, mixed_double, mixed_float};
use crate::types::{data_type, Mixed};

/// One argument.
pub(crate) struct QueryArg<'a> {
    /// The value, if it is not null. For a list, this is its first element.
    value: Option<Argument<'a>>,
    list: Option<Vec<Mixed<'a>>>,
}

impl<'a> QueryArg<'a> {
    /// One value.
    pub(crate) fn of(value: Mixed<'a>) -> Self {
        QueryArg { value: Argument::of(value), list: None }
    }

    /// The null of a type, such as a string without an address in the C API. It is not the same as a null without a type.
    #[cfg(feature = "c-api")]
    pub(crate) fn null_of(data_type: i32) -> Self {
        QueryArg { value: Some(Argument { data_type, value: Mixed::Null }), list: None }
    }

    /// A value that has none of the types.
    #[cfg(feature = "c-api")]
    pub(crate) fn unsupported() -> Self {
        Self::null_of(UNSUPPORTED)
    }

    /// A list. `first` is its first element as an argument of its own.
    #[cfg(feature = "c-api")]
    pub(crate) fn of_list(first: Option<QueryArg<'a>>, values: Vec<Mixed<'a>>) -> Self {
        QueryArg { value: first.and_then(|first| first.value), list: Some(values) }
    }
}

/// The type of an argument that has none of the types.
const UNSUPPORTED: i32 = -1;

/// What a query string can use as `$0`, `$1`, ...
#[derive(Clone, Copy)]
pub(crate) enum Arguments<'a> {
    /// The string cannot have arguments (`NoArguments`).
    NotAllowed,
    Given(&'a [QueryArg<'a>]),
}

/// An argument that is not null.
#[derive(Clone, Copy)]
pub(crate) struct Argument<'a> {
    pub(crate) data_type: i32,
    /// The value. It is null for a collection, and for the null value of the type.
    pub(crate) value: Mixed<'a>,
}

impl<'a> Argument<'a> {
    /// `None` for null, and for what an argument cannot be.
    fn of(value: Mixed<'a>) -> Option<Self> {
        let data_type = match value {
            Mixed::Null | Mixed::Set(_) | Mixed::TypeOfValue(_) => return None,
            // The table is not used.
            Mixed::TypedLink(_) => data_type::LINK,
            _ => value.data_type(),
        };
        let value = match value {
            Mixed::List(_) | Mixed::Dictionary(_) => Mixed::Null,
            Mixed::TypedLink(link) => mixed_key(link.key),
            Mixed::Float(value) => mixed_float(value),
            Mixed::Double(value) => mixed_double(value),
            Mixed::Decimal(value) => mixed_decimal(&value),
            _ => value,
        };
        Some(Argument { data_type, value })
    }
}

impl<'a> Arguments<'a> {
    /// An error if there is no such argument.
    fn argument(&self, ndx: usize) -> Result<&'a QueryArg<'a>> {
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
        Ok(self.argument(ndx)?.list.is_some())
    }

    pub(crate) fn is_null(&self, ndx: usize) -> Result<bool> {
        let argument = self.argument(ndx)?;
        Ok(argument.list.is_none() && argument.value.is_none())
    }

    /// The values of a list.
    pub(crate) fn list(&self, ndx: usize) -> Result<Vec<Mixed<'a>>> {
        Ok(self.argument(ndx)?.list.clone().unwrap_or_default())
    }

    /// The argument, which must not be null.
    pub(crate) fn get(&self, ndx: usize) -> Result<Argument<'a>> {
        let argument = self.argument(ndx)?.value.unwrap_or_else(|| {
            crate::terminate::terminate(
                c"Query parser did not call is_argument_null()",
                concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/query.cpp"),
                146,
            )
        });
        if argument.data_type == UNSUPPORTED {
            return Err(Error::new(Class::LogicError, crate::error_codes::code::TypeMismatch, b"Unsupported type"));
        }
        Ok(argument)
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
