//! The text of the conditions, as the query parser reads it.

use super::{Base, Op};
use crate::printable::Print;
use crate::serializer::{print_value_binary, print_value_obj_link, print_value_string, SerialisationState};
use crate::to_string::OStream;
use crate::types::{Mixed, ObjLink};

/// The description of a query so far, with the state of the C++ functions that describe the parts of it.
pub(crate) struct Description<'s, 'g> {
    state: &'s mut SerialisationState<'g>,
    text: Vec<u8>,
}

impl<'s, 'g> Description<'s, 'g> {
    pub(crate) fn new(state: &'s mut SerialisationState<'g>) -> Self {
        Description { state, text: Vec::new() }
    }

    pub(crate) fn into_text(self) -> Vec<u8> {
        self.text
    }

    pub(crate) fn write(&mut self, text: &[u8]) {
        self.text.extend_from_slice(text);
    }

    /// The state, for the expressions.
    pub(crate) fn state(&mut self) -> &mut SerialisationState<'g> {
        self.state
    }

    /// The name of the column of the condition.
    pub(super) fn column(&mut self, base: &Base) {
        self.write(&self.state.describe_column(base.table, base.column)); // Throws
    }

    /// A text, or null.
    pub(super) fn string(&mut self, text: Option<&[u8]>) {
        self.write(&print_value_string(text));
    }

    /// A binary, or null.
    pub(super) fn binary(&mut self, data: Option<&[u8]>) {
        self.write(&print_value_binary(data));
    }

    /// A value, which must have its data.
    pub(super) fn mixed(&mut self, value: &Mixed) {
        self.write(&OStream::text_of(|out| value.print(out))); // Throws
    }

    /// `<column> <operator> <value>`
    pub(super) fn condition(&mut self, base: &Base, op: Op, value: impl FnOnce(&mut Self)) {
        self.column(base); // Throws
        self.write(b" ");
        self.write(op.text());
        self.write(b" ");
        value(self); // Throws
    }

    /// `<column> IN {<value>, <value>}`
    pub(super) fn one_of<T>(&mut self, base: &Base, values: impl Iterator<Item = T>, print: impl Fn(&mut Self, T)) {
        self.column(base); // Throws
        self.write(b" IN {");
        for (ndx, value) in values.enumerate() {
            if ndx > 0 {
                self.write(b", ");
            }
            print(self, value); // Throws
        }
        self.write(b"}");
    }

    /// A link to an object of this table.
    pub(super) fn link(&mut self, key: i64, table_key: u32) {
        self.write(&print_value_obj_link(ObjLink::new(key, table_key), self.state.group())); // Throws
    }
}
