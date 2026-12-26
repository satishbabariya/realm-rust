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

use crate::abi::array::{get_size_from_header, MemRef, HEADER_SIZE};
use crate::abi::layout as L;
use core::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering};

extern "C-unwind" {
    #[link_name = "_ZN5realm4util26do_encryption_read_barrierEPKvmPNS0_20EncryptedFileMappingEb"]
    fn do_encryption_read_barrier(addr: *const u8, size: usize, mapping: *mut u8, to_modify: bool);
}
extern "C" {
    #[link_name = "_ZTISt9bad_alloc"]
    static TYPEINFO_BAD_ALLOC: u8;
    #[link_name = "_ZTVSt9bad_alloc"]
    static VTABLE_BAD_ALLOC: [*const u8; 0];
    #[link_name = "_ZNSt9bad_allocD1Ev"]
    fn bad_alloc_dtor(this: *mut u8);
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    fn malloc(size: usize) -> *mut u8;
    fn realloc(p: *mut u8, size: usize) -> *mut u8;
    fn free(p: *mut u8);
}

/// libc `free`, for callers outside this module.
pub(crate) unsafe fn c_free(p: *mut u8) {
    free(p)
}

/// `throw std::bad_alloc();`
#[cold]
unsafe fn throw_bad_alloc() -> ! {
    let pe = crate::cxx::PendingException::new(8);
    let e = pe.ptr();
    *(e as *mut *const u8) = (&raw const VTABLE_BAD_ALLOC).cast::<u8>().wrapping_add(16);
    pe.throw(&raw const TYPEINFO_BAD_ALLOC, bad_alloc_dtor)
}

/// `util::encryption_read_barrier(addr, size, mapping)` (inline): only an
/// encrypted mapping needs the out-of-line call.
#[inline]
unsafe fn encryption_read_barrier(addr: *const u8, size: usize, mapping: *mut u8) {
    if !mapping.is_null() {
        do_encryption_read_barrier(addr, size, mapping, false);
    }
}

/// `NodeHeader::get_byte_size_from_header(const char*)`
#[inline]
pub(crate) unsafe fn get_byte_size_from_header(h: *const u8) -> usize {
    let size = get_size_from_header(h);
    let b4 = *h.add(4) as i32;
    let width = (1usize << (b4 & 0x7)) >> 1;
    let wtype = (b4 & 0x18) >> 3;
    crate::node::calc_byte_size(wtype, size, width)
}

// --- DefaultAllocator ------------------------------------------------------

// `DefaultAllocator()` sets `m_baseline = 0`; every other member keeps the
// `Allocator` default (all zero).
#[repr(C)]
struct DefaultAllocator {
    vptr: rtti::Slot,
    m_baseline: AtomicUsize,
    m_debug_watch: AtomicUsize,
    m_ref_translation_ptr: AtomicUsize,
    m_content_versioning_counter: AtomicU64,
    m_storage_versioning_counter: AtomicU64,
    m_instance_versioning_counter: AtomicU64,
    // `bool m_is_read_only` and the tail padding.
    m_is_read_only: AtomicU64,
}

const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<DefaultAllocator>() == L::Allocator_SIZE);
    assert!(offset_of!(DefaultAllocator, m_baseline) == L::Allocator_m_baseline);
    assert!(offset_of!(DefaultAllocator, m_ref_translation_ptr) == L::Allocator_m_ref_translation_ptr);
    assert!(offset_of!(DefaultAllocator, m_content_versioning_counter) == L::Allocator_m_content_versioning_counter);
    assert!(offset_of!(DefaultAllocator, m_storage_versioning_counter) == L::Allocator_m_storage_versioning_counter);
    assert!(offset_of!(DefaultAllocator, m_instance_versioning_counter) == L::Allocator_m_instance_versioning_counter);
    assert!(offset_of!(DefaultAllocator, m_is_read_only) == L::Allocator_m_is_read_only);
};

static DEFAULT_ALLOC: DefaultAllocator = DefaultAllocator {
    vptr: rtti::Slot(rtti::DEFAULT_ALLOCATOR_VTABLE.as_ptr().wrapping_add(2).cast()),
    m_baseline: AtomicUsize::new(0),
    m_debug_watch: AtomicUsize::new(0),
    m_ref_translation_ptr: AtomicUsize::new(0),
    m_content_versioning_counter: AtomicU64::new(0),
    m_storage_versioning_counter: AtomicU64::new(0),
    m_instance_versioning_counter: AtomicU64::new(0),
    m_is_read_only: AtomicU64::new(0),
};

/// `MemRef DefaultAllocator::do_alloc(size_t)`
unsafe extern "C-unwind" fn default_do_alloc(_this: *mut u8, size: usize) -> MemRef {
    let addr = malloc(size);
    if addr.is_null() {
        throw_bad_alloc();
    }
    MemRef { addr, r#ref: addr as usize }
}

/// `MemRef DefaultAllocator::do_realloc(ref_type, char*, size_t, size_t)`
unsafe extern "C-unwind" fn default_do_realloc(
    _this: *mut u8,
    _ref: usize,
    addr: *mut u8,
    _old_size: usize,
    new_size: usize,
) -> MemRef {
    let new_addr = realloc(addr, new_size);
    if new_addr.is_null() {
        throw_bad_alloc();
    }
    MemRef { addr: new_addr, r#ref: new_addr as usize }
}

/// `void DefaultAllocator::do_free(ref_type, char*)`
unsafe extern "C" fn default_do_free(_this: *mut u8, _ref: usize, addr: *mut u8) {
    free(addr);
}

/// `char* DefaultAllocator::do_translate(ref_type) const noexcept`
extern "C" fn default_do_translate(_this: *const u8, r#ref: usize) -> *mut u8 {
    r#ref as *mut u8
}

/// `void DefaultAllocator::verify() const`
extern "C" fn default_verify(_this: *const u8) {}

/// `void DefaultAllocator::get_or_add_xover_mapping(RefTranslation&, size_t, size_t, size_t)`:
/// `REALM_ASSERT(false)`, compiled out in this build.
extern "C" fn default_get_or_add_xover_mapping(_this: *mut u8, _txl: *mut u8, _i: usize, _o: usize, _s: usize) {}

/// `DefaultAllocator::~DefaultAllocator()` D1 (trivial) and D0.
extern "C" fn default_d1(_this: *mut u8) {}
unsafe extern "C" fn default_d0(this: *mut u8) {
    operator_delete(this, L::Allocator_SIZE);
}

/// `static Allocator& Allocator::get_default() noexcept`
#[export_name = "_ZN5realm9Allocator11get_defaultEv"]
pub extern "C" fn get_default() -> *const u8 {
    (&raw const DEFAULT_ALLOC).cast()
}

// --- translate_less_critical ----------------------------------------------

/// `char* Allocator::translate_less_critical(RefTranslation*, ref_type) const noexcept`
#[export_name = "_ZNK5realm9Allocator23translate_less_criticalEPNS0_14RefTranslationEm"]
pub unsafe extern "C-unwind" fn translate_less_critical(this: *const u8, ref_translation_ptr: *mut u8, r#ref: usize) -> *mut u8 {
    let idx = r#ref >> L::Allocator_section_shift;
    let txl = ref_translation_ptr.add(idx * L::RefTranslation_SIZE);
    let offset = r#ref - (idx << L::Allocator_section_shift);
    let mapping_addr = *(txl.add(L::RefTranslation_mapping_addr) as *const *mut u8);
    let encrypted_mapping = *(txl.add(L::RefTranslation_encrypted_mapping) as *const *mut u8);
    let addr = mapping_addr.add(offset);
    encryption_read_barrier(addr, HEADER_SIZE, encrypted_mapping);
    let size = get_byte_size_from_header(addr);
    let crosses_mapping = offset + size > (1usize << L::Allocator_section_shift);

    // Move the limit on use of the existing primary mapping. Another thread may
    // move it concurrently; only ever raise it.
    let lowest = &*(txl.add(L::RefTranslation_lowest_possible_xover_offset) as *const AtomicUsize);
    let mut lowest_possible_xover_offset = lowest.load(Ordering::Relaxed);
    let new_lowest_possible_xover_offset = offset + if crosses_mapping { 0 } else { size };
    while new_lowest_possible_xover_offset > lowest_possible_xover_offset {
        match lowest.compare_exchange_weak(
            lowest_possible_xover_offset,
            new_lowest_possible_xover_offset,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(current) => lowest_possible_xover_offset = current,
        }
    }
    if !crosses_mapping {
        // Array fits inside the primary mapping.
        encryption_read_barrier(addr, size, encrypted_mapping);
        return addr;
    }

    // A cross-over mapping is needed: use the established one, or establish it
    // (the virtual call synchronizes on a mutex inside the slab allocator).
    let xover = &*(txl.add(L::RefTranslation_xover_mapping_addr) as *const AtomicPtr<u8>);
    let mut xover_mapping_addr = xover.load(Ordering::Acquire);
    if xover_mapping_addr.is_null() {
        let vptr = *(this as *const *const u8);
        let f: unsafe extern "C-unwind" fn(*const u8, *mut u8, usize, usize, usize) =
            core::mem::transmute(*(vptr.add(L::Allocator_get_or_add_xover_mapping_VSLOT) as *const *const u8));
        f(this, txl, idx, offset, size);
        xover_mapping_addr = xover.load(Ordering::Relaxed);
    }
    let xover_base = *(txl.add(L::RefTranslation_xover_mapping_base) as *const usize);
    let xover_encrypted = *(txl.add(L::RefTranslation_xover_encrypted_mapping) as *const *mut u8);
    let addr = xover_mapping_addr.add(offset - xover_base);
    encryption_read_barrier(addr, size, xover_encrypted);
    addr
}

mod rtti {
    use crate::abi::layout as L;

    #[repr(transparent)]
    pub struct Slot(pub *const u8);
    unsafe impl Sync for Slot {}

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

    macro_rules! f {
        ($e:expr) => {
            Slot($e as *const u8)
        };
    }

    static TS_DEFAULT_ALLOCATOR: [u8; 35] = *b"N12_GLOBAL__N_116DefaultAllocatorE\0";
    static TI_DEFAULT_ALLOCATOR: [Slot; 3] = [
        Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_DEFAULT_ALLOCATOR.as_ptr()),
        Slot(TI_ALLOCATOR.as_ptr().cast()),
    ];

    // Address point is index 2; slot byte offsets are checked against the probe.
    const AP: usize = 2;
    const _: () = {
        assert!(L::Allocator_verify_VSLOT == 16);
        assert!(L::Allocator_do_alloc_VSLOT == 24);
        assert!(L::Allocator_do_realloc_VSLOT == 32);
        assert!(L::Allocator_do_free_VSLOT == 40);
        assert!(L::Allocator_do_translate_VSLOT == 48);
        assert!(L::Allocator_get_or_add_xover_mapping_VSLOT == 56);
        assert!(AP == 2);
    };
    pub static DEFAULT_ALLOCATOR_VTABLE: [Slot; 10] = [
        Slot(core::ptr::null()),
        Slot(TI_DEFAULT_ALLOCATOR.as_ptr().cast()),
        f!(super::default_d1),
        f!(super::default_d0),
        f!(super::default_verify),
        f!(super::default_do_alloc),
        f!(super::default_do_realloc),
        f!(super::default_do_free),
        f!(super::default_do_translate),
        f!(super::default_get_or_add_xover_mapping),
    ];
}

// --- translate (header inline; query.o was its last out-of-line emitter) ----

extern "C-unwind" {
    #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
    fn util_terminate(msg: *const u8, file: *const u8, line: i64, list: *mut [usize; 2]) -> !;
}
static ALLOC_HPP: &[u8] = concat!(env!("REALM_UPSTREAM_SRC"), "/alloc.hpp\0").as_bytes();
const REF_TRANSLATION_COOKIE: u64 = 0x12_3456_7890;

/// `util::Printable` (24 bytes).
#[repr(C)]
struct Printable {
    kind: i32,
    _pad: u32,
    value: u64,
    _b: u64,
}
const _: () = assert!(core::mem::size_of::<Printable>() == L::Printable_SIZE && L::Printable_m_uint == 8);

/// `REALM_TERMINATE` at alloc.hpp:565 (`translate_critical`'s bad cookie).
#[cold]
unsafe fn bad_translation_entry(cookie: u64, r#ref: usize, idx: usize) -> ! {
    let p = |kind: i32, value: u64| Printable { kind, _pad: 0, value, _b: 0 };
    let args = [
        p(L::Printable_Type_Uint, cookie),
        p(L::Printable_Type_Int, REF_TRANSLATION_COOKIE),
        p(L::Printable_Type_Uint, r#ref as u64),
        p(L::Printable_Type_Uint, idx as u64),
    ];
    let mut list = [args.as_ptr() as usize, args.len()];
    util_terminate(c"Invalid ref translation entry".as_ptr().cast(), ALLOC_HPP.as_ptr(), 565, &mut list)
}

/// `char* Allocator::translate(ref_type) const noexcept`: `translate_critical`
/// through `m_ref_translation_ptr`, else the virtual `do_translate`.
#[export_name = "_ZNK5realm9Allocator9translateEm"]
pub unsafe extern "C-unwind" fn translate(this: *const u8, r#ref: usize) -> *mut u8 {
    let ptr = (*(this.add(L::Allocator_m_ref_translation_ptr) as *const AtomicPtr<u8>)).load(Ordering::Acquire);
    if ptr.is_null() {
        let vptr = *(this as *const *const u8);
        let f: unsafe extern "C-unwind" fn(*const u8, usize) -> *mut u8 =
            core::mem::transmute(*(vptr.add(L::Allocator_do_translate_VSLOT) as *const *const u8));
        return f(this, r#ref);
    }
    let idx = r#ref >> L::Allocator_section_shift;
    let txl = ptr.add(idx * L::RefTranslation_SIZE);
    let cookie = *(txl.add(L::RefTranslation_cookie) as *const u64);
    if cookie != REF_TRANSLATION_COOKIE {
        bad_translation_entry(cookie, r#ref, idx);
    }
    let offset = r#ref - (idx << L::Allocator_section_shift);
    let lowest = (*(txl.add(L::RefTranslation_lowest_possible_xover_offset) as *const AtomicUsize)).load(Ordering::Relaxed);
    if offset < lowest {
        let addr = (*(txl.add(L::RefTranslation_mapping_addr) as *const *mut u8)).add(offset);
        let mapping = txl.add(L::RefTranslation_encrypted_mapping) as *const *mut u8;
        encryption_read_barrier(addr, HEADER_SIZE, *mapping);
        let size = get_byte_size_from_header(addr);
        encryption_read_barrier(addr, size, *mapping);
        return addr;
    }
    translate_less_critical(this, ptr, r#ref)
}

/// `MemRef WrappedAllocator::do_alloc(size_t)`: the underlying allocator's
/// `do_alloc`, `bump_storage_version()`, then the baseline (relaxed) and the
/// translation table pointer (seq_cst) copied from the underlying allocator.
///
/// Header-inline; object-store `set.o` was the first member of its archive to
/// emit it, so the `WrappedAllocator` vtable in `table/rtti.s` re-extracted
/// `set.o` once that unit was ported. Defined here instead.
#[export_name = "_ZN5realm16WrappedAllocator8do_allocEm"]
pub unsafe extern "C-unwind" fn wrapped_do_alloc(this: *mut u8, size: usize) -> MemRef {
    let a = *(this.add(L::WrappedAllocator_m_alloc) as *const *mut u8);
    let vt = *(a as *const *const usize);
    let f: unsafe extern "C-unwind" fn(*mut u8, usize) -> MemRef =
        core::mem::transmute(*vt.add(L::Allocator_do_alloc_VSLOT / 8));
    let result = f(a, size);
    (*(this.add(L::Allocator_m_storage_versioning_counter) as *const AtomicU64)).fetch_add(1, Ordering::SeqCst);
    let a = *(this.add(L::WrappedAllocator_m_alloc) as *const *const u8);
    let baseline = (*(a.add(L::Allocator_m_baseline) as *const AtomicUsize)).load(Ordering::Relaxed);
    (*(this.add(L::Allocator_m_baseline) as *const AtomicUsize)).store(baseline, Ordering::Relaxed);
    let a = *(this.add(L::WrappedAllocator_m_alloc) as *const *const u8);
    let rt = (*(a.add(L::Allocator_m_ref_translation_ptr) as *const AtomicUsize)).load(Ordering::Relaxed);
    (*(this.add(L::Allocator_m_ref_translation_ptr) as *const AtomicUsize)).store(rt, Ordering::SeqCst);
    result
}

/// `char* WrappedAllocator::do_translate(ref_type) const noexcept`
#[export_name = "_ZNK5realm16WrappedAllocator12do_translateEm"]
pub unsafe extern "C-unwind" fn wrapped_do_translate(this: *const u8, r#ref: usize) -> *mut u8 {
    translate(*(this.add(L::WrappedAllocator_m_alloc) as *const *const u8), r#ref)
}
