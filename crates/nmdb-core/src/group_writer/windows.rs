//! `WriteWindowMgr`: the parts of the file that a commit has in memory to write to them.

use crate::file::Access;
use std::sync::Arc;

use crate::abi::layout as L;
use crate::alloc_slab::SlabAlloc;
use crate::db::{durability, WriteMonitor};
use crate::error::Error;
use crate::file::{get_size, File, MapBase};

/// `WriteWindowMgr::MapWindow`: a part of the file in memory. `sync` or `flush` writes it to the disk, so that an error gets to the
/// user. In C++, the destructor does that, and the process ends for an error.
pub struct MapWindow {
    map: MapBase,
    base_ref: usize,
    alignment: usize,
}

/// The start of the block with `ref`. The alignment must be a power of 2.
fn align_down(r#ref: usize, alignment: usize) -> usize {
    r#ref & !alignment.wrapping_sub(1)
}

/// How much to map at `base_ref`, so that `[start_ref, start_ref + size)` is in it: a whole block if
/// possible, but nothing after the end of the file.
fn window_size(file: &File, base_ref: usize, alignment: usize, start_ref: usize, size: usize) -> Result<usize, Error> {
    let wanted = start_ref.wrapping_add(size).wrapping_sub(base_ref).max(alignment);
    let file_size = get_size(file)? as usize;
    Ok(wanted.min(file_size.wrapping_sub(base_ref)))
}

impl MapWindow {
    /// `MapWindow(alignment, file, start_ref, size, monitor)`
    fn new(
        alignment: usize,
        file: &File,
        start_ref: usize,
        size: usize,
        monitor: Option<&Arc<WriteMonitor>>,
    ) -> Result<Self, Error> {
        let base_ref = align_down(start_ref, alignment);
        let window_size = window_size(file, base_ref, alignment, start_ref, size)?;
        let mut map = MapBase::new();
        map.map(file, Access::ReadWrite, window_size, base_ref as i64)?;
        if let Some(mapping) = map.encryption() {
            mapping.set_marker(monitor);
        }
        Ok(MapWindow { map, base_ref, alignment })
    }

    /// `matches(start_ref, size)`: whether that part of the file is in this window.
    fn matches(&self, start_ref: usize, size: usize) -> bool {
        start_ref >= self.base_ref
            && start_ref.wrapping_add(size) <= self.base_ref.wrapping_add(self.map.len())
    }

    /// `extends_to_match(file, start_ref, size)`: makes this window larger, if that part of the file is
    /// in its block. This is better than a new window, because the disk is slow to get each window.
    fn extends_to_match(&mut self, file: &File, start_ref: usize, size: usize) -> Result<bool, Error> {
        if align_down(start_ref, self.alignment) != self.base_ref {
            return Ok(false);
        }
        let window_size = window_size(file, self.base_ref, self.alignment, start_ref, size)?;
        self.map.sync()?;
        self.map.unmap();
        self.map.map(file, Access::ReadWrite, window_size, self.base_ref as i64)?;
        Ok(true)
    }

    /// `flush()`
    pub(super) fn flush(&self) -> Result<(), Error> {
        self.map.flush()
    }

    /// `sync()`
    pub(super) fn sync(&self) -> Result<(), Error> {
        self.flush()?;
        self.map.sync()
    }

    /// `translate(ref)`: the address of a part of the file in this window.
    pub(super) fn translate(&self, r#ref: usize) -> *mut u8 {
        self.map.addr().wrapping_add(r#ref.wrapping_sub(self.base_ref))
    }

    /// `encryption_read_barrier(start, size)`: decrypts what is there, which will be written to.
    pub(super) fn read_barrier(&self, start: *const u8, size: usize) -> Result<(), Error> {
        if let Some(mapping) = self.map.encryption() {
            mapping.read_barrier(start, size, true)?;
        }
        Ok(())
    }

    /// `encryption_write_barrier(start, size)`: call this after a change.
    pub(super) fn write_barrier(&self, start: *const u8, size: usize) {
        if let Some(mapping) = self.map.encryption() {
            mapping.write_barrier(start, size);
        }
    }
}

const MAX_WINDOWS: usize = L::WriteWindowMgr_num_map_windows;

/// `WriteWindowMgr`
pub struct WriteWindowMgr<'a> {
    alloc: &'a SlabAlloc,
    durability: u16,
    /// The one that was used last is the first.
    map_windows: Vec<Box<MapWindow>>,
    window_alignment: usize,
    monitor: Option<Arc<WriteMonitor>>,
}

impl<'a> WriteWindowMgr<'a> {
    /// `WriteWindowMgr(alloc, durability, monitor)`
    pub(super) fn new(alloc: &'a SlabAlloc, durability: u16, monitor: Option<&Arc<WriteMonitor>>) -> Self {
        let map_windows = Vec::with_capacity(MAX_WINDOWS); // Throws
        // The block is larger than the file, so that one window is enough.
        let bits = usize::BITS - alloc.total_size().leading_zeros();
        const MIN_ALIGNMENT: usize = 1024 * 1024;
        // A program on a phone gets less address space.
        let is_large = !cfg!(all(target_vendor = "apple", not(target_os = "macos")));
        let window_alignment = if is_large { MIN_ALIGNMENT.max(1 << bits) } else { MIN_ALIGNMENT };
        WriteWindowMgr { alloc, durability, map_windows, window_alignment, monitor: monitor.cloned() }
    }

    fn windows(&self) -> impl Iterator<Item = &MapWindow> {
        self.map_windows.as_slice().iter().map(|window| &**window)
    }

    /// `flush_all_mappings()`
    pub(super) fn flush_all_mappings(&self) -> Result<(), Error> {
        self.windows().try_for_each(MapWindow::flush)
    }

    /// `sync_all_mappings()`. Without durability, this only writes what is encrypted.
    pub(super) fn sync_all_mappings(&self) -> Result<(), Error> {
        match self.durability {
            durability::UNSAFE => self.flush_all_mappings(),
            _ => self.windows().try_for_each(MapWindow::sync),
        }
    }

    /// What the destructors of the windows do in C++. Everything is written before this, with a check for errors, so there is nothing left
    /// to write. It keeps the calls to the system the same, which `make crash-check` compares. After an error, do not call this: a page
    /// that could not be written stays as it is.
    pub(super) fn finish(&self) {
        self.windows().for_each(|window| drop(window.map.sync()));
    }

    /// `get_window(start_ref, size)`: a window with this part of the file.
    pub(super) fn window(&mut self, start_ref: usize, size: usize) -> Result<&mut MapWindow, Error> {
        let file = self.alloc.file();
        let windows: &mut Vec<_> = &mut self.map_windows;
        let mut matching = None;
        for (ndx, window) in windows.iter_mut().enumerate() {
            if window.matches(start_ref, size) || window.extends_to_match(file, start_ref, size)? {
                matching = Some(ndx);
                break;
            }
        }
        match matching {
            Some(ndx) => windows.as_mut_slice()[..=ndx].rotate_right(1),
            None => {
                if let [.., last] = windows.as_slice() {
                    if windows.len() == MAX_WINDOWS {
                        last.sync()?;
                        drop(windows.pop());
                    }
                }
                let (alignment, monitor) = (self.window_alignment, self.monitor.as_ref());
                windows.insert(0, Box::new(MapWindow::new(alignment, file, start_ref, size, monitor)?));
            }
        }
        Ok(&mut windows.as_mut_slice()[0])
    }
}
