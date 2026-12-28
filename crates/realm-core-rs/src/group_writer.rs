//! Port of `realm/group_writer.cpp`: the commit-time writer that places every
//! modified array node in free file space and then writes the free-lists and
//! the top array (`GroupWriter`), the memory-mapped write windows it writes
//! through (`windows`), and the header flip that makes a snapshot current
//! (`committer`).
//!
//! The free-space search decides where every node of every commit lands in
//! the file, so the `.realm` bytes depend on it directly. It keeps its
//! candidates in a `std::multimap<size_t, size_t>` (size -> position), and the
//! order of equal keys in that multimap decides which chunk is picked. The
//! map, the vectors and the sort are therefore those of libstdc++ (`rb_tree`,
//! `libstdcxx`, `std_sort`), also because the heap allocation sequence during
//! a commit can reach the file through recycled heap bytes (see JOURNAL,
//! "oracle heap leak").
//!
//! Release build: `REALM_ASSERT` / `REALM_ASSERT_3` are compiled out, and
//! `REALM_ASSERT_RELEASE[_EX]` call `util::terminate[_with_info]` with the
//! C++'s stringified condition. `REALM_DEBUG` is off, so `map_reachable` and
//! `dump` do not exist and `backdate`'s `is_referenced` is always false.
//! `SimulatedFailure::trigger` compiles to nothing.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, UnsafeCell};
use core::ffi::CStr;
use core::mem::offset_of;
use core::ptr::null;

use crate::abi::array::{destroy_ref, Array, ArrayCell, DestroyDeepGuard, LocalArray};
use crate::abi::layout as L;
use crate::abi::vtable::{address_point, name_bytes, si_class_type_info, Slot};
use crate::alloc_slab::handle::SlabAlloc;
use crate::array::write_ref;
use crate::cxx::{noexcept, operator_delete, OnUnwind};
use crate::db::durability;
use crate::error_codes::code;
use crate::file_mapper::round_up_to_page_size;
use crate::libstdcxx::{CxxBox, LocalVec, Movable, OwnedVec, StdVec, VecCell};
use crate::rb_tree::{Cursor, RbTree};
use crate::throw::Class;
use crate::top_ref_map::TopRefMap;
use crate::transaction::Transaction;
use crate::types::Printable;

pub(crate) mod committer;
pub(crate) mod windows;

use windows::WriteWindowMgr;

const GROUP_WRITER_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/group_writer.cpp\0");

const FILE_SIZE_NDX: usize = L::Group_s_file_size_ndx;
const FREE_POS_NDX: usize = L::Group_s_free_pos_ndx;
const FREE_SIZE_NDX: usize = L::Group_s_free_size_ndx;
const FREE_VERSION_NDX: usize = L::Group_s_free_version_ndx;
const VERSION_NDX: usize = L::Group_s_version_ndx;
const HISTORY_NDX: usize = L::Group_s_hist_ref_ndx;
const EVACUATION_NDX: usize = L::Group_s_evacuation_point_ndx;

// --- Assertions ------------------------------------------------------------------------

/// `REALM_ASSERT_RELEASE(condition)`
fn check(condition: bool, message: &CStr, line: i64) {
    if !condition {
        let mut none = [0usize; 2];
        // SAFETY: the strings end with a NUL.
        unsafe { crate::terminate::terminate(message.as_ptr().cast(), GROUP_WRITER_CPP.as_ptr(), line, &mut none) }
    }
}

/// `REALM_ASSERT_RELEASE_EX(condition, values...)`. `names` has the text of the values.
fn check_values(condition: bool, message: &CStr, line: i64, names: &CStr, values: &[usize]) {
    if !condition {
        let mut args = LocalVec::new();
        values.iter().for_each(|value| args.push(Printable::uint(*value as u64)));
        fail(message, line, names, &args)
    }
}

/// `REALM_ASSERT_RELEASE_EX(!(value & 7), value)`
fn check_aligned(value: usize, message: &CStr, line: i64, name: &CStr) {
    check_values(value & 7 == 0, message, line, name, &[value]);
}

#[cold]
fn fail(message: &CStr, line: i64, names: &CStr, values: &[Printable]) -> ! {
    let (message, names) = (message.as_ptr().cast(), names.as_ptr().cast());
    let mut list = [values.as_ptr() as usize, values.len()];
    // SAFETY: the strings end with a NUL, and this is the `initializer_list` of the values.
    unsafe { crate::terminate::terminate_with_info(message, GROUP_WRITER_CPP.as_ptr(), line, names, &mut list) }
}

// --- Free space ------------------------------------------------------------------------

/// `GroupWriter::FreeSpaceEntry`: a part of the file that is free from a version on.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FreeSpaceEntry {
    r#ref: usize,
    size: usize,
    released_at_version: u64,
}
const _: () = {
    assert!(size_of::<FreeSpaceEntry>() == L::GroupWriter_FreeSpaceEntry_SIZE);
    assert!(offset_of!(FreeSpaceEntry, r#ref) == L::GroupWriter_FreeSpaceEntry_ref);
    assert!(offset_of!(FreeSpaceEntry, size) == L::GroupWriter_FreeSpaceEntry_size);
    assert!(offset_of!(FreeSpaceEntry, released_at_version) == L::GroupWriter_FreeSpaceEntry_released_at_version);
};

/// A part of the file that can be used now: `std::pair<const size_t, size_t>`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Chunk {
    size: usize,
    position: usize,
}

/// `std::multimap<size_t, size_t>`: the chunks by size.
type SizeMap = RbTree<Chunk>;

/// A place in the map of chunks, for a search that also changes it.
type ChunkCursor<'a> = Cursor<'a, Chunk>;

impl ChunkCursor<'_> {
    /// `emplace(size, position)`: goes to the new chunk, which is after all others of this size.
    fn add_chunk(&mut self, size: usize, position: usize) {
        self.insert_equal(Chunk { size, position }, |other| size < other.size); // Throws
    }

    /// `lower_bound(size)`
    fn seek_size(&mut self, size: usize) {
        self.seek(|chunk| chunk.size < size);
    }

    /// The chunk here. This must not be the end.
    fn chunk(&self) -> Chunk {
        *self.value().expect("the search found a chunk")
    }
}

/// `std::multimap<size_t, size_t>::iterator`, which is the address of a node.
type FreeListElement = *mut u8;

/// Makes one entry of those that are next to each other. The others get the size 0.
fn merge_adjacent_entries(list: &mut [FreeSpaceEntry]) {
    let mut last = 0;
    for ndx in 1..list.len() {
        let FreeSpaceEntry { r#ref, size, .. } = list[ndx];
        if list[last].r#ref.wrapping_add(list[last].size) == r#ref {
            list[last].size = list[last].size.wrapping_add(size);
            list[ndx].size = 0;
        } else {
            last = ndx;
        }
    }
}

/// Adds the entries that are not empty to the chunks.
fn add_to_size_map(list: &[FreeSpaceEntry], chunks: &mut ChunkCursor<'_>) {
    for entry in list.iter().filter(|entry| entry.size != 0) {
        check_aligned(entry.size, c"Assertion failed: !(elem.size & 7)", 1137, c"(elem.size)");
        check_aligned(entry.r#ref, c"Assertion failed: !(elem.ref & 7)", 1138, c"(elem.ref)");
        chunks.add_chunk(entry.size, entry.r#ref); // Throws
    }
}

// --- InMemoryWriter --------------------------------------------------------------------

/// Writes a node of `size` bytes, with a checksum in place of its first 4 bytes.
///
/// # Safety
/// `data` must be readable and `dest` writable for `size` bytes, which must be at least 4.
unsafe fn write_node(dest: *mut u8, data: *const u8, size: usize, checksum: u32) {
    // SAFETY: same contract. The new node is in free space, so it does not overlap the old one.
    unsafe {
        dest.cast::<[u8; 4]>().write(checksum.to_ne_bytes());
        dest.add(4).copy_from_nonoverlapping(data.add(4), size - 4);
    }
}

/// `InMemoryWriter`: writes nodes to a file that is only in memory.
#[repr(C)]
struct InMemoryWriter {
    vptr: *const u8,
    owner: *const GroupWriter<'static>,
    _alloc: *const SlabAlloc,
}
const _: () = assert!(size_of::<InMemoryWriter>() == 24);
// SAFETY: it has no pointer to itself.
unsafe impl Movable for InMemoryWriter {}

unsafe extern "C" fn in_memory_writer_d1(_this: *mut InMemoryWriter) {}

/// # Safety
/// `this` must be from `new`, and is not used again.
unsafe extern "C" fn in_memory_writer_d0(this: *mut InMemoryWriter) {
    // SAFETY: same contract.
    unsafe { operator_delete(this.cast(), size_of::<InMemoryWriter>()) }
}

/// `ref_type InMemoryWriter::write_array(const char*, size_t, uint32_t)`
///
/// # Safety
/// `data` must be a node of `size` bytes.
unsafe extern "C-unwind" fn in_memory_writer_write_array(
    this: &InMemoryWriter,
    data: *const u8,
    size: usize,
    checksum: u32,
) -> usize {
    // SAFETY: the owner has this while it writes.
    let owner = unsafe { &*this.owner };
    let position = owner.get_free_space(size); // Throws
    let dest = owner.alloc.translate_memory_pos(position);
    check(
        !dest.is_null() && dest.addr() & 7 == 0,
        c"Assertion failed: dest_addr && (reinterpret_cast<size_t>(dest_addr) & 7) == 0",
        50,
    );
    // SAFETY: same contract. The file has free space there.
    unsafe { write_node(dest, data, size, checksum) };
    position
}

// --- RTTI and vtables (only group_writer.o emits them) -------------------------------------

extern "C" {
    #[link_name = "_ZTIN5realm5_impl15ArrayWriterBaseE"]
    static TI_ARRAY_WRITER_BASE: u8;
}

static TS_GROUP_WRITER: [u8; 22] = name_bytes("N5realm11GroupWriterE\0");
static TS_IN_MEMORY_WRITER: [u8; 25] = name_bytes("N5realm14InMemoryWriterE\0");
static TI_GROUP_WRITER: [Slot; 3] = si_class_type_info(&TS_GROUP_WRITER, &raw const TI_ARRAY_WRITER_BASE);
static TI_IN_MEMORY_WRITER: [Slot; 3] = si_class_type_info(&TS_IN_MEMORY_WRITER, &raw const TI_ARRAY_WRITER_BASE);

/// offset-to-top, typeinfo, D1, D0, `write_array`.
static GROUP_WRITER_VTABLE: [Slot; 5] = [
    Slot::new(null()),
    Slot::new(TI_GROUP_WRITER.as_ptr().cast()),
    Slot::new(group_writer_d1 as *const u8),
    Slot::new(group_writer_d0 as *const u8),
    Slot::new(group_writer_write_array as *const u8),
];
static IN_MEMORY_WRITER_VTABLE: [Slot; 5] = [
    Slot::new(null()),
    Slot::new(TI_IN_MEMORY_WRITER.as_ptr().cast()),
    Slot::new(in_memory_writer_d1 as *const u8),
    Slot::new(in_memory_writer_d0 as *const u8),
    Slot::new(in_memory_writer_write_array as *const u8),
];
const _: () = assert!(L::ArrayWriterBase_write_array_VSLOT == 16);

// --- GroupWriter -----------------------------------------------------------------------

/// `GroupWriter`. The nodes that it writes come back to it through its vtable, so it is changed only
/// through cells.
#[repr(C)]
pub struct GroupWriter<'a> {
    vptr: *const u8,
    group: &'a Transaction,
    alloc: &'a SlabAlloc,
    durability: u16,
    window_mgr: UnsafeCell<WriteWindowMgr<'a>>,
    /// The three lists of free space that the group has: for each part its position, its size and the
    /// version that made it free.
    free_positions: ArrayCell,
    free_lengths: ArrayCell,
    free_versions: ArrayCell,
    current_version: Cell<u64>,
    oldest_reachable_version: Cell<u64>,
    top_ref_map: UnsafeCell<TopRefMap>,
    any_new_unreachables: Cell<bool>,
    free_space_size: Cell<usize>,
    locked_space_size: Cell<usize>,
    /// Data after this position is to be moved, so that the file can become smaller. 0 if there is none.
    evacuation_limit: Cell<usize>,
    /// The number of commits that will not move data.
    backoff: Cell<i64>,
    logical_size: Cell<usize>,
    /// Free space that a version which is in use still needs.
    not_free_in_file: VecCell<FreeSpaceEntry>,
    /// Free space after the evacuation limit.
    under_evacuation: VecCell<FreeSpaceEntry>,
    size_map: UnsafeCell<SizeMap>,
    evacuation_progress: VecCell<usize>,
}
const _: () = {
    assert!(size_of::<GroupWriter>() == L::GroupWriter_SIZE);
    assert!(offset_of!(GroupWriter, group) == L::GroupWriter_m_group);
    assert!(offset_of!(GroupWriter, alloc) == L::GroupWriter_m_alloc);
    assert!(offset_of!(GroupWriter, durability) == L::GroupWriter_m_durability);
    assert!(offset_of!(GroupWriter, window_mgr) == L::GroupWriter_m_window_mgr);
    assert!(offset_of!(GroupWriter, free_positions) == L::GroupWriter_m_free_positions);
    assert!(offset_of!(GroupWriter, free_lengths) == L::GroupWriter_m_free_lengths);
    assert!(offset_of!(GroupWriter, free_versions) == L::GroupWriter_m_free_versions);
    assert!(offset_of!(GroupWriter, current_version) == L::GroupWriter_m_current_version);
    assert!(offset_of!(GroupWriter, oldest_reachable_version) == L::GroupWriter_m_oldest_reachable_version);
    assert!(offset_of!(GroupWriter, top_ref_map) == L::GroupWriter_m_top_ref_map);
    assert!(offset_of!(GroupWriter, any_new_unreachables) == L::GroupWriter_m_any_new_unreachables);
    assert!(offset_of!(GroupWriter, free_space_size) == L::GroupWriter_m_free_space_size);
    assert!(offset_of!(GroupWriter, locked_space_size) == L::GroupWriter_m_locked_space_size);
    assert!(offset_of!(GroupWriter, evacuation_limit) == L::GroupWriter_m_evacuation_limit);
    assert!(offset_of!(GroupWriter, backoff) == L::GroupWriter_m_backoff);
    assert!(offset_of!(GroupWriter, logical_size) == L::GroupWriter_m_logical_size);
    assert!(offset_of!(GroupWriter, not_free_in_file) == L::GroupWriter_m_not_free_in_file);
    assert!(offset_of!(GroupWriter, under_evacuation) == L::GroupWriter_m_under_evacuation);
    assert!(offset_of!(GroupWriter, size_map) == L::GroupWriter_m_size_map);
    assert!(offset_of!(GroupWriter, evacuation_progress) == L::GroupWriter_m_evacuation_progress);
};

impl<'a> GroupWriter<'a> {
    /// `GroupWriter(transaction, durability, write_marker)`
    ///
    /// # Safety
    /// `this` must be writable, and the writer must stay in place. The transaction must be in a write
    /// transaction. `write_marker` must be null, or a `WriteMarker` that exists longer than this.
    pub(crate) unsafe fn construct(this: *mut Self, group: &'a Transaction, durability: u16, write_marker: *mut u8) {
        let alloc = group.group().slab_alloc();
        // SAFETY: same contract. This constructs all fields, and then the guard destroys the writer if
        // something throws.
        unsafe {
            let window_mgr = WriteWindowMgr::new(alloc, durability, write_marker); // Throws
            (&raw mut (*this).vptr).write(address_point(&GROUP_WRITER_VTABLE));
            (&raw mut (*this).group).write(group);
            (&raw mut (*this).alloc).write(alloc);
            (&raw mut (*this).durability).write(durability);
            (&raw mut (*this).window_mgr).write(UnsafeCell::new(window_mgr));
            for list in [
                &raw mut (*this).free_positions,
                &raw mut (*this).free_lengths,
                &raw mut (*this).free_versions,
            ] {
                Array::construct(list.cast(), alloc.as_ptr());
            }
            (&raw mut (*this).current_version).write(Cell::new(0));
            (&raw mut (*this).oldest_reachable_version).write(Cell::new(0));
            TopRefMap::construct((&raw mut (*this).top_ref_map).cast());
            (&raw mut (*this).any_new_unreachables).write(Cell::new(false));
            (&raw mut (*this).free_space_size).write(Cell::new(0));
            (&raw mut (*this).locked_space_size).write(Cell::new(0));
            (&raw mut (*this).evacuation_limit).write(Cell::new(0));
            (&raw mut (*this).backoff).write(Cell::new(0));
            (&raw mut (*this).logical_size).write(Cell::new(0));
            (&raw mut (*this).not_free_in_file).write(VecCell::new());
            (&raw mut (*this).under_evacuation).write(VecCell::new());
            SizeMap::construct((&raw mut (*this).size_map).cast());
            (&raw mut (*this).evacuation_progress).write(VecCell::new());

            let guard = OnUnwind::new(this, Self::destroy);
            (*this).attach_free_lists(); // Throws
            guard.disarm();
        }
    }

    /// `~GroupWriter()`
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe { this.drop_in_place() }
    }

    /// `m_group.m_top`
    fn top(&self) -> &'a ArrayCell {
        self.group.group().top()
    }

    /// `Array(m_alloc)`
    fn new_array(&self) -> LocalArray<'a> {
        // SAFETY: the allocator outlives the array.
        unsafe { LocalArray::new(self.alloc.as_ptr()) }
    }

    /// Calls `f` with the windows. `f` must not use this writer.
    fn with_windows<R>(&self, f: impl FnOnce(&mut WriteWindowMgr<'a>) -> R) -> R {
        // SAFETY: only this function uses the windows, and `f` does not call it.
        f(unsafe { &mut *self.window_mgr.get() }) // Throws
    }

    /// Calls `f` with the end of the map of chunks. `f` must use the map only through its argument.
    fn with_chunks<R>(&self, f: impl FnOnce(&mut ChunkCursor<'_>) -> R) -> R {
        // SAFETY: only this function uses the map, and `f` does not call it.
        f(&mut Cursor::end(unsafe { &mut *self.size_map.get() })) // Throws
    }

    /// Attaches the list to the node that the group has for it. If there is none, creates one with `len`
    /// zeros.
    fn attach_free_list(&self, list: &ArrayCell, ndx: usize, len: impl FnOnce() -> usize) -> bool {
        let top = self.top();
        // SAFETY: the group outlives this.
        unsafe { list.set_parent(top.as_array_parent(), ndx) };
        let list_ref = top.get_ref(ndx);
        if list_ref != 0 {
            // SAFETY: the group has the ref of a node there.
            unsafe { list.init_from_ref(list_ref) };
            return true;
        }
        list.create(L::NodeHeader_type_Normal, false, len(), 0); // Throws
        // SAFETY: if the parent does not get the ref, nothing uses the node.
        let guard = unsafe { DestroyDeepGuard::new(list) };
        list.update_parent(); // Throws
        guard.release();
        false
    }

    /// The body of the constructor: gets the lists of free space from the group.
    fn attach_free_lists(&self) {
        let top = self.top();
        self.logical_size.set((top.get(FILE_SIZE_NDX) as u64 >> 1) as usize);
        // A commit needs at least room for the version.
        while top.len() <= VERSION_NDX {
            top.push(0); // Throws
        }
        let (positions, lengths, versions) = (&self.free_positions, &self.free_lengths, &self.free_versions);
        self.attach_free_list(positions, FREE_POS_NDX, || 0); // Throws
        if self.attach_free_list(lengths, FREE_SIZE_NDX, || 0) {
            check_values(
                positions.len() == lengths.len(),
                c"Assertion failed: m_free_positions.size() == m_free_lengths.size()",
                275,
                c"(top.get_ref(), m_free_positions.size(), m_free_lengths.size())",
                &[top.node_ref(), positions.len(), lengths.len()],
            );
        }
        let len_of_new_versions = || {
            top.set_tagged(VERSION_NDX, 0); // Throws
            positions.len()
        };
        if self.attach_free_list(versions, FREE_VERSION_NDX, len_of_new_versions) {
            check_values(
                versions.len() == lengths.len(),
                c"Assertion failed: m_free_versions.size() == m_free_lengths.size()",
                291,
                c"(top.get_ref(), m_free_versions.size(), m_free_lengths.size())",
                &[top.node_ref(), versions.len(), lengths.len()],
            );
        }
    }

    /// `set_versions(new_version, top_refs, any_new_unreachables)`: leaves an empty map in `top_refs`,
    /// which must not be empty.
    ///
    /// # Safety
    /// `top_refs` must be constructed. Its refs must be those of top arrays in the file.
    pub(crate) unsafe fn set_versions(&self, new_version: u64, top_refs: *mut TopRefMap, any_new_unreachables: bool) {
        // SAFETY: same contract.
        unsafe {
            self.oldest_reachable_version.set((*top_refs).oldest_version());
            TopRefMap::move_assign(self.top_ref_map.get(), top_refs, TopRefMap::destroy_version);
        }
        self.current_version.set(new_version);
        self.any_new_unreachables.set(any_new_unreachables);
    }

    pub(crate) fn logical_size(&self) -> usize {
        self.logical_size.get()
    }

    pub(crate) fn free_space_size(&self) -> usize {
        self.free_space_size.get()
    }

    pub(crate) fn locked_space_size(&self) -> usize {
        self.locked_space_size.get()
    }

    /// `get_evacuation_limit()`: 0 if this commit is not to move data.
    pub(crate) fn evacuation_limit(&self) -> usize {
        if self.backoff.get() == 0 {
            self.evacuation_limit.get()
        } else {
            0
        }
    }

    /// `get_evacuation_stage()`: idle, evacuating, waiting or blocked.
    pub(crate) fn evacuation_stage(&self) -> i32 {
        match (self.backoff.get(), self.evacuation_limit.get()) {
            (0, 0) => 0,
            (0, _) => 1,
            (_, 0) => 3,
            _ => 2,
        }
    }

    /// `size_per_free_list_entry()`: a file that is not large needs only 32 bits for a position and a
    /// size.
    fn size_per_free_list_entry(&self) -> usize {
        if self.logical_size.get() < 0x800_0000 {
            8 + 8
        } else {
            16 + 8
        }
    }

    /// `get_free_list_size()`
    pub(crate) fn free_list_size(&self) -> usize {
        self.free_positions.len() * self.size_per_free_list_entry()
    }

    /// Calls `f` with `get_evacuation_progress()`.
    pub(crate) fn with_evacuation_progress(&self, f: impl FnOnce(&mut StdVec<usize>)) {
        let mut progress = self.evacuation_progress.take();
        f(&mut progress.0); // Throws
        self.evacuation_progress.move_from(progress);
    }

    /// `sync_according_to_durability()`
    pub(crate) fn sync_according_to_durability(&self) {
        match self.durability {
            durability::FULL | durability::UNSAFE => self.with_windows(|windows| windows.sync_all_mappings()), // Throws
            durability::MEM_ONLY => self.with_windows(|windows| windows.flush_all_mappings()), // Throws
            _ => {}
        }
    }

    fn log_detail(&self, fmt: &CStr, args: &[Printable]) {
        self.group.db().log(L::Logger_Level_detail, fmt, args); // Throws
    }

    /// Stops moving data, and does not start again for a while.
    fn give_up_evacuation(&self) {
        self.evacuation_limit.set(0);
        self.backoff.set(10);
        self.log_detail(c"Give up compaction", &[]); // Throws
    }

    /// `prepare_evacuation()`: reads from the group if data is to be moved.
    pub(crate) fn prepare_evacuation(&self) {
        let top = self.top();
        let Some(state) = top.try_get(EVACUATION_NDX).filter(|state| *state != 0) else {
            return;
        };
        let array = self.new_array();
        if state & 1 != 0 {
            // The last commit decided to start.
            let limit = (state >> 1) as usize;
            self.evacuation_limit.set(limit);
            array.create(L::NodeHeader_type_Normal, false, 0, 0); // Throws
            array.push(limit as i64); // Throws
            array.push(0); // Throws
            top.set(EVACUATION_NDX, array.node_ref() as i64); // Throws
            return;
        }
        // SAFETY: the group has the ref of an array there.
        unsafe { array.init_from_ref(state as usize) };
        self.evacuation_limit.set(array.get(0) as usize);
        let backoff = array.get(1);
        self.backoff.set(backoff);
        if backoff > 0 {
            self.backoff.set(backoff - 1);
        } else {
            (2..array.len()).for_each(|ndx| self.evacuation_progress.push(array.get(ndx) as usize)); // Throws
        }
        // The new lists of free space did not fit before the limit.
        let limit = self.evacuation_limit.get();
        if limit > 0 && self.free_positions.node_ref() > limit {
            self.give_up_evacuation(); // Throws
        }
    }
}

impl Drop for GroupWriter<'_> {
    fn drop(&mut self) {
        self.evacuation_progress.free();
        // SAFETY: the maps are constructed, and not used again.
        unsafe { SizeMap::destroy(self.size_map.get(), |_| ()) };
        self.under_evacuation.free();
        self.not_free_in_file.free();
        // SAFETY: as before.
        unsafe { TopRefMap::destroy(self.top_ref_map.get(), TopRefMap::destroy_version) };
    }
}

// --- backdate --------------------------------------------------------------------------

/// The lists of free space of an older version.
struct FreeList<'a> {
    positions: LocalArray<'a>,
    lengths: LocalArray<'a>,
    versions: LocalArray<'a>,
    top_ref: usize,
    logical_file_size: usize,
    version: u64,
    is_initialized: Cell<bool>,
}
const _: () = assert!(size_of::<FreeList>() == 0x170);
// SAFETY: an array has no pointer to itself.
unsafe impl Movable for FreeList<'_> {}

impl GroupWriter<'_> {
    /// `find_cover_for(entry, free_list)`: if all of the entry was free in an older version, the
    /// version that freed the last part of it.
    fn find_cover_for(&self, entry: &FreeSpaceEntry, list: &FreeList<'_>) -> Option<u64> {
        let entry_end = entry.r#ref.wrapping_add(entry.size).min(list.logical_file_size);
        if entry.r#ref >= entry_end {
            return Some(0); // The file was smaller.
        }
        let FreeList { positions, lengths, versions, .. } = list;
        if !list.is_initialized.replace(true) && list.top_ref != 0 {
            let top = self.new_array();
            // SAFETY: the version can still be read, so these are the refs of its arrays.
            unsafe {
                top.init_from_ref(list.top_ref);
                if top.len() > FREE_VERSION_NDX {
                    positions.init_from_ref(top.get_ref(FREE_POS_NDX));
                    lengths.init_from_ref(top.get_ref(FREE_SIZE_NDX));
                    versions.init_from_ref(top.get_ref(FREE_VERSION_NDX));
                }
            }
        }
        if !positions.is_attached() {
            return None;
        }
        // The last free part that does not start after the entry.
        let ndx = positions.upper_bound(entry.r#ref as i64).checked_sub(1)?;
        let mut end = (positions.get(ndx) as usize).wrapping_add(lengths.get(ndx) as usize);
        if end <= entry.r#ref {
            return None;
        }
        let mut version = versions.get(ndx) as u64;
        for next in ndx + 1..positions.len() {
            if positions.get(next) != end as i64 || end >= entry_end {
                break;
            }
            end = end.wrapping_add(lengths.get(next) as usize);
            version = version.max(versions.get(next) as u64);
        }
        (end >= entry_end).then_some(version)
    }

    /// `backdate()`: finds out which free space is older than the lists say, because the versions that
    /// needed it are gone.
    fn backdate(&self) {
        // SAFETY: nothing changes the map during this.
        let top_refs = unsafe { &*self.top_ref_map.get() };
        let oldest = self.oldest_reachable_version.get();
        let mut old_lists = OwnedVec::new();
        old_lists.reserve(top_refs.len()); // Throws
        for version in top_refs.iter().filter(|version| version.number >= oldest) {
            // Throws
            old_lists.push(CxxBox::new(FreeList {
                positions: self.new_array(),
                lengths: self.new_array(),
                versions: self.new_array(),
                top_ref: version.info.top_ref as usize,
                logical_file_size: version.info.logical_file_size as usize,
                version: version.number,
                is_initialized: Cell::new(false),
            }));
        }
        let old_lists = old_lists.as_slice();

        let current = self.current_version.get();
        for ndx in 0..self.not_free_in_file.len() {
            let mut entry = self.not_free_in_file.at(ndx);
            if entry.released_at_version == current {
                continue;
            }
            // A part that was free in the version before is as old as it was there.
            while entry.released_at_version > oldest {
                let earlier = old_lists.partition_point(|list| list.version < entry.released_at_version) - 1;
                match self.find_cover_for(&entry, &old_lists[earlier]) {
                    Some(version) => entry.released_at_version = version,
                    None => break,
                }
            }
            self.not_free_in_file.set(ndx, entry);
        }
    }
}

// --- The lists of free space -------------------------------------------------------------

impl GroupWriter<'_> {
    /// `read_in_freelist()`: moves the free space from the lists of the group to the vectors and the map
    /// of this.
    fn read_in_freelist(&self) {
        let (positions, lengths, versions) = (&self.free_positions, &self.free_lengths, &self.free_versions);
        let evacuation_limit = match self.evacuation_limit.get() {
            0 => usize::MAX,
            limit => limit,
        };
        let mut free_in_file = LocalVec::new();
        let limit = lengths.len();
        check_values(
            positions.len() == limit,
            c"Assertion failed: m_free_positions.size() == limit",
            957,
            c"(limit, m_free_positions.size())",
            &[limit, positions.len()],
        );
        check_values(
            versions.len() == limit,
            c"Assertion failed: m_free_versions.size() == limit",
            958,
            c"(limit, m_free_versions.size())",
            &[limit, versions.len()],
        );
        if limit != 0 {
            let limit_version = self.oldest_reachable_version.get();
            for ndx in 0..limit {
                let r#ref = positions.get(ndx) as usize;
                let size = lengths.get(ndx) as usize;
                let version = versions.get(ndx) as u64;
                let entry = FreeSpaceEntry { r#ref, size, released_at_version: 0 };
                if version > limit_version {
                    self.not_free_in_file.push(FreeSpaceEntry { released_at_version: version, ..entry }); // Throws
                } else if r#ref.wrapping_add(size) <= evacuation_limit {
                    free_in_file.push(entry); // Throws
                } else if r#ref < evacuation_limit {
                    let free_size = evacuation_limit - r#ref;
                    let after_limit = FreeSpaceEntry { r#ref: evacuation_limit, size: size - free_size, ..entry };
                    self.under_evacuation.push(after_limit); // Throws
                    free_in_file.push(FreeSpaceEntry { size: free_size, ..entry }); // Throws
                } else {
                    self.under_evacuation.push(entry); // Throws
                }
            }
            // This also copies the nodes, if they are in the file.
            [positions, lengths, versions].into_iter().for_each(|list| list.truncate(0)); // Throws
        } else {
            // The lists will be written to, which must not happen in the file.
            [positions, lengths, versions].into_iter().for_each(|list| list.copy_on_write(0)); // Throws
        }

        let mut under_evacuation = self.under_evacuation.take();
        merge_adjacent_entries(&mut under_evacuation);
        under_evacuation.0.retain(|entry| entry.size != 0);
        self.under_evacuation.move_from(under_evacuation);
        merge_adjacent_entries(&mut free_in_file);
        self.with_chunks(|chunks| add_to_size_map(&free_in_file, chunks)); // Throws
    }

    /// `recreate_freelist(reserve_pos)`: fills the lists of the group again. Returns the index of the
    /// chunk at `reserve_pos`, which must exist.
    fn recreate_freelist(&self, reserve_pos: usize) -> usize {
        let new_free_space = || self.alloc.free_read_only(); // Throws
        let current = self.current_version.get();
        let mut free_in_file = LocalVec::new();
        self.with_chunks(|chunks| {
            let chunks = chunks.tree();
            let len = chunks.len() + self.not_free_in_file.len() + self.under_evacuation.len();
            free_in_file.reserve(len + new_free_space().count()); // Throws
            for chunk in chunks.iter() {
                free_in_file.push(FreeSpaceEntry { r#ref: chunk.position, size: chunk.size, released_at_version: 0 });
            }
        });
        let mut locked_space_size = 0usize;
        let new_entries = new_free_space()
            .map(|part| FreeSpaceEntry { r#ref: part.r#ref, size: part.size, released_at_version: current });
        for locked in self.not_free_in_file.iter().chain(new_entries) {
            free_in_file.push(locked);
            locked_space_size = locked_space_size.wrapping_add(locked.size);
        }
        self.locked_space_size.set(locked_space_size);
        for entry in self.under_evacuation.iter() {
            free_in_file.push(FreeSpaceEntry { released_at_version: 0, ..entry });
        }
        crate::std_sort::sort(&mut free_in_file, |a, b| a.r#ref < b.r#ref);

        let mut reserve_ndx = None;
        let mut last_end = 0usize;
        let mut last_size = 0usize;
        let mut free_space_size = 0usize;
        for (ndx, entry) in free_in_file.iter().enumerate() {
            if last_end > entry.r#ref {
                let last_ref = last_end.wrapping_sub(last_size);
                self.fail_for_overlap(last_ref, last_size, entry.r#ref, ndx, free_in_file.len());
            }
            if entry.r#ref == reserve_pos {
                reserve_ndx = Some(ndx);
            } else {
                free_space_size = free_space_size.wrapping_add(entry.size);
            }
            self.free_positions.push(entry.r#ref as i64); // Throws
            self.free_lengths.push(entry.size as i64); // Throws
            self.free_versions.push(entry.released_at_version as i64); // Throws
            last_end = entry.r#ref.wrapping_add(entry.size);
            last_size = entry.size;
        }
        check(reserve_ndx.is_some(), c"Assertion failed: reserve_ndx != realm::npos", 1101);
        self.free_space_size.set(free_space_size);
        reserve_ndx.unwrap_or_default()
    }

    /// The consistency checks that `recreate_freelist` runs when two entries overlap. The last one
    /// always fails.
    #[cold]
    fn fail_for_overlap(&self, prev_ref: usize, prev_size: usize, r#ref: usize, ndx: usize, limit: usize) -> ! {
        let fail_with_path = |message, line, names, values: &[usize]| -> ! {
            // Throws
            self.alloc.with_file_path(|path| {
                let mut args = LocalVec::new();
                values.iter().for_each(|value| args.push(Printable::uint(*value as u64)));
                args.push(Printable::bytes(path));
                fail(message, line, names, &args)
            })
        };
        let current = self.current_version.get() as usize;
        for free in self.alloc.free_read_only() {
            for locked in self.not_free_in_file.iter() {
                let version = locked.released_at_version as usize;
                if free.r#ref >= locked.r#ref && free.r#ref < locked.r#ref.wrapping_add(locked.size) {
                    fail_with_path(
                        c"Assertion failed: free_ref < locked.ref || free_ref >= (locked.ref + locked.size)",
                        1078,
                        c"(locked.ref, locked.size, locked.released_at_version, free_ref, m_current_version, \
                          m_alloc.get_file_path_for_assertions())",
                        &[locked.r#ref, locked.size, version, free.r#ref, current],
                    );
                }
                if locked.r#ref >= free.r#ref && locked.r#ref < free.r#ref.wrapping_add(free.size) {
                    fail_with_path(
                        c"Assertion failed: locked.ref < free_ref || locked.ref >= (free_ref + free_sz)",
                        1081,
                        c"(locked.ref, locked.released_at_version, free_ref, free_sz, m_current_version, \
                          m_alloc.get_file_path_for_assertions())",
                        &[locked.r#ref, version, free.r#ref, free.size, current],
                    );
                }
            }
        }
        fail_with_path(
            c"Assertion failed: prev_ref + prev_size <= ref",
            1087,
            c"(prev_ref, prev_size, ref, i, limit, m_alloc.get_file_path_for_assertions())",
            &[prev_ref, prev_size, r#ref, ndx, limit],
        )
    }

    // --- The search for free space -------------------------------------------------------

    /// `get_free_space(size)`: takes free space, and makes the file larger if there is not enough.
    fn get_free_space(&self, size: usize) -> usize {
        self.with_chunks(|chunks| {
            self.reserve_free_space(chunks, size); // Throws
            let Chunk { size: chunk_size, position } = chunks.chunk();
            check_aligned(position, c"Assertion failed: !(chunk_pos & 7)", 1157, c"(chunk_pos)");
            check_aligned(chunk_size, c"Assertion failed: !(chunk_size & 7)", 1158, c"(chunk_size)");
            chunks.remove();
            let rest = chunk_size.wrapping_sub(size);
            if rest > 0 {
                chunks.add_chunk(rest, position.wrapping_add(size)); // Throws
            }
            position
        })
    }

    /// `search_free_space_in_free_list_element(it, size)`: whether a part of the chunk can be used. The
    /// part must not cross the end of a section. If it does not start where the chunk does, this splits
    /// the chunk and goes to the second one.
    fn search_in_chunk(&self, chunks: &mut ChunkCursor<'_>, size: usize) -> bool {
        let Chunk { size: chunk_size, position } = chunks.chunk();
        let Some(new_position) = SlabAlloc::find_section_in_range(position, chunk_size, size) else {
            return false;
        };
        if new_position != position {
            chunks.remove();
            check_values(
                new_position > position,
                c"Assertion failed: alloc_pos > start_pos",
                1177,
                c"(alloc_pos, start_pos)",
                &[new_position, position],
            );
            check_aligned(new_position, c"Assertion failed: !(alloc_pos & 7)", 1179, c"(alloc_pos)");
            let size_before = new_position - position;
            chunks.add_chunk(size_before, position); // Throws
            chunks.add_chunk(chunk_size.wrapping_sub(size_before), new_position); // Throws
        }
        true
    }

    /// `search_free_space_in_part_of_freelist(size)`: goes to a chunk of this size, or of at least double
    /// the size, so that the rest is not too small to be useful. False if there is none.
    fn search_in_chunks(&self, chunks: &mut ChunkCursor<'_>, size: usize) -> bool {
        let double_size = size.wrapping_mul(2);
        chunks.seek_size(size);
        while let Some(&Chunk { size: chunk_size, .. }) = chunks.value() {
            if chunk_size != size && chunk_size < double_size {
                chunks.seek_size(double_size);
            } else if self.search_in_chunk(chunks, size) {
                return true; // Throws
            } else {
                chunks.advance();
            }
        }
        false
    }

    /// `reserve_free_space(size)`: goes to a chunk of at least this size.
    fn reserve_free_space(&self, chunks: &mut ChunkCursor<'_>, size: usize) {
        // Throws
        let mut found = self.search_in_chunks(chunks, size);
        while !found {
            if self.under_evacuation.len() != 0 {
                // There is not enough space before the limit.
                self.under_evacuation.iter().for_each(|entry| chunks.add_chunk(entry.size, entry.r#ref)); // Throws
                self.under_evacuation.clear();
                self.give_up_evacuation(); // Throws
                found = self.search_in_chunks(chunks, size); // Throws
            } else {
                self.extend_free_space(chunks, size); // Throws
                found = self.search_in_chunk(chunks, size); // Throws
            }
        }
    }

    /// `extend_free_space(requested_size)`: makes the file larger, and goes to the new chunk.
    fn extend_free_space(&self, chunks: &mut ChunkCursor<'_>, requested_size: usize) {
        const GROWTH_BOUNDARY: usize = 1024 * 1024;
        let top = self.top();
        let old_size = (top.get(FILE_SIZE_NDX) / 2) as usize;
        let growth = if old_size < GROWTH_BOUNDARY { old_size } else { GROWTH_BOUNDARY };
        let wanted_size = old_size.wrapping_add(growth).max(old_size.wrapping_add(requested_size));
        if wanted_size > usize::MAX / 4 * 3 {
            crate::throw::throw_format(
                Class::MaximumFileSizeExceeded,
                code::MaximumFileSizeExceeded,
                c"GroupWriter cannot extend free space: %1 + %2",
                &[Printable::uint(old_size as u64), Printable::uint(requested_size as u64)],
            )
        }
        // The size must be that of whole pages, but must not cross the end of a section.
        let section_size = 1usize << L::Allocator_section_shift;
        let section_end = wanted_size.next_multiple_of(section_size);
        let new_size = round_up_to_page_size(wanted_size).min(section_end);
        check_aligned(new_size, c"Assertion failed: !(new_file_size & 7)", 1311, c"(new_file_size)");
        self.alloc.resize_file(new_size); // Throws

        let chunk_size = new_size.wrapping_sub(old_size);
        check_aligned(chunk_size, c"Assertion failed: !(chunk_size & 7)", 1326, c"(chunk_size)");
        check(chunk_size != 0, c"Assertion failed: chunk_size != 0", 1327);
        chunks.add_chunk(chunk_size, old_size); // Throws
        self.logical_size.set(new_size);
        top.set_tagged(FILE_SIZE_NDX, new_size as u64); // Throws
    }
}

// --- Writing ---------------------------------------------------------------------------

/// Where the last nodes of a version go: one after the other in reserved space.
struct Layout {
    positions: usize,
    lengths: usize,
    versions: usize,
    top: usize,
    end: usize,
}

impl GroupWriter<'_> {
    /// `write_group()`: writes all changes to free space. Returns the ref of the new top array.
    pub(crate) fn write_group(&self) -> usize {
        self.read_in_freelist(); // Throws

        let alloc = self.alloc;
        let group = self.group.group();
        let top = group.top();
        let in_memory_writer = alloc.is_in_memory().then(|| {
            let vptr = address_point(&IN_MEMORY_WRITER_VTABLE);
            CxxBox::new(InMemoryWriter { vptr, owner: (&raw const *self).cast(), _alloc: alloc }) // Throws
        });
        let writer: *mut u8 = match &in_memory_writer {
            Some(writer) => (&raw const **writer).cast_mut().cast(),
            None => (&raw const *self).cast_mut().cast(),
        };

        // SAFETY: both are writers. The group has valid nodes.
        unsafe {
            let names_ref = group.table_names().write_modified(writer, true); // Throws
            let tables_ref = group.tables().write_modified(writer, true); // Throws
            top.set(L::Group_s_table_name_ndx, names_ref as i64); // Throws
            top.set(L::Group_s_table_refs_ndx, tables_ref as i64); // Throws
            if let Some(history_ref) = top.try_get(HISTORY_NDX).filter(|r#ref| *r#ref != 0) {
                let history_ref = write_ref(history_ref as usize, top.allocator(), writer, true); // Throws
                top.set(HISTORY_NDX, history_ref as i64); // Throws
            }
            if top.len() > EVACUATION_NDX {
                self.write_evacuation_state(writer); // Throws
            }
        }

        if self.any_new_unreachables.get() {
            self.backdate(); // Throws
        }

        // The space for the lists and the top array must be known before the lists are, because it is
        // free space itself. A search can split one chunk.
        let mut max_free_list_size = self.with_chunks(|chunks| chunks.tree().len());
        max_free_list_size += alloc.consolidate_free_read_only(); // Throws
        max_free_list_size += self.not_free_in_file.len() + self.under_evacuation.len();
        max_free_list_size += 10;
        let max_top_size = L::Array_header_size + top.len() * 8;
        let max_space_needed = max_top_size + self.size_per_free_list_entry().wrapping_mul(max_free_list_size);
        let reserved = self.with_chunks(|chunks| {
            self.reserve_free_space(chunks, max_space_needed + 8); // Throws
            chunks.chunk()
        });
        self.finish_evacuation_if_possible(); // Throws

        // From here on, the top array must not change its size.
        let reserve_ndx = self.recreate_freelist(reserved.position); // Throws
        let (positions, lengths, versions) = (&self.free_positions, &self.free_lengths, &self.free_versions);
        // The position after the last node will be in the list, and must not make it larger.
        positions.ensure_minimum_width(reserved.position.wrapping_add(max_space_needed) as i64); // Throws
        let lengths_ref = reserved.position + positions.byte_size();
        let versions_ref = lengths_ref + lengths.byte_size();
        let top_ref = versions_ref + versions.byte_size();
        top.set(FREE_POS_NDX, reserved.position as i64); // Throws
        top.set(FREE_SIZE_NDX, lengths_ref as i64); // Throws
        top.set(FREE_VERSION_NDX, versions_ref as i64); // Throws
        top.set_tagged(VERSION_NDX, self.current_version.get()); // Throws
        self.start_evacuation_if_useful(reserved.size.wrapping_sub(max_space_needed)); // Throws

        let end = top_ref + top.byte_size();
        let rest = reserved.position.wrapping_add(reserved.size).wrapping_sub(end);
        positions.set(reserve_ndx, end as i64);
        lengths.set(reserve_ndx, rest as i64);
        self.free_space_size.set(self.free_space_size.get().wrapping_add(rest));

        self.write_last_nodes(&Layout {
            positions: reserved.position,
            lengths: lengths_ref,
            versions: versions_ref,
            top: top_ref,
            end,
        }); // Throws
        drop(in_memory_writer);
        top_ref
    }

    /// Writes how far the move of data is, or removes that if there is none.
    ///
    /// # Safety
    /// `writer` must be an `ArrayWriterBase`.
    unsafe fn write_evacuation_state(&self, writer: *mut u8) {
        let top = self.top();
        let state_ref = top.get_ref(EVACUATION_NDX);
        if self.evacuation_limit.get() == 0 && self.backoff.get() == 0 {
            self.clear_evacuation_state(); // Throws
            return;
        }
        let state = self.new_array();
        // SAFETY: the group has the ref of an array there.
        unsafe { state.init_from_ref(state_ref) };
        state.truncate(2); // Throws
        state.set(0, self.evacuation_limit.get() as i64); // Throws
        if self.backoff.get() == 0 && self.evacuation_progress.len() == 0 {
            // All data was looked at.
            self.backoff.set(1000);
        }
        state.set(1, self.backoff.get()); // Throws
        self.evacuation_progress.iter().for_each(|ndx| state.push(ndx as i64)); // Throws
        // SAFETY: same contract.
        let state_ref = unsafe { state.write_modified(writer, false) }; // Throws
        top.set(EVACUATION_NDX, state_ref as i64); // Throws
    }

    /// Frees the array with the state of the evacuation, if there is one.
    fn clear_evacuation_state(&self) {
        let top = self.top();
        let state_ref = top.get_ref(EVACUATION_NDX);
        if state_ref != 0 {
            // SAFETY: only the group has this node, and that forgets it.
            unsafe { destroy_ref(state_ref, self.alloc.as_ptr()) };
            top.set(EVACUATION_NDX, 0); // Throws
        }
    }

    /// If all space after the limit is free, the file can become smaller.
    fn finish_evacuation_if_possible(&self) {
        if self.under_evacuation.len() != 1 {
            return;
        }
        let mut entry = self.under_evacuation.at(0);
        if entry.r#ref.wrapping_add(entry.size) != self.logical_size.get() {
            return;
        }
        let new_size = round_up_to_page_size(entry.r#ref);
        self.logical_size.set(new_size);
        entry.size = new_size - entry.r#ref;
        if entry.size == 0 {
            self.under_evacuation.clear();
        } else {
            self.under_evacuation.set(0, entry);
        }
        self.top().set_tagged(FILE_SIZE_NDX, new_size as u64); // Throws
        self.clear_evacuation_state(); // Throws
        self.evacuation_limit.set(0);
        self.log_detail(c"New logical size %1", &[Printable::uint(new_size as u64)]); // Throws
    }

    /// If more than two thirds of the file are free, lets the next commits move the data to its start.
    fn start_evacuation_if_useful(&self, unused_reserve: usize) {
        const MINIMAL_COMPACTION_SIZE: usize = 0x10_0000;
        const MINIMAL_EVACUATION_LIMIT: usize = 0x1_0000;
        let size = self.logical_size.get();
        if size < MINIMAL_COMPACTION_SIZE || self.evacuation_limit.get() != 0 || self.backoff.get() != 0 {
            return;
        }
        let free_space =
            self.free_space_size.get().wrapping_add(unused_reserve).wrapping_sub(self.locked_space_size.get());
        let used_space = size.wrapping_sub(free_space);
        if free_space <= used_space.wrapping_mul(2) {
            return;
        }
        let limit = round_up_to_page_size(used_space.wrapping_add(used_space / 2)).max(MINIMAL_EVACUATION_LIMIT);
        self.evacuation_limit.set(limit);
        let top = self.top();
        while top.len() <= EVACUATION_NDX {
            top.push(0); // Throws
        }
        top.set_tagged(EVACUATION_NDX, limit as u64); // Throws
        self.log_detail(c"Start compaction with limit %1", &[Printable::uint(limit as u64)]); // Throws
    }

    /// `write_array_at(translator, ref, data, size)`: writes the node of `array` to `dest`.
    ///
    /// # Safety
    /// `dest` must be writable for the size of the node.
    unsafe fn write_node_of(array: &ArrayCell, dest: *mut u8) {
        const DUMMY_CHECKSUM: u32 = 0x4141_4141;
        check(dest.addr() & 7 == 0, c"Assertion failed: is_aligned(dest_addr)", 1373);
        // SAFETY: same contract. The array is attached.
        unsafe { write_node(dest, array.as_ptr().header(), array.byte_size(), DUMMY_CHECKSUM) }
    }

    /// Writes the lists of free space and the top array.
    fn write_last_nodes(&self, layout: &Layout) {
        let (positions, lengths, versions) = (&self.free_positions, &self.free_lengths, &self.free_versions);
        let top = self.top();
        if self.alloc.is_in_memory() {
            let nodes =
                [
                    (positions, layout.positions),
                    (lengths, layout.lengths),
                    (versions, layout.versions),
                    (top, layout.top),
                ];
            for (array, r#ref) in nodes {
                // SAFETY: the space is reserved for this.
                unsafe { Self::write_node_of(array, self.alloc.translate_memory_pos(r#ref)) }
            }
            return;
        }
        let start = layout.positions;
        let used = layout.end - start;
        self.with_windows(|windows| {
            let window = windows.window(start, used); // Throws
            window.read_barrier(window.translate(start), used); // Throws
            // SAFETY: the window has all of the space, which is reserved for this.
            unsafe {
                Self::write_node_of(positions, window.translate(layout.positions));
                Self::write_node_of(lengths, window.translate(layout.lengths));
                Self::write_node_of(versions, window.translate(layout.versions));
            }
            let check_range = |array: &ArrayCell, r#ref: usize, message, line, names| {
                let node_end = r#ref + array.byte_size();
                let is_in_range = r#ref >= start && node_end <= start + used;
                check_values(is_in_range, message, line, names, &[start, start + used, r#ref, node_end, layout.top]);
            };
            check_range(
                positions,
                layout.positions,
                c"Assertion failed: free_positions_ref >= reserve_ref && free_positions_ref + \
                  free_positions_size <= reserve_ref + used",
                914,
                c"(reserve_ref, reserve_ref + used, free_positions_ref, free_positions_ref + \
                  free_positions_size, top_ref)",
            );
            check_range(
                lengths,
                layout.lengths,
                c"Assertion failed: free_sizes_ref >= reserve_ref && free_sizes_ref + free_sizes_size <= \
                  reserve_ref + used",
                917,
                c"(reserve_ref, reserve_ref + used, free_sizes_ref, free_sizes_ref + free_sizes_size, top_ref)",
            );
            check_range(
                versions,
                layout.versions,
                c"Assertion failed: free_versions_ref >= reserve_ref && free_versions_ref + \
                  free_versions_size <= reserve_ref + used",
                919,
                c"(reserve_ref, reserve_ref + used, free_versions_ref, free_versions_ref + \
                  free_versions_size, top_ref)",
            );
            // SAFETY: as before.
            unsafe { Self::write_node_of(top, window.translate(layout.top)) };
            window.write_barrier(window.translate(start), used);
        })
    }
}

// --- C++ names -------------------------------------------------------------------------

/// `GroupWriter(Transaction&, Durability, WriteMarker*)`
///
/// # Safety
/// As for [`GroupWriter::construct`].
#[export_name = "_ZN5realm11GroupWriterC2ERNS_11TransactionENS_9DBOptions10DurabilityEPNS_4util11WriteMarkerE"]
pub unsafe extern "C-unwind" fn group_writer_c2<'a>(
    this: *mut GroupWriter<'a>,
    group: &'a Transaction,
    durability: u32,
    write_marker: *mut u8,
) {
    // SAFETY: same contract.
    unsafe { GroupWriter::construct(this, group, durability as u16, write_marker) } // Throws
}

/// `GroupWriter(Transaction&, Durability, WriteMarker*)`
///
/// # Safety
/// As for [`GroupWriter::construct`].
#[export_name = "_ZN5realm11GroupWriterC1ERNS_11TransactionENS_9DBOptions10DurabilityEPNS_4util11WriteMarkerE"]
pub unsafe extern "C-unwind" fn group_writer_c1<'a>(
    this: *mut GroupWriter<'a>,
    group: &'a Transaction,
    durability: u32,
    write_marker: *mut u8,
) {
    // SAFETY: same contract.
    unsafe { GroupWriter::construct(this, group, durability as u16, write_marker) } // Throws
}

/// `~GroupWriter()`
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm11GroupWriterD2Ev"]
pub unsafe extern "C" fn group_writer_d2(this: *mut GroupWriter<'_>) {
    // SAFETY: same contract.
    unsafe { GroupWriter::destroy(this) }
}

/// `~GroupWriter()`
///
/// # Safety
/// As for [`group_writer_d2`].
#[export_name = "_ZN5realm11GroupWriterD1Ev"]
pub unsafe extern "C" fn group_writer_d1(this: *mut GroupWriter<'_>) {
    // SAFETY: same contract.
    unsafe { GroupWriter::destroy(this) }
}

/// `~GroupWriter()`, then `operator delete`.
///
/// # Safety
/// As for [`group_writer_d2`]. The writer must be from `new`.
#[export_name = "_ZN5realm11GroupWriterD0Ev"]
pub unsafe extern "C" fn group_writer_d0(this: *mut GroupWriter<'_>) {
    // SAFETY: same contract.
    unsafe {
        GroupWriter::destroy(this);
        operator_delete(this.cast(), size_of::<GroupWriter>());
    }
}

/// `void GroupWriter::sync_according_to_durability()`
#[export_name = "_ZN5realm11GroupWriter28sync_according_to_durabilityEv"]
pub extern "C-unwind" fn group_writer_sync_according_to_durability(this: &GroupWriter<'_>) {
    this.sync_according_to_durability() // Throws
}

/// `size_t GroupWriter::get_file_size() const noexcept`
#[export_name = "_ZNK5realm11GroupWriter13get_file_sizeEv"]
pub extern "C" fn group_writer_get_file_size(this: &GroupWriter<'_>) -> usize {
    noexcept(|| this.alloc.file_size())
}

/// `void GroupWriter::backdate()`
#[export_name = "_ZN5realm11GroupWriter8backdateEv"]
pub extern "C-unwind" fn group_writer_backdate(this: &GroupWriter<'_>) {
    this.backdate() // Throws
}

/// `void GroupWriter::prepare_evacuation()`
#[export_name = "_ZN5realm11GroupWriter18prepare_evacuationEv"]
pub extern "C-unwind" fn group_writer_prepare_evacuation(this: &GroupWriter<'_>) {
    this.prepare_evacuation() // Throws
}

/// `static void GroupWriter::merge_adjacent_entries_in_freelist(std::vector<FreeSpaceEntry>&)`
#[export_name = "_ZN5realm11GroupWriter34merge_adjacent_entries_in_freelistERSt6vectorINS0_14FreeSpaceEntryESaIS2_EE"]
pub extern "C" fn group_writer_merge_adjacent_entries_in_freelist(list: &mut StdVec<FreeSpaceEntry>) {
    merge_adjacent_entries(list.as_mut_slice())
}

/// `static void GroupWriter::move_free_in_file_to_size_map(const std::vector<FreeSpaceEntry>&,
/// std::multimap<size_t, size_t>&)`
#[export_name = "_ZN5realm11GroupWriter29move_free_in_file_to_size_mapERKSt6vectorINS0_14FreeSpaceEntryESaIS2_EERSt8multimapImmSt4lessImESaISt4pairIKmmEEE"]
pub extern "C-unwind" fn group_writer_move_free_in_file_to_size_map(
    list: &StdVec<FreeSpaceEntry>,
    size_map: &mut RbTree<Chunk>,
) {
    add_to_size_map(list.as_slice(), &mut Cursor::end(size_map)) // Throws
}

/// `void GroupWriter::read_in_freelist()`
#[export_name = "_ZN5realm11GroupWriter16read_in_freelistEv"]
pub extern "C-unwind" fn group_writer_read_in_freelist(this: &GroupWriter<'_>) {
    this.read_in_freelist() // Throws
}

/// `size_t GroupWriter::recreate_freelist(size_t reserve_pos)`
#[export_name = "_ZN5realm11GroupWriter17recreate_freelistEm"]
pub extern "C-unwind" fn group_writer_recreate_freelist(this: &GroupWriter<'_>, reserve_pos: usize) -> usize {
    this.recreate_freelist(reserve_pos) // Throws
}

/// `size_t GroupWriter::get_free_space(size_t size)`
#[export_name = "_ZN5realm11GroupWriter14get_free_spaceEm"]
pub extern "C-unwind" fn group_writer_get_free_space(this: &GroupWriter<'_>, size: usize) -> usize {
    this.get_free_space(size) // Throws
}

/// `FreeListElement GroupWriter::search_free_space_in_free_list_element(FreeListElement, size_t)`
///
/// # Safety
/// `element` must be that of a chunk in the map of this writer.
#[export_name = "_ZN5realm11GroupWriter38search_free_space_in_free_list_elementESt17_Rb_tree_iteratorISt4pairIKmmEEm"]
pub unsafe extern "C-unwind" fn group_writer_search_free_space_in_free_list_element(
    this: &GroupWriter<'_>,
    element: FreeListElement,
    size: usize,
) -> FreeListElement {
    // SAFETY: same contract. Nothing else uses the map during this.
    let mut chunks = unsafe { Cursor::from_iterator(&mut *this.size_map.get(), element) };
    if !this.search_in_chunk(&mut chunks, size) {
        chunks.move_to_end();
    }
    chunks.as_iterator()
}

/// `FreeListElement GroupWriter::search_free_space_in_part_of_freelist(size_t)`
#[export_name = "_ZN5realm11GroupWriter37search_free_space_in_part_of_freelistEm"]
pub extern "C-unwind" fn group_writer_search_free_space_in_part_of_freelist(
    this: &GroupWriter<'_>,
    size: usize,
) -> FreeListElement {
    this.with_chunks(|chunks| {
        this.search_in_chunks(chunks, size); // Throws
        chunks.as_iterator()
    })
}

/// `FreeListElement GroupWriter::reserve_free_space(size_t)`
#[export_name = "_ZN5realm11GroupWriter18reserve_free_spaceEm"]
pub extern "C-unwind" fn group_writer_reserve_free_space(this: &GroupWriter<'_>, size: usize) -> FreeListElement {
    this.with_chunks(|chunks| {
        this.reserve_free_space(chunks, size); // Throws
        chunks.as_iterator()
    })
}

/// `FreeListElement GroupWriter::extend_free_space(size_t requested_size)`
#[export_name = "_ZN5realm11GroupWriter17extend_free_spaceEm"]
pub extern "C-unwind" fn group_writer_extend_free_space(
    this: &GroupWriter<'_>,
    requested_size: usize,
) -> FreeListElement {
    this.with_chunks(|chunks| {
        this.extend_free_space(chunks, requested_size); // Throws
        chunks.as_iterator()
    })
}

/// `ref_type GroupWriter::write_array(const char*, size_t, uint32_t)`
///
/// # Safety
/// `data` must be a node of `size` bytes.
#[export_name = "_ZN5realm11GroupWriter11write_arrayEPKcmj"]
pub unsafe extern "C-unwind" fn group_writer_write_array(
    this: &GroupWriter<'_>,
    data: *const u8,
    size: usize,
    checksum: u32,
) -> usize {
    let position = this.get_free_space(size); // Throws
    this.with_windows(|windows| {
        let window = windows.window(position, size); // Throws
        let dest = window.translate(position);
        check(dest.addr() & 7 == 0, c"Assertion failed: is_aligned(dest_addr)", 1355);
        window.read_barrier(dest, size); // Throws
        // SAFETY: same contract. The window has the space, which is free.
        unsafe { write_node(dest, data, size, checksum) };
        window.write_barrier(dest, size);
    });
    position
}

/// `ref_type GroupWriter::write_group()`
#[export_name = "_ZN5realm11GroupWriter11write_groupEv"]
pub extern "C-unwind" fn group_writer_write_group(this: &GroupWriter<'_>) -> usize {
    this.write_group() // Throws
}
