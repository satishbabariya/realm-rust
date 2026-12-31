//! `DB::AsyncCommitHelper`: the thread that takes the write lock and writes commits to disk for
//! asynchronous transactions.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, RefCell};
use core::ptr::NonNull;
use std::collections::VecDeque;
use std::sync::Arc;
use std::thread::{Builder, JoinHandle};

use super::txn::{db_do_begin_write, db_do_end_write};
use super::Db;
use crate::error::noexcept;
use crate::mutex::{Condition, Locked, Mutex};
use crate::unique_function::UniqueFunction;

/// Everything but the database, the thread and the condition variables is protected by the mutex.
pub(super) struct AsyncCommitHelper {
    /// The `DB` that owns this.
    db: NonNull<Db>,
    thread: Cell<Option<JoinHandle<()>>>,
    mutex: Mutex,
    /// Tells the thread that there is something to do.
    cv_worker: Condition,
    /// Tells callers that the thread took or released the write lock.
    cv_callers: Condition,
    /// The commit to write to disk.
    pending_sync: Cell<Option<UniqueFunction>>,
    /// The transactions that wait for the write lock.
    pending_writes: RefCell<VecDeque<UniqueFunction>>,
    /// The number of callers of `blocking_begin_write` so far, and how many of them got the lock.
    write_lock_claim_ticket: Cell<usize>,
    write_lock_claim_fulfilled: Cell<usize>,
    /// The thread must release the write lock.
    pending_mx_release: Cell<bool>,
    running: Cell<bool>,
    has_write_mutex: Cell<bool>,
    /// The write lock was taken by the thread, so only that can release it.
    owns_write_mutex: Cell<bool>,
    waiting_for_write_mutex: Cell<bool>,
}

/// `InterprocessMutex::is_thread_confined`: false only on Apple platforms.
const INTERPROCESS_MUTEX_IS_THREAD_CONFINED: bool = !cfg!(target_vendor = "apple");

impl AsyncCommitHelper {
    /// `std::make_unique<AsyncCommitHelper>(db)`
    ///
    /// # Safety
    /// `db` must be a `DB` that exists for longer than this.
    pub(super) unsafe fn new(db: &Db) -> Arc<Self> {
        Arc::new(AsyncCommitHelper {
            db: db.into(),
            thread: Cell::new(None),
            mutex: Mutex::new(),
            cv_worker: Condition::new(),
            cv_callers: Condition::new(),
            pending_sync: Cell::new(None),
            pending_writes: RefCell::default(),
            write_lock_claim_ticket: Cell::new(0),
            write_lock_claim_fulfilled: Cell::new(0),
            pending_mx_release: Cell::new(false),
            running: Cell::new(false),
            has_write_mutex: Cell::new(false),
            owns_write_mutex: Cell::new(false),
            waiting_for_write_mutex: Cell::new(false),
        })
    }

    /// Takes the write lock on this thread.
    fn do_begin_write(&self) {
        // SAFETY: the `DB` exists for longer than this.
        db_do_begin_write(unsafe { self.db.as_ref() }) // Throws
    }

    /// Releases the write lock, which this thread must have.
    fn do_end_write(&self) {
        // SAFETY: the `DB` exists for longer than this.
        unsafe { db_do_end_write(self.db.as_ref()) }
    }

    fn has_pending_write_requests(&self) -> bool {
        self.write_lock_claim_fulfilled.get() < self.write_lock_claim_ticket.get()
            || !self.pending_writes.borrow().is_empty()
    }

    /// `start_thread()`. The caller must have the mutex.
    fn start_thread(&self) {
        if self.running.replace(true) {
            return;
        }
        struct Helper(NonNull<AsyncCommitHelper>);
        // SAFETY: the threads that use the helper lock its mutex.
        unsafe impl Send for Helper {}
        impl Helper {
            /// # Safety
            /// The helper must exist for `'a`.
            unsafe fn get<'a>(self) -> &'a AsyncCommitHelper {
                // SAFETY: same contract.
                unsafe { self.0.as_ref() }
            }
        }

        let helper = Helper(self.into());
        let main = move || {
            // SAFETY: the destructor waits for the end of the thread, and the helper stays in place.
            let helper = unsafe { helper.get() };
            noexcept(|| helper.main());
        };
        let thread = Builder::new().name(text!("nmdb-commit").into()).stack_size(8 << 20).spawn(main);
        self.thread.set(Some(thread.expect("the system can start a thread")));
    }

    /// `begin_write(fn)`: calls `f` on the thread when that has the write lock.
    pub(super) fn begin_write(&self, f: UniqueFunction) {
        let _lock = self.mutex.lock(); // Throws
        self.start_thread(); // Throws
        self.pending_writes.borrow_mut().push_back(f);
        self.cv_worker.notify_one();
    }

    /// `blocking_begin_write()`: returns when the database has the write lock.
    pub(super) fn blocking_begin_write(&self) {
        let mut lock = self.mutex.lock(); // Throws

        // If another thread can unlock the write mutex, this one can lock it, unless something
        // already waits for it on the helper thread.
        let can_lock_on_caller = !INTERPROCESS_MUTEX_IS_THREAD_CONFINED
            && !self.owns_write_mutex.get()
            && self.pending_writes.borrow().is_empty()
            && self.write_lock_claim_ticket.get() == self.write_lock_claim_fulfilled.get();
        if can_lock_on_caller {
            self.waiting_for_write_mutex.set(true);
            drop(lock);
            self.do_begin_write(); // Throws
            let _lock = self.mutex.lock(); // Throws
            self.waiting_for_write_mutex.set(false);
            self.has_write_mutex.set(true);
            self.owns_write_mutex.set(false);
            return;
        }

        self.start_thread(); // Throws
        let ticket = self.write_lock_claim_ticket.get() + 1;
        self.write_lock_claim_ticket.set(ticket);
        self.cv_worker.notify_one();
        while ticket != self.write_lock_claim_fulfilled.get() {
            lock = self.cv_callers.wait(lock);
        }
    }

    /// `end_write()`
    pub(super) fn end_write(&self) {
        let _lock = self.mutex.lock(); // Throws
        if self.owns_write_mutex.get() {
            self.pending_mx_release.set(true);
            self.cv_worker.notify_one();
        } else {
            self.do_end_write();
            self.has_write_mutex.set(false);
        }
    }

    /// `blocking_end_write()`: false if this did not take the write lock.
    pub(super) fn blocking_end_write(&self) -> bool {
        let mut lock = self.mutex.lock(); // Throws
        if !self.has_write_mutex.get() {
            return false;
        }
        if self.owns_write_mutex.get() {
            self.pending_mx_release.set(true);
            self.cv_worker.notify_one();
            while self.pending_mx_release.get() {
                lock = self.cv_callers.wait(lock);
            }
        } else {
            self.do_end_write();
            self.has_write_mutex.set(false);
            // The thread did not take the lock for the other requests while this had it.
            if self.has_pending_write_requests() {
                drop(lock);
                self.cv_worker.notify_one();
            }
        }
        true
    }

    /// `sync_to_disk(fn)`: calls `f` on the thread, then releases the write lock.
    pub(super) fn sync_to_disk(&self, f: UniqueFunction) {
        let _lock = self.mutex.lock(); // Throws
        self.start_thread(); // Throws
        self.pending_sync.set(Some(f));
        self.cv_worker.notify_one();
    }

    /// `main()`: the body of the thread.
    fn main(&self) {
        let mut lock = self.mutex.lock(); // Throws
        while self.running.get() {
            lock = self.step(lock); // Throws
        }
        if self.has_write_mutex.get() && self.owns_write_mutex.get() {
            self.do_end_write();
        }
    }

    /// Does one thing, or waits until there may be something to do.
    fn step<'a>(&'a self, lock: Locked<'a>) -> Locked<'a> {
        if self.has_write_mutex.get() {
            let mut lock = lock;
            if let Some(sync) = self.pending_sync.take().filter(|sync| !sync.is_empty()) {
                // Only the thread that has the write lock sets the function.
                drop(lock);
                sync.call(); // Throws
                drop(sync);
                lock = self.mutex.lock(); // Throws
                self.pending_mx_release.set(true);
            }
            if self.pending_mx_release.get() {
                self.do_end_write();
                self.pending_mx_release.set(false);
                self.has_write_mutex.set(false);
                self.owns_write_mutex.set(false);
                drop(lock);
                self.cv_callers.notify_all();
                return self.mutex.lock(); // Throws
            }
            return self.cv_worker.wait(lock);
        }
        if self.waiting_for_write_mutex.get() || !self.has_pending_write_requests() {
            return self.cv_worker.wait(lock);
        }

        drop(lock);
        self.do_begin_write(); // Throws
        let lock = self.mutex.lock(); // Throws
        self.has_write_mutex.set(true);
        self.owns_write_mutex.set(true);

        // Callers that wait come before the other requests.
        let fulfilled = self.write_lock_claim_fulfilled.get();
        if fulfilled < self.write_lock_claim_ticket.get() {
            self.write_lock_claim_fulfilled.set(fulfilled + 1);
            self.cv_callers.notify_all();
            return lock;
        }
        let begin = self.pending_writes.borrow_mut().pop_front().expect("there was a request before the lock");
        drop(lock);
        begin.call(); // Throws
        drop(begin);
        self.mutex.lock() // Throws
    }
}

impl AsyncCommitHelper {
    /// `~AsyncCommitHelper()`: waits for the end of the thread.
    pub(super) fn stop(&self) {
        {
            let _lock = self.mutex.lock(); // Throws
            if !self.running.replace(false) {
                return;
            }
            self.cv_worker.notify_one();
        }
        if let Some(thread) = self.thread.take() {
            thread.join().expect("the thread does not panic");
        }
    }
}

impl Drop for AsyncCommitHelper {
    fn drop(&mut self) {
        self.stop();
    }
}
