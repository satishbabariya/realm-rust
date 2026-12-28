//! The table accessors of a group: one for each table that something used, made at that time.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ptr::null_mut;
use core::sync::atomic::{AtomicPtr, Ordering};
use std::sync::OnceLock;

use super::{throw_no_such_table, Group};
use crate::cxx::{operator_delete, OnUnwind};
use crate::libstdcxx::{CxxBox, VecCell};
use crate::mutex::Mutex;
use crate::table::columns::{get_key_direct, init as table_init};
use crate::table::index::refresh_index_accessors;
use crate::table::misc::{
    detach as table_detach, flush_for_commit, fully_detach, refresh_accessor_tree, update_from_parent,
};
use crate::table::{table_c1, table_d1, Table, COOKIE_REMOVED, COOKIE_TRANSACTION_ENDED, COOKIE_VOID};

// ---------------------------------------------------------------------------
// The accessors of one group
// ---------------------------------------------------------------------------

/// `m_table_accessors`: the accessors of the tables, or null, by the index of the table.
///
/// Threads that share a frozen group read a slot without a lock while another thread fills it. Everything
/// else is done by the one thread that uses the group. A table is not deleted after it was in a group.
#[repr(transparent)]
pub(super) struct TableAccessors(VecCell<*mut Table>);

impl TableAccessors {
    pub(super) const fn new() -> Self {
        TableAccessors(VecCell::new())
    }

    fn slot(&self, ndx: usize) -> &AtomicPtr<Table> {
        assert!(ndx < self.0.len());
        // SAFETY: the vector has this element, and grows only while no other thread uses the group.
        unsafe { AtomicPtr::from_ptr((*self.0.as_ptr()).begin().add(ndx)) }
    }

    /// The accessor of the table, if there is one yet.
    pub(super) fn get(&self, ndx: usize) -> Option<&Table> {
        if ndx >= self.0.len() {
            return None;
        }
        // SAFETY: an accessor is complete before it is in its slot, and is not deleted.
        unsafe { self.slot(ndx).load(Ordering::Acquire).as_ref() }
    }

    pub(super) fn set(&self, ndx: usize, table: Option<&Table>) {
        self.slot(ndx).store(table.map_or(null_mut(), |table| table.as_ptr().cast()), Ordering::Release);
    }

    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

    /// Adds a slot without an accessor.
    pub(super) fn push_empty(&self) {
        self.0.push(null_mut()); // Throws
    }

    /// The accessors that exist, with their indexes.
    fn iter(&self) -> impl Iterator<Item = (usize, &Table)> {
        (0..self.len()).filter_map(|ndx| Some((ndx, self.get(ndx)?)))
    }

    pub(super) fn clear(&self) {
        self.0.clear();
    }

    pub(super) fn free(&self) {
        self.0.free();
    }
}

// ---------------------------------------------------------------------------
// The recycler
// ---------------------------------------------------------------------------

/// The detached accessors of all groups. One is used again only after [`RECYCLING_DELAY`] others, so that
/// a stale `TableRef` to it is likely to be found out.
struct TableRecycler {
    /// `g_table_recycler_1`: where detached accessors go.
    incoming: &'static VecCell<*mut Table>,
    /// `g_table_recycler_2`: from where they are taken. It is filled from the other when it is empty, which
    /// reverses the order.
    outgoing: &'static VecCell<*mut Table>,
    mutex: &'static Mutex,
}

// SAFETY: the vectors are only used with the mutex locked. A detached table belongs to no thread.
unsafe impl Send for TableRecycler {}
// SAFETY: as above.
unsafe impl Sync for TableRecycler {}

static TABLE_RECYCLER: OnceLock<TableRecycler> = OnceLock::new();

/// `g_table_recycling_delay`
const RECYCLING_DELAY: usize = 100;

/// `*new T(value)`, which is not deleted.
fn new_static<T>(value: T) -> &'static T {
    // SAFETY: this constructs the object. It has no address yet, so nothing depends on that.
    unsafe { &*CxxBox::construct(|this: *mut T| this.write(value)).into_raw() }
}

/// The static initializer of group.cpp.
pub(super) fn init_table_recycler() {
    let incoming = new_static(VecCell::new());
    let outgoing = new_static(VecCell::new());
    let mutex = new_static(Mutex::new());
    let _ = TABLE_RECYCLER.set(TableRecycler { incoming, outgoing, mutex });
}

impl TableRecycler {
    fn get() -> &'static TableRecycler {
        TABLE_RECYCLER.get().expect("the static initializers have run")
    }

    fn put(&self, table: &Table) {
        let _lock = self.mutex.lock(); // Throws
        self.incoming.push(table.as_ptr().cast()); // Throws
    }

    /// An accessor to use again, if there are enough.
    fn take(&self) -> Option<&'static Table> {
        let _lock = self.mutex.lock(); // Throws
        if self.outgoing.len() == 0 {
            while let Some(table) = self.incoming.pop() {
                self.outgoing.push(table); // Throws
            }
        }
        if self.outgoing.len() + self.incoming.len() <= RECYCLING_DELAY {
            return None;
        }
        // SAFETY: the tables here are constructed, and are not deleted.
        let table = unsafe { &*self.outgoing.pop()? };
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
        // SAFETY: the ref is that of a table in the allocator.
        self.table_node(ndx).map(|table_ref| unsafe { get_key_direct(self.slab_alloc().as_ptr(), table_ref) })
    }

    /// The key of the table at an index, or `None` if there is no table.
    pub(super) fn key_at(&self, ndx: usize) -> Option<u32> {
        if let Some(table) = self.accessors.get(ndx) {
            return Some(table.key());
        }
        self.stored_key_at(ndx)
    }

    /// Marks an accessor as detached, and gives it away.
    fn retire(table: &Table, cookie: u32) {
        table_detach(table, cookie);
        TableRecycler::get().put(table); // Throws
    }

    /// The end of [`remove_table_at`](Self::remove_table_at), for an accessor that is detached.
    pub(super) fn recycle(table: &Table) {
        TableRecycler::get().put(table); // Throws
    }

    /// `create_table_accessor(ndx)`. Throws if there is no such table.
    pub(super) fn create_table_accessor(&self, ndx: usize) -> &Table {
        let Some(table_ref) = self.table_node(ndx) else { throw_no_such_table() };
        let alloc = self.slab_alloc().as_ptr();
        // SAFETY: the ref is that of the table at this index. The group outlives the use of its accessors.
        let init = |table: &Table| unsafe {
            let (is_writable, is_frozen) = (self.is_writable(), self.is_frozen());
            table_init(table, table_ref, self.as_ptr(), ndx, is_writable.into(), is_frozen.into()) // Throws
        };
        let table = match TableRecycler::get().take() {
            Some(table) => {
                // SAFETY: the allocator and the replication outlive the use of the accessor by this group.
                unsafe { table.revive(self.repl_slot(), alloc, self.is_writable()) };
                init(table); // Throws
                table
            }
            // SAFETY: as above. The table is new, and is deleted if `init` throws.
            None => unsafe {
                let construct = |table| table_c1(table, self.repl_slot(), alloc); // Throws
                let table = CxxBox::construct(construct).into_raw();
                let on_unwind = OnUnwind::new(table, delete_table);
                init(&*table); // Throws
                on_unwind.disarm();
                &*table
            },
        };
        refresh_index_accessors(table); // Throws
        self.accessors.set(ndx, Some(table));
        table
    }

    /// `do_get_table(ndx)`. Throws if there is no such table.
    pub(super) fn table_at(&self, ndx: usize) -> &Table {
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
            self.accessors.0.pop();
        }
        while self.accessors.len() < len {
            self.accessors.push_empty(); // Throws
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
        if self.tables.len() > self.accessors.len() {
            self.accessors.0.resize(self.tables.len(), null_mut()); // Throws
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

/// `delete table`
///
/// # Safety
/// `table` must be from `new`, and is not used again.
unsafe fn delete_table(table: *mut Table) {
    // SAFETY: same contract.
    unsafe {
        table_d1(table);
        operator_delete(table.cast(), size_of::<Table>());
    }
}

// ---------------------------------------------------------------------------
// C++ names
// ---------------------------------------------------------------------------

/// `void Group::recycle_table_accessor(Table*)`
#[export_name = "_ZN5realm5Group22recycle_table_accessorEPNS_5TableE"]
pub extern "C-unwind" fn recycle_table_accessor(_this: &Group, table: &Table) {
    Group::recycle(table) // Throws
}

/// `void Group::detach_table_accessors() noexcept`
#[export_name = "_ZN5realm5Group22detach_table_accessorsEv"]
pub extern "C-unwind" fn detach_table_accessors(this: &Group) {
    this.detach_table_accessors() // Throws
}

/// `void Group::update_allocator_wrappers(bool writable)`
#[export_name = "_ZN5realm5Group25update_allocator_wrappersEb"]
pub extern "C" fn update_allocator_wrappers(this: &Group, writable: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    this.update_allocator_wrappers(writable as u8 != 0)
}

/// `Table* Group::create_table_accessor(size_t table_ndx)`
#[export_name = "_ZN5realm5Group21create_table_accessorEm"]
pub extern "C-unwind" fn create_table_accessor(this: &Group, ndx: usize) -> &Table {
    this.create_table_accessor(ndx) // Throws
}

/// `Table* Group::do_get_table(size_t table_ndx)`
#[export_name = "_ZN5realm5Group12do_get_tableEm"]
pub extern "C-unwind" fn do_get_table(this: &Group, ndx: usize) -> &Table {
    this.table_at(ndx) // Throws
}

/// `void Group::flush_accessors_for_commit()`
#[export_name = "_ZN5realm5Group26flush_accessors_for_commitEv"]
pub extern "C-unwind" fn flush_accessors_for_commit(this: &Group) {
    this.flush_accessors_for_commit() // Throws
}

/// `void Group::refresh_dirty_accessors()`
#[export_name = "_ZN5realm5Group23refresh_dirty_accessorsEv"]
pub extern "C-unwind" fn refresh_dirty_accessors(this: &Group) {
    this.refresh_dirty_accessors() // Throws
}
