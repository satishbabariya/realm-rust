//! `DB::AsyncCommitHelper`: the thread that takes the write lock and writes commits to disk for
//! asynchronous transactions.
//!
//! The class is private to db.cpp, so only the size of its allocation is that of C++.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, RefCell};
use core::mem::size_of;
use core::ptr::NonNull;

use super::Db;
use super::txn::{db_do_begin_write, db_do_end_write};
use crate::abi::vtable::{address_point, name_bytes, si_class_type_info, Slot};
use crate::cxx::operator_delete;
use crate::deque::Deque;
use crate::libstdcxx::{CxxBox, Movable};
use crate::mutex::{Condition, Locked, Mutex};
use crate::unique_function::UniqueFunction;

/// Everything but the database, the thread and the condition variables is protected by the mutex.
#[repr(C)]
pub(super) struct AsyncCommitHelper {
    /// The `DB` that owns this.
    db: NonNull<Db>,
    thread: Thread,
    mutex: Mutex,
    /// Tells the thread that there is something to do.
    cv_worker: Condition,
    /// Tells callers that the thread took or released the write lock.
    cv_callers: Condition,
    /// The commit to write to disk.
    pending_sync: Cell<Option<UniqueFunction>>,
    /// The transactions that wait for the write lock.
    pending_writes: RefCell<Deque<UniqueFunction>>,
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
    /// Makes the size that of the C++ class.
    _unused: u64,
}
const _: () = assert!(size_of::<AsyncCommitHelper>() == 0x108);
// SAFETY: no field points into the object before the thread starts, which is after `new`.
unsafe impl Movable for AsyncCommitHelper {}

/// `InterprocessMutex::is_thread_confined`: false only on Apple platforms.
const INTERPROCESS_MUTEX_IS_THREAD_CONFINED: bool = !cfg!(target_vendor = "apple");

impl AsyncCommitHelper {
    /// `std::make_unique<AsyncCommitHelper>(db)`
    ///
    /// # Safety
    /// `db` must be a `DB` that exists for longer than this.
    pub(super) unsafe fn new(db: &Db) -> CxxBox<Self> {
        // SAFETY: this constructs the object. The queue is allocated after the object.
        unsafe {
            CxxBox::construct(|this: *mut Self| {
                this.write(AsyncCommitHelper {
                    db: db.into(),
                    thread: Thread::new(),
                    mutex: Mutex::new(),
                    cv_worker: Condition::new(),
                    cv_callers: Condition::new(),
                    pending_sync: Cell::new(None),
                    pending_writes: RefCell::new(Deque::new()), // Throws
                    write_lock_claim_ticket: Cell::new(0),
                    write_lock_claim_fulfilled: Cell::new(0),
                    pending_mx_release: Cell::new(false),
                    running: Cell::new(false),
                    has_write_mutex: Cell::new(false),
                    owns_write_mutex: Cell::new(false),
                    waiting_for_write_mutex: Cell::new(false),
                    _unused: 0,
                })
            })
        }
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
        // SAFETY: the destructor waits for the end of the thread.
        unsafe { self.thread.start(self) } // Throws
    }

    /// `begin_write(fn)`: calls `f` on the thread when that has the write lock.
    pub(super) fn begin_write(&self, f: UniqueFunction) {
        let _lock = self.mutex.lock(); // Throws
        self.start_thread(); // Throws
        self.pending_writes.borrow_mut().push(f); // Throws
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
        let begin = self.pending_writes.borrow_mut().pop().expect("there was a request before the lock");
        drop(lock);
        begin.call(); // Throws
        drop(begin);
        self.mutex.lock() // Throws
    }
}

/// `~AsyncCommitHelper()`: waits for the end of the thread.
impl Drop for AsyncCommitHelper {
    fn drop(&mut self) {
        {
            let _lock = self.mutex.lock(); // Throws
            if !self.running.replace(false) {
                return;
            }
            self.cv_worker.notify_one();
        }
        self.thread.join(); // Throws
    }
}

/// `void DB::AsyncCommitHelper::main()`. Nothing outside of this file calls it.
///
/// # Safety
/// `this` must be an `AsyncCommitHelper`, on its thread.
#[export_name = "_ZN5realm2DB17AsyncCommitHelper4mainEv"]
pub unsafe extern "C-unwind" fn db_async_commit_helper_main(this: *const u8) {
    // SAFETY: same contract.
    unsafe { &*this.cast::<AsyncCommitHelper>() }.main() // Throws
}

// --- std::thread ------------------------------------------------------------------

unsafe extern "C" {
    #[link_name = "_ZSt9terminatev"]
    safe fn std_terminate() -> !;
    #[link_name = "_ZNSt6thread6_StateD2Ev"]
    fn thread_state_d2(this: *mut u8);
    #[link_name = "_ZTINSt6thread6_StateE"]
    static THREAD_STATE_TI: [u8; 0];
}
extern "C-unwind" {
    #[link_name = "_ZNSt6thread4joinEv"]
    fn thread_join(thread: *mut u64);
    #[link_name = "_ZNSt6thread15_M_start_threadESt10unique_ptrINS_6_StateESt14default_deleteIS1_EEPFvvE"]
    fn thread_start(thread: *mut u64, state: *mut *mut u8, depend: extern "C" fn());
}

/// A `std::thread`: its id, which is 0 if there is none.
#[repr(transparent)]
struct Thread(Cell<u64>);

impl Thread {
    const fn new() -> Self {
        Thread(Cell::new(0))
    }

    /// `= std::thread([helper] { helper->main(); })`
    ///
    /// # Safety
    /// `helper` must exist, and stay in place, until the thread ends.
    unsafe fn start(&self, helper: &AsyncCommitHelper) {
        /// `_M_thread_deps_never_run()`
        extern "C" fn thread_deps_never_run() {}
        let mut id = 0;
        let vptr = address_point(&STATE_VTABLE);
        let mut state = StatePtr(CxxBox::new(ThreadState { vptr, helper: helper.into() }).into_raw()); // Throws
        // SAFETY: the state is that of a new thread. The function takes it out of the pointer.
        unsafe { thread_start(&mut id, (&raw mut state).cast(), thread_deps_never_run) }; // Throws
        if self.0.replace(id) != 0 {
            std_terminate();
        }
    }

    fn join(&self) {
        // SAFETY: the function sets the id to 0.
        unsafe { thread_join(self.0.as_ptr()) } // Throws
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        if self.0.get() != 0 {
            std_terminate();
        }
    }
}

/// `std::thread::_State_impl<_Invoker<tuple<lambda>>>`: what the thread runs.
#[repr(C)]
struct ThreadState {
    vptr: *const u8,
    helper: NonNull<AsyncCommitHelper>,
}
const _: () = assert!(size_of::<ThreadState>() == 0x10);
// SAFETY: no field points into the object.
unsafe impl Movable for ThreadState {}

/// `std::unique_ptr<std::thread::_State>`
#[repr(transparent)]
struct StatePtr(*mut ThreadState);

impl Drop for StatePtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this owns the state.
            unsafe { state_d0(self.0) }
        }
    }
}

const STATE_NAME: &str =
    "NSt6thread11_State_implINS_8_InvokerISt5tupleIJZN5realm2DB17AsyncCommitHelper12start_threadEvEUlvE_EEEEEE\0";
static STATE_TS: [u8; STATE_NAME.len()] = name_bytes(STATE_NAME);
static STATE_TI: [Slot; 3] = si_class_type_info(&STATE_TS, (&raw const THREAD_STATE_TI).cast());
static STATE_VTABLE: [Slot; 5] = [
    Slot::new(core::ptr::null()),
    Slot::new(STATE_TI.as_ptr().cast()),
    Slot::new(state_d1 as *const u8),
    Slot::new(state_d0 as *const u8),
    Slot::new(state_run as *const u8),
];

/// # Safety
/// `this` must be constructed, and is not used again.
unsafe extern "C" fn state_d1(this: *mut ThreadState) {
    // SAFETY: same contract.
    unsafe { thread_state_d2(this.cast()) }
}

/// # Safety
/// As for [`state_d1`], and `this` must be from `new`.
unsafe extern "C" fn state_d0(this: *mut ThreadState) {
    // SAFETY: same contract.
    unsafe {
        thread_state_d2(this.cast());
        operator_delete(this.cast(), size_of::<ThreadState>());
    }
}

/// `_M_run()`
///
/// # Safety
/// `this` must be the state of this thread.
unsafe extern "C-unwind" fn state_run(this: *const ThreadState) {
    // SAFETY: same contract. The helper exists until the thread ends.
    unsafe { (*this).helper.as_ref() }.main() // Throws
}
