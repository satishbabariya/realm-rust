//! Port of the `Transaction::advance_read<_impl::NullInstructionObserver>`
//! instantiation (transaction.hpp:342-356, `internal_advance_read` at
//! transaction.hpp:470-529) and of the header-only
//! `_impl::ChangesetInputStream` it builds (impl/changeset_input_stream.hpp).
//!
//! The template is instantiated by object-store code (`Dictionary` and
//! `ResultsNotifier`, both ported). Their objects were the only definers of the
//! comdat, so this module owns it now. Every caller in the tree passes a null
//! observer. The `if (observer)` branch (an inlined
//! `parse_transact_log(in, NullInstructionObserver&)` validation pass) is
//! therefore not mirrored: it ends in `REALM_UNREACHABLE()`.

use super::{db, fld, log_id, stage, vfn, Rli, RLI_LIVE, STAGE_READING, T_RL};

const TRANSACTION_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/transaction.hpp\0");
use crate::abi::array::stack_array;
use crate::abi::layout as L;
use crate::column_binary::{binary_column_get_at, BinaryData};
use crate::db::{cat_transaction, db_logger, logger_do_log, p_uint, throw_wrong_transaction_state, would_log, LEVEL_TRACE};

extern "C-unwind" {
    #[link_name = "_ZN5realm2DB14grab_read_lockENS0_12ReadLockInfo4TypeENS_9VersionIDE"]
    fn db_grab_read_lock(ret: *mut u8, db: *mut u8, ty: u32, version: u64, index: u64) -> *mut u8;
    #[link_name = "_ZN5realm2DB17release_read_lockERNS0_12ReadLockInfoE"]
    fn db_release_read_lock(db: *mut u8, rl: *mut u8);
}

/// `_impl::History` vtable slots.
const HISTORY_UPDATE_FROM_REF_AND_VERSION: usize = 0x10;
const HISTORY_GET_CHANGESETS: usize = 0x20;

// --- ChangesetInputStream ----------------------------------------------------------

/// `BinaryIterator` (column_binary.hpp).
#[repr(C)]
#[derive(Clone, Copy)]
struct BinaryIterator {
    end_of_data: bool,
    col: *const u8,
    ndx: usize,
    pos: usize,
    binary: BinaryData,
}
const _: () = assert!(core::mem::size_of::<BinaryIterator>() == L::BinaryIterator_SIZE);

impl BinaryIterator {
    /// `BinaryIterator::get_next() noexcept`
    unsafe fn get_next(&mut self) -> BinaryData {
        if !self.end_of_data {
            if !self.col.is_null() {
                let ret = binary_column_get_at(self.col, self.ndx, &mut self.pos);
                self.end_of_data = self.pos == 0;
                return ret;
            } else if !self.binary.data.is_null() {
                self.end_of_data = true;
                return self.binary;
            }
        }
        BinaryData { data: core::ptr::null(), size: 0 }
    }
}

const NB_BUFFERS: u64 = 8;

/// `_impl::ChangesetInputStream` (0x1b8 bytes, as in the oracle's frame).
#[repr(C)]
pub(super) struct ChangesetInputStream {
    vptr: *const *const u8,
    history: *mut u8,
    begin_version: u64,
    end_version: u64,
    changesets: [BinaryIterator; NB_BUFFERS as usize],
    changesets_begin: *mut BinaryIterator,
    changesets_end: *mut BinaryIterator,
    valid: bool,
}
const _: () = assert!(core::mem::size_of::<ChangesetInputStream>() == 0x1b8);

/// `util::Span<const char>`
#[repr(C)]
struct Span {
    data: *const u8,
    size: usize,
}
const _: () = assert!(core::mem::size_of::<Span>() == 16);

struct VTable([*const u8; 3]);
unsafe impl Sync for VTable {}
/// `[next_block, ~D1, ~D0]` at the address point. The object never escapes
/// `internal_advance_read`, so only `Group::advance_transact`'s
/// `next_block()` calls reach it.
static CIS_VTABLE: VTable = VTable([cis_next_block as *const u8, cis_d1 as *const u8, cis_d0 as *const u8]);

unsafe extern "C" fn cis_d1(_this: *mut ChangesetInputStream) {}
unsafe extern "C" fn cis_d0(this: *mut ChangesetInputStream) {
    crate::cxx::operator_delete(this.cast(), core::mem::size_of::<ChangesetInputStream>());
}

impl ChangesetInputStream {
    /// `ChangesetInputStream(History&, version_type begin, version_type end)`, in place.
    pub(super) unsafe fn init(this: *mut Self, hist: *mut u8, begin: u64, end: u64) {
        let empty = BinaryIterator {
            end_of_data: false,
            col: core::ptr::null(),
            ndx: 0,
            pos: 0,
            binary: BinaryData { data: core::ptr::null(), size: 0 },
        };
        this.write(ChangesetInputStream {
            vptr: CIS_VTABLE.0.as_ptr(),
            history: hist,
            begin_version: begin,
            end_version: end,
            changesets: [empty; NB_BUFFERS as usize],
            changesets_begin: core::ptr::null_mut(),
            changesets_end: core::ptr::null_mut(),
            valid: false,
        });
        Self::get_changeset(this);
    }

    unsafe fn get_changeset(this: *mut Self) {
        let mut versions_to_get = (*this).end_version.wrapping_sub((*this).begin_version);
        (*this).valid = versions_to_get > 0;
        if !(*this).valid {
            return;
        }
        if versions_to_get > NB_BUFFERS {
            versions_to_get = NB_BUFFERS;
        }
        let end_version = (*this).begin_version.wrapping_add(versions_to_get);
        let buffers = (&raw mut (*this).changesets).cast::<BinaryIterator>();
        let get: unsafe extern "C" fn(*mut u8, u64, u64, *mut BinaryIterator) =
            core::mem::transmute(vfn((*this).history, HISTORY_GET_CHANGESETS));
        get((*this).history, (*this).begin_version, end_version, buffers);
        (*this).begin_version = end_version;
        (*this).changesets_begin = buffers;
        (*this).changesets_end = buffers.add(versions_to_get as usize);
    }
}

/// `util::Span<const char> ChangesetInputStream::next_block()`
unsafe extern "C" fn cis_next_block(this: *mut ChangesetInputStream) -> Span {
    while (*this).valid {
        let actual = (*(*this).changesets_begin).get_next();
        if actual.size > 0 {
            return Span { data: actual.data, size: actual.size };
        }
        (*this).changesets_begin = (*this).changesets_begin.add(1);
        if (*this).changesets_begin == (*this).changesets_end {
            ChangesetInputStream::get_changeset(this);
        }
    }
    Span { data: core::ptr::null(), size: 0 }
}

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
unsafe fn get_history_ref(alloc: *mut u8, top_ref: u64) -> u64 {
    let mut top = stack_array(alloc);
    let top = top.ptr();
    if top_ref != 0 {
        top.init_from_ref(top_ref as usize);
    }
    // Group::get_history_ref(top)
    if top.is_attached() && top.size() > L::Group_s_hist_type_ndx {
        top.get_as_ref(L::Group_s_hist_ref_ndx) as u64
    } else {
        0
    }
}

/// `bool Transaction::internal_advance_read<NullInstructionObserver>(O*, VersionID, History&, bool writable)`
///
/// `observer`, when present, is `parse_transact_log(in, *observer)` over the
/// stream it is handed (the instantiations with a real observer live in
/// `observe.rs`).
pub(super) unsafe fn internal_advance_read(
    this: *mut u8,
    observer: Option<&mut dyn FnMut(*mut u8)>,
    version: u64,
    index: u64,
    hist: *mut u8,
    writable: bool,
) -> bool {
    let dbp = db(this);
    let mut new_read_lock = Rli::new();
    db_grab_read_lock(new_read_lock.ptr(), dbp, RLI_LIVE, version, index);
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
    let update: unsafe extern "C-unwind" fn(*mut u8, u64, u64) =
        core::mem::transmute(vfn(hist, HISTORY_UPDATE_FROM_REF_AND_VERSION));
    update(hist, hist_ref, new_version);

    if let Some(parse) = observer {
        // This has to happen in the context of the originally bound snapshot
        // and while the read transaction is still in a fully functional state.
        let mut input = core::mem::MaybeUninit::<ChangesetInputStream>::uninit();
        ChangesetInputStream::init(input.as_mut_ptr(), hist, old_version, new_version);
        parse(input.as_mut_ptr().cast());
    }

    let mut input = core::mem::MaybeUninit::<ChangesetInputStream>::uninit();
    ChangesetInputStream::init(input.as_mut_ptr(), hist, old_version, new_version);
    crate::group::advance_transact(this, new_top_ref as usize, input.as_mut_ptr().cast(), writable as u32);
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
    let hist = super::get_history(this);
    if hist.is_null() {
        crate::obj::throw_illegal_operation(b"No transaction log when advancing");
    }
    if !observer.is_null() {
        // parse_transact_log(in, NullInstructionObserver&): no caller in the
        // tree passes an observer (see the module comment).
        let mut empty = [0usize; 2];
        crate::terminate::terminate(b"Unreachable code\0".as_ptr(), TRANSACTION_HPP.as_ptr(), 502, &mut empty)
    }
    internal_advance_read(this, None, version, index, hist, false);
}
