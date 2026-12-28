//! `DB::SharedInfo` (the memory of the lock file), its `VersionList`, the two version managers
//! and `EncryptionMarkerObserver`.
//!
//! All of these are private to db.cpp. The layouts of `SharedInfo` and `VersionList` are those of
//! the lock file, which other processes also have in memory. The objects on the heap have the
//! sizes that db.cpp allocates. Only the marker observer has a vtable, because the encryption
//! calls it. The version managers are told apart by a [`Kind`] in the place of their vptr.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, UnsafeCell};
use core::marker::PhantomData;
use core::mem::offset_of;
use core::ops::Deref;
use core::ptr::{null, NonNull};
use core::sync::atomic::{compiler_fence, AtomicU32, AtomicU64, AtomicU8, Ordering};

use crate::abi::layout as L;
use crate::abi::vtable::Slot;
use crate::exceptions::throw_db_bad_version;
use crate::file::{get_size, prealloc, File, MapBase};
use crate::interprocess_condvar::{interprocess_condvar_init_shared_part, SharedCondVar};
use crate::libstdcxx::{CxxBox, Movable, VecCell};
use crate::mutex::{InterprocessMutex, Mutex, RobustMutex};
use crate::top_ref_map::TopRefMap;

// --- SharedInfo ---------------------------------------------------------------

/// `g_shared_info_version`
pub(super) const SHARED_INFO_VERSION: u16 = 14;

/// `DB::SharedInfo`. Fields that are not atomic are protected by the control mutex, or are not
/// changed after the constructor. More entries of the version list can follow.
#[repr(C)]
pub(super) struct SharedInfo {
    /// 1 when the other fields are initialized.
    pub(super) init_complete: AtomicU8,
    pub(super) size_of_mutex: u8,
    pub(super) size_of_condvar: u8,
    /// 1 while the version list changes for a commit. If a process ends then, no other can write.
    pub(super) commit_in_critical_phase: AtomicU8,
    pub(super) file_format_version: Cell<u8>,
    pub(super) history_type: i8,
    pub(super) shared_info_version: u16,
    pub(super) durability: u16,
    _free_write_slots: u16,
    pub(super) num_participants: Cell<u32>,
    pub(super) latest_version_number: Cell<u64>,
    pub(super) session_initiator_pid: Cell<u64>,
    pub(super) number_of_versions: AtomicU64,
    pub(super) sync_agent_present: Cell<u8>,
    _daemon_started: u8,
    _daemon_ready: u8,
    _filler_1: u8,
    pub(super) history_schema_version: u16,
    _filler_2: u16,
    pub(super) writemutex: RobustMutex,
    pub(super) controlmutex: RobustMutex,
    pub(super) versionlist_mutex: RobustMutex,
    room_to_write: SharedCondVar,
    work_to_do: SharedCondVar,
    daemon_becomes_ready: SharedCondVar,
    pub(super) new_commit_available: SharedCondVar,
    pub(super) pick_next_writer: SharedCondVar,
    pub(super) next_ticket: AtomicU32,
    pub(super) next_served: AtomicU32,
    /// The position of the page that is being written, plus one, or 0.
    writing_page_offset: AtomicU64,
    /// Changes twice for each written page.
    write_counter: AtomicU64,
    readers: Readers,
}

/// The number of entries that the version list has at first.
const INIT_READERS_SIZE: u32 = 32;

/// The members of `VersionList`.
#[repr(C)]
struct Readers {
    entries: Cell<u32>,
    allocating: AtomicU32,
    newest: AtomicU32,
    _padding: u32,
    /// The first entries.
    data: [Cell<ReadCount>; INIT_READERS_SIZE as usize],
}

const _: () = {
    assert!(size_of::<SharedInfo>() == 0x6c0);
    assert!(offset_of!(SharedInfo, size_of_mutex) == 1 && offset_of!(SharedInfo, size_of_condvar) == 2);
    assert!(offset_of!(SharedInfo, commit_in_critical_phase) == 3 && offset_of!(SharedInfo, file_format_version) == 4);
    assert!(offset_of!(SharedInfo, history_type) == 5 && offset_of!(SharedInfo, shared_info_version) == 6);
    assert!(offset_of!(SharedInfo, durability) == 8 && offset_of!(SharedInfo, num_participants) == 12);
    assert!(offset_of!(SharedInfo, latest_version_number) == 16);
    assert!(offset_of!(SharedInfo, session_initiator_pid) == 24 && offset_of!(SharedInfo, number_of_versions) == 32);
    assert!(offset_of!(SharedInfo, sync_agent_present) == 40 && offset_of!(SharedInfo, history_schema_version) == 44);
    assert!(offset_of!(SharedInfo, writemutex) == 0x30 && offset_of!(SharedInfo, controlmutex) == 0x58);
    assert!(offset_of!(SharedInfo, versionlist_mutex) == 0x80 && offset_of!(SharedInfo, room_to_write) == 0xa8);
    assert!(offset_of!(SharedInfo, work_to_do) == 0xd8 && offset_of!(SharedInfo, daemon_becomes_ready) == 0x108);
    assert!(offset_of!(SharedInfo, new_commit_available) == 0x138 && offset_of!(SharedInfo, pick_next_writer) == 0x168);
    assert!(offset_of!(SharedInfo, next_ticket) == 0x198 && offset_of!(SharedInfo, next_served) == 0x19c);
    assert!(offset_of!(SharedInfo, writing_page_offset) == 0x1a0 && offset_of!(SharedInfo, write_counter) == 0x1a8);
    assert!(offset_of!(SharedInfo, readers) == 0x1b0);
    assert!(offset_of!(Readers, entries) == 0 && offset_of!(Readers, allocating) == 4);
    assert!(offset_of!(Readers, newest) == 8 && offset_of!(Readers, data) == 16);
};

impl SharedInfo {
    /// `SharedInfo(durability, history_type, history_schema_version)`
    ///
    /// # Safety
    /// `this` must be writable, with nothing in use there. The object must stay in place.
    pub(super) unsafe fn construct(this: *mut Self, durability: u16, history_type: i8, history_schema_version: u16) {
        // SAFETY: same contract. All fields can be zero, and the mutexes and condition variables
        // are initialized before their use.
        unsafe {
            this.write_bytes(0, 1);
            (*this).size_of_mutex = size_of::<RobustMutex>() as u8;
            (*this).size_of_condvar = size_of::<SharedCondVar>() as u8;
            (*this).shared_info_version = SHARED_INFO_VERSION;
            RobustMutex::construct(&raw mut (*this).writemutex); // Throws
            RobustMutex::construct(&raw mut (*this).controlmutex); // Throws
            RobustMutex::construct(&raw mut (*this).versionlist_mutex); // Throws
            SharedCondVar::construct(&raw mut (*this).room_to_write); // Throws
            SharedCondVar::construct(&raw mut (*this).work_to_do); // Throws
            SharedCondVar::construct(&raw mut (*this).daemon_becomes_ready); // Throws
            SharedCondVar::construct(&raw mut (*this).new_commit_available); // Throws
            SharedCondVar::construct(&raw mut (*this).pick_next_writer); // Throws
            (*this).readers.newest = AtomicU32::new(NIL);
            VersionList::new(NonNull::new_unchecked(this), INIT_READERS_SIZE).reserve(INIT_READERS_SIZE);
            (*this).durability = durability;
            (*this).history_type = history_type;
            (*this).history_schema_version = history_schema_version;
            interprocess_condvar_init_shared_part((&raw mut (*this).new_commit_available).cast()); // Throws
            interprocess_condvar_init_shared_part((&raw mut (*this).pick_next_writer).cast()); // Throws
        }
    }

    /// `VersionList::init_versioning` of an object on the heap, which has only the first entries.
    pub(super) fn init_versioning(&self, top_ref: u64, file_size: u64, version: u64) {
        // SAFETY: the entries are part of the object.
        unsafe { VersionList::new(self.into(), INIT_READERS_SIZE) }.init_versioning(top_ref, file_size, version);
    }

    /// The number of bytes that the lock file has with `entries` in the version list.
    fn size_with(entries: u32) -> usize {
        let more = (entries as usize).wrapping_sub(INIT_READERS_SIZE as usize);
        size_of::<SharedInfo>().wrapping_add(size_of::<ReadCount>().wrapping_mul(more))
    }
}

/// `~SharedInfo()` of an object on the heap. One in the lock file is not destroyed.
impl Drop for SharedInfo {
    fn drop(&mut self) {
        self.pick_next_writer.destroy();
        self.new_commit_available.destroy();
        self.daemon_becomes_ready.destroy();
        self.work_to_do.destroy();
        self.room_to_write.destroy();
        self.versionlist_mutex.destroy();
        self.controlmutex.destroy();
        self.writemutex.destroy();
    }
}

/// `DB::SharedInfo::SharedInfo(Durability, HistoryType, int)`
///
/// # Safety
/// `this` must be writable for a `SharedInfo`, with nothing in use there.
#[export_name = "_ZN5realm2DB10SharedInfoC1ENS_9DBOptions10DurabilityENS_11Replication11HistoryTypeEi"]
pub unsafe extern "C-unwind" fn shared_info_c1(
    this: *mut u8,
    durability: i32,
    history_type: i32,
    history_schema_version: i32,
) {
    // SAFETY: same contract.
    unsafe {
        let version = history_schema_version as u16;
        SharedInfo::construct(this.cast(), durability as u16, history_type as i8, version); // Throws
    }
}

/// C2 (no virtual bases, so the same as C1).
///
/// # Safety
/// As for [`shared_info_c1`].
#[export_name = "_ZN5realm2DB10SharedInfoC2ENS_9DBOptions10DurabilityENS_11Replication11HistoryTypeEi"]
pub unsafe extern "C-unwind" fn shared_info_c2(
    this: *mut u8,
    durability: i32,
    history_type: i32,
    history_schema_version: i32,
) {
    // SAFETY: same contract.
    unsafe { shared_info_c1(this, durability, history_type, history_schema_version) } // Throws
}

// --- VersionList --------------------------------------------------------------

/// The index of no entry.
const NIL: u32 = u32::MAX;

/// `ReadLockInfo::Type`
#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockType {
    Frozen = 0,
    Live = 1,
    Full = 2,
}

impl LockType {
    pub(crate) fn from_cpp(value: i32) -> Self {
        match value {
            0 => LockType::Frozen,
            1 => LockType::Live,
            _ => LockType::Full,
        }
    }
}

/// `DB::ReadLockInfo`: a lock on a version, so that its part of the file is not used again.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ReadLockInfo {
    pub(crate) version: u64,
    /// The index in the version list.
    pub(crate) reader_idx: u64,
    pub(crate) top_ref: u64,
    pub(crate) file_size: u64,
    pub(crate) lock_type: LockType,
}
const _: () = {
    assert!(size_of::<ReadLockInfo>() == L::RLI_SIZE && offset_of!(ReadLockInfo, version) == L::RLI_m_version);
    assert!(offset_of!(ReadLockInfo, reader_idx) == L::RLI_m_reader_idx);
    assert!(offset_of!(ReadLockInfo, top_ref) == L::RLI_m_top_ref);
    assert!(offset_of!(ReadLockInfo, file_size) == L::RLI_m_file_size);
    assert!(offset_of!(ReadLockInfo, lock_type) == L::RLI_m_type);
};

impl ReadLockInfo {
    /// `ReadLockInfo()`: a lock on no version.
    pub(crate) const NONE: ReadLockInfo =
        ReadLockInfo { version: u64::MAX, reader_idx: 0, top_ref: 0, file_size: 0, lock_type: LockType::Live };
}

/// `ReadCount`: a version, and how many read locks of each type it has. In the lock file each
/// `DB` object counts as one.
#[repr(C)]
#[derive(Clone, Copy)]
struct ReadCount {
    /// 0 if the entry is free.
    version: u64,
    file_size: u64,
    top_ref: u64,
    live: u32,
    frozen: u32,
    full: u32,
}
const _: () = {
    assert!(size_of::<ReadCount>() == 40 && offset_of!(ReadCount, version) == 0);
    assert!(offset_of!(ReadCount, file_size) == 8 && offset_of!(ReadCount, top_ref) == 16);
    assert!(offset_of!(ReadCount, live) == 24 && offset_of!(ReadCount, frozen) == 28 && offset_of!(ReadCount, full) == 32);
};

impl ReadCount {
    const FREE: ReadCount = ReadCount { version: 0, file_size: 0, top_ref: 0, live: 0, frozen: 0, full: 0 };

    fn is_active(&self) -> bool {
        self.version != 0
    }

    fn deactivate(&mut self) {
        *self = ReadCount { file_size: self.file_size, top_ref: self.top_ref, ..Self::FREE };
    }

    /// The number of locks of a type.
    fn count(&mut self, lock_type: LockType) -> &mut u32 {
        match lock_type {
            LockType::Frozen => &mut self.frozen,
            LockType::Live => &mut self.live,
            LockType::Full => &mut self.full,
        }
    }

    /// Adds a lock.
    fn lock(&mut self, lock_type: LockType, reader_idx: u32) -> ReadLockInfo {
        let count = self.count(lock_type);
        *count = count.wrapping_add(1);
        ReadLockInfo {
            version: self.version,
            reader_idx: reader_idx.into(),
            top_ref: self.top_ref,
            file_size: self.file_size,
            lock_type,
        }
    }

    /// Removes a lock and returns how many of that type are left.
    fn unlock(&mut self, lock_type: LockType) -> u32 {
        let count = self.count(lock_type);
        *count = count.wrapping_sub(1);
        *count
    }
}

/// `VersionList`, the last member of [`SharedInfo`], with the entries that follow it. All but the
/// atomic members are protected by the version list mutex.
#[derive(Clone, Copy)]
struct VersionList<'a> {
    info: NonNull<SharedInfo>,
    /// The number of entries that are in memory. The list can have more after another process
    /// makes it longer.
    mapped: u32,
    lifetime: PhantomData<&'a SharedInfo>,
}

impl<'a> VersionList<'a> {
    /// # Safety
    /// `info` must be in memory with `mapped` entries for `'a`.
    unsafe fn new(info: NonNull<SharedInfo>, mapped: u32) -> Self {
        VersionList { info, mapped, lifetime: PhantomData }
    }

    fn head(self) -> &'a Readers {
        // SAFETY: `info` is in memory for `'a`, and other users change only cells and atomics.
        unsafe { &(*self.info.as_ptr()).readers }
    }

    fn entry(self, index: u32) -> &'a Cell<ReadCount> {
        assert!(index < self.mapped, "the version is in a part of the lock file that is not mapped");
        // SAFETY: the entry is in memory. The pointer comes from one to all of the entries.
        unsafe { &*(&raw const (*self.info.as_ptr()).readers.data).cast::<Cell<ReadCount>>().add(index as usize) }
    }

    /// The entries, for a caller that has mapped all of them.
    fn entries(self) -> impl Iterator<Item = &'a Cell<ReadCount>> {
        (0..self.head().entries.get()).map(move |index| self.entry(index))
    }

    /// `reserve(size)`
    fn reserve(self, size: u32) {
        let old_size = self.head().entries.get();
        for index in old_size..size {
            let mut entry = self.entry(index).get();
            entry.deactivate();
            self.entry(index).set(entry);
        }
        if size > old_size {
            compiler_fence(Ordering::Release);
            self.head().entries.set(size);
        }
    }

    /// `try_allocate_entry(top, size, version)`: false if the list is full.
    fn try_allocate_entry(self, top_ref: u64, file_size: u64, version: u64) -> bool {
        let head = self.head();
        let mut index = head.allocating.load(Ordering::SeqCst);
        if index == head.newest.load(Ordering::SeqCst) {
            let Some(free) = self.entries().position(|entry| !entry.get().is_active()) else {
                return false;
            };
            index = free as u32;
            head.allocating.store(index, Ordering::SeqCst);
        }
        let entry = self.entry(index);
        entry.set(ReadCount { version, file_size, top_ref, ..entry.get() });
        head.newest.store(index, Ordering::SeqCst);
        true
    }

    /// `init_versioning(top_ref, file_size, initial_version)`
    fn init_versioning(self, top_ref: u64, file_size: u64, version: u64) {
        let head = self.head();
        head.newest.store(NIL, Ordering::SeqCst);
        head.allocating.store(0, Ordering::SeqCst);
        let size = head.entries.replace(0);
        self.reserve(size);
        self.try_allocate_entry(top_ref, file_size, version);
    }

    /// `purge_versions(..)`: frees the entries of versions that nothing can read, and adds the
    /// other ones to `top_refs`.
    ///
    /// # Safety
    /// `top_refs` must be constructed.
    unsafe fn purge_versions(self, top_refs: *mut TopRefMap) -> CleanedVersions {
        let head = self.head();
        // An entry that a dead process was about to use is free.
        let allocating = head.allocating.load(Ordering::SeqCst);
        if allocating != head.newest.load(Ordering::SeqCst) {
            let entry = self.entry(allocating);
            let mut count = entry.get();
            count.deactivate();
            entry.set(count);
        }
        let active = || self.entries().filter(|entry| entry.get().is_active());
        let oldest_full =
            active().map(Cell::get).filter(|r| r.full != 0).map(|r| r.version).min().unwrap_or(u64::MAX);

        let mut oldest_live = u64::MAX;
        for r in active().map(Cell::get) {
            if r.frozen != 0 || r.live != 0 || r.version >= oldest_full {
                // SAFETY: same contract.
                unsafe { TopRefMap::add_version(top_refs, r.version, r.top_ref, r.file_size) } // Throws
            }
            if r.live != 0 || r.version >= oldest_full {
                oldest_live = oldest_live.min(r.version);
            }
        }
        // SAFETY: same contract.
        let oldest = unsafe { &*top_refs }.oldest_version();
        let mut any_new_unreachables = false;
        for entry in active() {
            let r = entry.get();
            if r.frozen == 0 && r.live == 0 && r.version < oldest_full {
                any_new_unreachables |= r.version > oldest;
                entry.set(ReadCount { file_size: u64::MAX, top_ref: u64::MAX, ..ReadCount::FREE });
            }
        }
        CleanedVersions { oldest_live, any_new_unreachables }
    }
}

/// The result of `cleanup_versions`.
pub(super) struct CleanedVersions {
    /// The oldest version with a lock that is not for a frozen transaction.
    pub(super) oldest_live: u64,
    /// If a version that is not the oldest one was freed.
    pub(super) any_new_unreachables: bool,
}

// --- VersionManager ---------------------------------------------------------------

/// The class of a [`VersionManager`].
#[repr(u64)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    InMemory,
}

/// `VersionManager`: the version list, and a copy of the read locks of this `DB` object, so that
/// most of the locks need no lock of the file. An `InMemoryVersionManager` has no more members.
#[repr(C)]
pub(super) struct VersionManager {
    kind: Kind,
    /// The version list mutex of the `DB`.
    mutex: NonNull<InterprocessMutex>,
    local_readers_mutex: Mutex,
    /// Protected by `local_readers_mutex`.
    local_readers: VecCell<ReadCount>,
    info_mutex: Mutex,
    /// The number of entries of the version list that are in memory. Protected by `info_mutex`.
    local_max_entry: Cell<u32>,
    /// Protected by `info_mutex`.
    info: Cell<NonNull<SharedInfo>>,
}

/// `FileVersionManager`: has its own map of the lock file, which grows with the version list.
#[repr(C)]
struct FileVersionManager {
    base: VersionManager,
    file: NonNull<File>,
    /// Protected by `info_mutex`.
    reader_map: UnsafeCell<MapBase>,
}

const _: () = {
    assert!(size_of::<VersionManager>() == 0x88 && offset_of!(VersionManager, mutex) == 8);
    assert!(offset_of!(VersionManager, local_readers_mutex) == 16 && offset_of!(VersionManager, local_readers) == 56);
    assert!(offset_of!(VersionManager, info_mutex) == 80 && offset_of!(VersionManager, local_max_entry) == 120);
    assert!(offset_of!(VersionManager, info) == 128);
    assert!(size_of::<FileVersionManager>() == 0xc0 && offset_of!(FileVersionManager, base) == 0);
    assert!(offset_of!(FileVersionManager, file) == 0x88 && offset_of!(FileVersionManager, reader_map) == 0x90);
};
// SAFETY: no field points into the object.
unsafe impl Movable for VersionManager {}
// SAFETY: as above.
unsafe impl Movable for FileVersionManager {}

impl VersionManager {
    fn new(kind: Kind, mutex: &InterprocessMutex, info: NonNull<SharedInfo>, entries: u32) -> Self {
        VersionManager {
            kind,
            mutex: mutex.into(),
            local_readers_mutex: Mutex::new(),
            local_readers: VecCell::new(),
            info_mutex: Mutex::new(),
            local_max_entry: Cell::new(entries),
            info: Cell::new(info),
        }
    }

    fn mutex(&self) -> &InterprocessMutex {
        // SAFETY: the mutex is a member of the `DB`, which owns this.
        unsafe { self.mutex.as_ref() }
    }

    /// The caller must have `info_mutex`.
    fn versions(&self) -> VersionList<'_> {
        // SAFETY: the entries are in memory until the next change of the map. That needs
        // `info_mutex`, and the functions here get the list again after it.
        unsafe { VersionList::new(self.info.get(), self.local_max_entry.get()) }
    }

    /// The memory of the lock file. The caller must have `info_mutex`.
    fn info(&self) -> &SharedInfo {
        // SAFETY: as in `versions`.
        unsafe { self.info.get().as_ref() }
    }
}

impl Drop for VersionManager {
    fn drop(&mut self) {
        self.local_readers.free();
    }
}

impl FileVersionManager {
    /// Maps the lock file with `entries` in the version list, or its first `size` bytes. The caller
    /// must have `info_mutex`, or the only reference to this.
    fn remap(&self, size: usize) {
        // SAFETY: the `DB` owns the file and this. The caller has the lock for the map, and no
        // reference into the old map.
        let info = unsafe { (*self.reader_map.get()).remap(self.file.as_ref(), L::File_access_ReadWrite, size) }; // Throws
        self.base.info.set(NonNull::new(info.cast()).expect("a mapped file has an address"));
    }
}

/// `std::unique_ptr<VersionManager>`
#[repr(transparent)]
pub(super) struct VersionManagerBox(NonNull<VersionManager>);
const _: () = {
    assert!(size_of::<Option<VersionManagerBox>>() == 8 && size_of::<Option<CxxBox<SharedInfo>>>() == 8);
};

impl VersionManagerBox {
    fn from_file_manager(manager: CxxBox<FileVersionManager>) -> Self {
        VersionManagerBox(NonNull::new(manager.into_raw().cast()).expect("a box is not null"))
    }

    /// `std::make_unique<FileVersionManager>(file, mutex)`
    ///
    /// # Safety
    /// `file` and `mutex` must stay in place for longer than this. `file` must be an open lock file
    /// that is initialized, and `mutex` its version list mutex.
    pub(super) unsafe fn for_file(file: &File, mutex: &InterprocessMutex) -> Self {
        let manager = CxxBox::new(FileVersionManager {
            base: VersionManager::new(Kind::File, mutex, NonNull::dangling(), 0),
            file: file.into(),
            reader_map: UnsafeCell::new(MapBase::new()),
        }); // Throws
        let mut size = 0;
        let mut required_size = size_of::<SharedInfo>();
        while size < required_size {
            size = get_size(file) as usize; // Throws
            manager.remap(size); // Throws
            let _lock = mutex.lock(); // Throws
            let entries = manager.base.info().readers.entries.get();
            manager.base.local_max_entry.set(entries);
            required_size = SharedInfo::size_with(entries);
        }
        Self::from_file_manager(manager)
    }

    /// `std::make_unique<InMemoryVersionManager>(info, mutex)`
    ///
    /// # Safety
    /// `info` and `mutex` must stay in place for longer than this. `mutex` must be the version list
    /// mutex.
    pub(super) unsafe fn in_memory(info: &SharedInfo, mutex: &InterprocessMutex) -> Self {
        let manager = VersionManager::new(Kind::InMemory, mutex, info.into(), info.readers.entries.get());
        let manager = CxxBox::new(manager); // Throws
        VersionManagerBox(NonNull::new(manager.into_raw()).expect("a box is not null"))
    }

    fn as_file(&self) -> Option<&FileVersionManager> {
        // SAFETY: the kind tells the class of the object.
        (self.kind == Kind::File).then(|| unsafe { self.0.cast().as_ref() })
    }

    /// `ensure_reader_mapping(required)`: maps all of the entries if the one at `required` is not in
    /// memory. The caller must have both locks of the version list.
    fn ensure_reader_mapping(&self, required: u32) {
        let Some(this) = self.as_file() else { return };
        if required < self.local_max_entry.get() {
            return;
        }
        let entries = self.versions().head().entries.get();
        if entries > self.local_max_entry.get() {
            this.remap(SharedInfo::size_with(entries)); // Throws
            self.local_max_entry.set(entries);
        }
    }

    /// `cleanup_versions(..)`: `VersionList::purge_versions`.
    ///
    /// # Safety
    /// `top_refs` must be constructed.
    pub(super) unsafe fn cleanup_versions(&self, top_refs: *mut TopRefMap) -> CleanedVersions {
        let _lock = self.mutex().lock(); // Throws
        let _info = self.info_mutex.lock(); // Throws
        self.ensure_reader_mapping(NIL); // Throws
        // SAFETY: same contract.
        unsafe { self.versions().purge_versions(top_refs) } // Throws
    }

    /// `get_version_id_of_latest_snapshot()`: the version and its index.
    pub(super) fn latest_snapshot(&self) -> (u64, u32) {
        {
            let _readers = self.local_readers_mutex.lock(); // Throws
            let _info = self.info_mutex.lock(); // Throws
            let index = self.versions().head().newest.load(Ordering::SeqCst);
            if let Some(reader) = self.local_readers.get(index as usize).filter(ReadCount::is_active) {
                return (reader.version, index);
            }
        }
        let _lock = self.mutex().lock(); // Throws
        let _info = self.info_mutex.lock(); // Throws
        let index = self.versions().head().newest.load(Ordering::SeqCst);
        self.ensure_reader_mapping(index); // Throws
        (self.versions().entry(index).get().version, index)
    }

    /// `release_read_lock(lock)`
    pub(super) fn release_read_lock(&self, lock: &ReadLockInfo) {
        {
            let _readers = self.local_readers_mutex.lock(); // Throws
            let ndx = lock.reader_idx as usize;
            let mut reader = self.local_readers.at(ndx);
            let left = reader.unlock(lock.lock_type);
            if reader.live == 0 && reader.full == 0 && reader.frozen == 0 {
                reader.version = 0;
            }
            self.local_readers.set(ndx, reader);
            if left > 0 {
                return;
            }
        }
        let _lock = self.mutex().lock(); // Throws
        let _info = self.info_mutex.lock(); // Throws
        let entry = self.versions().entry(lock.reader_idx as u32);
        let mut count = entry.get();
        count.unlock(lock.lock_type);
        entry.set(count);
    }

    /// `try_grab_local_read_lock`: adds a lock without the lock file, if this has one of the same
    /// type for the version.
    fn try_grab_local_read_lock(&self, lock_type: LockType, version: Option<(u64, u32)>) -> Option<ReadLockInfo> {
        let index = match version {
            Some((_, index)) => index,
            None => {
                let _info = self.info_mutex.lock(); // Throws
                self.versions().head().newest.load(Ordering::SeqCst)
            }
        };
        let _readers = self.local_readers_mutex.lock(); // Throws
        let mut reader = self.local_readers.get(index as usize)?;
        let is_other = version.is_some_and(|(version, _)| version != reader.version);
        if !reader.is_active() || is_other || *reader.count(lock_type) == 0 {
            return None;
        }
        let lock = reader.lock(lock_type, index);
        self.local_readers.set(index as usize, reader);
        Some(lock)
    }

    /// `grab_read_lock(type, version_id)`. The version and its index are `None` for the newest one.
    /// Throws `BadVersion` if nothing keeps the version.
    pub(super) fn grab_read_lock(&self, lock_type: LockType, version: Option<(u64, u32)>) -> ReadLockInfo {
        // Throws
        if let Some(lock) = self.try_grab_local_read_lock(lock_type, version) {
            return lock;
        }
        let lock = {
            let _lock = self.mutex().lock(); // Throws
            let _info = self.info_mutex.lock(); // Throws
            let newest = self.versions().head().newest.load(Ordering::SeqCst);
            let index = version.map_or(newest, |(_, index)| index);
            self.ensure_reader_mapping(index); // Throws
            let entry = self.versions().entry(index);
            let mut count = entry.get();
            if let Some((version, _)) = version {
                // A live lock also keeps the version for a frozen transaction.
                let is_kept = count.live != 0 || (lock_type == LockType::Frozen && count.frozen != 0);
                if version != count.version || (index != newest && !is_kept) {
                    throw_db_bad_version(version);
                }
            }
            let lock = count.lock(lock_type, index);
            entry.set(count);
            lock
        };
        let _readers = self.local_readers_mutex.lock(); // Throws
        let ndx = lock.reader_idx as usize;
        if ndx >= self.local_readers.len() {
            self.local_readers.resize(ndx + 1, ReadCount::FREE); // Throws
        }
        let mut reader = self.local_readers.at(ndx);
        if !reader.is_active() {
            reader = ReadCount {
                version: lock.version,
                file_size: lock.file_size,
                top_ref: lock.top_ref,
                ..ReadCount::FREE
            };
        }
        *reader.count(lock_type) = 1;
        self.local_readers.set(ndx, reader);
        lock
    }

    /// `init_versioning(top_ref, file_size, initial_version)`
    pub(super) fn init_versioning(&self, top_ref: u64, file_size: u64, version: u64) {
        let _lock = self.mutex().lock(); // Throws
        let _info = self.info_mutex.lock(); // Throws
        self.versions().init_versioning(top_ref, file_size, version);
    }

    /// `add_version(new_top_ref, new_file_size, new_version)`
    pub(super) fn add_version(&self, top_ref: u64, file_size: u64, version: u64) {
        let _lock = self.mutex().lock(); // Throws
        let _info = self.info_mutex.lock(); // Throws
        self.ensure_reader_mapping(NIL); // Throws
        if self.versions().try_allocate_entry(top_ref, file_size, version) {
            return;
        }
        // expand_version_list(). C++ writes behind the object if there is no file.
        let this = self.as_file().expect("the version list of a database without a file is full");
        let entries = self.versions().head().entries.get().wrapping_add(32);
        let size = SharedInfo::size_with(entries);
        // SAFETY: the `DB` owns the file and this.
        prealloc(unsafe { this.file.as_ref() }, size as i64); // Throws
        this.remap(size); // Throws
        self.local_max_entry.set(entries);
        self.versions().reserve(entries);
        self.versions().try_allocate_entry(top_ref, file_size, version);
    }
}

impl Deref for VersionManagerBox {
    type Target = VersionManager;
    fn deref(&self) -> &VersionManager {
        // SAFETY: this owns a constructed object.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for VersionManagerBox {
    fn drop(&mut self) {
        // SAFETY: the kind tells the class with which the object was allocated. This owns it, and is
        // not used again.
        unsafe {
            match self.kind {
                Kind::File => drop(CxxBox::from_raw(self.0.as_ptr().cast::<FileVersionManager>())),
                Kind::InMemory => drop(CxxBox::from_raw(self.0.as_ptr())),
            }
        }
    }
}

// --- EncryptionMarkerObserver ------------------------------------------------------

/// `EncryptionMarkerObserver`, a `WriteMarker` and a `WriteObserver`: tells other processes which
/// page this one writes, and if they write.
#[repr(C)]
pub(super) struct EncryptionMarkerObserver {
    marker_vptr: *const u8,
    observer_vptr: *const u8,
    version_manager: NonNull<VersionManager>,
    last_seen_count: Cell<u64>,
    calls_since_last_writer_observed: Cell<usize>,
}
const _: () = {
    assert!(size_of::<EncryptionMarkerObserver>() == 0x28);
    assert!(offset_of!(EncryptionMarkerObserver, observer_vptr) == OBSERVER_OFFSET);
};
// SAFETY: no field points into the object.
unsafe impl Movable for EncryptionMarkerObserver {}

/// Where the `WriteObserver` is.
const OBSERVER_OFFSET: usize = 8;

/// The two parts of the vtable: `WriteMarker` with `mark` and `unmark`, then `WriteObserver` with
/// `no_concurrent_writer_seen`. The destructors are not virtual, and nothing needs the typeinfo.
static MARKER_OBSERVER_VTABLE: [Slot; 7] = [
    Slot::new(null()),
    Slot::new(null()),
    Slot::new(mark as *const u8),
    Slot::new(unmark as *const u8),
    Slot::new(core::ptr::without_provenance(OBSERVER_OFFSET.wrapping_neg())),
    Slot::new(null()),
    Slot::new(no_concurrent_writer_seen as *const u8),
];

impl EncryptionMarkerObserver {
    /// `std::make_unique<EncryptionMarkerObserver>(*version_manager)`
    ///
    /// # Safety
    /// The version manager must exist for as long as this is used.
    pub(super) unsafe fn new(version_manager: &VersionManagerBox) -> CxxBox<Self> {
        let vtable = MARKER_OBSERVER_VTABLE.as_ptr();
        CxxBox::new(EncryptionMarkerObserver {
            marker_vptr: vtable.wrapping_add(2).cast(),
            observer_vptr: vtable.wrapping_add(6).cast(),
            version_manager: version_manager.0,
            last_seen_count: Cell::new(0),
            calls_since_last_writer_observed: Cell::new(0),
        }) // Throws
    }

    /// The object as a C++ `WriteMarker*`.
    pub(super) fn as_write_marker(&self) -> *mut u8 {
        (&raw const *self).cast_mut().cast()
    }

    /// The object as a C++ `WriteObserver*`.
    pub(super) fn as_write_observer(&self) -> *mut u8 {
        (&raw const *self).cast_mut().cast::<u8>().wrapping_add(OBSERVER_OFFSET)
    }

    /// Runs `f` with the memory of the lock file.
    fn with_info<R>(&self, f: impl FnOnce(&SharedInfo) -> R) -> R {
        // SAFETY: `new` got a manager that still exists.
        let manager = unsafe { self.version_manager.as_ref() };
        let _info = manager.info_mutex.lock(); // Throws
        f(manager.info())
    }
}

/// `void mark(uint64_t pos) noexcept`
///
/// # Safety
/// `this` must be a constructed `EncryptionMarkerObserver`.
unsafe extern "C" fn mark(this: *const EncryptionMarkerObserver, pos: u64) {
    // SAFETY: same contract.
    unsafe { &*this }.with_info(|info| {
        info.writing_page_offset.store(pos.wrapping_add(1), Ordering::SeqCst);
        info.write_counter.fetch_add(1, Ordering::SeqCst);
    })
}

/// `void unmark() noexcept`
///
/// # Safety
/// As for [`mark`].
unsafe extern "C" fn unmark(this: *const EncryptionMarkerObserver) {
    // SAFETY: same contract.
    unsafe { &*this }.with_info(|info| {
        info.write_counter.fetch_add(1, Ordering::SeqCst);
        info.writing_page_offset.store(0, Ordering::SeqCst);
    })
}

/// `bool no_concurrent_writer_seen()`: true if there were no writes during the last five calls.
///
/// # Safety
/// `observer` must be the `WriteObserver` of a constructed `EncryptionMarkerObserver`.
unsafe extern "C" fn no_concurrent_writer_seen(observer: *const u8) -> bool {
    // SAFETY: same contract. The pointer comes from one to the whole object.
    let this = unsafe { &*observer.sub(OBSERVER_OFFSET).cast::<EncryptionMarkerObserver>() };
    let (count, is_marked) = this.with_info(|info| {
        let count = info.write_counter.load(Ordering::SeqCst);
        (count, info.writing_page_offset.load(Ordering::SeqCst) != 0)
    });
    if count != this.last_seen_count.replace(count) || is_marked {
        this.calls_since_last_writer_observed.set(0);
        return false;
    }
    let calls = this.calls_since_last_writer_observed.get() + 1;
    this.calls_since_last_writer_observed.set(calls);
    calls >= 5
}
