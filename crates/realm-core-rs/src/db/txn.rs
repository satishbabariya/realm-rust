//! Read locks, the write mutex, commit, and starting transactions.

use crate::history::handle::HistoryRef;
use crate::rb_tree::{RbTree, TreeGuard};
use crate::table::Table;
use crate::top_ref_map::TopRefMap;
use super::*;

// --- ReadLockInfo -----------------------------------------------------------------

/// `m_local_locks_held`. The caller must have `m_mutex`.
#[inline]
unsafe fn locks_held<'a>(db: *mut u8) -> &'a VecCell<ReadLockInfo> {
    &*fld(db, L::DB_m_local_locks_held)
}

/// Linear search and move-last-over on `m_local_locks_held`; true if found.
fn locks_remove(locks: &VecCell<ReadLockInfo>, version: u64) -> bool {
    let Some(ndx) = locks.iter().position(|lock| lock.version == version) else {
        return false;
    };
    let last = locks.len() - 1;
    locks.set(ndx, locks.at(last));
    locks.erase(last);
    true
}

#[inline]
unsafe fn transaction_count(db: *mut u8) -> *mut i32 {
    fld::<i32>(db, L::DB_m_transaction_count)
}

/// `void DB::release_read_lock(ReadLockInfo&) noexcept`
#[export_name = "_ZN5realm2DB17release_read_lockERNS0_12ReadLockInfoE"]
pub unsafe extern "C-unwind" fn db_release_read_lock(this: *mut u8, rl: *const ReadLockInfo) {
    crate::cxx::noexcept(|| {
        if !db_fake_read_lock(this).is_null() {
            return;
        }
        let _l = StdLock::new(db_mutex(this));
        do_release_read_lock(this, rl);
    })
}

unsafe fn do_release_read_lock(this: *mut u8, rl: *const ReadLockInfo) {
    if !locks_remove(locks_held(this), (*rl).version) {
        return;
    }
    *transaction_count(this) -= 1;
    db_vm(this).release_read_lock(&*rl);
}

/// `void DB::do_release_read_lock(ReadLockInfo&) noexcept`
#[export_name = "_ZN5realm2DB20do_release_read_lockERNS0_12ReadLockInfoE"]
pub unsafe extern "C-unwind" fn db_do_release_read_lock(this: *mut u8, rl: *const ReadLockInfo) {
    crate::cxx::noexcept(|| do_release_read_lock(this, rl))
}

/// `ReadLockInfo DB::grab_read_lock(ReadLockInfo::Type, VersionID)` (sret)
#[export_name = "_ZN5realm2DB14grab_read_lockENS0_12ReadLockInfo4TypeENS_9VersionIDE"]
pub unsafe extern "C-unwind" fn db_grab_read_lock(
    ret: *mut ReadLockInfo,
    this: *mut u8,
    ty: i32,
    version: u64,
    index: u64,
) -> *mut ReadLockInfo {
    *ret = grab_read_lock(this, LockType::from_cpp(ty), version, index);
    ret
}

/// `grab_read_lock(type, VersionID(version, index))`
pub(crate) unsafe fn grab_read_lock(this: *mut u8, lock_type: LockType, version: u64, index: u64) -> ReadLockInfo {
    let _l = StdLock::new(db_mutex(this));
    if !db_is_attached(this) {
        db_terminate(b"Assertion failed: is_attached()\0", 2334);
    }
    // VersionID() is the newest version
    let version = (version != u64::MAX).then_some((version, index as u32));
    let lock = db_vm(this).grab_read_lock(lock_type, version);
    locks_held(this).push(lock);
    *transaction_count(this) += 1;
    lock
}

/// `void DB::leak_read_lock(ReadLockInfo&) noexcept`
#[export_name = "_ZN5realm2DB14leak_read_lockERNS0_12ReadLockInfoE"]
pub unsafe extern "C-unwind" fn db_leak_read_lock(this: *mut u8, rl: *const ReadLockInfo) {
    crate::cxx::noexcept(|| {
        let _l = StdLock::new(db_mutex(this));
        if locks_remove(locks_held(this), (*rl).version) {
            *transaction_count(this) -= 1;
        }
    })
}

/// `void DB::release_all_read_locks() noexcept`
#[export_name = "_ZN5realm2DB22release_all_read_locksEv"]
pub unsafe extern "C-unwind" fn db_release_all_read_locks(this: *mut u8) {
    crate::cxx::noexcept(|| {
        let _l = StdLock::new(db_mutex(this));
        let locks = locks_held(this);
        for lock in locks.iter() {
            *transaction_count(this) -= 1;
            db_vm(this).release_read_lock(&lock);
        }
        locks.clear();
    })
}

/// `DB::ReadLockGuard`
pub(crate) struct ReadLockGuard {
    db: *mut u8,
    lock: ReadLockInfo,
}
impl ReadLockGuard {
    /// `db` must be a `DB` for as long as the guard.
    pub(crate) unsafe fn new(db: *mut u8, lock: ReadLockInfo) -> Self {
        ReadLockGuard { db, lock }
    }
    /// Keeps the lock.
    pub(crate) fn release(self) -> ReadLockInfo {
        core::mem::ManuallyDrop::new(self).lock
    }
}
impl core::ops::Deref for ReadLockGuard {
    type Target = ReadLockInfo;
    fn deref(&self) -> &ReadLockInfo {
        &self.lock
    }
}
impl Drop for ReadLockGuard {
    fn drop(&mut self) {
        unsafe { db_release_read_lock(self.db, &self.lock) }
    }
}

// --- Write mutex ------------------------------------------------------------------

/// `bool DB::do_try_begin_write()`
#[export_name = "_ZN5realm2DB18do_try_begin_writeEv"]
pub unsafe extern "C-unwind" fn db_do_try_begin_write(this: *mut u8) -> bool {
    let Some(lock) = InterprocessMutex::from_ptr(db_writemutex(this)).try_lock() else {
        return false;
    };
    lock.keep();
    db_finish_begin_write(this);
    true
}

/// `void DB::do_begin_write()`
#[export_name = "_ZN5realm2DB14do_begin_writeEv"]
pub unsafe extern "C-unwind" fn db_do_begin_write(this: *mut u8) {
    let logger = db_logger(this);
    if !logger.is_null() {
        logger_log_cat(logger, cat_transaction(), LEVEL_TRACE, c"acquire writemutex", &[]);
    }
    let info = db_info(this);
    let my_ticket = info.next_ticket.fetch_add(1, Ordering::Relaxed);
    ipc_lock_guard(db_writemutex(this)).keep();
    let mut diff = my_ticket.wrapping_sub(info.next_served.load(Ordering::Relaxed)) as i32;
    let mut should_yield = diff > 0;
    let mut time_limit = [0i64; 2];
    if should_yield {
        let mut tv = [0i64; 2];
        libc::gettimeofday(&mut tv, null_mut());
        time_limit[0] = tv[0];
        time_limit[1] = tv[1] * 1000;
        time_limit[1] += 500_000_000;
        if time_limit[1] >= 1_000_000_000 {
            time_limit[1] -= 1_000_000_000;
            time_limit[0] += 1;
        }
    }
    while should_yield {
        crate::interprocess_condvar::interprocess_condvar_wait(
            this.add(L::DB_m_pick_next_writer),
            db_writemutex(this),
            time_limit.as_ptr().cast(),
        );
        let mut tv = [0i64; 2];
        libc::gettimeofday(&mut tv, null_mut());
        if time_limit[0] < tv[0] || (time_limit[0] == tv[0] && time_limit[1] < tv[1] * 1000) {
            break;
        }
        diff = my_ticket.wrapping_sub(info.next_served.load(Ordering::SeqCst)) as i32;
        should_yield = diff > 0;
    }
    info.next_served.store(my_ticket, Ordering::SeqCst);
    db_finish_begin_write(this);
    let logger = db_logger(this);
    if !logger.is_null() {
        logger_log_cat(logger, cat_transaction(), LEVEL_TRACE, c"writemutex acquired", &[]);
    }
}

/// `void DB::finish_begin_write()`
#[export_name = "_ZN5realm2DB18finish_begin_writeEv"]
pub unsafe extern "C-unwind" fn db_finish_begin_write(this: *mut u8) {
    if db_info(this).commit_in_critical_phase.load(Ordering::SeqCst) != 0 {
        InterprocessMutex::from_ptr(db_writemutex(this)).unlock();
        throw_runtime_error(
            crate::error_codes::code::BrokenInvariant,
            b"Crash of other process detected, session restart required",
        );
    }
    {
        let _l = StdLock::new(db_mutex(this));
        *fld::<bool>(this, L::DB_m_write_transaction_open) = true;
    }
    alloc_set_read_only(db_alloc(this), false);
}

/// `void DB::do_end_write() noexcept`
#[export_name = "_ZN5realm2DB12do_end_writeEv"]
pub unsafe extern "C-unwind" fn db_do_end_write(this: *mut u8) {
    crate::cxx::noexcept(|| {
        db_info(this).next_served.fetch_add(1, Ordering::Relaxed);
        let _l = StdLock::new(db_mutex(this));
        alloc_set_read_only(db_alloc(this), true);
        *fld::<bool>(this, L::DB_m_write_transaction_open) = false;
        crate::interprocess_condvar::interprocess_condvar_notify_all(this.add(L::DB_m_pick_next_writer));
        InterprocessMutex::from_ptr(db_writemutex(this)).unlock();
        let logger = db_logger(this);
        if !logger.is_null() {
            logger_log_cat(logger, cat_transaction(), LEVEL_TRACE, c"writemutex released", &[]);
        }
    })
}

/// `void DB::do_begin_possibly_async_write()`
#[export_name = "_ZN5realm2DB29do_begin_possibly_async_writeEv"]
pub unsafe extern "C-unwind" fn db_do_begin_possibly_async_write(this: *mut u8) {
    match &*db_commit_helper(this) {
        Some(helper) => helper.blocking_begin_write(),
        None => db_do_begin_write(this),
    }
}

/// `void DB::end_write_on_correct_thread() noexcept`
#[export_name = "_ZN5realm2DB27end_write_on_correct_threadEv"]
pub unsafe extern "C-unwind" fn db_end_write_on_correct_thread(this: *mut u8) {
    crate::cxx::noexcept(|| {
        let ended = (*db_commit_helper(this)).as_ref().is_some_and(|helper| helper.blocking_end_write());
        if !ended {
            db_do_end_write(this);
        }
    })
}

// --- Commit ------------------------------------------------------------------------

/// `Replication::version_type DB::do_commit(Transaction&, bool commit_to_disk)`
#[export_name = "_ZN5realm2DB9do_commitERNS_11TransactionEb"]
pub unsafe extern "C-unwind" fn db_do_commit(this: *mut u8, tr: *mut u8, commit_to_disk: u32) -> u64 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let commit_to_disk: bool = commit_to_disk as u8 != 0;
    let (current_version, _) = db_vm(this).latest_snapshot();
    let mut new_version = current_version.wrapping_add(1);

    let tables_to_clear = tr.add(L::Transaction_m_tables_to_clear).cast::<RbTree<u32>>();
    for key in (*tables_to_clear).iter() {
        let ndx = group_key2ndx_checked(tr, *key);
        table_clear(Table::from_ptr(group_do_get_table(tr, ndx)));
    }
    RbTree::clear(tables_to_clear, |_| ());
    let repl = db_replication(this);
    if !repl.is_null() {
        new_version = replication_prepare_commit(repl, current_version);
        db_low_level_commit(this, new_version, tr, (commit_to_disk) as u32);
        repl_finalize_commit(repl);
    } else {
        db_low_level_commit(this, new_version, tr, (true) as u32);
    }
    {
        let _l = StdLock::new(this.add(L::DB_m_commit_listener_mutex));
        for listener in db_commit_listeners(this).iter() {
            let f: unsafe extern "C-unwind" fn(*mut u8, u64) = core::mem::transmute(vfn(listener, 0x10));
            f(listener, new_version);
        }
    }
    new_version
}

const GW_SIZE: usize = L::GroupWriter_SIZE;

/// `void DB::low_level_commit(uint_fast64_t new_version, Transaction&, bool commit_to_disk)`
#[export_name = "_ZN5realm2DB16low_level_commitEmRNS_11TransactionEb"]
pub unsafe extern "C-unwind" fn db_low_level_commit(this: *mut u8, new_version: u64, tr: *mut u8, commit_to_disk: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let commit_to_disk: bool = commit_to_disk as u8 != 0;
    let info = db_info(this);
    let mut top_refs = core::mem::MaybeUninit::<TopRefMap>::uninit();
    let top_refs = TreeGuard::new(top_refs.as_mut_ptr(), TopRefMap::destroy_version);

    let cleaned;
    let oldest_version;
    {
        let _l = StdLock::new(db_mutex(this));
        cleaned = db_vm(this).cleanup_versions(top_refs.as_mut_ptr());
        oldest_version = top_refs.tree().oldest_version();
        if let Some(history) = HistoryRef::from_ptr(transaction_get_history(tr)) {
            history.set_oldest_bound_version(cleaned.oldest_live);
        }
        slab_purge_old_mappings(db_alloc(this), oldest_version, new_version);
    }
    let live_versions = top_refs.tree().len();
    let dura = i32::from(info.durability);

    struct Gw([u64; GW_SIZE / 8]);
    let mut gw_buf = Gw([0; GW_SIZE / 8]);
    let out: *mut u8 = gw_buf.0.as_mut_ptr().cast();
    group_writer_c1(out, tr, dura, *fld::<*mut u8>(this, L::DB_m_marker_observer));
    struct GwGuard(*mut u8);
    impl Drop for GwGuard {
        fn drop(&mut self) {
            unsafe { group_writer_d1(self.0) }
        }
    }
    let _gw = GwGuard(out);

    // out.set_versions(new_version, top_refs, any_new_unreachables) (inline)
    *fld::<u64>(out, L::GroupWriter_m_oldest_reachable_version) = oldest_version;
    *fld::<u64>(out, L::GroupWriter_m_current_version) = new_version;
    *fld::<bool>(out, L::GroupWriter_m_any_new_unreachables) = cleaned.any_new_unreachables;
    TopRefMap::move_assign(
        out.add(L::GroupWriter_m_top_ref_map).cast(),
        top_refs.as_mut_ptr(),
        TopRefMap::destroy_version,
    );

    group_writer_prepare_evacuation(out);
    let t1 = steady_clock_now();
    let commit_size = *fld::<usize>(db_alloc(this), L::SlabAlloc_m_commit_size);
    let logger = db_logger(this);
    if !logger.is_null() {
        logger_log_cat(logger, cat_transaction(), LEVEL_DEBUG, c"Initiate commit version: %1", &[p_uint(new_version)]);
    }
    // if (auto limit = out.get_evacuation_limit())
    let backoff = *fld::<i64>(out, L::GroupWriter_m_backoff);
    let evac_limit = *fld::<usize>(out, L::GroupWriter_m_evacuation_limit);
    let limit = if backoff != 0 { 0 } else { evac_limit };
    if limit != 0 {
        let logical = *fld::<usize>(out, L::GroupWriter_m_logical_size);
        let per_entry = (if logical < 0x800_0000 { 8 } else { 16 }) + 8;
        let free_list_size = crate::abi::array::ArrayPtr(out.add(L::GroupWriter_m_free_positions)).size() * per_entry;
        let work_limit = commit_size / 2 + free_list_size + 0x1000;
        transaction_cow_outliers(tr, out.add(L::GroupWriter_m_evacuation_progress), limit, work_limit);
    }

    let new_top_ref;
    {
        let _g = ipc_lock_guard(db_controlmutex(this));
        new_top_ref = group_writer_write_group(out);
    }
    {
        let _l = StdLock::new(db_mutex(this));
        let free = *fld::<usize>(out, L::GroupWriter_m_free_space_size);
        *fld::<usize>(this, L::DB_m_free_space) = free;
        *fld::<usize>(this, L::DB_m_locked_space) = *fld::<usize>(out, L::GroupWriter_m_locked_space_size);
        *fld::<usize>(this, L::DB_m_used_space) = (*fld::<usize>(out, L::GroupWriter_m_logical_size)).wrapping_sub(free);
        // out.get_evacuation_stage(): write_group may have changed both
        let evac_limit = *fld::<usize>(out, L::GroupWriter_m_evacuation_limit);
        let backoff = *fld::<i64>(out, L::GroupWriter_m_backoff);
        let stage = if evac_limit == 0 {
            if backoff == 0 { 0 } else { 3 }
        } else if backoff == 0 {
            1
        } else {
            2
        };
        (*fld::<AtomicI32>(this, L::DB_m_evac_stage)).store(stage, Ordering::SeqCst);
        group_writer_sync_according_to_durability(out);
        if (dura == 0 || dura == 2) && commit_to_disk {
            struct Gc([u64; L::GroupCommitter_SIZE / 8]);
            let mut gc_buf = Gc([0; L::GroupCommitter_SIZE / 8]);
            let cm: *mut u8 = gc_buf.0.as_mut_ptr().cast();
            group_committer_c1(cm, tr, dura, *fld::<*mut u8>(this, L::DB_m_marker_observer));
            struct GcGuard(*mut u8);
            impl Drop for GcGuard {
                fn drop(&mut self) {
                    unsafe { group_committer_d1(self.0) }
                }
            }
            let _gc = GcGuard(cm);
            group_committer_commit(cm, new_top_ref);
        }
        let new_file_size = *fld::<usize>(out, L::GroupWriter_m_logical_size);
        slab_reset_free_space_tracking(db_alloc(this));
        info.commit_in_critical_phase.store(1, Ordering::SeqCst);
        db_vm(this).add_version(new_top_ref as u64, new_file_size as u64, new_version);
        info.commit_in_critical_phase.store(0, Ordering::SeqCst);
    }
    {
        let _g = ipc_lock_guard(db_controlmutex(this));
        info.number_of_versions.store(live_versions as u64 + 1, Ordering::SeqCst);
        info.latest_version_number.set(new_version);
        crate::interprocess_condvar::interprocess_condvar_notify_all(this.add(L::DB_m_new_commit_available));
    }
    let t2 = steady_clock_now();
    let logger = db_logger(this);
    if !logger.is_null() {
        let mut to_disk_str = if commit_to_disk {
            LocalString::format(c" ref %1", &[p_uint(new_top_ref as u64)])
        } else {
            LocalString::from_bytes(b" (no commit to disk)")
        };
        let us = (t2 - t1) / 1000;
        logger_log_cat(
            logger,
            cat_transaction(),
            LEVEL_DEBUG,
            c"Commit of size %1 done in %2 us%3",
            &[p_uint(commit_size as u64), p_int(us), p_string(to_disk_str.ptr())],
        );
        to_disk_str.destroy();
    }
}

// --- Starting transactions ---------------------------------------------------------

const TRANSACT_READING: i32 = 1;
const TRANSACT_WRITING: i32 = 2;
const TRANSACT_FROZEN: i32 = 3;

/// `start_read` / `start_frozen`.
unsafe fn start_read_like(ret: *mut [*mut u8; 2], this: *mut u8, version: u64, index: u64, ty: LockType, stage: i32) {
    if !db_is_attached(this) {
        throw_stale_accessor(b"Stale transaction");
    }
    (*ret) = [null_mut(); 2];
    let fake = db_fake_read_lock(this);
    let tr = if !fake.is_null() {
        let mut db = db_shared_from_this(this);
        make_transaction_ref(&mut db, db_alloc(this), &*fake, stage)
    } else {
        let lock = ReadLockGuard::new(this, grab_read_lock(this, ty, version, index));
        read_lock_check(&lock);
        let mut db = db_shared_from_this(this);
        let tr = make_transaction_ref(&mut db, db_alloc(this), &lock, stage);
        drop(db);
        lock.release();
        tr
    };
    let tr = core::mem::ManuallyDrop::new(tr);
    *ret = tr.0;
    group_set_file_format_version((*ret)[0], *fld::<i32>(this, L::DB_m_file_format_version));
}

/// `TransactionRef DB::start_read(VersionID)`
#[export_name = "_ZN5realm2DB10start_readENS_9VersionIDE"]
pub unsafe extern "C-unwind" fn db_start_read(ret: *mut [*mut u8; 2], this: *mut u8, version: u64, index: u64) -> *mut [*mut u8; 2] {
    start_read_like(ret, this, version, index, LockType::Live, TRANSACT_READING);
    ret
}

/// `TransactionRef DB::start_frozen(VersionID)`
#[export_name = "_ZN5realm2DB12start_frozenENS_9VersionIDE"]
pub unsafe extern "C-unwind" fn db_start_frozen(ret: *mut [*mut u8; 2], this: *mut u8, version: u64, index: u64) -> *mut [*mut u8; 2] {
    start_read_like(ret, this, version, index, LockType::Frozen, TRANSACT_FROZEN);
    ret
}

/// `start_read()` as a local.
pub(super) unsafe fn start_read_local(db: *mut u8) -> SharedPtr {
    let mut r = SharedPtr::null();
    db_start_read(&mut r.0, db, u64::MAX, 0);
    r
}

/// `TransactionRef DB::start_write(bool nonblocking)`
#[export_name = "_ZN5realm2DB11start_writeEb"]
pub unsafe extern "C-unwind" fn db_start_write(ret: *mut [*mut u8; 2], this: *mut u8, nonblocking: u32) -> *mut [*mut u8; 2] {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let nonblocking: bool = nonblocking as u8 != 0;
    if nonblocking {
        if !db_do_try_begin_write(this) {
            *ret = [null_mut(); 2];
            return ret;
        }
    } else {
        db_do_begin_write(this);
    }
    {
        let m = db_mutex(this);
        std_mutex_lock(m);
        if !db_is_attached(this) {
            std_mutex_unlock(m);
            db_end_write_on_correct_thread(this);
            throw_stale_accessor(b"Stale transaction");
        }
        *fld::<bool>(this, L::DB_m_write_transaction_open) = true;
        std_mutex_unlock(m);
    }
    struct EndWriteOnThrow(*mut u8);
    impl Drop for EndWriteOnThrow {
        fn drop(&mut self) {
            unsafe { db_end_write_on_correct_thread(self.0) }
        }
    }
    let guard = EndWriteOnThrow(this);
    let lock = ReadLockGuard::new(this, grab_read_lock(this, LockType::Live, u64::MAX, 0));
    read_lock_check(&lock);
    let mut db = db_shared_from_this(this);
    let tr = make_transaction_ref(&mut db, db_alloc(this), &lock, TRANSACT_WRITING);
    drop(db);
    group_set_file_format_version(tr.get(), *fld::<i32>(this, L::DB_m_file_format_version));
    let current_version = lock.version;
    slab_init_mapping_management(db_alloc(this), current_version);
    let repl = db_replication(this);
    if !repl.is_null() {
        repl_initiate_transact(repl, tr.get(), current_version, false);
    }
    lock.release();
    core::mem::forget(guard);
    let tr = core::mem::ManuallyDrop::new(tr);
    *ret = tr.0;
    ret
}

/// `start_write()` as a local.
pub(super) unsafe fn start_write_local(db: *mut u8) -> SharedPtr {
    let mut r = SharedPtr::null();
    db_start_write(&mut r.0, db, (false) as u32);
    r
}
