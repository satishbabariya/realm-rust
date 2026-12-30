//! Port of `realm/alloc_slab.cpp`: `SlabAlloc`, the allocator for the nodes of a database.
//!
//! A ref below the baseline is a place in the attached file, or in the memory that stands for a file.
//! Such a node never changes. What a write transaction allocates is in slabs, which have the refs after
//! the file. The group writer copies those nodes to the file and gets the refs that were freed there
//! (`free_read_only`), so every decision of this module reaches the file. The order in which this
//! allocates and frees memory does too (JOURNAL, "oracle heap leak"), so it is that of C++.
//!
//! - `blocks`: the slabs and the free blocks in them.
//! - `mapping`: the mappings of the file, and the table that translates refs to addresses.
//! - `header`: the header of a file.
//! - `attach`: opening a file or a buffer.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, UnsafeCell};
use core::ffi::{c_char, CStr};
use core::mem::offset_of;
use core::ops::{Deref, DerefMut};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::abi::array::{ArrayCell, LocalArray, MemRef};
use crate::abi::layout as L;
use crate::abi::vtable::{address_point, class_type_info, name_bytes, si_class_type_info, Slot};
use crate::alloc::rtti::Vtable;
use crate::alloc::{get_byte_size_from_header, Allocator, AllocatorMethods, SECTION_SIZE};
use crate::char_buffer::CharArray;
use crate::cxx::{noexcept, operator_delete, try_catch_all, PendingException};
use crate::file::{file_sync, get_path, get_size, prealloc, File};
use crate::libstdcxx::{LocalVec, Movable, OwnedVec, StdString};
use crate::mutex::Mutex;
use crate::node::get_capacity_from_header;
use crate::race_detector::RaceDetector;
use crate::rb_tree::{Cursor, RbTree};
use crate::to_string::with_built_string;
use crate::types::Printable;

mod attach;
mod blocks;
mod header;
mod mapping;

pub(crate) use attach::Config;
pub(crate) use header::{Header, StreamingFooter};

use blocks::{block_size, Block, SizeClass, Slab};
use mapping::{MapEntry, MemBuffer, OldMapping, OldRefTranslation};

/// The index of the section that has a ref.
fn section_index(r#ref: usize) -> usize {
    r#ref / SECTION_SIZE
}

/// `align_size_to_section_boundary(size)`: rounds up.
fn align_to_section(size: usize) -> usize {
    size.next_multiple_of(SECTION_SIZE)
}

/// `SlabAlloc::AttachMode`
#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum AttachMode {
    None = L::SlabAlloc_attach_None,
    /// A buffer that this frees.
    OwnedBuffer = L::SlabAlloc_attach_OwnedBuffer,
    UsersBuffer = L::SlabAlloc_attach_UsersBuffer,
    SharedFile = L::SlabAlloc_attach_SharedFile,
    UnsharedFile = L::SlabAlloc_attach_UnsharedFile,
    /// A file in memory.
    Heap = L::SlabAlloc_attach_Heap,
}

/// `SlabAlloc::FreeSpaceState`
#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum FreeSpace {
    Clean = L::SlabAlloc_free_space_Clean,
    /// There are changes since the last commit.
    Dirty = L::SlabAlloc_free_space_Dirty,
    /// Memory ran out, so that not all free space is known.
    Invalid = L::SlabAlloc_free_space_Invalid,
}

/// A part of the file: `std::pair<const ref_type, size_t>`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct FilePart {
    pub(crate) r#ref: usize,
    pub(crate) size: usize,
}

/// A vector of the allocator. Those of its methods that only read it write nothing, so that more than one
/// thread can use them, as in C++. No method returns a reference into the vector.
#[repr(transparent)]
struct Member<T: Movable + 'static>(UnsafeCell<OwnedVec<T>>);

/// The vector of a [`Member`], which goes back when this is dropped. The member is empty until then, so
/// this is only for what no other thread uses at the same time.
struct Taken<'a, T: Movable + 'static> {
    member: &'a Member<T>,
    vec: OwnedVec<T>,
}

/// The functions that run while the vector is borrowed are `fn` pointers, not closures, and what they get
/// and return is `'static`. So they can't have a reference to the allocator, and can't keep one into the
/// vector.
impl<T: Movable> Member<T> {
    const fn new() -> Self {
        Member(UnsafeCell::new(OwnedVec::new()))
    }

    fn read<A: 'static, R: 'static>(&self, args: A, read: fn(&OwnedVec<T>, A) -> R) -> R {
        // SAFETY: the vector is constructed, and `read` can't reach it to change it.
        read(unsafe { &*self.0.get() }, args)
    }

    fn change<A: 'static, R: 'static>(&self, args: A, change: fn(&mut OwnedVec<T>, A) -> R) -> R {
        // SAFETY: the vector is constructed, and `change` can't reach it in another way.
        change(unsafe { &mut *self.0.get() }, args)
    }

    fn len(&self) -> usize {
        self.read((), |vec, ()| vec.len())
    }

    /// What `get` returns for the element at `ndx`, if there is one.
    fn get<R: 'static>(&self, ndx: usize, get: fn(&T) -> R) -> Option<R> {
        self.read((ndx, get), |vec, (ndx, get)| vec.as_slice().get(ndx).map(get))
    }

    /// What `get` returns for each element.
    fn values<R: 'static>(&self, get: fn(&T) -> R) -> impl Iterator<Item = R> + '_ {
        (0..).map_while(move |ndx| self.get(ndx, get))
    }

    /// `emplace_back(args...)`: a new buffer is allocated before `make` makes the element.
    fn emplace_back<A: 'static>(&self, args: A, make: fn(A) -> T) {
        self.change((args, make), |vec, (args, make)| {
            vec.emplace_back(|| make(args)); // Throws
        })
    }

    /// Calls `change` with each element.
    fn change_each<A: Copy + 'static>(&self, args: A, change: fn(&mut T, A)) {
        self.change((args, change), |vec, (args, change)| {
            vec.as_mut_slice().iter_mut().for_each(|value| change(value, args));
        })
    }

    /// Calls `set` with the element at `ndx`, which must exist.
    fn set<A: 'static>(&self, ndx: usize, args: A, set: fn(&mut T, A)) {
        self.change((ndx, args, set), |vec, (ndx, args, set)| set(&mut vec.as_mut_slice()[ndx], args))
    }

    /// `pop_back`, which here returns the element.
    fn pop(&self) -> Option<T> {
        self.change((), |vec, ()| vec.pop())
    }

    /// `clear()`, which keeps the buffer.
    fn clear(&self) {
        self.change((), |vec, ()| vec.clear())
    }

    fn take(&self) -> Taken<'_, T> {
        Taken { member: self, vec: self.replace(OwnedVec::new()) }
    }

    fn replace(&self, new: OwnedVec<T>) -> OwnedVec<T> {
        self.change(new, core::mem::replace)
    }

    /// `~vector()`
    fn free(&self) {
        drop(self.replace(OwnedVec::new()));
    }
}

impl<T: Movable> Deref for Taken<'_, T> {
    type Target = OwnedVec<T>;
    fn deref(&self) -> &OwnedVec<T> {
        &self.vec
    }
}

impl<T: Movable> DerefMut for Taken<'_, T> {
    fn deref_mut(&mut self) -> &mut OwnedVec<T> {
        &mut self.vec
    }
}

impl<T: Movable> Drop for Taken<'_, T> {
    fn drop(&mut self) {
        drop(self.member.replace(core::mem::replace(&mut self.vec, OwnedVec::new())));
    }
}

/// `SlabAlloc`. A reference to one is a promise that it is constructed and that it stays in place.
///
/// More than one thread can use it, by the rules of C++: one thread allocates and frees nodes, and any
/// thread can read them and extend the mappings. What the second can change is protected by the mutex.
#[repr(C)]
pub struct SlabAlloc {
    base: Allocator,
    config: Cell<Config>,
    /// `m_block_map`: the blocks in slabs that are free.
    free_blocks: UnsafeCell<RbTree<SizeClass>>,
    /// Finds out that two threads allocate or free nodes.
    changes: RaceDetector,
    mappings: Member<MapEntry>,
    translation_table_size: Cell<usize>,
    /// Changes when a mapping is replaced, so that all addresses in it are out of date.
    mapping_version: AtomicU64,
    youngest_live_version: Cell<u64>,
    mapping_mutex: Mutex,
    file: UnsafeCell<File>,
    old_mappings: Member<OldMapping>,
    old_translations: Member<OldRefTranslation>,
    /// The start of the file or buffer, if there is one.
    data: Cell<*mut u8>,
    initial_section_size: usize,
    section_shifts: i32,
    attach_mode: Cell<AttachMode>,
    free_space: Cell<FreeSpace>,
    slabs: Member<Slab>,
    /// `m_virtual_file_buffer`: the sections of a file in memory.
    memory: Member<MemBuffer>,
    /// `m_free_read_only`: the parts of the file that this transaction made free, by ref.
    free_in_file: UnsafeCell<RbTree<FilePart>>,
    write_observer: Cell<*mut u8>,
    /// The size of the nodes that a commit must write.
    commit_size: Cell<usize>,
    /// The size of a file in memory.
    virtual_file_size: Cell<usize>,
    debug_out: bool,
}
const _: () = {
    assert!(size_of::<SlabAlloc>() == L::SlabAlloc_SIZE);
    assert!(offset_of!(SlabAlloc, config) == L::SlabAlloc_m_cfg);
    assert!(offset_of!(SlabAlloc, free_blocks) == L::SlabAlloc_m_block_map);
    assert!(offset_of!(SlabAlloc, changes) == L::SlabAlloc_m_block_map + L::StdMap_SIZE);
    assert!(offset_of!(SlabAlloc, mappings) == L::SlabAlloc_m_mappings);
    assert!(offset_of!(SlabAlloc, translation_table_size) == L::SlabAlloc_m_translation_table_size);
    assert!(offset_of!(SlabAlloc, mapping_version) == L::SlabAlloc_m_mapping_version);
    assert!(offset_of!(SlabAlloc, youngest_live_version) == L::SlabAlloc_m_youngest_live_version);
    assert!(offset_of!(SlabAlloc, mapping_mutex) == L::SlabAlloc_m_mapping_mutex);
    assert!(offset_of!(SlabAlloc, file) == L::SlabAlloc_m_file);
    assert!(offset_of!(SlabAlloc, old_mappings) == L::SlabAlloc_m_old_mappings);
    assert!(offset_of!(SlabAlloc, old_translations) == L::SlabAlloc_m_old_translations);
    assert!(offset_of!(SlabAlloc, data) == L::SlabAlloc_m_data);
    assert!(offset_of!(SlabAlloc, initial_section_size) == L::SlabAlloc_m_initial_section_size);
    assert!(offset_of!(SlabAlloc, section_shifts) == L::SlabAlloc_m_section_shifts);
    assert!(offset_of!(SlabAlloc, attach_mode) == L::SlabAlloc_m_attach_mode);
    assert!(offset_of!(SlabAlloc, free_space) == L::SlabAlloc_m_free_space_state);
    assert!(offset_of!(SlabAlloc, slabs) == L::SlabAlloc_m_slabs);
    assert!(offset_of!(SlabAlloc, memory) == L::SlabAlloc_m_virtual_file_buffer);
    assert!(offset_of!(SlabAlloc, free_in_file) == L::SlabAlloc_m_free_read_only);
    assert!(offset_of!(SlabAlloc, write_observer) == L::SlabAlloc_m_write_observer);
    assert!(offset_of!(SlabAlloc, commit_size) == L::SlabAlloc_m_commit_size);
    assert!(offset_of!(SlabAlloc, virtual_file_size) == L::SlabAlloc_m_virtual_file_size);
    assert!(offset_of!(SlabAlloc, debug_out) == L::SlabAlloc_m_debug_out);
};

impl SlabAlloc {
    /// `SlabAlloc()`
    ///
    /// # Safety
    /// `this` must be writable. The allocator must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self) {
        macro_rules! init {
            ($($field:ident: $value:expr,)*) => {
                // SAFETY: same contract.
                unsafe { $((&raw mut (*this).$field).write($value);)* }
            };
        }
        init! {
            base: Allocator::new(&raw const VTABLE_SLAB_ALLOC.methods),
            config: Cell::new(Config::DEFAULT),
            changes: RaceDetector::new(),
            mappings: Member::new(),
            translation_table_size: Cell::new(0),
            mapping_version: AtomicU64::new(1),
            youngest_live_version: Cell::new(1),
            mapping_mutex: Mutex::new(),
            old_mappings: Member::new(),
            old_translations: Member::new(),
            data: Cell::new(null_mut()),
            initial_section_size: SECTION_SIZE,
            section_shifts: 0,
            attach_mode: Cell::new(AttachMode::None),
            free_space: Cell::new(FreeSpace::Clean),
            slabs: Member::new(),
            memory: Member::new(),
            write_observer: Cell::new(null_mut()),
            commit_size: Cell::new(0),
            virtual_file_size: Cell::new(0),
            debug_out: false,
        }
        // SAFETY: same contract. These stay in place with the allocator.
        unsafe {
            RbTree::<SizeClass>::construct((&raw mut (*this).free_blocks).cast());
            File::construct((&raw mut (*this).file).cast());
            RbTree::<FilePart>::construct((&raw mut (*this).free_in_file).cast());
        }
    }

    /// `~SlabAlloc()`
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again. The same goes for all nodes.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract. This destroys the last member first, as C++ does. What is left needs no
        // destructor.
        noexcept(|| unsafe {
            let this = &*this;
            if this.is_attached() {
                this.detach();
            }
            RbTree::destroy(this.free_in_file.get(), |_| ());
            this.memory.free();
            this.slabs.free();
            this.old_translations.free();
            this.old_mappings.free();
            File::destroy(this.file.get());
            this.mappings.free();
            RbTree::destroy(this.free_blocks.get(), |_| ());
        })
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        (&raw const *self).cast_mut().cast()
    }

    /// `is_attached()`
    pub(crate) fn is_attached(&self) -> bool {
        self.attach_mode.get() != AttachMode::None
    }

    /// `is_in_memory()`
    pub(crate) fn is_in_memory(&self) -> bool {
        self.attach_mode.get() == AttachMode::Heap
    }

    /// `set_read_only(read_only)`
    pub(crate) fn set_read_only(&self, read_only: bool) {
        self.base.set_read_only(read_only);
    }

    /// `get_baseline()`: the end of the refs in the file.
    pub(crate) fn baseline(&self) -> usize {
        self.base.baseline().load(Ordering::Relaxed)
    }

    fn set_baseline(&self, baseline: usize) {
        self.base.baseline().store(baseline, Ordering::SeqCst);
    }

    /// `m_mapping_version`: changes when a part of the file gets another address.
    pub(crate) fn mapping_version(&self) -> u64 {
        self.mapping_version.load(Ordering::Relaxed)
    }

    /// `get_commit_size()`
    pub(crate) fn commit_size(&self) -> usize {
        self.commit_size.get()
    }

    /// `get_file()`: the attached file.
    pub(crate) fn file(&self) -> &File {
        // SAFETY: only `attach_file` changes it in another way than through a shared reference, when it is
        // not in use.
        unsafe { &*self.file.get() }
    }

    /// `get_total_size()`: that of the file and all slabs.
    pub(crate) fn total_size(&self) -> usize {
        self.slabs.values(|slab| slab.ref_end).last().unwrap_or(self.baseline())
    }

    /// Calls `f` with `get_file_path_for_assertions()`.
    pub(crate) fn with_file_path<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        // SAFETY: the function constructs the string.
        unsafe {
            with_built_string(
                |path| {
                    get_path(path, self.file()); // Throws
                },
                f,
            ) // Throws
        }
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
                top.init_from_ref(top_ref); // Throws
            }
            top
        };
        f(&top) // Throws
    }

    /// `REALM_ASSERT_RELEASE_EX(condition, values..., get_file_path_for_assertions())`
    fn check(&self, holds: bool, message: &CStr, line: i64, names: &CStr, values: &[usize]) {
        if holds {
            return;
        }
        self.with_file_path(|path| {
            let mut args = LocalVec::new();
            values.iter().for_each(|value| args.push(Printable::uint(*value as u64)));
            args.push(Printable::bytes(path));
            let mut list = [args.as_ptr() as usize, args.len()];
            let (message, names) = (message.as_ptr().cast(), names.as_ptr().cast());
            const FILE: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/alloc_slab.cpp\0");
            // SAFETY: the strings end with a NUL, and this is the `initializer_list` of the values.
            unsafe { crate::terminate::terminate_with_info(message, FILE.as_ptr(), line, names, &mut list) }
        })
    }

    // --- Allocating nodes ---

    /// `do_alloc(size)`
    fn alloc(&self, size: usize) -> MemRef {
        let _section = self.changes.enter(); // Throws
        let names = c"(size, get_file_path_for_assertions())";
        self.check(size < SECTION_SIZE, c"Assertion failed: size < (1 << section_shift)", 205, names, &[size]);
        if self.free_space.get() == FreeSpace::Invalid {
            throw_invalid_free_space();
        }
        self.free_space.set(FreeSpace::Dirty);
        self.commit_size.set(self.commit_size.get().wrapping_add(size));
        let block = self.allocate_block(block_size(size)); // Throws
        block.mark_allocated();
        MemRef { addr: block.as_ptr(), r#ref: block.r#ref() }
    }

    /// `do_free(ref, addr)`
    ///
    /// # Safety
    /// `addr` must be the address of the node at `ref`, which is not used again.
    unsafe fn free(&self, r#ref: usize, addr: *mut u8) {
        let _section = self.changes.enter(); // Throws
        let is_in_file = r#ref < self.baseline();
        // SAFETY: same contract. A node in the file has no capacity in its header.
        let size = unsafe {
            if is_in_file {
                get_byte_size_from_header(addr)
            } else {
                get_capacity_from_header(addr)
            }
        };
        if self.free_space.get() == FreeSpace::Invalid {
            return;
        }
        self.free_space.set(FreeSpace::Dirty);
        if is_in_file {
            if try_catch_all(|| self.free_file_part(r#ref, size)) {
                self.free_space.set(FreeSpace::Invalid);
            }
        } else {
            self.commit_size.set(self.commit_size.get().wrapping_sub(size));
            // SAFETY: same contract. A node that is not in the file is a block in a slab.
            self.free_node(r#ref, unsafe { Block::from_ptr(addr) }); // Throws
        }
    }

    /// Adds a part to those of the file that are free. It merges with those next to it.
    fn free_file_part(&self, r#ref: usize, mut size: usize) {
        let names = c"(ref, get_file_path_for_assertions())";
        self.check(r#ref != 0, c"Assertion failed: ref != 0", 530, names, &[r#ref]);
        self.check(r#ref & 7 == 0, c"Assertion failed: !(ref & 7)", 531, names, &[r#ref]);
        // SAFETY: the map is constructed. Only the thread that allocates and frees nodes uses it, and
        // nothing below uses it in another way.
        let mut place = Cursor::end(unsafe { &mut *self.free_in_file.get() });
        place.seek(|part| part.r#ref < r#ref);
        if let Some(next) = place.value().copied() {
            self.check(
                r#ref.wrapping_add(size) <= next.r#ref,
                c"Assertion failed: ref + size <= next->first",
                534,
                c"(ref, size, next->first, next->second, get_file_path_for_assertions())",
                &[r#ref, size, next.r#ref, next.size],
            );
            if r#ref + size == next.r#ref {
                size += next.size;
                place.remove();
                place.seek(|part| part.r#ref < r#ref);
            }
        }
        if place.move_back() {
            if let Some(prev) = place.value_mut() {
                self.check(
                    prev.r#ref.wrapping_add(prev.size) <= r#ref,
                    c"Assertion failed: prev->first + prev->second <= ref",
                    548,
                    c"(ref, size, prev->first, prev->second, get_file_path_for_assertions())",
                    &[r#ref, size, prev.r#ref, prev.size],
                );
                if prev.r#ref + prev.size == r#ref {
                    prev.size += size;
                    return;
                }
            }
        }
        place.insert_equal(FilePart { r#ref, size }, |part| part.r#ref > r#ref); // Throws
    }

    /// `consolidate_free_read_only()`: how many parts of the file this transaction made free. Throws
    /// if memory ran out before.
    pub(crate) fn consolidate_free_read_only(&self) -> usize {
        let _section = self.changes.enter(); // Throws
        self.free_file_parts().len() // Throws
    }

    /// The parts of the file that this transaction made free. Throws if memory ran out before.
    fn free_file_parts(&self) -> &RbTree<FilePart> {
        if self.free_space.get() == FreeSpace::Invalid {
            throw_invalid_free_space();
        }
        // SAFETY: the map is constructed. Only `free` and `reset_free_space_tracking` change it. The one
        // that uses the result does so between writing nodes, when nothing calls these.
        unsafe { &*self.free_in_file.get() }
    }

    /// `get_free_read_only()`: the parts of the file that this transaction made free, by ref. Throws
    /// if memory ran out before.
    pub(crate) fn free_read_only(&self) -> impl Iterator<Item = FilePart> + '_ {
        self.free_file_parts().iter().copied() // Throws
    }

    /// `reset_free_space_tracking()`: forgets all memory that is not in the file.
    ///
    /// # Safety
    /// No node that is not in the file is used after this.
    pub(crate) unsafe fn reset_free_space_tracking(&self) {
        let _section = self.changes.enter(); // Throws
        if self.free_space.get() == FreeSpace::Clean {
            return;
        }
        // SAFETY: as in `free_file_part`. A part needs no destructor.
        unsafe { RbTree::clear(self.free_in_file.get(), |_| ()) };
        self.free_extra_slabs();
        self.rebuild_free_blocks(); // Throws
        self.free_space.set(FreeSpace::Clean);
        self.commit_size.set(0);
    }

    // --- The file ---

    /// `get_file_size()`: also if the file is in memory.
    pub(crate) fn file_size(&self) -> usize {
        if self.attach_mode.get() == AttachMode::SharedFile {
            get_size(self.file()) as usize // Throws
        } else {
            self.virtual_file_size.get()
        }
    }

    /// `resize_file(size)`: makes the file larger.
    pub(crate) fn resize_file(&self, size: usize) {
        if self.attach_mode.get() == AttachMode::SharedFile {
            prealloc(self.file(), size as i64); // Throws
            if self.config.get().syncs_to_disk() {
                file_sync(self.file()); // Throws
            }
        } else {
            if size > self.memory_size() {
                self.add_memory(); // Throws
            }
            self.virtual_file_size.set(size);
        }
    }

    /// `find_section_in_range(start, free_size, size)`: the first place in `[start, start + free_size)`
    /// for `size` bytes that are all in one section.
    pub(crate) fn find_section_in_range(start: usize, free_size: usize, size: usize) -> Option<usize> {
        let end = start.wrapping_add(free_size);
        let mut position = start;
        while position.wrapping_add(size) <= end {
            let section_end = align_to_section(position + 1);
            if position.wrapping_add(size) <= section_end {
                return Some(position);
            }
            position = section_end;
        }
        None
    }

    /// `detach()`
    ///
    /// # Safety
    /// No node is used after this.
    pub(crate) unsafe fn detach(&self) {
        // SAFETY: same contract.
        unsafe { self.detach_from(false) }
    }

    /// `detach(keep_file_open)`
    ///
    /// # Safety
    /// No node is used after this.
    unsafe fn detach_from(&self, keep_file_open: bool) {
        drop(self.replace_translations(None));
        self.translation_table_size.set(0);
        self.set_read_only(true);
        // SAFETY: same contract.
        unsafe { self.purge_old_mappings(u64::MAX, 0) };
        match self.attach_mode.get() {
            AttachMode::None | AttachMode::UsersBuffer => {}
            AttachMode::OwnedBuffer => {
                // SAFETY: the buffer is null or from `new char[]`, and this owns it.
                drop(unsafe { CharArray::from_raw(self.data.replace(null_mut())) });
            }
            AttachMode::SharedFile | AttachMode::UnsharedFile => {
                self.data.set(null_mut());
                self.mappings.clear();
                self.youngest_live_version.set(0);
                if !keep_file_open {
                    self.file().close();
                }
            }
            AttachMode::Heap => self.data.set(null_mut()),
        }
        self.slabs.clear();
        self.clear_free_blocks();
        self.attach_mode.set(AttachMode::None);
    }
}

// --- Exceptions ------------------------------------------------------------------------

extern "C" {
    #[link_name = "_ZTVN10__cxxabiv121__vmi_class_type_infoE"]
    static VMI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTISt9exception"]
    static STD_EXCEPTION_TI: u8;
    #[link_name = "_ZNSt9exceptionD2Ev"]
    fn std_exception_d2(this: *mut u8);
}

/// The typeinfo of the anonymous class `InvalidFreeSpace`. `std::exception` is a private base of it, so this
/// has the form for more than one base class.
#[repr(C)]
struct InvalidFreeSpaceTypeInfo {
    vptr: Slot,
    name: Slot,
    flags: u32,
    base_count: u32,
    base: Slot,
    offset_flags: isize,
}

static TI_INVALID_FREE_SPACE: InvalidFreeSpaceTypeInfo = InvalidFreeSpaceTypeInfo {
    vptr: Slot::new((&raw const VMI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    name: Slot::new(c"*N12_GLOBAL__N_116InvalidFreeSpaceE".as_ptr().cast()),
    flags: 0,
    base_count: 1,
    base: Slot::new(&raw const STD_EXCEPTION_TI),
    offset_flags: 0,
};

static VTABLE_INVALID_FREE_SPACE: [Slot; 5] = [
    Slot::new(core::ptr::null()),
    Slot::new((&raw const TI_INVALID_FREE_SPACE).cast()),
    Slot::new(invalid_free_space_d1 as *const u8),
    Slot::new(invalid_free_space_d0 as *const u8),
    Slot::new(invalid_free_space_what as *const u8),
];

/// # Safety
/// `this` must be an `InvalidFreeSpace` that is not used again.
unsafe extern "C" fn invalid_free_space_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { std_exception_d2(this) }
}

/// # Safety
/// As for [`invalid_free_space_d1`], and `this` must be from `operator new`.
unsafe extern "C" fn invalid_free_space_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        std_exception_d2(this);
        operator_delete(this, size_of::<*const u8>());
    }
}

extern "C" fn invalid_free_space_what(_this: *const u8) -> *const c_char {
    c"Free space tracking was lost due to out-of-memory. The Realm file must be closed and reopened before \
      further writes can be performed."
        .as_ptr()
}

#[cold]
fn throw_invalid_free_space() -> ! {
    // SAFETY: the class has only its vptr.
    unsafe {
        let exception = PendingException::new(size_of::<*const u8>()); // Throws
        exception.ptr().cast::<*const u8>().write(address_point(&VTABLE_INVALID_FREE_SPACE));
        exception.throw((&raw const TI_INVALID_FREE_SPACE).cast(), invalid_free_space_d1)
    }
}

/// `SlabAlloc::Retry`
#[export_name = "_ZTSN5realm9SlabAlloc5RetryE"]
pub static TS_RETRY: [u8; 25] = name_bytes("N5realm9SlabAlloc5RetryE\0");
#[export_name = "_ZTIN5realm9SlabAlloc5RetryE"]
pub static TI_RETRY: [Slot; 2] = class_type_info(&TS_RETRY);

// --- C++ names -------------------------------------------------------------------------

#[export_name = "_ZTSN5realm9SlabAllocE"]
pub static TS_SLAB_ALLOC: [u8; 19] = name_bytes("N5realm9SlabAllocE\0");
#[export_name = "_ZTIN5realm9SlabAllocE"]
pub static TI_SLAB_ALLOC: [Slot; 3] =
    si_class_type_info(&TS_SLAB_ALLOC, crate::alloc::rtti::TI_ALLOCATOR.as_ptr().cast());
#[export_name = "_ZTVN5realm9SlabAllocE"]
pub(crate) static VTABLE_SLAB_ALLOC: Vtable = Vtable {
    prefix: [Slot::new(core::ptr::null()), Slot::new(TI_SLAB_ALLOC.as_ptr().cast())],
    methods: AllocatorMethods {
        destroy: slab_alloc_d1,
        delete: slab_alloc_d0,
        verify: slab_alloc_verify,
        do_alloc,
        do_realloc,
        do_free,
        do_translate,
        get_or_add_xover_mapping: mapping::get_or_add_xover_mapping,
    },
};

/// `SlabAlloc::SlabAlloc()`
///
/// # Safety
/// As for [`SlabAlloc::construct`].
#[export_name = "_ZN5realm9SlabAllocC1Ev"]
pub unsafe extern "C-unwind" fn slab_alloc_c1(this: *mut SlabAlloc) {
    // SAFETY: same contract.
    unsafe { SlabAlloc::construct(this) }
}

/// `SlabAlloc::SlabAlloc()`
///
/// # Safety
/// As for [`SlabAlloc::construct`].
#[export_name = "_ZN5realm9SlabAllocC2Ev"]
pub unsafe extern "C-unwind" fn slab_alloc_c2(this: *mut SlabAlloc) {
    // SAFETY: same contract.
    unsafe { SlabAlloc::construct(this) }
}

/// `SlabAlloc::~SlabAlloc() noexcept`
///
/// # Safety
/// `this` must be a [`SlabAlloc`], as for [`SlabAlloc::destroy`].
#[export_name = "_ZN5realm9SlabAllocD1Ev"]
pub unsafe extern "C" fn slab_alloc_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { SlabAlloc::destroy(this.cast()) }
}

/// `SlabAlloc::~SlabAlloc() noexcept`
///
/// # Safety
/// As for [`slab_alloc_d1`].
#[export_name = "_ZN5realm9SlabAllocD2Ev"]
pub unsafe extern "C" fn slab_alloc_d2(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { SlabAlloc::destroy(this.cast()) }
}

/// The deleting destructor.
///
/// # Safety
/// As for [`slab_alloc_d1`], and `this` must be from `operator new`.
#[export_name = "_ZN5realm9SlabAllocD0Ev"]
pub unsafe extern "C" fn slab_alloc_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        SlabAlloc::destroy(this.cast());
        operator_delete(this, size_of::<SlabAlloc>());
    }
}

/// `void verify() const`: empty without `REALM_DEBUG`.
#[export_name = "_ZNK5realm9SlabAlloc6verifyEv"]
pub extern "C" fn slab_alloc_verify(_this: *const u8) {}

/// `util::File& get_file()`
#[export_name = "_ZN5realm9SlabAlloc8get_fileEv"]
pub extern "C" fn get_file(this: &SlabAlloc) -> &File {
    this.file()
}

/// `void detach(bool keep_file_attached = false) noexcept`
///
/// # Safety
/// As for [`SlabAlloc::detach`].
#[export_name = "_ZN5realm9SlabAlloc6detachEb"]
pub unsafe extern "C" fn slab_alloc_detach(this: &SlabAlloc, keep_file_open: u32) {
    // SAFETY: same contract.
    noexcept(|| unsafe { this.detach_from(keep_file_open as u8 != 0) })
}

/// `MemRef do_alloc(size_t size)`
///
/// # Safety
/// `this` must be a [`SlabAlloc`].
#[export_name = "_ZN5realm9SlabAlloc8do_allocEm"]
pub unsafe extern "C-unwind" fn do_alloc(this: *mut u8, size: usize) -> MemRef {
    // SAFETY: same contract.
    unsafe { &*this.cast::<SlabAlloc>() }.alloc(size) // Throws
}

/// `void do_free(ref_type, char* addr)`
///
/// # Safety
/// `this` must be a [`SlabAlloc`]. `addr` must be the address of the node at `ref`, which is not used again.
#[export_name = "_ZN5realm9SlabAlloc7do_freeEmPc"]
pub unsafe extern "C-unwind" fn do_free(this: *mut u8, r#ref: usize, addr: *mut u8) {
    // SAFETY: same contract.
    unsafe { (*this.cast::<SlabAlloc>()).free(r#ref, addr) } // Throws
}

/// `MemRef do_realloc(ref_type, char* addr, size_t old_size, size_t new_size)`
///
/// # Safety
/// As for [`do_free`]. The node must have at least the old size, which is not more than the new one.
#[export_name = "_ZN5realm9SlabAlloc10do_reallocEmPcmm"]
pub unsafe extern "C-unwind" fn do_realloc(
    this: *mut u8,
    r#ref: usize,
    addr: *mut u8,
    old_size: usize,
    new_size: usize,
) -> MemRef {
    // SAFETY: same contract. The new node is not in the old one.
    unsafe {
        let this = &*this.cast::<SlabAlloc>();
        let new = this.alloc(new_size); // Throws
        new.addr.copy_from_nonoverlapping(addr, old_size);
        this.free(r#ref, addr); // Throws
        new
    }
}

/// `char* do_translate(ref_type) const noexcept`: never called, because there is always a table.
#[export_name = "_ZNK5realm9SlabAlloc12do_translateEm"]
pub extern "C-unwind" fn do_translate(_this: *const u8, _ref: usize) -> *mut u8 {
    null_mut()
}

/// `size_t consolidate_free_read_only()`
#[export_name = "_ZN5realm9SlabAlloc26consolidate_free_read_onlyEv"]
pub extern "C-unwind" fn consolidate_free_read_only(this: &SlabAlloc) -> usize {
    this.consolidate_free_read_only() // Throws
}

/// `std::string get_file_path_for_assertions() const`
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZNK5realm9SlabAlloc28get_file_path_for_assertionsB5cxx11Ev"]
pub unsafe extern "C-unwind" fn get_file_path_for_assertions(ret: *mut StdString, this: &SlabAlloc) -> *mut StdString {
    // SAFETY: same contract.
    unsafe { get_path(ret, this.file()) } // Throws
}

/// `size_t get_total_size() const noexcept`
#[export_name = "_ZNK5realm9SlabAlloc14get_total_sizeEv"]
pub extern "C" fn get_total_size(this: &SlabAlloc) -> usize {
    this.total_size()
}

/// `void reset_free_space_tracking()`
///
/// # Safety
/// As for [`SlabAlloc::reset_free_space_tracking`].
#[export_name = "_ZN5realm9SlabAlloc25reset_free_space_trackingEv"]
pub unsafe extern "C-unwind" fn reset_free_space_tracking(this: &SlabAlloc) {
    // SAFETY: same contract.
    unsafe { this.reset_free_space_tracking() } // Throws
}

/// `const Chunks& get_free_read_only() const`
#[export_name = "_ZNK5realm9SlabAlloc18get_free_read_onlyEv"]
pub extern "C-unwind" fn get_free_read_only(this: &SlabAlloc) -> *const u8 {
    (&raw const *this.free_file_parts()).cast() // Throws
}

/// `size_t find_section_in_range(size_t start_pos, size_t free_chunk_size, size_t request_size) const noexcept`
#[export_name = "_ZNK5realm9SlabAlloc21find_section_in_rangeEmmm"]
pub extern "C" fn find_section_in_range(_this: &SlabAlloc, start: usize, free_size: usize, size: usize) -> usize {
    SlabAlloc::find_section_in_range(start, free_size, size).unwrap_or(0)
}

/// `void resize_file(size_t new_file_size)`
#[export_name = "_ZN5realm9SlabAlloc11resize_fileEm"]
pub extern "C-unwind" fn resize_file(this: &SlabAlloc, size: usize) {
    this.resize_file(size) // Throws
}
