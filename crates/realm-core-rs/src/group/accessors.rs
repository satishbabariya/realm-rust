//! The table accessors of a group: one for each table that something used, made at that time.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::{throw_no_such_table, Group};
use crate::cxx::OnDrop;
use crate::table::columns::{stored_key, init as table_init};
use crate::table::index::refresh_index_accessors;
use crate::table::misc::{
    detach as table_detach, flush_for_commit, fully_detach, refresh_accessor_tree, update_from_parent,
};
use crate::table::{Table, COOKIE_REMOVED, COOKIE_TRANSACTION_ENDED, COOKIE_VOID};

// ---------------------------------------------------------------------------
// The accessors of one group
// ---------------------------------------------------------------------------

/// `m_table_accessors`: the accessors of the tables, or null, by the index of the table.
///
/// Threads that share a frozen group read a slot without a lock while another thread fills it. Everything
/// else is done by the one thread that uses the group. A table is not deleted after it was in a group.
pub(super) struct TableAccessors(UnsafeCell<Vec<AtomicPtr<Table>>>);

impl TableAccessors {
    pub(super) const fn new() -> Self {
        TableAccessors(UnsafeCell::new(Vec::new()))
    }

    fn slots(&self) -> &[AtomicPtr<Table>] {
        // SAFETY: the vector changes only while no other thread uses the group. No method here has a slot while it
        // changes the vector.
        unsafe { &*self.0.get() }
    }

    fn change<R>(&self, change: impl FnOnce(&mut Vec<AtomicPtr<Table>>) -> R) -> R {
        // SAFETY: only the thread that uses the group does this, and `change` can't reach the vector in another way.
        change(unsafe { &mut *self.0.get() })
    }

    /// The accessor of the table, if there is one yet.
    pub(super) fn get(&self, ndx: usize) -> Option<&'static Table> {
        let accessor = self.slots().get(ndx)?.load(Ordering::Acquire);
        // SAFETY: an accessor is complete before it is in its slot, and is never deleted.
        unsafe { accessor.as_ref() }
    }

    pub(super) fn set(&self, ndx: usize, table: Option<&'static Table>) {
        let table = table.map_or(null_mut(), |table| core::ptr::from_ref(table).cast_mut());
        self.slots()[ndx].store(table, Ordering::Release);
    }

    pub(super) fn len(&self) -> usize {
        self.slots().len()
    }

    /// Adds a slot without an accessor.
    pub(super) fn push_empty(&self) {
        self.change(|slots| slots.push(AtomicPtr::new(null_mut())));
    }

    /// The accessors that exist, with their indexes.
    fn iter(&self) -> impl Iterator<Item = (usize, &'static Table)> + '_ {
        (0..self.len()).filter_map(|ndx| Some((ndx, self.get(ndx)?)))
    }

    pub(super) fn clear(&self) {
        self.change(Vec::clear);
    }

    pub(super) fn free(&self) {
        self.change(core::mem::take);
    }
}

// ---------------------------------------------------------------------------
// The recycler
// ---------------------------------------------------------------------------

/// The detached accessors of all groups. One is used again only after [`RECYCLING_DELAY`] others, so that
/// a stale `TableRef` to it is likely to be found out.
struct TableRecycler {
    /// `g_table_recycler_1`: where detached accessors go.
    incoming: Vec<&'static Table>,
    /// `g_table_recycler_2`: from where they are taken. It is filled from the other when it is empty, which
    /// reverses the order.
    outgoing: Vec<&'static Table>,
}

// SAFETY: a detached table belongs to no thread.
unsafe impl Send for TableRecycler {}

static TABLE_RECYCLER: Mutex<TableRecycler> =
    Mutex::new(TableRecycler { incoming: Vec::new(), outgoing: Vec::new() });

/// `g_table_recycling_delay`
const RECYCLING_DELAY: usize = 100;

impl TableRecycler {
    fn get() -> MutexGuard<'static, TableRecycler> {
        TABLE_RECYCLER.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn put(&mut self, table: &'static Table) {
        self.incoming.push(table);
    }

    /// An accessor to use again, if there are enough.
    fn take(&mut self) -> Option<&'static Table> {
        if self.outgoing.is_empty() {
            self.outgoing.extend(self.incoming.drain(..).rev());
        }
        if self.outgoing.len() + self.incoming.len() <= RECYCLING_DELAY {
            return None;
        }
        let table = self.outgoing.pop()?;
        fully_detach(table);
        Some(table)
    }
}

// ---------------------------------------------------------------------------
// Making and updating accessors
// ---------------------------------------------------------------------------

impl Group {
    /// The key that is stored in the table at an index, or `None` if there is no table.
    pub(super) fn stored_key_at(&self, ndx: usize) -> Option<u32> {
        self.table_node(ndx)?;
        self.tables.child(ndx).map(stored_key)
    }

    /// The key of the table at an index, or `None` if there is no table.
    pub(super) fn key_at(&self, ndx: usize) -> Option<u32> {
        if let Some(table) = self.accessors.get(ndx) {
            return Some(table.key());
        }
        self.stored_key_at(ndx)
    }

    /// Marks an accessor as detached, and gives it away.
    fn retire(table: &'static Table, cookie: u32) {
        table_detach(table, cookie);
        TableRecycler::get().put(table); // Throws
    }

    /// The end of [`remove_table_at`](Self::remove_table_at), for an accessor that is detached.
    pub(super) fn recycle(table: &'static Table) {
        TableRecycler::get().put(table); // Throws
    }

    /// `create_table_accessor(ndx)`. Throws if there is no such table.
    pub(super) fn create_table_accessor(&self, ndx: usize) -> &'static Table {
        if self.table_node(ndx).is_none() {
            throw_no_such_table()
        }
        let alloc = self.slab_alloc().alloc_ref();
        let recycled = TableRecycler::get().take();
        let table = recycled.unwrap_or_else(|| Table::new(alloc));
        // Another group can use the accessor if this throws.
        let on_unwind = OnDrop::new(|| Self::retire(table, COOKIE_VOID));
        if recycled.is_some() {
            table.revive(alloc, self.is_writable());
        }
        // SAFETY: the group outlives its use of the accessor, and has the ref of a table at this index.
        table_init(table, unsafe { self.place(ndx) }, self.is_writable(), self.is_frozen()); // Throws
        refresh_index_accessors(table); // Throws
        on_unwind.cancel();
        self.accessors.set(ndx, Some(table));
        table
    }

    /// `do_get_table(ndx)`. Throws if there is no such table.
    pub(super) fn table_at(&self, ndx: usize) -> &'static Table {
        if let Some(table) = self.accessors.get(ndx) {
            return table;
        }
        let _lock = self.accessor_mutex.lock(); // Throws
        match self.accessors.get(ndx) {
            Some(table) => table,
            None => self.create_table_accessor(ndx), // Throws
        }
    }

    /// `detach_table_accessors()`
    pub(super) fn detach_table_accessors(&self) {
        for (ndx, table) in self.accessors.iter() {
            Self::retire(table, COOKIE_TRANSACTION_ENDED); // Throws
            self.accessors.set(ndx, None);
        }
    }

    /// Makes the number of slots that of the tables.
    pub(super) fn resize_accessors(&self, len: usize) {
        while self.accessors.len() > len {
            if let Some(table) = self.accessors.get(self.accessors.len() - 1) {
                Self::retire(table, COOKIE_VOID); // Throws
            }
            self.accessors.change(Vec::pop);
        }
        while self.accessors.len() < len {
            self.accessors.push_empty();
        }
    }

    /// `flush_accessors_for_commit()`
    pub(crate) fn flush_accessors_for_commit(&self) {
        for (_, table) in self.accessors.iter() {
            flush_for_commit(table); // Throws
        }
    }

    /// `update_allocator_wrappers(writable)`: the tables get the state of the allocator.
    pub(crate) fn update_allocator_wrappers(&self, writable: bool) {
        self.is_writable.set(writable);
        for (_, table) in self.accessors.iter() {
            table.update_allocator_wrapper(writable);
        }
    }

    /// Attaches the accessors to the nodes that the tables have now.
    pub(super) fn update_accessors_from_parent(&self) {
        for (_, table) in self.accessors.iter() {
            update_from_parent(table);
        }
    }

    /// `refresh_dirty_accessors()`: after the group moved to another version.
    pub(super) fn refresh_dirty_accessors(&self) {
        if !self.tables.is_attached() {
            self.accessors.clear();
            return;
        }
        while self.accessors.len() < self.tables.len() {
            self.accessors.push_empty();
        }
        for (ndx, table) in self.accessors.iter() {
            if self.stored_key_at(ndx) == Some(table.key()) {
                refresh_accessor_tree(table); // Throws
            } else {
                Self::retire(table, COOKIE_REMOVED); // Throws
                self.accessors.set(ndx, None);
            }
        }
    }
}
