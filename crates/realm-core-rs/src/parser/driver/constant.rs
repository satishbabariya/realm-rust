//! Constants: `ConstantNode` and `ListNode`.

use super::condition::{describe_link, is_numeric};
use super::args::{mixed_of_bytes, parse_number};
use super::subexpr::{ExprClass, Subexpr};
use super::values::ValueKind;
use super::*;
use crate::abi::decimal::Decimal128;
use crate::array_timestamp::Timestamp;
use crate::error::catch;
use crate::mixed::data_types_are_comparable;
use crate::obj::{mixed_decimal, mixed_key, mixed_timestamp};
use crate::parser::syntax::{
    parse_double, parse_float, parse_integer, read_float, read_integer, Constant, ConstantType, List,
};
use crate::table::aggregates::{mixed_double, mixed_float};
use crate::table::objects::find_primary_key;
use crate::types::{data_type, Mixed, ObjLink, TableRef};
use crate::utilities::{platform_timegm, Tm};

/// The longest name of a class, which is that of a table without `class_`.
const MAX_CLASS_NAME_LENGTH: usize = 57;

/// The value for `text`, which is a decimal number in ASCII and maybe more.
fn decimal_of(text: &[u8]) -> Decimal128 {
    let mut text = text.to_vec();
    text.push(0);
    // SAFETY: the text ends with a NUL.
    unsafe { Decimal128::from_c_str(text.as_ptr()) }
}

/// The text between the delimiters: `start` characters, and one at the end.
fn inner(text: &[u8], start: usize) -> &[u8] {
    text.get(start..text.len().saturating_sub(1)).expect("the scanner only accepts text with both delimiters")
}

/// `decode_b64()`, for text like `B64"..."`.
fn decode_base64(text: &[u8]) -> Vec<u8> {
    let encoded = inner(text, 4);
    // base64_decoded_size(encoded.len())
    let mut decoded = vec![0; (encoded.len() * 3 + 3) / 4];
    let Some(len) = crate::base64::decode(encoded, &mut decoded) else {
        throw_text(QueryError::Syntax, b"Invalid base64 value")
    };
    decoded.resize(len, 0);
    decoded
}

/// The date for `YYYY-MM-DD@HH:MM:SS:NANOS`, which can have a `T` in place of the `@`, and no nanoseconds.
fn parse_date(text: &[u8]) -> (i64, i32) {
    let mut rest = text;
    // `%d` of `sscanf`
    let mut number = || {
        let sign = usize::from(matches!(rest.first(), Some(b'+' | b'-')));
        let digits = rest[sign..].iter().take_while(|c| c.is_ascii_digit()).count();
        let (number, separator_and_rest) = rest.split_at(sign + digits);
        rest = separator_and_rest.get(1..).unwrap_or_default();
        let text = std::str::from_utf8(number).expect("these are digits");
        // It is the closest `long`, of which C++ keeps the lower half.
        let limit = if text.starts_with('-') { i64::MIN } else { i64::MAX };
        (digits > 0).then(|| text.parse().unwrap_or(limit) as i32)
    };
    let mut fields = [0; 6];
    for field in &mut fields {
        *field = number().expect("the scanner only accepts text with these numbers");
    }
    let nanoseconds = number().unwrap_or(0);
    let [year, month, tm_mday, tm_hour, tm_min, tm_sec] = fields;
    let (tm_year, tm_mon) = (year.wrapping_sub(1900), month.wrapping_sub(1));
    if tm_year < 0 {
        throw_text(QueryError::Query, b"Conversion of dates before 1900 is not supported.");
    }
    let (tm_wday, tm_yday, tm_isdst, tm_gmtoff, tm_zone) = (0, 0, 0, 0, core::ptr::null());
    let time =
        Tm { tm_sec, tm_min, tm_hour, tm_mday, tm_mon, tm_year, tm_wday, tm_yday, tm_isdst, tm_gmtoff, tm_zone };
    let seconds = platform_timegm(time);
    if nanoseconds < 0 {
        throw_text(QueryError::Syntax, b"The nanoseconds of a Timestamp cannot be negative.");
    }
    // Both parts have the same sign.
    (seconds, if seconds < 0 { -nanoseconds } else { nanoseconds })
}

fn parse_timestamp(text: &[u8]) -> Mixed {
    let (seconds, nanoseconds) = match text.strip_prefix(b"T") {
        Some(text) => {
            let (seconds, nanoseconds) = split_at_colon(text);
            (parse_integer(seconds), parse_integer(nanoseconds) as i32)
        }
        None => parse_date(text),
    };
    // get_timestamp_if_valid(seconds, nanoseconds)
    if seconds > 0 && nanoseconds < 0 || seconds < 0 && nanoseconds > 0 {
        throw_text(QueryError::Syntax, b"Invalid timestamp format");
    }
    mixed_timestamp(Timestamp { seconds, nanoseconds, is_null: false })
}

/// The texts of the two numbers in `1:2`.
fn split_at_colon(text: &[u8]) -> (&[u8], &[u8]) {
    let colon = text.iter().position(|&c| c == b':').expect("the scanner only accepts text with a colon");
    (&text[..colon], &text[colon + 1..])
}

impl Constant {
    /// `get_value()`, for a constant that is not an argument. A text in it is in the constant, or in `decoded`.
    fn value(&self, decoded: &mut Vec<u8>) -> Mixed {
        let text = &self.text[..];
        let as_binary = |bytes: &[u8]| Mixed::new(data_type::BINARY, [bytes.as_ptr() as u64, bytes.len() as u64]);
        match self.r#type {
            ConstantType::Number => Mixed::from_int(parse_integer(text)),
            ConstantType::Float => match text.strip_suffix(b"f") {
                Some(number) => mixed_float(parse_float(number)),
                None => mixed_double(parse_double(text)),
            },
            ConstantType::Infinity if text.starts_with(b"-") => Mixed::from_double(f64::NEG_INFINITY),
            ConstantType::Infinity => Mixed::from_double(f64::INFINITY),
            ConstantType::Nan => Mixed::from_double(f64::from_bits(0x7ff8_0000_0000_0000)),
            ConstantType::String => Mixed::from_text(inner(text, 1)),
            ConstantType::Binary => as_binary(inner(text, 1)),
            ConstantType::StringBase64 => {
                *decoded = decode_base64(text); // Throws
                Mixed::from_text(decoded)
            }
            ConstantType::BinaryBase64 => {
                *decoded = decode_base64(text); // Throws
                as_binary(decoded)
            }
            ConstantType::Timestamp => parse_timestamp(text), // Throws
            ConstantType::Uuid => {
                mixed_of_bytes(data_type::UUID, &crate::uuid::UuidV::from_text(inner(text, 5)).bytes) // Throws
            }
            ConstantType::ObjectId => {
                let hex = inner(text, 4).try_into().expect("the scanner only accepts 24 digits");
                mixed_of_bytes(data_type::OBJECT_ID, &crate::object_id::ObjectIdV::from_hex(hex).bytes)
            }
            ConstantType::Link => mixed_key(parse_integer(&text[1..])),
            ConstantType::TypedLink => {
                let (table, key) = split_at_colon(&text[1..]);
                Mixed::from_link(ObjLink::new(parse_integer(key), parse_integer(table) as u32))
            }
            ConstantType::True => Mixed::from_bool(true),
            ConstantType::False => Mixed::from_bool(false),
            ConstantType::Null | ConstantType::Argument => Mixed::NULL,
        }
    }

    /// The value as one of the type `hint`, if it can be.
    ///
    /// # Safety
    /// A text in the value must be readable.
    unsafe fn convert(&self, value: Mixed, hint: i32) -> Mixed {
        let throw_unsupported = |name: &[u8]| {
            throw_fmt(QueryError::Query, c"%1 not supported for %2", &[Printable::bytes(name), type_name(hint)])
        };
        match value.data_type() {
            data_type::INT if hint == data_type::DECIMAL => mixed_decimal(Decimal128::from_i64(value.int_val())),
            data_type::DOUBLE => {
                let number = f64::from_bits(value.w[0]);
                if number.is_infinite() && (!is_numeric(hint) || hint == data_type::INT) {
                    throw_unsupported(b"Infinity");
                }
                match hint {
                    data_type::FLOAT => mixed_float(number as f32),
                    // The text can have more digits than the number.
                    data_type::DECIMAL if self.r#type != ConstantType::Argument => mixed_decimal(decimal_of(&self.text)),
                    data_type::DECIMAL => mixed_decimal(Decimal128::from_f64(number, false)),
                    data_type::INT if is_integer(number) => Mixed::from_int(number as i64),
                    _ => value,
                }
            }
            data_type::FLOAT if hint == data_type::INT => {
                let number = f32::from_bits(value.w[0] as u32);
                if number.is_infinite() {
                    throw_unsupported(b"Infinity");
                }
                if number.is_nan() {
                    throw_unsupported(b"NaN");
                }
                if is_integer(number.into()) { Mixed::from_int(number as i64) } else { value }
            }
            data_type::STRING => {
                // SAFETY: same contract.
                let text = unsafe { value.get_string().as_bytes() }.unwrap_or_default();
                let number = match hint {
                    data_type::INT => read_integer(text).map(Mixed::from_int),
                    data_type::FLOAT => read_float(text).map(mixed_float),
                    data_type::DOUBLE => read_float(text).map(mixed_double),
                    data_type::DECIMAL => Some(decimal_of(text)).filter(|number| !number.is_nan()).map(mixed_decimal),
                    _ => None,
                };
                number.unwrap_or(value)
            }
            _ => value,
        }
    }
}

/// Whether an `int64_t` can have this value.
fn is_integer(number: f64) -> bool {
    // C++ gets the lowest integer for a number that is too large, so 2^63 is not one.
    number == number.trunc() && (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&number)
}

impl Driver<'_> {
    /// `ConstantNode::visit(driver, hint)`
    pub(super) fn constant(&self, constant: &Constant, hint: i32) -> Subexpr {
        let is_argument = constant.r#type == ConstantType::Argument;
        let mut explanation = constant.text.clone();
        let mut decoded = Vec::new();
        let mut value = if is_argument {
            let ndx = parse_number(&constant.text[1..]);
            if self.args.is_list(ndx) {
                return self.list_argument(constant, ndx, hint); // Throws
            }
            if constant.quantifier.is_some() {
                let fmt = c"ANY/ALL/NONE are only allowed on arguments which contain a list but '%1' is not a list.";
                throw_fmt(QueryError::Query, fmt, &[Printable::bytes(&constant.text)]);
            }
            let value = if self.args.is_null(ndx) { None } else { Some(self.args.get(ndx).to_mixed()) };
            let text = Printable::bytes(&constant.text);
            explanation = match &value {
                None => format(c"argument '%1' which is NULL", &[text]),
                Some(value) if value.is_null() => format(c"argument %1 of type null", &[text]),
                Some(value) if value.is_type(data_type::TYPED_LINK) => {
                    let object = describe_link(value.link(), self.group());
                    format(c"%1 which links to %2", &[text, Printable::bytes(&object)])
                }
                Some(value) => format(c"argument %1 with value '%2'", &[text, Printable::Value(value)]),
            };
            value.unwrap_or(Mixed::NULL)
        } else {
            constant.value(&mut decoded) // Throws
        };
        if let Some(target) = &constant.target_table {
            value = self.link_to(target, value); // Throws
        }

        if !value.is_null() {
            // SAFETY: a text is in the argument, in the constant or in `decoded`.
            value = unsafe { constant.convert(value, hint) }; // Throws
            let data_type = value.data_type();
            let is_comparable = constant.target_table.is_some()
                || data_types_are_comparable(data_type, hint)
                || data_type == data_type::TYPED_LINK && hint == data_type::LINK
                || data_type == data_type::STRING && hint == TYPE_OF_VALUE;
            if is_argument && !is_comparable {
                let values = [Printable::bytes(&explanation), type_name(hint)];
                throw_fmt(QueryError::Argument, c"Cannot compare %1 to a %2", &values);
            }
            if data_type == data_type::STRING && hint == TYPE_OF_VALUE {
                // SAFETY: as above.
                let name = unsafe { value.get_string().as_bytes() }.unwrap_or_default();
                return Subexpr::of_type(crate::query_value::get_single_from(name)); // Throws
            }
        }
        // SAFETY: as above.
        unsafe { Subexpr::of_constant(&value, hint) }.unwrap_or_else(|| {
            let fmt = c"Unsupported comparison between property of type '%1' and constant value: %2";
            throw_fmt(QueryError::Query, fmt, &[type_name(hint), Printable::bytes(&explanation)])
        })
    }

    /// The object of a class with this primary key.
    fn link_to(&self, class: &[u8], primary_key: Mixed) -> Mixed {
        let mut table = self.group().table_ref_by_name(StringData::of(class)); // Throws
        if table == TableRef::NULL {
            // Perhaps class prefix is missing
            let name = [b"class_", &class[..class.len().min(MAX_CLASS_NAME_LENGTH)]].concat();
            table = self.group().table_ref_by_name(StringData::of(&name)); // Throws
        }
        if table == TableRef::NULL {
            throw_fmt(QueryError::Query, c"Unknown object type '%1'", &[Printable::bytes(class)]);
        }
        // SAFETY: the table is in the group.
        let table = unsafe { Table::from_ref(&table) };
        if table.primary_key_col() == crate::table::COLKEY_NULL {
            // C++ does not check this.
            throw_fmt(QueryError::Query, c"Object type '%1' has no primary key", &[Printable::bytes(class)]);
        }
        Mixed::from_link(ObjLink::new(find_primary_key(table, primary_key), table.key())) // Throws
    }

    fn list_argument(&self, constant: &Constant, ndx: usize, hint: i32) -> Subexpr {
        let mut values = self.args.list(ndx); // Throws
        for value in values.iter_mut().filter(|value| !value.is_null()) {
            // SAFETY: a text is in the argument.
            *value = unsafe { constant.convert(*value, hint) }; // Throws
        }
        // SAFETY: as above.
        unsafe { Subexpr::of_mixed_list(&values, constant.quantifier) } // Throws
    }

    /// `ListNode::visit(driver, hint)`
    pub(super) fn list(&self, list: &List, hint: i32) -> Subexpr {
        if hint == TYPE_OF_VALUE {
            // An error for one of the elements becomes one of the argument.
            return catch(Class::StdRuntimeError, || self.list_of_types(list))
                .unwrap_or_else(|error| throw_text(QueryError::Argument, error.what()));
        }
        let constants: Vec<Subexpr> = list.elements.iter().map(|element| self.constant(element, hint)).collect(); // Throws
        let value_of = |constant: &Subexpr| match constant.values() {
            // An argument with a list in a list is its first value.
            Some([value, ..]) => *value,
            _ => throw_text(QueryError::Query, b"Invalid constant inside constant list"),
        };
        let values: Vec<Mixed> = constants.iter().map(value_of).collect(); // Throws
        // SAFETY: a text in the values is in the constants.
        unsafe { Subexpr::of_mixed_list(&values, list.quantifier) } // Throws
    }

    fn list_of_types(&self, list: &List) -> Subexpr {
        let type_of = |element| {
            let constant = self.constant(element, TYPE_OF_VALUE); // Throws
            match constant.values() {
                Some(&[value, ..]) if constant.is(ExprClass::ValueOfType) => value,
                _ => {
                    let fmt = c"Invalid constant inside constant list: %1";
                    throw_fmt(QueryError::Query, fmt, &[Printable::bytes(&constant.description())])
                }
            }
        };
        let values: Vec<Mixed> = list.elements.iter().map(type_of).collect(); // Throws
        Subexpr::of_values(ValueKind::TypeOfValue, true, &values, list.quantifier) // Throws
    }
}
