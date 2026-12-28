//! The `Transaction` member templates that take an instruction observer
//! (transaction.hpp:341-541), except `advance_read`.
//!
//! object-store's `transact_log_handler.cpp` instantiates `advance_read<O>`,
//! `promote_to_write<O>`, `rollback_and_continue_as_read<O>` and
//! `parse_history<O>` for its three local observer classes; those copies are
//! local to that object file and inlined into its callers, so they are
//! mirrored here as functions taking the observer's parse step as a closure.
//! The closure gets the stream to parse.
//!
//! Release build: `REALM_ASSERT` compiles to nothing.

use core::ptr::null_mut;

use super::advance_read::Observer;
use super::{acquire_write_lock, Stage, Transaction};
use crate::cxx::OnDrop;
use crate::db::{read_lock_check, throw_wrong_transaction_state, Instant, Printable, ReadLockInfo, VersionId};
use crate::history::handle::HistoryRef;
use crate::obj::throw_illegal_operation;
use crate::replication::handle::Replication;
use crate::transact_log::parser::{ChangesetStream, OneBlock};
pub(crate) use crate::transact_log::parser::{parse_transact_log, InstructionHandler};

impl Transaction {
    /// `promote_to_write(observer)`: waits for the write lock and advances to the latest version. Throws if
    /// this is not a read transaction.
    pub(crate) fn promote_to_write(&self, observer: Option<Observer<'_>>) {
        if self.stage() != Stage::Reading {
            throw_wrong_transaction_state(b"Not a read transaction");
        }
        if !self.holds_write_mutex() {
            let start = Instant::now();
            acquire_write_lock(self); // Throws
            if self.db().logger().is_some() {
                let time = start.microseconds_until(Instant::now());
                self.trace(c"Tr %1: Acquired write lock in %2 us", &[self.log_id(), time]); // Throws
            }
        }
        let old_version = self.version();
        let on_unwind = OnDrop::new(|| {
            if !self.holds_write_mutex() {
                // SAFETY: the transaction has the write lock.
                unsafe { self.end_write() }
            }
            self.forget_history();
        });
        let Some(replication) = self.db().replication() else {
            throw_illegal_operation(b"No transaction log when promoting to write")
        };
        let history = replication.history_write(); // Throws
        self.history.set(history.map_or(null_mut(), HistoryRef::as_ptr));
        let history = history.expect("the replication has a history");
        // SAFETY: this is the history of the database, and the transaction has the write lock.
        let history_updated = unsafe { self.internal_advance_read(observer, VersionId::LATEST, history, true) };
        // Throws
        self.group().slab_alloc().init_mapping_management(self.version());
        // SAFETY: the group is in a write transaction from now on.
        unsafe { replication.initiate_transact(self.as_ptr(), self.version(), history_updated) }; // Throws
        // If the group has no top array, create the node structure for an
        // empty group now, to be ready for modifications.
        self.group().create_if_missing(); // Throws
        on_unwind.cancel();

        let [old, new] = [old_version, self.version()].map(Printable::uint);
        self.trace(c"Tr %1: Promote to write: %2 -> %3", &[self.log_id(), old, new]); // Throws
        self.stage.set(Stage::Writing);
    }

    /// The replication, to roll back. Throws if this is not a write transaction.
    fn replication_for_rollback(&self) -> &Replication {
        self.check_writing(); // Throws
        self.db()
            .replication()
            .unwrap_or_else(|| throw_illegal_operation(b"No transaction log when rolling back"))
    }

    /// `rollback_and_continue_as_read()`. Throws if this is not a write transaction.
    pub(crate) fn rollback_and_continue_as_read(&self) {
        self.replication_for_rollback(); // Throws
        // Mark all managed space (beyond the attached file) as free.
        // SAFETY: the group is attached to the last commit below, and its accessors with it.
        unsafe { self.db().reset_free_space_tracking() }; // Throws
        let read_lock = self.read_lock.get();
        read_lock_check(&read_lock);
        let ReadLockInfo { top_ref, file_size, .. } = read_lock;
        let group = self.group();
        // Since we had the write lock, we already have the latest encrypted pages
        // in memory.
        group.slab_alloc().update_reader_view(file_size as usize); // Throws
        group.update_allocator_wrappers(false);
        // SAFETY: the transaction has a read lock on the version, and the allocator has mapped it.
        unsafe { group.advance_transact(top_ref, None, false) }; // Throws
        if !self.holds_write_mutex() {
            // SAFETY: a write transaction has the write lock.
            unsafe { self.end_write() };
        }
        self.trace(c"Tr %1, Rollback", &[self.log_id()]); // Throws
        self.forget_history();
        self.stage.set(Stage::Reading);
    }

    /// `rollback_and_continue_as_read(observer)`: the observer gets the changes that are undone.
    pub(crate) fn rollback_and_continue_as_read_observed(&self, observer: Observer<'_>) {
        let changes = self.replication_for_rollback().uncommitted_changes(); // Throws
        if !changes.is_empty() {
            observer(&mut OneBlock(changes)); // Throws
        }
        self.rollback_and_continue_as_read(); // Throws
    }

    /// `parse_history(observer, begin, end)`: the observer gets the changes between the two versions.
    ///
    /// # Safety
    /// The history must have these versions.
    pub(crate) unsafe fn parse_history(&self, observer: Observer<'_>, begin: u64, end: u64) {
        let history = self.history().expect("the transaction has a history"); // Throws
        // SAFETY: same contract. The group of the history is this one.
        let mut changes = unsafe {
            history.ensure_updated(self.version()); // Throws
            ChangesetStream::new(history, begin, end)
        };
        observer(&mut changes); // Throws
    }
}
