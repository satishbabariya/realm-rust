//! Expressions for constants.

use super::subexpr::{comparison_type, Subexpr};
use super::*;
use crate::expr::value::{Value, TYPE_MIXED, TYPE_NULL, TYPE_TYPE_OF_VALUE};
use crate::parser::syntax::Quantifier;
use crate::types::{data_type, Mixed};

/// What a [`Subexpr::of_values`] has.
pub(super) enum ValueKind {
    /// `Value<Mixed>`
    Mixed,
    /// `Value<ObjKey>`
    ObjKey,
    /// `Value<TypeOfValue>`
    TypeOfValue,
}

impl Subexpr {
    /// `Value<T>`, for one value or a list. They must not have text.
    pub(super) fn of_values(kind: ValueKind, is_list: bool, values: &[Mixed], quantifier: Option<Quantifier>) -> Self {
        assert!(is_list || values.len() == 1);
        assert!(!values.iter().any(|value| value.is_type(data_type::STRING) || value.is_type(data_type::BINARY)));
        let data_type = match kind {
            ValueKind::Mixed => TYPE_MIXED,
            ValueKind::ObjKey => data_type::LINK,
            ValueKind::TypeOfValue => TYPE_TYPE_OF_VALUE,
        };
        let comparison = comparison_type(quantifier);
        if is_list {
            Subexpr::new(Value::list(data_type, values, comparison))
        } else {
            let mut value = Value::of(data_type, values[0]);
            value.set_comparison_type(comparison);
            Subexpr::new(value)
        }
    }

    /// `Value<TypeOfValue>`, for the bits of the types.
    pub(super) fn of_type(attributes: i64) -> Self {
        Self::of_values(ValueKind::TypeOfValue, false, &[Mixed::new(TYPE_OF_VALUE, [attributes as u64, 0])], None)
    }

    /// The expression for a constant, or `None` if there is none for this type. Null becomes the null of the type `hint`.
    ///
    /// # Safety
    /// A text in the value must be readable. The expression has a copy of it.
    pub(super) unsafe fn of_constant(value: &Mixed, hint: i32) -> Option<Self> {
        let value_type = match value.data_type() {
            data_type::STRING | data_type::BINARY => {
                let text = value.get_string();
                // SAFETY: same contract.
                let bytes = unsafe { text.as_bytes() };
                return Some(Subexpr::new(Value::constant_bytes(value.data_type(), bytes))); // Throws
            }
            _ if value.is_null() => match hint {
                data_type::STRING | data_type::BINARY => return Some(Subexpr::new(Value::constant_bytes(hint, None))),
                _ => TYPE_NULL,
            },
            value_type @ (data_type::INT
            | data_type::BOOL
            | data_type::FLOAT
            | data_type::DOUBLE
            | data_type::DECIMAL
            | data_type::TIMESTAMP
            | data_type::UUID
            | data_type::OBJECT_ID
            | data_type::LINK
            | data_type::TYPED_LINK) => value_type,
            _ => return None,
        };
        Some(Subexpr::new(Value::of(value_type, *value))) // Throws
    }

    /// `ConstantMixedList`, with copies of the values.
    ///
    /// # Safety
    /// A text in the values must be readable.
    pub(super) unsafe fn of_mixed_list(values: &[Mixed], quantifier: Option<Quantifier>) -> Self {
        // SAFETY: the caller makes sure that the texts are readable.
        Subexpr::new(unsafe { Value::constant_mixed_list(values, comparison_type(quantifier)) }) // Throws
    }
}
