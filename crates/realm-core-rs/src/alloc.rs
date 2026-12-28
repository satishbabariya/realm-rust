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
//!
//! `DefaultAllocator` lives in an anonymous namespace in C++, so its object,
//! vtable and RTTI are local symbols here too. `typeinfo for realm::Allocator`
//! is COMDAT and also emitted by alloc_slab.o and table.o, which are linked.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use core::mem::offset_of;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};

use crate::abi::array::{MemRef, HEADER_SIZE};
use crate::abi::layout as L;
use crate::cxx::{operator_delete, PendingException};
use crate::file_mapper::do_encryption_read_barrier;
use crate::format::Header;
use crate::terminate::terminate as util_terminate;
use crate::types::Printable;

extern "C" {
    #[link_name = "_ZTISt9bad_alloc"]
    static TYPEINFO_BAD_ALLOC: u8;
    #[link_name = "_ZTVSt9bad_alloc"]
    static VTABLE_BAD_ALLOC: [*const u8; 0];
    #[link_name = "_ZNSt9bad_allocD1Ev"]
    fn bad_alloc_dtor(this: *mut u8);
    fn malloc(size: usize) -> *mut u8;
    fn realloc(p: *mut u8, size: usize) -> *mut u8;
    fn free(p: *mut u8);
}

/// libc `free`, for callers outside this module.
///
/// # Safety
/// `p` must be null or from `malloc`, and is not used again.
pub(crate) unsafe fn c_free(p: *mut u8) {
    // SAFETY: same contract.
    unsafe { free(p) }
}

/// `throw std::bad_alloc();`
#[cold]
pub(crate) fn throw_bad_alloc() -> ! {
    // SAFETY: the storage has the size of the exception, which is one vptr. The typeinfo
    // and destructor are those of its class.
    unsafe {
        let e = PendingException::new(size_of::<*const u8>());
        e.ptr().cast::<*const u8>().write((&raw const VTABLE_BAD_ALLOC).cast::<u8>().wrapping_add(16));
        e.throw(&raw const TYPEINFO_BAD_ALLOC, bad_alloc_dtor)
    }
}

/// `util::encryption_read_barrier(addr, size, mapping)` (inline): only an
/// encrypted mapping needs the out-of-line call.
///
/// # Safety
/// `mapping` must be null, or the `EncryptedFileMapping` that `size` bytes at `addr` are
/// part of.
#[inline]
unsafe fn encryption_read_barrier(addr: *const u8, size: usize, mapping: *mut u8) {
    if !mapping.is_null() {
        // SAFETY: same contract.
        unsafe { do_encryption_read_barrier(addr, size, mapping, 0) }; // Throws
    }
}

/// `NodeHeader::get_byte_size_from_header(const char*)`
///
/// # Safety
/// `h` must point to a readable node header.
#[inline]
pub(crate) unsafe fn get_byte_size_from_header(h: *const u8) -> usize {
    // SAFETY: same contract.
    unsafe { &*h.cast::<Header>() }.byte_size()
}

// --- Allocator ----------------------------------------------------------------

/// The virtual functions of an `Allocator`. Those that take `*mut u8` first take the
/// allocator.
#[repr(C)]
pub(crate) struct AllocatorMethods {
    pub(crate) destroy: unsafe extern "C" fn(*mut u8),
    pub(crate) delete: unsafe extern "C" fn(*mut u8),
    pub(crate) verify: unsafe extern "C" fn(*const u8),
    pub(crate) do_alloc: unsafe extern "C-unwind" fn(*mut u8, usize) -> MemRef,
    pub(crate) do_realloc: unsafe extern "C-unwind" fn(*mut u8, usize, *mut u8, usize, usize) -> MemRef,
    pub(crate) do_free: unsafe extern "C-unwind" fn(*mut u8, usize, *mut u8),
    pub(crate) do_translate: unsafe extern "C-unwind" fn(*const u8, usize) -> *mut u8,
    pub(crate) get_or_add_xover_mapping:
        unsafe extern "C-unwind" fn(*const u8, *mut RefTranslation, usize, usize, usize),
}
const _: () = {
    assert!(offset_of!(AllocatorMethods, verify) == L::Allocator_verify_VSLOT);
    assert!(offset_of!(AllocatorMethods, do_alloc) == L::Allocator_do_alloc_VSLOT);
    assert!(offset_of!(AllocatorMethods, do_realloc) == L::Allocator_do_realloc_VSLOT);
    assert!(offset_of!(AllocatorMethods, do_free) == L::Allocator_do_free_VSLOT);
    assert!(offset_of!(AllocatorMethods, do_translate) == L::Allocator_do_translate_VSLOT);
    assert!(offset_of!(AllocatorMethods, get_or_add_xover_mapping) == L::Allocator_get_or_add_xover_mapping_VSLOT);
};

/// A C++ `Allocator`. Other threads can change all but the vptr and `is_read_only`.
#[repr(C)]
pub(crate) struct Allocator {
    methods: *const AllocatorMethods,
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
const _: () = {
    assert!(size_of::<Allocator>() == L::Allocator_SIZE);
    assert!(offset_of!(Allocator, baseline) == L::Allocator_m_baseline);
    assert!(offset_of!(Allocator, debug_watch) == L::Allocator_m_debug_watch);
    assert!(offset_of!(Allocator, ref_translation_ptr) == L::Allocator_m_ref_translation_ptr);
    assert!(offset_of!(Allocator, content_versioning_counter) == L::Allocator_m_content_versioning_counter);
    assert!(offset_of!(Allocator, storage_versioning_counter) == L::Allocator_m_storage_versioning_counter);
    assert!(offset_of!(Allocator, instance_versioning_counter) == L::Allocator_m_instance_versioning_counter);
    assert!(offset_of!(Allocator, is_read_only) == L::Allocator_m_is_read_only);
};
// SAFETY: the methods never change, and the rest is atomic.
unsafe impl Sync for Allocator {}

impl Allocator {
    /// An allocator with these methods, where all numbers are 0.
    pub(crate) const fn new(methods: *const AllocatorMethods) -> Self {
        Allocator {
            methods,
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

    /// # Safety
    /// `this` must be a valid allocator.
    pub(crate) unsafe fn methods(this: *const Self) -> *const AllocatorMethods {
        // SAFETY: same contract.
        unsafe { (*this).methods }
    }
}

// --- DefaultAllocator ------------------------------------------------------

/// `DefaultAllocator()` sets `m_baseline = 0`; every other member keeps the
/// `Allocator` default (all zero).
static DEFAULT_ALLOC: Allocator = Allocator::new(&raw const rtti::DEFAULT_ALLOCATOR_VTABLE.methods);

/// The functions of a `DefaultAllocator`. A ref is the address.
const DEFAULT_METHODS: AllocatorMethods = AllocatorMethods {
    destroy: default_d1,
    delete: default_d0,
    verify: default_verify,
    do_alloc: default_do_alloc,
    do_realloc: default_do_realloc,
    do_free: default_do_free,
    do_translate: default_do_translate,
    get_or_add_xover_mapping: default_get_or_add_xover_mapping,
};

/// The node that `malloc` or `realloc` returned.
fn node_at(addr: *mut u8) -> MemRef {
    if addr.is_null() {
        throw_bad_alloc();
    }
    MemRef { addr, r#ref: addr as usize }
}

/// `MemRef DefaultAllocator::do_alloc(size_t)`
extern "C-unwind" fn default_do_alloc(_this: *mut u8, size: usize) -> MemRef {
    // SAFETY: any size is valid.
    node_at(unsafe { malloc(size) }) // Throws
}

/// `MemRef DefaultAllocator::do_realloc(ref_type, char*, size_t, size_t)`
///
/// # Safety
/// `addr` must be a node of this allocator, and is not used again.
unsafe extern "C-unwind" fn default_do_realloc(
    _this: *mut u8,
    _ref: usize,
    addr: *mut u8,
    _old_size: usize,
    new_size: usize,
) -> MemRef {
    // SAFETY: same contract.
    node_at(unsafe { realloc(addr, new_size) }) // Throws
}

/// `void DefaultAllocator::do_free(ref_type, char*)`
///
/// # Safety
/// `addr` must be a node of this allocator, and is not used again.
unsafe extern "C-unwind" fn default_do_free(_this: *mut u8, _ref: usize, addr: *mut u8) {
    // SAFETY: same contract.
    unsafe { free(addr) }
}

/// `char* DefaultAllocator::do_translate(ref_type) const noexcept`
extern "C-unwind" fn default_do_translate(_this: *const u8, r#ref: usize) -> *mut u8 {
    r#ref as *mut u8
}

/// `void DefaultAllocator::verify() const`
extern "C" fn default_verify(_this: *const u8) {}

/// `void DefaultAllocator::get_or_add_xover_mapping(RefTranslation&, size_t, size_t, size_t)`:
/// `REALM_ASSERT(false)`, compiled out in this build.
extern "C-unwind" fn default_get_or_add_xover_mapping(
    _this: *const u8,
    _txl: *mut RefTranslation,
    _index: usize,
    _offset: usize,
    _size: usize,
) {
}

/// `DefaultAllocator::~DefaultAllocator()` D1: trivial.
extern "C" fn default_d1(_this: *mut u8) {}

/// The deleting destructor.
///
/// # Safety
/// `this` must be from `operator new`, and is not used again.
unsafe extern "C" fn default_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { operator_delete(this, size_of::<Allocator>()) }
}

/// `static Allocator& Allocator::get_default() noexcept`
#[export_name = "_ZN5realm9Allocator11get_defaultEv"]
pub extern "C" fn get_default() -> *const u8 {
    (&raw const DEFAULT_ALLOC).cast()
}

// --- ref translation -------------------------------------------------------

/// A C++ `Allocator::RefTranslation`: how one section of the file is mapped.
///
/// An array can cross the end of the section. It then has a mapping of its own, the
/// cross-over mapping, which another thread can set. `xover_mapping_base` and
/// `xover_encrypted_mapping` can be read once `xover_mapping_addr` is not null.
#[repr(C)]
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
const _: () = {
    assert!(size_of::<RefTranslation>() == L::RefTranslation_SIZE);
    assert!(offset_of!(RefTranslation, mapping_addr) == L::RefTranslation_mapping_addr);
    assert!(offset_of!(RefTranslation, cookie) == L::RefTranslation_cookie);
    assert!(
        offset_of!(RefTranslation, lowest_possible_xover_offset) == L::RefTranslation_lowest_possible_xover_offset
    );
    assert!(offset_of!(RefTranslation, xover_mapping_addr) == L::RefTranslation_xover_mapping_addr);
    assert!(offset_of!(RefTranslation, xover_mapping_base) == L::RefTranslation_xover_mapping_base);
    assert!(offset_of!(RefTranslation, encrypted_mapping) == L::RefTranslation_encrypted_mapping);
    assert!(offset_of!(RefTranslation, xover_encrypted_mapping) == L::RefTranslation_xover_encrypted_mapping);
};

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

/// Decrypts the node at `addr` if it is encrypted, and returns its size in bytes.
///
/// # Safety
/// `addr` must be a node in `mapping`, or in no encrypted mapping if that is null.
unsafe fn read_node(addr: *const u8, mapping: *mut u8) -> usize {
    // SAFETY: same contract. The header is readable after the first barrier.
    unsafe {
        encryption_read_barrier(addr, HEADER_SIZE, mapping); // Throws
        get_byte_size_from_header(addr)
    }
}

/// `char* Allocator::translate_less_critical(RefTranslation*, ref_type) const noexcept`
///
/// # Safety
/// `this` must be a valid allocator with those translations, and `ref` a valid ref.
#[export_name = "_ZNK5realm9Allocator23translate_less_criticalEPNS0_14RefTranslationEm"]
pub(crate) unsafe extern "C-unwind" fn translate_less_critical(
    this: *const u8,
    ref_translation_ptr: *mut RefTranslation,
    r#ref: usize,
) -> *mut u8 {
    let (idx, offset) = split_ref(r#ref);
    // SAFETY: a valid ref is in a mapped section, at a node that starts there. No
    // reference to the whole entry is made, because another thread may write to it.
    let (txl, addr, mapping, size) = unsafe {
        let txl = ref_translation_ptr.add(idx);
        let addr = (*txl).mapping_addr.get().add(offset);
        let mapping = (*txl).encrypted_mapping.get();
        (txl, addr, mapping, read_node(addr, mapping)) // Throws
    };
    let crosses_mapping = offset + size > SECTION_SIZE;

    // Move the limit on use of the existing primary mapping. Another thread may
    // move it concurrently; only ever raise it.
    let new_limit = if crosses_mapping { offset } else { offset + size };
    // SAFETY: as above, and the field is atomic.
    unsafe { &(*txl).lowest_possible_xover_offset }.fetch_max(new_limit, Ordering::Relaxed);
    if !crosses_mapping {
        // Array fits inside the primary mapping.
        // SAFETY: as above.
        unsafe { encryption_read_barrier(addr, size, mapping) }; // Throws
        return addr;
    }

    // A cross-over mapping is needed: use the established one, or establish it
    // (the virtual call synchronizes on a mutex inside the slab allocator).
    // SAFETY: as above. The mapping has the whole array, from its base in the section.
    unsafe {
        let xover = &(*txl).xover_mapping_addr;
        let mut xover_addr = xover.load(Ordering::Acquire);
        if xover_addr.is_null() {
            let methods = Allocator::methods(this.cast());
            ((*methods).get_or_add_xover_mapping)(this, txl, idx, offset, size); // Throws
            xover_addr = xover.load(Ordering::Relaxed);
        }
        let addr = xover_addr.add(offset - (*txl).xover_mapping_base.get());
        encryption_read_barrier(addr, size, (*txl).xover_encrypted_mapping.get()); // Throws
        addr
    }
}

pub(crate) mod rtti {
    use crate::abi::vtable::Slot;

    extern "C" {
        #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
        static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
        static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    }

    // `typeinfo for realm::Allocator` is COMDAT (alloc.o, alloc_slab.o, table.o);
    // alloc.o is the first archive member that offers it, so define it here.
    #[export_name = "_ZTSN5realm9AllocatorE"]
    pub static TS_ALLOCATOR: [u8; 19] = *b"N5realm9AllocatorE\0";
    #[export_name = "_ZTIN5realm9AllocatorE"]
    pub static TI_ALLOCATOR: [Slot; 2] = [
        Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_ALLOCATOR.as_ptr()),
    ];

    static TS_DEFAULT_ALLOCATOR: [u8; 35] = *b"N12_GLOBAL__N_116DefaultAllocatorE\0";
    static TI_DEFAULT_ALLOCATOR: [Slot; 3] = [
        Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_DEFAULT_ALLOCATOR.as_ptr()),
        Slot(TI_ALLOCATOR.as_ptr().cast()),
    ];

    /// The offset to top, the typeinfo, then the functions.
    #[repr(C)]
    pub(crate) struct Vtable {
        pub(crate) prefix: [Slot; 2],
        pub(crate) methods: super::AllocatorMethods,
    }

    pub(super) static DEFAULT_ALLOCATOR_VTABLE: Vtable = Vtable {
        prefix: [Slot(core::ptr::null()), Slot(TI_DEFAULT_ALLOCATOR.as_ptr().cast())],
        methods: super::DEFAULT_METHODS,
    };
}

const REF_TRANSLATION_COOKIE: u64 = 0x12_3456_7890;

/// `REALM_TERMINATE` at alloc.hpp:565 (`translate_critical`'s bad cookie).
#[cold]
fn bad_translation_entry(cookie: u64, r#ref: usize, idx: usize) -> ! {
    const FILE: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/alloc.hpp\0");
    let args = [
        Printable::uint(cookie),
        Printable::int(REF_TRANSLATION_COOKIE as i64),
        Printable::uint(r#ref as u64),
        Printable::uint(idx as u64),
    ];
    let mut list = [args.as_ptr() as usize, args.len()];
    // SAFETY: both strings end with a NUL, and `list` is an `initializer_list` of `args`.
    unsafe { util_terminate(c"Invalid ref translation entry".as_ptr().cast(), FILE.as_ptr(), 565, &mut list) }
}

/// `char* Allocator::translate(ref_type) const noexcept`: `translate_critical`
/// through `m_ref_translation_ptr`, else the virtual `do_translate`. (Header inline;
/// query.o was its last out-of-line emitter.)
///
/// # Safety
/// `this` must be a valid allocator, and `ref` a valid ref in it.
#[export_name = "_ZNK5realm9Allocator9translateEm"]
pub unsafe extern "C-unwind" fn translate(this: *const u8, r#ref: usize) -> *mut u8 {
    let alloc = this.cast::<Allocator>();
    let (idx, offset) = split_ref(r#ref);
    // SAFETY: same contract. A valid ref is in a mapped section, at a node that starts
    // there. No reference to the whole entry is made, because another thread may write
    // to it.
    unsafe {
        let ptr = (*alloc).ref_translation_ptr.load(Ordering::Acquire);
        if ptr.is_null() {
            return ((*Allocator::methods(alloc)).do_translate)(this, r#ref); // Throws
        }
        let txl = ptr.add(idx);
        let cookie = (*txl).cookie;
        if cookie != REF_TRANSLATION_COOKIE {
            bad_translation_entry(cookie, r#ref, idx);
        }
        let limit = &(*txl).lowest_possible_xover_offset;
        if offset < limit.load(Ordering::Relaxed) {
            let addr = (*txl).mapping_addr.get().add(offset);
            let mapping = (*txl).encrypted_mapping.get();
            let size = read_node(addr, mapping); // Throws
            encryption_read_barrier(addr, size, mapping); // Throws
            return addr;
        }
        translate_less_critical(this, ptr, r#ref) // Throws
    }
}

// --- WrappedAllocator --------------------------------------------------------

/// A C++ `WrappedAllocator`, which forwards to another allocator.
#[repr(C)]
pub(crate) struct WrappedAllocator {
    base: Allocator,
    alloc: AtomicPtr<Allocator>,
}
const _: () = {
    assert!(size_of::<WrappedAllocator>() == L::WrappedAllocator_SIZE);
    assert!(offset_of!(WrappedAllocator, alloc) == L::WrappedAllocator_m_alloc);
};

extern "C" {
    #[link_name = "_ZTVN5realm16WrappedAllocatorE"]
    static WRAPPED_ALLOCATOR_VTABLE: [*const u8; 0];
}

impl WrappedAllocator {
    /// `WrappedAllocator(Allocator& underlying_allocator)`
    ///
    /// # Safety
    /// `alloc` must be a valid allocator, which outlives this one.
    pub(crate) unsafe fn new(alloc: *mut u8) -> Self {
        let alloc: *mut Allocator = alloc.cast();
        // SAFETY: same contract. The methods start after two words of the vtable.
        let (methods, baseline, translations) = unsafe {
            (
                (&raw const WRAPPED_ALLOCATOR_VTABLE).cast::<*const u8>().add(2).cast(),
                (*alloc).baseline.load(Ordering::Relaxed),
                (*alloc).ref_translation_ptr.load(Ordering::Relaxed),
            )
        };
        WrappedAllocator {
            base: Allocator {
                methods,
                baseline: AtomicUsize::new(baseline),
                debug_watch: AtomicUsize::new(0),
                ref_translation_ptr: AtomicPtr::new(translations),
                content_versioning_counter: AtomicU64::new(0),
                storage_versioning_counter: AtomicU64::new(0),
                instance_versioning_counter: AtomicU64::new(0),
                is_read_only: AtomicBool::new(false),
            },
            alloc: AtomicPtr::new(alloc),
        }
    }

    /// The allocator that this wraps.
    fn wrapped(&self) -> *mut Allocator {
        self.alloc.load(Ordering::Relaxed)
    }

    /// `switch_underlying_allocator(alloc)`
    ///
    /// # Safety
    /// As for [`new`](Self::new).
    pub(crate) unsafe fn wrap(&self, alloc: *mut u8) {
        self.alloc.store(alloc.cast(), Ordering::Relaxed);
    }

    /// `update_from_underlying_allocator(writable)`
    pub(crate) fn update_from_wrapped(&self, writable: bool) {
        // SAFETY: the wrapped allocator is valid.
        let alloc = unsafe { &*self.wrapped() };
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

    pub(crate) fn is_read_only_ref(&self, r#ref: usize) -> bool {
        r#ref < self.base.baseline.load(Ordering::Relaxed)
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
        // SAFETY: the wrapped allocator is valid.
        let alloc = unsafe { &*self.wrapped() };
        self.bump_storage_version();
        self.base.baseline.store(alloc.baseline.load(Ordering::Relaxed), Ordering::Relaxed);
        let translations = alloc.ref_translation_ptr.load(Ordering::Relaxed);
        self.base.ref_translation_ptr.store(translations, Ordering::SeqCst);
    }
}

/// `MemRef WrappedAllocator::do_alloc(size_t)`: the underlying allocator's
/// `do_alloc`, `bump_storage_version()`, then the baseline (relaxed) and the
/// translation table pointer (seq_cst) copied from the underlying allocator.
///
/// Header-inline; object-store `set.o` was the first member of its archive to
/// emit it, so the `WrappedAllocator` vtable in `table/rtti.s` re-extracted
/// `set.o` once that unit was ported. Defined here instead.
///
/// # Safety
/// `this` must be constructed, and the allocator that it wraps valid.
#[export_name = "_ZN5realm16WrappedAllocator8do_allocEm"]
pub(crate) unsafe extern "C-unwind" fn wrapped_do_alloc(this: *mut WrappedAllocator, size: usize) -> MemRef {
    // SAFETY: same contract.
    unsafe {
        let alloc = (*this).wrapped();
        let result = ((*Allocator::methods(alloc)).do_alloc)(alloc.cast(), size); // Throws
        (*this).sync_with_wrapped();
        result
    }
}

/// `MemRef WrappedAllocator::do_realloc(ref_type, char*, size_t, size_t)`
///
/// # Safety
/// `this` must be constructed. The node at `addr` must be one of the allocator that it wraps, with
/// this ref and size, and is not used again.
#[export_name = "_ZN5realm16WrappedAllocator10do_reallocEmPcmm"]
pub(crate) unsafe extern "C-unwind" fn wrapped_do_realloc(
    this: *mut WrappedAllocator,
    r#ref: usize,
    addr: *mut u8,
    old_size: usize,
    new_size: usize,
) -> MemRef {
    // SAFETY: same contract.
    unsafe {
        let alloc = (*this).wrapped();
        let result = ((*Allocator::methods(alloc)).do_realloc)(alloc.cast(), r#ref, addr, old_size, new_size); // Throws
        (*this).sync_with_wrapped();
        result
    }
}

/// `void WrappedAllocator::do_free(ref_type, char*) noexcept`
///
/// # Safety
/// `this` must be constructed. The node at `addr` must be one of the allocator that it wraps, with
/// this ref, and is not used again.
#[export_name = "_ZN5realm16WrappedAllocator7do_freeEmPc"]
pub(crate) unsafe extern "C-unwind" fn wrapped_do_free(this: *mut WrappedAllocator, r#ref: usize, addr: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        let alloc = (*this).wrapped();
        ((*Allocator::methods(alloc)).do_free)(alloc.cast(), r#ref, addr)
    }
}

/// `void WrappedAllocator::verify() const`
///
/// # Safety
/// `this` must be constructed.
#[export_name = "_ZNK5realm16WrappedAllocator6verifyEv"]
pub(crate) unsafe extern "C" fn wrapped_verify(this: *const WrappedAllocator) {
    // SAFETY: same contract.
    unsafe {
        let alloc = (*this).wrapped();
        ((*Allocator::methods(alloc)).verify)(alloc.cast())
    }
}

/// `void WrappedAllocator::get_or_add_xover_mapping(RefTranslation&, size_t, size_t, size_t)`
///
/// # Safety
/// `this` must be constructed. The rest is as for the function of the allocator that it wraps.
#[export_name = "_ZN5realm16WrappedAllocator24get_or_add_xover_mappingERNS_9Allocator14RefTranslationEmmm"]
pub(crate) unsafe extern "C-unwind" fn wrapped_get_or_add_xover_mapping(
    this: *const WrappedAllocator,
    txl: *mut RefTranslation,
    index: usize,
    offset: usize,
    size: usize,
) {
    // SAFETY: same contract.
    unsafe {
        let alloc = (*this).wrapped();
        ((*Allocator::methods(alloc)).get_or_add_xover_mapping)(alloc.cast(), txl, index, offset, size) // Throws
    }
}

/// `WrappedAllocator::~WrappedAllocator()`: nothing to do.
#[export_name = "_ZN5realm16WrappedAllocatorD1Ev"]
pub(crate) extern "C" fn wrapped_d1(_this: *mut WrappedAllocator) {}
#[export_name = "_ZN5realm16WrappedAllocatorD2Ev"]
pub(crate) extern "C" fn wrapped_d2(_this: *mut WrappedAllocator) {}

/// The deleting destructor.
///
/// # Safety
/// `this` must be from `operator new`, and is not used again.
#[export_name = "_ZN5realm16WrappedAllocatorD0Ev"]
pub(crate) unsafe extern "C" fn wrapped_d0(this: *mut WrappedAllocator) {
    // SAFETY: same contract.
    unsafe { operator_delete(this.cast(), size_of::<WrappedAllocator>()) }
}

/// `char* WrappedAllocator::do_translate(ref_type) const noexcept`
///
/// # Safety
/// `this` must be constructed, and `ref` a valid ref in the allocator that it wraps.
#[export_name = "_ZNK5realm16WrappedAllocator12do_translateEm"]
pub(crate) unsafe extern "C-unwind" fn wrapped_do_translate(this: *const WrappedAllocator, r#ref: usize) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { translate((*this).wrapped().cast(), r#ref) } // Throws
}
