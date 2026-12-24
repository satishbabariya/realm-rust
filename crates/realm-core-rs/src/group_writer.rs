//! Port of `realm/group_writer.cpp`: the commit-time writer that places every
//! modified array node in free file space and then writes the free-lists and
//! the top array (`GroupWriter`), the memory-mapped write windows it writes
//! through (`WriteWindowMgr`, `WriteWindowMgr::MapWindow`), and the header
//! flip that makes a snapshot current (`GroupCommitter`).
//!
//! The free-space search decides where every node of every commit lands in
//! the file, so the `.realm` bytes depend on it directly. It keeps its
//! candidates in a `std::multimap<size_t, size_t>` (size -> position), and the
//! order of equal keys in that multimap decides which chunk is picked. The
//! multimap is therefore built here in libstdc++'s exact representation:
//! 48-byte nodes from `operator new`, the insert position of GCC 13's
//! `_M_emplace_equal`, and libstdc++'s own `_Rb_tree_insert_and_rebalance` /
//! `_Rb_tree_rebalance_for_erase`. The vectors grow by libstdc++'s rule
//! (`size + max(size, 1)`, `reserve` exact) and `std::sort` is libstdc++'s
//! introsort, because the heap allocation sequence during a commit can reach
//! the file through recycled heap bytes (see JOURNAL, "oracle heap leak").
//!
//! `GroupWriter` objects are built by db.cpp on its own stack and read through
//! the header-inline accessors (`set_versions`, `get_evacuation_limit`, ...),
//! so every member sits at the offset the layout probe measured.
//!
//! Release build: `REALM_ASSERT` / `REALM_ASSERT_3` are compiled out, and
//! `REALM_ASSERT_RELEASE[_EX]` call `util::terminate[_with_info]` with the
//! C++'s stringified condition. `REALM_DEBUG` is off, so `map_reachable` and
//! `dump` do not exist and `backdate`'s `is_referenced` is always false.
//! `SimulatedFailure::trigger` compiles to nothing.

use crate::abi::array::{construct_array_at, destroy_ref, stack_array, ArrayPtr};
use crate::abi::layout as L;
use crate::cxx::{noexcept, operator_new, PendingException, StdStringObj};
use core::ptr;

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn rb_insert_and_rebalance(left: bool, z: *mut u8, p: *mut u8, header: *mut u8);
    #[link_name = "_ZSt28_Rb_tree_rebalance_for_erasePSt18_Rb_tree_node_baseRS_"]
    fn rb_rebalance_for_erase(z: *mut u8, header: *mut u8) -> *mut u8;
    #[link_name = "_ZSt18_Rb_tree_incrementPSt18_Rb_tree_node_base"]
    fn rb_increment(n: *mut u8) -> *mut u8;

    #[link_name = "_ZNK5realm9SlabAlloc20translate_memory_posEm"]
    fn slab_translate_memory_pos(alloc: *const u8, r#ref: usize) -> *mut u8;
    #[link_name = "_ZNK5realm9SlabAlloc14get_total_sizeEv"]
    fn slab_get_total_size(alloc: *const u8) -> usize;
    #[link_name = "_ZNK5realm9SlabAlloc21find_section_in_rangeEmmm"]
    fn slab_find_section_in_range(alloc: *const u8, start: usize, chunk: usize, request: usize) -> usize;
    #[link_name = "_ZNK5realm5Group23get_file_format_versionEv"]
    fn group_get_file_format_version(g: *const u8) -> i32;

    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm5_impl15ArrayWriterBaseE"]
    static TI_ARRAY_WRITER_BASE: u8;
}

extern "C-unwind" {
    #[link_name = "_ZN5realm9SlabAlloc8get_fileEv"]
    fn slab_get_file(alloc: *mut u8) -> *mut u8;
    #[link_name = "_ZN5realm9SlabAlloc11resize_fileEm"]
    fn slab_resize_file(alloc: *mut u8, new_size: usize);
    #[link_name = "_ZN5realm9SlabAlloc26consolidate_free_read_onlyEv"]
    fn slab_consolidate_free_read_only(alloc: *mut u8) -> usize;
    #[link_name = "_ZNK5realm9SlabAlloc18get_free_read_onlyEv"]
    fn slab_get_free_read_only(alloc: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm9SlabAlloc28get_file_path_for_assertionsB5cxx11Ev"]
    fn slab_get_file_path_for_assertions(ret: *mut u8, alloc: *const u8) -> *mut u8;
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
}

use crate::array::{
    alloc_is_read_only, do_write_deep, do_write_shallow, ensure_minimum_width, get_byte_size, upper_bound_int,
    write_ref,
};
use crate::file::{
    barrier as file_barrier, get_size as file_get_size, mapbase_c1, mapbase_d1, mapbase_flush, mapbase_map,
    mapbase_sync, mapbase_unmap_export,
};
use crate::file_mapper::{do_encryption_read_barrier, do_encryption_write_barrier, round_up_to_page_size};

const _: () = assert!(
    L::StdVector_start == 0
        && L::StdVector_finish == 8
        && L::StdVector_end_of_storage == 16
        && L::RbTree_header == 8
        && L::RbTree_node_count == 40
        && L::RbNode_parent == 8
        && L::RbNode_left == 16
        && L::RbNode_right == 24
        && L::RbNode_value == 32
        && L::RbNodePairSizeT_SIZE == 48
        && L::VersionInfo_top_ref == 0
        && L::VersionInfo_logical_file_size == 8
        && L::VersionInfo_reachable_blocks == 16
        && L::GroupWriter_FreeSpaceEntry_SIZE == 24
        && L::GroupWriter_FreeSpaceEntry_ref == 0
        && L::GroupWriter_FreeSpaceEntry_size == 8
        && L::GroupWriter_FreeSpaceEntry_released_at_version == 16
        && L::FileMapChar_SIZE == L::MapBase_SIZE
        && L::Transaction_GROUP_BASE == 0
        && L::Array_header_size == 8
        && L::SlabAlloc_Header_m_top_ref == 0
);

const GROUP_WRITER_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/group_writer.cpp\0");

// ---- layout of the classes only group_writer.cpp defines ----

/// `class WriteWindowMgr::MapWindow { File::Map<char> m_map; ref_type
/// m_base_ref; size_t m_alignment; }` (64 bytes: `make_unique` asks for 0x40).
const MW_MAP: usize = 0;
const MW_BASE_REF: usize = L::FileMapChar_SIZE;
const MW_ALIGNMENT: usize = L::FileMapChar_SIZE + 8;
const MW_SIZE: usize = L::FileMapChar_SIZE + 16;
const _: () = assert!(MW_SIZE == 0x40);

/// `class InMemoryWriter : public _impl::ArrayWriterBase { GroupWriter&
/// m_owner; SlabAlloc& m_alloc; }` (24 bytes: `make_unique` asks for 0x18).
const IMW_OWNER: usize = 8;
const IMW_ALLOC: usize = 16;
const IMW_SIZE: usize = 24;

/// backdate()'s local `struct FreeList { Array positions, lengths, versions;
/// ref_type top_ref; ref_type logical_file_size; uint64_t version; bool
/// initialized; }` (368 bytes: `make_unique` asks for 0x170).
const FL_POSITIONS: usize = 0;
const FL_LENGTHS: usize = L::Array_SIZE;
const FL_VERSIONS: usize = 2 * L::Array_SIZE;
const FL_TOP_REF: usize = 3 * L::Array_SIZE;
const FL_LOGICAL_FILE_SIZE: usize = FL_TOP_REF + 8;
const FL_VERSION: usize = FL_TOP_REF + 16;
const FL_INITIALIZED: usize = FL_TOP_REF + 24;
const FL_SIZE: usize = FL_TOP_REF + 32;
const _: () = assert!(FL_SIZE == 0x170);

#[repr(C)]
#[derive(Clone, Copy)]
struct FreeSpaceEntry {
    r#ref: usize,
    size: usize,
    released_at_version: u64,
}
const FSE: usize = core::mem::size_of::<FreeSpaceEntry>();
const _: () = assert!(FSE == L::GroupWriter_FreeSpaceEntry_SIZE);

#[inline]
unsafe fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.add(off) as *mut T
}

// ---- RTTI and vtables (only group_writer.o emits them) ----

static TS_GROUP_WRITER: [u8; 22] = *b"N5realm11GroupWriterE\0";
static TS_IN_MEMORY_WRITER: [u8; 25] = *b"N5realm14InMemoryWriterE\0";

static TI_GROUP_WRITER: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_GROUP_WRITER.as_ptr()),
    Slot(&raw const TI_ARRAY_WRITER_BASE),
];
static TI_IN_MEMORY_WRITER: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_IN_MEMORY_WRITER.as_ptr()),
    Slot(&raw const TI_ARRAY_WRITER_BASE),
];

/// offset-to-top, typeinfo, D1, D0, `write_array`.
static GROUP_WRITER_VTABLE: [Slot; 5] = [
    Slot(ptr::null()),
    Slot(TI_GROUP_WRITER.as_ptr().cast()),
    Slot(group_writer_d1 as *const u8),
    Slot(group_writer_d0 as *const u8),
    Slot(group_writer_write_array as *const u8),
];
static IN_MEMORY_WRITER_VTABLE: [Slot; 5] = [
    Slot(ptr::null()),
    Slot(TI_IN_MEMORY_WRITER.as_ptr().cast()),
    Slot(in_memory_writer_d1 as *const u8),
    Slot(in_memory_writer_d0 as *const u8),
    Slot(in_memory_writer_write_array as *const u8),
];
const _: () = assert!(L::ArrayWriterBase_write_array_VSLOT == 16);

// ---- REALM_ASSERT_RELEASE[_EX] ----

#[repr(C)]
#[derive(Clone, Copy)]
struct Printable {
    kind: i32,
    _pad: u32,
    a: u64,
    b: u64,
}
const _: () = assert!(core::mem::size_of::<Printable>() == L::Printable_SIZE);

fn p_uint(v: u64) -> Printable {
    Printable { kind: L::Printable_Type_Uint, _pad: 0, a: v, b: 0 }
}
unsafe fn p_std_string(s: *const u8) -> Printable {
    Printable {
        kind: L::Printable_Type_String,
        _pad: 0,
        a: *fld::<usize>(s, L::StdString_len) as u64,
        b: *fld::<*const u8>(s, L::StdString_ptr) as u64,
    }
}

/// `REALM_ASSERT_RELEASE(c)` failure.
#[cold]
unsafe fn assert_release_failed(msg: &[u8], line: i64) -> ! {
    let mut empty = [0usize; 2];
    crate::terminate::terminate(msg.as_ptr(), GROUP_WRITER_CPP.as_ptr(), line, &mut empty)
}

/// `REALM_ASSERT_RELEASE_EX(c, ...)` failure.
#[cold]
unsafe fn assert_release_ex_failed(msg: &[u8], line: i64, names: &[u8], values: &[Printable]) -> ! {
    let mut list = [values.as_ptr() as usize, values.len()];
    crate::terminate::terminate_with_info(
        msg.as_ptr(),
        GROUP_WRITER_CPP.as_ptr(),
        line,
        names.as_ptr(),
        &mut list,
    )
}

#[cold]
unsafe fn assert_aligned_ex_failed(what: &[u8], names: &[u8], line: i64, v: usize) -> ! {
    assert_release_ex_failed(what, line, names, &[p_uint(v as u64)])
}

// ---- logging: `if (auto logger = m_group.get_logger()) logger->log(detail, ...)` ----
//
// `get_logger()` copies `db->m_logger` (a `shared_ptr`): the reference count
// goes up and down again, which nothing observes, so only the pointer is read.

unsafe fn transaction_logger(group: *const u8) -> *mut u8 {
    let db = *fld::<*const u8>(group, L::Transaction_db);
    *fld::<*mut u8>(db, L::DB_m_logger)
}

/// `Logger::log(Level, const char*, Params...)`: `log(m_category, ...)`, i.e.
/// `would_log(cat, level)` and then `do_log` (`format`, the virtual `do_log`,
/// the message's destructor).
unsafe fn logger_log(logger: *mut u8, level: i32, fmt: &core::ffi::CStr, args: &[Printable]) {
    let cat = *fld::<*const u8>(logger, L::Logger_m_category);
    let index = *fld::<usize>(cat, L::LogCategory_m_index);
    let levels = *fld::<*const i32>(logger, L::Logger_m_level_thresholds);
    let threshold =
        (*(levels.add(index) as *const core::sync::atomic::AtomicI32)).load(core::sync::atomic::Ordering::Relaxed);
    if level < threshold {
        return;
    }
    let mut msg = StdStringObj::new();
    crate::to_string::format(msg.ptr(), fmt.as_ptr().cast(), args.as_ptr().cast(), args.len());
    msg.constructed(crate::unicode::std_string_dispose);
    let vt = *(logger as *const *const u8);
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i32, *const u8) =
        core::mem::transmute(*(vt.add(L::Logger_do_log_VSLOT) as *const *const u8));
    f(logger, cat, level, msg.ptr());
    msg.destroy();
}

unsafe fn log_detail(group: *const u8, fmt: &core::ffi::CStr, args: &[Printable]) {
    let logger = transaction_logger(group);
    if !logger.is_null() {
        logger_log(logger, L::Logger_Level_detail, fmt, args);
    }
}

// ---- libstdc++ std::vector<T> over a raw 3-word object ----

#[inline]
unsafe fn v_start<T>(v: *const u8) -> *mut T {
    *fld::<*mut T>(v, L::StdVector_start)
}
#[inline]
unsafe fn v_finish<T>(v: *const u8) -> *mut T {
    *fld::<*mut T>(v, L::StdVector_finish)
}
#[inline]
unsafe fn v_eos<T>(v: *const u8) -> *mut T {
    *fld::<*mut T>(v, L::StdVector_end_of_storage)
}
#[inline]
unsafe fn v_len<T>(v: *const u8) -> usize {
    v_finish::<T>(v).offset_from(v_start::<T>(v)) as usize
}
#[inline]
unsafe fn v_set<T>(v: *mut u8, start: *mut T, finish: *mut T, eos: *mut T) {
    *fld::<*mut T>(v, L::StdVector_start) = start;
    *fld::<*mut T>(v, L::StdVector_finish) = finish;
    *fld::<*mut T>(v, L::StdVector_end_of_storage) = eos;
}

/// `_M_deallocate(start, eos - start)`.
#[inline]
unsafe fn v_deallocate<T>(v: *const u8) {
    let s = v_start::<u8>(v);
    if !s.is_null() {
        operator_delete(s, v_eos::<u8>(v).offset_from(s) as usize);
    }
}

/// `push_back` / `emplace_back` of a trivially copyable `T`: in place while
/// there is room, else `_M_realloc_insert` at the end (new capacity
/// `size + max(size, 1)` capped at `max_size()`; allocate, construct the new
/// element, relocate, free the old block).
unsafe fn v_push<T: Copy>(v: *mut u8, x: T) {
    let fin = v_finish::<T>(v);
    if fin != v_eos::<T>(v) {
        ptr::write(fin, x);
        *fld::<*mut T>(v, L::StdVector_finish) = fin.add(1);
        return;
    }
    let max = isize::MAX as usize / core::mem::size_of::<T>();
    let n = v_len::<T>(v);
    if max - n < 1 {
        throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
    }
    let mut len = n + if n > 1 { n } else { 1 };
    if len < n || len > max {
        len = max;
    }
    let new_start = if len != 0 { operator_new(len * core::mem::size_of::<T>()) as *mut T } else { ptr::null_mut() };
    ptr::write(new_start.add(n), x);
    let old = v_start::<T>(v);
    if n > 0 {
        ptr::copy_nonoverlapping(old, new_start, n);
    }
    v_deallocate::<T>(v);
    v_set(v, new_start, new_start.add(n + 1), new_start.add(len));
}

/// `reserve(n)`.
unsafe fn v_reserve<T>(v: *mut u8, n: usize) {
    let max = isize::MAX as usize / core::mem::size_of::<T>();
    if n > max {
        throw_length_error(c"vector::reserve".as_ptr().cast());
    }
    let cap = v_eos::<T>(v).offset_from(v_start::<T>(v)) as usize;
    if cap < n {
        let len = v_len::<T>(v);
        let new_start = operator_new(n * core::mem::size_of::<T>()) as *mut T;
        if len > 0 {
            ptr::copy_nonoverlapping(v_start::<T>(v), new_start, len);
        }
        v_deallocate::<T>(v);
        v_set(v, new_start, new_start.add(len), new_start.add(n));
    }
}

/// A function-local `std::vector<T>` of trivially destructible elements:
/// freed when the scope ends, also while a C++ exception unwinds.
struct LocalVec([usize; 3]);
impl LocalVec {
    fn new() -> Self {
        LocalVec([0; 3])
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for LocalVec {
    fn drop(&mut self) {
        unsafe { v_deallocate::<u8>(self.0.as_ptr().cast()) }
    }
}

// ---- libstdc++ std::multimap<size_t, size_t> / std::map over a raw object ----

#[inline]
unsafe fn rb_header(m: *mut u8) -> *mut u8 {
    m.add(L::RbTree_header)
}
#[inline]
unsafe fn rb_root(m: *const u8) -> *mut u8 {
    *fld::<*mut u8>(m, L::RbTree_header + L::RbNode_parent)
}
#[inline]
unsafe fn rb_begin(m: *const u8) -> *mut u8 {
    *fld::<*mut u8>(m, L::RbTree_header + L::RbNode_left)
}
#[inline]
unsafe fn rb_count(m: *const u8) -> usize {
    *fld::<usize>(m, L::RbTree_node_count)
}
#[inline]
unsafe fn n_left(n: *const u8) -> *mut u8 {
    *fld::<*mut u8>(n, L::RbNode_left)
}
#[inline]
unsafe fn n_right(n: *const u8) -> *mut u8 {
    *fld::<*mut u8>(n, L::RbNode_right)
}
/// `it->first`
#[inline]
unsafe fn n_key(n: *const u8) -> usize {
    *fld::<usize>(n, L::RbNode_value)
}
/// `it->second`
#[inline]
unsafe fn n_val(n: *const u8) -> usize {
    *fld::<usize>(n, L::RbNode_value + 8)
}

/// The empty tree a default-constructed `std::map` holds.
unsafe fn rb_init(m: *mut u8) {
    let h = rb_header(m);
    *fld::<u32>(h, L::RbNode_color) = L::RbNode_red as u32;
    *fld::<*mut u8>(h, L::RbNode_parent) = ptr::null_mut();
    *fld::<*mut u8>(h, L::RbNode_left) = h;
    *fld::<*mut u8>(h, L::RbNode_right) = h;
    *fld::<usize>(m, L::RbTree_node_count) = 0;
}

/// `multimap::emplace(key, value)` (`_M_emplace_equal`).
unsafe fn mm_emplace(m: *mut u8, key: usize, value: usize) -> *mut u8 {
    let z = operator_new(L::RbNodePairSizeT_SIZE);
    *fld::<usize>(z, L::RbNode_value) = key;
    *fld::<usize>(z, L::RbNode_value + 8) = value;
    let header = rb_header(m);
    let mut x = rb_root(m);
    let mut y = header;
    while !x.is_null() {
        y = x;
        x = if key < n_key(x) { n_left(x) } else { n_right(x) };
    }
    let insert_left = y == header || key < n_key(y);
    rb_insert_and_rebalance(insert_left, z, y, header);
    *fld::<usize>(m, L::RbTree_node_count) += 1;
    z
}

/// `multimap::erase(iterator)`.
unsafe fn mm_erase(m: *mut u8, it: *mut u8) {
    let y = rb_rebalance_for_erase(it, rb_header(m));
    operator_delete(y, L::RbNodePairSizeT_SIZE);
    *fld::<usize>(m, L::RbTree_node_count) -= 1;
}

/// `multimap::lower_bound(key)`.
unsafe fn mm_lower_bound(m: *mut u8, key: usize) -> *mut u8 {
    let mut x = rb_root(m);
    let mut y = rb_header(m);
    while !x.is_null() {
        if !(n_key(x) < key) {
            y = x;
            x = n_left(x);
        } else {
            x = n_right(x);
        }
    }
    y
}

/// `_Rb_tree<size_t, pair<const size_t, size_t>>::_M_erase(root)`.
unsafe fn mm_erase_subtree(mut x: *mut u8) {
    while !x.is_null() {
        mm_erase_subtree(n_right(x));
        let y = n_left(x);
        operator_delete(x, L::RbNodePairSizeT_SIZE);
        x = y;
    }
}

/// `_Rb_tree<uint64_t, pair<const uint64_t, VersionInfo>>::_M_erase(root)`:
/// each node's `VersionInfo::reachable_blocks` storage, then the node.
unsafe fn version_map_erase_subtree(mut x: *mut u8) {
    while !x.is_null() {
        version_map_erase_subtree(n_right(x));
        let y = n_left(x);
        v_deallocate::<u8>(x.add(L::RbNode_value + 8 + L::VersionInfo_reachable_blocks));
        operator_delete(x, L::RbNodeVersionInfo_SIZE);
        x = y;
    }
}

// ---- libstdc++ std::sort (introsort) on FreeSpaceEntry ----

const SORT_THRESHOLD: usize = 16;

unsafe fn fs_sort(first: *mut FreeSpaceEntry, n: usize, less: fn(&FreeSpaceEntry, &FreeSpaceEntry) -> bool) {
    if n == 0 {
        return;
    }
    let lg = 63 - (n as u64).leading_zeros() as usize;
    introsort_loop(first, n, lg * 2, less);
    // __final_insertion_sort
    if n > SORT_THRESHOLD {
        insertion_sort(first, SORT_THRESHOLD, less);
        for i in SORT_THRESHOLD..n {
            unguarded_linear_insert(first, i, less);
        }
    } else {
        insertion_sort(first, n, less);
    }
}

type Less = fn(&FreeSpaceEntry, &FreeSpaceEntry) -> bool;

unsafe fn introsort_loop(first: *mut FreeSpaceEntry, mut n: usize, mut depth: usize, less: Less) {
    while n > SORT_THRESHOLD {
        if depth == 0 {
            make_heap(first, n, less);
            sort_heap(first, n, less);
            return;
        }
        depth -= 1;
        let cut = unguarded_partition_pivot(first, n, less);
        introsort_loop(first.add(cut), n - cut, depth, less);
        n = cut;
    }
}

unsafe fn move_median_to_first(
    result: *mut FreeSpaceEntry,
    a: *mut FreeSpaceEntry,
    b: *mut FreeSpaceEntry,
    c: *mut FreeSpaceEntry,
    less: Less,
) {
    if less(&*a, &*b) {
        if less(&*b, &*c) {
            ptr::swap(result, b);
        } else if less(&*a, &*c) {
            ptr::swap(result, c);
        } else {
            ptr::swap(result, a);
        }
    } else if less(&*a, &*c) {
        ptr::swap(result, a);
    } else if less(&*b, &*c) {
        ptr::swap(result, c);
    } else {
        ptr::swap(result, b);
    }
}

unsafe fn unguarded_partition_pivot(first: *mut FreeSpaceEntry, n: usize, less: Less) -> usize {
    move_median_to_first(first, first.add(1), first.add(n / 2), first.add(n - 1), less);
    let pivot = first;
    let mut lo = 1usize;
    let mut hi = n;
    loop {
        while less(&*first.add(lo), &*pivot) {
            lo += 1;
        }
        hi -= 1;
        while less(&*pivot, &*first.add(hi)) {
            hi -= 1;
        }
        if !(lo < hi) {
            return lo;
        }
        ptr::swap(first.add(lo), first.add(hi));
        lo += 1;
    }
}

unsafe fn unguarded_linear_insert(first: *mut FreeSpaceEntry, last: usize, less: Less) {
    let val = *first.add(last);
    let mut l = last;
    let mut next = last - 1;
    while less(&val, &*first.add(next)) {
        *first.add(l) = *first.add(next);
        l = next;
        next = next.wrapping_sub(1);
    }
    *first.add(l) = val;
}

unsafe fn insertion_sort(first: *mut FreeSpaceEntry, n: usize, less: Less) {
    if n == 0 {
        return;
    }
    for i in 1..n {
        if less(&*first.add(i), &*first) {
            let val = *first.add(i);
            ptr::copy(first, first.add(1), i);
            *first = val;
        } else {
            unguarded_linear_insert(first, i, less);
        }
    }
}

unsafe fn push_heap(first: *mut FreeSpaceEntry, mut hole: usize, top: usize, value: FreeSpaceEntry, less: Less) {
    let mut parent = hole.wrapping_sub(1) / 2;
    while hole > top && less(&*first.add(parent), &value) {
        *first.add(hole) = *first.add(parent);
        hole = parent;
        parent = hole.wrapping_sub(1) / 2;
    }
    *first.add(hole) = value;
}

unsafe fn adjust_heap(first: *mut FreeSpaceEntry, mut hole: usize, len: usize, value: FreeSpaceEntry, less: Less) {
    let top = hole;
    let mut second = hole;
    while (second as isize) < (len as isize - 1) / 2 {
        second = 2 * (second + 1);
        if less(&*first.add(second), &*first.add(second - 1)) {
            second -= 1;
        }
        *first.add(hole) = *first.add(second);
        hole = second;
    }
    if len & 1 == 0 && second as isize == (len as isize - 2) / 2 {
        second = 2 * (second + 1);
        *first.add(hole) = *first.add(second - 1);
        hole = second - 1;
    }
    push_heap(first, hole, top, value, less);
}

unsafe fn make_heap(first: *mut FreeSpaceEntry, len: usize, less: Less) {
    if len < 2 {
        return;
    }
    let mut parent = (len - 2) / 2;
    loop {
        let v = *first.add(parent);
        adjust_heap(first, parent, len, v, less);
        if parent == 0 {
            return;
        }
        parent -= 1;
    }
}

unsafe fn sort_heap(first: *mut FreeSpaceEntry, mut len: usize, less: Less) {
    while len > 1 {
        len -= 1;
        let v = *first.add(len);
        *first.add(len) = *first;
        adjust_heap(first, 0, len, v, less);
    }
}

// ---- SlabAlloc / Group / Array inline helpers ----

/// `SlabAlloc::is_in_memory()`: `m_attach_mode == attach_Heap`.
#[inline]
unsafe fn slab_is_in_memory(alloc: *const u8) -> bool {
    *fld::<i32>(alloc, L::SlabAlloc_m_attach_mode) == L::SlabAlloc_attach_Heap
}

/// `SlabAlloc::align_size_to_section_boundary(size)`.
#[inline]
fn align_size_to_section_boundary(size: usize) -> usize {
    let shift = L::Allocator_section_shift as u32;
    let lower = (size >> shift) << shift;
    if size == lower {
        size
    } else {
        (1 + (size >> shift)) << shift
    }
}

/// `RefOrTagged::make_tagged(v)`.
#[inline]
fn make_tagged(v: u64) -> i64 {
    ((v << 1) | 1) as i64
}

/// `Array::write(out, deep, only_if_modified)` (inline).
unsafe fn array_write(a: ArrayPtr, out: *mut u8, deep: bool, only_if_modified: bool) -> usize {
    if only_if_modified && alloc_is_read_only(a.alloc_ptr(), a.r#ref()) {
        return a.r#ref();
    }
    if !deep || !a.has_refs() {
        return do_write_shallow(a.0, out);
    }
    do_write_deep(a.0, out, (only_if_modified) as u32)
}

#[inline]
unsafe fn gw_group(this: *const u8) -> *mut u8 {
    *fld::<*mut u8>(this, L::GroupWriter_m_group)
}
#[inline]
unsafe fn gw_alloc(this: *const u8) -> *mut u8 {
    *fld::<*mut u8>(this, L::GroupWriter_m_alloc)
}
#[inline]
unsafe fn group_top(group: *mut u8) -> ArrayPtr {
    ArrayPtr(group.add(L::Group_m_top))
}
#[inline]
unsafe fn group_alloc(group: *const u8) -> *mut u8 {
    *fld::<*mut u8>(group, L::Group_m_alloc)
}
#[inline]
unsafe fn free_positions(this: *mut u8) -> ArrayPtr {
    ArrayPtr(this.add(L::GroupWriter_m_free_positions))
}
#[inline]
unsafe fn free_lengths(this: *mut u8) -> ArrayPtr {
    ArrayPtr(this.add(L::GroupWriter_m_free_lengths))
}
#[inline]
unsafe fn free_versions(this: *mut u8) -> ArrayPtr {
    ArrayPtr(this.add(L::GroupWriter_m_free_versions))
}
#[inline]
unsafe fn size_map(this: *mut u8) -> *mut u8 {
    this.add(L::GroupWriter_m_size_map)
}
#[inline]
unsafe fn not_free_in_file(this: *mut u8) -> *mut u8 {
    this.add(L::GroupWriter_m_not_free_in_file)
}
#[inline]
unsafe fn under_evacuation(this: *mut u8) -> *mut u8 {
    this.add(L::GroupWriter_m_under_evacuation)
}
#[inline]
unsafe fn evacuation_progress(this: *mut u8) -> *mut u8 {
    this.add(L::GroupWriter_m_evacuation_progress)
}
macro_rules! gw_field {
    ($name:ident, $t:ty, $off:expr) => {
        #[inline]
        unsafe fn $name(this: *mut u8) -> *mut $t {
            fld::<$t>(this, $off)
        }
    };
}
gw_field!(m_current_version, u64, L::GroupWriter_m_current_version);
gw_field!(m_oldest_reachable_version, u64, L::GroupWriter_m_oldest_reachable_version);
gw_field!(m_any_new_unreachables, bool, L::GroupWriter_m_any_new_unreachables);
gw_field!(m_free_space_size, usize, L::GroupWriter_m_free_space_size);
gw_field!(m_locked_space_size, usize, L::GroupWriter_m_locked_space_size);
gw_field!(m_evacuation_limit, usize, L::GroupWriter_m_evacuation_limit);
gw_field!(m_backoff, i64, L::GroupWriter_m_backoff);
gw_field!(m_logical_size, usize, L::GroupWriter_m_logical_size);

/// `size_per_free_list_entry()` (header-inline).
#[inline]
unsafe fn size_per_free_list_entry(this: *mut u8) -> usize {
    (if *m_logical_size(this) < 0x8000000 { 8 } else { 16 }) + 8
}

// ======================================================================
// WriteWindowMgr::MapWindow
// ======================================================================

#[inline]
unsafe fn mw_map(this: *mut u8) -> *mut u8 {
    this.add(MW_MAP)
}
#[inline]
unsafe fn mw_base_ref(this: *const u8) -> usize {
    *fld::<usize>(this, MW_BASE_REF)
}
#[inline]
unsafe fn mw_encrypted_mapping(this: *const u8) -> *mut u8 {
    *fld::<*mut u8>(this, MW_MAP + L::MapBase_m_encrypted_mapping)
}

/// `bool MapWindow::matches(ref_type start_ref, size_t size)`
#[export_name = "_ZN5realm14WriteWindowMgr9MapWindow7matchesEmm"]
pub unsafe extern "C" fn map_window_matches(this: *mut u8, start_ref: usize, size: usize) -> bool {
    let base = mw_base_ref(this);
    if start_ref < base {
        return false;
    }
    // m_map.get_size(): `m_addr ? m_size : 0`
    let map_size = if (*fld::<*mut u8>(this, MW_MAP + L::MapBase_m_addr)).is_null() {
        0
    } else {
        *fld::<usize>(this, MW_MAP + L::MapBase_m_size)
    };
    if start_ref.wrapping_add(size) > base.wrapping_add(map_size) {
        return false;
    }
    true
}

/// `ref_type MapWindow::aligned_to_mmap_block(ref_type start_ref)`
#[export_name = "_ZN5realm14WriteWindowMgr9MapWindow21aligned_to_mmap_blockEm"]
pub unsafe extern "C" fn map_window_aligned_to_mmap_block(this: *mut u8, start_ref: usize) -> usize {
    let page_mask = (*fld::<usize>(this, MW_ALIGNMENT)).wrapping_sub(1);
    start_ref & !page_mask
}

/// `size_t MapWindow::get_window_size(util::File&, ref_type, size_t)`
#[export_name = "_ZN5realm14WriteWindowMgr9MapWindow15get_window_sizeERNS_4util4FileEmm"]
pub unsafe extern "C-unwind" fn map_window_get_window_size(
    this: *mut u8,
    f: *mut u8,
    start_ref: usize,
    size: usize,
) -> usize {
    let base = mw_base_ref(this);
    let alignment = *fld::<usize>(this, MW_ALIGNMENT);
    let mut window_size = start_ref.wrapping_add(size).wrapping_sub(base);
    if window_size < alignment {
        window_size = alignment;
    }
    let file_size = file_get_size(f) as usize;
    if window_size > file_size.wrapping_sub(base) {
        window_size = file_size.wrapping_sub(base);
    }
    window_size
}

/// `bool MapWindow::extends_to_match(util::File&, ref_type, size_t)`
#[export_name = "_ZN5realm14WriteWindowMgr9MapWindow16extends_to_matchERNS_4util4FileEmm"]
pub unsafe extern "C-unwind" fn map_window_extends_to_match(
    this: *mut u8,
    f: *mut u8,
    start_ref: usize,
    size: usize,
) -> bool {
    let aligned_ref = map_window_aligned_to_mmap_block(this, start_ref);
    if aligned_ref != mw_base_ref(this) {
        return false;
    }
    let window_size = map_window_get_window_size(this, f, start_ref, size);
    mapbase_sync(mw_map(this));
    mapbase_unmap_export(mw_map(this));
    mapbase_map(mw_map(this), f, L::File_access_ReadWrite, window_size, mw_base_ref(this) as i64, ptr::null_mut());
    true
}

/// `MapWindow::MapWindow(size_t alignment, util::File&, ref_type start_ref,
/// size_t size, util::WriteMarker*)`
#[export_name = "_ZN5realm14WriteWindowMgr9MapWindowC2EmRNS_4util4FileEmmPNS2_11WriteMarkerE"]
pub unsafe extern "C-unwind" fn map_window_c2(
    this: *mut u8,
    alignment: usize,
    f: *mut u8,
    start_ref: usize,
    size: usize,
    write_marker: *mut u8,
) {
    mapbase_c1(mw_map(this));
    // `m_map` is destroyed if the body throws.
    struct MapGuard(*mut u8);
    impl Drop for MapGuard {
        fn drop(&mut self) {
            unsafe { mapbase_d1(self.0) }
        }
    }
    let guard = MapGuard(mw_map(this));
    *fld::<usize>(this, MW_ALIGNMENT) = alignment;
    *fld::<usize>(this, MW_BASE_REF) = map_window_aligned_to_mmap_block(this, start_ref);
    let window_size = map_window_get_window_size(this, f, start_ref, size);
    mapbase_map(mw_map(this), f, L::File_access_ReadWrite, window_size, mw_base_ref(this) as i64, ptr::null_mut());
    let p = mw_encrypted_mapping(this);
    if !p.is_null() {
        // EncryptedFileMapping::set_marker (inline)
        *fld::<*mut u8>(p, L::EncryptedFileMapping_m_marker) = write_marker;
    }
    core::mem::forget(guard);
}

#[export_name = "_ZN5realm14WriteWindowMgr9MapWindowC1EmRNS_4util4FileEmmPNS2_11WriteMarkerE"]
pub unsafe extern "C-unwind" fn map_window_c1(
    this: *mut u8,
    alignment: usize,
    f: *mut u8,
    start_ref: usize,
    size: usize,
    write_marker: *mut u8,
) {
    map_window_c2(this, alignment, f, start_ref, size, write_marker)
}

/// `MapWindow::~MapWindow()` (noexcept): `m_map.sync(); m_map.unmap();`
/// then `~Map`.
#[export_name = "_ZN5realm14WriteWindowMgr9MapWindowD2Ev"]
pub unsafe extern "C" fn map_window_d2(this: *mut u8) {
    noexcept(|| {
        mapbase_sync(mw_map(this));
        mapbase_unmap_export(mw_map(this));
    });
    mapbase_d1(mw_map(this));
}

#[export_name = "_ZN5realm14WriteWindowMgr9MapWindowD1Ev"]
pub unsafe extern "C" fn map_window_d1(this: *mut u8) {
    map_window_d2(this)
}

/// `delete window` (unique_ptr<MapWindow>).
unsafe fn map_window_delete(w: *mut u8) {
    map_window_d2(w);
    operator_delete(w, MW_SIZE);
}

/// `void MapWindow::flush()`: `m_map.flush()`.
#[export_name = "_ZN5realm14WriteWindowMgr9MapWindow5flushEv"]
pub unsafe extern "C-unwind" fn map_window_flush(this: *mut u8) {
    mapbase_flush(mw_map(this), 0);
}

/// `void MapWindow::sync()`: `flush(); m_map.sync();`
#[export_name = "_ZN5realm14WriteWindowMgr9MapWindow4syncEv"]
pub unsafe extern "C-unwind" fn map_window_sync(this: *mut u8) {
    map_window_flush(this);
    mapbase_sync(mw_map(this));
}

/// `char* MapWindow::translate(ref_type)`
#[export_name = "_ZN5realm14WriteWindowMgr9MapWindow9translateEm"]
pub unsafe extern "C" fn map_window_translate(this: *mut u8, r#ref: usize) -> *mut u8 {
    let addr = *fld::<*mut u8>(this, MW_MAP + L::MapBase_m_addr);
    addr.wrapping_add(r#ref.wrapping_sub(mw_base_ref(this)))
}

/// `void MapWindow::encryption_read_barrier(void*, size_t)`:
/// `encryption_read_barrier_for_write(start, size, m_map.get_encrypted_mapping())`.
#[export_name = "_ZN5realm14WriteWindowMgr9MapWindow23encryption_read_barrierEPvm"]
pub unsafe extern "C-unwind" fn map_window_encryption_read_barrier(this: *mut u8, start: *mut u8, size: usize) {
    let m = mw_encrypted_mapping(this);
    if !m.is_null() {
        do_encryption_read_barrier(start, size, m, 1);
    }
}

/// `void MapWindow::encryption_write_barrier(void*, size_t)`
#[export_name = "_ZN5realm14WriteWindowMgr9MapWindow24encryption_write_barrierEPvm"]
pub unsafe extern "C-unwind" fn map_window_encryption_write_barrier(this: *mut u8, start: *mut u8, size: usize) {
    let m = mw_encrypted_mapping(this);
    if !m.is_null() {
        do_encryption_write_barrier(start, size, m);
    }
}

// ======================================================================
// WriteWindowMgr
// ======================================================================

#[inline]
unsafe fn wm_windows(this: *mut u8) -> *mut u8 {
    this.add(L::WriteWindowMgr_m_map_windows)
}

/// `WriteWindowMgr::WriteWindowMgr(SlabAlloc&, Durability, WriteMarker*)`
#[export_name = "_ZN5realm14WriteWindowMgrC2ERNS_9SlabAllocENS_9DBOptions10DurabilityEPNS_4util11WriteMarkerE"]
pub unsafe extern "C-unwind" fn write_window_mgr_c2(this: *mut u8, alloc: *mut u8, dura: i32, write_marker: *mut u8) {
    *fld::<*mut u8>(this, L::WriteWindowMgr_m_alloc) = alloc;
    *fld::<u16>(this, L::WriteWindowMgr_m_durability) = dura as u16;
    v_set::<u8>(wm_windows(this), ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    *fld::<*mut u8>(this, L::WriteWindowMgr_m_write_marker) = write_marker;
    v_reserve::<*mut u8>(wm_windows(this), L::WriteWindowMgr_num_map_windows);
    // 64-bit address space: one window covering the whole file.
    let mut total_size = slab_get_total_size(alloc);
    let mut wanted_size: usize = 1;
    while total_size != 0 {
        total_size >>= 1;
        wanted_size <<= 1;
    }
    if wanted_size < 1024 * 1024 {
        wanted_size = 1024 * 1024;
    }
    *fld::<usize>(this, L::WriteWindowMgr_m_window_alignment) = wanted_size;
}

#[export_name = "_ZN5realm14WriteWindowMgrC1ERNS_9SlabAllocENS_9DBOptions10DurabilityEPNS_4util11WriteMarkerE"]
pub unsafe extern "C-unwind" fn write_window_mgr_c1(this: *mut u8, alloc: *mut u8, dura: i32, write_marker: *mut u8) {
    write_window_mgr_c2(this, alloc, dura, write_marker)
}

/// `~WriteWindowMgr()` (implicit): `~vector<unique_ptr<MapWindow>>`.
unsafe fn write_window_mgr_destroy(this: *mut u8) {
    let v = wm_windows(this);
    let mut p = v_start::<*mut u8>(v);
    let end = v_finish::<*mut u8>(v);
    while p != end {
        if !(*p).is_null() {
            map_window_delete(*p);
        }
        p = p.add(1);
    }
    v_deallocate::<u8>(v);
}

/// `void WriteWindowMgr::flush_all_mappings()`
#[export_name = "_ZN5realm14WriteWindowMgr18flush_all_mappingsEv"]
pub unsafe extern "C-unwind" fn write_window_mgr_flush_all_mappings(this: *mut u8) {
    let v = wm_windows(this);
    let mut p = v_start::<*mut u8>(v);
    let end = v_finish::<*mut u8>(v);
    while p != end {
        map_window_flush(*p);
        p = p.add(1);
    }
}

/// `void WriteWindowMgr::sync_all_mappings()`
#[export_name = "_ZN5realm14WriteWindowMgr17sync_all_mappingsEv"]
pub unsafe extern "C-unwind" fn write_window_mgr_sync_all_mappings(this: *mut u8) {
    if *fld::<u16>(this, L::WriteWindowMgr_m_durability) as i32 == L::Durability_Unsafe {
        return;
    }
    let v = wm_windows(this);
    let mut p = v_start::<*mut u8>(v);
    let end = v_finish::<*mut u8>(v);
    while p != end {
        map_window_sync(*p);
        p = p.add(1);
    }
}

/// `MapWindow* WriteWindowMgr::get_window(ref_type start_ref, size_t size)`
#[export_name = "_ZN5realm14WriteWindowMgr10get_windowEmm"]
pub unsafe extern "C-unwind" fn write_window_mgr_get_window(this: *mut u8, start_ref: usize, size: usize) -> *mut u8 {
    let alloc = *fld::<*mut u8>(this, L::WriteWindowMgr_m_alloc);
    let v = wm_windows(this);
    let begin = v_start::<*mut u8>(v);
    let n = v_len::<*mut u8>(v);
    // std::find_if: `matches(...) || extends_to_match(m_alloc.get_file(), ...)`
    for i in 0..n {
        let w = *begin.add(i);
        if map_window_matches(w, start_ref, size) || map_window_extends_to_match(w, slab_get_file(alloc), start_ref, size)
        {
            // std::rotate(begin, match, match + 1): move it to the front.
            ptr::copy(begin, begin.add(1), i);
            *begin = w;
            return *begin;
        }
    }
    // no window found, make room for a new one at the top
    if n == L::WriteWindowMgr_num_map_windows {
        let last = *begin.add(n - 1);
        map_window_flush(last);
        // pop_back(): ~unique_ptr
        *fld::<*mut *mut u8>(v, L::StdVector_finish) = begin.add(n - 1);
        map_window_delete(last);
    }
    let alignment = *fld::<usize>(this, L::WriteWindowMgr_m_window_alignment);
    let marker = *fld::<*mut u8>(this, L::WriteWindowMgr_m_write_marker);
    let f = slab_get_file(alloc);
    // std::make_unique<MapWindow>(...): the storage is freed if the
    // constructor throws.
    let w = operator_new(MW_SIZE);
    struct NewGuard(*mut u8);
    impl Drop for NewGuard {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, MW_SIZE) }
        }
    }
    let g = NewGuard(w);
    map_window_c2(w, alignment, f, start_ref, size, marker);
    core::mem::forget(g);
    vector_insert_front(v, w);
    *v_start::<*mut u8>(v)
}

/// `m_map_windows.insert(m_map_windows.begin(), std::move(new_window))`.
/// The constructor reserved `num_map_windows` slots and `get_window` pops one
/// before inserting into a full cache, so this never reallocates in practice;
/// the reallocating path is `_M_realloc_insert` at the front.
unsafe fn vector_insert_front(v: *mut u8, w: *mut u8) {
    let start = v_start::<*mut u8>(v);
    let fin = v_finish::<*mut u8>(v);
    if fin != v_eos::<*mut u8>(v) {
        let n = fin.offset_from(start) as usize;
        ptr::copy(start, start.add(1), n);
        *start = w;
        *fld::<*mut *mut u8>(v, L::StdVector_finish) = fin.add(1);
        return;
    }
    let n = v_len::<*mut u8>(v);
    let max = isize::MAX as usize / 8;
    if max - n < 1 {
        // The new window is owned by the moved-from unique_ptr argument,
        // which the C++ destroys while unwinding.
        struct Own(*mut u8);
        impl Drop for Own {
            fn drop(&mut self) {
                unsafe { map_window_delete(self.0) }
            }
        }
        let _own = Own(w);
        throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
    }
    let mut len = n + if n > 1 { n } else { 1 };
    if len < n || len > max {
        len = max;
    }
    let new_start = operator_new(len * 8) as *mut *mut u8;
    *new_start = w;
    ptr::copy_nonoverlapping(start, new_start.add(1), n);
    v_deallocate::<u8>(v);
    v_set(v, new_start, new_start.add(n + 1), new_start.add(len));
}

// ======================================================================
// GroupCommitter
// ======================================================================

/// `GroupCommitter::GroupCommitter(Transaction&, Durability, WriteMarker*)`
#[export_name = "_ZN5realm14GroupCommitterC2ERNS_11TransactionENS_9DBOptions10DurabilityEPNS_4util11WriteMarkerE"]
pub unsafe extern "C-unwind" fn group_committer_c2(this: *mut u8, group: *mut u8, dura: i32, write_marker: *mut u8) {
    let alloc = group_alloc(group);
    *fld::<*mut u8>(this, L::GroupCommitter_m_group) = group;
    *fld::<*mut u8>(this, L::GroupCommitter_m_alloc) = alloc;
    *fld::<u16>(this, L::GroupCommitter_m_durability) = dura as u16;
    write_window_mgr_c2(this.add(L::GroupCommitter_m_window_mgr), alloc, dura, write_marker);
}

#[export_name = "_ZN5realm14GroupCommitterC1ERNS_11TransactionENS_9DBOptions10DurabilityEPNS_4util11WriteMarkerE"]
pub unsafe extern "C-unwind" fn group_committer_c1(this: *mut u8, group: *mut u8, dura: i32, write_marker: *mut u8) {
    group_committer_c2(this, group, dura, write_marker)
}

/// `GroupCommitter::~GroupCommitter() = default`
#[export_name = "_ZN5realm14GroupCommitterD2Ev"]
pub unsafe extern "C" fn group_committer_d2(this: *mut u8) {
    write_window_mgr_destroy(this.add(L::GroupCommitter_m_window_mgr));
}

#[export_name = "_ZN5realm14GroupCommitterD1Ev"]
pub unsafe extern "C" fn group_committer_d1(this: *mut u8) {
    group_committer_d2(this)
}

/// `void GroupCommitter::commit(ref_type new_top_ref)`
#[export_name = "_ZN5realm14GroupCommitter6commitEm"]
pub unsafe extern "C-unwind" fn group_committer_commit(this: *mut u8, new_top_ref: usize) {
    let mgr = this.add(L::GroupCommitter_m_window_mgr);
    let window = write_window_mgr_get_window(mgr, 0, L::SlabAlloc_Header_SIZE);
    let file_header = map_window_translate(window, 0);
    map_window_encryption_read_barrier(window, file_header, L::SlabAlloc_Header_SIZE);

    let old_flags = *file_header.add(L::SlabAlloc_Header_m_flags);
    let new_flags = old_flags ^ L::SlabAlloc_flags_SelectBit;
    let slot_selector = if new_flags & L::SlabAlloc_flags_SelectBit != 0 { 1usize } else { 0 };

    let file_format_version = group_get_file_format_version(*fld::<*const u8>(this, L::GroupCommitter_m_group));
    let ff = file_header.add(L::SlabAlloc_Header_m_file_format + slot_selector);
    if file_format_version as u8 != *ff {
        *ff = file_format_version as u8;
    }

    let disable_sync = crate::disable_sync_to_disk::get_disable_sync_to_disk()
        || *fld::<u16>(this, L::GroupCommitter_m_durability) as i32 == L::Durability_Unsafe;
    *(file_header.add(L::SlabAlloc_Header_m_top_ref) as *mut u64).add(slot_selector) = new_top_ref as u64;

    map_window_encryption_write_barrier(window, file_header, L::SlabAlloc_Header_SIZE);
    write_window_mgr_flush_all_mappings(mgr);
    let alloc = *fld::<*mut u8>(this, L::GroupCommitter_m_alloc);
    if !disable_sync {
        write_window_mgr_sync_all_mappings(mgr);
        file_barrier(slab_get_file(alloc));
    }

    map_window_encryption_read_barrier(window, file_header, L::SlabAlloc_Header_SIZE);
    *file_header.add(L::SlabAlloc_Header_m_flags) = new_flags;

    map_window_encryption_write_barrier(window, file_header.add(L::SlabAlloc_Header_m_flags), 1);
    map_window_flush(window);
    if !disable_sync {
        map_window_sync(window);
        file_barrier(slab_get_file(alloc));
    }
}

// ======================================================================
// InMemoryWriter
// ======================================================================

unsafe extern "C" fn in_memory_writer_d1(_this: *mut u8) {}

unsafe extern "C" fn in_memory_writer_d0(this: *mut u8) {
    operator_delete(this, IMW_SIZE);
}

/// `ref_type InMemoryWriter::write_array(const char*, size_t, uint32_t)`
unsafe extern "C-unwind" fn in_memory_writer_write_array(this: *mut u8, data: *const u8, size: usize, checksum: u32) -> usize {
    let owner = *fld::<*mut u8>(this, IMW_OWNER);
    let pos = group_writer_get_free_space(owner, size);
    let dest_addr = slab_translate_memory_pos(*fld::<*const u8>(this, IMW_ALLOC), pos);
    if !(!dest_addr.is_null() && (dest_addr as usize & 7) == 0) {
        assert_release_failed(
            b"Assertion failed: dest_addr && (reinterpret_cast<size_t>(dest_addr) & 7) == 0\0",
            50,
        );
    }
    ptr::copy_nonoverlapping(&checksum as *const u32 as *const u8, dest_addr, 4);
    ptr::copy_nonoverlapping(data.add(4), dest_addr.add(4), size - 4);
    pos
}

// ======================================================================
// GroupWriter
// ======================================================================

/// `GroupWriter::GroupWriter(Transaction&, Durability, WriteMarker*)`
#[export_name = "_ZN5realm11GroupWriterC2ERNS_11TransactionENS_9DBOptions10DurabilityEPNS_4util11WriteMarkerE"]
pub unsafe extern "C-unwind" fn group_writer_c2(this: *mut u8, group: *mut u8, dura: i32, write_marker: *mut u8) {
    *(this as *mut *const u8) = GROUP_WRITER_VTABLE.as_ptr().add(2).cast();
    let alloc = group_alloc(group);
    *fld::<*mut u8>(this, L::GroupWriter_m_group) = group;
    *fld::<*mut u8>(this, L::GroupWriter_m_alloc) = alloc;
    *fld::<u16>(this, L::GroupWriter_m_durability) = dura as u16;
    write_window_mgr_c2(this.add(L::GroupWriter_m_window_mgr), alloc, dura, write_marker);

    let vt = (&raw const crate::abi::array::ARRAY_VTABLE).cast::<u8>();
    for off in [L::GroupWriter_m_free_positions, L::GroupWriter_m_free_lengths, L::GroupWriter_m_free_versions] {
        construct_array_at(this.add(off), vt.add(L::Array_VT_NODE), vt.add(L::Array_VT_PARENT), alloc);
    }
    *m_current_version(this) = 0;
    *m_oldest_reachable_version(this) = 0;
    rb_init(this.add(L::GroupWriter_m_top_ref_map));
    *m_any_new_unreachables(this) = false;
    *m_free_space_size(this) = 0;
    *m_locked_space_size(this) = 0;
    *m_evacuation_limit(this) = 0;
    *m_backoff(this) = 0;
    *m_logical_size(this) = 0;
    v_set::<u8>(not_free_in_file(this), ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    v_set::<u8>(under_evacuation(this), ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    rb_init(size_map(this));
    v_set::<u8>(evacuation_progress(this), ptr::null_mut(), ptr::null_mut(), ptr::null_mut());

    // If the body throws, the members are destroyed (all but the window
    // manager are still empty).
    struct CtorGuard(*mut u8);
    impl Drop for CtorGuard {
        fn drop(&mut self) {
            unsafe { group_writer_destroy_members(self.0) }
        }
    }
    let guard = CtorGuard(this);

    let top = group_top(group);
    *m_logical_size(this) = ((top.get(L::Group_s_file_size_ndx) as u64) >> 1) as usize;

    // When we make a commit, we will at least need room for the version
    while top.size() <= L::Group_s_version_ndx {
        top.add(0);
    }

    let fp = free_positions(this);
    let fl = free_lengths(this);
    let fv = free_versions(this);
    let top_parent = top.as_array_parent();
    fp.set_parent(top_parent, L::Group_s_free_pos_ndx);
    fl.set_parent(top_parent, L::Group_s_free_size_ndx);
    fv.set_parent(top_parent, L::Group_s_free_version_ndx);

    /// `_impl::DestroyGuard<Array>`: destroy the new array if
    /// `update_parent` throws.
    struct DestroyGuard(ArrayPtr);
    impl Drop for DestroyGuard {
        fn drop(&mut self) {
            unsafe { self.0.destroy() }
        }
    }

    let free_positions_ref = fp.get_ref_from_parent();
    if free_positions_ref != 0 {
        fp.init_from_ref(free_positions_ref);
    } else {
        fp.create(L::NodeHeader_type_Normal, false);
        let dg = DestroyGuard(fp);
        fp.update_parent();
        core::mem::forget(dg);
    }

    let r = fl.get_ref_from_parent();
    if r != 0 {
        fl.init_from_ref(r);
        if fp.size() != fl.size() {
            assert_release_ex_failed(
                b"Assertion failed: m_free_positions.size() == m_free_lengths.size()\0",
                275,
                b"(top.get_ref(), m_free_positions.size(), m_free_lengths.size())\0",
                &[p_uint(top.r#ref() as u64), p_uint(fp.size() as u64), p_uint(fl.size() as u64)],
            );
        }
    } else {
        fl.create(L::NodeHeader_type_Normal, false);
        let dg = DestroyGuard(fl);
        fl.update_parent();
        core::mem::forget(dg);
    }

    let initial_version: u64 = 0;
    let r = fv.get_ref_from_parent();
    if r != 0 {
        fv.init_from_ref(r);
        if fv.size() != fl.size() {
            assert_release_ex_failed(
                b"Assertion failed: m_free_versions.size() == m_free_lengths.size()\0",
                291,
                b"(top.get_ref(), m_free_versions.size(), m_free_lengths.size())\0",
                &[p_uint(top.r#ref() as u64), p_uint(fv.size() as u64), p_uint(fl.size() as u64)],
            );
        }
    } else {
        let value = initial_version as i64;
        top.set(6, (1 + 2 * initial_version) as i64);
        let n = fp.size();
        fv.create_sized(L::NodeHeader_type_Normal, false, n, value);
        let dg = DestroyGuard(fv);
        fv.update_parent();
        core::mem::forget(dg);
    }
    *m_evacuation_limit(this) = 0;
    *m_backoff(this) = 0;
    core::mem::forget(guard);
}

#[export_name = "_ZN5realm11GroupWriterC1ERNS_11TransactionENS_9DBOptions10DurabilityEPNS_4util11WriteMarkerE"]
pub unsafe extern "C-unwind" fn group_writer_c1(this: *mut u8, group: *mut u8, dura: i32, write_marker: *mut u8) {
    group_writer_c2(this, group, dura, write_marker)
}

/// The members' destructors, in reverse declaration order (the `Array`
/// destructors are empty).
unsafe fn group_writer_destroy_members(this: *mut u8) {
    v_deallocate::<u8>(evacuation_progress(this));
    mm_erase_subtree(rb_root(size_map(this)));
    v_deallocate::<u8>(under_evacuation(this));
    v_deallocate::<u8>(not_free_in_file(this));
    version_map_erase_subtree(rb_root(this.add(L::GroupWriter_m_top_ref_map)));
    write_window_mgr_destroy(this.add(L::GroupWriter_m_window_mgr));
}

/// `GroupWriter::~GroupWriter() = default`
#[export_name = "_ZN5realm11GroupWriterD2Ev"]
pub unsafe extern "C" fn group_writer_d2(this: *mut u8) {
    *(this as *mut *const u8) = GROUP_WRITER_VTABLE.as_ptr().add(2).cast();
    group_writer_destroy_members(this);
}

#[export_name = "_ZN5realm11GroupWriterD1Ev"]
pub unsafe extern "C" fn group_writer_d1(this: *mut u8) {
    group_writer_d2(this)
}

#[export_name = "_ZN5realm11GroupWriterD0Ev"]
pub unsafe extern "C" fn group_writer_d0(this: *mut u8) {
    group_writer_d2(this);
    operator_delete(this, L::GroupWriter_SIZE);
}

/// `void GroupWriter::sync_according_to_durability()`
#[export_name = "_ZN5realm11GroupWriter28sync_according_to_durabilityEv"]
pub unsafe extern "C-unwind" fn group_writer_sync_according_to_durability(this: *mut u8) {
    let mgr = this.add(L::GroupWriter_m_window_mgr);
    let d = *fld::<u16>(this, L::GroupWriter_m_durability) as i32;
    if d == L::Durability_Full || d == L::Durability_Unsafe {
        write_window_mgr_sync_all_mappings(mgr);
    } else if d == L::Durability_MemOnly {
        write_window_mgr_flush_all_mappings(mgr);
    }
}

/// `size_t GroupWriter::get_file_size() const noexcept`:
/// `m_alloc.get_file_size()` (inline).
#[export_name = "_ZNK5realm11GroupWriter13get_file_sizeEv"]
pub unsafe extern "C" fn group_writer_get_file_size(this: *const u8) -> usize {
    let alloc = gw_alloc(this);
    if *fld::<i32>(alloc, L::SlabAlloc_m_attach_mode) == L::SlabAlloc_attach_SharedFile {
        noexcept(|| file_get_size(alloc.add(L::SlabAlloc_m_file)) as usize)
    } else {
        *fld::<usize>(alloc, L::SlabAlloc_m_virtual_file_size)
    }
}

// ---- backdate ----

unsafe fn fl_positions(f: *mut u8) -> ArrayPtr {
    ArrayPtr(f.add(FL_POSITIONS))
}
unsafe fn fl_lengths(f: *mut u8) -> ArrayPtr {
    ArrayPtr(f.add(FL_LENGTHS))
}
unsafe fn fl_versions(f: *mut u8) -> ArrayPtr {
    ArrayPtr(f.add(FL_VERSIONS))
}

/// backdate()'s `std::vector<std::unique_ptr<FreeList>> old_freelists`,
/// destroyed front to back at scope end.
struct FreeListVec([usize; 3]);
impl Drop for FreeListVec {
    fn drop(&mut self) {
        unsafe {
            let v = self.0.as_mut_ptr() as *mut u8;
            let mut p = v_start::<*mut u8>(v);
            let end = v_finish::<*mut u8>(v);
            while p != end {
                if !(*p).is_null() {
                    // ~FreeList: three empty ~Array
                    operator_delete(*p, FL_SIZE);
                }
                p = p.add(1);
            }
            v_deallocate::<u8>(v);
        }
    }
}

/// `find_cover_for(entry, free_list)`: `None` for an empty optional.
unsafe fn find_cover_for(alloc: *mut u8, entry: &FreeSpaceEntry, f: *mut u8) -> Option<u64> {
    let lfs = *fld::<usize>(f, FL_LOGICAL_FILE_SIZE);
    let entry_end = core::cmp::min(entry.r#ref.wrapping_add(entry.size), lfs);
    if entry.r#ref >= entry_end {
        return Some(0); // block completely beyond end of file
    }

    if !*fld::<bool>(f, FL_INITIALIZED) {
        *fld::<bool>(f, FL_INITIALIZED) = true;
        let top_ref = *fld::<usize>(f, FL_TOP_REF);
        if top_ref != 0 {
            let mut top_array = stack_array(alloc);
            let t = top_array.ptr();
            t.init_from_ref(top_ref);
            if t.size() > L::Group_s_free_version_ndx {
                fl_positions(f).init_from_ref(t.get_as_ref(L::Group_s_free_pos_ndx));
                fl_lengths(f).init_from_ref(t.get_as_ref(L::Group_s_free_size_ndx));
                fl_versions(f).init_from_ref(t.get_as_ref(L::Group_s_free_version_ndx));
            }
        }
    }

    let positions = fl_positions(f);
    if !positions.is_attached() {
        return None;
    }
    let limit = positions.size();
    if limit == 0 {
        return None;
    }
    let index = upper_bound_int(positions.0, entry.r#ref as i64).wrapping_sub(1);
    if index == usize::MAX {
        return None;
    }
    let start_pos = positions.get(index) as usize;
    let mut end_pos = start_pos.wrapping_add(fl_lengths(f).get(index) as usize);
    if end_pos <= entry.r#ref {
        return None;
    }
    let mut found_version = fl_versions(f).get(index) as u64;

    let mut next = index + 1;
    while next < limit && positions.get(next) == end_pos as i64 && end_pos < entry_end {
        end_pos = end_pos.wrapping_add(fl_lengths(f).get(next) as usize);
        found_version = core::cmp::max(found_version, fl_versions(f).get(next) as u64);
        next += 1;
    }
    if end_pos < entry_end {
        return None;
    }
    Some(found_version)
}

/// `void GroupWriter::backdate()`
#[export_name = "_ZN5realm11GroupWriter8backdateEv"]
pub unsafe extern "C-unwind" fn group_writer_backdate(this: *mut u8) {
    let alloc = gw_alloc(this);
    let map = this.add(L::GroupWriter_m_top_ref_map);
    let mut old = FreeListVec([0; 3]);
    let ov = old.0.as_mut_ptr() as *mut u8;
    v_reserve::<*mut u8>(ov, rb_count(map));
    let oldest = *m_oldest_reachable_version(this);
    let vt = (&raw const crate::abi::array::ARRAY_VTABLE).cast::<u8>();
    let header = rb_header(map);
    let mut it = rb_begin(map);
    while it != header {
        let version = n_key(it) as u64;
        if version >= oldest {
            let info = it.add(L::RbNode_value + 8);
            // std::make_unique<FreeList>(m_alloc, top_ref, logical_file_size, version)
            let e = operator_new(FL_SIZE);
            construct_array_at(e.add(FL_POSITIONS), vt.add(L::Array_VT_NODE), vt.add(L::Array_VT_PARENT), alloc);
            construct_array_at(e.add(FL_LENGTHS), vt.add(L::Array_VT_NODE), vt.add(L::Array_VT_PARENT), alloc);
            construct_array_at(e.add(FL_VERSIONS), vt.add(L::Array_VT_NODE), vt.add(L::Array_VT_PARENT), alloc);
            *fld::<usize>(e, FL_TOP_REF) = *fld::<usize>(info, L::VersionInfo_top_ref);
            *fld::<usize>(e, FL_LOGICAL_FILE_SIZE) = *fld::<usize>(info, L::VersionInfo_logical_file_size);
            *fld::<u64>(e, FL_VERSION) = version;
            *fld::<u64>(e, FL_INITIALIZED) = 0; // bool + padding
            // push_back(std::move(e)): within the reserved capacity.
            struct Own(*mut u8);
            impl Drop for Own {
                fn drop(&mut self) {
                    unsafe { operator_delete(self.0, FL_SIZE) }
                }
            }
            let own = Own(e);
            v_push::<*mut u8>(ov, e);
            core::mem::forget(own);
        }
        it = rb_increment(it);
    }

    let current = *m_current_version(this);
    let lists = v_start::<*mut u8>(ov);
    let nlists = v_len::<*mut u8>(ov);
    let nf = not_free_in_file(this);
    let entries = v_start::<FreeSpaceEntry>(nf);
    let n = v_len::<FreeSpaceEntry>(nf);
    for k in 0..n {
        let entry = &mut *entries.add(k);
        if entry.released_at_version == current {
            continue;
        }
        while entry.released_at_version != 0 {
            if entry.released_at_version <= *m_oldest_reachable_version(this) {
                break;
            }
            // get_earlier(version): the youngest freelist older than it
            let version = entry.released_at_version;
            let mut lo = 0usize;
            let mut len = nlists;
            while len > 0 {
                let half = len >> 1;
                if *fld::<u64>(*lists.add(lo + half), FL_VERSION) < version {
                    lo = lo + half + 1;
                    len = len - half - 1;
                } else {
                    len = half;
                }
            }
            let earlier = *lists.add(lo.wrapping_sub(1));
            match find_cover_for(alloc, entry, earlier) {
                Some(covering_version) => entry.released_at_version = covering_version,
                None => break,
            }
        }
    }
}

// ---- prepare_evacuation ----

/// `void GroupWriter::prepare_evacuation()`
#[export_name = "_ZN5realm11GroupWriter18prepare_evacuationEv"]
pub unsafe extern "C-unwind" fn group_writer_prepare_evacuation(this: *mut u8) {
    let group = gw_group(this);
    let top = group_top(group);
    if top.size() > L::Group_s_evacuation_point_ndx {
        let val = top.get(L::Group_s_evacuation_point_ndx);
        if val != 0 {
            let mut arr = stack_array(gw_alloc(this));
            let a = arr.ptr();
            if val & 1 != 0 {
                *m_evacuation_limit(this) = (val >> 1) as usize;
                a.create(L::NodeHeader_type_Normal, false);
                a.add(*m_evacuation_limit(this) as i64);
                a.add(0); // Backoff = false
                top.set_as_ref(L::Group_s_evacuation_point_ndx, a.r#ref());
            } else {
                a.init_from_ref(val as usize);
                let sz = a.size();
                *m_evacuation_limit(this) = a.get(0) as usize;
                *m_backoff(this) = a.get(1);
                if *m_backoff(this) > 0 {
                    *m_backoff(this) -= 1;
                } else {
                    for i in 2..sz {
                        v_push::<usize>(evacuation_progress(this), a.get(i) as usize);
                    }
                }
                // We give up if the freelists were allocated above the evacuation limit
                if *m_evacuation_limit(this) > 0 && free_positions(this).r#ref() > *m_evacuation_limit(this) {
                    *m_backoff(this) = 10;
                    *m_evacuation_limit(this) = 0;
                    log_detail(group, c"Give up compaction", &[]);
                }
            }
        }
    }
}

// ---- free list ----

/// `static void GroupWriter::merge_adjacent_entries_in_freelist(std::vector<FreeSpaceEntry>&)`
#[export_name = "_ZN5realm11GroupWriter34merge_adjacent_entries_in_freelistERSt6vectorINS0_14FreeSpaceEntryESaIS2_EE"]
pub unsafe extern "C" fn group_writer_merge_adjacent_entries_in_freelist(list: *mut u8) {
    let n = v_len::<FreeSpaceEntry>(list);
    if n > 1 {
        let s = v_start::<FreeSpaceEntry>(list);
        let mut prev = s;
        for i in 1..n {
            let it = s.add(i);
            if (*prev).r#ref.wrapping_add((*prev).size) == (*it).r#ref {
                (*prev).size = (*prev).size.wrapping_add((*it).size);
                (*it).size = 0;
            } else {
                prev = it;
            }
        }
    }
}

/// `static void GroupWriter::move_free_in_file_to_size_map(const std::vector<FreeSpaceEntry>&,
/// std::multimap<size_t, size_t>&)`
#[export_name = "_ZN5realm11GroupWriter29move_free_in_file_to_size_mapERKSt6vectorINS0_14FreeSpaceEntryESaIS2_EERSt8multimapImmSt4lessImESaISt4pairIKmmEEE"]
pub unsafe extern "C-unwind" fn group_writer_move_free_in_file_to_size_map(list: *const u8, map: *mut u8) {
    let s = v_start::<FreeSpaceEntry>(list);
    let n = v_len::<FreeSpaceEntry>(list);
    for i in 0..n {
        let elem = *s.add(i);
        if elem.size != 0 {
            if elem.size & 7 != 0 {
                assert_aligned_ex_failed(b"Assertion failed: !(elem.size & 7)\0", b"(elem.size)\0", 1137, elem.size);
            }
            if elem.r#ref & 7 != 0 {
                assert_aligned_ex_failed(b"Assertion failed: !(elem.ref & 7)\0", b"(elem.ref)\0", 1138, elem.r#ref);
            }
            mm_emplace(map, elem.size, elem.r#ref);
        }
    }
}

/// `void GroupWriter::read_in_freelist()`
#[export_name = "_ZN5realm11GroupWriter16read_in_freelistEv"]
pub unsafe extern "C-unwind" fn group_writer_read_in_freelist(this: *mut u8) {
    let mut free_in_file = LocalVec::new();
    let fif = free_in_file.ptr();
    let evacuation_limit = if *m_evacuation_limit(this) != 0 { *m_evacuation_limit(this) } else { usize::MAX };
    let fp = free_positions(this);
    let fl = free_lengths(this);
    let fv = free_versions(this);
    let limit = fl.size();
    if fp.size() != limit {
        assert_release_ex_failed(
            b"Assertion failed: m_free_positions.size() == limit\0",
            957,
            b"(limit, m_free_positions.size())\0",
            &[p_uint(limit as u64), p_uint(fp.size() as u64)],
        );
    }
    if fv.size() != limit {
        assert_release_ex_failed(
            b"Assertion failed: m_free_versions.size() == limit\0",
            958,
            b"(limit, m_free_versions.size())\0",
            &[p_uint(limit as u64), p_uint(fv.size() as u64)],
        );
    }

    if limit != 0 {
        let limit_version = *m_oldest_reachable_version(this);
        for idx in 0..limit {
            let r = fp.get(idx) as usize;
            let mut size = fl.get(idx) as usize;
            let version = fv.get(idx) as u64;
            if version > limit_version {
                v_push(not_free_in_file(this), FreeSpaceEntry { r#ref: r, size, released_at_version: version });
                continue;
            }
            if r.wrapping_add(size) > evacuation_limit {
                if r < evacuation_limit {
                    let still_free_size = evacuation_limit - r;
                    v_push(
                        under_evacuation(this),
                        FreeSpaceEntry { r#ref: evacuation_limit, size: size - still_free_size, released_at_version: 0 },
                    );
                    size = still_free_size;
                } else {
                    v_push(under_evacuation(this), FreeSpaceEntry { r#ref: r, size, released_at_version: 0 });
                    continue;
                }
            }
            v_push(fif, FreeSpaceEntry { r#ref: r, size, released_at_version: 0 });
        }
        // This will imply a copy-on-write
        fp.truncate(0);
        fl.truncate(0);
        fv.truncate(0);
    } else {
        fp.copy_on_write();
        fl.copy_on_write();
        fv.copy_on_write();
    }

    let ue = under_evacuation(this);
    group_writer_merge_adjacent_entries_in_freelist(ue);
    // erase(remove_if(..., size == 0), end())
    {
        let s = v_start::<FreeSpaceEntry>(ue);
        let n = v_len::<FreeSpaceEntry>(ue);
        let mut w = 0usize;
        for i in 0..n {
            if (*s.add(i)).size != 0 {
                if w != i {
                    *s.add(w) = *s.add(i);
                }
                w += 1;
            }
        }
        *fld::<*mut FreeSpaceEntry>(ue, L::StdVector_finish) = s.add(w);
    }
    group_writer_merge_adjacent_entries_in_freelist(fif);
    group_writer_move_free_in_file_to_size_map(fif, size_map(this));
}

/// `size_t GroupWriter::recreate_freelist(size_t reserve_pos)`
#[export_name = "_ZN5realm11GroupWriter17recreate_freelistEm"]
pub unsafe extern "C-unwind" fn group_writer_recreate_freelist(this: *mut u8, reserve_pos: usize) -> usize {
    let mut free_in_file = LocalVec::new();
    let fif = free_in_file.ptr();
    let group = gw_group(this);
    let new_free_space = slab_get_free_read_only(group_alloc(group));
    let nf = not_free_in_file(this);
    let ue = under_evacuation(this);
    let sm = size_map(this);
    let nb_elements = rb_count(sm) + v_len::<FreeSpaceEntry>(nf) + v_len::<FreeSpaceEntry>(ue) + rb_count(new_free_space);
    v_reserve::<FreeSpaceEntry>(fif, nb_elements);

    let mut reserve_ndx = usize::MAX;

    let mut it = rb_begin(sm);
    while it != rb_header(sm) {
        v_push(fif, FreeSpaceEntry { r#ref: n_val(it), size: n_key(it), released_at_version: 0 });
        it = rb_increment(it);
    }

    {
        let mut locked_space_size = 0usize;
        let s = v_start::<FreeSpaceEntry>(nf);
        for i in 0..v_len::<FreeSpaceEntry>(nf) {
            let locked = *s.add(i);
            v_push(fif, locked);
            locked_space_size = locked_space_size.wrapping_add(locked.size);
        }
        let current = *m_current_version(this);
        let mut it = rb_begin(new_free_space);
        while it != rb_header(new_free_space) {
            v_push(fif, FreeSpaceEntry { r#ref: n_key(it), size: n_val(it), released_at_version: current });
            locked_space_size = locked_space_size.wrapping_add(n_val(it));
            it = rb_increment(it);
        }
        *m_locked_space_size(this) = locked_space_size;
    }

    {
        let s = v_start::<FreeSpaceEntry>(ue);
        for i in 0..v_len::<FreeSpaceEntry>(ue) {
            let elem = *s.add(i);
            v_push(fif, FreeSpaceEntry { r#ref: elem.r#ref, size: elem.size, released_at_version: 0 });
        }
    }

    fs_sort(v_start::<FreeSpaceEntry>(fif), v_len::<FreeSpaceEntry>(fif), |a, b| a.r#ref < b.r#ref);

    {
        let fp = free_positions(this);
        let fl = free_lengths(this);
        let fv = free_versions(this);
        let mut prev_ref = 0usize;
        let mut prev_size = 0usize;
        let mut free_space_size = 0usize;
        let s = v_start::<FreeSpaceEntry>(fif);
        let limit = v_len::<FreeSpaceEntry>(fif);
        for i in 0..limit {
            let free_space = *s.add(i);
            let r = free_space.r#ref;
            if prev_ref.wrapping_add(prev_size) > r {
                recreate_freelist_overlap(this, new_free_space, prev_ref, prev_size, r, i, limit);
            }
            if reserve_pos == r {
                reserve_ndx = i;
            } else {
                free_space_size = free_space_size.wrapping_add(free_space.size);
            }
            fp.add(free_space.r#ref as i64);
            fl.add(free_space.size as i64);
            fv.add(free_space.released_at_version as i64);
            prev_ref = free_space.r#ref;
            prev_size = free_space.size;
        }
        if reserve_ndx == usize::MAX {
            assert_release_failed(b"Assertion failed: reserve_ndx != realm::npos\0", 1101);
        }
        *m_free_space_size(this) = free_space_size;
    }
    reserve_ndx
}

/// The consistency checks `recreate_freelist` runs when two entries overlap;
/// the last one always fails.
#[cold]
unsafe fn recreate_freelist_overlap(
    this: *mut u8,
    new_free_space: *mut u8,
    prev_ref: usize,
    prev_size: usize,
    r: usize,
    i: usize,
    limit: usize,
) -> ! {
    let alloc = gw_alloc(this);
    let current = *m_current_version(this);
    let nf = not_free_in_file(this);
    let mut it = rb_begin(new_free_space);
    while it != rb_header(new_free_space) {
        let free_ref = n_key(it);
        let free_sz = n_val(it);
        let s = v_start::<FreeSpaceEntry>(nf);
        for k in 0..v_len::<FreeSpaceEntry>(nf) {
            let locked = *s.add(k);
            if !(free_ref < locked.r#ref || free_ref >= locked.r#ref.wrapping_add(locked.size)) {
                let mut path = StdStringObj::new();
                slab_get_file_path_for_assertions(path.ptr(), alloc);
                assert_release_ex_failed(
                    b"Assertion failed: free_ref < locked.ref || free_ref >= (locked.ref + locked.size)\0",
                    1078,
                    b"(locked.ref, locked.size, locked.released_at_version, free_ref, m_current_version, m_alloc.get_file_path_for_assertions())\0",
                    &[
                        p_uint(locked.r#ref as u64),
                        p_uint(locked.size as u64),
                        p_uint(locked.released_at_version),
                        p_uint(free_ref as u64),
                        p_uint(current),
                        p_std_string(path.ptr()),
                    ],
                );
            }
            if !(locked.r#ref < free_ref || locked.r#ref >= free_ref.wrapping_add(free_sz)) {
                let mut path = StdStringObj::new();
                slab_get_file_path_for_assertions(path.ptr(), alloc);
                assert_release_ex_failed(
                    b"Assertion failed: locked.ref < free_ref || locked.ref >= (free_ref + free_sz)\0",
                    1081,
                    b"(locked.ref, locked.released_at_version, free_ref, free_sz, m_current_version, m_alloc.get_file_path_for_assertions())\0",
                    &[
                        p_uint(locked.r#ref as u64),
                        p_uint(locked.released_at_version),
                        p_uint(free_ref as u64),
                        p_uint(free_sz as u64),
                        p_uint(current),
                        p_std_string(path.ptr()),
                    ],
                );
            }
        }
        it = rb_increment(it);
    }
    let mut path = StdStringObj::new();
    slab_get_file_path_for_assertions(path.ptr(), alloc);
    assert_release_ex_failed(
        b"Assertion failed: prev_ref + prev_size <= ref\0",
        1087,
        b"(prev_ref, prev_size, ref, i, limit, m_alloc.get_file_path_for_assertions())\0",
        &[
            p_uint(prev_ref as u64),
            p_uint(prev_size as u64),
            p_uint(r as u64),
            p_uint(i as u64),
            p_uint(limit as u64),
            p_std_string(path.ptr()),
        ],
    )
}

/// `size_t GroupWriter::get_free_space(size_t size)`
#[export_name = "_ZN5realm11GroupWriter14get_free_spaceEm"]
pub unsafe extern "C-unwind" fn group_writer_get_free_space(this: *mut u8, size: usize) -> usize {
    let p = group_writer_reserve_free_space(this, size);
    let chunk_pos = n_val(p);
    let chunk_size = n_key(p);
    if chunk_pos & 7 != 0 {
        assert_aligned_ex_failed(b"Assertion failed: !(chunk_pos & 7)\0", b"(chunk_pos)\0", 1157, chunk_pos);
    }
    if chunk_size & 7 != 0 {
        assert_aligned_ex_failed(b"Assertion failed: !(chunk_size & 7)\0", b"(chunk_size)\0", 1158, chunk_size);
    }
    let rest = chunk_size.wrapping_sub(size);
    mm_erase(size_map(this), p);
    if rest > 0 {
        mm_emplace(size_map(this), rest, chunk_pos.wrapping_add(size));
    }
    chunk_pos
}

/// `FreeListElement GroupWriter::split_freelist_chunk(FreeListElement, size_t alloc_pos)` (inline)
unsafe fn split_freelist_chunk(this: *mut u8, it: *mut u8, alloc_pos: usize) -> *mut u8 {
    let start_pos = n_val(it);
    let chunk_size = n_key(it);
    mm_erase(size_map(this), it);
    if !(alloc_pos > start_pos) {
        assert_release_ex_failed(
            b"Assertion failed: alloc_pos > start_pos\0",
            1177,
            b"(alloc_pos, start_pos)\0",
            &[p_uint(alloc_pos as u64), p_uint(start_pos as u64)],
        );
    }
    if alloc_pos & 7 != 0 {
        assert_aligned_ex_failed(b"Assertion failed: !(alloc_pos & 7)\0", b"(alloc_pos)\0", 1179, alloc_pos);
    }
    let size_first = alloc_pos - start_pos;
    let size_second = chunk_size.wrapping_sub(size_first);
    mm_emplace(size_map(this), size_first, start_pos);
    mm_emplace(size_map(this), size_second, alloc_pos)
}

/// `FreeListElement GroupWriter::search_free_space_in_free_list_element(FreeListElement, size_t)`
#[export_name = "_ZN5realm11GroupWriter38search_free_space_in_free_list_elementESt17_Rb_tree_iteratorISt4pairIKmmEEm"]
pub unsafe extern "C-unwind" fn group_writer_search_free_space_in_free_list_element(
    this: *mut u8,
    mut it: *mut u8,
    size: usize,
) -> *mut u8 {
    let alloc = group_alloc(gw_group(this));
    let chunk_size = n_key(it);
    let start_pos = n_val(it);
    let alloc_pos = slab_find_section_in_range(alloc, start_pos, chunk_size, size);
    if alloc_pos == 0 {
        return rb_header(size_map(this));
    }
    if alloc_pos != start_pos {
        it = split_freelist_chunk(this, it, alloc_pos);
    }
    it
}

/// `FreeListElement GroupWriter::search_free_space_in_part_of_freelist(size_t)`
#[export_name = "_ZN5realm11GroupWriter37search_free_space_in_part_of_freelistEm"]
pub unsafe extern "C-unwind" fn group_writer_search_free_space_in_part_of_freelist(this: *mut u8, size: usize) -> *mut u8 {
    let sm = size_map(this);
    let end = rb_header(sm);
    let mut it = mm_lower_bound(sm, size);
    while it != end {
        if n_key(it) == size || n_key(it) >= size.wrapping_mul(2) {
            let ret = group_writer_search_free_space_in_free_list_element(this, it, size);
            if ret != end {
                return ret;
            }
            it = rb_increment(it);
        } else {
            it = mm_lower_bound(sm, size.wrapping_mul(2));
        }
    }
    end
}

/// `FreeListElement GroupWriter::reserve_free_space(size_t)`
#[export_name = "_ZN5realm11GroupWriter18reserve_free_spaceEm"]
pub unsafe extern "C-unwind" fn group_writer_reserve_free_space(this: *mut u8, size: usize) -> *mut u8 {
    let sm = size_map(this);
    let mut chunk = group_writer_search_free_space_in_part_of_freelist(this, size);
    while chunk == rb_header(sm) {
        let ue = under_evacuation(this);
        if v_len::<FreeSpaceEntry>(ue) != 0 {
            let s = v_start::<FreeSpaceEntry>(ue);
            for i in 0..v_len::<FreeSpaceEntry>(ue) {
                let elem = *s.add(i);
                mm_emplace(sm, elem.size, elem.r#ref);
            }
            *fld::<*mut FreeSpaceEntry>(ue, L::StdVector_finish) = s;
            *m_evacuation_limit(this) = 0;
            *m_backoff(this) = 10;
            log_detail(gw_group(this), c"Give up compaction", &[]);
            chunk = group_writer_search_free_space_in_part_of_freelist(this, size);
        } else {
            let new_chunk = group_writer_extend_free_space(this, size);
            chunk = group_writer_search_free_space_in_free_list_element(this, new_chunk, size);
        }
    }
    chunk
}

/// Decimal digits of `v` into `buf`, returning the length (`util::to_string`).
pub(crate) fn put_u64(buf: &mut [u8], mut pos: usize, v: u64) -> usize {
    let mut tmp = [0u8; 20];
    let mut n = 0;
    let mut x = v;
    loop {
        tmp[n] = b'0' + (x % 10) as u8;
        n += 1;
        x /= 10;
        if x == 0 {
            break;
        }
    }
    while n > 0 {
        n -= 1;
        buf[pos] = tmp[n];
        pos += 1;
    }
    pos
}

/// `throw MaximumFileSizeExceeded("GroupWriter cannot extend free space: " +
/// util::to_string(logical_file_size) + " + " + util::to_string(requested_size))`.
/// Only reachable when a size above 3/4 of `SIZE_MAX` is requested; the
/// message is built in a stack buffer rather than through the C++'s string
/// temporaries.
#[cold]
unsafe fn throw_maximum_file_size_exceeded(logical_file_size: usize, requested_size: usize) -> ! {
    let mut buf = [0u8; 96];
    let prefix = b"GroupWriter cannot extend free space: ";
    buf[..prefix.len()].copy_from_slice(prefix);
    let mut pos = put_u64(&mut buf, prefix.len(), logical_file_size as u64);
    buf[pos..pos + 3].copy_from_slice(b" + ");
    pos = put_u64(&mut buf, pos + 3, requested_size as u64);
    let ex = PendingException::new(L::Exception_SIZE);
    crate::exceptions::runtime_error_c1(ex.ptr(), crate::error_codes::code::MaximumFileSizeExceeded, pos, buf.as_ptr());
    *(ex.ptr() as *mut *const u8) = crate::exceptions::MaximumFileSizeExceeded::VTABLE.as_ptr().add(2).cast();
    ex.throw(
        crate::exceptions::MaximumFileSizeExceeded::TI.as_ptr().cast(),
        crate::exceptions::MaximumFileSizeExceeded::d1,
    )
}

/// `FreeListElement GroupWriter::extend_free_space(size_t requested_size)`
#[export_name = "_ZN5realm11GroupWriter17extend_free_spaceEm"]
pub unsafe extern "C-unwind" fn group_writer_extend_free_space(this: *mut u8, requested_size: usize) -> *mut u8 {
    let group = gw_group(this);
    let top = group_top(group);
    let logical_file_size = (top.get(2) / 2) as usize;
    let mut minimal_new_size = logical_file_size as u64;
    const GROWTH_BOUNDARY: u64 = 1024 * 1024;
    if minimal_new_size < GROWTH_BOUNDARY {
        minimal_new_size = minimal_new_size.wrapping_mul(2);
    } else {
        minimal_new_size = minimal_new_size.wrapping_add(GROWTH_BOUNDARY);
    }
    let required_new_size = (logical_file_size as u64).wrapping_add(requested_size as u64);
    if required_new_size > minimal_new_size {
        minimal_new_size = required_new_size;
    }
    if minimal_new_size > (usize::MAX / 4 * 3) as u64 {
        throw_maximum_file_size_exceeded(logical_file_size, requested_size);
    }
    let mut new_file_size = minimal_new_size as usize;

    let next_boundary = align_size_to_section_boundary(new_file_size);
    new_file_size = round_up_to_page_size(new_file_size);
    if new_file_size > next_boundary {
        new_file_size = next_boundary;
    }
    if new_file_size & 7 != 0 {
        assert_aligned_ex_failed(
            b"Assertion failed: !(new_file_size & 7)\0",
            b"(new_file_size)\0",
            1311,
            new_file_size,
        );
    }

    slab_resize_file(gw_alloc(this), new_file_size);

    let chunk_size = new_file_size.wrapping_sub(logical_file_size);
    if chunk_size & 7 != 0 {
        assert_aligned_ex_failed(b"Assertion failed: !(chunk_size & 7)\0", b"(chunk_size)\0", 1326, chunk_size);
    }
    if chunk_size == 0 {
        assert_release_failed(b"Assertion failed: chunk_size != 0\0", 1327);
    }
    let it = mm_emplace(size_map(this), chunk_size, logical_file_size);

    *m_logical_size(this) = new_file_size;
    top.set(L::Group_s_file_size_ndx, make_tagged(new_file_size as u64));
    it
}

/// `ref_type GroupWriter::write_array(const char*, size_t, uint32_t)`
#[export_name = "_ZN5realm11GroupWriter11write_arrayEPKcmj"]
pub unsafe extern "C-unwind" fn group_writer_write_array(this: *mut u8, data: *const u8, size: usize, checksum: u32) -> usize {
    let pos = group_writer_get_free_space(this, size);
    let window = write_window_mgr_get_window(this.add(L::GroupWriter_m_window_mgr), pos, size);
    let dest_addr = map_window_translate(window, pos);
    if dest_addr as usize & 7 != 0 {
        assert_release_failed(b"Assertion failed: is_aligned(dest_addr)\0", 1355);
    }
    map_window_encryption_read_barrier(window, dest_addr, size);
    ptr::copy_nonoverlapping(&checksum as *const u32 as *const u8, dest_addr, 4);
    ptr::copy_nonoverlapping(data.add(4), dest_addr.add(4), size - 4);
    map_window_encryption_write_barrier(window, dest_addr, size);
    pos
}

/// `template <class T> void GroupWriter::write_array_at(T* translator, ref_type,
/// const char* data, size_t size)` with the translator's `translate` result.
unsafe fn write_array_at(dest_addr: *mut u8, data: *const u8, size: usize) {
    if dest_addr as usize & 7 != 0 {
        assert_release_failed(b"Assertion failed: is_aligned(dest_addr)\0", 1373);
    }
    let dummy_checksum: u32 = 0x41414141;
    ptr::copy_nonoverlapping(&dummy_checksum as *const u32 as *const u8, dest_addr, 4);
    ptr::copy_nonoverlapping(data.add(4), dest_addr.add(4), size - 4);
}

/// `ref_type GroupWriter::write_group()`
#[export_name = "_ZN5realm11GroupWriter11write_groupEv"]
pub unsafe extern "C-unwind" fn group_writer_write_group(this: *mut u8) -> usize {
    group_writer_read_in_freelist(this);

    let group = gw_group(this);
    let alloc = gw_alloc(this);
    let top = group_top(group);

    let deep = true;
    let only_if_modified = true;
    // std::unique_ptr<InMemoryWriter> in_memory_writer
    struct InMemoryWriterPtr(*mut u8);
    impl Drop for InMemoryWriterPtr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    // virtual ~InMemoryWriter (deleting)
                    let vt = *(self.0 as *const *const u8);
                    let d0: unsafe extern "C" fn(*mut u8) = core::mem::transmute(*(vt.add(8) as *const *const u8));
                    d0(self.0)
                }
            }
        }
    }
    let mut in_memory_writer = InMemoryWriterPtr(ptr::null_mut());
    let mut writer = this;
    if slab_is_in_memory(alloc) {
        let w = operator_new(IMW_SIZE);
        *(w as *mut *const u8) = IN_MEMORY_WRITER_VTABLE.as_ptr().add(2).cast();
        *fld::<*mut u8>(w, IMW_OWNER) = this;
        *fld::<*mut u8>(w, IMW_ALLOC) = alloc;
        in_memory_writer.0 = w;
        writer = w;
    }
    let names_ref = array_write(ArrayPtr(group.add(L::Group_m_table_names)), writer, deep, only_if_modified);
    let tables_ref = array_write(ArrayPtr(group.add(L::Group_m_tables)), writer, deep, only_if_modified);

    top.set(0, names_ref as i64);
    top.set(1, tables_ref as i64);

    if top.size() > L::Group_s_hist_ref_ndx {
        let history_ref = top.get_as_ref(L::Group_s_hist_ref_ndx);
        if history_ref != 0 {
            let new_history_ref = write_ref(history_ref, top.alloc_ptr(), writer, only_if_modified);
            top.set(L::Group_s_hist_ref_ndx, new_history_ref as i64);
        }
    }
    if top.size() > L::Group_s_evacuation_point_ndx {
        let mut r = top.get_as_ref(L::Group_s_evacuation_point_ndx);
        if *m_evacuation_limit(this) != 0 || *m_backoff(this) != 0 {
            let mut arr = stack_array(alloc);
            let a = arr.ptr();
            a.init_from_ref(r);
            a.truncate(2);
            a.set(0, *m_evacuation_limit(this) as i64);
            let ep = evacuation_progress(this);
            if *m_backoff(this) == 0 && v_len::<usize>(ep) == 0 {
                *m_backoff(this) = 1000;
            }
            a.set(1, *m_backoff(this));
            let s = v_start::<usize>(ep);
            for i in 0..v_len::<usize>(ep) {
                a.add(*s.add(i) as i64);
            }
            r = array_write(a, writer, false, only_if_modified);
            top.set_as_ref(L::Group_s_evacuation_point_ndx, r);
        } else if r != 0 {
            destroy_ref(r, alloc);
            top.set(L::Group_s_evacuation_point_ndx, 0);
        }
    }

    if *m_any_new_unreachables(this) {
        group_writer_backdate(this);
    }

    let mut max_free_list_size = rb_count(size_map(this));
    let free_read_only_size = slab_consolidate_free_read_only(group_alloc(group));
    max_free_list_size = max_free_list_size.wrapping_add(free_read_only_size);
    max_free_list_size = max_free_list_size.wrapping_add(v_len::<FreeSpaceEntry>(not_free_in_file(this)));
    max_free_list_size = max_free_list_size.wrapping_add(v_len::<FreeSpaceEntry>(under_evacuation(this)));
    max_free_list_size = max_free_list_size.wrapping_add(10);

    // Array::get_max_byte_size(top.size())
    let max_free_space_needed = (L::Array_header_size + top.size() * 8)
        .wrapping_add(size_per_free_list_entry(this).wrapping_mul(max_free_list_size));

    let reserve = group_writer_reserve_free_space(this, max_free_space_needed + 8);
    let reserve_pos = n_val(reserve);
    let reserve_size = n_key(reserve);

    let ue = under_evacuation(this);
    if v_len::<FreeSpaceEntry>(ue) == 1 {
        let elem = &mut *v_start::<FreeSpaceEntry>(ue);
        if elem.r#ref.wrapping_add(elem.size) == *m_logical_size(this) {
            let pos = elem.r#ref;
            *m_logical_size(this) = round_up_to_page_size(pos);
            elem.size = *m_logical_size(this) - pos;
            if elem.size == 0 {
                *fld::<*mut FreeSpaceEntry>(ue, L::StdVector_finish) = v_start::<FreeSpaceEntry>(ue);
            }
            top.set(L::Group_s_file_size_ndx, make_tagged(*m_logical_size(this) as u64));
            let r = top.get_as_ref(L::Group_s_evacuation_point_ndx);
            destroy_ref(r, alloc);
            top.set(L::Group_s_evacuation_point_ndx, 0);
            *m_evacuation_limit(this) = 0;

            let logger = transaction_logger(group);
            if !logger.is_null() {
                logger_log(logger, L::Logger_Level_detail, c"New logical size %1", &[p_uint(*m_logical_size(this) as u64)]);
            }
        }
    }

    let reserve_ndx = group_writer_recreate_freelist(this, reserve_pos);

    let value_4 = reserve_pos.wrapping_add(max_free_space_needed) as i64;

    let fp = free_positions(this);
    let fl = free_lengths(this);
    let fv = free_versions(this);
    ensure_minimum_width(fp.0, value_4);

    let free_positions_size = get_byte_size(fp.0);
    let free_sizes_size = get_byte_size(fl.0);
    let free_versions_size = get_byte_size(fv.0);

    let reserve_ref = reserve_pos;
    let free_positions_ref = reserve_ref;
    let free_sizes_ref = free_positions_ref + free_positions_size;
    let free_versions_ref = free_sizes_ref + free_sizes_size;
    let top_ref = free_versions_ref + free_versions_size;

    top.set(L::Group_s_free_pos_ndx, free_positions_ref as i64);
    top.set(L::Group_s_free_size_ndx, free_sizes_ref as i64);
    top.set(L::Group_s_free_version_ndx, free_versions_ref as i64);
    top.set(L::Group_s_version_ndx, make_tagged(*m_current_version(this)));

    const MINIMAL_COMPACTION_SIZE: usize = 0x100000;
    if *m_logical_size(this) >= MINIMAL_COMPACTION_SIZE && *m_evacuation_limit(this) == 0 && *m_backoff(this) == 0 {
        let free_space = (*m_free_space_size(this))
            .wrapping_add(reserve_size)
            .wrapping_sub(max_free_space_needed)
            .wrapping_sub(*m_locked_space_size(this));
        let used_space = (*m_logical_size(this)).wrapping_sub(free_space);
        if free_space > used_space.wrapping_mul(2) {
            let limit = round_up_to_page_size(used_space.wrapping_add(used_space / 2));
            const MINIMAL_EVAC_LIMIT: usize = 0x10000;
            *m_evacuation_limit(this) = core::cmp::max(MINIMAL_EVAC_LIMIT, limit);
            while top.size() <= L::Group_s_evacuation_point_ndx {
                top.add(0);
            }
            top.set(L::Group_s_evacuation_point_ndx, make_tagged(*m_evacuation_limit(this) as u64));
            let logger = transaction_logger(group);
            if !logger.is_null() {
                logger_log(
                    logger,
                    L::Logger_Level_detail,
                    c"Start compaction with limit %1",
                    &[p_uint(*m_evacuation_limit(this) as u64)],
                );
            }
        }
    }

    let top_byte_size = get_byte_size(top.0);
    let end_ref = top_ref + top_byte_size;

    let rest = reserve_pos.wrapping_add(reserve_size).wrapping_sub(end_ref);
    let used = end_ref - reserve_pos;
    let value_8 = end_ref as i64;
    let value_9 = rest as i64;

    fp.set(reserve_ndx, value_8);
    fl.set(reserve_ndx, value_9);
    *m_free_space_size(this) = (*m_free_space_size(this)).wrapping_add(rest);

    if slab_is_in_memory(alloc) {
        let tr = |r: usize| slab_translate_memory_pos(alloc, r);
        write_array_at(tr(free_positions_ref), fp.header(), free_positions_size);
        write_array_at(tr(free_sizes_ref), fl.header(), free_sizes_size);
        write_array_at(tr(free_versions_ref), fv.header(), free_versions_size);
        write_array_at(tr(top_ref), top.header(), top_byte_size);
    } else {
        let window = write_window_mgr_get_window(this.add(L::GroupWriter_m_window_mgr), reserve_ref, end_ref - reserve_ref);
        let start_addr = map_window_translate(window, reserve_ref);
        map_window_encryption_read_barrier(window, start_addr, used);
        write_array_at(map_window_translate(window, free_positions_ref), fp.header(), free_positions_size);
        write_array_at(map_window_translate(window, free_sizes_ref), fl.header(), free_sizes_size);
        write_array_at(map_window_translate(window, free_versions_ref), fv.header(), free_versions_size);
        if !(free_positions_ref >= reserve_ref && free_positions_ref + free_positions_size <= reserve_ref + used) {
            write_group_range_failed(
                b"Assertion failed: free_positions_ref >= reserve_ref && free_positions_ref + free_positions_size <= reserve_ref + used\0",
                914,
                b"(reserve_ref, reserve_ref + used, free_positions_ref, free_positions_ref + free_positions_size, top_ref)\0",
                reserve_ref,
                used,
                free_positions_ref,
                free_positions_size,
                top_ref,
            );
        }
        if !(free_sizes_ref >= reserve_ref && free_sizes_ref + free_sizes_size <= reserve_ref + used) {
            write_group_range_failed(
                b"Assertion failed: free_sizes_ref >= reserve_ref && free_sizes_ref + free_sizes_size <= reserve_ref + used\0",
                917,
                b"(reserve_ref, reserve_ref + used, free_sizes_ref, free_sizes_ref + free_sizes_size, top_ref)\0",
                reserve_ref,
                used,
                free_sizes_ref,
                free_sizes_size,
                top_ref,
            );
        }
        if !(free_versions_ref >= reserve_ref && free_versions_ref + free_versions_size <= reserve_ref + used) {
            write_group_range_failed(
                b"Assertion failed: free_versions_ref >= reserve_ref && free_versions_ref + free_versions_size <= reserve_ref + used\0",
                919,
                b"(reserve_ref, reserve_ref + used, free_versions_ref, free_versions_ref + free_versions_size, top_ref)\0",
                reserve_ref,
                used,
                free_versions_ref,
                free_versions_size,
                top_ref,
            );
        }
        write_array_at(map_window_translate(window, top_ref), top.header(), top_byte_size);
        map_window_encryption_write_barrier(window, start_addr, used);
    }
    drop(in_memory_writer);
    top_ref
}

#[cold]
#[allow(clippy::too_many_arguments)]
unsafe fn write_group_range_failed(
    msg: &[u8],
    line: i64,
    names: &[u8],
    reserve_ref: usize,
    used: usize,
    r: usize,
    size: usize,
    top_ref: usize,
) -> ! {
    assert_release_ex_failed(
        msg,
        line,
        names,
        &[
            p_uint(reserve_ref as u64),
            p_uint((reserve_ref + used) as u64),
            p_uint(r as u64),
            p_uint((r + size) as u64),
            p_uint(top_ref as u64),
        ],
    )
}
