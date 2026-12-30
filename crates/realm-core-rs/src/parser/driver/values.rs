//! Expressions for constants.

use super::subexpr::{comparison_type, vtable, Subexpr};
use super::*;
use crate::parser::qe::misc::{cbv_new, cml_new, cml_set, csv_construct, CSV_SIZE_PUB};
use crate::parser::syntax::Quantifier;
use crate::query_engine::wr;
use crate::query_expression::{vb_default, vb_init, vb_set_mixed, NewGuard, VAL_BASE, VAL_CMP, VAL_SIZE};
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

/// A `Value<T>` for these values, which are not copied if they have text.
///
/// # Safety
/// `vtable` must be the one of a `Value<T>`, with a `T` that fits the values.
unsafe fn new_value(vtable: *const u8, list: Option<usize>, values: &[Mixed], quantifier: Option<Quantifier>) -> Subexpr {
    // SAFETY: the memory has the size of the class, whose fields these are. There is room for one value, or for as many
    // as `vb_init` says.
    unsafe {
        let this = NewGuard::new(VAL_SIZE);
        let base = this.p.add(VAL_BASE);
        wr(this.p, 0, vtable);
        vb_default(base);
        if let Some(len) = list {
            vb_init(base, true, len); // Throws
        }
        for (ndx, value) in values.iter().enumerate() {
            vb_set_mixed(base, ndx, (&raw const *value).cast());
        }
        wr::<u16>(this.p, VAL_CMP, comparison_type(quantifier));
        Subexpr::from_raw(this.release())
    }
}

impl Subexpr {
    /// `Value<T>`, for one value or a list. They must not have text.
    pub(super) fn of_values(kind: ValueKind, is_list: bool, values: &[Mixed], quantifier: Option<Quantifier>) -> Self {
        assert!(is_list || values.len() == 1);
        assert!(!values.iter().any(|value| value.is_type(data_type::STRING) || value.is_type(data_type::BINARY)));
        let vtable = match kind {
            ValueKind::Mixed => vtable!("_ZTVN5realm5ValueINS_5MixedEEE"),
            ValueKind::ObjKey => vtable!("_ZTVN5realm5ValueINS_6ObjKeyEEE"),
            ValueKind::TypeOfValue => vtable!("_ZTVN5realm5ValueINS_11TypeOfValueEEE"),
        };
        // SAFETY: the callers give values of this kind. All classes store them as a `Mixed`.
        unsafe { new_value(vtable, is_list.then_some(values.len()), values, quantifier) } // Throws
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
        let vtable = match value.data_type() {
            data_type::STRING => {
                // SAFETY: same contract.
                return Some(unsafe { Self::of_string(value.get_string()) }); // Throws
            }
            data_type::BINARY => {
                let bytes = value.get_string();
                // SAFETY: same contract.
                return Some(unsafe {
                    Self::from_raw(cbv_new(bytes.data, bytes.size, vtable!("_ZTVN5realm19ConstantBinaryValueE")))
                }); // Throws
            }
            _ if value.is_null() => match hint {
                // SAFETY: null has no text.
                data_type::STRING => return Some(unsafe { Self::of_string(StringData::NULL) }), // Throws
                data_type::BINARY => vtable!("_ZTVN5realm5ValueINS_10BinaryDataEEE"),
                _ => vtable!("_ZTVN5realm5ValueINS_4nullEEE"),
            },
            data_type::INT => vtable!("_ZTVN5realm5ValueIlEE"),
            data_type::BOOL => vtable!("_ZTVN5realm5ValueIbEE"),
            data_type::FLOAT => vtable!("_ZTVN5realm5ValueIfEE"),
            data_type::DOUBLE => vtable!("_ZTVN5realm5ValueIdEE"),
            data_type::DECIMAL => vtable!("_ZTVN5realm5ValueINS_10Decimal128EEE"),
            data_type::TIMESTAMP => vtable!("_ZTVN5realm5ValueINS_9TimestampEEE"),
            data_type::UUID => vtable!("_ZTVN5realm5ValueINS_4UUIDEEE"),
            data_type::OBJECT_ID => vtable!("_ZTVN5realm5ValueINS_8ObjectIdEEE"),
            data_type::LINK => vtable!("_ZTVN5realm5ValueINS_6ObjKeyEEE"),
            data_type::TYPED_LINK => vtable!("_ZTVN5realm5ValueINS_7ObjLinkEEE"),
            _ => return None,
        };
        // SAFETY: the class is the one for the value.
        Some(unsafe { new_value(vtable, None, &[*value], None) }) // Throws
    }

    /// `ConstantStringValue(string)`
    ///
    /// # Safety
    /// The string must be null or readable.
    unsafe fn of_string(string: StringData) -> Self {
        // SAFETY: same contract. The memory has the size of the class, whose vtable this is.
        unsafe {
            let this = NewGuard::new(CSV_SIZE_PUB);
            csv_construct(this.p, &[string.data as usize, string.size], vtable!("_ZTVN5realm19ConstantStringValueE"));
            Self::from_raw(this.release())
        }
    }

    /// `ConstantMixedList`, with copies of the values.
    ///
    /// # Safety
    /// A text in the values must be readable.
    pub(super) unsafe fn of_mixed_list(values: &[Mixed], quantifier: Option<Quantifier>) -> Self {
        // SAFETY: same contract. The list has room for the values.
        unsafe {
            let this = Self::from_raw(cml_new(values.len(), vtable!("_ZTVN5realm17ConstantMixedListE"))); // Throws
            for (ndx, value) in values.iter().enumerate() {
                cml_set(this.as_ptr(), ndx, (&raw const *value).cast()); // Throws
            }
            wr::<u16>(this.as_ptr(), VAL_CMP, comparison_type(quantifier));
            this
        }
    }
}
