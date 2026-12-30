//! The asynchronous functions of `DB`, its constructor and the `DB::create*` factories.

use super::commit_helper::AsyncCommitHelper;
use super::options::DbOptions;
use super::*;
use crate::cxx::with_string;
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

// ---------------------------------------------------------------------------
// DB::DB and DB::create
// ---------------------------------------------------------------------------

impl Db {
    /// `DB(Private(), DBOptions())`
    ///
    /// # Safety
    /// `this` must be writable. The object must stay in place.
    unsafe fn construct(this: *mut Self) {
        // SAFETY: same contract. The members are written one by one, because some of them must stay in place.
        unsafe {
            (&raw mut (*this).weak_this).write(OnceCell::new());
            (&raw mut (*this).mutex).write(Mutex::new());
            (&raw mut (*this).transaction_count).write(Cell::new(0));
            SlabAlloc::construct(&raw mut (*this).alloc); // Throws
            (&raw mut (*this).history).write(OnceCell::new());
            (&raw mut (*this).version_manager).write(MemberCell::new(None));
            (&raw mut (*this).write_monitor).write(MemberCell::new(None));
            (&raw mut (*this).replication).write(Cell::new(core::ptr::null()));
            (&raw mut (*this).free_space).write(Cell::new(0));
            (&raw mut (*this).locked_space).write(Cell::new(0));
            (&raw mut (*this).used_space).write(Cell::new(0));
            (&raw mut (*this).local_locks_held).write(VecCell::new());
            (&raw mut (*this).evac_stage).write(AtomicI32::new(0));
            (&raw mut (*this).file).write(MemberCell::new(File::new()));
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
            (&raw mut (*this).commit_helper).write(MemberCell::new(None));
            (&raw mut (*this).logger).write(MemberCell::new(None));
            (&raw mut (*this).commit_listeners).write(std::sync::Mutex::default());
            (&raw mut (*this).is_sync_agent).write(Cell::new(false));
            (&raw mut (*this).log_id).write((this.addr() >> 4) as u32 & 0xffff);
        }
    }
}

/// `auto db = std::make_shared<DB>(Private(), options); open(*db); return db;`
fn create(options: &DbOptions, open: impl FnOnce(&Db)) -> DbRef {
    let mut db = Arc::<Db>::new_uninit();
    // SAFETY: this constructs the database, which stays in place.
    let mut db = unsafe {
        Db::construct(Arc::get_mut(&mut db).expect("there is one reference").as_mut_ptr()); // Throws
        db.assume_init()
    };
    let this = Arc::get_mut(&mut db).expect("there is one reference");
    if options.enable_async_writes {
        // SAFETY: the member has no value yet.
        unsafe { this.commit_helper.replace(Some(AsyncCommitHelper::new(this))) }; // Throws
    }
    _ = db.weak_this.set(Arc::downgrade(&db));
    open(&db); // Throws
    DbRef(db)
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
                create(options, |db| unsafe {
                    if is_immutable {
                        return open::db_open(db, file, options); // Throws
                    }
                    let history = db.history.get_or_init(|| Box::new(Replication::new()));
                    if path.is_empty() {
                        open::db_open_in_memory(db, history, options) // Throws
                    } else {
                        open::db_open_repl(db, history, file, options) // Throws
                    }
                })
            })
        })
    }
}

impl TransactionRef {
    /// `DB::async_request_write_mutex`: asks for the write lock, for asynchronous writes. When the transaction has it,
    /// `when_acquired` is called on another thread, unless the transaction is gone.
    pub(crate) fn request_write_mutex(&self, when_acquired: UniqueFunction) {
        self.request_write_lock(); // Throws
        let weak = self.downgrade();
        let function = UniqueFunction::new(move || {
            if let Some(transaction) = weak.upgrade() {
                // SAFETY: the thread that asked has a reference too, and locks the mutex before it gives that up.
                let _lock = unsafe { &*Arc::as_ptr(&transaction) }.got_write_lock(&when_acquired); // Throws

                // As in C++, the transaction is released while this has the mutex, so this thread never closes it.
                drop(transaction);
            }
        }); // Throws
        self.db().async_helper().begin_write(function); // Throws
    }
}
