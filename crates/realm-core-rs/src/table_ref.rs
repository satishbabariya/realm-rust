//! `TableRef` (table_ref.cpp): a table, and which use of its accessor is meant.
//!
//! The accessors of tables are used again for other tables, but never deleted. An accessor counts how often it was detached
//! (`Table::instance_version`), so a ref is stale once that number is another one.

#![forbid(unsafe_code)]

use crate::abi::layout as L;
use crate::table::objects::state_name;
use crate::table::Table;
use crate::throw::{throw, Class};

/// `realm::TableRef` and `realm::ConstTableRef`
#[derive(Clone, Copy)]
pub(crate) struct TableRef {
    table: Option<&'static Table>,
    version: u64,
}

impl TableRef {
    pub(crate) const NULL: TableRef = TableRef { table: None, version: 0 };

    /// `TableRef(table, table->m_alloc.get_instance_version())`: a ref to the table as it is now.
    pub(crate) fn new(table: &'static Table) -> Self {
        TableRef { table: Some(table), version: table.instance_version() }
    }

    pub(crate) fn is_null(&self) -> bool {
        self.table.is_none()
    }

    /// `operator bool()`: whether this is not null, and the table still is the one that it was made for.
    pub(crate) fn is_valid(&self) -> bool {
        self.table.is_some_and(|table| table.instance_version() == self.version)
    }

    /// `operator->()`. Throws if this is not [valid](Self::is_valid).
    pub(crate) fn table(&self) -> &'static Table {
        match self.table {
            None => throw_invalid_table_ref(b"null"),
            // A table that was removed and a ref that expired are the same here. C++ too says what state the accessor has.
            Some(table) if table.instance_version() != self.version => throw_invalid_table_ref(state_name(table)),
            Some(table) => table,
        }
    }

    /// `unchecked_ptr()`: the accessor, even if this is stale. `None` if it is null.
    pub(crate) fn unchecked(&self) -> Option<&'static Table> {
        self.table
    }

    /// The accessor of a ref that is not null, even if it is stale.
    pub(crate) fn accessor(&self) -> &'static Table {
        self.table.expect("the ref is not null")
    }

    /// Whether both refs have the same accessor.
    pub(crate) fn same_accessor(&self, other: &TableRef) -> bool {
        self.table.map(core::ptr::from_ref) == other.table.map(core::ptr::from_ref)
    }
}

impl PartialEq for TableRef {
    fn eq(&self, other: &Self) -> bool {
        self.same_accessor(other) && self.version == other.version
    }
}

impl Eq for TableRef {}

/// `throw InvalidTableRef(cause)`
#[cold]
fn throw_invalid_table_ref(cause: &[u8]) -> ! {
    throw(Class::InvalidTableRef, L::ErrorCodes_InvalidTableRef, cause)
}
