//! `_impl::History`: the base class of the histories, for the code that uses one through its
//! virtual functions, and its typeinfo.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use core::marker::PhantomData;
use core::mem::offset_of;
use core::ptr::{null_mut, NonNull};

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::abi::vtable::Slot;
use crate::column_binary::BinaryIterator;
use crate::group::handle::Group;

/// The members of `_impl::History`.
#[repr(C)]
pub(super) struct HistoryBase {
    vptr: *const u8,
    group: Cell<*mut u8>,
    updated: Cell<bool>,
}
const _: () = {
    assert!(size_of::<HistoryBase>() == L::History_SIZE);
    assert!(offset_of!(HistoryBase, group) == L::History_m_group);
    assert!(offset_of!(HistoryBase, updated) == L::History_m_updated);
};

impl HistoryBase {
    pub(super) fn new(vptr: *const u8) -> Self {
        HistoryBase { vptr, group: Cell::new(null_mut()), updated: Cell::new(false) }
    }

    /// The group of the transaction.
    pub(super) fn group(&self) -> Option<&Group> {
        // SAFETY: `set_group` requires the group to be valid while the history is in use.
        unsafe { Group::from_ptr(self.group.get()) }
    }

    /// `History::set_group(group, updated)`
    ///
    /// # Safety
    /// As for [`HistoryRef::set_group`].
    pub(super) unsafe fn set_group(&self, group: *mut u8, updated: bool) {
        self.group.set(group);
        self.updated.set(updated);
    }
}

/// An `_impl::History*`: a constructed history of a derived class, that lives in place during `'a`.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub(crate) struct HistoryRef<'a>(NonNull<HistoryBase>, PhantomData<&'a HistoryBase>);

/// The offsets of the virtual functions from the vptr.
pub(super) const UPDATE_FROM_REF_AND_VERSION: usize = 0x10;
pub(super) const UPDATE_FROM_PARENT: usize = 0x18;
pub(super) const GET_CHANGESETS: usize = 0x20;
pub(super) const SET_OLDEST_BOUND_VERSION: usize = 0x28;
pub(super) const VERIFY: usize = 0x30;
pub(super) const NO_PENDING_LOCAL_CHANGES: usize = 0x38;
pub(super) const SET_GROUP: usize = 0x40;

impl<'a> HistoryRef<'a> {
    /// # Safety
    /// `history` must be null or point to a history, as described above.
    pub(crate) unsafe fn from_ptr(history: *mut u8) -> Option<Self> {
        NonNull::new(history.cast()).map(|history| HistoryRef(history, PhantomData))
    }

    pub(crate) fn as_ptr(self) -> *mut u8 {
        self.0.as_ptr().cast()
    }

    /// `update_from_ref_and_version(ref, version)`: attaches it to the history of a snapshot.
    ///
    /// # Safety
    /// `ref` must be 0 or that of the history in the snapshot of this version.
    pub(crate) unsafe fn update_from_ref_and_version(self, r#ref: usize, version: u64) {
        type Update = unsafe extern "C-unwind" fn(*mut u8, usize, u64);
        // SAFETY: same contract. The slot has this signature.
        unsafe { vtable_fn::<Update>(self.as_ptr(), UPDATE_FROM_REF_AND_VERSION)(self.as_ptr(), r#ref, version) }
        // Throws
    }

    /// `ensure_updated(version)`: attaches it to the history of its group once.
    ///
    /// # Safety
    /// It must have a group, which must be at this version.
    pub(crate) unsafe fn ensure_updated(self, version: u64) {
        type Update = unsafe extern "C-unwind" fn(*mut u8, u64);
        // SAFETY: same contract. The slot has this signature.
        unsafe {
            let base = self.0.as_ref();
            if !base.updated.get() {
                vtable_fn::<Update>(self.as_ptr(), UPDATE_FROM_PARENT)(self.as_ptr(), version); // Throws
                base.updated.set(true);
            }
        }
    }

    /// `get_changesets(begin, end, buffer)`: the changesets from version `begin` on, one for each
    /// element of `buffer`.
    ///
    /// # Safety
    /// The history must have them, and must not change during `'a`.
    pub(crate) unsafe fn get_changesets(self, begin: u64, buffer: &mut [BinaryIterator<'a>]) {
        type GetChangesets = unsafe extern "C" fn(*mut u8, u64, u64, *mut BinaryIterator);
        let end = begin.wrapping_add(buffer.len() as u64);
        // SAFETY: same contract. The slot has this signature.
        unsafe {
            let get = vtable_fn::<GetChangesets>(self.as_ptr(), GET_CHANGESETS);
            get(self.as_ptr(), begin, end, buffer.as_mut_ptr());
        }
    }

    /// `set_oldest_bound_version(version)`
    ///
    /// # Safety
    /// Its group must be in a write transaction, and the history must have this version.
    pub(crate) unsafe fn set_oldest_bound_version(self, version: u64) {
        type SetVersion = unsafe extern "C-unwind" fn(*mut u8, u64);
        // SAFETY: same contract. The slot has this signature.
        unsafe { vtable_fn::<SetVersion>(self.as_ptr(), SET_OLDEST_BOUND_VERSION)(self.as_ptr(), version) } // Throws
    }

    /// `no_pending_local_changes(version)`
    pub(crate) fn no_pending_local_changes(self, version: u64) -> bool {
        type NoPending = unsafe extern "C-unwind" fn(*mut u8, u64) -> bool;
        // SAFETY: the history is valid. The slot has this signature.
        unsafe { vtable_fn::<NoPending>(self.as_ptr(), NO_PENDING_LOCAL_CHANGES)(self.as_ptr(), version) } // Throws
    }

    /// `set_group(group, updated)`
    ///
    /// # Safety
    /// `group` must be a constructed `Group` that stays valid until the history gets another one or
    /// is not used again.
    pub(crate) unsafe fn set_group(self, group: *mut u8, updated: bool) {
        type SetGroup = unsafe extern "C-unwind" fn(*mut u8, *mut u8, bool);
        // SAFETY: same contract. The slot has this signature.
        unsafe { vtable_fn::<SetGroup>(self.as_ptr(), SET_GROUP)(self.as_ptr(), group, updated) } // Throws
    }
}

/// A `std::unique_ptr<_impl::History>` that is not null.
#[repr(transparent)]
pub(crate) struct OwnedHistory(HistoryRef<'static>);
const _: () = assert!(size_of::<Option<OwnedHistory>>() == 8);

impl OwnedHistory {
    /// # Safety
    /// `history` must be null or a history from `new`, which this owns now.
    pub(crate) unsafe fn from_raw(history: *mut u8) -> Option<Self> {
        // SAFETY: same contract. The history lives until this is dropped.
        unsafe { HistoryRef::from_ptr(history) }.map(OwnedHistory)
    }

    pub(crate) fn as_ref(&self) -> HistoryRef<'_> {
        self.0
    }
}

impl Drop for OwnedHistory {
    fn drop(&mut self) {
        type Delete = unsafe extern "C-unwind" fn(*mut u8);
        const DELETE: usize = 8;
        // SAFETY: this owns the history. The deleting destructor is the second function.
        unsafe { vtable_fn::<Delete>(self.0.as_ptr(), DELETE)(self.0.as_ptr()) }
    }
}

/// `bool History::no_pending_local_changes(version_type) const`
#[export_name = "_ZNK5realm5_impl7History24no_pending_local_changesEm"]
pub extern "C" fn default_no_pending_local_changes(_this: *const u8, _version: u64) -> bool {
    true
}

#[export_name = "_ZTSN5realm5_impl7HistoryE"]
pub static HISTORY_TYPEINFO_NAME: [u8; 23] = *b"N5realm5_impl7HistoryE\0";

#[export_name = "_ZTIN5realm5_impl7HistoryE"]
pub static HISTORY_TYPEINFO: [Slot; 2] = {
    extern "C" {
        #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
        static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    }
    [
        Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(HISTORY_TYPEINFO_NAME.as_ptr()),
    ]
};
