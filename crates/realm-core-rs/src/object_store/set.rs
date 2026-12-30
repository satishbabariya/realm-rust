//! Port of `object-store/set.cpp`: the methods of [`Set`], the accessor for a set property.
//!
//! Each of them checks that the accessor is attached, or in a write transaction, and then calls the
//! core set.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) use super::collection::Set;
use super::collection::not_implemented;
use crate::collection::base::SetBase;
use crate::collection_parent::set_t::Pair;
use crate::query::q::query_c1_list;
use crate::obj_list::ObjListClass;
use crate::set::lnk_set::LnkSet;
use crate::table::Table;
use crate::types::{Mixed, TableRef};

impl Set {
    fn elements(&self) -> &dyn SetBase {
        self.core_as(|core| core.as_set()) // Throws
    }

    /// The core set, if the elements are links to one table.
    fn links(&self) -> Option<&LnkSet> {
        self.is_object().then(|| self.core_as(|core| core.as_link_set())) // Throws
    }

    /// `get_table()`: the table that the links go to.
    pub(crate) fn table(&self) -> TableRef {
        self.verify_attached();
        if !self.is_object() {
            not_implemented();
        }
        self.target_table() // Throws
    }

    /// `get_query()`: a query for the linked objects.
    ///
    /// # Safety
    /// `query` must be memory for a `Query`.
    pub(crate) unsafe fn query(&self, query: *mut u8) {
        let table = self.table(); // Throws
        let links = self.links().expect("the elements are links");
        // SAFETY: same contract.
        unsafe {
            let table = Table::from_ref(&table).own_ref(); // Throws
            query_c1_list(query, table, links.obj_list()) // Throws
        }
    }

    pub(crate) fn get_any(&self, ndx: usize) -> Mixed {
        self.verify_attached();
        self.core().get_any(ndx) // Throws
    }

    /// `find_any(value)`: the index, or `usize::MAX`.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn find_any(&self, value: Mixed) -> usize {
        self.verify_attached();
        // SAFETY: same contract.
        unsafe { self.core().find_any(value) } // Throws
    }

    /// `insert_any(value)`: the index, and whether the value is new.
    ///
    /// # Safety
    /// As for [`find_any`](Self::find_any).
    pub(crate) unsafe fn insert_any(&self, value: Mixed) -> Pair {
        self.verify_in_transaction();
        // SAFETY: same contract.
        unsafe { self.elements().insert_any(value) } // Throws
    }

    /// `remove_any(value)`: the index, and whether the value was there.
    ///
    /// # Safety
    /// As for [`find_any`](Self::find_any).
    pub(crate) unsafe fn remove_any(&self, value: Mixed) -> Pair {
        self.verify_in_transaction();
        // SAFETY: same contract.
        unsafe { self.elements().erase_any(value) } // Throws
    }

    /// `remove_all()`: removes the elements, but not the objects that links go to.
    pub(crate) fn remove_all(&self) {
        self.verify_in_transaction();
        self.core().clear() // Throws
    }

    /// `delete_all()`: as [`remove_all`](Self::remove_all), and deletes the linked objects.
    pub(crate) fn delete_all(&self) {
        self.verify_in_transaction();
        match self.links() {
            Some(links) => links.remove_all_target_rows(), // Throws
            None => self.core().clear(),                   // Throws
        }
    }
}
