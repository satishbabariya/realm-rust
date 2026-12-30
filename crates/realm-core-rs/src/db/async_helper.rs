//! The asynchronous functions of `DB`, its constructor and the `DB::create*` factories.

use super::commit_helper::AsyncCommitHelper;
use super::logger::{in_place_block, DbLogger};
use super::options::DbOptions;
use super::*;
use crate::abi::vtable::{name_bytes, si_class_type_info};
use crate::cxx::with_string;
use crate::shared_ptr::InPlaceBlock;
use crate::transaction::Transaction;
use crate::unique_function::UniqueFunction;

// ---------------------------------------------------------------------------
// DB::async_* entry points
// ---------------------------------------------------------------------------

impl Db {
    /// `*m_commit_helper`
    fn async_helper(&self) -> &AsyncCommitHelper {
        self.commit_helper().expect("the database has asynchronous writes")
    }
}

/// `void DB::async_begin_write(util::UniqueFunction<void()> fn)`: calls `f` when the helper thread has the
/// write lock.
#[export_name = "_ZN5realm2DB17async_begin_writeENS_4util14UniqueFunctionIFvvEEE"]
pub extern "C-unwind" fn db_async_begin_write(this: &Db, f: &mut UniqueFunction) {
    this.async_helper().begin_write(f.take()) // Throws
}

/// `void DB::async_end_write()`
///
/// # Safety
/// The helper thread or this one must have the write lock.
#[export_name = "_ZN5realm2DB15async_end_writeEv"]
pub unsafe extern "C-unwind" fn db_async_end_write(this: &Db) {
    this.async_helper().end_write() // Throws
}

/// `void DB::async_sync_to_disk(util::UniqueFunction<void()> fn)`: calls `f` on the helper thread, which must
/// have the write lock.
#[export_name = "_ZN5realm2DB18async_sync_to_diskENS_4util14UniqueFunctionIFvvEEE"]
pub extern "C-unwind" fn db_async_sync_to_disk(this: &Db, f: &mut UniqueFunction) {
    this.async_helper().sync_to_disk(f.take()) // Throws
}

// --- async_request_write_mutex ----------------------------------------------------

/// `void DB::async_request_write_mutex(TransactionRef& tr, util::UniqueFunction<void()>&& when_acquired)`
///
/// # Safety
/// `transaction` must have a `Transaction` of this database.
#[export_name = "_ZN5realm2DB25async_request_write_mutexERSt10shared_ptrINS_11TransactionEEONS_4util14UniqueFunctionIFvvEEE"]
pub unsafe extern "C-unwind" fn db_async_request_write_mutex(
    this: &Db,
    transaction: &SharedPtr,
    when_acquired: &mut UniqueFunction,
) {
    // SAFETY: same contract.
    unsafe { Transaction::from_ptr(transaction.get()) }.request_write_lock(); // Throws
    let (when_acquired, weak) = (when_acquired.take(), WeakPtr::new(transaction));
    let function = UniqueFunction::new(move || {
        if let Some(transaction) = weak.lock().filter(|transaction| !transaction.get().is_null()) {
            // SAFETY: the pointer keeps the transaction alive.
            let _lock = unsafe { Transaction::from_ptr(transaction.get()) }.got_write_lock(&when_acquired); // Throws

            // As in C++, the transaction is released while this has the mutex.
            drop(transaction);
        }
    }); // Throws
    this.async_helper().begin_write(function); // Throws
}

// ---------------------------------------------------------------------------
// The logger
// ---------------------------------------------------------------------------

/// `void DB::set_logger(const std::shared_ptr<util::Logger>& logger) noexcept`
///
/// # Safety
/// Nothing else may use the logger of the database during this.
#[export_name = "_ZN5realm2DB10set_loggerERKSt10shared_ptrINS_4util6LoggerEE"]
pub unsafe extern "C-unwind" fn db_set_logger(this: &Db, logger: &SharedPtr) {
    noexcept(|| {
        if !logger.get().is_null() {
            // SAFETY: same contract.
            unsafe { this.set_logger_part(logger) } // Throws
        }
    })
}

impl Db {
    /// `m_logger = std::make_shared<DBLogger>(logger, m_log_id);`
    ///
    /// # Safety
    /// As for [`db_set_logger`].
    pub(super) unsafe fn set_logger_part(&self, logger: &SharedPtr) {
        let logger = DbLogger::make_shared(logger, self.log_id); // Throws
        // SAFETY: same contract.
        drop(unsafe { self.logger.replace(logger) });
    }
}

// ---------------------------------------------------------------------------
// DB::DB and DB::create
// ---------------------------------------------------------------------------

/// `DB::DB(Private, const DBOptions& options)`
///
/// # Safety
/// `this` must be writable. The object must stay in place.
#[export_name = "_ZN5realm2DBC2ENS0_7PrivateERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_c2(this: *mut Db, options: &DbOptions) {
    // SAFETY: same contract. The members are written one by one, because some of them must stay in place.
    unsafe {
        (&raw mut (*this).weak_this).write(MemberCell::new(WeakPtr::null()));
        (&raw mut (*this).mutex).write(Mutex::new());
        (&raw mut (*this).transaction_count).write(Cell::new(0));
        SlabAlloc::construct(&raw mut (*this).alloc); // Throws
        (&raw mut (*this).history).write(Cell::new(null_mut()));
        (&raw mut (*this).version_manager).write(MemberCell::new(None));
        (&raw mut (*this).marker_observer).write(MemberCell::new(None));
        (&raw mut (*this).replication).write(Cell::new(core::ptr::null()));
        (&raw mut (*this).free_space).write(Cell::new(0));
        (&raw mut (*this).locked_space).write(Cell::new(0));
        (&raw mut (*this).used_space).write(Cell::new(0));
        (&raw mut (*this).local_locks_held).write(VecCell::new());
        (&raw mut (*this).evac_stage).write(AtomicI32::new(0));
        File::construct((&raw mut (*this).file).cast());
        (&raw mut (*this).file_map).write(MemberCell::new(MapBase::new()));
        (&raw mut (*this).in_memory_info).write(MemberCell::new(None));
        (&raw mut (*this).info).write(Cell::new(core::ptr::null()));
        (&raw mut (*this).wait_for_change_enabled).write(Cell::new(true));
        (&raw mut (*this).write_transaction_open).write(Cell::new(false));
        StdString::construct_from((&raw mut (*this).db_path).cast(), b"");
        (&raw mut (*this).file_format_version).write(Cell::new(0));
        (&raw mut (*this).writemutex).write(InterprocessMutex::new());
        (&raw mut (*this).fake_read_lock_if_immutable).write(MemberCell::new(None));
        (&raw mut (*this).controlmutex).write(InterprocessMutex::new());
        (&raw mut (*this).versionlist_mutex).write(InterprocessMutex::new());
        (&raw mut (*this).new_commit_available).write(InterprocessCondVar::new());
        (&raw mut (*this).pick_next_writer).write(InterprocessCondVar::new());
        (&raw mut (*this).upgrade_callback).write(UpgradeCallback::EMPTY);
        (&raw mut (*this).commit_helper).write(MemberCell::new(None));
        (&raw mut (*this).logger).write(MemberCell::new(SharedPtr::null()));
        (&raw mut (*this).commit_listeners).write(std::sync::Mutex::default());
        (&raw mut (*this)._unused).write([0; 4]);
        (&raw mut (*this).is_sync_agent).write(Cell::new(false));
        (&raw mut (*this).log_id).write((this.addr() >> 4) as u32 & 0xffff);

        let on_unwind = OnUnwind::new(this, |this| Db::destroy_members(this));
        (*this).upgrade_callback.clone_from(&options.upgrade_callback); // Throws
        if options.enable_async_writes {
            let helper = AsyncCommitHelper::new(&*this); // Throws
            drop((*this).commit_helper.replace(Some(helper)));
        }
        on_unwind.disarm();
    }
}
/// # Safety
/// As for [`db_c2`].
#[export_name = "_ZN5realm2DBC1ENS0_7PrivateERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_c1(this: *mut Db, options: &DbOptions) {
    // SAFETY: same contract.
    unsafe { db_c2(this, options) } // Throws
}

in_place_block!(
    SP_DB_VTABLE,
    Db,
    "St23_Sp_counted_ptr_inplaceIN5realm2DBESaIvELN9__gnu_cxx12_Lock_policyE2EE",
    |db: *mut Db| open::db_d1(db)
);
const _: () = assert!(size_of::<InPlaceBlock<Db>>() == 0x3d8);

/// `auto db = std::make_shared<DB>(Private(), options); open(*db); return db;`
fn create(options: &DbOptions, open: impl FnOnce(&Db)) -> SharedPtr {
    // SAFETY: this constructs the database, and the vtable is that of the control block. Nothing else has a
    // reference to `weak_this`.
    unsafe {
        let shared = InPlaceBlock::make_shared(SP_DB_VTABLE.as_ptr().cast(), |db| db_c1(db, options)); // Throws
        let db = Db::from_ptr(shared.get());
        if db.weak_this.get().is_expired() {
            drop(db.weak_this.replace(WeakPtr::new(&shared)));
        }
        open(db); // Throws
        shared
    }
}

/// How [`DbRef::open`] opens a database.
pub(crate) struct OpenSettings<'a> {
    /// Empty for a database that is only in memory.
    pub(crate) path: &'a [u8],
    pub(crate) encryption_key: Option<&'a [u8; 64]>,
    /// The file is only for the time that the database is in use.
    pub(crate) in_memory: bool,
    /// Nothing can write to the file. It must exist.
    pub(crate) is_immutable: bool,
    pub(crate) allow_file_format_upgrade: bool,
    /// The directory for named pipes, if there is a special one.
    pub(crate) temp_dir: Option<&'a [u8]>,
}

impl DbRef {
    /// Opens a database that has the default logger and asynchronous writes. Unless it is immutable, it has a history
    /// for notifications, and a missing file is made.
    pub(crate) fn open(settings: &OpenSettings) -> DbRef {
        let OpenSettings { path, encryption_key, in_memory, is_immutable, allow_file_format_upgrade, temp_dir } = *settings;
        DbOptions::with_new(|options| {
            options.enable_async_writes = true;
            options.durability = if in_memory { durability::MEM_ONLY } else { durability::FULL };
            options.is_immutable = is_immutable;
            options.no_create = is_immutable;
            options.allow_file_format_upgrade = allow_file_format_upgrade;
            options.encryption_key = encryption_key.map_or(core::ptr::null(), |key| key.as_ptr());
            // SAFETY: the function returns the pointer to the default logger, which only a test would replace now.
            options.logger = unsafe { (*crate::logger::default_logger()).clone() };
            if let Some(temp_dir) = temp_dir {
                options.temp_dir.assign(temp_dir); // Throws
            }
            let options = &*options;
            with_string(path, |file| {
                // SAFETY: the key has 64 bytes. The database is new, and takes over the new history.
                DbRef(create(options, |db| unsafe {
                    if is_immutable {
                        return open::db_open(db, file, options); // Throws
                    }
                    let mut history = null_mut();
                    crate::history::make_in_realm_history(&mut history); // Throws
                    let history = db.take_history(&mut history);
                    if path.is_empty() {
                        open::db_open_in_memory(db, history, options) // Throws
                    } else {
                        open::db_open_repl(db, history, file, options) // Throws
                    }
                }))
            })
        })
    }
}

impl TransactionRef {
    /// Asks for the write lock, for asynchronous writes. When the transaction has it, `when_acquired` is called on another
    /// thread, unless the transaction is gone.
    pub(crate) fn request_write_mutex(&self, mut when_acquired: UniqueFunction) {
        // SAFETY: the transaction belongs to the database.
        unsafe { db_async_request_write_mutex(self.db(), self.shared(), &mut when_acquired) } // Throws
    }
}

/// `DBRef DB::create(const std::string& file, const DBOptions& options)`
///
/// # Safety
/// `ret` must be writable. The encryption key in the options must be null or have 64 bytes.
#[export_name = "_ZN5realm2DB6createERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_create(
    ret: *mut SharedPtr,
    file: &StdString,
    options: &DbOptions,
) -> *mut SharedPtr {
    // SAFETY: same contract. The database is new.
    unsafe { ret.write(create(options, |db| open::db_open(db, file, options))) }; // Throws
    ret
}

/// `DBRef DB::create(Replication& repl, const std::string& file, const DBOptions& options)`
///
/// # Safety
/// As for [`db_create`]. `replication` must exist for longer than the database.
#[export_name = "_ZN5realm2DB6createERNS_11ReplicationERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_create_repl(
    ret: *mut SharedPtr,
    replication: &Replication,
    file: &StdString,
    options: &DbOptions,
) -> *mut SharedPtr {
    // SAFETY: same contract. The database is new.
    unsafe { ret.write(create(options, |db| open::db_open_repl(db, replication, file, options))) }; // Throws
    ret
}

impl Db {
    /// `m_history = std::move(replication)`. Returns the replication.
    ///
    /// # Safety
    /// `replication` must have a `Replication` from `new`. The database has none that is in use.
    unsafe fn take_history(&self, replication: &mut *mut u8) -> &Replication {
        // SAFETY: same contract.
        unsafe {
            self.set_history(core::mem::replace(replication, null_mut()));
            Replication::from_ptr(self.history.get()).expect("there is a replication")
        }
    }
}

/// `DBRef DB::create(std::unique_ptr<Replication> repl, const std::string& file, const DBOptions& options)`
///
/// # Safety
/// As for [`db_create`]. `replication` must have a `Replication`.
#[export_name = "_ZN5realm2DB6createESt10unique_ptrINS_11ReplicationESt14default_deleteIS2_EERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_create_unique_repl(
    ret: *mut SharedPtr,
    replication: &mut *mut u8,
    file: &StdString,
    options: &DbOptions,
) -> *mut SharedPtr {
    // SAFETY: same contract. The database is new.
    unsafe {
        ret.write(create(options, |db| {
            open::db_open_repl(db, db.take_history(replication), file, options) // Throws
        }))
    };
    ret
}

/// `DBRef DB::create(std::unique_ptr<Replication> repl, const DBOptions& options)`
///
/// # Safety
/// `ret` must be writable, and `replication` must have a `Replication`.
#[export_name = "_ZN5realm2DB6createESt10unique_ptrINS_11ReplicationESt14default_deleteIS2_EERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_create_in_memory_repl(
    ret: *mut SharedPtr,
    replication: &mut *mut u8,
    options: &DbOptions,
) -> *mut SharedPtr {
    // SAFETY: same contract. The database is new.
    unsafe {
        ret.write(create(options, |db| {
            open::db_open_in_memory(db, db.take_history(replication), options) // Throws
        }))
    };
    ret
}

/// `DBRef DB::create_in_memory(std::unique_ptr<Replication> repl, const std::string& in_memory_path, const DBOptions& options)`
///
/// # Safety
/// As for [`db_create_in_memory_repl`].
#[export_name = "_ZN5realm2DB16create_in_memoryESt10unique_ptrINS_11ReplicationESt14default_deleteIS2_EERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_create_in_memory(
    ret: *mut SharedPtr,
    replication: &mut *mut u8,
    in_memory_path: &StdString,
    options: &DbOptions,
) -> *mut SharedPtr {
    // SAFETY: same contract. The database is new.
    unsafe {
        ret.write(create(options, |db| {
            open::db_open_in_memory(db, db.take_history(replication), options); // Throws
            db.db_path.get_mut().copy_assign(in_memory_path); // Throws
        }))
    };
    ret
}

/// `DBRef DB::create(BinaryData buffer, bool take_ownership)`
///
/// # Safety
/// `ret` must be writable. The rest is as for `DB::open` with a buffer.
#[export_name = "_ZN5realm2DB6createENS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn db_create_buffer(
    ret: *mut SharedPtr,
    data: *const u8,
    size: usize,
    take_ownership: u32,
) -> *mut SharedPtr {
    let db = DbOptions::with_new(|options| {
        options.is_immutable = true;
        // SAFETY: same contract. The database is new.
        create(options, |db| unsafe { open::db_open_buffer(db, data, size, take_ownership) }) // Throws
    });
    // SAFETY: same contract.
    unsafe { ret.write(db) };
    ret
}
