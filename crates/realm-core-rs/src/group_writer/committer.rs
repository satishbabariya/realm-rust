//! `GroupCommitter`: makes a version that is in the file the current one.

use std::sync::Arc;

use super::windows::WriteWindowMgr;
use crate::error::OrThrow;
use crate::abi::layout as L;
use crate::alloc_slab::{Header, SlabAlloc};
use crate::db::{durability, WriteMonitor};
use crate::file::barrier;
use crate::transaction::Transaction;

/// `GroupCommitter`
pub struct GroupCommitter<'a> {
    group: &'a Transaction,
    alloc: &'a SlabAlloc,
    durability: u16,
    window_mgr: WriteWindowMgr<'a>,
}

impl<'a> GroupCommitter<'a> {
    /// `GroupCommitter(transaction, durability, monitor)`
    pub(crate) fn new(group: &'a Transaction, durability: u16, monitor: Option<&Arc<WriteMonitor>>) -> Self {
        let alloc = group.group().slab_alloc();
        let window_mgr = WriteWindowMgr::new(alloc, durability, monitor); // Throws
        GroupCommitter { group, alloc, durability, window_mgr }
    }

    /// `commit(new_top_ref)`: writes all changes to the disk, then the ref to the header, and that to
    /// the disk too.
    ///
    /// # Safety
    /// A file must be attached, for which this thread has the write lock. `new_top_ref` must be from
    /// `GroupWriter::write_group`.
    pub(crate) unsafe fn commit(&mut self, new_top_ref: usize) {
        let to_disk = self.durability != durability::UNSAFE;
        let file_format = self.group.group().file_format_version() as u8;
        let header;
        let new_flags;
        {
            let window = self.window_mgr.window(0, size_of::<Header>()); // Throws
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
            barrier(self.alloc.file()).or_throw();
        }

        // The window is still there, because nothing else was mapped.
        let window = self.window_mgr.window(0, size_of::<Header>());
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
            barrier(self.alloc.file()).or_throw();
        }
    }
}
