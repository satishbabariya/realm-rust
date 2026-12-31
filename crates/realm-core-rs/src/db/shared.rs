//! `DB::SharedInfo` (the memory of the lock file), its `VersionList`, the two version managers
//! and `WriteMonitor`.
//!
//! All of these are private to db.cpp. The layouts of `SharedInfo` and `VersionList` are those of
//! the lock file, which other processes also have in memory.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::error::OrThrow;
use crate::file::Access;
use crate::throw::throw_db_bad_version;
use core::cell::{Cell, UnsafeCell};
use core::marker::PhantomData;
use core::mem::offset_of;
use core::ptr::NonNull;
use core::sync::atomic::{compiler_fence, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use crate::file::{get_size, prealloc, File, MapBase};
use crate::interprocess_condvar::{interprocess_condvar_init_shared_part, SharedCondVar};
use crate::mutex::{InterprocessMutex, Mutex, RobustMutex};
use crate::top_ref_map::TopRefMap;
use crate::vec_cell::VecCell;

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

/// The mutexes have another size on other processors.
#[cfg(target_arch = "x86_64")]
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

    /// Waits until the turn of the writers is not `served` anymore, at most for some milliseconds or `timeout`. The caller must
    /// not have the write lock.
    ///
    /// C++ waits for the condition variable `pick_next_writer`. But one in shared memory has a lock inside, and a process that is
    /// killed at the wrong moment keeps that. Then nobody could write until all processes have closed the file. This waits
    /// for the number itself, which needs no lock.
    pub(super) fn wait_for_next_turn(&self, served: u32, timeout: Duration) {
        // A process with the C++ code changes the number, but does not wake this thread.
        let timeout = timeout.min(Duration::from_millis(5));
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let timeout = libc::timespec { tv_sec: 0, tv_nsec: timeout.subsec_nanos() as _ };
            // SAFETY: the number is in memory, and the kernel only reads it. It does not matter why this returns.
            unsafe { libc::syscall(libc::SYS_futex, self.next_served.as_ptr(), libc::FUTEX_WAIT, served, &raw const timeout) };
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = served;
            std::thread::sleep(timeout);
        }
    }

    /// Wakes the threads in `wait_for_next_turn`, also those of other processes.
    pub(super) fn wake_waiting_writers(&self) {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        // SAFETY: the kernel only uses the address of the number.
        unsafe {
            libc::syscall(libc::SYS_futex, self.next_served.as_ptr(), libc::FUTEX_WAKE, i32::MAX)
        };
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

// --- VersionList --------------------------------------------------------------

/// The index of no entry.
const NIL: u32 = u32::MAX;

/// `ReadLockInfo::Type`
#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockType {
    Frozen = 0,
    Live = 1,
}

/// `DB::ReadLockInfo`: a lock on a version, so that its part of the file is not used again.
#[derive(Clone, Copy)]
pub(crate) struct ReadLockInfo {
    pub(crate) version: u64,
    /// The index in the version list.
    pub(crate) reader_idx: u64,
    pub(crate) top_ref: u64,
    pub(crate) file_size: u64,
    pub(crate) lock_type: LockType,
}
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
    fn purge_versions(self, top_refs: &mut TopRefMap) -> CleanedVersions {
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
                top_refs.add_version(r.version, r.top_ref, r.file_size); // Throws
            }
            if r.live != 0 || r.version >= oldest_full {
                oldest_live = oldest_live.min(r.version);
            }
        }
        let oldest = top_refs.oldest_version();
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

/// `VersionManager`: the version list, and a copy of the read locks of this `DB` object, so that
/// most of the locks need no lock of the file.
pub(super) struct VersionManager {
    /// `None` for a database in memory.
    file_map: Option<LockFileMap>,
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

/// What a `FileVersionManager` has: its own map of the lock file, which grows with the version list.
struct LockFileMap {
    file: NonNull<File>,
    /// Protected by `info_mutex`.
    map: UnsafeCell<MapBase>,
}

impl VersionManager {
    fn new(file_map: Option<LockFileMap>, mutex: &InterprocessMutex, info: NonNull<SharedInfo>, entries: u32) -> Self {
        VersionManager {
            file_map,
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

impl LockFileMap {
    /// Maps the lock file with `entries` in the version list, or its first `size` bytes. The caller
    /// must have `info_mutex`, or the only reference to this.
    fn remap(&self, size: usize) -> NonNull<SharedInfo> {
        // SAFETY: the `DB` owns the file and this. The caller has the lock for the map, and no
        // reference into the old map.
        let info = unsafe { (*self.map.get()).remap(self.file.as_ref(), Access::ReadWrite, size) }.or_throw();
        NonNull::new(info.cast()).expect("a mapped file has an address")
    }
}

impl VersionManager {
    /// `std::make_unique<FileVersionManager>(file, mutex)`
    ///
    /// # Safety
    /// `file` and `mutex` must stay in place for longer than this. `file` must be an open lock file
    /// that is initialized, and `mutex` its version list mutex.
    pub(super) unsafe fn for_file(file: &File, mutex: &InterprocessMutex) -> Arc<Self> {
        let file_map = LockFileMap { file: file.into(), map: UnsafeCell::new(MapBase::new()) };
        let manager = VersionManager::new(Some(file_map), mutex, NonNull::dangling(), 0);
        let mut size = 0;
        let mut required_size = size_of::<SharedInfo>();
        while size < required_size {
            size = get_size(file).or_throw() as usize;
            manager.remap(size); // Throws
            let _lock = mutex.lock(); // Throws
            let entries = manager.info().readers.entries.get();
            manager.local_max_entry.set(entries);
            required_size = SharedInfo::size_with(entries);
        }
        Arc::new(manager)
    }

    /// `std::make_unique<InMemoryVersionManager>(info, mutex)`
    ///
    /// # Safety
    /// `info` and `mutex` must stay in place for longer than this. `mutex` must be the version list
    /// mutex.
    pub(super) unsafe fn in_memory(info: &SharedInfo, mutex: &InterprocessMutex) -> Arc<Self> {
        Arc::new(VersionManager::new(None, mutex, info.into(), info.readers.entries.get()))
    }

    /// Maps the first `size` bytes of the lock file, if there is one. The locks are as for [`LockFileMap::remap`].
    fn remap(&self, size: usize) {
        if let Some(file) = &self.file_map {
            self.info.set(file.remap(size)); // Throws
        }
    }

    /// `ensure_reader_mapping(required)`: maps all of the entries if the one at `required` is not in
    /// memory. The caller must have both locks of the version list.
    fn ensure_reader_mapping(&self, required: u32) {
        if self.file_map.is_none() || required < self.local_max_entry.get() {
            return;
        }
        let entries = self.versions().head().entries.get();
        if entries > self.local_max_entry.get() {
            self.remap(SharedInfo::size_with(entries)); // Throws
            self.local_max_entry.set(entries);
        }
    }

    /// `cleanup_versions(..)`: `VersionList::purge_versions`.
    pub(super) fn cleanup_versions(&self, top_refs: &mut TopRefMap) -> CleanedVersions {
        let _lock = self.mutex().lock(); // Throws
        let _info = self.info_mutex.lock(); // Throws
        self.ensure_reader_mapping(NIL); // Throws
        self.versions().purge_versions(top_refs) // Throws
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
        let file = self.file_map.as_ref().expect("the version list of a database without a file is full");
        let entries = self.versions().head().entries.get().wrapping_add(32);
        let size = SharedInfo::size_with(entries);
        // SAFETY: the `DB` owns the file and this.
        prealloc(unsafe { file.file.as_ref() }, size as i64).or_throw();
        self.remap(size); // Throws
        self.local_max_entry.set(entries);
        self.versions().reserve(entries);
        self.versions().try_allocate_entry(top_ref, file_size, version);
    }
}

// --- WriteMonitor ------------------------------------------------------------------

/// `EncryptionMarkerObserver`, a `WriteMarker` and a `WriteObserver`: tells other processes which
/// page of an encrypted file this one writes, and finds out if they write.
pub(crate) struct WriteMonitor {
    versions: Weak<VersionManager>,
    last_seen_count: Cell<u64>,
    calls_since_last_writer_observed: Cell<usize>,
    /// The counter of written pages when this process last had the write lock.
    count_at_end_of_write: AtomicU64,
}

impl WriteMonitor {
    pub(super) fn new(versions: &Arc<VersionManager>) -> Arc<Self> {
        Arc::new(WriteMonitor {
            versions: Arc::downgrade(versions),
            last_seen_count: Cell::new(0),
            calls_since_last_writer_observed: Cell::new(0),
            count_at_end_of_write: AtomicU64::new(u64::MAX),
        })
    }

    /// Runs `f` with the memory of the lock file. `None` if the database is closed.
    fn with_info<R>(&self, f: impl FnOnce(&SharedInfo) -> R) -> Option<R> {
        let versions = self.versions.upgrade()?;
        let _info = versions.info_mutex.lock(); // Throws
        Some(f(versions.info()))
    }

    /// `mark(pos)`: this process starts to write the page at `pos`.
    pub(crate) fn mark(&self, pos: u64) {
        self.with_info(|info| {
            info.writing_page_offset.store(pos.wrapping_add(1), Ordering::SeqCst);
            info.write_counter.fetch_add(1, Ordering::SeqCst);
        });
    }

    /// `unmark()`: the page is written.
    pub(crate) fn unmark(&self) {
        self.with_info(|info| {
            info.write_counter.fetch_add(1, Ordering::SeqCst);
            info.writing_page_offset.store(0, Ordering::SeqCst);
        });
    }

    /// Whether another process may have written pages since this one last had the write lock. The caller must have the lock.
    pub(super) fn others_have_written(&self) -> bool {
        let count = self.with_info(|info| info.write_counter.load(Ordering::SeqCst));
        count != Some(self.count_at_end_of_write.load(Ordering::SeqCst))
    }

    /// This process is about to release the write lock.
    pub(super) fn end_write(&self) {
        if let Some(count) = self.with_info(|info| info.write_counter.load(Ordering::SeqCst)) {
            self.count_at_end_of_write.store(count, Ordering::SeqCst);
        }
    }

    /// `no_concurrent_writer_seen()`: true if there were no writes during the last five calls.
    pub(crate) fn no_concurrent_writer_seen(&self) -> bool {
        let seen = self.with_info(|info| {
            let count = info.write_counter.load(Ordering::SeqCst);
            (count, info.writing_page_offset.load(Ordering::SeqCst) != 0)
        });
        let Some((count, is_marked)) = seen else { return true };
        if count != self.last_seen_count.replace(count) || is_marked {
            self.calls_since_last_writer_observed.set(0);
            return false;
        }
        let calls = self.calls_since_last_writer_observed.get() + 1;
        self.calls_since_last_writer_observed.set(calls);
        calls >= 5
    }
}
