//! Read locks, the write mutex, commit, and starting transactions.

use crate::history::handle::HistoryRef;
use crate::table::Table;
use super::*;

// --- ReadLockInfo -----------------------------------------------------------------

/// `ReadLockInfo{}`: version max, reader 0, top 0, size 0, type Live.
pub(super) fn read_lock_default() -> [u64; 5] {
    let mut rl = [0u64; 5];
    rl[0] = u64::MAX;
    rl[4] = RL_LIVE as u32 as u64;
    rl
}
const _: () = assert!(L::RLI_SIZE == 40 && L::RLI_m_type == 32);

#[inline]
unsafe fn locks_held(db: *mut u8) -> *mut u8 {
    db.add(L::DB_m_local_locks_held)
}

/// `m_local_locks_held.emplace_back(read_lock)` (40-byte elements).
unsafe fn locks_push_back(v: *mut u8, rl: *const u8) {
    let start = *fld::<*mut u8>(v, 0);
    let finish = *fld::<*mut u8>(v, 8);
    let eos = *fld::<*mut u8>(v, 16);
    if finish != eos {
        core::ptr::copy_nonoverlapping(rl, finish, L::RLI_SIZE);
        *fld::<*mut u8>(v, 8) = finish.add(L::RLI_SIZE);
        return;
    }
    let size = (finish as usize - start as usize) / L::RLI_SIZE;
    let max = (isize::MAX as usize) / L::RLI_SIZE;
    if size == max {
        throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
    }
    let mut len = size + core::cmp::max(size, 1);
    if len < size || len > max {
        len = max;
    }
    let new_start = operator_new(len * L::RLI_SIZE);
    core::ptr::copy_nonoverlapping(rl, new_start.add(size * L::RLI_SIZE), L::RLI_SIZE);
    if size != 0 {
        core::ptr::copy_nonoverlapping(start, new_start, size * L::RLI_SIZE);
    }
    if !start.is_null() {
        operator_delete(start, eos as usize - start as usize);
    }
    *fld::<*mut u8>(v, 0) = new_start;
    *fld::<*mut u8>(v, 8) = new_start.add((size + 1) * L::RLI_SIZE);
    *fld::<*mut u8>(v, 16) = new_start.add(len * L::RLI_SIZE);
}

/// Linear search and move-last-over on `m_local_locks_held`; true if found.
unsafe fn locks_remove(db: *mut u8, version: u64) -> bool {
    let v = locks_held(db);
    let start = *fld::<*mut u8>(v, 0);
    let finish = *fld::<*mut u8>(v, 8);
    let n = (finish as usize - start as usize) / L::RLI_SIZE;
    for j in 0..n {
        let e = start.add(j * L::RLI_SIZE);
        if *fld::<u64>(e, L::RLI_m_version) == version {
            let last = finish.sub(L::RLI_SIZE);
            core::ptr::copy(last, e, L::RLI_SIZE);
            *fld::<*mut u8>(v, 8) = last;
            return true;
        }
    }
    false
}

#[inline]
unsafe fn transaction_count(db: *mut u8) -> *mut i32 {
    fld::<i32>(db, L::DB_m_transaction_count)
}

/// `void DB::release_read_lock(ReadLockInfo&) noexcept`
#[export_name = "_ZN5realm2DB17release_read_lockERNS0_12ReadLockInfoE"]
pub unsafe extern "C-unwind" fn db_release_read_lock(this: *mut u8, rl: *mut u8) {
    crate::cxx::noexcept(|| {
        if !db_fake_read_lock(this).is_null() {
            return;
        }
        let _l = StdLock::new(db_mutex(this));
        do_release_read_lock(this, rl);
    })
}

unsafe fn do_release_read_lock(this: *mut u8, rl: *mut u8) {
    if !locks_remove(this, *fld::<u64>(rl, L::RLI_m_version)) {
        return;
    }
    *transaction_count(this) -= 1;
    vm_release_read_lock(db_vm(this), rl);
}

/// `void DB::do_release_read_lock(ReadLockInfo&) noexcept`
#[export_name = "_ZN5realm2DB20do_release_read_lockERNS0_12ReadLockInfoE"]
pub unsafe extern "C-unwind" fn db_do_release_read_lock(this: *mut u8, rl: *mut u8) {
    crate::cxx::noexcept(|| do_release_read_lock(this, rl))
}

/// `ReadLockInfo DB::grab_read_lock(ReadLockInfo::Type, VersionID)` (sret)
#[export_name = "_ZN5realm2DB14grab_read_lockENS0_12ReadLockInfo4TypeENS_9VersionIDE"]
pub unsafe extern "C-unwind" fn db_grab_read_lock(ret: *mut u8, this: *mut u8, ty: i32, version: u64, index: u64) -> *mut u8 {
    let _l = StdLock::new(db_mutex(this));
    if !db_is_attached(this) {
        db_terminate(b"Assertion failed: is_attached()\0", 2334);
    }
    let def = read_lock_default();
    core::ptr::copy_nonoverlapping(def.as_ptr().cast::<u8>(), ret, L::RLI_SIZE);
    vm_grab_read_lock(db_vm(this), ret, ty, version, index as u32);
    locks_push_back(locks_held(this), ret);
    *transaction_count(this) += 1;
    ret
}

/// `grab_read_lock` into a local.
pub(super) unsafe fn grab_read_lock(db: *mut u8, ty: i32, version: u64, index: u64) -> [u64; 5] {
    let mut rl = [0u64; 5];
    db_grab_read_lock(rl.as_mut_ptr().cast(), db, ty, version, index);
    rl
}

/// `void DB::leak_read_lock(ReadLockInfo&) noexcept`
#[export_name = "_ZN5realm2DB14leak_read_lockERNS0_12ReadLockInfoE"]
pub unsafe extern "C-unwind" fn db_leak_read_lock(this: *mut u8, rl: *mut u8) {
    crate::cxx::noexcept(|| {
        let _l = StdLock::new(db_mutex(this));
        if locks_remove(this, *fld::<u64>(rl, L::RLI_m_version)) {
            *transaction_count(this) -= 1;
        }
    })
}

/// `void DB::release_all_read_locks() noexcept`
#[export_name = "_ZN5realm2DB22release_all_read_locksEv"]
pub unsafe extern "C-unwind" fn db_release_all_read_locks(this: *mut u8) {
    crate::cxx::noexcept(|| {
        let _l = StdLock::new(db_mutex(this));
        let v = locks_held(this);
        let start = *fld::<*mut u8>(v, 0);
        let finish = *fld::<*mut u8>(v, 8);
        let mut e = start;
        while e != finish {
            *transaction_count(this) -= 1;
            vm_release_read_lock(db_vm(this), e);
            e = e.add(L::RLI_SIZE);
        }
        *fld::<*mut u8>(v, 8) = start;
    })
}

/// `DB::ReadLockGuard`
pub(super) struct ReadLockGuard {
    db: *mut u8,
    rl: *mut u8,
}
impl ReadLockGuard {
    pub(super) fn new(db: *mut u8, rl: *mut u8) -> Self {
        ReadLockGuard { db, rl }
    }
    pub(super) fn release(&mut self) {
        self.rl = null_mut();
    }
}
impl Drop for ReadLockGuard {
    fn drop(&mut self) {
        if !self.rl.is_null() {
            unsafe { db_release_read_lock(self.db, self.rl) }
        }
    }
}

// --- Write mutex ------------------------------------------------------------------

/// `bool DB::do_try_begin_write()`
#[export_name = "_ZN5realm2DB18do_try_begin_writeEv"]
pub unsafe extern "C-unwind" fn db_do_try_begin_write(this: *mut u8) -> bool {
    let got = ipc_mutex_try_lock(db_writemutex(this));
    if got {
        db_finish_begin_write(this);
    }
    got
}

/// `void DB::do_begin_write()`
#[export_name = "_ZN5realm2DB14do_begin_writeEv"]
pub unsafe extern "C-unwind" fn db_do_begin_write(this: *mut u8) {
    let logger = db_logger(this);
    if !logger.is_null() {
        logger_log_cat(logger, cat_transaction(), LEVEL_TRACE, c"acquire writemutex", &[]);
    }
    let info = db_info(this);
    let my_ticket = si_atomic_u32(info, SI_NEXT_TICKET).fetch_add(1, Ordering::Relaxed);
    ipc_mutex_lock(db_writemutex(this));
    let mut diff = my_ticket.wrapping_sub(si_atomic_u32(info, SI_NEXT_SERVED).load(Ordering::Relaxed)) as i32;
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
        diff = my_ticket.wrapping_sub(si_atomic_u32(info, SI_NEXT_SERVED).load(Ordering::SeqCst)) as i32;
        should_yield = diff > 0;
    }
    si_atomic_u32(info, SI_NEXT_SERVED).store(my_ticket, Ordering::SeqCst);
    db_finish_begin_write(this);
    let logger = db_logger(this);
    if !logger.is_null() {
        logger_log_cat(logger, cat_transaction(), LEVEL_TRACE, c"writemutex acquired", &[]);
    }
}

/// `void DB::finish_begin_write()`
#[export_name = "_ZN5realm2DB18finish_begin_writeEv"]
pub unsafe extern "C-unwind" fn db_finish_begin_write(this: *mut u8) {
    if *fld::<u8>(db_info(this), SI_COMMIT_IN_CRITICAL_PHASE) != 0 {
        ipc_mutex_unlock(db_writemutex(this));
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
        si_atomic_u32(db_info(this), SI_NEXT_SERVED).fetch_add(1, Ordering::Relaxed);
        let _l = StdLock::new(db_mutex(this));
        alloc_set_read_only(db_alloc(this), true);
        *fld::<bool>(this, L::DB_m_write_transaction_open) = false;
        crate::interprocess_condvar::interprocess_condvar_notify_all(this.add(L::DB_m_pick_next_writer));
        ipc_mutex_unlock(db_writemutex(this));
        let logger = db_logger(this);
        if !logger.is_null() {
            logger_log_cat(logger, cat_transaction(), LEVEL_TRACE, c"writemutex released", &[]);
        }
    })
}

/// `void DB::do_begin_possibly_async_write()`
#[export_name = "_ZN5realm2DB29do_begin_possibly_async_writeEv"]
pub unsafe extern "C-unwind" fn db_do_begin_possibly_async_write(this: *mut u8) {
    let h = db_commit_helper(this);
    if !h.is_null() {
        async_helper::blocking_begin_write(h);
    } else {
        db_do_begin_write(this);
    }
}

/// `void DB::end_write_on_correct_thread() noexcept`
#[export_name = "_ZN5realm2DB27end_write_on_correct_threadEv"]
pub unsafe extern "C-unwind" fn db_end_write_on_correct_thread(this: *mut u8) {
    crate::cxx::noexcept(|| {
        let h = db_commit_helper(this);
        if h.is_null() || !async_helper::blocking_end_write(h) {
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
    let (current_version, _) = vm_get_version_id_of_latest_snapshot(db_vm(this));
    let mut new_version = current_version.wrapping_add(1);

    let set = tr.add(L::Transaction_m_tables_to_clear);
    if *fld::<usize>(set, L::RbTree_node_count) != 0 {
        let header = set.add(L::RbTree_header);
        let mut n = *fld::<*mut u8>(header, L::RbNode_left);
        while n != header {
            let key = *fld::<u32>(n, L::RbNode_value);
            let ndx = group_key2ndx_checked(tr, key);
            table_clear(Table::from_ptr(group_do_get_table(tr, ndx)));
            n = rb_increment(n);
        }
        // m_tables_to_clear.clear()
        table_key_set_erase(*fld::<*mut u8>(header, L::RbNode_parent));
        *fld::<*mut u8>(header, L::RbNode_parent) = null_mut();
        *fld::<*mut u8>(header, L::RbNode_left) = header;
        *fld::<*mut u8>(header, L::RbNode_right) = header;
        *fld::<usize>(set, L::RbTree_node_count) = 0;
    }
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
        let v = this.add(L::DB_m_commit_listeners);
        let mut p = *fld::<*mut *mut u8>(v, 0);
        let end = *fld::<*mut *mut u8>(v, 8);
        while p != end {
            let listener = *p;
            let f: unsafe extern "C-unwind" fn(*mut u8, u64) = core::mem::transmute(vfn(listener, 0x10));
            f(listener, new_version);
            p = p.add(1);
        }
    }
    new_version
}

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZSt18_Rb_tree_incrementPSt18_Rb_tree_node_base"]
    fn rb_increment(n: *mut u8) -> *mut u8;
}

/// `_Rb_tree<TableKey, ...>::_M_erase(root)` (40-byte nodes)
unsafe fn table_key_set_erase(mut x: *mut u8) {
    while !x.is_null() {
        table_key_set_erase(*fld::<*mut u8>(x, L::RbNode_right));
        let y = *fld::<*mut u8>(x, L::RbNode_left);
        operator_delete(x, 0x28);
        x = y;
    }
}

const GW_SIZE: usize = L::GroupWriter_SIZE;

/// `void DB::low_level_commit(uint_fast64_t new_version, Transaction&, bool commit_to_disk)`
#[export_name = "_ZN5realm2DB16low_level_commitEmRNS_11TransactionEb"]
pub unsafe extern "C-unwind" fn db_low_level_commit(this: *mut u8, new_version: u64, tr: *mut u8, commit_to_disk: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let commit_to_disk: bool = commit_to_disk as u8 != 0;
    let info = db_info(this);
    let mut oldest_live_version = 0u64;
    let mut any_new_unreachables = false;

    struct TopRefs([u64; TOP_REF_MAP_SIZE / 8]);
    impl Drop for TopRefs {
        fn drop(&mut self) {
            unsafe { top_ref_map_destroy(self.0.as_mut_ptr().cast()) }
        }
    }
    let mut top_refs = TopRefs([0; TOP_REF_MAP_SIZE / 8]);
    let trm: *mut u8 = top_refs.0.as_mut_ptr().cast();
    top_ref_map_init(trm);

    let oldest_version;
    {
        let _l = StdLock::new(db_mutex(this));
        vm_cleanup_versions(db_vm(this), &mut oldest_live_version, trm, &mut any_new_unreachables);
        oldest_version = top_ref_map_first_key(trm);
        if let Some(history) = HistoryRef::from_ptr(transaction_get_history(tr)) {
            history.set_oldest_bound_version(oldest_live_version);
        }
        slab_purge_old_mappings(db_alloc(this), oldest_version, new_version);
    }
    let live_versions = top_ref_map_size(trm);
    let dura = si_durability(info);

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
    *fld::<u64>(out, L::GroupWriter_m_oldest_reachable_version) = top_ref_map_first_key(trm);
    *fld::<u64>(out, L::GroupWriter_m_current_version) = new_version;
    *fld::<bool>(out, L::GroupWriter_m_any_new_unreachables) = any_new_unreachables;
    top_ref_map_move_assign(out.add(L::GroupWriter_m_top_ref_map), trm);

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
        (*fld::<core::sync::atomic::AtomicU8>(info, SI_COMMIT_IN_CRITICAL_PHASE)).store(1, Ordering::SeqCst);
        vm_add_version(db_vm(this), new_top_ref as u64, new_file_size as u64, new_version);
        (*fld::<core::sync::atomic::AtomicU8>(info, SI_COMMIT_IN_CRITICAL_PHASE)).store(0, Ordering::SeqCst);
    }
    {
        let _g = ipc_lock_guard(db_controlmutex(this));
        si_atomic_u64(info, SI_NUMBER_OF_VERSIONS).store(live_versions as u64 + 1, Ordering::SeqCst);
        *fld::<u64>(info, SI_LATEST_VERSION_NUMBER) = new_version;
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
unsafe fn start_read_like(ret: *mut [*mut u8; 2], this: *mut u8, version: u64, index: u64, ty: i32, stage: i32) {
    if !db_is_attached(this) {
        throw_stale_accessor(b"Stale transaction");
    }
    (*ret) = [null_mut(); 2];
    let fake = db_fake_read_lock(this);
    let tr = if !fake.is_null() {
        let mut db = db_shared_from_this(this);
        make_transaction_ref(&mut db, db_alloc(this), fake, stage)
    } else {
        let mut rl = grab_read_lock(this, ty, version, index);
        let rlp: *mut u8 = rl.as_mut_ptr().cast();
        let mut g = ReadLockGuard::new(this, rlp);
        read_lock_check(rlp);
        let mut db = db_shared_from_this(this);
        let tr = make_transaction_ref(&mut db, db_alloc(this), rlp, stage);
        drop(db);
        g.release();
        tr
    };
    let tr = core::mem::ManuallyDrop::new(tr);
    *ret = tr.0;
    group_set_file_format_version((*ret)[0], *fld::<i32>(this, L::DB_m_file_format_version));
}

/// `TransactionRef DB::start_read(VersionID)`
#[export_name = "_ZN5realm2DB10start_readENS_9VersionIDE"]
pub unsafe extern "C-unwind" fn db_start_read(ret: *mut [*mut u8; 2], this: *mut u8, version: u64, index: u64) -> *mut [*mut u8; 2] {
    start_read_like(ret, this, version, index, RL_LIVE, TRANSACT_READING);
    ret
}

/// `TransactionRef DB::start_frozen(VersionID)`
#[export_name = "_ZN5realm2DB12start_frozenENS_9VersionIDE"]
pub unsafe extern "C-unwind" fn db_start_frozen(ret: *mut [*mut u8; 2], this: *mut u8, version: u64, index: u64) -> *mut [*mut u8; 2] {
    start_read_like(ret, this, version, index, RL_FROZEN, TRANSACT_FROZEN);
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
    let mut rl = grab_read_lock(this, RL_LIVE, u64::MAX, 0);
    let rlp: *mut u8 = rl.as_mut_ptr().cast();
    let mut g = ReadLockGuard::new(this, rlp);
    read_lock_check(rlp);
    let mut db = db_shared_from_this(this);
    let tr = make_transaction_ref(&mut db, db_alloc(this), rlp, TRANSACT_WRITING);
    drop(db);
    group_set_file_format_version(tr.get(), *fld::<i32>(this, L::DB_m_file_format_version));
    let current_version = *fld::<u64>(rlp, L::RLI_m_version);
    slab_init_mapping_management(db_alloc(this), current_version);
    let repl = db_replication(this);
    if !repl.is_null() {
        repl_initiate_transact(repl, tr.get(), current_version, false);
    }
    g.release();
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
