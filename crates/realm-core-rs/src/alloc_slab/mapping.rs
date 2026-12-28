//! The mappings of the attached file, and the table that `Allocator::translate` reads.
//!
//! The file is mapped in sections. The table has an entry for each of them, and then one for each slab.
//! Other threads read the table without a lock, so a table that is replaced is kept until no transaction
//! can use it. All else here is protected by the mapping mutex, once more than one thread uses the file.

use core::mem::{offset_of, ManuallyDrop};
use core::ops::Deref;
use core::ptr::{null_mut, NonNull};
use core::slice;
use core::sync::atomic::Ordering;

use super::blocks::Slab;
use super::{align_to_section, section_index, SlabAlloc};
use crate::abi::layout as L;
use crate::alloc::{throw_bad_alloc, RefTranslation, SECTION_SIZE};
use crate::char_buffer::CharArray;
use crate::cxx::operator_new_array;
use crate::file::{mapbase_map, mapbase_try_reserve, page_size, MapBase};
use crate::libstdcxx::{Movable, OwnedVec};

/// `SlabAlloc::MapEntry`: the mappings of a section of the file.
#[repr(C)]
pub(super) struct MapEntry {
    pub(super) primary: MapBase,
    lowest_possible_xover_offset: usize,
    /// The mapping of an array that crosses the end of the section.
    xover: MapBase,
}
const _: () = {
    assert!(size_of::<MapEntry>() == L::SlabAlloc_MapEntry_SIZE);
    assert!(offset_of!(MapEntry, primary) == L::SlabAlloc_MapEntry_primary_mapping);
    assert!(
        offset_of!(MapEntry, lowest_possible_xover_offset) == L::SlabAlloc_MapEntry_lowest_possible_xover_offset
    );
    assert!(offset_of!(MapEntry, xover) == L::SlabAlloc_MapEntry_xover_mapping);
};
// SAFETY: its parts can move.
unsafe impl Movable for MapEntry {}

impl MapEntry {
    fn new() -> Self {
        MapEntry { primary: MapBase::new(), lowest_possible_xover_offset: 0, xover: MapBase::new() }
    }
}

impl Drop for MapEntry {
    fn drop(&mut self) {
        // C++ destroys the last member first.
        self.xover.unmap();
    }
}

/// `SlabAlloc::OldMapping`: a mapping that transactions can still use.
#[repr(C)]
pub(super) struct OldMapping {
    replaced_at_version: u64,
    mapping: MapBase,
}
const _: () = {
    assert!(size_of::<OldMapping>() == L::SlabAlloc_OldMapping_SIZE);
    assert!(offset_of!(OldMapping, mapping) == L::SlabAlloc_OldMapping_mapping);
};
// SAFETY: its parts can move.
unsafe impl Movable for OldMapping {}

/// `SlabAlloc::OldRefTranslation`: a table that transactions can still use.
#[repr(C)]
pub(super) struct OldRefTranslation {
    replaced_at_version: u64,
    /// The number of sections in the table.
    count: usize,
    translations: Option<Translations>,
}
const _: () = {
    assert!(size_of::<OldRefTranslation>() == L::SlabAlloc_OldRefTranslation_SIZE);
    assert!(offset_of!(OldRefTranslation, count) == L::SlabAlloc_OldRefTranslation_translation_count);
    assert!(offset_of!(OldRefTranslation, translations) == L::SlabAlloc_OldRefTranslation_translations);
};
// SAFETY: its parts can move.
unsafe impl Movable for OldRefTranslation {}

/// `SlabAlloc::MemBuffer`: a section of a file that is only in memory.
#[repr(C)]
pub(super) struct MemBuffer {
    addr: CharArray,
    size: usize,
    start_ref: usize,
}
const _: () = {
    assert!(size_of::<MemBuffer>() == L::SlabAlloc_MemBuffer_SIZE);
    assert!(offset_of!(MemBuffer, addr) == L::SlabAlloc_MemBuffer_addr);
    assert!(offset_of!(MemBuffer, size) == L::SlabAlloc_MemBuffer_size);
    assert!(offset_of!(MemBuffer, start_ref) == L::SlabAlloc_MemBuffer_start_ref);
};
// SAFETY: nothing in the buffer points to this.
unsafe impl Movable for MemBuffer {}

impl MemBuffer {
    /// A whole section.
    fn new(start_ref: usize) -> Self {
        MemBuffer { addr: CharArray::uninit(SECTION_SIZE), size: SECTION_SIZE, start_ref } // Throws
    }
}

/// `std::unique_ptr<RefTranslation[]>`: a table from `new RefTranslation[n]`, which has its length in the
/// 8 bytes before it.
#[repr(transparent)]
pub(super) struct Translations(NonNull<RefTranslation>);

/// The size of the length.
const COOKIE_SIZE: usize = size_of::<usize>();

impl Translations {
    pub(super) fn new(len: usize) -> Self {
        // SAFETY: the array has room for the length and the entries.
        unsafe {
            let block = operator_new_array(len * size_of::<RefTranslation>() + COOKIE_SIZE); // Throws
            block.cast::<usize>().write(len);
            let first = block.add(COOKIE_SIZE).cast::<RefTranslation>();
            (0..len).for_each(|ndx| first.add(ndx).write(RefTranslation::new(null_mut())));
            Translations(NonNull::new_unchecked(first))
        }
    }

    /// The start of the array, and its length.
    fn block(&self) -> (*mut u8, usize) {
        // SAFETY: the length is there.
        unsafe {
            let block = self.0.as_ptr().cast::<u8>().sub(COOKIE_SIZE);
            (block, block.cast::<usize>().read())
        }
    }

    fn into_raw(self) -> *mut RefTranslation {
        ManuallyDrop::new(self).0.as_ptr()
    }
}

impl Deref for Translations {
    type Target = [RefTranslation];
    fn deref(&self) -> &[RefTranslation] {
        // SAFETY: this owns the entries, which are initialized.
        unsafe { slice::from_raw_parts(self.0.as_ptr(), self.block().1) }
    }
}

impl Drop for Translations {
    fn drop(&mut self) {
        extern "C" {
            #[link_name = "_ZdaPvm"]
            fn operator_delete_array(array: *mut u8, size: usize);
        }
        let (block, len) = self.block();
        // SAFETY: this owns the array, which has this size.
        unsafe { operator_delete_array(block, len * size_of::<RefTranslation>() + COOKIE_SIZE) }
    }
}

/// Calls `f` with the start and the size of each section from `first` on, of a file with this size.
fn sections(first: usize, file_size: usize) -> impl ExactSizeIterator<Item = (usize, usize)> {
    (first..section_index(align_to_section(file_size))).map(move |ndx| {
        let start = ndx * SECTION_SIZE;
        (start, SECTION_SIZE.min(file_size - start))
    })
}

impl SlabAlloc {
    /// Makes this the table that `translate` uses, and returns the old one, which other threads can still
    /// use.
    pub(super) fn replace_translations(&self, new: Option<Translations>) -> Option<Translations> {
        let new = new.map_or(null_mut(), Translations::into_raw);
        let old = self.base.ref_translations().swap(new, Ordering::SeqCst);
        // SAFETY: the allocator owned the table.
        NonNull::new(old).map(Translations)
    }

    /// Calls `f` with the table that `translate` uses, which `f` must not replace.
    fn with_translations<R>(&self, f: impl FnOnce(&[RefTranslation]) -> R) -> R {
        let table = NonNull::new(self.base.ref_translations().load(Ordering::SeqCst)).map(Translations);
        // The allocator still owns the table.
        f(table.map(ManuallyDrop::new).as_ref().map_or(&[], |table| table)) // Throws
    }

    /// Makes a table with one entry the current one.
    pub(super) fn set_single_translation(&self, addr: *mut u8, size: usize) {
        self.translation_table_size.set(1);
        let table = Translations::new(1); // Throws
        table[0].mapping_addr.set(addr);
        table[0].lowest_possible_xover_offset.store(size, Ordering::Relaxed);
        drop(self.replace_translations(Some(table)));
    }

    /// `extend_fast_mapping_with_slab(address)`: adds an entry for the slab that was added last.
    pub(super) fn extend_translations_with_slab(&self, addr: *mut u8) {
        let size = self.translation_table_size.get() + 1;
        let new = Translations::new(size); // Throws
        self.with_translations(|old| {
            new[..size - 1].iter().zip(old).for_each(|(new, old)| new.assign(old));
        });
        new[size - 1].mapping_addr.set(addr);
        new[size - 1].lowest_possible_xover_offset.store(SECTION_SIZE, Ordering::Relaxed);
        let count = size - self.slabs.len();
        let replaced_at_version = self.youngest_live_version.get();
        // The new table is in use only when there is a place for the old one.
        self.old_translations.take().emplace_back(|| OldRefTranslation {
            replaced_at_version,
            count,
            translations: self.replace_translations(Some(new)),
        }); // Throws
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
            self.with_translations(|table| fill(table, old_num_sections));
            // Threads that load the pointer after this see the new entries.
            let table = self.base.ref_translations();
            table.store(table.load(Ordering::SeqCst), Ordering::SeqCst);
            return;
        }
        let mut old_translations = self.old_translations.take();
        if old_size != 0 {
            old_translations.reserve_one(); // Throws
        }
        let new = Translations::new(size); // Throws
        fill(&new, 0);
        self.translation_table_size.set(size);
        let translations = self.replace_translations(Some(new));
        if old_size != 0 {
            let replaced_at_version = self.youngest_live_version.get();
            old_translations.push(OldRefTranslation {
                replaced_at_version,
                count: old_size - num_slabs,
                translations,
            });
        }
    }

    /// Maps `size` bytes of the file at `offset`, for reading.
    fn map(&self, mapping: &mut MapBase, size: usize, offset: usize) {
        let observer = self.write_observer.get();
        // SAFETY: `attach_file` requires that the observer exists until the file is detached.
        unsafe { mapbase_map(mapping, self.file(), L::File_access_ReadOnly, size, offset as i64, observer) } // Throws
    }

    /// The mapping of the section at `start`, of which the file has `size` bytes.
    fn map_section(&self, start: usize, size: usize) -> MapEntry {
        let mut entry = MapEntry::new();
        let mapping = &mut entry.primary;
        if size < SECTION_SIZE {
            let observer = self.write_observer.get();
            let (access, offset) = (L::File_access_ReadOnly, start as i64);
            // SAFETY: as in `map`.
            let reserved =
                unsafe { mapbase_try_reserve(mapping, self.file(), access, SECTION_SIZE, offset, observer) }; // Throws
            if reserved {
                // The mapping can grow with the file.
                if !mapping.try_extend_to(size) {
                    throw_bad_alloc();
                }
                return entry;
            }
        }
        self.map(mapping, size, start); // Throws
        entry
    }

    /// Maps the file from the end of the old size to that of the new one. Returns the number of mappings
    /// that did not change, and if the last one was replaced.
    fn extend_mappings(&self, old_size: usize, new_size: usize) -> (usize, bool) {
        let old_end = align_to_section(old_size);
        let mut num_kept = section_index(old_end);
        if self.is_in_memory() {
            return (num_kept, false);
        }
        let mut replace_last = false;
        if old_size < old_end {
            // The last mapping does not have a whole section.
            let mut mappings = self.mappings.take();
            let last = &mut mappings.as_mut_slice()[num_kept - 1].primary;
            let (_, size) = sections(num_kept - 1, new_size).next().expect("the file has this section");
            if !last.try_extend_to(size) {
                replace_last = true;
                num_kept -= 1;
            }
        }

        // If this throws, the old mappings are still there.
        let mut new_mappings = OwnedVec::new();
        let sections = sections(num_kept, new_size);
        new_mappings.reserve(sections.len()); // Throws
        for (start, size) in sections {
            new_mappings.push(self.map_section(start, size)); // Throws
        }

        let mut mappings = self.mappings.take();
        if replace_last {
            let replaced_at_version = self.youngest_live_version.get();
            let last = &mut mappings.as_mut_slice()[num_kept].primary;
            // Throws
            self.old_mappings.take().emplace_back(|| OldMapping {
                replaced_at_version,
                mapping: core::mem::replace(last, MapBase::new()),
            });
            mappings.pop();
            self.mapping_version.fetch_add(1, Ordering::SeqCst);
        }
        for entry in new_mappings.as_mut_slice() {
            mappings.push(core::mem::replace(entry, MapEntry::new())); // Throws
        }
        (num_kept, replace_last)
    }

    /// `update_reader_view(file_size)`: maps the file up to this size. The refs of the slabs change, so
    /// there must be no nodes in them if the file is larger than before.
    pub(crate) fn update_reader_view(&self, file_size: usize) {
        let _lock = self.mapping_mutex.lock(); // Throws
        let old_size = self.baseline();
        if file_size > old_size {
            let (num_kept, replaced) = self.extend_mappings(old_size, file_size); // Throws
            self.set_baseline(file_size);
            let displacement = align_to_section(file_size) - align_to_section(old_size);
            self.slabs.change_each(displacement, |slab, displacement| slab.ref_end += displacement);
            self.rebuild_free_blocks(); // Throws
            self.rebuild_translations(replaced, num_kept); // Throws
        }
        self.refresh_encrypted_pages(); // Throws
    }

    /// `schedule_refresh_of_outdated_encrypted_pages()`: another process can have changed the file.
    fn refresh_encrypted_pages(&self) {
        if let Some(encryption) = self.file().encryption() {
            encryption.mark_data_as_possibly_stale(); // Throws
        }
    }

    /// `get_or_add_xover_mapping(translation, index, offset, size)`: maps the `size` bytes at `offset` in a
    /// section, which it has only in part.
    fn add_xover_mapping(&self, translation: &RefTranslation, ndx: usize, offset: usize, size: usize) {
        let _lock = self.mapping_mutex.lock(); // Throws
        if !translation.xover_mapping_addr.load(Ordering::Relaxed).is_null() {
            return; // Another thread was faster.
        }
        let base = offset & !(page_size() - 1);
        let xover = || self.mappings.get(ndx, |entry| (entry.xover.addr(), encrypted_mapping_of(&entry.xover)));
        if xover().is_some_and(|(addr, _)| addr.is_null()) {
            let mut mapping = MapBase::new();
            self.map(&mut mapping, offset + size - base, ndx * SECTION_SIZE + base); // Throws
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
        let buffer = memory.emplace_back(|| MemBuffer::new(start_ref)); // Throws
        (buffer.addr.as_ptr(), buffer.size)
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

    /// Lets the start of the file be read after another process may have changed it.
    pub(super) fn refresh_start_of_file(&self) {
        // Throws
        self.mappings.get(0, |first| first.primary.read_barrier_at(0, L::SlabAlloc_Header_SIZE));
    }
}

/// The encrypted mapping of a part of the file, or null.
fn encrypted_mapping_of(mapping: &MapBase) -> *mut u8 {
    mapping.encryption().map_or(null_mut(), |encrypted| (&raw const *encrypted).cast_mut().cast())
}

// --- C++ names -------------------------------------------------------------------------

/// `void update_reader_view(size_t file_size)`
#[export_name = "_ZN5realm9SlabAlloc18update_reader_viewEm"]
pub extern "C-unwind" fn update_reader_view(this: &SlabAlloc, file_size: usize) {
    this.update_reader_view(file_size) // Throws
}

/// `void schedule_refresh_of_outdated_encrypted_pages()`
#[export_name = "_ZN5realm9SlabAlloc44schedule_refresh_of_outdated_encrypted_pagesEv"]
pub extern "C-unwind" fn schedule_refresh_of_outdated_encrypted_pages(this: &SlabAlloc) {
    this.refresh_encrypted_pages() // Throws
}

/// `void extend_fast_mapping_with_slab(char* address)`
#[export_name = "_ZN5realm9SlabAlloc29extend_fast_mapping_with_slabEPc"]
pub extern "C-unwind" fn extend_fast_mapping_with_slab(this: &SlabAlloc, address: *mut u8) {
    this.extend_translations_with_slab(address) // Throws
}

/// `void rebuild_translations(bool requires_new_translation, size_t old_num_sections)`
#[export_name = "_ZN5realm9SlabAlloc20rebuild_translationsEbm"]
pub extern "C-unwind" fn rebuild_translations(this: &SlabAlloc, requires_new: u32, old_num_sections: usize) {
    this.rebuild_translations(requires_new as u8 != 0, old_num_sections) // Throws
}

/// `void get_or_add_xover_mapping(RefTranslation&, size_t index, size_t offset, size_t size)`
///
/// # Safety
/// `this` must be a `SlabAlloc`, and `translation` the entry at `index` of its table.
#[export_name = "_ZN5realm9SlabAlloc24get_or_add_xover_mappingERNS_9Allocator14RefTranslationEmmm"]
pub(crate) unsafe extern "C-unwind" fn get_or_add_xover_mapping(
    this: *const u8,
    translation: *mut RefTranslation,
    index: usize,
    offset: usize,
    size: usize,
) {
    // SAFETY: same contract.
    let (this, translation) = unsafe { (&*this.cast::<SlabAlloc>(), &*translation) };
    this.add_xover_mapping(translation, index, offset, size) // Throws
}

/// `void verify_old_translations(uint64_t)`: empty without `REALM_DEBUG`.
#[export_name = "_ZN5realm9SlabAlloc23verify_old_translationsEm"]
pub extern "C" fn verify_old_translations(_this: &SlabAlloc, _youngest_live_version: u64) {}

/// `void purge_old_mappings(uint64_t oldest_live_version, uint64_t youngest_live_version)`
///
/// # Safety
/// As for [`SlabAlloc::purge_old_mappings`].
#[export_name = "_ZN5realm9SlabAlloc18purge_old_mappingsEmm"]
pub unsafe extern "C-unwind" fn purge_old_mappings(this: &SlabAlloc, oldest: u64, youngest: u64) {
    // SAFETY: same contract.
    unsafe { this.purge_old_mappings(oldest, youngest) } // Throws
}

/// `void init_mapping_management(uint64_t currently_live_version)`
#[export_name = "_ZN5realm9SlabAlloc23init_mapping_managementEm"]
pub extern "C" fn init_mapping_management(this: &SlabAlloc, currently_live_version: u64) {
    this.init_mapping_management(currently_live_version)
}

/// `char* translate_memory_pos(ref_type) const noexcept`
#[export_name = "_ZNK5realm9SlabAlloc20translate_memory_posEm"]
pub extern "C" fn translate_memory_pos(this: &SlabAlloc, r#ref: usize) -> *mut u8 {
    this.translate_memory_pos(r#ref)
}
