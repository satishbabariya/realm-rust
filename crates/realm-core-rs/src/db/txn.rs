//! Read locks, the write mutex, commit, and starting transactions.

use core::mem::ManuallyDrop;

use super::options::durability;
use super::*;
use crate::abi::array::ArrayCell;
use crate::cxx::with_string;
use crate::group::handle::Group;
use crate::group::{do_get_table, set_file_format_version};
use crate::group_writer::{
    group_committer_c1, group_committer_commit, group_committer_d1, group_writer_c1, group_writer_d1,
    group_writer_prepare_evacuation, group_writer_sync_according_to_durability, group_writer_write_group,
};
use crate::history::handle::HistoryRef;
use crate::interprocess_condvar::Timespec;
use crate::rb_tree::{RbTree, TreeGuard};
use crate::table::objects::clear as table_clear;
use crate::table::Table;
use crate::to_string::with_format;
use crate::top_ref_map::TopRefMap;
use crate::transaction::{
    close_read_with_lock, commit, cow_outliers, get_history as transaction_get_history, upgrade_file_format,
};

// --- Read locks -------------------------------------------------------------------

impl VersionId {
    /// `VersionID()`: the newest version.
    pub(crate) const LATEST: Self = VersionId { version: u64::MAX, index: 0 };
}

impl Db {
    /// Takes the lock of a version out of `m_local_locks_held`: false if there is none. The caller must
    /// have `mutex`.
    fn forget_read_lock(&self, version: u64) -> bool {
        let locks = &self.local_locks_held;
        let Some(ndx) = locks.iter().position(|lock| lock.version == version) else {
            return false;
        };
        let last = locks.len() - 1;
        locks.set(ndx, locks.at(last));
        locks.erase(last);
        self.transaction_count.set(self.transaction_count.get() - 1);
        true
    }

    /// `grab_read_lock(type, version_id)`. Throws `BadVersion` if there is no such version.
    pub(crate) fn grab_read_lock(&self, lock_type: LockType, version_id: VersionId) -> ReadLockInfo {
        let _lock = self.mutex.lock(); // Throws
        if !self.is_attached() {
            db_terminate(c"Assertion failed: is_attached()", 2334);
        }
        let version = (version_id.version != u64::MAX).then_some((version_id.version, version_id.index as u32));
        let lock = self.version_manager().grab_read_lock(lock_type, version); // Throws
        self.local_locks_held.push(lock); // Throws
        self.transaction_count.set(self.transaction_count.get() + 1);
        lock
    }
}

/// `void DB::release_read_lock(ReadLockInfo&) noexcept`
#[export_name = "_ZN5realm2DB17release_read_lockERNS0_12ReadLockInfoE"]
pub extern "C-unwind" fn db_release_read_lock(this: &Db, lock: &ReadLockInfo) {
    noexcept(|| {
        if this.fake_read_lock().is_none() {
            let _lock = this.mutex.lock(); // Throws
            db_do_release_read_lock(this, lock);
        }
    })
}

/// `void DB::do_release_read_lock(ReadLockInfo&) noexcept`. The caller must have `m_mutex`.
#[export_name = "_ZN5realm2DB20do_release_read_lockERNS0_12ReadLockInfoE"]
pub extern "C-unwind" fn db_do_release_read_lock(this: &Db, lock: &ReadLockInfo) {
    noexcept(|| {
        if this.forget_read_lock(lock.version) {
            this.version_manager().release_read_lock(lock); // Throws
        }
    })
}

/// `ReadLockInfo DB::grab_read_lock(ReadLockInfo::Type, VersionID)`
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZN5realm2DB14grab_read_lockENS0_12ReadLockInfo4TypeENS_9VersionIDE"]
pub unsafe extern "C-unwind" fn db_grab_read_lock(
    ret: *mut ReadLockInfo,
    this: &Db,
    lock_type: i32,
    version_id: VersionId,
) -> *mut ReadLockInfo {
    let lock = this.grab_read_lock(LockType::from_cpp(lock_type), version_id); // Throws
    // SAFETY: same contract.
    unsafe { ret.write(lock) };
    ret
}

/// `void DB::leak_read_lock(ReadLockInfo&) noexcept`
#[export_name = "_ZN5realm2DB14leak_read_lockERNS0_12ReadLockInfoE"]
pub extern "C-unwind" fn db_leak_read_lock(this: &Db, lock: &ReadLockInfo) {
    noexcept(|| {
        let _lock = this.mutex.lock(); // Throws
        this.forget_read_lock(lock.version);
    })
}

/// `void DB::release_all_read_locks() noexcept`
#[export_name = "_ZN5realm2DB22release_all_read_locksEv"]
pub extern "C-unwind" fn db_release_all_read_locks(this: &Db) {
    noexcept(|| {
        let _lock = this.mutex.lock(); // Throws
        for lock in this.local_locks_held.iter() {
            this.transaction_count.set(this.transaction_count.get() - 1);
            this.version_manager().release_read_lock(&lock); // Throws
        }
        this.local_locks_held.clear();
    })
}

/// `DB::ReadLockGuard`
pub(crate) struct ReadLockGuard<'a> {
    db: &'a Db,
    lock: ReadLockInfo,
}

impl<'a> ReadLockGuard<'a> {
    pub(crate) fn new(db: &'a Db, lock: ReadLockInfo) -> Self {
        ReadLockGuard { db, lock }
    }
    /// Keeps the lock.
    pub(crate) fn release(self) -> ReadLockInfo {
        ManuallyDrop::new(self).lock
    }
}
impl core::ops::Deref for ReadLockGuard<'_> {
    type Target = ReadLockInfo;
    fn deref(&self) -> &ReadLockInfo {
        &self.lock
    }
}
impl Drop for ReadLockGuard<'_> {
    fn drop(&mut self) {
        db_release_read_lock(self.db, &self.lock)
    }
}

// --- Write mutex ------------------------------------------------------------------

/// `bool DB::do_try_begin_write()`
#[export_name = "_ZN5realm2DB18do_try_begin_writeEv"]
pub extern "C-unwind" fn db_do_try_begin_write(this: &Db) -> bool {
    // Throws
    let Some(lock) = this.writemutex.try_lock() else {
        return false;
    };
    lock.keep();
    // SAFETY: this thread has the lock.
    unsafe { db_finish_begin_write(this) }; // Throws
    true
}

/// `void DB::do_begin_write()`: waits for the write lock. Writers get it in the order in which they came,
/// unless one waits for too long.
#[export_name = "_ZN5realm2DB14do_begin_writeEv"]
pub extern "C-unwind" fn db_do_begin_write(this: &Db) {
    const MAX_WAIT_NANOSECONDS: i64 = 500_000_000;
    this.log_transaction(LEVEL_TRACE, c"acquire writemutex", &[]); // Throws
    let info = this.info();
    let my_ticket = info.next_ticket.fetch_add(1, Ordering::Relaxed);
    // The lock is for the caller, and stays also if waiting for the turn throws.
    let lock = ManuallyDrop::new(this.writemutex.lock()); // Throws
    let others_are_first = |order| my_ticket.wrapping_sub(info.next_served.load(order)) as i32 > 0;
    if others_are_first(Ordering::Relaxed) {
        let deadline = Timespec::now().add_nanoseconds(MAX_WAIT_NANOSECONDS);
        loop {
            this.pick_next_writer.wait(&lock, Some(&deadline)); // Throws
            if deadline < Timespec::now() || !others_are_first(Ordering::SeqCst) {
                break;
            }
        }
    }
    // The others may have given up.
    info.next_served.store(my_ticket, Ordering::SeqCst);
    // SAFETY: this thread has the lock.
    unsafe { db_finish_begin_write(this) }; // Throws
    this.log_transaction(LEVEL_TRACE, c"writemutex acquired", &[]); // Throws
}

/// `void DB::finish_begin_write()`. If this throws, the write lock is released.
///
/// # Safety
/// This thread must have the write lock.
#[export_name = "_ZN5realm2DB18finish_begin_writeEv"]
pub unsafe extern "C-unwind" fn db_finish_begin_write(this: &Db) {
    if this.info().commit_in_critical_phase.load(Ordering::SeqCst) != 0 {
        // SAFETY: same contract.
        unsafe { this.writemutex.unlock() };
        throw_runtime_error(code::BrokenInvariant, b"Crash of other process detected, session restart required");
    }
    {
        let _lock = this.mutex.lock(); // Throws
        this.write_transaction_open.set(true);
    }
    this.alloc.set_read_only(false);
}

/// `void DB::do_end_write() noexcept`
///
/// # Safety
/// This thread must have the write lock.
#[export_name = "_ZN5realm2DB12do_end_writeEv"]
pub unsafe extern "C-unwind" fn db_do_end_write(this: &Db) {
    noexcept(|| {
        this.info().next_served.fetch_add(1, Ordering::Relaxed);
        let _lock = this.mutex.lock(); // Throws
        this.alloc.set_read_only(true);
        this.write_transaction_open.set(false);
        this.pick_next_writer.notify_all();
        // SAFETY: same contract.
        unsafe { this.writemutex.unlock() };
        this.log_transaction(LEVEL_TRACE, c"writemutex released", &[]); // Throws
    })
}

/// `void DB::do_begin_possibly_async_write()`
#[export_name = "_ZN5realm2DB29do_begin_possibly_async_writeEv"]
pub extern "C-unwind" fn db_do_begin_possibly_async_write(this: &Db) {
    match this.commit_helper() {
        Some(helper) => helper.blocking_begin_write(), // Throws
        None => db_do_begin_write(this),               // Throws
    }
}

/// `void DB::end_write_on_correct_thread() noexcept`
///
/// # Safety
/// This thread or the commit helper must have the write lock.
#[export_name = "_ZN5realm2DB27end_write_on_correct_threadEv"]
pub unsafe extern "C-unwind" fn db_end_write_on_correct_thread(this: &Db) {
    noexcept(|| {
        // Throws
        if !this.commit_helper().is_some_and(|helper| helper.blocking_end_write()) {
            // SAFETY: the helper does not have the lock, so this thread has it.
            unsafe { db_do_end_write(this) }
        }
    })
}

// --- Commit ------------------------------------------------------------------------

/// `Replication::version_type DB::do_commit(Transaction&, bool commit_to_disk)`
///
/// # Safety
/// `transaction` must be a write transaction of this database, which has the write lock.
#[export_name = "_ZN5realm2DB9do_commitERNS_11TransactionEb"]
pub unsafe extern "C-unwind" fn db_do_commit(this: &Db, transaction: *mut u8, commit_to_disk: u32) -> u64 {
    let (current_version, _) = this.version_manager().latest_snapshot(); // Throws

    // SAFETY: same contract. The transaction is a group, which has the set of tables.
    unsafe {
        let group = Group::from_ptr(transaction).expect("there is a transaction");
        let tables_to_clear = transaction.add(L::Transaction_m_tables_to_clear).cast::<RbTree<u32>>();
        for key in (*tables_to_clear).iter() {
            table_clear(Table::from_ptr(do_get_table(transaction, group.table_ndx(*key)))); // Throws
        }
        RbTree::clear(tables_to_clear, |_| ());
    }

    let new_version;
    if let Some(replication) = this.replication() {
        // If something throws, the replication has nothing to undo.
        new_version = replication.prepare_commit(current_version); // Throws
        // SAFETY: same contract.
        unsafe { db_low_level_commit(this, new_version, transaction, commit_to_disk) }; // Throws
        replication.finalize_commit();
    } else {
        new_version = current_version.wrapping_add(1);
        // SAFETY: same contract.
        unsafe { db_low_level_commit(this, new_version, transaction, 1) }; // Throws
    }

    let _lock = this.commit_listener_mutex.lock(); // Throws
    for listener in this.commit_listeners.iter() {
        type OnCommit = unsafe extern "C-unwind" fn(*mut u8, u64);
        // SAFETY: a listener exists until it is removed. `on_commit` is the third function.
        unsafe { vtable_fn::<OnCommit>(listener, 0x10)(listener, new_version) } // Throws
    }
    new_version
}

/// `void DB::low_level_commit(uint_fast64_t new_version, Transaction&, bool commit_to_disk)`
///
/// # Safety
/// As for [`db_do_commit`].
#[export_name = "_ZN5realm2DB16low_level_commitEmRNS_11TransactionEb"]
pub unsafe extern "C-unwind" fn db_low_level_commit(
    this: &Db,
    new_version: u64,
    transaction: *mut u8,
    commit_to_disk: u32,
) {
    let commit_to_disk = commit_to_disk as u8 != 0;
    let info = this.info();
    let mut top_refs = MaybeUninit::<TopRefMap>::uninit();
    // SAFETY: the guard constructs the map.
    let top_refs = unsafe { TreeGuard::new(top_refs.as_mut_ptr(), TopRefMap::destroy_version) };

    let cleaned;
    let oldest_version;
    {
        let _lock = this.mutex.lock(); // Throws
        // SAFETY: the map is constructed. The history is that of the transaction, and no transaction
        // uses a version before the oldest one.
        unsafe {
            cleaned = this.version_manager().cleanup_versions(top_refs.as_mut_ptr()); // Throws
            oldest_version = top_refs.tree().oldest_version();
            if let Some(history) = HistoryRef::from_ptr(transaction_get_history(transaction)) {
                history.set_oldest_bound_version(cleaned.oldest_live); // Throws
            }
            this.alloc.purge_old_mappings(oldest_version, new_version); // Throws
        }
    }
    let live_versions = top_refs.tree().len();
    let durability = info.durability;

    // SAFETY: same contract. The writer gets the map, of which it leaves an empty one.
    unsafe {
        Writer::with(transaction, durability, this.write_marker(), |out| {
            out.set_versions(new_version, oldest_version, top_refs.as_mut_ptr(), cleaned.any_new_unreachables);
            out.prepare_evacuation(); // Throws

            let start = Instant::now();
            let commit_size = this.alloc.commit_size();
            let version = Printable::uint(new_version);
            this.log_transaction(LEVEL_DEBUG, c"Initiate commit version: %1", &[version]); // Throws
            let limit = out.evacuation_limit();
            if limit != 0 {
                // Move some of the data behind the limit, so that the file can become smaller.
                let work_limit = commit_size / 2 + out.free_list_size() + 0x1000;
                let progress = out.0.get().cast::<u8>().add(L::GroupWriter_m_evacuation_progress);
                cow_outliers(transaction, progress, limit, work_limit); // Throws
            }

            let new_top_ref;
            {
                let _lock = this.controlmutex.lock(); // Throws
                new_top_ref = out.write_group(); // Throws
            }
            {
                let _lock = this.mutex.lock(); // Throws
                let free_space = out.free_space_size();
                this.free_space.set(free_space);
                this.locked_space.set(out.locked_space_size());
                this.used_space.set(out.logical_size().wrapping_sub(free_space));
                this.evac_stage.store(out.evacuation_stage(), Ordering::SeqCst);
                out.sync_according_to_durability(); // Throws
                if matches!(durability, durability::FULL | durability::UNSAFE) && commit_to_disk {
                    commit_to_file(transaction, durability, this.write_marker(), new_top_ref); // Throws
                }
                let new_file_size = out.logical_size();
                this.alloc.reset_free_space_tracking(); // Throws
                // If this process ends now, the others must not write.
                info.commit_in_critical_phase.store(1, Ordering::SeqCst);
                this.version_manager().add_version(new_top_ref as u64, new_file_size as u64, new_version); // Throws
                info.commit_in_critical_phase.store(0, Ordering::SeqCst);
            }
            {
                let _lock = this.controlmutex.lock(); // Throws
                info.number_of_versions.store(live_versions as u64 + 1, Ordering::SeqCst);
                info.latest_version_number.set(new_version);
                this.new_commit_available.notify_all();
            }

            let end = Instant::now();
            if this.logger().is_some() {
                let log = |to_disk: &[u8]| {
                    let size = Printable::uint(commit_size as u64);
                    let args = [size, start.microseconds_until(end), Printable::bytes(to_disk)];
                    this.log_transaction(LEVEL_DEBUG, c"Commit of size %1 done in %2 us%3", &args); // Throws
                };
                if commit_to_disk {
                    with_format(c" ref %1", &[Printable::uint(new_top_ref as u64)], log); // Throws
                } else {
                    with_string(b" (no commit to disk)", |to_disk| log(to_disk.as_bytes())); // Throws
                }
            }
        })
    }
}

/// A `GroupWriter`, which is not converted yet.
#[repr(transparent)]
struct Writer(UnsafeCell<MaybeUninit<[u64; L::GroupWriter_SIZE / 8]>>);

impl Writer {
    /// Calls `f` with `GroupWriter(transaction, durability, write_marker)`.
    ///
    /// # Safety
    /// `transaction` must be in a write transaction, and `write_marker` null or a `WriteMarker`.
    unsafe fn with(transaction: *mut u8, durability: u16, write_marker: *mut u8, f: impl FnOnce(&Writer)) {
        /// # Safety
        /// `this` must be constructed, and is not used again.
        unsafe fn destroy(this: *mut Writer) {
            // SAFETY: same contract.
            unsafe { group_writer_d1(this.cast()) }
        }
        // SAFETY: same contract. This constructs the writer.
        unsafe {
            crate::cxx::with_object(
                |this: *mut Writer| {
                    group_writer_c1(this.cast(), transaction, durability.into(), write_marker) // Throws
                },
                destroy,
                f,
            ) // Throws
        }
    }

    fn as_ptr(&self) -> *mut u8 {
        self.0.get().cast()
    }

    /// The member at an offset.
    ///
    /// # Safety
    /// There must be an initialized `T`.
    unsafe fn field<T: Copy>(&self, offset: usize) -> T {
        // SAFETY: same contract.
        unsafe { self.as_ptr().add(offset).cast::<T>().read() }
    }

    /// `set_versions(new_version, top_refs, any_new_unreachables)`: moves from `top_refs`.
    ///
    /// # Safety
    /// `top_refs` must be constructed.
    unsafe fn set_versions(
        &self,
        new_version: u64,
        oldest_version: u64,
        top_refs: *mut TopRefMap,
        any_new_unreachables: bool,
    ) {
        let this = self.as_ptr();
        // SAFETY: same contract. The members are at these offsets.
        unsafe {
            this.add(L::GroupWriter_m_oldest_reachable_version).cast::<u64>().write(oldest_version);
            this.add(L::GroupWriter_m_current_version).cast::<u64>().write(new_version);
            this.add(L::GroupWriter_m_any_new_unreachables).cast::<bool>().write(any_new_unreachables);
            let own_top_refs = this.add(L::GroupWriter_m_top_ref_map).cast();
            TopRefMap::move_assign(own_top_refs, top_refs, TopRefMap::destroy_version);
        }
    }

    fn prepare_evacuation(&self) {
        // SAFETY: the writer is constructed.
        unsafe { group_writer_prepare_evacuation(self.as_ptr()) } // Throws
    }

    /// `write_group()`: the ref of the new top array.
    fn write_group(&self) -> usize {
        // SAFETY: the writer is constructed.
        unsafe { group_writer_write_group(self.as_ptr()) } // Throws
    }

    fn sync_according_to_durability(&self) {
        // SAFETY: the writer is constructed.
        unsafe { group_writer_sync_according_to_durability(self.as_ptr()) } // Throws
    }

    fn logical_size(&self) -> usize {
        // SAFETY: the member is at this offset.
        unsafe { self.field(L::GroupWriter_m_logical_size) }
    }

    fn free_space_size(&self) -> usize {
        // SAFETY: the member is at this offset.
        unsafe { self.field(L::GroupWriter_m_free_space_size) }
    }

    fn locked_space_size(&self) -> usize {
        // SAFETY: the member is at this offset.
        unsafe { self.field(L::GroupWriter_m_locked_space_size) }
    }

    /// How many commits will not evacuate anything, and the limit behind which there should be no data.
    fn evacuation(&self) -> (i64, usize) {
        // SAFETY: the members are at these offsets.
        unsafe { (self.field(L::GroupWriter_m_backoff), self.field(L::GroupWriter_m_evacuation_limit)) }
    }

    /// `get_evacuation_limit()`
    fn evacuation_limit(&self) -> usize {
        match self.evacuation() {
            (0, limit) => limit,
            _ => 0,
        }
    }

    /// `get_evacuation_stage()`
    fn evacuation_stage(&self) -> i32 {
        match self.evacuation() {
            (0, 0) => 0,
            (0, _) => 1,
            (_, 0) => 3,
            _ => 2,
        }
    }

    /// `get_free_list_size()`
    fn free_list_size(&self) -> usize {
        // SAFETY: the array is at this offset.
        let free_positions = unsafe { &*self.as_ptr().add(L::GroupWriter_m_free_positions).cast::<ArrayCell>() };
        let size_per_position = if self.logical_size() < 0x800_0000 { 8 } else { 16 };
        free_positions.len() * (size_per_position + 8)
    }
}

/// `GroupCommitter(transaction, durability, write_marker).commit(new_top_ref)`
///
/// # Safety
/// The arguments must be those of the `GroupWriter` that wrote `new_top_ref`.
unsafe fn commit_to_file(transaction: *mut u8, durability: u16, write_marker: *mut u8, new_top_ref: usize) {
    type Committer = [u64; L::GroupCommitter_SIZE / 8];
    // SAFETY: same contract. This constructs the committer.
    unsafe {
        crate::cxx::with_object_mut(
            |this: *mut Committer| group_committer_c1(this.cast(), transaction, durability.into(), write_marker),
            |this| group_committer_d1(this.cast()),
            |this| group_committer_commit(this.as_mut_ptr().cast(), new_top_ref),
        ) // Throws
    }
}

// --- Starting transactions ---------------------------------------------------------

const TRANSACT_READING: i32 = 1;
const TRANSACT_WRITING: i32 = 2;
const TRANSACT_FROZEN: i32 = 3;

/// `TransactionRef`: a `shared_ptr` that has a `Transaction`.
#[repr(transparent)]
pub(crate) struct TransactionRef(SharedPtr);

impl TransactionRef {
    /// # Safety
    /// `transaction` must have a `Transaction`.
    pub(super) unsafe fn new(transaction: SharedPtr) -> Self {
        TransactionRef(transaction)
    }

    pub(crate) fn into_shared_ptr(self) -> SharedPtr {
        self.0
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.0.get()
    }

    /// The group that the transaction is.
    pub(super) fn group(&self) -> &Group {
        // SAFETY: the pointer has a transaction, which starts with its base class.
        unsafe { Group::from_ptr(self.as_ptr()) }.expect("there is a transaction")
    }

    pub(super) fn version(&self) -> u64 {
        // SAFETY: the pointer has a transaction.
        unsafe { transaction_version(self.as_ptr()) }
    }

    pub(super) fn history(&self) -> Option<HistoryRef<'_>> {
        // SAFETY: the pointer has a transaction, whose history exists for as long.
        unsafe { HistoryRef::from_ptr(transaction_get_history(self.as_ptr())) } // Throws
    }

    /// `commit()`. Throws if this is not a write transaction.
    pub(super) fn commit(&self) {
        // SAFETY: the pointer has a transaction.
        unsafe { commit(self.as_ptr()) }; // Throws
    }

    /// `close_read_with_lock()`
    ///
    /// # Safety
    /// This must be a read transaction, and the caller must have the mutex of the database.
    pub(super) unsafe fn close_read_with_lock(&self) {
        // SAFETY: same contract.
        unsafe { close_read_with_lock(self.as_ptr()) } // Throws
    }

    /// `upgrade_file_format(target_version)`
    ///
    /// # Safety
    /// This must be a write transaction.
    pub(super) unsafe fn upgrade_file_format(&self, target_version: i32) {
        // SAFETY: same contract.
        unsafe { upgrade_file_format(self.as_ptr(), target_version) } // Throws
    }
}

impl Db {
    /// A new transaction, with the file format of this database.
    fn new_transaction(&self, lock: &ReadLockInfo, stage: i32) -> TransactionRef {
        let transaction = self.make_transaction_ref(lock, stage); // Throws
        // SAFETY: the pointer has a transaction, which starts with a group.
        unsafe { set_file_format_version(transaction.as_ptr(), self.file_format_version.get()) };
        transaction
    }

    /// `start_read` and `start_frozen`
    fn start_read_in_stage(&self, version_id: VersionId, lock_type: LockType, stage: i32) -> TransactionRef {
        if !self.is_attached() {
            throw_stale_accessor(b"Stale transaction");
        }
        if let Some(fake) = self.fake_read_lock() {
            return self.new_transaction(fake, stage); // Throws
        }
        let lock = ReadLockGuard::new(self, self.grab_read_lock(lock_type, version_id)); // Throws
        read_lock_check(&lock);
        let transaction = self.new_transaction(&lock, stage); // Throws
        lock.release();
        transaction
    }

    /// `start_read(version_id)`
    pub(crate) fn start_read(&self, version_id: VersionId) -> TransactionRef {
        self.start_read_in_stage(version_id, LockType::Live, TRANSACT_READING) // Throws
    }

    /// `start_frozen(version_id)`
    pub(crate) fn start_frozen(&self, version_id: VersionId) -> TransactionRef {
        self.start_read_in_stage(version_id, LockType::Frozen, TRANSACT_FROZEN) // Throws
    }

    /// `start_write()`
    pub(crate) fn start_write(&self) -> TransactionRef {
        db_do_begin_write(self); // Throws
        // SAFETY: this thread has the write lock.
        unsafe { self.start_write_with_lock() } // Throws
    }

    /// `start_write(true)`: null if something else has the write lock.
    pub(crate) fn try_start_write(&self) -> Option<TransactionRef> {
        // Throws
        // SAFETY: this thread has the write lock if it could take it.
        db_do_try_begin_write(self).then(|| unsafe { self.start_write_with_lock() }) // Throws
    }

    /// Starts a write transaction, which owns the write lock. If this throws, the lock is released.
    ///
    /// # Safety
    /// This thread must have the write lock.
    unsafe fn start_write_with_lock(&self) -> TransactionRef {
        // SAFETY: same contract.
        let end_write = OnDrop::new(|| unsafe { db_end_write_on_correct_thread(self) });
        {
            let lock = self.mutex.lock(); // Throws
            if !self.is_attached() {
                drop(lock);
                drop(end_write);
                throw_stale_accessor(b"Stale transaction");
            }
            self.write_transaction_open.set(true);
        }
        let lock = ReadLockGuard::new(self, self.grab_read_lock(LockType::Live, VersionId::LATEST)); // Throws
        read_lock_check(&lock);
        let transaction = self.new_transaction(&lock, TRANSACT_WRITING); // Throws
        self.alloc.init_mapping_management(lock.version);
        if let Some(replication) = self.replication() {
            // SAFETY: the transaction is a group.
            unsafe { replication.initiate_transact(transaction.as_ptr(), lock.version, false) } // Throws
        }
        lock.release();
        end_write.cancel();
        transaction
    }
}

/// `TransactionRef DB::start_read(VersionID)`
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZN5realm2DB10start_readENS_9VersionIDE"]
pub unsafe extern "C-unwind" fn db_start_read(
    ret: *mut SharedPtr,
    this: &Db,
    version_id: VersionId,
) -> *mut SharedPtr {
    let transaction = this.start_read(version_id); // Throws
    // SAFETY: same contract.
    unsafe { ret.write(transaction.into_shared_ptr()) };
    ret
}

/// `TransactionRef DB::start_frozen(VersionID)`
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZN5realm2DB12start_frozenENS_9VersionIDE"]
pub unsafe extern "C-unwind" fn db_start_frozen(
    ret: *mut SharedPtr,
    this: &Db,
    version_id: VersionId,
) -> *mut SharedPtr {
    let transaction = this.start_frozen(version_id); // Throws
    // SAFETY: same contract.
    unsafe { ret.write(transaction.into_shared_ptr()) };
    ret
}

/// `TransactionRef DB::start_write(bool nonblocking)`
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZN5realm2DB11start_writeEb"]
pub unsafe extern "C-unwind" fn db_start_write(ret: *mut SharedPtr, this: &Db, nonblocking: u32) -> *mut SharedPtr {
    let transaction = if nonblocking as u8 != 0 {
        this.try_start_write() // Throws
    } else {
        Some(this.start_write()) // Throws
    };
    // SAFETY: same contract.
    unsafe { ret.write(transaction.map_or(SharedPtr::null(), TransactionRef::into_shared_ptr)) };
    ret
}
