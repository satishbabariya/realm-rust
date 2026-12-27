//! Port of `realm/history.cpp`: `make_in_realm_history()` and the two
//! classes of its anonymous namespace, `InRealmHistoryImpl` (a
//! `Replication`) and `InRealmHistory` (an `_impl::History`).
//!
//! This is the history every trace writes: each commit stores its changeset
//! (the transaction log the `Replication` encoder produced) as one entry of a
//! `BinaryColumn` B+-tree whose root is slot `s_hist_ref_ndx` (8) of the
//! group's top array. Old entries are trimmed with
//! `set_oldest_bound_version`. The column, its leaves and every byte stored in
//! it are produced by already-ported code (`bplustree.rs`, `array_binary.rs`);
//! this unit decides *when* the column is created, attached and parented, and
//! which history type/schema version `Group::prepare_top_for_history` records
//! (`hist_InRealm` = 2, schema version 1, file ident 0).
//!
//! `history.cpp.o` was the first archive member that emits the inline members, vtable and typeinfo
//! of `BinaryColumn` and the typeinfo of `_impl::History`, so they are defined in `history/`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use core::ptr::{from_ref, null};

mod column;
pub(crate) mod handle;

use crate::abi::layout as L;
use crate::abi::vtable::{address_point, Slot};
use crate::bplustree::{base_create, base_init_from_ref};
use crate::bpt::Tree;
use crate::collection_parent::elem::BinE;
use crate::column_binary::BinaryIterator;
use crate::cxx::{operator_delete, operator_new};

use crate::replication::base::ReplicationBase;
use crate::replication::{initialize as replication_initialize, REPLICATION_TYPEINFO, REPLICATION_VTABLE};
use crate::types::{BinaryData, StringData};
use column::ColumnBox;
use handle::{HistoryBase, HistoryRef, HISTORY_TYPEINFO};

const HISTORY_SCHEMA_VERSION: i32 = 1;

/// The typeinfo of a class with one public base.
const fn si_class_typeinfo(name: *const u8, base: *const u8) -> [Slot; 3] {
    extern "C" {
        #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
        static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    }
    [Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)), Slot(name), Slot(base)]
}

/// The index in a vtable of the slot at this offset from the vptr.
const fn slot(offset: usize) -> usize {
    offset / size_of::<Slot>() + 2
}

// --- InRealmHistory -------------------------------------------------------------

/// `InRealmHistory`. Only this module uses its members. Its changesets are those of the versions
/// from `base_version` on.
#[repr(C)]
struct InRealmHistory {
    base: HistoryBase,
    /// Null or a valid allocator that outlives the history.
    alloc: Cell<*const u8>,
    base_version: Cell<u64>,
    size: Cell<usize>,
    changesets: Cell<Option<ColumnBox>>,
}
const _: () = assert!(size_of::<InRealmHistory>() == 0x38);

impl InRealmHistory {
    /// `InRealmHistory()`, then `initialize(alloc)`.
    ///
    /// # Safety
    /// `alloc` must be null or a valid allocator that outlives the history.
    unsafe fn new(alloc: *const u8) -> Self {
        InRealmHistory {
            base: HistoryBase::new(address_point(&IN_REALM_HISTORY_VTABLE)),
            alloc: Cell::new(alloc),
            base_version: Cell::new(0),
            size: Cell::new(0),
            changesets: Cell::new(None),
        }
    }

    /// The column, which must not be replaced while the result is in use.
    fn changesets(&self) -> Option<&ColumnBox> {
        // SAFETY: no caller replaces the column while it uses this.
        unsafe { (*self.changesets.as_ptr()).as_ref() }
    }

    /// Makes a column whose parent is the group, if there is one.
    fn new_column(&self) {
        // SAFETY: the allocator outlives this.
        let column = unsafe { ColumnBox::new(self.alloc.get()) }; // Throws
        self.changesets.set(Some(column));
    }

    /// Makes the group the parent of the column, if there are both.
    fn adopt_column(&self) {
        if let (Some(group), Some(column)) = (self.base.group(), self.changesets()) {
            // SAFETY: a history is only used while its group is valid.
            unsafe { group.set_history_parent(column.tree_ref()) }
        }
    }

    /// `update_from_ref_and_version(ref, version)`
    ///
    /// # Safety
    /// `ref` must be 0 or that of a `BinaryColumn` in the allocator.
    unsafe fn update(&self, r#ref: usize, version: u64) {
        if r#ref == 0 {
            self.base_version.set(version);
            self.size.set(0);
            drop(self.changesets.take());
            return;
        }
        if self.changesets().is_none() {
            self.new_column(); // Throws
            self.adopt_column();
        }
        let column = self.changesets().expect("there is one now").tree_ref();
        // SAFETY: same contract.
        unsafe { base_init_from_ref(column, r#ref) }; // Throws
        self.size.set(column.len());
        self.base_version.set(version.wrapping_sub(column.len() as u64));
    }

    /// `ensure_updated(version)`, then `add_changeset(changeset)` with its `prepare_for_write()`.
    /// Returns the new version.
    ///
    /// # Safety
    /// The group must be in a write transaction, and be at `version`. The changeset must be
    /// readable, and not be in the column.
    unsafe fn add_changeset(&self, changeset: BinaryData, version: u64) -> u64 {
        // SAFETY: same contract.
        unsafe {
            let this = HistoryRef::from_ptr(from_ref(self).cast_mut().cast()).expect("a reference is not null");
            this.ensure_updated(version); // Throws
        }
        if self.changesets().is_none() {
            self.new_column(); // Throws
            let group = self.base.group().expect("a history in a write transaction has a group");
            group.prepare_top_for_history(L::Replication_hist_InRealm, HISTORY_SCHEMA_VERSION, 0); // Throws
            self.adopt_column();
            base_create(self.changesets().expect("there is one now").tree_ref()); // Throws
        }
        // `BinaryColumn::add` stores a null changeset as an empty one.
        let data = if changeset.is_null() { c"".as_ptr().cast() } else { changeset.data };
        let changeset = StringData { data, size: changeset.size };
        let column = self.changesets().expect("there is one now").tree();
        // SAFETY: same contract.
        unsafe { column.insert(column.len(), changeset) }; // Throws
        self.size.set(self.size.get() + 1);
        self.base_version.get().wrapping_add(self.size.get() as u64)
    }
}

/// # Safety
/// `this` must be constructed, and is not used again.
unsafe extern "C-unwind" fn history_d1(this: *mut InRealmHistory) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

/// # Safety
/// As for [`history_d1`]. It must be from `operator new`.
unsafe extern "C-unwind" fn history_d0(this: *mut InRealmHistory) {
    // SAFETY: same contract.
    unsafe {
        history_d1(this);
        operator_delete(this.cast(), size_of::<InRealmHistory>());
    }
}

/// # Safety
/// As for [`InRealmHistory::update`].
unsafe extern "C-unwind" fn update_from_ref_and_version(this: &InRealmHistory, r#ref: usize, version: u64) {
    // SAFETY: same contract.
    unsafe { this.update(r#ref, version) } // Throws
}

/// `void update_from_parent(version_type)`
///
/// # Safety
/// The group must be at this version.
unsafe extern "C-unwind" fn update_from_parent(this: &InRealmHistory, version: u64) {
    let group = this.base.group().expect("the parent of a history is its group");
    // SAFETY: same contract. The group has the ref of its history.
    unsafe { this.update(group.history_ref(), version) } // Throws
}

/// `void get_changesets(version_type, version_type, BinaryIterator*) const noexcept`
///
/// # Safety
/// `buffer` must be writable for one iterator for each version from `begin` to `end`. The history
/// must have these, and must not change while the iterators are in use.
unsafe extern "C" fn get_changesets<'a>(
    this: &'a InRealmHistory,
    begin: u64,
    end: u64,
    buffer: *mut BinaryIterator<'a>,
) {
    let Some(column) = this.changesets() else { return };
    let len = end.wrapping_sub(begin) as usize;
    let first = begin.wrapping_sub(this.base_version.get()) as usize;
    for ndx in 0..len {
        // SAFETY: same contract. The column has this changeset.
        unsafe { buffer.add(ndx).write(BinaryIterator::new(column.tree(), first + ndx)) }
    }
}

/// `void set_oldest_bound_version(version_type)`: erases the changesets up to that version.
extern "C-unwind" fn set_oldest_bound_version(this: &InRealmHistory, version: u64) {
    let len = version.saturating_sub(this.base_version.get());
    if len == 0 {
        return;
    }
    let column: Tree<'_, BinE> = this.changesets().expect("the history has this version").tree();
    for _ in 0..len {
        column.erase(0); // Throws
    }
    this.base_version.set(version);
    this.size.set(this.size.get().wrapping_sub(len as usize));
}

/// `void verify() const`: does nothing in a release build.
extern "C" fn verify(_this: &InRealmHistory) {}

/// `void set_group(Group*, bool updated)`
///
/// # Safety
/// As for [`HistoryBase::set_group`].
unsafe extern "C-unwind" fn set_group(this: &InRealmHistory, group: *mut u8, updated: u32) {
    // SAFETY: same contract.
    unsafe { this.base.set_group(group, updated as u8 != 0) };
    this.adopt_column();
}

static IN_REALM_HISTORY_TYPEINFO: [Slot; 3] =
    si_class_typeinfo(c"*N12_GLOBAL__N_114InRealmHistoryE".as_ptr().cast(), HISTORY_TYPEINFO.as_ptr().cast());

/// `vtable for (anonymous namespace)::InRealmHistory`
static IN_REALM_HISTORY_VTABLE: [Slot; 11] = {
    let mut slots = [Slot(null()); 11];
    slots[1] = Slot(IN_REALM_HISTORY_TYPEINFO.as_ptr().cast());
    slots[slot(0x00)] = Slot(history_d1 as *const u8);
    slots[slot(0x08)] = Slot(history_d0 as *const u8);
    slots[slot(handle::UPDATE_FROM_REF_AND_VERSION)] = Slot(update_from_ref_and_version as *const u8);
    slots[slot(handle::UPDATE_FROM_PARENT)] = Slot(update_from_parent as *const u8);
    slots[slot(handle::GET_CHANGESETS)] = Slot(get_changesets as *const u8);
    slots[slot(handle::SET_OLDEST_BOUND_VERSION)] = Slot(set_oldest_bound_version as *const u8);
    slots[slot(handle::VERIFY)] = Slot(verify as *const u8);
    slots[slot(handle::NO_PENDING_LOCAL_CHANGES)] = Slot(handle::default_no_pending_local_changes as *const u8);
    slots[slot(handle::SET_GROUP)] = Slot(set_group as *const u8);
    slots
};

// --- InRealmHistoryImpl ---------------------------------------------------------

/// `InRealmHistoryImpl`: the `Replication`, and the history that it writes to. The functions get a
/// pointer, because the caller can have others to the `Replication` part.
#[repr(C)]
struct InRealmHistoryImpl {
    replication: ReplicationBase,
    history: InRealmHistory,
}
const _: () = assert!(size_of::<InRealmHistoryImpl>() == 0xd0);

/// # Safety
/// `this` must be constructed, and is not used again.
unsafe extern "C-unwind" fn impl_d1(this: *mut InRealmHistoryImpl) {
    // SAFETY: same contract. The members go before the base.
    unsafe {
        (&raw mut (*this).history).drop_in_place();
        ReplicationBase::destroy(&raw mut (*this).replication);
    }
}

/// # Safety
/// As for [`impl_d1`]. It must be from `operator new`.
unsafe extern "C-unwind" fn impl_d0(this: *mut InRealmHistoryImpl) {
    // SAFETY: same contract.
    unsafe {
        impl_d1(this);
        operator_delete(this.cast(), size_of::<InRealmHistoryImpl>());
    }
}

/// `void initialize(DB&)`
///
/// # Safety
/// `this` and `db` must be constructed. The database must outlive this.
unsafe extern "C-unwind" fn impl_initialize(this: *mut InRealmHistoryImpl, db: *mut u8) {
    replication_initialize(this.cast(), db);
    // SAFETY: same contract. The database has its allocator at this offset.
    unsafe {
        let history = &(*this).history;
        history.alloc.set(db.add(L::DB_m_alloc));
        history.base_version.set(0);
        history.size.set(0);
        drop(history.changesets.take());
    }
}

extern "C" fn impl_get_history_type(_this: *mut InRealmHistoryImpl) -> i32 {
    L::Replication_hist_InRealm
}
extern "C" fn impl_get_history_schema_version(_this: *mut InRealmHistoryImpl) -> i32 {
    HISTORY_SCHEMA_VERSION
}
extern "C" fn impl_is_upgradable_history_schema(_this: *mut InRealmHistoryImpl, _stored: i32) -> bool {
    true
}
extern "C" fn impl_upgrade_history_schema(_this: *mut InRealmHistoryImpl, _stored: i32) {}

/// `_impl::History* _get_history_write()`
///
/// # Safety
/// `this` must be constructed.
unsafe extern "C" fn impl_get_history_write(this: *mut InRealmHistoryImpl) -> *mut InRealmHistory {
    // SAFETY: same contract.
    unsafe { &raw mut (*this).history }
}

/// `std::unique_ptr<_impl::History> _create_history_read()`
///
/// # Safety
/// `this` must be constructed, and `ret` writable.
unsafe extern "C-unwind" fn impl_create_history_read(
    ret: *mut *mut InRealmHistory,
    this: *mut InRealmHistoryImpl,
) -> *mut *mut InRealmHistory {
    // SAFETY: same contract. The block has the size of the history.
    unsafe {
        let history = operator_new(size_of::<InRealmHistory>()).cast::<InRealmHistory>(); // Throws
        history.write(InRealmHistory::new((*this).history.alloc.get()));
        ret.write(history);
    }
    ret
}

/// `version_type prepare_changeset(const char* data, size_t size, version_type orig_version)`
///
/// # Safety
/// As for [`InRealmHistory::add_changeset`].
unsafe extern "C-unwind" fn impl_prepare_changeset(
    this: *mut InRealmHistoryImpl,
    changeset: BinaryData,
    orig_version: u64,
) -> u64 {
    // SAFETY: same contract.
    unsafe { (*this).history.add_changeset(changeset, orig_version) } // Throws
}

static IMPL_TYPEINFO: [Slot; 3] =
    si_class_typeinfo(c"*N12_GLOBAL__N_118InRealmHistoryImplE".as_ptr().cast(), REPLICATION_TYPEINFO.as_ptr().cast());

/// `vtable for (anonymous namespace)::InRealmHistoryImpl`: that of `Replication` with these
/// overrides.
static IMPL_VTABLE: [Slot; 41] = {
    let mut slots = REPLICATION_VTABLE;
    slots[1] = Slot(IMPL_TYPEINFO.as_ptr().cast());
    slots[slot(0x00)] = Slot(impl_d1 as *const u8);
    slots[slot(0x08)] = Slot(impl_d0 as *const u8);
    slots[slot(0xe8)] = Slot(impl_initialize as *const u8);
    slots[slot(0xf0)] = Slot(impl_get_history_type as *const u8);
    slots[slot(0xf8)] = Slot(impl_get_history_schema_version as *const u8);
    slots[slot(0x100)] = Slot(impl_is_upgradable_history_schema as *const u8);
    slots[slot(0x108)] = Slot(impl_upgrade_history_schema as *const u8);
    slots[slot(0x110)] = Slot(impl_get_history_write as *const u8);
    slots[slot(0x118)] = Slot(impl_create_history_read as *const u8);
    slots[slot(0x128)] = Slot(impl_prepare_changeset as *const u8);
    slots
};

/// `std::unique_ptr<Replication> realm::make_in_realm_history()`
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZN5realm21make_in_realm_historyEv"]
pub unsafe extern "C-unwind" fn make_in_realm_history(ret: *mut *mut u8) -> *mut *mut u8 {
    // SAFETY: same contract. The block has the size of the object. The history gets its allocator
    // in `initialize`.
    unsafe {
        let this = operator_new(size_of::<InRealmHistoryImpl>()).cast::<InRealmHistoryImpl>(); // Throws
        ReplicationBase::construct(&raw mut (*this).replication, address_point(&IMPL_VTABLE));
        (&raw mut (*this).history).write(InRealmHistory::new(null()));
        ret.write(this.cast());
    }
    ret
}
