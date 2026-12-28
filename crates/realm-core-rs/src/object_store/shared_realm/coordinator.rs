//! Port of `object-store/impl/realm_coordinator.cpp`: `RealmCoordinator`,
//! the per-path registry behind it (`s_coordinator_mutex`,
//! `s_coordinators_per_path`), the schema cache, opening the `DB`, handing
//! out `Realm` instances and the asynchronous notifier machinery
//! (`notify.rs`).
//!
//! `RealmCoordinator` is 0x2d8 bytes (offsets from a member-pointer probe
//! against the oracle build): vptr (`DB::CommitListener`, 0),
//! `enable_shared_from_this` weak_ptr (8), `m_config` (0x18, a
//! `RealmConfig`), `m_db` (0x160), `m_schema_cache_mutex` (0x170),
//! `m_cached_schema` (0x198, `optional<Schema>`, engaged at 0x1b0),
//! `m_schema_version` (0x1b8), `m_schema_transaction_version_min` (0x1c0)
//! and `_max` (0x1c8), `m_realm_mutex` (0x1d0), `m_weak_realm_notifiers`
//! (0x1f8, `WeakRealmNotifier` is 0x30), `m_notifier_mutex` (0x210),
//! `m_new_notifiers` (0x238), `m_notifiers` (0x250),
//! `m_notifier_skip_version` (0x268), `m_running_notifiers_mutex` (0x278),
//! `m_notifier_transaction` (0x2a0), `m_notifier_handover_transaction`
//! (0x2b0), `m_notifier` (0x2c0, `unique_ptr<ExternalCommitHelper>`) and
//! `m_audit_context` (0x2c8). Sync is not compiled in.
//!
//! Static initialization. `_GLOBAL__sub_I_realm_coordinator.cpp` allocates
//! the mutex (40 zeroed bytes) and the map (56 bytes) and never frees them.
//! In the oracle it is the first initializer after `frame_dummy`; Rust's own
//! `.init_array` entry runs before every C++ initializer of the hybrid, so it
//! runs there (the startup heap history reaches files, see `logger.rs`).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) mod notify;

use crate::libstdcxx::StdString;
use super::config::{config_copy, config_copy_assign, config_destroy, config_move, function_destroy, function_move, string_move};
use super::*;
use crate::db::{sp_add_ref_lock, sp_weak_add_ref, sp_weak_release};
use crate::object_store::hashtable as ht;
use crate::unicode::std_string_dispose;
use crate::db::{
    db_add_commit_listener, db_enable_wait_for_change, db_remove_commit_listener,
    db_wait_for_change, db_wait_for_change_release,
};
use crate::file::file_remove;
use crate::history::make_in_realm_history;
use crate::logger::default_logger as get_default_logger;
use crate::object_store::external_commit_helper::{
    ech_ctor as ech_c1, ech_dtor as ech_d1, ech_notify_others, normalize_dir,
};
use crate::object_store::scheduler::scheduler_make_frozen;
use crate::object_store::shared_realm::schema::copy_schema_from as realm_copy_schema_from;
use crate::object_store::shared_realm::writes::run_writes as realm_run_writes;
use crate::object_store::weak_realm_notifier::{
    weak_realm_notifier_bind_to_scheduler as wrn_bind_to_scheduler,
    weak_realm_notifier_ctor1 as wrn_c1, weak_realm_notifier_d1 as wrn_d1,
    weak_realm_notifier_is_cached_for_scheduler as wrn_is_cached_for_scheduler,
    weak_realm_notifier_notify as wrn_notify,
};
use crate::terminate::terminate;
use crate::transaction::commit as transaction_commit;
use crate::unique_function::UniqueFunction;
use crate::db::async_helper::{
    db_async_request_write_mutex, db_create, db_create_buffer,
    db_create_in_memory_repl as db_create_history, db_create_unique_repl as db_create_history_path,
};
use crate::db::txn::{db_start_frozen, db_start_read};
use crate::db::{Db, VersionId};
use crate::db::open::{db_close, db_compact, db_write_copy};

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

const CO_WEAK: usize = 0x08;
const CO_CONFIG: usize = 0x18;
const CO_SCHEMA_MUTEX: usize = 0x170;
const CO_CACHED_SCHEMA: usize = 0x198;
const CO_CACHED_ENGAGED: usize = 0x1b0;
const CO_SCHEMA_VERSION: usize = 0x1b8;
const CO_TV_MIN: usize = 0x1c0;
const CO_TV_MAX: usize = 0x1c8;
const CO_REALM_MUTEX: usize = 0x1d0;
const CO_WRN: usize = 0x1f8;
const CO_NOTIFIER_MUTEX: usize = 0x210;
const CO_NEW_NOTIFIERS: usize = 0x238;
const CO_NOTIFIERS: usize = 0x250;
const CO_SKIP_VERSION: usize = 0x268;
const CO_RUNNING_MUTEX: usize = 0x278;
const CO_NOTIFIER_TR: usize = 0x2a0;
const CO_HANDOVER_TR: usize = 0x2b0;
const CO_NOTIFIER: usize = 0x2c0;
const RC_SIZE: usize = 0x2d8;
const _: () = assert!(CO_AUDIT + 16 == RC_SIZE && CO_CONFIG + CONFIG_SIZE == CO_DB);

/// `std::make_shared<RealmCoordinator>`'s block: the counts, then the object.
const RC_BLOCK: usize = 16 + RC_SIZE;
/// `_Sp_counted_ptr_inplace<Realm>`
const REALM_BLOCK: usize = 16 + REALM_SIZE;

/// The `RealmConfig` members read here, relative to the coordinator.
const M_PATH: usize = CO_CONFIG + C_PATH;
const M_MODE: usize = CO_CONFIG + C_MODE;
const M_AUTO_NOTIFY: usize = CO_CONFIG + C_AUTO_NOTIFY;
/// `disable_format_upgrade` (the byte after `cache`)
const C_DISABLE_FORMAT_UPGRADE: usize = C_CACHE + 1;
/// `clear_on_invalid_file`
const C_CLEAR_ON_INVALID: usize = C_BACKUP + 3;
/// `std::function` invoker
const F_INVOKER: usize = 0x18;
const F_MANAGER: usize = 0x10;

/// `WeakRealmNotifier`: `m_realm` (weak_ptr, 0), `m_realm_key` (0x10),
/// `m_cache` (0x18), `m_scheduler` (0x20).
const WRN_KEY: usize = 0x10;
const WRN_CACHE: usize = 0x18;
const WRN_SCHED: usize = 0x20;
const WRN_SIZE: usize = 0x30;
const WRN_MAX: usize = isize::MAX as usize / WRN_SIZE;

/// `CollectionNotifier`: `m_realm` (0x188), `m_has_run` (0x1c8),
/// `m_have_callbacks` (0x208); virtual `release_data` and `run`.
const CN_REALM: usize = 0x188;
const CN_HAS_RUN: usize = 0x1c8;
const CN_HAVE_CALLBACKS: usize = 0x208;
const CN_RELEASE_DATA: usize = 0x10;
const CN_RUN: usize = 0x18;

/// `BindingContext` slots.
const BC_WILL_SEND: usize = 0x10;
const BC_DID_SEND: usize = 0x18;

/// `DB`: `m_mutex` (0x10), `m_free_space` (0x240), `m_used_space` (0x250).

/// `s_coordinators_per_path` node: next, `std::string` key (8),
/// `weak_ptr<RealmCoordinator>` (0x28), cached hash (0x38).
const N_KEY: usize = 0x08;
const N_WEAK: usize = 0x28;
const MUTEX_SIZE: usize = 0x28;

const RC_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/impl/realm_coordinator.cpp\0");

type Vec3 = [*mut u8; 3];

// ---------------------------------------------------------------------------
// RTTI and vtables
// ---------------------------------------------------------------------------

core::arch::global_asm!(include_str!("coordinator_rtti.s"), options(att_syntax));

extern "C" {
    #[link_name = "_ZTVN5realm5_impl16RealmCoordinatorE"]
    static RC_VTABLE: [*const u8; 5];
    #[link_name = "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm5_impl16RealmCoordinatorESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_RC_VTABLE: [*const u8; 7];
    #[link_name = "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm5RealmESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_REALM_VTABLE: [*const u8; 7];
    static realm_rs_rc_arw_vtable: [*const u8; 5];
    static realm_rs_rc_arw2_vtable: [*const u8; 5];
}

// ---------------------------------------------------------------------------
// Foreign functions
// ---------------------------------------------------------------------------

#[allow(improper_ctypes, clashing_extern_declarations)]
extern "C-unwind" {
    fn pthread_mutex_lock(m: *mut u8) -> i32;
    fn pthread_mutex_unlock(m: *mut u8) -> i32;
    #[link_name = "_ZSt20__throw_system_errori"]
    fn throw_system_error(e: i32) -> !;
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
    #[link_name = "_ZSt19__throw_logic_errorPKc"]
    fn throw_std_logic_error(what: *const u8) -> !;
    #[link_name = "_ZSt25__throw_bad_function_callv"]
    fn throw_bad_function_call() -> !;
    #[link_name = "_ZSt11_Hash_bytesPKvmm"]
    fn hash_bytes(p: *const u8, len: usize, seed: usize) -> usize;
    #[link_name = "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEaSEOS4_"]
    fn string_move_assign(this: *mut u8, other: *mut u8) -> *mut u8;
    #[link_name = "_ZN5realm19ThreadSafeReferenceC1ISt10shared_ptrINS_5RealmEEEERKT_"]
    fn tsr_from_realm(this: *mut u8, realm: *const Sp);
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// `std::mutex::lock()`
///
/// # Safety
///
/// `m` points to a live `std::mutex`.
#[inline]
unsafe fn lock(m: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let e = pthread_mutex_lock(m);
        if e != 0 {
            throw_system_error(e);
        }
    }
}
#[inline]
/// `std::mutex::unlock()`
///
/// # Safety
/// `m` points to a live `std::mutex` held by this thread.
unsafe fn unlock(m: *mut u8) {
    // SAFETY: the caller guarantees the mutex.
    unsafe { pthread_mutex_unlock(m) };
}

/// `std::lock_guard` / `util::CheckedLockGuard`
struct Guard(*mut u8);
impl Guard {
    /// Locks `m`.
    ///
    /// # Safety
    /// `m` points to a live `std::mutex` that outlives the guard and that this
    /// thread does not hold.
    unsafe fn new(m: *mut u8) -> Self {
        // SAFETY: the caller guarantees the mutex.
        unsafe { lock(m) };
        Guard(m)
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: `new` locked the mutex and the guard still holds it.
        unsafe { unlock(self.0) }
    }
}

/// `std::unique_lock<std::mutex>` / `util::CheckedUniqueLock`: the mutex and
/// whether it is owned (the layout `do_get_realm` receives).
#[repr(C)]
pub struct UniqueLock {
    m: *mut u8,
    owns: bool,
}
const _: () = assert!(core::mem::size_of::<UniqueLock>() == 16);
impl UniqueLock {
    /// Locks `m`.
    ///
    /// # Safety
    /// `m` points to a live `std::mutex` that outlives the guard and that this
    /// thread does not hold.
    unsafe fn new(m: *mut u8) -> Self {
        // SAFETY: the caller guarantees the mutex.
        unsafe { lock(m) };
        UniqueLock { m, owns: true }
    }
    /// `unlock()`: `EPERM` if the lock is not owned.
    ///
    /// # Safety
    /// `self.m` is null or the live mutex `new` locked.
    unsafe fn unlock(&mut self) {
        if !self.owns {
            // SAFETY: throwing has no pointer arguments.
            unsafe { throw_system_error(1) };
        }
        if !self.m.is_null() {
            // SAFETY: owned, so this thread holds the mutex.
            unsafe { unlock(self.m) };
            self.owns = false;
        }
    }
}
impl Drop for UniqueLock {
    fn drop(&mut self) {
        if self.owns && !self.m.is_null() {
            // SAFETY: owned, so this thread holds the mutex.
            unsafe { unlock(self.m) }
        }
    }
}

/// # Safety
///
/// `c` points to a live `RealmCoordinator`.
#[inline]
unsafe fn db(c: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(c, CO_DB)
    }
}

/// `*m_db`
///
/// # Safety
///
/// `c` points to a live `RealmCoordinator` that has a database.
unsafe fn database<'a>(c: *const u8) -> &'a Db {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe { Db::from_ptr(db(c)) }
}

/// `weak_ptr::expired()` for the weak_ptr at `w`.
///
/// # Safety
///
/// `w` points to a live `weak_ptr`.
#[inline]
unsafe fn weak_expired(w: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let cb: *mut u8 = rd(w, 8);
        cb.is_null() || crate::db::sp_counts(cb, crate::db::SP_USE).load(core::sync::atomic::Ordering::Relaxed) == 0
    }
}

/// `weak_ptr::lock()`
///
/// # Safety
///
/// `w` points to a live `weak_ptr`.
#[inline]
unsafe fn weak_lock(w: *const u8) -> Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let cb: *mut u8 = rd(w, 8);
        if !cb.is_null() && sp_add_ref_lock(cb) {
            [rd(w, 0), cb]
        } else {
            [null_mut(); 2]
        }
    }
}

/// `shared_from_this()` on the coordinator.
///
/// # Safety
///
/// `c` points to a live `RealmCoordinator`. It is owned by a `shared_ptr`.
unsafe fn shared_from_this(c: *mut u8) -> SharedPtr {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        db_shared_from_this(c.add(CO_WEAK))
    }
}

/// The enable_shared_from_this hookup of `make_shared`: the weak_ptr at `w`
/// is pointed at `obj` and the block `cb` unless it still owns something.
///
/// # Safety
///
/// `w` points to the `weak_ptr` of `obj`'s `enable_shared_from_this`; `cb` is the live control block that owns `obj`.
unsafe fn weak_assign_this(w: *mut u8, obj: *mut u8, cb: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let old: *mut u8 = rd(w, 8);
        if !old.is_null() && rd::<i32>(old, 8) != 0 {
            return;
        }
        wr(w, 0, obj);
        sp_weak_add_ref(cb);
        if !old.is_null() {
            sp_weak_release(old);
        }
        wr(w, 8, cb);
    }
}

/// `shared_ptr` move into a local.
///
/// # Safety
///
/// `p` points to a live `shared_ptr`.
#[inline]
unsafe fn sp_take(p: *mut u8) -> Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s: Sp = rd(p, 0);
        wr(p, 0, [null_mut::<u8>(); 2]);
        s
    }
}

/// `shared_ptr` copy assignment of `value` (not owned) to `field`.
///
/// # Safety
///
/// `field` points to a live `shared_ptr`; `value` is a live `[ptr, ctrl]` (not owned).
unsafe fn sp_copy_assign(field: *mut u8, value: Sp) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(field, 0, value[0]);
        let old: *mut u8 = rd(field, 8);
        if old != value[1] {
            if !value[1].is_null() {
                sp_add_ref(value[1]);
            }
            if !old.is_null() {
                sp_release(old);
            }
            wr(field, 8, value[1]);
        }
    }
}

/// # Safety
///
/// `obj` points to a live polymorphic object with a no-argument virtual at byte offset `slot`.
#[inline]
unsafe fn vcall0(obj: *mut u8, slot: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vslot(obj, slot));
        f(obj)
    }
}

/// `util::Printable(std::string)`
///
/// # Safety
///
/// `s` points to a live `std::string`.
#[inline]
unsafe fn p_string<'a>(s: *const u8) -> Printable<'a> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::db::p_bytes(string_bytes(s))
    }
}

/// `REALM_TERMINATE(msg)`
#[cold]
fn rc_terminate(msg: &core::ffi::CStr, line: i64) -> ! {
    let mut empty: [usize; 2] = [0, 0];
    // SAFETY: both strings are NUL-terminated; `empty` is an empty argument list.
    unsafe { terminate(msg.as_ptr().cast(), RC_CPP.as_ptr(), line, &mut empty) }
}

/// A `RealmConfig` local, destroyed on scope exit. Built in place and never
/// moved (its strings may point into themselves).
struct LocalConfig(ConfigBuf, bool);
impl LocalConfig {
    fn new() -> Self {
        LocalConfig(ConfigBuf([0; CONFIG_SIZE / 8]), false)
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0 .0.as_mut_ptr().cast()
    }
    /// # Safety
    ///
    /// `src` points to a live `RealmConfig`; this local holds none yet.
    unsafe fn copy_from(&mut self, src: *const u8) -> *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let p = self.ptr();
            config_copy(p, src);
            self.1 = true;
            p
        }
    }
    /// # Safety
    ///
    /// `src` points to a live `RealmConfig`; this local holds none yet.
    unsafe fn move_from(&mut self, src: *mut u8) -> *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let p = self.ptr();
            config_move(p, src);
            self.1 = true;
            p
        }
    }
    /// # Safety
    ///
    /// The flag is set only while a `RealmConfig` is constructed here.
    unsafe fn destroy(&mut self) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            if self.1 {
                self.1 = false;
                config_destroy(self.ptr());
            }
        }
    }
}
impl Drop for LocalConfig {
    fn drop(&mut self) {
        // SAFETY: `destroy` checks the flag that tracks construction.
        unsafe { self.destroy() }
    }
}

/// A `std::function` local (empty until moved into), destroyed on scope exit.
struct LocalFunction([u64; 4]);
impl LocalFunction {
    fn empty() -> Self {
        LocalFunction([0; 4])
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for LocalFunction {
    fn drop(&mut self) {
        // SAFETY: the local always holds a valid (maybe empty) `std::function`.
        unsafe { function_destroy(self.ptr()) }
    }
}

/// An `optional<Schema>` local.
struct OptSchema(SchemaBuf, bool);
impl OptSchema {
    fn none() -> Self {
        OptSchema(SchemaBuf::uninit(), false)
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.ptr()
    }
    /// `reset()`
    ///
    /// # Safety
    ///
    /// The flag is set only while a `Schema` is constructed here.
    unsafe fn reset(&mut self) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            if self.1 {
                self.1 = false;
                schema_dtor(self.0.ptr());
            }
        }
    }
}
impl Drop for OptSchema {
    fn drop(&mut self) {
        // SAFETY: `reset` checks the flag that tracks construction.
        unsafe { self.reset() }
    }
}

// ---------------------------------------------------------------------------
// std::vector helpers
// ---------------------------------------------------------------------------

/// # Safety
///
/// `v` points to a valid `std::vector` whose elements are `elem` bytes.
#[inline]
unsafe fn vlen(v: *const u8, elem: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let r: Vec3 = rd(v, 0);
        (r[1] as usize - r[0] as usize) / elem
    }
}

/// `_M_check_len(1, what)` for an element of `elem` bytes.
fn check_len_one(size: usize, elem: usize, what: &core::ffi::CStr) -> usize {
    let max = isize::MAX as usize / elem;
    if size == max {
        // SAFETY: `what` is NUL-terminated.
        unsafe { throw_length_error(what.as_ptr().cast()) };
    }
    let len = size + size.max(1);
    if len < size || len > max {
        max
    } else {
        len
    }
}

/// `vector<shared_ptr<T>>::push_back(std::move(value))` (`value` is owned).
///
/// # Safety
///
/// `v` points to a valid `std::vector<shared_ptr<T>>`. `value` is an owned `[ptr, ctrl]` it takes over.
unsafe fn spvec_push(v: *mut u8, value: Sp) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let r: Vec3 = rd(v, 0);
        if r[1] != r[2] {
            wr(r[1], 0, value);
            wr(v, 8, r[1].add(16));
            return;
        }
        // _M_realloc_insert(end(), value)
        struct Owned(Sp);
        impl Drop for Owned {
            fn drop(&mut self) {
                if !self.0[1].is_null() {
                    // SAFETY: the guard is armed only while it owns what it releases.
                    unsafe { sp_release(self.0[1]) }
                }
            }
        }
        let owned = Owned(value);
        let size = vlen(v, 16);
        let len = check_len_one(size, 16, c"vector::_M_realloc_insert");
        let new_start = operator_new(len * 16);
        let value = owned.0;
        core::mem::forget(owned);
        wr(new_start.add(size * 16), 0, value);
        if size > 0 {
            core::ptr::copy_nonoverlapping(r[0], new_start, size * 16);
        }
        if !r[0].is_null() {
            operator_delete(r[0], r[2] as usize - r[0] as usize);
        }
        wr(v, 0, [new_start, new_start.add((size + 1) * 16), new_start.add(len * 16)]);
    }
}

/// `push_back(const shared_ptr&)`
///
/// # Safety
///
/// `v` points to a valid `std::vector<shared_ptr<T>>`. `p` points to a live `shared_ptr<T>`.
unsafe fn spvec_push_copy(v: *mut u8, p: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        spvec_push(v, sp_copy(p))
    }
}

/// `clear()`
///
/// # Safety
///
/// `v` points to a valid `std::vector<shared_ptr<T>>`.
unsafe fn spvec_clear(v: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let r: Vec3 = rd(v, 0);
        let mut p = r[0];
        while p != r[1] {
            let cb: *mut u8 = rd(p, 8);
            if !cb.is_null() {
                sp_release(cb);
            }
            p = p.add(16);
        }
        wr(v, 8, r[0]);
    }
}

/// `~vector()`
///
/// # Safety
///
/// `v` points to a valid `std::vector<shared_ptr<T>>`. It is not used again.
unsafe fn spvec_destroy(v: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let r: Vec3 = rd(v, 0);
        let mut p = r[0];
        while p != r[1] {
            let cb: *mut u8 = rd(p, 8);
            if !cb.is_null() {
                sp_release(cb);
            }
            p = p.add(16);
        }
        if !r[0].is_null() {
            operator_delete(r[0], r[2] as usize - r[0] as usize);
        }
    }
}

/// A `vector<shared_ptr<T>>` local.
struct SpVec(Vec3);
impl SpVec {
    fn new() -> Self {
        SpVec([null_mut(); 3])
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    fn is_empty(&self) -> bool {
        self.0[0] == self.0[1]
    }
    /// The elements' object pointers.
    ///
    /// # Safety
    ///
    /// The vector holds valid `shared_ptr`s.
    unsafe fn items(&self) -> impl Iterator<Item = *mut u8> + '_ {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let n = (self.0[1] as usize - self.0[0] as usize) / 16;
            (0..n).map(move |i| rd::<*mut u8>(self.0[0], i * 16))
        }
    }
}
impl Drop for SpVec {
    fn drop(&mut self) {
        // SAFETY: the local always holds a valid (maybe empty) vector.
        unsafe { spvec_destroy(self.ptr()) }
    }
}

/// The element object pointers of the `vector<shared_ptr<T>>` at `v`
/// (re-read each step, as the C++ loops do through iterators).
///
/// # Safety
///
/// `v` points to a valid `std::vector<shared_ptr<T>>`. `i` is less than its length.
unsafe fn sp_at(v: *const u8, i: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(rd::<*mut u8>(v, 0), i * 16)
    }
}

/// `WeakRealmNotifier`'s implicit copy constructor.
///
/// # Safety
///
/// `dst` is storage for a `WeakRealmNotifier`; `src` points to a live one.
unsafe fn wrn_copy_construct(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let w: Sp = rd(src, 0);
        wr(dst, 0, w);
        if !w[1].is_null() {
            sp_weak_add_ref(w[1]);
        }
        wr(dst, WRN_KEY, rd::<*mut u8>(src, WRN_KEY));
        wr(dst, WRN_CACHE, rd::<u8>(src, WRN_CACHE));
        wr(dst, WRN_SCHED, sp_copy(src.add(WRN_SCHED)));
    }
}

/// `WeakRealmNotifier`'s implicit copy assignment (used by `remove_if`).
///
/// # Safety
///
/// `dst` and `src` point to live `WeakRealmNotifier`s.
unsafe fn wrn_copy_assign(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(dst, 0, rd::<*mut u8>(src, 0));
        let cb: *mut u8 = rd(src, 8);
        if !cb.is_null() {
            sp_weak_add_ref(cb);
        }
        let old: *mut u8 = rd(dst, 8);
        if !old.is_null() {
            sp_weak_release(old);
        }
        wr(dst, 8, cb);
        wr(dst, WRN_KEY, rd::<*mut u8>(src, WRN_KEY));
        wr(dst, WRN_CACHE, rd::<u8>(src, WRN_CACHE));
        sp_copy_assign(dst.add(WRN_SCHED), rd(src, WRN_SCHED));
    }
}

/// `m_weak_realm_notifiers.emplace_back(realm, cache)`
///
/// # Safety
///
/// `c` points to a live `RealmCoordinator`. `realm` points to a live `shared_ptr<Realm>`.
unsafe fn wrn_emplace_back(c: *mut u8, realm: *const Sp, cache: bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = c.add(CO_WRN);
        let r: Vec3 = rd(v, 0);
        if r[1] != r[2] {
            wrn_c1(r[1], realm, cache as u32);
            wr(v, 8, r[1].add(WRN_SIZE));
            return;
        }
        let size = vlen(v, WRN_SIZE);
        let _ = WRN_MAX;
        let len = check_len_one(size, WRN_SIZE, c"vector::_M_realloc_insert");
        let new_start = if len != 0 { operator_new(len * WRN_SIZE) } else { null_mut() };
        struct Free(*mut u8, usize);
        impl Drop for Free {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { operator_delete(self.0, self.1) }
            }
        }
        let free = Free(new_start, len * WRN_SIZE);
        wrn_c1(new_start.add(size * WRN_SIZE), realm, cache as u32);
        core::mem::forget(free);
        let mut src = r[0];
        let mut dst = new_start;
        while src != r[1] {
            wrn_copy_construct(dst, src);
            wrn_d1(src);
            src = src.add(WRN_SIZE);
            dst = dst.add(WRN_SIZE);
        }
        if !r[0].is_null() {
            operator_delete(r[0], r[2] as usize - r[0] as usize);
        }
        wr(v, 0, [new_start, dst.add(WRN_SIZE), new_start.add(len * WRN_SIZE)]);
    }
}

// ---------------------------------------------------------------------------
// The registry
// ---------------------------------------------------------------------------

static mut S_COORDINATOR_MUTEX: *mut u8 = null_mut();
static mut S_COORDINATORS_PER_PATH: *mut u8 = null_mut();

/// `std::unordered_map<std::string, std::weak_ptr<RealmCoordinator>>`
struct PathMap;
impl ht::Kind for PathMap {
    const NODE_SIZE: usize = 0x40;
    /// # Safety
    ///
    /// `n` is a node of this map with a constructed value (`ht::Kind`'s contract).
    unsafe fn destroy_value(n: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let cb: *mut u8 = rd(n, N_WEAK + 8);
            if !cb.is_null() {
                sp_weak_release(cb);
            }
            std_string_dispose(n.add(N_KEY));
        }
    }
}

/// `_GLOBAL__sub_I_realm_coordinator.cpp`
///
/// # Safety
///
/// Runs once, before anything uses the registry.
unsafe fn init_statics() {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let m = operator_new(MUTEX_SIZE);
        core::ptr::write_bytes(m, 0, MUTEX_SIZE);
        S_COORDINATOR_MUTEX = m;
        let map = operator_new(ht::TABLE_SIZE);
        ht::init(map);
        S_COORDINATORS_PER_PATH = map;
    }
}

type InitFn = unsafe extern "C" fn(i32, *mut *mut u8, *mut *mut u8);

#[used]
#[link_section = ".init_array"]
static RC_EARLY_INIT: InitFn = rc_early_init;

/// Rust's (early) `.init_array` entry. In the oracle this unit's initializer
/// is the first one after `frame_dummy` and driver.cpp's comes next; Rust's
/// entry runs before every C++ initializer of the hybrid, so it runs both,
/// in that order.
///
/// # Safety
///
/// Called once, from `.init_array`, before any other code of this crate.
unsafe extern "C" fn rc_early_init(_argc: i32, _argv: *mut *mut u8, _envp: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        init_statics();
        crate::parser::driver::init_statics();
    }
}

/// `s_coordinators_per_path[path]`: the weak_ptr's address. The key is
/// built (`std::string(path)`), hashed, looked up, and moved into a new
/// node on a miss.
///
/// # Safety
///
/// The registry is initialized and its mutex is held by this thread. `path` is null with size 0, or a readable byte range.
unsafe fn map_index(path: StringData) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let h = S_COORDINATORS_PER_PATH;
        if path.data.is_null() && path.size != 0 {
            throw_std_logic_error(c"basic_string: construction from null is not valid".as_ptr().cast());
        }
        let mut key = LocalString::from_bytes(if path.size == 0 { &[] } else { core::slice::from_raw_parts(path.data, path.size) });
        let (kp, kl) = {
            let b = key.bytes();
            (b.as_ptr(), b.len())
        };
        let code = hash_bytes(kp, kl, 0xc70f6907) as u64;
        let bkt = code as usize % ht::bucket_count(h);
        let prev = ht::find_before_by::<PathMap>(h, bkt, |n| {
            rd::<u64>(n, PathMap::N_HASH_OFF) == code
                && rd::<usize>(n, N_KEY + 8) == kl
                && (kl == 0 || core::slice::from_raw_parts(rd::<*const u8>(n, N_KEY), kl) == core::slice::from_raw_parts(kp, kl))
        });
        let node = if !prev.is_null() {
            ht::next(prev)
        } else {
            let n = operator_new(PathMap::NODE_SIZE_OFF);
            wr(n, 0, null_mut::<u8>());
            string_move(n.add(N_KEY), key.ptr());
            wr(n, N_WEAK, [null_mut::<u8>(); 2]);
            let scoped = ht::ScopedNode::<PathMap>(n, core::marker::PhantomData);
            ht::insert_unique_node::<PathMap>(h, bkt, code, n, 1);
            core::mem::forget(scoped);
            n
        };
        key.destroy();
        node.add(N_WEAK)
    }
}

impl PathMap {
    const N_HASH_OFF: usize = <PathMap as ht::Kind>::N_HASH;
    const NODE_SIZE_OFF: usize = <PathMap as ht::Kind>::NODE_SIZE;
}

/// `static std::shared_ptr<RealmCoordinator> get_coordinator(StringData path)`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<RealmCoordinator>`. `path` is null with size 0, or a readable byte range.
#[export_name = "_ZN5realm5_impl16RealmCoordinator15get_coordinatorENS_10StringDataE"]
pub unsafe extern "C-unwind" fn get_coordinator(ret: *mut Sp, path: StringData) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = Guard::new(S_COORDINATOR_MUTEX);
        let weak = map_index(path);
        let c = weak_lock(weak);
        if !c[0].is_null() {
            *ret = c;
            return ret;
        }
        // std::make_shared<RealmCoordinator>(Private())
        let block = operator_new(RC_BLOCK);
        wr(block, 0, (&raw const SP_RC_VTABLE).cast::<*const u8>().add(2));
        wr(block, 8, 0x0000_0001_0000_0001u64);
        let rc = block.add(16);
        rc_construct(rc);
        weak_assign_this(rc.add(CO_WEAK), rc, block);
        // weak_coordinator = coordinator
        wr(weak, 0, rc);
        let old: *mut u8 = rd(weak, 8);
        if old != block {
            sp_weak_add_ref(block);
            if !old.is_null() {
                sp_weak_release(old);
            }
            wr(weak, 8, block);
        }
        *ret = [rc, block];
        ret
    }
}

/// `static std::shared_ptr<RealmCoordinator> get_coordinator(const Realm::Config&)`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<RealmCoordinator>`. `config` points to a live `RealmConfig`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator15get_coordinatorERKNS_11RealmConfigE"]
pub unsafe extern "C-unwind" fn get_coordinator_config(ret: *mut Sp, config: *const u8) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let path = StringData { data: rd(config, C_PATH), size: rd(config, C_PATH + 8) };
        get_coordinator(ret, path);
        struct Undo(*mut Sp);
        impl Drop for Undo {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe {
                    let cb = (*self.0)[1];
                    if !cb.is_null() {
                        sp_release(cb);
                    }
                }
            }
        }
        let undo = Undo(ret);
        let c = (*ret)[0];
        {
            let _lock = Guard::new(c.add(CO_REALM_MUTEX));
            set_config(c, config);
            open_db(c);
        }
        core::mem::forget(undo);
        ret
    }
}

/// `static std::shared_ptr<RealmCoordinator> get_existing_coordinator(StringData path)`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<RealmCoordinator>`. `path` is null with size 0, or a readable byte range.
#[export_name = "_ZN5realm5_impl16RealmCoordinator24get_existing_coordinatorENS_10StringDataE"]
pub unsafe extern "C-unwind" fn get_existing_coordinator(ret: *mut Sp, path: StringData) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = Guard::new(S_COORDINATOR_MUTEX);
        *ret = weak_lock(map_index(path));
        ret
    }
}

/// `static void clear_cache()`
///
/// # Safety
///
/// The registry is initialized (it is, once `.init_array` ran).
#[export_name = "_ZN5realm5_impl16RealmCoordinator11clear_cacheEv"]
pub unsafe extern "C-unwind" fn clear_cache() {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut coordinators = SpVec::new();
        {
            let _lock = Guard::new(S_COORDINATOR_MUTEX);
            let h = S_COORDINATORS_PER_PATH;
            let mut n = ht::begin(h);
            while !n.is_null() {
                let c = owned(weak_lock(n.add(N_WEAK)));
                if !c.get().is_null() {
                    // push_back(coordinator): a copy, then the local is released
                    sp_add_ref(c.0[1]);
                    spvec_push(coordinators.ptr(), c.0);
                }
                drop(c);
                n = ht::next(n);
            }
            ht::clear::<PathMap>(h);
        }
        let n = (coordinators.0[1] as usize - coordinators.0[0] as usize) / 16;
        for i in 0..n {
            let c = sp_at(coordinators.0.as_ptr().cast(), i);
            // coordinator->m_notifier = nullptr
            notifier_reset(c);
            let mut realms_to_close = SpVec::new();
            {
                let _lock = Guard::new(c.add(CO_REALM_MUTEX));
                let v = c.add(CO_WRN);
                let mut i = 0;
                while i < vlen(v, WRN_SIZE) {
                    let w = rd::<*mut u8>(v, 0).add(i * WRN_SIZE);
                    let realm = owned(weak_lock(w));
                    if !realm.get().is_null() {
                        sp_add_ref(realm.0[1]);
                        spvec_push(realms_to_close.ptr(), realm.0);
                    }
                    drop(realm);
                    i += 1;
                }
            }
            let m = (realms_to_close.0[1] as usize - realms_to_close.0[0] as usize) / 16;
            for j in 0..m {
                close(sp_at(realms_to_close.0.as_ptr().cast(), j));
            }
        }
    }
}

/// `static void clear_all_caches()`
///
/// # Safety
///
/// The registry is initialized (it is, once `.init_array` ran).
#[export_name = "_ZN5realm5_impl16RealmCoordinator16clear_all_cachesEv"]
pub unsafe extern "C-unwind" fn clear_all_caches() {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // std::vector<std::weak_ptr<RealmCoordinator>> to_clear
        struct WeakVec(Vec3);
        impl Drop for WeakVec {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe {
                    let mut p = self.0[0];
                    while p != self.0[1] {
                        let cb: *mut u8 = rd(p, 8);
                        if !cb.is_null() {
                            sp_weak_release(cb);
                        }
                        p = p.add(16);
                    }
                    if !self.0[0].is_null() {
                        operator_delete(self.0[0], self.0[2] as usize - self.0[0] as usize);
                    }
                }
            }
        }
        // A weak reference released on scope exit (or unwinding).
        struct WeakCopy(Sp);
        impl Drop for WeakCopy {
            fn drop(&mut self) {
                if !self.0[1].is_null() {
                    // SAFETY: the guard is armed only while it owns what it releases.
                    unsafe { sp_weak_release(self.0[1]) }
                }
            }
        }
        let mut to_clear = WeakVec([null_mut(); 3]);
        {
            let _lock = Guard::new(S_COORDINATOR_MUTEX);
            let mut n = ht::begin(S_COORDINATORS_PER_PATH);
            while !n.is_null() {
                // for (auto iter : map): a copy of the pair (key string, weak_ptr)
                let mut key = LocalString::from_bytes(string_bytes(n.add(N_KEY)));
                let w: Sp = rd(n, N_WEAK);
                if !w[1].is_null() {
                    sp_weak_add_ref(w[1]);
                }
                let copy = WeakCopy(w);
                // to_clear.push_back(iter.second)
                let v = (&raw mut to_clear.0).cast::<u8>();
                if !w[1].is_null() {
                    sp_weak_add_ref(w[1]);
                }
                // The element's reference, owned here until it is stored.
                let pending = WeakCopy(w);
                let r = to_clear.0;
                if r[1] != r[2] {
                    wr(r[1], 0, w);
                    core::mem::forget(pending);
                    to_clear.0[1] = r[1].add(16);
                } else {
                    let size = vlen(v, 16);
                    let len = match catch_len(size) {
                        Some(l) => l,
                        None => {
                            drop(pending);
                            throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast())
                        }
                    };
                    let new_start = operator_new(len * 16);
                    wr(new_start.add(size * 16), 0, w);
                    core::mem::forget(pending);
                    if size > 0 {
                        core::ptr::copy_nonoverlapping(r[0], new_start, size * 16);
                    }
                    if !r[0].is_null() {
                        operator_delete(r[0], r[2] as usize - r[0] as usize);
                    }
                    to_clear.0 = [new_start, new_start.add((size + 1) * 16), new_start.add(len * 16)];
                }
                drop(copy);
                key.destroy();
                n = ht::next(n);
            }
        }
        let n = (to_clear.0[1] as usize - to_clear.0[0] as usize) / 16;
        for i in 0..n {
            // for (auto weak_coordinator : to_clear): a copy
            let w: Sp = rd(to_clear.0[0], i * 16);
            if !w[1].is_null() {
                sp_weak_add_ref(w[1]);
            }
            let copy = WeakCopy(w);
            let c = owned(weak_lock((&raw const w).cast()));
            if !c.get().is_null() {
                clear_cache();
            }
            drop(c);
            drop(copy);
        }
    }
}

/// `_M_check_len(1, ...)` for 16-byte elements, `None` at the maximum size.
fn catch_len(size: usize) -> Option<usize> {
    let max = isize::MAX as usize / 16;
    if size == max {
        return None;
    }
    let len = size + size.max(1);
    Some(if len < size || len > max { max } else { len })
}

/// `static void assert_no_open_realms() noexcept` (a no-op without `REALM_DEBUG`)
#[export_name = "_ZN5realm5_impl16RealmCoordinator21assert_no_open_realmsEv"]
pub extern "C" fn assert_no_open_realms() {}

// ---------------------------------------------------------------------------
// Construction / destruction
// ---------------------------------------------------------------------------

/// `RealmCoordinator(Private)`: the member initializers, store by store.
///
/// # Safety
///
/// `c` is zeroed storage for a `RealmCoordinator`.
unsafe fn rc_construct(c: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(c, 0x28, 0u8);
        let b = rd::<u8>(c, 0x82) & 0xfc;
        wr(c, 0x82, b);
        wr(c, 0, (&raw const RC_VTABLE).cast::<*const u8>().add(2));
        wr(c, 0x18, c.add(0x28));
        wr(c, 0x60, c.add(0x70));
        for off in [0x08usize, 0x10, 0x20, 0x38, 0x40, 0x58, 0x68] {
            wr(c, off, 0u64);
        }
        wr(c, 0x70, 0u8);
        wr(c, 0x80, 0u16);
        wr(c, 0xa0, 0u8);
        wr(c, 0xa8, u64::MAX);
        for off in [0xc0usize, 0xc8, 0xe0, 0xe8, 0x100, 0x108] {
            wr(c, off, 0u64);
        }
        wr(c, 0x110, 0u16);
        wr(c, 0x138, 0u8);
        for off in [0x48usize, 0xb0, 0xd0, 0xf0, 0x118, 0x128, 0x140] {
            wr(c, off, [0u64; 2]);
        }
        wr(c, 0x150, u64::MAX);
        wr(c, 0x158, 0x10001u32);
        wr(c, 0x190, 0u64);
        wr(c, 0x1b0, 0u8);
        for off in [0x1c8usize, 0x1f0, 0x208, 0x230, 0x298, 0x2d0] {
            wr(c, off, 0u64);
        }
        for off in [0x160usize, 0x170, 0x180] {
            wr(c, off, [0u64; 2]);
        }
        wr(c, CO_SCHEMA_VERSION, [u64::MAX, 0]);
        for off in [0x1d0usize, 0x1e0, 0x1f8, 0x210, 0x220, 0x238, 0x248, 0x258, 0x268, 0x278, 0x288, 0x2a0, 0x2b0, 0x2c0] {
            wr(c, off, [0u64; 2]);
        }
    }
}

/// # Safety
///
/// `this` is zeroed storage for a `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinatorC1ENS1_7PrivateE"]
pub unsafe extern "C" fn rc_c1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rc_construct(this)
    }
}
/// # Safety
///
/// `this` is zeroed storage for a `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinatorC2ENS1_7PrivateE"]
pub unsafe extern "C" fn rc_c2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rc_construct(this)
    }
}

/// `m_notifier.reset()` / `m_notifier = nullptr`
///
/// # Safety
///
/// `c` points to a live `RealmCoordinator`.
unsafe fn notifier_reset(c: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p: *mut u8 = rd(c, CO_NOTIFIER);
        wr(c, CO_NOTIFIER, null_mut::<u8>());
        if !p.is_null() {
            ech_d1(p);
            operator_delete(p, 16);
        }
    }
}

/// `~RealmCoordinator()`
///
/// # Safety
///
/// `c` points to a live `RealmCoordinator`. It is not used again.
unsafe fn rc_destroy(c: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        {
            let _lock = Guard::new(S_COORDINATOR_MUTEX);
            let h = S_COORDINATORS_PER_PATH;
            let mut n = ht::begin(h);
            while !n.is_null() {
                if weak_expired(n.add(N_WEAK)) {
                    n = ht::erase_node::<PathMap>(h, n);
                } else {
                    n = ht::next(n);
                }
            }
        }
        if !db(c).is_null() {
            db_remove_commit_listener(database(c), c);
        }
        notifier_reset(c);
        for v in [CO_NEW_NOTIFIERS, CO_NOTIFIERS] {
            let v = c.add(v);
            for i in 0..vlen(v, 16) {
                vcall0(sp_at(v, i), CN_RELEASE_DATA);
            }
        }
        // the members, in reverse order
        for off in [CO_AUDIT, CO_HANDOVER_TR, CO_NOTIFIER_TR] {
            let cb: *mut u8 = rd(c, off + 8);
            if !cb.is_null() {
                sp_release(cb);
            }
        }
        if off_is_set(c, CO_NOTIFIER) {
            notifier_reset(c);
        }
        let cb: *mut u8 = rd(c, CO_SKIP_VERSION + 8);
        if !cb.is_null() {
            sp_release(cb);
        }
        spvec_destroy(c.add(CO_NOTIFIERS));
        spvec_destroy(c.add(CO_NEW_NOTIFIERS));
        let v: Vec3 = rd(c, CO_WRN);
        let mut p = v[0];
        while p != v[1] {
            wrn_d1(p);
            p = p.add(WRN_SIZE);
        }
        if !v[0].is_null() {
            operator_delete(v[0], v[2] as usize - v[0] as usize);
        }
        if rd::<u8>(c, CO_CACHED_ENGAGED) != 0 {
            wr(c, CO_CACHED_ENGAGED, 0u8);
            schema_dtor(c.add(CO_CACHED_SCHEMA));
        }
        let cb: *mut u8 = rd(c, CO_DB + 8);
        if !cb.is_null() {
            sp_release(cb);
        }
        config_destroy(c.add(CO_CONFIG));
        let cb: *mut u8 = rd(c, CO_WEAK + 8);
        if !cb.is_null() {
            sp_weak_release(cb);
        }
    }
}

/// # Safety
///
/// `c` points to a live object with a pointer at byte offset `off`.
#[inline]
unsafe fn off_is_set(c: *const u8, off: usize) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        !rd::<*mut u8>(c, off).is_null()
    }
}

/// # Safety
///
/// `this` points to a live `RealmCoordinator`. It is not used again.
#[export_name = "_ZN5realm5_impl16RealmCoordinatorD1Ev"]
pub unsafe extern "C-unwind" fn rc_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rc_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. It is not used again.
#[export_name = "_ZN5realm5_impl16RealmCoordinatorD2Ev"]
pub unsafe extern "C-unwind" fn rc_d2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rc_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. It was allocated by `operator new` and is not used again.
#[export_name = "_ZN5realm5_impl16RealmCoordinatorD0Ev"]
pub unsafe extern "C-unwind" fn rc_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rc_destroy(this);
        operator_delete(this, RC_SIZE);
    }
}

// --- _Sp_counted_ptr_inplace<RealmCoordinator> ------------------------------------

#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl16RealmCoordinatorESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev"]
pub extern "C" fn sp_rc_d2(_this: *mut u8) {}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl16RealmCoordinatorESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev"]
pub extern "C" fn sp_rc_d1(_this: *mut u8) {}
/// # Safety
///
/// `this` points to the control block of a `make_shared<RealmCoordinator>`. It is not used again.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl16RealmCoordinatorESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev"]
pub unsafe extern "C" fn sp_rc_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        operator_delete(this, RC_BLOCK);
    }
}
/// `_M_dispose()`: the (virtual) destructor.
///
/// # Safety
///
/// `this` points to the control block of a `make_shared<RealmCoordinator>`. Its object is not used again.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl16RealmCoordinatorESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv"]
pub unsafe extern "C-unwind" fn sp_rc_dispose(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vcall0(this.add(16), 0)
    }
}
/// # Safety
///
/// `this` points to the control block of a `make_shared<RealmCoordinator>`. It is not used again.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl16RealmCoordinatorESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv"]
pub unsafe extern "C" fn sp_rc_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        operator_delete(this, RC_BLOCK);
    }
}
/// # Safety
///
/// `this` points to the control block of a `make_shared<RealmCoordinator>`. `ti` points to a live `std::type_info`.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl16RealmCoordinatorESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info"]
pub unsafe extern "C" fn sp_rc_get_deleter(this: *mut u8, ti: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::object_store::scheduler::realm_rs_sched_sp_get_deleter(this, ti)
    }
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// `void set_config(const Realm::Config&)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. `config` points to a live `RealmConfig`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator10set_configERKNS_11RealmConfigE"]
pub unsafe extern "C-unwind" fn set_config(this: *mut u8, config: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        use crate::error_codes::code::{IllegalCombination, MismatchedConfig};
        let ia = |msg: &[u8]| -> ! { crate::obj::throw_invalid_argument(IllegalCombination, msg) };
        let key: Vec3 = rd(config, C_ENC_KEY);
        let key_len = key[1] as usize - key[0] as usize;
        let mode = rd::<u8>(config, C_MODE);
        let has_migration = !rd::<*mut u8>(config, C_MIGRATION + F_MANAGER).is_null();
        let has_init = !rd::<*mut u8>(config, C_INIT + F_MANAGER).is_null();
        let has_sync = !rd::<*mut u8>(config, C_SYNC).is_null();
        let has_data = !rd::<*mut u8>(config, C_REALM_DATA).is_null();
        let path_len: usize = rd(config, C_PATH + 8);
        let in_memory = rd::<u8>(config, C_IN_MEMORY) != 0;
        if !key[0].is_null() && key_len != 64 {
            super::writes::throw_invalid_encryption_key();
        }
        if mode == MODE_IMMUTABLE && has_sync {
            ia(b"Synchronized Realms cannot be opened in immutable mode");
        }
        if (mode == MODE_ADDITIVE_DISCOVERED || mode == MODE_ADDITIVE_EXPLICIT) && has_migration {
            ia(b"Realms opened in Additive-only schema mode do not use a migration function");
        }
        if mode == MODE_IMMUTABLE && has_migration {
            ia(b"Realms opened in immutable mode do not use a migration function");
        }
        if mode == MODE_READ_ONLY && has_migration {
            ia(b"Realms opened in read-only mode do not use a migration function");
        }
        if mode == MODE_IMMUTABLE && has_init {
            ia(b"Realms opened in immutable mode do not use an initialization function");
        }
        if mode == MODE_READ_ONLY && has_init {
            ia(b"Realms opened in read-only mode do not use an initialization function");
        }
        let has_schema = rd::<u8>(config, C_SCHEMA_ENGAGED) != 0;
        if has_schema && rd::<u64>(config, C_SCHEMA_VERSION) == NOT_VERSIONED {
            ia(b"A schema version must be specified when the schema is specified");
        }
        if has_data && (mode != MODE_IMMUTABLE || !in_memory) {
            ia(b"In-memory realms initialized from memory buffers can only be opened in read-only mode");
        }
        if has_data && path_len != 0 {
            ia(b"Specifying both memory buffer and path is invalid");
        }
        if has_data && key_len != 0 {
            ia(b"Memory buffers do not support encryption");
        }
        if in_memory && key_len != 0 {
            ia(b"Encryption is not supported for in-memory realms");
        }

        let v: Vec3 = rd(this, CO_WRN);
        let mut no_existing_realm = true;
        let mut p = v[0];
        while p != v[1] {
            if !weak_expired(p) {
                no_existing_realm = false;
                break;
            }
            p = p.add(WRN_SIZE);
        }
        let m = this.add(CO_CONFIG);
        if no_existing_realm {
            config_copy_assign(m, config);
            sp_reset(m.add(C_SCHED));
            return;
        }
        let mismatch = |fmt: &core::ffi::CStr| -> ! {
            throw_logic_error_fmt(MismatchedConfig, fmt, &[p_string(config.add(C_PATH))])
        };
        if (rd::<u8>(m, C_MODE) == MODE_IMMUTABLE) != (mode == MODE_IMMUTABLE) {
            mismatch(c"Realm at path '%1' already opened with different read permissions.");
        }
        if (rd::<u8>(m, C_IN_MEMORY) != 0) != in_memory {
            mismatch(c"Realm at path '%1' already opened with different inMemory settings.");
        }
        let mkey: Vec3 = rd(m, C_ENC_KEY);
        let mkey_len = mkey[1] as usize - mkey[0] as usize;
        if mkey_len != key_len
            || (key_len != 0 && core::slice::from_raw_parts(mkey[0], key_len) != core::slice::from_raw_parts(key[0], key_len))
        {
            mismatch(c"Realm at path '%1' already opened with a different encryption key.");
        }
        if rd::<u8>(m, C_MODE) != mode {
            mismatch(c"Realm at path '%1' already opened with a different schema mode.");
        }
        {
            let _lock = Guard::new(this.add(CO_SCHEMA_MUTEX));
            let sv: u64 = rd(this, CO_SCHEMA_VERSION);
            if has_schema && sv != NOT_VERSIONED && sv != rd::<u64>(config, C_SCHEMA_VERSION) {
                mismatch(c"Realm at path '%1' already opened with different schema version.");
            }
            wr(m, C_CACHE, rd::<u8>(config, C_CACHE));
        }
    }
}

/// `Realm::Config get_config() const` is inline; `get_cached_realm`:
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<Realm>`. `this` points to a live `RealmCoordinator`. `config` points to a live `RealmConfig`; `scheduler` to a live `shared_ptr<util::Scheduler>`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator16get_cached_realmERKNS_11RealmConfigESt10shared_ptrINS_4util9SchedulerEE"]
pub unsafe extern "C-unwind" fn get_cached_realm(ret: *mut Sp, this: *mut u8, config: *const u8, scheduler: *mut Sp) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if rd::<u8>(config, C_CACHE) == 0 {
            *ret = [null_mut(); 2];
            return ret;
        }
        let _lock = UniqueLock::new(this.add(CO_REALM_MUTEX));
        let mut sched = owned(sp_copy(scheduler.cast()));
        do_get_cached_realm(ret, this, config, &mut sched.0);
        drop(sched);
        ret
    }
}

/// `std::shared_ptr<Realm> do_get_cached_realm(Realm::Config const&, std::shared_ptr<util::Scheduler> = nullptr)`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<Realm>`. `this` points to a live `RealmCoordinator`. `config` points to a live `RealmConfig`; `scheduler` to a live `shared_ptr<util::Scheduler>`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator19do_get_cached_realmERKNS_11RealmConfigESt10shared_ptrINS_4util9SchedulerEE"]
pub unsafe extern "C-unwind" fn do_get_cached_realm(ret: *mut Sp, this: *mut u8, config: *const u8, scheduler: *mut Sp) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *ret = [null_mut(); 2];
        if rd::<u8>(config, C_CACHE) == 0 {
            return ret;
        }
        if (*scheduler)[0].is_null() {
            sp_copy_assign(scheduler.cast(), rd(config, C_SCHED));
        }
        if (*scheduler)[0].is_null() {
            return ret;
        }
        let v = this.add(CO_WRN);
        let mut i = 0;
        while i < vlen(v, WRN_SIZE) {
            let w = rd::<*mut u8>(v, 0).add(i * WRN_SIZE);
            i += 1;
            let cached = {
                let s = owned(sp_copy(scheduler.cast()));
                wrn_is_cached_for_scheduler(w, &s.0)
            };
            if !cached {
                continue;
            }
            let realm = owned(weak_lock(w));
            if realm.get().is_null() {
                continue;
            }
            if rd::<u64>(realm.get(), R_SCHEMA_VERSION) == NOT_VERSIONED {
                break;
            }
            if rd::<u8>(config, C_SCHEMA_ENGAGED) != 0 && !schema_eq(realm.get().add(R_SCHEMA), config.add(C_SCHEMA)) {
                throw_logic_error_fmt(
                    crate::error_codes::code::MismatchedConfig,
                    c"Realm at path '%1' already opened on current thread with different schema.",
                    &[p_string(config.add(C_PATH))],
                );
            }
            *ret = realm.0;
            core::mem::forget(realm);
            return ret;
        }
        ret
    }
}

// ---------------------------------------------------------------------------
// Realms
// ---------------------------------------------------------------------------

/// `Realm::make_shared_realm(std::move(config), version, coordinator)`:
/// `make_shared<Realm>`, then `realm = ` the result. `config` is moved
/// from; `coordinator` is consumed.
///
/// # Safety
///
/// `realm` points to a live `shared_ptr<Realm>`; `config` to a live `RealmConfig` it moves from.
unsafe fn make_shared_realm(realm: *mut Sp, config: *mut u8, version: OptVersionId, coordinator: SharedPtr) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut p = LocalConfig::new();
        p.move_from(config);
        let block = operator_new(REALM_BLOCK);
        struct Block(*mut u8);
        impl Drop for Block {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { operator_delete(self.0, REALM_BLOCK) }
            }
        }
        let guard = Block(block);
        wr(block, 0, (&raw const SP_REALM_VTABLE).cast::<*const u8>().add(2));
        wr(block, 8, 0x0000_0001_0000_0001u64);
        let mut coordinator = coordinator;
        {
            let mut q = LocalConfig::new();
            let qp = q.move_from(p.ptr());
            realm_c1(block.add(16), qp, version, &mut coordinator.0);
        }
        drop(coordinator);
        core::mem::forget(guard);
        let r = block.add(16);
        weak_assign_this(r.add(R_WEAK), r, block);
        sp_assign(realm.cast(), [r, block]);
    }
}

/// `std::shared_ptr<Realm> get_realm(Realm::Config config, util::Optional<VersionID> version)`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<Realm>`. `this` points to a live `RealmCoordinator`. `config` points to a live `RealmConfig` it moves from.
#[export_name = "_ZN5realm5_impl16RealmCoordinator9get_realmENS_11RealmConfigESt8optionalINS_9VersionIDEE"]
pub unsafe extern "C-unwind" fn get_realm(ret: *mut Sp, this: *mut u8, config: *mut u8, version: OptVersionId) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if rd::<*mut u8>(config, C_SCHED).is_null() {
            let mut s: Sp = [null_mut(); 2];
            if version.engaged as u8 != 0 {
                scheduler_make_frozen(&mut s, version.version, version.index);
            } else {
                scheduler_make_default(&mut s);
            }
            sp_assign(config.add(C_SCHED), s);
        }
        *ret = [null_mut(); 2];
        let mut guard = RetGuard(ret);
        let mut lock = UniqueLock::new(this.add(CO_REALM_MUTEX));
        set_config(this, config);
        let mut cached: Sp = [null_mut(); 2];
        {
            let mut none = SharedPtr::null();
            do_get_cached_realm(&mut cached, this, config, &mut none.0);
        }
        sp_assign(ret.cast(), cached);
        if !(*ret)[0].is_null() {
            drop(lock);
            guard.release();
            return ret;
        }
        do_get_realm(this, config, ret, version, &mut lock, 0);
        if version.engaged as u8 != 0 {
            read_group((*ret)[0]);
        }
        drop(lock);
        guard.release();
        ret
    }
}

/// Releases a returned `shared_ptr` if the function exits by an exception.
struct RetGuard(*mut Sp);
impl RetGuard {
    fn release(&mut self) {
        self.0 = null_mut();
    }
}
impl Drop for RetGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the guard is armed only while it owns what it releases.
            unsafe {
                let cb = (*self.0)[1];
                if !cb.is_null() {
                    sp_release(cb);
                }
            }
        }
    }
}

/// `std::shared_ptr<Realm> get_realm(std::shared_ptr<util::Scheduler> = nullptr, bool first_time_open = false)`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<Realm>`. `this` points to a live `RealmCoordinator`. `scheduler` points to a live `shared_ptr<util::Scheduler>`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator9get_realmESt10shared_ptrINS_4util9SchedulerEEb"]
pub unsafe extern "C-unwind" fn get_realm_scheduler(ret: *mut Sp, this: *mut u8, scheduler: *mut Sp, first_time_open: u32) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *ret = [null_mut(); 2];
        let mut guard = RetGuard(ret);
        let mut lock = UniqueLock::new(this.add(CO_REALM_MUTEX));
        let mut config = LocalConfig::new();
        let cp = config.copy_from(this.add(CO_CONFIG));
        // config.scheduler = scheduler ? scheduler : util::Scheduler::make_default();
        let mut s: Sp = [null_mut(); 2];
        if !(*scheduler)[0].is_null() {
            s = sp_copy(scheduler.cast());
        } else {
            scheduler_make_default(&mut s);
        }
        sp_assign(cp.add(C_SCHED), s);
        let mut cached: Sp = [null_mut(); 2];
        {
            let mut none = SharedPtr::null();
            do_get_cached_realm(&mut cached, this, cp, &mut none.0);
        }
        sp_assign(ret.cast(), cached);
        if (*ret)[0].is_null() {
            do_get_realm(this, cp, ret, OptVersionId { version: 0, index: 0, engaged: 0 }, &mut lock, first_time_open as u8 as u32);
        }
        config.destroy();
        drop(lock);
        guard.release();
        ret
    }
}

/// `std::shared_ptr<Realm> freeze_realm(const Realm& source_realm)`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<Realm>`. `this` points to a live `RealmCoordinator`. `source` points to a live `Realm`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator12freeze_realmERKNS_5RealmE"]
pub unsafe extern "C-unwind" fn freeze_realm(ret: *mut Sp, this: *mut u8, source: *const u8) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *ret = [null_mut(); 2];
        let mut guard = RetGuard(ret);
        let lock = UniqueLock::new(this.add(CO_REALM_MUTEX));
        let version = read_transaction_version(source);
        let mut sched = SharedPtr::null();
        scheduler_make_frozen(&mut sched.0, version.version, version.index);
        let mut cached: Sp = [null_mut(); 2];
        {
            let mut s = owned(sp_copy((&raw const sched.0).cast()));
            do_get_cached_realm(&mut cached, this, source.add(R_CONFIG), &mut s.0);
        }
        sp_assign(ret.cast(), cached);
        if !(*ret)[0].is_null() {
            drop(sched);
            drop(lock);
            guard.release();
            return ret;
        }
        let mut config = LocalConfig::new();
        let cp = config.copy_from(source.add(R_CONFIG));
        sp_copy_assign(cp.add(C_SCHED), sched.0);
        let coordinator = shared_from_this(this);
        make_shared_realm(ret, cp, OptVersionId { version: version.version, index: version.index, engaged: 1 }, coordinator);
        realm_copy_schema_from((*ret)[0], source);
        wrn_emplace_back(this, ret, rd::<u8>(cp, C_CACHE) != 0);
        config.destroy();
        drop(sched);
        drop(lock);
        guard.release();
        ret
    }
}

/// `ThreadSafeReference get_unbound_realm()`
///
/// # Safety
///
/// `ret` is storage for a `ThreadSafeReference`. `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator17get_unbound_realmEv"]
pub unsafe extern "C-unwind" fn get_unbound_realm(ret: *mut u8, this: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut realm = SharedPtr::null();
        let mut lock = UniqueLock::new(this.add(CO_REALM_MUTEX));
        {
            let mut config = LocalConfig::new();
            let cp = config.copy_from(this.add(CO_CONFIG));
            do_get_realm(this, cp, &mut realm.0, OptVersionId { version: 0, index: 0, engaged: 0 }, &mut lock, 0);
        }
        tsr_from_realm(ret, &realm.0);
        drop(lock);
        drop(realm);
        ret
    }
}

/// `void do_get_realm(RealmConfig&& config, std::shared_ptr<Realm>& realm,
/// util::Optional<VersionID> version, util::CheckedUniqueLock& realm_lock,
/// bool first_time_open = false)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. `config` points to a live `RealmConfig` it moves from; `realm` to a live `shared_ptr<Realm>`; `realm_lock` to a lock that owns this coordinator's realm mutex.
#[export_name = "_ZN5realm5_impl16RealmCoordinator12do_get_realmEONS_11RealmConfigERSt10shared_ptrINS_5RealmEESt8optionalINS_9VersionIDEERNS_4util17CheckedUniqueLockEb"]
pub unsafe extern "C-unwind" fn do_get_realm(
    this: *mut u8,
    config: *mut u8,
    realm: *mut Sp,
    version: OptVersionId,
    realm_lock: *mut UniqueLock,
    _first_time_open: u32,
) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        open_db(this);

        // auto schema = std::move(config.schema);
        let mut schema = OptSchema::none();
        if rd::<u8>(config, C_SCHEMA_ENGAGED) != 0 {
            schema_move(schema.ptr(), config.add(C_SCHEMA));
            schema.1 = true;
        }
        let mut migration = LocalFunction::empty();
        function_move(migration.ptr(), config.add(C_MIGRATION));
        let mut initialization = LocalFunction::empty();
        function_move(initialization.ptr(), config.add(C_INIT));
        // config.schema = {};
        if rd::<u8>(config, C_SCHEMA_ENGAGED) != 0 {
            wr(config, C_SCHEMA_ENGAGED, 0u8);
            schema_dtor(config.add(C_SCHEMA));
        }

        let coordinator = shared_from_this(this);
        make_shared_realm(realm, config, version, coordinator);
        let cache = rd::<u8>(config, C_CACHE) != 0;
        wrn_emplace_back(this, realm, cache);

        if !rd::<*mut u8>((*realm)[0], R_CONFIG + C_AUDIT).is_null() {
            rc_terminate(c"Cannot use Audit interface if Realm Core is built without Sync", 361);
        }

        if cache && version.engaged as u8 != 0 && schema.1 {
            let mut init = LocalFunction::empty();
            let mut mig = LocalFunction::empty();
            let mut tmp = LocalSchema::uninit();
            let t = tmp.build(|p| schema_move(p, schema.ptr()));
            crate::object_store::shared_realm::schema::update_schema((*realm)[0], t, 0, mig.ptr().cast(), init.ptr().cast(), 0);
            drop(tmp);
            drop(mig);
            drop(init);
            schema.reset();
        }

        (*realm_lock).unlock();
        if schema.1 {
            let mut init = LocalFunction::empty();
            function_move(init.ptr(), initialization.ptr());
            let mut mig = LocalFunction::empty();
            function_move(mig.ptr(), migration.ptr());
            let mut tmp = LocalSchema::uninit();
            let t = tmp.build(|p| schema_move(p, schema.ptr()));
            crate::object_store::shared_realm::schema::update_schema((*realm)[0], t, rd(config, C_SCHEMA_VERSION), mig.ptr().cast(), init.ptr().cast(), 0);
            drop(tmp);
            drop(mig);
            drop(init);
        }
        drop(initialization);
        drop(migration);
        drop(schema);
    }
}

/// `void bind_to_context(Realm& realm)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. `realm` points to a live `Realm`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator15bind_to_contextERNS_5RealmE"]
pub unsafe extern "C-unwind" fn bind_to_context(this: *mut u8, realm: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = Guard::new(this.add(CO_REALM_MUTEX));
        let v: Vec3 = rd(this, CO_WRN);
        let mut p = v[0];
        while p != v[1] {
            if rd::<*mut u8>(p, WRN_KEY) == realm {
                wrn_bind_to_scheduler(p);
                return;
            }
            p = p.add(WRN_SIZE);
        }
        rc_terminate(c"Invalid Realm passed to bind_to_context()", 412);
    }
}

// ---------------------------------------------------------------------------
// The DB
// ---------------------------------------------------------------------------

crate::cxx::try_catch_with!(
    realm_rs_rc_catch_open_db,
    "_ZTIN5realm25FileFormatUpgradeRequiredE",
    "_ZTIN5realm28UnsupportedFileFormatVersionE"
);
crate::cxx::try_catch_with!(realm_rs_rc_catch_system_error, "_ZTISt12system_error");

#[allow(improper_ctypes)]
extern "C-unwind" {
    fn realm_rs_rc_catch_open_db(
        f: unsafe extern "C-unwind" fn(*mut u8),
        h: unsafe extern "C-unwind" fn(*mut u8, *mut u8),
        d: *mut u8,
    ) -> bool;
    fn realm_rs_rc_catch_system_error(
        f: unsafe extern "C-unwind" fn(*mut u8),
        h: unsafe extern "C-unwind" fn(*mut u8, *mut u8),
        d: *mut u8,
    ) -> bool;
}

/// `try { f(); } catch (T& e) { h(&e); }` through `frame`.
///
/// # Safety
/// `frame` is one of the catch frames declared above; `h` gets a pointer to
/// the caught exception, valid only while it runs.
unsafe fn try_catch_with<F: FnOnce(), H: FnOnce(*mut u8)>(
    frame: unsafe extern "C-unwind" fn(
        unsafe extern "C-unwind" fn(*mut u8),
        unsafe extern "C-unwind" fn(*mut u8, *mut u8),
        *mut u8,
    ) -> bool,
    f: F,
    h: H,
) -> bool {
    struct Data<F, H>(Option<F>, Option<H>);
    /// Runs the body closure.
    ///
    /// # Safety
    /// `d` points to this call's `Data`.
    unsafe extern "C-unwind" fn body<F: FnOnce(), H: FnOnce(*mut u8)>(d: *mut u8) {
        // SAFETY: the frame passes back the `Data` it was given.
        let d = unsafe { &mut *(d as *mut Data<F, H>) };
        (d.0.take().unwrap())()
    }
    /// Runs the handler closure.
    ///
    /// # Safety
    /// `d` points to this call's `Data`.
    unsafe extern "C-unwind" fn handler<F: FnOnce(), H: FnOnce(*mut u8)>(d: *mut u8, e: *mut u8) {
        // SAFETY: the frame passes back the `Data` it was given.
        let d = unsafe { &mut *(d as *mut Data<F, H>) };
        (d.1.take().unwrap())(e)
    }
    let mut d = Data(Some(f), Some(h));
    // SAFETY: `frame` calls `body`, then `handler` at most once, with `d`.
    unsafe { frame(body::<F, H>, handler::<F, H>, (&raw mut d).cast()) }
}

/// `std::unique_ptr<Replication>` local.
struct History(*mut u8);
impl Drop for History {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the guard is armed only while it owns what it releases.
            unsafe { vcall0(self.0, 8) }
        }
    }
}

/// `bool open_db()`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator7open_dbEv"]
pub unsafe extern "C-unwind" fn open_db(this: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !db(this).is_null() {
            return false;
        }
        let m = this.add(CO_CONFIG);
        let mode = rd::<u8>(m, C_MODE);
        let immutable = mode == MODE_IMMUTABLE;
        let server_synchronization_mode = !rd::<*mut u8>(m, C_SYNC).is_null() || rd::<u8>(m, C_FORCE_SYNC) != 0;
        let schema_mode_reset_file = mode == MODE_SOFT_RESET || mode == MODE_HARD_RESET;

        // 0: opened (go on), 1: opened from a buffer (return true),
        // 2: caught (reopened; return its result)
        let outcome = core::cell::Cell::new(0u8);
        let reopened = core::cell::Cell::new(false);
        try_catch_with(
            realm_rs_rc_catch_open_db,
            || {
                if immutable && !rd::<*mut u8>(m, C_REALM_DATA).is_null() {
                    let mut r: Sp = [null_mut(); 2];
                    db_create_buffer((&raw mut r).cast(), rd(m, C_REALM_DATA), rd(m, C_REALM_DATA + 8), 0);
                    sp_assign(this.add(CO_DB), r);
                    outcome.set(1);
                    return;
                }
                let mut history = History(null_mut());
                if server_synchronization_mode {
                    rc_terminate(c"Realm was not built with sync enabled", 467);
                } else if !immutable {
                    make_in_realm_history(&mut history.0);
                }

                crate::db::DbOptions::with_new(|options| {
                    let o: *mut u8 = (&raw mut *options).cast();
                    wr(o, crate::abi::layout::DBOptions_enable_async_writes, 1u8);
                    wr(o, crate::abi::layout::DBOptions_durability, rd::<u8>(m, C_IN_MEMORY) as u16);
                    wr(o, crate::abi::layout::DBOptions_is_immutable, immutable as u8);
                    sp_copy_assign(o.add(crate::abi::layout::DBOptions_logger), (*get_default_logger()).0);
                    if rd::<usize>(m, C_FIFO + 8) != 0 {
                        let mut dir = LocalString::with(|p| {
                            normalize_dir(p, m.add(C_FIFO));
                        });
                        string_move_assign(o.add(crate::abi::layout::DBOptions_temp_dir), dir.ptr());
                        dir.destroy();
                    }
                    wr(o, crate::abi::layout::DBOptions_encryption_key, rd::<*const u8>(m, C_ENC_KEY));
                    wr(
                        o,
                        crate::abi::layout::DBOptions_allow_file_format_upgrade,
                        (rd::<u8>(m, C_DISABLE_FORMAT_UPGRADE) == 0 && !schema_mode_reset_file) as u8,
                    );
                    wr(o, crate::abi::layout::DBOptions_clear_on_invalid_file, rd::<u8>(m, C_CLEAR_ON_INVALID));
                    let mut r: Sp = [null_mut(); 2];
                    if !history.0.is_null() {
                        wr(o, crate::abi::layout::DBOptions_backup_at_file_format_change, rd::<u8>(m, C_BACKUP));
                        let mut h = History(core::mem::replace(&mut history.0, null_mut()));
                        if rd::<usize>(m, C_PATH + 8) != 0 {
                            db_create_history_path((&raw mut r).cast(), &mut h.0, &*m.add(C_PATH).cast(), options);
                        } else {
                            db_create_history((&raw mut r).cast(), &mut h.0, options);
                        }
                        drop(h);
                    } else {
                        wr(o, crate::abi::layout::DBOptions_no_create, 1u8);
                        db_create((&raw mut r).cast(), &*m.add(C_PATH).cast(), options);
                    }
                    sp_assign(this.add(CO_DB), r);
                    drop(history);
                });
            },
            |_e| {
                if !schema_mode_reset_file {
                    cxa_rethrow();
                }
                file_remove(&*m.add(C_PATH).cast::<StdString>());
                reopened.set(open_db(this));
                outcome.set(2);
            },
        );
        match outcome.get() {
            1 => return true,
            2 => return reopened.get(),
            _ => {}
        }

        if !rd::<*mut u8>(m, C_COMPACT + F_MANAGER).is_null() {
            let mut free_space: usize = 0;
            let mut used_space: usize = 0;
            {
                let db = database(this);
                if let Some(tr) = db.try_start_write() {
                    transaction_commit(&tr);
                    (free_space, used_space) = db.space();
                }
            }
            if free_space > 0 {
                let mut total = free_space + used_space;
                let mut used = used_space;
                if rd::<*mut u8>(m, C_COMPACT + F_MANAGER).is_null() {
                    throw_bad_function_call();
                }
                let invoke: unsafe extern "C-unwind" fn(*const u8, *mut usize, *mut usize) -> bool =
                    core::mem::transmute(rd::<*const u8>(m, C_COMPACT + F_INVOKER));
                if invoke(m.add(C_COMPACT), &mut total, &mut used) {
                    db_compact(database(this), 0, null_mut(), 0);
                }
            }
        }

        init_external_helpers(this);
        true
    }
}

/// `void init_external_helpers()`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator21init_external_helpersEv"]
pub unsafe extern "C-unwind" fn init_external_helpers(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if rd::<*mut u8>(this, CO_NOTIFIER).is_null() && rd::<u8>(this, M_MODE) != MODE_IMMUTABLE && rd::<u8>(this, M_AUTO_NOTIFY) != 0 {
            try_catch_with(
                realm_rs_rc_catch_system_error,
                || {
                    let p = operator_new(16);
                    struct Free(*mut u8);
                    impl Drop for Free {
                        fn drop(&mut self) {
                            // SAFETY: the guard is armed only while it owns what it releases.
                            unsafe { operator_delete(self.0, 16) }
                        }
                    }
                    let free = Free(p);
                    ech_c1(p, this, this.add(CO_CONFIG));
                    core::mem::forget(free);
                    let old: *mut u8 = rd(this, CO_NOTIFIER);
                    wr(this, CO_NOTIFIER, p);
                    if !old.is_null() {
                        ech_d1(old);
                        operator_delete(old, 16);
                    }
                },
                |e| {
                    use crate::abi::layout as L;
                    let pe = PendingException::new(L::FileAccessError_SIZE);
                    let what: unsafe extern "C" fn(*const u8) -> *const core::ffi::c_char = core::mem::transmute(vslot(e, 0x10));
                    let w = core::ffi::CStr::from_ptr(what(e));
                    let mut msg = LocalString::format(c"Failed to create ExternalCommitHelper: %1", &[crate::db::p_bytes(w.to_bytes())]);
                    let path = string_bytes(this.add(M_PATH));
                    let code: i32 = rd(e, 0x10);
                    {
                        let m = msg.bytes();
                        crate::exceptions::file_access_error_c1(
                            pe.ptr(),
                            crate::error_codes::code::FileOperationFailed,
                            m.len(),
                            m.as_ptr(),
                            path.len(),
                            path.as_ptr(),
                            code,
                        );
                    }
                    msg.destroy();
                    /// The thrown exception's destructor.
                    ///
                    /// # Safety
                    /// `p` points to a constructed `FileAccessError`.
                    unsafe extern "C" fn d1(p: *mut u8) {
                        // SAFETY: the caller guarantees the exception.
                        unsafe { crate::exceptions::FileAccessError::d1(p) }
                    }
                    pe.throw(crate::exceptions::FileAccessError::TI.as_ptr().cast(), d1)
                },
            );
        }
        db_add_commit_listener(database(this), this);
    }
}

/// `void close()`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator5closeEv"]
pub unsafe extern "C-unwind" fn rc_close(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        db_close(database(this), 0);
        sp_reset(this.add(CO_DB));
    }
}

/// `void delete_and_reopen()`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator17delete_and_reopenEv"]
pub unsafe extern "C-unwind" fn delete_and_reopen(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = Guard::new(this.add(CO_REALM_MUTEX));
        rc_close(this);
        file_remove(&*this.add(M_PATH).cast::<StdString>());
        open_db(this);
    }
}

/// `TransactionRef begin_read(VersionID version = {}, bool frozen_transaction = false)`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<Transaction>`. `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator10begin_readENS_9VersionIDEb"]
pub unsafe extern "C-unwind" fn begin_read(ret: *mut Sp, this: *mut u8, version: u64, index: u64, frozen: u32) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if frozen as u8 != 0 {
            db_start_frozen(ret.cast(), database(this), VersionId { version, index }).cast()
        } else {
            db_start_read(ret.cast(), database(this), VersionId { version, index }).cast()
        }
    }
}

/// `bool compact()`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator7compactEv"]
pub unsafe extern "C-unwind" fn compact(this: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        db_compact(database(this), 0, null_mut(), 0)
    }
}

/// `void write_copy(std::string_view path, const char* key)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. `path` points to `path_len` readable bytes; `key` is null or 64 readable bytes.
#[export_name = "_ZN5realm5_impl16RealmCoordinator10write_copyESt17basic_string_viewIcSt11char_traitsIcEEPKc"]
pub unsafe extern "C-unwind" fn write_copy(this: *mut u8, path_len: usize, path: *const u8, key: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        db_write_copy(database(this), path_len, path, key)
    }
}

/// `void enable_wait_for_change()`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator22enable_wait_for_changeEv"]
pub unsafe extern "C-unwind" fn enable_wait_for_change(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        db_enable_wait_for_change(database(this))
    }
}

/// `bool wait_for_change(std::shared_ptr<Transaction> tr)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. `tr` points to a live `shared_ptr<Transaction>`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator15wait_for_changeESt10shared_ptrINS_11TransactionEE"]
pub unsafe extern "C-unwind" fn wait_for_change(this: *mut u8, tr: *mut Sp) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        db_wait_for_change(database(this), &*tr.cast())
    }
}

/// `void wait_for_change_release()`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator23wait_for_change_releaseEv"]
pub unsafe extern "C-unwind" fn wait_for_change_release(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        db_wait_for_change_release(database(this))
    }
}

/// `bool can_advance(Realm& realm)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. `realm` points to a live `Realm`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator11can_advanceERNS_5RealmE"]
pub unsafe extern "C-unwind" fn can_advance(this: *mut u8, realm: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let seen: u64 = rd(realm, R_SCHEMA_TV);
        seen != db_get_version_of_latest_snapshot(database(this))
    }
}

/// `void on_commit(DB::version_type)` (`DB::CommitListener`)
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator9on_commitEm"]
pub unsafe extern "C-unwind" fn on_commit(this: *mut u8, _version: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n: *mut u8 = rd(this, CO_NOTIFIER);
        if !n.is_null() {
            ech_notify_others(n);
        }
    }
}

/// `void wake_up_notifier_worker()`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator23wake_up_notifier_workerEv"]
pub unsafe extern "C-unwind" fn wake_up_notifier_worker(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n: *mut u8 = rd(this, CO_NOTIFIER);
        if !n.is_null() {
            ech_notify_others(n);
        }
    }
}

// ---------------------------------------------------------------------------
// The schema cache
// ---------------------------------------------------------------------------

/// `uint64_t get_schema_version() const noexcept`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`.
#[export_name = "_ZNK5realm5_impl16RealmCoordinator18get_schema_versionEv"]
pub unsafe extern "C-unwind" fn get_schema_version(this: *mut u8) -> u64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = Guard::new(this.add(CO_SCHEMA_MUTEX));
        rd(this, CO_SCHEMA_VERSION)
    }
}

/// `bool get_cached_schema(Schema& schema, uint64_t& schema_version, uint64_t& transaction) const noexcept`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. `schema` points to a live `Schema`; `schema_version` and `transaction` are writable.
#[export_name = "_ZNK5realm5_impl16RealmCoordinator17get_cached_schemaERNS_6SchemaERmS4_"]
pub unsafe extern "C-unwind" fn get_cached_schema(this: *mut u8, schema: *mut u8, schema_version: *mut u64, transaction: *mut u64) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = Guard::new(this.add(CO_SCHEMA_MUTEX));
        if rd::<u8>(this, CO_CACHED_ENGAGED) == 0 {
            return false;
        }
        schema_copy_assign(schema, this.add(CO_CACHED_SCHEMA));
        *schema_version = rd(this, CO_SCHEMA_VERSION);
        *transaction = rd(this, CO_TV_MAX);
        true
    }
}

/// `void cache_schema(Schema const& new_schema, uint64_t new_schema_version, uint64_t transaction_version)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. `new_schema` points to a live `Schema`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator12cache_schemaERKNS_6SchemaEmm"]
pub unsafe extern "C-unwind" fn cache_schema(this: *mut u8, new_schema: *const u8, new_schema_version: u64, transaction_version: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = Guard::new(this.add(CO_SCHEMA_MUTEX));
        if transaction_version < rd::<u64>(this, CO_TV_MAX) {
            return;
        }
        let empty = rd::<*mut u8>(new_schema, 0) == rd::<*mut u8>(new_schema, 8);
        if empty || new_schema_version == NOT_VERSIONED {
            return;
        }
        if rd::<u8>(this, CO_CACHED_ENGAGED) != 0 {
            schema_copy_assign(this.add(CO_CACHED_SCHEMA), new_schema);
        } else {
            schema_copy(this.add(CO_CACHED_SCHEMA), new_schema);
            wr(this, CO_CACHED_ENGAGED, 1u8);
        }
        wr(this, CO_SCHEMA_VERSION, new_schema_version);
        wr(this, CO_TV_MIN, transaction_version);
        wr(this, CO_TV_MAX, transaction_version);
    }
}

/// `void clear_schema_cache_and_set_schema_version(uint64_t new_schema_version)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator41clear_schema_cache_and_set_schema_versionEm"]
pub unsafe extern "C-unwind" fn clear_schema_cache_and_set_schema_version(this: *mut u8, new_schema_version: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = Guard::new(this.add(CO_SCHEMA_MUTEX));
        if rd::<u8>(this, CO_CACHED_ENGAGED) != 0 {
            wr(this, CO_CACHED_ENGAGED, 0u8);
            schema_dtor(this.add(CO_CACHED_SCHEMA));
        }
        wr(this, CO_SCHEMA_VERSION, new_schema_version);
    }
}

/// `void advance_schema_cache(uint64_t previous, uint64_t next)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator20advance_schema_cacheEmm"]
pub unsafe extern "C-unwind" fn advance_schema_cache(this: *mut u8, previous: u64, next: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = Guard::new(this.add(CO_SCHEMA_MUTEX));
        if rd::<u8>(this, CO_CACHED_ENGAGED) == 0 {
            return;
        }
        let min: u64 = rd(this, CO_TV_MIN);
        if next < min {
            return;
        }
        wr(this, CO_TV_MIN, previous.min(min));
        wr(this, CO_TV_MAX, next.max(rd::<u64>(this, CO_TV_MAX)));
    }
}

// ---------------------------------------------------------------------------
// Realm registration
// ---------------------------------------------------------------------------

/// `void unregister_realm(Realm* realm)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. `realm` points to a live `Realm`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator16unregister_realmEPNS_5RealmE"]
pub unsafe extern "C-unwind" fn unregister_realm(this: *mut u8, realm: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = Guard::new(this.add(CO_REALM_MUTEX));
        if rd::<u8>(this, M_AUTO_NOTIFY) == 0 {
            let _lock = Guard::new(this.add(CO_NOTIFIER_MUTEX));
            notify::clean_up_dead_notifiers(this);
        }
        // remove_if(expired || is_for_realm), then erase
        let v = this.add(CO_WRN);
        let r: Vec3 = rd(v, 0);
        let pred = |p: *const u8| weak_expired(p) || rd::<*mut u8>(p, WRN_KEY) == realm;
        let mut first = r[0];
        while first != r[1] && !pred(first) {
            first = first.add(WRN_SIZE);
        }
        if first != r[1] {
            let mut i = first.add(WRN_SIZE);
            while i != r[1] {
                if !pred(i) {
                    wrn_copy_assign(first, i);
                    first = first.add(WRN_SIZE);
                }
                i = i.add(WRN_SIZE);
            }
        }
        if first != r[1] {
            let mut p = first;
            while p != r[1] {
                wrn_d1(p);
                p = p.add(WRN_SIZE);
            }
            wr(v, 8, first);
        }
    }
}

/// `void async_request_write_mutex(Realm& realm)`
///
/// # Safety
///
/// `this` points to a live `RealmCoordinator`. `realm` points to a live `Realm`.
#[export_name = "_ZN5realm5_impl16RealmCoordinator25async_request_write_mutexERNS_5RealmE"]
pub unsafe extern "C-unwind" fn async_request_write_mutex(this: *mut u8, realm: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut tr = SharedPtr::null();
        transaction_ref(&mut tr.0, realm);
        let lambda = db_shared_from_this(realm.add(R_WEAK));
        let impl_ = operator_new(ARW_SIZE);
        wr(impl_, 0, (&raw const realm_rs_rc_arw_vtable).cast::<*const u8>().add(2));
        wr(impl_, 8, lambda.0);
        core::mem::forget(lambda);
        let mut when_acquired = UniqueFunction::from_raw(impl_.cast());
        db_async_request_write_mutex(database(this), &tr, &mut when_acquired);
        drop(when_acquired);
        drop(tr);
    }
}

/// The lambdas' `SpecificImpl`: vptr, then the captured `shared_ptr<Realm>`.
const ARW_SIZE: usize = 0x18;

/// # Safety
///
/// `p` points to an `async_request_write_mutex` lambda `SpecificImpl`. Its captured `shared_ptr` is not used again.
unsafe fn arw_release(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let cb: *mut u8 = rd(p, 16);
        if !cb.is_null() {
            sp_release(cb);
        }
    }
}

/// # Safety
///
/// `p` points to an `async_request_write_mutex` lambda `SpecificImpl`. It is not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_rc_arw_d1(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        arw_release(p)
    }
}
/// # Safety
///
/// `p` points to an `async_request_write_mutex` lambda `SpecificImpl`. It was allocated by `operator new` and is not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_rc_arw_d0(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        arw_release(p);
        operator_delete(p, ARW_SIZE);
    }
}
/// `auto& scheduler = *realm->scheduler(); scheduler.invoke([realm = std::move(realm)] { ... });`
///
/// # Safety
///
/// `p` points to an `async_request_write_mutex` lambda `SpecificImpl`. Its captured `Realm` is live.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_rc_arw_call(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let realm: *mut u8 = rd(p, 8);
        let scheduler = {
            let s = owned(sp_copy(realm.add(R_SCHED)));
            s.get()
        };
        let inner = operator_new(ARW_SIZE);
        wr(inner, 0, (&raw const realm_rs_rc_arw2_vtable).cast::<*const u8>().add(2));
        wr(inner, 8, sp_take(p.add(8)));
        sched_invoke(scheduler, inner);
    }
}
/// # Safety
///
/// `p` points to an `async_request_write_mutex` lambda `SpecificImpl`. It is not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_rc_arw2_d1(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        arw_release(p)
    }
}
/// # Safety
///
/// `p` points to an `async_request_write_mutex` lambda `SpecificImpl`. It was allocated by `operator new` and is not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_rc_arw2_d0(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        arw_release(p);
        operator_delete(p, ARW_SIZE);
    }
}
/// `Realm::Internal::run_writes(*realm);`
///
/// # Safety
///
/// `p` points to an `async_request_write_mutex` lambda `SpecificImpl`. Its captured `Realm` is live.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_rc_arw2_call(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        realm_run_writes(rd(p, 8))
    }
}

// Silence the unused-constant lint for the members only read by C++.
const _: usize = CO_RUNNING_MUTEX + CO_SKIP_VERSION + CN_REALM + CN_HAS_RUN + CN_HAVE_CALLBACKS + CN_RUN + BC_WILL_SEND + BC_DID_SEND;
