//! A typed handle for `SlabAlloc`, for code that does not reach into its fields.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::mem::{offset_of, MaybeUninit};
use core::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::abi::array::{ArrayCell, LocalArray};
use crate::libstdcxx::StdString;
use crate::rb_tree::RbTree;

/// A part of the file: `std::pair<const ref_type, size_t>`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct FilePart {
    pub(crate) r#ref: usize,
    pub(crate) size: usize,
}

/// `SlabAlloc::Config`: how to open a file.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Config {
    /// The 64 bytes of the key, or null.
    pub(crate) encryption_key: *const u8,
    pub(crate) is_shared: bool,
    pub(crate) read_only: bool,
    pub(crate) no_create: bool,
    pub(crate) skip_validate: bool,
    pub(crate) session_initiator: bool,
    pub(crate) clear_file: bool,
    pub(crate) clear_file_on_error: bool,
    pub(crate) disable_sync: bool,
}
const _: () = {
    assert!(size_of::<Config>() == L::SlabAlloc_Config_SIZE);
    assert!(offset_of!(Config, encryption_key) == L::SlabAlloc_Config_encryption_key);
    assert!(offset_of!(Config, is_shared) == L::SlabAlloc_Config_is_shared);
    assert!(offset_of!(Config, read_only) == L::SlabAlloc_Config_read_only);
    assert!(offset_of!(Config, no_create) == L::SlabAlloc_Config_no_create);
    assert!(offset_of!(Config, skip_validate) == L::SlabAlloc_Config_skip_validate);
    assert!(offset_of!(Config, session_initiator) == L::SlabAlloc_Config_session_initiator);
    assert!(offset_of!(Config, clear_file) == L::SlabAlloc_Config_clear_file);
    assert!(offset_of!(Config, clear_file_on_error) == L::SlabAlloc_Config_clear_file_on_error);
    assert!(offset_of!(Config, disable_sync) == L::SlabAlloc_Config_disable_sync);
};

impl Config {
    pub(crate) const DEFAULT: Self = Config {
        encryption_key: ptr::null(),
        is_shared: false,
        read_only: false,
        no_create: false,
        skip_validate: false,
        session_initiator: false,
        clear_file: false,
        clear_file_on_error: false,
        disable_sync: false,
    };

    /// The functions that get this only read it.
    fn as_ptr(&self) -> *mut u8 {
        (&raw const *self).cast_mut().cast()
    }
}

/// A C++ `SlabAlloc`. A reference to one is a promise that it is constructed and that it stays in
/// place. Other pointers reach it at the same time, so all of it is a cell.
#[repr(C, align(8))]
pub(crate) struct SlabAlloc(UnsafeCell<MaybeUninit<[u8; L::SlabAlloc_SIZE]>>);

impl SlabAlloc {
    /// `SlabAlloc()`
    ///
    /// # Safety
    /// `this` must be writable. The allocator must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self) {
        // SAFETY: same contract.
        unsafe { slab_alloc_c1(this.cast()) } // Throws
    }

    /// `~SlabAlloc()`
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe { slab_alloc_d1(this.cast()) }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.0.get().cast()
    }

    /// `attach_file(path, config, write_observer)`. Returns the ref of the top array, or 0.
    ///
    /// # Safety
    /// The key must be null or have 64 bytes. `write_observer` must be null, or a `WriteObserver`
    /// that exists until this is detached. No node of an attached file is in use.
    pub(crate) unsafe fn attach_file(&self, path: &StdString, config: &mut Config, write_observer: *mut u8) -> usize {
        // `clear_file_on_error` makes this set `clear_file`.
        let config = (&raw mut *config).cast();
        // SAFETY: same contract.
        unsafe { attach_file(self.as_ptr(), (&raw const *path).cast(), config, write_observer) } // Throws
    }

    /// `attach_buffer(data, size)`. Returns the ref of the top array, or 0.
    ///
    /// # Safety
    /// `data` must be readable for `size` bytes until this is detached.
    pub(crate) unsafe fn attach_buffer(&self, data: *const u8, size: usize) -> usize {
        // SAFETY: same contract.
        unsafe { attach_buffer(self.as_ptr(), data, size) } // Throws
    }

    /// `own_buffer()`: frees the attached buffer with this.
    ///
    /// # Safety
    /// The attached buffer must be from `new char[]`, and nothing else frees it.
    pub(crate) unsafe fn own_buffer(&self) {
        // SAFETY: same contract. The mode is at this offset.
        unsafe { self.as_ptr().add(L::SlabAlloc_m_attach_mode).cast::<i32>().write(ATTACH_OWNED_BUFFER) }
    }

    /// `init_in_memory_buffer()`: starts a database in memory.
    pub(crate) fn init_in_memory_buffer(&self) {
        // SAFETY: the allocator is constructed.
        unsafe { init_in_memory_buffer(self.as_ptr()) } // Throws
    }

    /// `is_attached()`
    pub(crate) fn is_attached(&self) -> bool {
        // SAFETY: the allocator is constructed.
        unsafe { is_attached(self.as_ptr()) }
    }

    /// `detach()`
    ///
    /// # Safety
    /// No node of the attached file is used after this.
    pub(crate) unsafe fn detach(&self) {
        // SAFETY: same contract.
        unsafe { slab_alloc_detach(self.as_ptr(), 0) }
    }

    /// `set_read_only(read_only)`
    pub(crate) fn set_read_only(&self, read_only: bool) {
        // SAFETY: the allocator is constructed.
        unsafe { set_read_only(self.as_ptr(), read_only) }
    }

    /// `get_baseline()`
    pub(crate) fn baseline(&self) -> usize {
        // SAFETY: the allocator is constructed, and has the size at this offset.
        unsafe { &*self.as_ptr().add(L::Allocator_m_baseline).cast::<AtomicUsize>() }.load(Ordering::Relaxed)
    }

    /// `get_commit_size()`
    pub(crate) fn commit_size(&self) -> usize {
        // SAFETY: the allocator is constructed, and has the size at this offset.
        unsafe { self.as_ptr().add(L::SlabAlloc_m_commit_size).cast::<usize>().read() }
    }

    /// `get_allocated_size()`
    pub(crate) fn allocated_size(&self) -> usize {
        // SAFETY: the allocator is constructed.
        unsafe { get_allocated_size(self.as_ptr()) }
    }

    /// `get_file()`: the attached file.
    pub(crate) fn file(&self) -> &File {
        // SAFETY: the allocator is constructed, and has the file.
        unsafe { &*get_file(self.as_ptr()).cast() }
    }

    /// Calls `f` with `get_file_path_for_assertions()`.
    pub(crate) fn with_file_path<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        // SAFETY: the function constructs the string.
        unsafe {
            crate::to_string::with_built_string(
                |path| {
                    crate::file::get_path(path, self.file()); // Throws
                },
                f,
            ) // Throws
        }
    }

    /// `get_file_size()`: also if the file is in memory.
    pub(crate) fn file_size(&self) -> usize {
        if self.attach_mode() == ATTACH_SHARED_FILE {
            return file_get_size(self.file()) as usize; // Throws
        }
        // SAFETY: the allocator is constructed, and has the size at this offset.
        unsafe { *m_virtual_file_size(self.as_ptr()) }
    }

    fn attach_mode(&self) -> i32 {
        // SAFETY: the allocator is constructed, and has the mode at this offset.
        unsafe { *m_attach_mode(self.as_ptr()) }
    }

    /// `is_in_memory()`
    pub(crate) fn is_in_memory(&self) -> bool {
        self.attach_mode() == ATTACH_HEAP
    }

    /// `get_total_size()`: that of the file and all slabs.
    pub(crate) fn total_size(&self) -> usize {
        // SAFETY: the allocator is constructed.
        unsafe { get_total_size(self.as_ptr()) }
    }

    /// `find_section_in_range(start, free_size, size)`: the first place in `[start, start + free_size)`
    /// for `size` bytes that are all in one section.
    pub(crate) fn find_section_in_range(start: usize, free_size: usize, size: usize) -> Option<usize> {
        let end = start.wrapping_add(free_size);
        let mut position = start;
        while position.wrapping_add(size) <= end {
            let section_end = get_upper_section_boundary(position);
            if position.wrapping_add(size) <= section_end {
                return Some(position);
            }
            position = section_end;
        }
        None
    }

    /// `resize_file(size)`
    pub(crate) fn resize_file(&self, size: usize) {
        // SAFETY: the allocator is constructed.
        unsafe { resize_file(self.as_ptr(), size) } // Throws
    }

    /// `translate_memory_pos(ref)`: where a part of a file in memory is.
    pub(crate) fn translate_memory_pos(&self, r#ref: usize) -> *mut u8 {
        assert!(self.is_in_memory());
        // SAFETY: the allocator is constructed, and has the file in memory.
        unsafe { translate_memory_pos(self.as_ptr(), r#ref) }
    }

    /// `consolidate_free_read_only()`: how many parts of the file this transaction made free. Throws
    /// if memory ran out before.
    pub(crate) fn consolidate_free_read_only(&self) -> usize {
        // SAFETY: the allocator is constructed.
        unsafe { consolidate_free_read_only(self.as_ptr()) } // Throws
    }

    /// `get_free_read_only()`: the parts of the file that this transaction made free, by ref. Throws
    /// if memory ran out before.
    pub(crate) fn free_read_only(&self) -> impl Iterator<Item = FilePart> + '_ {
        // SAFETY: the allocator is constructed, and has the `std::map`. The iterator copies from it.
        // A node that is freed can change it, but the writer frees none while it uses this.
        let parts = unsafe { &*get_free_read_only(self.as_ptr()).cast::<RbTree<FilePart>>() }; // Throws
        parts.iter().copied()
    }

    /// `get_committed_file_format_version()`. Something must be attached.
    pub(crate) fn committed_file_format_version(&self) -> i32 {
        assert!(self.is_attached());
        // SAFETY: the allocator is constructed and attached.
        unsafe { get_committed_file_format_version(self.as_ptr()) }
    }

    /// `convert_from_streaming_form(top_ref)`. A file must be attached.
    ///
    /// # Safety
    /// This process must be the only one that has the file open, and `top_ref` must be its top ref.
    pub(crate) unsafe fn convert_from_streaming_form(&self, top_ref: usize) {
        // SAFETY: same contract.
        unsafe { convert_from_streaming_form(self.as_ptr(), top_ref) } // Throws
    }

    /// `align_filesize_for_mmap(top_ref, config)`: true if the size of the file changed, so that it
    /// must be attached again.
    ///
    /// # Safety
    /// As for [`convert_from_streaming_form`](Self::convert_from_streaming_form).
    pub(crate) unsafe fn align_filesize_for_mmap(&self, top_ref: usize, config: &Config) -> bool {
        // SAFETY: same contract.
        unsafe { align_filesize_for_mmap(self.as_ptr(), top_ref, config.as_ptr()) } // Throws
    }

    /// `update_reader_view(file_size)`: maps the file up to this size.
    pub(crate) fn update_reader_view(&self, file_size: usize) {
        // SAFETY: the allocator is constructed.
        unsafe { update_reader_view(self.as_ptr(), file_size) } // Throws
    }

    /// `init_mapping_management(currently_live_version)`
    pub(crate) fn init_mapping_management(&self, currently_live_version: u64) {
        // SAFETY: the allocator is constructed.
        unsafe { init_mapping_management(self.as_ptr(), currently_live_version) }
    }

    /// `purge_old_mappings(oldest_live_version, youngest_live_version)`
    ///
    /// # Safety
    /// No transaction may use a version before the oldest one.
    pub(crate) unsafe fn purge_old_mappings(&self, oldest_live_version: u64, youngest_live_version: u64) {
        // SAFETY: same contract.
        unsafe { purge_old_mappings_export(self.as_ptr(), oldest_live_version, youngest_live_version) } // Throws
    }

    /// `reset_free_space_tracking()`: forgets all memory that is not in the file.
    ///
    /// # Safety
    /// No node that is not in the file is used after this.
    pub(crate) unsafe fn reset_free_space_tracking(&self) {
        // SAFETY: same contract.
        unsafe { reset_free_space_tracking(self.as_ptr()) } // Throws
    }

    /// Calls `f` with the top array at `top_ref`. If that is 0, the array is not attached.
    ///
    /// # Safety
    /// `top_ref` must be 0 or the ref of an array in the attached file.
    pub(crate) unsafe fn with_top_array<R>(&self, top_ref: usize, f: impl FnOnce(&ArrayCell) -> R) -> R {
        // SAFETY: same contract.
        let top = unsafe {
            let top = LocalArray::new(self.as_ptr());
            if top_ref != 0 {
                top.as_ptr().init_from_ref(top_ref);
            }
            top
        };
        f(&top) // Throws
    }
}
