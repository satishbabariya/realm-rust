//! The text of the conditions, as the query parser reads it.

use super::{Base, Op};
use crate::printable::Print;
use crate::serializer::{describe_column, print_value_binary, print_value_obj_link, print_value_string, SerialisationState};
use crate::to_string::{with_built_string, OStream};
use crate::types::{Mixed};

/// The description of a query so far, with the state of the C++ functions that describe the parts of it.
pub(crate) struct Description<'s> {
    state: &'s mut SerialisationState,
    text: Vec<u8>,
}

impl<'s> Description<'s> {
    pub(crate) fn new(state: &'s mut SerialisationState) -> Self {
        Description { state, text: Vec::new() }
    }

    pub(crate) fn into_text(self) -> Vec<u8> {
        self.text
    }

    pub(crate) fn write(&mut self, text: &[u8]) {
        self.text.extend_from_slice(text);
    }

    /// Calls `f` with the state, as the expressions have it.
    pub(crate) fn with_state<R>(&mut self, f: impl FnOnce(&mut crate::expr::State) -> R) -> R {
        // SAFETY: the state is alive, and only the state of `f` uses it while `f` runs.
        let mut state = unsafe { crate::expr::State::from_ptr((&raw mut *self.state).cast()) };
        f(&mut state) // Throws
    }

    /// Writes the string that `construct` constructs. It also gets the state.
    ///
    /// # Safety
    /// `construct` must construct a `std::string` at its first argument.
    pub(super) unsafe fn write_built(&mut self, construct: impl FnOnce(*mut u8, *mut u8)) {
        let state = (&raw mut *self.state).cast();
        // SAFETY: same contract.
        unsafe { with_built_string(|text| construct(text.cast(), state), |text| self.text.extend_from_slice(text)) } // Throws
    }

    /// Writes what `print_value` of one of these types makes.
    ///
    /// # Safety
    /// As for [`write_built`](Self::write_built).
    pub(super) unsafe fn write_value(&mut self, print: impl FnOnce(*mut u8) -> *mut u8) {
        // SAFETY: same contract.
        unsafe { self.write_built(|text, _| _ = print(text)) } // Throws
    }

    /// The name of the column of the condition.
    pub(super) fn column(&mut self, base: &Base) {
        // SAFETY: this constructs the string. The table ref is null or that of the query.
        unsafe { self.write_built(|text, state| _ = describe_column(text, state, base.table, base.column)) } // Throws
    }

    /// A text, or null.
    pub(super) fn string(&mut self, text: Option<&[u8]>) {
        let (data, size) = text.map_or((core::ptr::null(), 0), |text| (text.as_ptr(), text.len()));
        // SAFETY: this constructs the string, from a text that is there.
        unsafe { self.write_value(|out| print_value_string(out, data, size)) } // Throws
    }

    /// A binary, or null.
    pub(super) fn binary(&mut self, data: Option<&[u8]>) {
        let (data, size) = data.map_or((core::ptr::null(), 0), |data| (data.as_ptr(), data.len()));
        // SAFETY: this constructs the string, from data that is there.
        unsafe { self.write_value(|out| print_value_binary(out, data, size)) } // Throws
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
        let print = |text, state: *mut u8| {
            // SAFETY: the state is as `new` says.
            unsafe { print_value_obj_link(text, key, table_key.into(), SerialisationState::from_ptr(state).group()) }; // Throws
        };
        // SAFETY: this constructs the string.
        unsafe { self.write_built(print) } // Throws
    }
}
