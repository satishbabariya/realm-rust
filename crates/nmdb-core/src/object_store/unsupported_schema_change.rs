//! `_impl::UnsupportedSchemaChange` of `object-store/impl/transact_log_handler.cpp`: when another process
//! removed or renamed a table or a column.

#![forbid(unsafe_code)]

use crate::error::{Class, Error};

/// `TransactLogValidationMixin::schema_error()`
#[cold]
pub(super) fn unsupported_schema_change() -> Error {
    let message = text!("Schema mismatch detected: another process has modified the database file's schema in an incompatible way").as_bytes();
    Error::foreign(Class::UnsupportedSchemaChange, message)
}
