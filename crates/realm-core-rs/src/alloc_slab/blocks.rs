//! The slabs, and the blocks in them.
//!
//! A slab starts and ends with a `BetweenBlocks`, and has one between each two blocks. It has the sizes
//! of its neighbours, so that a block that is freed can merge with them. The blocks that are free are in
//! rings, one for each size.

use core::mem::offset_of;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::{align_to_section, SlabAlloc};
use crate::abi::layout as L;
use crate::char_buffer::CharArray;
use crate::cxx::OnDrop;
use crate::libstdcxx::Movable;
use crate::rb_tree::{Cursor, RbTree};
use crate::throw::{throw_format, Class};
use crate::types::Printable;

const MINIMAL_SLAB: usize = L::SlabAlloc_minimal_alloc;
const MAXIMAL_SLAB: usize = L::SlabAlloc_maximal_alloc;

/// `total_slab_allocated`: the size of all slabs in the process.
static TOTAL_SLAB_SIZE: AtomicUsize = AtomicUsize::new(0);

/// `SlabAlloc::Slab`: memory for new nodes.
#[repr(C)]
pub struct Slab {
    /// The ref after the last one in the slab.
    pub(super) ref_end: usize,
    addr: CharArray,
    size: usize,
}
const _: () = {
    assert!(size_of::<Slab>() == L::SlabAlloc_Slab_SIZE);
    assert!(offset_of!(Slab, ref_end) == L::SlabAlloc_Slab_ref_end);
    assert!(offset_of!(Slab, addr) == L::SlabAlloc_Slab_addr);
    assert!(offset_of!(Slab, size) == L::SlabAlloc_Slab_size);
};
// SAFETY: nothing in the slab points to this.
unsafe impl Movable for Slab {}

impl Slab {
    fn new(ref_end: usize, size: usize) -> Self {
        TOTAL_SLAB_SIZE.fetch_add(size, Ordering::Relaxed);
        Slab { ref_end, addr: CharArray::uninit(size), size } // Throws
    }

    pub(super) fn addr(&self) -> *mut u8 {
        self.addr.as_ptr()
    }

    /// Where the slab is, which stays valid until the slab is freed.
    fn space(&self) -> SlabSpace {
        SlabSpace { ref_end: self.ref_end, addr: self.addr(), size: self.size }
    }
}

/// The place of a [`Slab`] that exists.
struct SlabSpace {
    ref_end: usize,
    addr: *mut u8,
    size: usize,
}

impl SlabSpace {
    /// `slab_to_entry(slab, ref_start)`: makes the whole slab one free block, and returns it. There must
    /// be no node in the slab.
    fn free_block(&self, ref_start: usize) -> Block {
        let size = self.ref_end.wrapping_sub(ref_start).wrapping_sub(2 * BETWEEN_BLOCKS_SIZE);
        assert!((FREE_BLOCK_SIZE..=self.size - 2 * BETWEEN_BLOCKS_SIZE).contains(&size));
        let start = self.addr.cast::<BetweenBlocks>();
        // SAFETY: the slab has at least this size, so all of these are in it. It is not in use.
        unsafe {
            start.write(BetweenBlocks { before: 0, after: size as i32 });
            let block = start.add(1).cast::<FreeBlock>();
            block.write(FreeBlock { r#ref: ref_start + BETWEEN_BLOCKS_SIZE, prev: None, next: None });
            block.byte_add(size).cast::<BetweenBlocks>().write(BetweenBlocks { before: size as i32, after: 0 });
            Block(NonNull::new_unchecked(block))
        }
    }
}

impl Drop for Slab {
    fn drop(&mut self) {
        TOTAL_SLAB_SIZE.fetch_sub(self.size, Ordering::Relaxed);
    }
}

/// `SlabAlloc::BetweenBlocks`. The size of a block that is in use is negative, and 0 means that there
/// is no block.
#[repr(C)]
#[derive(Clone, Copy)]
struct BetweenBlocks {
    before: i32,
    after: i32,
}

/// `SlabAlloc::FreeBlock`: the start of a block that is free. The links are those of its ring.
#[repr(C)]
struct FreeBlock {
    r#ref: usize,
    prev: Option<Block>,
    next: Option<Block>,
}

pub(super) const BETWEEN_BLOCKS_SIZE: usize = size_of::<BetweenBlocks>();
pub(super) const FREE_BLOCK_SIZE: usize = size_of::<FreeBlock>();
const _: () = assert!(BETWEEN_BLOCKS_SIZE == L::SlabAlloc_BetweenBlocks_SIZE);
const _: () = assert!(FREE_BLOCK_SIZE == L::SlabAlloc_FreeBlock_SIZE);

/// The size of the block for a node of `size` bytes.
pub(super) fn block_size(size: usize) -> i32 {
    size.max(FREE_BLOCK_SIZE).next_multiple_of(8) as i32
}

/// The address of a block in a slab. The slab exists as long as the `Block` is used: only
/// [`Block::from_ptr`] makes one from an address, and the rest of this module makes them from others.
/// The functions that change a block are for the one thread that allocates and frees nodes.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Block(NonNull<FreeBlock>);

/// The address of the `BetweenBlocks` before or after a block, with the same promises as [`Block`].
#[derive(Clone, Copy)]
struct Boundary(NonNull<BetweenBlocks>);

impl Block {
    /// The block at the address of a node.
    ///
    /// # Safety
    /// `addr` must be the address of a block in a slab that exists as long as this is used, and nothing
    /// else may use the slab in a call of a method of this.
    pub(super) unsafe fn from_ptr(addr: *mut u8) -> Self {
        // SAFETY: same contract.
        Block(unsafe { NonNull::new_unchecked(addr.cast()) })
    }

    pub(super) fn as_ptr(self) -> *mut u8 {
        self.0.as_ptr().cast()
    }

    pub(super) fn r#ref(self) -> usize {
        // SAFETY: the promise of `Block`. A block that is free starts with a `FreeBlock`.
        unsafe { (*self.0.as_ptr()).r#ref }
    }

    fn next(self) -> Option<Block> {
        // SAFETY: as in `ref`.
        unsafe { (*self.0.as_ptr()).next }
    }

    fn prev(self) -> Option<Block> {
        // SAFETY: as in `ref`.
        unsafe { (*self.0.as_ptr()).prev }
    }

    fn set_next(self, next: Option<Block>) {
        // SAFETY: as in `ref`.
        unsafe { (*self.0.as_ptr()).next = next }
    }

    fn set_prev(self, prev: Option<Block>) {
        // SAFETY: as in `ref`.
        unsafe { (*self.0.as_ptr()).prev = prev }
    }

    /// `bb_before(block)`
    fn before(self) -> Boundary {
        // SAFETY: each block has a `BetweenBlocks` before it in its slab.
        Boundary(unsafe { self.0.cast().sub(1) })
    }

    /// `size_from_block(block)`: negative if the block is in use.
    fn size(self) -> i32 {
        self.before().get().after
    }

    /// `bb_after(block)`
    fn after(self) -> Boundary {
        // SAFETY: each block has a `BetweenBlocks` after it in its slab.
        Boundary(unsafe { self.0.byte_add(self.size().unsigned_abs() as usize).cast() })
    }

    /// Changes the size, for the neighbours too. The block then ends before another `BetweenBlocks`.
    fn set_size(self, size: i32) {
        self.before().change(|between| between.after = size);
        self.after().change(|between| between.before = size);
    }

    /// `mark_freed(block, size)`
    fn mark_freed(self) {
        self.set_size(self.size().wrapping_neg());
    }

    /// `mark_allocated(block)`
    pub(super) fn mark_allocated(self) {
        self.set_size(self.size().wrapping_neg());
    }

    /// `get_prev_block_if_mergeable(block)`: the block before this one, if it is free.
    fn free_before(self) -> Option<Block> {
        let size = self.before().get().before;
        // SAFETY: there is a block with this size before the boundary.
        (size > 0).then(|| Block(unsafe { self.before().0.byte_sub(size as usize).cast() }))
    }

    /// `get_next_block_if_mergeable(block)`: the block after this one, if it is free.
    fn free_after(self) -> Option<Block> {
        // SAFETY: there is a block after the boundary.
        (self.after().get().after > 0).then(|| Block(unsafe { self.after().0.add(1).cast() }))
    }

    /// `merge_blocks(first, last)`: makes one block of this and the one after it.
    fn merge(self, last: Block) -> Block {
        self.set_size(self.size() + last.size() + BETWEEN_BLOCKS_SIZE as i32);
        self
    }

    /// `break_block(block, new_size)`: makes the block smaller, and returns a block for the rest. If the
    /// rest is too small for a block, this changes nothing.
    fn split(self, new_size: i32) -> Option<Block> {
        let rest_size = self.size() - new_size - BETWEEN_BLOCKS_SIZE as i32;
        if rest_size < FREE_BLOCK_SIZE as i32 {
            return None;
        }
        let end = self.after();
        self.before().change(|between| between.after = new_size);
        let between = self.after();
        // SAFETY: the rest of the block has room for these two, and is not in use.
        let rest = unsafe {
            between.0.write(BetweenBlocks { before: new_size, after: rest_size });
            let rest = between.0.add(1).cast::<FreeBlock>();
            let r#ref = self.r#ref().wrapping_add(new_size as usize + BETWEEN_BLOCKS_SIZE);
            rest.write(FreeBlock { r#ref, prev: None, next: None });
            Block(rest)
        };
        end.change(|between| between.before = rest_size);
        self.set_links(None);
        Some(rest)
    }

    fn set_links(self, links: Option<Block>) {
        self.set_prev(links);
        self.set_next(links);
    }

    /// `FreeBlock::unlink()`: takes the block out of its ring.
    fn unlink(self) {
        let (prev, next) = (self.prev(), self.next());
        if let (Some(prev), Some(next)) = (prev, next) {
            next.set_prev(Some(prev));
            prev.set_next(Some(next));
        }
        self.set_links(None);
    }

    /// Puts the block in the ring of `head`, before that.
    fn link_before(self, head: Block) {
        self.set_next(Some(head));
        let last = head.prev();
        self.set_prev(last);
        if let Some(last) = last {
            last.set_next(Some(self));
        }
        head.set_prev(Some(self));
    }
}

impl Boundary {
    fn get(self) -> BetweenBlocks {
        // SAFETY: the promise of `Boundary`.
        unsafe { self.0.read() }
    }

    fn change(self, change: impl FnOnce(&mut BetweenBlocks)) {
        let mut between = self.get();
        change(&mut between);
        // SAFETY: the promise of `Boundary`.
        unsafe { self.0.write(between) };
    }
}

/// An element of `m_block_map`: the ring of all free blocks with a size.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct SizeClass {
    size: i32,
    first: Block,
}

/// `pop_freelist_entry(list)`: takes the first block out of the ring. If it is the only one, the ring is
/// removed. `None` at the end of the map.
fn pop_block(ring: &mut Cursor<'_, SizeClass>) -> Option<Block> {
    let first = ring.value()?.first;
    match first.next().filter(|next| *next != first) {
        Some(next) => ring.value_mut()?.first = next,
        None => {
            ring.remove();
        }
    }
    first.unlink();
    Some(first)
}

/// `find(size)`: goes to the first ring of blocks with at least this size.
fn seek_size(ring: &mut Cursor<'_, SizeClass>, size: i32) {
    ring.seek(|ring| ring.size < size);
}

/// `find_larger(hint, size)`: goes on to a ring of blocks that can be split after `size` bytes.
fn advance_to_larger(ring: &mut Cursor<'_, SizeClass>, size: i32) {
    let needed = size.wrapping_add((BETWEEN_BLOCKS_SIZE + FREE_BLOCK_SIZE) as i32);
    while ring.value().is_some_and(|ring| ring.size < needed) {
        ring.advance();
    }
}

impl SlabAlloc {
    /// Calls `f` with a cursor at the end of the rings, which must not use them in another way.
    fn with_rings<R>(&self, f: impl FnOnce(Cursor<'_, SizeClass>) -> R) -> R {
        // SAFETY: the map is constructed. Only this module uses it, for the one thread that allocates and
        // frees nodes, or while no thread does. No `f` in this module uses the allocator.
        f(Cursor::end(unsafe { &mut *self.free_blocks.get() })) // Throws
    }

    /// `allocate_block(size)`: a free block with this size, or a little more. It is in no ring.
    pub(super) fn allocate_block(&self, size: i32) -> Block {
        let block = self.with_rings(|mut ring| {
            seek_size(&mut ring, size);
            if ring.value().is_some_and(|ring| ring.size != size) {
                advance_to_larger(&mut ring, size);
            }
            pop_block(&mut ring)
        });
        let block = block.unwrap_or_else(|| self.grow_slab(size)); // Throws
        if let Some(rest) = block.split(size) {
            self.push_block(rest); // Throws
        }
        block
    }

    /// `free_block(ref, block)`: merges the block with free neighbours and puts it in its ring.
    pub(super) fn free_block(&self, r#ref: usize, mut block: Block) {
        // The links are not set, as in C++. If the block is merged, they stay in memory that a later node
        // gets, and can be in the padding of a node in the file.
        // SAFETY: the promise of `Block`. A block has room for this, and is not in use anymore.
        unsafe { (&raw mut (*block.0.as_ptr()).r#ref).write(r#ref) };
        if let Some(prev) = block.free_before() {
            self.remove_block(prev);
            block = prev.merge(block);
        }
        if let Some(next) = block.free_after() {
            self.remove_block(next);
            block = block.merge(next);
        }
        self.push_block(block); // Throws
    }

    /// Frees the block of a node.
    pub(super) fn free_node(&self, r#ref: usize, block: Block) {
        block.mark_freed();
        self.free_block(r#ref, block); // Throws
    }

    /// `remove_freelist_entry(block)`: takes the block out of its ring.
    fn remove_block(&self, block: Block) {
        self.with_rings(|mut ring| {
            seek_size(&mut ring, block.size());
            if ring.value().is_some_and(|ring| ring.first == block) {
                pop_block(&mut ring);
            } else {
                block.unlink();
            }
        })
    }

    /// `push_freelist_entry(block)`: makes the block the first one of its ring.
    fn push_block(&self, block: Block) {
        let size = block.size();
        self.with_rings(|mut ring| {
            seek_size(&mut ring, size);
            match ring.value_mut().filter(|ring| ring.size == size) {
                Some(ring) => {
                    block.link_before(ring.first);
                    ring.first = block;
                }
                None => {
                    ring.insert_equal(SizeClass { size, first: block }, |ring| ring.size > size); // Throws
                    block.set_links(Some(block));
                }
            }
        })
    }

    /// `clear_freelists()`
    pub(super) fn clear_free_blocks(&self) {
        // SAFETY: as in `with_rings`. A ring needs no destructor.
        unsafe { RbTree::clear(self.free_blocks.get(), |_| ()) }
    }

    /// `rebuild_freelists_from_slab()`: makes each slab one free block. There must be no nodes in them.
    pub(super) fn rebuild_free_blocks(&self) {
        self.clear_free_blocks();
        let mut ref_start = align_to_section(self.baseline());
        for slab in self.slabs.values(Slab::space) {
            self.push_block(slab.free_block(ref_start)); // Throws
            ref_start = align_to_section(slab.ref_end);
        }
    }

    /// `grow_slab(size)`: adds a slab that has room for a block of this size, and returns its only block.
    fn grow_slab(&self, size: i32) -> Block {
        let needed = size as usize + 2 * BETWEEN_BLOCKS_SIZE;
        let size = needed.next_multiple_of(MINIMAL_SLAB).max(self.allocated_size()).min(MAXIMAL_SLAB);
        let ref_start = align_to_section(self.total_size());
        let Some(ref_end) = ref_start.checked_add(size) else {
            // This can't happen where a size has 64 bits.
            let args = [Printable::uint(ref_start as u64), Printable::uint(size as u64)];
            let fmt = c"AllocSlab slab ref_end size overflow: %1 + %2";
            throw_format(Class::MaximumFileSizeExceeded, crate::error_codes::code::MaximumFileSizeExceeded, fmt, &args)
        };

        let _lock = self.mapping_mutex.lock(); // Throws
        self.slabs.emplace_back((ref_end, size), |(ref_end, size)| Slab::new(ref_end, size)); // Throws
        // Nothing can find a node in a slab that has no translation, so the slab must not stay without one.
        // C++ keeps it, and can then read after the end of the table.
        let on_unwind = OnDrop::new(|| drop(self.slabs.pop()));
        let slab = self.slabs.values(Slab::space).last().expect("a slab was added");
        self.extend_translations_with_slab(slab.addr); // Throws
        on_unwind.cancel();
        slab.free_block(ref_start)
    }

    /// `get_allocated_size()`: the size of all slabs.
    pub(crate) fn allocated_size(&self) -> usize {
        self.slabs.values(|slab| slab.size).sum()
    }

    /// Frees all slabs but the first, and that one too if it is larger than the others start.
    pub(super) fn free_extra_slabs(&self) {
        while self.slabs.len() > 1 || self.slabs.get(0, |slab| slab.size).is_some_and(|size| size > MINIMAL_SLAB) {
            self.translation_table_size.set(self.translation_table_size.get() - 1);
            drop(self.slabs.pop());
        }
    }
}

// --- C++ names -------------------------------------------------------------------------

/// `static size_t get_total_slab_size() noexcept`
#[export_name = "_ZN5realm9SlabAlloc19get_total_slab_sizeEv"]
pub extern "C" fn get_total_slab_size() -> usize {
    TOTAL_SLAB_SIZE.load(Ordering::SeqCst)
}

/// `size_t get_allocated_size() const noexcept`
#[export_name = "_ZNK5realm9SlabAlloc18get_allocated_sizeEv"]
pub extern "C" fn get_allocated_size(this: &SlabAlloc) -> usize {
    this.allocated_size()
}
