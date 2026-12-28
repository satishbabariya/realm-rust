//! `object-store/sectioned_results.cpp`: `SectionedResults`, `ResultsSection`
//! and the notification handler that regroups a `Results` change set by
//! section.
//!
//! Every object here keeps its C++ layout, since C++ (`Results`, the C API
//! and the probe) creates, moves and destroys them:
//!
//! * `SectionedResults` (0x3d0): the optional mutex (a `std::mutex*`, locked
//!   only when set) at 0, the initial-evaluation flag at 8, `Results` at 0x10,
//!   the section key function at 0x2e0, `vector<Section>` at 0x2e8, the
//!   previous index-to-key `vector<Mixed>` at 0x300, the current and previous
//!   `unordered_map<Mixed, size_t>` at 0x318 and 0x350, the row-to-index-path
//!   `vector<pair<size_t, size_t>>` at 0x388, and the previous and current
//!   `list<string>` key buffers at 0x3a0 and 0x3b8.
//! * `Section` (0x38): index, key, `vector<size_t>` of row indices.
//! * `ResultsSection` (0x28): parent, key, `unique_ptr<char[]>` key buffer.
//! * `SectionedResultsNotificationHandler` (0xe0), wrapped in
//!   `CollectionChangeCallback::Impl` (0xe8) inside a `make_shared` block
//!   (0xf8).
//!
//! The `unordered_map<Mixed, size_t>` does not cache hash codes: every bucket
//! index comes from an out-of-line `Mixed::hash()`, every key test from
//! `Mixed::compare() == 0`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::hashtable::{self as ht, Kind};
use super::index_set::{
    for_each_index, index_set_add, index_set_add_set, index_set_clear, index_set_contains, index_set_copy_construct,
    index_set_destroy, index_set_is_empty, index_set_move_assign, index_set_remove_set, Indexes, RawVec, Set,
};
use super::object::{sp_destroy, SpTemp};
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::cxx::{operator_delete, operator_new, operator_new_array, PendingException, StdStringObj};
use core::ptr::null_mut;
use crate::object_store::shared_realm::read_group as realm_read_group;
use crate::table_ref::const_table_ref_arrow;
use crate::object_store::results::access::{
    results_ensure_up_to_date, results_get_any, results_get_type, results_has_changed,
    results_is_frozen, results_is_valid, results_size, results_validate_read,
};
use crate::object_store::results::core_impl::{
    results_copy_c1 as results_copy_ctor, results_d1 as results_dtor,
    results_default_c1 as results_default_ctor, results_move_assign,
};
use crate::object_store::results::ops::{
    results_add_notification_callback, results_freeze, results_snapshot as results_snapshot_const,
};
use crate::obj::get_t_string as obj_get_string;
use crate::object_store::results::access::results_get_table;

// ---------------------------------------------------------------------------
// Layouts
// ---------------------------------------------------------------------------

const SR_MUTEX: usize = 0;
const SR_INITIAL: usize = 8;
const SR_RESULTS: usize = 0x10;
const SR_CALLBACK: usize = 0x2e0;
const SR_SECTIONS: usize = 0x2e8;
const SR_PREV_INDEX_TO_KEY: usize = 0x300;
const SR_CURRENT_MAP: usize = 0x318;
const SR_PREVIOUS_MAP: usize = 0x350;
const SR_ROW_PATH: usize = 0x388;
const SR_PREV_BUFFERS: usize = 0x3a0;
const SR_CURRENT_BUFFERS: usize = 0x3b8;
const SR_SIZE: usize = 0x3d0;

/// `Results::m_update_policy` (`UpdatePolicy::Never` is 2) and
/// `Results::m_mutex` (a `std::mutex*` locked only when set).
const RESULTS_UPDATE_POLICY: usize = 0x2b4;
const RESULTS_MUTEX: usize = 0x2c8;
const RESULTS_SIZE: usize = 0x2d0;
const UPDATE_POLICY_NEVER: u32 = 2;
/// `Results::EvaluateMode::Normal`
const EVALUATE_NORMAL: u32 = 2;
/// `PropertyType::Object`, compared with the flag bits masked out.
const PROPERTY_TYPE_OBJECT: u32 = 7;
const PROPERTY_TYPE_FLAGS: u32 = 0x3c0;

/// `sizeof(std::mutex)`, freed by the optional mutex's `unique_ptr`.
const MUTEX_SIZE: usize = 0x28;

const RS_PARENT: usize = 0;
const RS_KEY: usize = 8;
const RS_BUFFER: usize = 0x20;

// The handler, after the `Impl` vtable pointer.
const H_CB: usize = 0;
const H_SR: usize = 8;
const H_PREV_PATH: usize = 0x10;
const H_INSERTIONS: usize = 0x28;
const H_MODIFICATIONS: usize = 0x40;
const H_DELETIONS: usize = 0x58;
const H_SECTIONS_TO_INSERT: usize = 0x70;
const H_SECTIONS_TO_DELETE: usize = 0x88;
const H_NEW_MODIFICATIONS: usize = 0xa0;
const H_FILTER: usize = 0xb8;
const H_FILTER_ENGAGED: usize = 0xd0;
const H_DELIVER_INITIAL: usize = 0xd8;
const HANDLER_SIZE: usize = 0xe0;
const IMPL_SIZE: usize = 8 + HANDLER_SIZE;
const IMPL_BLOCK: usize = 0x10 + IMPL_SIZE;
const SP_COUNTS_ONE: u64 = 0x1_0000_0001;

// `CollectionChangeSet`
const CCS_DELETIONS: usize = 0;
const CCS_INSERTIONS: usize = 0x18;
const CCS_MODIFICATIONS: usize = 0x30;
const CCS_MODIFICATIONS_NEW: usize = 0x48;

/// `UniqueFunction<...>::Impl` vtable slots: `~Impl()` (deleting) and `call`.
const UF_D0: usize = 1;
const UF_CALL: usize = 2;

/// `Mixed::m_type` is the data type plus one.
const MIXED_STRING: u32 = 3;
const MIXED_BINARY: u32 = 5;
const MIXED_LINK: u32 = 13;

const NPOS: usize = usize::MAX;

/// `struct Section`
#[repr(C)]
pub(super) struct Section {
    index: usize,
    key: Mixed,
    indices: RawVec<usize>,
}
const _: () = assert!(core::mem::size_of::<Section>() == 0x38);

/// `std::pair<size_t, size_t>`
#[repr(C)]
#[derive(Clone, Copy)]
struct Path {
    section: usize,
    row: usize,
}
const _: () = assert!(core::mem::size_of::<Path>() == 16);

/// `StringData` / `BinaryData` returned in registers.
use crate::types::StringData as Sd;
const _: () = assert!(core::mem::size_of::<Sd>() == 16);

/// `ConstTableRef` returned in registers.
use crate::types::TableRef as TRef;
const _: () = assert!(core::mem::size_of::<TRef>() == L::TableRef_SIZE);

/// `std::optional<KeyPathArray>`: the vector, then the engaged flag.
#[repr(C)]
pub struct OptKeyPaths {
    v: [usize; 3],
    engaged: u8,
    _pad: [u8; 7],
}
const _: () = assert!(core::mem::size_of::<OptKeyPaths>() == 32);

/// `unordered_map<Mixed, size_t>`: 40-byte nodes (`next`, key, value),
/// hash codes not cached.
struct MixedMap;
impl Kind for MixedMap {
    const NODE_SIZE: usize = 0x28;
    const CACHED: bool = false;
    /// # Safety
    ///
    /// `n` is a node of this map whose key is a constructed `Mixed` (`ht::Kind`'s contract).
    unsafe fn uncached_hash(n: *const u8) -> u64 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            crate::mixed::hash(&*n.add(N_KEY).cast()) as u64
        }
    }
}
const N_KEY: usize = 8;
const N_VALUE: usize = 0x20;

// ---------------------------------------------------------------------------
// External symbols
// ---------------------------------------------------------------------------

#[allow(improper_ctypes, clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZSt20__throw_system_errori"]
    fn throw_system_error(e: i32) -> !;
    #[link_name = "_ZNSt8__detail15_List_node_base7_M_hookEPS0_"]
    fn list_node_hook(this: *mut u8, position: *mut u8);
    #[link_name = "_ZNSt8__detail15_List_node_base4swapERS0_S1_"]
    fn list_node_swap(x: *mut u8, y: *mut u8);
}

extern "C" {
    fn pthread_mutex_lock(m: *mut u8) -> i32;
    fn pthread_mutex_unlock(m: *mut u8) -> i32;
    fn strncpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8;
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);

    #[link_name = "_ZTVN5realm24CollectionChangeCallback4ImplINS_35SectionedResultsNotificationHandlerEEE"]
    static IMPL_VTABLE: [usize; 6];
    #[link_name = "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm24CollectionChangeCallback4ImplINS0_35SectionedResultsNotificationHandlerEEESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_IMPL_VTABLE: [usize; 7];
    static realm_rs_sr_vt_first_letter_link: [usize; 5];
    static realm_rs_sr_vt_first_letter: [usize; 5];
}

static SECTIONED_RESULTS_EMPTY: [u8; 1] = [0];

core::arch::global_asm!(include_str!("sectioned_results_rtti.s"), options(att_syntax));

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// The address of the field at byte offset `off` of `p`. Computing it is
/// safe; dereferencing it needs `p` to point to a live object with that field.
#[inline]
fn at<T>(p: *const u8, off: usize) -> *mut T {
    p.wrapping_add(off) as *mut T
}

/// `util::CheckedUniqueLock` over a `CheckedOptionalMutex`: locked only when
/// the mutex exists; `unlock()` at the end of scope (and on unwind).
struct OptLock {
    m: *mut u8,
    owns: bool,
}
impl OptLock {
    /// # Safety
    ///
    /// `m` is null or points to a live `std::mutex`.
    unsafe fn new(m: *mut u8) -> OptLock {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            if m.is_null() {
                return OptLock { m, owns: false };
            }
            let e = pthread_mutex_lock(m);
            if e != 0 {
                throw_system_error(e);
            }
            OptLock { m, owns: true }
        }
    }
}
impl Drop for OptLock {
    fn drop(&mut self) {
        if self.owns {
            // SAFETY: the guard is armed only while it owns what it releases.
            unsafe {
                pthread_mutex_unlock(self.m);
            }
        }
    }
}

/// # Safety
///
/// `sr` points to a live `SectionedResults`.
#[inline]
unsafe fn sr_lock(sr: *mut u8) -> OptLock {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        OptLock::new(*at::<*mut u8>(sr, SR_MUTEX))
    }
}

/// The address of `m_sections` (dereferencing it needs `sr` to be live).
#[inline]
fn sections(sr: *const u8) -> *mut RawVec<Section> {
    at(sr, SR_SECTIONS)
}

/// `Mixed::is_type(type_Link, type_TypedLink)`
#[inline]
fn is_link(m: &Mixed) -> bool {
    m.m_type.wrapping_sub(MIXED_LINK) & !4 == 0
}

/// `std::vector<T>::_M_default_append(n)` for a value-initialized (all zero)
/// `T`: in place when the capacity allows, else new storage of
/// `size + max(size, n)` elements, the new ones zeroed before the old ones
/// are relocated and the old buffer freed.
///
/// # Safety
///
/// `v` points to a valid `std::vector<T>` of a zero-initializable, relocatable `T`.
pub(super) unsafe fn default_append<T>(v: *mut RawVec<T>, n: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if n == 0 {
            return;
        }
        let sz = core::mem::size_of::<T>();
        let size = (*v).len();
        let room = ((*v).c as usize - (*v).e as usize) / sz;
        if room >= n {
            core::ptr::write_bytes((*v).e as *mut u8, 0, n * sz);
            (*v).e = (*v).e.add(n);
            return;
        }
        let len = size + size.max(n);
        let nb = operator_new(len * sz) as *mut T;
        core::ptr::write_bytes(nb.add(size) as *mut u8, 0, n * sz);
        core::ptr::copy_nonoverlapping((*v).b, nb, size);
        (*v).dealloc();
        (*v).b = nb;
        (*v).e = nb.add(size + n);
        (*v).c = nb.add(len);
    }
}

/// `std::vector<T>::reserve(n)` for a relocatable `T`.
///
/// # Safety
///
/// `v` points to a valid `std::vector<T>` of a relocatable `T`.
unsafe fn reserve<T>(v: *mut RawVec<T>, n: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let sz = core::mem::size_of::<T>();
        if n <= ((*v).c as usize - (*v).b as usize) / sz {
            return;
        }
        let size = (*v).len();
        let nb = operator_new(n * sz) as *mut T;
        core::ptr::copy_nonoverlapping((*v).b, nb, size);
        (*v).dealloc();
        (*v).b = nb;
        (*v).e = nb.add(size);
        (*v).c = nb.add(n);
    }
}

/// `std::vector<T>` copy constructor for a trivially copyable `T`: exactly
/// `size()` elements, no buffer when empty.
///
/// # Safety
///
/// `dst` is storage for a `std::vector<T>`; `src` points to a valid one; `T` is trivially copyable.
unsafe fn vec_copy_trivial<T>(dst: *mut RawVec<T>, src: *const RawVec<T>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = (*src).len();
        dst.write(RawVec::null());
        if n == 0 {
            return;
        }
        let nb = operator_new(n * core::mem::size_of::<T>()) as *mut T;
        core::ptr::copy_nonoverlapping((*src).b, nb, n);
        (*dst).b = nb;
        (*dst).e = nb.add(n);
        (*dst).c = nb.add(n);
    }
}

/// `std::vector<T>::operator=(const vector&)` for a trivially copyable `T`:
/// new exact storage only when the capacity is too small.
///
/// # Safety
///
/// `dst` and `src` point to valid `std::vector<T>`s; `T` is trivially copyable.
unsafe fn vec_assign_trivial<T>(dst: *mut RawVec<T>, src: *const RawVec<T>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if dst as *const RawVec<T> == src {
            return;
        }
        let n = (*src).len();
        let sz = core::mem::size_of::<T>();
        if n > ((*dst).c as usize - (*dst).b as usize) / sz {
            let nb = operator_new(n * sz) as *mut T;
            core::ptr::copy_nonoverlapping((*src).b, nb, n);
            (*dst).dealloc();
            (*dst).b = nb;
            (*dst).c = nb.add(n);
        } else {
            core::ptr::copy((*src).b, (*dst).b, n);
        }
        (*dst).e = (*dst).b.add(n);
    }
}

/// `std::vector<IndexSet>::clear()`
///
/// # Safety
///
/// `v` points to a valid `std::vector<IndexSet>`.
unsafe fn index_sets_clear(v: *mut RawVec<Set>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut p = (*v).b;
        while p != (*v).e {
            index_set_destroy(p);
            p = p.add(1);
        }
        (*v).e = (*v).b;
    }
}

/// `~vector<IndexSet>()`
///
/// # Safety
///
/// `v` points to a valid `std::vector<IndexSet>`, not used again.
unsafe fn index_sets_destroy(v: *mut RawVec<Set>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        index_sets_clear(v);
        (*v).dealloc();
    }
}

/// `std::vector<IndexSet>::resize(n)`
///
/// # Safety
///
/// `v` points to a valid `std::vector<IndexSet>`.
unsafe fn index_sets_resize(v: *mut RawVec<Set>, n: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let size = (*v).len();
        if n > size {
            default_append(v, n - size);
        } else if n < size {
            let mut p = (*v).b.add(n);
            while p != (*v).e {
                index_set_destroy(p);
                p = p.add(1);
            }
            (*v).e = (*v).b.add(n);
        }
    }
}

/// `std::vector<IndexSet>(const vector&)`: exact storage, each set copied.
///
/// # Safety
///
/// `dst` is storage for a `std::vector<IndexSet>`; `src` points to a valid one.
unsafe fn index_sets_copy(dst: *mut RawVec<Set>, src: *const RawVec<Set>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let n = (*src).len();
        dst.write(RawVec::null());
        if n == 0 {
            return;
        }
        let nb = operator_new(n * core::mem::size_of::<Set>()) as *mut Set;
        (*dst).b = nb;
        (*dst).e = nb;
        (*dst).c = nb.add(n);
        struct Partial(*mut RawVec<Set>);
        impl Drop for Partial {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { index_sets_destroy(self.0) }
            }
        }
        let g = Partial(dst);
        for i in 0..n {
            index_set_copy_construct(nb.add(i), (*src).b.add(i));
            (*dst).e = nb.add(i + 1);
        }
        core::mem::forget(g);
    }
}

/// `at(vec, index)`: the vector grows to `index + 1` sets (reserving
/// `index * 2 + 1` first when the capacity does not reach `index`).
///
/// # Safety
///
/// `v` points to a valid `std::vector<IndexSet>`.
unsafe fn at_index(v: *mut RawVec<Set>, index: usize) -> *mut Set {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if index >= (*v).len() {
            let cap = ((*v).c as usize - (*v).b as usize) / core::mem::size_of::<Set>();
            if cap <= index {
                reserve(v, index * 2 + 1);
            }
            index_sets_resize(v, index + 1);
        }
        (*v).b.add(index)
    }
}

/// The handler's `add(source, target, i)`: when `source` is not empty,
/// `target` grows to `i + 1` sets and `target[i]` gains `source`.
///
/// # Safety
///
/// `source` points to a valid `IndexSet`; `target` to a valid `std::vector<IndexSet>`.
unsafe fn add_to(source: *const Set, target: *mut RawVec<Set>, i: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if index_set_is_empty(source) {
            return;
        }
        if i >= (*target).len() {
            index_sets_resize(target, i + 1);
        }
        index_set_add_set((*target).b.add(i), source);
    }
}

/// `~vector<size_t>()` of each section, then the section buffer.
///
/// # Safety
///
/// `v` points to a valid `std::vector<Section>`.
unsafe fn sections_clear(v: *mut RawVec<Section>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut p = (*v).b;
        while p != (*v).e {
            (*p).indices.dealloc();
            p = p.add(1);
        }
        (*v).e = (*v).b;
    }
}

/// `std::list<std::string>`: a node is `next`, `prev`, then the string.
const LIST_NODE_SIZE: usize = 0x30;
const LIST_NODE_VALUE: usize = 0x10;

/// `std::list<std::string>::clear()` / the destructor's node loop.
///
/// # Safety
///
/// `list` points to a valid `std::list<std::string>`.
unsafe fn string_list_free_nodes(list: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut n = *(list as *const *mut u8);
        while n != list {
            let next = *(n as *const *mut u8);
            crate::unicode::std_string_dispose(n.add(LIST_NODE_VALUE));
            operator_delete(n, LIST_NODE_SIZE);
            n = next;
        }
    }
}
/// # Safety
///
/// `list` points to a valid `std::list<std::string>`.
unsafe fn string_list_clear(list: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        string_list_free_nodes(list);
        *(list as *mut [*mut u8; 2]) = [list, list];
        *at::<usize>(list, 0x10) = 0;
    }
}

/// `list.emplace_back(data, size).data()`
///
/// # Safety
///
/// `list` points to a valid `std::list<std::string>`; `data` is null with `size` 0, or `size` readable bytes.
unsafe fn string_list_emplace_back(list: *mut u8, data: *const u8, size: usize) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let node = operator_new(LIST_NODE_SIZE);
        struct FreeNode(*mut u8);
        impl Drop for FreeNode {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { operator_delete(self.0, LIST_NODE_SIZE) }
            }
        }
        let g = FreeNode(node);
        crate::unicode::std_string_from_bytes(node.add(LIST_NODE_VALUE), core::slice::from_raw_parts(data, size));
        core::mem::forget(g);
        list_node_hook(node, list);
        *at::<usize>(list, 0x10) += 1;
        *at::<*const u8>(node, LIST_NODE_VALUE)
    }
}

/// `create_buffered_key(key, list<string>&)`: a non-empty string or binary
/// key is pointed at a copy kept in `buffer`; an empty one at a static "".
///
/// # Safety
///
/// `key` points to a live `Mixed` whose string or binary bytes are readable; `buffer` points to a valid `std::list<std::string>`.
unsafe fn create_buffered_key_list(key: *mut Mixed, buffer: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = (*key).m_type;
        if t == 0 || (t != MIXED_STRING && t != MIXED_BINARY) {
            return;
        }
        let data = (*key).w[0] as *const u8;
        let size = (*key).w[1] as usize;
        if size == 0 {
            (*key).w = [SECTIONED_RESULTS_EMPTY.as_ptr() as u64, 0];
            return;
        }
        let p = string_list_emplace_back(buffer, data, size);
        (*key).w = [p as u64, size as u64];
    }
}

/// `create_buffered_key(key, unique_ptr<char[]>&)`: the copy is a zeroed
/// `new char[size]` filled by `strncpy`.
///
/// # Safety
///
/// `key` points to a live `Mixed` whose string or binary bytes are readable; `buffer` points to the buffer it names.
unsafe fn create_buffered_key_unique(key: *mut Mixed, buffer: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = (*key).m_type;
        if t == 0 || (t != MIXED_STRING && t != MIXED_BINARY) {
            return;
        }
        let data = (*key).w[0] as *const u8;
        let size = (*key).w[1] as usize;
        if size == 0 {
            (*key).w = [SECTIONED_RESULTS_EMPTY.as_ptr() as u64, 0];
            return;
        }
        let p = operator_new_array(size);
        if (size as isize).wrapping_sub(1) >= 0 {
            core::ptr::write_bytes(p, 0, size);
        }
        let old = core::mem::replace(&mut *buffer, p);
        if !old.is_null() {
            operator_delete_array(old);
        }
        strncpy(*buffer, data, size);
        let b = *buffer;
        if b.is_null() {
            (*key).m_type = 0;
        } else {
            (*key).m_type = t;
            (*key).w = [b as u64, size as u64];
        }
    }
}

// ---------------------------------------------------------------------------
// The key-to-index maps
// ---------------------------------------------------------------------------

/// `map.find(key)`: the node, or null.
///
/// # Safety
///
/// `h` points to a valid section-key map; `key` points to a live `Mixed` whose bytes are readable.
unsafe fn map_find(h: *const u8, key: *const Mixed) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ht::find_by::<MixedMap>(
            h,
            || crate::mixed::hash(&*key) as u64,
            |n| crate::mixed::compare(&*key, &*n.add(N_KEY).cast()) == 0,
        )
    }
}

/// `map[key]`: the value of the node for `key`, inserted (value 0) when
/// missing. The hash code is computed first, even for an empty map.
///
/// # Safety
///
/// `h` points to a valid section-key map; `key` points to a live `Mixed` whose bytes are readable.
unsafe fn map_index(h: *mut u8, key: *const Mixed) -> *mut usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let code = crate::mixed::hash(&*key) as u64;
        let bkt = code as usize % ht::bucket_count(h);
        let prev = ht::find_before_by::<MixedMap>(h, bkt, |n| crate::mixed::compare(&*key, &*n.add(N_KEY).cast()) == 0);
        if !prev.is_null() {
            let n = ht::next(prev);
            if !n.is_null() {
                return at(n, N_VALUE);
            }
        }
        let node = operator_new(MixedMap::NODE_SIZE);
        *(node as *mut *mut u8) = null_mut();
        *at::<Mixed>(node, N_KEY) = *key;
        *at::<usize>(node, N_VALUE) = 0;
        let guard = ht::ScopedNode::<MixedMap>(node, core::marker::PhantomData);
        ht::insert_unique_node::<MixedMap>(h, bkt, code, node, 1);
        core::mem::forget(guard);
        at(node, N_VALUE)
    }
}

/// # Safety
///
/// `dst` is a fresh node of the section-key map; `src` points to a constructed one.
unsafe fn map_copy_node(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::copy_nonoverlapping(src.add(N_KEY), dst.add(N_KEY), 0x20);
    }
}

// ---------------------------------------------------------------------------
// SectionedResults
// ---------------------------------------------------------------------------

/// The members after `m_results` and `m_callback`, as the constructors
/// initialize them.
///
/// # Safety
///
/// `this` is `SectionedResults` storage whose `m_results` and `m_callback` are built.
unsafe fn init_tail(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (at::<RawVec<Section>>(this, SR_SECTIONS)).write(RawVec::null());
        (at::<RawVec<Mixed>>(this, SR_PREV_INDEX_TO_KEY)).write(RawVec::null());
        ht::init(this.add(SR_CURRENT_MAP));
        ht::init(this.add(SR_PREVIOUS_MAP));
        (at::<RawVec<Path>>(this, SR_ROW_PATH)).write(RawVec::null());
        for off in [SR_PREV_BUFFERS, SR_CURRENT_BUFFERS] {
            let l = this.add(off);
            *(l as *mut [*mut u8; 2]) = [l, l];
            *at::<usize>(l, 0x10) = 0;
        }
    }
}

/// Destroys `m_results` and frees the optional mutex when a constructor
/// throws after copying the results.
struct CtorGuard(*mut u8);
impl Drop for CtorGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe {
            results_dtor(self.0.add(SR_RESULTS));
            let m = *at::<*mut u8>(self.0, SR_MUTEX);
            if !m.is_null() {
                operator_delete(m, MUTEX_SIZE);
            }
        }
    }
}

/// `SectionedResults(Results results, SectionKeyFunc section_key_func)`
///
/// # Safety
///
/// `this` is storage for a `SectionedResults`. `results` points to a live `Results`, moved from. `func` points to a live `UniqueFunction`, moved from.
#[export_name = "_ZN5realm16SectionedResultsC2ENS_7ResultsENS_4util14UniqueFunctionIFNS_5MixedES4_RKSt10shared_ptrINS_5RealmEEEEE"]
pub unsafe extern "C-unwind" fn sectioned_results_ctor2(this: *mut u8, results: *const u8, func: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *at::<*mut u8>(this, SR_MUTEX) = null_mut();
        *at::<u8>(this, SR_INITIAL) = 0;
        results_copy_ctor(this.add(SR_RESULTS), results);
        *at::<*mut u8>(this, SR_CALLBACK) = core::mem::replace(&mut *func, null_mut());
        init_tail(this);
    }
}
/// # Safety
///
/// `this` is storage for a `SectionedResults`. `results` points to a live `Results`, moved from. `func` points to a live `UniqueFunction`, moved from.
#[export_name = "_ZN5realm16SectionedResultsC1ENS_7ResultsENS_4util14UniqueFunctionIFNS_5MixedES4_RKSt10shared_ptrINS_5RealmEEEEE"]
pub unsafe extern "C-unwind" fn sectioned_results_ctor1(this: *mut u8, results: *const u8, func: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sectioned_results_ctor2(this, results, func)
    }
}

/// `SectionedResults(Results results, Results::SectionedResultsOperator op, StringData prop_name)`:
/// `builtin_comparison(results, op, prop_name)` gives the key function.
///
/// # Safety
///
/// `this` is storage for a `SectionedResults`. `results` points to a live `Results`, moved from. `name` points to `name_size` readable bytes.
#[export_name = "_ZN5realm16SectionedResultsC2ENS_7ResultsENS1_24SectionedResultsOperatorENS_10StringDataE"]
pub unsafe extern "C-unwind" fn sectioned_results_op_ctor2(this: *mut u8, results: *mut u8, op: u32, name: *const u8, name_size: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *at::<*mut u8>(this, SR_MUTEX) = null_mut();
        *at::<u8>(this, SR_INITIAL) = 0;
        results_copy_ctor(this.add(SR_RESULTS), results);
        let guard = CtorGuard(this);
        if op != 0 {
            crate::obj::throw_logic_error(
                crate::error_codes::code::IllegalOperation,
                b"Builtin section algorithm not implemented.",
            );
        }
        let f = if (results_get_type(results) ^ PROPERTY_TYPE_OBJECT) & !PROPERTY_TYPE_FLAGS == 0 {
            let t = results_get_table(results);
            let table = const_table_ref_arrow((&raw const t).cast());
            let col = crate::geospatial::table_get_column_key(table, crate::types::StringData { data: name, size: name_size });
            let f = operator_new(0x10);
            *(f as *mut *const usize) = (&raw const realm_rs_sr_vt_first_letter_link).cast::<usize>().add(2);
            *at::<i64>(f, 8) = col;
            f
        } else {
            let f = operator_new(0x10);
            *(f as *mut *const usize) = (&raw const realm_rs_sr_vt_first_letter).cast::<usize>().add(2);
            f
        };
        core::mem::forget(guard);
        *at::<*mut u8>(this, SR_CALLBACK) = f;
        init_tail(this);
    }
}
/// # Safety
///
/// `this` is storage for a `SectionedResults`. `results` points to a live `Results`, moved from. `name` points to `name_size` readable bytes.
#[export_name = "_ZN5realm16SectionedResultsC1ENS_7ResultsENS1_24SectionedResultsOperatorENS_10StringDataE"]
pub unsafe extern "C-unwind" fn sectioned_results_op_ctor1(this: *mut u8, results: *mut u8, op: u32, name: *const u8, name_size: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sectioned_results_op_ctor2(this, results, op, name, name_size)
    }
}

/// `Mixed` with `StringData` from `v.size() > 0 ? v.prefix(1) : ""`: a
/// null `v` with a size leaves only the type (null) written.
///
/// # Safety
///
/// `ret` is storage for a `Mixed`. `data` is null, or points to `size` bytes that outlive the result.
unsafe fn first_letter(ret: *mut Mixed, data: *const u8, size: usize) -> *mut Mixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if size == 0 {
            (*ret).w = [SECTIONED_RESULTS_EMPTY.as_ptr() as u64, 0];
            (*ret).m_type = MIXED_STRING;
        } else if data.is_null() {
            (*ret).m_type = 0;
        } else {
            (*ret).w = [data as u64, 1];
            (*ret).m_type = MIXED_STRING;
        }
        ret
    }
}

/// The `FirstLetter` key function of an object collection: the first
/// letter of the linked object's `col_key` string.
///
/// # Safety
///
/// `ret` is storage for a `Mixed`. `this` points to the `FirstLetter` callable. `value` points to a live link `Mixed`. `realm` points to a live `shared_ptr<Realm>`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_sr_first_letter_link_call(
    ret: *mut Mixed,
    this: *mut u8,
    value: *mut Mixed,
    realm: *const [usize; 2],
) -> *mut Mixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let key = (*value).w[0] as i64;
        let table = (*value).w[1] as u32;
        let group = realm_read_group((*realm)[0] as *mut u8);
        let mut obj = [0u64; L::Obj_SIZE / 8];
        crate::group::get_object(obj.as_mut_ptr().cast(), group, crate::types::ObjLink::new(key, table as u32));
        let v = obj_get_string(obj.as_ptr().cast(), *at::<i64>(this, 8));
        first_letter(ret, v.data, v.size)
    }
}

/// The `FirstLetter` key function of a string collection.
///
/// # Safety
///
/// `ret` is storage for a `Mixed`. `value` points to a live `Mixed` whose string bytes are readable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_sr_first_letter_call(
    ret: *mut Mixed,
    _this: *mut u8,
    value: *mut Mixed,
    _realm: *const [usize; 2],
) -> *mut Mixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // `get_string()` of a null Mixed is a null StringData.
        let (data, size) = if (*value).w[1] == 0 || (*value).m_type == 0 {
            (null_mut::<u8>() as *const u8, 0)
        } else {
            ((*value).w[0] as *const u8, (*value).w[1] as usize)
        };
        first_letter(ret, data, size)
    }
}

#[no_mangle]
pub extern "C" fn realm_rs_sr_first_letter_d2(_this: *mut u8) {}
/// # Safety
///
/// `this` points to a heap `FirstLetter` callable, not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_sr_first_letter_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        operator_delete(this, 0x10);
    }
}

/// `~SectionedResults()`
///
/// # Safety
///
/// `this` points to a live `SectionedResults`. It is not used again.
#[export_name = "_ZN5realm16SectionedResultsD2Ev"]
pub unsafe extern "C" fn sectioned_results_dtor2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        string_list_free_nodes(this.add(SR_CURRENT_BUFFERS));
        string_list_free_nodes(this.add(SR_PREV_BUFFERS));
        (*at::<RawVec<Path>>(this, SR_ROW_PATH)).dealloc();
        ht::destroy::<MixedMap>(this.add(SR_PREVIOUS_MAP));
        ht::destroy::<MixedMap>(this.add(SR_CURRENT_MAP));
        (*at::<RawVec<Mixed>>(this, SR_PREV_INDEX_TO_KEY)).dealloc();
        let s = sections(this);
        sections_clear(s);
        (*s).dealloc();
        let f = *at::<*mut u8>(this, SR_CALLBACK);
        if !f.is_null() {
            uf_delete(f);
        }
        results_dtor(this.add(SR_RESULTS));
        let m = *at::<*mut u8>(this, SR_MUTEX);
        if !m.is_null() {
            operator_delete(m, MUTEX_SIZE);
        }
    }
}
/// # Safety
///
/// `this` points to a live `SectionedResults`. It is not used again.
#[export_name = "_ZN5realm16SectionedResultsD1Ev"]
pub unsafe extern "C" fn sectioned_results_dtor1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sectioned_results_dtor2(this)
    }
}

/// `delete impl` through `UniqueFunction::Impl`'s deleting destructor.
///
/// # Safety
///
/// `f` is null or a heap `UniqueFunction` callable, not used again.
unsafe fn uf_delete(f: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let vt = *(f as *const *const unsafe extern "C" fn(*mut u8));
        (*vt.add(UF_D0))(f);
    }
}

/// `void calculate_sections_if_required()`
///
/// # Safety
///
/// `this` points to a live `SectionedResults`.
#[export_name = "_ZN5realm16SectionedResults30calculate_sections_if_requiredEv"]
pub unsafe extern "C-unwind" fn calculate_sections_if_required(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let results = this.add(SR_RESULTS);
        if *at::<u32>(results, RESULTS_UPDATE_POLICY) == UPDATE_POLICY_NEVER {
            return;
        }
        let initial = *at::<u8>(this, SR_INITIAL) != 0;
        if (results_is_frozen(results) || !results_has_changed(results)) && initial {
            return;
        }
        {
            let _lock = OptLock::new(*at::<*mut u8>(results, RESULTS_MUTEX));
            results_ensure_up_to_date(results, EVALUATE_NORMAL);
        }
        calculate_sections(this);
    }
}

/// `void calculate_sections()`
///
/// # Safety
///
/// `this` points to a live `SectionedResults`.
#[export_name = "_ZN5realm16SectionedResults18calculate_sectionsEv"]
pub unsafe extern "C-unwind" fn calculate_sections(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // m_previous_str_buffers.clear(); swap(m_current_str_buffers)
        let prev_buf = this.add(SR_PREV_BUFFERS);
        let cur_buf = this.add(SR_CURRENT_BUFFERS);
        string_list_clear(prev_buf);
        list_node_swap(prev_buf, cur_buf);
        let ps = *at::<usize>(prev_buf, 0x10);
        *at::<usize>(prev_buf, 0x10) = *at::<usize>(cur_buf, 0x10);
        *at::<usize>(cur_buf, 0x10) = ps;

        // m_previous_key_to_index.clear(); swap(m_current_key_to_index)
        let prev_map = this.add(SR_PREVIOUS_MAP);
        let cur_map = this.add(SR_CURRENT_MAP);
        ht::clear::<MixedMap>(prev_map);
        ht::swap::<MixedMap>(prev_map, cur_map);

        // m_previous_index_to_key = keys of m_sections
        let p2k = at::<RawVec<Mixed>>(this, SR_PREV_INDEX_TO_KEY);
        (*p2k).e = (*p2k).b;
        let s = sections(this);
        let mut p = (*s).b;
        while p != (*s).e {
            (*p2k).push((*p).key);
            p = p.add(1);
        }

        sections_clear(s);
        let path = at::<RawVec<Path>>(this, SR_ROW_PATH);
        (*path).e = (*path).b;
        let results = this.add(SR_RESULTS);
        let size = results_size(results);
        default_append(path, size);

        for i in 0..size {
            let mut value = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
            results_get_any((&raw mut value).cast(), results, i);
            let f = *at::<*mut u8>(this, SR_CALLBACK);
            let vt = *(f as *const *const unsafe extern "C-unwind" fn(*mut Mixed, *mut u8, *mut Mixed, *const u8) -> *mut Mixed);
            let mut key = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
            (*vt.add(UF_CALL))(&mut key, f, &mut value, results);
            if is_link(&key) {
                crate::tokenizer::throw_invalid_argument(b"Links are not supported as section keys.");
            }
            let node = map_find(cur_map, &key);
            if node.is_null() {
                create_buffered_key_list(&mut key, cur_buf);
                let idx = (*s).len();
                let ind = operator_new(8) as *mut usize;
                ind.write(i);
                // The section's index buffer is freed if growing the sections throws.
                struct IndGuard(*mut usize);
                impl Drop for IndGuard {
                    fn drop(&mut self) {
                        // SAFETY: the guard is armed only while it owns what it releases.
                        unsafe { operator_delete(self.0.cast(), 8) }
                    }
                }
                let ind_guard = IndGuard(ind);
                (*s).push(Section { index: idx, key, indices: RawVec { b: ind, e: ind.add(1), c: ind.add(1) } });
                core::mem::forget(ind_guard);
                *map_index(cur_map, &key) = idx;
                *(*path).b.add(i) = Path { section: idx, row: 0 };
            } else {
                let section = (*s).b.add(*at::<usize>(node, N_VALUE));
                (*section).indices.push(i);
                *(*path).b.add(i) = Path { section: (*section).index, row: (*section).indices.len() - 1 };
            }
        }
        if *at::<u8>(this, SR_INITIAL) == 0 {
            ht::copy_assign::<MixedMap>(prev_map, cur_map, map_copy_node);
            let mut p = (*s).b;
            while p != (*s).e {
                (*p2k).push((*p).key);
                p = p.add(1);
            }
        }
        *at::<u8>(this, SR_INITIAL) = 1;
    }
}

/// `size_t size()`
///
/// # Safety
///
/// `this` points to a live `SectionedResults`.
#[export_name = "_ZN5realm16SectionedResults4sizeEv"]
pub unsafe extern "C-unwind" fn sectioned_results_size(this: *mut u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = sr_lock(this);
        results_validate_read(this.add(SR_RESULTS));
        calculate_sections_if_required(this);
        (*sections(this)).len()
    }
}

/// `ResultsSection operator[](size_t idx)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `SectionedResults`.
#[export_name = "_ZN5realm16SectionedResultsixEm"]
pub unsafe extern "C-unwind" fn sectioned_results_at(ret: *mut u8, this: *mut u8, idx: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s = sectioned_results_size(this);
        if idx >= s {
            crate::cluster_tree::throw_out_of_bounds(b"SectionedResults[]", idx, s);
        }
        let _lock = sr_lock(this);
        let key = (*(*sections(this)).b.add(idx)).key;
        results_section_ctor2(ret, this, key);
        ret
    }
}

/// `ResultsSection operator[](Mixed key)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `SectionedResults`.
#[export_name = "_ZN5realm16SectionedResultsixENS_5MixedE"]
pub unsafe extern "C-unwind" fn sectioned_results_at_key(ret: *mut u8, this: *mut u8, key: Mixed) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = sr_lock(this);
        results_validate_read(this.add(SR_RESULTS));
        calculate_sections_if_required(this);
        if map_find(this.add(SR_CURRENT_MAP), &key).is_null() {
            throw_key_not_found(&key);
        }
        results_section_ctor2(ret, this, key);
        ret
    }
}

/// `throw InvalidArgument(util::format("Section key %1 not found.", key))`
///
/// # Safety
///
/// `key`'s string or binary bytes are readable.
#[cold]
unsafe fn throw_key_not_found(key: &Mixed) -> ! {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        use crate::exceptions::InvalidArgument;
        let pe = PendingException::new(L::Exception_SIZE);
        let mut msg = StdStringObj::new();
        let args = [crate::db::p_callback((key as *const Mixed).cast(), print_mixed_cb)];
        crate::db::format_into(msg.ptr(), c"Section key %1 not found.", &args);
        msg.constructed(crate::unicode::std_string_dispose);
        let s = crate::serializer::s_bytes(msg.ptr());
        crate::exceptions::invalid_argument_msg_c1(pe.ptr(), s.len(), s.as_ptr());
        msg.destroy();
        /// The thrown exception's destructor.
        ///
        /// # Safety
        /// `p` points to the constructed exception, not used again.
        unsafe extern "C" fn d1(p: *mut u8) {
            // SAFETY: the runtime calls this once on the constructed exception.
            unsafe { InvalidArgument::d1(p) }
        }
        pe.throw(InvalidArgument::TI.as_ptr().cast(), d1)
    }
}

/// `Printable(Mixed)`'s callback: `os << mixed`.
///
/// # Safety
///
/// `os` points to a live `std::ostream`; `p` points to a live `Mixed` whose bytes are readable.
unsafe extern "C-unwind" fn print_mixed_cb(os: *mut u8, p: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::mixed::ostream_mixed(os.cast(), p.cast());
    }
}

/// Moves the `std::optional<KeyPathArray>` argument into a local, which is
/// destroyed after the call.
///
/// # Safety
///
/// `dst` is storage for a `std::optional<KeyPathArray>`; `src` points to a valid one, moved from.
unsafe fn take_key_paths(dst: *mut OptKeyPaths, src: *mut OptKeyPaths) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (*dst).engaged = 0;
        if (*src).engaged != 0 {
            (*dst).v = core::mem::replace(&mut (*src).v, [0; 3]);
            (*dst).engaged = 1;
        }
    }
}

/// `~optional<KeyPathArray>()`
///
/// # Safety
///
/// `kp` points to a valid `std::optional<KeyPathArray>`, not used again.
unsafe fn key_paths_destroy(kp: *mut OptKeyPaths) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if (*kp).engaged == 0 {
            return;
        }
        (*kp).engaged = 0;
        let [b, e, c] = (*kp).v;
        let mut inner = b;
        while inner != e {
            let [ib, _, ic] = *(inner as *const [usize; 3]);
            if ib != 0 {
                operator_delete(ib as *mut u8, ic - ib);
            }
            inner += 24;
        }
        if b != 0 {
            operator_delete(b as *mut u8, c - b);
        }
    }
}
struct KeyPathsGuard(*mut OptKeyPaths);
impl Drop for KeyPathsGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe { key_paths_destroy(self.0) }
    }
}

/// `std::optional<KeyPathArray>` copy constructor: the outer and each inner
/// vector get exact storage.
///
/// # Safety
///
/// `dst` is storage for a `std::optional<KeyPathArray>`; `src` points to a valid one.
unsafe fn key_paths_copy(dst: *mut OptKeyPaths, src: *const OptKeyPaths) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (*dst).engaged = 0;
        if (*src).engaged == 0 {
            return;
        }
        let [b, e, _] = (*src).v;
        let n = (e - b) / 24;
        let nb = if n == 0 { 0 } else { operator_new(n * 24) as usize };
        (*dst).v = [nb, nb, nb + n * 24];
        (*dst).engaged = 1;
        let g = KeyPathsGuard(dst);
        let mut i = 0;
        while i < n {
            let src_inner = (b + i * 24) as *const RawVec<[u64; 2]>;
            let dst_inner = (nb + i * 24) as *mut RawVec<[u64; 2]>;
            vec_copy_trivial(dst_inner, src_inner);
            (*dst).v[1] = nb + (i + 1) * 24;
            i += 1;
        }
        core::mem::forget(g);
    }
}

/// `SectionedResultsNotificationHandler(*this, std::move(callback), filter)`
/// wrapped in `CollectionChangeCallback`, then
/// `m_results.add_notification_callback(..., std::move(key_path_array))`.
///
/// # Safety
///
/// `ret` is storage for a `NotificationToken`. `this` points to a live `SectionedResults`. `cb` points to a live `UniqueFunction`, moved from. `key_paths` points to a valid `std::optional<KeyPathArray>`, moved from.
unsafe fn add_callback(ret: *mut u8, this: *mut u8, cb: *mut *mut u8, key_paths: *mut OptKeyPaths, filter: Option<Mixed>) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut kp = core::mem::MaybeUninit::<OptKeyPaths>::uninit();
        let kpp = kp.as_mut_ptr();
        take_key_paths(kpp, key_paths);
        let _kp_guard = KeyPathsGuard(kpp);

        // The handler on the stack.
        let mut h = [0u64; HANDLER_SIZE / 8];
        let hp = h.as_mut_ptr() as *mut u8;
        *at::<*mut u8>(hp, H_CB) = core::mem::replace(&mut *cb, null_mut());
        *at::<*mut u8>(hp, H_SR) = this;
        let hg = HandlerGuard(hp);
        vec_copy_trivial(at::<RawVec<Path>>(hp, H_PREV_PATH), at::<RawVec<Path>>(this, SR_ROW_PATH));
        if let Some(k) = filter {
            *at::<Mixed>(hp, H_FILTER) = k;
            *at::<u8>(hp, H_FILTER_ENGAGED) = 1;
        }
        *at::<u8>(hp, H_DELIVER_INITIAL) = 1;

        // CollectionChangeCallback(std::move(handler)): make_shared<Impl<...>>.
        let block = operator_new(IMPL_BLOCK);
        *(block as *mut *const usize) = (&raw const SP_IMPL_VTABLE).cast::<usize>().add(2);
        *at::<u64>(block, 8) = SP_COUNTS_ONE;
        let imp = block.add(0x10);
        *(imp as *mut *const usize) = (&raw const IMPL_VTABLE).cast::<usize>().add(2);
        core::ptr::copy_nonoverlapping(hp, imp.add(8), HANDLER_SIZE);
        // The moved-from handler owns nothing.
        core::ptr::write_bytes(hp, 0, HANDLER_SIZE);
        let mut callback = SpTemp([imp as usize, block as usize]);

        results_add_notification_callback(ret, this.add(SR_RESULTS), &mut callback.0, kpp.cast());
        drop(callback);
        drop(hg);
        ret
    }
}

struct HandlerGuard(*mut u8);
impl Drop for HandlerGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe { handler_destroy(self.0) }
    }
}

/// `NotificationToken add_notification_callback(callback, key_path_array) &`
///
/// # Safety
///
/// `ret` is storage for a `NotificationToken`. `this` points to a live `SectionedResults`. `cb` points to a live `UniqueFunction`, moved from. `key_paths` points to a valid `std::optional<KeyPathArray>`, moved from.
#[export_name = "_ZNR5realm16SectionedResults25add_notification_callbackEONS_4util14UniqueFunctionIFvNS_25SectionedResultsChangeSetEEEESt8optionalISt6vectorIS8_ISt4pairINS_8TableKeyENS_6ColKeyEESaISC_EESaISE_EEE"]
pub unsafe extern "C-unwind" fn sectioned_results_add_notification_callback(
    ret: *mut u8,
    this: *mut u8,
    cb: *mut *mut u8,
    key_paths: *mut OptKeyPaths,
) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        add_callback(ret, this, cb, key_paths, None)
    }
}

/// `NotificationToken add_notification_callback_for_section(section_key, callback, key_path_array)`
///
/// # Safety
///
/// `ret` is storage for a `NotificationToken`. `this` points to a live `SectionedResults`. `cb` points to a live `UniqueFunction`, moved from. `key_paths` points to a valid `std::optional<KeyPathArray>`, moved from.
#[export_name = "_ZN5realm16SectionedResults37add_notification_callback_for_sectionENS_5MixedEONS_4util14UniqueFunctionIFvNS_25SectionedResultsChangeSetEEEESt8optionalISt6vectorIS9_ISt4pairINS_8TableKeyENS_6ColKeyEESaISD_EESaISF_EEE"]
pub unsafe extern "C-unwind" fn sectioned_results_add_notification_callback_for_section(
    ret: *mut u8,
    this: *mut u8,
    key: Mixed,
    cb: *mut *mut u8,
    key_paths: *mut OptKeyPaths,
) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        add_callback(ret, this, cb, key_paths, Some(key))
    }
}

/// `SectionedResults copy(Results&& results)`: a frozen copy whose sections
/// keep buffered keys of their own and whose callback is empty.
///
/// # Safety
///
/// `ret` is storage for a `SectionedResults`. `this` points to a live `SectionedResults`. `results` points to a live `Results`, moved from.
#[export_name = "_ZN5realm16SectionedResults4copyEONS_7ResultsE"]
pub unsafe extern "C-unwind" fn sectioned_results_copy(ret: *mut u8, this: *mut u8, results: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = sr_lock(this);
        calculate_sections_if_required(this);
        *at::<*mut u8>(ret, SR_MUTEX) = null_mut();
        *at::<u8>(ret, SR_INITIAL) = 0;
        results_default_ctor(ret.add(SR_RESULTS));
        *at::<u8>(ret, SR_INITIAL) = 1;
        *at::<*mut u8>(ret, SR_CALLBACK) = null_mut();
        init_tail(ret);
        struct Ret(*mut u8);
        impl Drop for Ret {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { sectioned_results_dtor2(self.0) }
            }
        }
        let rg = Ret(ret);
        results_move_assign(ret.add(SR_RESULTS), results);

        // ret.m_sections = m_sections
        let src = sections(this);
        let dst = sections(ret);
        let n = (*src).len();
        if n != 0 {
            let nb = operator_new(n * core::mem::size_of::<Section>()) as *mut Section;
            (*dst).b = nb;
            (*dst).e = nb;
            (*dst).c = nb.add(n);
            for i in 0..n {
                let from = (*src).b.add(i);
                let to = nb.add(i);
                (*to).index = (*from).index;
                (*to).key = (*from).key;
                vec_copy_trivial(&mut (*to).indices, &(*from).indices);
                (*dst).e = nb.add(i + 1);
            }
        }
        let cur_buf = ret.add(SR_CURRENT_BUFFERS);
        let cur_map = ret.add(SR_CURRENT_MAP);
        let mut p = (*dst).b;
        while p != (*dst).e {
            create_buffered_key_list(&mut (*p).key, cur_buf);
            let index = (*p).index;
            *map_index(cur_map, &(*p).key) = index;
            p = p.add(1);
        }
        core::mem::forget(rg);
        ret
    }
}

/// `SectionedResults snapshot()`
///
/// # Safety
///
/// `ret` is storage for a `SectionedResults`. `this` points to a live `SectionedResults`.
#[export_name = "_ZN5realm16SectionedResults8snapshotEv"]
pub unsafe extern "C-unwind" fn sectioned_results_snapshot(ret: *mut u8, this: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut r = [0u64; RESULTS_SIZE / 8];
        let rp = r.as_mut_ptr() as *mut u8;
        results_snapshot_const(rp, this.add(SR_RESULTS));
        let g = ResultsGuard(rp);
        sectioned_results_copy(ret, this, rp);
        drop(g);
        ret
    }
}

/// `SectionedResults freeze(std::shared_ptr<Realm> const& frozen_realm)`
///
/// # Safety
///
/// `ret` is storage for a `SectionedResults`. `this` points to a live `SectionedResults`. `realm` points to a live `shared_ptr<Realm>`.
#[export_name = "_ZN5realm16SectionedResults6freezeERKSt10shared_ptrINS_5RealmEE"]
pub unsafe extern "C-unwind" fn sectioned_results_freeze(ret: *mut u8, this: *mut u8, realm: *const [usize; 2]) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut r = [0u64; RESULTS_SIZE / 8];
        let rp = r.as_mut_ptr() as *mut u8;
        results_freeze(rp, this.add(SR_RESULTS), realm);
        let g = ResultsGuard(rp);
        sectioned_results_copy(ret, this, rp);
        drop(g);
        ret
    }
}

struct ResultsGuard(*mut u8);
impl Drop for ResultsGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe { results_dtor(self.0) }
    }
}

/// `bool is_valid() const`
///
/// # Safety
///
/// `this` points to a live `SectionedResults`.
#[export_name = "_ZNK5realm16SectionedResults8is_validEv"]
pub unsafe extern "C-unwind" fn sectioned_results_is_valid(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_is_valid(this.add(SR_RESULTS))
    }
}

/// `void check_valid() const`
///
/// # Safety
///
/// `this` points to a live `SectionedResults`.
#[export_name = "_ZNK5realm16SectionedResults11check_validEv"]
pub unsafe extern "C-unwind" fn sectioned_results_check_valid(this: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_validate_read(this.add(SR_RESULTS))
    }
}

/// `bool is_frozen() const`
///
/// # Safety
///
/// `this` points to a live `SectionedResults`.
#[export_name = "_ZNK5realm16SectionedResults9is_frozenEv"]
pub unsafe extern "C-unwind" fn sectioned_results_is_frozen(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_is_frozen(this.add(SR_RESULTS))
    }
}

/// `void reset_section_callback(SectionKeyFunc section_callback)`
///
/// # Safety
///
/// `this` points to a live `SectionedResults`. `func` points to a live `UniqueFunction`, moved from.
#[export_name = "_ZN5realm16SectionedResults22reset_section_callbackENS_4util14UniqueFunctionIFNS_5MixedES3_RKSt10shared_ptrINS_5RealmEEEEE"]
pub unsafe extern "C-unwind" fn sectioned_results_reset_section_callback(this: *mut u8, func: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let _lock = sr_lock(this);
        let new = core::mem::replace(&mut *func, null_mut());
        let old = core::mem::replace(&mut *at::<*mut u8>(this, SR_CALLBACK), new);
        if !old.is_null() {
            uf_delete(old);
        }
        *at::<u8>(this, SR_INITIAL) = 0;
        sections_clear(sections(this));
        let p2k = at::<RawVec<Mixed>>(this, SR_PREV_INDEX_TO_KEY);
        (*p2k).e = (*p2k).b;
        ht::clear::<MixedMap>(this.add(SR_CURRENT_MAP));
        ht::clear::<MixedMap>(this.add(SR_PREVIOUS_MAP));
        let path = at::<RawVec<Path>>(this, SR_ROW_PATH);
        (*path).e = (*path).b;
    }
}

// ---------------------------------------------------------------------------
// ResultsSection
// ---------------------------------------------------------------------------

/// `ResultsSection(SectionedResults* parent, Mixed key)`
///
/// # Safety
///
/// `this` is storage for a `ResultsSection`. `parent` points to a live `SectionedResults`; `key`'s bytes are readable.
#[export_name = "_ZN5realm14ResultsSectionC2EPNS_16SectionedResultsENS_5MixedE"]
pub unsafe extern "C-unwind" fn results_section_ctor2(this: *mut u8, parent: *mut u8, key: Mixed) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *at::<*mut u8>(this, RS_PARENT) = parent;
        *at::<Mixed>(this, RS_KEY) = key;
        *at::<*mut u8>(this, RS_BUFFER) = null_mut();
        create_buffered_key_unique(at(this, RS_KEY), at(this, RS_BUFFER));
    }
}
/// # Safety
///
/// `this` is storage for a `ResultsSection`. `parent` points to a live `SectionedResults`; `key`'s bytes are readable.
#[export_name = "_ZN5realm14ResultsSectionC1EPNS_16SectionedResultsENS_5MixedE"]
pub unsafe extern "C-unwind" fn results_section_ctor1(this: *mut u8, parent: *mut u8, key: Mixed) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_section_ctor2(this, parent, key)
    }
}

/// `Section* get_if_valid() const`
///
/// # Safety
///
/// `this` points to a live `ResultsSection`.
#[export_name = "_ZNK5realm14ResultsSection12get_if_validEv"]
pub(super) unsafe extern "C-unwind" fn results_section_get_if_valid(this: *const u8) -> *mut Section {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let parent = *at::<*mut u8>(this, RS_PARENT);
        if !sectioned_results_is_valid(parent) {
            return null_mut();
        }
        let _lock = sr_lock(parent);
        calculate_sections_if_required(parent);
        let node = map_find(parent.add(SR_CURRENT_MAP), at(this, RS_KEY));
        if node.is_null() {
            return null_mut();
        }
        (*sections(parent)).b.add(*at::<usize>(node, N_VALUE))
    }
}

/// `bool is_valid() const`
///
/// # Safety
///
/// `this` points to a live `ResultsSection`.
#[export_name = "_ZNK5realm14ResultsSection8is_validEv"]
pub unsafe extern "C-unwind" fn results_section_is_valid(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        !results_section_get_if_valid(this).is_null()
    }
}

/// `Section* get_section() const`
///
/// # Safety
///
/// `this` points to a live `ResultsSection`.
#[export_name = "_ZNK5realm14ResultsSection11get_sectionEv"]
pub(super) unsafe extern "C-unwind" fn results_section_get_section(this: *const u8) -> *mut Section {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s = results_section_get_if_valid(this);
        if s.is_null() {
            crate::obj::throw_stale_accessor(b"Access to invalidated Results objects");
        }
        s
    }
}

/// `Mixed operator[](size_t idx) const`
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `ResultsSection`.
#[export_name = "_ZNK5realm14ResultsSectionixEm"]
pub unsafe extern "C-unwind" fn results_section_at(ret: *mut Mixed, this: *const u8, idx: usize) -> *mut Mixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s = results_section_get_section(this);
        let size = (*s).indices.len();
        if idx >= size {
            crate::cluster_tree::throw_out_of_bounds(b"ResultsSection[]", idx, size);
        }
        let parent = *at::<*mut u8>(this, RS_PARENT);
        results_get_any(ret.cast(), parent.add(SR_RESULTS), *(*s).indices.b.add(idx)).cast()
    }
}

/// `Mixed key()`
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `ResultsSection`.
#[export_name = "_ZN5realm14ResultsSection3keyEv"]
pub unsafe extern "C-unwind" fn results_section_key(ret: *mut Mixed, this: *mut u8) -> *mut Mixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !results_section_is_valid(this) {
            crate::obj::throw_stale_accessor(b"Access to invalidated Results objects");
        }
        *ret = *at::<Mixed>(this, RS_KEY);
        ret
    }
}

/// `size_t index()`
///
/// # Safety
///
/// `this` points to a live `ResultsSection`.
#[export_name = "_ZN5realm14ResultsSection5indexEv"]
pub unsafe extern "C-unwind" fn results_section_index(this: *mut u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (*results_section_get_section(this)).index
    }
}

/// `size_t size()`
///
/// # Safety
///
/// `this` points to a live `ResultsSection`.
#[export_name = "_ZN5realm14ResultsSection4sizeEv"]
pub unsafe extern "C-unwind" fn results_section_size(this: *mut u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (*results_section_get_section(this)).indices.len()
    }
}

/// `NotificationToken add_notification_callback(callback, key_path_array) &`:
/// the parent's callback for this section, with a copy of the key paths.
///
/// # Safety
///
/// `ret` is storage for a `NotificationToken`. `this` points to a live `ResultsSection`. `cb` points to a live `UniqueFunction`, moved from. `key_paths` points to a valid `std::optional<KeyPathArray>`, moved from.
#[export_name = "_ZNR5realm14ResultsSection25add_notification_callbackEONS_4util14UniqueFunctionIFvNS_25SectionedResultsChangeSetEEEESt8optionalISt6vectorIS8_ISt4pairINS_8TableKeyENS_6ColKeyEESaISC_EESaISE_EEE"]
pub unsafe extern "C-unwind" fn results_section_add_notification_callback(
    ret: *mut u8,
    this: *mut u8,
    cb: *mut *mut u8,
    key_paths: *mut OptKeyPaths,
) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let parent = *at::<*mut u8>(this, RS_PARENT);
        let mut kp = core::mem::MaybeUninit::<OptKeyPaths>::uninit();
        let kpp = kp.as_mut_ptr();
        key_paths_copy(kpp, key_paths);
        let _g = KeyPathsGuard(kpp);
        sectioned_results_add_notification_callback_for_section(ret, parent, *at::<Mixed>(this, RS_KEY), cb, kpp)
    }
}

// ---------------------------------------------------------------------------
// SectionedResultsNotificationHandler
// ---------------------------------------------------------------------------

/// The address of the handler's `vector<IndexSet>` at `off` (dereferencing
/// it needs `h` to be live).
#[inline]
fn hv(h: *mut u8, off: usize) -> *mut RawVec<Set> {
    at(h, off)
}

/// `~SectionedResultsNotificationHandler()`
///
/// # Safety
///
/// `h` points to a constructed `SectionedResultsNotificationHandler`, not used again.
unsafe fn handler_destroy(h: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        index_sets_destroy(hv(h, H_NEW_MODIFICATIONS));
        index_set_destroy(at(h, H_SECTIONS_TO_DELETE));
        index_set_destroy(at(h, H_SECTIONS_TO_INSERT));
        index_sets_destroy(hv(h, H_DELETIONS));
        index_sets_destroy(hv(h, H_MODIFICATIONS));
        index_sets_destroy(hv(h, H_INSERTIONS));
        (*at::<RawVec<Path>>(h, H_PREV_PATH)).dealloc();
        let cb = *at::<*mut u8>(h, H_CB);
        if !cb.is_null() {
            uf_delete(cb);
        }
    }
}

/// `populate(src, mapping, filter, dst)`: the rows of `src` that map into
/// section `filter`.
///
/// # Safety
///
/// `src` points to a valid `IndexSet`; `mapping` to a valid `std::vector<Path>`; `dst` to a valid `std::vector<IndexSet>`.
unsafe fn populate(src: *const Set, mapping: *const RawVec<Path>, filter: usize, dst: *mut RawVec<Set>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        for_each_index(src, |index| {
            let p = *(*mapping).b.add(index);
            if p.section == filter {
                index_set_add(at_index(dst, p.section), p.row);
            }
        });
    }
}

/// `void section_initial_changes(CollectionChangeSet const& c)`
///
/// # Safety
///
/// `h` points to a constructed `SectionedResultsNotificationHandler`; `c` points to a live `CollectionChangeSet`.
unsafe fn section_initial_changes(h: *mut u8, c: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        index_sets_clear(hv(h, H_INSERTIONS));
        index_sets_clear(hv(h, H_MODIFICATIONS));
        index_sets_clear(hv(h, H_DELETIONS));
        index_set_clear(at(h, H_SECTIONS_TO_INSERT));
        index_set_clear(at(h, H_SECTIONS_TO_DELETE));
        index_sets_clear(hv(h, H_NEW_MODIFICATIONS));

        let sr = *at::<*mut u8>(h, H_SR);
        let prev_path = at::<RawVec<Path>>(h, H_PREV_PATH);
        let path = at::<RawVec<Path>>(sr, SR_ROW_PATH);
        if *at::<u8>(h, H_FILTER_ENGAGED) != 0 {
            let filter = at::<Mixed>(h, H_FILTER);
            let get_index = |map: *mut u8| {
                let n = map_find(map, filter);
                if n.is_null() {
                    NPOS
                } else {
                    *at::<usize>(n, N_VALUE)
                }
            };
            let old_index = get_index(sr.add(SR_PREVIOUS_MAP));
            let new_index = get_index(sr.add(SR_CURRENT_MAP));
            if old_index == NPOS && new_index == NPOS {
                return;
            }
            if old_index == NPOS && new_index != NPOS {
                index_set_add(at(h, H_SECTIONS_TO_INSERT), new_index);
            } else if old_index != NPOS && new_index == NPOS {
                index_set_add(at(h, H_SECTIONS_TO_DELETE), old_index);
            }
            populate(at(c, CCS_INSERTIONS), path, new_index, hv(h, H_INSERTIONS));
            populate(at(c, CCS_MODIFICATIONS), prev_path, old_index, hv(h, H_MODIFICATIONS));
            populate(at(c, CCS_MODIFICATIONS_NEW), path, new_index, hv(h, H_NEW_MODIFICATIONS));
            if new_index != NPOS {
                populate(at(c, CCS_DELETIONS), prev_path, old_index, hv(h, H_DELETIONS));
            }
            return;
        }

        // Sections inserted and deleted.
        let s = sections(sr);
        let mut p = (*s).b;
        while p != (*s).e {
            if map_find(sr.add(SR_PREVIOUS_MAP), &(*p).key).is_null() {
                index_set_add(at(h, H_SECTIONS_TO_INSERT), (*p).index);
            }
            p = p.add(1);
        }
        let mut n = ht::begin(sr.add(SR_PREVIOUS_MAP));
        while !n.is_null() {
            if map_find(sr.add(SR_CURRENT_MAP), at(n, N_KEY)).is_null() {
                index_set_add(at(h, H_SECTIONS_TO_DELETE), *at::<usize>(n, N_VALUE));
            }
            n = ht::next(n);
        }

        // The change indexes grouped by section.
        for_each_index(at(c, CCS_INSERTIONS), |index| {
            let p = *(*path).b.add(index);
            index_set_add(at_index(hv(h, H_INSERTIONS), p.section), p.row);
        });
        for_each_index(at(c, CCS_MODIFICATIONS), |index| {
            let p = *(*prev_path).b.add(index);
            index_set_add(at_index(hv(h, H_MODIFICATIONS), p.section), p.row);
        });
        for_each_index(at(c, CCS_MODIFICATIONS_NEW), |index| {
            let p = *(*path).b.add(index);
            index_set_add(at_index(hv(h, H_NEW_MODIFICATIONS), p.section), p.row);
        });
        for_each_index(at(c, CCS_DELETIONS), |index| {
            let p = *(*prev_path).b.add(index);
            if !index_set_contains(at(h, H_SECTIONS_TO_DELETE), p.section) {
                index_set_add(at_index(hv(h, H_DELETIONS), p.section), p.row);
            }
        });
    }
}

/// `SectionedResultsChangeSet`, passed by value to the callback.
#[repr(C)]
struct ChangeSet {
    insertions: RawVec<Set>,
    modifications: RawVec<Set>,
    deletions: RawVec<Set>,
    sections_to_insert: Set,
    sections_to_delete: Set,
}
const _: () = assert!(core::mem::size_of::<ChangeSet>() == 5 * 24);
struct ChangeSetGuard(*mut ChangeSet, u8);
impl Drop for ChangeSetGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe {
            let c = self.0;
            if self.1 >= 5 {
                index_set_destroy(&mut (*c).sections_to_delete);
            }
            if self.1 >= 4 {
                index_set_destroy(&mut (*c).sections_to_insert);
            }
            if self.1 >= 3 {
                index_sets_destroy(&mut (*c).deletions);
            }
            if self.1 >= 2 {
                index_sets_destroy(&mut (*c).modifications);
            }
            if self.1 >= 1 {
                index_sets_destroy(&mut (*c).insertions);
            }
        }
    }
}

/// `void operator()(CollectionChangeSet const& c)`
///
/// # Safety
///
/// `h` points to a constructed `SectionedResultsNotificationHandler`; `c` points to a live `CollectionChangeSet`.
unsafe fn handler_call(h: *mut u8, c: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let sr = *at::<*mut u8>(h, H_SR);
        let _lock = sr_lock(sr);
        calculate_sections_if_required(sr);
        section_initial_changes(h, c);
        vec_assign_trivial(at::<RawVec<Path>>(h, H_PREV_PATH), at::<RawVec<Path>>(sr, SR_ROW_PATH));

        let mods = hv(h, H_MODIFICATIONS);
        let dels = hv(h, H_DELETIONS);
        let new_mods = hv(h, H_NEW_MODIFICATIONS);
        let p2k = at::<RawVec<Mixed>>(sr, SR_PREV_INDEX_TO_KEY);
        let mut i = (*mods).len();
        while i > 0 {
            let old_section = i - 1;
            let indexes_old = (*mods).b.add(old_section);
            let key = *(*p2k).b.add(old_section);
            let node = map_find(sr.add(SR_CURRENT_MAP), &key);
            if node.is_null() {
                index_set_clear(indexes_old);
                i -= 1;
                continue;
            }
            let new_section = *at::<usize>(node, N_VALUE);
            let mut still_present = Set::null();
            let sp: *mut Set = &mut still_present;
            struct SetGuard(*mut Set);
            impl Drop for SetGuard {
                fn drop(&mut self) {
                    // SAFETY: the guard is armed only while it owns what it releases.
                    unsafe { index_set_destroy(self.0) }
                }
            }
            let sg = SetGuard(sp);
            if new_section < (*new_mods).len() {
                let nm = (*new_mods).b.add(new_section);
                let mut a = Indexes::new(indexes_old);
                let mut b = Indexes::new(nm);
                let (mut x, mut y) = (a.next(), b.next());
                while let (Some(u), Some(v)) = (x, y) {
                    if u < v {
                        x = a.next();
                    } else if v < u {
                        y = b.next();
                    } else {
                        index_set_add(sp, u);
                        x = a.next();
                        y = b.next();
                    }
                }
                index_set_remove_set(nm, sp);
                index_set_remove_set((*mods).b.add(old_section), sp);
            }
            add_to((*mods).b.add(old_section), dels, old_section);
            index_set_move_assign((*mods).b.add(old_section), sp);
            drop(sg);
            i -= 1;
        }

        let ins = hv(h, H_INSERTIONS);
        let mut i = (*new_mods).len();
        while i > 0 {
            add_to((*new_mods).b.add(i - 1), ins, i - 1);
            i -= 1;
        }

        while !(*mods).is_empty() && index_set_is_empty((*mods).e.sub(1)) {
            (*mods).e = (*mods).e.sub(1);
            index_set_destroy((*mods).e);
        }

        if *at::<u8>(h, H_FILTER_ENGAGED) != 0 {
            let no_changes = (*ins).is_empty()
                && (*dels).is_empty()
                && (*mods).is_empty()
                && index_set_is_empty(at(h, H_SECTIONS_TO_INSERT))
                && index_set_is_empty(at(h, H_SECTIONS_TO_DELETE));
            if *at::<u8>(h, H_DELIVER_INITIAL) != 0 {
                *at::<u8>(h, H_DELIVER_INITIAL) = 0;
            } else if no_changes {
                return;
            }
        }

        // m_cb(m_change): the callback gets a copy.
        let mut arg = core::mem::MaybeUninit::<ChangeSet>::uninit();
        let a = arg.as_mut_ptr();
        let mut g = ChangeSetGuard(a, 0);
        index_sets_copy(&mut (*a).insertions, hv(h, H_INSERTIONS));
        g.1 = 1;
        index_sets_copy(&mut (*a).modifications, hv(h, H_MODIFICATIONS));
        g.1 = 2;
        index_sets_copy(&mut (*a).deletions, hv(h, H_DELETIONS));
        g.1 = 3;
        index_set_copy_construct(&mut (*a).sections_to_insert, at(h, H_SECTIONS_TO_INSERT));
        g.1 = 4;
        index_set_copy_construct(&mut (*a).sections_to_delete, at(h, H_SECTIONS_TO_DELETE));
        g.1 = 5;
        let cb = *at::<*mut u8>(h, H_CB);
        let vt = *(cb as *const *const unsafe extern "C-unwind" fn(*mut u8, *mut ChangeSet));
        (*vt.add(UF_CALL))(cb, a);
        drop(g);
    }
}

/// `Impl<SectionedResultsNotificationHandler>::before`: nothing.
#[export_name = "_ZN5realm24CollectionChangeCallback4ImplINS_35SectionedResultsNotificationHandlerEE6beforeERKNS_19CollectionChangeSetE"]
pub extern "C" fn sr_impl_before(_this: *mut u8, _c: *const u8) {}

/// `Impl<SectionedResultsNotificationHandler>::after`: the handler.
///
/// # Safety
///
/// `this` points to a constructed `Impl<SectionedResultsNotificationHandler>`; `c` points to a live `CollectionChangeSet`.
#[export_name = "_ZN5realm24CollectionChangeCallback4ImplINS_35SectionedResultsNotificationHandlerEE5afterERKNS_19CollectionChangeSetE"]
pub unsafe extern "C-unwind" fn sr_impl_after(this: *mut u8, c: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        handler_call(this.add(8), c)
    }
}

/// `~Impl()`
///
/// # Safety
///
/// `this` points to a constructed `Impl<SectionedResultsNotificationHandler>`, not used again.
#[export_name = "_ZN5realm24CollectionChangeCallback4ImplINS_35SectionedResultsNotificationHandlerEED2Ev"]
pub unsafe extern "C" fn sr_impl_d2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *(this as *mut *const usize) = (&raw const IMPL_VTABLE).cast::<usize>().add(2);
        handler_destroy(this.add(8))
    }
}
/// # Safety
///
/// `this` points to a constructed `Impl<SectionedResultsNotificationHandler>`, not used again.
#[export_name = "_ZN5realm24CollectionChangeCallback4ImplINS_35SectionedResultsNotificationHandlerEED1Ev"]
pub unsafe extern "C" fn sr_impl_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sr_impl_d2(this)
    }
}
/// # Safety
///
/// `this` points to a heap `Impl<SectionedResultsNotificationHandler>`, not used again.
#[export_name = "_ZN5realm24CollectionChangeCallback4ImplINS_35SectionedResultsNotificationHandlerEED0Ev"]
pub unsafe extern "C" fn sr_impl_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sr_impl_d2(this);
        operator_delete(this, IMPL_SIZE);
    }
}

// The `make_shared` control block.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm24CollectionChangeCallback4ImplINS0_35SectionedResultsNotificationHandlerEEESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev"]
pub extern "C" fn sr_sp_d2(_this: *mut u8) {}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm24CollectionChangeCallback4ImplINS0_35SectionedResultsNotificationHandlerEEESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev"]
pub extern "C" fn sr_sp_d1(_this: *mut u8) {}
/// # Safety
///
/// `this` points to a heap `make_shared` control block of the handler `Impl`, not used again.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm24CollectionChangeCallback4ImplINS0_35SectionedResultsNotificationHandlerEEESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev"]
pub unsafe extern "C" fn sr_sp_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        operator_delete(this, IMPL_BLOCK);
    }
}
/// # Safety
///
/// `this` points to the `make_shared` control block of a constructed handler `Impl`.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm24CollectionChangeCallback4ImplINS0_35SectionedResultsNotificationHandlerEEESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv"]
pub unsafe extern "C" fn sr_sp_dispose(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let obj = this.add(0x10);
        let vt = *(obj as *const *const unsafe extern "C" fn(*mut u8));
        (*vt)(obj);
    }
}
/// # Safety
///
/// `this` points to the `make_shared` control block of the handler `Impl`, not used again.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm24CollectionChangeCallback4ImplINS0_35SectionedResultsNotificationHandlerEEESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv"]
pub unsafe extern "C" fn sr_sp_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        operator_delete(this, IMPL_BLOCK);
    }
}
/// # Safety
///
/// `this` points to a `make_shared` control block; `ti` points to a live `std::type_info`.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm24CollectionChangeCallback4ImplINS0_35SectionedResultsNotificationHandlerEEESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info"]
pub unsafe extern "C" fn sr_sp_get_deleter(this: *mut u8, ti: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        super::scheduler::realm_rs_sched_sp_get_deleter(this, ti)
    }
}

#[allow(dead_code)]
const _: () = assert!(SR_SIZE == 0x3d0 && IMPL_BLOCK == 0xf8);
/// # Safety
///
/// `sp` points to a live `shared_ptr`, not used again.
#[allow(dead_code)]
unsafe fn _sp_destroy_used(sp: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_destroy(sp)
    }
}
