//! `DB::AsyncCommitHelper`, `DBLogger`, the DB constructor and the
//! `DB::create*` factories.

use super::*;
use crate::logger::Slot;

// ---------------------------------------------------------------------------
// libstdc++ pieces
// ---------------------------------------------------------------------------

extern "C" {
    #[link_name = "_ZSt9terminatev"]
    fn std_terminate() -> !;
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNSt18condition_variableC1Ev"]
    fn cv_c1(cv: *mut u8);
    #[link_name = "_ZNSt18condition_variableD1Ev"]
    fn cv_d1(cv: *mut u8);
    #[link_name = "_ZNSt18condition_variable10notify_oneEv"]
    fn cv_notify_one(cv: *mut u8);
    #[link_name = "_ZNSt18condition_variable10notify_allEv"]
    fn cv_notify_all(cv: *mut u8);
    #[link_name = "_ZNSt18condition_variable4waitERSt11unique_lockISt5mutexE"]
    fn cv_wait(cv: *mut u8, lock: *mut UniqueLockRepr);
    #[link_name = "_ZNSt6thread4joinEv"]
    fn thread_join(t: *mut u8);
    #[link_name = "_ZNSt6thread15_M_start_threadESt10unique_ptrINS_6_StateESt14default_deleteIS1_EEPFvvE"]
    fn thread_start(t: *mut u8, state: *mut *mut u8, depend: unsafe extern "C" fn());
    #[link_name = "_ZNSt6thread6_StateD2Ev"]
    fn thread_state_d2(p: *mut u8);
    #[link_name = "_ZSt28__throw_bad_array_new_lengthv"]
    fn throw_bad_array_new_length() -> !;
    #[link_name = "_ZSt17__throw_bad_allocv"]
    fn throw_bad_alloc() -> !;
    #[link_name = "_ZNSo9_M_insertImEERSoT_"]
    fn ostream_insert_ulong(out: *mut u8, v: u64) -> *mut u8;
}
#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZTINSt6thread6_StateE"]
    static THREAD_STATE_TI: [u8; 0];
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm4util6LoggerE"]
    static LOGGER_TI: [u8; 0];
    #[link_name = "_ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_COUNTED_BASE_TI: [u8; 0];
    #[link_name = "_ZZNSt19_Sp_make_shared_tag5_S_tiEvE5__tag"]
    static SP_MAKE_SHARED_TAG_TI: u8;
    #[link_name = "_ZTSSt19_Sp_make_shared_tag"]
    static SP_MAKE_SHARED_TAG_NAME: u8;
    fn strcmp(a: *const u8, b: *const u8) -> i32;
    fn memmove(d: *mut u8, s: *const u8, n: usize) -> *mut u8;
}

/// `std::unique_lock<std::mutex>` as `condition_variable::wait` sees it.
#[repr(C)]
struct UniqueLockRepr {
    m: *mut u8,
    owns: bool,
}
const _: () = assert!(core::mem::size_of::<UniqueLockRepr>() == 16);

/// `std::thread::_M_thread_deps_never_run()` (an empty inline function whose
/// address is passed to `_M_start_thread`).
unsafe extern "C" fn thread_deps_never_run() {}

// ---------------------------------------------------------------------------
// util::UniqueFunction<void()>: a pointer to an `Impl` (vtable: D1, D0, call)
// ---------------------------------------------------------------------------

#[inline]
pub(super) unsafe fn uf_call(f: *mut u8) {
    let g: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(f, 0x10));
    g(f)
}
/// `~UniqueFunction()` / `= nullptr` on the impl pointer.
#[inline]
pub(super) unsafe fn uf_delete(f: *mut u8) {
    if !f.is_null() {
        let g: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(f, 8));
        g(f)
    }
}

/// A `UniqueFunction<void()>` local, destroyed with the scope.
struct LocalUf(*mut u8);
impl Drop for LocalUf {
    fn drop(&mut self) {
        let p = core::mem::replace(&mut self.0, null_mut());
        unsafe { uf_delete(p) }
    }
}

// ---------------------------------------------------------------------------
// std::deque<UniqueFunction<void()>> (8-byte elements, 512-byte nodes)
// ---------------------------------------------------------------------------

const DQ_MAP: usize = 0;
const DQ_MAP_SIZE: usize = 8;
const DQ_START: usize = 16;
const DQ_FINISH: usize = 48;
const IT_CUR: usize = 0;
const IT_FIRST: usize = 8;
const IT_LAST: usize = 16;
const IT_NODE: usize = 24;
const DQ_NODE_BYTES: usize = 0x200;
const DQ_MAX_SIZE: usize = 0x1fff_ffff_ffff_ffff;

#[inline]
unsafe fn it(dq: *mut u8, which: usize, f: usize) -> *mut *mut u8 {
    fld::<*mut u8>(dq, which + f)
}
unsafe fn it_set_node(dq: *mut u8, which: usize, node: *mut *mut u8) {
    *fld::<*mut *mut u8>(dq, which + IT_NODE) = node;
    let first = *node;
    *it(dq, which, IT_FIRST) = first;
    *it(dq, which, IT_LAST) = first.add(DQ_NODE_BYTES);
}

/// `_Deque_base::_M_initialize_map(0)`: an 8-slot map with one node.
unsafe fn dq_init(dq: *mut u8) {
    core::ptr::write_bytes(dq, 0, 80);
    *fld::<usize>(dq, DQ_MAP_SIZE) = 8;
    let map = operator_new(8 * 8) as *mut *mut u8;
    *fld::<*mut *mut u8>(dq, DQ_MAP) = map;
    let nstart = map.add((8 - 1) / 2);
    // _M_initialize_map: if creating the first node throws, the map is freed
    // and reset before the exception propagates.
    struct MapGuard(*mut u8);
    impl Drop for MapGuard {
        fn drop(&mut self) {
            unsafe {
                operator_delete(*fld::<*mut u8>(self.0, DQ_MAP), 8 * 8);
                *fld::<*mut u8>(self.0, DQ_MAP) = core::ptr::null_mut();
                *fld::<usize>(self.0, DQ_MAP_SIZE) = 0;
            }
        }
    }
    let guard = MapGuard(dq);
    *nstart = operator_new(DQ_NODE_BYTES);
    core::mem::forget(guard);
    it_set_node(dq, DQ_START, nstart);
    it_set_node(dq, DQ_FINISH, nstart);
    *it(dq, DQ_START, IT_CUR) = *it(dq, DQ_START, IT_FIRST);
    *it(dq, DQ_FINISH, IT_CUR) = *it(dq, DQ_START, IT_FIRST);
}

unsafe fn dq_empty(dq: *mut u8) -> bool {
    *it(dq, DQ_START, IT_CUR) == *it(dq, DQ_FINISH, IT_CUR)
}

unsafe fn dq_size(dq: *mut u8) -> usize {
    let snode = *fld::<*mut *mut u8>(dq, DQ_START + IT_NODE);
    let fnode = *fld::<*mut *mut u8>(dq, DQ_FINISH + IT_NODE);
    let nodes = (fnode as isize - snode as isize) / 8;
    let full = (nodes - if fnode.is_null() { 0 } else { 1 }) as usize;
    full.wrapping_mul(64)
        .wrapping_add((*it(dq, DQ_FINISH, IT_CUR) as usize - *it(dq, DQ_FINISH, IT_FIRST) as usize) / 8)
        .wrapping_add((*it(dq, DQ_START, IT_LAST) as usize - *it(dq, DQ_START, IT_CUR) as usize) / 8)
}

/// `_M_reallocate_map(1, false)`
unsafe fn dq_reallocate_map(dq: *mut u8) {
    let map = *fld::<*mut *mut u8>(dq, DQ_MAP);
    let map_size = *fld::<usize>(dq, DQ_MAP_SIZE);
    let snode = *fld::<*mut *mut u8>(dq, DQ_START + IT_NODE);
    let fnode = *fld::<*mut *mut u8>(dq, DQ_FINISH + IT_NODE);
    let old_num_nodes = (fnode as usize - snode as usize) / 8 + 1;
    let new_num_nodes = old_num_nodes + 1;
    let bytes = (fnode as usize + 8) - snode as usize;
    let new_nstart;
    if map_size > 2 * new_num_nodes {
        new_nstart = map.add((map_size - new_num_nodes) / 2);
        if new_nstart < snode {
            if bytes > 8 {
                memmove(new_nstart.cast(), snode.cast(), bytes);
            } else if bytes == 8 {
                *new_nstart = *snode;
            }
        } else if bytes > 8 {
            memmove(new_nstart.cast::<u8>().add(old_num_nodes * 8 - bytes), snode.cast(), bytes);
        } else if bytes == 8 {
            *new_nstart.add(old_num_nodes - 1) = *snode;
        }
    } else {
        let new_map_size = map_size + core::cmp::max(map_size, 1) + 2;
        if new_map_size > (usize::MAX >> 4) {
            if new_map_size > (usize::MAX >> 3) {
                throw_bad_array_new_length();
            }
            throw_bad_alloc();
        }
        let new_map = operator_new(new_map_size * 8) as *mut *mut u8;
        new_nstart = new_map.add((new_map_size - new_num_nodes) / 2);
        if bytes > 8 {
            memmove(new_nstart.cast(), snode.cast(), bytes);
        } else if bytes == 8 {
            *new_nstart = *snode;
        }
        operator_delete(map.cast(), map_size * 8);
        *fld::<*mut *mut u8>(dq, DQ_MAP) = new_map;
        *fld::<usize>(dq, DQ_MAP_SIZE) = new_map_size;
    }
    it_set_node(dq, DQ_START, new_nstart);
    it_set_node(dq, DQ_FINISH, new_nstart.add(old_num_nodes - 1));
}

/// `emplace_back(std::move(f))`
unsafe fn dq_push_back(dq: *mut u8, f: *mut u8) {
    let cur = *it(dq, DQ_FINISH, IT_CUR);
    if cur != (*it(dq, DQ_FINISH, IT_LAST)).sub(8) {
        *(cur as *mut *mut u8) = f;
        *it(dq, DQ_FINISH, IT_CUR) = cur.add(8);
        return;
    }
    // _M_push_back_aux
    if dq_size(dq) == DQ_MAX_SIZE {
        throw_length_error(c"cannot create std::deque larger than max_size()".as_ptr().cast());
    }
    let map = *fld::<*mut *mut u8>(dq, DQ_MAP);
    let map_size = *fld::<usize>(dq, DQ_MAP_SIZE);
    let fnode = *fld::<*mut *mut u8>(dq, DQ_FINISH + IT_NODE);
    if map_size - (fnode as usize - map as usize) / 8 < 2 {
        dq_reallocate_map(dq);
    }
    let fnode = *fld::<*mut *mut u8>(dq, DQ_FINISH + IT_NODE);
    *fnode.add(1) = operator_new(DQ_NODE_BYTES);
    let cur = *it(dq, DQ_FINISH, IT_CUR);
    *(cur as *mut *mut u8) = f;
    it_set_node(dq, DQ_FINISH, fnode.add(1));
    *it(dq, DQ_FINISH, IT_CUR) = *it(dq, DQ_FINISH, IT_FIRST);
}

/// `auto f = std::move(front()); pop_front();`
unsafe fn dq_take_front(dq: *mut u8) -> *mut u8 {
    let cur = *it(dq, DQ_START, IT_CUR);
    let f = *(cur as *mut *mut u8);
    *(cur as *mut *mut u8) = null_mut();
    if cur != (*it(dq, DQ_START, IT_LAST)).sub(8) {
        *it(dq, DQ_START, IT_CUR) = cur.add(8);
    } else {
        operator_delete(*it(dq, DQ_START, IT_FIRST), DQ_NODE_BYTES);
        let snode = *fld::<*mut *mut u8>(dq, DQ_START + IT_NODE);
        it_set_node(dq, DQ_START, snode.add(1));
        *it(dq, DQ_START, IT_CUR) = *it(dq, DQ_START, IT_FIRST);
    }
    f
}

/// `~deque()`
unsafe fn dq_destroy(dq: *mut u8) {
    let snode = *fld::<*mut *mut u8>(dq, DQ_START + IT_NODE);
    let fnode = *fld::<*mut *mut u8>(dq, DQ_FINISH + IT_NODE);
    let mut n = snode.add(1);
    while n < fnode {
        let mut p = *n as *mut *mut u8;
        let end = (*n).add(DQ_NODE_BYTES) as *mut *mut u8;
        while p != end {
            uf_delete(*p);
            p = p.add(1);
        }
        n = n.add(1);
    }
    let scur = *it(dq, DQ_START, IT_CUR) as *mut *mut u8;
    let fcur = *it(dq, DQ_FINISH, IT_CUR) as *mut *mut u8;
    if snode != fnode {
        let mut p = scur;
        let end = *it(dq, DQ_START, IT_LAST) as *mut *mut u8;
        while p != end {
            uf_delete(*p);
            p = p.add(1);
        }
        let mut p = *it(dq, DQ_FINISH, IT_FIRST) as *mut *mut u8;
        while p != fcur {
            uf_delete(*p);
            p = p.add(1);
        }
    } else {
        let mut p = scur;
        while p != fcur {
            uf_delete(*p);
            p = p.add(1);
        }
    }
    let map = *fld::<*mut *mut u8>(dq, DQ_MAP);
    if !map.is_null() {
        let mut n = snode;
        while n < fnode.add(1) {
            operator_delete(*n, DQ_NODE_BYTES);
            n = n.add(1);
        }
        operator_delete(map.cast(), *fld::<usize>(dq, DQ_MAP_SIZE) * 8);
    }
}

// ---------------------------------------------------------------------------
// DB::AsyncCommitHelper
// ---------------------------------------------------------------------------

const ACH_DB: usize = 0;
const ACH_THREAD: usize = 8;
const ACH_MUTEX: usize = 0x10;
const ACH_CV_WORKER: usize = 0x38;
const ACH_CV_CALLERS: usize = 0x68;
const ACH_PENDING_WRITES: usize = 0x98;
const ACH_PENDING_SYNC: usize = 0xe8;
const ACH_CLAIM_TICKET: usize = 0xf0;
const ACH_CLAIM_FULFILLED: usize = 0xf8;
const ACH_PENDING_MX_RELEASE: usize = 0x100;
const ACH_RUNNING: usize = 0x101;
const ACH_HAS_WRITE_MUTEX: usize = 0x102;
const ACH_OWNS_WRITE_MUTEX: usize = 0x103;
const ACH_WAITING_FOR_WRITE_MUTEX: usize = 0x104;
pub(super) const ACH_SIZE: usize = 0x108;

#[inline]
unsafe fn flag(h: *mut u8, off: usize) -> *mut bool {
    fld::<bool>(h, off)
}

/// A `std::unique_lock<std::mutex>` on the helper's mutex, in the layout
/// `condition_variable::wait` takes.
struct HelperLock(UniqueLockRepr);
impl HelperLock {
    unsafe fn new(h: *mut u8) -> Self {
        let m = h.add(ACH_MUTEX);
        std_mutex_lock(m);
        HelperLock(UniqueLockRepr { m, owns: true })
    }
    unsafe fn lock(&mut self) {
        std_mutex_lock(self.0.m);
        self.0.owns = true;
    }
    unsafe fn unlock(&mut self) {
        std_mutex_unlock(self.0.m);
        self.0.owns = false;
    }
    unsafe fn wait(&mut self, cv: *mut u8) {
        cv_wait(cv, &mut self.0)
    }
}
impl Drop for HelperLock {
    fn drop(&mut self) {
        if self.0.owns {
            unsafe { std_mutex_unlock(self.0.m) }
        }
    }
}

/// `std::make_unique<AsyncCommitHelper>(db)`
pub(super) unsafe fn helper_new(db: *mut u8) -> *mut u8 {
    let h = operator_new(ACH_SIZE);
    *fld::<*mut u8>(h, ACH_DB) = db;
    *fld::<u64>(h, ACH_THREAD) = 0;
    core::ptr::write_bytes(h.add(ACH_MUTEX), 0, L::StdMutex_SIZE);
    struct Undo(*mut u8, u32);
    impl Drop for Undo {
        fn drop(&mut self) {
            unsafe {
                if self.1 >= 2 {
                    cv_d1(self.0.add(ACH_CV_CALLERS));
                }
                if self.1 >= 1 {
                    cv_d1(self.0.add(ACH_CV_WORKER));
                }
                operator_delete(self.0, ACH_SIZE);
            }
        }
    }
    let mut undo = Undo(h, 0);
    cv_c1(h.add(ACH_CV_WORKER));
    undo.1 = 1;
    cv_c1(h.add(ACH_CV_CALLERS));
    undo.1 = 2;
    dq_init(h.add(ACH_PENDING_WRITES));
    core::mem::forget(undo);
    *fld::<*mut u8>(h, ACH_PENDING_SYNC) = null_mut();
    *fld::<usize>(h, ACH_CLAIM_TICKET) = 0;
    *fld::<usize>(h, ACH_CLAIM_FULFILLED) = 0;
    *fld::<u32>(h, ACH_PENDING_MX_RELEASE) = 0;
    *fld::<u8>(h, ACH_WAITING_FOR_WRITE_MUTEX) = 0;
    h
}

/// `~AsyncCommitHelper()` then `operator delete`.
pub(super) unsafe fn helper_delete(h: *mut u8) {
    helper_destroy(h);
    operator_delete(h, ACH_SIZE);
}

/// `~AsyncCommitHelper()`
pub(super) unsafe fn helper_destroy(h: *mut u8) {
    {
        let mut lg = HelperLock::new(h);
        if *flag(h, ACH_RUNNING) {
            *flag(h, ACH_RUNNING) = false;
            cv_notify_one(h.add(ACH_CV_WORKER));
            lg.unlock();
            drop(lg);
            thread_join(h.add(ACH_THREAD));
        }
    }
    uf_delete(*fld::<*mut u8>(h, ACH_PENDING_SYNC));
    dq_destroy(h.add(ACH_PENDING_WRITES));
    cv_d1(h.add(ACH_CV_CALLERS));
    cv_d1(h.add(ACH_CV_WORKER));
    if *fld::<u64>(h, ACH_THREAD) != 0 {
        std_terminate();
    }
}

unsafe fn has_pending_write_requests(h: *mut u8) -> bool {
    *fld::<usize>(h, ACH_CLAIM_FULFILLED) < *fld::<usize>(h, ACH_CLAIM_TICKET)
        || !dq_empty(h.add(ACH_PENDING_WRITES))
}

/// `start_thread()`: `m_thread = std::thread([this] { main(); });`
unsafe fn start_thread(h: *mut u8) {
    if *flag(h, ACH_RUNNING) {
        return;
    }
    *flag(h, ACH_RUNNING) = true;
    let mut id: u64 = 0;
    let state = operator_new(STATE_IMPL_SIZE);
    *(state as *mut *const u8) = STATE_IMPL_VTABLE.0.as_ptr().add(2).cast();
    *fld::<*mut u8>(state, 8) = h;
    struct StatePtr(*mut u8);
    impl Drop for StatePtr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(self.0, 8));
                    f(self.0)
                }
            }
        }
    }
    let mut sp = StatePtr(state);
    thread_start((&raw mut id).cast(), &mut sp.0, thread_deps_never_run);
    drop(sp);
    if *fld::<u64>(h, ACH_THREAD) != 0 {
        std_terminate();
    }
    *fld::<u64>(h, ACH_THREAD) = id;
}

/// `begin_write(fn)`
unsafe fn helper_begin_write(h: *mut u8, f: *mut u8) {
    let _lg = HelperLock::new(h);
    start_thread(h);
    dq_push_back(h.add(ACH_PENDING_WRITES), f);
    cv_notify_one(h.add(ACH_CV_WORKER));
}

/// `InterprocessMutex::is_thread_confined` (interprocess_mutex.hpp): false only on Apple platforms.
const INTERPROCESS_MUTEX_IS_THREAD_CONFINED: bool = !cfg!(target_vendor = "apple");

/// `blocking_begin_write()`
pub(super) unsafe fn blocking_begin_write(h: *mut u8) {
    let mut lg = HelperLock::new(h);
    // `!InterprocessMutex::is_thread_confined && ...`: the mutex is thread-confined
    // everywhere but Apple platforms, so elsewhere the worker always takes it.
    let can_lock_on_caller = !INTERPROCESS_MUTEX_IS_THREAD_CONFINED
        && !*flag(h, ACH_OWNS_WRITE_MUTEX)
        && dq_empty(h.add(ACH_PENDING_WRITES))
        && *fld::<usize>(h, ACH_CLAIM_TICKET) == *fld::<usize>(h, ACH_CLAIM_FULFILLED);
    if can_lock_on_caller {
        *flag(h, ACH_WAITING_FOR_WRITE_MUTEX) = true;
        lg.unlock();
        txn::db_do_begin_write(*fld::<*mut u8>(h, ACH_DB));
        lg.lock();
        *flag(h, ACH_WAITING_FOR_WRITE_MUTEX) = false;
        *flag(h, ACH_HAS_WRITE_MUTEX) = true;
        *flag(h, ACH_OWNS_WRITE_MUTEX) = false;
        return;
    }
    start_thread(h);
    let ticket = *fld::<usize>(h, ACH_CLAIM_TICKET) + 1;
    *fld::<usize>(h, ACH_CLAIM_TICKET) = ticket;
    cv_notify_one(h.add(ACH_CV_WORKER));
    while ticket != *fld::<usize>(h, ACH_CLAIM_FULFILLED) {
        lg.wait(h.add(ACH_CV_CALLERS));
    }
}

/// `end_write()`
unsafe fn helper_end_write(h: *mut u8) {
    let _lg = HelperLock::new(h);
    if *flag(h, ACH_OWNS_WRITE_MUTEX) {
        *flag(h, ACH_PENDING_MX_RELEASE) = true;
        cv_notify_one(h.add(ACH_CV_WORKER));
    } else {
        txn::db_do_end_write(*fld::<*mut u8>(h, ACH_DB));
        *flag(h, ACH_HAS_WRITE_MUTEX) = false;
    }
}

/// `blocking_end_write()`
pub(super) unsafe fn blocking_end_write(h: *mut u8) -> bool {
    let mut lg = HelperLock::new(h);
    if !*flag(h, ACH_HAS_WRITE_MUTEX) {
        return false;
    }
    if *flag(h, ACH_OWNS_WRITE_MUTEX) {
        *flag(h, ACH_PENDING_MX_RELEASE) = true;
        cv_notify_one(h.add(ACH_CV_WORKER));
        while *flag(h, ACH_PENDING_MX_RELEASE) {
            lg.wait(h.add(ACH_CV_CALLERS));
        }
    } else {
        txn::db_do_end_write(*fld::<*mut u8>(h, ACH_DB));
        *flag(h, ACH_HAS_WRITE_MUTEX) = false;
        if has_pending_write_requests(h) {
            lg.unlock();
            cv_notify_one(h.add(ACH_CV_WORKER));
        }
    }
    true
}

/// `sync_to_disk(fn)`
unsafe fn helper_sync_to_disk(h: *mut u8, f: *mut u8) {
    let _lg = HelperLock::new(h);
    start_thread(h);
    // m_pending_sync = std::move(fn)
    let old = core::mem::replace(&mut *fld::<*mut u8>(h, ACH_PENDING_SYNC), f);
    uf_delete(old);
    cv_notify_one(h.add(ACH_CV_WORKER));
}

/// `void DB::AsyncCommitHelper::main()`
unsafe fn helper_main(h: *mut u8) {
    let db = *fld::<*mut u8>(h, ACH_DB);
    let mut lg = HelperLock::new(h);
    while *flag(h, ACH_RUNNING) {
        if *flag(h, ACH_HAS_WRITE_MUTEX) {
            let cb = core::mem::replace(&mut *fld::<*mut u8>(h, ACH_PENDING_SYNC), null_mut());
            if !cb.is_null() {
                let mut cb = LocalUf(cb);
                lg.unlock();
                uf_call(cb.0);
                uf_delete(core::mem::replace(&mut cb.0, null_mut()));
                lg.lock();
                *flag(h, ACH_PENDING_MX_RELEASE) = true;
            }
            if *flag(h, ACH_PENDING_MX_RELEASE) {
                txn::db_do_end_write(db);
                *flag(h, ACH_PENDING_MX_RELEASE) = false;
                *flag(h, ACH_HAS_WRITE_MUTEX) = false;
                *flag(h, ACH_OWNS_WRITE_MUTEX) = false;
                lg.unlock();
                cv_notify_all(h.add(ACH_CV_CALLERS));
                lg.lock();
                continue;
            }
        } else if !*flag(h, ACH_WAITING_FOR_WRITE_MUTEX) && has_pending_write_requests(h) {
            lg.unlock();
            txn::db_do_begin_write(db);
            lg.lock();
            *flag(h, ACH_HAS_WRITE_MUTEX) = true;
            *flag(h, ACH_OWNS_WRITE_MUTEX) = true;
            if *fld::<usize>(h, ACH_CLAIM_FULFILLED) < *fld::<usize>(h, ACH_CLAIM_TICKET) {
                *fld::<usize>(h, ACH_CLAIM_FULFILLED) += 1;
                cv_notify_all(h.add(ACH_CV_CALLERS));
                continue;
            }
            let mut callback = LocalUf(dq_take_front(h.add(ACH_PENDING_WRITES)));
            lg.unlock();
            uf_call(callback.0);
            uf_delete(core::mem::replace(&mut callback.0, null_mut()));
            lg.lock();
            continue;
        }
        lg.wait(h.add(ACH_CV_WORKER));
    }
    if *flag(h, ACH_HAS_WRITE_MUTEX) && *flag(h, ACH_OWNS_WRITE_MUTEX) {
        txn::db_do_end_write(db);
    }
}

/// `void DB::AsyncCommitHelper::main()` (exported: other code never calls it,
/// but the symbol is db.o's).
#[export_name = "_ZN5realm2DB17AsyncCommitHelper4mainEv"]
pub unsafe extern "C-unwind" fn db_async_commit_helper_main(h: *mut u8) {
    helper_main(h)
}

// --- std::thread::_State_impl<_Invoker<tuple<lambda>>> --------------------------

const STATE_IMPL_SIZE: usize = 0x10;

#[repr(C)]
struct StateVTable([*const u8; 5]);
const _: () = assert!(core::mem::size_of::<StateVTable>() == 40);
unsafe impl Sync for StateVTable {}

#[repr(C)]
struct SiTypeInfo([*const u8; 3]);
const _: () = assert!(core::mem::size_of::<SiTypeInfo>() == 24);
unsafe impl Sync for SiTypeInfo {}

static STATE_IMPL_TS: [u8; 106] =
    *b"NSt6thread11_State_implINS_8_InvokerISt5tupleIJZN5realm2DB17AsyncCommitHelper12start_threadEvEUlvE_EEEEEE\0";
static STATE_IMPL_TI: SiTypeInfo = SiTypeInfo([
    (&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16),
    STATE_IMPL_TS.as_ptr(),
    (&raw const THREAD_STATE_TI).cast::<u8>(),
]);
static STATE_IMPL_VTABLE: StateVTable = StateVTable([
    null(),
    &STATE_IMPL_TI as *const SiTypeInfo as *const u8,
    state_impl_d1 as *const u8,
    state_impl_d0 as *const u8,
    state_impl_run as *const u8,
]);

unsafe extern "C" fn state_impl_d1(p: *mut u8) {
    thread_state_d2(p)
}
unsafe extern "C" fn state_impl_d0(p: *mut u8) {
    thread_state_d2(p);
    operator_delete(p, STATE_IMPL_SIZE);
}
unsafe extern "C-unwind" fn state_impl_run(p: *mut u8) {
    helper_main(*fld::<*mut u8>(p, 8))
}

// ---------------------------------------------------------------------------
// DB::async_* entry points
// ---------------------------------------------------------------------------

/// `void DB::async_begin_write(util::UniqueFunction<void()> fn)` (the
/// argument is passed by invisible reference; it is moved from).
#[export_name = "_ZN5realm2DB17async_begin_writeENS_4util14UniqueFunctionIFvvEEE"]
pub unsafe extern "C-unwind" fn db_async_begin_write(this: *mut u8, f: *mut *mut u8) {
    let h = db_commit_helper(this);
    let impl_ = core::mem::replace(&mut *f, null_mut());
    let g = LocalUf(impl_);
    let p = g.0;
    core::mem::forget(g);
    // begin_write(UniqueFunction fn): its own by-value parameter is moved
    // into the deque; nothing is left to destroy.
    helper_begin_write_guarded(h, p);
}

unsafe fn helper_begin_write_guarded(h: *mut u8, f: *mut u8) {
    let mut g = LocalUf(f);
    helper_begin_write(h, g.0);
    g.0 = null_mut();
}

/// `void DB::async_end_write()`
#[export_name = "_ZN5realm2DB15async_end_writeEv"]
pub unsafe extern "C-unwind" fn db_async_end_write(this: *mut u8) {
    helper_end_write(db_commit_helper(this))
}

/// `void DB::async_sync_to_disk(util::UniqueFunction<void()> fn)`
#[export_name = "_ZN5realm2DB18async_sync_to_diskENS_4util14UniqueFunctionIFvvEEE"]
pub unsafe extern "C-unwind" fn db_async_sync_to_disk(this: *mut u8, f: *mut *mut u8) {
    let h = db_commit_helper(this);
    let mut g = LocalUf(core::mem::replace(&mut *f, null_mut()));
    helper_sync_to_disk(h, g.0);
    g.0 = null_mut();
}

// --- async_request_write_mutex ----------------------------------------------------

/// The lambda `[weak_tr, cb = std::move(when_acquired)]` in a
/// `UniqueFunction<void()>::SpecificImpl`: vptr, weak_ptr (ptr, ctrl), cb.
const ARW_SIZE: usize = 0x20;
const ARW_TR: usize = 8;
const ARW_TR_CTRL: usize = 0x10;
const ARW_CB: usize = 0x18;

#[repr(C)]
struct ArwVTable([*const u8; 5]);
const _: () = assert!(core::mem::size_of::<ArwVTable>() == 40);
unsafe impl Sync for ArwVTable {}

extern "C" {
    #[link_name = "_ZTIN5realm4util14UniqueFunctionIFvvEE4ImplE"]
    static UF_IMPL_TI: [u8; 0];
}

static ARW_TS: [u8; 131] = *b"N5realm4util14UniqueFunctionIFvvEE12SpecificImplIZNS_2DB25async_request_write_mutexERSt10shared_ptrINS_11TransactionEEOS3_EUlvE_EE\0";
static ARW_TI: SiTypeInfo = SiTypeInfo([
    (&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16),
    ARW_TS.as_ptr(),
    (&raw const UF_IMPL_TI).cast::<u8>(),
]);
static ARW_VTABLE: ArwVTable = ArwVTable([
    null(),
    &ARW_TI as *const SiTypeInfo as *const u8,
    arw_d1 as *const u8,
    arw_d0 as *const u8,
    arw_call as *const u8,
]);

unsafe extern "C-unwind" fn arw_d1(p: *mut u8) {
    *(p as *mut *const u8) = ARW_VTABLE.0.as_ptr().add(2).cast();
    uf_delete(*fld::<*mut u8>(p, ARW_CB));
    let cb = *fld::<*mut u8>(p, ARW_TR_CTRL);
    if !cb.is_null() {
        sp_weak_release(cb);
    }
}
unsafe extern "C-unwind" fn arw_d0(p: *mut u8) {
    arw_d1(p);
    operator_delete(p, ARW_SIZE);
}

/// The lambda's body.
unsafe extern "C-unwind" fn arw_call(p: *mut u8) {
    // if (auto tr = weak_tr.lock())
    let ctrl = *fld::<*mut u8>(p, ARW_TR_CTRL);
    if ctrl.is_null() || !sp_add_ref_lock(ctrl) {
        return;
    }
    let mut tr = SharedPtr([*fld::<*mut u8>(p, ARW_TR), ctrl]);
    if tr.get().is_null() {
        return;
    }
    let t = tr.get();
    {
        let _lck = StdLock::new(t.add(L::Transaction_m_async_mutex));
        if *fld::<i32>(t, L::Transaction_m_async_stage) == ASYNC_REQUESTING {
            *fld::<i32>(t, L::Transaction_m_async_stage) = ASYNC_HAS_LOCK;
        }
        let db = *fld::<*mut u8>(t, L::Transaction_db);
        let logger = db_logger(db);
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
            cv_notify_one(t.add(L::Transaction_m_async_cv));
        } else {
            let cb = *fld::<*mut u8>(p, ARW_CB);
            if !cb.is_null() {
                uf_call(cb);
            }
        }
        tr.reset();
    }
}

const ASYNC_REQUESTING: i32 = 1;
const ASYNC_HAS_LOCK: i32 = 2;

/// `void DB::async_request_write_mutex(TransactionRef& tr, util::UniqueFunction<void()>&& when_acquired)`
#[export_name = "_ZN5realm2DB25async_request_write_mutexERSt10shared_ptrINS_11TransactionEEONS_4util14UniqueFunctionIFvvEEE"]
pub unsafe extern "C-unwind" fn db_async_request_write_mutex(this: *mut u8, tr: *mut [*mut u8; 2], when_acquired: *mut *mut u8) {
    let t = (*tr)[0];
    {
        let _lck = StdLock::new(t.add(L::Transaction_m_async_mutex));
        *fld::<i32>(t, L::Transaction_m_async_stage) = ASYNC_REQUESTING;
        *fld::<i64>(t, L::Transaction_m_request_time_point) = steady_clock_now();
        let db = *fld::<*mut u8>(t, L::Transaction_db);
        let logger = db_logger(db);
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
    // std::weak_ptr<Transaction> weak_tr = tr; and its copy in the lambda.
    let (tptr, ctrl) = ((*tr)[0], (*tr)[1]);
    struct WeakLocal(*mut u8);
    impl Drop for WeakLocal {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { sp_weak_release(self.0) }
            }
        }
    }
    let _weak_tr = if !ctrl.is_null() {
        sp_weak_add_ref(ctrl);
        sp_weak_add_ref(ctrl);
        WeakLocal(ctrl)
    } else {
        WeakLocal(null_mut())
    };
    let cb = core::mem::replace(&mut *when_acquired, null_mut());
    let lam = {
        struct FreeCb(*mut u8, *mut u8);
        impl Drop for FreeCb {
            fn drop(&mut self) {
                unsafe {
                    uf_delete(self.0);
                    if !self.1.is_null() {
                        sp_weak_release(self.1);
                    }
                }
            }
        }
        let g = FreeCb(cb, ctrl);
        let lam = operator_new(ARW_SIZE);
        core::mem::forget(g);
        lam
    };
    *(lam as *mut *const u8) = ARW_VTABLE.0.as_ptr().add(2).cast();
    *fld::<*mut u8>(lam, ARW_TR) = tptr;
    *fld::<*mut u8>(lam, ARW_TR_CTRL) = ctrl;
    *fld::<*mut u8>(lam, ARW_CB) = cb;
    let mut arg = LocalUf(lam);
    db_async_begin_write(this, &mut arg.0);
    drop(arg);
}

// ---------------------------------------------------------------------------
// DBLogger
// ---------------------------------------------------------------------------

const DBL_HASH: usize = 0x20;
const DBL_BASE: usize = 0x28;
const DBL_SIZE: usize = 0x38;
const DBL_BLOCK_SIZE: usize = 0x48;
const SP_OBJ: usize = 0x10;

#[export_name = "_ZTSN5realm8DBLoggerE"]
pub static DBLOGGER_TS: [u8; 18] = *b"N5realm8DBLoggerE\0";
#[export_name = "_ZTIN5realm8DBLoggerE"]
pub static DBLOGGER_TI: [Slot; 3] = [
    Slot::new((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot::new(DBLOGGER_TS.as_ptr()),
    Slot::new((&raw const LOGGER_TI).cast::<u8>()),
];
#[export_name = "_ZTVN5realm8DBLoggerE"]
pub static DBLOGGER_VTABLE: [Slot; 5] = [
    Slot::new(null()),
    Slot::new(DBLOGGER_TI.as_ptr().cast()),
    Slot::new(dblogger_d1 as *const u8),
    Slot::new(dblogger_d0 as *const u8),
    Slot::new(dblogger_do_log as *const u8),
];

#[export_name = "_ZN5realm8DBLoggerD2Ev"]
pub unsafe extern "C" fn dblogger_d2(this: *mut u8) {
    *(this as *mut *const u8) = DBLOGGER_VTABLE.as_ptr().add(2).cast();
    let cb = *fld::<*mut u8>(this, DBL_BASE + 8);
    if !cb.is_null() {
        sp_release(cb);
    }
    crate::logger::logger_base_dtor(this);
}
#[export_name = "_ZN5realm8DBLoggerD1Ev"]
pub unsafe extern "C" fn dblogger_d1(this: *mut u8) {
    dblogger_d2(this)
}
#[export_name = "_ZN5realm8DBLoggerD0Ev"]
pub unsafe extern "C" fn dblogger_d0(this: *mut u8) {
    dblogger_d2(this);
    operator_delete(this, DBL_SIZE);
}

type OstringstreamObj = crate::cxx::CxxObj<{ L::StdOstringstream_SIZE / 8 }>;

/// `void DBLogger::do_log(const LogCategory&, Level, const std::string& message)`
#[export_name = "_ZN5realm8DBLogger6do_logERKNS_4util11LogCategoryENS2_5LevelERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn dblogger_do_log(this: *mut u8, category: *const u8, level: i32, message: *const u8) {
    use crate::to_string::{destroy_ostringstream, ostream_insert, ostringstream_ctor, ostringstream_str, release_ostringstream_buf};
    let mut os = OstringstreamObj::new();
    ostringstream_ctor(os.ptr());
    os.constructed(destroy_ostringstream);
    let o = os.ptr();
    let id = libc::pthread_self();
    ostream_insert(o, b"DB: ".as_ptr(), 4);
    ostream_insert_ulong(o, *fld::<u32>(this, DBL_HASH) as u64);
    ostream_insert(o, b" Thread ".as_ptr(), 8);
    if id == 0 {
        let s = b"thread::id of a non-executing thread";
        ostream_insert(o, s.as_ptr(), s.len() as isize);
    } else {
        ostream_insert_ulong(o, id);
    }
    ostream_insert(o, b": ".as_ptr(), 2);
    let m = s_bytes(message);
    ostream_insert(o, m.as_ptr(), m.len() as isize);
    let mut s = StdStringObj::new();
    ostringstream_str(s.ptr(), o);
    s.constructed(std_string_dispose);
    logger_do_log_virtual(*fld::<*mut u8>(this, DBL_BASE), category, level, s.ptr());
    s.destroy();
    release_ostringstream_buf(o);
    os.destroy();
}

// --- _Sp_counted_ptr_inplace<DBLogger> / <DB> --------------------------------------

macro_rules! sp_inplace {
    ($ts:ident, $ts_sym:literal, $name:literal, $ti:ident, $ti_sym:literal, $vt:ident, $vt_sym:literal,
     $d2:ident, $d2s:literal, $d1:ident, $d1s:literal, $d0:ident, $d0s:literal,
     $disp:ident, $disps:literal, $destr:ident, $destrs:literal, $gd:ident, $gds:literal,
     $size:expr, |$o:ident| $dispose:block) => {
        #[export_name = $ts_sym]
        pub static $ts: [u8; $name.len()] = *$name;
        #[export_name = $ti_sym]
        pub static $ti: [Slot; 3] = [
            Slot::new((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
            Slot::new($ts.as_ptr()),
            Slot::new((&raw const SP_COUNTED_BASE_TI).cast::<u8>()),
        ];
        #[export_name = $vt_sym]
        pub static $vt: [Slot; 7] = [
            Slot::new(null()),
            Slot::new($ti.as_ptr().cast()),
            Slot::new($d1 as *const u8),
            Slot::new($d0 as *const u8),
            Slot::new($disp as *const u8),
            Slot::new($destr as *const u8),
            Slot::new($gd as *const u8),
        ];
        #[export_name = $d2s]
        pub extern "C" fn $d2(_this: *mut u8) {}
        #[export_name = $d1s]
        pub extern "C" fn $d1(_this: *mut u8) {}
        #[export_name = $d0s]
        pub unsafe extern "C" fn $d0(this: *mut u8) {
            operator_delete(this, $size);
        }
        #[export_name = $disps]
        pub unsafe extern "C-unwind" fn $disp(this: *mut u8) {
            let $o = this.add(SP_OBJ);
            $dispose
        }
        #[export_name = $destrs]
        pub unsafe extern "C" fn $destr(this: *mut u8) {
            operator_delete(this, $size);
        }
        #[export_name = $gds]
        pub unsafe extern "C" fn $gd(this: *mut u8, ti: *const u8) -> *mut u8 {
            sp_get_deleter(this, ti)
        }
    };
}

/// `_M_get_deleter(ti)`: the object for `_Sp_make_shared_tag`.
unsafe fn sp_get_deleter(this: *mut u8, ti: *const u8) -> *mut u8 {
    let obj = this.add(SP_OBJ);
    if ti == &raw const SP_MAKE_SHARED_TAG_TI {
        return obj;
    }
    let name = *fld::<*const u8>(ti, 8);
    let tag_name = &raw const SP_MAKE_SHARED_TAG_NAME;
    if name == tag_name {
        return obj;
    }
    if *name == b'*' {
        return null_mut();
    }
    if strcmp(name, tag_name) == 0 {
        obj
    } else {
        null_mut()
    }
}

sp_inplace!(
    SP_DBLOGGER_TS, "_ZTSSt23_Sp_counted_ptr_inplaceIN5realm8DBLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE",
    b"St23_Sp_counted_ptr_inplaceIN5realm8DBLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE\0",
    SP_DBLOGGER_TI, "_ZTISt23_Sp_counted_ptr_inplaceIN5realm8DBLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE",
    SP_DBLOGGER_VTABLE, "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm8DBLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE",
    sp_dblogger_d2, "_ZNSt23_Sp_counted_ptr_inplaceIN5realm8DBLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev",
    sp_dblogger_d1, "_ZNSt23_Sp_counted_ptr_inplaceIN5realm8DBLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev",
    sp_dblogger_d0, "_ZNSt23_Sp_counted_ptr_inplaceIN5realm8DBLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev",
    sp_dblogger_dispose, "_ZNSt23_Sp_counted_ptr_inplaceIN5realm8DBLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv",
    sp_dblogger_destroy, "_ZNSt23_Sp_counted_ptr_inplaceIN5realm8DBLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv",
    sp_dblogger_get_deleter, "_ZNSt23_Sp_counted_ptr_inplaceIN5realm8DBLoggerESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info",
    DBL_BLOCK_SIZE,
    |o| {
        // the object's virtual destructor (slot 0)
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(o, 0));
        f(o)
    }
);

sp_inplace!(
    SP_DB_TS, "_ZTSSt23_Sp_counted_ptr_inplaceIN5realm2DBESaIvELN9__gnu_cxx12_Lock_policyE2EE",
    b"St23_Sp_counted_ptr_inplaceIN5realm2DBESaIvELN9__gnu_cxx12_Lock_policyE2EE\0",
    SP_DB_TI, "_ZTISt23_Sp_counted_ptr_inplaceIN5realm2DBESaIvELN9__gnu_cxx12_Lock_policyE2EE",
    SP_DB_VTABLE, "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm2DBESaIvELN9__gnu_cxx12_Lock_policyE2EE",
    sp_db_d2, "_ZNSt23_Sp_counted_ptr_inplaceIN5realm2DBESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev",
    sp_db_d1, "_ZNSt23_Sp_counted_ptr_inplaceIN5realm2DBESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev",
    sp_db_d0, "_ZNSt23_Sp_counted_ptr_inplaceIN5realm2DBESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev",
    sp_db_dispose, "_ZNSt23_Sp_counted_ptr_inplaceIN5realm2DBESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv",
    sp_db_destroy, "_ZNSt23_Sp_counted_ptr_inplaceIN5realm2DBESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv",
    sp_db_get_deleter, "_ZNSt23_Sp_counted_ptr_inplaceIN5realm2DBESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info",
    DB_BLOCK_SIZE,
    |o| { open::db_d1(o) }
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
    let block = operator_new(DBL_BLOCK_SIZE);
    let [base, base_cb] = *logger;
    *(block as *mut *const u8) = SP_DBLOGGER_VTABLE.as_ptr().add(2).cast();
    *fld::<u64>(block, 8) = 0x1_0000_0001;
    let o = block.add(SP_OBJ);
    // Logger(LogCategory::storage, *base_logger): shares the base's thresholds.
    *(o as *mut *const u8) = DBLOGGER_VTABLE.as_ptr().add(2).cast();
    *fld::<*mut u8>(o, 8) = null_mut();
    *fld::<*mut u8>(o, 0x10) = *fld::<*mut u8>(base, 0x10);
    *fld::<*const u8>(o, 0x18) = cat_storage();
    *fld::<u32>(o, DBL_HASH) = *fld::<u32>(this, L::DB_m_log_id);
    *fld::<*mut u8>(o, DBL_BASE) = base;
    *fld::<*mut u8>(o, DBL_BASE + 8) = base_cb;
    if !base_cb.is_null() {
        sp_add_ref(base_cb);
    }
    let old = *fld::<*mut u8>(this, L::DB_m_logger + 8);
    *fld::<*mut u8>(this, L::DB_m_logger + 8) = block;
    *fld::<*mut u8>(this, L::DB_m_logger) = o;
    if !old.is_null() {
        sp_release(old);
    }
}

// ---------------------------------------------------------------------------
// DB::DB and DB::create
// ---------------------------------------------------------------------------

pub(super) const DB_BLOCK_SIZE: usize = 0x3d8;
const _: () = assert!(DB_BLOCK_SIZE == SP_OBJ + L::DB_SIZE);

extern "C-unwind" {
    #[link_name = "_ZN5realm4util19InterprocessCondVarC1Ev"]
    fn ipc_condvar_c1(this: *mut u8);
    #[link_name = "_ZN5realm4util19InterprocessCondVarD1Ev"]
    fn ipc_condvar_d1(this: *mut u8);
    #[link_name = "_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE15_M_weak_releaseEv"]
    fn sp_weak_release_raw(cb: *mut u8);
}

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
                    open::shared_info_unique_ptr_d1(db.add(L::DB_m_in_memory_info));
                    mapbase_d2(db.add(L::DB_m_file_map));
                }
                if self.stage >= 2 {
                    file_d1(db.add(L::DB_m_file));
                }
                if self.stage >= 1 {
                    let v = db.add(L::DB_m_local_locks_held);
                    let s = *fld::<*mut u8>(v, 0);
                    if !s.is_null() {
                        operator_delete(s, *fld::<usize>(v, 16) - s as usize);
                    }
                    marker_observer_delete(*fld::<*mut u8>(db, L::DB_m_marker_observer));
                    let vm = *fld::<*mut u8>(db, L::DB_m_version_manager);
                    if !vm.is_null() {
                        vm_delete(vm);
                    }
                    let h = *fld::<*mut u8>(db, L::DB_m_history);
                    if !h.is_null() {
                        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(h, 8));
                        f(h);
                    }
                    slab_d1(db_alloc(db));
                    let cb = *fld::<*mut u8>(db, 8);
                    if !cb.is_null() {
                        sp_weak_release_raw(cb);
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
    file_c1(this.add(L::DB_m_file));
    undo.stage = 2;
    mapbase_c2(this.add(L::DB_m_file_map));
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
    core::ptr::write_bytes(this.add(L::DB_m_commit_helper), 0, 16);
    *fld::<u64>(this, L::DB_m_logger + 8) = 0;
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
        let h = helper_new(this);
        core::mem::forget(g);
        let old = core::mem::replace(&mut *fld::<*mut u8>(this, L::DB_m_commit_helper), h);
        if !old.is_null() {
            helper_delete(old);
        }
    }
}

/// `std::make_shared<DB>(Private(), options)` into `ret`.
unsafe fn make_shared_db(ret: *mut [*mut u8; 2], options: *const u8) {
    let block = operator_new(DB_BLOCK_SIZE);
    *fld::<u64>(block, 8) = 0x1_0000_0001;
    *(block as *mut *const u8) = SP_DB_VTABLE.as_ptr().add(2).cast();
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
