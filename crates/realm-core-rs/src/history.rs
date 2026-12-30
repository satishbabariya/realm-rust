//! Port of `realm/history.cpp`: the history of the changes in a file, which each commit adds its transaction log to.
//!
//! Each log is an element of a `BinaryColumn`, a B+-tree whose root is slot `s_hist_ref_ndx` (8) of the top array of the
//! group. `set_oldest_bound_version` erases the ones that nobody needs any more. This decides when the column is created and
//! attached, and which type and schema version `Group::prepare_top_for_history` records (`hist_InRealm` = 2, 1, file ident 0).
//!
//! C++ has an abstract `_impl::History` and one derived class, because there are other ones for sync.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use core::ptr::null;

mod column;

use crate::abi::layout as L;
use crate::bplustree::{base_create, base_init_from_ref};
use crate::column_binary::BinaryIterator;
use crate::db::Db;
use crate::group::Group;
use crate::types::StringData;
use column::ColumnBox;

pub(crate) const SCHEMA_VERSION: i32 = 1;

/// `InRealmHistory`. Its changesets are those of the versions from `base_version` on.
pub(crate) struct History {
    /// Null or the group of the transaction, which is valid while the history is in use.
    group: Cell<*const Group>,
    /// Whether the history is that of the version of the group.
    updated: Cell<bool>,
    /// Null or a valid allocator that outlives the history.
    alloc: Cell<*const u8>,
    base_version: Cell<u64>,
    len: Cell<usize>,
    changesets: Cell<Option<ColumnBox>>,
}

impl History {
    pub(crate) fn new() -> Self {
        History {
            group: Cell::new(null()),
            updated: Cell::new(false),
            alloc: Cell::new(null()),
            base_version: Cell::new(0),
            len: Cell::new(0),
            changesets: Cell::new(None),
        }
    }

    /// Another one for the same database.
    pub(crate) fn new_for_reading(&self) -> Self {
        let history = Self::new();
        history.alloc.set(self.alloc.get());
        history
    }

    /// `initialize(db)`
    pub(crate) fn initialize(&self, db: &Db) {
        self.alloc.set(db.alloc_ptr());
        self.base_version.set(0);
        self.len.set(0);
        drop(self.changesets.take());
    }

    /// `set_group(group, updated)`
    ///
    /// # Safety
    /// `group` must stay valid until the history gets another one or is not used again.
    pub(crate) unsafe fn set_group(&self, group: &Group, updated: bool) {
        self.group.set(group);
        self.updated.set(updated);
        self.adopt_column();
    }

    /// The group of the transaction.
    fn group(&self) -> Option<&Group> {
        // SAFETY: `set_group` requires the group to be valid while the history is in use.
        unsafe { self.group.get().as_ref() }
    }

    /// The column, which must not be replaced while the result is in use.
    fn changesets(&self) -> Option<&ColumnBox> {
        // SAFETY: no caller replaces the column while it uses this.
        unsafe { (*self.changesets.as_ptr()).as_ref() }
    }

    /// Makes a column whose parent is the group, if there is one.
    fn new_column(&self) {
        // SAFETY: the allocator outlives this.
        let column = unsafe { ColumnBox::new(self.alloc.get()) }; // Throws
        self.changesets.set(Some(column));
    }

    /// Makes the group the parent of the column, if there are both.
    fn adopt_column(&self) {
        if let (Some(group), Some(column)) = (self.group(), self.changesets()) {
            // SAFETY: a history is only used while its group is valid.
            unsafe { group.set_history_parent(column.tree_ref()) }
        }
    }

    /// `update_from_ref_and_version(ref, version)`: attaches it to the history of a snapshot.
    ///
    /// # Safety
    /// `ref` must be 0 or that of the history in the snapshot of this version.
    pub(crate) unsafe fn update_from_ref_and_version(&self, r#ref: usize, version: u64) {
        if r#ref == 0 {
            self.base_version.set(version);
            self.len.set(0);
            drop(self.changesets.take());
            return;
        }
        if self.changesets().is_none() {
            self.new_column(); // Throws
            self.adopt_column();
        }
        let column = self.changesets().expect("there is one now").tree_ref();
        // SAFETY: same contract.
        unsafe { base_init_from_ref(column, r#ref) }; // Throws
        self.len.set(column.len());
        self.base_version.set(version.wrapping_sub(column.len() as u64));
    }

    /// `ensure_updated(version)`: attaches it to the history of its group once.
    ///
    /// # Safety
    /// It must have a group, which must be at this version.
    pub(crate) unsafe fn ensure_updated(&self, version: u64) {
        if !self.updated.get() {
            let group = self.group().expect("the parent of a history is its group");
            // SAFETY: same contract. The group has the ref of its history.
            unsafe { self.update_from_ref_and_version(group.history_ref(), version) }; // Throws
            self.updated.set(true);
        }
    }

    /// `prepare_changeset(changeset, version)`: adds the changes of a commit. Returns the new version.
    ///
    /// # Safety
    /// The group must be in a write transaction, and be at `version`.
    pub(crate) unsafe fn add_changeset(&self, changeset: &[u8], version: u64) -> u64 {
        // SAFETY: same contract.
        unsafe { self.ensure_updated(version) }; // Throws
        if self.changesets().is_none() {
            self.new_column(); // Throws
            let group = self.group().expect("a history in a write transaction has a group");
            group.prepare_top_for_history(L::Replication_hist_InRealm, SCHEMA_VERSION, 0); // Throws
            self.adopt_column();
            base_create(self.changesets().expect("there is one now").tree_ref()); // Throws
        }
        let column = self.changesets().expect("there is one now").tree();
        // SAFETY: the changeset is readable, and not in the column.
        unsafe { column.insert(column.len(), StringData::of(changeset)) }; // Throws
        self.len.set(self.len.get() + 1);
        self.base_version.get().wrapping_add(self.len.get() as u64)
    }

    /// `get_changesets(begin, end, buffer)`: the changesets from version `begin` on, one for each element of `buffer`.
    ///
    /// # Safety
    /// The history must have them, and must not change during `'a`.
    pub(crate) unsafe fn get_changesets<'a>(&'a self, begin: u64, buffer: &mut [BinaryIterator<'a>]) {
        let Some(column) = self.changesets() else { return };
        let first = begin.wrapping_sub(self.base_version.get()) as usize;
        for (ndx, iterator) in (first..).zip(buffer) {
            // SAFETY: same contract. The column has this changeset.
            *iterator = unsafe { BinaryIterator::new(column.tree(), ndx) };
        }
    }

    /// `set_oldest_bound_version(version)`: erases the changesets up to that version.
    ///
    /// # Safety
    /// The group must be in a write transaction, and the history must have this version.
    pub(crate) unsafe fn set_oldest_bound_version(&self, version: u64) {
        let len = version.saturating_sub(self.base_version.get());
        if len == 0 {
            return;
        }
        let column = self.changesets().expect("the history has this version").tree();
        for _ in 0..len {
            column.erase(0); // Throws
        }
        self.base_version.set(version);
        self.len.set(self.len.get().wrapping_sub(len as usize));
    }
}
