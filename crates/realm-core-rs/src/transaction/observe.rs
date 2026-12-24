//! The `Transaction` member templates instantiated with a real instruction
//! observer (transaction.hpp:341-541), and `_impl::parse_transact_log<H>`
//! (impl/transact_log.hpp:676-930).
//!
//! object-store's `transact_log_handler.cpp` instantiates `advance_read<O>`,
//! `promote_to_write<O>`, `rollback_and_continue_as_read<O>` and
//! `parse_history<O>` for its three local observer classes; those copies are
//! local to that object file and inlined into its callers, so they are
//! mirrored here as functions taking the observer's parse step as a closure.
//! The closure gets the `util::InputStream*` to parse.
//!
//! Release build: `REALM_ASSERT` compiles to nothing.

use super::advance_read::{internal_advance_read, ChangesetInputStream};
pub(crate) use super::advance_read::advance_read_null_observer;
use super::{db, fld, log_id, stage, vfn, STAGE_READING, STAGE_WRITING, T_HIST, T_RL};
use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new};
use crate::db::{
    cat_transaction, db_logger, logger_do_log, p_int, p_uint, repl_initiate_transact, throw_wrong_transaction_state,
    would_log, LEVEL_TRACE,
};
use crate::group::TlParser;
use core::ptr::null_mut;

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNSt6chrono3_V212steady_clock3nowEv"]
    fn steady_clock_now() -> i64;
    #[link_name = "_ZN5realm2DB27end_write_on_correct_threadEv"]
    fn db_end_write_on_correct_thread(db: *mut u8);
    #[link_name = "_ZN5realm2DB30get_version_of_latest_snapshotEv"]
    fn db_get_version_of_latest_snapshot(db: *mut u8) -> u64;
}

/// `Replication::_get_history_write()`
const REPL_GET_HISTORY_WRITE: usize = 0x110;
/// `_impl::History::update_from_parent(version_type)`
const HISTORY_UPDATE_FROM_PARENT: usize = 0x18;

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
pub(crate) unsafe fn advance_read_observed(this: *mut u8, observer: &mut dyn FnMut(*mut u8), version: u64, index: u64) {
    if stage(this) != STAGE_READING {
        throw_wrong_transaction_state(b"Not a read transaction");
    }
    // It is an error if the new version precedes the currently bound one.
    if version < read_lock_version(this) {
        crate::obj::throw_illegal_operation(b"Requesting an older version when advancing");
    }
    let hist = super::get_history(this);
    if hist.is_null() {
        crate::obj::throw_illegal_operation(b"No transaction log when advancing");
    }
    internal_advance_read(this, Some(observer), version, index, hist, false);
}

/// `template <class O> bool promote_to_write(O* observer, bool nonblocking = false)`
/// with a non-null observer and `nonblocking == false` (the only use).
pub(crate) unsafe fn promote_to_write_observed(this: *mut u8, observer: &mut dyn FnMut(*mut u8)) -> bool {
    promote_to_write_impl(this, Some(observer))
}

/// `bool promote_to_write()`: the `NullInstructionObserver` instantiation
/// (no observer, `nonblocking == false`).
pub(crate) unsafe fn promote_to_write(this: *mut u8) -> bool {
    promote_to_write_impl(this, None)
}

unsafe fn promote_to_write_impl(this: *mut u8, observer: Option<&mut dyn FnMut(*mut u8)>) -> bool {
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
        let history_updated = internal_advance_read(this, observer, u64::MAX, 0, hist, true);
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
    crate::group::advance_transact(this, top_ref as usize, null_mut(), false as u32);
    if !super::holds_write_mutex(this) {
        db_end_write_on_correct_thread(db(this));
    }
    trace(this, c"Tr %1, Rollback", &[p_uint(log_id(this))]);
    *fld::<*mut u8>(this, T_HIST) = null_mut();
    super::set_transact_stage(this, STAGE_READING);
}

/// `util::SimpleInputStream`: one block, the whole buffer.
#[repr(C)]
struct SimpleInputStream {
    vptr: *const *const u8,
    data: *const u8,
    size: usize,
}
#[repr(C)]
struct Span {
    data: *const u8,
    size: usize,
}
const _: () = assert!(core::mem::size_of::<SimpleInputStream>() == 24);
const _: () = assert!(core::mem::size_of::<Span>() == 16);
struct SisVTable([*const u8; 3]);
unsafe impl Sync for SisVTable {}
/// `[next_block, ~D1, ~D0]` at the address point. The stream never escapes
/// `rollback_and_continue_as_read_observed`.
static SIS_VTABLE: SisVTable = SisVTable([sis_next_block as *const u8, sis_d1 as *const u8, sis_d0 as *const u8]);
unsafe extern "C" fn sis_next_block(this: *mut SimpleInputStream) -> Span {
    let b = (*this).data;
    let n = (*this).size;
    (*this).size = 0;
    (*this).data = b.add(n);
    Span { data: b, size: n }
}
unsafe extern "C" fn sis_d1(_this: *mut SimpleInputStream) {}
unsafe extern "C" fn sis_d0(this: *mut SimpleInputStream) {
    operator_delete(this.cast(), core::mem::size_of::<SimpleInputStream>());
}

/// `template <class O> void rollback_and_continue_as_read(O& observer)`
pub(crate) unsafe fn rollback_and_continue_as_read_observed(this: *mut u8, observer: &mut dyn FnMut(*mut u8)) {
    if stage(this) != STAGE_WRITING {
        throw_wrong_transaction_state(b"Not a write transaction");
    }
    let repl = *fld::<*mut u8>(db(this), L::DB_m_replication);
    if repl.is_null() {
        crate::obj::throw_illegal_operation(b"No transaction log when rolling back");
    }
    let (data, size) = crate::replication::uncommitted_changes(repl);
    if size != 0 {
        let mut input = SimpleInputStream { vptr: SIS_VTABLE.0.as_ptr(), data, size };
        observer((&raw mut input).cast());
    }
    rollback_and_continue_as_read(this);
}

/// `template <class O> void parse_history(O& observer, version_type begin, version_type end)`
pub(crate) unsafe fn parse_history_observed(this: *mut u8, observer: &mut dyn FnMut(*mut u8), begin: u64, end: u64) {
    let hist = super::get_history(this);
    // hist->ensure_updated(m_read_lock.m_version)
    if !*fld::<bool>(hist, L::History_m_updated) {
        let f: unsafe extern "C-unwind" fn(*mut u8, u64) = core::mem::transmute(vfn(hist, HISTORY_UPDATE_FROM_PARENT));
        f(hist, read_lock_version(this));
        *fld::<bool>(hist, L::History_m_updated) = true;
    }
    let mut input = core::mem::MaybeUninit::<ChangesetInputStream>::uninit();
    ChangesetInputStream::init(input.as_mut_ptr(), hist, begin, end);
    observer(input.as_mut_ptr().cast());
}

// ---------------------------------------------------------------------------
// parse_transact_log<H>
// ---------------------------------------------------------------------------

/// The instruction handler interface `TransactLogParser::parse_one` calls.
/// Every handler in the tree returns `true` (or throws), so the methods
/// return nothing and the parser's `parser_error()` on `false` never fires.
pub(crate) trait InstructionHandler {
    unsafe fn select_table(&mut self, key: u32);
    unsafe fn modify_object(&mut self, col: i64, key: i64);
    unsafe fn create_object(&mut self, key: i64);
    unsafe fn remove_object(&mut self, key: i64);
    unsafe fn collection_set(&mut self, ndx: usize);
    unsafe fn collection_insert(&mut self, ndx: usize);
    unsafe fn collection_move(&mut self, from: usize, to: usize);
    unsafe fn collection_erase(&mut self, ndx: usize);
    unsafe fn collection_clear(&mut self, old_size: usize);
    /// `path` is a `StablePath` (`std::vector<StableIndex>`).
    unsafe fn select_collection(&mut self, col: i64, key: i64, path: *const u8);
    unsafe fn insert_column(&mut self, col: i64);
    unsafe fn erase_column(&mut self, col: i64);
    unsafe fn rename_column(&mut self, col: i64);
    unsafe fn insert_group_level_table(&mut self, key: u32);
    unsafe fn erase_class(&mut self, key: u32);
    unsafe fn rename_class(&mut self, key: u32);
    unsafe fn typed_link_change(&mut self, col: i64, dest: u32);
    unsafe fn parse_complete(&mut self);
}

/// A `StablePath` being read: libstdc++'s vector layout (begin, end,
/// end of storage) over 8-byte `StableIndex` values.
#[repr(C)]
struct PathVec {
    b: *mut u64,
    e: *mut u64,
    c: *mut u64,
}
const _: () = assert!(core::mem::size_of::<PathVec>() == 24);
impl Drop for PathVec {
    fn drop(&mut self) {
        if !self.b.is_null() {
            unsafe { operator_delete(self.b.cast(), self.c as usize - self.b as usize) }
        }
    }
}
impl PathVec {
    /// `push_back` / `emplace_back`: `_M_realloc_insert` doubles the size.
    unsafe fn push(&mut self, v: u64) {
        if self.e == self.c {
            let len = self.e.offset_from(self.b) as usize;
            let new_cap = if len == 0 { 1 } else { 2 * len };
            let nb = operator_new(new_cap * 8) as *mut u64;
            *nb.add(len) = v;
            if len != 0 {
                core::ptr::copy_nonoverlapping(self.b, nb, len);
            }
            if !self.b.is_null() {
                operator_delete(self.b.cast(), self.c as usize - self.b as usize);
            }
            self.b = nb;
            self.e = nb.add(len + 1);
            self.c = nb.add(new_cap);
        } else {
            *self.e = v;
            self.e = self.e.add(1);
        }
    }
}

/// `StableIndex(ColKey col_key, int64_t salt)`: `m_is_column`,
/// `m_is_collection`, the 16-bit column index, the 32-bit salt.
pub(crate) fn stable_index_column(col: i64, salt: i64) -> u64 {
    let is_collection = ((col as u64 >> 22) & 0xff) & (128 + 64 + 32) != 0;
    1 | (is_collection as u64) << 8 | ((col as u64) & 0xffff) << 16 | ((salt as u32 as u64) << 32)
}
/// `StableIndex(int64_t salt)`
fn stable_index_salt(salt: i64) -> u64 {
    (salt as u32 as u64) << 32
}

/// `void parse_transact_log(util::InputStream& is, Handler& handler)`: a
/// `TransactLogParser` on the stack, `parse(is, handler)`, then
/// `handler.parse_complete()` while the parser is still alive.
pub(crate) unsafe fn parse_transact_log<H: InstructionHandler>(input: *mut u8, handler: &mut H) {
    struct Guard(*mut TlParser);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { core::ptr::drop_in_place(self.0) }
        }
    }
    let mut slot = core::mem::MaybeUninit::<TlParser>::uninit();
    TlParser::init(slot.as_mut_ptr(), input);
    let guard = Guard(slot.as_mut_ptr());
    let p = &mut *slot.as_mut_ptr();
    while p.has_next() {
        parse_one(p, handler);
    }
    handler.parse_complete();
    drop(guard);
}

/// `void TransactLogParser::parse_one(InstructionHandler&)`
unsafe fn parse_one<H: InstructionHandler>(p: &mut TlParser, h: &mut H) {
    let instr = match p.read_char() {
        Some(c) => c,
        None => p.error(),
    };
    match instr {
        // instr_Set
        13 => {
            let col = p.read_i64() as i64;
            let key = p.read_i64() as i64;
            h.modify_object(col, key);
        }
        // instr_CreateObject
        11 => {
            let key = p.read_i64() as i64;
            h.create_object(key);
        }
        // instr_RemoveObject
        12 => {
            let key = p.read_i64() as i64;
            h.remove_object(key);
        }
        // instr_SelectTable
        10 => {
            p.read_i32(); // levels (asserted 0 in debug builds only)
            let key = p.read_u32() as u32;
            h.select_table(key);
        }
        // instr_CollectionSet
        32 => {
            let ndx = p.read_u64() as usize;
            h.collection_set(ndx);
        }
        // instr_SetInsert, instr_CollectionInsert
        40 | 31 => {
            let ndx = p.read_u64() as usize;
            h.collection_insert(ndx);
        }
        // instr_CollectionMove
        33 => {
            let from = p.read_u64() as usize;
            let to = p.read_u64() as usize;
            h.collection_move(from, to);
        }
        // instr_SetErase, instr_CollectionErase
        41 | 35 => {
            let ndx = p.read_u64() as usize;
            h.collection_erase(ndx);
        }
        // instr_SetClear, instr_DictionaryClear, instr_CollectionClear
        42 | 44 | 36 => {
            let old_size = p.read_u64() as usize;
            h.collection_clear(old_size);
        }
        // instr_DictionaryInsert / Set / Erase: the type (asserted to be
        // type_String in debug builds only), the skipped key, the index.
        37..=39 => {
            p.read_i32();
            p.skip_string();
            let ndx = p.read_u64() as usize;
            match instr {
                37 => h.collection_insert(ndx),
                38 => h.collection_set(ndx),
                _ => h.collection_erase(ndx),
            }
        }
        // instr_SelectCollection, instr_SelectCollectionByPath
        30 | 45 => {
            let col = p.read_i64() as i64;
            let key = p.read_i64() as i64;
            let nesting_level = if instr == 45 { p.read_u32() as usize } else { 0 };
            let mut path = PathVec { b: null_mut(), e: null_mut(), c: null_mut() };
            path.push(stable_index_column(col, 0));
            for _ in 0..nesting_level {
                let ndx = p.read_i64() as i64;
                path.push(stable_index_salt(ndx));
            }
            h.select_collection(col, key, (&raw const path).cast());
        }
        // instr_InsertColumn
        20 => {
            let col = p.read_i64() as i64;
            h.insert_column(col);
        }
        // instr_EraseColumn
        21 => {
            let col = p.read_i64() as i64;
            h.erase_column(col);
        }
        // instr_RenameColumn
        22 => {
            let col = p.read_i64() as i64;
            h.rename_column(col);
        }
        // instr_InsertGroupLevelTable
        1 => {
            let key = p.read_u32() as u32;
            h.insert_group_level_table(key);
        }
        // instr_EraseGroupLevelTable
        2 => {
            let key = p.read_u32() as u32;
            h.erase_class(key);
        }
        // instr_RenameGroupLevelTable
        3 => {
            let key = p.read_u32() as u32;
            h.rename_class(key);
        }
        // instr_TypedLinkChange
        43 => {
            let col = p.read_i64() as i64;
            let dest = p.read_u32() as u32;
            h.typed_link_change(col, dest);
        }
        // instr_SetDefault (never in a log) and unknown instructions
        _ => p.error(),
    }
}
