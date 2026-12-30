//! `Realm`'s write transactions: the synchronous `begin`/`commit`/`cancel`,
//! the asynchronous write queue (`m_async_write_q`, a
//! `deque<AsyncWriteDesc>`) and commit queue (`m_async_commit_q`, a
//! `vector<AsyncCommitDesc>`), `run_writes` and its scheduling lambdas,
//! `notify`/`refresh`, `invalidate`, `convert` and `delete_files`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use std::cell::RefCell;
use std::collections::VecDeque;

use super::*;
use crate::catch::{catch, ExceptionPtr, StdException};
use crate::cxx::with_string;
use crate::transaction::{
    async_complete_writes as transaction_async_complete_writes,
    promote_to_async as transaction_promote_to_async, Transaction,
};
use crate::transaction::replicate::copy_to as transaction_copy_to;

/// `Transaction` virtual `get_repl()` and `Replication` virtual
/// `get_history_type()`.
const TR_GET_REPL: usize = 0x28;
const REPL_GET_HISTORY_TYPE: usize = 0xf0;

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
}

impl AsyncQueues {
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

/// The transactions of a realm that are not completed yet.
///
/// # Safety
/// `this` must be a `Realm`, which lives during `'a`.
unsafe fn queues<'a>(this: *const u8) -> &'a AsyncQueues {
    // SAFETY: same contract.
    unsafe { &*queues_ptr(this) }
}

// ---------------------------------------------------------------------------
// Completion callbacks and scheduling
// ---------------------------------------------------------------------------

/// `void call_completion_callbacks()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
pub unsafe extern "C-unwind" fn call_completion_callbacks(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if rd::<usize>(this, R_RUNNING_COMPLETIONS) != 0 || queues(this).commits.borrow().is_empty() {
            return;
        }
        let _sending_completions = CountGuard::new(at(this, R_RUNNING_COMPLETIONS));
        let error = Transaction::from_ptr(tr(this)).take_commit_exception();
        let completions = queues(this).commits.take();
        for when_completed in completions.iter().filter_map(|commit| commit.when_completed.as_ref()) {
            when_completed(&error); // Throws
        }
    }
}

/// `void run_async_completions()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
pub unsafe extern "C-unwind" fn run_async_completions(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        call_completion_callbacks(this);
        check_pending_write_requests(this);
    }
}

/// `void check_pending_write_requests()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
pub unsafe extern "C-unwind" fn check_pending_write_requests(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !queues(this).writes.borrow().is_empty() {
            if Transaction::from_ptr(tr(this)).is_async() {
                run_writes_on_proper_thread(this);
            } else {
                coord_async_request_write_mutex(coord(this), this);
            }
        }
    }
}

/// `void run_writes_on_proper_thread()`
///
/// # Safety
/// `this` must be a live `Realm`.
unsafe fn run_writes_on_proper_thread(this: *mut u8) {
    // SAFETY: same contract. The function keeps the realm alive.
    unsafe {
        let realm = db_shared_from_this(this);
        sched_invoke(rd(this, R_SCHED), UniqueFunction::once(move || run_writes(realm.get()))); // Throws
    }
}

/// `void end_current_write(bool check_pending = true)`
///
/// # Safety
/// `this` must be a live `Realm`.
unsafe fn end_current_write(this: *mut u8, check_pending: bool) {
    // SAFETY: same contract. The functions keep the realm alive.
    unsafe {
        let t = tr(this);
        if t.is_null() {
            return;
        }
        let realm = db_shared_from_this(this);
        let mut when_synchronized = UniqueFunction::once(move || {
            // This can be another thread. The scheduler must live until the function is there.
            let scheduler = owned(sp_copy(realm.get().add(R_SCHED)));
            let complete = UniqueFunction::once(move || run_async_completions(realm.get()));
            sched_invoke(scheduler.get(), complete); // Throws
        });
        transaction_async_complete_writes(Transaction::from_ptr(t), &mut when_synchronized); // Throws
        drop(when_synchronized);
        if check_pending && queues(this).commits.borrow().is_empty() {
            check_pending_write_requests(this); // Throws
        }
    }
}

// ---------------------------------------------------------------------------
// Asynchronous writes
// ---------------------------------------------------------------------------

/// `void run_writes()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
pub unsafe extern "C-unwind" fn run_writes(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = tr(this);
        if t.is_null() {
            // Realm might have been closed
            return;
        }
        if Transaction::from_ptr(t).is_synchronizing() {
            // Wait for the synchronization complete callback before we run more
            // writes as we can't add commits while in that state
            return;
        }
        if is_in_transaction(this) {
            // A synchronous transaction was started in the meantime; we'll be
            // re-invoked when that transaction ends.
            return;
        }

        let running_writes = CountGuard::new(at(this, R_RUNNING_WRITES));
        let mut run_limit: i32 = 20; // max number of commits without full sync to disk
        while !queues(this).writes.borrow().is_empty() && !tr(this).is_null() {
            // We might have made a sync commit and thereby given up the write lock
            if !Transaction::from_ptr(tr(this)).holds_write_mutex() {
                return;
            }

            do_begin_transaction(this);

            // It must not be in the queue any more when it runs
            let Some(write) = queues(this).writes.borrow_mut().pop_front() else { break };

            // prevent any calls to commit/cancel during a simple notification
            wr(this, R_NOTIFY_ONLY, write.notify_only);
            wr(this, R_BARRIER, 0u8);
            let prev_version = tr_version(tr(this));
            catch::<StdException>(
                || (write.writer)(), // Throws
                |exception| {
                    let t = tr(this);
                    if !t.is_null() {
                        Transaction::from_ptr(t).rollback_and_continue_as_read(); // Throws
                    }
                    wr(this, R_NOTIFY_ONLY, 0u8);
                    end_current_write(this, true); // Throws
                    exception.rethrow() // Throws
                },
            );

            // if we've merely delivered a notification, the full transaction will follow later
            // and terminate with a call to async commit or async cancel
            if rd::<u8>(this, R_NOTIFY_ONLY) != 0 {
                wr(this, R_NOTIFY_ONLY, 0u8);
                return;
            }

            // Realm may have been closed in the write function
            let t = tr(this);
            if t.is_null() {
                return;
            }

            let new_version = tr_version(t);
            // if we've run the full transaction, there is follow up work to do:
            if new_version > prev_version {
                // A commit was done during callback
                run_limit -= 1;
                if run_limit <= 0 {
                    break;
                }
            } else if tr_stage(t) == STAGE_WRITING {
                // Still in writing stage - we make a rollback
                Transaction::from_ptr(transaction(this)).rollback_and_continue_as_read(); // Throws
            }
            if rd::<u8>(this, R_BARRIER) != 0 {
                break;
            }
        }

        end_current_write(this, true);
        drop(running_writes);
    }
}

/// `async_begin_transaction(the_write_block, notify_only)`: calls `writer` when the realm has the write lock. The result is
/// a handle to cancel it.
///
/// # Safety
/// `this` must be a live `Realm`.
pub(crate) unsafe fn async_begin_transaction(this: *mut u8, writer: Box<dyn Fn()>, notify_only: bool) -> u32 {
    // SAFETY: same contract.
    unsafe {
        check_can_create_write_transaction(this);
        if rd::<usize>(this, R_RUNNING_COMPLETIONS) != 0 {
            throw_wts(b"Can't begin a write transaction from inside a commit completion callback.");
        }
        if !sched_can_invoke(rd(this, R_SCHED)) {
            throw_wts(b"Cannot schedule async transaction. Make sure you are running from inside a run loop.");
        }

        // make sure we have a (at least a) read transaction
        transaction(this);
        let handle: u32 = rd(this, R_HANDLE);
        wr(this, R_HANDLE, handle.wrapping_add(1));
        queues(this).writes.borrow_mut().push_back(AsyncWrite { writer, notify_only, handle });

        if rd::<usize>(this, R_RUNNING_WRITES) == 0
            && !Transaction::from_ptr(tr(this)).is_async()
            && tr_stage(tr(this)) != STAGE_WRITING
        {
            coord_async_request_write_mutex(coord(this), this);
        }
        handle
    }
}

/// `async_commit_transaction(completion, allow_grouping)`: ends the transaction, and calls `when_completed` when the commit
/// is on the disk. The result is a handle to cancel that call.
///
/// # Safety
/// `this` must be a live `Realm`.
pub(crate) unsafe fn async_commit_transaction(this: *mut u8, when_completed: OnCommit, allow_grouping: bool) -> u32 {
    // SAFETY: same contract.
    unsafe {
        check_can_create_write_transaction(this);
        if rd::<usize>(this, R_RUNNING_COMPLETIONS) != 0 {
            throw_wts(b"Can't commit a write transaction from inside a commit completion callback.");
        }
        if !is_in_transaction(this) {
            throw_wts(b"Can't commit a non-existing write transaction");
        }

        transaction_promote_to_async(Transaction::from_ptr(tr(this)));
        // grab a version lock on current version, push it along with the done block
        // do in-buffer-cache commit_transaction();
        let handle: u32 = rd(this, R_HANDLE);
        wr(this, R_HANDLE, handle.wrapping_add(1));
        queues(this).commits.borrow_mut().push(AsyncCommit { when_completed: Some(when_completed), handle });
        catch_all(
            || coord_commit_write(coord(this), this, false),
            |_| {
                // If the exception happened before the commit, we need to roll back the
                // transaction and remove the completion handler from the queue
                if is_in_transaction(this) {
                    cancel_transaction(this);
                    queues(this).remove_commit(handle);
                } else if !tr(this).is_null() {
                    end_current_write(this, false);
                }
                cxa_rethrow();
            },
        );

        if rd::<usize>(this, R_RUNNING_WRITES) != 0 {
            // we're called from with the callback loop and it will take care of releasing lock
            // if applicable, and of triggering followup runs of callbacks
            if !allow_grouping {
                wr(this, R_BARRIER, 1u8);
            }
        } else if allow_grouping {
            // we're called from outside the callback loop so we have to take care of
            // releasing any lock and of keeping callbacks coming.
            run_writes(this);
        } else {
            end_current_write(this, false);
        }
        handle
    }
}

/// `bool async_cancel_transaction(AsyncHandle handle)`
///
/// # Safety
///
/// `this` points to a live `Realm`.
pub unsafe extern "C-unwind" fn async_cancel_transaction(this: *mut u8, handle: u32) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_thread(this);
        verify_open(this);
        queues(this).cancel(handle)
    }
}

// ---------------------------------------------------------------------------
// Synchronous writes
// ---------------------------------------------------------------------------

/// `void begin_transaction()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
pub unsafe extern "C-unwind" fn begin_transaction(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        check_can_create_write_transaction(this);
        if is_in_transaction(this) {
            throw_wts(b"The Realm is already in a write transaction");
        }
        // Any of the callbacks to user code below could drop the last remaining
        // strong reference to `this`
        let retain_self = db_shared_from_this(this);
        // make sure we have a read transaction
        transaction(this);
        do_begin_transaction(this);
        drop(retain_self);
    }
}

/// `void do_begin_transaction()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
pub unsafe extern "C-unwind" fn do_begin_transaction(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let sending_notifications = CountGuard::new(at(this, R_SENDING));
        catch_unsupported_schema_change(
            || coord_promote_to_write(coord(this), this),
            |_| super::schema::translate_schema_error(this),
        );
        super::schema::cache_new_schema(this);
        let t = tr(this);
        if !t.is_null() && !Transaction::from_ptr(t).has_unsynced_commits() {
            call_completion_callbacks(this);
        }
        drop(sending_notifications);
    }
}

/// `void commit_transaction()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
pub unsafe extern "C-unwind" fn commit_transaction(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        check_can_create_write_transaction(this);
        if !is_in_transaction(this) {
            throw_wts(b"Can't commit a non-existing write transaction");
        }

        let prev_version = tr_version_id(transaction(this));
        let audit = audit_context(this);
        if !audit.is_null() {
            let f: unsafe extern "C-unwind" fn(*mut u8, VersionId) = core::mem::transmute(vslot(audit, AUDIT_PREPARE_FOR_WRITE));
            f(audit, prev_version);
        }

        coord_commit_write(coord(this), this, true);
        super::schema::cache_new_schema(this);

        // Realm might have been closed
        if !tr(this).is_null() {
            // Any previous async commits got flushed along with the sync commit
            call_completion_callbacks(this);
            // If we have pending async writes we need to rerequest the write mutex
            check_pending_write_requests(this);
        }
        let audit = audit_context(this);
        if !audit.is_null() {
            let f: unsafe extern "C-unwind" fn(*mut u8, VersionId, VersionId) = core::mem::transmute(vslot(audit, AUDIT_RECORD_WRITE));
            f(audit, prev_version, tr_version_id(transaction(this)));
        }
    }
}

/// `void cancel_transaction()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
pub unsafe extern "C-unwind" fn cancel_transaction(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        check_can_create_write_transaction(this);
        if rd::<usize>(this, R_RUNNING_COMPLETIONS) != 0 {
            throw_wts(b"Can't cancel a write transaction from inside a commit completion callback.");
        }
        if !is_in_transaction(this) {
            throw_wts(b"Can't cancel a non-existing write transaction");
        }

        Transaction::from_ptr(transaction(this)).rollback_and_continue_as_read(); // Throws

        if !tr(this).is_null() && rd::<usize>(this, R_RUNNING_WRITES) == 0 {
            if queues(this).writes.borrow().is_empty() {
                end_current_write(this, true);
            } else {
                check_pending_write_requests(this);
            }
        }
    }
}

/// `void do_invalidate()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
pub unsafe extern "C-unwind" fn do_invalidate(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !immutable(this) {
            let t = tr(this);
            if !t.is_null() {
                transaction_prepare_for_close(Transaction::from_ptr(t));
                call_completion_callbacks(this);
                transaction_close(Transaction::from_ptr(transaction(this)));
            }
        }
        sp_reset(this.add(R_TR));
        queues(this).clear();
    }
}

// ---------------------------------------------------------------------------
// Notifications and refresh
// ---------------------------------------------------------------------------

/// `void notify()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
pub unsafe extern "C-unwind" fn notify(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if is_closed(this) || is_in_transaction(this) || frozen(this) {
            return;
        }
        verify_thread(this);

        // Any of the callbacks to user code below could drop the last remaining
        // strong reference to `this`
        let retain_self = db_shared_from_this(this);

        if !coord_can_advance(coord(this), this) {
            let sending_notifications = CountGuard::new(at(this, R_SENDING));
            coord_process_available_async(coord(this), this);
            drop(sending_notifications);
            return;
        }

        let sending_notifications = CountGuard::new(at(this, R_SENDING));
        if rd::<u8>(this, R_AUTO_REFRESH) != 0 {
            if !tr(this).is_null() {
                catch_unsupported_schema_change(
                    || coord_advance_to_ready(coord(this), this),
                    |_| super::schema::translate_schema_error(this),
                );
                if !is_closed(this) {
                    super::schema::cache_new_schema(this);
                }
            } else {
                if let Some(context) = binding_context(this) {
                    context.did_change(None); // Throws
                }
                if !is_closed(this) {
                    coord_process_available_async(coord(this), this);
                }
            }
        }
        drop(sending_notifications);
        drop(retain_self);
    }
}

/// `bool refresh()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
pub unsafe extern "C-unwind" fn refresh(this: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_thread(this);
        do_refresh(this)
    }
}

/// `bool do_refresh()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
pub unsafe extern "C-unwind" fn do_refresh(this: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // Frozen Realms never change.
        if frozen(this) {
            return false;
        }
        if immutable(this) {
            throw_wts(b"Can't refresh an immutable Realm.");
        }
        // can't be any new changes if we're in a write transaction
        if is_in_transaction(this) {
            return false;
        }
        // don't advance if we're already in the process of advancing as that just
        // makes things needlessly complicated
        if rd::<usize>(this, R_SENDING) != 0 {
            return false;
        }

        // Any of the callbacks to user code below could drop the last remaining
        // strong reference to `this`
        let retain_self = db_shared_from_this(this);

        let sending_notifications = CountGuard::new(at(this, R_SENDING));
        if !tr(this).is_null() {
            let mut result: Option<bool> = None;
            catch_unsupported_schema_change(
                || {
                    let version_changed = coord_advance_to_latest(coord(this), this);
                    if is_closed(this) {
                        result = Some(false);
                        return;
                    }
                    super::schema::cache_new_schema(this);
                    result = Some(version_changed);
                },
                |_| super::schema::translate_schema_error(this),
            );
            if let Some(r) = result {
                drop(sending_notifications);
                drop(retain_self);
                return r;
            }
        }

        // No current read transaction, so just create a new one
        transaction(this);
        coord_process_available_async(coord(this), this);
        drop(sending_notifications);
        drop(retain_self);
        true
    }
}

// ---------------------------------------------------------------------------
// convert / delete_files
// ---------------------------------------------------------------------------

/// `void convert(const Config& config, bool merge_into_existing = true)`
///
/// # Safety
///
/// `this` points to a live `Realm`.
pub(super) unsafe fn convert(this: *mut u8, config: &RealmConfig, merge_into_existing: bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_thread(this);
        verify_open(this);

        if merge_into_existing && with_string(&config.path, |path| file_exists(path)) {
            let mut dest: Sp = [null_mut(); 2];
            get_shared_realm(&mut dest, config.clone());
            let destination_realm = owned(dest);
            let d = destination_realm.get();
            begin_transaction(d);
            let destination = owned(sp_copy(d.add(R_TR)));
            {
                let arg = owned(sp_copy((&raw const destination.0).cast()));
                let source = Group::at(tr(this));
                transaction_copy_to(source, &arg);
            }
            commit_transaction(d);
            drop(destination);
            drop(destination_realm);
            return;
        }

        let key_len = config.encryption_key.len();
        if key_len != 0 && key_len != 64 {
            throw_invalid_encryption_key();
        }

        let t = transaction(this);
        // Group::get_replication() is `*get_repl()`: the virtual returns `Replication* const*`.
        let get_repl: unsafe extern "C-unwind" fn(*mut u8) -> *const *mut u8 = core::mem::transmute(vslot(t, TR_GET_REPL));
        let repl = *get_repl(t);
        if !repl.is_null() {
            // src_is_sync only matters for sync builds, but the call is made.
            let get_history_type: unsafe extern "C-unwind" fn(*mut u8) -> i32 =
                core::mem::transmute(vslot(repl, REPL_GET_HISTORY_TYPE));
            let _ = get_history_type(repl);
        }
        let key = config.encryption_key_ptr();
        if config.force_sync_history {
            coord_write_copy(coord(this), config.path.len(), config.path.as_ptr(), key);
        } else {
            Group::at(t).write_path(&config.path, key.cast::<[u8; 64]>().as_ref(), 0, true);
        }
    }
}

/// `throw InvalidEncryptionKey()`
#[cold]
pub(crate) fn throw_invalid_encryption_key() -> ! {
    use crate::exceptions::InvalidEncryptionKey as T;
    /// The thrown exception's destructor.
    ///
    /// # Safety
    /// `p` points to the constructed exception, not used again.
    unsafe extern "C" fn d1(p: *mut u8) {
        // SAFETY: the runtime calls this once on the constructed exception.
        unsafe { T::d1(p) }
    }
    let pe = PendingException::new(crate::abi::layout::Exception_SIZE);
    let e = pe.ptr();
    let msg = b"Encryption key must be 64 bytes.";
    // SAFETY: `e` is fresh exception storage of the right size; the message
    // is a static byte string; the vptr store and throw match the class.
    unsafe {
        crate::exceptions::invalid_argument_c1(e, crate::error_codes::code::InvalidEncryptionKey, msg.len(), msg.as_ptr());
        *(e as *mut *const u8) = T::VTABLE.as_ptr().cast::<u8>().wrapping_add(16);
        pe.throw(T::TI.as_ptr().cast(), d1)
    }
}

/// `static void delete_files(const std::string& realm_file_path, bool* did_delete_realm = nullptr)`
///
/// # Safety
///
/// `path` points to a live `std::string`. `did_delete_realm` is null or writable.
pub(super) unsafe fn delete_files(path: *const u8, did_delete_realm: *mut bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        /// The `[=](auto const& path) { DB::delete_files(path, did_delete_realm); }`
        /// lambda behind the `FunctionRef`.
        ///
        /// # Safety
        ///
        /// `obj` points to the lambda's `did_delete_realm` capture. `path` points to a live `std::string`.
        unsafe extern "C-unwind" fn thunk(obj: *mut u8, path: *const u8) {
            // SAFETY: the caller guarantees the pointers (see `# Safety`).
            unsafe {
                crate::db::db_delete_files(&*path.cast(), (*(obj as *const *mut bool)).as_mut(), 0);
            }
        }
        let mut lambda: *mut bool = did_delete_realm;
        let fref: [*mut u8; 2] = [(&raw mut lambda).cast(), thunk as *mut u8];
        let mut lock_successful = false;
        let caught = catch_file_access_error(
            || lock_successful = crate::db::db_call_with_lock(&*path.cast(), &*(&raw const fref).cast()),
            |e| {
                if crate::exceptions::exception_code(&*e.cast()) != crate::error_codes::code::FileNotFound {
                    cxa_rethrow();
                }
                // Thrown only if the parent directory of the lock file does not exist,
                // which obviously indicates that we didn't need to delete anything
                if !did_delete_realm.is_null() {
                    *did_delete_realm = false;
                }
            },
        );
        if caught {
            return;
        }
        if !lock_successful {
            throw_delete_on_open_realm(path);
        }
    }
}

/// `throw FileAccessError(ErrorCodes::DeleteOnOpenRealm, util::format(...), realm_file_path)`
///
/// # Safety
///
/// `path` points to a live `std::string`.
#[cold]
unsafe fn throw_delete_on_open_realm(path: *const u8) -> ! {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        use crate::exceptions::FileAccessError as T;
        /// The thrown exception's destructor.
        ///
        /// # Safety
        /// `p` points to the constructed exception, not used again.
        unsafe extern "C" fn d1(p: *mut u8) {
            // SAFETY: the runtime calls this once on the constructed exception.
            unsafe { T::d1(p) }
        }
        let pe = PendingException::new(crate::abi::layout::FileAccessError_SIZE);
        let p = string_bytes(path);
        let mut msg = LocalString::format(
            c"Cannot delete files of an open Realm: '%1' is still in use.",
            &[crate::db::p_bytes(p)],
        );
        {
            let m = msg.bytes();
            crate::exceptions::file_access_error_c1(
                pe.ptr(),
                crate::error_codes::code::DeleteOnOpenRealm,
                m.len(),
                m.as_ptr(),
                p.len(),
                p.as_ptr(),
                0,
            );
        }
        msg.destroy();
        pe.throw(T::TI.as_ptr().cast(), d1)
    }
}
