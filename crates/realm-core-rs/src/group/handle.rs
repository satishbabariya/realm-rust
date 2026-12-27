//! `Group` as a type, for the code that uses one through its public members.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::ptr::null_mut;

use super::{do_get_table, get_sync_file_id, group_key2ndx_checked};
use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::rb_tree::RbTree;
use crate::table::Table;
use crate::transaction::group_get_table;
use crate::types::{StringData, TableRef};

/// A C++ `Group`. A reference to one is a promise that it is constructed and that it outlives the
/// reference. Other pointers reach it at the same time, so all of it is a cell.
#[repr(C, align(8))]
pub struct Group(UnsafeCell<[u8; L::Group_SIZE]>);

impl Group {
    /// # Safety
    /// `this` must be null or a constructed `Group` that stays alive during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> Option<&'a Group> {
        // SAFETY: same contract.
        unsafe { this.cast::<Group>().as_ref() }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.0.get().cast()
    }

    /// `key2ndx_checked(TableKey)`. Throws if there is no such table.
    pub(crate) fn table_ndx(&self, key: u32) -> usize {
        // SAFETY: the group is valid.
        unsafe { group_key2ndx_checked(self.as_ptr(), key) } // Throws
    }

    /// `get_table_unchecked(TableKey)`. Throws if there is no such table.
    pub(crate) fn table(&self, key: u32) -> &Table {
        // SAFETY: the group is valid, and has a table at this index. Accessors live as long as it.
        unsafe { Table::from_ptr(do_get_table(self.as_ptr(), self.table_ndx(key))) } // Throws
    }

    /// `get_table(TableKey)`. Throws if the group is not attached or there is no such table.
    pub(crate) fn table_ref(&self, key: u32) -> TableRef {
        // SAFETY: the group is valid.
        unsafe { group_get_table(self.as_ptr(), key) } // Throws
    }

    /// The name of a table, which can be read until the group changes. Throws if there is no such
    /// table.
    pub(crate) fn table_name(&self, key: u32) -> StringData {
        // SAFETY: the group is valid, and has a name at this index.
        unsafe { crate::array_string_short::get(self.as_ptr().add(L::Group_m_table_names), self.table_ndx(key)) }
    }

    /// `get_sync_file_id()`
    pub(crate) fn sync_file_id(&self) -> u64 {
        // SAFETY: the group is valid.
        unsafe { get_sync_file_id(self.as_ptr()) }
    }

    /// The object of `m_notify_handler`, or null.
    fn notify_handler(&self) -> *mut u8 {
        // SAFETY: the group is valid, and has the pointer at this offset.
        unsafe { *self.as_ptr().add(L::Group_m_notify_handler_impl).cast() }
    }

    /// `has_cascade_notification_handler()`
    pub(crate) fn has_cascade_handler(&self) -> bool {
        !self.notify_handler().is_null()
    }

    /// `m_notify_handler(notification)`. There must be a handler.
    ///
    /// # Safety
    /// `notification` must be a `CascadeNotification`.
    pub(crate) unsafe fn call_cascade_handler(&self, notification: *const u8) {
        const IMPL_CALL: usize = 0x10;
        let handler = self.notify_handler();
        assert!(!handler.is_null());
        // SAFETY: same contract. The handler is a live `UniqueFunction::Impl`, with its call in
        // this slot.
        unsafe {
            vtable_fn::<unsafe extern "C-unwind" fn(*mut u8, *const u8)>(handler, IMPL_CALL)(handler, notification)
            // Throws
        }
    }

    /// `m_tables_to_clear.insert(key)`
    pub(crate) fn add_table_to_clear(&self, key: u32) {
        // SAFETY: the group is valid. The `std::set` is at this offset, and stays in place.
        unsafe {
            let tables: *mut RbTree<u32> = self.as_ptr().add(L::Group_m_tables_to_clear).cast();
            RbTree::emplace(tables, |other| other.cmp(&key), |place| place.write(key)); // Throws
        }
    }
}

/// `group`, or null.
pub(crate) fn group_ptr(group: Option<&Group>) -> *mut u8 {
    group.map_or(null_mut(), Group::as_ptr)
}
