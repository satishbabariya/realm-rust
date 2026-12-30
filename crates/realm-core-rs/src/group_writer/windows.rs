//! `WriteWindowMgr`: the parts of the file that a commit has in memory to write to them.

use core::mem::offset_of;

use crate::abi::layout as L;
use crate::alloc_slab::SlabAlloc;
use crate::cxx::noexcept;
use crate::db::durability;
use crate::file::{get_size, File, MapBase};
use crate::libstdcxx::{CxxBox, Movable, OwnedVec, StdVec};

/// `WriteWindowMgr::MapWindow`: a part of the file in memory. Its destructor writes it to the disk.
#[repr(C)]
pub struct MapWindow {
    map: MapBase,
    base_ref: usize,
    alignment: usize,
}
const _: () = {
    assert!(size_of::<MapWindow>() == L::FileMapChar_SIZE + 16);
    assert!(size_of::<MapBase>() == L::FileMapChar_SIZE);
};
// SAFETY: a map has no pointer to itself, and an encrypted mapping has only the address of the memory.
unsafe impl Movable for MapWindow {}

/// The start of the block with `ref`. The alignment must be a power of 2.
fn align_down(r#ref: usize, alignment: usize) -> usize {
    r#ref & !alignment.wrapping_sub(1)
}

/// How much to map at `base_ref`, so that `[start_ref, start_ref + size)` is in it: a whole block if
/// possible, but nothing after the end of the file.
fn window_size(file: &File, base_ref: usize, alignment: usize, start_ref: usize, size: usize) -> usize {
    let wanted = start_ref.wrapping_add(size).wrapping_sub(base_ref).max(alignment);
    let file_size = get_size(file) as usize; // Throws
    wanted.min(file_size.wrapping_sub(base_ref))
}

impl MapWindow {
    /// `MapWindow(alignment, file, start_ref, size, write_marker)`
    ///
    /// # Safety
    /// `write_marker` must be null, or a `WriteMarker` that exists longer than this.
    unsafe fn new(alignment: usize, file: &File, start_ref: usize, size: usize, write_marker: *mut u8) -> Self {
        let base_ref = align_down(start_ref, alignment);
        let window_size = window_size(file, base_ref, alignment, start_ref, size); // Throws
        let mut map = MapBase::new();
        map.map(file, L::File_access_ReadWrite, window_size, base_ref as i64); // Throws
        if let Some(mapping) = map.encryption() {
            // SAFETY: same contract. The map owns the mapping.
            unsafe { mapping.set_marker(write_marker) }
        }
        MapWindow { map, base_ref, alignment }
    }

    /// `matches(start_ref, size)`: whether that part of the file is in this window.
    fn matches(&self, start_ref: usize, size: usize) -> bool {
        start_ref >= self.base_ref
            && start_ref.wrapping_add(size) <= self.base_ref.wrapping_add(self.map.len())
    }

    /// `extends_to_match(file, start_ref, size)`: makes this window larger, if that part of the file is
    /// in its block. This is better than a new window, because the disk is slow to get each window.
    fn extends_to_match(&mut self, file: &File, start_ref: usize, size: usize) -> bool {
        if align_down(start_ref, self.alignment) != self.base_ref {
            return false;
        }
        let window_size = window_size(file, self.base_ref, self.alignment, start_ref, size); // Throws
        self.map.sync(); // Throws
        self.map.unmap();
        self.map.map(file, L::File_access_ReadWrite, window_size, self.base_ref as i64); // Throws
        true
    }

    /// `flush()`
    pub(super) fn flush(&self) {
        self.map.flush(); // Throws
    }

    /// `sync()`
    pub(super) fn sync(&self) {
        self.flush(); // Throws
        self.map.sync(); // Throws
    }

    /// `translate(ref)`: the address of a part of the file in this window.
    pub(super) fn translate(&self, r#ref: usize) -> *mut u8 {
        self.map.addr().wrapping_add(r#ref.wrapping_sub(self.base_ref))
    }

    /// `encryption_read_barrier(start, size)`: decrypts what is there, which will be written to.
    pub(super) fn read_barrier(&self, start: *const u8, size: usize) {
        if let Some(mapping) = self.map.encryption() {
            mapping.read_barrier(start, size, true); // Throws
        }
    }

    /// `encryption_write_barrier(start, size)`: call this after a change.
    pub(super) fn write_barrier(&self, start: *const u8, size: usize) {
        if let Some(mapping) = self.map.encryption() {
            mapping.write_barrier(start, size);
        }
    }
}

/// `~MapWindow()`, which is `noexcept`.
impl Drop for MapWindow {
    fn drop(&mut self) {
        noexcept(|| {
            self.map.sync(); // Throws
            self.map.unmap();
        })
    }
}

const MAX_WINDOWS: usize = L::WriteWindowMgr_num_map_windows;

/// `WriteWindowMgr`
#[repr(C)]
pub struct WriteWindowMgr<'a> {
    alloc: &'a SlabAlloc,
    durability: u16,
    /// The one that was used last is the first.
    map_windows: OwnedVec<CxxBox<MapWindow>>,
    window_alignment: usize,
    /// A `WriteMarker` or null.
    write_marker: *mut u8,
}
const _: () = {
    assert!(size_of::<WriteWindowMgr>() == L::WriteWindowMgr_SIZE);
    assert!(offset_of!(WriteWindowMgr, alloc) == L::WriteWindowMgr_m_alloc);
    assert!(offset_of!(WriteWindowMgr, durability) == L::WriteWindowMgr_m_durability);
    assert!(offset_of!(WriteWindowMgr, map_windows) == L::WriteWindowMgr_m_map_windows);
    assert!(offset_of!(WriteWindowMgr, window_alignment) == L::WriteWindowMgr_m_window_alignment);
    assert!(offset_of!(WriteWindowMgr, write_marker) == L::WriteWindowMgr_m_write_marker);
};

impl<'a> WriteWindowMgr<'a> {
    /// `WriteWindowMgr(alloc, durability, write_marker)`
    ///
    /// # Safety
    /// `write_marker` must be null, or a `WriteMarker` that exists longer than this.
    pub(super) unsafe fn new(alloc: &'a SlabAlloc, durability: u16, write_marker: *mut u8) -> Self {
        let mut map_windows = OwnedVec::new();
        map_windows.reserve(MAX_WINDOWS); // Throws
        // The block is larger than the file, so that one window is enough.
        let bits = usize::BITS - alloc.total_size().leading_zeros();
        let window_alignment = (1 << bits).max(1024 * 1024);
        WriteWindowMgr { alloc, durability, map_windows, window_alignment, write_marker }
    }

    fn windows(&self) -> impl Iterator<Item = &MapWindow> {
        self.map_windows.as_slice().iter().map(|window| &**window)
    }

    /// `flush_all_mappings()`
    pub(super) fn flush_all_mappings(&self) {
        self.windows().for_each(MapWindow::flush); // Throws
    }

    /// `sync_all_mappings()`
    pub(super) fn sync_all_mappings(&self) {
        if self.durability != durability::UNSAFE {
            self.windows().for_each(MapWindow::sync); // Throws
        }
    }

    /// `get_window(start_ref, size)`: a window with this part of the file.
    pub(super) fn window(&mut self, start_ref: usize, size: usize) -> &mut MapWindow {
        let file = self.alloc.file();
        let windows: &mut StdVec<_> = &mut self.map_windows;
        let matching = windows.as_mut_slice().iter_mut().position(|window| {
            window.matches(start_ref, size) || window.extends_to_match(file, start_ref, size) // Throws
        });
        match matching {
            Some(ndx) => windows.as_mut_slice()[..=ndx].rotate_right(1),
            None => {
                if let [.., last] = windows.as_slice() {
                    if windows.len() == MAX_WINDOWS {
                        last.flush(); // Throws
                        drop(windows.pop());
                    }
                }
                let (alignment, marker) = (self.window_alignment, self.write_marker);
                // SAFETY: this constructs the window. The marker exists longer than this.
                let window = unsafe {
                    CxxBox::construct(|new: *mut MapWindow| {
                        new.write(MapWindow::new(alignment, file, start_ref, size, marker)) // Throws
                    })
                };
                windows.insert(0, window); // Throws
            }
        }
        &mut windows.as_mut_slice()[0]
    }
}
