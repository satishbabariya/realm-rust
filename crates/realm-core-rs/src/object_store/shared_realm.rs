//! Port of `object-store/shared_realm.cpp`: `realm::Realm` (construction and
//! destruction, the read transaction, schema handling, synchronous and
//! asynchronous write transactions, notification delivery, `close`,
//! `delete_files`) and the anonymous `KeyPathResolver` behind
//! `create_key_path_array`.
//!
//! `Realm` is 0x2a8 bytes; the offsets below were taken with an
//! explicit-instantiation member-pointer probe against the oracle build:
//! `enable_shared_from_this` weak_ptr (0), `m_coordinator` (0x10),
//! `m_config` (0x20, a 0x148-byte `RealmConfig`), `m_frozen_version`
//! (0x168, `optional<VersionID>`), `m_scheduler` (0x180), `m_auto_refresh`
//! (0x190), `m_transaction` (0x198), `m_schema_version` (0x1a8), `m_schema`
//! (0x1b0), `m_new_schema` (0x1c8, `optional<Schema>`),
//! `m_schema_transaction_version` (0x1e8), `m_dynamic_schema` (0x1f0),
//! `m_is_sending_notifications` (0x1f8), `m_in_migration` (0x200),
//! `m_async_write_q` (0x208, a `deque<AsyncWriteDesc>`), `m_async_commit_q`
//! (0x258, a `vector<AsyncCommitDesc>`), `m_async_commit_handle` (0x270),
//! `m_is_running_async_writes` (0x278), `m_notify_only` (0x280),
//! `m_is_running_async_commit_completions` (0x288),
//! `m_async_commit_barrier_requested` (0x290), `m_async_exception_handler`
//! (0x298) and `m_binding_context` (0x2a0).
//!
//! `RealmCoordinator` is in `coordinator.rs` (with the notifier machinery in
//! `coordinator/notify.rs`); the `coord_*` declarations here link to it.
//! `RealmConfig`'s copy and move constructors, destructor and copy
//! assignment are defined in `config.rs`; its move assignment (in
//! `close()`) is inlined and mirrored here.
//!
//! The `catch` clauses that run code inside the handler (`throw;` in
//! `translate_schema_error`, `std::current_exception()` in the async paths,
//! the error code test in `delete_files`) go through the frames in
//! `shared_realm_catch.s`, which GCC 13 produced for
//! `try { f(d); return false; } catch (T& e) { h(d, &e); return true; }`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) mod config;
#[allow(unsafe_op_in_unsafe_fn, clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]
pub(crate) mod coordinator;
mod key_path;
pub(crate) use config::{realm_config_copy_c1, realm_config_d1};
pub(crate) use key_path::{create_key_path_array_key, kpa_destroy};
mod schema;
pub(crate) use schema::{rename_property, update_schema, StdFunction};
pub(crate) mod writes;

pub use crate::types::StringData;
use crate::cxx::{noexcept, operator_delete, operator_new, PendingException};
use crate::db::{db_shared_from_this, p_uint, sp_add_ref, sp_release, LocalString, Printable, SharedPtr};
use core::ptr::null_mut;
use crate::db::{db_get_number_of_versions, db_get_version_of_latest_snapshot};
use crate::file::file_exists;
use crate::object_store::class::class_ctor1 as class_ctor;
use crate::object_store::object_store::{
    get_schema_version as os_get_schema_version, is_empty as os_is_empty,
    schema_from_group as os_schema_from_group,
    verify_valid_external_changes as os_verify_valid_external_changes,
};
use crate::object_store::scheduler::scheduler_make_default;
use crate::object_store::schema::{
    schema_c1 as schema_ctor, schema_compare, schema_copy_assign, schema_copy_c1 as schema_copy,
    schema_copy_keys_from, schema_d1 as schema_dtor, schema_eq, schema_find_key, schema_move_assign,
    schema_move_c1 as schema_move,
};
use crate::object_store::shared_realm::config::{
    realm_config_copy_c1 as realm_config_copy, realm_config_d1 as realm_config_dtor,
    realm_config_move_c1 as realm_config_move,
};
use crate::object_store::shared_realm::coordinator::{
    advance_schema_cache as coord_advance_schema_cache,
    async_request_write_mutex as coord_async_request_write_mutex, begin_read as coord_begin_read,
    bind_to_context as coord_bind_to_context, cache_schema as coord_cache_schema,
    can_advance as coord_can_advance,
    clear_schema_cache_and_set_schema_version as coord_clear_schema_cache_and_set_schema_version,
    compact as coord_compact, delete_and_reopen as coord_delete_and_reopen,
    enable_wait_for_change as coord_enable_wait_for_change, freeze_realm as coord_freeze_realm,
    get_cached_realm as coord_get_cached_realm, get_cached_schema as coord_get_cached_schema,
    get_schema_version as coord_get_schema_version, unregister_realm as coord_unregister_realm,
    wait_for_change as coord_wait_for_change,
    wait_for_change_release as coord_wait_for_change_release, write_copy as coord_write_copy,
};
use crate::transaction::{
    close as transaction_close, get_commit_size as transaction_get_commit_size,
    prepare_for_close as transaction_prepare_for_close,
};
use crate::object_store::shared_realm::coordinator::notify::{
    advance_to_latest as coord_advance_to_latest, advance_to_ready as coord_advance_to_ready,
    commit_write as coord_commit_write, process_available_async as coord_process_available_async,
    promote_to_write as coord_promote_to_write,
};
use crate::db::open::db_needs_file_format_upgrade;
use crate::group::write_to_mem as group_write_to_mem;
use crate::object_store::object_store::rename_property as os_rename_property;
use crate::object_store::shared_realm::coordinator::{
    get_coordinator as coord_get_coordinator, get_realm as coord_get_realm,
};

core::arch::global_asm!(include_str!("shared_realm_catch.s"), options(att_syntax));

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

const R_WEAK: usize = 0x00;
pub(crate) const R_COORD: usize = 0x10;
const R_CONFIG: usize = 0x20;
const R_FROZEN: usize = 0x168;
const R_FROZEN_ENGAGED: usize = 0x178;
const R_SCHED: usize = 0x180;
const R_AUTO_REFRESH: usize = 0x190;
pub(crate) const R_TR: usize = 0x198;
pub(crate) const R_SCHEMA_VERSION: usize = 0x1a8;
pub(crate) const R_SCHEMA: usize = 0x1b0;
const R_NEW_SCHEMA: usize = 0x1c8;
const R_NEW_SCHEMA_ENGAGED: usize = 0x1e0;
const R_SCHEMA_TV: usize = 0x1e8;
const R_DYNAMIC: usize = 0x1f0;
const R_SENDING: usize = 0x1f8;
const R_IN_MIGRATION: usize = 0x200;
const R_WQ: usize = 0x208;
const R_CQ: usize = 0x258;
const R_HANDLE: usize = 0x270;
const R_RUNNING_WRITES: usize = 0x278;
const R_NOTIFY_ONLY: usize = 0x280;
const R_RUNNING_COMPLETIONS: usize = 0x288;
const R_BARRIER: usize = 0x290;
const R_EXC_HANDLER: usize = 0x298;
pub(crate) const R_BINDING: usize = 0x2a0;
const REALM_SIZE: usize = 0x2a8;
const _: () = assert!(R_BINDING + 8 == REALM_SIZE && R_CONFIG + CONFIG_SIZE == R_FROZEN);

/// `RealmConfig` member offsets.
pub(crate) const C_PATH: usize = 0x00;
pub(crate) const C_REALM_DATA: usize = 0x20;
pub(crate) const C_ENC_KEY: usize = 0x30;
pub(crate) const C_FIFO: usize = 0x48;
pub(crate) const C_IN_MEMORY: usize = 0x68;
pub(crate) const C_MODE: usize = 0x69;
pub(crate) const C_SUBSET: usize = 0x6a;
pub(crate) const C_SCHEMA: usize = 0x70;
pub(crate) const C_SCHEMA_ENGAGED: usize = 0x88;
pub(crate) const C_SCHEMA_VERSION: usize = 0x90;
pub(crate) const C_MIGRATION: usize = 0x98;
pub(crate) const C_INIT: usize = 0xb8;
pub(crate) const C_COMPACT: usize = 0xd8;
pub(crate) const C_CACHE: usize = 0xf8;
pub(crate) const C_SCHED: usize = 0x100;
pub(crate) const C_SYNC: usize = 0x110;
pub(crate) const C_FORCE_SYNC: usize = 0x120;
pub(crate) const C_AUDIT: usize = 0x128;
pub(crate) const C_MAX_VERSIONS: usize = 0x138;
pub(crate) const C_BACKUP: usize = 0x140;
pub(crate) const C_AUTO_NOTIFY: usize = 0x142;
pub(crate) const CONFIG_SIZE: usize = 0x148;

const R_MODE: usize = R_CONFIG + C_MODE;
const R_SUBSET: usize = R_CONFIG + C_SUBSET;

/// `SchemaMode`
const MODE_AUTOMATIC: u8 = 0;
const MODE_IMMUTABLE: u8 = 1;
const MODE_READ_ONLY: u8 = 2;
const MODE_SOFT_RESET: u8 = 3;
const MODE_HARD_RESET: u8 = 4;
const MODE_ADDITIVE_DISCOVERED: u8 = 5;
const MODE_ADDITIVE_EXPLICIT: u8 = 6;
const MODE_MANUAL: u8 = 7;

/// `ObjectStore::NotVersioned`
const NOT_VERSIONED: u64 = u64::MAX;

/// `Schema` is a `std::vector<ObjectSchema>`; `ObjectSchema` is 0x98 bytes.
const SCHEMA_SIZE: usize = 0x18;
const OBJECT_SCHEMA_SIZE: usize = 0x98;

/// `Transaction`: the read lock's version and reader index, the transact
/// stage, and `Group::m_schema_change_handler`.
const T_VERSION: usize = 0x220;
const T_INDEX: usize = 0x228;
const T_STAGE: usize = 0x2f4;
const T_DB: usize = 0x200;
const T_SCHEMA_HANDLER: usize = 0x1c8;
const STAGE_WRITING: i32 = 2;
const _: () = assert!(
    T_VERSION == crate::abi::layout::Transaction_read_lock_version
        && T_STAGE == crate::abi::layout::Transaction_m_transact_stage
        && T_DB == crate::abi::layout::Transaction_db
        && T_SCHEMA_HANDLER == crate::abi::layout::Group_m_schema_change_handler
);

/// `RealmCoordinator::m_db` and `m_audit_context`.
const CO_DB: usize = 0x160;
const CO_AUDIT: usize = 0x2c8;

/// `BindingContext` vtable slots (byte offsets from the address point).
const BC_D0: usize = 0x08;
const BC_BEFORE_NOTIFY: usize = 0x20;
const BC_CHANGES_AVAILABLE: usize = 0x28;
const BC_DID_CHANGE: usize = 0x40;
const BC_SCHEMA_DID_CHANGE: usize = 0x48;
/// `util::Scheduler` vtable slots.
const SCHED_INVOKE: usize = 0x10;
const SCHED_IS_ON_THREAD: usize = 0x18;
const SCHED_CAN_INVOKE: usize = 0x28;
/// `AuditInterface` vtable slots.
const AUDIT_PREPARE_FOR_WRITE: usize = 0x20;
const AUDIT_RECORD_WRITE: usize = 0x28;
/// `UniqueFunction::Impl` vtable slots: deleting destructor, `call`.
const UF_D0: usize = 0x08;
const UF_CALL: usize = 0x10;

type Sp = [*mut u8; 2];

const _: () = assert!(core::mem::size_of::<StringData>() == 16);

/// `VersionID` returned in `rax:rdx`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VersionId {
    pub(crate) version: u64,
    pub(crate) index: u64,
}
const _: () = assert!(core::mem::size_of::<VersionId>() == 16);

/// `std::optional<VersionID>` passed in memory.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptVersionId {
    pub(crate) version: u64,
    pub(crate) index: u64,
    pub(crate) engaged: u64,
}
const _: () = assert!(core::mem::size_of::<OptVersionId>() == 24);

/// `std::optional<DB::version_type>` returned in `rax:rdx`.
#[repr(C)]
pub struct OptVersion {
    pub(crate) value: u64,
    pub(crate) engaged: u64,
}
const _: () = assert!(core::mem::size_of::<OptVersion>() == 16);

/// A `RealmConfig` temporary.
#[repr(C, align(16))]
struct ConfigBuf([u64; CONFIG_SIZE / 8]);
const _: () = assert!(core::mem::size_of::<ConfigBuf>() == CONFIG_SIZE + 8);

/// A `Schema` temporary.
#[repr(C)]
struct SchemaBuf([u64; SCHEMA_SIZE / 8]);
impl SchemaBuf {
    fn uninit() -> Self {
        SchemaBuf([0; SCHEMA_SIZE / 8])
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}

/// A `std::vector<SchemaChange>` temporary (freed with `operator delete`;
/// `SchemaChange` is trivially destructible).
#[repr(C)]
struct ChangesBuf([*mut u8; 3]);
impl ChangesBuf {
    fn new() -> Self {
        ChangesBuf([null_mut(); 3])
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    /// # Safety
    ///
    /// `self` holds null or a buffer from `operator_new`; it is freed once.
    unsafe fn free(&mut self) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            if !self.0[0].is_null() {
                operator_delete(self.0[0], self.0[2] as usize - self.0[0] as usize);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Foreign functions
// ---------------------------------------------------------------------------

#[allow(improper_ctypes, clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm19ThreadSafeReference7resolveISt10shared_ptrINS_5RealmEEEET_RKS4_"]
    fn tsr_resolve_realm(ret: *mut Sp, this: *mut u8, realm: *const Sp) -> *mut Sp;

    #[link_name = "__cxa_rethrow"]
    fn cxa_rethrow() -> !;
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// # Safety
///
/// `p + off` is in bounds of the object `p` points to.
#[inline(always)]
unsafe fn at<T>(p: *const u8, off: usize) -> *mut T {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        p.add(off) as *mut T
    }
}
/// # Safety
///
/// `p` points to a live object with a `T` at byte offset `off`.
#[inline(always)]
unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *at::<T>(p, off)
    }
}
/// # Safety
///
/// `p` points to a live object with a writable `T` at byte offset `off`.
#[inline(always)]
unsafe fn wr<T>(p: *mut u8, off: usize, v: T) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *at::<T>(p, off) = v
    }
}
/// # Safety
///
/// `obj` points to a live polymorphic object whose vtable has a slot at byte offset `off`.
#[inline(always)]
unsafe fn vslot(obj: *const u8, off: usize) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *((*(obj as *const *const u8)).add(off) as *const *const u8)
    }
}

/// # Safety
///
/// `r` points to a live `Realm`.
#[inline(always)]
unsafe fn tr(r: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(r, R_TR)
    }
}
/// # Safety
///
/// `r` points to a live `Realm`.
#[inline(always)]
unsafe fn coord(r: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(r, R_COORD)
    }
}
/// # Safety
///
/// `r` points to a live `Realm`.
#[inline(always)]
unsafe fn mode(r: *const u8) -> u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(r, R_MODE)
    }
}
/// # Safety
///
/// `r` points to a live `Realm`.
#[inline(always)]
unsafe fn subset(r: *const u8) -> u32 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd::<u8>(r, R_SUBSET) as u32
    }
}
/// # Safety
///
/// `r` points to a live `Realm`.
#[inline(always)]
unsafe fn immutable(r: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        mode(r) == MODE_IMMUTABLE
    }
}
/// `bool is_closed() const { return !m_transaction && !m_coordinator; }`
///
/// # Safety
///
/// `r` points to a live `Realm`.
#[inline(always)]
pub(crate) unsafe fn is_closed(r: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        tr(r).is_null() && coord(r).is_null()
    }
}
/// # Safety
///
/// `r` points to a live `Realm`.
#[inline(always)]
unsafe fn frozen(r: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd::<u8>(r, R_FROZEN_ENGAGED) != 0
    }
}
/// # Safety
///
/// `r` points to a live `Realm`.
#[inline(always)]
unsafe fn schema(r: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        at(r, R_SCHEMA)
    }
}
/// # Safety
///
/// `r` points to a live `Realm`.
#[inline(always)]
unsafe fn new_schema_engaged(r: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd::<u8>(r, R_NEW_SCHEMA_ENGAGED) != 0
    }
}
/// `transaction().get_version_of_current_transaction().version`
///
/// # Safety
///
/// `t` points to a live `Transaction`.
#[inline(always)]
unsafe fn tr_version(t: *const u8) -> u64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(t, T_VERSION)
    }
}
/// # Safety
///
/// `t` points to a live `Transaction`.
#[inline(always)]
unsafe fn tr_version_id(t: *const u8) -> VersionId {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        VersionId { version: rd(t, T_VERSION), index: rd(t, T_INDEX) }
    }
}
/// # Safety
///
/// `t` points to a live `Transaction`.
#[inline(always)]
unsafe fn tr_stage(t: *const u8) -> i32 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(t, T_STAGE)
    }
}
/// # Safety
///
/// `s` points to a live `util::Scheduler`.
#[inline(always)]
unsafe fn sched_on_thread(s: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8) -> bool = core::mem::transmute(vslot(s, SCHED_IS_ON_THREAD));
        f(s)
    }
}
/// # Safety
///
/// `s` points to a live `util::Scheduler`.
#[inline(always)]
unsafe fn sched_can_invoke(s: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8) -> bool = core::mem::transmute(vslot(s, SCHED_CAN_INVOKE));
        f(s)
    }
}
/// `m_scheduler->invoke(std::move(uf))`, then `~UniqueFunction`.
///
/// # Safety
///
/// `s` points to a live `util::Scheduler`. `impl_` is null or a `UniqueFunction` callable it takes over.
unsafe fn sched_invoke(s: *mut u8, impl_: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        struct Uf(*mut u8);
        impl Drop for Uf {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { uf_delete(self.0) }
            }
        }
        let mut uf = Uf(impl_);
        let f: unsafe extern "C-unwind" fn(*mut u8, *mut *mut u8) = core::mem::transmute(vslot(s, SCHED_INVOKE));
        f(s, &mut uf.0);
    }
}
/// `~UniqueFunction()`: the callable's deleting destructor.
///
/// # Safety
///
/// `impl_` is null or a `UniqueFunction` callable, not used again.
#[inline]
unsafe fn uf_delete(impl_: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !impl_.is_null() {
            let d0: unsafe extern "C" fn(*mut u8) = core::mem::transmute(vslot(impl_, UF_D0));
            d0(impl_);
        }
    }
}

/// `shared_ptr` field copy (`[ptr, ctrl]` with the count bumped).
///
/// # Safety
///
/// `p` points to a live `shared_ptr`.
#[inline]
unsafe fn sp_copy(p: *const u8) -> Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s: Sp = rd(p, 0);
        if !s[1].is_null() {
            sp_add_ref(s[1]);
        }
        s
    }
}
/// `field = std::move(value)` for a `shared_ptr` member: the new value is
/// stored, then the old owner released.
///
/// # Safety
///
/// `field` points to a live `shared_ptr`; `value` is an owned `[ptr, ctrl]` it takes over.
#[inline]
unsafe fn sp_assign(field: *mut u8, value: Sp) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let old: Sp = rd(field, 0);
        wr(field, 0, value);
        if !old[1].is_null() {
            sp_release(old[1]);
        }
    }
}
/// `field = nullptr`
///
/// # Safety
///
/// `field` points to a live `shared_ptr`.
#[inline]
unsafe fn sp_reset(field: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_assign(field, [null_mut(); 2])
    }
}
/// A local `shared_ptr` taken over from a returned `[ptr, ctrl]`.
#[inline]
fn owned(s: Sp) -> SharedPtr {
    SharedPtr(s)
}

/// `m_binding_context` virtual call with no arguments.
///
/// # Safety
///
/// `r` points to a live `Realm`. Its binding context is set and has a no-argument virtual at byte offset `slot`.
unsafe fn binding_call(r: *mut u8, slot: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let b: *mut u8 = rd(r, R_BINDING);
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vslot(b, slot));
        f(b)
    }
}

/// The `Schema` temporaries `Realm` builds: destroyed on scope exit.
struct LocalSchema(SchemaBuf, bool);
impl LocalSchema {
    fn uninit() -> Self {
        LocalSchema(SchemaBuf::uninit(), false)
    }
    /// The schema built by `f` into this storage.
    ///
    /// # Safety
    ///
    /// `f` constructs a `Schema` in the storage it is given.
    unsafe fn build(&mut self, f: impl FnOnce(*mut u8)) -> *mut u8 {
        let p = self.0.ptr();
        f(p);
        // The drop destroys it from here on (hence the contract).
        self.1 = true;
        p
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.ptr()
    }
}
impl Drop for LocalSchema {
    fn drop(&mut self) {
        if self.1 {
            // SAFETY: the flag is set only after `build` constructed a `Schema` here.
            unsafe { schema_dtor(self.0.ptr()) }
        }
    }
}

/// A `std::vector<SchemaChange>` local, freed on scope exit.
struct LocalChanges(ChangesBuf);
impl LocalChanges {
    fn new() -> Self {
        LocalChanges(ChangesBuf::new())
    }
}
impl Drop for LocalChanges {
    fn drop(&mut self) {
        // SAFETY: the buffer is null or from `operator_new`, freed only here.
        unsafe { self.0.free() }
    }
}

/// `std::string` view of a member.
///
/// # Safety
///
/// `s` points to a live `std::string`, readable for `'a`.
#[inline]
unsafe fn string_bytes<'a>(s: *const u8) -> &'a [u8] {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::slice::from_raw_parts(rd::<*const u8>(s, 0), rd::<usize>(s, 8))
    }
}

/// `throw T(util::format(fmt, args...))` for a `LogicError`-derived `T`
/// whose constructor is `LogicError(code, msg)` (or `InvalidArgument(code,
/// msg)` when `ia`).
///
/// # Safety
///
/// `vtable`, `ti` and `d1` are the vtable, typeinfo and destructor of a `LogicError` subclass (an `InvalidArgument` one when `ia`) with no members of its own.
#[cold]
unsafe fn throw_formatted(
    code: i32,
    fmt: &core::ffi::CStr,
    args: &[Printable],
    vtable: *const u8,
    ti: *const u8,
    d1: unsafe extern "C" fn(*mut u8),
    ia: bool,
) -> ! {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let pe = PendingException::new(crate::abi::layout::Exception_SIZE);
        let mut msg = LocalString::format(fmt, args);
        let e = pe.ptr();
        {
            let m = msg.bytes();
            if ia {
                crate::exceptions::invalid_argument_c1(e, code, m.len(), m.as_ptr());
            } else {
                crate::exceptions::logic_error_c1(e, code, m.len(), m.as_ptr());
            }
        }
        msg.destroy();
        *(e as *mut *const u8) = vtable.wrapping_add(16);
        pe.throw(ti, d1)
    }
}

/// `throw WrongTransactionState(util::format(fmt, args...))`
#[cold]
fn throw_wrong_transaction_state_fmt(fmt: &core::ffi::CStr, args: &[Printable]) -> ! {
    use crate::exceptions::WrongTransactionState as T;
    /// The thrown exception's destructor.
    ///
    /// # Safety
    /// `p` points to a constructed `WrongTransactionState`.
    unsafe extern "C" fn d1(p: *mut u8) {
        // SAFETY: the caller guarantees the exception.
        unsafe { T::d1(p) }
    }
    // SAFETY: the vtable, typeinfo and destructor are `WrongTransactionState`'s.
    unsafe {
        throw_formatted(
            crate::error_codes::code::WrongTransactionState,
            fmt,
            args,
            T::VTABLE.as_ptr().cast(),
            T::TI.as_ptr().cast(),
            d1,
            false,
        )
    }
}

/// `throw LogicError(code, util::format(fmt, args...))`
#[cold]
fn throw_logic_error_fmt(code: i32, fmt: &core::ffi::CStr, args: &[Printable]) -> ! {
    use crate::exceptions::LogicError as T;
    /// The thrown exception's destructor.
    ///
    /// # Safety
    /// `p` points to a constructed `LogicError`.
    unsafe extern "C" fn d1(p: *mut u8) {
        // SAFETY: the caller guarantees the exception.
        unsafe { T::d1(p) }
    }
    // SAFETY: the vtable, typeinfo and destructor are `LogicError`'s.
    unsafe { throw_formatted(code, fmt, args, T::VTABLE.as_ptr().cast(), T::TI.as_ptr().cast(), d1, false) }
}

/// `throw InvalidArgument(util::format(fmt, args...))`
#[cold]
fn throw_invalid_argument_fmt(fmt: &core::ffi::CStr, args: &[Printable]) -> ! {
    crate::obj::throw_invalid_argument_fmt(crate::error_codes::code::InvalidArgument, fmt, args)
}

/// `throw WrongTransactionState(msg)`
#[cold]
fn throw_wts(msg: &[u8]) -> ! {
    // SAFETY: `msg` is a readable slice; nothing else is read.
    unsafe { crate::db::throw_wrong_transaction_state(msg) }
}

/// `Printable(StringData)`
///
/// # Safety
///
/// `s` is null with size 0, or a readable byte range.
#[inline]
unsafe fn p_sd(s: StringData) -> Printable {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::db::p_bytes(core::slice::from_raw_parts(s.data, s.size))
    }
}

// --- catch clauses ------------------------------------------------------------

type CatchFn = unsafe extern "C-unwind" fn(
    unsafe extern "C-unwind" fn(*mut u8),
    unsafe extern "C-unwind" fn(*mut u8, *const u8),
    *mut u8,
) -> bool;

#[allow(improper_ctypes)]
extern "C-unwind" {
    fn realm_rs_catch_unsupported_schema_change(
        f: unsafe extern "C-unwind" fn(*mut u8),
        h: unsafe extern "C-unwind" fn(*mut u8, *const u8),
        d: *mut u8,
    ) -> bool;
    fn realm_rs_catch_std_exception(
        f: unsafe extern "C-unwind" fn(*mut u8),
        h: unsafe extern "C-unwind" fn(*mut u8, *const u8),
        d: *mut u8,
    ) -> bool;
    fn realm_rs_catch_file_access_error(
        f: unsafe extern "C-unwind" fn(*mut u8),
        h: unsafe extern "C-unwind" fn(*mut u8, *const u8),
        d: *mut u8,
    ) -> bool;
    fn realm_rs_catch_all_with(
        f: unsafe extern "C-unwind" fn(*mut u8),
        h: unsafe extern "C-unwind" fn(*mut u8, *const u8),
        d: *mut u8,
    ) -> bool;
}

/// `try { f(); } catch (T& e) { h(&e); }` through one of the frames above;
/// `h` runs inside the handler, so it may `throw;`. Returns whether the
/// handler ran.
///
/// # Safety
/// `frame` is one of the catch frames declared above; `h` gets a pointer to
/// the caught exception, valid only while it runs.
unsafe fn try_catch<F: FnOnce(), H: FnOnce(*const u8)>(frame: CatchFn, f: F, h: H) -> bool {
    struct Data<F, H>(Option<F>, Option<H>);
    /// Runs the body closure.
    ///
    /// # Safety
    /// `d` points to this call's `Data`.
    unsafe extern "C-unwind" fn body<F: FnOnce(), H: FnOnce(*const u8)>(d: *mut u8) {
        // SAFETY: the frame passes back the `Data` it was given.
        let d = unsafe { &mut *(d as *mut Data<F, H>) };
        (d.0.take().unwrap())()
    }
    /// Runs the handler closure.
    ///
    /// # Safety
    /// `d` points to this call's `Data`.
    unsafe extern "C-unwind" fn handler<F: FnOnce(), H: FnOnce(*const u8)>(d: *mut u8, e: *const u8) {
        // SAFETY: the frame passes back the `Data` it was given.
        let d = unsafe { &mut *(d as *mut Data<F, H>) };
        (d.1.take().unwrap())(e)
    }
    let mut d = Data(Some(f), Some(h));
    // SAFETY: `frame` calls `body`, then `handler` at most once, with `d`.
    unsafe { frame(body::<F, H>, handler::<F, H>, (&raw mut d).cast()) }
}

/// `try { f(); } catch (UnsupportedSchemaChange& e) { h(&e); }`
///
/// # Safety
/// `h` treats its pointer as the caught exception, valid only while it runs.
unsafe fn catch_unsupported_schema_change<F: FnOnce(), H: FnOnce(*const u8)>(f: F, h: H) -> bool {
    // SAFETY: a frame declared above; the caller guarantees `h`.
    unsafe { try_catch(realm_rs_catch_unsupported_schema_change, f, h) }
}
/// `try { f(); } catch (std::exception& e) { h(&e); }`
///
/// # Safety
/// `h` treats its pointer as the caught exception, valid only while it runs.
pub(crate) unsafe fn catch_std_exception<F: FnOnce(), H: FnOnce(*const u8)>(f: F, h: H) -> bool {
    // SAFETY: a frame declared above; the caller guarantees `h`.
    unsafe { try_catch(realm_rs_catch_std_exception, f, h) }
}
/// `try { f(); } catch (FileAccessError& e) { h(&e); }`
///
/// # Safety
/// `h` treats its pointer as the caught exception, valid only while it runs.
unsafe fn catch_file_access_error<F: FnOnce(), H: FnOnce(*const u8)>(f: F, h: H) -> bool {
    // SAFETY: a frame declared above; the caller guarantees `h`.
    unsafe { try_catch(realm_rs_catch_file_access_error, f, h) }
}
/// `try { f(); } catch (...) { h(e); }`
///
/// # Safety
/// `h` treats its pointer as the caught exception, valid only while it runs.
unsafe fn catch_all<F: FnOnce(), H: FnOnce(*const u8)>(f: F, h: H) -> bool {
    // SAFETY: a frame declared above; the caller guarantees `h`.
    unsafe { try_catch(realm_rs_catch_all_with, f, h) }
}

/// `class CountGuard`: `++count` now, `--count` on scope exit.
struct CountGuard(*mut usize);
impl CountGuard {
    /// # Safety
    ///
    /// `count` points to a live counter that outlives the guard.
    unsafe fn new(count: *mut usize) -> Self {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            *count += 1;
            CountGuard(count)
        }
    }
}
impl Drop for CountGuard {
    fn drop(&mut self) {
        // SAFETY: `new`'s contract: the counter outlives the guard.
        unsafe { *self.0 -= 1 }
    }
}

/// A closure run on scope exit (`util::make_scope_exit`).
struct OnExit<F: FnMut()>(F);
impl<F: FnMut()> Drop for OnExit<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}

// ---------------------------------------------------------------------------
// RealmConfig
// ---------------------------------------------------------------------------

/// `bool RealmConfig::needs_file_format_upgrade() const`
///
/// # Safety
///
/// `this` points to a live `RealmConfig`.
#[export_name = "_ZNK5realm11RealmConfig25needs_file_format_upgradeEv"]
pub unsafe extern "C-unwind" fn realm_config_needs_file_format_upgrade(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let key: [*const u8; 3] = rd(this, C_ENC_KEY);
        db_needs_file_format_upgrade(this.add(C_PATH), key[0], key[1] as usize - key[0] as usize)
    }
}

/// `m_config = {}` (the inlined `RealmConfig` move assignment from a
/// default-constructed temporary), followed by the temporary's destructor.
///
/// # Safety
///
/// `r` points to a live `Realm`.
unsafe fn reset_config(r: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let c = at::<u8>(r, R_CONFIG);
        let mut tmp = ConfigBuf([0; CONFIG_SIZE / 8]);
        let t: *mut u8 = tmp.0.as_mut_ptr().cast();
        // The default-constructed temporary: empty local strings, no schema,
        // `schema_version = -1`, `max_number_of_active_versions = -1`,
        // `backup_at_file_format_change` and `automatic_change_notifications`
        // set.
        wr(t, C_PATH, t.add(C_PATH + 0x10));
        wr(t, C_FIFO, t.add(C_FIFO + 0x10));
        wr(t, C_SCHEMA_VERSION, u64::MAX);
        wr(t, C_MAX_VERSIONS, u64::MAX);
        wr(t, C_BACKUP, 0x10001u32);

        // path: the temporary's string is local and empty, so the old buffer is
        // kept and emptied.
        wr(c, C_PATH + 8, 0usize);
        *rd::<*mut u8>(c, C_PATH) = 0;
        // realm_data (copied) and encryption_key (moved; the old buffer freed).
        let old_key: [*mut u8; 3] = rd(c, C_ENC_KEY);
        wr(c, C_REALM_DATA, rd::<[u64; 2]>(t, C_REALM_DATA));
        wr(c, C_ENC_KEY, rd::<[*mut u8; 3]>(t, C_ENC_KEY));
        if !old_key[0].is_null() {
            operator_delete(old_key[0], old_key[2] as usize - old_key[0] as usize);
        }
        // fifo_files_fallback_path: as for path.
        wr(c, C_FIFO + 8, 0usize);
        *rd::<*mut u8>(c, C_FIFO) = 0;
        // in_memory, schema_mode, schema_subset_mode
        wr(c, C_IN_MEMORY, rd::<u16>(t, C_IN_MEMORY));
        wr(c, C_SUBSET, rd::<u8>(t, C_SUBSET));
        // schema: reset if engaged.
        if rd::<u8>(c, C_SCHEMA_ENGAGED) != 0 {
            wr(c, C_SCHEMA_ENGAGED, 0u8);
            schema_dtor(c.add(C_SCHEMA));
        }
        wr(c, C_SCHEMA_VERSION, rd::<u64>(t, C_SCHEMA_VERSION));
        // The three std::functions: the old target is moved out and destroyed.
        for off in [C_MIGRATION, C_INIT, C_COMPACT] {
            let old: [*mut u8; 4] = rd(c, off);
            wr(c, off, [null_mut::<u8>(); 4]);
            if !old[2].is_null() {
                let mut tmp_fn = [old[0], old[1], null_mut(), null_mut()];
                let p: *mut u8 = tmp_fn.as_mut_ptr().cast();
                let mgr: unsafe extern "C-unwind" fn(*mut u8, *const u8, i32) -> bool = core::mem::transmute(old[2]);
                mgr(p, p, 3);
            }
        }
        // cache, disable_format_upgrade
        wr(c, C_CACHE, rd::<u16>(t, C_CACHE));
        sp_reset(c.add(C_SCHED));
        sp_reset(c.add(C_SYNC));
        wr(c, C_FORCE_SYNC, rd::<u8>(t, C_FORCE_SYNC));
        sp_reset(c.add(C_AUDIT));
        wr(c, C_MAX_VERSIONS, rd::<u64>(t, C_MAX_VERSIONS));
        wr(c, C_BACKUP, rd::<u32>(t, C_BACKUP));
        realm_config_dtor(t);
    }
}

// ---------------------------------------------------------------------------
// Construction and destruction
// ---------------------------------------------------------------------------

/// `Realm(Config config, util::Optional<VersionID> version,
/// std::shared_ptr<_impl::RealmCoordinator> coordinator, Private)`
///
/// # Safety
///
/// `this` is storage for a `Realm`; `config` points to a live `RealmConfig` it moves from; `coordinator` points to a live `shared_ptr<RealmCoordinator>` it takes.
#[export_name = "_ZN5realm5RealmC2ENS_11RealmConfigESt8optionalINS_9VersionIDEESt10shared_ptrINS_5_impl16RealmCoordinatorEENS0_7PrivateE"]
pub unsafe extern "C-unwind" fn realm_c2(this: *mut u8, config: *mut u8, version: OptVersionId, coordinator: *mut Sp) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // enable_shared_from_this, m_coordinator
        wr(this, R_WEAK, [0u64; 2]);
        wr(this, R_COORD, [0u64; 2]);
        realm_config_move(this.add(R_CONFIG), config);
        wr(this, R_FROZEN, version);
        // m_scheduler(m_config.scheduler)
        wr(this, R_SCHED, sp_copy(this.add(R_CONFIG + C_SCHED)));
        wr(this, R_AUTO_REFRESH, 1u8);
        wr(this, R_TR, [0u64; 2]);
        schema_ctor(this.add(R_SCHEMA));
        wr(this, R_NEW_SCHEMA_ENGAGED, 0u8);
        wr(this, R_SCHEMA_TV, u64::MAX);
        wr(this, R_DYNAMIC, 1u8);
        wr(this, R_SENDING, 0usize);
        wr(this, R_IN_MIGRATION, 0u8);
        {
            // If the queue's allocation throws, unwind the members built before it.
            struct Early(*mut u8);
            impl Drop for Early {
                fn drop(&mut self) {
                    // SAFETY: the guard is armed only while it owns what it releases.
                    unsafe {
                        schema_dtor(self.0.add(R_SCHEMA));
                        let cb: *mut u8 = rd(self.0, R_SCHED + 8);
                        if !cb.is_null() {
                            sp_release(cb);
                        }
                        realm_config_dtor(self.0.add(R_CONFIG));
                    }
                }
            }
            let early = Early(this);
            writes::deque_init(this.add(R_WQ));
            core::mem::forget(early);
        }
        wr(this, R_CQ, [0u64; 3]);
        wr(this, R_HANDLE, 0u32);
        wr(this, R_RUNNING_WRITES, 0usize);
        wr(this, R_NOTIFY_ONLY, 0u8);
        wr(this, R_RUNNING_COMPLETIONS, 0usize);
        wr(this, R_BARRIER, 0u8);
        wr(this, R_EXC_HANDLER, 0usize);
        wr(this, R_BINDING, 0usize);

        // If reading the schema throws, unwinding destroys the members built so far.
        struct Unwind(*mut u8);
        impl Drop for Unwind {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { destroy_members(self.0) }
            }
        }
        let unwind = Unwind(this);
        let c = (*coordinator)[0];
        if version.engaged as u8 != 0 {
            wr(this, R_AUTO_REFRESH, 0u8);
        } else if !coord_get_cached_schema(c, schema(this), at(this, R_SCHEMA_VERSION), at(this, R_SCHEMA_TV)) {
            let mut t: Sp = [null_mut(); 2];
            coord_begin_read(&mut t, c, u64::MAX, 0, 0);
            sp_assign(this.add(R_TR), t);
            schema::read_schema_from_group_if_needed(this);
            coord_cache_schema(c, schema(this), rd(this, R_SCHEMA_VERSION), rd(this, R_SCHEMA_TV));
            sp_reset(this.add(R_TR));
        }
        core::mem::forget(unwind);
        // m_coordinator = std::move(coordinator);
        let moved = *coordinator;
        *coordinator = [null_mut(); 2];
        sp_assign(this.add(R_COORD), moved);
    }
}
/// # Safety
///
/// `this` is storage for a `Realm`; `config` points to a live `RealmConfig` it moves from; `coordinator` points to a live `shared_ptr<RealmCoordinator>` it takes.
#[export_name = "_ZN5realm5RealmC1ENS_11RealmConfigESt8optionalINS_9VersionIDEESt10shared_ptrINS_5_impl16RealmCoordinatorEENS0_7PrivateE"]
pub unsafe extern "C-unwind" fn realm_c1(this: *mut u8, config: *mut u8, version: OptVersionId, coordinator: *mut Sp) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        realm_c2(this, config, version, coordinator)
    }
}

/// `~Realm()` (`noexcept`)
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5RealmD2Ev"]
pub unsafe extern "C-unwind" fn realm_d2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        noexcept(|| {
            if !tr(this).is_null() {
                // Wait for potential syncing to finish
                transaction_prepare_for_close(tr(this));
                writes::call_completion_callbacks(this);
            }
            if !coord(this).is_null() {
                coord_unregister_realm(coord(this), this);
            }
            destroy_members(this);
        })
    }
}
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5RealmD1Ev"]
pub unsafe extern "C-unwind" fn realm_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        realm_d2(this)
    }
}

/// The members of `Realm`, in reverse order of declaration: the end of
/// `~Realm()`, and what unwinding a throwing constructor destroys.
///
/// # Safety
///
/// `this` points to a live `Realm`.
unsafe fn destroy_members(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let b: *mut u8 = rd(this, R_BINDING);
        if !b.is_null() {
            let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vslot(b, BC_D0));
            d0(b);
        }
        uf_delete(rd(this, R_EXC_HANDLER));
        writes::commit_q_destroy(this.add(R_CQ));
        writes::deque_destroy(this.add(R_WQ));
        if new_schema_engaged(this) {
            wr(this, R_NEW_SCHEMA_ENGAGED, 0u8);
            schema_dtor(this.add(R_NEW_SCHEMA));
        }
        schema_dtor(schema(this));
        for off in [R_TR, R_SCHED] {
            let cb: *mut u8 = rd(this, off + 8);
            if !cb.is_null() {
                sp_release(cb);
            }
        }
        realm_config_dtor(this.add(R_CONFIG));
        let cb: *mut u8 = rd(this, R_COORD + 8);
        if !cb.is_null() {
            sp_release(cb);
        }
        let wcb: *mut u8 = rd(this, R_WEAK + 8);
        if !wcb.is_null() {
            crate::db::sp_weak_release(wcb);
        }
    }
}

// ---------------------------------------------------------------------------
// Read transaction
// ---------------------------------------------------------------------------

/// `Group& read_group()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm10read_groupEv"]
pub unsafe extern "C-unwind" fn read_group(this: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        transaction(this)
    }
}

/// `Transaction& transaction()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm11transactionEv"]
pub unsafe extern "C-unwind" fn transaction(this: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_open(this);
        if tr(this).is_null() {
            // begin_read(m_frozen_version.value_or(VersionID{}))
            let v = if frozen(this) {
                VersionId { version: rd(this, R_FROZEN), index: rd(this, R_FROZEN + 8) }
            } else {
                VersionId { version: u64::MAX, index: 0 }
            };
            begin_read(this, v.version, v.index);
        }
        tr(this)
    }
}

/// `Transaction& transaction() const`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm11transactionEv"]
pub unsafe extern "C-unwind" fn transaction_const(this: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        transaction(this)
    }
}

/// `std::shared_ptr<Transaction> transaction_ref()`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<Transaction>`. `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm15transaction_refEv"]
pub unsafe extern "C-unwind" fn transaction_ref(ret: *mut Sp, this: *mut u8) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *ret = sp_copy(this.add(R_TR));
        ret
    }
}

/// `std::shared_ptr<Transaction> duplicate() const`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<Transaction>`. `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm9duplicateEv"]
pub unsafe extern "C-unwind" fn duplicate(ret: *mut Sp, this: *mut u8) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = read_transaction_version(this);
        coord_begin_read(ret, coord(this), v.version, v.index, frozen(this) as u32);
        ret
    }
}

/// `static std::shared_ptr<DB>& Realm::Internal::get_db(Realm&)`
///
/// # Safety
///
/// `realm` points to a live, open `Realm`.
#[export_name = "_ZN5realm5Realm8Internal6get_dbERS0_"]
pub unsafe extern "C-unwind" fn internal_get_db(realm: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        at(coord(realm), CO_DB)
    }
}

/// `static void Realm::Internal::begin_read(Realm&, VersionID)`
///
/// # Safety
///
/// `realm` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm8Internal10begin_readERS0_NS_9VersionIDE"]
pub unsafe extern "C-unwind" fn internal_begin_read(realm: *mut u8, version: u64, index: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        begin_read(realm, version, index)
    }
}

/// `void begin_read(VersionID)`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm10begin_readENS_9VersionIDE"]
pub unsafe extern "C-unwind" fn begin_read(this: *mut u8, version: u64, index: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut t: Sp = [null_mut(); 2];
        coord_begin_read(&mut t, coord(this), version, index, frozen(this) as u32);
        sp_assign(this.add(R_TR), t);
        schema::add_schema_change_handler(this);
        schema::read_schema_from_group_if_needed(this);
    }
}

/// `static SharedRealm get_shared_realm(Config config)`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<Realm>`. `config` points to a live `RealmConfig`. It is moved from.
#[export_name = "_ZN5realm5Realm16get_shared_realmENS_11RealmConfigE"]
pub unsafe extern "C-unwind" fn get_shared_realm(ret: *mut Sp, config: *mut u8) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        get_realm_at(ret, config, OptVersionId { version: 0, index: 0, engaged: 0 })
    }
}

/// `static SharedRealm get_frozen_realm(Config config, VersionID version)`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<Realm>`. `config` points to a live `RealmConfig`. It is moved from.
#[export_name = "_ZN5realm5Realm16get_frozen_realmENS_11RealmConfigENS_9VersionIDE"]
pub unsafe extern "C-unwind" fn get_frozen_realm(ret: *mut Sp, config: *mut u8, version: u64, index: u64) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        get_realm_at(ret, config, OptVersionId { version, index, engaged: 1 })
    }
}

/// `RealmCoordinator::get_coordinator(config.path)->get_realm(std::move(config), version)`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<Realm>`. `config` points to a live `RealmConfig`. It is moved from.
unsafe fn get_realm_at(ret: *mut Sp, config: *mut u8, version: OptVersionId) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let path = StringData { data: rd(config, C_PATH), size: rd(config, C_PATH + 8) };
        let mut c: Sp = [null_mut(); 2];
        coord_get_coordinator(&mut c, path);
        let coordinator = owned(c);
        let mut tmp = ConfigBuf([0; CONFIG_SIZE / 8]);
        let t: *mut u8 = tmp.0.as_mut_ptr().cast();
        realm_config_move(t, config);
        struct Cfg(*mut u8);
        impl Drop for Cfg {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { realm_config_dtor(self.0) }
            }
        }
        let _cfg = Cfg(t);
        coord_get_realm(ret, coordinator.get(), t, version);
        ret
    }
}

/// `static SharedRealm get_shared_realm(ThreadSafeReference, std::shared_ptr<util::Scheduler>)`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<Realm>`. `tsr` points to a live `ThreadSafeReference`; `scheduler` to a live `shared_ptr<util::Scheduler>`.
#[export_name = "_ZN5realm5Realm16get_shared_realmENS_19ThreadSafeReferenceESt10shared_ptrINS_4util9SchedulerEE"]
pub unsafe extern "C-unwind" fn get_shared_realm_tsr(ret: *mut Sp, tsr: *mut u8, scheduler: *mut Sp) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if (*scheduler)[0].is_null() {
            let mut s: Sp = [null_mut(); 2];
            scheduler_make_default(&mut s);
            sp_assign(scheduler.cast(), s);
        }
        let null_realm: Sp = [null_mut(); 2];
        let mut r: Sp = [null_mut(); 2];
        tsr_resolve_realm(&mut r, tsr, &null_realm);
        let mut realm = owned(r);
        let config = realm.get().add(R_CONFIG);
        let path = StringData { data: rd(config, C_PATH), size: rd(config, C_PATH + 8) };
        let mut c: Sp = [null_mut(); 2];
        coord_get_coordinator(&mut c, path);
        let coordinator = owned(c);
        {
            let mut s = sp_copy(scheduler.cast());
            let mut cached: Sp = [null_mut(); 2];
            struct SpGuard(*mut Sp);
            impl Drop for SpGuard {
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
            {
                let _s = SpGuard(&mut s);
                coord_get_cached_realm(&mut cached, coordinator.get(), config, &mut s);
            }
            if !cached[0].is_null() {
                *ret = cached;
                return ret;
            }
            let cached_owner = owned(cached);
            drop(cached_owner);
        }
        sp_assign(realm.get().add(R_SCHED), sp_copy(scheduler.cast()));
        coord_bind_to_context(coordinator.get(), realm.get());
        drop(coordinator);
        *ret = realm.0;
        realm.0 = [null_mut(); 2];
        ret
    }
}

// ---------------------------------------------------------------------------
// Checks and accessors
// ---------------------------------------------------------------------------

/// `void verify_thread() const`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm13verify_threadEv"]
pub unsafe extern "C-unwind" fn verify_thread(this: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s: *mut u8 = rd(this, R_SCHED);
        if !s.is_null() && !sched_on_thread(s) {
            crate::obj::throw_logic_error(crate::error_codes::code::WrongThread, b"Realm accessed from incorrect thread.");
        }
    }
}

/// `void verify_in_write() const`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm15verify_in_writeEv"]
pub unsafe extern "C-unwind" fn verify_in_write(this: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !is_in_transaction(this) {
            throw_wts(b"Cannot modify managed objects outside of a write transaction.");
        }
    }
}

/// `void verify_open() const`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm11verify_openEv"]
pub unsafe extern "C-unwind" fn verify_open(this: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if is_closed(this) {
            crate::obj::throw_logic_error(crate::error_codes::code::ClosedRealm, b"Cannot access realm that has been closed.");
        }
    }
}

/// `bool verify_notifications_available(bool throw_on_error = true) const`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm30verify_notifications_availableEb"]
pub unsafe extern "C-unwind" fn verify_notifications_available(this: *const u8, throw_on_error: u32) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let throw_on_error = throw_on_error as u8 != 0;
        if frozen(this) {
            if throw_on_error {
                throw_wts(b"Notifications are not available on frozen collections since they do not change.");
            }
            return false;
        }
        if immutable(this) {
            if throw_on_error {
                throw_wts(b"Cannot create asynchronous query for immutable Realms");
            }
            return false;
        }
        if throw_on_error {
            let t = tr(this);
            if !t.is_null() && transaction_get_commit_size(t) > 0 {
                throw_wts(b"Cannot create asynchronous query after making changes in a write transaction.");
            }
        } else if is_in_transaction(this) {
            // Don't create implicit notifiers inside write transactions even if
            // we could as it wouldn't actually be used
            return false;
        }
        true
    }
}

/// `VersionID read_transaction_version() const`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm24read_transaction_versionEv"]
pub unsafe extern "C-unwind" fn read_transaction_version(this: *const u8) -> VersionId {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_thread(this);
        verify_open(this);
        tr_version_id(tr(this))
    }
}

/// `uint_fast64_t get_number_of_versions() const`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm22get_number_of_versionsEv"]
pub unsafe extern "C-unwind" fn get_number_of_versions(this: *const u8) -> u64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_open(this);
        db_get_number_of_versions(rd(coord(this), CO_DB))
    }
}

/// `bool is_in_transaction() const noexcept`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm17is_in_transactionEv"]
pub unsafe extern "C-unwind" fn is_in_transaction(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        !immutable(this) && !is_closed(this) && !tr(this).is_null() && tr_stage(transaction(this as *mut u8)) == STAGE_WRITING
    }
}

/// `bool is_in_async_transaction() const noexcept`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm23is_in_async_transactionEv"]
pub unsafe extern "C-unwind" fn is_in_async_transaction(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        !immutable(this) && !is_closed(this) && !tr(this).is_null() && crate::transaction::is_async(tr(this))
    }
}

/// `util::Optional<VersionID> current_transaction_version() const`
///
/// # Safety
///
/// `ret` is storage for an `optional<VersionID>`. `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm27current_transaction_versionEv"]
pub unsafe extern "C-unwind" fn current_transaction_version(ret: *mut OptVersionId, this: *const u8) -> *mut OptVersionId {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *ret = OptVersionId { version: 0, index: 0, engaged: 0 };
        let t = tr(this);
        if !t.is_null() {
            let v = tr_version_id(t);
            (*ret).version = v.version;
            (*ret).index = v.index;
            *(at::<u8>(ret.cast(), 16)) = 1;
        } else if frozen(this) {
            *ret = rd(this, R_FROZEN);
        }
        ret
    }
}

/// `util::Optional<DB::version_type> latest_snapshot_version() const`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm23latest_snapshot_versionEv"]
pub unsafe extern "C-unwind" fn latest_snapshot_version(this: *const u8) -> OptVersion {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = tr(this);
        if !t.is_null() {
            OptVersion { value: db_get_version_of_latest_snapshot(rd(t, T_DB)), engaged: 1 }
        } else {
            OptVersion { value: 0, engaged: 0 }
        }
    }
}

/// `void enable_wait_for_change()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm22enable_wait_for_changeEv"]
pub unsafe extern "C-unwind" fn enable_wait_for_change(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_open(this);
        coord_enable_wait_for_change(coord(this));
    }
}

/// `bool wait_for_change()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm15wait_for_changeEv"]
pub unsafe extern "C-unwind" fn wait_for_change(this: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_open(this);
        if frozen(this) || mode(this) == MODE_IMMUTABLE {
            return false;
        }
        if tr(this).is_null() {
            return false;
        }
        let mut t = sp_copy(this.add(R_TR));
        struct Guard(*mut Sp);
        impl Drop for Guard {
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
        let _g = Guard(&mut t);
        coord_wait_for_change(coord(this), &mut t)
    }
}

/// `void wait_for_change_release()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm23wait_for_change_releaseEv"]
pub unsafe extern "C-unwind" fn wait_for_change_release(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_open(this);
        coord_wait_for_change_release(coord(this));
    }
}

/// `void set_auto_refresh(bool auto_refresh)`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm16set_auto_refreshEb"]
pub unsafe extern "C-unwind" fn set_auto_refresh(this: *mut u8, auto_refresh: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let auto_refresh = auto_refresh as u8;
        if frozen(this) && auto_refresh != 0 {
            throw_wts(b"Auto-refresh cannot be enabled for frozen Realms.");
        }
        wr(this, R_AUTO_REFRESH, auto_refresh);
    }
}

/// `bool can_deliver_notifications() const noexcept`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm25can_deliver_notificationsEv"]
pub unsafe extern "C-unwind" fn can_deliver_notifications(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if immutable(this) || rd::<u8>(this, R_CONFIG + C_AUTO_NOTIFY) == 0 {
            return false;
        }
        let s: *mut u8 = rd(this, R_SCHED);
        if s.is_null() {
            return false;
        }
        sched_can_invoke(s)
    }
}

/// `bool is_frozen() const`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm9is_frozenEv"]
pub unsafe extern "C-unwind" fn is_frozen(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        frozen(this)
    }
}

/// `SharedRealm freeze()`
///
/// # Safety
///
/// `ret` is storage for a `shared_ptr<Realm>`. `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm6freezeEv"]
pub unsafe extern "C-unwind" fn freeze(ret: *mut Sp, this: *mut u8) -> *mut Sp {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        transaction(this); // Freezing requires a read transaction
        coord_freeze_realm(ret, coord(this), this)
    }
}

/// `AuditInterface* audit_context() const noexcept`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZNK5realm5Realm13audit_contextEv"]
pub unsafe extern "C-unwind" fn audit_context(this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let c = coord(this);
        if c.is_null() {
            null_mut()
        } else {
            rd(c, CO_AUDIT)
        }
    }
}

/// `bool is_empty()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm8is_emptyEv"]
pub unsafe extern "C-unwind" fn is_empty(this: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        os_is_empty(transaction(this))
    }
}

/// `Class get_class(StringData object_type)`
///
/// # Safety
///
/// `ret` is storage for a `Class`. `this` points to a live `Realm`; `object_type` is a readable byte range.
#[export_name = "_ZN5realm5Realm9get_classENS_10StringDataE"]
pub unsafe extern "C-unwind" fn get_class(ret: *mut u8, this: *mut u8, object_type: StringData) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let it = crate::object_store::schema::schema_find_name(schema(this), object_type.data, object_type.size);
        if it == rd::<*mut u8>(this, R_SCHEMA + 8) {
            throw_logic_error_fmt(crate::error_codes::code::NoSuchTable, c"No type '%1'", &[p_sd(object_type)]);
        }
        let mut r = db_shared_from_this(this);
        class_ctor(ret, &mut r.0, it);
        drop(r);
        ret
    }
}

/// `std::vector<Class> get_classes()`
///
/// # Safety
///
/// `ret` is storage for a `std::vector<Class>`. `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm11get_classesEv"]
pub unsafe extern "C-unwind" fn get_classes(ret: *mut [*mut u8; 3], this: *mut u8) -> *mut [*mut u8; 3] {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        const CLASS_SIZE: usize = 0x28;
        *ret = [null_mut(); 3];
        let b: *mut u8 = rd(this, R_SCHEMA);
        let e: *mut u8 = rd(this, R_SCHEMA + 8);
        let n = (e as usize - b as usize) / OBJECT_SCHEMA_SIZE;
        // ret.reserve(m_schema.size())
        if n != 0 {
            let p = operator_new(n * CLASS_SIZE);
            *ret = [p, p, p.add(n * CLASS_SIZE)];
        }
        // The local vector's destructor runs if a Class constructor throws.
        struct Ret(*mut [*mut u8; 3]);
        impl Drop for Ret {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe {
                    let [b, e, cap] = *self.0;
                    let mut p = b;
                    while p != e {
                        let cb: *mut u8 = rd(p, 8);
                        if !cb.is_null() {
                            sp_release(cb);
                        }
                        p = p.add(0x28);
                    }
                    if !b.is_null() {
                        operator_delete(b, cap as usize - b as usize);
                    }
                }
            }
        }
        let guard = Ret(ret);
        let r = db_shared_from_this(this);
        let mut os = b;
        while os != e {
            // ret.emplace_back(r, &os): Class(shared_ptr<Realm> (a copy), &os)
            let end = (*ret)[1];
            let mut copy = sp_copy((&raw const r.0).cast());
            struct Tmp(*mut Sp);
            impl Drop for Tmp {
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
            {
                let _t = Tmp(&mut copy);
                class_ctor(end, &mut copy, os);
            }
            (*ret)[1] = end.add(CLASS_SIZE);
            os = os.add(OBJECT_SCHEMA_SIZE);
        }
        drop(r);
        core::mem::forget(guard);
        ret
    }
}

/// `OwnedBinaryData write_copy()`
///
/// # Safety
///
/// `ret` is storage for the result. `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm10write_copyEv"]
pub unsafe extern "C-unwind" fn write_copy(ret: *mut StringData, this: *mut u8) -> *mut StringData {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_thread(this);
        *ret = group_write_to_mem(transaction(this));
        ret
    }
}

/// `bool compact()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm7compactEv"]
pub unsafe extern "C-unwind" fn compact(this: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_thread(this);
        verify_open(this);
        let m = mode(this);
        if m == MODE_IMMUTABLE || m == MODE_READ_ONLY {
            throw_wts(b"Can't compact a read-only Realm");
        }
        if is_in_transaction(this) {
            throw_wts(b"Can't compact a Realm within a write transaction");
        }
        verify_open(this);
        sp_reset(this.add(R_TR));
        coord_compact(coord(this))
    }
}

/// `void convert(const Config& config, bool merge_into_existing = true)`
///
/// # Safety
///
/// `this` points to a live `Realm`. `config` points to a live `RealmConfig`.
#[export_name = "_ZN5realm5Realm7convertERKNS_11RealmConfigEb"]
pub unsafe extern "C-unwind" fn convert(this: *mut u8, config: *const u8, merge_into_existing: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        writes::convert(this, config, merge_into_existing as u8 != 0)
    }
}

/// `void close()`
///
/// # Safety
///
/// `this` points to a live `Realm`.
#[export_name = "_ZN5realm5Realm5closeEv"]
pub unsafe extern "C-unwind" fn close(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if is_closed(this) {
            return;
        }
        if !coord(this).is_null() {
            coord_unregister_realm(coord(this), this);
        }
        writes::do_invalidate(this);
        // m_binding_context = nullptr;
        let b: *mut u8 = rd(this, R_BINDING);
        wr(this, R_BINDING, 0usize);
        if !b.is_null() {
            let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vslot(b, BC_D0));
            d0(b);
        }
        sp_reset(this.add(R_COORD));
        sp_reset(this.add(R_SCHED));
        reset_config(this);
    }
}

/// `static void delete_files(const std::string& realm_file_path, bool* did_delete_realm = nullptr)`
///
/// # Safety
///
/// `path` points to a live `std::string`; `did_delete_realm` is null or writable.
#[export_name = "_ZN5realm5Realm12delete_filesERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEPb"]
pub unsafe extern "C-unwind" fn delete_files(path: *const u8, did_delete_realm: *mut bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        writes::delete_files(path, did_delete_realm)
    }
}

/// `static uint64_t get_schema_version(Config const& config)`
///
/// # Safety
///
/// `config` points to a live `RealmConfig`.
#[export_name = "_ZN5realm5Realm18get_schema_versionERKNS_11RealmConfigE"]
pub unsafe extern "C-unwind" fn get_schema_version(config: *const u8) -> u64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let path = StringData { data: rd(config, C_PATH), size: rd(config, C_PATH + 8) };
        let mut c: Sp = [null_mut(); 2];
        coord_get_coordinator(&mut c, path);
        let coordinator = owned(c);
        let mut version = coord_get_schema_version(coordinator.get());
        if version == NOT_VERSIONED {
            // coordinator->get_realm(config, util::none)->read_group()
            let mut tmp = ConfigBuf([0; CONFIG_SIZE / 8]);
            let t: *mut u8 = tmp.0.as_mut_ptr().cast();
            realm_config_copy(t, config);
            struct Cfg(*mut u8);
            impl Drop for Cfg {
                fn drop(&mut self) {
                    // SAFETY: the guard is armed only while it owns what it releases.
                    unsafe { realm_config_dtor(self.0) }
                }
            }
            let cfg = Cfg(t);
            let mut r: Sp = [null_mut(); 2];
            coord_get_realm(&mut r, coordinator.get(), t, OptVersionId { version: 0, index: 0, engaged: 0 });
            let realm = owned(r);
            version = os_get_schema_version(read_group(realm.get()));
            drop(realm);
            drop(cfg);
        }
        drop(coordinator);
        version
    }
}

/// `[n]`: `Printable(uint64_t)`
#[inline]
fn p_u(v: u64) -> Printable {
    p_uint(v)
}

/// `static void check_can_create_write_transaction(const Realm* realm)`
///
/// # Safety
///
/// `r` points to a live `Realm`.
unsafe fn check_can_create_write_transaction(r: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_thread(r);
        verify_open(r);
        let m = mode(r);
        if m == MODE_IMMUTABLE || m == MODE_READ_ONLY {
            throw_wts(b"Can't perform transactions on read-only Realms.");
        }
        if frozen(r) {
            throw_wts(b"Can't perform transactions on a frozen Realm");
        }
        let max: u64 = rd(r, R_CONFIG + C_MAX_VERSIONS);
        if !is_closed(r) && get_number_of_versions(r) > max {
            throw_wrong_transaction_state_fmt(
                c"Number of active versions (%1) in the Realm exceeded the limit of %2",
                &[p_u(get_number_of_versions(r)), p_u(max)],
            );
        }
    }
}
