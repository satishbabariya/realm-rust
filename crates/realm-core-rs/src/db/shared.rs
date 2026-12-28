//! `DB::SharedInfo` (the lock-file header), its `VersionList`, and the three
//! version managers (`VersionManager`, `FileVersionManager`,
//! `InMemoryVersionManager`) plus `EncryptionMarkerObserver`.
//!
//! All of these are private to db.cpp. Their layouts are fixed by the lock
//! file (SharedInfo, VersionList) or by the heap sizes db.cpp allocates
//! (`new` 0xc0 / 0x88 / 0x28), so they are built here as C++-shaped memory
//! with Rust-emitted vtables. Nothing outside db.cpp calls their virtuals
//! except `EncryptionMarkerObserver`, which SlabAlloc/File see as a
//! `WriteMarker` / `WriteObserver`.

use crate::file::{File, MapBase};
use super::*;

// --- SharedInfo ---------------------------------------------------------------

pub(super) const SI_SIZE: usize = 0x6c0;
pub(super) const SI_INIT_COMPLETE: usize = 0;
pub(super) const SI_SIZE_OF_MUTEX: usize = 1;
pub(super) const SI_SIZE_OF_CONDVAR: usize = 2;
pub(super) const SI_COMMIT_IN_CRITICAL_PHASE: usize = 3;
pub(super) const SI_FILE_FORMAT_VERSION: usize = 4;
pub(super) const SI_HISTORY_TYPE: usize = 5;
pub(super) const SI_SHARED_INFO_VERSION: usize = 6;
pub(super) const SI_DURABILITY: usize = 8;
pub(super) const SI_NUM_PARTICIPANTS: usize = 12;
pub(super) const SI_LATEST_VERSION_NUMBER: usize = 16;
pub(super) const SI_SESSION_INITIATOR_PID: usize = 24;
pub(super) const SI_NUMBER_OF_VERSIONS: usize = 32;
pub(super) const SI_SYNC_AGENT_PRESENT: usize = 40;
pub(super) const SI_HISTORY_SCHEMA_VERSION: usize = 44;
pub(super) const SI_SHARED_WRITEMUTEX: usize = 0x30;
pub(super) const SI_SHARED_CONTROLMUTEX: usize = 0x58;
pub(super) const SI_SHARED_VERSIONLIST_MUTEX: usize = 0x80;
pub(super) const SI_ROOM_TO_WRITE: usize = 0xa8;
pub(super) const SI_WORK_TO_DO: usize = 0xd8;
pub(super) const SI_DAEMON_BECOMES_READY: usize = 0x108;
pub(super) const SI_NEW_COMMIT_AVAILABLE: usize = 0x138;
pub(super) const SI_PICK_NEXT_WRITER: usize = 0x168;
pub(super) const SI_NEXT_TICKET: usize = 0x198;
pub(super) const SI_NEXT_SERVED: usize = 0x19c;
pub(super) const SI_WRITING_PAGE_OFFSET: usize = 0x1a0;
pub(super) const SI_WRITE_COUNTER: usize = 0x1a8;
pub(super) const SI_READERS: usize = 0x1b0;

pub(super) const G_SHARED_INFO_VERSION: u16 = 14;

const _: () = assert!(
    L::IpcMutexShared_SIZE == 40
        && L::IpcCondVarShared_SIZE == 48
        && SI_SHARED_CONTROLMUTEX == SI_SHARED_WRITEMUTEX + L::IpcMutexShared_SIZE
        && SI_ROOM_TO_WRITE == SI_SHARED_VERSIONLIST_MUTEX + L::IpcMutexShared_SIZE
        && SI_NEXT_TICKET == SI_PICK_NEXT_WRITER + L::IpcCondVarShared_SIZE
        && SI_SIZE == VL_DATA + RC_SIZE * INIT_READERS_SIZE
);

// --- VersionList (at SharedInfo + 0x1b0) ---------------------------------------

pub(super) const VL_ENTRIES: usize = 0;
pub(super) const VL_ALLOCATING: usize = 4;
pub(super) const VL_NEWEST: usize = 8;
pub(super) const VL_DATA: usize = SI_READERS + 0x10;
pub(super) const INIT_READERS_SIZE: usize = 32;
pub(super) const NIL: u32 = u32::MAX;

// ReadCount
pub(super) const RC_SIZE: usize = 40;
pub(super) const RC_VERSION: usize = 0;
pub(super) const RC_FILESIZE: usize = 8;
pub(super) const RC_CURRENT_TOP: usize = 16;
pub(super) const RC_COUNT_LIVE: usize = 24;
pub(super) const RC_COUNT_FROZEN: usize = 28;
pub(super) const RC_COUNT_FULL: usize = 32;

// ReadLockInfo::Type
pub(super) const RL_FROZEN: i32 = 0;
pub(super) const RL_LIVE: i32 = 1;
#[allow(dead_code)]
pub(super) const RL_FULL: i32 = 2;

#[inline]
pub(super) unsafe fn vl(info: *mut u8) -> *mut u8 {
    info.add(SI_READERS)
}
#[inline]
pub(super) unsafe fn vl_data(info: *mut u8) -> *mut u8 {
    info.add(VL_DATA)
}
#[inline]
pub(super) unsafe fn vl_entries(info: *mut u8) -> u32 {
    *fld::<u32>(vl(info), VL_ENTRIES)
}
#[inline]
pub(super) unsafe fn vl_allocating(info: *mut u8) -> &'static AtomicU32 {
    &*(vl(info).add(VL_ALLOCATING) as *const AtomicU32)
}
#[inline]
pub(super) unsafe fn vl_newest(info: *mut u8) -> &'static AtomicU32 {
    &*(vl(info).add(VL_NEWEST) as *const AtomicU32)
}
#[inline]
pub(super) unsafe fn vl_get(info: *mut u8, idx: usize) -> *mut u8 {
    vl_data(info).add(idx * RC_SIZE)
}
#[inline]
unsafe fn rc_is_active(rc: *const u8) -> bool {
    *fld::<u64>(rc, RC_VERSION) != 0
}
#[inline]
unsafe fn rc_deactivate(rc: *mut u8) {
    *fld::<u64>(rc, RC_VERSION) = 0;
    *fld::<u32>(rc, RC_COUNT_FULL) = 0;
    *fld::<u32>(rc, RC_COUNT_FROZEN) = 0;
    *fld::<u32>(rc, RC_COUNT_LIVE) = 0;
}

/// `VersionList::reserve(size)`
pub(super) unsafe fn vl_reserve(info: *mut u8, size: u32) {
    let entries = vl_entries(info);
    let mut i = entries;
    while i < size {
        rc_deactivate(vl_get(info, i as usize));
        i += 1;
    }
    if size > entries {
        core::sync::atomic::compiler_fence(Ordering::Release);
        *fld::<u32>(vl(info), VL_ENTRIES) = size;
    }
}

/// `VersionList::VersionList()` (inside the SharedInfo ctor).
unsafe fn vl_construct(info: *mut u8) {
    vl_newest(info).store(NIL, Ordering::SeqCst);
    *fld::<u32>(vl(info), VL_ENTRIES) = 0;
    vl_reserve(info, INIT_READERS_SIZE as u32);
}

/// `VersionList::compute_required_space(n)`
#[inline]
pub(super) fn vl_required_space(n: u32) -> usize {
    RC_SIZE.wrapping_mul((n as usize).wrapping_sub(INIT_READERS_SIZE))
}

/// `VersionList::try_allocate_entry(top, size, version)`
pub(super) unsafe fn vl_try_allocate_entry(info: *mut u8, top: u64, size: u64, version: u64) -> *mut u8 {
    let mut i = vl_allocating(info).load(Ordering::SeqCst);
    if i == vl_newest(info).load(Ordering::SeqCst) {
        let entries = vl_entries(info);
        let mut k = 0u32;
        while k < entries && rc_is_active(vl_get(info, k as usize)) {
            k += 1;
        }
        if k == entries {
            return null_mut();
        }
        vl_allocating(info).swap(k, Ordering::SeqCst);
        i = k;
    }
    let rc = vl_get(info, i as usize);
    *fld::<u64>(rc, RC_CURRENT_TOP) = top;
    *fld::<u64>(rc, RC_FILESIZE) = size;
    *fld::<u64>(rc, RC_VERSION) = version;
    vl_newest(info).store(i, Ordering::SeqCst);
    rc
}

/// `VersionList::init_versioning(top, filesize, version)`
pub(super) unsafe fn vl_init_versioning(info: *mut u8, top: u64, filesize: u64, version: u64) {
    vl_newest(info).store(NIL, Ordering::SeqCst);
    vl_allocating(info).store(0, Ordering::SeqCst);
    let t_free = vl_entries(info);
    *fld::<u32>(vl(info), VL_ENTRIES) = 0;
    vl_reserve(info, t_free);
    vl_try_allocate_entry(info, top, filesize, version);
}

/// `VersionList::purge_versions(oldest_live_v, top_refs, any_new_unreachables)`
/// `top_refs` is a `std::map<uint64_t, VersionInfo>` (TopRefMap).
pub(super) unsafe fn vl_purge_versions(info: *mut u8, oldest_live_v: &mut u64, top_refs: *mut u8, any_new: &mut bool) {
    *oldest_live_v = u64::MAX;
    let mut oldest_full_v = u64::MAX;
    *any_new = false;
    let index_of_newest = vl_newest(info).load(Ordering::SeqCst);
    let a = vl_allocating(info).load(Ordering::SeqCst);
    if a != index_of_newest {
        rc_deactivate(vl_get(info, a as usize));
    }
    let entries = vl_entries(info) as usize;
    for i in 0..entries {
        let rc = vl_get(info, i);
        if !rc_is_active(rc) {
            continue;
        }
        if *fld::<u32>(rc, RC_COUNT_FULL) != 0 {
            let v = *fld::<u64>(rc, RC_VERSION);
            if v < oldest_full_v {
                oldest_full_v = v;
            }
        }
    }
    for i in 0..entries {
        let rc = vl_get(info, i);
        if !rc_is_active(rc) {
            continue;
        }
        let v = *fld::<u64>(rc, RC_VERSION);
        let frozen = *fld::<u32>(rc, RC_COUNT_FROZEN);
        let live = *fld::<u32>(rc, RC_COUNT_LIVE);
        if frozen != 0 || live != 0 || v >= oldest_full_v {
            top_ref_map_emplace(top_refs, v, *fld::<u64>(rc, RC_CURRENT_TOP), *fld::<u64>(rc, RC_FILESIZE));
        }
        if live != 0 || v >= oldest_full_v {
            if v < *oldest_live_v {
                *oldest_live_v = v;
            }
        }
    }
    let oldest_v = top_ref_map_first_key(top_refs);
    for i in 0..entries {
        let rc = vl_get(info, i);
        if !rc_is_active(rc) {
            continue;
        }
        if *fld::<u32>(rc, RC_COUNT_FROZEN) == 0
            && *fld::<u32>(rc, RC_COUNT_LIVE) == 0
            && *fld::<u64>(rc, RC_VERSION) < oldest_full_v
        {
            if *fld::<u64>(rc, RC_VERSION) > oldest_v {
                *any_new = true;
            }
            // free_entry
            *fld::<u64>(rc, RC_FILESIZE) = u64::MAX;
            *fld::<u64>(rc, RC_CURRENT_TOP) = u64::MAX;
            rc_deactivate(rc);
        }
    }
}

/// `DB::SharedInfo::SharedInfo(Durability, HistoryType, int)`, in place.
#[export_name = "_ZN5realm2DB10SharedInfoC1ENS_9DBOptions10DurabilityENS_11Replication11HistoryTypeEi"]
pub unsafe extern "C-unwind" fn shared_info_c1(info: *mut u8, durability: i32, ht: i32, hsv: i32) {
    shared_info_construct(info, durability, ht, hsv)
}
#[export_name = "_ZN5realm2DB10SharedInfoC2ENS_9DBOptions10DurabilityENS_11Replication11HistoryTypeEi"]
pub unsafe extern "C-unwind" fn shared_info_c2(info: *mut u8, durability: i32, ht: i32, hsv: i32) {
    shared_info_construct(info, durability, ht, hsv)
}

pub(super) unsafe fn shared_info_construct(info: *mut u8, durability: i32, ht: i32, hsv: i32) {
    // init_complete 0, size_of_mutex 0x28, size_of_condvar 0x30, commit_in_critical_phase 0
    *fld::<u32>(info, 0) = 0x0030_2800;
    *fld::<u16>(info, SI_SHARED_INFO_VERSION) = G_SHARED_INFO_VERSION;
    *fld::<u16>(info, 10) = 0; // free_write_slots
    *fld::<u32>(info, SI_NUM_PARTICIPANTS) = 0;
    *fld::<u16>(info, SI_SYNC_AGENT_PRESENT) = 0; // sync_agent_present, daemon_started
    *fld::<u8>(info, 42) = 0; // daemon_ready
    // RobustMutex() x3: zeroed pthread_mutex_t, then init_as_process_shared(true)
    for off in [SI_SHARED_WRITEMUTEX, SI_SHARED_CONTROLMUTEX, SI_SHARED_VERSIONLIST_MUTEX] {
        if off == SI_SHARED_WRITEMUTEX {
            *fld::<u64>(info, 0x50) = 0;
            *fld::<[u64; 2]>(info, 0x18) = [0, 0];
            *fld::<[u64; 2]>(info, 0x30) = [0, 0];
            *fld::<[u64; 2]>(info, 0x40) = [0, 0];
        } else {
            *fld::<u64>(info, off + 0x20) = 0;
            *fld::<[u64; 2]>(info, off) = [0, 0];
            *fld::<[u64; 2]>(info, off + 0x10) = [0, 0];
        }
        mutex_init_as_process_shared(info.add(off), 1);
    }
    // CondVar() x5 (InterprocessCondVar::SharedPart = CondVar)
    for off in [SI_ROOM_TO_WRITE, SI_WORK_TO_DO, SI_DAEMON_BECOMES_READY, SI_NEW_COMMIT_AVAILABLE, SI_PICK_NEXT_WRITER] {
        let r = libc::pthread_cond_init(info.add(off).cast(), null());
        if r != 0 {
            condvar_init_failed(r);
        }
    }
    *fld::<u64>(info, SI_NEXT_TICKET) = 0; // next_ticket (written again below), next_served
    // allocating + newest (newest set next): one 8-byte store in the oracle,
    // at a 4-aligned offset
    core::ptr::write_unaligned(fld::<u64>(info, 0x1b4), 0);
    *fld::<[u64; 2]>(info, SI_WRITING_PAGE_OFFSET) = [0, 0];
    vl_construct(info);
    *fld::<u16>(info, SI_DURABILITY) = durability as u16;
    *fld::<i8>(info, SI_HISTORY_TYPE) = ht as i8;
    *fld::<u16>(info, SI_HISTORY_SCHEMA_VERSION) = hsv as u16;
    ipc_condvar_init_shared_part(info.add(SI_NEW_COMMIT_AVAILABLE));
    ipc_condvar_init_shared_part(info.add(SI_PICK_NEXT_WRITER));
    (*(info.add(SI_NEXT_TICKET) as *const AtomicU32)).swap(0, Ordering::SeqCst);
}

// --- VersionManager ---------------------------------------------------------------
//
// 0 vptr, 8 InterprocessMutex& m_mutex, 16 CheckedMutex m_local_readers_mutex,
// 56 vector<ReadCount> m_local_readers, 80 CheckedMutex m_info_mutex,
// 120 unsigned m_local_max_entry, 128 SharedInfo* m_info.
// FileVersionManager adds 136 File& m_file, 144 File::Map<SharedInfo>.

pub(super) const VM_MUTEX: usize = 8;
pub(super) const VM_LOCAL_READERS_MUTEX: usize = 16;
pub(super) const VM_LOCAL_READERS: usize = 56;
pub(super) const VM_INFO_MUTEX: usize = 80;
pub(super) const VM_LOCAL_MAX_ENTRY: usize = 120;
pub(super) const VM_INFO: usize = 128;
pub(super) const VM_BASE_SIZE: usize = 0x88;
pub(super) const FVM_FILE: usize = 136;
pub(super) const FVM_READER_MAP: usize = 144;
pub(super) const FVM_SIZE: usize = 0xc0;

const _: () = assert!(FVM_SIZE == FVM_READER_MAP + L::MapBase_SIZE);

#[repr(C)]
struct VTable4([*const u8; 6]);
unsafe impl Sync for VTable4 {}

// Itanium layout: offset-to-top, typeinfo, D1, D0, ensure_reader_mapping,
// expand_version_list. The classes are local to db.cpp: no RTTI is needed by
// anyone, so the typeinfo slot is null.
static FILE_VM_VTABLE: VTable4 = VTable4([
    null(),
    null(),
    file_vm_d1 as *const u8,
    file_vm_d0 as *const u8,
    file_vm_ensure_reader_mapping as *const u8,
    file_vm_expand_version_list as *const u8,
]);
static MEM_VM_VTABLE: VTable4 = VTable4([
    null(),
    null(),
    mem_vm_d1 as *const u8,
    mem_vm_d0 as *const u8,
    mem_vm_ensure_reader_mapping as *const u8,
    mem_vm_expand_version_list as *const u8,
]);

#[inline]
unsafe fn vm_info(vm: *mut u8) -> *mut u8 {
    *fld::<*mut u8>(vm, VM_INFO)
}

unsafe fn vm_base_construct(vm: *mut u8, mutex: *mut u8) {
    *fld::<*mut u8>(vm, VM_MUTEX) = mutex;
    core::ptr::write_bytes(vm.add(VM_LOCAL_READERS_MUTEX), 0, L::StdMutex_SIZE);
    core::ptr::write_bytes(vm.add(VM_LOCAL_READERS), 0, 24);
    core::ptr::write_bytes(vm.add(VM_INFO_MUTEX), 0, L::StdMutex_SIZE);
    *fld::<u32>(vm, VM_LOCAL_MAX_ENTRY) = 0;
    *fld::<*mut u8>(vm, VM_INFO) = null_mut();
}

unsafe fn vm_base_destroy(vm: *mut u8) {
    let v = vm.add(VM_LOCAL_READERS);
    let start = *fld::<*mut u8>(v, 0);
    if !start.is_null() {
        operator_delete(start, *fld::<usize>(v, 16) - start as usize);
    }
}

/// `std::make_unique<FileVersionManager>(file, mutex)`
pub(super) unsafe fn new_file_version_manager(file: *mut u8, mutex: *mut u8) -> *mut u8 {
    let vm = operator_new(FVM_SIZE);
    struct G(*mut u8);
    impl Drop for G {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, FVM_SIZE) }
        }
    }
    let g = G(vm);
    *(vm as *mut *const u8) = FILE_VM_VTABLE.0.as_ptr().add(2).cast();
    vm_base_construct(vm, mutex);
    *fld::<*mut u8>(vm, FVM_FILE) = file;
    mapbase_c1(vm.add(FVM_READER_MAP));
    // On a throw below the members are destroyed (map, vector) and the memory freed.
    struct Partial(*mut u8);
    impl Drop for Partial {
        fn drop(&mut self) {
            unsafe {
                mapbase_d1(self.0.add(FVM_READER_MAP));
                vm_base_destroy(self.0);
            }
        }
    }
    let p = Partial(vm);
    let mut size: usize = 0;
    let mut required_size: usize = SI_SIZE;
    while size < required_size {
        let new_size = file_get_size(file) as usize;
        size = new_size;
        // m_reader_map.remap(m_file, ReadWrite, size)
        mapbase_unmap(MapBase::from_ptr(vm.add(FVM_READER_MAP)));
        mapbase_map(MapBase::from_ptr(vm.add(FVM_READER_MAP)), File::from_ptr(file), L::File_access_ReadWrite, size, 0, null_mut());
        let info = *fld::<*mut u8>(vm, FVM_READER_MAP + L::MapBase_m_addr);
        *fld::<*mut u8>(vm, VM_INFO) = info;
        let m = *fld::<*mut u8>(vm, VM_MUTEX);
        ipc_mutex_lock(m);
        let entries = vl_entries(info);
        *fld::<u32>(vm, VM_LOCAL_MAX_ENTRY) = entries;
        required_size = SI_SIZE.wrapping_add(vl_required_space(entries));
        ipc_mutex_unlock(m);
    }
    core::mem::forget(p);
    core::mem::forget(g);
    vm
}

/// `std::make_unique<InMemoryVersionManager>(info, mutex)`
pub(super) unsafe fn new_in_memory_version_manager(info: *mut u8, mutex: *mut u8) -> *mut u8 {
    let vm = operator_new(VM_BASE_SIZE);
    *(vm as *mut *const u8) = MEM_VM_VTABLE.0.as_ptr().add(2).cast();
    vm_base_construct(vm, mutex);
    *fld::<*mut u8>(vm, VM_INFO) = info;
    *fld::<u32>(vm, VM_LOCAL_MAX_ENTRY) = vl_entries(info);
    vm
}

unsafe extern "C" fn file_vm_d1(vm: *mut u8) {
    mapbase_d1(vm.add(FVM_READER_MAP));
    vm_base_destroy(vm);
}
unsafe extern "C" fn file_vm_d0(vm: *mut u8) {
    file_vm_d1(vm);
    operator_delete(vm, FVM_SIZE);
}
unsafe extern "C" fn mem_vm_d1(vm: *mut u8) {
    vm_base_destroy(vm);
}
unsafe extern "C" fn mem_vm_d0(vm: *mut u8) {
    mem_vm_d1(vm);
    operator_delete(vm, VM_BASE_SIZE);
}

/// `FileVersionManager::ensure_reader_mapping(required)`
unsafe extern "C-unwind" fn file_vm_ensure_reader_mapping(vm: *mut u8, required: u32) {
    simulated_failure_trigger(SF_SHARED_GROUP_GROW_READER_MAPPING);
    if required < *fld::<u32>(vm, VM_LOCAL_MAX_ENTRY) {
        return;
    }
    let new_max_entry = vl_entries(vm_info(vm));
    if new_max_entry > *fld::<u32>(vm, VM_LOCAL_MAX_ENTRY) {
        let info_size = SI_SIZE.wrapping_add(vl_required_space(new_max_entry));
        let map = vm.add(FVM_READER_MAP);
        mapbase_unmap(MapBase::from_ptr(map));
        mapbase_map(MapBase::from_ptr(map), File::from_ptr(*fld::<*mut u8>(vm, FVM_FILE)), L::File_access_ReadWrite, info_size, 0, null_mut());
        *fld::<u32>(vm, VM_LOCAL_MAX_ENTRY) = new_max_entry;
        *fld::<*mut u8>(vm, VM_INFO) = *fld::<*mut u8>(map, L::MapBase_m_addr);
    }
}

/// `FileVersionManager::expand_version_list(new_entries)`
unsafe extern "C-unwind" fn file_vm_expand_version_list(vm: *mut u8, new_entries: u32) {
    let new_info_size = SI_SIZE.wrapping_add(vl_required_space(new_entries));
    let file = *fld::<*mut u8>(vm, FVM_FILE);
    file_prealloc(file, new_info_size);
    let map = vm.add(FVM_READER_MAP);
    mapbase_unmap(MapBase::from_ptr(map));
    mapbase_map(MapBase::from_ptr(map), File::from_ptr(file), L::File_access_ReadWrite, new_info_size, 0, null_mut());
    *fld::<*mut u8>(vm, VM_INFO) = *fld::<*mut u8>(map, L::MapBase_m_addr);
}

unsafe extern "C-unwind" fn mem_vm_ensure_reader_mapping(_vm: *mut u8, _required: u32) {}
unsafe extern "C-unwind" fn mem_vm_expand_version_list(_vm: *mut u8, _new_entries: u32) {
    // REALM_ASSERT(false) - compiled out in release.
}

#[inline]
unsafe fn vm_ensure_reader_mapping(vm: *mut u8, required: u32) {
    let f: unsafe extern "C-unwind" fn(*mut u8, u32) = core::mem::transmute(vfn(vm, 0x10));
    f(vm, required)
}
#[inline]
unsafe fn vm_expand_version_list(vm: *mut u8, n: u32) {
    let f: unsafe extern "C-unwind" fn(*mut u8, u32) = core::mem::transmute(vfn(vm, 0x18));
    f(vm, n)
}
/// `delete vm` (virtual)
pub(super) unsafe fn vm_delete(vm: *mut u8) {
    let f: unsafe extern "C" fn(*mut u8) = core::mem::transmute(vfn(vm, 8));
    f(vm)
}

/// `VersionManager::cleanup_versions`
pub(super) unsafe fn vm_cleanup_versions(vm: *mut u8, oldest_live: &mut u64, top_refs: *mut u8, any_new: &mut bool) {
    let m = *fld::<*mut u8>(vm, VM_MUTEX);
    ipc_mutex_lock(m);
    let _u = IpcUnlock(m);
    let _l = StdLock::new(vm.add(VM_INFO_MUTEX));
    vm_ensure_reader_mapping(vm, u32::MAX);
    vl_purge_versions(vm_info(vm), oldest_live, top_refs, any_new);
}

#[inline]
unsafe fn local_readers_len(vm: *mut u8) -> usize {
    let v = vm.add(VM_LOCAL_READERS);
    (*fld::<usize>(v, 8) - *fld::<usize>(v, 0)) / RC_SIZE
}
#[inline]
unsafe fn local_reader(vm: *mut u8, idx: usize) -> *mut u8 {
    (*fld::<*mut u8>(vm, VM_LOCAL_READERS)).add(idx * RC_SIZE)
}

/// `VersionManager::get_version_id_of_latest_snapshot()` -> (version, index)
pub(super) unsafe fn vm_get_version_id_of_latest_snapshot(vm: *mut u8) -> (u64, u32) {
    {
        let _l = StdLock::new(vm.add(VM_LOCAL_READERS_MUTEX));
        let _i = StdLock::new(vm.add(VM_INFO_MUTEX));
        let index = vl_newest(vm_info(vm)).load(Ordering::SeqCst);
        if (index as usize) < local_readers_len(vm) {
            let r = local_reader(vm, index as usize);
            if rc_is_active(r) {
                return (*fld::<u64>(r, RC_VERSION), index);
            }
        }
    }
    let m = *fld::<*mut u8>(vm, VM_MUTEX);
    ipc_mutex_lock(m);
    let _u = IpcUnlock(m);
    let _i = StdLock::new(vm.add(VM_INFO_MUTEX));
    let index = vl_newest(vm_info(vm)).load(Ordering::SeqCst);
    vm_ensure_reader_mapping(vm, index);
    (*fld::<u64>(vl_get(vm_info(vm), index as usize), RC_VERSION), index)
}

#[inline]
unsafe fn field_for_type(r: *mut u8, ty: i32) -> *mut u32 {
    match ty {
        RL_FROZEN => fld::<u32>(r, RC_COUNT_FROZEN),
        RL_LIVE => fld::<u32>(r, RC_COUNT_LIVE),
        _ => fld::<u32>(r, RC_COUNT_FULL),
    }
}

/// `VersionManager::release_read_lock(read_lock)`
pub(super) unsafe fn vm_release_read_lock(vm: *mut u8, rl: *const u8) {
    let idx = *fld::<u64>(rl, L::RLI_m_reader_idx) as usize;
    let ty = *fld::<i32>(rl, L::RLI_m_type);
    {
        let _l = StdLock::new(vm.add(VM_LOCAL_READERS_MUTEX));
        let r = local_reader(vm, idx);
        let f = field_for_type(r, ty);
        *f = (*f).wrapping_sub(1);
        if *f > 0 {
            return;
        }
        if *fld::<u32>(r, RC_COUNT_LIVE) == 0 && *fld::<u32>(r, RC_COUNT_FULL) == 0 && *fld::<u32>(r, RC_COUNT_FROZEN) == 0 {
            *fld::<u64>(r, RC_VERSION) = 0;
        }
    }
    let m = *fld::<*mut u8>(vm, VM_MUTEX);
    ipc_mutex_lock(m);
    let _u = IpcUnlock(m);
    let _i = StdLock::new(vm.add(VM_INFO_MUTEX));
    let r = vl_get(vm_info(vm), idx);
    let f = field_for_type(r, ty);
    *f = (*f).wrapping_sub(1);
}

unsafe fn populate_read_lock(rl: *mut u8, r: *mut u8, ty: i32) {
    let f = field_for_type(r, ty);
    *f = (*f).wrapping_add(1);
    *fld::<i32>(rl, L::RLI_m_type) = ty;
    *fld::<u64>(rl, L::RLI_m_version) = *fld::<u64>(r, RC_VERSION);
    *fld::<u64>(rl, L::RLI_m_top_ref) = *fld::<u64>(r, RC_CURRENT_TOP);
    *fld::<u64>(rl, L::RLI_m_file_size) = *fld::<u64>(r, RC_FILESIZE);
}

/// `VersionManager::grab_read_lock(type, version_id)` into `rl` (a default
/// ReadLockInfo: version max, idx 0, top 0, size 0, type Live).
pub(super) unsafe fn vm_grab_read_lock(vm: *mut u8, rl: *mut u8, ty: i32, version: u64, vindex: u32) {
    let pick_specific = version != u64::MAX;
    // try_grab_local_read_lock
    {
        let mut index = vindex;
        if !pick_specific {
            let _i = StdLock::new(vm.add(VM_INFO_MUTEX));
            index = vl_newest(vm_info(vm)).load(Ordering::SeqCst);
        }
        let _l = StdLock::new(vm.add(VM_LOCAL_READERS_MUTEX));
        if (index as usize) < local_readers_len(vm) {
            let r = local_reader(vm, index as usize);
            if rc_is_active(r)
                && !(pick_specific && *fld::<u64>(r, RC_VERSION) != version)
                && *field_for_type(r, ty) != 0
            {
                *fld::<u64>(rl, L::RLI_m_reader_idx) = index as u64;
                populate_read_lock(rl, r, ty);
                return;
            }
        }
    }
    {
        let m = *fld::<*mut u8>(vm, VM_MUTEX);
        ipc_mutex_lock(m);
        let _u = IpcUnlock(m);
        let _i = StdLock::new(vm.add(VM_INFO_MUTEX));
        let newest = vl_newest(vm_info(vm)).load(Ordering::SeqCst);
        let idx = if pick_specific { vindex } else { newest };
        *fld::<u64>(rl, L::RLI_m_reader_idx) = idx as u64;
        vm_ensure_reader_mapping(vm, idx);
        let picked_newest = idx == newest;
        let r = vl_get(vm_info(vm), idx as usize);
        if pick_specific && version != *fld::<u64>(r, RC_VERSION) {
            throw_bad_version(version);
        }
        if !picked_newest {
            if ty == RL_FROZEN && *fld::<u32>(r, RC_COUNT_FROZEN) == 0 && *fld::<u32>(r, RC_COUNT_LIVE) == 0 {
                throw_bad_version(version);
            }
            if ty != RL_FROZEN && *fld::<u32>(r, RC_COUNT_LIVE) == 0 {
                throw_bad_version(version);
            }
        }
        populate_read_lock(rl, r, ty);
    }
    {
        let _l = StdLock::new(vm.add(VM_LOCAL_READERS_MUTEX));
        let idx = *fld::<u64>(rl, L::RLI_m_reader_idx) as usize;
        // grow_local_cache(idx + 1): vector::resize(n, ReadCount{})
        if idx + 1 > local_readers_len(vm) {
            vec_resize_readcount(vm.add(VM_LOCAL_READERS), idx + 1);
        }
        let r2 = local_reader(vm, idx);
        if !rc_is_active(r2) {
            *fld::<u64>(r2, RC_VERSION) = *fld::<u64>(rl, L::RLI_m_version);
            *fld::<u64>(r2, RC_FILESIZE) = *fld::<u64>(rl, L::RLI_m_file_size);
            *fld::<u64>(r2, RC_CURRENT_TOP) = *fld::<u64>(rl, L::RLI_m_top_ref);
            *fld::<u32>(r2, RC_COUNT_FROZEN) = 0;
            *fld::<u32>(r2, RC_COUNT_LIVE) = 0;
            *fld::<u32>(r2, RC_COUNT_FULL) = 0;
        }
        *field_for_type(r2, ty) = 1;
    }
}

/// `std::vector<ReadCount>::resize(n, ReadCount{})` growing (`_M_fill_insert`
/// at end): libstdc++ `_M_check_len` = size + max(size, n - size).
unsafe fn vec_resize_readcount(v: *mut u8, n: usize) {
    let start = *fld::<*mut u8>(v, 0);
    let finish = *fld::<*mut u8>(v, 8);
    let eos = *fld::<*mut u8>(v, 16);
    let size = (finish as usize - start as usize) / RC_SIZE;
    let add = n - size;
    if add <= (eos as usize - finish as usize) / RC_SIZE {
        core::ptr::write_bytes(finish, 0, add * RC_SIZE);
        *fld::<*mut u8>(v, 8) = finish.add(add * RC_SIZE);
        return;
    }
    let max = (isize::MAX as usize) / RC_SIZE;
    if max - size < add {
        throw_length_error(c"vector::_M_fill_insert".as_ptr().cast());
    }
    let mut len = size + core::cmp::max(size, add);
    if len < size || len > max {
        len = max;
    }
    let new_start = operator_new(len * RC_SIZE);
    core::ptr::write_bytes(new_start.add(size * RC_SIZE), 0, add * RC_SIZE);
    if size != 0 {
        core::ptr::copy_nonoverlapping(start, new_start, size * RC_SIZE);
    }
    if !start.is_null() {
        operator_delete(start, eos as usize - start as usize);
    }
    *fld::<*mut u8>(v, 0) = new_start;
    *fld::<*mut u8>(v, 8) = new_start.add(n * RC_SIZE);
    *fld::<*mut u8>(v, 16) = new_start.add(len * RC_SIZE);
}

/// `VersionManager::init_versioning(top_ref, file_size, initial_version)`
pub(super) unsafe fn vm_init_versioning(vm: *mut u8, top_ref: u64, file_size: u64, version: u64) {
    let m = *fld::<*mut u8>(vm, VM_MUTEX);
    ipc_mutex_lock(m);
    let _u = IpcUnlock(m);
    let _i = StdLock::new(vm.add(VM_INFO_MUTEX));
    vl_init_versioning(vm_info(vm), top_ref, file_size, version);
}

/// `VersionManager::add_version(new_top_ref, new_file_size, new_version)`
pub(super) unsafe fn vm_add_version(vm: *mut u8, top: u64, size: u64, version: u64) {
    let m = *fld::<*mut u8>(vm, VM_MUTEX);
    ipc_mutex_lock(m);
    let _u = IpcUnlock(m);
    let _i = StdLock::new(vm.add(VM_INFO_MUTEX));
    vm_ensure_reader_mapping(vm, u32::MAX);
    if !vl_try_allocate_entry(vm_info(vm), top, size, version).is_null() {
        return;
    }
    let entries = vl_entries(vm_info(vm));
    let new_entries = entries.wrapping_add(32);
    vm_expand_version_list(vm, new_entries);
    *fld::<u32>(vm, VM_LOCAL_MAX_ENTRY) = new_entries;
    vl_reserve(vm_info(vm), new_entries);
    vl_try_allocate_entry(vm_info(vm), top, size, version);
}

// --- EncryptionMarkerObserver ------------------------------------------------------
//
// class EncryptionMarkerObserver : WriteMarker, WriteObserver
// 0 vptr(WriteMarker), 8 vptr(WriteObserver), 16 VersionManager& vm,
// 24 last_seen_count, 32 calls_since_last_writer_observed.

pub(super) const EMO_SIZE: usize = 0x28;

#[repr(C)]
struct EmoVTable([*const u8; 7]);
unsafe impl Sync for EmoVTable {}

// WriteMarker / WriteObserver (util/aes_cryptor.hpp) have protected
// NON-virtual dtors, so the vtables hold no destructors:
// primary (WriteMarker): offset-to-top 0, ti, mark, unmark;
// secondary (WriteObserver at +8): offset-to-top -8, ti, no_concurrent_writer_seen.
static EMO_VTABLE: EmoVTable = EmoVTable([
    null(),
    null(),
    emo_mark as *const u8,
    emo_unmark as *const u8,
    usize::MAX.wrapping_sub(7) as *const u8, // -8
    null(),
    emo_no_concurrent_writer_seen_thunk as *const u8,
]);

/// `std::make_unique<EncryptionMarkerObserver>(*version_manager)`
pub(super) unsafe fn new_marker_observer(vm: *mut u8) -> *mut u8 {
    let p = operator_new(EMO_SIZE);
    *(p as *mut *const u8) = EMO_VTABLE.0.as_ptr().add(2).cast();
    *(p.add(8) as *mut *const u8) = EMO_VTABLE.0.as_ptr().add(6).cast();
    *fld::<*mut u8>(p, 16) = vm;
    *fld::<u64>(p, 24) = 0;
    *fld::<usize>(p, 32) = 0;
    p
}
/// `~unique_ptr<EncryptionMarkerObserver>` (final class, trivial dtor).
pub(super) unsafe fn marker_observer_delete(p: *mut u8) {
    operator_delete(p, EMO_SIZE)
}
/// The observer as `util::WriteObserver*`.
#[inline]
pub(super) unsafe fn marker_as_observer(p: *mut u8) -> *mut u8 {
    if p.is_null() { p } else { p.add(8) }
}

unsafe extern "C" fn emo_mark(this: *mut u8, pos: u64) {
    let vm = *fld::<*mut u8>(this, 16);
    let _i = StdLock::new(vm.add(VM_INFO_MUTEX));
    let info = vm_info(vm);
    (*(info.add(SI_WRITING_PAGE_OFFSET) as *const AtomicU64)).store(pos.wrapping_add(1), Ordering::SeqCst);
    (*(info.add(SI_WRITE_COUNTER) as *const AtomicU64)).fetch_add(1, Ordering::SeqCst);
}
unsafe extern "C" fn emo_unmark(this: *mut u8) {
    let vm = *fld::<*mut u8>(this, 16);
    let _i = StdLock::new(vm.add(VM_INFO_MUTEX));
    let info = vm_info(vm);
    (*(info.add(SI_WRITE_COUNTER) as *const AtomicU64)).fetch_add(1, Ordering::SeqCst);
    (*(info.add(SI_WRITING_PAGE_OFFSET) as *const AtomicU64)).store(0, Ordering::SeqCst);
}
unsafe extern "C" fn emo_no_concurrent_writer_seen(this: *mut u8) -> bool {
    let vm = *fld::<*mut u8>(this, 16);
    let (marked, count) = {
        let _i = StdLock::new(vm.add(VM_INFO_MUTEX));
        let info = vm_info(vm);
        let count = (*(info.add(SI_WRITE_COUNTER) as *const AtomicU64)).load(Ordering::SeqCst);
        let marked = (*(info.add(SI_WRITING_PAGE_OFFSET) as *const AtomicU64)).load(Ordering::SeqCst);
        (marked, count)
    };
    let mut page_may_have_been_written = marked != 0;
    if count != *fld::<u64>(this, 24) {
        page_may_have_been_written = true;
        *fld::<u64>(this, 24) = count;
    }
    if page_may_have_been_written {
        *fld::<usize>(this, 32) = 0;
        return false;
    }
    *fld::<usize>(this, 32) += 1;
    *fld::<usize>(this, 32) >= 5
}
unsafe extern "C" fn emo_no_concurrent_writer_seen_thunk(this: *mut u8) -> bool {
    emo_no_concurrent_writer_seen(this.sub(8))
}
