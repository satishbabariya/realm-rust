//! The asynchronous functions of `DB`, its constructor and the `DB::create*` factories.

use super::commit_helper::AsyncCommitHelper;
use super::options::DbOptions;
use super::*;
use crate::error::Error;
use crate::unique_function::UniqueFunction;

// ---------------------------------------------------------------------------
// DB::async_* entry points
// ---------------------------------------------------------------------------

impl Db {
    /// `*m_commit_helper`
    fn async_helper(&self) -> Arc<AsyncCommitHelper> {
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
    /// `DB(Private(), DBOptions())`: a database that is not open.
    fn new(weak_this: &Weak<Db>, path: &[u8], history: Option<Replication>) -> Self {
        Db {
            log_id: (weak_this.as_ptr().addr() >> 4) as u32 & 0xffff,
            is_sync_agent: Cell::new(false),
            commit_listeners: Default::default(),
            logger: OnceCell::new(),
            commit_helper: SharedCell::new(None),
            fake_read_lock_if_immutable: Cell::new(None),
            file_format_version: Cell::new(0),
            path: path.to_vec(),
            write_transaction_open: Cell::new(false),
            session: SharedCell::new(None),
            evac_stage: AtomicI32::new(0),
            own_version: AtomicU64::new(0),
            local_locks_held: VecCell::new(),
            used_space: Cell::new(0),
            locked_space: Cell::new(0),
            free_space: Cell::new(0),
            write_monitor: SharedCell::new(None),
            version_manager: SharedCell::new(None),
            history: history.map(Box::new),
            alloc: SlabAlloc::new(),
            transaction_count: Cell::new(0),
            mutex: Mutex::new(),
            weak_this: weak_this.clone(),
        }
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
    pub(crate) fn open(settings: &OpenSettings) -> Result<DbRef, Error> {
        let OpenSettings { path, encryption_key, in_memory, is_immutable, allow_file_format_upgrade, temp_dir } = *settings;
        let mut options = DbOptions::new();
        options.enable_async_writes = true;
        options.durability = if in_memory { durability::MEM_ONLY } else { durability::FULL };
        options.is_immutable = is_immutable;
        options.no_create = is_immutable;
        options.allow_file_format_upgrade = allow_file_format_upgrade;
        options.encryption_key = encryption_key;
        options.logger = Some(crate::logger::default_logger());
        if let Some(temp_dir) = temp_dir {
            options.temp_dir = temp_dir.to_vec();
        }
        let history = (!is_immutable).then(Replication::new);
        let db = DbRef(Arc::new_cyclic(|weak_this| Db::new(weak_this, path, history)));
        if options.enable_async_writes {
            // SAFETY: the helper ends when the database does.
            db.commit_helper.set(Some(unsafe { AsyncCommitHelper::new(&db) }));
        }
        if let Some(history) = db.replication() {
            history.initialize(&db); // Throws
        }
        // SAFETY: nothing else has the database yet.
        unsafe {
            if path.is_empty() && !is_immutable {
                open::db_open_in_memory(&db, &options)?;
            } else {
                open::db_open(&db, &options)?;
            }
        }
        Ok(db)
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
