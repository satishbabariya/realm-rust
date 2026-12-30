//! Port of `object-store/list.cpp`: the methods of [`List`], the accessor for a list property.
//!
//! Most of them check that the accessor is attached, or in a write transaction, and then call the
//! core list.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) use super::collection::List;
use super::collection::not_implemented;
use crate::lst::lnk_lst::{LnkLst, OBJ_LIST};
use crate::lst::ListBase;
use crate::obj::{throw_illegal_operation, Obj};
use crate::query::q::query_c1_list;
use crate::table::Table;
use crate::types::{Mixed, TableRef};

impl List {
    fn elements(&self) -> &ListBase {
        // SAFETY: all lists start with a `ListBase`.
        unsafe { self.core_as() } // Throws
    }

    /// The core list, if the elements are links to one table.
    fn links(&self) -> Option<&LnkLst> {
        // SAFETY: all lists with such elements are of this class.
        self.is_object().then(|| unsafe { self.core_as() }) // Throws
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
        // SAFETY: same contract. The list has the `ObjList` part at this offset.
        unsafe {
            let table = Table::from_ref(&table).own_ref(); // Throws
            query_c1_list(query, table, links.as_ptr().add(OBJ_LIST)) // Throws
        }
    }

    pub(crate) fn get_any(&self, ndx: usize) -> Mixed {
        self.verify_attached();
        let value = self.core().get_any(ndx); // Throws
        self.record_audit_read_of(&value); // Throws
        value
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

    /// `insert_any(ndx, value)`
    ///
    /// # Safety
    /// As for [`find_any`](Self::find_any).
    pub(crate) unsafe fn insert_any(&self, ndx: usize, value: Mixed) {
        self.verify_in_transaction();
        // SAFETY: same contract.
        unsafe { self.elements().insert_any(ndx, value) } // Throws
    }

    /// `set_any(ndx, value)`
    ///
    /// # Safety
    /// As for [`find_any`](Self::find_any).
    pub(crate) unsafe fn set_any(&self, ndx: usize, value: Mixed) {
        self.verify_in_transaction();
        // SAFETY: same contract.
        unsafe { self.elements().set_any(ndx, value) } // Throws
    }

    /// `move(from, to)`
    pub(crate) fn move_element(&self, from: usize, to: usize) {
        self.verify_in_transaction();
        self.elements().move_element(from, to) // Throws
    }

    /// `remove(ndx)`
    pub(crate) fn remove(&self, ndx: usize) {
        self.verify_in_transaction();
        self.elements().remove_range(ndx, ndx.wrapping_add(1)) // Throws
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

    /// The list of links, if the linked objects are embedded in it.
    fn embedded_links(&self) -> &LnkLst {
        self.verify_in_transaction();
        match self.links() {
            Some(links) if self.is_embedded() => links,
            _ => throw_illegal_operation(b"Not a list of embedded objects"),
        }
    }

    /// `set_embedded(ndx)`: replaces the object there by a new one.
    pub(crate) fn set_embedded(&self, ndx: usize) -> Obj {
        self.embedded_links().create_and_set(ndx) // Throws
    }

    /// `insert_embedded(ndx)`: a new object there.
    pub(crate) fn insert_embedded(&self, ndx: usize) -> Obj {
        self.embedded_links().create_and_insert(ndx) // Throws
    }

    /// `get_object(ndx)`: the linked object, or `None` if the elements are not links.
    pub(crate) fn object(&self, ndx: usize) -> Option<Obj> {
        self.verify_attached();
        self.links().map(|links| links.object(ndx)) // Throws
    }
}
