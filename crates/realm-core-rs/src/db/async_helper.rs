//! The asynchronous functions of `DB`, its constructor and the `DB::create*` factories.

use core::mem::offset_of;

use super::commit_helper::AsyncCommitHelper;
use super::logger::{in_place_block, DbLogger};
use super::*;
use crate::abi::vtable::{address_point, name_bytes, si_class_type_info, Slot};
use crate::interprocess_condvar::{
    interprocess_condvar_ctor_c1 as ipc_condvar_c1, interprocess_condvar_dtor_d1 as ipc_condvar_d1,
};
use crate::mutex::{Condition, Mutex};
use crate::unique_function::{Impl, UniqueFunction};

// ---------------------------------------------------------------------------
// DB::async_* entry points
// ---------------------------------------------------------------------------

/// `*m_commit_helper`
unsafe fn commit_helper<'a>(db: *mut u8) -> &'a AsyncCommitHelper {
    (*db_commit_helper(db)).as_ref().expect("the database has asynchronous writes")
}

/// `void DB::async_begin_write(util::UniqueFunction<void()> fn)` (the
/// argument is passed by invisible reference; it is moved from).
#[export_name = "_ZN5realm2DB17async_begin_writeENS_4util14UniqueFunctionIFvvEEE"]
pub unsafe extern "C-unwind" fn db_async_begin_write(this: *mut u8, f: &mut UniqueFunction) {
    commit_helper(this).begin_write(f.take())
}

/// `void DB::async_end_write()`
#[export_name = "_ZN5realm2DB15async_end_writeEv"]
pub unsafe extern "C-unwind" fn db_async_end_write(this: *mut u8) {
    commit_helper(this).end_write()
}

/// `void DB::async_sync_to_disk(util::UniqueFunction<void()> fn)`
#[export_name = "_ZN5realm2DB18async_sync_to_diskENS_4util14UniqueFunctionIFvvEEE"]
pub unsafe extern "C-unwind" fn db_async_sync_to_disk(this: *mut u8, f: &mut UniqueFunction) {
    commit_helper(this).sync_to_disk(f.take())
}

// --- async_request_write_mutex ----------------------------------------------------

/// The lambda `[weak_tr, cb = std::move(when_acquired)]` in a
/// `UniqueFunction<void()>::SpecificImpl`.
#[repr(C)]
struct GotWriteLock {
    base: Impl,
    transaction: WeakPtr,
    when_acquired: UniqueFunction,
}
const _: () = assert!(size_of::<GotWriteLock>() == 0x20 && offset_of!(GotWriteLock, base) == 0);

extern "C" {
    #[link_name = "_ZTIN5realm4util14UniqueFunctionIFvvEE4ImplE"]
    static UF_IMPL_TI: [u8; 0];
}

const GOT_WRITE_LOCK_NAME: &str = "N5realm4util14UniqueFunctionIFvvEE12SpecificImplIZNS_2DB25async_request_write_mutexERSt10shared_ptrINS_11TransactionEEOS3_EUlvE_EE\0";
static GOT_WRITE_LOCK_TS: [u8; GOT_WRITE_LOCK_NAME.len()] = name_bytes(GOT_WRITE_LOCK_NAME);
static GOT_WRITE_LOCK_TI: [Slot; 3] = si_class_type_info(&GOT_WRITE_LOCK_TS, (&raw const UF_IMPL_TI).cast());
static GOT_WRITE_LOCK_VTABLE: [Slot; 5] = [
    Slot::new(null()),
    Slot::new(GOT_WRITE_LOCK_TI.as_ptr().cast()),
    Slot::new(got_write_lock_d1 as *const u8),
    Slot::new(got_write_lock_d0 as *const u8),
    Slot::new(got_write_lock_call as *const u8),
];

unsafe extern "C-unwind" fn got_write_lock_d1(this: *mut GotWriteLock) {
    (&raw mut (*this).when_acquired).drop_in_place();
    (&raw mut (*this).transaction).drop_in_place();
}
unsafe extern "C-unwind" fn got_write_lock_d0(this: *mut GotWriteLock) {
    got_write_lock_d1(this);
    operator_delete(this.cast(), size_of::<GotWriteLock>());
}

/// The lambda's body.
unsafe extern "C-unwind" fn got_write_lock_call(this: *const GotWriteLock) {
    let Some(tr) = (*this).transaction.lock().filter(|tr| !tr.get().is_null()) else {
        return;
    };
    let t = tr.get();
    let _lck = (*fld::<Mutex>(t, L::Transaction_m_async_mutex)).lock();
    if *fld::<i32>(t, L::Transaction_m_async_stage) == ASYNC_REQUESTING {
        *fld::<i32>(t, L::Transaction_m_async_stage) = ASYNC_HAS_LOCK;
    }
    let logger = db_logger(*fld::<*mut u8>(t, L::Transaction_db));
    if !logger.is_null() {
        let t2 = steady_clock_now();
        if would_log(logger, cat_transaction(), LEVEL_TRACE) {
            let us = (t2 - *fld::<i64>(t, L::Transaction_m_request_time_point)) / 1000;
            logger_do_log(
                logger,
                cat_transaction(),
                LEVEL_TRACE,
                c"Tr %1, Got write lock in %2 us",
                &[p_uint(*fld::<u32>(t, L::Transaction_m_log_id) as u64), p_int(us)],
            );
        }
    }
    if *fld::<bool>(t, L::Transaction_m_waiting_for_write_lock) {
        *fld::<bool>(t, L::Transaction_m_waiting_for_write_lock) = false;
        (*fld::<Condition>(t, L::Transaction_m_async_cv)).notify_one();
    } else if !(*this).when_acquired.is_empty() {
        (*this).when_acquired.call();
    }
    // The transaction is released while the lock is held.
    drop(tr);
}

const ASYNC_REQUESTING: i32 = 1;
const ASYNC_HAS_LOCK: i32 = 2;

/// `void DB::async_request_write_mutex(TransactionRef& tr, util::UniqueFunction<void()>&& when_acquired)`
#[export_name = "_ZN5realm2DB25async_request_write_mutexERSt10shared_ptrINS_11TransactionEEONS_4util14UniqueFunctionIFvvEEE"]
pub unsafe extern "C-unwind" fn db_async_request_write_mutex(
    this: *mut u8,
    tr: &SharedPtr,
    when_acquired: &mut UniqueFunction,
) {
    let t = tr.get();
    {
        let _lck = (*fld::<Mutex>(t, L::Transaction_m_async_mutex)).lock();
        *fld::<i32>(t, L::Transaction_m_async_stage) = ASYNC_REQUESTING;
        *fld::<i64>(t, L::Transaction_m_request_time_point) = steady_clock_now();
        let logger = db_logger(*fld::<*mut u8>(t, L::Transaction_db));
        if !logger.is_null() && would_log(logger, cat_transaction(), LEVEL_TRACE) {
            logger_do_log(
                logger,
                cat_transaction(),
                LEVEL_TRACE,
                c"Tr %1: Async request write lock",
                &[p_uint(*fld::<u32>(t, L::Transaction_m_log_id) as u64)],
            );
        }
    }
    let transaction = WeakPtr::new(tr);
    let when_acquired = when_acquired.take();
    let base = Impl::new(address_point(&GOT_WRITE_LOCK_VTABLE));
    let function = CxxBox::construct(|new: *mut GotWriteLock| new.write(GotWriteLock { base, transaction, when_acquired }));
    commit_helper(this).begin_write(UniqueFunction::from_raw(function.into_raw().cast()));
}

in_place_block!(
    SP_DB_VTABLE,
    [u64; L::DB_SIZE / 8],
    "St23_Sp_counted_ptr_inplaceIN5realm2DBESaIvELN9__gnu_cxx12_Lock_policyE2EE",
    |db: *mut [u64; L::DB_SIZE / 8]| open::db_d1(db.cast())
);

/// `void DB::set_logger(const std::shared_ptr<util::Logger>& logger) noexcept`
#[export_name = "_ZN5realm2DB10set_loggerERKSt10shared_ptrINS_4util6LoggerEE"]
pub unsafe extern "C-unwind" fn db_set_logger(this: *mut u8, logger: *const [*mut u8; 2]) {
    crate::cxx::noexcept(|| {
        if !(*logger)[0].is_null() {
            set_logger_part(this, logger);
        }
    })
}

/// `m_logger = std::make_shared<DBLogger>(logger, m_log_id);`
pub(super) unsafe fn set_logger_part(this: *mut u8, logger: *const [*mut u8; 2]) {
    let base_logger = &*logger.cast::<SharedPtr>();
    let new = DbLogger::make_shared(base_logger, *fld::<u32>(this, L::DB_m_log_id));
    *fld::<SharedPtr>(this, L::DB_m_logger) = new;
}

// ---------------------------------------------------------------------------
// DB::DB and DB::create
// ---------------------------------------------------------------------------

pub(super) const DB_BLOCK_SIZE: usize = 0x3d8;
const SP_OBJ: usize = 0x10;
const _: () = assert!(DB_BLOCK_SIZE == SP_OBJ + L::DB_SIZE);

/// `std::function<void(int, int)>` manager call: `op` 2 = clone, 3 = destroy.
/// `src._M_manager(dest, src, op)`
unsafe fn function_manager(dest: *mut u8, src: *const u8, op: i32) {
    let mgr: unsafe extern "C-unwind" fn(*mut u8, *const u8, i32) -> bool =
        core::mem::transmute(*fld::<*const u8>(src, 16));
    mgr(dest, src, op);
}

/// `DB::DB(Private, const DBOptions& options)`
#[export_name = "_ZN5realm2DBC2ENS0_7PrivateERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_c2(this: *mut u8, options: *const u8) {
    db_construct(this, options)
}
#[export_name = "_ZN5realm2DBC1ENS0_7PrivateERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_c1(this: *mut u8, options: *const u8) {
    db_construct(this, options)
}

unsafe fn db_construct(this: *mut u8, options: *const u8) {
    core::ptr::write_bytes(this, 0, 0x3c);
    slab_c1(db_alloc(this));
    // Members destroyed if a later step throws, in reverse order.
    struct Undo {
        db: *mut u8,
        stage: u32,
    }
    impl Drop for Undo {
        fn drop(&mut self) {
            unsafe {
                let db = self.db;
                if self.stage >= 5 {
                    ipc_condvar_d1(db.add(L::DB_m_pick_next_writer));
                }
                if self.stage >= 4 {
                    ipc_condvar_d1(db.add(L::DB_m_new_commit_available));
                }
                if self.stage >= 3 {
                    let p = *fld::<*mut u8>(db, L::DB_m_fake_read_lock_if_immutable);
                    if !p.is_null() {
                        operator_delete(p, L::RLI_SIZE);
                    }
                    std_string_dispose(db.add(L::DB_m_db_path));
                    db_in_memory_info(db).drop_in_place();
                    mapbase_d2(db.add(L::DB_m_file_map).cast());
                }
                if self.stage >= 2 {
                    file_d1(db.add(L::DB_m_file).cast());
                }
                if self.stage >= 1 {
                    let v = db.add(L::DB_m_local_locks_held);
                    let s = *fld::<*mut u8>(v, 0);
                    if !s.is_null() {
                        operator_delete(s, *fld::<usize>(v, 16) - s as usize);
                    }
                    db_marker_observer(db).drop_in_place();
                    db_version_manager(db).drop_in_place();
                    let h = *fld::<*mut u8>(db, L::DB_m_history);
                    if !h.is_null() {
                        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(h, 8));
                        f(h);
                    }
                    slab_d1(db_alloc(db));
                    let cb = *fld::<*mut u8>(db, 8);
                    if !cb.is_null() {
                        sp_weak_release(cb);
                    }
                }
            }
        }
    }
    let mut undo = Undo { db: this, stage: 1 };
    core::ptr::write_bytes(this.add(L::DB_m_history), 0, 0x30);
    *fld::<u64>(this, 0x250) = 0;
    core::ptr::write_bytes(this.add(L::DB_m_local_locks_held), 0, 24);
    *fld::<u32>(this, L::DB_m_evac_stage) = 0;
    file_c1(this.add(L::DB_m_file).cast());
    undo.stage = 2;
    mapbase_c2(this.add(L::DB_m_file_map).cast());
    *fld::<u16>(this, L::DB_m_wait_for_change_enabled) = 1;
    let path = this.add(L::DB_m_db_path);
    *fld::<*mut u8>(path, 0) = path.add(16);
    *fld::<usize>(path, 8) = 0;
    *path.add(16) = 0;
    *fld::<i32>(this, L::DB_m_file_format_version) = 0;
    core::ptr::write_bytes(this.add(L::DB_m_in_memory_info), 0, 16);
    core::ptr::write_bytes(this.add(L::DB_m_writemutex), 0, 32);
    undo.stage = 3;
    ipc_condvar_c1(this.add(L::DB_m_new_commit_available));
    undo.stage = 4;
    ipc_condvar_c1(this.add(L::DB_m_pick_next_writer));
    undo.stage = 5;
    // m_upgrade_callback(options.upgrade_callback) (a copy: options is const)
    let cbk = this.add(L::DB_m_upgrade_callback);
    core::ptr::write_bytes(cbk, 0, 32);
    let src = options.add(L::DBOptions_upgrade_callback);
    if !(*fld::<*const u8>(src, 16)).is_null() {
        function_manager(cbk, src, 2);
        *fld::<[u64; 2]>(cbk, 16) = *fld::<[u64; 2]>(src, 16);
    }
    core::mem::forget(undo);
    *fld::<u64>(this, 0x3a0) = 0;
    db_commit_helper(this).write(None);
    *fld::<[u64; 2]>(this, L::DB_m_logger) = [0; 2];
    core::ptr::write_bytes(this.add(0x380), 0, 32);
    *fld::<u64>(this, 0x3b8) = 0;
    *fld::<u8>(this, L::DB_m_is_sync_agent) = 0;
    *fld::<u32>(this, L::DB_m_log_id) = ((this as usize >> 4) & 0xffff) as u32;
    core::ptr::write_bytes(this.add(L::DB_m_commit_listeners), 0, 16);
    if *fld::<bool>(options, L::DBOptions_enable_async_writes) {
        struct Rest(*mut u8);
        impl Drop for Rest {
            fn drop(&mut self) {
                unsafe { open::db_destroy_from_upgrade_callback(self.0) }
            }
        }
        let g = Rest(this);
        let helper = AsyncCommitHelper::new(this);
        core::mem::forget(g);
        *db_commit_helper(this) = Some(helper);
    }
}

/// `std::make_shared<DB>(Private(), options)` into `ret`.
unsafe fn make_shared_db(ret: *mut [*mut u8; 2], options: *const u8) {
    let block = operator_new(DB_BLOCK_SIZE);
    *fld::<u64>(block, 8) = 0x1_0000_0001;
    *(block as *mut *const u8) = address_point(&SP_DB_VTABLE);
    struct Free(*mut u8);
    impl Drop for Free {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, DB_BLOCK_SIZE) }
        }
    }
    let g = Free(block);
    let db = block.add(SP_OBJ);
    db_construct(db, options);
    core::mem::forget(g);
    (*ret) = [db, block];
    // __enable_shared_from_this_base: set the weak_this if it has expired.
    let wcb = *fld::<*mut u8>(db, 8);
    if wcb.is_null() || *fld::<i32>(wcb, 8) == 0 {
        sp_weak_add_ref(block);
        *fld::<*mut u8>(db, 0) = db;
        *fld::<*mut u8>(db, 8) = block;
        if !wcb.is_null() {
            sp_weak_release(wcb);
        }
    }
}

/// The returned `DBRef` (sret), released if `open` throws.
struct RetRef(*mut [*mut u8; 2]);
impl Drop for RetRef {
    fn drop(&mut self) {
        unsafe {
            let cb = (*self.0)[1];
            if !cb.is_null() {
                sp_release(cb);
            }
        }
    }
}

/// `DBRef DB::create(const std::string& file, const DBOptions& options)`
#[export_name = "_ZN5realm2DB6createERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_create(ret: *mut [*mut u8; 2], file: *const u8, options: *const u8) -> *mut [*mut u8; 2] {
    make_shared_db(ret, options);
    let g = RetRef(ret);
    open::db_open(( *ret)[0], file, options);
    core::mem::forget(g);
    ret
}

/// `DBRef DB::create(Replication& repl, const std::string& file, const DBOptions& options)`
#[export_name = "_ZN5realm2DB6createERNS_11ReplicationERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_create_repl(ret: *mut [*mut u8; 2], repl: *mut u8, file: *const u8, options: *const u8) -> *mut [*mut u8; 2] {
    make_shared_db(ret, options);
    let g = RetRef(ret);
    open::db_open_repl(( *ret)[0], repl, file, options);
    core::mem::forget(g);
    ret
}

/// `retval->m_history = std::move(repl);` (deleting a previous history).
unsafe fn take_history(db: *mut u8, repl: *mut *mut u8) -> *mut u8 {
    let r = core::mem::replace(&mut *repl, null_mut());
    let old = core::mem::replace(&mut *fld::<*mut u8>(db, L::DB_m_history), r);
    if !old.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(old, 8));
        f(old);
    }
    r
}

/// `DBRef DB::create(std::unique_ptr<Replication> repl, const std::string& file, const DBOptions& options)`
#[export_name = "_ZN5realm2DB6createESt10unique_ptrINS_11ReplicationESt14default_deleteIS2_EERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_create_unique_repl(
    ret: *mut [*mut u8; 2],
    repl: *mut *mut u8,
    file: *const u8,
    options: *const u8,
) -> *mut [*mut u8; 2] {
    make_shared_db(ret, options);
    let g = RetRef(ret);
    let db = (*ret)[0];
    let r = take_history(db, repl);
    open::db_open_repl(db, r, file, options);
    core::mem::forget(g);
    ret
}

/// `DBRef DB::create(std::unique_ptr<Replication> repl, const DBOptions& options)`
#[export_name = "_ZN5realm2DB6createESt10unique_ptrINS_11ReplicationESt14default_deleteIS2_EERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_create_in_memory_repl(ret: *mut [*mut u8; 2], repl: *mut *mut u8, options: *const u8) -> *mut [*mut u8; 2] {
    make_shared_db(ret, options);
    let g = RetRef(ret);
    let db = (*ret)[0];
    let r = take_history(db, repl);
    open::db_open_in_memory(db, r, options);
    core::mem::forget(g);
    ret
}

/// `DBRef DB::create_in_memory(std::unique_ptr<Replication> repl, const std::string& in_memory_path, const DBOptions& options)`
#[export_name = "_ZN5realm2DB16create_in_memoryESt10unique_ptrINS_11ReplicationESt14default_deleteIS2_EERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKNS_9DBOptionsE"]
pub unsafe extern "C-unwind" fn db_create_in_memory(
    ret: *mut [*mut u8; 2],
    repl: *mut *mut u8,
    in_memory_path: *const u8,
    options: *const u8,
) -> *mut [*mut u8; 2] {
    // create(std::move(repl), options): the unique_ptr temporary is moved
    // into the parameter, then destroyed (empty) after the call.
    let mut tmp: *mut u8 = core::mem::replace(&mut *repl, null_mut());
    struct DelRepl(*mut *mut u8);
    impl Drop for DelRepl {
        fn drop(&mut self) {
            unsafe {
                let r = *self.0;
                if !r.is_null() {
                    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(r, 8));
                    f(r);
                }
            }
        }
    }
    let g = DelRepl(&mut tmp);
    db_create_in_memory_repl(ret, &mut tmp, options);
    drop(g);
    let rg = RetRef(ret);
    s_copy_assign((*ret)[0].add(L::DB_m_db_path), s_bytes(in_memory_path));
    core::mem::forget(rg);
    ret
}

/// `DBRef DB::create(BinaryData buffer, bool take_ownership)`
#[export_name = "_ZN5realm2DB6createENS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn db_create_buffer(ret: *mut [*mut u8; 2], data: *const u8, size: usize, take_ownership: u32) -> *mut [*mut u8; 2] {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let take_ownership: bool = take_ownership as u8 != 0;
    let mut options = open::LocalOptions::new();
    options.init();
    *fld::<bool>(options.ptr(), L::DBOptions_is_immutable) = true;
    make_shared_db(ret, options.ptr());
    let g = RetRef(ret);
    open::db_open_buffer((*ret)[0], data, size, (take_ownership) as u32);
    core::mem::forget(g);
    options.destroy();
    ret
}
