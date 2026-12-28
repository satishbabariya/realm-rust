//! `DB::open` (all four), `close`, `~DB`, `compact`, `write_copy`,
//! `create_new_history`, `upgrade_file_format`, `needs_file_format_upgrade`,
//! and the header-inline destructors db.o was the first to emit
//! (`DBOptions`, `BackupHandler`, `unique_ptr<SharedInfo>`).

use crate::history::handle::HistoryRef;
use super::*;
use crate::catch::{catch, catchable};
use crate::group::{
    default_table_writer_write_history, default_table_writer_write_names as dtw_write_names,
    default_table_writer_write_tables as dtw_write_tables,
};
use crate::interprocess_condvar::interprocess_condvar_dtor_d1 as ipc_condvar_d1;

extern "C-unwind" {
    #[link_name = "_ZNSt13random_device7_M_initERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn random_device_init(this: *mut u8, token: *const u8);
    #[link_name = "_ZNSt13random_device9_M_getvalEv"]
    fn random_device_getval(this: *mut u8) -> u32;
    #[link_name = "_ZNSt13random_device7_M_finiEv"]
    fn random_device_fini(this: *mut u8);
    #[link_name = "_ZN5realm5Group18set_history_schema_versionEi"]
    fn group_set_history_schema_version_dummy(this: *mut u8, v: i32);
}
extern "C" {
    #[link_name = "_ZTVN5realm5Group18DefaultTableWriterE"]
    static DEFAULT_TABLE_WRITER_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm5Group18DefaultTableWriterE"]
    static DEFAULT_TABLE_WRITER_TI: [u8; 0];
    fn pthread_cond_destroy(c: *mut u8) -> i32;
    fn pthread_mutex_destroy(m: *mut u8) -> i32;
}

catchable! {
    /// `realm::SlabAlloc::Retry`.
    struct Retry => realm_rs_db_catch_retry, "_ZTIN5realm9SlabAlloc5RetryE"
}
catchable! {
    /// `realm::InvalidDatabase`.
    struct InvalidDatabase: Exception => realm_rs_db_catch_invalid_database, "_ZTIN5realm15InvalidDatabaseE"
}
catchable! {
    /// `realm::FileAccessError`.
    struct FileAccessError: Exception => realm_rs_db_catch_file_access, "_ZTIN5realm15FileAccessErrorE"
}

// ---------------------------------------------------------------------------
// Small guards
// ---------------------------------------------------------------------------

struct CloseGuard(*mut u8);
impl Drop for CloseGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { file_close(self.0) }
        }
    }
}
struct UnlockGuard(*mut u8);
impl Drop for UnlockGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { file_rw_unlock(self.0) }
        }
    }
}
struct UnmapGuard(*mut u8);
impl Drop for UnmapGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { mapbase_unmap(self.0) }
        }
    }
}
/// `SlabAlloc::DetachGuard`
struct DetachGuard(*mut u8);
impl DetachGuard {
    fn release(&mut self) {
        self.0 = null_mut();
    }
}
impl Drop for DetachGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { slab_detach(self.0, 0) }
        }
    }
}
/// `std::unique_ptr<VersionManager>` local.
struct VmPtr(*mut u8);
impl Drop for VmPtr {
    fn drop(&mut self) {
        let p = core::mem::replace(&mut self.0, null_mut());
        if !p.is_null() {
            unsafe { vm_delete(p) }
        }
    }
}

/// `Group::get_logical_file_size(top)` (inline): the tagged value at index 2
/// when the top array has more than two entries, else 0.
unsafe fn logical_file_size(top: crate::abi::array::ArrayPtr) -> usize {
    if top.is_attached() && top.size() > 2 {
        (top.get(2) as u64 >> 1) as usize
    } else {
        0
    }
}

/// `alloc.get_baseline()` etc. are in db.rs; the version and history info
/// read through `_impl::GroupFriend` (an `Array top(alloc)` on the stack,
/// attached when `top_ref != 0`).
unsafe fn version_and_history_info(alloc: *mut u8, top_ref: usize, version: &mut u64, ht: &mut i32, hsv: &mut i32) {
    let mut top = crate::abi::array::stack_array(alloc);
    let t = top.ptr();
    if top_ref != 0 {
        t.init_from_ref(top_ref);
    }
    group_get_version_and_history_info(t.0.cast(), version, ht, hsv);
}

// ---------------------------------------------------------------------------
// DBOptions
// ---------------------------------------------------------------------------

/// `std::vector<T>` copy (trivially copyable T): exactly `size` bytes.
unsafe fn vec_copy(dst: *mut u8, src: *const u8) {
    let s = *fld::<*const u8>(src, 0);
    let e = *fld::<*const u8>(src, 8);
    let n = e as usize - s as usize;
    let p = if n != 0 {
        if n > isize::MAX as usize {
            throw_length_error(c"cannot create std::vector larger than max_size()".as_ptr().cast());
        }
        operator_new(n)
    } else {
        null_mut()
    };
    *fld::<*mut u8>(dst, 0) = p;
    *fld::<*mut u8>(dst, 8) = p;
    *fld::<*mut u8>(dst, 16) = p.wrapping_add(n);
    if n != 0 {
        core::ptr::copy_nonoverlapping(s, p, n);
    }
    *fld::<*mut u8>(dst, 8) = p.wrapping_add(n);
}
unsafe fn vec_free(v: *mut u8) {
    let s = *fld::<*mut u8>(v, 0);
    if !s.is_null() {
        operator_delete(s, *fld::<usize>(v, 16) - s as usize);
    }
}

/// `DBOptions options;` on the Rust stack. Create with `new`, bind, then
/// `init` in place (the `temp_dir` string may point into itself).
pub(crate) struct LocalOptions([u64; L::DBOptions_SIZE / 8], bool);
impl LocalOptions {
    pub(crate) fn new() -> Self {
        LocalOptions([0; L::DBOptions_SIZE / 8], false)
    }
    /// `DBOptions()`
    pub(crate) unsafe fn init(&mut self) {
        let p = self.ptr();
        *fld::<u16>(p, L::DBOptions_durability) = 0;
        *fld::<*const u8>(p, L::DBOptions_encryption_key) = null();
        *fld::<bool>(p, L::DBOptions_allow_file_format_upgrade) = true;
        *fld::<bool>(p, L::DBOptions_is_immutable) = false;
        *fld::<bool>(p, L::DBOptions_backup_at_file_format_change) = true;
        *fld::<bool>(p, L::DBOptions_no_create) = false;
        *fld::<bool>(p, L::DBOptions_enable_async_writes) = false;
        *fld::<bool>(p, L::DBOptions_clear_on_invalid_file) = false;
        options_init_members(p);
        self.1 = true;
    }
    #[inline]
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}

impl LocalOptions {
    /// `~DBOptions()` now, in place.
    pub(crate) fn destroy(&mut self) {
        if self.1 {
            self.1 = false;
            unsafe { dboptions_d1(self.ptr()) }
        }
    }
}
impl Drop for LocalOptions {
    fn drop(&mut self) {
        self.destroy()
    }
}

/// The remaining member initializers of `DBOptions()` (`temp_dir`, the two
/// version lists), on an options object whose scalars are set: run in
/// place, since the string may be short (self-pointing).
pub(super) unsafe fn options_init_members(p: *mut u8) {
    let td = p.add(L::DBOptions_temp_dir);
    std_string_from_bytes(td, s_bytes((&raw const DBOPTIONS_SYS_TMP_DIR).cast()));
    struct UndoTd(*mut u8);
    impl Drop for UndoTd {
        fn drop(&mut self) {
            unsafe { std_string_dispose(self.0) }
        }
    }
    let g = UndoTd(td);
    vec_copy(p.add(L::DBOptions_accepted_versions), crate::backup_restore::ACCEPTED_VERSIONS.as_ptr());
    struct UndoAv(*mut u8);
    impl Drop for UndoAv {
        fn drop(&mut self) {
            unsafe { vec_free(self.0) }
        }
    }
    let g2 = UndoAv(p.add(L::DBOptions_accepted_versions));
    vec_copy(p.add(L::DBOptions_to_be_deleted), crate::backup_restore::DELETE_VERSIONS.as_ptr());
    core::mem::forget(g2);
    core::mem::forget(g);
}

/// `DBOptions::~DBOptions()`
#[export_name = "_ZN5realm9DBOptionsD2Ev"]
pub unsafe extern "C" fn dboptions_d2(p: *mut u8) {
    vec_free(p.add(L::DBOptions_to_be_deleted));
    vec_free(p.add(L::DBOptions_accepted_versions));
    std_string_dispose(p.add(L::DBOptions_temp_dir));
    let cb = *fld::<*mut u8>(p, L::DBOptions_logger + 8);
    if !cb.is_null() {
        sp_release(cb);
    }
    let f = p.add(L::DBOptions_upgrade_callback);
    if !(*fld::<*const u8>(f, 16)).is_null() {
        let mgr: unsafe extern "C" fn(*mut u8, *const u8, i32) -> bool = core::mem::transmute(*fld::<*const u8>(f, 16));
        mgr(f, f, 3);
    }
}
#[export_name = "_ZN5realm9DBOptionsD1Ev"]
pub unsafe extern "C" fn dboptions_d1(p: *mut u8) {
    dboptions_d2(p)
}

// ---------------------------------------------------------------------------
// BackupHandler (implicit destructor)
// ---------------------------------------------------------------------------

#[export_name = "_ZN5realm13BackupHandlerD2Ev"]
pub unsafe extern "C" fn backup_handler_d2(b: *mut u8) {
    let lg = *fld::<*mut u8>(b, L::BackupHandler_m_logger);
    if !lg.is_null() {
        let f: unsafe extern "C" fn(*mut u8) = core::mem::transmute(vfn(lg, 8));
        f(lg);
    }
    vec_free(b.add(L::BackupHandler_m_delete_versions));
    vec_free(b.add(L::BackupHandler_m_accepted_versions));
    std_string_dispose(b.add(L::BackupHandler_m_prefix));
    std_string_dispose(b.add(L::BackupHandler_m_path));
}
#[export_name = "_ZN5realm13BackupHandlerD1Ev"]
pub unsafe extern "C" fn backup_handler_d1(b: *mut u8) {
    backup_handler_d2(b)
}

/// A constructed `BackupHandler` local.
struct LocalBackup([u64; L::BackupHandler_SIZE / 8], bool);
impl LocalBackup {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    fn destroy(&mut self) {
        if self.1 {
            self.1 = false;
            unsafe { backup_handler_d1(self.0.as_mut_ptr().cast()) }
        }
    }
}
impl Drop for LocalBackup {
    fn drop(&mut self) {
        self.destroy()
    }
}

// ---------------------------------------------------------------------------
// SharedInfo destruction (`std::unique_ptr<SharedInfo>`)
// ---------------------------------------------------------------------------

/// `~SharedInfo()`: the five condition variables and three mutexes, last
/// member first.
unsafe fn shared_info_destroy(info: *mut u8) {
    for off in [SI_PICK_NEXT_WRITER, SI_NEW_COMMIT_AVAILABLE, SI_DAEMON_BECOMES_READY, SI_WORK_TO_DO, SI_ROOM_TO_WRITE] {
        let r = pthread_cond_destroy(info.add(off));
        if r != 0 {
            crate::thread::condvar_destroy_failed(r);
        }
    }
    for off in [SI_SHARED_VERSIONLIST_MUTEX, SI_SHARED_CONTROLMUTEX, SI_SHARED_WRITEMUTEX] {
        let r = pthread_mutex_destroy(info.add(off));
        if r != 0 {
            crate::thread::mutex_destroy_failed(r);
        }
    }
}

/// `std::unique_ptr<DB::SharedInfo>::~unique_ptr()`
#[export_name = "_ZNSt10unique_ptrIN5realm2DB10SharedInfoESt14default_deleteIS2_EED2Ev"]
pub unsafe extern "C" fn shared_info_unique_ptr_d2(p: *mut u8) {
    let info = *fld::<*mut u8>(p, 0);
    if !info.is_null() {
        shared_info_destroy(info);
        operator_delete(info, SI_SIZE);
    }
}
#[export_name = "_ZNSt10unique_ptrIN5realm2DB10SharedInfoESt14default_deleteIS2_EED1Ev"]
pub unsafe extern "C" fn shared_info_unique_ptr_d1(p: *mut u8) {
    shared_info_unique_ptr_d2(p)
}
/// `m_in_memory_info.reset()`
unsafe fn in_memory_info_reset(db: *mut u8) {
    let info = core::mem::replace(&mut *fld::<*mut u8>(db, L::DB_m_in_memory_info), null_mut());
    if !info.is_null() {
        shared_info_destroy(info);
        operator_delete(info, SI_SIZE);
    }
}

// ---------------------------------------------------------------------------
// DB::open(path, options)
// ---------------------------------------------------------------------------

const MIN_STD_RAND_M: u64 = 0x7fff_ffff;

/// `std::default_random_engine` (`minstd_rand0`)
struct MinStdRand0(u64);
impl MinStdRand0 {
    fn next(&mut self) -> u64 {
        self.0 = (self.0 * 16807) % MIN_STD_RAND_M;
        self.0
    }
    fn seed(&mut self, s: u64) {
        let x = s % MIN_STD_RAND_M;
        self.0 = if x == 0 { 1 } else { x };
    }
}

/// `std::random_device r; r()`.
unsafe fn random_device_value() -> u32 {
    let mut rd = [0u64; 5000 / 8];
    let p: *mut u8 = rd.as_mut_ptr().cast();
    {
        let mut token = LocalString::from_bytes(b"default");
        random_device_init(p, token.ptr());
        token.destroy();
    }
    struct Fini(*mut u8);
    impl Drop for Fini {
        fn drop(&mut self) {
            unsafe { random_device_fini(self.0) }
        }
    }
    let g = Fini(p);
    let v = random_device_getval(p);
    drop(g);
    v
}

/// `throw IncompatibleLockFile(path, util::format(fmt, a, b))`
unsafe fn throw_lockfile(path: *const u8, fmt: &core::ffi::CStr, a: Printable, b: Printable) -> ! {
    let mut m = LocalString::format(fmt, &[a, b]);
    crate::exceptions::throw_incompatible_lock_file(&*path.cast(), &*m.ptr().cast())
}
unsafe fn throw_histories(path: *const u8, fmt: &core::ffi::CStr, values: &[Printable]) -> ! {
    let mut m = LocalString::format(fmt, values);
    crate::exceptions::throw_incompatible_histories(&*m.ptr().cast(), &*path.cast())
}

/// `set_shared_part(info->X, lockfile_prefix, "name", options.temp_dir)` for
/// an `InterprocessCondVar`: the three by-value strings are constructed
/// right to left and destroyed in reverse.
unsafe fn condvar_set_shared_part(cv: *mut u8, shared: *mut u8, prefix: *const u8, name: &[u8], temp_dir: *const u8) {
    let mut t = LocalString::from_bytes(s_bytes(temp_dir));
    let mut n = LocalString::from_bytes(name);
    let mut p = LocalString::from_bytes(s_bytes(prefix));
    crate::interprocess_condvar::interprocess_condvar_set_shared_part(cv, shared, p.ptr(), n.ptr(), t.ptr());
    p.destroy();
    n.destroy();
    t.destroy();
}

/// `InterprocessMutex::set_shared_part(shared, path, "name")`: the name
/// string temporary (short, no heap) is built and destroyed.
unsafe fn mutex_set_shared_part(m: *mut u8, shared: *mut u8) {
    ipc_mutex_set_shared_part(m, shared);
}

enum Step {
    Retry,
    Done,
}

/// `void DB::open(const std::string& path, const DBOptions& options)`
#[export_name = "_ZN5realm2DB4openERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_open(this: *mut u8, path: *const u8, options: *const u8) {
    s_copy_assign(this.add(L::DB_m_db_path), s_bytes(path));
    let ologger = options.add(L::DBOptions_logger) as *const [*mut u8; 2];
    if !(*ologger)[0].is_null() {
        async_helper::set_logger_part(this, ologger);
    }
    let repl = db_replication(this);
    if !repl.is_null() {
        repl_set_logger(repl, db_logger(this));
    }
    let logger = db_logger(this);
    if !logger.is_null() {
        logger_log(logger, LEVEL_DETAIL, c"Open file: %1", &[p_string(path)]);
    }
    let alloc = db_alloc(this);
    let mut top_ref: usize = 0;

    if *fld::<bool>(options, L::DBOptions_is_immutable) {
        let mut cfg = [0u64; 2];
        let c: *mut u8 = cfg.as_mut_ptr().cast();
        *fld::<bool>(c, L::SlabAlloc_Config_read_only) = true;
        *fld::<bool>(c, L::SlabAlloc_Config_no_create) = true;
        *fld::<*const u8>(c, L::SlabAlloc_Config_encryption_key) = *fld::<*const u8>(options, L::DBOptions_encryption_key);
        top_ref = slab_attach_file(alloc, path, c, null_mut());
        let mut dg = DetachGuard(alloc);
        group_read_only_version_check(alloc, top_ref, path);
        set_fake_read_lock(this, top_ref as u64, slab_get_baseline(alloc) as u64);
        dg.release();
        return;
    }
    let mut lockfile_path = super::core_file(path, CORE_LOCK);
    let mut coordination_dir = super::core_file(path, CORE_MANAGEMENT);
    let mut lockfile_prefix = LocalString::concat(coordination_dir.bytes(), b"/access_control");
    alloc_set_read_only(alloc, false);

    let mut openers_hist_type = 0;
    let mut openers_hist_schema_version = 0;
    if !repl.is_null() {
        openers_hist_type = repl_get_history_type(repl);
        openers_hist_schema_version = repl_get_history_schema_version(repl);
    }

    let mut current_file_format_version: i32 = 0;
    let mut target_file_format_version: i32 = 0;
    let mut stored_hist_schema_version: i32 = -1;

    let mut retries_left: i32 = 10;
    let mut random_gen = MinStdRand0(1);
    let file = this.add(L::DB_m_file);
    let file_map = this.add(L::DB_m_file_map);
    loop {
        if retries_left < 10 {
            if retries_left == 9 {
                let v = random_device_value();
                random_gen.seed(v as u64);
            }
            let max_delay = ((10 - retries_left) * 10) as i64 as u64;
            let msecs = random_gen.next() % max_delay;
            millisleep(msecs);
        }

        let step = (|| -> Step {
            file_open(file, lockfile_path.bytes(), L::File_access_ReadWrite, L::File_create_Auto, 0);
            let mut fcg = CloseGuard(file);
            if file_try_rw_lock_exclusive(file) {
                let _ulg = UnlockGuard(file);
                file_resize(file, 0);
                file_prealloc_raw(file, SI_SIZE as i64);
                mapbase_map(file_map, file, L::File_access_ReadWrite, SI_SIZE, 0, null_mut());
                let _fug = UnmapGuard(file_map);
                let info = *fld::<*mut u8>(file_map, 0);
                shared_info_construct(
                    info,
                    *fld::<u16>(options, L::DBOptions_durability) as i32,
                    openers_hist_type,
                    openers_hist_schema_version,
                );
                (*(info as *const core::sync::atomic::AtomicU8)).swap(1, Ordering::SeqCst);
            }
            file_rw_lock(file, i32::from(false), i32::from(false));
            let mut ulg = UnlockGuard(file);
            try_make_dir(coordination_dir.ptr());

            let mut info_size = SI_SIZE;
            {
                let file_size = file_get_size_raw(file);
                if file_size < SI_SIZE as i64 {
                    if file_size == 0 {
                        return Step::Retry;
                    }
                    info_size = file_size as usize;
                }
            }
            mapbase_map(file_map, file, L::File_access_ReadWrite, info_size, 0, null_mut());
            let mut fug_1 = UnmapGuard(file_map);
            let info = *fld::<*mut u8>(file_map, 0);
            if *info.add(SI_INIT_COMPLETE) == 0 {
                return Step::Retry;
            }
            if info_size < SI_SIZE {
                if retries_left != 0 {
                    retries_left -= 1;
                    return Step::Retry;
                }
                throw_lockfile(
                    path,
                    c"Architecture mismatch: SharedInfo size is %1 but should be %2.",
                    p_uint(info_size as u64),
                    p_uint(SI_SIZE as u64),
                );
            }
            let siv = *fld::<u16>(info, SI_SHARED_INFO_VERSION);
            if siv != G_SHARED_INFO_VERSION {
                if retries_left != 0 {
                    retries_left -= 1;
                    return Step::Retry;
                }
                throw_lockfile(
                    path,
                    c"Version mismatch: SharedInfo version is %1 but should be %2.",
                    p_uint(siv as u64),
                    p_uint(G_SHARED_INFO_VERSION as u64),
                );
            }
            let som = *info.add(SI_SIZE_OF_MUTEX);
            if som as usize != L::IpcMutexShared_SIZE {
                if retries_left != 0 {
                    retries_left -= 1;
                    return Step::Retry;
                }
                throw_lockfile(
                    path,
                    c"Architecture mismatch: Mutex size is %1 but should be %2.",
                    p_uint(som as u64),
                    p_uint(L::IpcMutexShared_SIZE as u64),
                );
            }
            let soc = *info.add(SI_SIZE_OF_CONDVAR);
            if soc as usize != L::IpcCondVarShared_SIZE {
                if retries_left != 0 {
                    retries_left -= 1;
                    return Step::Retry;
                }
                throw_lockfile(
                    path,
                    c"Architecture mismatch: Condition variable size is %1 but should be %2.",
                    p_uint(soc as u64),
                    p_uint(L::IpcCondVarShared_SIZE as u64),
                );
            }
            mutex_set_shared_part(db_writemutex(this), info.add(SI_SHARED_WRITEMUTEX));
            mutex_set_shared_part(db_controlmutex(this), info.add(SI_SHARED_CONTROLMUTEX));
            mutex_set_shared_part(this.add(L::DB_m_versionlist_mutex), info.add(SI_SHARED_VERSIONLIST_MUTEX));

            if !crate::thread::robust_mutex_is_valid(*fld::<*mut u8>(db_controlmutex(this), 0)) {
                let mut m = LocalString::from_bytes(
                    b"Control mutex is invalid. This suggests that incompatible pthread libraries are in use.",
                );
                crate::exceptions::throw_incompatible_lock_file(&*path.cast(), &*m.ptr().cast());
            }

            {
                let _lock = ipc_lock_guard(db_controlmutex(this));
                let mut version_manager = VmPtr(new_file_version_manager(file, this.add(L::DB_m_versionlist_mutex)));

                let begin_new_session = *fld::<u32>(info, SI_NUM_PARTICIPANTS) == 0;
                let dura = *fld::<u16>(options, L::DBOptions_durability);
                let mut cfg = [0u64; 2];
                let c: *mut u8 = cfg.as_mut_ptr().cast();
                *fld::<*const u8>(c, L::SlabAlloc_Config_encryption_key) = *fld::<*const u8>(options, L::DBOptions_encryption_key);
                *fld::<bool>(c, L::SlabAlloc_Config_is_shared) = true;
                *fld::<bool>(c, L::SlabAlloc_Config_read_only) = false;
                *fld::<bool>(c, L::SlabAlloc_Config_no_create) =
                    if begin_new_session { *fld::<bool>(options, L::DBOptions_no_create) } else { true };
                *fld::<bool>(c, L::SlabAlloc_Config_skip_validate) = !begin_new_session;
                *fld::<bool>(c, L::SlabAlloc_Config_session_initiator) = begin_new_session;
                *fld::<bool>(c, L::SlabAlloc_Config_clear_file) = dura == 1 && begin_new_session;
                *fld::<bool>(c, L::SlabAlloc_Config_clear_file_on_error) = *fld::<bool>(options, L::DBOptions_clear_on_invalid_file);
                *fld::<bool>(c, L::SlabAlloc_Config_disable_sync) = dura == 1 || dura == 2;

                // m_marker_observer = std::make_unique<EncryptionMarkerObserver>(*version_manager)
                let mo = new_marker_observer(version_manager.0);
                let old = core::mem::replace(&mut *fld::<*mut u8>(this, L::DB_m_marker_observer), mo);
                if !old.is_null() {
                    marker_observer_delete(old);
                }
                let mut tr_ref = 0usize;
                if catch::<Retry>(|| tr_ref = slab_attach_file(alloc, path, c, marker_as_observer(mo)), |_| ()) {
                    return Step::Retry;
                }
                top_ref = tr_ref;

                current_file_format_version = slab_get_committed_file_format_version(alloc);
                target_file_format_version =
                    group_get_target_file_format_version_for_session(current_file_format_version, openers_hist_type);
                let mut backup = LocalBackup([0; L::BackupHandler_SIZE / 8], false);
                backup_handler_c1(
                    backup.ptr(),
                    path,
                    options.add(L::DBOptions_accepted_versions),
                    options.add(L::DBOptions_to_be_deleted),
                );
                backup.1 = true;
                if backup_must_restore_from_backup(backup.ptr(), current_file_format_version) {
                    slab_detach(alloc, 0);
                    backup_restore_from_backup(backup.ptr());
                    return Step::Retry;
                }
                backup_cleanup_backups(backup.ptr());

                let mut alloc_detach_guard = DetachGuard(alloc);

                if top_ref != 0 {
                    let tr = top_ref;
                    catch::<InvalidDatabase>(
                        || {
                            let mut top = crate::abi::array::stack_array(alloc);
                            let t = top.ptr();
                            t.init_from_ref(tr);
                            group_validate_top_array(t.0.cast(), alloc, 0, 0, 0, 0);
                        },
                        |e| {
                            let p = e.as_ptr().add(L::FileAccessError_m_path);
                            if s_len(p) == 0 {
                                rethrow_invalid_database_with_path(e.what(), path);
                            }
                            e.rethrow();
                        },
                    );
                }
                if *fld::<bool>(options, L::DBOptions_backup_at_file_format_change) {
                    backup_realm_if_needed(backup.ptr(), current_file_format_version, target_file_format_version);
                }
                let file_format_ok = if current_file_format_version == 0 {
                    top_ref == 0
                } else {
                    backup_is_accepted_file_format(backup.ptr(), current_file_format_version)
                };
                if !file_format_ok {
                    crate::exceptions::throw_unsupported_file_format_version(current_file_format_version);
                }

                if begin_new_session {
                    let mut version: u64 = 0;
                    let mut stored_hist_type: i32 = 0;
                    version_and_history_info(alloc, top_ref, &mut version, &mut stored_hist_type, &mut stored_hist_schema_version);
                    let type_name = || {
                        let v = replication_history_type_name(stored_hist_type);
                        p_bytes(core::slice::from_raw_parts(v, libc::strlen(v)))
                    };
                    match openers_hist_type {
                        0 => {
                            if stored_hist_type != 0 {
                                throw_histories(
                                    path,
                                    c"Realm file at path '%1' has history type '%2', but is being opened with replication disabled.",
                                    &[p_string(path), type_name()],
                                );
                            }
                        }
                        2 => {
                            if stored_hist_type != 2 && stored_hist_type != 0 {
                                throw_histories(
                                    path,
                                    c"Realm file at path '%1' has history type '%2', but is being opened in local history mode.",
                                    &[p_string(path), type_name()],
                                );
                            }
                        }
                        3 => {
                            if stored_hist_type != 3 && top_ref != 0 {
                                throw_histories(
                                    path,
                                    c"Realm file at path '%1' has history type '%2', but is being opened in synchronized history mode.",
                                    &[p_string(path), type_name()],
                                );
                            }
                        }
                        4 => {
                            if stored_hist_type != 4 && top_ref != 0 {
                                throw_histories(
                                    path,
                                    c"Realm file at path '%1' has history type '%2', but is being opened in server history mode.",
                                    &[p_string(path), type_name()],
                                );
                            }
                        }
                        _ => {}
                    }
                    if stored_hist_schema_version > openers_hist_schema_version {
                        throw_histories(
                            path,
                            c"Unexpected future history schema version %1, current schema %2",
                            &[p_int(stored_hist_schema_version as i64), p_int(openers_hist_schema_version as i64)],
                        );
                    }
                    let need_hist_schema_upgrade = stored_hist_schema_version < openers_hist_schema_version && top_ref != 0;
                    if need_hist_schema_upgrade && !repl_is_upgradable_history_schema(db_replication(this), stored_hist_schema_version) {
                        throw_histories(
                            path,
                            c"Nonupgradable history schema %1, current schema %2",
                            &[p_int(stored_hist_schema_version as i64), p_int(openers_hist_schema_version as i64)],
                        );
                    }
                    let need_file_format_upgrade = current_file_format_version < target_file_format_version && top_ref != 0;
                    if !*fld::<bool>(options, L::DBOptions_allow_file_format_upgrade)
                        && (need_hist_schema_upgrade || need_file_format_upgrade)
                    {
                        crate::exceptions::throw_file_format_upgrade_required(&*this.add(L::DB_m_db_path).cast());
                    }

                    slab_convert_from_streaming_form(alloc, top_ref);
                    let mut changed = false;
                    if catch::<Retry>(|| changed = slab_align_filesize_for_mmap(alloc, top_ref, c), |_| ()) || changed {
                        return Step::Retry;
                    }
                    if !(*fld::<*const u8>(options, L::DBOptions_encryption_key)).is_null() {
                        *fld::<u64>(info, SI_SESSION_INITIATOR_PID) = libc::getpid() as i64 as u64;
                    }
                    *info.add(SI_FILE_FORMAT_VERSION) = target_file_format_version as u8;
                    si_atomic_u64(info, SI_NUMBER_OF_VERSIONS).swap(1, Ordering::SeqCst);
                    *fld::<u64>(info, SI_LATEST_VERSION_NUMBER) = version;
                    slab_init_mapping_management(alloc, version);
                    let mut file_size: usize = 24;
                    if top_ref != 0 {
                        let mut top = crate::abi::array::stack_array(alloc);
                        let t = top.ptr();
                        t.init_from_ref(top_ref);
                        file_size = logical_file_size(t);
                    }
                    vm_init_versioning(version_manager.0, top_ref as u64, file_size as u64, version);
                } else {
                    if *fld::<u16>(info, SI_DURABILITY) != dura {
                        throw_runtime_error(crate::error_codes::code::IncompatibleSession, b"Durability not consistent");
                    }
                    if *info.add(SI_HISTORY_TYPE) as i8 as i32 != openers_hist_type {
                        throw_runtime_error(crate::error_codes::code::IncompatibleSession, b"History type not consistent");
                    }
                    if *fld::<u16>(info, SI_HISTORY_SCHEMA_VERSION) as i32 != openers_hist_schema_version {
                        throw_runtime_error(crate::error_codes::code::IncompatibleSession, b"History schema version not consistent");
                    }
                    let ffv = *info.add(SI_FILE_FORMAT_VERSION) as i32;
                    if ffv != target_file_format_version {
                        throw_lockfile(
                            path,
                            c"Version mismatch: File format version is %1 but should be %2.",
                            p_int(ffv as i64),
                            p_int(target_file_format_version as i64),
                        );
                    }
                    slab_init_mapping_management(alloc, *fld::<u64>(info, SI_LATEST_VERSION_NUMBER));
                }

                let temp_dir = options.add(L::DBOptions_temp_dir);
                condvar_set_shared_part(
                    this.add(L::DB_m_new_commit_available),
                    info.add(SI_NEW_COMMIT_AVAILABLE),
                    lockfile_prefix.ptr(),
                    b"new_commit",
                    temp_dir,
                );
                condvar_set_shared_part(
                    this.add(L::DB_m_pick_next_writer),
                    info.add(SI_PICK_NEXT_WRITER),
                    lockfile_prefix.ptr(),
                    b"pick_writer",
                    temp_dir,
                );
                *fld::<u32>(info, SI_NUM_PARTICIPANTS) += 1;
                *fld::<*mut u8>(this, L::DB_m_info) = info;
                let vm = core::mem::replace(&mut version_manager.0, null_mut());
                let old = core::mem::replace(&mut *fld::<*mut u8>(this, L::DB_m_version_manager), vm);
                if !old.is_null() {
                    vm_delete(old);
                }
                alloc_detach_guard.release();
                fug_1.0 = null_mut();
                fcg.0 = null_mut();
                backup.destroy();
            }
            ulg.0 = null_mut();
            Step::Done
        })();
        match step {
            Step::Retry => continue,
            Step::Done => break,
        }
    }

    let logger = db_logger(this);
    if !logger.is_null() {
        let info = db_info(this);
        logger_log(logger, LEVEL_DEBUG, c"   Number of participants: %1", &[p_uint(*fld::<u32>(info, SI_NUM_PARTICIPANTS) as u64)]);
        let d: &[u8] = match *fld::<u16>(options, L::DBOptions_durability) {
            0 => b"Full",
            1 => b"MemOnly",
            2 => b"Unsafe",
            _ => b"",
        };
        logger_log(logger, LEVEL_DEBUG, c"   Durability: %1", &[p_bytes(d)]);
        let k: &[u8] = if (*fld::<*const u8>(options, L::DBOptions_encryption_key)).is_null() { b"no" } else { b"yes" };
        logger_log(logger, LEVEL_DEBUG, c"   EncryptionKey: %1", &[p_bytes(k)]);
        if would_log(logger, logger_category(logger), LEVEL_DEBUG) {
            if top_ref != 0 {
                let mut top = crate::abi::array::stack_array(alloc);
                let t = top.ptr();
                t.init_from_ref(top_ref);
                let file_size = logical_file_size(t);
                let history_size = group_get_history_size(t.0.cast());
                let free_space_size = group_get_free_space_size(t.0.cast());
                logger_log(logger, LEVEL_DEBUG, c"   File size: %1", &[p_uint(file_size as u64)]);
                logger_log(
                    logger,
                    LEVEL_DEBUG,
                    c"   User data size: %1",
                    &[p_uint((file_size as u64).wrapping_sub(free_space_size as u64 + history_size as u64))],
                );
                logger_log(logger, LEVEL_DEBUG, c"   Free space size: %1", &[p_uint(free_space_size as u64)]);
                logger_log(logger, LEVEL_DEBUG, c"   History size: %1", &[p_uint(history_size as u64)]);
            } else {
                logger_log(logger, LEVEL_DEBUG, c"   Empty file", &[]);
            }
        }
    }

    // Upgrade file format and/or history schema; on any exception close().
    {
        struct CloseOnThrow(*mut u8);
        impl Drop for CloseOnThrow {
            fn drop(&mut self) {
                unsafe { db_close(self.0, (false) as u32) }
            }
        }
        let g = CloseOnThrow(this);
        if stored_hist_schema_version == -1 {
            let tr = super::txn::start_read_local(this);
            stored_hist_schema_version = group_get_history_schema_version(tr.get());
            drop(tr);
        }
        if current_file_format_version == 0 {
            *fld::<i32>(this, L::DB_m_file_format_version) = target_file_format_version;
        } else {
            *fld::<i32>(this, L::DB_m_file_format_version) = current_file_format_version;
            db_upgrade_file_format(
                this,
                (*fld::<bool>(options, L::DBOptions_allow_file_format_upgrade)) as u32,
                target_file_format_version,
                stored_hist_schema_version,
                openers_hist_schema_version,
            );
        }
        core::mem::forget(g);
    }
    alloc_set_read_only(alloc, true);
    lockfile_prefix.destroy();
    coordination_dir.destroy();
    lockfile_path.destroy();
}

/// `throw InvalidDatabase(e.what(), path);` from inside the handler.
unsafe fn rethrow_invalid_database_with_path(what: &core::ffi::CStr, path: *const u8) -> ! {
    let pe = PendingException::new(L::InvalidDatabase_SIZE);
    let mut msg = LocalString::from_bytes(what.to_bytes());
    crate::exceptions::invalid_database_construct(pe.ptr(), msg.bytes(), &*path.cast());
    msg.destroy();
    unsafe extern "C" fn d1(p: *mut u8) {
        crate::exceptions::InvalidDatabase::d1(p)
    }
    pe.throw(crate::exceptions::InvalidDatabase::TI.as_ptr().cast(), d1)
}

/// `m_fake_read_lock_if_immutable = ReadLockInfo::make_fake(top_ref, size)`
unsafe fn set_fake_read_lock(this: *mut u8, top_ref: u64, file_size: u64) {
    let p = operator_new(L::RLI_SIZE);
    *fld::<u64>(p, L::RLI_m_version) = 1;
    *fld::<u64>(p, L::RLI_m_reader_idx) = 0;
    *fld::<u64>(p, L::RLI_m_top_ref) = top_ref;
    *fld::<u64>(p, L::RLI_m_file_size) = file_size;
    *fld::<u32>(p, L::RLI_m_type) = RL_LIVE as u32;
    let old = core::mem::replace(&mut *fld::<*mut u8>(this, L::DB_m_fake_read_lock_if_immutable), p);
    if !old.is_null() {
        operator_delete(old, L::RLI_SIZE);
    }
}

/// `void DB::open(BinaryData buffer, bool take_ownership)`
#[export_name = "_ZN5realm2DB4openENS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn db_open_buffer(this: *mut u8, data: *const u8, size: usize, take_ownership: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let take_ownership: bool = take_ownership as u8 != 0;
    let alloc = db_alloc(this);
    let top_ref = slab_attach_buffer(alloc, data, size);
    set_fake_read_lock(this, top_ref as u64, size as u64);
    if take_ownership {
        // SlabAlloc::own_buffer() (inline; its asserts are compiled out)
        *fld::<i32>(alloc, L::SlabAlloc_m_attach_mode) = L::SlabAlloc_attach_OwnedBuffer;
    }
}

/// `void DB::open(Replication& repl, const std::string& file, const DBOptions& options)`
#[export_name = "_ZN5realm2DB4openERNS_11ReplicationERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_open_repl(this: *mut u8, repl: *mut u8, file: *const u8, options: *const u8) {
    repl_initialize(repl, this);
    *fld::<*mut u8>(this, L::DB_m_replication) = repl;
    db_open(this, file, options);
}

/// `void DB::open(Replication& repl, const DBOptions& options)` (in memory)
#[export_name = "_ZN5realm2DB4openERNS_11ReplicationERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_open_in_memory(this: *mut u8, repl: *mut u8, options: *const u8) {
    repl_initialize(repl, this);
    *fld::<*mut u8>(this, L::DB_m_replication) = repl;
    let alloc = db_alloc(this);
    slab_init_in_memory_buffer(alloc);
    let ologger = options.add(L::DBOptions_logger) as *const [*mut u8; 2];
    if !(*ologger)[0].is_null() {
        async_helper::set_logger_part(this, ologger);
    }
    repl_set_logger(repl, db_logger(this));
    let logger = db_logger(this);
    if !logger.is_null() {
        logger_log(logger, LEVEL_DETAIL, c"Open memory-only realm", &[]);
    }
    let hist_type = repl_get_history_type(repl);
    let hsv = repl_get_history_schema_version(repl);
    let info = operator_new(SI_SIZE);
    {
        struct Free(*mut u8);
        impl Drop for Free {
            fn drop(&mut self) {
                unsafe { operator_delete(self.0, SI_SIZE) }
            }
        }
        let g = Free(info);
        shared_info_construct(info, 1, hist_type, hsv);
        core::mem::forget(g);
    }
    in_memory_info_reset(this);
    *fld::<*mut u8>(this, L::DB_m_in_memory_info) = info;
    let temp_dir = options.add(L::DBOptions_temp_dir);
    let mut empty = LocalString::from_bytes(b"");
    mutex_set_shared_part(db_writemutex(this), info.add(SI_SHARED_WRITEMUTEX));
    mutex_set_shared_part(db_controlmutex(this), info.add(SI_SHARED_CONTROLMUTEX));
    condvar_set_shared_part(this.add(L::DB_m_new_commit_available), info.add(SI_NEW_COMMIT_AVAILABLE), empty.ptr(), b"new_commit", temp_dir);
    condvar_set_shared_part(this.add(L::DB_m_pick_next_writer), info.add(SI_PICK_NEXT_WRITER), empty.ptr(), b"pick_writer", temp_dir);
    empty.destroy();
    mutex_set_shared_part(this.add(L::DB_m_versionlist_mutex), info.add(SI_SHARED_VERSIONLIST_MUTEX));

    let target = group_get_target_file_format_version_for_session(0, hist_type) as u8;
    *info.add(SI_FILE_FORMAT_VERSION) = target;
    si_atomic_u64(info, SI_NUMBER_OF_VERSIONS).swap(1, Ordering::SeqCst);
    *fld::<u64>(info, SI_LATEST_VERSION_NUMBER) = 1;
    vl_init_versioning(info, 0, slab_get_baseline(alloc) as u64, 1);
    *fld::<u32>(info, SI_NUM_PARTICIPANTS) += 1;
    let vm = new_in_memory_version_manager(info, this.add(L::DB_m_versionlist_mutex));
    let old = core::mem::replace(&mut *fld::<*mut u8>(this, L::DB_m_version_manager), vm);
    if !old.is_null() {
        vm_delete(old);
    }
    *fld::<i32>(this, L::DB_m_file_format_version) = target as i32;
    *fld::<*mut u8>(this, L::DB_m_info) = info;
    alloc_set_read_only(alloc, true);
}

// ---------------------------------------------------------------------------
// create_new_history
// ---------------------------------------------------------------------------

/// `void DB::create_new_history(Replication& repl)`
#[export_name = "_ZN5realm2DB18create_new_historyERNS_11ReplicationE"]
pub unsafe extern "C-unwind" fn db_create_new_history(this: *mut u8, repl: *mut u8) {
    let old_repl = db_replication(this);
    struct Restore(*mut u8, *mut u8);
    impl Drop for Restore {
        fn drop(&mut self) {
            unsafe { *fld::<*mut u8>(self.0, L::DB_m_replication) = self.1 }
        }
    }
    let g = Restore(this, old_repl);
    repl_initialize(repl, this);
    *fld::<*mut u8>(this, L::DB_m_replication) = repl;
    let tr = super::txn::start_write_local(this);
    group_clear_history(tr.get());
    let source = crate::group::handle::Group::from_ptr(tr.get()).expect("the transaction is not null");
    let new_history = crate::replication::handle::Replication::from_ptr(repl).expect("the history is not null");
    transaction_replicate(source, tr.get(), new_history);
    transaction_commit(tr.get());
    drop(tr);
    core::mem::forget(g);
}

/// `void DB::create_new_history(std::unique_ptr<Replication> repl)`
#[export_name = "_ZN5realm2DB18create_new_historyESt10unique_ptrINS_11ReplicationESt14default_deleteIS2_EE"]
pub unsafe extern "C-unwind" fn db_create_new_history_unique(this: *mut u8, repl: *mut *mut u8) {
    db_create_new_history(this, *repl);
    let r = core::mem::replace(&mut *repl, null_mut());
    let old = core::mem::replace(&mut *fld::<*mut u8>(this, L::DB_m_history), r);
    if !old.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(old, 8));
        f(old);
    }
}

// ---------------------------------------------------------------------------
// compact / write_copy
// ---------------------------------------------------------------------------

/// `Group::DefaultTableWriter writer(should_write_history)` in a 24-byte
/// buffer (vptr, m_group, m_should_write_history).
unsafe fn default_table_writer(buf: &mut [u64; 3], vtable: *const u8, history: bool) -> *mut u8 {
    let w: *mut u8 = buf.as_mut_ptr().cast();
    *(w as *mut *const u8) = vtable;
    *fld::<*const u8>(w, 8) = null();
    *fld::<bool>(w, 16) = history;
    w
}

/// `bool DB::compact(bool bump_version_number, std::optional<const char*> output_encryption_key)`
#[export_name = "_ZN5realm2DB7compactEbSt8optionalIPKcE"]
pub unsafe extern "C-unwind" fn db_compact(this: *mut u8, bump_version_number: u32, key: *const u8, key_set: u32) -> bool {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let bump_version_number: bool = bump_version_number as u8 != 0;
    let key_set: bool = key_set as u8 != 0;
    let mut tmp_path = LocalString::concat(s_bytes(this.add(L::DB_m_db_path)), b".tmp_compaction_space");
    if !db_is_attached(this) {
        let mut m = LocalString::concat(s_bytes(this.add(L::DB_m_db_path)), b": compact must be done on an open/attached DB");
        throw_exception_str(crate::error_codes::code::IllegalOperation, m.ptr());
    }
    let info = db_info(this);
    let dura = si_durability(info);
    let mut key_buffer: *mut u8 = null_mut();
    struct KeyBuf(*mut *mut u8);
    impl Drop for KeyBuf {
        fn drop(&mut self) {
            unsafe {
                if !(*self.0).is_null() {
                    operator_delete_array(*self.0);
                }
            }
        }
    }
    let _kb = KeyBuf(&mut key_buffer);
    let mut write_key: *const u8 = null();
    if key_set {
        if !key.is_null() {
            write_key = key;
        }
    } else {
        let enc = file_get_encryption(slab_get_file(db_alloc(this)));
        if !enc.is_null() {
            key_buffer = crate::cxx::operator_new_array(64);
            core::ptr::write_bytes(key_buffer, 0, 64);
            core::ptr::copy_nonoverlapping(encryption_get_key(enc), key_buffer, 64);
            write_key = key_buffer;
        }
    }
    let result;
    {
        let controlmutex = db_controlmutex(this);
        ipc_mutex_lock(controlmutex);
        let _lock = IpcUnlock(controlmutex);
        let t1 = steady_clock_now();
        if *fld::<u32>(info, SI_NUM_PARTICIPANTS) > 1 {
            tmp_path.destroy();
            return false;
        }
        let tr = super::txn::start_read_local(this);
        let file_size_before = transaction_get_logical_file_size(tr.get());
        let _local_lock = StdLock::new(db_mutex(this));
        if *fld::<i32>(this, L::DB_m_transaction_count) != 1 {
            return false;
        }
        file_try_remove(tmp_path.ptr());
        {
            struct RemoveOnThrow(*mut u8);
            impl Drop for RemoveOnThrow {
                fn drop(&mut self) {
                    unsafe {
                        file_try_remove(self.0);
                    }
                }
            }
            let g = RemoveOnThrow(tmp_path.ptr());
            let mut file = LocalFile::new();
            file_open(file.ptr(), tmp_path.bytes(), L::File_access_ReadWrite, L::File_create_Must, 0);
            let incr = if bump_version_number { 1 } else { 0 };
            let mut wbuf = [0u64; 3];
            let w = default_table_writer(
                &mut wbuf,
                (&raw const DEFAULT_TABLE_WRITER_VTABLE).cast::<u8>().add(16),
                true,
            );
            group_write_to_file(tr.get(), file.ptr(), write_key, *fld::<u64>(info, SI_LATEST_VERSION_NUMBER) + incr, w);
            let disable_sync = get_disable_sync_to_disk();
            if !disable_sync && dura != 2 {
                file_sync(file.ptr());
            }
            file.destroy();
            core::mem::forget(g);
        }
        if bump_version_number {
            *fld::<u64>(info, SI_LATEST_VERSION_NUMBER) += 1;
        }
        transaction_close_read_with_lock(tr.get());
        slab_detach(db_alloc(this), 0);
        file_move(tmp_path.ptr(), this.add(L::DB_m_db_path));
        let mut cfg = [0u64; 2];
        let c: *mut u8 = cfg.as_mut_ptr().cast();
        *fld::<bool>(c, L::SlabAlloc_Config_session_initiator) = true;
        *fld::<bool>(c, L::SlabAlloc_Config_is_shared) = true;
        *fld::<bool>(c, L::SlabAlloc_Config_no_create) = true;
        *fld::<*const u8>(c, L::SlabAlloc_Config_encryption_key) = write_key;
        let top_ref = slab_attach_file(
            db_alloc(this),
            this.add(L::DB_m_db_path),
            c,
            marker_as_observer(*fld::<*mut u8>(this, L::DB_m_marker_observer)),
        );
        slab_convert_from_streaming_form(db_alloc(this), top_ref);
        slab_init_mapping_management(db_alloc(this), *fld::<u64>(info, SI_LATEST_VERSION_NUMBER));
        si_atomic_u64(info, SI_NUMBER_OF_VERSIONS).swap(1, Ordering::SeqCst);
        let mut logical_size: usize = 24;
        if top_ref != 0 {
            let mut top = crate::abi::array::stack_array(db_alloc(this));
            let t = top.ptr();
            t.init_from_ref(top_ref);
            logical_size = logical_file_size(t);
        }
        vm_init_versioning(db_vm(this), top_ref as u64, logical_size as u64, *fld::<u64>(info, SI_LATEST_VERSION_NUMBER));
        let logger = db_logger(this);
        if !logger.is_null() {
            let t2 = steady_clock_now();
            logger_log(
                logger,
                LEVEL_INFO,
                c"DB compacted from: %1 to %2 in %3 us",
                &[p_uint(file_size_before as u64), p_uint(logical_size as u64), p_int((t2 - t1) / 1000)],
            );
        }
        result = true;
    }
    tmp_path.destroy();
    result
}

extern "C" {
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
}
extern "C-unwind" {
    #[link_name = "_ZNK5realm4util14EncryptedFileFile7get_keyEv"]
    fn encryption_get_key_dummy(p: *const u8) -> *const u8;
}

/// `encryption->get_key()` (inline): under `EncryptedFile::mutex`, the
/// cryptor's key buffer.
unsafe fn encryption_get_key(enc: *mut u8) -> *const u8 {
    let m = enc.add(L::EncryptedFile_mutex);
    std_mutex_lock(m);
    let k = enc.add(L::EncryptedFile_cryptor + L::AESCryptor_m_key);
    std_mutex_unlock(m);
    k
}

/// `Group::get_logical_file_size()` on a transaction (inline).
unsafe fn transaction_get_logical_file_size(t: *mut u8) -> usize {
    logical_file_size(crate::abi::array::ArrayPtr(t.add(L::Group_m_top).cast()))
}

/// `throw Exception(code, std::string)`
unsafe fn throw_exception_str(code: i32, s: *mut u8) -> ! {
    let b = s_bytes(s);
    throw_exception(code, core::slice::from_raw_parts(b.as_ptr(), b.len()))
}

/// The `NoClientFileIdWriter` class local to `write_copy`: a
/// `DefaultTableWriter(true)` whose `write_history` clears `sync_file_id`.
#[repr(C)]
struct NcVTable([*const u8; 7]);
const _: () = assert!(core::mem::size_of::<NcVTable>() == 56);
unsafe impl Sync for NcVTable {}
#[repr(C)]
struct NcTypeInfo([*const u8; 3]);
const _: () = assert!(core::mem::size_of::<NcTypeInfo>() == 24);
unsafe impl Sync for NcTypeInfo {}
static NC_TS: [u8; 94] =
    *b"*ZN5realm2DB10write_copyESt17basic_string_viewIcSt11char_traitsIcEEPKcE20NoClientFileIdWriter\0";
static NC_TI: NcTypeInfo = NcTypeInfo([
    (&raw const SI_TI_VTABLE).cast::<u8>().wrapping_add(16),
    NC_TS.as_ptr(),
    (&raw const DEFAULT_TABLE_WRITER_TI).cast::<u8>(),
]);
extern "C" {
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_TI_VTABLE: [*const u8; 0];
}
static NC_VTABLE: NcVTable = NcVTable([
    null(),
    &NC_TI as *const NcTypeInfo as *const u8,
    dtw_write_names as *const u8,
    dtw_write_tables as *const u8,
    nc_write_history as *const u8,
    nc_d1 as *const u8,
    nc_d0 as *const u8,
]);
unsafe extern "C" fn nc_d1(_p: *mut u8) {}
unsafe extern "C" fn nc_d0(p: *mut u8) {
    operator_delete(p, 0x18)
}
unsafe extern "C-unwind" fn nc_write_history(ret: *mut u8, this: *mut u8, out: *mut u8) -> *mut u8 {
    default_table_writer_write_history(ret, this, out);
    *fld::<u64>(ret, 16) = 0;
    ret
}

/// `void DB::write_copy(std::string_view path, const char* output_encryption_key)`
#[export_name = "_ZN5realm2DB10write_copyESt17basic_string_viewIcSt11char_traitsIcEEPKc"]
pub unsafe extern "C-unwind" fn db_write_copy(this: *mut u8, plen: usize, pptr: *const u8, key: *const u8) {
    let tr = super::txn::start_read_local(this);
    let history = HistoryRef::from_ptr(transaction_get_history(tr.get()));
    let version = *fld::<u64>(tr.get(), L::Transaction_read_lock_version);
    if history.is_some_and(|history| !history.no_pending_local_changes(version)) {
        throw_exception(
            crate::error_codes::code::IllegalOperation,
            b"All client changes must be integrated in server before writing copy",
        );
    }
    let mut wbuf = [0u64; 3];
    let w = default_table_writer(&mut wbuf, NC_VTABLE.0.as_ptr().add(2).cast(), true);
    let mut file = LocalFile::new();
    file_open(file.ptr(), core::slice::from_raw_parts(pptr, plen), L::File_access_ReadWrite, L::File_create_Must, 0);
    file_resize(file.ptr(), 0);
    let t1 = steady_clock_now();
    group_write_to_file(tr.get(), file.ptr(), key, *fld::<u64>(db_info(this), SI_LATEST_VERSION_NUMBER), w);
    let logger = db_logger(this);
    if !logger.is_null() {
        let t2 = steady_clock_now();
        logger_log(
            logger,
            LEVEL_INFO,
            c"DB written to '%1' in %2 us",
            &[p_bytes(core::slice::from_raw_parts(pptr, plen)), p_int((t2 - t1) / 1000)],
        );
    }
    file.destroy();
    drop(tr);
}

// ---------------------------------------------------------------------------
// close / ~DB
// ---------------------------------------------------------------------------

/// `void DB::close(bool allow_open_read_transactions)`
#[export_name = "_ZN5realm2DB5closeEb"]
pub unsafe extern "C-unwind" fn db_close(this: *mut u8, allow_open_read_transactions: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let allow_open_read_transactions: bool = allow_open_read_transactions as u8 != 0;
    // m_commit_helper.reset()
    let h = core::mem::replace(&mut *fld::<*mut u8>(this, L::DB_m_commit_helper), null_mut());
    if !h.is_null() {
        async_helper::helper_delete(h);
    }
    let fake = db_fake_read_lock(this);
    if !fake.is_null() {
        if !db_is_attached(this) {
            return;
        }
        {
            let _l = StdLock::new(db_mutex(this));
            if !allow_open_read_transactions && *fld::<i32>(this, L::DB_m_transaction_count) != 0 {
                throw_wrong_transaction_state(b"Closing with open read transactions");
            }
        }
        if slab_is_attached(db_alloc(this)) {
            slab_detach(db_alloc(this), 0);
        }
        let p = core::mem::replace(&mut *fld::<*mut u8>(this, L::DB_m_fake_read_lock_if_immutable), null_mut());
        if !p.is_null() {
            operator_delete(p, L::RLI_SIZE);
        }
    } else {
        let mut lock = UniqueIpcLock { m: db_controlmutex(this), owns: false };
        db_close_internal(this, &mut lock, (allow_open_read_transactions) as u32);
        drop(lock);
    }
}

/// `std::unique_lock<util::InterprocessMutex>`
#[repr(C)]
pub struct UniqueIpcLock {
    m: *mut u8,
    owns: bool,
}
const _: () = assert!(core::mem::size_of::<UniqueIpcLock>() == 16);
impl Drop for UniqueIpcLock {
    fn drop(&mut self) {
        if self.owns && !self.m.is_null() {
            unsafe { ipc_mutex_unlock(self.m) }
        }
    }
}

extern "C-unwind" {
    #[link_name = "_ZSt20__throw_system_errori"]
    fn throw_system_error2(e: i32) -> !;
}

/// `void DB::close_internal(std::unique_lock<InterprocessMutex> lock, bool allow_open_read_transactions)`
#[export_name = "_ZN5realm2DB14close_internalESt11unique_lockINS_4util17InterprocessMutexEEb"]
pub unsafe extern "C-unwind" fn db_close_internal(this: *mut u8, lock: *mut UniqueIpcLock, allow_open_read_transactions: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let allow_open_read_transactions: bool = allow_open_read_transactions as u8 != 0;
    if !db_is_attached(this) {
        return;
    }
    {
        let _l = StdLock::new(db_mutex(this));
        if *fld::<bool>(this, L::DB_m_write_transaction_open) {
            throw_wrong_transaction_state(b"Closing with open write transactions");
        }
        if !allow_open_read_transactions && *fld::<i32>(this, L::DB_m_transaction_count) != 0 {
            throw_wrong_transaction_state(b"Closing with open read transactions");
        }
    }
    let info = db_info(this);
    {
        if !(*lock).owns {
            // unique_lock::lock(): m != null, not owned
            ipc_mutex_lock((*lock).m);
            (*lock).owns = true;
        }
        if slab_is_attached(db_alloc(this)) {
            slab_detach(db_alloc(this), 0);
        }
        if *fld::<bool>(this, L::DB_m_is_sync_agent) {
            *fld::<u8>(info, SI_SYNC_AGENT_PRESENT) = 0;
        }
        super::txn::db_release_all_read_locks(this);
        *fld::<u32>(info, SI_NUM_PARTICIPANTS) -= 1;
        let end_of_session = *fld::<u32>(info, SI_NUM_PARTICIPANTS) == 0;
        if end_of_session
            && si_durability(info) == 1
            && (*fld::<*mut u8>(this, L::DB_m_in_memory_info)).is_null()
        {
            let p = this.add(L::DB_m_db_path);
            crate::cxx::try_catch_all(|| {
                let mut s = LocalString::from_bytes(s_bytes(p));
                file_remove(s.ptr());
                s.destroy();
            });
        }
        // lock.unlock()
        if !(*lock).owns {
            throw_system_error2(1);
        }
        if !(*lock).m.is_null() {
            ipc_mutex_unlock((*lock).m);
        }
        (*lock).owns = false;
    }
    {
        let _l = StdLock::new(db_mutex(this));
        crate::interprocess_condvar::interprocess_condvar_close(this.add(L::DB_m_new_commit_available));
        crate::interprocess_condvar::interprocess_condvar_close(this.add(L::DB_m_pick_next_writer));
        if !(*fld::<*mut u8>(this, L::DB_m_in_memory_info)).is_null() {
            in_memory_info_reset(this);
        } else {
            mapbase_unmap(this.add(L::DB_m_file_map));
            let vm = core::mem::replace(&mut *fld::<*mut u8>(this, L::DB_m_version_manager), null_mut());
            if !vm.is_null() {
                vm_delete(vm);
            }
            file_rw_unlock(this.add(L::DB_m_file));
            file_close(this.add(L::DB_m_file));
        }
        *fld::<*mut u8>(this, L::DB_m_info) = null_mut();
        let logger = db_logger(this);
        if !logger.is_null() {
            logger_log(logger, LEVEL_DETAIL, c"DB closed", &[]);
        }
    }
}

/// `DB::~DB() noexcept`
#[export_name = "_ZN5realm2DBD2Ev"]
pub unsafe extern "C-unwind" fn db_d2(this: *mut u8) {
    crate::cxx::noexcept(|| {
        db_close(this, (false) as u32);
        db_destroy_members(this);
    })
}
#[export_name = "_ZN5realm2DBD1Ev"]
pub unsafe extern "C-unwind" fn db_d1(this: *mut u8) {
    db_d2(this)
}

/// The member destructors of `DB`, last member first.
pub(super) unsafe fn db_destroy_members(this: *mut u8) {
    let v = this.add(L::DB_m_commit_listeners);
    vec_free(v);
    db_destroy_from_logger(this);
}

/// Member destructors from `m_logger` down (also the unwind path of the
/// constructor after `m_commit_helper` is set).
pub(super) unsafe fn db_destroy_from_upgrade_callback(this: *mut u8) {
    // Used by the constructor if `make_unique<AsyncCommitHelper>` throws:
    // m_commit_listeners and m_logger are still empty.
    db_destroy_from_logger(this)
}

unsafe fn db_destroy_from_logger(this: *mut u8) {
    let cb = *fld::<*mut u8>(this, L::DB_m_logger + 8);
    if !cb.is_null() {
        sp_release(cb);
    }
    let h = *fld::<*mut u8>(this, L::DB_m_commit_helper);
    if !h.is_null() {
        async_helper::helper_delete(h);
    }
    let f = this.add(L::DB_m_upgrade_callback);
    if !(*fld::<*const u8>(f, 16)).is_null() {
        let mgr: unsafe extern "C" fn(*mut u8, *const u8, i32) -> bool = core::mem::transmute(*fld::<*const u8>(f, 16));
        mgr(f, f, 3);
    }
    ipc_condvar_d1(this.add(L::DB_m_pick_next_writer));
    ipc_condvar_d1(this.add(L::DB_m_new_commit_available));
    let p = *fld::<*mut u8>(this, L::DB_m_fake_read_lock_if_immutable);
    if !p.is_null() {
        operator_delete(p, L::RLI_SIZE);
    }
    std_string_dispose(this.add(L::DB_m_db_path));
    shared_info_unique_ptr_d2(this.add(L::DB_m_in_memory_info));
    mapbase_d2(this.add(L::DB_m_file_map));
    file_d1(this.add(L::DB_m_file));
    vec_free(this.add(L::DB_m_local_locks_held));
    let mo = *fld::<*mut u8>(this, L::DB_m_marker_observer);
    if !mo.is_null() {
        marker_observer_delete(mo);
    }
    let vm = *fld::<*mut u8>(this, L::DB_m_version_manager);
    if !vm.is_null() {
        vm_delete(vm);
    }
    let hist = *fld::<*mut u8>(this, L::DB_m_history);
    if !hist.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(hist, 8));
        f(hist);
    }
    slab_d1(db_alloc(this));
    let wcb = *fld::<*mut u8>(this, 8);
    if !wcb.is_null() {
        sp_weak_release(wcb);
    }
}

// ---------------------------------------------------------------------------
// File format upgrade
// ---------------------------------------------------------------------------

/// `void DB::upgrade_file_format(bool allow_file_format_upgrade, int target_file_format_version,
///                               int current_hist_schema_version, int target_hist_schema_version)`
#[export_name = "_ZN5realm2DB19upgrade_file_formatEbiii"]
pub unsafe extern "C-unwind" fn db_upgrade_file_format(
    this: *mut u8,
    allow_file_format_upgrade: u32,
    target_file_format_version: i32,
    current_hist_schema_version: i32,
    target_hist_schema_version: i32,
) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let allow_file_format_upgrade: bool = allow_file_format_upgrade as u8 != 0;
    let current_file_format_version = *fld::<i32>(this, L::DB_m_file_format_version);
    let maybe_upgrade = current_file_format_version < target_file_format_version
        || current_hist_schema_version < target_hist_schema_version;
    if !maybe_upgrade {
        return;
    }
    let wt = super::txn::start_write_local(this);
    let mut dirty = false;
    let current_hist_schema_version_2 = group_get_history_schema_version(wt.get());
    if current_hist_schema_version_2 < target_hist_schema_version {
        if !allow_file_format_upgrade {
            crate::exceptions::throw_file_format_upgrade_required(&*this.add(L::DB_m_db_path).cast());
        }
        repl_upgrade_history_schema(db_replication(this), current_hist_schema_version_2);
        group_set_history_schema_version(wt.get(), target_hist_schema_version);
        dirty = true;
    }
    let current_file_format_version_2 = slab_get_committed_file_format_version(db_alloc(this));
    if current_file_format_version_2 < target_file_format_version {
        if !allow_file_format_upgrade {
            crate::exceptions::throw_file_format_upgrade_required(&*this.add(L::DB_m_db_path).cast());
        }
        transaction_upgrade_file_format(wt.get(), target_file_format_version);
        let cb = this.add(L::DB_m_upgrade_callback);
        if !(*fld::<*const u8>(cb, 16)).is_null() {
            // m_upgrade_callback(a, b): _M_invoker(&functor, int&&, int&&)
            let invoker: unsafe extern "C-unwind" fn(*mut u8, *mut i32, *mut i32) =
                core::mem::transmute(*fld::<*const u8>(cb, 24));
            let mut a = current_file_format_version_2;
            let mut b = target_file_format_version;
            invoker(cb, &mut a, &mut b);
        } else if false {
            unreachable!()
        }
        dirty = true;
    }
    group_set_file_format_version(wt.get(), target_file_format_version);
    *fld::<i32>(this, L::DB_m_file_format_version) = target_file_format_version;
    if dirty {
        transaction_commit(wt.get());
    }
    drop(wt);
}

/// `Group::set_history_schema_version(int)` (inline): grow the top array to
/// `s_hist_version_ndx` (9) with zeros, then store the tagged version.
unsafe fn group_set_history_schema_version(g: *mut u8, version: i32) {
    const S_HIST_VERSION_NDX: usize = 9;
    let top = crate::abi::array::ArrayPtr(g.add(L::Group_m_top).cast());
    while top.size() < S_HIST_VERSION_NDX + 1 {
        top.add(0);
    }
    top.set(S_HIST_VERSION_NDX, (((version as u32 as u64) << 1) | 1) as i64);
}

/// `bool DB::needs_file_format_upgrade(const std::string& file, Span<const char> encryption_key)`
#[export_name = "_ZN5realm2DB25needs_file_format_upgradeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEENS_4util4SpanIKcLm18446744073709551615EEE"]
pub unsafe extern "C-unwind" fn db_needs_file_format_upgrade(file: *const u8, key_ptr: *const u8, key_len: usize) -> bool {
    let mut alloc = [0u64; L::SlabAlloc_SIZE / 8];
    let a: *mut u8 = alloc.as_mut_ptr().cast();
    slab_c1(a);
    struct Destroy(*mut u8);
    impl Drop for Destroy {
        fn drop(&mut self) {
            unsafe { slab_d1(self.0) }
        }
    }
    let _d = Destroy(a);
    let mut cfg = [0u64; 2];
    let c: *mut u8 = cfg.as_mut_ptr().cast();
    *fld::<bool>(c, L::SlabAlloc_Config_session_initiator) = false;
    *fld::<bool>(c, L::SlabAlloc_Config_read_only) = true;
    *fld::<bool>(c, L::SlabAlloc_Config_no_create) = true;
    if key_len != 0 {
        *fld::<*const u8>(c, L::SlabAlloc_Config_encryption_key) = key_ptr;
    }
    let mut result = false;
    catch::<FileAccessError>(
        || {
            slab_attach_file(a, file, c, null_mut());
            let current = slab_get_committed_file_format_version(a);
            if current != 0 {
                result = current < L::Group_g_current_file_format_version;
            }
        },
        |e| {
            if crate::exceptions::exception_code(&*e.as_ptr().cast()) != crate::error_codes::code::FileNotFound {
                e.rethrow();
            }
        },
    );
    result
}

#[allow(dead_code)]
fn _unused_open() {
    let _ = group_set_history_schema_version_dummy;
    let _ = encryption_get_key_dummy;
}
