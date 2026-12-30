//! The text of an expression: `description()` and the `SerialisationState` it is written with.

use super::link_map::LinkMap;
use super::Comparison;
use crate::serializer as ser;
use crate::types::{Mixed, ObjLink};

/// `util::serializer::SerialisationState`, which the query owns while it describes itself.
pub(crate) use ser::SerialisationState as State;

impl State<'_> {
    /// `describe_columns(link_map, target_col_key)`
    pub(crate) fn describe_columns(&mut self, link_map: &LinkMap, target_col_key: i64) -> Vec<u8> {
        let mut desc = self.prefix().unwrap_or_default().to_vec();
        if link_map.links_exist() {
            if !desc.is_empty() {
                desc.extend(super::VALUE_SEPARATOR);
            }
            desc.extend(link_map.description()); // Throws
        }
        let target = link_map.target_table();
        if !target.is_null() && target_col_key != super::COLKEY_NULL {
            if !desc.is_empty() {
                desc.extend(super::VALUE_SEPARATOR);
            }
            desc.extend(ser::column_name(target.accessor(), target_col_key)); // Throws
        }
        desc
    }

    /// `describe_expression_type(type)`
    pub(crate) fn describe_expression_type(&self, comparison: Option<Comparison>) -> &'static [u8] {
        match comparison {
            None => b"",
            Some(Comparison::Any) => b"ANY ",
            Some(Comparison::All) => b"ALL ",
            Some(Comparison::None) => b"NONE ",
        }
    }
}

/// `print_value(ObjLink, state.group)`
pub(crate) fn print_link(key: i64, table_key: u32, state: &State) -> Vec<u8> {
    ser::print_value_obj_link(ObjLink::new(key, table_key), state.group()) // Throws
}

/// `print_value(Mixed)`: `operator<<`.
pub(crate) fn print_mixed(value: &Mixed) -> Vec<u8> {
    crate::ostream::OStream::text_of(|out| crate::printable::Print::print(value, out))
}

/// How a `Value<T>` prints its values.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Printer {
    /// `print_value(val.get<T>())` for the type `T` of the value.
    Typed,
    /// `Value<Mixed>`: a typed link with the group, else `operator<<`.
    Mixed,
    /// `Value<ObjKey>`: a link to the target table of the state, if there is one.
    ObjKey,
    /// `Value<TypeOfValue>`
    TypeOfValue,
}

/// `Value<T>::value_to_string(ndx, state)`
pub(crate) fn value_to_string(value: &Mixed, printer: Printer, state: &State) -> Vec<u8> {
    if value.is_null() {
        return b"NULL".to_vec();
    }
    match printer {
        Printer::TypeOfValue => ser::print_value_type_of_value(value.int_val()),
        Printer::ObjKey => {
            let target = state.target_table();
            if target.is_null() {
                ser::print_value_obj_key(value.int_val())
            } else {
                let table_key = target.accessor().key();
                print_link(value.int_val(), table_key, state)
            }
        }
        Printer::Mixed => match value.as_link() {
            Some(link) => print_link(link.key, link.table, state),
            None => print_mixed(value),
        },
        Printer::Typed => print_typed(value, state),
    }
}

/// `print_value(val.get<T>())`, where `T` is the type of the value.
fn print_typed(value: &Mixed, state: &State) -> Vec<u8> {
    match *value {
        Mixed::Int(value) => value.to_string().into_bytes(),
        Mixed::Bool(value) => ser::print_value_bool(value).to_vec(),
        Mixed::Float(value) => ser::print_value_float(value),
        Mixed::Double(value) => ser::print_value_double(value),
        Mixed::String(text) => ser::print_value_string(Some(text)),
        Mixed::Binary(data) => ser::print_value_binary(Some(data)),
        Mixed::Timestamp(value) => ser::print_value_timestamp(value),
        Mixed::ObjectId(id) => ser::print_value_object_id(&id),
        Mixed::Uuid(id) => ser::print_value_uuid(&id),
        Mixed::Decimal(value) => value.to_text().into(),
        Mixed::Link(key) => ser::print_value_obj_key(key),
        Mixed::TypedLink(link) => print_link(link.key, link.table, state),
        _ => print_mixed(value),
    }
}
