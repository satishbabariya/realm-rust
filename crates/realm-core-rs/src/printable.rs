//! `util::Printable`, an argument of `util::format`.

use crate::ostream::OStream;
#[cfg(not(test))]
use crate::types::StringData;

/// A value that `out << value` can print.
pub(crate) trait Print {
    fn print(&self, out: &mut OStream);
}

/// `util::Printable`: one argument of `util::format`. It borrows what it prints.
#[derive(Clone, Copy)]
pub enum Printable<'a> {
    /// Prints nothing.
    Empty,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Double(f64),
    Text(&'a [u8]),
    /// `ObjKey(..)`
    ObjKey(i64),
    /// `std::optional<uint64_t>`
    Optional(Option<u64>),
    Value(&'a dyn Print),
}

impl<'a> Printable<'a> {
    pub const fn uint(v: u64) -> Self {
        Self::Uint(v)
    }

    pub const fn int(v: i64) -> Self {
        Self::Int(v)
    }

    pub const fn double(v: f64) -> Self {
        Self::Double(v)
    }

    pub const fn bytes(text: &'a [u8]) -> Self {
        Self::Text(text)
    }

    /// `Printable(StringData)`: null is `<null>`.
    pub(crate) fn string_data(text: Option<&'a [u8]>) -> Self {
        Self::Text(text.unwrap_or(b"<null>"))
    }

    /// `Printable(std::string_view)`. Null prints nothing.
    ///
    /// # Safety
    /// The string must be readable, and not modified, during `'a`.
    #[cfg(not(test))]
    pub(crate) unsafe fn text(text: StringData) -> Self {
        // SAFETY: same contract.
        Self::Text(unsafe { text.as_bytes() }.unwrap_or_default())
    }

    /// `print(out, quote)`: `quote` puts a text in quotes.
    pub(crate) fn print(&self, out: &mut OStream, quote: bool) {
        match *self {
            Self::Empty => out,
            Self::Bool(value) => out.write(if value { b"true" } else { b"false" }),
            Self::Int(value) => out.long(value),
            Self::Uint(value) => out.ulong(value),
            Self::Double(value) => out.double(value),
            Self::Text(text) if quote => out.quoted(text),
            Self::Text(text) => out.write(text),
            Self::ObjKey(key) => out.write(b"ObjKey(").long(key).write(b")"),
            Self::Optional(Some(value)) => out.write(b"some(").ulong(value).write(b")"),
            Self::Optional(None) => out.write(b"none"),
            Self::Value(value) => {
                value.print(out); // Throws
                out
            }
        };
    }
}
