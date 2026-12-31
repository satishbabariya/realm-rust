//! [`Value`], and the Rust types that a property can have.

use std::ffi::CString;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::error::{Error, Result};
use super::object::ObjectKey;
use crate::abi::decimal::Decimal128;
use crate::error_codes::code;
use crate::obj::set::MAX_STRING_LEN;
use crate::types::{Mixed, ObjLink, Timestamp};

/// A value of a property or of an element of a list. Texts and bytes that were read are those in the file, without a copy.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum Value<'a> {
    Null,
    Int(i64),
    Bool(bool),
    Float(f32),
    Double(f64),
    String(&'a str),
    Binary(&'a [u8]),
    /// The seconds since the start of 1970, and the nanoseconds. Both have the same sign. It can be read and written as a
    /// [`SystemTime`].
    Timestamp(i64, i32),
    ObjectId([u8; 12]),
    Uuid([u8; 16]),
    Decimal(Decimal),
    Link(ObjectKey),
    /// A list in a property of any type. The function `list` of what has the value reads it, and `set_list` and its like make one.
    List,
    /// A dictionary in a property of any type. The function `dictionary` of what has the value reads it.
    Dictionary,
}

impl<'a> Value<'a> {
    /// `class` is the key of the class that a link without one is to.
    pub(super) fn from_mixed(value: Mixed<'a>, class: u32) -> Result<Self> {
        let unsupported = || Error::new(code::IllegalOperation, "Values of this type are not supported yet");
        Ok(match value {
            Mixed::Null => Value::Null,
            Mixed::Int(value) => Value::Int(value),
            Mixed::Bool(value) => Value::Bool(value),
            Mixed::Float(value) => Value::Float(value),
            Mixed::Double(value) => Value::Double(value),
            Mixed::String(text) => Value::String(
                core::str::from_utf8(text).map_err(|_| Error::new(code::RuntimeError, "The text is not valid UTF-8"))?,
            ),
            Mixed::Binary(bytes) => Value::Binary(bytes),
            Mixed::Timestamp(value) => Value::Timestamp(value.seconds, value.nanoseconds),
            Mixed::ObjectId(id) => Value::ObjectId(id.0),
            Mixed::Uuid(id) => Value::Uuid(id.0),
            Mixed::Link(key) => Value::Link(ObjectKey { class, key }),
            Mixed::TypedLink(link) => Value::Link(ObjectKey { class: link.table, key: link.key }),
            Mixed::Decimal(value) => Value::Decimal(Decimal(value)),
            Mixed::List(_) => Value::List,
            Mixed::Dictionary(_) => Value::Dictionary,
            Mixed::Set(_) | Mixed::TypeOfValue(_) => return Err(unsupported()),
        })
    }

    /// Fails for a list or a dictionary, which are not values to write or compare with, and for more bytes than the file can
    /// have in one value.
    pub(super) fn to_mixed(self) -> Result<Mixed<'a>> {
        let len = match self {
            Value::String(text) => text.len(),
            Value::Binary(bytes) => bytes.len(),
            _ => 0,
        };
        // The engine checks this only for the properties with one text or binary. Others would lose the value.
        if len > MAX_STRING_LEN {
            return Err(Error::new(
                code::LimitExceeded,
                format!("A value cannot have {len} bytes, only up to {MAX_STRING_LEN}"),
            ));
        }
        Ok(match self {
            Value::Null => Mixed::Null,
            Value::Int(value) => Mixed::Int(value),
            Value::Bool(value) => Mixed::Bool(value),
            Value::Float(value) => Mixed::Float(value),
            Value::Double(value) => Mixed::Double(value),
            Value::String(text) => Mixed::String(text.as_bytes()),
            Value::Binary(bytes) => Mixed::Binary(bytes),
            Value::Timestamp(seconds, nanoseconds) => Mixed::Timestamp(Timestamp { seconds, nanoseconds }),
            Value::ObjectId(id) => Mixed::ObjectId(crate::object_id::ObjectId(id)),
            Value::Uuid(id) => Mixed::Uuid(crate::uuid::Uuid(id)),
            Value::Decimal(value) => Mixed::Decimal(value.0),
            Value::Link(ObjectKey { class, key }) => Mixed::TypedLink(ObjLink::new(key, class)),
            Value::List | Value::Dictionary => {
                let message = "A list or dictionary is not a value to write or compare with. Create it empty, such as with set_list";
                return Err(Error::new(code::IllegalOperation, message));
            }
        })
    }
}

/// A decimal number with 34 digits.
#[derive(Clone, Copy)]
pub struct Decimal(Decimal128);

impl PartialEq for Decimal {
    fn eq(&self, other: &Self) -> bool {
        self.0.cxx_eq(&other.0)
    }
}

impl From<i64> for Decimal {
    fn from(value: i64) -> Self {
        Decimal(Decimal128::from_i64(value))
    }
}

impl core::str::FromStr for Decimal {
    type Err = Error;

    /// Reads a number such as `-12.5` or `1E+3`, `Inf` or `NaN`.
    fn from_str(text: &str) -> Result<Self> {
        let invalid = || Error::new(code::InvalidArgument, format!("{text:?} is not a decimal number"));
        let number = Decimal128::from_c_str(&CString::new(text).map_err(|_| invalid())?);
        let digits = text.trim_start_matches(['+', '-']);
        if number.is_nan() && !digits.eq_ignore_ascii_case("nan") {
            return Err(invalid());
        }
        Ok(Decimal(number))
    }
}

impl core::fmt::Display for Decimal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.0.to_text())
    }
}

impl core::fmt::Debug for Decimal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(self, f)
    }
}

/// A type that a value can be read as.
pub trait FromValue<'a>: Sized {
    /// `None` if the value has another type.
    fn from_value(value: Value<'a>) -> Option<Self>;
}

impl<'a> FromValue<'a> for Value<'a> {
    fn from_value(value: Value<'a>) -> Option<Self> {
        Some(value)
    }
}

impl<'a, T: FromValue<'a>> FromValue<'a> for Option<T> {
    fn from_value(value: Value<'a>) -> Option<Self> {
        if value == Value::Null { Some(None) } else { T::from_value(value).map(Some) }
    }
}

impl FromValue<'_> for String {
    fn from_value(value: Value<'_>) -> Option<Self> {
        <&str>::from_value(value).map(str::to_owned)
    }
}

impl<'a, T: Into<Value<'a>>> From<Option<T>> for Value<'a> {
    fn from(value: Option<T>) -> Self {
        value.map_or(Value::Null, Into::into)
    }
}

macro_rules! types {
    ($($type:ty: $variant:ident;)*) => {$(
        impl<'a> FromValue<'a> for $type {
            fn from_value(value: Value<'a>) -> Option<Self> {
                match value {
                    Value::$variant(value) => Some(value),
                    _ => None,
                }
            }
        }
        impl<'a> From<$type> for Value<'a> {
            fn from(value: $type) -> Self {
                Value::$variant(value)
            }
        }
    )*};
}
types! {
    i64: Int;
    bool: Bool;
    f32: Float;
    f64: Double;
    &'a str: String;
    &'a [u8]: Binary;
    Decimal: Decimal;
    ObjectKey: Link;
}

impl From<SystemTime> for Value<'_> {
    fn from(time: SystemTime) -> Self {
        // The seconds of the clock are an `i64` too.
        match time.duration_since(UNIX_EPOCH) {
            Ok(after) => Value::Timestamp(after.as_secs() as i64, after.subsec_nanos() as i32),
            Err(before) => {
                let before = before.duration();
                Value::Timestamp((before.as_secs() as i64).wrapping_neg(), -(before.subsec_nanos() as i32))
            }
        }
    }
}

impl FromValue<'_> for SystemTime {
    fn from_value(value: Value<'_>) -> Option<Self> {
        let Value::Timestamp(seconds, nanoseconds) = value else { return None };
        let distance = Duration::new(seconds.unsigned_abs(), nanoseconds.unsigned_abs());
        if seconds < 0 || nanoseconds < 0 { UNIX_EPOCH.checked_sub(distance) } else { UNIX_EPOCH.checked_add(distance) }
    }
}

impl From<i32> for Value<'_> {
    fn from(value: i32) -> Self {
        Value::Int(value.into())
    }
}

impl<'a> From<&'a String> for Value<'a> {
    fn from(value: &'a String) -> Self {
        Value::String(value)
    }
}

/// Reads `value` as a `T`.
pub(super) fn convert<'a, T: FromValue<'a>>(value: Value<'a>) -> Result<T> {
    T::from_value(value).ok_or_else(|| {
        let message = format!("{value:?} cannot be read as {}", core::any::type_name::<T>());
        Error::new(code::TypeMismatch, message)
    })
}
