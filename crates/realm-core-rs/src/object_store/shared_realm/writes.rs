//! The transactions of a realm that can write, those that wait until the write lock is free and until the disk has the
//! data, and the notifications of a realm.

use std::collections::VecDeque;

use super::*;
use crate::catch::{catch, catch_all, catchable, ExceptionPtr, FileAccessError, StdException};
use crate::cxx::with_string;
use crate::db::{call_with_lock, db_delete_files, p_bytes};
use crate::exceptions::throw_file_access_error;
use crate::file::file_exists;
use crate::object_store::scheduler::Work;
use crate::to_string::with_format;
use crate::transaction::replicate::copy_to;
use crate::transaction::{async_complete_writes, close as close_transaction, promote_to_async};
use crate::unique_function::UniqueFunction;

catchable! {
    /// `UnsupportedSchemaChange`
    struct UnsupportedSchemaChange: Exception => realm_rs_catch_unsupported_schema_change, "_ZTIN5realm5_impl23UnsupportedSchemaChangeE"
}

// ---------------------------------------------------------------------------
// The queues
// ---------------------------------------------------------------------------

/// `AsyncWriteDesc`: a transaction that waits for the write lock.
struct AsyncWrite {
    writer: Box<dyn Fn()>,
    notify_only: bool,
    handle: u32,
}

/// `AsyncCommitDesc`: a commit that is not written to the disk yet.
struct AsyncCommit {
    /// Gets the error, or null. `None` if it was cancelled.
    when_completed: Option<OnCommit>,
    handle: u32,
}

/// Called when a commit is on the disk, or with the exception that prevented it.
pub(crate) type OnCommit = Box<dyn Fn(&ExceptionPtr)>;

/// The transactions of a realm that are not completed yet.
#[derive(Default)]
pub(super) struct AsyncQueues {
    writes: RefCell<VecDeque<AsyncWrite>>,
    commits: RefCell<Vec<AsyncCommit>>,
    next_handle: Cell<u32>,
    /// How many functions are running that make the writes, and that call the completion functions.
    running_writes: Cell<usize>,
    running_completions: Cell<usize>,
    /// Whether the running write is only a notification that the realm has the write lock.
    notify_only: Cell<bool>,
    /// Whether the commit of the running write must be written to the disk before the next write.
    is_barrier_requested: Cell<bool>,
}

impl AsyncQueues {
    fn new_handle(&self) -> u32 {
        self.next_handle.replace(self.next_handle.get().wrapping_add(1))
    }

    fn is_running_completions(&self) -> bool {
        self.running_completions.get() != 0
    }

    fn is_running_writes(&self) -> bool {
        self.running_writes.get() != 0
    }

    fn has_writes(&self) -> bool {
        !self.writes.borrow().is_empty()
    }

    /// Removes a commit whose transaction failed.
    fn remove_commit(&self, handle: u32) {
        // The destructor of the callback calls the user, so the queue must not be borrowed then.
        let removed = {
            let mut commits = self.commits.borrow_mut();
            commits.iter().position(|commit| commit.handle == handle).map(|index| commits.remove(index))
        };
        drop(removed);
    }

    /// True if there is a write or a commit with this handle.
    fn cancel(&self, handle: u32) -> bool {
        let write = {
            let mut writes = self.writes.borrow_mut();
            writes.iter().position(|write| write.handle == handle).and_then(|index| writes.remove(index))
        };
        if write.is_some() {
            return true;
        }
        // Just delete the callback. It is important that we know that there are still commits pending.
        let when_completed = match self.commits.borrow_mut().iter_mut().find(|commit| commit.handle == handle) {
            Some(commit) => commit.when_completed.take(),
            None => return false,
        };
        drop(when_completed);
        true
    }

    fn clear(&self) {
        drop(self.writes.take());
        drop(self.commits.take());
    }
}

// ---------------------------------------------------------------------------
// Realm
// ---------------------------------------------------------------------------

impl Realm {
    // --- Completion functions ---

    /// `call_completion_callbacks()`
    pub(super) fn call_completion_callbacks(&self) {
        let queues = &self.queues;
        if queues.is_running_completions() || queues.commits.borrow().is_empty() {
            return;
        }
        let _running = CountGuard::new(&queues.running_completions);
        let error = self.current_transaction().map_or(ExceptionPtr::NULL, |transaction| transaction.take_commit_exception());
        let completions = queues.commits.take();
        for when_completed in completions.iter().filter_map(|commit| commit.when_completed.as_ref()) {
            when_completed(&error); // Throws
        }
    }

    /// `run_async_completions()`
    fn run_async_completions(&self) {
        self.call_completion_callbacks(); // Throws
        self.check_pending_write_requests(); // Throws
    }

    /// `check_pending_write_requests()`
    fn check_pending_write_requests(&self) {
        if !self.queues.has_writes() {
            return;
        }
        // A callback can have closed the realm, but that also clears the queue.
        if self.current_transaction().is_some_and(|transaction| transaction.is_async()) {
            self.run_writes_on_proper_thread(); // Throws
        } else {
            self.request_write_mutex(); // Throws
        }
    }

    // --- Scheduling ---

    /// Has the function called on the thread of the realm.
    fn invoke(&self, work: Work) {
        if let Some(scheduler) = self.scheduler.get() {
            scheduler.invoke(work); // Throws
        }
    }

    /// `run_writes_on_proper_thread()`
    fn run_writes_on_proper_thread(&self) {
        let realm = self.to_ref();
        self.invoke(Box::new(move || realm.run_writes())); // Throws
    }

    /// `async_request_write_mutex(realm)`: runs the writes when the realm has the write lock.
    fn request_write_mutex(&self) {
        let realm = self.to_ref();
        // This is called on another thread, which must not drop the realm
        let when_acquired = UniqueFunction::once(move || {
            if let Some(scheduler) = realm.scheduler.get() {
                scheduler.invoke(Box::new(move || realm.run_writes())); // Throws
            }
        });
        self.transaction().request_write_mutex(when_acquired); // Throws
    }

    /// `end_current_write(check_pending)`: writes the commits to the disk, if there are any, and gives up the write lock.
    fn end_current_write(&self, check_pending: bool) {
        let Some(transaction) = self.current_transaction() else { return };
        let realm = self.to_ref();
        // This is called on another thread
        let mut when_synchronized = UniqueFunction::once(move || {
            let scheduler = realm.scheduler.get();
            let realm = Cell::new(Some(realm));
            let complete = move || {
                // The realm is dropped here, and not when all of the work is done
                if let Some(realm) = realm.take() {
                    realm.run_async_completions() // Throws
                }
            };
            if let Some(scheduler) = scheduler {
                scheduler.invoke(Box::new(complete)); // Throws
            }
        });
        // SAFETY: the realm keeps the transaction until the function was called. If the user closes it, it waits for that.
        unsafe { async_complete_writes(&transaction, &mut when_synchronized) }; // Throws
        drop((transaction, when_synchronized));
        if check_pending && self.queues.commits.borrow().is_empty() {
            self.check_pending_write_requests(); // Throws
        }
    }

    // --- Asynchronous writes ---

    /// `run_writes()`
    fn run_writes(&self) {
        // The realm can be closed, and the disk may not have the last commits. There are more calls when it does.
        if self.current_transaction().is_none_or(|transaction| transaction.is_synchronizing()) {
            return;
        }
        // This is scheduled asynchronously after acquiring the write lock, so in that time a synchronous transaction may
        // have been started. If so, we'll be re-invoked when that transaction ends.
        if self.is_in_transaction() {
            return;
        }

        let queues = &self.queues;
        let running_writes = CountGuard::new(&queues.running_writes);
        let mut run_limit = 20; // max number of commits without full sync to disk
        while queues.has_writes() {
            // We might have made a sync commit and thereby given up the write lock
            let Some(transaction) = self.current_transaction() else { break };
            if !transaction.holds_write_mutex() {
                return;
            }
            drop(transaction);

            self.do_begin_transaction(); // Throws

            // It must not be in the queue any more when it runs
            let write = queues.writes.borrow_mut().pop_front();
            let (Some(write), Some(transaction)) = (write, self.current_transaction()) else { break };

            // prevent any calls to commit/cancel during a simple notification
            queues.notify_only.set(write.notify_only);
            queues.is_barrier_requested.set(false);
            let prev_version = transaction.version();
            drop(transaction);
            catch::<StdException>(
                || (write.writer)(), // Throws
                |exception| {
                    if let Some(transaction) = self.current_transaction() {
                        transaction.rollback_and_continue_as_read(); // Throws
                    }
                    queues.notify_only.set(false);
                    self.end_current_write(true); // Throws
                    exception.rethrow() // Throws
                },
            );

            // if we've merely delivered a notification, the full transaction will follow later
            // and terminate with a call to async commit or async cancel
            if queues.notify_only.replace(false) {
                return;
            }

            // Realm may have been closed in the write function
            let Some(transaction) = self.current_transaction() else { return };
            // if we've run the full transaction, there is follow up work to do:
            if transaction.version() > prev_version {
                // A commit was done during callback
                run_limit -= 1;
                if run_limit <= 0 {
                    break;
                }
            } else if transaction.stage() == Stage::Writing {
                // Still in writing stage - we make a rollback
                transaction.rollback_and_continue_as_read(); // Throws
            }
            if queues.is_barrier_requested.get() {
                break;
            }
        }

        self.end_current_write(true); // Throws
        drop(running_writes);
    }

    /// `async_begin_transaction(the_write_block, notify_only)`: calls `writer` when the realm has the write lock. The result
    /// is a handle to cancel it.
    pub(crate) fn async_begin_transaction(&self, writer: Box<dyn Fn()>, notify_only: bool) -> u32 {
        self.check_can_create_write_transaction(); // Throws
        if self.queues.is_running_completions() {
            throw_wrong_transaction_state(b"Can't begin a write transaction from inside a commit completion callback.");
        }
        if !self.scheduler.get().is_some_and(|scheduler| scheduler.can_invoke()) {
            let message = b"Cannot schedule async transaction. Make sure you are running from inside a run loop.";
            throw_wrong_transaction_state(message);
        }

        // make sure we have a (at least a) read transaction
        let transaction = self.transaction(); // Throws
        let handle = self.queues.new_handle();
        self.queues.writes.borrow_mut().push_back(AsyncWrite { writer, notify_only, handle });

        if !self.queues.is_running_writes() && !transaction.is_async() && transaction.stage() != Stage::Writing {
            self.request_write_mutex(); // Throws
        }
        handle
    }

    /// `async_commit_transaction(completion, allow_grouping)`: ends the transaction, and calls `when_completed` when the
    /// commit is on the disk. The result is a handle to cancel that call.
    pub(crate) fn async_commit_transaction(&self, when_completed: OnCommit, allow_grouping: bool) -> u32 {
        self.check_can_create_write_transaction(); // Throws
        if self.queues.is_running_completions() {
            throw_wrong_transaction_state(b"Can't commit a write transaction from inside a commit completion callback.");
        }
        if !self.is_in_transaction() {
            throw_wrong_transaction_state(b"Can't commit a non-existing write transaction");
        }

        // SAFETY: this is a write transaction.
        unsafe { promote_to_async(&self.transaction()) }; // Throws
        // grab a version lock on current version, push it along with the done block
        // do in-buffer-cache commit_transaction();
        let handle = self.queues.new_handle();
        self.queues.commits.borrow_mut().push(AsyncCommit { when_completed: Some(when_completed), handle });
        catch_all(
            || self.coordinator().commit_write(self, false), // Throws
            |exception| {
                // If the exception happened before the commit, we need to roll back the
                // transaction and remove the completion handler from the queue
                if self.is_in_transaction() {
                    self.cancel_transaction(); // Throws
                    self.queues.remove_commit(handle);
                } else if self.has_transaction() {
                    self.end_current_write(false); // Throws
                }
                exception.rethrow() // Throws
            },
        );

        if self.queues.is_running_writes() {
            // we're called from with the callback loop and it will take care of releasing lock
            // if applicable, and of triggering followup runs of callbacks
            if !allow_grouping {
                self.queues.is_barrier_requested.set(true);
            }
        } else if allow_grouping {
            // we're called from outside the callback loop so we have to take care of
            // releasing any lock and of keeping callbacks coming.
            self.run_writes(); // Throws
        } else {
            self.end_current_write(false); // Throws
        }
        handle
    }

    /// `async_cancel_transaction(handle)`: false if there is no write or commit with this handle.
    pub(crate) fn async_cancel_transaction(&self, handle: u32) -> bool {
        self.verify_thread(); // Throws
        self.verify_open(); // Throws
        self.queues.cancel(handle)
    }

    // --- Synchronous writes ---

    pub(crate) fn begin_transaction(&self) {
        self.check_can_create_write_transaction(); // Throws
        if self.is_in_transaction() {
            throw_wrong_transaction_state(b"The Realm is already in a write transaction");
        }
        // make sure we have a read transaction
        self.transaction(); // Throws
        self.do_begin_transaction(); // Throws
    }

    /// Calls `advance`, which can find that another process has changed the schema.
    fn with_schema_errors(&self, advance: impl FnOnce()) {
        catch::<UnsupportedSchemaChange>(advance, |exception| {
            self.translate_schema_error(); // Throws
            // Something strange happened so just rethrow the old exception
            exception.rethrow() // Throws
        });
    }

    /// `do_begin_transaction()`
    fn do_begin_transaction(&self) {
        let sending_notifications = CountGuard::new(&self.sending_notifications);
        self.with_schema_errors(|| self.coordinator().promote_to_write(self)); // Throws
        self.cache_new_schema(); // Throws
        if self.current_transaction().is_some_and(|transaction| !transaction.has_unsynced_commits()) {
            self.call_completion_callbacks(); // Throws
        }
        drop(sending_notifications);
    }

    pub(crate) fn commit_transaction(&self) {
        self.check_can_create_write_transaction(); // Throws
        if !self.is_in_transaction() {
            throw_wrong_transaction_state(b"Can't commit a non-existing write transaction");
        }

        self.coordinator().commit_write(self, true); // Throws
        self.cache_new_schema(); // Throws

        // Realm might have been closed
        if self.has_transaction() {
            // Any previous async commits got flushed along with the sync commit
            self.call_completion_callbacks(); // Throws
            // If we have pending async writes we need to rerequest the write mutex
            self.check_pending_write_requests(); // Throws
        }
    }

    pub(crate) fn cancel_transaction(&self) {
        self.check_can_create_write_transaction(); // Throws
        if self.queues.is_running_completions() {
            throw_wrong_transaction_state(b"Can't cancel a write transaction from inside a commit completion callback.");
        }
        if !self.is_in_transaction() {
            throw_wrong_transaction_state(b"Can't cancel a non-existing write transaction");
        }

        self.transaction().rollback_and_continue_as_read(); // Throws

        if self.has_transaction() && !self.queues.is_running_writes() {
            if self.queues.has_writes() {
                self.check_pending_write_requests(); // Throws
            } else {
                self.end_current_write(true); // Throws
            }
        }
    }

    /// `do_invalidate()`: ends the transaction.
    pub(super) fn do_invalidate(&self) {
        if let Some(transaction) = self.current_transaction().filter(|_| !self.is_immutable()) {
            prepare_for_close(&transaction); // Throws
            self.call_completion_callbacks(); // Throws
            close_transaction(&transaction); // Throws
        }
        self.transaction.set(None);
        self.queues.clear();
    }

    // --- Notifications and refresh ---

    /// `notify()`: there is a new version, or a notifier has new results.
    pub(super) fn notify(&self) {
        if self.is_closed() || self.is_in_transaction() || self.is_frozen() {
            return;
        }
        self.verify_thread(); // Throws

        let coordinator = self.coordinator();
        let sending_notifications = CountGuard::new(&self.sending_notifications);
        if !coordinator.can_advance(self) {
            coordinator.process_available_async(self); // Throws
        } else if self.auto_refresh.get() {
            if self.has_transaction() {
                self.with_schema_errors(|| coordinator.advance_to_ready(self)); // Throws
                self.cache_new_schema(); // Throws
            } else {
                if let Some(context) = self.binding_context() {
                    context.did_change(None); // Throws
                }
                if !self.is_closed() {
                    coordinator.process_available_async(self); // Throws
                }
            }
        }
        drop(sending_notifications);
    }

    /// `refresh()`: true if the version changed, or there was none.
    pub(crate) fn refresh(&self) -> bool {
        self.verify_thread(); // Throws
        self.do_refresh() // Throws
    }

    pub(super) fn do_refresh(&self) -> bool {
        // Frozen Realms never change.
        if self.is_frozen() {
            return false;
        }
        if self.is_immutable() {
            throw_wrong_transaction_state(b"Can't refresh an immutable Realm.");
        }
        // can't be any new changes if we're in a write transaction
        // don't advance if we're already in the process of advancing as that just
        // makes things needlessly complicated
        if self.is_in_transaction() || self.sending_notifications.get() != 0 {
            return false;
        }

        let sending_notifications = CountGuard::new(&self.sending_notifications);
        if self.has_transaction() {
            let mut version_changed = false;
            self.with_schema_errors(|| {
                version_changed = self.coordinator().advance_to_latest(self) && !self.is_closed(); // Throws
                self.cache_new_schema(); // Throws
            });
            return version_changed;
        }

        // No current read transaction, so just create a new one
        self.transaction(); // Throws
        self.coordinator().process_available_async(self); // Throws
        drop(sending_notifications);
        true
    }

    // --- Copies ---

    /// `convert(config, merge_into_existing)`: copies the data to the file of `config`.
    pub(crate) fn convert(&self, config: &RealmConfig, merge_into_existing: bool) {
        self.verify_thread(); // Throws
        self.verify_open(); // Throws

        if merge_into_existing && with_string(&config.path, |path| file_exists(path)) {
            let destination = Realm::open(config.clone()); // Throws
            destination.begin_transaction(); // Throws
            // SAFETY: the destination can write.
            unsafe { copy_to(self.transaction().group(), destination.transaction().shared()) }; // Throws
            destination.commit_transaction(); // Throws
            return;
        }

        let key = config.encryption_key();
        let transaction = self.transaction(); // Throws
        if config.force_sync_history {
            self.coordinator().db().write_copy(&config.path, key); // Throws
        } else {
            transaction.group().write_path(&config.path, key, 0, true); // Throws
        }
    }
}

/// `throw InvalidEncryptionKey()`
#[cold]
pub(crate) fn throw_invalid_encryption_key() -> ! {
    throw(Class::InvalidEncryptionKey, code::InvalidEncryptionKey, b"Encryption key must be 64 bytes.")
}

/// `delete_files(realm_file_path, did_delete)`. Throws if a realm uses the file. As in C++, `did_delete` does not change
/// if there is only a directory for the file.
pub(crate) fn delete_files(path: &[u8], mut did_delete: Option<&mut bool>) {
    let mut is_locked = false;
    let is_missing = with_string(path, |path| {
        catch::<FileAccessError>(
            || is_locked = call_with_lock(path, |path| db_delete_files(path, did_delete.as_deref_mut(), 0)), // Throws
            |exception| {
                // This is thrown only if the parent directory of the lock file does not exist,
                // which obviously indicates that we didn't need to delete anything
                if exception.file_error().0 != code::FileNotFound {
                    exception.rethrow() // Throws
                }
            },
        )
    });
    if is_missing {
        if let Some(did_delete) = did_delete {
            *did_delete = false;
        }
        return;
    }
    if !is_locked {
        with_format(c"Cannot delete files of an open Realm: '%1' is still in use.", &[p_bytes(path)], |message| {
            throw_file_access_error(code::DeleteOnOpenRealm, message, path, 0) // Throws
        })
    }
}
