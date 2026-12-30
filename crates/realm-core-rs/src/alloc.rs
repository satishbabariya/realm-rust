//! Port of `realm/alloc.cpp`: the default allocator and the slow path of ref
//! translation.
//!
//! - `Allocator::get_default()` returns the process-wide `DefaultAllocator`
//!   (malloc/realloc/free, and a ref *is* the address). Free-standing arrays
//!   use it: temporary leaves, query scratch arrays, the accessors that hold a
//!   node before it is attached to a group.
//! - `Allocator::translate_less_critical()` is called by the inline
//!   `translate()` whenever a ref lies at or above the section's
//!   `lowest_possible_xover_offset`. It moves that limit up past the array
//!   (so later translations take the fast path), and for an array that
//!   crosses a 64 MiB section boundary it maps or reuses the cross-over
//!   mapping. Every ref that is read or written goes through `translate`, so a
//!   wrong address here corrupts or crashes every trace.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::throw::{throw, throw_bad_alloc, Class};
use core::cell::Cell;
use core::ffi::c_void;
use core::mem::offset_of;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};

use crate::abi::layout as L;
use crate::alloc_slab::SlabAlloc;
use crate::file_mapper::do_encryption_read_barrier;
use crate::format::{Header, HEADER_SIZE};
use crate::terminate::terminate_with_info;
use crate::types::{MemRef, NodeRef, Printable};

extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn realloc(p: *mut c_void, size: usize) -> *mut c_void;
    fn free(p: *mut c_void);
}

/// libc `free`, for callers outside this module.
///
/// # Safety
/// `p` must be null or from `malloc`, and is not used again.
pub(crate) unsafe fn c_free(p: *mut u8) {
    // SAFETY: same contract.
    unsafe { free(p.cast()) }
}

/// Decrypts the node at `addr` if it is encrypted.
///
/// # Safety
/// `mapping` must be null, or the `EncryptedFileMapping` that the node is in. The allocator must have the node.
#[inline]
unsafe fn read_node(addr: *mut u8, mapping: *mut u8) -> *mut u8 {
    // SAFETY: same contract. The header is readable after the first barrier.
    unsafe {
        if !mapping.is_null() {
            do_encryption_read_barrier(addr, HEADER_SIZE, mapping, 0); // Throws
            do_encryption_read_barrier(addr, (*addr.cast::<Header>()).byte_size(), mapping, 0); // Throws
        }
    }
    addr
}

// --- Allocator ----------------------------------------------------------------

/// The class of an `Allocator`, which says what it is the first part of.
#[derive(Clone, Copy)]
pub(crate) enum AllocatorKind {
    /// Just an [`Allocator`]. A node is from `malloc`, and its ref is its address.
    Default,
    /// A [`SlabAlloc`].
    Slab,
    /// A [`WrappedAllocator`].
    Wrapped,
}

/// An `Allocator`. Other threads can change all but its kind and `is_read_only`.
#[repr(C)]
pub(crate) struct Allocator {
    kind: AllocatorKind,
    /// Refs below this one are read-only.
    baseline: AtomicUsize,
    debug_watch: AtomicUsize,
    /// The mapping of each section of the file, or null for an allocator with none.
    ref_translation_ptr: AtomicPtr<RefTranslation>,
    content_versioning_counter: AtomicU64,
    storage_versioning_counter: AtomicU64,
    instance_versioning_counter: AtomicU64,
    is_read_only: AtomicBool,
}
impl Allocator {
    /// An allocator where all numbers are 0.
    pub(crate) const fn new(kind: AllocatorKind) -> Self {
        Allocator {
            kind,
            baseline: AtomicUsize::new(0),
            debug_watch: AtomicUsize::new(0),
            ref_translation_ptr: AtomicPtr::new(core::ptr::null_mut()),
            content_versioning_counter: AtomicU64::new(0),
            storage_versioning_counter: AtomicU64::new(0),
            instance_versioning_counter: AtomicU64::new(0),
            is_read_only: AtomicBool::new(false),
        }
    }

    /// Refs below this one are read-only.
    pub(crate) fn baseline(&self) -> &AtomicUsize {
        &self.baseline
    }

    /// The first of the mappings of the sections.
    pub(crate) fn ref_translations(&self) -> &AtomicPtr<RefTranslation> {
        &self.ref_translation_ptr
    }

    pub(crate) fn set_read_only(&self, read_only: bool) {
        self.is_read_only.store(read_only, Ordering::Relaxed);
    }

    /// Whether the allocator is in a read transaction, where it cannot allocate.
    pub(crate) fn is_read_only(&self) -> bool {
        self.is_read_only.load(Ordering::Relaxed)
    }
}

// --- DefaultAllocator ------------------------------------------------------

/// `DefaultAllocator()`
static DEFAULT_ALLOC: Allocator = Allocator::new(AllocatorKind::Default);

/// The node that `malloc` or `realloc` returned.
fn node_at(addr: *mut u8) -> MemRef {
    if addr.is_null() {
        throw_bad_alloc();
    }
    // SAFETY: this is the new node. Its ref is its address.
    unsafe { MemRef::new(addr, addr as usize) }
}

// --- AllocRef ----------------------------------------------------------------

/// What an [`Allocator`] is the first part of.
enum Whole<'a> {
    Default,
    Slab(&'a SlabAlloc),
    Wrapped(&'a WrappedAllocator),
}

/// An allocator, for the accessors of the nodes in it. It is valid for as long as anything has this.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct AllocRef(NonNull<Allocator>);

impl AllocRef {
    /// # Safety
    /// `alloc` must be a valid allocator. It must stay so until the last accessor that has it is used the last time.
    pub(crate) unsafe fn new(alloc: *const Allocator) -> Self {
        AllocRef(NonNull::new(alloc.cast_mut()).expect("an allocator is not null"))
    }

    /// The handle of an allocator that is never deleted.
    pub(crate) fn of_wrapped(alloc: &'static WrappedAllocator) -> Self {
        AllocRef(NonNull::from(alloc).cast())
    }

    /// `Allocator::get_default()`
    pub(crate) fn heap() -> Self {
        AllocRef(NonNull::from(&DEFAULT_ALLOC))
    }

    /// The whole allocator.
    fn whole(&self) -> Whole<'_> {
        // SAFETY: the allocator is valid, and the kind says what it is a part of.
        unsafe {
            match self.get().kind {
                AllocatorKind::Default => Whole::Default,
                AllocatorKind::Slab => Whole::Slab(self.0.cast().as_ref()),
                AllocatorKind::Wrapped => Whole::Wrapped(self.0.cast().as_ref()),
            }
        }
    }

    fn get(&self) -> &Allocator {
        // SAFETY: the allocator is valid.
        unsafe { self.0.as_ref() }
    }

    /// The counter of `get_content_version()`.
    pub(crate) fn content_version_counter(&self) -> &AtomicU64 {
        &self.get().content_versioning_counter
    }

    /// Whether the node with this ref is in the file, so that it must not change.
    #[inline]
    pub(crate) fn is_read_only(self, r#ref: usize) -> bool {
        r#ref < self.get().baseline.load(Ordering::Relaxed)
    }

    /// Reading a file does not change it, so there is no new node then.
    fn assert_writable(self) {
        if self.get().is_read_only() {
            let message = b"Trying to modify database while in read transaction";
            throw(Class::LogicError, L::ErrorCodes_WrongTransactionState, message)
        }
    }

    /// `alloc(size)`: a new node of this size, whose bytes are not initialized.
    pub(crate) fn alloc(self, size: usize) -> MemRef {
        self.assert_writable(); // Throws
        self.do_alloc(size) // Throws
    }

    /// `do_alloc(size)`
    fn do_alloc(self, size: usize) -> MemRef {
        match self.whole() {
            // SAFETY: `malloc` gives null or memory.
            Whole::Default => node_at(unsafe { malloc(size) }.cast()), // Throws
            Whole::Slab(alloc) => alloc.alloc(size),           // Throws
            Whole::Wrapped(alloc) => {
                let node = alloc.wrapped().do_alloc(size); // Throws
                alloc.sync_with_wrapped();
                node
            }
        }
    }

    /// `realloc_(ref, addr, old_size, new_size)`: a node of the new size that starts with the old one.
    ///
    /// # Safety
    /// `node` must be one of the old size that this allocator has, and is not used again.
    pub(crate) unsafe fn realloc(self, node: MemRef, old_size: usize, new_size: usize) -> MemRef {
        self.assert_writable(); // Throws
        let owner = if let Whole::Wrapped(alloc) = self.whole() { alloc.wrapped() } else { self };
        let new = match owner.whole() {
            // SAFETY: same contract. The node is from `malloc`.
            Whole::Default => node_at(unsafe { realloc(node.addr().cast(), new_size) }.cast()), // Throws
            Whole::Slab(alloc) => {
                let new = alloc.alloc(new_size); // Throws
                // SAFETY: same contract. The new node is not in the old one.
                unsafe {
                    new.addr().copy_from_nonoverlapping(node.addr(), old_size);
                    alloc.free(node); // Throws
                }
                new
            }
            Whole::Wrapped(_) => unreachable!("a wrapper wraps no other wrapper"),
        };
        if let Whole::Wrapped(alloc) = self.whole() {
            alloc.sync_with_wrapped();
        }
        new
    }

    /// `free_(ref, addr)`
    ///
    /// # Safety
    /// `node` must be one that this allocator has, and is not used again.
    pub(crate) unsafe fn free(self, node: MemRef) {
        // SAFETY: same contract. A node of the default allocator is from `malloc`.
        unsafe {
            match self.whole() {
                Whole::Default => free(node.addr().cast()),
                Whole::Slab(alloc) => alloc.free(node), // Throws
                Whole::Wrapped(alloc) => alloc.wrapped().free(node), // Throws
            }
        }
    }

    /// `translate(ref)`: where the node with this ref is.
    #[inline]
    pub(crate) fn node(self, node: NodeRef) -> MemRef {
        // SAFETY: this is where the node is.
        unsafe { MemRef::new(self.translate(node), node.get()) }
    }

    /// The address of a node.
    fn translate(self, node: NodeRef) -> *mut u8 {
        let translations = self.get().ref_translation_ptr.load(Ordering::Acquire);
        if translations.is_null() {
            return match self.whole() {
                Whole::Default => node.get() as *mut u8,
                Whole::Slab(_) => unreachable!("a slab allocator with nodes has translations"),
                Whole::Wrapped(alloc) => alloc.wrapped().translate(node), // Throws
            };
        }
        let (idx, offset) = split_ref(node.get());
        // SAFETY: a node is in a mapped section, which has a translation. Another thread can only change its cells.
        let translation = unsafe { &*translations.add(idx) };
        if translation.cookie != REF_TRANSLATION_COOKIE {
            bad_translation_entry(translation.cookie, node.get(), idx);
        }
        if offset < translation.lowest_possible_xover_offset.load(Ordering::Relaxed) {
            // SAFETY: the mapping has the node.
            return unsafe { read_node(translation.mapping_addr.get().add(offset), translation.encrypted_mapping.get()) }; // Throws
        }
        self.translate_less_critical(translation, idx, offset) // Throws
    }

    /// `translate_less_critical(translation, ref)`: the node can cross the end of the section.
    fn translate_less_critical(self, translation: &RefTranslation, idx: usize, offset: usize) -> *mut u8 {
        // SAFETY: the node starts in this section, and its header does not cross the end.
        let (addr, size) = unsafe {
            let addr = translation.mapping_addr.get().add(offset);
            let mapping = translation.encrypted_mapping.get();
            if !mapping.is_null() {
                do_encryption_read_barrier(addr, HEADER_SIZE, mapping, 0); // Throws
            }
            (addr, (*addr.cast::<Header>()).byte_size())
        };
        let crosses_mapping = offset + size > SECTION_SIZE;

        // Move the limit on use of the existing primary mapping. Another thread may
        // move it concurrently; only ever raise it.
        let new_limit = if crosses_mapping { offset } else { offset + size };
        translation.lowest_possible_xover_offset.fetch_max(new_limit, Ordering::Relaxed);
        if !crosses_mapping {
            // SAFETY: the mapping has the whole node.
            return unsafe { read_node(addr, translation.encrypted_mapping.get()) }; // Throws
        }

        // A cross-over mapping is needed: use the established one, or establish it
        // (this synchronizes on a mutex inside the slab allocator).
        let mut xover_addr = translation.xover_mapping_addr.load(Ordering::Acquire);
        if xover_addr.is_null() {
            self.add_xover_mapping(translation, idx, offset, size); // Throws
            xover_addr = translation.xover_mapping_addr.load(Ordering::Relaxed);
        }
        // SAFETY: that mapping has the whole node, from its base in the section.
        unsafe {
            let addr = xover_addr.add(offset - translation.xover_mapping_base.get());
            read_node(addr, translation.xover_encrypted_mapping.get()) // Throws
        }
    }

    /// `get_or_add_xover_mapping(translation, index, offset, size)`
    fn add_xover_mapping(self, translation: &RefTranslation, idx: usize, offset: usize, size: usize) {
        match self.whole() {
            Whole::Default => (), // it has no translations
            Whole::Slab(alloc) => alloc.add_xover_mapping(translation, idx, offset, size), // Throws
            Whole::Wrapped(alloc) => alloc.wrapped().add_xover_mapping(translation, idx, offset, size), // Throws
        }
    }
}

// --- ref translation -------------------------------------------------------

/// A C++ `Allocator::RefTranslation`: how one section of the file is mapped.
///
/// An array can cross the end of the section. It then has a mapping of its own, the
/// cross-over mapping, which another thread can set. `xover_mapping_base` and
/// `xover_encrypted_mapping` can be read once `xover_mapping_addr` is not null.
pub(crate) struct RefTranslation {
    pub(crate) mapping_addr: Cell<*mut u8>,
    cookie: u64,
    /// An array that starts below this offset does not cross the end of the section.
    pub(crate) lowest_possible_xover_offset: AtomicUsize,
    pub(crate) xover_mapping_addr: AtomicPtr<u8>,
    pub(crate) xover_mapping_base: Cell<usize>,
    pub(crate) encrypted_mapping: Cell<*mut u8>,
    pub(crate) xover_encrypted_mapping: Cell<*mut u8>,
}

impl RefTranslation {
    pub(crate) const fn new(mapping_addr: *mut u8) -> Self {
        RefTranslation {
            mapping_addr: Cell::new(mapping_addr),
            cookie: REF_TRANSLATION_COOKIE,
            lowest_possible_xover_offset: AtomicUsize::new(0),
            xover_mapping_addr: AtomicPtr::new(core::ptr::null_mut()),
            xover_mapping_base: Cell::new(0),
            encrypted_mapping: Cell::new(core::ptr::null_mut()),
            xover_encrypted_mapping: Cell::new(core::ptr::null_mut()),
        }
    }

    /// The copy assignment. This must have no cross-over mapping.
    pub(crate) fn assign(&self, other: &Self) {
        self.mapping_addr.set(other.mapping_addr.get());
        self.encrypted_mapping.set(other.encrypted_mapping.get());
        let xover = other.xover_mapping_addr.load(Ordering::Acquire);
        let lowest = other.lowest_possible_xover_offset.load(Ordering::Relaxed);
        self.lowest_possible_xover_offset.store(lowest, Ordering::Relaxed);
        if !xover.is_null() {
            self.xover_mapping_base.set(other.xover_mapping_base.get());
            self.xover_encrypted_mapping.set(other.xover_encrypted_mapping.get());
            self.xover_mapping_addr.store(xover, Ordering::Release);
        }
    }
}

pub(crate) const SECTION_SIZE: usize = 1 << L::Allocator_section_shift;

/// The section of a ref, and the offset in it.
fn split_ref(r#ref: usize) -> (usize, usize) {
    (r#ref / SECTION_SIZE, r#ref % SECTION_SIZE)
}

const REF_TRANSLATION_COOKIE: u64 = 0x12_3456_7890;

/// `REALM_TERMINATE` at alloc.hpp:565 (`translate_critical`'s bad cookie).
#[cold]
fn bad_translation_entry(cookie: u64, r#ref: usize, idx: usize) -> ! {
    const FILE: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/alloc.hpp");
    let args = [
        Printable::uint(cookie),
        Printable::int(REF_TRANSLATION_COOKIE as i64),
        Printable::uint(r#ref as u64),
        Printable::uint(idx as u64),
    ];
    terminate_with_info(c"Invalid ref translation entry", FILE, 565, c"", &args)
}

// --- WrappedAllocator --------------------------------------------------------

/// A `WrappedAllocator`, which forwards to another allocator.
#[repr(C)]
pub(crate) struct WrappedAllocator {
    base: Allocator,
    alloc: AtomicPtr<Allocator>,
}
// It is used as an `Allocator`.
const _: () = assert!(offset_of!(WrappedAllocator, base) == 0);

impl WrappedAllocator {
    /// `WrappedAllocator(Allocator& underlying_allocator)`
    pub(crate) fn new(alloc: AllocRef) -> Self {
        let base = Allocator {
            baseline: AtomicUsize::new(alloc.get().baseline.load(Ordering::Relaxed)),
            ref_translation_ptr: AtomicPtr::new(alloc.get().ref_translation_ptr.load(Ordering::Relaxed)),
            ..Allocator::new(AllocatorKind::Wrapped)
        };
        WrappedAllocator { base, alloc: AtomicPtr::new(alloc.0.as_ptr()) }
    }

    /// The allocator that this wraps.
    fn wrapped(&self) -> AllocRef {
        AllocRef(NonNull::new(self.alloc.load(Ordering::Relaxed)).expect("there is a wrapped allocator"))
    }

    /// `switch_underlying_allocator(alloc)`
    pub(crate) fn wrap(&self, alloc: AllocRef) {
        self.alloc.store(alloc.0.as_ptr(), Ordering::Relaxed);
    }

    /// `update_from_underlying_allocator(writable)`
    pub(crate) fn update_from_wrapped(&self, writable: bool) {
        let alloc = self.wrapped();
        let alloc = alloc.get();
        self.base.baseline.store(alloc.baseline.load(Ordering::Relaxed), Ordering::Relaxed);
        self.base.debug_watch.store(0, Ordering::Relaxed);
        let translations = alloc.ref_translation_ptr.load(Ordering::Relaxed);
        self.base.ref_translation_ptr.store(translations, Ordering::SeqCst);
        self.set_read_only(!writable);
    }

    pub(crate) fn set_read_only(&self, read_only: bool) {
        self.base.is_read_only.store(read_only, Ordering::Relaxed);
    }

    pub(crate) fn content_version(&self) -> u64 {
        self.base.content_versioning_counter.load(Ordering::Acquire)
    }

    pub(crate) fn bump_content_version(&self) {
        self.base.content_versioning_counter.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn storage_version(&self) -> u64 {
        self.base.storage_versioning_counter.load(Ordering::Acquire)
    }

    pub(crate) fn bump_storage_version(&self) {
        self.base.storage_versioning_counter.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn instance_version(&self) -> u64 {
        self.base.instance_versioning_counter.load(Ordering::SeqCst)
    }

    /// Makes every ref to the table of this allocator stale.
    pub(crate) fn bump_instance_version(&self) {
        self.base.instance_versioning_counter.fetch_add(1, Ordering::AcqRel);
    }

    /// After an allocation, when the wrapped allocator can have mapped more of the file.
    fn sync_with_wrapped(&self) {
        let alloc = self.wrapped();
        let alloc = alloc.get();
        self.bump_storage_version();
        self.base.baseline.store(alloc.baseline.load(Ordering::Relaxed), Ordering::Relaxed);
        let translations = alloc.ref_translation_ptr.load(Ordering::Relaxed);
        self.base.ref_translation_ptr.store(translations, Ordering::SeqCst);
    }
}
