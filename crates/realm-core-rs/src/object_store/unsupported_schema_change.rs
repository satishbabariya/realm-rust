//! `_impl::UnsupportedSchemaChange` of `object-store/impl/transact_log_handler.cpp`: thrown when another process
//! removed or renamed a table or a column.

#![forbid(unsafe_code)]

use crate::throw::{throw_foreign, Class};

/// `TransactLogValidationMixin::schema_error()`
#[cold]
pub(super) fn throw_unsupported_schema_change() -> ! {
    let message = b"Schema mismatch detected: another process has modified the Realm file's schema in an incompatible way";
    throw_foreign(Class::UnsupportedSchemaChange, message)
}
