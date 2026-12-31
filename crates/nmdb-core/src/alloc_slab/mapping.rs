//! The mappings of the attached file, and the table that `Allocator::translate` reads.
//!
//! The file is mapped in sections. The table has an entry for each of them, and then one for each slab.
//! Other threads read the table without a lock, so a table that is replaced is kept until no transaction
//! can use it. All else here is protected by the mapping mutex, once more than one thread uses the file.

use crate::error::{Error, OrThrow};
use crate::throw::bad_alloc;
use crate::file::Access;
use core::ptr::null_mut;
use core::sync::atomic::Ordering;

use super::blocks::Slab;
use super::memory::Memory;
use super::{align_to_section, section_index, SlabAlloc};
use std::sync::{Arc, PoisonError};

use crate::abi::layout as L;
use crate::alloc::{RefTranslation, SECTION_SIZE};
use crate::db::WriteMonitor;
use crate::encrypted_file_mapping::EncryptedFileMapping;
use crate::format::{Header, HEADER_SIZE};
use crate::file::{mapbase_map, mapbase_try_reserve, page_size, MapBase};

/// `SlabAlloc::MapEntry`: the mappings of a section of the file.
pub(super) struct MapEntry {
    pub(super) primary: MapBase,
    /// The mapping of an array that crosses the end of the section.
    xover: MapBase,
}

impl MapEntry {
    fn new() -> Self {
        MapEntry { primary: MapBase::new(), xover: MapBase::new() }
    }
}

impl Drop for MapEntry {
    fn drop(&mut self) {
        // C++ destroys the last member first.
        self.xover.unmap().or_throw();
    }
}

/// `SlabAlloc::OldMapping`: a mapping that transactions can still use.
pub(super) struct OldMapping {
    replaced_at_version: u64,
    _mapping: MapBase,
}

/// `SlabAlloc::OldRefTranslation`: a table that transactions can still use.
pub(super) struct OldRefTranslation {
    replaced_at_version: u64,
    _translations: Vec<RefTranslation>,
}

/// `SlabAlloc::MemBuffer`: a section of a file that is only in memory.
pub(super) struct MemBuffer {
    addr: Memory,
    size: usize,
    start_ref: usize,
}

impl MemBuffer {
    /// A whole section.
    fn new(start_ref: usize) -> Self {
        MemBuffer { addr: Memory::new(SECTION_SIZE), size: SECTION_SIZE, start_ref } // Throws
    }
}

/// A table with this number of empty entries.
fn new_table(len: usize) -> Vec<RefTranslation> {
    (0..len).map(|_| RefTranslation::new(null_mut())).collect()
}

/// Calls `f` with the start and the size of each section from `first` on, of a file with this size.
fn sections(first: usize, file_size: usize) -> impl ExactSizeIterator<Item = (usize, usize)> {
    (first..section_index(align_to_section(file_size))).map(move |ndx| {
        let start = ndx * SECTION_SIZE;
        (start, SECTION_SIZE.min(file_size - start))
    })
}

impl SlabAlloc {
    /// Makes this the table that `translate` uses, or none if it is empty. Returns the old one, which other threads can
    /// still use.
    pub(super) fn replace_translations(&self, new: Vec<RefTranslation>) -> Vec<RefTranslation> {
        // The entries stay in place when the vector moves.
        let first = if new.is_empty() { null_mut() } else { new.as_ptr().cast_mut() };
        self.base.ref_translations().store(first, Ordering::SeqCst);
        self.translations.replace(new)
    }

    /// Makes a table with one entry the current one.
    pub(super) fn set_single_translation(&self, addr: *mut u8, size: usize) {
        self.translation_table_size.set(1);
        let table = new_table(1); // Throws
        table[0].mapping_addr.set(addr);
        table[0].lowest_possible_xover_offset.store(size, Ordering::Relaxed);
        drop(self.replace_translations(table));
    }

    /// `extend_fast_mapping_with_slab(address)`: adds an entry for the slab that was added last.
    pub(super) fn extend_translations_with_slab(&self, addr: *mut u8) {
        let size = self.translation_table_size.get() + 1;
        let new = new_table(size); // Throws
        new[..size - 1].iter().zip(self.translations.take().iter()).for_each(|(new, old)| new.assign(old));
        new[size - 1].mapping_addr.set(addr);
        new[size - 1].lowest_possible_xover_offset.store(SECTION_SIZE, Ordering::Relaxed);
        let replaced_at_version = self.youngest_live_version.get();
        let _translations = self.replace_translations(new);
        self.old_translations.push(OldRefTranslation { replaced_at_version, _translations });
        self.translation_table_size.set(size);
    }

    /// `rebuild_translations(requires_new_translation, old_num_sections)`: sets the entries of all slabs
    /// and of the sections from `old_num_sections` on. An entry that is in use can only be changed in a new
    /// table, so the caller must ask for one then.
    fn rebuild_translations(&self, requires_new_translation: bool, old_num_sections: usize) {
        let num_sections = if self.is_in_memory() { self.memory.len() } else { self.mappings.len() };
        let num_slabs = self.slabs.len();
        let fill = |table: &[RefTranslation], first: usize| {
            let (sections, slabs) = table.split_at(num_sections);
            if self.is_in_memory() {
                let addrs = self.memory.values(|buffer| buffer.addr.as_ptr());
                sections.iter().zip(addrs).skip(first).for_each(|(entry, addr)| entry.mapping_addr.set(addr));
            } else {
                let mappings = self.mappings.values(|entry| (entry.primary.addr(), encrypted_mapping_of(&entry.primary)));
                for (entry, (addr, encrypted)) in sections.iter().zip(mappings).skip(first) {
                    entry.mapping_addr.set(addr);
                    entry.encrypted_mapping.set(encrypted);
                }
            }
            slabs.iter().zip(self.slabs.values(Slab::addr)).for_each(|(entry, addr)| entry.mapping_addr.set(addr));
        };

        let old_size = self.translation_table_size.get();
        let size = num_sections + num_slabs;
        if !requires_new_translation && old_size >= size {
            fill(&self.translations.take(), old_num_sections);
            // Threads that load the pointer after this see the new entries.
            let table = self.base.ref_translations();
            table.store(table.load(Ordering::SeqCst), Ordering::SeqCst);
            return;
        }
        let mut old_translations = self.old_translations.take();
        if old_size != 0 {
            old_translations.reserve(1);
        }
        let new = new_table(size); // Throws
        fill(&new, 0);
        self.translation_table_size.set(size);
        let translations = self.replace_translations(new);
        if old_size != 0 {
            let replaced_at_version = self.youngest_live_version.get();
            old_translations.push(OldRefTranslation {
                replaced_at_version,
                _translations: translations,
            });
        }
    }

    /// What the mappings of the file get to find out about writes of other processes.
    fn write_monitor(&self) -> Option<Arc<WriteMonitor>> {
        self.write_monitor.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub(super) fn set_write_monitor(&self, monitor: Option<Arc<WriteMonitor>>) {
        *self.write_monitor.lock().unwrap_or_else(PoisonError::into_inner) = monitor;
    }

    /// Maps `size` bytes of the file at `offset`, for reading.
    fn map(&self, mapping: &mut MapBase, size: usize, offset: usize) -> Result<(), Error> {
        let monitor = self.write_monitor();
        mapbase_map(mapping, self.file(), Access::ReadOnly, size, offset as i64, monitor.as_ref())
    }

    /// The mapping of the section at `start`, of which the file has `size` bytes.
    fn map_section(&self, start: usize, size: usize) -> Result<MapEntry, Error> {
        let mut entry = MapEntry::new();
        let mapping = &mut entry.primary;
        if size < SECTION_SIZE {
            let monitor = self.write_monitor();
            let (access, offset) = (Access::ReadOnly, start as i64);
            let reserved = mapbase_try_reserve(mapping, self.file(), access, SECTION_SIZE, offset, monitor.as_ref())?;
            if reserved {
                // The mapping can grow with the file.
                if !mapping.try_extend_to(size)? {
                    return Err(bad_alloc());
                }
                return Ok(entry);
            }
        }
        self.map(mapping, size, start)?;
        Ok(entry)
    }

    /// Maps the file from the end of the old size to that of the new one. Returns the number of mappings
    /// that did not change, and if the last one was replaced.
    fn extend_mappings(&self, old_size: usize, new_size: usize) -> Result<(usize, bool), Error> {
        let old_end = align_to_section(old_size);
        let mut num_kept = section_index(old_end);
        if self.is_in_memory() {
            return Ok((num_kept, false));
        }
        let mut replace_last = false;
        if old_size < old_end {
            // The last mapping does not have a whole section.
            let mut mappings = self.mappings.take();
            let last = &mut mappings.as_mut_slice()[num_kept - 1].primary;
            let (_, size) = sections(num_kept - 1, new_size).next().expect("the file has this section");
            if !last.try_extend_to(size)? {
                replace_last = true;
                num_kept -= 1;
            }
        }

        // If this fails, the old mappings are still there.
        let mut new_mappings = Vec::new();
        let sections = sections(num_kept, new_size);
        new_mappings.reserve(sections.len()); // Throws
        for (start, size) in sections {
            new_mappings.push(self.map_section(start, size)?);
        }

        let mut mappings = self.mappings.take();
        if replace_last {
            let replaced_at_version = self.youngest_live_version.get();
            let last = &mut mappings.as_mut_slice()[num_kept].primary;
            let _mapping = core::mem::replace(last, MapBase::new());
            self.old_mappings.push(OldMapping { replaced_at_version, _mapping });
            mappings.pop();
            self.mapping_version.fetch_add(1, Ordering::SeqCst);
        }
        mappings.append(&mut new_mappings);
        Ok((num_kept, replace_last))
    }

    /// `update_reader_view(file_size)`: maps the file up to this size. The refs of the slabs change, so
    /// there must be no nodes in them if the file is larger than before.
    pub(crate) fn update_reader_view(&self, file_size: usize) -> Result<(), Error> {
        let _lock = self.mapping_mutex.lock(); // Throws
        let old_size = self.baseline();
        if file_size > old_size {
            let (num_kept, replaced) = self.extend_mappings(old_size, file_size)?;
            self.set_baseline(file_size);
            let displacement = align_to_section(file_size) - align_to_section(old_size);
            self.slabs.change_each(displacement, |slab, displacement| slab.ref_end += displacement);
            self.rebuild_free_blocks(); // Throws
            self.rebuild_translations(replaced, num_kept); // Throws
        }
        self.refresh_encrypted_pages(); // Throws
        Ok(())
    }

    /// `schedule_refresh_of_outdated_encrypted_pages()`: another process can have changed the file.
    pub(crate) fn refresh_encrypted_pages(&self) {
        if let Some(encryption) = self.file().encryption() {
            encryption.mark_data_as_possibly_stale(); // Throws
        }
    }

    /// `get_or_add_xover_mapping(translation, index, offset, size)`: maps the `size` bytes at `offset` in a
    /// section, which it has only in part.
    pub(crate) fn add_xover_mapping(&self, translation: &RefTranslation, ndx: usize, offset: usize, size: usize) {
        let _lock = self.mapping_mutex.lock(); // Throws
        if !translation.xover_mapping_addr.load(Ordering::Relaxed).is_null() {
            return; // Another thread was faster.
        }
        let base = offset & !(page_size() - 1);
        let xover = || self.mappings.get(ndx, |entry| (entry.xover.addr(), encrypted_mapping_of(&entry.xover)));
        if xover().is_some_and(|(addr, _)| addr.is_null()) {
            let mut mapping = MapBase::new();
            self.map(&mut mapping, offset + size - base, ndx * SECTION_SIZE + base).or_throw();
            self.mappings.set(ndx, mapping, |entry, mapping| entry.xover = mapping);
        }
        let (addr, encrypted) = xover().expect("the section is mapped");
        translation.xover_mapping_base.set(base);
        translation.xover_encrypted_mapping.set(encrypted);
        translation.xover_mapping_addr.store(addr, Ordering::Release);
    }

    /// `purge_old_mappings(oldest_live_version, youngest_live_version)`: frees the mappings that no
    /// transaction can use.
    ///
    /// # Safety
    /// No transaction may use a version before the oldest one.
    pub(crate) unsafe fn purge_old_mappings(&self, oldest_live_version: u64, youngest_live_version: u64) {
        let _lock = self.mapping_mutex.lock(); // Throws
        self.old_mappings.take().retain(|old| old.replaced_at_version >= oldest_live_version);
        self.old_translations.take().retain(|old| old.replaced_at_version >= oldest_live_version);
        self.youngest_live_version.set(youngest_live_version);
    }

    /// `init_mapping_management(currently_live_version)`
    pub(crate) fn init_mapping_management(&self, currently_live_version: u64) {
        self.youngest_live_version.set(currently_live_version);
    }

    /// Adds the first or another section to a file in memory. Returns its address and size.
    pub(super) fn add_memory(&self) -> (*mut u8, usize) {
        let mut memory = self.memory.take();
        let start_ref = memory.as_slice().iter().map(|buffer| buffer.size).sum();
        let buffer = MemBuffer::new(start_ref); // Throws
        let part = (buffer.addr.as_ptr(), buffer.size);
        memory.push(buffer);
        part
    }

    /// The size of the memory for a file in memory.
    pub(super) fn memory_size(&self) -> usize {
        self.memory.values(|buffer| buffer.size).sum()
    }

    /// `translate_memory_pos(ref)`: where a part of a file in memory is. Panics if there is no such part.
    pub(crate) fn translate_memory_pos(&self, r#ref: usize) -> *mut u8 {
        let buffer = self.memory.get(section_index(r#ref), |buffer| (buffer.addr.as_ptr(), buffer.start_ref));
        let (addr, start_ref) = buffer.expect("the file has this part");
        addr.wrapping_add(r#ref - start_ref)
    }

    /// The address of the start of the file, which must be mapped.
    pub(super) fn first_mapping(&self) -> *mut u8 {
        self.mappings.get(0, |first| first.primary.addr()).expect("the start of the file is mapped")
    }

    /// Whether the node at `ref`, which is below the baseline, ends below it too. What another process has added to the file, or a
    /// commit that failed, can start in a free block at the end of what is mapped, and end after it.
    pub(crate) fn has_whole_node(&self, r#ref: usize) -> Result<bool, Error> {
        let _lock = self.mapping_mutex.lock(); // Throws
        let offset = r#ref % SECTION_SIZE;
        let primary = |section: &MapEntry| (section.primary.addr(), encrypted_mapping_of(&section.primary));
        let (addr, encrypted) = self.mappings.get(section_index(r#ref), primary).expect("the section is mapped");
        // SAFETY: refs are multiples of 8, and so is the baseline, so the header is in this mapping. It stays, because of the lock.
        let size = unsafe {
            let header = addr.add(offset);
            if !encrypted.is_null() {
                EncryptedFileMapping::from_ptr(encrypted).read_barrier(header, HEADER_SIZE, false)?;
            }
            (*header.cast::<Header>()).byte_size()
        };
        Ok(r#ref + size <= self.baseline())
    }

    /// Lets the start of the file be read after another process may have changed it.
    pub(super) fn refresh_start_of_file(&self) -> Result<(), Error> {
        self.mappings.get(0, |first| first.primary.read_barrier_at(0, L::SlabAlloc_Header_SIZE)).unwrap_or(Ok(()))
    }
}

/// The encrypted mapping of a part of the file, or null.
fn encrypted_mapping_of(mapping: &MapBase) -> *mut u8 {
    mapping.encryption().map_or(null_mut(), |encrypted| (&raw const *encrypted).cast_mut().cast())
}
