//! Read locks, the write mutex, commit, and starting transactions.

use core::mem::ManuallyDrop;

use super::options::durability;
use super::*;
use crate::error::Error;
use crate::file::sync_data;
use crate::group::HistoryVersion;
use crate::group_writer::committer::GroupCommitter;
use crate::group_writer::GroupWriter;
use crate::to_string::with_format;
use crate::top_ref_map::TopRefMap;
use crate::transaction::{cow_outliers, Stage, Transaction};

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
pub fn db_release_read_lock(this: &Db, lock: &ReadLockInfo) {
    noexcept(|| {
        if this.fake_read_lock().is_none() {
            let _lock = this.mutex.lock(); // Throws
            db_do_release_read_lock(this, lock);
        }
    })
}

/// `void DB::do_release_read_lock(ReadLockInfo&) noexcept`. The caller must have `m_mutex`.
pub fn db_do_release_read_lock(this: &Db, lock: &ReadLockInfo) {
    noexcept(|| {
        if this.forget_read_lock(lock.version) {
            this.version_manager().release_read_lock(lock); // Throws
        }
    })
}

/// `void DB::leak_read_lock(ReadLockInfo&) noexcept`
pub fn db_leak_read_lock(this: &Db, lock: &ReadLockInfo) {
    noexcept(|| {
        let _lock = this.mutex.lock(); // Throws
        this.forget_read_lock(lock.version);
    })
}

/// `void DB::release_all_read_locks() noexcept`
pub fn db_release_all_read_locks(this: &Db) {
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
pub fn db_do_try_begin_write(this: &Db) -> bool {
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
pub fn db_do_begin_write(this: &Db) {
    const MAX_WAIT: std::time::Duration = std::time::Duration::from_millis(500);
    this.log_transaction(LEVEL_TRACE, c"acquire writemutex", &[]); // Throws
    let info = this.info();
    let my_ticket = info.next_ticket.fetch_add(1, Ordering::Relaxed);
    // The lock is for the caller, and stays also if waiting for the turn throws.
    this.writemutex.lock().keep(); // Throws
    let others_are_first = |served: u32| my_ticket.wrapping_sub(served) as i32 > 0;
    let start = std::time::Instant::now();
    loop {
        let served = info.next_served.load(Ordering::SeqCst);
        let waited = start.elapsed();
        if !others_are_first(served) || waited >= MAX_WAIT {
            break;
        }
        // SAFETY: this thread has the lock, and takes it again.
        unsafe { this.writemutex.unlock() };
        info.wait_for_next_turn(served, MAX_WAIT - waited);
        this.writemutex.lock().keep(); // Throws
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
pub unsafe fn db_finish_begin_write(this: &Db) {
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
    // A process that was killed in a commit has written pages, but the version is the old one. In that case C++ writes with the IVs
    // that it knows, so that a second crash can destroy a page.
    if this.write_monitor().is_some_and(|monitor| monitor.others_have_written()) {
        this.alloc.refresh_encrypted_pages(); // Throws
    }
}

/// `void DB::do_end_write() noexcept`
///
/// # Safety
/// This thread must have the write lock.
pub unsafe fn db_do_end_write(this: &Db) {
    noexcept(|| {
        this.info().next_served.fetch_add(1, Ordering::Relaxed);
        if let Some(monitor) = this.write_monitor() {
            monitor.end_write();
        }
        let _lock = this.mutex.lock(); // Throws
        this.alloc.set_read_only(true);
        this.write_transaction_open.set(false);
        // Processes with the C++ code wait for this. If there are none, it does nothing.
        this.pick_next_writer.notify_all();
        // SAFETY: same contract.
        unsafe { this.writemutex.unlock() };
        this.info().wake_waiting_writers();
        this.log_transaction(LEVEL_TRACE, c"writemutex released", &[]); // Throws
    })
}

/// `void DB::do_begin_possibly_async_write()`
pub fn db_do_begin_possibly_async_write(this: &Db) {
    match this.commit_helper() {
        Some(helper) => helper.blocking_begin_write(), // Throws
        None => db_do_begin_write(this),               // Throws
    }
}

/// `void DB::end_write_on_correct_thread() noexcept`
///
/// # Safety
/// This thread or the commit helper must have the write lock.
pub unsafe fn db_end_write_on_correct_thread(this: &Db) {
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
pub unsafe fn db_do_commit(this: &Db, transaction: &Transaction, commit_to_disk: u32) -> Result<u64, Error> {
    let (current_version, _) = this.version_manager().latest_snapshot(); // Throws

    let new_version;
    if let Some(replication) = this.replication() {
        // If something throws, the replication has nothing to undo.
        new_version = replication.prepare_commit(current_version); // Throws
        // SAFETY: same contract.
        unsafe { db_low_level_commit(this, new_version, transaction, commit_to_disk) }?;
    } else {
        new_version = current_version.wrapping_add(1);
        // SAFETY: same contract.
        unsafe { db_low_level_commit(this, new_version, transaction, 1) }?;
    }

    this.notify_listeners(); // Throws
    Ok(new_version)
}

/// `void DB::low_level_commit(uint_fast64_t new_version, Transaction&, bool commit_to_disk)`
///
/// # Safety
/// As for [`db_do_commit`].
pub unsafe fn db_low_level_commit(
    this: &Db,
    new_version: u64,
    transaction: &Transaction,
    commit_to_disk: u32,
) -> Result<(), Error> {
    let commit_to_disk = commit_to_disk as u8 != 0;
    let info = this.info();
    let mut top_refs = TopRefMap::new();

    let cleaned;
    let oldest_version;
    {
        let _lock = this.mutex.lock(); // Throws
        cleaned = this.version_manager().cleanup_versions(&mut top_refs); // Throws
        oldest_version = top_refs.oldest_version();
        // SAFETY: the history is that of the transaction, and no transaction uses a version before the oldest one.
        unsafe {
            if let Some(history) = transaction.history() {
                history.set_oldest_bound_version(cleaned.oldest_live); // Throws
            }
            this.alloc.purge_old_mappings(oldest_version, new_version); // Throws
        }
    }
    let live_versions = top_refs.len();
    let durability = info.durability;
    let has_file = matches!(durability, durability::FULL | durability::UNSAFE);

    // SAFETY: same contract. The writer gets the map, of which it leaves an empty one.
    unsafe {
        with_writer(transaction, durability, this.write_monitor(), |out| {
            out.set_versions(new_version, &mut top_refs, cleaned.any_new_unreachables);
            out.prepare_evacuation(); // Throws

            let start = Instant::now();
            let commit_size = this.alloc.commit_size();
            let version = Printable::uint(new_version);
            this.log_transaction(LEVEL_DEBUG, c"Initiate commit version: %1", &[version]); // Throws
            let limit = out.evacuation_limit();
            if limit != 0 {
                // Move some of the data behind the limit, so that the file can become smaller.
                let work_limit = commit_size / 2 + out.free_list_size() + 0x1000;
                // Throws
                out.with_evacuation_progress(|progress| cow_outliers(transaction, progress, limit, work_limit));
            }

            let new_top_ref;
            {
                let _lock = this.controlmutex.lock(); // Throws
                let is_own = this.own_version.swap(0, Ordering::SeqCst) == new_version - 1;
                if durability == durability::FULL && !is_own {
                    // The last writer may have ended between the change of the header and its sync. The version that the disk
                    // still has as the current one must not be overwritten.
                    sync_data(this.alloc.file())?;
                }
                if let Some(top_ref) = has_file.then(|| top_ref_before_unfinished_commit(this)).transpose()?.flatten() {
                    // Throws
                    GroupCommitter::new(transaction, durability, this.write_monitor()).commit(top_ref)?;
                }
                new_top_ref = out.write_group()?;
            }
            {
                let _lock = this.mutex.lock(); // Throws
                let free_space = out.free_space_size();
                this.free_space.set(free_space);
                this.locked_space.set(out.locked_space_size());
                this.used_space.set(out.logical_size().wrapping_sub(free_space));
                this.evac_stage.store(out.evacuation_stage(), Ordering::SeqCst);
                out.sync_according_to_durability()?;
                if has_file && commit_to_disk {
                    let mut out = GroupCommitter::new(transaction, durability, this.write_monitor()); // Throws
                    out.commit(new_top_ref)?;
                }
                let new_file_size = out.logical_size();
                this.alloc.reset_free_space_tracking(); // Throws
                // If this process ends now, the others must not write.
                info.commit_in_critical_phase.store(1, Ordering::SeqCst);
                this.version_manager().add_version(new_top_ref as u64, new_file_size as u64, new_version); // Throws
                info.commit_in_critical_phase.store(0, Ordering::SeqCst);
                this.own_version.store(new_version, Ordering::SeqCst);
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
                    log(b" (no commit to disk)"); // Throws
                }
            }
            out.finish();
            Ok(())
        })
    }
}

/// The top ref of the latest version, if the header of the file has a newer one.
///
/// A commit can end between the change of the header and that of the version list, because its process was killed or a call to the
/// system failed. Nobody knows that version, so the next commit uses its part of the file again. C++ leaves it in the header while it
/// does that. If that commit does not come to its end either, the header has a version that is partly overwritten, and the file is lost.
///
/// This thread must have the write lock and the control mutex, and must have written nothing yet.
fn top_ref_before_unfinished_commit(this: &Db) -> Result<Option<usize>, Error> {
    let latest = ReadLockGuard::new(this, this.grab_read_lock(LockType::Live, VersionId::LATEST)); // Throws
    let current = this.alloc.current_top_ref()?;
    if current as u64 == latest.top_ref || current == 0 {
        return Ok(None);
    }
    // An asynchronous commit changes the header later, so the version there can also be an older one. What is not mapped, or
    // only in part, is new.
    let is_newer = current >= this.alloc.baseline() || !this.alloc.has_whole_node(current)? || {
        // SAFETY: this is mapped, and no commit has used the part of the file with that version again.
        unsafe { this.alloc.with_top_array(current, HistoryVersion::of) }.version > latest.version
    };
    Ok(is_newer.then_some(latest.top_ref as usize))
}

/// Calls `f` with `GroupWriter(transaction, durability, monitor)`.
///
/// # Safety
/// `transaction` must be in a write transaction.
unsafe fn with_writer<'a, R>(
    transaction: &'a Transaction,
    durability: u16,
    monitor: Option<&Arc<WriteMonitor>>,
    f: impl FnOnce(&GroupWriter<'a>) -> R,
) -> R {
    // SAFETY: same contract. This constructs the writer.
    unsafe {
        crate::cxx::with_object(
            |this| GroupWriter::construct(this, transaction, durability, monitor), // Throws
            GroupWriter::destroy,
            f,
        ) // Throws
    }
}

// --- Starting transactions ---------------------------------------------------------

/// `TransactionRef`. The last one closes the transaction.
#[derive(Clone)]
pub(crate) struct TransactionRef(Arc<Transaction>);

impl TransactionRef {
    pub(crate) fn new(transaction: Arc<Transaction>) -> Self {
        TransactionRef(transaction)
    }

    pub(super) fn downgrade(&self) -> Weak<Transaction> {
        Arc::downgrade(&self.0)
    }
}

impl core::ops::Deref for TransactionRef {
    type Target = Transaction;
    fn deref(&self) -> &Transaction {
        &self.0
    }
}

impl Db {
    /// A new transaction, with the file format of this database.
    fn new_transaction(&self, lock: &ReadLockInfo, stage: Stage) -> TransactionRef {
        let transaction = self.make_transaction_ref(lock, stage); // Throws
        transaction.group().set_file_format_version(self.file_format_version.get());
        transaction
    }

    /// `start_read` and `start_frozen`
    fn start_read_in_stage(&self, version_id: VersionId, lock_type: LockType, stage: Stage) -> TransactionRef {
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
        self.start_read_in_stage(version_id, LockType::Live, Stage::Reading) // Throws
    }

    /// `start_frozen(version_id)`
    pub(crate) fn start_frozen(&self, version_id: VersionId) -> TransactionRef {
        self.start_read_in_stage(version_id, LockType::Frozen, Stage::Frozen) // Throws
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
        let transaction = self.new_transaction(&lock, Stage::Writing); // Throws
        self.alloc.init_mapping_management(lock.version);
        if let Some(replication) = self.replication() {
            // SAFETY: the transaction is a group.
            unsafe { replication.initiate_transact(transaction.group(), false) }
        }
        lock.release();
        end_write.cancel();
        transaction
    }
}
