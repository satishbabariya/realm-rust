//! Port of `realm/alloc_slab.cpp`: the slab allocator (`SlabAlloc`) that
//! hands out every mutable array node of a write transaction, tracks the free
//! space of the read-only (file) part, attaches the allocator to a file, a
//! user buffer or an in-memory buffer, and maintains the memory mappings and
//! the ref translation tables that `Allocator::translate` reads.
//!
//! The ref of every node allocated in a write transaction is decided here
//! (`do_alloc` / `do_free` / `grow_slab`), and GroupWriter later reads the
//! read-only free list (`m_free_read_only`), so both reach the `.realm` file.
//! The free-block index (`std::map<int, FreeBlock*>`), the read-only free list
//! (`std::map<ref_type, size_t>`) and the member vectors are kept in
//! libstdc++'s exact representation and grown by libstdc++'s rules, and every
//! `new` / `delete` happens in the C++'s order, because the oracle's heap
//! history reaches the file (JOURNAL, "oracle heap leak").
//!
//! `SlabAlloc` objects are members of `DB` and `Group`, constructed by their
//! constructors and read through header-inline accessors (`get_baseline`,
//! `is_free_space_clean`, `get_file_size`, ...), so every member sits at the
//! offset the layout probe measured.
//!
//! Release build: `REALM_ASSERT[_EX]` / `REALM_ASSERT_DEBUG` are compiled
//! out; `REALM_ASSERT_RELEASE_EX` calls `util::terminate_with_info` with the
//! C++'s stringified condition. `REALM_DEBUG` is off, so `verify`,
//! `verify_old_translations` and the leak check in the destructor are empty.
//! `RaceDetector` / `CriticalSection` are live (a busy section throws
//! `std::runtime_error`). Allocations are not zero-filled
//! (`REALM_ENABLE_ALLOC_SET_ZERO` is 0).

use crate::file::{File, MapBase};
use crate::types::Printable;
use crate::abi::array::{stack_array, MemRef};
use crate::abi::layout as L;
use crate::cxx::{noexcept, operator_new, operator_new_array, PendingException, StdStringObj};
use crate::file_mapper::printable_str;
use crate::unicode::std_string_dispose;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use crate::to_string::format as util_format;

pub use crate::abi::vtable::Slot;

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
    #[link_name = "_ZdaPvm"]
    fn operator_delete_array_sized(p: *mut u8, n: usize);
    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn rb_insert_and_rebalance(left: bool, z: *mut u8, p: *mut u8, header: *mut u8);
    #[link_name = "_ZSt28_Rb_tree_rebalance_for_erasePSt18_Rb_tree_node_baseRS_"]
    fn rb_rebalance_for_erase(z: *mut u8, header: *mut u8) -> *mut u8;
    #[link_name = "_ZSt18_Rb_tree_incrementPSt18_Rb_tree_node_base"]
    fn rb_increment(n: *mut u8) -> *mut u8;
    #[link_name = "_ZSt18_Rb_tree_decrementPSt18_Rb_tree_node_base"]
    fn rb_decrement(n: *mut u8) -> *mut u8;

    fn pthread_mutex_lock(m: *mut u8) -> i32;
    fn pthread_mutex_unlock(m: *mut u8) -> i32;
    fn strlen(s: *const u8) -> usize;
    fn snprintf(buf: *mut u8, n: usize, fmt: *const u8, ...) -> i32;

    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN10__cxxabiv121__vmi_class_type_infoE"]
    static VMI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTISt9exception"]
    static STD_EXCEPTION_TI: u8;
    #[link_name = "_ZTIN5realm9AllocatorE"]
    static ALLOCATOR_TI: u8;
    #[link_name = "_ZNSt9exceptionD2Ev"]
    fn std_exception_d2(this: *mut u8);
    #[link_name = "_ZTISt13runtime_error"]
    static STD_RUNTIME_ERROR_TI: u8;
    #[link_name = "_ZTISt9bad_alloc"]
    static STD_BAD_ALLOC_TI: u8;
    #[link_name = "_ZTVSt9bad_alloc"]
    static STD_BAD_ALLOC_VTABLE: [*const u8; 0];
    #[link_name = "_ZNSt9bad_allocD1Ev"]
    fn std_bad_alloc_d1(this: *mut u8);
}

extern "C-unwind" {
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
    #[link_name = "_ZSt20__throw_system_errori"]
    fn throw_system_error(err: i32) -> !;
    #[link_name = "_ZNSt13runtime_errorD1Ev"]
    fn std_runtime_error_d1(this: *mut u8);
    #[link_name = "_ZNSt13runtime_errorC1EPKc"]
    fn std_runtime_error_c1(this: *mut u8, what: *const u8);
}

use crate::file::{
    file_close_export as file_close, file_sync, file_write, get_encryption as file_get_encryption,
    get_path as file_get_path, get_size as file_get_size, mapbase_c1, mapbase_d1, mapbase_map,
    mapbase_move_assign_export as mapbase_move_assign, mapbase_move_c1, mapbase_sync, mapbase_try_extend_to_export,
    mapbase_try_reserve, open_internal as file_open_internal, prealloc as file_prealloc, resize as file_resize,
    set_encryption_key as file_set_encryption_key,
};
use crate::file_mapper::{do_encryption_read_barrier, do_encryption_write_barrier, round_up_to_page_size};

const ALLOC_SLAB_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/alloc_slab.cpp\0");

#[inline]
unsafe fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.add(off) as *mut T
}

// ---- layout ----

const SECTION_SHIFT: u32 = L::Allocator_section_shift as u32;
const SECTION_SIZE: usize = 1 << SECTION_SHIFT;
const BB: usize = L::SlabAlloc_BetweenBlocks_SIZE;
const FB: usize = L::SlabAlloc_FreeBlock_SIZE;
const MINIMAL_ALLOC: usize = L::SlabAlloc_minimal_alloc;
const MAXIMAL_ALLOC: usize = L::SlabAlloc_maximal_alloc;
const RT: usize = L::RefTranslation_SIZE;
const MAPPING: usize = L::MapBase_SIZE;
const HEADER: usize = L::SlabAlloc_Header_SIZE;
const FOOTER: usize = L::SlabAlloc_StreamingFooter_SIZE;
const FOOTER_MAGIC_COOKIE: u64 = L::SlabAlloc_footer_magic_cookie;
const REF_TRANSLATION_COOKIE: u64 = 0x1234567890;

/// `RaceDetector changes` sits between the free-block map and `m_mappings`.
const SA_CHANGES: usize = L::SlabAlloc_m_block_map + L::StdMap_SIZE;

const _: () = assert!(
    BB == 8
        && FB == 24
        && L::SlabAlloc_SIZE == 480
        && SA_CHANGES + 8 == L::SlabAlloc_m_mappings
        && L::SlabAlloc_MapEntry_SIZE == 2 * MAPPING + 8
        && L::SlabAlloc_MapEntry_xover_mapping == MAPPING + 8
        && L::SlabAlloc_OldMapping_SIZE == MAPPING + 8
        && L::SlabAlloc_OldMapping_mapping == 8
        && L::SlabAlloc_OldRefTranslation_SIZE == 24
        && L::SlabAlloc_Slab_SIZE == 24
        && L::SlabAlloc_MemBuffer_SIZE == 24
        && L::RbNodeIntPtr_SIZE == 48
        && L::RbNodePairSizeT_SIZE == 48
        && HEADER == 24
        && FOOTER == 16
        && RT == 56
        && L::FileMapChar_SIZE == MAPPING
        && L::SlabAlloc_Config_SIZE == 16
        && L::InvalidDatabase_SIZE == L::FileAccessError_SIZE
);

// Allocator members.
unsafe fn baseline(this: *const u8) -> &'static AtomicUsize {
    &*fld::<AtomicUsize>(this, L::Allocator_m_baseline)
}
unsafe fn ref_translation_ptr(this: *const u8) -> &'static AtomicPtr<u8> {
    &*fld::<AtomicPtr<u8>>(this, L::Allocator_m_ref_translation_ptr)
}
unsafe fn set_read_only(this: *mut u8, ro: bool) {
    *fld::<bool>(this, L::Allocator_m_is_read_only) = ro;
}

macro_rules! sa_field {
    ($name:ident, $t:ty, $off:expr) => {
        #[inline]
        unsafe fn $name(this: *const u8) -> *mut $t {
            fld::<$t>(this, $off)
        }
    };
}
sa_field!(m_cfg, u8, L::SlabAlloc_m_cfg);
sa_field!(m_block_map, u8, L::SlabAlloc_m_block_map);
sa_field!(m_mappings, u8, L::SlabAlloc_m_mappings);
sa_field!(m_translation_table_size, usize, L::SlabAlloc_m_translation_table_size);
sa_field!(m_mapping_version, AtomicU64, L::SlabAlloc_m_mapping_version);
sa_field!(m_youngest_live_version, u64, L::SlabAlloc_m_youngest_live_version);
sa_field!(m_mapping_mutex, u8, L::SlabAlloc_m_mapping_mutex);
sa_field!(m_file, u8, L::SlabAlloc_m_file);
sa_field!(m_old_mappings, u8, L::SlabAlloc_m_old_mappings);
sa_field!(m_old_translations, u8, L::SlabAlloc_m_old_translations);
sa_field!(m_data, *mut u8, L::SlabAlloc_m_data);
sa_field!(m_initial_section_size, usize, L::SlabAlloc_m_initial_section_size);
sa_field!(m_attach_mode, i32, L::SlabAlloc_m_attach_mode);
sa_field!(m_free_space_state, i32, L::SlabAlloc_m_free_space_state);
sa_field!(m_slabs, u8, L::SlabAlloc_m_slabs);
sa_field!(m_virtual_file_buffer, u8, L::SlabAlloc_m_virtual_file_buffer);
sa_field!(m_free_read_only, u8, L::SlabAlloc_m_free_read_only);
sa_field!(m_write_observer, *mut u8, L::SlabAlloc_m_write_observer);
sa_field!(m_commit_size, usize, L::SlabAlloc_m_commit_size);
sa_field!(m_virtual_file_size, usize, L::SlabAlloc_m_virtual_file_size);

const ATTACH_NONE: i32 = L::SlabAlloc_attach_None;
const ATTACH_OWNED_BUFFER: i32 = L::SlabAlloc_attach_OwnedBuffer;
const ATTACH_USERS_BUFFER: i32 = L::SlabAlloc_attach_UsersBuffer;
const ATTACH_SHARED_FILE: i32 = L::SlabAlloc_attach_SharedFile;
const ATTACH_UNSHARED_FILE: i32 = L::SlabAlloc_attach_UnsharedFile;
const ATTACH_HEAP: i32 = L::SlabAlloc_attach_Heap;
const FREE_SPACE_CLEAN: i32 = L::SlabAlloc_free_space_Clean;
const FREE_SPACE_DIRTY: i32 = L::SlabAlloc_free_space_Dirty;
const FREE_SPACE_INVALID: i32 = L::SlabAlloc_free_space_Invalid;

// Config members (a `SlabAlloc::Config&` from the caller, or `m_cfg`).
unsafe fn cfg_flag(cfg: *const u8, off: usize) -> bool {
    *cfg.add(off) != 0
}
unsafe fn cfg_key(cfg: *const u8) -> *const u8 {
    *fld::<*const u8>(cfg, L::SlabAlloc_Config_encryption_key)
}

#[inline]
unsafe fn is_attached(this: *const u8) -> bool {
    *m_attach_mode(this) != ATTACH_NONE
}
#[inline]
unsafe fn is_in_memory(this: *const u8) -> bool {
    *m_attach_mode(this) == ATTACH_HEAP
}

// Allocator / SlabAlloc section arithmetic (all inline in the headers).
#[inline]
fn get_section_index(pos: usize) -> usize {
    pos >> SECTION_SHIFT
}
#[inline]
fn get_section_base(index: usize) -> usize {
    index << SECTION_SHIFT
}
#[inline]
fn get_upper_section_boundary(start_pos: usize) -> usize {
    get_section_base(1 + get_section_index(start_pos))
}
#[inline]
fn matches_section_boundary(pos: usize) -> bool {
    pos == get_section_base(get_section_index(pos))
}
#[inline]
fn align_size_to_section_boundary(size: usize) -> usize {
    if matches_section_boundary(size) {
        size
    } else {
        get_upper_section_boundary(size)
    }
}

// ---- REALM_ASSERT_RELEASE_EX / REALM_UNREACHABLE ----

fn p_uint(v: u64) -> Printable {
    Printable::uint(v)
}

/// `REALM_ASSERT_RELEASE_EX(cond, values..., get_file_path_for_assertions())`
/// failure: the path is fetched (a `std::string` temporary) and
/// `terminate_with_info` is called with the C++'s strings.
#[cold]
unsafe fn assert_release_ex_failed(this: *const u8, msg: &[u8], line: i64, names: &[u8], values: &[u64]) -> ! {
    let mut path = StdStringObj::new();
    file_get_path(path.ptr().cast(), File::from_ptr(m_file(this)));
    path.constructed(std_string_dispose);
    let mut list = [Printable::EMPTY; 6];
    for (i, v) in values.iter().enumerate() {
        list[i] = p_uint(*v);
    }
    list[values.len()] = printable_str(crate::serializer::s_bytes(path.ptr()));
    let mut il = [list.as_ptr() as usize, values.len() + 1];
    crate::terminate::terminate_with_info(msg.as_ptr(), ALLOC_SLAB_CPP.as_ptr(), line, names.as_ptr(), &mut il)
}

#[cold]
unsafe fn unreachable_code(line: i64) -> ! {
    let mut empty = [0usize; 2];
    crate::terminate::terminate(b"Unreachable code\0".as_ptr(), ALLOC_SLAB_CPP.as_ptr(), line, &mut empty)
}

// ---- RaceDetector / CriticalSection ----

/// `CriticalSection cs(changes)`: `enter()` on construction (throws
/// `std::runtime_error` if the section is busy), `leave()` on destruction,
/// also while an exception unwinds.
struct CriticalSection(*const AtomicBool);
impl CriticalSection {
    unsafe fn enter(this: *const u8) -> Self {
        let busy = &*fld::<AtomicBool>(this, SA_CHANGES);
        if busy.swap(true, Ordering::AcqRel) {
            throw_race_detected();
        }
        CriticalSection(busy)
    }
}
impl Drop for CriticalSection {
    fn drop(&mut self) {
        unsafe { (*self.0).store(false, Ordering::Release) }
    }
}

unsafe extern "C" fn d_runtime_error(p: *mut u8) {
    std_runtime_error_d1(p)
}

#[cold]
unsafe fn throw_race_detected() -> ! {
    let ex = PendingException::new(16);
    std_runtime_error_c1(ex.ptr(), b"Race detected - critical section busy on entry\0".as_ptr());
    ex.throw(&raw const STD_RUNTIME_ERROR_TI, d_runtime_error)
}

// ---- std::lock_guard<std::mutex> ----

struct MutexGuard(*mut u8);
impl MutexGuard {
    unsafe fn lock(m: *mut u8) -> Self {
        let r = pthread_mutex_lock(m);
        if r != 0 {
            throw_system_error(r);
        }
        MutexGuard(m)
    }
}
impl Drop for MutexGuard {
    fn drop(&mut self) {
        unsafe {
            pthread_mutex_unlock(self.0);
        }
    }
}

// ---- exceptions ----
//
// `InvalidFreeSpace` (anonymous namespace, private base `std::exception`):
// local vtable and typeinfo, as in the oracle object.

static TS_INVALID_FREE_SPACE: [u8; 36] = *b"*N12_GLOBAL__N_116InvalidFreeSpaceE\0";

#[repr(C)]
struct VmiTypeInfo1 {
    vptr: *const u8,
    name: *const u8,
    flags: u32,
    base_count: u32,
    base: *const u8,
    offset_flags: isize,
}
unsafe impl Sync for VmiTypeInfo1 {}

static TI_INVALID_FREE_SPACE: VmiTypeInfo1 = VmiTypeInfo1 {
    vptr: (&raw const VMI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16),
    name: TS_INVALID_FREE_SPACE.as_ptr(),
    flags: 0,
    base_count: 1,
    base: &raw const STD_EXCEPTION_TI,
    offset_flags: 0,
};

static VTABLE_INVALID_FREE_SPACE: [Slot; 5] = [
    Slot(ptr::null()),
    Slot((&raw const TI_INVALID_FREE_SPACE).cast()),
    Slot(invalid_free_space_d1 as *const u8),
    Slot(invalid_free_space_d0 as *const u8),
    Slot(invalid_free_space_what as *const u8),
];

unsafe extern "C" fn invalid_free_space_d1(this: *mut u8) {
    std_exception_d2(this)
}
unsafe extern "C" fn invalid_free_space_d0(this: *mut u8) {
    std_exception_d2(this);
    operator_delete(this, 8);
}
unsafe extern "C" fn invalid_free_space_what(_this: *const u8) -> *const u8 {
    b"Free space tracking was lost due to out-of-memory. The Realm file must be closed and reopened before \
further writes can be performed.\0"
        .as_ptr()
}

#[cold]
unsafe fn throw_invalid_free_space() -> ! {
    let ex = PendingException::new(8);
    *(ex.ptr() as *mut *const u8) = VTABLE_INVALID_FREE_SPACE.as_ptr().add(2).cast();
    ex.throw((&raw const TI_INVALID_FREE_SPACE).cast(), invalid_free_space_d1)
}

// `SlabAlloc::Retry`: an empty struct thrown by value.
#[export_name = "_ZTSN5realm9SlabAlloc5RetryE"]
pub static TS_RETRY: [u8; 25] = *b"N5realm9SlabAlloc5RetryE\0";
#[export_name = "_ZTIN5realm9SlabAlloc5RetryE"]
pub static TI_RETRY: [Slot; 2] = [
    Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_RETRY.as_ptr()),
];

#[cold]
unsafe fn throw_retry() -> ! {
    // The C++ passes no destructor; Retry's is trivial.
    unsafe extern "C" fn d(_p: *mut u8) {}
    let ex = PendingException::new(1);
    ex.throw(TI_RETRY.as_ptr().cast(), d)
}

/// `throw std::bad_alloc()`.
#[cold]
unsafe fn throw_bad_alloc() -> ! {
    unsafe extern "C" fn d(p: *mut u8) {
        std_bad_alloc_d1(p)
    }
    let ex = PendingException::new(8);
    *(ex.ptr() as *mut *const u8) = (&raw const STD_BAD_ALLOC_VTABLE).cast::<u8>().add(16);
    ex.throw(&raw const STD_BAD_ALLOC_TI, d)
}

/// `throw MaximumFileSizeExceeded("AllocSlab slab ref_end size overflow: " +
/// to_string(ref) + " + " + to_string(new_size))`. Not reachable with a
/// 64-bit `size_t`; the message is built in a stack buffer.
#[cold]
unsafe fn throw_slab_size_overflow(r#ref: usize, new_size: usize) -> ! {
    let mut buf = [0u8; 96];
    let prefix = b"AllocSlab slab ref_end size overflow: ";
    buf[..prefix.len()].copy_from_slice(prefix);
    let mut pos = crate::group_writer::put_u64(&mut buf, prefix.len(), r#ref as u64);
    buf[pos..pos + 3].copy_from_slice(b" + ");
    pos = crate::group_writer::put_u64(&mut buf, pos + 3, new_size as u64);
    let ex = PendingException::new(L::Exception_SIZE);
    crate::exceptions::runtime_error_c1(ex.ptr(), crate::error_codes::code::MaximumFileSizeExceeded, pos, buf.as_ptr());
    *(ex.ptr() as *mut *const u8) = crate::exceptions::MaximumFileSizeExceeded::VTABLE.as_ptr().add(2).cast();
    ex.throw(
        crate::exceptions::MaximumFileSizeExceeded::TI.as_ptr().cast(),
        crate::exceptions::MaximumFileSizeExceeded::d1,
    )
}

unsafe extern "C" fn d_invalid_database(p: *mut u8) {
    crate::exceptions::InvalidDatabase::d1(p)
}

/// `throw InvalidDatabase("literal", path)`: the literal becomes a
/// `std::string` temporary.
#[cold]
unsafe fn throw_invalid_database(msg: &[u8], path: *const u8) -> ! {
    throw_invalid_database_built(path, |s| crate::unicode::std_string_from_bytes(s, msg))
}

/// `throw InvalidDatabase(<string temporary built by build>, path)`: the
/// exception is allocated, the temporary built, the exception constructed and
/// the temporary destroyed before `__cxa_throw`.
#[cold]
unsafe fn throw_invalid_database_built(path: *const u8, build: impl FnOnce(*mut u8)) -> ! {
    let ex = PendingException::new(L::InvalidDatabase_SIZE);
    let mut msg = StdStringObj::new();
    build(msg.ptr());
    msg.constructed(std_string_dispose);
    crate::exceptions::invalid_database_construct(ex.ptr(), crate::serializer::s_bytes(msg.ptr()), &*path.cast());
    msg.destroy();
    ex.throw(crate::exceptions::InvalidDatabase::TI.as_ptr().cast(), d_invalid_database)
}

/// `util::format(fmt, values)` into `out` (uninitialized).
unsafe fn format_to(out: *mut u8, fmt: &core::ffi::CStr, values: &[Printable]) {
    util_format(out, fmt.as_ptr().cast(), values.as_ptr().cast(), values.len());
}

// ---- C++ `catch` frames ----
//
// GCC 13 -O2 output for (h is called inside the handler, with the caught
// exception still active):
//
//   extern "C" void realm_rs_slab_catch_validate(void (*f)(void*), void* d,
//                                                void (*h)(int, const void*, void*))
//   { try { f(d); }
//     catch (const realm::InvalidDatabase&) { throw; }
//     catch (const realm::util::DecryptionFailed& e) { h(1, &e, d); }
//     catch (const std::exception& e) { h(2, &e, d); }
//     catch (...) { h(3, nullptr, d); } }
//
//   ..._catch_file_access:       { try { f(d); } catch (const realm::FileAccessError& e) { h(1, &e, d); } }
//   ..._catch_invalid_database:  { try { f(d); } catch (const realm::InvalidDatabase&) { h(1, nullptr, d); } }
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl realm_rs_slab_catch_validate",
    ".hidden realm_rs_slab_catch_validate",
    ".type realm_rs_slab_catch_validate, @function",
    "realm_rs_slab_catch_validate:",
    ".Lrsac_FB85:",
    ".cfi_startproc",
    ".cfi_personality 0x9b,DW.ref.__gxx_personality_v0",
    ".cfi_lsda 0x1b,.Lrsac_LSDA85",
    "endbr64",
    "pushq %rbp",
    ".cfi_def_cfa_offset 16",
    ".cfi_offset 6, -16",
    "movq %rdi, %rax",
    "movq %rdx, %rbp",
    "movq %rsi, %rdi",
    "pushq %rbx",
    ".cfi_def_cfa_offset 24",
    ".cfi_offset 3, -24",
    "movq %rsi, %rbx",
    "subq $8, %rsp",
    ".cfi_def_cfa_offset 32",
    ".Lrsac_EHB0:",
    "call *%rax",
    ".Lrsac_EHE0:",
    "addq $8, %rsp",
    ".cfi_remember_state",
    ".cfi_def_cfa_offset 24",
    "popq %rbx",
    ".cfi_def_cfa_offset 16",
    "popq %rbp",
    ".cfi_def_cfa_offset 8",
    "ret",
    ".Lrsac_12:",
    ".cfi_restore_state",
    "endbr64",
    "movq %rax, %rdi",
    "cmpq $3, %rdx",
    "je .Lrsac_3",
    "jg .Lrsac_4",
    "cmpq $1, %rdx",
    "je .Lrsac_5",
    "cmpq $2, %rdx",
    "je .Lrsac_20",
    ".Lrsac_4:",
    "call __cxa_begin_catch@PLT",
    "movq %rbx, %rdx",
    "xorl %esi, %esi",
    "movl $3, %edi",
    ".Lrsac_EHB1:",
    "call *%rbp",
    ".Lrsac_EHE1:",
    "jmp .Lrsac_7",
    ".Lrsac_3:",
    "call __cxa_begin_catch@PLT",
    "movq %rbx, %rdx",
    "movl $2, %edi",
    "movq %rax, %rsi",
    ".Lrsac_EHB2:",
    "call *%rbp",
    ".Lrsac_EHE2:",
    ".Lrsac_7:",
    "popq %rax",
    ".cfi_remember_state",
    ".cfi_def_cfa_offset 24",
    "popq %rbx",
    ".cfi_def_cfa_offset 16",
    "popq %rbp",
    ".cfi_def_cfa_offset 8",
    ".Lrsac_EHB3:",
    "jmp __cxa_end_catch@PLT",
    ".Lrsac_15:",
    ".cfi_restore_state",
    "endbr64",
    "movq %rax, %rbx",
    "call __cxa_end_catch@PLT",
    "movq %rbx, %rdi",
    "call _Unwind_Resume@PLT",
    ".Lrsac_EHE3:",
    ".Lrsac_16:",
    "endbr64",
    "movq %rax, %rbx",
    "call __cxa_end_catch@PLT",
    "movq %rbx, %rdi",
    ".Lrsac_EHB4:",
    "call _Unwind_Resume@PLT",
    ".Lrsac_EHE4:",
    ".Lrsac_5:",
    "call __cxa_begin_catch@PLT",
    ".Lrsac_EHB5:",
    "call __cxa_rethrow@PLT",
    ".Lrsac_EHE5:",
    ".Lrsac_13:",
    "endbr64",
    "movq %rax, %rbx",
    "call __cxa_end_catch@PLT",
    "movq %rbx, %rdi",
    ".Lrsac_EHB6:",
    "call _Unwind_Resume@PLT",
    ".Lrsac_EHE6:",
    ".Lrsac_20:",
    "call __cxa_begin_catch@PLT",
    "movq %rbx, %rdx",
    "movl $1, %edi",
    "movq %rax, %rsi",
    ".Lrsac_EHB7:",
    "call *%rbp",
    ".Lrsac_EHE7:",
    "jmp .Lrsac_7",
    ".Lrsac_14:",
    "endbr64",
    "movq %rax, %rbx",
    "call __cxa_end_catch@PLT",
    "movq %rbx, %rdi",
    ".Lrsac_EHB8:",
    "call _Unwind_Resume@PLT",
    ".Lrsac_EHE8:",
    ".cfi_endproc",
    ".Lrsac_FE85:",
    ".section .gcc_except_table,\"a\",@progbits",
    ".align 4",
    ".Lrsac_LSDA85:",
    ".byte 0xff",
    ".byte 0x9b",
    ".uleb128 .Lrsac_LSDATT85-.Lrsac_LSDATTD85",
    ".Lrsac_LSDATTD85:",
    ".byte 0x1",
    ".uleb128 .Lrsac_LSDACSE85-.Lrsac_LSDACSB85",
    ".Lrsac_LSDACSB85:",
    ".uleb128 .Lrsac_EHB0-.Lrsac_FB85",
    ".uleb128 .Lrsac_EHE0-.Lrsac_EHB0",
    ".uleb128 .Lrsac_12-.Lrsac_FB85",
    ".uleb128 0x7",
    ".uleb128 .Lrsac_EHB1-.Lrsac_FB85",
    ".uleb128 .Lrsac_EHE1-.Lrsac_EHB1",
    ".uleb128 .Lrsac_16-.Lrsac_FB85",
    ".uleb128 0",
    ".uleb128 .Lrsac_EHB2-.Lrsac_FB85",
    ".uleb128 .Lrsac_EHE2-.Lrsac_EHB2",
    ".uleb128 .Lrsac_15-.Lrsac_FB85",
    ".uleb128 0",
    ".uleb128 .Lrsac_EHB3-.Lrsac_FB85",
    ".uleb128 .Lrsac_EHE3-.Lrsac_EHB3",
    ".uleb128 0",
    ".uleb128 0",
    ".uleb128 .Lrsac_EHB4-.Lrsac_FB85",
    ".uleb128 .Lrsac_EHE4-.Lrsac_EHB4",
    ".uleb128 0",
    ".uleb128 0",
    ".uleb128 .Lrsac_EHB5-.Lrsac_FB85",
    ".uleb128 .Lrsac_EHE5-.Lrsac_EHB5",
    ".uleb128 .Lrsac_13-.Lrsac_FB85",
    ".uleb128 0",
    ".uleb128 .Lrsac_EHB6-.Lrsac_FB85",
    ".uleb128 .Lrsac_EHE6-.Lrsac_EHB6",
    ".uleb128 0",
    ".uleb128 0",
    ".uleb128 .Lrsac_EHB7-.Lrsac_FB85",
    ".uleb128 .Lrsac_EHE7-.Lrsac_EHB7",
    ".uleb128 .Lrsac_14-.Lrsac_FB85",
    ".uleb128 0",
    ".uleb128 .Lrsac_EHB8-.Lrsac_FB85",
    ".uleb128 .Lrsac_EHE8-.Lrsac_EHB8",
    ".uleb128 0",
    ".uleb128 0",
    ".Lrsac_LSDACSE85:",
    ".byte 0x4",
    ".byte 0",
    ".byte 0x3",
    ".byte 0x7d",
    ".byte 0x2",
    ".byte 0x7d",
    ".byte 0x1",
    ".byte 0x7d",
    ".align 4",
    ".long 0",
    ".long DW.ref._ZTISt9exception-.",
    ".long DW.ref._ZTIN5realm4util16DecryptionFailedE-.",
    ".long DW.ref._ZTIN5realm15InvalidDatabaseE-.",
    ".Lrsac_LSDATT85:",
    ".text",
    ".size realm_rs_slab_catch_validate, .-realm_rs_slab_catch_validate",
    ".p2align 4",
    ".globl realm_rs_slab_catch_file_access",
    ".hidden realm_rs_slab_catch_file_access",
    ".type realm_rs_slab_catch_file_access, @function",
    "realm_rs_slab_catch_file_access:",
    ".Lrsac_FB86:",
    ".cfi_startproc",
    ".cfi_personality 0x9b,DW.ref.__gxx_personality_v0",
    ".cfi_lsda 0x1b,.Lrsac_LSDA86",
    "endbr64",
    "pushq %rbp",
    ".cfi_def_cfa_offset 16",
    ".cfi_offset 6, -16",
    "movq %rdi, %rax",
    "movq %rdx, %rbp",
    "movq %rsi, %rdi",
    "pushq %rbx",
    ".cfi_def_cfa_offset 24",
    ".cfi_offset 3, -24",
    "movq %rsi, %rbx",
    "subq $8, %rsp",
    ".cfi_def_cfa_offset 32",
    ".Lrsac_EHB9:",
    "call *%rax",
    ".Lrsac_EHE9:",
    "addq $8, %rsp",
    ".cfi_remember_state",
    ".cfi_def_cfa_offset 24",
    "popq %rbx",
    ".cfi_def_cfa_offset 16",
    "popq %rbp",
    ".cfi_def_cfa_offset 8",
    "ret",
    ".Lrsac_24:",
    ".cfi_restore_state",
    "endbr64",
    "movq %rax, %rdi",
    "subq $1, %rdx",
    "jne .Lrsac_26",
    "call __cxa_begin_catch@PLT",
    "movq %rbx, %rdx",
    "movl $1, %edi",
    "movq %rax, %rsi",
    ".Lrsac_EHB10:",
    "call *%rbp",
    ".Lrsac_EHE10:",
    "popq %rax",
    ".cfi_remember_state",
    ".cfi_def_cfa_offset 24",
    "popq %rbx",
    ".cfi_def_cfa_offset 16",
    "popq %rbp",
    ".cfi_def_cfa_offset 8",
    ".Lrsac_EHB11:",
    "jmp __cxa_end_catch@PLT",
    ".Lrsac_26:",
    ".cfi_restore_state",
    "call _Unwind_Resume@PLT",
    ".Lrsac_25:",
    "endbr64",
    "movq %rax, %rbx",
    "call __cxa_end_catch@PLT",
    "movq %rbx, %rdi",
    "call _Unwind_Resume@PLT",
    ".Lrsac_EHE11:",
    ".cfi_endproc",
    ".Lrsac_FE86:",
    ".section .gcc_except_table",
    ".align 4",
    ".Lrsac_LSDA86:",
    ".byte 0xff",
    ".byte 0x9b",
    ".uleb128 .Lrsac_LSDATT86-.Lrsac_LSDATTD86",
    ".Lrsac_LSDATTD86:",
    ".byte 0x1",
    ".uleb128 .Lrsac_LSDACSE86-.Lrsac_LSDACSB86",
    ".Lrsac_LSDACSB86:",
    ".uleb128 .Lrsac_EHB9-.Lrsac_FB86",
    ".uleb128 .Lrsac_EHE9-.Lrsac_EHB9",
    ".uleb128 .Lrsac_24-.Lrsac_FB86",
    ".uleb128 0x1",
    ".uleb128 .Lrsac_EHB10-.Lrsac_FB86",
    ".uleb128 .Lrsac_EHE10-.Lrsac_EHB10",
    ".uleb128 .Lrsac_25-.Lrsac_FB86",
    ".uleb128 0",
    ".uleb128 .Lrsac_EHB11-.Lrsac_FB86",
    ".uleb128 .Lrsac_EHE11-.Lrsac_EHB11",
    ".uleb128 0",
    ".uleb128 0",
    ".Lrsac_LSDACSE86:",
    ".byte 0x1",
    ".byte 0",
    ".align 4",
    ".long DW.ref._ZTIN5realm15FileAccessErrorE-.",
    ".Lrsac_LSDATT86:",
    ".text",
    ".size realm_rs_slab_catch_file_access, .-realm_rs_slab_catch_file_access",
    ".p2align 4",
    ".globl realm_rs_slab_catch_invalid_database",
    ".hidden realm_rs_slab_catch_invalid_database",
    ".type realm_rs_slab_catch_invalid_database, @function",
    "realm_rs_slab_catch_invalid_database:",
    ".Lrsac_FB87:",
    ".cfi_startproc",
    ".cfi_personality 0x9b,DW.ref.__gxx_personality_v0",
    ".cfi_lsda 0x1b,.Lrsac_LSDA87",
    "endbr64",
    "pushq %rbp",
    ".cfi_def_cfa_offset 16",
    ".cfi_offset 6, -16",
    "movq %rdi, %rax",
    "movq %rdx, %rbp",
    "movq %rsi, %rdi",
    "pushq %rbx",
    ".cfi_def_cfa_offset 24",
    ".cfi_offset 3, -24",
    "movq %rsi, %rbx",
    "subq $8, %rsp",
    ".cfi_def_cfa_offset 32",
    ".Lrsac_EHB13:",
    "call *%rax",
    ".Lrsac_EHE13:",
    "addq $8, %rsp",
    ".cfi_remember_state",
    ".cfi_def_cfa_offset 24",
    "popq %rbx",
    ".cfi_def_cfa_offset 16",
    "popq %rbp",
    ".cfi_def_cfa_offset 8",
    "ret",
    ".Lrsac_34:",
    ".cfi_restore_state",
    "endbr64",
    "subq $1, %rdx",
    "movq %rax, %rdi",
    "jne .Lrsac_38",
    "call __cxa_begin_catch@PLT",
    "movq %rbx, %rdx",
    "xorl %esi, %esi",
    "movl $1, %edi",
    ".Lrsac_EHB14:",
    "call *%rbp",
    ".Lrsac_EHE14:",
    "popq %rax",
    ".cfi_remember_state",
    ".cfi_def_cfa_offset 24",
    "popq %rbx",
    ".cfi_def_cfa_offset 16",
    "popq %rbp",
    ".cfi_def_cfa_offset 8",
    ".Lrsac_EHB15:",
    "jmp __cxa_end_catch@PLT",
    ".Lrsac_EHE15:",
    ".Lrsac_35:",
    ".cfi_restore_state",
    "endbr64",
    "movq %rax, %rbx",
    "call __cxa_end_catch@PLT",
    "movq %rbx, %rdi",
    ".Lrsac_38:",
    ".Lrsac_EHB16:",
    "call _Unwind_Resume@PLT",
    ".Lrsac_EHE16:",
    ".cfi_endproc",
    ".Lrsac_FE87:",
    ".section .gcc_except_table",
    ".align 4",
    ".Lrsac_LSDA87:",
    ".byte 0xff",
    ".byte 0x9b",
    ".uleb128 .Lrsac_LSDATT87-.Lrsac_LSDATTD87",
    ".Lrsac_LSDATTD87:",
    ".byte 0x1",
    ".uleb128 .Lrsac_LSDACSE87-.Lrsac_LSDACSB87",
    ".Lrsac_LSDACSB87:",
    ".uleb128 .Lrsac_EHB13-.Lrsac_FB87",
    ".uleb128 .Lrsac_EHE13-.Lrsac_EHB13",
    ".uleb128 .Lrsac_34-.Lrsac_FB87",
    ".uleb128 0x1",
    ".uleb128 .Lrsac_EHB14-.Lrsac_FB87",
    ".uleb128 .Lrsac_EHE14-.Lrsac_EHB14",
    ".uleb128 .Lrsac_35-.Lrsac_FB87",
    ".uleb128 0",
    ".uleb128 .Lrsac_EHB15-.Lrsac_FB87",
    ".uleb128 .Lrsac_EHE15-.Lrsac_EHB15",
    ".uleb128 0",
    ".uleb128 0",
    ".uleb128 .Lrsac_EHB16-.Lrsac_FB87",
    ".uleb128 .Lrsac_EHE16-.Lrsac_EHB16",
    ".uleb128 0",
    ".uleb128 0",
    ".Lrsac_LSDACSE87:",
    ".byte 0x1",
    ".byte 0",
    ".align 4",
    ".long DW.ref._ZTIN5realm15InvalidDatabaseE-.",
    ".Lrsac_LSDATT87:",
    ".text",
    ".size realm_rs_slab_catch_invalid_database, .-realm_rs_slab_catch_invalid_database",
    ".hidden DW.ref._ZTIN5realm15FileAccessErrorE",
    ".weak DW.ref._ZTIN5realm15FileAccessErrorE",
    ".section .data.rel.local.DW.ref._ZTIN5realm15FileAccessErrorE,\"awG\",@progbits,DW.ref._ZTIN5realm15FileAccessErrorE,comdat",
    ".align 8",
    ".type DW.ref._ZTIN5realm15FileAccessErrorE, @object",
    ".size DW.ref._ZTIN5realm15FileAccessErrorE, 8",
    "DW.ref._ZTIN5realm15FileAccessErrorE:",
    ".quad _ZTIN5realm15FileAccessErrorE",
    ".hidden DW.ref._ZTIN5realm15InvalidDatabaseE",
    ".weak DW.ref._ZTIN5realm15InvalidDatabaseE",
    ".section .data.rel.local.DW.ref._ZTIN5realm15InvalidDatabaseE,\"awG\",@progbits,DW.ref._ZTIN5realm15InvalidDatabaseE,comdat",
    ".align 8",
    ".type DW.ref._ZTIN5realm15InvalidDatabaseE, @object",
    ".size DW.ref._ZTIN5realm15InvalidDatabaseE, 8",
    "DW.ref._ZTIN5realm15InvalidDatabaseE:",
    ".quad _ZTIN5realm15InvalidDatabaseE",
    ".hidden DW.ref._ZTIN5realm4util16DecryptionFailedE",
    ".weak DW.ref._ZTIN5realm4util16DecryptionFailedE",
    ".section .data.rel.local.DW.ref._ZTIN5realm4util16DecryptionFailedE,\"awG\",@progbits,DW.ref._ZTIN5realm4util16DecryptionFailedE,comdat",
    ".align 8",
    ".type DW.ref._ZTIN5realm4util16DecryptionFailedE, @object",
    ".size DW.ref._ZTIN5realm4util16DecryptionFailedE, 8",
    "DW.ref._ZTIN5realm4util16DecryptionFailedE:",
    ".quad _ZTIN5realm4util16DecryptionFailedE",
    ".text",
    options(att_syntax)
);

// ---- libstdc++ std::map over a raw object ----
//
// `std::map<int, FreeBlock*>` (m_block_map) and `std::map<ref_type, size_t>`
// (m_free_read_only): 48-byte nodes, key at `RbNode_value`, mapped value 8
// bytes later.

pub(crate) trait Key: Copy + PartialOrd {
    unsafe fn read(n: *const u8) -> Self;
    unsafe fn write(n: *mut u8, k: Self);
}
impl Key for i32 {
    unsafe fn read(n: *const u8) -> i32 {
        *fld::<i32>(n, L::RbNode_value)
    }
    unsafe fn write(n: *mut u8, k: i32) {
        *fld::<i32>(n, L::RbNode_value) = k;
    }
}
impl Key for usize {
    unsafe fn read(n: *const u8) -> usize {
        *fld::<usize>(n, L::RbNode_value)
    }
    unsafe fn write(n: *mut u8, k: usize) {
        *fld::<usize>(n, L::RbNode_value) = k;
    }
}

const NODE_SIZE: usize = 48;

#[inline]
pub(crate) unsafe fn rb_header(m: *const u8) -> *mut u8 {
    m.add(L::RbTree_header) as *mut u8
}
#[inline]
pub(crate) unsafe fn rb_root(m: *const u8) -> *mut u8 {
    *fld::<*mut u8>(m, L::RbTree_header + L::RbNode_parent)
}
#[inline]
unsafe fn rb_leftmost(m: *const u8) -> *mut u8 {
    *fld::<*mut u8>(m, L::RbTree_header + L::RbNode_left)
}
#[inline]
unsafe fn rb_rightmost(m: *const u8) -> *mut u8 {
    *fld::<*mut u8>(m, L::RbTree_header + L::RbNode_right)
}
#[inline]
unsafe fn rb_count(m: *const u8) -> *mut usize {
    fld::<usize>(m, L::RbTree_node_count)
}
#[inline]
unsafe fn n_left(n: *const u8) -> *mut u8 {
    *fld::<*mut u8>(n, L::RbNode_left)
}
#[inline]
unsafe fn n_right(n: *const u8) -> *mut u8 {
    *fld::<*mut u8>(n, L::RbNode_right)
}
/// `it->second` (8 bytes for both maps).
#[inline]
pub(crate) unsafe fn n_val<T>(n: *const u8) -> *mut T {
    fld::<T>(n, L::RbNode_value + 8)
}

unsafe fn rb_reset(m: *mut u8) {
    let h = rb_header(m);
    *fld::<*mut u8>(h, L::RbNode_parent) = ptr::null_mut();
    *fld::<*mut u8>(h, L::RbNode_left) = h;
    *fld::<*mut u8>(h, L::RbNode_right) = h;
    *rb_count(m) = 0;
}

unsafe fn rb_init(m: *mut u8) {
    *fld::<u32>(rb_header(m), L::RbNode_color) = L::RbNode_red as u32;
    rb_reset(m);
}

/// `_M_erase(x)`: right subtree, then the node, then down the left.
pub(crate) unsafe fn rb_erase_subtree(mut x: *mut u8) {
    while !x.is_null() {
        rb_erase_subtree(n_right(x));
        let y = n_left(x);
        operator_delete(x, NODE_SIZE);
        x = y;
    }
}

/// `clear()`.
unsafe fn rb_clear(m: *mut u8) {
    rb_erase_subtree(rb_root(m));
    rb_reset(m);
}

pub(crate) unsafe fn rb_lower_bound<K: Key>(m: *const u8, k: K) -> *mut u8 {
    let mut x = rb_root(m);
    let mut y = rb_header(m);
    while !x.is_null() {
        if !(K::read(x) < k) {
            y = x;
            x = n_left(x);
        } else {
            x = n_right(x);
        }
    }
    y
}

/// `find(k)`.
unsafe fn rb_find<K: Key>(m: *const u8, k: K) -> *mut u8 {
    let j = rb_lower_bound(m, k);
    if j == rb_header(m) || k < K::read(j) {
        rb_header(m)
    } else {
        j
    }
}

/// `erase(iterator)`.
unsafe fn rb_erase<K: Key>(m: *mut u8, it: *mut u8) {
    let y = rb_rebalance_for_erase(it, rb_header(m));
    operator_delete(y, NODE_SIZE);
    *rb_count(m) -= 1;
}

/// `_M_get_insert_unique_pos(k)`: `(x, p)`; `p` null when the key exists
/// (then `x` is the existing node).
unsafe fn rb_insert_unique_pos<K: Key>(m: *const u8, k: K) -> (*mut u8, *mut u8) {
    let mut x = rb_root(m);
    let mut y = rb_header(m);
    let mut comp = true;
    while !x.is_null() {
        y = x;
        comp = k < K::read(x);
        x = if comp { n_left(x) } else { n_right(x) };
    }
    let mut j = y;
    if comp {
        if j == rb_leftmost(m) {
            return (ptr::null_mut(), y);
        }
        j = rb_decrement(j);
    }
    if K::read(j) < k {
        return (ptr::null_mut(), y);
    }
    (j, ptr::null_mut())
}

/// `_M_get_insert_hint_unique_pos(hint, k)`.
unsafe fn rb_insert_hint_unique_pos<K: Key>(m: *const u8, pos: *mut u8, k: K) -> (*mut u8, *mut u8) {
    let header = rb_header(m);
    if pos == header {
        if *rb_count(m) > 0 && K::read(rb_rightmost(m)) < k {
            return (ptr::null_mut(), rb_rightmost(m));
        }
        return rb_insert_unique_pos(m, k);
    }
    if k < K::read(pos) {
        if pos == rb_leftmost(m) {
            return (rb_leftmost(m), rb_leftmost(m));
        }
        let before = rb_decrement(pos);
        if K::read(before) < k {
            if n_right(before).is_null() {
                return (ptr::null_mut(), before);
            }
            return (pos, pos);
        }
        return rb_insert_unique_pos(m, k);
    }
    if K::read(pos) < k {
        if pos == rb_rightmost(m) {
            return (ptr::null_mut(), rb_rightmost(m));
        }
        let after = rb_increment(pos);
        if k < K::read(after) {
            if n_right(pos).is_null() {
                return (ptr::null_mut(), pos);
            }
            return (after, after);
        }
        return rb_insert_unique_pos(m, k);
    }
    (pos, ptr::null_mut())
}

/// `_M_insert_node(x, p, z)`.
unsafe fn rb_insert_node<K: Key>(m: *mut u8, x: *mut u8, p: *mut u8, z: *mut u8) -> *mut u8 {
    let header = rb_header(m);
    let insert_left = !x.is_null() || p == header || K::read(z) < K::read(p);
    rb_insert_and_rebalance(insert_left, z, p, header);
    *rb_count(m) += 1;
    z
}

/// A node from `operator new`, freed if the insertion does not take it
/// (`_Auto_node`).
unsafe fn rb_new_node<K: Key>(k: K, v: usize) -> *mut u8 {
    let z = operator_new(NODE_SIZE);
    K::write(z, k);
    *n_val::<usize>(z) = v;
    z
}

/// `_M_emplace_hint_unique(hint, k, v)`.
pub(crate) unsafe fn rb_emplace_hint<K: Key>(m: *mut u8, hint: *mut u8, k: K, v: usize) -> *mut u8 {
    let z = rb_new_node(k, v);
    let (x, p) = rb_insert_hint_unique_pos(m, hint, k);
    if !p.is_null() {
        return rb_insert_node::<K>(m, x, p, z);
    }
    operator_delete(z, NODE_SIZE);
    x
}

/// `emplace(k, v)` (`_M_emplace_unique`).
unsafe fn rb_emplace<K: Key>(m: *mut u8, k: K, v: usize) -> *mut u8 {
    let z = rb_new_node(k, v);
    let (x, p) = rb_insert_unique_pos(m, k);
    if !p.is_null() {
        return rb_insert_node::<K>(m, x, p, z);
    }
    operator_delete(z, NODE_SIZE);
    x
}

// ---- libstdc++ std::vector<T> of `esz`-byte elements over a raw object ----
//
// Every element type here (Slab, MemBuffer, MapEntry, OldMapping,
// OldRefTranslation) has a noexcept move constructor that copies the bytes
// and empties the source, and destroying an emptied element does nothing, so
// libstdc++'s relocation is a byte copy.

#[inline]
unsafe fn v_start(v: *const u8) -> *mut u8 {
    *fld::<*mut u8>(v, L::StdVector_start)
}
#[inline]
unsafe fn v_finish(v: *const u8) -> *mut u8 {
    *fld::<*mut u8>(v, L::StdVector_finish)
}
#[inline]
unsafe fn v_eos(v: *const u8) -> *mut u8 {
    *fld::<*mut u8>(v, L::StdVector_end_of_storage)
}
#[inline]
unsafe fn v_set_finish(v: *mut u8, p: *mut u8) {
    *fld::<*mut u8>(v, L::StdVector_finish) = p;
}
#[inline]
unsafe fn v_len(v: *const u8, esz: usize) -> usize {
    (v_finish(v) as usize - v_start(v) as usize) / esz
}
#[inline]
unsafe fn v_at(v: *const u8, esz: usize, i: usize) -> *mut u8 {
    v_start(v).add(i * esz)
}
#[inline]
unsafe fn v_back(v: *const u8, esz: usize) -> *mut u8 {
    v_finish(v).sub(esz)
}

unsafe fn v_init(v: *mut u8) {
    ptr::write_bytes(v, 0, L::StdVector_SIZE);
}

/// `_M_deallocate(start, eos - start)`.
unsafe fn v_deallocate(v: *const u8) {
    let s = v_start(v);
    if !s.is_null() {
        operator_delete(s, v_eos(v) as usize - s as usize);
    }
}

/// Frees a new block if the element constructor throws.
struct NewStorage(*mut u8, usize);
impl Drop for NewStorage {
    fn drop(&mut self) {
        unsafe { operator_delete(self.0, self.1) }
    }
}

/// `emplace_back(args...)` / `push_back(T&&)`: in place while there is room,
/// else `_M_realloc_insert` at the end (capacity `size + max(size, 1)`;
/// allocate, construct the new element, relocate, free the old block).
/// Returns the new element.
unsafe fn v_emplace_back(v: *mut u8, esz: usize, construct: impl FnOnce(*mut u8)) -> *mut u8 {
    let fin = v_finish(v);
    if fin != v_eos(v) {
        construct(fin);
        v_set_finish(v, fin.add(esz));
        return fin;
    }
    let max = isize::MAX as usize / esz;
    let n = v_len(v, esz);
    if max - n < 1 {
        throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
    }
    let mut len = n + if n > 1 { n } else { 1 };
    if len < n || len > max {
        len = max;
    }
    let new_start = operator_new(len * esz);
    let guard = NewStorage(new_start, len * esz);
    let elem = new_start.add(n * esz);
    construct(elem);
    core::mem::forget(guard);
    if n > 0 {
        ptr::copy_nonoverlapping(v_start(v), new_start, n * esz);
    }
    v_deallocate(v);
    *fld::<*mut u8>(v, L::StdVector_start) = new_start;
    v_set_finish(v, new_start.add((n + 1) * esz));
    *fld::<*mut u8>(v, L::StdVector_end_of_storage) = new_start.add(len * esz);
    elem
}

/// `reserve(n)`.
unsafe fn v_reserve(v: *mut u8, esz: usize, n: usize) {
    let max = isize::MAX as usize / esz;
    if n > max {
        throw_length_error(c"vector::reserve".as_ptr().cast());
    }
    let cap = (v_eos(v) as usize - v_start(v) as usize) / esz;
    if cap < n {
        let len = v_len(v, esz);
        let new_start = operator_new(n * esz);
        if len > 0 {
            ptr::copy_nonoverlapping(v_start(v), new_start, len * esz);
        }
        v_deallocate(v);
        *fld::<*mut u8>(v, L::StdVector_start) = new_start;
        v_set_finish(v, new_start.add(len * esz));
        *fld::<*mut u8>(v, L::StdVector_end_of_storage) = new_start.add(n * esz);
    }
}

// ---- element types ----

const SLAB: usize = L::SlabAlloc_Slab_SIZE;
const MEMBUF: usize = L::SlabAlloc_MemBuffer_SIZE;
const MAPENTRY: usize = L::SlabAlloc_MapEntry_SIZE;
const OLDMAP: usize = L::SlabAlloc_OldMapping_SIZE;
const OLDRT: usize = L::SlabAlloc_OldRefTranslation_SIZE;

static TOTAL_SLAB_ALLOCATED: AtomicUsize = AtomicUsize::new(0);

unsafe fn slab_ref_end(s: *const u8) -> *mut usize {
    fld::<usize>(s, L::SlabAlloc_Slab_ref_end)
}
unsafe fn slab_addr(s: *const u8) -> *mut *mut u8 {
    fld::<*mut u8>(s, L::SlabAlloc_Slab_addr)
}
unsafe fn slab_size(s: *const u8) -> *mut usize {
    fld::<usize>(s, L::SlabAlloc_Slab_size)
}

/// `Slab(ref_type r, size_t s)`.
unsafe fn slab_construct(s: *mut u8, r: usize, size: usize) {
    *slab_ref_end(s) = r;
    *slab_size(s) = size;
    TOTAL_SLAB_ALLOCATED.fetch_add(size, Ordering::Relaxed);
    *slab_addr(s) = operator_new_array(size);
}

/// `~Slab()`.
unsafe fn slab_destroy(s: *mut u8) {
    TOTAL_SLAB_ALLOCATED.fetch_sub(*slab_size(s), Ordering::Relaxed);
    let a = *slab_addr(s);
    if !a.is_null() {
        operator_delete_array(a);
    }
}

#[export_name = "_ZN5realm9SlabAlloc4SlabD1Ev"]
pub unsafe extern "C" fn slab_d1(this: *mut u8) {
    slab_destroy(this)
}
#[export_name = "_ZN5realm9SlabAlloc4SlabD2Ev"]
pub unsafe extern "C" fn slab_d2(this: *mut u8) {
    slab_destroy(this)
}

unsafe fn membuf_addr(b: *const u8) -> *mut *mut u8 {
    fld::<*mut u8>(b, L::SlabAlloc_MemBuffer_addr)
}
unsafe fn membuf_size(b: *const u8) -> *mut usize {
    fld::<usize>(b, L::SlabAlloc_MemBuffer_size)
}
unsafe fn membuf_start_ref(b: *const u8) -> *mut usize {
    fld::<usize>(b, L::SlabAlloc_MemBuffer_start_ref)
}

/// `MemBuffer(size_t s, ref_type ref)`.
unsafe fn membuf_construct(b: *mut u8, s: usize, r: usize) {
    *membuf_addr(b) = operator_new_array(s);
    *membuf_size(b) = s;
    *membuf_start_ref(b) = r;
}
unsafe fn membuf_destroy(b: *mut u8) {
    let a = *membuf_addr(b);
    if !a.is_null() {
        operator_delete_array(a);
    }
}

unsafe fn me_primary(e: *const u8) -> *mut u8 {
    e.add(L::SlabAlloc_MapEntry_primary_mapping) as *mut u8
}
unsafe fn me_xover(e: *const u8) -> *mut u8 {
    e.add(L::SlabAlloc_MapEntry_xover_mapping) as *mut u8
}
/// `MapEntry()`: two empty mappings.
unsafe fn mapentry_construct(e: *mut u8) {
    mapbase_c1(me_primary(e).cast());
    *fld::<usize>(e, L::SlabAlloc_MapEntry_lowest_possible_xover_offset) = 0;
    mapbase_c1(me_xover(e).cast());
}
/// `~MapEntry()`: `xover_mapping`, then `primary_mapping`.
unsafe fn mapentry_destroy(e: *mut u8) {
    mapbase_d1(me_xover(e).cast());
    mapbase_d1(me_primary(e).cast());
}

// File::Map<char> members (private base MapBase).
unsafe fn map_addr(m: *const u8) -> *mut u8 {
    *fld::<*mut u8>(m, L::MapBase_m_addr)
}
unsafe fn map_encrypted_mapping(m: *const u8) -> *mut u8 {
    *fld::<*mut u8>(m, L::MapBase_m_encrypted_mapping)
}
unsafe fn map_is_attached(m: *const u8) -> bool {
    !map_addr(m).is_null()
}

/// `util::encryption_read_barrier(map, index, num)` for a `File::Map<T>`.
unsafe fn map_read_barrier(m: *const u8, index: usize, bytes: usize) {
    let mapping = map_encrypted_mapping(m);
    if !mapping.is_null() {
        let writeable = *fld::<i32>(m, L::MapBase_m_access_mode) == L::File_access_ReadWrite;
        do_encryption_read_barrier(map_addr(m).add(index), bytes, mapping, writeable as i32);
    }
}
/// `util::encryption_write_barrier(map, index, num)`.
unsafe fn map_write_barrier(m: *const u8, index: usize, bytes: usize) {
    let mapping = map_encrypted_mapping(m);
    if !mapping.is_null() {
        do_encryption_write_barrier(map_addr(m).add(index), bytes, mapping);
    }
}

/// A function-local `File::Map<char>`: unmapped when the scope ends.
struct LocalMap([u64; MAPPING / 8]);
impl LocalMap {
    unsafe fn new() -> Self {
        let mut m = LocalMap([0; MAPPING / 8]);
        mapbase_c1(m.ptr().cast());
        m
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for LocalMap {
    fn drop(&mut self) {
        unsafe { mapbase_d1(self.0.as_mut_ptr().cast()) }
    }
}

// RefTranslation arrays: `new RefTranslation[n]()` stores the count in the
// 8 bytes before the array; `delete[]` frees `n * 56 + 8` bytes there (the
// destructor's cookie store is dead and not emitted).

unsafe fn rt_init(t: *mut u8, addr: *mut u8) {
    *fld::<*mut u8>(t, L::RefTranslation_mapping_addr) = addr;
    *fld::<u64>(t, L::RefTranslation_cookie) = REF_TRANSLATION_COOKIE;
    *fld::<usize>(t, L::RefTranslation_lowest_possible_xover_offset) = 0;
    *fld::<*mut u8>(t, L::RefTranslation_xover_mapping_addr) = ptr::null_mut();
    *fld::<usize>(t, L::RefTranslation_xover_mapping_base) = 0;
    *fld::<*mut u8>(t, L::RefTranslation_encrypted_mapping) = ptr::null_mut();
    *fld::<*mut u8>(t, L::RefTranslation_xover_encrypted_mapping) = ptr::null_mut();
}

unsafe fn rt_new_array(n: usize) -> *mut u8 {
    let p = operator_new_array(n * RT + 8);
    *(p as *mut usize) = n;
    let a = p.add(8);
    for i in 0..n {
        rt_init(a.add(i * RT), ptr::null_mut());
    }
    a
}

unsafe fn rt_delete_array(a: *mut u8) {
    if !a.is_null() {
        let p = a.sub(8);
        let n = *(p as *const usize);
        operator_delete_array_sized(p, n * RT + 8);
    }
}

unsafe fn rt_xover_addr(t: *const u8) -> &'static AtomicPtr<u8> {
    &*fld::<AtomicPtr<u8>>(t, L::RefTranslation_xover_mapping_addr)
}
unsafe fn rt_lowest(t: *const u8) -> &'static AtomicUsize {
    &*fld::<AtomicUsize>(t, L::RefTranslation_lowest_possible_xover_offset)
}

/// `RefTranslation::operator=(const RefTranslation&)`.
unsafe fn rt_assign(to: *mut u8, from: *const u8) {
    if to as *const u8 == from {
        return;
    }
    *fld::<*mut u8>(to, L::RefTranslation_mapping_addr) = *fld::<*mut u8>(from, L::RefTranslation_mapping_addr);
    *fld::<*mut u8>(to, L::RefTranslation_encrypted_mapping) =
        *fld::<*mut u8>(from, L::RefTranslation_encrypted_mapping);
    let x = rt_xover_addr(from).load(Ordering::Acquire);
    rt_lowest(to).store(rt_lowest(from).load(Ordering::Relaxed), Ordering::Relaxed);
    if !x.is_null() {
        *fld::<usize>(to, L::RefTranslation_xover_mapping_base) =
            *fld::<usize>(from, L::RefTranslation_xover_mapping_base);
        *fld::<*mut u8>(to, L::RefTranslation_xover_encrypted_mapping) =
            *fld::<*mut u8>(from, L::RefTranslation_xover_encrypted_mapping);
        rt_xover_addr(to).store(x, Ordering::Release);
    }
}

/// `std::unique_ptr<RefTranslation[]>` held by this frame.
struct RtOwner(*mut u8);
impl Drop for RtOwner {
    fn drop(&mut self) {
        unsafe { rt_delete_array(self.0) }
    }
}

// ---- catch helpers (see the global_asm above) ----

extern "C-unwind" {
    fn realm_rs_slab_catch_validate(
        f: unsafe extern "C-unwind" fn(*mut u8),
        d: *mut u8,
        h: unsafe extern "C-unwind" fn(i32, *const u8, *mut u8),
    );
    fn realm_rs_slab_catch_file_access(
        f: unsafe extern "C-unwind" fn(*mut u8),
        d: *mut u8,
        h: unsafe extern "C-unwind" fn(i32, *const u8, *mut u8),
    );
    fn realm_rs_slab_catch_invalid_database(
        f: unsafe extern "C-unwind" fn(*mut u8),
        d: *mut u8,
        h: unsafe extern "C-unwind" fn(i32, *const u8, *mut u8),
    );
}

type CatchFrame = unsafe extern "C-unwind" fn(
    unsafe extern "C-unwind" fn(*mut u8),
    *mut u8,
    unsafe extern "C-unwind" fn(i32, *const u8, *mut u8),
);

/// `try { body(); } catch (...) { handler(kind, &e); }` through one of the
/// catch frames. The handler runs inside the C++ handler (the caught
/// exception is still active) and may throw.
unsafe fn try_catch<F: FnOnce(), H: FnOnce(i32, *const u8)>(frame: CatchFrame, body: F, handler: H) {
    unsafe extern "C-unwind" fn run_body<F: FnOnce(), H: FnOnce(i32, *const u8)>(d: *mut u8) {
        let slot = &mut *(d as *mut (Option<F>, Option<H>));
        (slot.0.take().unwrap())()
    }
    unsafe extern "C-unwind" fn run_handler<F: FnOnce(), H: FnOnce(i32, *const u8)>(kind: i32, e: *const u8, d: *mut u8) {
        let slot = &mut *(d as *mut (Option<F>, Option<H>));
        (slot.1.take().unwrap())(kind, e)
    }
    let mut slot: (Option<F>, Option<H>) = (Some(body), Some(handler));
    frame(run_body::<F, H>, (&raw mut slot).cast(), run_handler::<F, H>);
}

/// The virtual `what()` of a caught `std::exception`.
unsafe fn exception_what(e: *const u8) -> *const u8 {
    let vt = *(e as *const *const usize);
    let f: unsafe extern "C" fn(*const u8) -> *const u8 = core::mem::transmute(*vt.add(2));
    f(e)
}

// ---- SlabAlloc vtable / typeinfo ----

#[export_name = "_ZTSN5realm9SlabAllocE"]
pub static TS_SLAB_ALLOC: [u8; 19] = *b"N5realm9SlabAllocE\0";
#[export_name = "_ZTIN5realm9SlabAllocE"]
pub static TI_SLAB_ALLOC: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_SLAB_ALLOC.as_ptr()),
    Slot(&raw const ALLOCATOR_TI),
];
#[export_name = "_ZTVN5realm9SlabAllocE"]
pub static VTABLE_SLAB_ALLOC: [Slot; 10] = [
    Slot(ptr::null()),
    Slot(TI_SLAB_ALLOC.as_ptr().cast()),
    Slot(slab_alloc_d1 as *const u8),
    Slot(slab_alloc_d0 as *const u8),
    Slot(slab_alloc_verify as *const u8),
    Slot(do_alloc as *const u8),
    Slot(do_realloc as *const u8),
    Slot(do_free as *const u8),
    Slot(do_translate as *const u8),
    Slot(get_or_add_xover_mapping as *const u8),
];
const _: () = assert!(
    L::Allocator_verify_VSLOT == 16
        && L::Allocator_do_alloc_VSLOT == 24
        && L::Allocator_do_realloc_VSLOT == 32
        && L::Allocator_do_free_VSLOT == 40
        && L::Allocator_do_translate_VSLOT == 48
        && L::Allocator_get_or_add_xover_mapping_VSLOT == 56
);

// ---- construction / destruction ----

unsafe fn construct(this: *mut u8) {
    *(this as *mut *const u8) = VTABLE_SLAB_ALLOC.as_ptr().add(2).cast();
    // Allocator: m_baseline, m_debug_watch, m_ref_translation_ptr, the
    // versioning counters, m_is_read_only.
    ptr::write_bytes(this.add(8), 0, L::Allocator_SIZE - 8);
    ptr::write_bytes(m_cfg(this), 0, L::SlabAlloc_Config_SIZE);
    rb_init(m_block_map(this));
    (*fld::<AtomicBool>(this, SA_CHANGES)).store(false, Ordering::SeqCst);
    v_init(m_mappings(this));
    *m_translation_table_size(this) = 0;
    *fld::<u64>(this, L::SlabAlloc_m_mapping_version) = 1;
    *m_youngest_live_version(this) = 1;
    ptr::write_bytes(m_mapping_mutex(this), 0, L::StdMutex_SIZE);
    crate::file::file_c1(m_file(this).cast());
    v_init(m_old_mappings(this));
    v_init(m_old_translations(this));
    *m_data(this) = ptr::null_mut();
    *m_initial_section_size(this) = SECTION_SIZE;
    *fld::<i32>(this, L::SlabAlloc_m_section_shifts) = 0;
    *m_attach_mode(this) = ATTACH_NONE;
    *m_free_space_state(this) = FREE_SPACE_CLEAN;
    v_init(m_slabs(this));
    v_init(m_virtual_file_buffer(this));
    rb_init(m_free_read_only(this));
    *m_write_observer(this) = ptr::null_mut();
    *m_commit_size(this) = 0;
    *m_virtual_file_size(this) = 0;
    *fld::<bool>(this, L::SlabAlloc_m_debug_out) = false;
    baseline(this).store(0, Ordering::SeqCst);
}

#[export_name = "_ZN5realm9SlabAllocC1Ev"]
pub unsafe extern "C-unwind" fn slab_alloc_c1(this: *mut u8) {
    construct(this)
}
#[export_name = "_ZN5realm9SlabAllocC2Ev"]
pub unsafe extern "C-unwind" fn slab_alloc_c2(this: *mut u8) {
    construct(this)
}

unsafe fn destroy(this: *mut u8) {
    *(this as *mut *const u8) = VTABLE_SLAB_ALLOC.as_ptr().add(2).cast();
    if is_attached(this) {
        detach(this, false);
    }
    // Members, last declared first.
    rb_erase_subtree(rb_root(m_free_read_only(this)));
    let v = m_virtual_file_buffer(this);
    for i in 0..v_len(v, MEMBUF) {
        membuf_destroy(v_at(v, MEMBUF, i));
    }
    v_deallocate(v);
    let v = m_slabs(this);
    for i in 0..v_len(v, SLAB) {
        slab_destroy(v_at(v, SLAB, i));
    }
    v_deallocate(v);
    let v = m_old_translations(this);
    for i in 0..v_len(v, OLDRT) {
        rt_delete_array(*fld::<*mut u8>(v_at(v, OLDRT, i), L::SlabAlloc_OldRefTranslation_translations));
    }
    v_deallocate(v);
    let v = m_old_mappings(this);
    for i in 0..v_len(v, OLDMAP) {
        mapbase_d1(v_at(v, OLDMAP, i).add(L::SlabAlloc_OldMapping_mapping).cast());
    }
    v_deallocate(v);
    crate::file::file_d1(m_file(this).cast());
    let v = m_mappings(this);
    for i in 0..v_len(v, MAPENTRY) {
        mapentry_destroy(v_at(v, MAPENTRY, i));
    }
    v_deallocate(v);
    rb_erase_subtree(rb_root(m_block_map(this)));
}

#[export_name = "_ZN5realm9SlabAllocD2Ev"]
pub unsafe extern "C" fn slab_alloc_d2(this: *mut u8) {
    noexcept(|| destroy(this))
}
#[export_name = "_ZN5realm9SlabAllocD1Ev"]
pub unsafe extern "C" fn slab_alloc_d1(this: *mut u8) {
    noexcept(|| destroy(this))
}
#[export_name = "_ZN5realm9SlabAllocD0Ev"]
pub unsafe extern "C" fn slab_alloc_d0(this: *mut u8) {
    noexcept(|| destroy(this));
    operator_delete(this, L::SlabAlloc_SIZE);
}

/// `void verify() const` (empty without `REALM_DEBUG`).
#[export_name = "_ZNK5realm9SlabAlloc6verifyEv"]
pub unsafe extern "C" fn slab_alloc_verify(_this: *const u8) {}

/// `static size_t get_total_slab_size() noexcept`
#[export_name = "_ZN5realm9SlabAlloc19get_total_slab_sizeEv"]
pub extern "C" fn get_total_slab_size() -> usize {
    TOTAL_SLAB_ALLOCATED.load(Ordering::SeqCst)
}

/// `util::File& get_file()`
#[export_name = "_ZN5realm9SlabAlloc8get_fileEv"]
pub unsafe extern "C" fn get_file(this: *mut u8) -> *mut u8 {
    m_file(this)
}

/// `static void init_streaming_header(Header*, int file_format_version)`
#[export_name = "_ZN5realm9SlabAlloc21init_streaming_headerEPNS0_6HeaderEi"]
pub unsafe extern "C" fn init_streaming_header(h: *mut u8, file_format_version: i32) {
    *fld::<u64>(h, 0) = u64::MAX;
    *fld::<u64>(h, 8) = 0;
    ptr::copy_nonoverlapping(b"T-DB".as_ptr(), h.add(16), 4);
    *h.add(20) = file_format_version as u8;
    *h.add(21) = 0;
    *h.add(22) = 0;
    *h.add(23) = 0;
}

/// `static const Header empty_file_header`: zero top refs, `T-DB`, format
/// versions 0, no flags.
static EMPTY_FILE_HEADER: [u8; HEADER] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, b'T', b'-', b'D', b'B', 0, 0, 0, 0,
];

// ---- detach ----

unsafe fn detach(this: *mut u8, keep_file_open: bool) {
    rt_delete_array(ref_translation_ptr(this).swap(ptr::null_mut(), Ordering::SeqCst));
    *m_translation_table_size(this) = 0;
    set_read_only(this, true);
    purge_old_mappings(this, u64::MAX, 0);
    match *m_attach_mode(this) {
        ATTACH_NONE | ATTACH_USERS_BUFFER => {}
        ATTACH_OWNED_BUFFER => {
            let d = *m_data(this);
            if !d.is_null() {
                operator_delete_array(d);
            }
        }
        ATTACH_SHARED_FILE | ATTACH_UNSHARED_FILE => {
            *m_data(this) = ptr::null_mut();
            let v = m_mappings(this);
            let start = v_start(v);
            for i in 0..v_len(v, MAPENTRY) {
                mapentry_destroy(v_at(v, MAPENTRY, i));
            }
            v_set_finish(v, start);
            *m_youngest_live_version(this) = 0;
            if !keep_file_open {
                file_close(File::from_ptr(m_file(this)));
            }
        }
        ATTACH_HEAP => *m_data(this) = ptr::null_mut(),
        _ => unreachable_code(156),
    }
    let v = m_slabs(this);
    let start = v_start(v);
    for i in 0..v_len(v, SLAB) {
        slab_destroy(v_at(v, SLAB, i));
    }
    v_set_finish(v, start);
    clear_freelists(this);
    *m_attach_mode(this) = ATTACH_NONE;
}

/// `void detach(bool keep_file_attached = false) noexcept`
#[export_name = "_ZN5realm9SlabAlloc6detachEb"]
pub unsafe extern "C" fn slab_alloc_detach(this: *mut u8, keep_file_open: i32) {
    noexcept(|| detach(this, keep_file_open as u8 != 0))
}

// ---- allocation ----

/// `MemRef do_alloc(size_t size)`
#[export_name = "_ZN5realm9SlabAlloc8do_allocEm"]
pub unsafe extern "C-unwind" fn do_alloc(this: *mut u8, mut size: usize) -> MemRef {
    let _cs = CriticalSection::enter(this);
    if !(size < SECTION_SIZE) {
        assert_release_ex_failed(
            this,
            b"Assertion failed: size < (1 << section_shift)\0",
            205,
            b"(size, get_file_path_for_assertions())\0",
            &[size as u64],
        );
    }
    if *m_free_space_state(this) == FREE_SPACE_INVALID {
        throw_invalid_free_space();
    }
    *m_free_space_state(this) = FREE_SPACE_DIRTY;
    *m_commit_size(this) = (*m_commit_size(this)).wrapping_add(size);
    if size < FB {
        size = FB;
    }
    if size & 7 != 0 {
        size = (size + 7) & !7;
    }
    let entry = allocate_block(this, size as i32);
    mark_allocated(this, entry);
    let r = *fld::<usize>(entry, 0);
    MemRef { addr: entry, r#ref: r }
}

// FreeBlock: ref, prev, next. BetweenBlocks: block_before_size,
// block_after_size (negated while the block is in use).
#[inline]
unsafe fn fb_ref(e: *const u8) -> *mut usize {
    fld::<usize>(e, 0)
}
#[inline]
unsafe fn fb_prev(e: *const u8) -> *mut *mut u8 {
    fld::<*mut u8>(e, 8)
}
#[inline]
unsafe fn fb_next(e: *const u8) -> *mut *mut u8 {
    fld::<*mut u8>(e, 16)
}
#[inline]
unsafe fn bb_before_size(bb: *const u8) -> *mut i32 {
    fld::<i32>(bb, 0)
}
#[inline]
unsafe fn bb_after_size(bb: *const u8) -> *mut i32 {
    fld::<i32>(bb, 4)
}
#[inline]
unsafe fn bb_before(entry: *const u8) -> *mut u8 {
    entry.wrapping_sub(BB) as *mut u8
}
/// `bb_after(entry)`: `entry + size_t(block_after_size)` (a negative size
/// wraps, as the C++'s conversion does).
#[inline]
unsafe fn bb_after(entry: *const u8) -> *mut u8 {
    let sz = *bb_after_size(bb_before(entry)) as isize as usize;
    entry.wrapping_add(sz) as *mut u8
}
#[inline]
unsafe fn block_before(bb: *const u8) -> *mut u8 {
    let sz = *bb_before_size(bb) as isize as usize;
    if sz == 0 {
        return ptr::null_mut();
    }
    bb.wrapping_sub(sz) as *mut u8
}
#[inline]
unsafe fn block_after(bb: *const u8) -> *mut u8 {
    if *bb_after_size(bb) <= 0 {
        return ptr::null_mut();
    }
    bb.add(BB) as *mut u8
}
#[inline]
unsafe fn size_from_block(entry: *const u8) -> i32 {
    *bb_after_size(bb_before(entry))
}

#[export_name = "_ZN5realm9SlabAlloc27get_prev_block_if_mergeableEPNS0_9FreeBlockE"]
pub unsafe extern "C" fn get_prev_block_if_mergeable(_this: *mut u8, entry: *mut u8) -> *mut u8 {
    let bb = bb_before(entry);
    if *bb_before_size(bb) <= 0 {
        return ptr::null_mut();
    }
    block_before(bb)
}

#[export_name = "_ZN5realm9SlabAlloc27get_next_block_if_mergeableEPNS0_9FreeBlockE"]
pub unsafe extern "C" fn get_next_block_if_mergeable(_this: *mut u8, entry: *mut u8) -> *mut u8 {
    let bb = bb_after(entry);
    if *bb_after_size(bb) <= 0 {
        return ptr::null_mut();
    }
    block_after(bb)
}

/// `SlabAlloc::FreeList` (passed and returned in two registers).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FreeList {
    size: i32,
    it: *mut u8,
}

/// `FreeList find(int size)`
#[export_name = "_ZN5realm9SlabAlloc4findEi"]
pub unsafe extern "C" fn find(this: *mut u8, size: i32) -> FreeList {
    let m = m_block_map(this);
    let it = rb_lower_bound(m, size);
    let size = if it != rb_header(m) { i32::read(it) } else { 0 };
    FreeList { size, it }
}

/// `FreeList find_larger(FreeList hint, int size)`
#[export_name = "_ZN5realm9SlabAlloc11find_largerENS0_8FreeListEi"]
pub unsafe extern "C" fn find_larger(this: *mut u8, mut hint: FreeList, size: i32) -> FreeList {
    let m = m_block_map(this);
    let end = rb_header(m);
    let needed = size.wrapping_add((BB + FB) as i32);
    while hint.it != end && i32::read(hint.it) < needed {
        hint.it = rb_increment(hint.it);
    }
    if hint.it == end {
        hint.size = 0;
    }
    hint
}

/// `FreeBlock* pop_freelist_entry(FreeList list)`
#[export_name = "_ZN5realm9SlabAlloc18pop_freelist_entryENS0_8FreeListE"]
pub unsafe extern "C" fn pop_freelist_entry(this: *mut u8, list: FreeList) -> *mut u8 {
    let retval = *n_val::<*mut u8>(list.it);
    let header = *fb_next(retval);
    if header == retval {
        rb_erase::<i32>(m_block_map(this), list.it);
    } else {
        *n_val::<*mut u8>(list.it) = header;
    }
    freeblock_unlink(retval);
    retval
}

/// `void FreeBlock::unlink()`
#[export_name = "_ZN5realm9SlabAlloc9FreeBlock6unlinkEv"]
pub unsafe extern "C" fn freeblock_unlink(this: *mut u8) {
    let next = *fb_next(this);
    let prev = *fb_prev(this);
    *fb_prev(next) = prev;
    *fb_next(prev) = next;
    *fb_prev(this) = ptr::null_mut();
    *fb_next(this) = ptr::null_mut();
}

/// `void remove_freelist_entry(FreeBlock*)`
#[export_name = "_ZN5realm9SlabAlloc21remove_freelist_entryEPNS0_9FreeBlockE"]
pub unsafe extern "C" fn remove_freelist_entry(this: *mut u8, entry: *mut u8) {
    let size = *bb_after_size(bb_before(entry));
    let m = m_block_map(this);
    let it = rb_find(m, size);
    let mut header = *n_val::<*mut u8>(it);
    if header == entry {
        header = *fb_next(entry);
        if header == entry {
            rb_erase::<i32>(m, it);
        } else {
            *n_val::<*mut u8>(it) = header;
        }
    }
    freeblock_unlink(entry);
}

/// `void push_freelist_entry(FreeBlock*)`
#[export_name = "_ZN5realm9SlabAlloc19push_freelist_entryEPNS0_9FreeBlockE"]
pub unsafe extern "C-unwind" fn push_freelist_entry(this: *mut u8, entry: *mut u8) {
    let size = *bb_after_size(bb_before(entry));
    let m = m_block_map(this);
    let it = rb_find(m, size);
    if it != rb_header(m) {
        let header = *n_val::<*mut u8>(it);
        *n_val::<*mut u8>(it) = entry;
        *fb_next(entry) = header;
        *fb_prev(entry) = *fb_prev(header);
        *fb_next(*fb_prev(entry)) = entry;
        *fb_prev(*fb_next(entry)) = entry;
    } else {
        // m_block_map[size] = entry
        let mut i = rb_lower_bound(m, size);
        if i == rb_header(m) || size < i32::read(i) {
            i = rb_emplace_hint(m, i, size, 0);
        }
        *n_val::<*mut u8>(i) = entry;
        *fb_prev(entry) = entry;
        *fb_next(entry) = entry;
    }
}

/// `void mark_freed(FreeBlock*, int size)` (its checks are debug-only)
#[export_name = "_ZN5realm9SlabAlloc10mark_freedEPNS0_9FreeBlockEi"]
pub unsafe extern "C" fn mark_freed(_this: *mut u8, entry: *mut u8, _size: i32) {
    let bb = bb_before(entry);
    let alloc_size = (*bb_after_size(bb)).wrapping_neg();
    *bb_after_size(bb) = alloc_size;
    let bb = bb_after(entry);
    *bb_before_size(bb) = alloc_size;
}

/// `void mark_allocated(FreeBlock*)`
#[export_name = "_ZN5realm9SlabAlloc14mark_allocatedEPNS0_9FreeBlockE"]
pub unsafe extern "C" fn mark_allocated(_this: *mut u8, entry: *mut u8) {
    let bb = bb_before(entry);
    let bb2 = bb_after(entry);
    *bb_after_size(bb) = 0i32.wrapping_sub(*bb_after_size(bb));
    *bb_before_size(bb2) = 0i32.wrapping_sub(*bb_before_size(bb2));
}

/// `FreeBlock* allocate_block(int size)`
#[export_name = "_ZN5realm9SlabAlloc14allocate_blockEi"]
pub unsafe extern "C-unwind" fn allocate_block(this: *mut u8, size: i32) -> *mut u8 {
    let mut list = find(this, size);
    if list.size == size {
        return pop_freelist_entry(this, list);
    }
    list = find_larger(this, list, size);
    let block = if list.size != 0 { pop_freelist_entry(this, list) } else { grow_slab(this, size) };
    let remaining = break_block(this, block, size);
    if !remaining.is_null() {
        push_freelist_entry(this, remaining);
    }
    block
}

/// `FreeBlock* slab_to_entry(const Slab&, ref_type ref_start)`
#[export_name = "_ZN5realm9SlabAlloc13slab_to_entryERKNS0_4SlabEm"]
pub unsafe extern "C" fn slab_to_entry(_this: *mut u8, slab: *const u8, ref_start: usize) -> *mut u8 {
    let bb = *slab_addr(slab);
    *bb_before_size(bb) = 0;
    let block_size = (*slab_ref_end(slab)).wrapping_sub(ref_start).wrapping_sub(2 * BB) as i32;
    *bb_after_size(bb) = block_size;
    let entry = block_after(bb);
    *fb_prev(entry) = ptr::null_mut();
    *fb_next(entry) = ptr::null_mut();
    *fb_ref(entry) = ref_start + BB;
    let bb = bb_after(entry);
    *bb_before_size(bb) = block_size;
    *bb_after_size(bb) = 0;
    entry
}

/// `void clear_freelists()`
#[export_name = "_ZN5realm9SlabAlloc15clear_freelistsEv"]
pub unsafe extern "C" fn clear_freelists(this: *mut u8) {
    rb_clear(m_block_map(this));
}

/// `void rebuild_freelists_from_slab()`
#[export_name = "_ZN5realm9SlabAlloc27rebuild_freelists_from_slabEv"]
pub unsafe extern "C-unwind" fn rebuild_freelists_from_slab(this: *mut u8) {
    clear_freelists(this);
    let mut ref_start = align_size_to_section_boundary(baseline(this).load(Ordering::Relaxed));
    let v = m_slabs(this);
    for i in 0..v_len(v, SLAB) {
        let e = v_at(v, SLAB, i);
        let entry = slab_to_entry(this, e, ref_start);
        push_freelist_entry(this, entry);
        ref_start = align_size_to_section_boundary(*slab_ref_end(e));
    }
}

/// `FreeBlock* break_block(FreeBlock*, int new_size)`
#[export_name = "_ZN5realm9SlabAlloc11break_blockEPNS0_9FreeBlockEi"]
pub unsafe extern "C" fn break_block(_this: *mut u8, block: *mut u8, new_size: i32) -> *mut u8 {
    let size = size_from_block(block);
    let remaining_size = size.wrapping_sub(new_size.wrapping_add(BB as i32));
    if remaining_size < FB as i32 {
        return ptr::null_mut();
    }
    *bb_before_size(bb_after(block)) = remaining_size;
    *bb_after_size(bb_before(block)) = new_size;
    let bb_between = bb_after(block);
    *bb_before_size(bb_between) = new_size;
    *bb_after_size(bb_between) = remaining_size;
    let remaining_block = block_after(bb_between);
    *fb_ref(remaining_block) = (*fb_ref(block)).wrapping_add(new_size as isize as usize).wrapping_add(BB);
    *fb_prev(remaining_block) = ptr::null_mut();
    *fb_next(remaining_block) = ptr::null_mut();
    *fb_prev(block) = ptr::null_mut();
    *fb_next(block) = ptr::null_mut();
    remaining_block
}

/// `FreeBlock* merge_blocks(FreeBlock* first, FreeBlock* last)`
#[export_name = "_ZN5realm9SlabAlloc12merge_blocksEPNS0_9FreeBlockES2_"]
pub unsafe extern "C" fn merge_blocks(_this: *mut u8, first: *mut u8, last: *mut u8) -> *mut u8 {
    let size_first = size_from_block(first);
    let size_last = size_from_block(last);
    let new_size = size_first.wrapping_add(size_last).wrapping_add(BB as i32);
    *bb_after_size(bb_before(first)) = new_size;
    *bb_before_size(bb_after(last)) = new_size;
    first
}

/// `size_t get_allocated_size() const noexcept`
#[export_name = "_ZNK5realm9SlabAlloc18get_allocated_sizeEv"]
pub unsafe extern "C" fn get_allocated_size(this: *const u8) -> usize {
    let v = m_slabs(this);
    let mut sz = 0usize;
    for i in 0..v_len(v, SLAB) {
        sz = sz.wrapping_add(*slab_size(v_at(v, SLAB, i)));
    }
    sz
}

/// `FreeBlock* grow_slab(int size)`
#[export_name = "_ZN5realm9SlabAlloc9grow_slabEi"]
pub unsafe extern "C-unwind" fn grow_slab(this: *mut u8, size: i32) -> *mut u8 {
    let size = size.wrapping_add(2 * BB as i32);
    let mut new_size = MINIMAL_ALLOC;
    while (new_size as u64) < size as i64 as u64 {
        new_size += MINIMAL_ALLOC;
    }
    let already_allocated = get_allocated_size(this);
    if new_size < already_allocated {
        new_size = already_allocated;
    }
    if new_size > MAXIMAL_ALLOC {
        new_size = MAXIMAL_ALLOC;
    }
    let v = m_slabs(this);
    let mut r = if v_len(v, SLAB) == 0 { baseline(this).load(Ordering::Relaxed) } else { *slab_ref_end(v_back(v, SLAB)) };
    r = align_size_to_section_boundary(r);
    let ref_end = match r.checked_add(new_size) {
        Some(e) => e,
        None => throw_slab_size_overflow(r, new_size),
    };
    let _lock = MutexGuard::lock(m_mapping_mutex(this));
    let slab = v_emplace_back(v, SLAB, |s| slab_construct(s, ref_end, new_size));
    extend_fast_mapping_with_slab(this, *slab_addr(slab));
    slab_to_entry(this, slab, r)
}

/// `void do_free(ref_type, char* addr)`
#[export_name = "_ZN5realm9SlabAlloc7do_freeEmPc"]
pub unsafe extern "C-unwind" fn do_free(this: *mut u8, r#ref: usize, addr: *mut u8) {
    let _cs = CriticalSection::enter(this);
    let read_only = r#ref < baseline(this).load(Ordering::Relaxed);
    let mut size = if read_only {
        crate::alloc::get_byte_size_from_header(addr)
    } else {
        crate::node::get_capacity_from_header(addr)
    };
    if *m_free_space_state(this) == FREE_SPACE_INVALID {
        return;
    }
    *m_free_space_state(this) = FREE_SPACE_DIRTY;
    if read_only {
        let caught = crate::cxx::try_catch_all(|| free_read_only(this, r#ref, size));
        if caught {
            *m_free_space_state(this) = FREE_SPACE_INVALID;
        }
    } else {
        *m_commit_size(this) = (*m_commit_size(this)).wrapping_sub(size);
        if size < FB {
            size = FB;
        }
        if size & 7 != 0 {
            size = (size + 7) & !7;
        }
        // REALM_ASSERT_RELEASE_EX(size < 2GB): `size` comes from a 24-bit
        // capacity, so the compiler drops the check.
        mark_freed(this, addr, size as i32);
        free_block(this, r#ref, addr);
    }
}

/// The `read_only` branch of `do_free` (inside its `try`).
unsafe fn free_read_only(this: *mut u8, r#ref: usize, mut size: usize) {
    if r#ref == 0 {
        assert_release_ex_failed(this, b"Assertion failed: ref != 0\0", 530, b"(ref, get_file_path_for_assertions())\0", &[0]);
    }
    if r#ref & 7 != 0 {
        assert_release_ex_failed(
            this,
            b"Assertion failed: !(ref & 7)\0",
            531,
            b"(ref, get_file_path_for_assertions())\0",
            &[r#ref as u64],
        );
    }
    let m = m_free_read_only(this);
    let mut next = rb_lower_bound(m, r#ref);
    if next != rb_header(m) {
        let nk = usize::read(next);
        let nv = *n_val::<usize>(next);
        if !(r#ref.wrapping_add(size) <= nk) {
            assert_release_ex_failed(
                this,
                b"Assertion failed: ref + size <= next->first\0",
                534,
                b"(ref, size, next->first, next->second, get_file_path_for_assertions())\0",
                &[r#ref as u64, size as u64, nk as u64, nv as u64],
            );
        }
        if r#ref.wrapping_add(size) == nk {
            size = size.wrapping_add(nv);
            let after = rb_increment(next);
            rb_erase::<usize>(m, next);
            next = after;
        }
    }
    if *rb_count(m) != 0 && next != rb_leftmost(m) {
        let prev = rb_decrement(next);
        let pk = usize::read(prev);
        let pv = *n_val::<usize>(prev);
        if !(pk.wrapping_add(pv) <= r#ref) {
            assert_release_ex_failed(
                this,
                b"Assertion failed: prev->first + prev->second <= ref\0",
                548,
                b"(ref, size, prev->first, prev->second, get_file_path_for_assertions())\0",
                &[r#ref as u64, size as u64, pk as u64, pv as u64],
            );
        }
        if pk.wrapping_add(pv) == r#ref {
            *n_val::<usize>(prev) = pv.wrapping_add(size);
            return;
        }
        rb_emplace_hint(m, next, r#ref, size);
    } else {
        rb_emplace(m, r#ref, size);
    }
}

/// `void free_block(ref_type, FreeBlock*)`
#[export_name = "_ZN5realm9SlabAlloc10free_blockEmPNS0_9FreeBlockE"]
pub unsafe extern "C-unwind" fn free_block(this: *mut u8, r#ref: usize, mut block: *mut u8) {
    *fb_ref(block) = r#ref;
    let prev = get_prev_block_if_mergeable(this, block);
    if !prev.is_null() {
        remove_freelist_entry(this, prev);
        block = merge_blocks(this, prev, block);
    }
    let next = get_next_block_if_mergeable(this, block);
    if !next.is_null() {
        remove_freelist_entry(this, next);
        block = merge_blocks(this, block, next);
    }
    push_freelist_entry(this, block);
}

/// `size_t consolidate_free_read_only()`
#[export_name = "_ZN5realm9SlabAlloc26consolidate_free_read_onlyEv"]
pub unsafe extern "C-unwind" fn consolidate_free_read_only(this: *mut u8) -> usize {
    let _cs = CriticalSection::enter(this);
    if *m_free_space_state(this) == FREE_SPACE_INVALID {
        throw_invalid_free_space();
    }
    *rb_count(m_free_read_only(this))
}

/// `MemRef do_realloc(ref_type, char* addr, size_t old_size, size_t new_size)`
#[export_name = "_ZN5realm9SlabAlloc10do_reallocEmPcmm"]
pub unsafe extern "C-unwind" fn do_realloc(
    this: *mut u8,
    r#ref: usize,
    addr: *mut u8,
    old_size: usize,
    new_size: usize,
) -> MemRef {
    let new_mem = do_alloc(this, new_size);
    if old_size != 0 {
        ptr::copy(addr, new_mem.addr, old_size);
    }
    do_free(this, r#ref, addr);
    new_mem
}

/// `char* do_translate(ref_type) const noexcept` (never called).
#[export_name = "_ZNK5realm9SlabAlloc12do_translateEm"]
pub unsafe extern "C" fn do_translate(_this: *const u8, _ref: usize) -> *mut u8 {
    ptr::null_mut()
}

// ---- headers ----

#[inline]
unsafe fn header_slot(h: *const u8) -> usize {
    (*h.add(L::SlabAlloc_Header_m_flags) & L::SlabAlloc_flags_SelectBit != 0) as usize
}
#[inline]
unsafe fn header_top_ref(h: *const u8, slot: usize) -> u64 {
    *fld::<u64>(h, L::SlabAlloc_Header_m_top_ref + 8 * slot)
}

/// `int get_committed_file_format_version() noexcept`
#[export_name = "_ZN5realm9SlabAlloc33get_committed_file_format_versionEv"]
pub unsafe extern "C" fn get_committed_file_format_version(this: *mut u8) -> i32 {
    noexcept(|| {
        {
            let _lock = MutexGuard::lock(m_mapping_mutex(this));
            let v = m_mappings(this);
            if v_len(v, MAPENTRY) != 0 {
                map_read_barrier(me_primary(v_start(v)), 0, HEADER);
            }
        }
        let h = *m_data(this);
        *h.add(L::SlabAlloc_Header_m_file_format + header_slot(h)) as i32
    })
}

/// `static bool is_file_on_streaming_form(const Header&)`
#[export_name = "_ZN5realm9SlabAlloc25is_file_on_streaming_formERKNS0_6HeaderE"]
pub unsafe extern "C" fn is_file_on_streaming_form(h: *const u8) -> bool {
    let slot = header_slot(h);
    slot == 0 && header_top_ref(h, slot) == u64::MAX
}

/// `static ref_type get_top_ref(const char* buffer, size_t len)`
#[export_name = "_ZN5realm9SlabAlloc11get_top_refEPKcm"]
pub unsafe extern "C" fn get_top_ref(buffer: *const u8, len: usize) -> usize {
    let slot = header_slot(buffer);
    if is_file_on_streaming_form(buffer) {
        return *fld::<u64>(buffer.add(len - FOOTER), 0) as usize;
    }
    header_top_ref(buffer, slot) as usize
}

/// `std::string get_file_path_for_assertions() const`
#[export_name = "_ZNK5realm9SlabAlloc28get_file_path_for_assertionsB5cxx11Ev"]
pub unsafe extern "C-unwind" fn get_file_path_for_assertions(ret: *mut u8, this: *const u8) -> *mut u8 {
    file_get_path(ret.cast(), File::from_ptr(m_file(this)));
    ret
}

/// `static void throw_header_exception(std::string msg, const Header&, const
/// std::string& path)`. `msg` is the caller's temporary (destroyed by the
/// caller while the exception unwinds).
#[export_name = "_ZN5realm9SlabAlloc22throw_header_exceptionENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKNS0_6HeaderERKS6_"]
pub unsafe extern "C-unwind" fn throw_header_exception(msg: *mut u8, h: *const u8, path: *const u8) -> ! {
    let mut buf = [0u8; 256];
    snprintf(
        buf.as_mut_ptr(),
        buf.len(),
        c" top_ref[0]: %lX, top_ref[1]: %lX, mnemonic: %X %X %X %X, fmt[0]: %d, fmt[1]: %d, flags: %X".as_ptr().cast(),
        header_top_ref(h, 0),
        header_top_ref(h, 1),
        *h.add(16) as u32,
        *h.add(17) as u32,
        *h.add(18) as u32,
        *h.add(19) as u32,
        *h.add(20) as i32,
        *h.add(21) as i32,
        *h.add(23) as u32,
    );
    let n = strlen(buf.as_ptr());
    crate::serializer::s_append(msg, &buf[..n]);
    let ex = PendingException::new(L::InvalidDatabase_SIZE);
    crate::exceptions::invalid_database_construct(ex.ptr(), crate::serializer::s_bytes(msg), &*path.cast());
    ex.throw(crate::exceptions::InvalidDatabase::TI.as_ptr().cast(), d_invalid_database)
}

/// `throw_header_exception(<temporary>, header, path)` from a caller: the
/// temporary lives in this frame and is destroyed on the way out.
#[cold]
unsafe fn header_exception(h: *const u8, path: *const u8, build: impl FnOnce(*mut u8)) -> ! {
    let mut msg = StdStringObj::new();
    build(msg.ptr());
    msg.constructed(std_string_dispose);
    throw_header_exception(msg.ptr(), h, path)
}

/// `static ref_type validate_header(const char* data, size_t len, const std::string& path)`
#[export_name = "_ZN5realm9SlabAlloc15validate_headerEPKcmRKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn validate_header_buffer(data: *const u8, size: usize, path: *const u8) -> usize {
    validate_header(data, data.wrapping_add(size).wrapping_sub(FOOTER), size, path, false)
}

/// `static ref_type validate_header(const Header*, const StreamingFooter*,
/// size_t size, const std::string& path, bool is_encrypted)`
#[export_name = "_ZN5realm9SlabAlloc15validate_headerEPKNS0_6HeaderEPKNS0_15StreamingFooterEmRKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEb"]
pub unsafe extern "C-unwind" fn validate_header_export(
    h: *const u8,
    footer: *const u8,
    size: usize,
    path: *const u8,
    is_encrypted: i32,
) -> usize {
    validate_header(h, footer, size, path, is_encrypted as u8 != 0)
}

unsafe fn validate_header(h: *const u8, footer: *const u8, size: usize, path: *const u8, is_encrypted: bool) -> usize {
    if size < HEADER {
        throw_invalid_database_built(path, |s| {
            format_to(s, c"file is non-empty but too small (%1 bytes) to be a valid Realm.", &[p_uint(size as u64)])
        });
    }
    if size % 8 != 0 {
        throw_invalid_database_built(path, |s| format_to(s, c"file has an invalid size (%1).", &[p_uint(size as u64)]));
    }
    if !(*h.add(16) == b'T' && *h.add(17) == b'-' && *h.add(18) == b'D' && *h.add(19) == b'B') {
        let text: &[u8] = if is_encrypted {
            b"header has invalid mnemonic. The file does not appear to be Realm file."
        } else {
            b"header has invalid mnemonic. The file is either not a Realm file, is an encrypted Realm file but no \
encryption key was supplied, or is corrupted."
        };
        header_exception(h, path, |s| crate::unicode::std_string_from_bytes(s, text));
    }
    let slot = header_slot(h);
    let mut top_ref = header_top_ref(h, slot);
    if slot == 0 && top_ref == u64::MAX {
        if size < HEADER + FOOTER {
            throw_invalid_database_built(path, |s| {
                format_to(
                    s,
                    c"file is in streaming format but too small (%1 bytes) to be a valid Realm.",
                    &[p_uint(size as u64)],
                )
            });
        }
        top_ref = *fld::<u64>(footer, 0);
        let cookie = *fld::<u64>(footer, 8);
        if cookie != FOOTER_MAGIC_COOKIE {
            throw_invalid_database_built(path, |s| {
                format_to(
                    s,
                    c"file is in streaming format but has an invalid footer cookie (%1). The file is probably truncated.",
                    &[p_uint(cookie)],
                )
            });
        }
    }
    if top_ref % 8 != 0 {
        header_exception(h, path, |s| crate::unicode::std_string_from_bytes(s, b"top ref is not aligned"));
    }
    if top_ref >= size as u64 {
        header_exception(h, path, |s| {
            format_to(
                s,
                c"top ref is outside of the file (size: %1, top_ref: %2). The file has probably been truncated.",
                &[p_uint(size as u64), p_uint(top_ref)],
            )
        });
    }
    top_ref as usize
}

/// `static ref_type read_and_validate_header(util::File&, const std::string&
/// path, size_t size, bool session_initiator, util::WriteObserver*)`
#[export_name = "_ZN5realm9SlabAlloc24read_and_validate_headerERNS_4util4FileERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEmbPNS1_13WriteObserverE"]
pub unsafe extern "C-unwind" fn read_and_validate_header(
    file: *mut u8,
    path: *const u8,
    size: usize,
    _session_initiator: i32,
    write_observer: *mut u8,
) -> usize {
    let mut result = 0usize;
    let result_ptr = &raw mut result;
    try_catch(
        realm_rs_slab_catch_validate,
        || {
            let mut map_header = LocalMap::new();
            mapbase_map(MapBase::from_ptr(map_header.ptr()), File::from_ptr(file), L::File_access_ReadOnly, HEADER, 0, write_observer);
            map_read_barrier(map_header.ptr(), 0, HEADER);
            let h = map_addr(map_header.ptr());
            let mut map_footer = LocalMap::new();
            let mut footer: *const u8 = ptr::null();
            if is_file_on_streaming_form(h) && size >= FOOTER + HEADER {
                let footer_ref = size - FOOTER;
                let footer_page_base = footer_ref & !(crate::file::page_size() - 1);
                let footer_offset = footer_ref - footer_page_base;
                {
                    let mut tmp = LocalMap::new();
                    mapbase_map(
                        MapBase::from_ptr(tmp.ptr()),
                        File::from_ptr(file),
                        L::File_access_ReadOnly,
                        FOOTER + footer_offset,
                        footer_page_base as i64,
                        write_observer,
                    );
                    mapbase_move_assign(MapBase::from_ptr(map_footer.ptr()), MapBase::from_ptr(tmp.ptr()));
                }
                map_read_barrier(map_footer.ptr(), footer_offset, FOOTER);
                footer = map_addr(map_footer.ptr()).add(footer_offset);
            }
            let encrypted = !file_get_encryption(File::from_ptr(file)).is_null();
            *result_ptr = validate_header(h, footer, size, path, encrypted);
            // The session-initiator checks of a streaming header are
            // REALM_ASSERT_EX (compiled out).
        },
        |kind, e| match kind {
            1 => throw_invalid_database_built(path, |s| {
                let what = exception_what(e);
                let w = core::slice::from_raw_parts(what, strlen(what));
                format_to(s, c"Realm file decryption failed (%1)", &[printable_str(w)])
            }),
            2 => {
                let what = exception_what(e);
                let w = core::slice::from_raw_parts(what, strlen(what));
                throw_invalid_database(w, path)
            }
            _ => throw_invalid_database(b"unknown error", path),
        },
    );
    result
}

// ---- attaching ----

/// `DetachGuard`: `detach()` unless released.
struct DetachGuard(*mut u8);
impl Drop for DetachGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { slab_alloc_detach(self.0, 0) }
        }
    }
}

/// `File::CloseGuard`: `close()` unless released.
struct CloseGuard(*mut u8);
impl Drop for CloseGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { file_close(File::from_ptr(self.0)) }
        }
    }
}

/// `bool align_filesize_for_mmap(ref_type top_ref, Config& cfg)`
#[export_name = "_ZN5realm9SlabAlloc23align_filesize_for_mmapEmRNS0_6ConfigE"]
pub unsafe extern "C-unwind" fn align_filesize_for_mmap(this: *mut u8, top_ref: usize, cfg: *mut u8) -> bool {
    if cfg_flag(cfg, L::SlabAlloc_Config_read_only) {
        return false;
    }
    let mut expected_size = usize::MAX;
    let mut size = file_get_size(File::from_ptr(m_file(this))) as usize;
    if top_ref != 0 {
        let mut top = stack_array(this);
        let a = top.ptr();
        a.init_from_ref(top_ref);
        // Group::get_logical_file_size(top)
        let logical_size = if a.is_attached() && a.size() > L::Group_s_file_size_ndx {
            (a.get(L::Group_s_file_size_ndx) >> 1) as usize
        } else {
            0
        };
        expected_size = round_up_to_page_size(logical_size);
    }
    if cfg_flag(cfg, L::SlabAlloc_Config_session_initiator)
        && expected_size < size
        && !cfg_flag(cfg, L::SlabAlloc_Config_read_only)
    {
        slab_alloc_detach(this, 1);
        file_resize(File::from_ptr(m_file(this)), expected_size as i64);
        file_close(File::from_ptr(m_file(this)));
        return true;
    }
    if size != round_up_to_page_size(size) {
        if cfg_flag(cfg, L::SlabAlloc_Config_session_initiator) || !cfg_flag(cfg, L::SlabAlloc_Config_is_shared) {
            size = round_up_to_page_size(size);
            slab_alloc_detach(this, 1);
            file_prealloc(File::from_ptr(m_file(this)), size as i64);
            file_close(File::from_ptr(m_file(this)));
            return true;
        }
        throw_retry();
    }
    false
}

unsafe extern "C" fn d_file_access_error(p: *mut u8) {
    crate::exceptions::FileAccessError::d1(p)
}

/// `ref_type attach_file(const std::string& path, Config& cfg, util::WriteObserver*)`
#[export_name = "_ZN5realm9SlabAlloc11attach_fileERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERNS0_6ConfigEPNS_4util13WriteObserverE"]
pub unsafe extern "C-unwind" fn attach_file(this: *mut u8, path: *const u8, cfg: *mut u8, write_observer: *mut u8) -> usize {
    ptr::copy_nonoverlapping(cfg, m_cfg(this), L::SlabAlloc_Config_SIZE);
    *m_write_observer(this) = write_observer;
    let read_only = cfg_flag(cfg, L::SlabAlloc_Config_read_only);
    let access = if read_only { L::File_access_ReadOnly } else { L::File_access_ReadWrite };
    let create = if read_only || cfg_flag(cfg, L::SlabAlloc_Config_no_create) {
        L::File_create_Never
    } else {
        L::File_create_Auto
    };
    set_read_only(this, read_only);
    let file = m_file(this);
    try_catch(
        realm_rs_slab_catch_file_access,
        || {
            let c = crate::serializer::s_ptr(path);
            file_open_internal(File::from_ptr(file), strlen(c), c, access, create, 0, ptr::null_mut());
        },
        |_, ex| {
            let errno = *fld::<i32>(ex, L::FileAccessError_m_errno);
            let path_bytes = crate::serializer::s_bytes(path);
            let mut msg = StdStringObj::new();
            crate::file::format_errno_into(
                &mut msg,
                c"Failed to open Realm file at path '%2': %1",
                errno,
                &[printable_str(path_bytes)],
            );
            if crate::exceptions::exception_code(&*ex.cast()) == crate::error_codes::code::PermissionDenied {
                let mut tmp = StdStringObj::new();
                let mode: &[u8] = if read_only { b"read" } else { b"read-write" };
                format_to(tmp.ptr(), c". Please use a path where your app has %1 permissions.", &[printable_str(mode)]);
                tmp.constructed(std_string_dispose);
                crate::serializer::s_append(msg.ptr(), crate::serializer::s_bytes(tmp.ptr()));
                tmp.destroy();
            }
            let pe = PendingException::new(L::FileAccessError_SIZE);
            let code = crate::exceptions::exception_code(&*ex.cast());
            let m = crate::serializer::s_bytes(msg.ptr());
            crate::exceptions::file_access_error_c1(
                pe.ptr(),
                code,
                m.len(),
                m.as_ptr(),
                path_bytes.len(),
                path_bytes.as_ptr(),
                *fld::<i32>(ex, L::FileAccessError_m_errno),
            );
            pe.throw(crate::exceptions::FileAccessError::TI.as_ptr().cast(), d_file_access_error)
        },
    );
    let mut fcg = CloseGuard(file);
    let mut physical_file_size = file_get_size(File::from_ptr(file));
    file_set_encryption_key(File::from_ptr(file), cfg_key(cfg));

    let raw_size = file_get_size(File::from_ptr(file));
    if raw_size < 0 {
        throw_invalid_database(b"Realm file too large", path);
    }
    let mut size = raw_size as usize;
    if cfg_flag(cfg, L::SlabAlloc_Config_clear_file_on_error) && cfg_flag(cfg, L::SlabAlloc_Config_session_initiator) {
        if size == 0 && physical_file_size != 0 {
            *cfg.add(L::SlabAlloc_Config_clear_file) = 1;
        } else if size > 0 {
            try_catch(
                realm_rs_slab_catch_invalid_database,
                || {
                    read_and_validate_header(file, path, size, 1, *m_write_observer(this));
                },
                |_, _| *cfg.add(L::SlabAlloc_Config_clear_file) = 1,
            );
        }
    }
    if cfg_flag(cfg, L::SlabAlloc_Config_clear_file) {
        file_resize(File::from_ptr(file), 0);
        size = 0;
        physical_file_size = 0;
    } else if !cfg_key(cfg).is_null() && size == 0 && physical_file_size != 0 {
        throw_invalid_database(b"Attempt to open unencrypted file with encryption key", path);
    }
    if size == 0 {
        if read_only {
            throw_invalid_database(b"Read-only access to empty Realm file", path);
        }
        file_prealloc(File::from_ptr(file), crate::file::page_size() as i64);
        file_write(File::from_ptr(file), 0, EMPTY_FILE_HEADER.as_ptr(), HEADER);
        let disable_sync =
            crate::disable_sync_to_disk::get_disable_sync_to_disk() || cfg_flag(cfg, L::SlabAlloc_Config_disable_sync);
        if !disable_sync {
            file_sync(File::from_ptr(file));
        }
        size = file_get_size(File::from_ptr(file)) as usize;
    }
    let _ = physical_file_size;

    let top_ref = read_and_validate_header(
        file,
        path,
        size,
        cfg_flag(cfg, L::SlabAlloc_Config_session_initiator) as i32,
        *m_write_observer(this),
    );
    *m_attach_mode(this) =
        if cfg_flag(cfg, L::SlabAlloc_Config_is_shared) { ATTACH_SHARED_FILE } else { ATTACH_UNSHARED_FILE };
    baseline(this).store(0, Ordering::SeqCst);
    *m_free_space_state(this) = FREE_SPACE_INVALID;

    let mut dg = DetachGuard(this);
    reset_free_space_tracking(this);
    if !cfg_key(cfg).is_null() && size != 0 && size != round_up_to_page_size(size) {
        size = round_up_to_page_size(size);
    }
    update_reader_view(this, size);
    let first = me_primary(v_start(m_mappings(this)));
    *m_data(this) = map_addr(first);
    map_read_barrier(first, 0, HEADER);
    dg.0 = ptr::null_mut();
    fcg.0 = ptr::null_mut();
    top_ref
}

/// `void convert_from_streaming_form(ref_type top_ref)`
#[export_name = "_ZN5realm9SlabAlloc27convert_from_streaming_formEm"]
pub unsafe extern "C-unwind" fn convert_from_streaming_form(this: *mut u8, top_ref: usize) {
    if !is_file_on_streaming_form(*m_data(this)) {
        return;
    }
    let mut w = LocalMap::new();
    mapbase_map(MapBase::from_ptr(w.ptr()), File::from_ptr(m_file(this)), L::File_access_ReadWrite, HEADER, 0, ptr::null_mut());
    let h = map_addr(w.ptr());
    map_read_barrier(w.ptr(), 0, HEADER);
    *fld::<u64>(h, L::SlabAlloc_Header_m_top_ref + 8) = top_ref as u64;
    *h.add(L::SlabAlloc_Header_m_file_format + 1) = *h.add(L::SlabAlloc_Header_m_file_format);
    map_write_barrier(w.ptr(), 0, HEADER);
    mapbase_sync(MapBase::from_ptr(w.ptr()));
    map_read_barrier(w.ptr(), 0, HEADER);
    *h.add(L::SlabAlloc_Header_m_flags) |= L::SlabAlloc_flags_SelectBit;
    map_write_barrier(w.ptr(), 0, HEADER);
    mapbase_sync(MapBase::from_ptr(w.ptr()));
    map_read_barrier(me_primary(v_start(m_mappings(this))), 0, HEADER);
}

/// `ref_type attach_buffer(const char* data, size_t size)`
#[export_name = "_ZN5realm9SlabAlloc13attach_bufferEPKcm"]
pub unsafe extern "C-unwind" fn attach_buffer(this: *mut u8, data: *const u8, size: usize) -> usize {
    let mut path = StdStringObj::new();
    crate::serializer::s_init_empty(path.ptr());
    path.constructed(std_string_dispose);
    let top_ref = validate_header_buffer(data, size, path.ptr());
    *m_data(this) = data as *mut u8;
    let size = align_size_to_section_boundary(size);
    baseline(this).store(size, Ordering::SeqCst);
    *m_attach_mode(this) = ATTACH_USERS_BUFFER;
    *m_translation_table_size(this) = 1;
    let p = operator_new_array(RT + 8);
    *(p as *mut usize) = 1;
    rt_init(p.add(8), data as *mut u8);
    ref_translation_ptr(this).store(p.add(8), Ordering::SeqCst);
    path.destroy();
    top_ref
}

/// `void init_in_memory_buffer()`
#[export_name = "_ZN5realm9SlabAlloc21init_in_memory_bufferEv"]
pub unsafe extern "C-unwind" fn init_in_memory_buffer(this: *mut u8) {
    *m_attach_mode(this) = ATTACH_HEAP;
    let b = v_emplace_back(m_virtual_file_buffer(this), MEMBUF, |e| membuf_construct(e, 64 * 1024 * 1024, 0));
    let data = *membuf_addr(b);
    *m_data(this) = data;
    *m_virtual_file_size(this) = HEADER;
    ptr::copy_nonoverlapping(EMPTY_FILE_HEADER.as_ptr(), data, HEADER);
    baseline(this).store(HEADER, Ordering::SeqCst);
    *m_translation_table_size(this) = 1;
    let p = operator_new_array(RT + 8);
    *(p as *mut usize) = 1;
    let t = p.add(8);
    rt_init(t, data);
    let back = v_back(m_virtual_file_buffer(this), MEMBUF);
    rt_lowest(t).store(*membuf_size(back), Ordering::SeqCst);
    ref_translation_ptr(this).store(t, Ordering::SeqCst);
}

/// `char* translate_memory_pos(ref_type) const noexcept`
#[export_name = "_ZNK5realm9SlabAlloc20translate_memory_posEm"]
pub unsafe extern "C" fn translate_memory_pos(this: *const u8, r#ref: usize) -> *mut u8 {
    let buf = v_at(m_virtual_file_buffer(this), MEMBUF, get_section_index(r#ref));
    (*membuf_addr(buf)).wrapping_add(r#ref.wrapping_sub(*membuf_start_ref(buf)))
}

/// `void attach_empty()`
#[export_name = "_ZN5realm9SlabAlloc12attach_emptyEv"]
pub unsafe extern "C-unwind" fn attach_empty(this: *mut u8) {
    *m_attach_mode(this) = ATTACH_OWNED_BUFFER;
    *m_data(this) = ptr::null_mut();
    let size = align_size_to_section_boundary(HEADER);
    baseline(this).store(size, Ordering::SeqCst);
    *m_translation_table_size(this) = 1;
    ref_translation_ptr(this).store(rt_new_array(1), Ordering::SeqCst);
}

/// `size_t get_total_size() const noexcept`
#[export_name = "_ZNK5realm9SlabAlloc14get_total_sizeEv"]
pub unsafe extern "C" fn get_total_size(this: *const u8) -> usize {
    let v = m_slabs(this);
    if v_len(v, SLAB) == 0 {
        baseline(this).load(Ordering::Relaxed)
    } else {
        *slab_ref_end(v_back(v, SLAB))
    }
}

/// `void reset_free_space_tracking()`
#[export_name = "_ZN5realm9SlabAlloc25reset_free_space_trackingEv"]
pub unsafe extern "C-unwind" fn reset_free_space_tracking(this: *mut u8) {
    let _cs = CriticalSection::enter(this);
    if *m_free_space_state(this) == FREE_SPACE_CLEAN {
        return;
    }
    rb_clear(m_free_read_only(this));
    let v = m_slabs(this);
    loop {
        let n = v_len(v, SLAB);
        if !(n > 1 || (n == 1 && *slab_size(v_start(v)) > MINIMAL_ALLOC)) {
            break;
        }
        *m_translation_table_size(this) -= 1;
        let last = v_back(v, SLAB);
        v_set_finish(v, last);
        slab_destroy(last);
    }
    rebuild_freelists_from_slab(this);
    *m_free_space_state(this) = FREE_SPACE_CLEAN;
    *m_commit_size(this) = 0;
}

/// A function-local `std::vector<MapEntry>`: elements destroyed and storage
/// freed when the scope ends.
struct LocalMapEntries([usize; 3]);
impl LocalMapEntries {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for LocalMapEntries {
    fn drop(&mut self) {
        unsafe {
            let v = self.ptr();
            for i in 0..v_len(v, MAPENTRY) {
                mapentry_destroy(v_at(v, MAPENTRY, i));
            }
            v_deallocate(v);
        }
    }
}

/// `void update_reader_view(size_t file_size)`
#[export_name = "_ZN5realm9SlabAlloc18update_reader_viewEm"]
pub unsafe extern "C-unwind" fn update_reader_view(this: *mut u8, file_size: usize) {
    let _lock = MutexGuard::lock(m_mapping_mutex(this));
    let old_baseline = baseline(this).load(Ordering::Relaxed);
    if file_size <= old_baseline {
        schedule_refresh_of_outdated_encrypted_pages(this);
        return;
    }
    let old_slab_base = align_size_to_section_boundary(old_baseline);
    let mut replace_last_mapping = false;
    let mut old_num_mappings = get_section_index(old_slab_base);

    if !is_in_memory(this) {
        let mappings = m_mappings(this);
        let file = m_file(this);
        let observer = *m_write_observer(this);
        let mut new_mappings = LocalMapEntries([0; 3]);
        let nm = new_mappings.ptr();
        if old_baseline < old_slab_base {
            let cur = v_back(mappings, MAPENTRY);
            let section_start_offset = get_section_base(old_num_mappings - 1);
            let section_size = SECTION_SIZE.min(file_size - section_start_offset);
            if !mapbase_try_extend_to_export(MapBase::from_ptr(me_primary(cur)), section_size) {
                replace_last_mapping = true;
                old_num_mappings -= 1;
            }
        }
        let new_slab_base = align_size_to_section_boundary(file_size);
        let num_mappings = get_section_index(new_slab_base);
        v_reserve(nm, MAPENTRY, num_mappings - old_num_mappings);
        for k in old_num_mappings..num_mappings {
            let section_start_offset = get_section_base(k);
            let section_size = SECTION_SIZE.min(file_size - section_start_offset);
            if section_size == SECTION_SIZE {
                let mut tmp = LocalMap::new();
                mapbase_map(
                    MapBase::from_ptr(tmp.ptr()),
                    File::from_ptr(file),
                    L::File_access_ReadOnly,
                    section_size,
                    section_start_offset as i64,
                    observer,
                );
                v_emplace_back(nm, MAPENTRY, |e| {
                    mapbase_move_c1(me_primary(e).cast(), MapBase::from_ptr(tmp.ptr()));
                    *fld::<usize>(e, L::SlabAlloc_MapEntry_lowest_possible_xover_offset) = 0;
                    mapbase_c1(me_xover(e).cast());
                });
            } else {
                let e = v_emplace_back(nm, MAPENTRY, |e| mapentry_construct(e));
                let mapping = me_primary(e);
                let reserved = mapbase_try_reserve(
                    MapBase::from_ptr(mapping),
                    File::from_ptr(file),
                    L::File_access_ReadOnly,
                    SECTION_SIZE,
                    section_start_offset as i64,
                    observer,
                );
                if reserved {
                    if !mapbase_try_extend_to_export(MapBase::from_ptr(mapping), section_size) {
                        throw_bad_alloc();
                    }
                } else {
                    mapbase_map(
                        MapBase::from_ptr(mapping),
                        File::from_ptr(file),
                        L::File_access_ReadOnly,
                        section_size,
                        section_start_offset as i64,
                        observer,
                    );
                }
            }
        }
        if replace_last_mapping {
            let cur = v_back(mappings, MAPENTRY);
            let youngest = *m_youngest_live_version(this);
            v_emplace_back(m_old_mappings(this), OLDMAP, |e| {
                *fld::<u64>(e, 0) = youngest;
                mapbase_move_c1(e.add(L::SlabAlloc_OldMapping_mapping).cast(), MapBase::from_ptr(me_primary(cur)));
            });
            let last = v_back(mappings, MAPENTRY);
            v_set_finish(mappings, last);
            mapentry_destroy(last);
            (*m_mapping_version(this)).fetch_add(1, Ordering::SeqCst);
        }
        for i in 0..v_len(nm, MAPENTRY) {
            let src = v_at(nm, MAPENTRY, i);
            v_emplace_back(mappings, MAPENTRY, |e| {
                mapbase_move_c1(me_primary(e).cast(), MapBase::from_ptr(me_primary(src)));
                *fld::<usize>(e, L::SlabAlloc_MapEntry_lowest_possible_xover_offset) =
                    *fld::<usize>(src, L::SlabAlloc_MapEntry_lowest_possible_xover_offset);
                mapbase_move_c1(me_xover(e).cast(), MapBase::from_ptr(me_xover(src)));
            });
        }
    }

    baseline(this).store(file_size, Ordering::Relaxed);
    let ref_start = align_size_to_section_boundary(file_size);
    let ref_displacement = ref_start.wrapping_sub(old_slab_base);
    if ref_displacement > 0 {
        let v = m_slabs(this);
        for i in 0..v_len(v, SLAB) {
            let e = v_at(v, SLAB, i);
            *slab_ref_end(e) = (*slab_ref_end(e)).wrapping_add(ref_displacement);
        }
    }
    rebuild_freelists_from_slab(this);
    rebuild_translations(this, replace_last_mapping as i32, old_num_mappings);
    schedule_refresh_of_outdated_encrypted_pages(this);
}

/// `void schedule_refresh_of_outdated_encrypted_pages()`
#[export_name = "_ZN5realm9SlabAlloc44schedule_refresh_of_outdated_encrypted_pagesEv"]
pub unsafe extern "C-unwind" fn schedule_refresh_of_outdated_encrypted_pages(this: *mut u8) {
    let enc = file_get_encryption(File::from_ptr(m_file(this)));
    if !enc.is_null() {
        crate::encrypted_file_mapping::encrypted_file_mark_data_as_possibly_stale(enc);
    }
}

/// `m_old_translations.emplace_back(version, count, translations)`.
unsafe fn push_old_translation(this: *mut u8, count: usize, translations: *mut u8) {
    let youngest = *m_youngest_live_version(this);
    v_emplace_back(m_old_translations(this), OLDRT, |e| {
        *fld::<u64>(e, 0) = youngest;
        *fld::<usize>(e, L::SlabAlloc_OldRefTranslation_translation_count) = count;
        *fld::<*mut u8>(e, L::SlabAlloc_OldRefTranslation_translations) = translations;
    });
}

/// `void extend_fast_mapping_with_slab(char* address)`
#[export_name = "_ZN5realm9SlabAlloc29extend_fast_mapping_with_slabEPc"]
pub unsafe extern "C-unwind" fn extend_fast_mapping_with_slab(this: *mut u8, address: *mut u8) {
    *m_translation_table_size(this) += 1;
    let n = *m_translation_table_size(this);
    let mut owner = RtOwner(rt_new_array(n));
    let new_fast_mapping = owner.0;
    let old = ref_translation_ptr(this).load(Ordering::SeqCst);
    for i in 0..n - 1 {
        rt_assign(new_fast_mapping.add(i * RT), old.add(i * RT));
    }
    push_old_translation(this, n - v_len(m_slabs(this), SLAB), ref_translation_ptr(this).load(Ordering::SeqCst));
    let last = new_fast_mapping.add((n - 1) * RT);
    *fld::<*mut u8>(last, L::RefTranslation_mapping_addr) = address;
    rt_lowest(last).store(SECTION_SIZE, Ordering::SeqCst);
    owner.0 = ptr::null_mut();
    ref_translation_ptr(this).store(new_fast_mapping, Ordering::SeqCst);
}

/// `void rebuild_translations(bool requires_new_translation, size_t old_num_sections)`
#[export_name = "_ZN5realm9SlabAlloc20rebuild_translationsEbm"]
pub unsafe extern "C-unwind" fn rebuild_translations(this: *mut u8, requires_new: i32, mut old_num_sections: usize) {
    let mut requires_new_translation = requires_new as u8 != 0;
    let free_space_size = v_len(m_slabs(this), SLAB);
    let in_memory = is_in_memory(this);
    let num_mappings =
        if in_memory { v_len(m_virtual_file_buffer(this), MEMBUF) } else { v_len(m_mappings(this), MAPENTRY) };
    if *m_translation_table_size(this) < num_mappings + free_space_size {
        requires_new_translation = true;
    }
    let mut table = ref_translation_ptr(this).load(Ordering::SeqCst);
    let mut owner = RtOwner(ptr::null_mut());
    if requires_new_translation {
        if *m_translation_table_size(this) != 0 {
            push_old_translation(
                this,
                *m_translation_table_size(this) - free_space_size,
                ref_translation_ptr(this).load(Ordering::SeqCst),
            );
        }
        *m_translation_table_size(this) = num_mappings + free_space_size;
        owner.0 = rt_new_array(*m_translation_table_size(this));
        table = owner.0;
        old_num_sections = 0;
    }
    for i in old_num_sections..num_mappings {
        let t = table.add(i * RT);
        if in_memory {
            *fld::<*mut u8>(t, L::RefTranslation_mapping_addr) =
                *membuf_addr(v_at(m_virtual_file_buffer(this), MEMBUF, i));
        } else {
            let pm = me_primary(v_at(m_mappings(this), MAPENTRY, i));
            *fld::<*mut u8>(t, L::RefTranslation_mapping_addr) = map_addr(pm);
            *fld::<*mut u8>(t, L::RefTranslation_encrypted_mapping) = map_encrypted_mapping(pm);
        }
    }
    for k in 0..free_space_size {
        let t = table.add((num_mappings + k) * RT);
        *fld::<*mut u8>(t, L::RefTranslation_mapping_addr) = *slab_addr(v_at(m_slabs(this), SLAB, k));
    }
    owner.0 = ptr::null_mut();
    ref_translation_ptr(this).store(table, Ordering::SeqCst);
}

/// `void get_or_add_xover_mapping(RefTranslation&, size_t index, size_t offset, size_t size)`
#[export_name = "_ZN5realm9SlabAlloc24get_or_add_xover_mappingERNS_9Allocator14RefTranslationEmmm"]
pub unsafe extern "C-unwind" fn get_or_add_xover_mapping(
    this: *mut u8,
    txl: *mut u8,
    index: usize,
    offset: usize,
    size: usize,
) {
    let page_size = crate::file::page_size();
    let _lock = MutexGuard::lock(m_mapping_mutex(this));
    if !rt_xover_addr(txl).load(Ordering::Relaxed).is_null() {
        return;
    }
    let map_entry = v_at(m_mappings(this), MAPENTRY, index);
    let xover = me_xover(map_entry);
    if !map_is_attached(xover) {
        let file_offset = get_section_base(index) + offset;
        let end_offset = file_offset + size;
        let mapping_file_offset = file_offset & !(page_size - 1);
        let minimal_mapping_size = end_offset - mapping_file_offset;
        let mut mapping = LocalMap::new();
        mapbase_map(
            MapBase::from_ptr(mapping.ptr()),
            File::from_ptr(m_file(this)),
            L::File_access_ReadOnly,
            minimal_mapping_size,
            mapping_file_offset as i64,
            *m_write_observer(this),
        );
        mapbase_move_assign(MapBase::from_ptr(xover), MapBase::from_ptr(mapping.ptr()));
    }
    *fld::<usize>(txl, L::RefTranslation_xover_mapping_base) = offset & !(page_size - 1);
    *fld::<*mut u8>(txl, L::RefTranslation_xover_encrypted_mapping) = map_encrypted_mapping(xover);
    rt_xover_addr(txl).store(map_addr(xover), Ordering::Release);
}

/// `void verify_old_translations(uint64_t)` (empty without `REALM_DEBUG`).
#[export_name = "_ZN5realm9SlabAlloc23verify_old_translationsEm"]
pub unsafe extern "C" fn verify_old_translations(_this: *mut u8, _youngest_live_version: u64) {}

/// `std::remove_if` + `erase(it, end())` over a member vector, with the
/// element type's move assignment and destructor.
unsafe fn erase_if(
    v: *mut u8,
    esz: usize,
    pred: impl Fn(*const u8) -> bool,
    move_assign: unsafe fn(*mut u8, *mut u8),
    destroy: unsafe fn(*mut u8),
) {
    let last = v_finish(v);
    let mut first = v_start(v);
    while first != last && !pred(first) {
        first = first.add(esz);
    }
    let mut result = first;
    if first != last {
        let mut it = first.add(esz);
        while it != last {
            if !pred(it) {
                move_assign(result, it);
                result = result.add(esz);
            }
            it = it.add(esz);
        }
    }
    if result != last {
        let mut p = result;
        while p != last {
            destroy(p);
            p = p.add(esz);
        }
        v_set_finish(v, result);
    }
}

unsafe fn old_mapping_move_assign(to: *mut u8, from: *mut u8) {
    *fld::<u64>(to, 0) = *fld::<u64>(from, 0);
    mapbase_move_assign(MapBase::from_ptr(to.add(L::SlabAlloc_OldMapping_mapping)), MapBase::from_ptr(from.add(L::SlabAlloc_OldMapping_mapping)));
}
unsafe fn old_mapping_destroy(e: *mut u8) {
    mapbase_d1(e.add(L::SlabAlloc_OldMapping_mapping).cast());
}
unsafe fn old_rt_move_assign(to: *mut u8, from: *mut u8) {
    *fld::<u64>(to, 0) = *fld::<u64>(from, 0);
    let c = L::SlabAlloc_OldRefTranslation_translation_count;
    *fld::<usize>(to, c) = *fld::<usize>(from, c);
    let t = L::SlabAlloc_OldRefTranslation_translations;
    let p = *fld::<*mut u8>(from, t);
    *fld::<*mut u8>(from, t) = ptr::null_mut();
    let old = *fld::<*mut u8>(to, t);
    *fld::<*mut u8>(to, t) = p;
    rt_delete_array(old);
}
unsafe fn old_rt_destroy(e: *mut u8) {
    rt_delete_array(*fld::<*mut u8>(e, L::SlabAlloc_OldRefTranslation_translations));
}

unsafe fn purge_old_mappings(this: *mut u8, oldest_live_version: u64, youngest_live_version: u64) {
    let _lock = MutexGuard::lock(m_mapping_mutex(this));
    let pred = |e: *const u8| *fld::<u64>(e, 0) < oldest_live_version;
    erase_if(m_old_mappings(this), OLDMAP, pred, old_mapping_move_assign, old_mapping_destroy);
    erase_if(m_old_translations(this), OLDRT, pred, old_rt_move_assign, old_rt_destroy);
    *m_youngest_live_version(this) = youngest_live_version;
}

/// `void purge_old_mappings(uint64_t oldest_live_version, uint64_t youngest_live_version)`
#[export_name = "_ZN5realm9SlabAlloc18purge_old_mappingsEmm"]
pub unsafe extern "C-unwind" fn purge_old_mappings_export(this: *mut u8, oldest: u64, youngest: u64) {
    purge_old_mappings(this, oldest, youngest)
}

/// `void init_mapping_management(uint64_t currently_live_version)`
#[export_name = "_ZN5realm9SlabAlloc23init_mapping_managementEm"]
pub unsafe extern "C" fn init_mapping_management(this: *mut u8, currently_live_version: u64) {
    *m_youngest_live_version(this) = currently_live_version;
}

/// `const Chunks& get_free_read_only() const`
#[export_name = "_ZNK5realm9SlabAlloc18get_free_read_onlyEv"]
pub unsafe extern "C-unwind" fn get_free_read_only(this: *const u8) -> *const u8 {
    if *m_free_space_state(this) == FREE_SPACE_INVALID {
        throw_invalid_free_space();
    }
    m_free_read_only(this)
}

/// `size_t find_section_in_range(size_t start_pos, size_t free_chunk_size, size_t request_size) const noexcept`
#[export_name = "_ZNK5realm9SlabAlloc21find_section_in_rangeEmmm"]
pub unsafe extern "C" fn find_section_in_range(
    _this: *const u8,
    start_pos: usize,
    free_chunk_size: usize,
    request_size: usize,
) -> usize {
    let end_of_block = start_pos.wrapping_add(free_chunk_size);
    let mut alloc_pos = start_pos;
    while alloc_pos.wrapping_add(request_size) <= end_of_block {
        let next_section_boundary = get_upper_section_boundary(alloc_pos);
        if alloc_pos.wrapping_add(request_size) <= next_section_boundary {
            return alloc_pos;
        }
        alloc_pos = next_section_boundary;
    }
    0
}

/// `void resize_file(size_t new_file_size)`
#[export_name = "_ZN5realm9SlabAlloc11resize_fileEm"]
pub unsafe extern "C-unwind" fn resize_file(this: *mut u8, new_file_size: usize) {
    if *m_attach_mode(this) == ATTACH_SHARED_FILE {
        file_prealloc(File::from_ptr(m_file(this)), new_file_size as i64);
        let disable_sync = crate::disable_sync_to_disk::get_disable_sync_to_disk()
            || cfg_flag(m_cfg(this), L::SlabAlloc_Config_disable_sync);
        if !disable_sync {
            file_sync(File::from_ptr(m_file(this)));
        }
    } else {
        let v = m_virtual_file_buffer(this);
        let mut current_size = 0usize;
        for i in 0..v_len(v, MEMBUF) {
            current_size = current_size.wrapping_add(*membuf_size(v_at(v, MEMBUF, i)));
        }
        if new_file_size > current_size {
            v_emplace_back(v, MEMBUF, |e| membuf_construct(e, 64 * 1024 * 1024, current_size));
        }
        *m_virtual_file_size(this) = new_file_size;
    }
}
