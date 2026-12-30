//! The asynchronous functions of `DB`, its constructor and the `DB::create*` factories.

use super::commit_helper::AsyncCommitHelper;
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

/// `void DB::async_end_write()`
///
/// # Safety
/// The helper thread or this one must have the write lock.
pub unsafe fn db_async_end_write(this: &Db) {
    this.async_helper().end_write() // Throws
}

/// `void DB::async_sync_to_disk(util::UniqueFunction<void()> fn)`: calls `f` on the helper thread, which must
/// have the write lock.
pub fn db_async_sync_to_disk(this: &Db, f: &mut UniqueFunction) {
    this.async_helper().sync_to_disk(f.take()) // Throws
}

// --- async_request_write_mutex ----------------------------------------------------

/// `void DB::async_request_write_mutex(TransactionRef& tr, util::UniqueFunction<void()>&& when_acquired)`
///
/// # Safety
/// `transaction` must have a `Transaction` of this database.
pub unsafe fn db_async_request_write_mutex(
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
// DB::DB and DB::create
// ---------------------------------------------------------------------------

/// `DB::DB(Private, const DBOptions& options)`
///
/// # Safety
/// `this` must be writable. The object must stay in place.
pub unsafe fn db_c2(this: *mut Db, options: &DbOptions) {
    // SAFETY: same contract. The members are written one by one, because some of them must stay in place.
    unsafe {
        (&raw mut (*this).weak_this).write(MemberCell::new(WeakPtr::null()));
        (&raw mut (*this).mutex).write(Mutex::new());
        (&raw mut (*this).transaction_count).write(Cell::new(0));
        SlabAlloc::construct(&raw mut (*this).alloc); // Throws
        (&raw mut (*this).history).write(OnceCell::new());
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
        (&raw mut (*this).logger).write(MemberCell::new(None));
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
pub unsafe fn db_c1(this: *mut Db, options: &DbOptions) {
    // SAFETY: same contract.
    unsafe { db_c2(this, options) } // Throws
}

/// Exports the members of the control block of `std::make_shared<$T>`, and makes its vtable. `$name`
/// is the mangled name of the class, and `$dispose` destroys the object.
macro_rules! in_place_block {
    ($vtable:ident, $T:ty, $name:literal, $dispose:expr) => {
        #[export_name = concat!("_ZTV", $name)]
        pub static $vtable: [Slot; 7] = {
            extern "C" {
                #[link_name = "_ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE"]
                static SP_COUNTED_BASE_TI: [u8; 0];
            }
            const NAME: &str = concat!($name, "\0");
            #[export_name = concat!("_ZTS", $name)]
            static TS: [u8; NAME.len()] = name_bytes(NAME);
            #[export_name = concat!("_ZTI", $name)]
            static TI: [Slot; 3] = si_class_type_info(&TS, (&raw const SP_COUNTED_BASE_TI).cast());

            #[export_name = concat!("_ZN", $name, "D2Ev")]
            extern "C" fn d2(_this: *mut u8) {}
            #[export_name = concat!("_ZN", $name, "D1Ev")]
            extern "C" fn d1(_this: *mut u8) {}
            #[export_name = concat!("_ZN", $name, "D0Ev")]
            unsafe extern "C" fn d0(this: *mut crate::shared_ptr::InPlaceBlock<$T>) {
                // SAFETY: C++ deletes the block once.
                unsafe { crate::shared_ptr::InPlaceBlock::free(this) }
            }
            #[export_name = concat!("_ZN", $name, "10_M_disposeEv")]
            unsafe extern "C-unwind" fn dispose(this: *mut crate::shared_ptr::InPlaceBlock<$T>) {
                // SAFETY: the last reference to the object is gone.
                unsafe { $dispose(crate::shared_ptr::InPlaceBlock::object(this)) }
            }
            #[export_name = concat!("_ZN", $name, "10_M_destroyEv")]
            unsafe extern "C" fn destroy(this: *mut crate::shared_ptr::InPlaceBlock<$T>) {
                // SAFETY: the last reference to the block is gone.
                unsafe { crate::shared_ptr::InPlaceBlock::free(this) }
            }
            #[export_name = concat!("_ZN", $name, "14_M_get_deleterERKSt9type_info")]
            extern "C" fn get_deleter(_this: *mut u8, _type_info: *const u8) -> *mut $T {
                core::ptr::null_mut() // nothing asks for it
            }
            [
                Slot::new(core::ptr::null()),
                Slot::new(TI.as_ptr().cast()),
                Slot::new(d1 as *const u8),
                Slot::new(d0 as *const u8),
                Slot::new(dispose as *const u8),
                Slot::new(destroy as *const u8),
                Slot::new(get_deleter as *const u8),
            ]
        };
    };
}
in_place_block!(
    SP_DB_VTABLE,
    Db,
    "St23_Sp_counted_ptr_inplaceIN5realm2DBESaIvELN9__gnu_cxx12_Lock_policyE2EE",
    |db: *mut Db| open::db_d1(db)
);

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
            options.logger = Some(crate::logger::default_logger());
            if let Some(temp_dir) = temp_dir {
                options.temp_dir.assign(temp_dir); // Throws
            }
            let options = &*options;
            with_string(path, |file| {
                // SAFETY: the key has 64 bytes. The database keeps the new history.
                DbRef(create(options, |db| unsafe {
                    if is_immutable {
                        return open::db_open(db, file, options); // Throws
                    }
                    let history = db.history.get_or_init(|| Box::new(Replication::new()));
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
