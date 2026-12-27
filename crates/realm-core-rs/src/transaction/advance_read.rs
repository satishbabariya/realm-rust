//! Port of the `Transaction::advance_read<_impl::NullInstructionObserver>`
//! instantiation (transaction.hpp:342-356, `internal_advance_read` at
//! transaction.hpp:470-529).
//!
//! The template is instantiated by object-store code (`Dictionary` and
//! `ResultsNotifier`, both ported). Their objects were the only definers of the
//! comdat, so this module owns it now. Every caller in the tree passes a null
//! observer. The `if (observer)` branch (an inlined
//! `parse_transact_log(in, NullInstructionObserver&)` validation pass) is
//! therefore not mirrored: it ends in `REALM_UNREACHABLE()`.

use super::{db, fld, log_id, stage, Rli, RLI_LIVE, STAGE_READING, T_RL};
use crate::db::txn::db_release_read_lock;
use crate::db::txn::db_grab_read_lock;

const TRANSACTION_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/transaction.hpp\0");
use crate::abi::array::LocalArray;
use crate::abi::layout as L;
use crate::group::handle::Group;
use crate::history::handle::HistoryRef;
use crate::transact_log::parser::{BlockStream, ChangesetStream};
use crate::db::{cat_transaction, db_logger, logger_do_log, p_uint, throw_wrong_transaction_state, would_log, LEVEL_TRACE};

// --- advance_read ------------------------------------------------------------------

/// `DB::ReadLockGuard`: releases the new read lock if `internal_advance_read`
/// unwinds before taking it over.
struct ReadLockGuard {
    db: *mut u8,
    rl: *mut u8,
}
impl Drop for ReadLockGuard {
    fn drop(&mut self) {
        unsafe { db_release_read_lock(self.db, self.rl) }
    }
}

/// `ref_type GroupFriend::get_history_ref(Allocator&, ref_type top_ref) noexcept`
unsafe fn get_history_ref(alloc: *mut u8, top_ref: u64) -> usize {
    let top = LocalArray::new(alloc);
    if top_ref != 0 {
        top.as_ptr().init_from_ref(top_ref as usize);
    }
    Group::history_ref_in(&top)
}

/// Parses a log for an instruction observer.
pub(super) type Observer<'f> = &'f mut dyn FnMut(&mut dyn BlockStream<'_>);

/// `bool Transaction::internal_advance_read<NullInstructionObserver>(O*, VersionID, History&, bool writable)`
///
/// `observer`, when present, is `parse_transact_log(in, *observer)` over the
/// stream it is handed (the instantiations with a real observer live in
/// `observe.rs`).
pub(super) unsafe fn internal_advance_read(
    this: *mut u8,
    observer: Option<Observer<'_>>,
    version: u64,
    index: u64,
    history: HistoryRef<'_>,
    writable: bool,
) -> bool {
    let dbp = db(this);
    let mut new_read_lock = Rli::new();
    db_grab_read_lock(new_read_lock.ptr(), dbp, RLI_LIVE as i32, version, index);
    let cur = *fld::<u64>(this, T_RL + L::RLI_m_version);
    if new_read_lock.version() == cur {
        db_release_read_lock(dbp, new_read_lock.ptr());
        // History::update_early_from_top_ref() was not called; update the
        // allocator wrappers merely to update write protection.
        crate::group::update_allocator_wrappers(this, writable as u32);
        let logger = db_logger(dbp);
        if !logger.is_null() && would_log(logger, cat_transaction(), LEVEL_TRACE) {
            logger_do_log(
                logger,
                cat_transaction(),
                LEVEL_TRACE,
                c"Tr %1: Already on version: %2",
                &[p_uint(log_id(this)), p_uint(*fld::<u64>(this, T_RL + L::RLI_m_version))],
            );
        }
        return false;
    }

    let old_version = cur;
    let guard = ReadLockGuard { db: dbp, rl: new_read_lock.ptr() };
    let new_version = new_read_lock.version();
    let new_file_size = *fld::<u64>(new_read_lock.ptr(), L::RLI_m_file_size);
    let new_top_ref = *fld::<u64>(new_read_lock.ptr(), L::RLI_m_top_ref);

    // Synchronize the reader's view of the file.
    let alloc = *fld::<*mut u8>(this, L::Group_m_alloc);
    crate::alloc_slab::update_reader_view(alloc, new_file_size as usize);
    crate::group::update_allocator_wrappers(this, writable as u32);
    let hist_ref = get_history_ref(alloc, new_top_ref);
    history.update_from_ref_and_version(hist_ref, new_version);

    if let Some(parse) = observer {
        // This has to happen in the context of the originally bound snapshot
        // and while the read transaction is still in a fully functional state.
        parse(&mut ChangesetStream::new(history, old_version, new_version));
    }

    let mut input = ChangesetStream::new(history, old_version, new_version);
    crate::group::advance_transact(this, new_top_ref as usize, Some(&mut input), writable);
    // g.release()
    core::mem::forget(guard);
    db_release_read_lock(dbp, this.add(T_RL));
    core::ptr::copy_nonoverlapping(new_read_lock.ptr(), this.add(T_RL), L::RLI_SIZE);

    let logger = db_logger(dbp);
    if !logger.is_null() && would_log(logger, cat_transaction(), LEVEL_TRACE) {
        logger_do_log(
            logger,
            cat_transaction(),
            LEVEL_TRACE,
            c"Tr %1: Advance read: %2 -> %3 ref %4",
            &[
                p_uint(log_id(this)),
                p_uint(old_version),
                p_uint(*fld::<u64>(this, T_RL + L::RLI_m_version)),
                p_uint(*fld::<u64>(this, T_RL + L::RLI_m_top_ref)),
            ],
        );
    }
    true
}

/// `void Transaction::advance_read<NullInstructionObserver>(NullInstructionObserver*, VersionID)`
#[export_name = "_ZN5realm11Transaction12advance_readINS_5_impl23NullInstructionObserverEEEvPT_NS_9VersionIDE"]
pub unsafe extern "C-unwind" fn advance_read_null_observer(this: *mut u8, observer: *mut u8, version: u64, index: u64) {
    if stage(this) != STAGE_READING {
        throw_wrong_transaction_state(b"Not a read transaction");
    }
    // It is an error if the new version precedes the currently bound one.
    if version < *fld::<u64>(this, T_RL + L::RLI_m_version) {
        crate::obj::throw_illegal_operation(b"Requesting an older version when advancing");
    }
    let Some(history) = HistoryRef::from_ptr(super::get_history(this)) else {
        crate::obj::throw_illegal_operation(b"No transaction log when advancing")
    };
    if !observer.is_null() {
        // parse_transact_log(in, NullInstructionObserver&): no caller in the
        // tree passes an observer (see the module comment).
        let mut empty = [0usize; 2];
        crate::terminate::terminate(b"Unreachable code\0".as_ptr(), TRANSACTION_HPP.as_ptr(), 502, &mut empty)
    }
    internal_advance_read(this, None, version, index, history, false);
}
