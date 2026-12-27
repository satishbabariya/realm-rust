//! The `Transaction` member templates instantiated with a real instruction
//! observer (transaction.hpp:341-541).
//!
//! object-store's `transact_log_handler.cpp` instantiates `advance_read<O>`,
//! `promote_to_write<O>`, `rollback_and_continue_as_read<O>` and
//! `parse_history<O>` for its three local observer classes; those copies are
//! local to that object file and inlined into its callers, so they are
//! mirrored here as functions taking the observer's parse step as a closure.
//! The closure gets the stream to parse.
//!
//! Release build: `REALM_ASSERT` compiles to nothing.

use super::advance_read::{internal_advance_read, Observer};
pub(crate) use super::advance_read::advance_read_null_observer;
use super::{db, fld, log_id, stage, vfn, STAGE_READING, STAGE_WRITING, T_HIST, T_RL};
use crate::abi::layout as L;
use crate::db::{
    cat_transaction, db_logger, logger_do_log, p_int, p_uint, repl_initiate_transact, throw_wrong_transaction_state,
    would_log, LEVEL_TRACE,
};
use crate::history::handle::HistoryRef;
pub(crate) use crate::transact_log::parser::{parse_transact_log, InstructionHandler};
use crate::transact_log::parser::{ChangesetStream, OneBlock};
use core::ptr::null_mut;
use crate::db::db_get_version_of_latest_snapshot;
use crate::db::txn::db_end_write_on_correct_thread;

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNSt6chrono3_V212steady_clock3nowEv"]
    fn steady_clock_now() -> i64;
}

/// `Replication::_get_history_write()`
const REPL_GET_HISTORY_WRITE: usize = 0x110;

/// `Tr %1: ...` messages print `m_log_id`, an `unsigned int`.
unsafe fn trace(this: *mut u8, fmt: &core::ffi::CStr, values: &[crate::db::Printable]) {
    let logger = db_logger(db(this));
    if !logger.is_null() && would_log(logger, cat_transaction(), LEVEL_TRACE) {
        logger_do_log(logger, cat_transaction(), LEVEL_TRACE, fmt, values);
    }
}

#[inline]
unsafe fn read_lock_version(this: *const u8) -> u64 {
    *fld::<u64>(this, T_RL + L::RLI_m_version)
}

/// `VersionID get_version_of_current_transaction() const`: the read lock's
/// version and reader index.
pub(crate) unsafe fn version_of_current_transaction(this: *const u8) -> (u64, u64) {
    (read_lock_version(this), *fld::<u32>(this, T_RL + L::RLI_m_reader_idx) as u64)
}

/// `DB::version_type get_version_of_latest_snapshot()`
pub(crate) unsafe fn version_of_latest_snapshot(this: *const u8) -> u64 {
    db_get_version_of_latest_snapshot(db(this))
}

/// `DB::TransactStage get_transact_stage() const noexcept`
pub(crate) unsafe fn transact_stage(this: *const u8) -> i32 {
    stage(this)
}

/// `bool holds_write_mutex() const noexcept`
#[export_name = "_ZNK5realm11Transaction17holds_write_mutexEv"]
pub unsafe extern "C" fn holds_write_mutex_export(this: *mut u8) -> bool {
    super::holds_write_mutex(this)
}

/// `template <class O> void advance_read(O* observer, VersionID)` with a
/// non-null observer.
pub(crate) unsafe fn advance_read_observed(this: *mut u8, observer: Observer<'_>, version: u64, index: u64) {
    if stage(this) != STAGE_READING {
        throw_wrong_transaction_state(b"Not a read transaction");
    }
    // It is an error if the new version precedes the currently bound one.
    if version < read_lock_version(this) {
        crate::obj::throw_illegal_operation(b"Requesting an older version when advancing");
    }
    let Some(history) = HistoryRef::from_ptr(super::get_history(this)) else {
        crate::obj::throw_illegal_operation(b"No transaction log when advancing")
    };
    internal_advance_read(this, Some(observer), version, index, history, false);
}

/// `template <class O> bool promote_to_write(O* observer, bool nonblocking = false)`
/// with a non-null observer and `nonblocking == false` (the only use).
pub(crate) unsafe fn promote_to_write_observed(this: *mut u8, observer: Observer<'_>) -> bool {
    promote_to_write_impl(this, Some(observer))
}

/// `bool promote_to_write()`: the `NullInstructionObserver` instantiation
/// (no observer, `nonblocking == false`).
pub(crate) unsafe fn promote_to_write(this: *mut u8) -> bool {
    promote_to_write_impl(this, None)
}

unsafe fn promote_to_write_impl(this: *mut u8, observer: Option<Observer<'_>>) -> bool {
    if stage(this) != STAGE_READING {
        throw_wrong_transaction_state(b"Not a read transaction");
    }
    if !super::holds_write_mutex(this) {
        let t1 = steady_clock_now();
        super::acquire_write_lock(this);
        if !db_logger(db(this)).is_null() {
            let t2 = steady_clock_now();
            trace(this, c"Tr %1: Acquired write lock in %2 us", &[p_uint(log_id(this)), p_int((t2 - t1) / 1000)]);
        }
    }
    let old_version = read_lock_version(this);
    {
        // catch (...) { if (!holds_write_mutex()) db->end_write_on_correct_thread();
        //               m_history = nullptr; throw; }
        struct Unwind(*mut u8);
        impl Drop for Unwind {
            fn drop(&mut self) {
                unsafe {
                    if !super::holds_write_mutex(self.0) {
                        db_end_write_on_correct_thread(db(self.0));
                    }
                    *fld::<*mut u8>(self.0, T_HIST) = null_mut();
                }
            }
        }
        let guard = Unwind(this);
        let repl = *fld::<*mut u8>(db(this), L::DB_m_replication);
        if repl.is_null() {
            crate::obj::throw_illegal_operation(b"No transaction log when promoting to write");
        }
        // VersionID version = VersionID(); // Latest
        let f: unsafe extern "C-unwind" fn(*mut u8) -> *mut u8 = core::mem::transmute(vfn(repl, REPL_GET_HISTORY_WRITE));
        let hist = f(repl);
        *fld::<*mut u8>(this, T_HIST) = hist;
        let history = HistoryRef::from_ptr(hist).expect("the replication has a history");
        let history_updated = internal_advance_read(this, observer, u64::MAX, 0, history, true);
        let current_version = read_lock_version(this);
        let alloc = *fld::<*mut u8>(this, L::Group_m_alloc);
        crate::alloc_slab::init_mapping_management(alloc, current_version);
        repl_initiate_transact(repl, this, current_version, history_updated);
        // If the group has no top array, create the node structure for an
        // empty group now, to be ready for modifications.
        if !crate::abi::array::ArrayPtr(this.add(L::Group_m_top)).is_attached() {
            crate::group::create_empty_group(this);
        }
        core::mem::forget(guard);
    }
    trace(
        this,
        c"Tr %1: Promote to write: %2 -> %3",
        &[p_uint(log_id(this)), p_uint(old_version), p_uint(read_lock_version(this))],
    );
    super::set_transact_stage(this, STAGE_WRITING);
    true
}

/// `void rollback_and_continue_as_read()`
pub(crate) unsafe fn rollback_and_continue_as_read(this: *mut u8) {
    if stage(this) != STAGE_WRITING {
        throw_wrong_transaction_state(b"Not a write transaction");
    }
    let repl = *fld::<*mut u8>(db(this), L::DB_m_replication);
    if repl.is_null() {
        crate::obj::throw_illegal_operation(b"No transaction log when rolling back");
    }
    // Mark all managed space (beyond the attached file) as free.
    crate::alloc_slab::reset_free_space_tracking(db(this).add(L::DB_m_alloc));
    crate::db::read_lock_check(this.add(T_RL));
    let top_ref = *fld::<u64>(this, T_RL + L::RLI_m_top_ref);
    let file_size = *fld::<u64>(this, T_RL + L::RLI_m_file_size);
    // Since we had the write lock, we already have the latest encrypted pages
    // in memory.
    let alloc = *fld::<*mut u8>(this, L::Group_m_alloc);
    crate::alloc_slab::update_reader_view(alloc, file_size as usize);
    crate::group::update_allocator_wrappers(this, false as u32);
    crate::group::advance_transact(this, top_ref as usize, None, false);
    if !super::holds_write_mutex(this) {
        db_end_write_on_correct_thread(db(this));
    }
    trace(this, c"Tr %1, Rollback", &[p_uint(log_id(this))]);
    *fld::<*mut u8>(this, T_HIST) = null_mut();
    super::set_transact_stage(this, STAGE_READING);
}

/// `template <class O> void rollback_and_continue_as_read(O& observer)`
pub(crate) unsafe fn rollback_and_continue_as_read_observed(this: *mut u8, observer: Observer<'_>) {
    if stage(this) != STAGE_WRITING {
        throw_wrong_transaction_state(b"Not a write transaction");
    }
    let repl = *fld::<*mut u8>(db(this), L::DB_m_replication);
    if repl.is_null() {
        crate::obj::throw_illegal_operation(b"No transaction log when rolling back");
    }
    let (data, size) = crate::replication::uncommitted_changes(repl);
    if size != 0 {
        observer(&mut OneBlock(core::slice::from_raw_parts(data, size)));
    }
    rollback_and_continue_as_read(this);
}

/// `template <class O> void parse_history(O& observer, version_type begin, version_type end)`
pub(crate) unsafe fn parse_history_observed(this: *mut u8, observer: Observer<'_>, begin: u64, end: u64) {
    let history = HistoryRef::from_ptr(super::get_history(this)).expect("the transaction has a history");
    history.ensure_updated(read_lock_version(this));
    observer(&mut ChangesetStream::new(history, begin, end));
}
