//! Port of `realm/transaction.cpp`: `Transaction` (a `Group` bound to a read
//! lock of a `DB`), its commit / rollback / end-read paths, the async-write
//! state machine (`async_stage` under `async_mutex`), file-format upgrade and
//! `cow_outliers` (the `NodeTree` walk). The submodules have `import_copy_of`
//! for every accessor kind (`import`), `copy_to` / `replicate` (`replicate`),
//! `advance_read` and the other functions that take an observer, and the
//! `log_stage` map (`statics`).
//!
//! transaction.o was the only definer of the `Transaction` vtable, RTTI and the
//! inline virtuals `is_frozen` / `get_repl`; all are defined here.
//!
//! Release build: `REALM_ASSERT` compiles to nothing; `REALM_UNREACHABLE`
//! calls `util::terminate`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use core::mem::offset_of;
use core::ptr::null_mut;

use crate::abi::array::{ArrayCell, LocalArray};
use crate::abi::layout as L;
use crate::abi::vtable::{address_point, name_bytes, si_class_type_info, Slot};
use crate::catch::{catch, ExceptionPtr, StdException};
use crate::cxx::{noexcept, operator_delete, OnUnwind};
use crate::db::async_helper::{db_async_end_write, db_async_sync_to_disk};
use crate::db::txn::{
    db_do_begin_possibly_async_write, db_do_commit, db_do_release_read_lock, db_end_write_on_correct_thread,
    db_leak_read_lock, db_release_read_lock,
};
use crate::db::{
    db_get_version_of_latest_snapshot, durability, throw_wrong_transaction_state, Db, Instant, LockType, Printable,
    ReadLockInfo, SharedPtr, TransactionRef, VersionId, LEVEL_ERROR, LEVEL_INFO, LEVEL_TRACE,
};
use crate::group_writer::committer::GroupCommitter;
use crate::group::handle::{fake_target_file_format, Group};
use crate::group::{group_c2_slab, group_d2, group_get_child_ref, group_update_child_ref};
use crate::history::handle::{HistoryRef, OwnedHistory};
use crate::libstdcxx::StdVec;
use crate::mutex::{Condition, Locked, Mutex};
use crate::table::index::do_add_search_index;
use crate::table::migrations::{migrate_set_orderings, migrate_sets_and_dictionaries};
use crate::table::misc::migrate_col_keys;
use crate::table::objects::clear as table_clear;
use crate::table::COLKEY_NULL;
pub use crate::types::TableRef;
use crate::unique_function::UniqueFunction;

pub(crate) mod advance_read;
pub(crate) mod import;
pub(crate) mod observe;
pub(crate) mod replicate;
mod statics;

pub(crate) use statics::init_statics;

/// `IndexType::General`
const INDEX_TYPE_GENERAL: i32 = 1;
/// `Table::Type::TopLevelAsymmetric`
const TABLE_TYPE_ASYMMETRIC: u8 = 2;

/// `DB::TransactStage`
#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    Ready = 0,
    Reading = 1,
    Writing = 2,
    Frozen = 3,
}

impl Stage {
    fn from_cpp(value: i32) -> Self {
        match value {
            0 => Stage::Ready,
            1 => Stage::Reading,
            2 => Stage::Writing,
            3 => Stage::Frozen,
            _ => panic!("there is no such stage of a transaction"),
        }
    }
}

/// `Transaction::AsyncState`: what the transaction does with the write lock for asynchronous writes.
#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum AsyncStage {
    Idle = 0,
    Requesting = 1,
    HasLock = 2,
    HasCommits = 3,
    Syncing = 4,
}

/// `std::optional<ReadLockInfo>`
#[repr(C)]
#[derive(Clone, Copy)]
struct OptionalReadLock {
    lock: ReadLockInfo,
    has_lock: bool,
}
const _: () = assert!(offset_of!(OptionalReadLock, has_lock) == L::RLI_SIZE);

impl OptionalReadLock {
    const NONE: Self = OptionalReadLock { lock: ReadLockInfo::NONE, has_lock: false };

    fn some(lock: ReadLockInfo) -> Self {
        OptionalReadLock { lock, has_lock: true }
    }

    fn get(self) -> Option<ReadLockInfo> {
        self.has_lock.then_some(self.lock)
    }
}

/// `Transaction`: a group at one version of a database.
///
/// `DB` makes the objects with `new`, and C++ functions that are not ported read the fields. The thread
/// of the commit helper uses the part for asynchronous writes, which `async_mutex` protects.
#[repr(C)]
pub struct Transaction {
    /// The base class.
    group: Group,
    /// The database, or null after the end of the transaction.
    db: Cell<SharedPtr>,
    history_read: Cell<Option<OwnedHistory>>,
    /// The history in use, or null: that in `history_read`, or the one of the replication.
    history: Cell<*mut u8>,
    read_lock: Cell<ReadLockInfo>,
    /// The version of the last commit on disk, if there are commits which are not.
    oldest_version_not_persisted: Cell<OptionalReadLock>,
    /// Why the last asynchronous commit failed.
    commit_exception: Cell<ExceptionPtr>,
    async_commit_has_failed: Cell<bool>,
    async_mutex: Mutex,
    async_condition: Condition,
    async_stage: Cell<AsyncStage>,
    /// When the write lock was requested.
    request_time: Cell<Instant>,
    /// A thread waits for `async_condition`.
    waiting_for_write_lock: Cell<bool>,
    waiting_for_sync: Cell<bool>,
    stage: Cell<Stage>,
    /// The number of the transaction in log messages.
    log_id: u32,
}
const _: () = {
    assert!(size_of::<Transaction>() == L::Transaction_SIZE && offset_of!(Transaction, group) == 0);
    assert!(offset_of!(Transaction, db) == L::Transaction_db);
    assert!(offset_of!(Transaction, history_read) == L::Transaction_m_history_read);
    assert!(offset_of!(Transaction, history) == L::Transaction_m_history);
    assert!(offset_of!(Transaction, read_lock) == L::Transaction_m_read_lock);
    assert!(
        offset_of!(Transaction, oldest_version_not_persisted) == L::Transaction_m_oldest_version_not_persisted
    );
    assert!(offset_of!(Transaction, commit_exception) == L::Transaction_m_commit_exception);
    assert!(offset_of!(Transaction, async_commit_has_failed) == L::Transaction_m_async_commit_has_failed);
    assert!(offset_of!(Transaction, async_mutex) == L::Transaction_m_async_mutex);
    assert!(offset_of!(Transaction, async_condition) == L::Transaction_m_async_cv);
    assert!(offset_of!(Transaction, async_stage) == L::Transaction_m_async_stage);
    assert!(offset_of!(Transaction, request_time) == L::Transaction_m_request_time_point);
    assert!(offset_of!(Transaction, waiting_for_write_lock) == L::Transaction_m_waiting_for_write_lock);
    assert!(offset_of!(Transaction, waiting_for_sync) == L::Transaction_m_waiting_for_sync);
    assert!(offset_of!(Transaction, stage) == L::Transaction_m_transact_stage);
    assert!(offset_of!(Transaction, log_id) == L::Transaction_m_log_id);
};

// --- vtable / RTTI ---------------------------------------------------------------

extern "C" {
    #[link_name = "_ZTIN5realm5GroupE"]
    static GROUP_TYPEINFO: [u8; 0];
}

#[export_name = "_ZTSN5realm11TransactionE"]
pub static TRANSACTION_TYPEINFO_NAME: [u8; 22] = name_bytes("N5realm11TransactionE\0");

#[export_name = "_ZTIN5realm11TransactionE"]
pub static TRANSACTION_TYPEINFO: [Slot; 3] =
    si_class_type_info(&TRANSACTION_TYPEINFO_NAME, (&raw const GROUP_TYPEINFO).cast());

#[export_name = "_ZTVN5realm11TransactionE"]
pub static TRANSACTION_VTABLE: [Slot; 8] = [
    Slot::new(core::ptr::null()),
    Slot::new(TRANSACTION_TYPEINFO.as_ptr().cast()),
    Slot::new(transaction_d1 as *const u8),
    Slot::new(transaction_d0 as *const u8),
    Slot::new(group_get_child_ref as *const u8),
    Slot::new(group_update_child_ref as *const u8),
    Slot::new(transaction_is_frozen as *const u8),
    Slot::new(transaction_get_repl as *const u8),
];

/// `bool Transaction::is_frozen() const noexcept` (inline virtual)
#[export_name = "_ZNK5realm11Transaction9is_frozenEv"]
pub extern "C" fn transaction_is_frozen(this: &Transaction) -> bool {
    this.stage() == Stage::Frozen
}

/// `Replication* const* Transaction::get_repl() const` (inline virtual):
/// `db->get_repl()`, the address of `DB::m_replication`. Without a database this is not null either.
#[export_name = "_ZNK5realm11Transaction8get_replEv"]
pub extern "C" fn transaction_get_repl(this: &Transaction) -> *mut *mut u8 {
    this.shared_db().get().wrapping_add(L::DB_m_replication).cast()
}

// --- construction / destruction --------------------------------------------------

impl Transaction {
    /// `Transaction(db, alloc, read_lock, stage)`: takes over the read lock.
    ///
    /// # Safety
    /// `this` must be writable, and the object must stay in place. `db` must have a `DB`, whose
    /// `m_alloc` is `alloc`. For [`Stage::Writing`], this thread must have the write lock.
    pub(crate) unsafe fn construct(
        this: *mut Self,
        db: &SharedPtr,
        alloc: *mut u8,
        read_lock: &ReadLockInfo,
        stage: Stage,
    ) {
        // SAFETY: same contract. This writes all fields before it makes a reference.
        let (this, on_unwind) = unsafe {
            group_c2_slab(this.cast(), alloc);
            this.cast::<*const u8>().write(address_point(&TRANSACTION_VTABLE));
            (&raw mut (*this).db).write(Cell::new(db.clone()));
            (&raw mut (*this).history_read).write(Cell::new(None));
            (&raw mut (*this).history).write(Cell::new(null_mut()));
            (&raw mut (*this).read_lock).write(Cell::new(*read_lock));
            (&raw mut (*this).oldest_version_not_persisted).write(Cell::new(OptionalReadLock::NONE));
            (&raw mut (*this).commit_exception).write(Cell::new(ExceptionPtr::NULL));
            (&raw mut (*this).async_commit_has_failed).write(Cell::new(false));
            (&raw mut (*this).async_mutex).write(Mutex::new());
            (&raw mut (*this).async_condition).write(Condition::new());
            (&raw mut (*this).async_stage).write(Cell::new(AsyncStage::Idle));
            (&raw mut (*this).request_time).write(Cell::new(Instant::ZERO));
            (&raw mut (*this).waiting_for_write_lock).write(Cell::new(false));
            (&raw mut (*this).waiting_for_sync).write(Cell::new(false));
            (&raw mut (*this).stage).write(Cell::new(stage));
            // util::gen_log_id(this)
            (&raw mut (*this).log_id).write(((this as usize >> 4) & 0xffff) as u32);
            (&*this, OnUnwind::new(this, |this| Self::destroy(this)))
        };
        // SAFETY: the read lock keeps the version, and the caller has the write lock if this can write.
        unsafe { this.group.attach_shared(read_lock, stage == Stage::Writing) }; // Throws
        if this.db().logger().is_some() {
            // SAFETY: the statics exist before `main`.
            let name = unsafe { statics::log_stage_lookup(stage as i32) }.unwrap_or_default();
            this.trace(
                c"Start %1 %2: %3 ref %4",
                &[
                    Printable::bytes(name.to_bytes()),
                    this.log_id(),
                    Printable::uint(read_lock.version),
                    Printable::uint(read_lock.top_ref),
                ],
            ); // Throws
        }
        on_unwind.disarm();
    }

    /// `~Transaction()`: the members in the opposite order, then the group.
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract. The other members need no destructor.
        unsafe {
            (&raw mut (*this).commit_exception).drop_in_place();
            (&raw mut (*this).history_read).drop_in_place();
            (&raw mut (*this).db).drop_in_place();
            group_d2(this.cast());
        }
    }

    /// The transaction at an address.
    ///
    /// # Safety
    /// `this` must be a constructed `Transaction` that exists during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Transaction {
        // SAFETY: same contract.
        unsafe { this.cast::<Transaction>().as_ref() }.expect("there is a transaction")
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        (&raw const *self).cast_mut().cast()
    }

    /// The group that the transaction is.
    pub(crate) fn group(&self) -> &Group {
        &self.group
    }

    fn shared_db(&self) -> &SharedPtr {
        // SAFETY: the pointer changes only at the end of the transaction, where no reference is in use.
        unsafe { &*self.db.as_ptr() }
    }

    /// `*db`. The transaction must not have ended.
    pub(crate) fn db(&self) -> &Db {
        let db = self.shared_db().get();
        assert!(!db.is_null(), "the transaction has ended");
        // SAFETY: this owns the database.
        unsafe { Db::from_ptr(db) }
    }

    /// `db`: null after the end of the transaction.
    pub(crate) fn clone_db(&self) -> SharedPtr {
        self.shared_db().clone()
    }

    /// `get_transact_stage()`
    pub(crate) fn stage(&self) -> Stage {
        self.stage.get()
    }

    /// The version of the transaction. After a commit, that of the commit.
    pub(crate) fn version(&self) -> u64 {
        self.read_lock.get().version
    }

    /// `get_version_of_current_transaction()`
    pub(crate) fn version_id(&self) -> VersionId {
        let lock = self.read_lock.get();
        VersionId { version: lock.version, index: lock.reader_idx }
    }

    /// `get_version_of_latest_snapshot()`
    pub(crate) fn version_of_latest_snapshot(&self) -> u64 {
        db_get_version_of_latest_snapshot(self.db()) // Throws
    }

    /// `m_log_id`, for a message.
    fn log_id(&self) -> Printable {
        Printable::uint(self.log_id.into())
    }

    /// Writes a message about transactions, if there is a logger.
    fn trace(&self, fmt: &core::ffi::CStr, args: &[Printable]) {
        self.db().log_transaction(LEVEL_TRACE, fmt, args); // Throws
    }

    /// Throws if this is not a write transaction.
    fn check_writing(&self) {
        if self.stage() != Stage::Writing {
            throw_wrong_transaction_state(b"Not a write transaction");
        }
    }

    /// `is_attached()`: the transaction has not ended, and its database is open.
    fn is_attached(&self) -> bool {
        self.stage() != Stage::Ready && self.db().is_attached()
    }

    /// Another read lock on the latest version.
    fn grab_latest(&self) -> ReadLockInfo {
        self.db().grab_read_lock(LockType::Live, VersionId::LATEST) // Throws
    }

    /// Releases the lock of the last version on disk, if there is one.
    fn release_oldest(&self) {
        if let Some(oldest) = self.oldest_version_not_persisted.get().get() {
            db_release_read_lock(self.db(), &oldest);
            self.oldest_version_not_persisted.set(OptionalReadLock::NONE);
        }
    }

    /// Has the write lock released by the thread that has it.
    ///
    /// # Safety
    /// This thread or the commit helper must have it, for this transaction.
    unsafe fn end_write(&self) {
        // SAFETY: same contract.
        unsafe { db_end_write_on_correct_thread(self.db()) }
    }

    /// `db->do_commit(*this, commit_to_disk)`: the new version. This must be a write transaction.
    fn do_commit(&self, commit_to_disk: bool) -> u64 {
        self.group.check_attached(); // Throws
        self.check_writing(); // Throws
        self.group.flush_accessors_for_commit(); // Throws
        // SAFETY: this is a write transaction of the database, so it has the write lock.
        unsafe { db_do_commit(self.db(), self, commit_to_disk.into()) } // Throws
    }
}

/// `Transaction(DBRef db, SlabAlloc* alloc, DB::ReadLockInfo& rli, DB::TransactStage stage)`
///
/// # Safety
/// As for [`Transaction::construct`].
#[export_name = "_ZN5realm11TransactionC2ESt10shared_ptrINS_2DBEEPNS_9SlabAllocERNS2_12ReadLockInfoENS2_13TransactStageE"]
pub unsafe extern "C-unwind" fn transaction_c2(
    this: *mut Transaction,
    db: &SharedPtr,
    alloc: *mut u8,
    read_lock: &ReadLockInfo,
    stage: i32,
) {
    // SAFETY: same contract.
    unsafe { Transaction::construct(this, db, alloc, read_lock, Stage::from_cpp(stage)) } // Throws
}

/// # Safety
/// As for [`Transaction::construct`].
#[export_name = "_ZN5realm11TransactionC1ESt10shared_ptrINS_2DBEEPNS_9SlabAllocERNS2_12ReadLockInfoENS2_13TransactStageE"]
pub unsafe extern "C-unwind" fn transaction_c1(
    this: *mut Transaction,
    db: &SharedPtr,
    alloc: *mut u8,
    read_lock: &ReadLockInfo,
    stage: i32,
) {
    // SAFETY: same contract.
    unsafe { Transaction::construct(this, db, alloc, read_lock, Stage::from_cpp(stage)) } // Throws
}

/// `~Transaction()`
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm11TransactionD2Ev"]
pub unsafe extern "C" fn transaction_d2(this: *mut Transaction) {
    // SAFETY: same contract.
    unsafe { Transaction::destroy(this) }
}

/// # Safety
/// As for [`transaction_d2`].
#[export_name = "_ZN5realm11TransactionD1Ev"]
pub unsafe extern "C" fn transaction_d1(this: *mut Transaction) {
    // SAFETY: same contract.
    unsafe { Transaction::destroy(this) }
}

/// The deleting destructor.
///
/// # Safety
/// As for [`transaction_d2`], and `this` must be from `new`.
#[export_name = "_ZN5realm11TransactionD0Ev"]
pub unsafe extern "C" fn transaction_d0(this: *mut Transaction) {
    // SAFETY: same contract.
    unsafe {
        Transaction::destroy(this);
        operator_delete(this.cast(), size_of::<Transaction>());
    }
}

// --- small members --------------------------------------------------------------

/// `void Transaction::set_transact_stage(DB::TransactStage) noexcept`
///
/// # Safety
/// The transaction must have the locks for this stage.
#[export_name = "_ZN5realm11Transaction18set_transact_stageENS_2DB13TransactStageE"]
pub unsafe extern "C" fn set_transact_stage(this: &Transaction, stage: i32) {
    this.stage.set(Stage::from_cpp(stage));
}

/// `bool holds_write_mutex() const noexcept`
#[export_name = "_ZNK5realm11Transaction17holds_write_mutexEv"]
pub extern "C" fn holds_write_mutex(this: &Transaction) -> bool {
    noexcept(|| this.holds_write_mutex())
}

/// `size_t Transaction::get_commit_size() const`
#[export_name = "_ZNK5realm11Transaction15get_commit_sizeEv"]
pub extern "C" fn get_commit_size(this: &Transaction) -> usize {
    if this.stage() == Stage::Writing {
        this.group.slab_alloc().commit_size()
    } else {
        0
    }
}

/// `void Transaction::close()`
#[export_name = "_ZN5realm11Transaction5closeEv"]
pub extern "C-unwind" fn close(this: &Transaction) {
    if this.stage() == Stage::Writing {
        rollback(this); // Throws
    }
    if matches!(this.stage(), Stage::Reading | Stage::Frozen) {
        do_end_read(this);
    }
}

/// `DB::version_type Transaction::commit()`
#[export_name = "_ZN5realm11Transaction6commitEv"]
pub extern "C-unwind" fn commit(this: &Transaction) -> u64 {
    let new_version = this.do_commit(true); // Throws
    // The version of the commit stays in `read_lock` for `wait_for_change`, without a lock.
    let lock_after_commit = this.grab_latest(); // Throws
    db_release_read_lock(this.db(), &lock_after_commit);
    // SAFETY: a write transaction has the write lock.
    unsafe { this.end_write() };
    do_end_read(this);
    this.read_lock.set(lock_after_commit);
    new_version
}

/// `void Transaction::rollback()`
#[export_name = "_ZN5realm11Transaction8rollbackEv"]
pub extern "C-unwind" fn rollback(this: &Transaction) {
    // The DB may have been detached during exception handling: back out
    // without changing state.
    if !this.is_attached() {
        return;
    }
    this.check_writing(); // Throws
    // SAFETY: the write transaction ends, and its group is detached. It has the write lock.
    unsafe {
        this.db().reset_free_space_tracking(); // Throws
        if !this.holds_write_mutex() {
            this.end_write();
        }
    }
    do_end_read(this);
}

/// `void Transaction::end_read()`
#[export_name = "_ZN5realm11Transaction8end_readEv"]
pub extern "C-unwind" fn end_read(this: &Transaction) {
    match this.stage() {
        Stage::Ready => {}
        Stage::Writing => throw_wrong_transaction_state(b"Illegal end_read when in write mode"),
        Stage::Reading | Stage::Frozen => do_end_read(this),
    }
}

/// `VersionID Transaction::commit_and_continue_as_read(bool commit_to_disk)`
#[export_name = "_ZN5realm11Transaction27commit_and_continue_as_readEb"]
pub extern "C-unwind" fn commit_and_continue_as_read(this: &Transaction, commit_to_disk: u32) -> VersionId {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let commit_to_disk = commit_to_disk as u8 != 0;
    let version = this.do_commit(commit_to_disk); // Throws

    let mut index = 0;
    catch::<StdException>(
        || index = this.continue_as_read(commit_to_disk), // Throws
        |e| {
            let what = Printable::bytes(e.what().to_bytes());
            let args = [this.log_id(), what];
            this.db().log_transaction(LEVEL_ERROR, c"Tr %1: Commit failed with exception: \"%2\"", &args); // Throws
            // Nothing can be read with this transaction any more.
            this.stage.set(Stage::Ready);
            e.rethrow();
        },
    );
    VersionId { version, index }
}

impl Transaction {
    /// The part of `commit_and_continue_as_read` after the commit. Returns the index of the read lock.
    fn continue_as_read(&self, commit_to_disk: bool) -> u64 {
        // Grabbing the new lock before releasing the old one keeps the
        // transaction count from going to zero.
        let new_read_lock = self.grab_latest(); // Throws
        self.history.set(null_mut());
        self.stage.set(Stage::Reading);
        let old_read_lock = self.read_lock.get();
        if commit_to_disk || self.oldest_version_not_persisted.get().has_lock {
            db_release_read_lock(self.db(), &old_read_lock);
        } else {
            self.oldest_version_not_persisted.set(OptionalReadLock::some(old_read_lock));
        }
        if commit_to_disk {
            self.release_oldest();
        }
        self.read_lock.set(new_read_lock);
        {
            let _lock = self.async_mutex.lock(); // Throws
            let stage = if !commit_to_disk {
                AsyncStage::HasCommits
            } else if self.async_stage.get() == AsyncStage::Requesting {
                AsyncStage::HasLock
            } else {
                // SAFETY: this was a write transaction, which has the write lock.
                unsafe { self.end_write() };
                AsyncStage::Idle
            };
            self.async_stage.set(stage);
        }
        // Remap the file if it has grown, and update refs in the node structure.
        // SAFETY: the transaction has a lock on this version.
        unsafe { self.group.remap_and_update_refs(&new_read_lock, false) }; // Throws
        new_read_lock.reader_idx
    }
}

/// `VersionID Transaction::commit_and_continue_writing()`
#[export_name = "_ZN5realm11Transaction27commit_and_continue_writingEv"]
pub extern "C-unwind" fn commit_and_continue_writing(this: &Transaction) -> VersionId {
    let version = this.do_commit(true); // Throws
    let lock_after_commit = this.grab_latest(); // Throws
    db_release_read_lock(this.db(), &this.read_lock.get());
    this.read_lock.set(lock_after_commit);
    if let Some(replication) = this.db().replication() {
        // SAFETY: the group is in a write transaction.
        unsafe { replication.initiate_transact(this.as_ptr(), lock_after_commit.version, false) } // Throws
    }
    // SAFETY: the transaction has a lock on this version, and still the write lock.
    unsafe { this.group.remap_and_update_refs(&lock_after_commit, true) }; // Throws
    VersionId { version, index: lock_after_commit.reader_idx }
}

impl Transaction {
    /// `freeze()`. Throws if this is not a read transaction.
    fn freeze(&self) -> TransactionRef {
        if self.stage() != Stage::Reading {
            throw_wrong_transaction_state(b"Can only freeze a read transaction");
        }
        self.db().start_frozen(self.version_id()) // Throws
    }

    /// `duplicate()`: a transaction at the same version. Throws if this has ended or has changes.
    pub(crate) fn duplicate(&self) -> TransactionRef {
        match self.stage() {
            Stage::Ready => throw_wrong_transaction_state(
                b"Cannot duplicate a transaction which does not have a read lock.",
            ),
            Stage::Reading => {}
            Stage::Frozen => return self.db().start_frozen(self.version_id()), // Throws
            Stage::Writing => {
                if get_commit_size(self) != 0 {
                    throw_wrong_transaction_state(
                        b"Can only duplicate a write transaction before any changes have been made.",
                    );
                }
            }
        }
        self.db().start_read(self.version_id()) // Throws
    }

    /// `get_history()`: null if the database has no replication, or the transaction has ended.
    pub(crate) fn history(&self) -> Option<HistoryRef<'_>> {
        if self.history.get().is_null() {
            if let Some(replication) = self.db().replication() {
                match self.stage() {
                    Stage::Reading | Stage::Frozen => {
                        let mut own = self.history_read.take();
                        if own.is_none() {
                            own = replication.create_history_read(); // Throws
                        }
                        let history = own.as_ref().expect("the replication makes a history").as_ref();
                        self.history.set(history.as_ptr());
                        // SAFETY: the group exists for longer than the history.
                        unsafe { history.set_group(self.as_ptr(), false) };
                        self.history_read.set(own);
                    }
                    Stage::Writing => {
                        let history = replication.history_write(); // Throws
                        self.history.set(history.map_or(null_mut(), HistoryRef::as_ptr));
                    }
                    Stage::Ready => {}
                }
            }
        }
        // SAFETY: this or the replication owns the history.
        unsafe { HistoryRef::from_ptr(self.history.get()) }
    }
}

/// `TransactionRef Transaction::freeze()`
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZN5realm11Transaction6freezeEv"]
pub unsafe extern "C-unwind" fn freeze(ret: *mut SharedPtr, this: &Transaction) -> *mut SharedPtr {
    let transaction = this.freeze(); // Throws
    // SAFETY: same contract.
    unsafe { ret.write(transaction.into_shared_ptr()) };
    ret
}

/// `TransactionRef Transaction::duplicate()`
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZN5realm11Transaction9duplicateEv"]
pub unsafe extern "C-unwind" fn duplicate(ret: *mut SharedPtr, this: &Transaction) -> *mut SharedPtr {
    let transaction = this.duplicate(); // Throws
    // SAFETY: same contract.
    unsafe { ret.write(transaction.into_shared_ptr()) };
    ret
}

/// `_impl::History* Transaction::get_history() const`
#[export_name = "_ZNK5realm11Transaction11get_historyEv"]
pub extern "C-unwind" fn get_history(this: &Transaction) -> *mut u8 {
    this.history().map_or(null_mut(), HistoryRef::as_ptr) // Throws
}

/// `void Transaction::initialize_replication()`
#[export_name = "_ZN5realm11Transaction22initialize_replicationEv"]
pub extern "C-unwind" fn initialize_replication(this: &Transaction) {
    if this.stage() == Stage::Writing {
        if let Some(replication) = this.db().replication() {
            // SAFETY: the group is in a write transaction.
            unsafe { replication.initiate_transact(this.as_ptr(), this.version(), false) } // Throws
        }
    }
}

impl Transaction {
    /// The history of a write transaction is not that of the replication any more.
    pub(crate) fn forget_history(&self) {
        self.history.set(null_mut());
    }
}

// --- async commits ---------------------------------------------------------------

impl Transaction {
    /// `holds_write_mutex()`: the transaction has the write lock for asynchronous writes.
    pub(crate) fn holds_write_mutex(&self) -> bool {
        let _lock = self.async_mutex.lock(); // Throws
        matches!(self.async_stage.get(), AsyncStage::HasLock | AsyncStage::HasCommits)
    }

    /// `is_async()`
    pub(crate) fn is_async(&self) -> bool {
        let _lock = self.async_mutex.lock(); // Throws
        self.async_stage.get() != AsyncStage::Idle
    }

    /// `is_synchronizing()`
    pub(crate) fn is_synchronizing(&self) -> bool {
        let _lock = self.async_mutex.lock(); // Throws
        self.async_stage.get() == AsyncStage::Syncing
    }

    /// `has_unsynced_commits()`
    pub(crate) fn has_unsynced_commits(&self) -> bool {
        let _lock = self.async_mutex.lock(); // Throws
        self.oldest_version_not_persisted.get().has_lock
    }

    /// `get_commit_exception()`: moves it out, so that it is null after this.
    pub(crate) fn take_commit_exception(&self) -> ExceptionPtr {
        let _lock = self.async_mutex.lock(); // Throws
        self.commit_exception.replace(ExceptionPtr::NULL)
    }

    /// Sets a flag and waits until another thread clears it.
    fn wait_until_cleared<'a>(&'a self, mut lock: Locked<'a>, flag: &Cell<bool>) -> Locked<'a> {
        flag.set(true);
        while flag.get() {
            lock = self.async_condition.wait(lock);
        }
        lock
    }

    /// The part of `DB::async_request_write_mutex` for the transaction.
    pub(crate) fn request_write_lock(&self) {
        let _lock = self.async_mutex.lock(); // Throws
        self.async_stage.set(AsyncStage::Requesting);
        self.request_time.set(Instant::now());
        self.trace(c"Tr %1: Async request write lock", &[self.log_id()]); // Throws
    }

    /// Runs on the helper thread when it has the write lock for this transaction. Calls `when_acquired`,
    /// unless a thread waits for the lock. Returns the lock of the mutex.
    pub(crate) fn got_write_lock(&self, when_acquired: &UniqueFunction) -> Locked<'_> {
        let lock = self.async_mutex.lock(); // Throws
        if self.async_stage.get() == AsyncStage::Requesting {
            self.async_stage.set(AsyncStage::HasLock);
        }
        if self.db().logger().is_some() {
            let time = self.request_time.get().microseconds_until(Instant::now());
            self.trace(c"Tr %1, Got write lock in %2 us", &[self.log_id(), time]); // Throws
        }
        if self.waiting_for_write_lock.replace(false) {
            self.async_condition.notify_one();
        } else if !when_acquired.is_empty() {
            when_acquired.call(); // Throws
        }
        lock
    }

    /// The function that `async_complete_writes` gives to the helper thread.
    fn sync_commits(&self, when_synchronized: &UniqueFunction) {
        complete_async_commit(self);
        let _lock = self.async_mutex.lock(); // Throws
        self.async_stage.set(AsyncStage::Idle);
        if self.waiting_for_sync.replace(false) {
            self.async_condition.notify_all();
        } else {
            when_synchronized.call(); // Throws
        }
    }
}

/// `void Transaction::promote_to_async()`
///
/// # Safety
/// This must be a write transaction, or a transaction with asynchronous writes.
#[export_name = "_ZN5realm11Transaction16promote_to_asyncEv"]
pub unsafe extern "C-unwind" fn promote_to_async(this: &Transaction) {
    let _lock = this.async_mutex.lock(); // Throws
    if this.async_stage.get() == AsyncStage::Idle {
        this.async_stage.set(AsyncStage::HasLock);
    }
}

/// `void Transaction::complete_async_commit()`: writes the commits to the disk.
#[export_name = "_ZN5realm11Transaction21complete_async_commitEv"]
pub extern "C-unwind" fn complete_async_commit(this: &Transaction) {
    let read_lock = Cell::new(ReadLockInfo::NONE);
    catch::<StdException>(
        || {
            read_lock.set(this.grab_latest()); // Throws
            let top_ref = read_lock.get().top_ref;
            this.trace(c"Tr %1: Committing ref %2 to disk", &[this.log_id(), Printable::uint(top_ref)]); // Throws
            // SAFETY: there is no marker.
            let mut committer = unsafe { GroupCommitter::new(this, durability::FULL, null_mut()) }; // Throws
            // SAFETY: the transaction has the write lock, and the ref is that of the last commit.
            unsafe { committer.commit(top_ref as usize) }; // Throws
            // Release before the callback, which may request the write mutex again.
            db_release_read_lock(this.db(), &read_lock.get());
            this.release_oldest();
        },
        |e| {
            this.commit_exception.set(ExceptionPtr::current());
            let args = [this.log_id(), Printable::bytes(e.what().to_bytes())];
            let message = c"Tr %1: Committing to disk failed with exception: \"%2\"";
            this.db().log_transaction(LEVEL_ERROR, message, &args); // Throws
            this.async_commit_has_failed.set(true);
            db_release_read_lock(this.db(), &read_lock.get());
        },
    );
}

/// `void Transaction::async_complete_writes(util::UniqueFunction<void()> when_synchronized)`
///
/// # Safety
/// The transaction must exist until `when_synchronized` was called.
#[export_name = "_ZN5realm11Transaction21async_complete_writesENS_4util14UniqueFunctionIFvvEEE"]
pub unsafe extern "C-unwind" fn async_complete_writes(this: &Transaction, when_synchronized: &mut UniqueFunction) {
    let _lock = this.async_mutex.lock(); // Throws
    match this.async_stage.get() {
        AsyncStage::HasLock => {
            // Nothing to commit to disk - just release the write lock
            this.async_stage.set(AsyncStage::Idle);
            // SAFETY: the transaction has the write lock.
            unsafe { db_async_end_write(this.db()) } // Throws
        }
        AsyncStage::HasCommits => {
            this.async_stage.set(AsyncStage::Syncing);
            this.commit_exception.set(ExceptionPtr::NULL);
            // get a callback on the helper thread, in which to sync to disk
            // SAFETY: same contract.
            let mut f = unsafe { statics::new_async_complete_lambda(this, when_synchronized.take()) }; // Throws
            db_async_sync_to_disk(this.db(), &mut f); // Throws
        }
        _ => {}
    }
}

/// `void Transaction::prepare_for_close()`
#[export_name = "_ZN5realm11Transaction17prepare_for_closeEv"]
pub extern "C-unwind" fn prepare_for_close(this: &Transaction) {
    let mut _lock = this.async_mutex.lock(); // Throws
    match this.async_stage.get() {
        AsyncStage::Idle => {}
        AsyncStage::Requesting => {
            // A wait on the write lock cannot be cancelled: wait for it.
            _lock = this.wait_until_cleared(_lock, &this.waiting_for_write_lock);
            // SAFETY: the helper thread has the write lock for this transaction.
            unsafe { this.end_write() };
        }
        AsyncStage::HasLock => {
            if this.stage() == Stage::Writing {
                // SAFETY: the transaction ends, and its group is detached.
                unsafe { this.db().reset_free_space_tracking() }; // Throws
                this.stage.set(Stage::Reading);
            }
            if this.oldest_version_not_persisted.get().has_lock {
                complete_async_commit(this);
            }
            // SAFETY: the transaction has the write lock.
            unsafe { this.end_write() };
        }
        AsyncStage::HasCommits => {
            complete_async_commit(this);
            // SAFETY: the transaction has the write lock.
            unsafe { this.end_write() };
        }
        AsyncStage::Syncing => {
            // The worker thread is writing: wait for it to complete.
            _lock = this.wait_until_cleared(_lock, &this.waiting_for_sync);
        }
    }
    this.async_stage.set(AsyncStage::Idle);
}

/// `void Transaction::acquire_write_lock()`
#[export_name = "_ZN5realm11Transaction18acquire_write_lockEv"]
pub extern "C-unwind" fn acquire_write_lock(this: &Transaction) {
    let lock = this.async_mutex.lock(); // Throws
    match this.async_stage.get() {
        AsyncStage::Idle => {
            drop(lock);
            db_do_begin_possibly_async_write(this.db()); // Throws
        }
        AsyncStage::Requesting => drop(this.wait_until_cleared(lock, &this.waiting_for_write_lock)),
        AsyncStage::HasLock | AsyncStage::HasCommits => {}
        AsyncStage::Syncing => {
            drop(this.wait_until_cleared(lock, &this.waiting_for_sync));
            db_do_begin_possibly_async_write(this.db()); // Throws
        }
    }
}

// --- the end of a transaction ----------------------------------------------------

impl Transaction {
    /// The last part of the end of a transaction.
    fn become_ready(&self) {
        self.stage.set(Stage::Ready);
        self.db.set(SharedPtr::null());
    }
}

/// `void Transaction::do_end_read() noexcept`
#[export_name = "_ZN5realm11Transaction11do_end_readEv"]
pub extern "C-unwind" fn do_end_read(this: &Transaction) {
    noexcept(|| {
        this.trace(c"End transaction %1", &[this.log_id()]); // Throws
        prepare_for_close(this); // Throws
        this.group.detach();
        // Async commits that failed are lost; the version the top pointer
        // references must not be released (overwriting it would corrupt the
        // file).
        if let Some(oldest) = this.oldest_version_not_persisted.get().get() {
            db_leak_read_lock(this.db(), &oldest);
        }
        db_release_read_lock(this.db(), &this.read_lock.get());
        this.become_ready();
    })
}

/// `void Transaction::close_read_with_lock()`: `do_end_read` with the DB
/// mutex held and no async commits outstanding.
///
/// # Safety
/// This must be a read transaction, and the caller must have the mutex of the database.
#[export_name = "_ZN5realm11Transaction20close_read_with_lockEv"]
pub unsafe extern "C-unwind" fn close_read_with_lock(this: &Transaction) {
    drop(this.async_mutex.lock()); // Throws
    this.group.detach();
    db_do_release_read_lock(this.db(), &this.read_lock.get());
    this.become_ready();
}

// --- tables of a group -----------------------------------------------------------

/// `TableRef Group::get_table(TableKey)` (inline). Throws if the group is not attached or there is no such
/// table.
///
/// # Safety
/// `group` must be a constructed `Group`, which exists for as long as the table is used.
pub(crate) unsafe fn group_get_table(group: *mut u8, key: u32) -> TableRef {
    // SAFETY: same contract.
    unsafe { Group::from_ptr(group) }.expect("there is a group").table_ref(key) // Throws
}

/// `TableRef Group::get_table(TableKey) const` and its non-const twin: inline
/// in group.hpp, emitted out of line only by transaction.o (sort_descriptor
/// calls the const one).
#[export_name = "_ZNK5realm5Group9get_tableENS_8TableKeyE"]
pub extern "C-unwind" fn group_get_table_const_export(group: &Group, key: u32) -> TableRef {
    group.table_ref(key) // Throws
}
#[export_name = "_ZN5realm5Group9get_tableENS_8TableKeyE"]
pub extern "C-unwind" fn group_get_table_export(group: &Group, key: u32) -> TableRef {
    group.table_ref(key) // Throws
}

// --- file format upgrade ---------------------------------------------------------

/// `void Transaction::upgrade_file_format(int target_file_format_version)`
///
/// # Safety
/// This must be a write transaction.
#[export_name = "_ZN5realm11Transaction19upgrade_file_formatEi"]
pub unsafe extern "C-unwind" fn upgrade_file_format(this: &Transaction, target: i32) {
    if fake_target_file_format() == Some(target) {
        // Testing, mockup scenario, not a real upgrade.
        return;
    }
    let group = &this.group;
    let current = group.file_format_version();
    let versions = [current, target].map(|version| Printable::int(version.into()));
    this.db().log(LEVEL_INFO, c"Upgrading from file format version %1 to %2", &versions); // Throws

    // Ensure a search index on every primary key column.
    if current < 22 {
        group.for_each_table_key(|key| {
            let table = group.attached_table(key); // Throws
            let col_key = table.primary_key_col();
            if col_key != COLKEY_NULL {
                do_add_search_index(table, col_key, INDEX_TYPE_GENERAL); // Throws
            }
        });
    }
    if current == 22 {
        // Asymmetric tables must be empty.
        group.for_each_table_key(|key| {
            let table = group.attached_table(key); // Throws
            if table.table_type() == TABLE_TYPE_ASYMMETRIC && table.clusters.len() > 0 {
                table_clear(table); // Throws
            }
        });
    }
    if (21..23).contains(&current) {
        // Upgrade Set and Dictionary columns.
        group.for_each_table_key(|key| migrate_sets_and_dictionaries(group.attached_table(key))); // Throws
    }
    if current < 24 {
        group.for_each_table_key(|key| {
            let table = group.attached_table(key); // Throws
            // rewrite sets to use the new string/binary order
            migrate_set_orderings(table); // Throws
            migrate_col_keys(table); // Throws
        });
    }
}

// --- cow_outliers ------------------------------------------------------------------

/// The `NodeTree` local class: copy-on-write every node that lies (partly)
/// above `evac_limit`, until `work_limit` bytes / entries have been spent.
struct NodeTree {
    evac_limit: usize,
    work_limit: i64,
}

impl NodeTree {
    /// `trv(current_node, level, progress)`: `progress[level]` is the index where to continue in this node.
    /// Returns false if there is work left.
    ///
    /// # Safety
    /// `current` must be attached to a node of the group, and the group must be in a write transaction.
    unsafe fn traverse(&mut self, current: &ArrayCell, level: usize, progress: &mut StdVec<usize>) -> bool {
        if self.work_limit < 0 {
            return false;
        }
        // SAFETY: same contract.
        let has_refs = unsafe {
            let array = current.as_ptr();
            if array.is_read_only() {
                let byte_size = crate::array::get_byte_size(array.0);
                if array.r#ref() + byte_size > self.evac_limit {
                    array.copy_on_write(); // Throws
                    self.work_limit -= byte_size as i64;
                }
            }
            array.has_refs()
        };
        if has_refs {
            let len = current.len();
            self.work_limit -= len as i64;
            if progress.len() == level {
                progress.push(0); // Throws
            }
            while let Some(&ndx) = progress.as_slice().get(level).filter(|&&ndx| ndx < len) {
                let value = current.get(ndx);
                if value != 0 && value & 1 == 0 {
                    let child = LocalArray::with_parent(current, ndx);
                    // SAFETY: the parent has the ref of a node there.
                    unsafe {
                        child.as_ptr().init_from_parent();
                        if !self.traverse(&child, level + 1, progress) {
                            return false;
                        }
                    }
                }
                progress.as_mut_slice()[level] += 1;
            }
            progress.truncate(level);
        }
        true
    }
}

const TABLE_NAMES_NDX: usize = 0;
const TABLE_REFS_NDX: usize = 1;

/// `void Transaction::cow_outliers(std::vector<size_t>& progress, size_t evac_limit, size_t work_limit)`
///
/// # Safety
/// This must be a write transaction, and `progress` empty or from the last call.
#[export_name = "_ZN5realm11Transaction12cow_outliersERSt6vectorImSaImEEmm"]
pub unsafe extern "C-unwind" fn cow_outliers(
    this: &Transaction,
    progress: &mut StdVec<usize>,
    evac_limit: usize,
    work_limit: usize,
) {
    let group = &this.group;
    let mut node_tree = NodeTree { evac_limit, work_limit: work_limit as i64 };
    if progress.is_empty() {
        progress.push(TABLE_NAMES_NDX); // Throws
    }
    for (ndx, array, next) in [
        (TABLE_NAMES_NDX, group.table_names(), TABLE_REFS_NDX),
        (TABLE_REFS_NDX, group.tables(), L::Group_s_hist_ref_ndx),
    ] {
        if progress.as_slice()[0] == ndx {
            // SAFETY: same contract.
            if !unsafe { node_tree.traverse(array, 1, progress) } {
                return;
            }
            *progress.as_mut_slice().last_mut().expect("the first number is still there") = next;
        }
    }
    let top = group.top();
    if progress.as_slice()[0] == L::Group_s_hist_ref_ndx && top.get(L::Group_s_hist_ref_ndx) != 0 {
        let history = LocalArray::with_parent(top, L::Group_s_hist_ref_ndx);
        // SAFETY: same contract. The top array has the ref of the history there.
        unsafe {
            history.as_ptr().init_from_parent();
            if !node_tree.traverse(&history, 1, progress) {
                return;
            }
        }
    }
    progress.clear();
}
