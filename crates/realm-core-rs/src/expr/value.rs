//! `Value<T>` and the constants that own their text: `ConstantMixedValue`, `ConstantMixedList`,
//! `ConstantStringValue`, `ConstantBinaryValue`.

use super::text::{value_to_string, Printer};
use super::*;
use crate::types::data_type as dt;

/// `Value<T>`: constant values.
pub(crate) struct Value {
    /// The `DataType` of `T`.
    data_type: i32,
    printer: Printer,
    class: Class,
    values: Values,
    comparison: Option<Comparison>,
    /// The texts that the values point to, by index. A box stays in place when the value moves.
    buffers: Vec<Option<Box<[u8]>>>,
}

impl Clone for Value {
    fn clone(&self) -> Self {
        let mut clone = Value {
            data_type: self.data_type,
            printer: self.printer,
            class: self.class,
            values: self.values.clone(),
            comparison: self.comparison,
            buffers: self.buffers.clone(),
        };
        clone.point_to_buffers();
        clone
    }
}

/// The printer of `Value<T>` for a `DataType`.
fn printer_for(data_type: i32) -> Printer {
    match data_type {
        TYPE_MIXED => Printer::Mixed,
        dt::LINK => Printer::ObjKey,
        TYPE_TYPE_OF_VALUE => Printer::TypeOfValue,
        _ => Printer::Typed,
    }
}

/// `type_Mixed`
pub(crate) const TYPE_MIXED: i32 = 6;
/// `type_TypeOfValue`
pub(crate) const TYPE_TYPE_OF_VALUE: i32 = 18;
/// `ColumnTypeTraits<null>::id`
pub(crate) const TYPE_NULL: i32 = -1;

impl Value {

    pub(crate) fn new(data_type: i32) -> Self {
        let class = if data_type == TYPE_TYPE_OF_VALUE { Class::ValueOfType } else { Class::Other };
        Value {
            data_type,
            printer: printer_for(data_type),
            class,
            values: Values::default(),
            comparison: None,
            buffers: Vec::new(),
        }
    }

    /// `Value<T>(value)`. A text in it is not copied.
    pub(crate) fn of(data_type: i32, value: Mixed) -> Self {
        let mut this = Self::new(data_type);
        this.values = Values::of(value);
        this
    }

    /// `Value<T>` with a list of values, which are set as they are. A text in them is not copied.
    pub(crate) fn list(data_type: i32, values: &[Mixed], comparison: Option<Comparison>) -> Self {
        let mut this = Self::new(data_type);
        this.values.init(true, values.len());
        for (i, value) in values.iter().enumerate() {
            this.values.set(i, *value);
        }
        this.comparison = comparison;
        this
    }

    /// `ConstantMixedList`, with copies of the texts in the values.
    pub(crate) fn constant_mixed_list(values: &[Mixed], comparison: Option<Comparison>) -> Self {
        let mut this = Self::new(TYPE_MIXED);
        this.class = Class::ConstantMixedList;
        this.values.init(true, values.len());
        for (i, value) in values.iter().enumerate() {
            this.values.set(i, *value);
            this.use_buffer(i);
        }
        this.comparison = comparison;
        this
    }

    /// `ConstantStringValue(string)` or `ConstantBinaryValue(binary)`: a copy, or null. `data_type` says which.
    pub(crate) fn constant_bytes(data_type: i32, bytes: Option<&[u8]>) -> Self {
        let mut this = Self::new(data_type);
        if let Some(bytes) = bytes {
            let buffer: Box<[u8]> = bytes.into();
            this.values.set(0, Mixed::new(data_type, [buffer.as_ptr() as u64, buffer.len() as u64]));
            this.buffers = vec![Some(buffer)];
        }
        this
    }

    pub(crate) fn set_comparison_type(&mut self, comparison: Option<Comparison>) {
        self.comparison = comparison;
    }

    /// `Mixed::use_buffer`: value `i` points to a copy of its text.
    fn use_buffer(&mut self, i: usize) {
        let value = self.values.get(i);
        if !(value.is_type(dt::STRING) || value.is_type(dt::BINARY)) {
            return;
        }
        let text = value.get_string();
        // SAFETY: a text that is given to a constant is readable.
        let bytes: Box<[u8]> = if text.data.is_null() { Box::new([]) } else { unsafe { text.as_bytes() }.unwrap_or_default().into() };
        if self.buffers.len() <= i {
            self.buffers.resize(i + 1, None);
        }
        self.values.set(i, Mixed::new(value.data_type(), [bytes.as_ptr() as u64, bytes.len() as u64]));
        self.buffers[i] = Some(bytes);
    }

    /// After a copy, the values point to the buffers of the copy.
    fn point_to_buffers(&mut self) {
        for (i, buffer) in self.buffers.iter().enumerate() {
            if let Some(buffer) = buffer {
                let value = self.values.get(i);
                self.values.set(i, Mixed::new(value.data_type(), [buffer.as_ptr() as u64, buffer.len() as u64]));
            }
        }
    }
}

impl Subexpr for Value {
    fn clone_box(&self) -> Box<dyn Subexpr> {
        Box::new(self.clone())
    }

    fn description(&self, state: &mut State) -> Vec<u8> {
        if self.values.from_list {
            let mut desc = state.describe_expression_type(self.comparison).to_vec();
            desc.push(b'{');
            for (i, value) in self.values.as_slice().iter().enumerate() {
                if i != 0 {
                    desc.extend(b", ");
                }
                desc.extend(value_to_string(value, self.printer, state)); // Throws
            }
            desc.push(b'}');
            desc
        } else if self.values.len() == 1 {
            value_to_string(&self.values.get(0), self.printer, state) // Throws
        } else {
            Vec::new()
        }
    }

    fn has_multiple_values(&self) -> bool {
        self.values.from_list
    }

    fn has_single_value(&self) -> bool {
        self.values.len() == 1
    }

    fn has_constant_evaluation(&self) -> bool {
        true
    }

    fn get_comparison_type(&self) -> Option<Comparison> {
        self.comparison
    }

    fn get_mixed(&self) -> Mixed {
        self.values.first()
    }

    fn get_type(&self) -> i32 {
        self.data_type
    }

    fn evaluate(&mut self, _index: &mut Index, destination: &mut Values) {
        destination.assign(&self.values);
    }

    fn as_values(&self) -> Option<&Values> {
        Some(&self.values)
    }

    fn as_values_mut(&mut self) -> Option<&mut Values> {
        Some(&mut self.values)
    }

    fn class(&self) -> Class {
        self.class
    }
}
