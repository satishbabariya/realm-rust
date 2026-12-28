//! `GroupCommitter`: makes a version that is in the file the current one.

use core::mem::offset_of;

use super::windows::WriteWindowMgr;
use crate::abi::layout as L;
use crate::alloc_slab::handle::SlabAlloc;
use crate::db::durability;
use crate::disable_sync_to_disk::get_disable_sync_to_disk;
use crate::file::barrier;
use crate::transaction::Transaction;

/// `SlabAlloc::Header`: the start of a file.
#[repr(C)]
struct Header {
    /// The refs of two top arrays, of which the flags select one.
    top_refs: [u64; 2],
    _mnemonic: [u8; 4],
    /// The file format for each of the top arrays.
    file_formats: [u8; 2],
    _reserved: u8,
    flags: u8,
}
const _: () = {
    assert!(size_of::<Header>() == L::SlabAlloc_Header_SIZE);
    assert!(offset_of!(Header, top_refs) == L::SlabAlloc_Header_m_top_ref);
    assert!(offset_of!(Header, file_formats) == L::SlabAlloc_Header_m_file_format);
    assert!(offset_of!(Header, flags) == L::SlabAlloc_Header_m_flags);
};

/// `GroupCommitter`
#[repr(C)]
pub struct GroupCommitter<'a> {
    group: &'a Transaction,
    alloc: &'a SlabAlloc,
    durability: u16,
    window_mgr: WriteWindowMgr<'a>,
}
const _: () = {
    assert!(size_of::<GroupCommitter>() == L::GroupCommitter_SIZE);
    assert!(offset_of!(GroupCommitter, group) == L::GroupCommitter_m_group);
    assert!(offset_of!(GroupCommitter, alloc) == L::GroupCommitter_m_alloc);
    assert!(offset_of!(GroupCommitter, durability) == L::GroupCommitter_m_durability);
    assert!(offset_of!(GroupCommitter, window_mgr) == L::GroupCommitter_m_window_mgr);
};

impl<'a> GroupCommitter<'a> {
    /// `GroupCommitter(transaction, durability, write_marker)`
    ///
    /// # Safety
    /// `write_marker` must be null, or a `WriteMarker` that exists longer than this.
    pub(crate) unsafe fn new(group: &'a Transaction, durability: u16, write_marker: *mut u8) -> Self {
        let alloc = group.group().slab_alloc();
        // SAFETY: same contract.
        let window_mgr = unsafe { WriteWindowMgr::new(alloc, durability, write_marker) }; // Throws
        GroupCommitter { group, alloc, durability, window_mgr }
    }

    /// `commit(new_top_ref)`: writes all changes to the disk, then the ref to the header, and that to
    /// the disk too.
    ///
    /// # Safety
    /// A file must be attached, for which this thread has the write lock. `new_top_ref` must be from
    /// `GroupWriter::write_group`.
    pub(crate) unsafe fn commit(&mut self, new_top_ref: usize) {
        let to_disk = !get_disable_sync_to_disk() && self.durability != durability::UNSAFE;
        let file_format = self.group.group().file_format_version() as u8;
        let header;
        let new_flags;
        {
            let window = self.window_mgr.window(0, L::SlabAlloc_Header_SIZE); // Throws
            header = window.translate(0).cast::<Header>();
            window.read_barrier(header.cast(), size_of::<Header>()); // Throws
            // SAFETY: same contract. The window has the header, and only this thread writes to it. A
            // reader looks only at the part that the flags select, which stays the same.
            unsafe {
                new_flags = (*header).flags ^ L::SlabAlloc_flags_SelectBit;
                let slot = usize::from(new_flags & L::SlabAlloc_flags_SelectBit != 0);
                let old_format = &raw mut (*header).file_formats[slot];
                if *old_format != file_format {
                    *old_format = file_format;
                }
                (*header).top_refs[slot] = new_top_ref as u64;
            }
            window.write_barrier(header.cast(), size_of::<Header>());
        }
        self.window_mgr.flush_all_mappings(); // Throws
        if to_disk {
            self.window_mgr.sync_all_mappings(); // Throws
            barrier(self.alloc.file()); // Throws
        }

        // The window is still there, because nothing else was mapped.
        let window = self.window_mgr.window(0, L::SlabAlloc_Header_SIZE);
        window.read_barrier(header.cast(), size_of::<Header>()); // Throws
        // SAFETY: as before. This selects the new version.
        let flags = unsafe {
            (*header).flags = new_flags;
            &raw const (*header).flags
        };
        window.write_barrier(flags, 1);
        window.flush(); // Throws
        if to_disk {
            window.sync(); // Throws
            barrier(self.alloc.file()); // Throws
        }
    }
}

// --- C++ names -------------------------------------------------------------------------

/// `GroupCommitter(Transaction&, Durability, WriteMarker*)`
///
/// # Safety
/// `this` must be writable. `write_marker` must be null, or a `WriteMarker` that exists longer than this.
#[export_name = "_ZN5realm14GroupCommitterC2ERNS_11TransactionENS_9DBOptions10DurabilityEPNS_4util11WriteMarkerE"]
pub unsafe extern "C-unwind" fn group_committer_c2<'a>(
    this: *mut GroupCommitter<'a>,
    group: &'a Transaction,
    durability: u32,
    write_marker: *mut u8,
) {
    // SAFETY: same contract.
    unsafe { this.write(GroupCommitter::new(group, durability as u16, write_marker)) } // Throws
}

/// `GroupCommitter(Transaction&, Durability, WriteMarker*)`
///
/// # Safety
/// As for [`group_committer_c2`].
#[export_name = "_ZN5realm14GroupCommitterC1ERNS_11TransactionENS_9DBOptions10DurabilityEPNS_4util11WriteMarkerE"]
pub unsafe extern "C-unwind" fn group_committer_c1<'a>(
    this: *mut GroupCommitter<'a>,
    group: &'a Transaction,
    durability: u32,
    write_marker: *mut u8,
) {
    // SAFETY: same contract.
    unsafe { group_committer_c2(this, group, durability, write_marker) } // Throws
}

/// `~GroupCommitter()`
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm14GroupCommitterD2Ev"]
pub unsafe extern "C" fn group_committer_d2(this: *mut GroupCommitter<'_>) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

/// `~GroupCommitter()`
///
/// # Safety
/// As for [`group_committer_d2`].
#[export_name = "_ZN5realm14GroupCommitterD1Ev"]
pub unsafe extern "C" fn group_committer_d1(this: *mut GroupCommitter<'_>) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

/// `void GroupCommitter::commit(ref_type new_top_ref)`
///
/// # Safety
/// As for [`GroupCommitter::commit`].
#[export_name = "_ZN5realm14GroupCommitter6commitEm"]
pub unsafe extern "C-unwind" fn group_committer_commit(this: &mut GroupCommitter<'_>, new_top_ref: usize) {
    // SAFETY: same contract.
    unsafe { this.commit(new_top_ref) } // Throws
}
