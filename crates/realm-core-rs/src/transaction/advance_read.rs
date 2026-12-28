//! Port of the `Transaction::advance_read<_impl::NullInstructionObserver>`
//! instantiation (transaction.hpp:342-356, `internal_advance_read` at
//! transaction.hpp:470-529).
//!
//! The template is instantiated by object-store code (`Dictionary` and
//! `ResultsNotifier`, both ported). Their objects were the only definers of the
//! comdat, so this module owns it now. Every caller in the tree passes a null
//! observer. The `if (observer)` branch (an inlined
//! `parse_transact_log(in, NullInstructionObserver&)` validation pass) is
//! therefore not mirrored: it ends in `REALM_UNREACHABLE()`.

use super::{Stage, Transaction};
use crate::abi::array::LocalArray;
use crate::db::txn::{db_release_read_lock, ReadLockGuard};
use crate::db::{throw_wrong_transaction_state, LockType, Printable, ReadLockInfo, VersionId};
use crate::group::handle::Group;
use crate::history::handle::HistoryRef;
use crate::obj::throw_illegal_operation;
use crate::transact_log::parser::{BlockStream, ChangesetStream};

/// Parses a log for an instruction observer.
pub(crate) type Observer<'f> = &'f mut dyn FnMut(&mut dyn BlockStream<'_>);

impl Transaction {
    /// `internal_advance_read(observer, version_id, history, writable)`: false if the transaction is at that
    /// version already.
    ///
    /// `observer`, when present, is `parse_transact_log(in, *observer)` over the stream it is handed.
    ///
    /// # Safety
    /// `history` must be that of the database. If the group is to be writable, this thread must have the
    /// write lock.
    pub(super) unsafe fn internal_advance_read(
        &self,
        observer: Option<Observer<'_>>,
        version_id: VersionId,
        history: HistoryRef<'_>,
        writable: bool,
    ) -> bool {
        let db = self.db();
        let new_read_lock = db.grab_read_lock(LockType::Live, version_id); // Throws
        let old_version = self.version();
        if new_read_lock.version == old_version {
            db_release_read_lock(db, &new_read_lock);
            // History::update_early_from_top_ref() was not called; update the
            // allocator wrappers merely to update write protection.
            self.group().update_allocator_wrappers(writable);
            self.trace(c"Tr %1: Already on version: %2", &[self.log_id(), Printable::uint(old_version)]); // Throws
            return false;
        }
        // Releases the new lock if this unwinds before it is taken over.
        let new_read_lock = ReadLockGuard::new(db, new_read_lock);
        let ReadLockInfo { version: new_version, file_size, top_ref, .. } = *new_read_lock;

        // Synchronize the reader's view of the file.
        let alloc = self.group().slab_alloc();
        alloc.update_reader_view(file_size as usize); // Throws
        self.group().update_allocator_wrappers(writable);
        // SAFETY: the new read lock keeps the version, and the allocator has mapped it.
        unsafe {
            let top = LocalArray::new(alloc.as_ptr());
            if top_ref != 0 {
                top.as_ptr().init_from_ref(top_ref as usize);
            }
            history.update_from_ref_and_version(Group::history_ref_in(&top), new_version); // Throws
        }
        // SAFETY: the history has the changesets between the two versions, which have read locks.
        let changes = || unsafe { ChangesetStream::new(history, old_version, new_version) };
        if let Some(parse) = observer {
            // This has to happen in the context of the originally bound snapshot
            // and while the read transaction is still in a fully functional state.
            parse(&mut changes()); // Throws
        }
        // SAFETY: the new read lock keeps the version, and the caller has the write lock if this can write.
        unsafe { self.group().advance_transact(top_ref, Some(&mut changes()), writable) }; // Throws
        let new_read_lock = new_read_lock.release();
        db_release_read_lock(db, &self.read_lock.replace(new_read_lock));

        let versions = [old_version, new_version, top_ref].map(Printable::uint);
        let [old, new, top_ref] = versions;
        self.trace(c"Tr %1: Advance read: %2 -> %3 ref %4", &[self.log_id(), old, new, top_ref]); // Throws
        true
    }

    /// `advance_read(observer, version_id)`. Throws if this is not a read transaction, or if the version is
    /// older than that of the transaction.
    pub(crate) fn advance_read(&self, observer: Option<Observer<'_>>, version_id: VersionId) {
        if self.stage() != Stage::Reading {
            throw_wrong_transaction_state(b"Not a read transaction");
        }
        // It is an error if the new version precedes the currently bound one.
        if version_id.version < self.version() {
            throw_illegal_operation(b"Requesting an older version when advancing");
        }
        // Throws
        let Some(history) = self.history() else {
            throw_illegal_operation(b"No transaction log when advancing")
        };
        // SAFETY: this is the history of the database.
        unsafe { self.internal_advance_read(observer, version_id, history, false) }; // Throws
    }
}

/// `void Transaction::advance_read<NullInstructionObserver>(NullInstructionObserver*, VersionID)`
///
/// `observer` must be null: no caller in the tree passes one (see the module comment).
#[export_name = "_ZN5realm11Transaction12advance_readINS_5_impl23NullInstructionObserverEEEvPT_NS_9VersionIDE"]
pub extern "C-unwind" fn advance_read_null_observer(this: &Transaction, observer: *const u8, version_id: VersionId) {
    assert!(observer.is_null(), "a null observer observes nothing");
    this.advance_read(None, version_id); // Throws
}
