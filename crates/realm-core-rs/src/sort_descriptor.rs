//! Port of `realm/sort_descriptor.cpp`: the sort / distinct / limit / filter
//! descriptors, `DescriptorOrdering`, `ExtendedColumnKey` helpers and the
//! `BaseDescriptor::Sorter` comparator.
//!
//! The traces reach this unit on every SORT / DISTINCT / LIMIT query: the
//! parser builds a `DescriptorOrdering`, and `TableView::apply_descriptors`
//! runs `sorter()`, `cache_first_column()` and `execute()`. That runs inside a
//! write transaction before compaction, so the heap is mirrored exactly:
//!
//! * `std::sort`, `std::unique`, `std::lower_bound` and the heap helpers are
//!   libstdc++ 13's algorithms step for step. The comparator fills the
//!   `Sorter`'s per-column object caches, so the order of comparisons decides
//!   which bytes those heap buffers hold.
//! * `ObjCache` vectors are value-initialised (32 zero bytes, key -1);
//!   `Mixed()` assignments write the type word only; a `PathElement` copy
//!   writes `int_val` and the type, or constructs the key string.
//! * `std::vector<bool>` operations work bit by bit with the library's masks,
//!   leaving the unused bits of a fresh word as they were.
//! * Every vector grows with libstdc++'s `size + max(size, n)` rule.
//!
//! sort_descriptor.o is the first archive member that emits the descriptor
//! vtables and RTTI, the inline virtuals and the descriptors' destructors, so
//! they are defined here too.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

#![allow(clashing_extern_declarations)]

pub use crate::types::StringData;
use crate::table::Table;
use crate::abi::layout as L;
use crate::cxx::{operator_new, CxxObj, PendingException};
use crate::serializer::{s_append, s_bytes, s_move_construct, s_prepend};
use crate::table_ref::{const_table_ref_arrow, const_table_ref_bool, TableRefRepr};
use crate::table_view::{
    grow_len, throw_length_error, try_get_obj, vbegin, vcap, vend, versions_emplace, vfree, vset, ClusterState,
};
use crate::to_string::{
    destroy_stringstream, ostream_insert_ulong, stringstream_ctor, stringstream_str, STRINGSTREAM_WORDS,
};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use crate::cluster::cluster_node_get;
use crate::collection_parent::ostream_path_element as ostream_insert_path_element;
use crate::dictionary::d1 as dictionary_d1;
use crate::exceptions::{
    invalid_argument_c1 as invalid_argument_ctor, logic_error_c2, out_of_bounds_c1 as out_of_bounds_ctor,
};
use crate::obj::collections::get_dictionary as obj_get_dictionary_raw;
use crate::obj::{ctor_c1 as obj_ctor_raw, get_any as obj_get_any_raw, get_t_key, is_valid, Obj};
use crate::serializer::get_column_name as state_get_column_name_raw;
use crate::terminate::{terminate as util_terminate, terminate_with_info};
use crate::to_string::format as util_format;

const NULL_KEY: i64 = -1;
const ECK: usize = L::ExtendedColumnKey_SIZE;
const PE_OFF: usize = L::ExtendedColumnKey_m_index;
const PE_TYPE: usize = L::PathElement_m_type;
const PE_KEY: i32 = L::PathElement_Type_key;
const PE_ALL: i32 = L::PathElement_Type_all;
const VEC: usize = L::StdVector_SIZE;
const SC: usize = L::SortColumn_SIZE;
const IP: usize = L::IndexPair_SIZE;
const OC: usize = 32; // Sorter::ObjCache: ObjKey + Mixed
const STR_WORDS: usize = L::StdString_SIZE / 8;
const DICT_WORDS: usize = L::Dictionary_SIZE / 8;
const OBJ_WORDS: usize = L::Obj_SIZE / 8;

const COL_TYPE_LINK: u64 = 12;
const ATTR_LIST: u64 = 1 << 27;
const ATTR_DICTIONARY: u64 = 1 << 28;
const ERR_INVALID_SORT_DESCRIPTOR: i32 = crate::error_codes::code::InvalidSortDescriptor;

const DT_SORT: i32 = 0;
const DT_DISTINCT: i32 = 1;
const DT_LIMIT: i32 = 2;
const DT_FILTER: i32 = 3;

// vtable slots, in bytes from the address point
const VS_D0: usize = 8;
const VS_GET_DESCRIPTION: usize = 32;
const VS_CLONE: usize = 40;
const VS_GET_TYPE: usize = 48;
const VS_COLLECT_DEPENDENCIES: usize = 56;

const _: () = assert!(
    L::ExtendedColumnKey_SIZE == 48
        && L::PathElement_SIZE == 40
        && L::SortColumn_SIZE == 88
        && L::IndexPair_SIZE == 40
        && L::Sorter_SIZE == 48
        && L::SortDescriptor_SIZE == 72
        && L::DistinctDescriptor_SIZE == 32
        && L::LimitDescriptor_SIZE == 16
        && L::FilterDescriptor_SIZE == 40
        && L::DescriptorOrdering_SIZE == 64
        && L::DescriptorOrdering_m_descriptors == 16
        && L::Mixed_SIZE == 24
        && L::Mixed_m_type == 0
        && L::BaseDescriptor_need_indexpair_VSLOT == 24
        && L::BaseDescriptor_get_type_VSLOT == VS_GET_TYPE
        && L::BaseDescriptor_sorter_VSLOT == 64
        && L::ColKey_collection_mask == (7u64 << 27)
        && L::KeyValues_m_attached == 24
);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MixedV(pub [u64; 3]);

// `MixedV` and `crate::array_mixed::Mixed` are both the 24-byte
// `realm::Mixed` (repr(C), align 8), so a pointer to one is a pointer to
// the other.
const _: () = assert!(
    size_of::<MixedV>() == size_of::<crate::array_mixed::Mixed>()
        && align_of::<MixedV>() == align_of::<crate::array_mixed::Mixed>()
);
impl MixedV {
    fn to_mixed(self) -> crate::array_mixed::Mixed {
        let [t, a, b] = self.0;
        crate::array_mixed::Mixed { m_type: t as u32, _pad: (t >> 32) as u32, w: [a, b] }
    }
}

// Thin adapters from this module's raw pointers to the ported Rust
// functions; each passes its arguments through unchanged.

/// # Safety
/// `obj` is a valid `Obj`.
unsafe fn obj_is_valid(obj: *const u8) -> bool {
    // SAFETY: caller contract.
    unsafe { is_valid(obj.cast::<Obj>()) }
}
/// # Safety
/// `obj` is a valid attached `Obj`; `col` is an `ObjKey` column of it.
unsafe fn obj_get_obj_key(obj: *const u8, col: i64) -> i64 {
    // SAFETY: caller contract.
    unsafe { get_t_key(obj.cast::<Obj>(), col) }
}
/// # Safety
/// `ret` is writable for a `Mixed`; `obj` is a valid attached `Obj`.
unsafe fn obj_get_any(ret: *mut MixedV, obj: *const u8, col: i64) {
    // SAFETY: caller contract; `MixedV` is a `Mixed` (asserted above).
    unsafe { obj_get_any_raw(ret.cast(), obj.cast::<Obj>(), col) };
}
/// # Safety
/// `ret` is uninitialised storage for a `Dictionary`; `obj` is a valid
/// attached `Obj` and `col` a dictionary column of it.
unsafe fn obj_get_dictionary(ret: *mut u8, obj: *const u8, col: i64) {
    // SAFETY: caller contract.
    unsafe { obj_get_dictionary_raw(ret, obj.cast::<Obj>(), col) };
}
/// # Safety
/// `this` is uninitialised storage for an `Obj`; the rest is a live cluster
/// row of table `t` at version `ver`.
unsafe fn obj_ctor(this: *mut u8, t: *mut u8, ver: u64, addr: *mut u8, r: u64, key: i64, row: usize) {
    // SAFETY: caller contract.
    unsafe { obj_ctor_raw(this.cast::<Obj>(), t, ver, addr, r as usize, key, row) }
}
/// # Safety
/// `ret` is writable for an `optional<Mixed>`; `dict` is a valid attached
/// `Dictionary`.
unsafe fn dictionary_try_get(ret: *mut [u64; 4], dict: *const u8, key: MixedV) {
    // SAFETY: caller contract; `[u64; 4]` is the 32-byte `OptMixed`.
    unsafe { crate::dictionary::try_get(ret.cast(), dict.cast_mut(), key.to_mixed()) };
}
/// # Safety
/// Both point to valid `Mixed` values.
unsafe fn mixed_compare(a: *const MixedV, b: *const MixedV) -> i32 {
    // SAFETY: caller contract; `MixedV` is a `Mixed` (asserted above).
    unsafe { crate::mixed::compare(a.cast(), b.cast()) }
}
/// # Safety
/// `t` is a valid `Table`; `col` is a link column of it.
unsafe fn table_get_link_target(t: *const u8, col: i64) -> TableRefRepr {
    // SAFETY: caller contract; `get_link_target` only reads the table.
    unsafe { crate::table::columns::get_link_target(Table::from_ptr(t.cast_mut()), col) }
}
/// # Safety
/// `tree` is a valid `ClusterTree`.
unsafe fn cluster_tree_get_table_ref(tree: *const u8) -> TableRefRepr {
    // SAFETY: caller contract.
    unsafe { crate::cluster_tree::tree_get_table_ref(tree) }
}
/// # Safety
/// `g` is a valid `Group`; `key` names one of its tables.
unsafe fn group_get_table(g: *const u8, key: u32) -> TableRefRepr {
    // SAFETY: caller contract; the const overload only reads the group.
    unsafe { crate::transaction::group_get_table_const_export(g.cast_mut(), key) }
}
/// # Safety
/// `ret` is uninitialised storage for a `std::string`; `state` is a valid
/// `SerialisationState` and `t`/`ver` a live table.
unsafe fn state_get_column_name(ret: *mut u8, state: *mut u8, t: *mut u8, ver: u64, col: i64) -> *mut u8 {
    // SAFETY: caller contract.
    unsafe { state_get_column_name_raw(ret, state, TableRefRepr { table: t, version: ver }, col) }
}


/// `BaseDescriptor::IndexPair` as passed by value (40 bytes, in memory).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct IndexPairV([u64; 5]);

#[repr(transparent)]
pub struct Slot(*const u8);
// SAFETY: `Slot` wraps a pointer into a static vtable, which is never written.
unsafe impl Sync for Slot {}

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZN5realm9Allocator19get_content_versionEv"]
    fn allocator_get_content_version(alloc: *const u8) -> u64;
    #[link_name = "__dynamic_cast"]
    fn dynamic_cast(p: *const u8, src: *const u8, dst: *const u8, hint: isize) -> *mut u8;
    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm18DescriptorOrderingE"]
    static DESCRIPTOR_ORDERING_VTABLE: [*const u8; 4];
    #[link_name = "_ZTIN5realm15InvalidArgumentE"]
    static TI_INVALID_ARGUMENT: u8;
    #[link_name = "_ZN5realm15InvalidArgumentD1Ev"]
    fn invalid_argument_d1(p: *mut u8);
    #[link_name = "_ZTIN5realm11OutOfBoundsE"]
    static TI_OUT_OF_BOUNDS: u8;
    #[link_name = "_ZN5realm11OutOfBoundsD1Ev"]
    fn out_of_bounds_d1(p: *mut u8);
    #[link_name = "_ZTIN5realm18SerializationErrorE"]
    static TI_SERIALIZATION_ERROR: u8;
    #[link_name = "_ZTVN5realm18SerializationErrorE"]
    static SERIALIZATION_ERROR_VTABLE: [*const u8; 5];
    #[link_name = "_ZN5realm18SerializationErrorD1Ev"]
    fn serialization_error_d1(p: *mut u8);
}

extern "C-unwind" {
    #[link_name = "_ZSt25__throw_bad_function_callv"]
    fn throw_bad_function_call() -> !;
}

// ---- small helpers ----

#[inline]
fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.wrapping_add(off) as *mut T
}

/// # Safety
///
/// `obj` points to a live polymorphic object whose vtable has an entry
/// at `slot` of type `F`.
#[inline]
unsafe fn vptr_fn<F: Copy>(obj: *const u8, slot: usize) -> F {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let vt = *(obj as *const *const u8);
        *(vt.add(slot) as *const F)
    }
}

/// # Safety
///
/// `v` points to a live `std::vector` whose elements are `elem` bytes.
#[inline]
unsafe fn vlen(v: *const u8, elem: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (vend(v) as usize - vbegin(v) as usize) / elem
    }
}

const SORT_DESCRIPTOR_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/sort_descriptor.cpp\0");
const PATH_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/path.hpp\0");

/// `REALM_ASSERT(cond)` failure.
///
/// # Safety
///
/// `file` and `msg` end in a NUL byte.
#[cold]
unsafe fn assert_failed(file: &'static str, line: i64, msg: &'static [u8]) -> ! {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut empty: [usize; 2] = [0, 0];
        util_terminate(msg.as_ptr(), file.as_ptr(), line, &mut empty)
    }
}

/// `REALM_ASSERT_EX(cond, a, b)` / `REALM_ASSERT_3` failure with two values.
///
/// # Safety
///
/// `msg` and `names` end in a NUL byte; `vals` has at most two values.
#[cold]
unsafe fn assert_failed_ex(line: i64, msg: &'static [u8], names: &'static [u8], vals: &[u64]) -> ! {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        // Printable{Uint, value}
        let mut printables = [[0u64; 3]; 2];
        for (i, v) in vals.iter().enumerate() {
            printables[i][0] = L::Printable_Type_Uint as u64;
            printables[i][1] = *v;
        }
        let mut list: [usize; 2] = [printables.as_ptr() as usize, vals.len()];
        terminate_with_info(msg.as_ptr(), SORT_DESCRIPTOR_CPP.as_ptr(), line, names.as_ptr(), &mut list)
    }
}

#[cold]
fn throw_invalid_sort(msg: &[u8]) -> ! {
    let pe = PendingException::new(L::InvalidArgument_SIZE);
    // SAFETY: the pending exception has room for an `InvalidArgument`, built
    // from `msg`'s bytes; it is thrown with that type's typeinfo and destructor.
    unsafe {
        invalid_argument_ctor(pe.ptr(), ERR_INVALID_SORT_DESCRIPTOR, msg.len(), msg.as_ptr());
        pe.throw(&raw const TI_INVALID_ARGUMENT, invalid_argument_d1)
    }
}

// ---- ColKey ----

#[inline]
fn colkey_type(c: i64) -> u64 {
    (c as u64 >> 16) & 0x3f
}
#[inline]
fn colkey_is_collection(c: i64) -> bool {
    c as u64 & L::ColKey_collection_mask as u64 != 0
}
#[inline]
fn colkey_is_list(c: i64) -> bool {
    c as u64 & ATTR_LIST != 0
}
#[inline]
fn colkey_is_dictionary(c: i64) -> bool {
    c as u64 & ATTR_DICTIONARY != 0
}

// ---- Table / Obj ----

/// `Table::get_object(ObjKey)` (inline): `m_clusters.get(key)`, which throws
/// `KeyNotFound` for a missing key.
///
/// # Safety
///
/// `ret` is uninitialized storage for an `Obj`; `t` points to a live
/// `Table` (a missing `key` throws `KeyNotFound`).
unsafe fn table_get_object(ret: *mut u8, t: *const u8, key: i64) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let tree = t.add(L::Table_m_clusters);
        let root = *(tree.add(L::ClusterTree_m_root) as *const *const u8);
        let mut st = ClusterState { split_key: 0, mem_addr: core::ptr::null_mut(), mem_ref: 0, index: 0 };
        cluster_node_get(root, key, (&raw mut st).cast());
        let tr = cluster_tree_get_table_ref(tree);
        obj_ctor(ret, tr.table, tr.version, st.mem_addr, st.mem_ref, key, st.index);
    }
}

/// `Table::get_column_name(ColKey)` (inline) as a `std::string` constructed
/// at `s` (`StringData::operator std::string()`).
///
/// # Safety
///
/// `s` is uninitialized storage for a `std::string`; `t` points to a live
/// `Table` that has the column `col`.
unsafe fn column_name_string(s: *mut u8, t: *const u8, col: i64) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let leaf_ndx = (col as u64 & 0xFFFF) as usize;
        let map = *fld::<*const usize>(t, L::Table_m_leaf_ndx2spec_ndx + L::StdVector_start);
        let spec_ndx = *map.add(leaf_ndx);
        let count = vlen(t.add(L::Table_m_spec + L::Spec_m_types), 1);
        let _ = count;
        let sd = crate::array_string_short::get(t.add(L::Table_m_spec + L::Spec_m_names), spec_ndx);
        let bytes: &[u8] = if sd.data.is_null() { &[] } else { core::slice::from_raw_parts(sd.data, sd.size) };
        std_string_from_bytes(s, bytes);
    }
}

// ---- PathElement / ExtendedColumnKey / their vectors ----

/// # Safety
///
/// `pe` points to a live `PathElement`.
#[inline]
unsafe fn pe_type(pe: *const u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *fld::<i32>(pe, PE_TYPE)
    }
}

/// `PathElement(const PathElement&)`
///
/// # Safety
///
/// `dst` is uninitialized storage for a `PathElement`; `src` points to a live `PathElement`.
unsafe fn pe_copy(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t = pe_type(src);
        *fld::<i32>(dst, PE_TYPE) = t;
        if t == PE_KEY {
            std_string_from_bytes(dst, s_bytes(src));
        } else {
            *fld::<i64>(dst, L::PathElement_int_val) = *fld::<i64>(src, L::PathElement_int_val);
        }
    }
}

/// `~PathElement()`
///
/// # Safety
///
/// `pe` points to a live `PathElement`, which is dead afterwards.
unsafe fn pe_destroy(pe: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if pe_type(pe) == PE_KEY {
            std_string_dispose(pe);
        }
    }
}

/// `PathElement::operator=(const PathElement&)`
///
/// # Safety
///
/// `dst` and `src` point to live `PathElement`s.
unsafe fn pe_assign(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let dst_key = pe_type(dst) == PE_KEY;
        let src_key = pe_type(src) == PE_KEY;
        if dst_key && !src_key {
            std_string_dispose(dst);
        }
        if src_key {
            if dst_key {
                string_assign(dst, src);
            } else {
                std_string_from_bytes(dst, s_bytes(src));
            }
        } else {
            *fld::<i64>(dst, L::PathElement_int_val) = *fld::<i64>(src, L::PathElement_int_val);
        }
        *fld::<i32>(dst, PE_TYPE) = pe_type(src);
    }
}

/// `std::string::operator=(const std::string&)` (`_M_assign`).
///
/// # Safety
///
/// `dst` and `src` point to live `std::string`s.
unsafe fn string_assign(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if dst as *const u8 != src {
            crate::parser::driver::string_m_assign(dst, src);
        }
    }
}

/// `ExtendedColumnKey(const ExtendedColumnKey&)`
///
/// # Safety
///
/// `dst` is uninitialized storage for an `ExtendedColumnKey`; `src` points to a live `ExtendedColumnKey`.
pub(crate) unsafe fn eck_copy(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *fld::<i64>(dst, 0) = *fld::<i64>(src, 0);
        pe_copy(dst.add(PE_OFF), src.add(PE_OFF));
    }
}

/// # Safety
///
/// `p` points to a live `ExtendedColumnKey`, which is dead afterwards.
pub(crate) unsafe fn eck_destroy(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        pe_destroy(p.add(PE_OFF));
    }
}

/// # Safety
///
/// `dst` and `src` point to live `ExtendedColumnKey`s.
unsafe fn eck_assign(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *fld::<i64>(dst, 0) = *fld::<i64>(src, 0);
        pe_assign(dst.add(PE_OFF), src.add(PE_OFF));
    }
}

/// # Safety
///
/// `p` points to a live `ExtendedColumnKey`.
#[inline]
unsafe fn eck_colkey(p: *const u8) -> i64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *fld::<i64>(p, 0)
    }
}

/// # Safety
///
/// `p` points to a live `ExtendedColumnKey`.
#[inline]
unsafe fn eck_has_index(p: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        pe_type(p.add(PE_OFF)) != PE_ALL
    }
}

/// `std::vector<ExtendedColumnKey>` copy constructor into the uninitialized
/// `dst` (capacity == size).
/// Unwind guard for a partially constructed range, mirroring libstdc++'s
/// `__uninitialized_copy` / `_M_range_insert` catch blocks: on unwind it
/// destroys the elements in `[start, cur)` (`ECK` or `VEC` sized) and frees
/// `buf` (`bytes` long) if it is non-null. Disarm with `mem::forget`.
struct Partial {
    start: *mut u8,
    cur: *mut u8,
    vec: bool,
    buf: *mut u8,
    bytes: usize,
}
impl Drop for Partial {
    fn drop(&mut self) {
        // SAFETY: the guard covers `[start, cur)`, built elements of the stated kind, and `buf`, an allocation of `bytes` (or null).
        unsafe {
            let stride = if self.vec { VEC } else { ECK };
            let mut p = self.start;
            while p != self.cur {
                if self.vec {
                    veck_destroy(p);
                } else {
                    eck_destroy(p);
                }
                p = p.add(stride);
            }
            if !self.buf.is_null() {
                operator_delete(self.buf, self.bytes);
            }
        }
    }
}

/// # Safety
///
/// `dst` is uninitialized storage for a vector; `src` points to a live `std::vector<ExtendedColumnKey>`.
pub(crate) unsafe fn veck_copy(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let n = vlen(src, ECK);
        if n > (isize::MAX as usize) / ECK {
            throw_length_error(b"cannot create std::vector larger than max_size()\0");
        }
        let nb = if n == 0 { core::ptr::null_mut() } else { operator_new(n * ECK) };
        vset(dst, nb, nb, nb.add(n * ECK));
        let mut g = Partial { start: nb, cur: nb, vec: false, buf: nb, bytes: n * ECK };
        let mut s = vbegin(src);
        while s != vend(src) {
            eck_copy(g.cur, s);
            s = s.add(ECK);
            g.cur = g.cur.add(ECK);
            *fld::<*mut u8>(dst, 8) = g.cur;
        }
        core::mem::forget(g);
    }
}

/// # Safety
///
/// `v` points to a live `std::vector<ExtendedColumnKey>`, which is dead afterwards.
pub(crate) unsafe fn veck_destroy(v: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut p = vbegin(v);
        while p != vend(v) {
            eck_destroy(p);
            p = p.add(ECK);
        }
        vfree(v);
    }
}

/// `std::vector<ExtendedColumnKey>::operator=(const vector&)`
///
/// # Safety
///
/// `dst` and `src` point to live `std::vector<ExtendedColumnKey>`s.
unsafe fn veck_assign(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if dst as *const u8 == src {
            return;
        }
        let xlen = vlen(src, ECK);
        let cap = (vcap(dst) as usize - vbegin(dst) as usize) / ECK;
        let size = vlen(dst, ECK);
        if xlen > cap {
            let mut tmp = [0u64; 3];
            let t = tmp.as_mut_ptr() as *mut u8;
            veck_copy(t, src);
            let mut p = vbegin(dst);
            while p != vend(dst) {
                eck_destroy(p);
                p = p.add(ECK);
            }
            vfree(dst);
            vset(dst, vbegin(t), vbegin(t).add(xlen * ECK), vbegin(t).add(xlen * ECK));
            return;
        } else if size >= xlen {
            for i in 0..xlen {
                eck_assign(vbegin(dst).add(i * ECK), vbegin(src).add(i * ECK));
            }
            let mut p = vbegin(dst).add(xlen * ECK);
            while p != vend(dst) {
                eck_destroy(p);
                p = p.add(ECK);
            }
        } else {
            for i in 0..size {
                eck_assign(vbegin(dst).add(i * ECK), vbegin(src).add(i * ECK));
            }
            let mut g = Partial { start: vend(dst), cur: vend(dst), vec: false, buf: core::ptr::null_mut(), bytes: 0 };
            for i in size..xlen {
                eck_copy(g.cur, vbegin(src).add(i * ECK));
                g.cur = g.cur.add(ECK);
            }
            core::mem::forget(g);
        }
        *fld::<*mut u8>(dst, 8) = vbegin(dst).add(xlen * ECK);
    }
}

/// `std::vector<std::vector<ExtendedColumnKey>>` copy constructor.
///
/// # Safety
///
/// `dst` is uninitialized storage for a vector; `src` points to a live `std::vector<std::vector<ExtendedColumnKey>>`.
pub(crate) unsafe fn vveck_copy(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let n = vlen(src, VEC);
        if n > (isize::MAX as usize) / VEC {
            throw_length_error(b"cannot create std::vector larger than max_size()\0");
        }
        let nb = if n == 0 { core::ptr::null_mut() } else { operator_new(n * VEC) };
        vset(dst, nb, nb, nb.add(n * VEC));
        let mut g = Partial { start: nb, cur: nb, vec: true, buf: nb, bytes: n * VEC };
        let mut s = vbegin(src);
        while s != vend(src) {
            veck_copy(g.cur, s);
            s = s.add(VEC);
            g.cur = g.cur.add(VEC);
            *fld::<*mut u8>(dst, 8) = g.cur;
        }
        core::mem::forget(g);
    }
}

/// `~vector<vector<ExtendedColumnKey>>()`
///
/// # Safety
///
/// `v` points to a live `std::vector<std::vector<ExtendedColumnKey>>`, which is dead afterwards.
pub(crate) unsafe fn vveck_destroy(v: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut p = vbegin(v);
        while p != vend(v) {
            veck_destroy(p);
            p = p.add(VEC);
        }
        vfree(v);
    }
}

/// # Safety
///
/// `src` points to a live `std::vector` (left empty); `dst` is storage for
/// a vector whose old buffer, if any, the caller owns elsewhere.
#[inline]
unsafe fn vmove(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        vset(dst, vbegin(src), vend(src), vcap(src));
        vset(src, core::ptr::null_mut(), core::ptr::null_mut(), core::ptr::null_mut());
    }
}

/// `std::vector<std::vector<ExtendedColumnKey>>::operator=(vector&&)`: the
/// old elements are destroyed after the new ones are taken over.
///
/// # Safety
///
/// `dst` and `src` point to distinct live vectors of that type; `src` is
/// left empty.
unsafe fn vveck_move_assign(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut old = [0u64; 3];
        let o = old.as_mut_ptr() as *mut u8;
        vmove(o, dst);
        vmove(dst, src);
        vveck_destroy(o);
    }
}

/// `m_column_keys.insert(pos, first, last)` (`_M_range_insert`, forward
/// iterators that do not alias the vector).
///
/// # Safety
///
/// `v` points to a live `std::vector<std::vector<ExtendedColumnKey>>`, `pos` into it (or its end), and
/// `[first, last)` is a range of live elements outside `v`.
unsafe fn vveck_range_insert(v: *mut u8, pos: *mut u8, first: *const u8, last: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if first == last {
            return;
        }
        let n = (last as usize - first as usize) / VEC;
        let finish = vend(v);
        if (vcap(v) as usize - finish as usize) / VEC >= n {
            let elems_after = (finish as usize - pos as usize) / VEC;
            if elems_after > n {
                // uninitialized_move(finish - n, finish, finish)
                for i in 0..n {
                    vmove(finish.add(i * VEC), finish.sub(n * VEC).add(i * VEC));
                }
                *fld::<*mut u8>(v, 8) = finish.add(n * VEC);
                // move_backward(pos, old_finish - n, old_finish)
                let mut s = finish.sub(n * VEC);
                let mut d = finish;
                while s != pos {
                    s = s.sub(VEC);
                    d = d.sub(VEC);
                    vveck_elem_move_assign(d, s);
                }
                // copy(first, last, pos)
                for i in 0..n {
                    veck_assign(pos.add(i * VEC), first.add(i * VEC));
                }
            } else {
                let mid = first.add(elems_after * VEC);
                let mut g = Partial { start: finish, cur: finish, vec: true, buf: core::ptr::null_mut(), bytes: 0 };
                let mut s = mid;
                while s != last {
                    veck_copy(g.cur, s);
                    s = s.add(VEC);
                    g.cur = g.cur.add(VEC);
                }
                core::mem::forget(g);
                *fld::<*mut u8>(v, 8) = finish.add((n - elems_after) * VEC);
                let mut d = vend(v);
                let mut s = pos;
                while s != finish {
                    vmove(d, s);
                    s = s.add(VEC);
                    d = d.add(VEC);
                }
                *fld::<*mut u8>(v, 8) = vend(v).add(elems_after * VEC);
                for i in 0..elems_after {
                    veck_assign(pos.add(i * VEC), first.add(i * VEC));
                }
            }
            return;
        }
        let size = vlen(v, VEC);
        let max = (isize::MAX as usize) / VEC;
        if max - size < n {
            throw_length_error(b"vector::_M_range_insert\0");
        }
        let mut len = size + size.max(n);
        if len < size || len > max {
            len = max;
        }
        let nb = operator_new(len * VEC);
        let mut d = nb;
        let mut s = vbegin(v);
        while s != pos {
            vmove(d, s);
            s = s.add(VEC);
            d = d.add(VEC);
        }
        // libstdc++'s catch block destroys [new_start, new_finish) and frees the
        // new buffer; the moved-from prefix in `v` stays empty (basic guarantee).
        let mut g = Partial { start: nb, cur: d, vec: true, buf: nb, bytes: len * VEC };
        let mut s = first;
        while s != last {
            veck_copy(g.cur, s);
            s = s.add(VEC);
            g.cur = g.cur.add(VEC);
        }
        let mut d = g.cur;
        core::mem::forget(g);
        let mut s = pos;
        while s != finish {
            vmove(d, s);
            s = s.add(VEC);
            d = d.add(VEC);
        }
        // destroy the moved-from elements (all empty) and free the old buffer
        vfree(v);
        vset(v, nb, d, nb.add(len * VEC));
    }
}

/// `vector<ExtendedColumnKey>& operator=(vector&&)` on an element.
///
/// # Safety
///
/// `dst` and `src` point to distinct live `std::vector<ExtendedColumnKey>`s;
/// `src` is left empty.
unsafe fn vveck_elem_move_assign(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut old = [0u64; 3];
        let o = old.as_mut_ptr() as *mut u8;
        vmove(o, dst);
        vmove(dst, src);
        veck_destroy(o);
    }
}

// ---- std::vector<bool> ----
//
// _M_start {word*, offset}, _M_finish {word*, offset}, _M_end_of_storage.

const BV_START: usize = 0;
const BV_FINISH: usize = 16;
const BV_EOS: usize = 32;

/// # Safety
///
/// `bv` points to a live `std::vector<bool>`.
#[inline]
unsafe fn bv_words(bv: *const u8) -> *mut u64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *fld::<*mut u64>(bv, BV_START)
    }
}
/// # Safety
///
/// `bv` points to a live `std::vector<bool>`.
#[inline]
unsafe fn bv_size(bv: *const u8) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let start = bv_words(bv);
        let fp = *fld::<*mut u64>(bv, BV_FINISH);
        let fo = *fld::<u32>(bv, BV_FINISH + 8) as usize;
        (fp as usize - start as usize) * 8 + fo
    }
}
/// # Safety
///
/// `bv` points to a live `std::vector<bool>`.
#[inline]
unsafe fn bv_capacity(bv: *const u8) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*fld::<*mut u64>(bv, BV_EOS) as usize - bv_words(bv) as usize) * 8
    }
}
/// # Safety
///
/// `w` points to at least `i / 64 + 1` initialized words.
#[inline]
unsafe fn bit_get(w: *const u64, i: usize) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *w.add(i / 64) & (1u64 << (i % 64)) != 0
    }
}
/// # Safety
///
/// `w` points to at least `i / 64 + 1` initialized, writable words.
#[inline]
unsafe fn bit_set(w: *mut u64, i: usize, v: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = w.add(i / 64);
        if v {
            *p |= 1u64 << (i % 64);
        } else {
            *p &= !(1u64 << (i % 64));
        }
    }
}
/// # Safety
///
/// `bv` points to a live `std::vector<bool>` whose capacity is at least `n` bits.
unsafe fn bv_set_finish(bv: *mut u8, n: usize) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *fld::<*mut u64>(bv, BV_FINISH) = bv_words(bv).add(n / 64);
        *fld::<u32>(bv, BV_FINISH + 8) = (n % 64) as u32;
    }
}
/// `std::vector<ExtendedColumnKey>::~vector()` (D1 and D2). results.o was this
/// comdat's last C++ definer; the crate and the parser call it by name.
///
/// # Safety
///
/// `v` points to a live `std::vector<ExtendedColumnKey>`, which is dead afterwards.
#[export_name = "_ZNSt6vectorIN5realm17ExtendedColumnKeyESaIS1_EED1Ev"]
pub unsafe extern "C" fn veck_d1(v: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        veck_destroy(v);
    }
}
/// # Safety
///
/// `v` points to a live `std::vector<ExtendedColumnKey>`, which is dead afterwards.
#[export_name = "_ZNSt6vectorIN5realm17ExtendedColumnKeyESaIS1_EED2Ev"]
pub unsafe extern "C" fn veck_d2(v: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        veck_destroy(v);
    }
}
/// `std::vector<std::vector<ExtendedColumnKey>>::~vector()` (D1 and D2).
///
/// # Safety
///
/// `v` points to a live `std::vector<std::vector<ExtendedColumnKey>>`, which is dead afterwards.
#[export_name = "_ZNSt6vectorIS_IN5realm17ExtendedColumnKeyESaIS1_EESaIS3_EED1Ev"]
pub unsafe extern "C" fn vveck_d1(v: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        vveck_destroy(v);
    }
}
/// # Safety
///
/// `v` points to a live `std::vector<std::vector<ExtendedColumnKey>>`, which is dead afterwards.
#[export_name = "_ZNSt6vectorIS_IN5realm17ExtendedColumnKeyESaIS1_EESaIS3_EED2Ev"]
pub unsafe extern "C" fn vveck_d2(v: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        vveck_destroy(v);
    }
}

/// # Safety
///
/// `bv` points to a live `std::vector<bool>` and `i < size()`.
#[inline]
pub(crate) unsafe fn bv_get(bv: *const u8, i: usize) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        bit_get(bv_words(bv), i)
    }
}
/// `_Bvector_base::_M_deallocate()`
///
/// # Safety
///
/// `bv` points to a `std::vector<bool>` base whose words, if any, are its own.
#[export_name = "_ZNSt13_Bvector_baseISaIbEE13_M_deallocateEv"]
pub unsafe extern "C" fn bv_deallocate(bv: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let w = bv_words(bv);
        if !w.is_null() {
            operator_delete(w as *mut u8, *fld::<*mut u64>(bv, BV_EOS) as usize - w as usize);
            core::ptr::write_bytes(bv, 0, 40);
        }
    }
}
/// `std::fill` over a bit range (`__fill_bvector` masks, whole words by memset).
///
/// # Safety
///
/// `w` points to at least `last.div_ceil(64)` initialized, writable words and
/// `first <= last`.
unsafe fn bv_fill(w: *mut u64, first: usize, last: usize, x: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let fill_mask = |p: *mut u64, f: u32, l: u32| {
            let fmask = !0u64 << f;
            let lmask = !0u64 >> (64 - l);
            let mask = fmask & lmask;
            if x {
                *p |= mask;
            } else {
                *p &= !mask;
            }
        };
        let (mut fp, fo) = (w.add(first / 64), (first % 64) as u32);
        let (lp, lo) = (w.add(last / 64), (last % 64) as u32);
        if fp != lp {
            if fo != 0 {
                fill_mask(fp, fo, 64);
                fp = fp.add(1);
            }
            core::ptr::write_bytes(fp as *mut u8, if x { 0xff } else { 0 }, lp as usize - fp as usize);
            if lo != 0 {
                fill_mask(lp, 0, lo);
            }
        } else if fo != lo {
            fill_mask(fp, fo, lo);
        }
    }
}
/// `_M_check_len(n, s)`
///
/// # Safety
///
/// `what` ends in a NUL byte (it is the `length_error` message).
unsafe fn bv_check_len(size: usize, n: usize, what: &'static [u8]) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let max = (isize::MAX as usize - 63) & !63;
        let max = max.min(isize::MAX as usize);
        if max - size < n {
            throw_length_error(what);
        }
        let len = size + size.max(n);
        if len < size || len > max {
            max
        } else {
            len
        }
    }
}
/// `_M_allocate(len)`: `_S_nword(len)` words. libstdc++ leaves them
/// uninitialized; they are zeroed here because the partial-word writers
/// (`bit_set`, `bv_fill`) read the word before updating it, and reading
/// uninitialized memory is UB in Rust. Bits past `size()` are never read, so
/// the zeroes are not observable.
fn bv_allocate(len: usize) -> *mut u64 {
    let words = len.div_ceil(64);
    // SAFETY: `operator new` takes any size (it throws on failure), and the
    // fresh block has room for `words` words.
    unsafe {
        let p = operator_new(words * 8) as *mut u64;
        core::ptr::write_bytes(p, 0, words);
        p
    }
}
/// `_M_copy_aligned(begin, pos, q)`: whole words, then bit by bit.
///
/// # Safety
///
/// `src` holds `n` initialized bits and `dst` room for `n` bits; the two
/// do not overlap.
unsafe fn bv_copy_aligned(src: *const u64, n: usize, dst: *mut u64) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let words = n / 64;
        core::ptr::copy(src, dst, words);
        for i in words * 64..n {
            bit_set(dst, i, bit_get(src, i));
        }
    }
}
/// `resize(n, x)` (growing) / `insert(end(), n, x)` (`_M_fill_insert` at end).
///
/// # Safety
///
/// `bv` points to a live `std::vector<bool>`.
unsafe fn bv_fill_append(bv: *mut u8, n: usize, x: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if n == 0 {
            return;
        }
        let size = bv_size(bv);
        if bv_capacity(bv) - size >= n {
            bv_fill(bv_words(bv), size, size + n, x);
            bv_set_finish(bv, size + n);
            return;
        }
        let len = bv_check_len(size, n, b"vector<bool>::_M_fill_insert\0");
        let q = bv_allocate(len);
        bv_copy_aligned(bv_words(bv), size, q);
        bv_fill(q, size, size + n, x);
        bv_deallocate(bv);
        *fld::<*mut u64>(bv, BV_EOS) = q.add(len.div_ceil(64));
        *fld::<*mut u64>(bv, BV_START) = q;
        *fld::<u32>(bv, BV_START + 8) = 0;
        bv_set_finish(bv, size + n);
    }
}
/// `std::vector<bool>::reserve(n)`
///
/// # Safety
///
/// `bv` points to a live `std::vector<bool>`.
pub(crate) unsafe fn bv_reserve(bv: *mut u8, n: usize) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let max = (isize::MAX as usize - 63) & !63;
        if n > max {
            throw_length_error(b"vector::reserve\0");
        }
        if bv_capacity(bv) < n {
            let size = bv_size(bv);
            let q = bv_allocate(n);
            bv_copy_aligned(bv_words(bv), size, q);
            bv_deallocate(bv);
            *fld::<*mut u64>(bv, BV_START) = q;
            *fld::<u32>(bv, BV_START + 8) = 0;
            bv_set_finish(bv, size);
            *fld::<*mut u64>(bv, BV_EOS) = q.add(n.div_ceil(64));
        }
    }
}
/// `std::vector<bool>` copy constructor into the uninitialized `dst`.
///
/// # Safety
///
/// `dst` is uninitialized storage for a `std::vector<bool>`; `src` points to a live `std::vector<bool>`.
pub(crate) unsafe fn bv_copy(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        core::ptr::write_bytes(dst, 0, 40);
        let n = bv_size(src);
        if n == 0 {
            return;
        }
        let q = bv_allocate(n);
        *fld::<*mut u64>(dst, BV_START) = q;
        *fld::<*mut u64>(dst, BV_EOS) = q.add(n.div_ceil(64));
        bv_copy_aligned(bv_words(src), n, q);
        bv_set_finish(dst, n);
    }
}
/// `std::vector<std::vector<ExtendedColumnKey>>::push_back(const value_type&)`
///
/// # Safety
///
/// `v` points to a live `std::vector<std::vector<ExtendedColumnKey>>`; `x` points to a live `std::vector<ExtendedColumnKey>` (it may be
/// an element of `v`).
pub(crate) unsafe fn vveck_push_back_copy(v: *mut u8, x: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if vend(v) != vcap(v) {
            veck_copy(vend(v), x);
            *fld::<*mut u8>(v, 8) = vend(v).add(VEC);
            return;
        }
        let n = vlen(v, VEC);
        let max = isize::MAX as usize / VEC;
        if n == max {
            throw_length_error(b"vector::_M_realloc_insert\0");
        }
        let len = (n + n.max(1)).min(max);
        let nb = operator_new(len * VEC);
        struct G(*mut u8, usize);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard holds the fresh allocation of that size until it is disarmed.
                unsafe { operator_delete(self.0, self.1) }
            }
        }
        let g = G(nb, len * VEC);
        veck_copy(nb.add(n * VEC), x);
        core::mem::forget(g);
        // The old elements are relocated (vectors move bitwise).
        if n != 0 {
            core::ptr::copy_nonoverlapping(vbegin(v), nb, n * VEC);
        }
        vfree(v);
        vset(v, nb, nb.add((n + 1) * VEC), nb.add(len * VEC));
    }
}
/// `std::vector<bool>::push_back(x)`
///
/// # Safety
///
/// `bv` points to a live `std::vector<bool>`.
pub(crate) unsafe fn bv_push_back(bv: *mut u8, x: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        bv_fill_append(bv, 1, x)
    }
}

/// `ExtendedColumnKey(ColKey)` or, with `index`, `ExtendedColumnKey(ColKey,
/// PathElement(index))` (the temporary `PathElement` is copied, then
/// destroyed), into the uninitialized `p`.
///
/// # Safety
///
/// `p` is uninitialized storage for an `ExtendedColumnKey`.
pub(crate) unsafe fn eck_construct(p: *mut u8, col: i64, index: Option<&[u8]>) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        match index {
            None => {
                *fld::<i64>(p, 0) = col;
                *fld::<i64>(p.add(PE_OFF), L::PathElement_int_val) = -1;
                *fld::<i32>(p.add(PE_OFF), PE_TYPE) = PE_ALL;
            }
            Some(bytes) => {
                let mut tmp = [0u64; L::PathElement_SIZE / 8];
                let t = tmp.as_mut_ptr() as *mut u8;
                std_string_from_bytes(t, bytes);
                *fld::<i32>(t, PE_TYPE) = PE_KEY;
                struct G(*mut u8);
                impl Drop for G {
                    fn drop(&mut self) {
                        // SAFETY: the guard is made once the temporary `PathElement` is built.
                        unsafe { pe_destroy(self.0) }
                    }
                }
                let g = G(t);
                *fld::<i64>(p, 0) = col;
                pe_copy(p.add(PE_OFF), t);
                drop(g);
            }
        }
    }
}

/// `std::vector<ExtendedColumnKey>::emplace_back(...)`: a full vector is
/// reallocated (`_M_realloc_insert`): the new element first, then the old
/// ones copied (`ExtendedColumnKey` has no move constructor) and destroyed.
///
/// # Safety
///
/// `v` points to a live `std::vector<ExtendedColumnKey>`.
pub(crate) unsafe fn veck_emplace_back(v: *mut u8, col: i64, index: Option<&[u8]>) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if vend(v) != vcap(v) {
            eck_construct(vend(v), col, index);
            *fld::<*mut u8>(v, 8) = vend(v).add(ECK);
            return;
        }
        let n = vlen(v, ECK);
        let max = isize::MAX as usize / ECK;
        if n == max {
            throw_length_error(b"vector::_M_realloc_insert\0");
        }
        let len = (n + n.max(1)).min(max);
        let nb = operator_new(len * ECK);
        let mut g = Partial { start: nb, cur: nb, vec: false, buf: nb, bytes: len * ECK };
        eck_construct(nb.add(n * ECK), col, index);
        // From here an unwind also destroys the new element.
        struct E(*mut u8);
        impl Drop for E {
            fn drop(&mut self) {
                // SAFETY: the guard is made once the new element is built.
                unsafe { eck_destroy(self.0) }
            }
        }
        let e = E(nb.add(n * ECK));
        let mut s = vbegin(v);
        while s != vend(v) {
            eck_copy(g.cur, s);
            s = s.add(ECK);
            g.cur = g.cur.add(ECK);
        }
        core::mem::forget(e);
        core::mem::forget(g);
        let mut p = vbegin(v);
        while p != vend(v) {
            eck_destroy(p);
            p = p.add(ECK);
        }
        vfree(v);
        vset(v, nb, nb.add((n + 1) * ECK), nb.add(len * ECK));
    }
}

/// `std::__do_uninit_copy<const ExtendedColumnKey*, ExtendedColumnKey*>`
///
/// # Safety
///
/// `[first, last)` is a range of live `ExtendedColumnKey`s, and `result`
/// is uninitialized storage for as many, not overlapping it.
#[export_name = "_ZSt16__do_uninit_copyIPKN5realm17ExtendedColumnKeyEPS1_ET0_T_S6_S5_"]
pub unsafe extern "C-unwind" fn eck_do_uninit_copy(first: *const u8, last: *const u8, result: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut g = Partial { start: result, cur: result, vec: false, buf: core::ptr::null_mut(), bytes: 0 };
        let mut s = first;
        while s != last {
            eck_copy(g.cur, s);
            s = s.add(ECK);
            g.cur = g.cur.add(ECK);
        }
        let end = g.cur;
        core::mem::forget(g);
        end
    }
}

/// `std::vector<std::vector<ExtendedColumnKey>>::reserve(n)`
///
/// # Safety
///
/// `v` points to a live `std::vector<std::vector<ExtendedColumnKey>>`.
#[export_name = "_ZNSt6vectorIS_IN5realm17ExtendedColumnKeyESaIS1_EESaIS3_EE7reserveEm"]
pub unsafe extern "C-unwind" fn vveck_reserve(v: *mut u8, n: usize) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if n > isize::MAX as usize / VEC {
            throw_length_error(b"vector::reserve\0");
        }
        let cap = (vcap(v) as usize - vbegin(v) as usize) / VEC;
        if cap < n {
            let size = vlen(v, VEC);
            let nb = operator_new(n * VEC);
            if size != 0 {
                core::ptr::copy_nonoverlapping(vbegin(v), nb, size * VEC);
            }
            vfree(v);
            vset(v, nb, nb.add(size * VEC), nb.add(n * VEC));
        }
    }
}

/// `insert(pos, other.begin(), other.end())` (`_M_insert_range`), `pos` a
/// bit index; `other` does not alias.
///
/// # Safety
///
/// `bv` points to a live `std::vector<bool>`, `pos <= size()`, and `other` points to a
/// different live `std::vector<bool>`.
unsafe fn bv_insert_range(bv: *mut u8, pos: usize, other: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let n = bv_size(other);
        if n == 0 {
            return;
        }
        let ow = bv_words(other);
        let size = bv_size(bv);
        if bv_capacity(bv) - size >= n {
            let w = bv_words(bv);
            // copy_backward(pos, end, end + n)
            let mut i = size;
            while i > pos {
                i -= 1;
                bit_set(w, i + n, bit_get(w, i));
            }
            for k in 0..n {
                bit_set(w, pos + k, bit_get(ow, k));
            }
            bv_set_finish(bv, size + n);
            return;
        }
        let len = bv_check_len(size, n, b"vector<bool>::_M_insert_range\0");
        let w = bv_words(bv);
        let q = bv_allocate(len);
        bv_copy_aligned(w, pos, q);
        for k in 0..n {
            bit_set(q, pos + k, bit_get(ow, k));
        }
        for k in pos..size {
            bit_set(q, n + k, bit_get(w, k));
        }
        bv_deallocate(bv);
        *fld::<*mut u64>(bv, BV_EOS) = q.add(len.div_ceil(64));
        *fld::<*mut u64>(bv, BV_START) = q;
        *fld::<u32>(bv, BV_START + 8) = 0;
        bv_set_finish(bv, size + n);
    }
}
/// `vector<bool>& operator=(vector&&)`: the old words are freed first.
///
/// # Safety
///
/// `dst` and `src` point to distinct live `std::vector<bool>`s; `src` is left
/// empty.
unsafe fn bv_move_assign(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        bv_deallocate(dst);
        core::ptr::copy_nonoverlapping(src, dst, 40);
        core::ptr::write_bytes(src, 0, 40);
    }
}

// ---- ExtendedColumnKey ----

/// `ConstTableRef ExtendedColumnKey::get_target_table(const Table*) const`
///
/// # Safety
///
/// `this` points to a live `ExtendedColumnKey`; `table` points to a live `Table`.
#[export_name = "_ZNK5realm17ExtendedColumnKey16get_target_tableEPKNS_5TableE"]
pub unsafe extern "C-unwind" fn eck_get_target_table(this: *const u8, table: *const u8) -> TableRefRepr {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let ck = eck_colkey(this);
        if colkey_type(ck) == COL_TYPE_LINK {
            table_get_link_target(table, ck)
        } else {
            TableRefRepr { table: core::ptr::null_mut(), version: 0 }
        }
    }
}

/// `description += util::format("[%1]", util::serializer::print_value(m_index))`
///
/// # Safety
///
/// `description` points to a live `std::string`; `this` points to a live `ExtendedColumnKey`
/// that has an index.
unsafe fn append_index_description(description: *mut u8, this: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        // print_value takes the PathElement by value: a copy, destroyed last.
        let mut pe_copy_buf = [0u64; L::PathElement_SIZE / 8];
        let pe = pe_copy_buf.as_mut_ptr() as *mut u8;
        pe_copy(pe, this.add(PE_OFF));
        struct PeGuard(*mut u8);
        impl Drop for PeGuard {
            fn drop(&mut self) {
                // SAFETY: the guard is made once the copy is built.
                unsafe { pe_destroy(self.0) }
            }
        }
        let _pe_guard = PeGuard(pe);
        let mut printed = CxxObj::<STR_WORDS>::new();
        print_value_path_element(printed.ptr(), pe);
        printed.constructed(std_string_dispose);
        let mut formatted = CxxObj::<STR_WORDS>::new();
        {
            let s = printed.ptr();
            let printable: [u64; 3] = [
                L::Printable_Type_String as u64,
                *fld::<usize>(s, L::StdString_len) as u64,
                *fld::<*const u8>(s, L::StdString_ptr) as u64,
            ];
            util_format(formatted.ptr(), b"[%1]\0".as_ptr(), printable.as_ptr().cast(), 1);
        }
        formatted.constructed(std_string_dispose);
        s_append(description, s_bytes(formatted.ptr()));
        formatted.destroy();
        printed.destroy();
    }
}

/// `std::string ExtendedColumnKey::get_description(const Table*) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `this` points to
/// a live `ExtendedColumnKey`; `table` points to a live `Table`.
#[export_name = "_ZNK5realm17ExtendedColumnKey15get_descriptionB5cxx11EPKNS_5TableE"]
pub unsafe extern "C-unwind" fn eck_get_description(ret: *mut u8, this: *const u8, table: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        column_name_string(ret, table, eck_colkey(this));
        if eck_has_index(this) {
            struct G(*mut u8);
            impl Drop for G {
                fn drop(&mut self) {
                    // SAFETY: the guard is made once the string at `ret` is built.
                    unsafe { std_string_dispose(self.0) }
                }
            }
            let g = G(ret);
            append_index_description(ret, this);
            core::mem::forget(g);
        }
        ret
    }
}

/// `std::string ExtendedColumnKey::get_description(ConstTableRef,
/// util::serializer::SerialisationState&) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `this` points to
/// a live `ExtendedColumnKey`; `t`/`ver` are a live `ConstTableRef`; `state` points
/// to a live `SerialisationState`.
#[export_name = "_ZNK5realm17ExtendedColumnKey15get_descriptionB5cxx11ENS_13ConstTableRefERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn eck_get_description_state(
    ret: *mut u8,
    this: *const u8,
    t: *mut u8,
    ver: u64,
    state: *mut u8,
) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        state_get_column_name(ret, state, t, ver, eck_colkey(this));
        if eck_has_index(this) {
            struct G(*mut u8);
            impl Drop for G {
                fn drop(&mut self) {
                    // SAFETY: the guard is made once the string at `ret` is built.
                    unsafe { std_string_dispose(self.0) }
                }
            }
            let g = G(ret);
            append_index_description(ret, this);
            core::mem::forget(g);
        }
        ret
    }
}

/// `util::serializer::print_value<PathElement>(PathElement)`:
/// `std::stringstream ss; ss << value; return ss.str();`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `pe` points to a live `PathElement`.
unsafe fn print_value_path_element(ret: *mut u8, pe: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut ss = CxxObj::<STRINGSTREAM_WORDS>::new();
        stringstream_ctor(ss.ptr());
        ss.constructed(destroy_stringstream);
        ostream_insert_path_element(ss.ptr().add(L::StdStringstream_ostream), pe);
        stringstream_str(ret, ss.ptr());
        ss.destroy();
    }
}

/// `bool ExtendedColumnKey::is_collection() const`
///
/// # Safety
///
/// `this` points to a live `ExtendedColumnKey`.
#[export_name = "_ZNK5realm17ExtendedColumnKey13is_collectionEv"]
pub unsafe extern "C" fn eck_is_collection(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        colkey_is_collection(eck_colkey(this)) && !eck_has_index(this)
    }
}

/// `Mixed(StringData(m_index.get_key()))` for `Dictionary::try_get`.
///
/// # Safety
///
/// `this` points to a live `ExtendedColumnKey` whose index is a key; the
/// `Mixed` borrows its string.
unsafe fn dictionary_key_mixed(this: *const u8) -> MixedV {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let pe = this.add(PE_OFF);
        if pe_type(pe) != PE_KEY {
            assert_failed(PATH_HPP, 143, b"Assertion failed: is_key()\0");
        }
        let p = *fld::<*const u8>(pe, L::StdString_ptr);
        let n = *fld::<usize>(pe, L::StdString_len);
        let mut m = MixedV([0; 3]);
        if !p.is_null() {
            m.0[0] = (L::DataType_String + 1) as u64;
            m.0[1] = p as u64;
            m.0[2] = n as u64;
        }
        m
    }
}

/// # Safety
///
/// `p` points to a live `Dictionary`, which is dead afterwards.
unsafe fn dictionary_dtor(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        dictionary_d1(p)
    }
}

/// `ObjKey ExtendedColumnKey::get_link_target(const Obj&) const`
///
/// # Safety
///
/// `this` points to a live `ExtendedColumnKey`; `obj` points to a live `Obj`.
#[export_name = "_ZNK5realm17ExtendedColumnKey15get_link_targetERKNS_3ObjE"]
pub unsafe extern "C-unwind" fn eck_get_link_target(this: *const u8, obj: *const u8) -> i64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let ck = eck_colkey(this);
        if !eck_has_index(this) {
            return obj_get_obj_key(obj, ck);
        } else if colkey_is_dictionary(ck) {
            let mut dict = CxxObj::<DICT_WORDS>::new();
            obj_get_dictionary(dict.ptr(), obj, ck);
            dict.constructed(dictionary_dtor);
            let mut val = [0u64; 4];
            dictionary_try_get(&mut val, dict.ptr(), dictionary_key_mixed(this));
            let engaged = *((val.as_ptr() as *const u8).add(24)) != 0;
            if engaged && val[0] as u32 == L::Mixed_TYPE_TYPEDLINK {
                let key = *((val.as_ptr() as *const u8).add(L::Mixed_link_val + L::ObjLink_m_obj_key) as *const i64);
                dict.destroy();
                return key;
            }
            dict.destroy();
        }
        NULL_KEY
    }
}

/// `Mixed ExtendedColumnKey::get_value(const Obj&) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `Mixed`; `this` points to a live `ExtendedColumnKey`;
/// `obj` points to a live `Obj`.
#[export_name = "_ZNK5realm17ExtendedColumnKey9get_valueERKNS_3ObjE"]
pub unsafe extern "C-unwind" fn eck_get_value(ret: *mut MixedV, this: *const u8, obj: *const u8) -> *mut MixedV {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let ck = eck_colkey(this);
        if !eck_has_index(this) {
            obj_get_any(ret, obj, ck);
            return ret;
        } else if colkey_is_dictionary(ck) {
            let mut dict = CxxObj::<DICT_WORDS>::new();
            obj_get_dictionary(dict.ptr(), obj, ck);
            dict.constructed(dictionary_dtor);
            let mut val = [0u64; 4];
            dictionary_try_get(&mut val, dict.ptr(), dictionary_key_mixed(this));
            if *((val.as_ptr() as *const u8).add(24)) != 0 {
                (*ret).0 = [val[0], val[1], val[2]];
                dict.destroy();
                return ret;
            }
            dict.destroy();
        }
        *(ret as *mut u32) = 0;
        ret
    }
}

/// `LinkPathPart::LinkPathPart(ColKey, ConstTableRef)`
///
/// # Safety
///
/// `this` is uninitialized storage for a `LinkPathPart`; `t`/`ver` are a
/// `ConstTableRef`.
#[export_name = "_ZN5realm12LinkPathPartC2ENS_6ColKeyENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn link_path_part_c2(this: *mut u8, col: i64, t: *mut u8, ver: u64) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *fld::<i64>(this, 0) = col;
        let r = TableRefRepr { table: t, version: ver };
        *fld::<u32>(this, 8) = *fld::<u32>(const_table_ref_arrow(&r), L::Table_m_key);
    }
}

/// # Safety
///
/// As for `link_path_part_c2`.
#[export_name = "_ZN5realm12LinkPathPartC1ENS_6ColKeyENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn link_path_part_c1(this: *mut u8, col: i64, t: *mut u8, ver: u64) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_path_part_c2(this, col, t, ver)
    }
}

// ---- ColumnsDescriptor ----

/// # Safety
///
/// `this` points to a live `ColumnsDescriptor`.
#[inline]
unsafe fn column_keys(this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (this as *mut u8).add(L::ColumnsDescriptor_m_column_keys)
    }
}

/// `ColumnsDescriptor::ColumnsDescriptor(std::vector<std::vector<ExtendedColumnKey>>)`
///
/// # Safety
///
/// `this` is uninitialized storage for a `ColumnsDescriptor`; `keys` points to
/// a live `std::vector<std::vector<ExtendedColumnKey>>`, which is moved from.
#[export_name = "_ZN5realm17ColumnsDescriptorC2ESt6vectorIS1_INS_17ExtendedColumnKeyESaIS2_EESaIS4_EE"]
pub unsafe extern "C" fn columns_descriptor_c2(this: *mut u8, keys: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *(this as *mut *const u8) = (&raw const COLUMNS_DESCRIPTOR_VTABLE).cast::<Slot>().add(2).cast();
        vmove(column_keys(this), keys);
    }
}

/// # Safety
///
/// As for `columns_descriptor_c2`.
#[export_name = "_ZN5realm17ColumnsDescriptorC1ESt6vectorIS1_INS_17ExtendedColumnKeyESaIS2_EESaIS4_EE"]
pub unsafe extern "C" fn columns_descriptor_c1(this: *mut u8, keys: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        columns_descriptor_c2(this, keys)
    }
}

/// `std::vector<TableKey>::push_back`
///
/// # Safety
///
/// `v` points to a live `std::vector<TableKey>`.
unsafe fn table_keys_push(v: *mut u8, key: u32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let e = vend(v);
        if e != vcap(v) {
            *(e as *mut u32) = key;
            *fld::<*mut u8>(v, 8) = e.add(4);
            return;
        }
        let b = vbegin(v);
        let n = vlen(v, 4);
        let len = grow_len(n, (isize::MAX as usize) / 4);
        let nb = operator_new(len * 4);
        *(nb.add(n * 4) as *mut u32) = key;
        if n > 0 {
            core::ptr::copy_nonoverlapping(b, nb, n * 4);
        }
        if !b.is_null() {
            operator_delete(b, vcap(v) as usize - b as usize);
        }
        vset(v, nb, nb.add((n + 1) * 4), nb.add(len * 4));
    }
}

/// `void ColumnsDescriptor::collect_dependencies(const Table*, std::vector<TableKey>&) const`
///
/// # Safety
///
/// `this` points to a live `ColumnsDescriptor`, `table` to a live `Table`
/// and `keys` to a live `std::vector<TableKey>`.
#[export_name = "_ZNK5realm17ColumnsDescriptor20collect_dependenciesEPKNS_5TableERSt6vectorINS_8TableKeyESaIS5_EE"]
pub unsafe extern "C-unwind" fn columns_descriptor_collect_dependencies(this: *const u8, table: *const u8, keys: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let ck = column_keys(this);
        let mut columns = vbegin(ck);
        while columns != vend(ck) {
            let sz = vlen(columns, ECK);
            if sz > 1 {
                let mut t = table;
                for i in 0..sz - 1 {
                    let col = vbegin(columns).add(i * ECK);
                    let target = eck_get_target_table(col, t);
                    if !const_table_ref_bool(&target) {
                        return;
                    }
                    table_keys_push(keys, *fld::<u32>(const_table_ref_arrow(&target), L::Table_m_key));
                    t = target.table;
                }
            }
            columns = columns.add(VEC);
        }
    }
}

/// `"DISTINCT(" ... ")"` / `"SORT(" ... ")"` body shared by both descriptions.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `this` points to a
/// live `ColumnsDescriptor`; `t` is null or a live `Table`; `ascending`, if given,
/// points to a `std::vector<bool>` with one flag per column list.
unsafe fn columns_description(ret: *mut u8, this: *const u8, t: *mut u8, ascending: Option<*const u8>) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let ck = column_keys(this);
        let n = vlen(ck, VEC);
        for i in 0..n {
            let chain = vbegin(ck).add(i * VEC);
            let chain_size = vlen(chain, ECK);
            let mut cur = t as *const u8;
            for j in 0..chain_size {
                let col = vbegin(chain).add(j * ECK);
                let mut d = CxxObj::<STR_WORDS>::new();
                eck_get_description(d.ptr(), col, cur);
                d.constructed(std_string_dispose);
                s_append(ret, s_bytes(d.ptr()));
                d.destroy();
                if j < chain_size - 1 {
                    s_append(ret, b".");
                    cur = eck_get_target_table(col, cur).table;
                }
            }
            if let Some(asc) = ascending {
                s_append(ret, b" ");
                if i < bv_size(asc) {
                    if bv_get(asc, i) {
                        s_append(ret, b"ASC");
                    } else {
                        s_append(ret, b"DESC");
                    }
                }
            }
            if i < n.wrapping_sub(1) {
                s_append(ret, b", ");
            }
        }
        s_append(ret, b")");
    }
}

struct StrGuard(*mut u8);
impl Drop for StrGuard {
    fn drop(&mut self) {
        // SAFETY: a `StrGuard` is made only over a built `std::string`.
        unsafe { std_string_dispose(self.0) }
    }
}

// ---- DistinctDescriptor ----

/// `std::string DistinctDescriptor::get_description(ConstTableRef) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `this` points to
/// a live `DistinctDescriptor`; `t` is null or a live `Table`.
#[export_name = "_ZNK5realm18DistinctDescriptor15get_descriptionB5cxx11ENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn distinct_get_description(ret: *mut u8, this: *const u8, t: *mut u8, _ver: u64) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        std_string_from_bytes(ret, b"DISTINCT(");
        let g = StrGuard(ret);
        columns_description(ret, this, t, None);
        core::mem::forget(g);
        ret
    }
}

/// `std::unique_ptr<BaseDescriptor> DistinctDescriptor::clone() const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr`; `this` points to a
/// live `DistinctDescriptor`.
#[export_name = "_ZNK5realm18DistinctDescriptor5cloneEv"]
pub unsafe extern "C-unwind" fn distinct_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(L::DistinctDescriptor_SIZE);
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard holds the fresh allocation of that size until it is disarmed.
                unsafe { operator_delete(self.0, L::DistinctDescriptor_SIZE) }
            }
        }
        let g = G(p);
        vveck_copy(column_keys(p), column_keys(this));
        core::mem::forget(g);
        *(p as *mut *const u8) = (&raw const DISTINCT_DESCRIPTOR_VTABLE).cast::<Slot>().add(2).cast();
        *ret = p;
        ret
    }
}

/// `Sorter DistinctDescriptor::sorter(const Table&, const IndexPairs&) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `Sorter`; `this` points to a live
/// `DistinctDescriptor`, `table` to a live `Table` and `indexes` to live `IndexPairs`.
#[export_name = "_ZNK5realm18DistinctDescriptor6sorterERKNS_5TableERKNS_14BaseDescriptor10IndexPairsE"]
pub unsafe extern "C-unwind" fn distinct_sorter(ret: *mut u8, this: *const u8, table: *const u8, indexes: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let ck = column_keys(this);
        if vbegin(ck) == vend(ck) {
            assert_failed(SORT_DESCRIPTOR_CPP, 266, b"Assertion failed: !m_column_keys.empty()\0");
        }
        // std::vector<bool> ascending(m_column_keys.size(), true);
        let n = vlen(ck, VEC);
        let mut asc = BoolVec([0; 5]);
        if n > (isize::MAX as usize - 63) {
            throw_length_error(b"cannot create std::vector larger than max_size()\0");
        }
        let q = bv_allocate(n);
        *fld::<*mut u64>(asc.ptr(), BV_START) = q;
        *fld::<*mut u64>(asc.ptr(), BV_EOS) = q.add(n.div_ceil(64));
        bv_set_finish(asc.ptr(), n);
        // _M_initialize_value(true): whole words set by memset
        core::ptr::write_bytes(q as *mut u8, 0xff, n.div_ceil(64) * 8);
        sorter_ctor(ret, ck, asc.ptr(), table, indexes);
        ret
    }
}

struct BoolVec([u64; 5]);
impl BoolVec {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for BoolVec {
    fn drop(&mut self) {
        // SAFETY: a `BoolVec` always holds a valid (possibly empty) `std::vector<bool>`.
        unsafe { bv_deallocate(self.ptr()) }
    }
}

/// `void DistinctDescriptor::execute(IndexPairs&, const Sorter&, const BaseDescriptor*) const`
///
/// # Safety
///
/// `v` points to live `IndexPairs`, `predicate` to a live `Sorter` built for
/// them, and `next` is null or a live descriptor.
#[export_name = "_ZNK5realm18DistinctDescriptor7executeERNS_14BaseDescriptor10IndexPairsERKNS1_6SorterEPKS1_"]
pub unsafe extern "C-unwind" fn distinct_execute(_this: *const u8, v: *mut u8, predicate: *const u8, next: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if sorter_has_links(predicate) {
            // std::remove_if(..., any_is_null)
            let end = vend(v);
            let mut first = vbegin(v);
            while first != end && !sorter_any_is_null(predicate, first) {
                first = first.add(IP);
            }
            let mut result = first;
            if first != end {
                let mut i = first.add(IP);
                while i != end {
                    if !sorter_any_is_null(predicate, i) {
                        core::ptr::copy_nonoverlapping(i, result, IP);
                        result = result.add(IP);
                    }
                    i = i.add(IP);
                }
            }
            *fld::<*mut u8>(v, 8) = result;
        }

        let n = vlen(v, IP);
        let mut cmp = |a: *const u8, b: *const u8| sorter_less(predicate, a, b, true);
        introsort(vbegin(v), n, &mut cmp);

        // std::unique with !predicate(a, b, false)
        let first = vbegin(v);
        let last = vend(v);
        let eq = |a: *const u8, b: *const u8| !sorter_less(predicate, a, b, false);
        let new_end = {
            // __adjacent_find
            let mut f = first;
            let mut found = last;
            if f != last {
                let mut nx = f;
                loop {
                    nx = nx.add(IP);
                    if nx == last {
                        break;
                    }
                    if eq(f, nx) {
                        found = f;
                        break;
                    }
                    f = nx;
                }
            }
            if found == last {
                last
            } else {
                let mut dest = found;
                let mut f = found.add(IP);
                loop {
                    f = f.add(IP);
                    if f == last {
                        break;
                    }
                    if !eq(dest, f) {
                        dest = dest.add(IP);
                        core::ptr::copy_nonoverlapping(f, dest, IP);
                    }
                }
                dest.add(IP)
            }
        };
        *fld::<*mut u8>(v, 8) = new_end;

        let will_be_sorted_next = !next.is_null() && {
            let get_type: unsafe extern "C-unwind" fn(*const u8) -> i32 = vptr_fn(next, VS_GET_TYPE);
            get_type(next) == DT_SORT
        };
        if !will_be_sorted_next {
            let n = vlen(v, IP);
            let mut by_index = |a: *const u8, b: *const u8| {
                *fld::<usize>(a, L::IndexPair_index_in_view) < *fld::<usize>(b, L::IndexPair_index_in_view)
            };
            introsort(vbegin(v), n, &mut by_index);
        }
    }
}

// ---- SortDescriptor ----

/// # Safety
///
/// `this` points to a live `SortDescriptor`.
#[inline]
unsafe fn ascending(this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (this as *mut u8).add(L::SortDescriptor_m_ascending)
    }
}

/// `SortDescriptor::SortDescriptor(std::vector<std::vector<ExtendedColumnKey>>, std::vector<bool>)`
///
/// # Safety
///
/// `this` is uninitialized storage for a `SortDescriptor`; `keys` points to
/// a live `std::vector<std::vector<ExtendedColumnKey>>` and `asc` to a live `std::vector<bool>`, both moved from.
#[export_name = "_ZN5realm14SortDescriptorC2ESt6vectorIS1_INS_17ExtendedColumnKeyESaIS2_EESaIS4_EES1_IbSaIbEE"]
pub unsafe extern "C-unwind" fn sort_descriptor_c2(this: *mut u8, keys: *mut u8, asc: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        // ColumnsDescriptor(std::move(column_keys)): moved through the by-value parameter
        vmove(column_keys(this), keys);
        *(this as *mut *const u8) = (&raw const SORT_DESCRIPTOR_VTABLE).cast::<Slot>().add(2).cast();
        core::ptr::copy_nonoverlapping(asc, ascending(this), 40);
        core::ptr::write_bytes(asc, 0, 40);
        let na = bv_size(ascending(this));
        let nk = vlen(column_keys(this), VEC);
        if !(na == 0 || na == nk) {
            assert_failed_ex(
                181,
                b"Assertion failed: m_ascending.empty() || m_ascending.size() == m_column_keys.size()\0",
                b"m_ascending.size(), m_column_keys.size()\0",
                &[na as u64, nk as u64],
            );
        }
        if na == 0 {
            // resize(m_column_keys.size(), true); on unwind the members are destroyed
            struct G(*mut u8);
            impl Drop for G {
                fn drop(&mut self) {
                    // SAFETY: the guard is made once both members are built.
                    unsafe {
                        bv_deallocate(ascending(self.0));
                        vveck_destroy(column_keys(self.0));
                    }
                }
            }
            let g = G(this);
            bv_fill_append(ascending(this), nk, true);
            core::mem::forget(g);
        }
    }
}

/// # Safety
///
/// As for `sort_descriptor_c2`.
#[export_name = "_ZN5realm14SortDescriptorC1ESt6vectorIS1_INS_17ExtendedColumnKeyESaIS2_EESaIS4_EES1_IbSaIbEE"]
pub unsafe extern "C-unwind" fn sort_descriptor_c1(this: *mut u8, keys: *mut u8, asc: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        sort_descriptor_c2(this, keys, asc)
    }
}

/// `SortDescriptor(const SortDescriptor&)` (implicit): column keys, then the
/// ascending flags (`_M_initialize` + `_M_copy_aligned`).
///
/// # Safety
///
/// `dst` is uninitialized storage for a `SortDescriptor`; `src` points to a
/// live one.
pub(crate) unsafe fn sort_descriptor_copy(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        vveck_copy(column_keys(dst), column_keys(src));
        let n = bv_size(ascending(src));
        let bv = ascending(dst);
        core::ptr::write_bytes(bv, 0, 40);
        if n != 0 {
            struct G(*mut u8);
            impl Drop for G {
                fn drop(&mut self) {
                    // SAFETY: the guard is made once the column keys are built.
                    unsafe { vveck_destroy(column_keys(self.0)) }
                }
            }
            let g = G(dst);
            let q = bv_allocate(n);
            core::mem::forget(g);
            *fld::<*mut u64>(bv, BV_START) = q;
            *fld::<*mut u64>(bv, BV_EOS) = q.add(n.div_ceil(64));
            bv_set_finish(bv, n);
            bv_copy_aligned(bv_words(ascending(src)), n, q);
        }
        *(dst as *mut *const u8) = (&raw const SORT_DESCRIPTOR_VTABLE).cast::<Slot>().add(2).cast();
    }
}

/// `SortDescriptor::SortDescriptor(const SortDescriptor&)` out of line (its
/// archive definers were list.o and table.o).
///
/// # Safety
///
/// As for `sort_descriptor_copy`.
#[export_name = "_ZN5realm14SortDescriptorC1ERKS0_"]
pub unsafe extern "C-unwind" fn sort_descriptor_copy_c1(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        sort_descriptor_copy(dst, src)
    }
}
/// # Safety
///
/// As for `sort_descriptor_copy`.
#[export_name = "_ZN5realm14SortDescriptorC2ERKS0_"]
pub unsafe extern "C-unwind" fn sort_descriptor_copy_c2(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        sort_descriptor_copy(dst, src)
    }
}

/// `std::unique_ptr<BaseDescriptor> SortDescriptor::clone() const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr`; `this` points to a
/// live `SortDescriptor`.
#[export_name = "_ZNK5realm14SortDescriptor5cloneEv"]
pub unsafe extern "C-unwind" fn sort_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(L::SortDescriptor_SIZE);
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard holds the fresh allocation of that size until it is disarmed.
                unsafe { operator_delete(self.0, L::SortDescriptor_SIZE) }
            }
        }
        let g = G(p);
        sort_descriptor_copy(p, this);
        core::mem::forget(g);
        *ret = p;
        ret
    }
}

/// `void SortDescriptor::merge(SortDescriptor&&, MergeMode)`
///
/// # Safety
///
/// `this` and `other` point to distinct live `SortDescriptor`s; `other` is
/// moved from.
#[export_name = "_ZN5realm14SortDescriptor5mergeEOS0_NS0_9MergeModeE"]
pub unsafe extern "C-unwind" fn sort_merge(this: *mut u8, other: *mut u8, mode: i32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        const APPEND: i32 = 0;
        const PREPEND: i32 = 1;
        const REPLACE: i32 = 2;
        let _ = APPEND;
        if mode == REPLACE {
            vveck_move_assign(column_keys(this), column_keys(other));
            bv_move_assign(ascending(this), ascending(other));
            return;
        }
        let ck = column_keys(this);
        let pos = if mode == PREPEND { vbegin(ck) } else { vend(ck) };
        let ock = column_keys(other);
        vveck_range_insert(ck, pos, vbegin(ock), vend(ock));
        let bpos = if mode == PREPEND { 0 } else { bv_size(ascending(this)) };
        bv_insert_range(ascending(this), bpos, ascending(other));
    }
}

/// `Sorter SortDescriptor::sorter(const Table&, const IndexPairs&) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `Sorter`; `this` points to a live
/// `SortDescriptor`, `table` to a live `Table` and `indexes` to live `IndexPairs`.
#[export_name = "_ZNK5realm14SortDescriptor6sorterERKNS_5TableERKNS_14BaseDescriptor10IndexPairsE"]
pub unsafe extern "C-unwind" fn sort_sorter(ret: *mut u8, this: *const u8, table: *const u8, indexes: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let ck = column_keys(this);
        if vbegin(ck) == vend(ck) {
            assert_failed(SORT_DESCRIPTOR_CPP, 298, b"Assertion failed: !m_column_keys.empty()\0");
        }
        sorter_ctor(ret, ck, ascending(this), table, indexes);
        ret
    }
}

/// `IndexPairs::reserve(n)` on an empty local vector.
///
/// # Safety
///
/// `v` points to an empty, unallocated `IndexPairs`.
unsafe fn ip_reserve_empty(v: *mut u8, n: usize) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if n > (isize::MAX as usize) / IP {
            throw_length_error(b"vector::reserve\0");
        }
        let nb = operator_new(n * IP);
        vset(v, nb, nb, nb.add(n * IP));
    }
}

/// `void SortDescriptor::execute(IndexPairs&, const Sorter&, const BaseDescriptor*) const`
///
/// # Safety
///
/// `v` points to live `IndexPairs`, `predicate` to a live `Sorter` built for
/// them, and `next` is null or a live descriptor.
#[export_name = "_ZNK5realm14SortDescriptor7executeERNS_14BaseDescriptor10IndexPairsERKNS1_6SorterEPKS1_"]
pub unsafe extern "C-unwind" fn sort_execute(_this: *const u8, v: *mut u8, predicate: *const u8, next: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut limit = usize::MAX;
        if !next.is_null() {
            let get_type: unsafe extern "C-unwind" fn(*const u8) -> i32 = vptr_fn(next, VS_GET_TYPE);
            if get_type(next) == DT_LIMIT {
                limit = *fld::<usize>(next, L::LimitDescriptor_m_limit);
            }
        }
        let size = vlen(v, IP);
        if limit < (size >> 4) {
            struct Buf([u64; 3]);
            impl Drop for Buf {
                fn drop(&mut self) {
                    // SAFETY: `Buf` holds a vector (empty or allocated) of trivially destructible elements.
                    unsafe { vfree(self.0.as_mut_ptr().cast()) }
                }
            }
            let mut buffer = Buf([0; 3]);
            let b = buffer.0.as_mut_ptr() as *mut u8;
            ip_reserve_empty(b, limit.wrapping_add(1));
            let mut elem = vbegin(v);
            while elem != vend(v) {
                // std::lower_bound(buffer, elem, predicate)
                let mut first = vbegin(b);
                let mut len = vlen(b, IP);
                while len > 0 {
                    let half = len >> 1;
                    let middle = first.add(half * IP);
                    if sorter_less(predicate, middle, elem, true) {
                        first = middle.add(IP);
                        len = len - half - 1;
                    } else {
                        len = half;
                    }
                }
                ip_insert(b, first, elem);
                if vlen(b, IP) > limit {
                    *fld::<*mut u8>(b, 8) = vend(b).sub(IP);
                }
                elem = elem.add(IP);
            }
            let removed = fld::<usize>(v, VEC);
            *removed = (*removed).wrapping_add(vlen(v, IP).wrapping_sub(limit));
            let new_end = vbegin(v).add(limit * IP);
            if new_end != vend(v) {
                *fld::<*mut u8>(v, 8) = new_end;
            }
            let bn = vend(b) as usize - vbegin(b) as usize;
            if bn > 0 {
                core::ptr::copy(vbegin(b), vbegin(v), bn);
            }
        } else {
            let mut cmp = |a: *const u8, b: *const u8| sorter_less(predicate, a, b, true);
            introsort(vbegin(v), size, &mut cmp);
        }
        if !next.is_null() {
            let n = vlen(v, IP);
            for i in 0..n {
                *fld::<usize>(vbegin(v).add(i * IP), L::IndexPair_index_in_view) = i;
            }
        }
    }
}

/// `buffer.insert(pos, elem)` where the buffer never needs to grow
/// (capacity limit + 1, size <= limit).
///
/// # Safety
///
/// `v` points to live `IndexPairs` with room for one more element, `pos`
/// into it (or its end), and `x` to an `IndexPair` outside it.
unsafe fn ip_insert(v: *mut u8, pos: *mut u8, x: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let finish = vend(v);
        if finish != vcap(v) {
            if pos == finish {
                core::ptr::copy_nonoverlapping(x, finish, IP);
                *fld::<*mut u8>(v, 8) = finish.add(IP);
            } else {
                let mut tmp = [0u64; 5];
                core::ptr::copy_nonoverlapping(x, tmp.as_mut_ptr() as *mut u8, IP);
                // _M_insert_aux
                core::ptr::copy_nonoverlapping(finish.sub(IP), finish, IP);
                *fld::<*mut u8>(v, 8) = finish.add(IP);
                let n = finish.sub(IP) as usize - pos as usize;
                core::ptr::copy(pos, pos.add(IP), n);
                core::ptr::copy_nonoverlapping(tmp.as_ptr() as *const u8, pos, IP);
            }
            return;
        }
        // _M_realloc_insert (only when the buffer is full)
        let b = vbegin(v);
        let n = vlen(v, IP);
        let len = grow_len(n, (isize::MAX as usize) / IP);
        let nb = operator_new(len * IP);
        let off = pos as usize - b as usize;
        core::ptr::copy_nonoverlapping(x, nb.add(off), IP);
        core::ptr::copy_nonoverlapping(b, nb, off);
        core::ptr::copy_nonoverlapping(pos, nb.add(off + IP), finish as usize - pos as usize);
        if !b.is_null() {
            operator_delete(b, vcap(v) as usize - b as usize);
        }
        vset(v, nb, nb.add((n + 1) * IP), nb.add(len * IP));
    }
}

/// `std::string SortDescriptor::get_description(ConstTableRef) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `this` points to a
/// live `SortDescriptor`; `t` is null or a live `Table`.
#[export_name = "_ZNK5realm14SortDescriptor15get_descriptionB5cxx11ENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn sort_get_description(ret: *mut u8, this: *const u8, t: *mut u8, _ver: u64) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        std_string_from_bytes(ret, b"SORT(");
        let g = StrGuard(ret);
        columns_description(ret, this, t, Some(ascending(this)));
        core::mem::forget(g);
        ret
    }
}

// ---- LimitDescriptor / FilterDescriptor ----

/// `std::string LimitDescriptor::get_description(ConstTableRef) const`:
/// `"LIMIT(" + util::serializer::print_value(m_limit) + ")"`.
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `this` points to a
/// live `LimitDescriptor`.
#[export_name = "_ZNK5realm15LimitDescriptor15get_descriptionB5cxx11ENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn limit_get_description(ret: *mut u8, this: *const u8, _t: *mut u8, _ver: u64) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut printed = CxxObj::<STR_WORDS>::new();
        {
            let mut ss = CxxObj::<STRINGSTREAM_WORDS>::new();
            stringstream_ctor(ss.ptr());
            ss.constructed(destroy_stringstream);
            ostream_insert_ulong(
                ss.ptr().add(L::StdStringstream_ostream) as *mut crate::to_string::Ostream,
                *fld::<u64>(this, L::LimitDescriptor_m_limit),
            );
            stringstream_str(printed.ptr(), ss.ptr());
            printed.constructed(std_string_dispose);
            ss.destroy();
        }
        s_prepend(printed.ptr(), b"LIMIT(");
        s_append(printed.ptr(), b")");
        s_move_construct(ret, printed.ptr());
        printed.destroy();
        ret
    }
}

/// `std::unique_ptr<BaseDescriptor> LimitDescriptor::clone() const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr`; `this` points to a
/// live `LimitDescriptor`.
#[export_name = "_ZNK5realm15LimitDescriptor5cloneEv"]
pub unsafe extern "C-unwind" fn limit_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(L::LimitDescriptor_SIZE);
        *(p as *mut *const u8) = (&raw const LIMIT_DESCRIPTOR_VTABLE).cast::<Slot>().add(2).cast();
        *fld::<u64>(p, L::LimitDescriptor_m_limit) = *fld::<u64>(this, L::LimitDescriptor_m_limit);
        *ret = p;
        ret
    }
}

/// `void LimitDescriptor::execute(const Table&, KeyValues&, const BaseDescriptor*) const`
///
/// # Safety
///
/// `this` points to a live `LimitDescriptor`; `kv` points to live `KeyValues`.
#[export_name = "_ZNK5realm15LimitDescriptor7executeERKNS_5TableERNS_9KeyValuesEPKNS_14BaseDescriptorE"]
pub unsafe extern "C" fn limit_execute(this: *const u8, _table: *const u8, kv: *mut u8, _next: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let limit = *fld::<usize>(this, L::LimitDescriptor_m_limit);
        if vlen(kv, 8) > limit {
            let p = vbegin(kv).add(limit * 8);
            if p != vend(kv) {
                *fld::<*mut u8>(kv, 8) = p;
            }
        }
    }
}

/// `std::string FilterDescriptor::get_description(ConstTableRef) const`
#[export_name = "_ZNK5realm16FilterDescriptor15get_descriptionB5cxx11ENS_13ConstTableRefE"]
pub extern "C-unwind" fn filter_get_description(_ret: *mut u8, _this: *const u8, _t: *mut u8, _ver: u64) -> *mut u8 {
    let msg = b"Serialization of FilterDescriptor is not supported";
    let pe = PendingException::new(L::Exception_SIZE);
    // SAFETY: the pending exception has room for a `SerializationError`
    // (a `LogicError` with that vtable); it is thrown with its typeinfo and
    // destructor. No argument is read.
    unsafe {
        logic_error_c2(pe.ptr(), crate::error_codes::code::SerializationError, msg.len(), msg.as_ptr());
        *(pe.ptr() as *mut *const u8) = (&raw const SERIALIZATION_ERROR_VTABLE).cast::<*const u8>().add(2).cast();
        pe.throw(&raw const TI_SERIALIZATION_ERROR, serialization_error_d1)
    }
}

/// # Safety
///
/// `this` points to a live `FilterDescriptor`.
#[inline]
unsafe fn predicate(this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (this as *mut u8).add(L::FilterDescriptor_m_predicate)
    }
}

type FnManager = unsafe extern "C-unwind" fn(dest: *mut u8, src: *const u8, op: i32) -> bool;
type FnInvoker = unsafe extern "C-unwind" fn(functor: *const u8, obj: *const u8) -> bool;

/// `std::unique_ptr<BaseDescriptor> FilterDescriptor::clone() const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::unique_ptr`; `this` points to a
/// live `FilterDescriptor`.
#[export_name = "_ZNK5realm16FilterDescriptor5cloneEv"]
pub unsafe extern "C-unwind" fn filter_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let p = operator_new(L::FilterDescriptor_SIZE);
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard holds the fresh allocation of that size until it is disarmed.
                unsafe { operator_delete(self.0, L::FilterDescriptor_SIZE) }
            }
        }
        let g = G(p);
        // std::function copy constructor
        let src = predicate(this);
        let dst = predicate(p);
        *fld::<u64>(dst, 16) = 0;
        *fld::<u64>(dst, 24) = 0;
        let mgr = *fld::<Option<FnManager>>(src, 16);
        if let Some(m) = mgr {
            m(dst, src, 2); // __clone_functor
            *fld::<u64>(dst, 24) = *fld::<u64>(src, 24);
            *fld::<Option<FnManager>>(dst, 16) = mgr;
        }
        core::mem::forget(g);
        *(p as *mut *const u8) = (&raw const FILTER_DESCRIPTOR_VTABLE).cast::<Slot>().add(2).cast();
        *ret = p;
        ret
    }
}

/// `void FilterDescriptor::execute(const Table&, KeyValues&, const BaseDescriptor*) const`
///
/// # Safety
///
/// `this` points to a live `FilterDescriptor`, `table` to a live `Table` and
/// `kv` to live `KeyValues` of that table.
#[export_name = "_ZNK5realm16FilterDescriptor7executeERKNS_5TableERNS_9KeyValuesEPKNS_14BaseDescriptorE"]
pub unsafe extern "C-unwind" fn filter_execute(this: *const u8, table: *const u8, kv: *mut u8, _next: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        struct Filtered([u64; 4]);
        impl Drop for Filtered {
            fn drop(&mut self) {
                // SAFETY: `Filtered` holds a vector (empty or allocated) of trivially destructible elements.
                unsafe { vfree(self.0.as_mut_ptr().cast()) }
            }
        }
        let mut filtered = Filtered([0; 4]);
        let f = filtered.0.as_mut_ptr() as *mut u8;
        *f.add(L::KeyValues_m_attached) = 1;
        let sz = vlen(kv, 8);
        for i in 0..sz {
            let key = *(vbegin(kv) as *const i64).add(i);
            let mut obj = [0u64; OBJ_WORDS];
            let o = obj.as_mut_ptr() as *mut u8;
            try_get_obj(o, table.add(L::Table_m_clusters), key);
            if obj_is_valid(o) {
                let fp = predicate(this);
                let mgr = *fld::<Option<FnManager>>(fp, 16);
                if mgr.is_none() {
                    throw_bad_function_call();
                }
                let inv = *fld::<FnInvoker>(fp, 24);
                if inv(fp, o) {
                    crate::table_view::keys_push(f, key);
                }
            }
        }
        // key_values = std::move(filtered)
        let mut old = [0u64; 3];
        let ob = old.as_mut_ptr() as *mut u8;
        vmove(ob, kv);
        vmove(kv, f);
        *kv.add(L::KeyValues_m_attached) = *f.add(L::KeyValues_m_attached);
        vfree(ob);
    }
}

// ---- Sorter ----

/// # Safety
///
/// `s` points to a live `Sorter`.
#[inline]
unsafe fn sorter_columns(s: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (s as *mut u8).add(L::Sorter_m_columns)
    }
}
/// # Safety
///
/// `s` points to a live `Sorter`.
#[inline]
unsafe fn sorter_cache(s: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (s as *mut u8).add(L::Sorter_m_cache)
    }
}

/// `~Sorter()`: the caches, then the sort columns.
///
/// # Safety
///
/// `s` points to a live `Sorter`, which is dead afterwards.
unsafe fn sorter_destroy(s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let cache = sorter_cache(s);
        let mut p = vbegin(cache);
        while p != vend(cache) {
            vfree(p);
            p = p.add(VEC);
        }
        vfree(cache);
        let cols = sorter_columns(s);
        let mut p = vbegin(cols);
        while p != vend(cols) {
            sort_column_destroy(p);
            p = p.add(SC);
        }
        vfree(cols);
    }
}

/// `~SortColumn()`: the column key's PathElement, then `translated_keys`.
///
/// # Safety
///
/// `p` points to a live `Sorter::SortColumn`, which is dead afterwards.
unsafe fn sort_column_destroy(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        eck_destroy(p.add(L::SortColumn_col_key));
        vfree(p.add(L::SortColumn_translated_keys));
    }
}

/// `m_columns.emplace_back(table, columns[k], ascending)`: the by-value
/// `ExtendedColumnKey` parameter is a copy, copied again into the column and
/// destroyed after the constructor returns. The vector was reserved.
///
/// # Safety
///
/// `s` points to a live `Sorter` whose columns have spare capacity, `table`
/// to a live `Table`, and `eck` to a live `ExtendedColumnKey`.
unsafe fn sorter_emplace_column(s: *mut u8, table: *const u8, eck: *const u8, asc: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let cols = sorter_columns(s);
        let mut param = [0u64; ECK / 8];
        let pp = param.as_mut_ptr() as *mut u8;
        eck_copy(pp, eck);
        // destroys the by-value parameter on both the normal and the unwind path
        let _param = Partial { start: pp, cur: pp.add(ECK), vec: false, buf: core::ptr::null_mut(), bytes: 0 };
        let e = vend(cols);
        if e == vcap(cols) {
            // not reached: m_columns.reserve(column_lists.size())
            assert_failed(SORT_DESCRIPTOR_CPP, 0, b"SortColumn reallocation\0");
        }
        vset(e.add(L::SortColumn_translated_keys), core::ptr::null_mut(), core::ptr::null_mut(), core::ptr::null_mut());
        *fld::<*const u8>(e, 24) = table;
        eck_copy(e.add(L::SortColumn_col_key), pp);
        *e.add(L::SortColumn_ascending) = asc as u8;
        *fld::<*mut u8>(cols, 8) = e.add(SC);
    }
}

/// `Sorter::Sorter(const std::vector<std::vector<ExtendedColumnKey>>&,
/// const std::vector<bool>&, const Table&, const IndexPairs&)`
///
/// # Safety
///
/// `this` is uninitialized storage for a `Sorter`; `column_lists` points to
/// a live `std::vector<std::vector<ExtendedColumnKey>>`, `asc` to a live `std::vector<bool>` (one flag per list, or empty),
/// `root_table` to a live `Table` and `indexes` to live `IndexPairs`.
unsafe fn sorter_ctor(this: *mut u8, column_lists: *const u8, asc: *const u8, root_table: *const u8, indexes: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        core::ptr::write_bytes(this, 0, L::Sorter_SIZE);
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard is made over a zeroed `Sorter`, which is safe to destroy at every step.
                unsafe { sorter_destroy(self.0) }
            }
        }
        let g = G(this);
        let n = vlen(column_lists, VEC);
        if n == 0 {
            assert_failed(SORT_DESCRIPTOR_CPP, 211, b"Assertion failed: !column_lists.empty()\0");
        }
        if n != bv_size(asc) {
            assert_failed_ex(
                212,
                b"Assertion failed: column_lists.size() == ascending.size()\0",
                b"column_lists.size(), ascending.size()\0",
                &[n as u64, bv_size(asc) as u64],
            );
        }
        // std::max_element(indexes) by index_in_view
        let mut best = vbegin(indexes);
        if best != vend(indexes) {
            let mut it = best.add(IP);
            while it != vend(indexes) {
                if *fld::<usize>(best, L::IndexPair_index_in_view) < *fld::<usize>(it, L::IndexPair_index_in_view) {
                    best = it;
                }
                it = it.add(IP);
            }
        }
        let translated_size = (*fld::<usize>(best, L::IndexPair_index_in_view)).wrapping_add(1);

        // m_columns.reserve(column_lists.size())
        let cols = sorter_columns(this);
        if n > (isize::MAX as usize) / SC {
            throw_length_error(b"vector::reserve\0");
        }
        let nb = operator_new(n * SC);
        vset(cols, nb, nb, nb.add(n * SC));

        for i in 0..n {
            let columns = vbegin(column_lists).add(i * VEC);
            let sz = vlen(columns, ECK);
            if sz == 0 {
                assert_failed_ex(220, b"Assertion failed: !columns.empty()\0", b"i\0", &[i as u64]);
            }
            let back = vbegin(columns).add((sz - 1) * ECK);
            if eck_is_collection(back) {
                throw_invalid_sort(b"Cannot sort on a collection property");
            }
            let a = bv_get(asc, i);
            if sz == 1 {
                sorter_emplace_column(this, root_table, vbegin(columns), a);
                continue;
            }
            // std::vector<const Table*> tables = {&root_table}; tables.resize(sz);
            struct Tables([u64; 3]);
            impl Drop for Tables {
                fn drop(&mut self) {
                    // SAFETY: `Tables` holds a vector (empty or allocated) of pointers.
                    unsafe { vfree(self.0.as_mut_ptr().cast()) }
                }
            }
            let mut tables_v = Tables([0; 3]);
            let tv = tables_v.0.as_mut_ptr() as *mut u8;
            let one = operator_new(8);
            *(one as *mut *const u8) = root_table;
            vset(tv, one, one.add(8), one.add(8));
            {
                // _M_default_append(sz - 1)
                let add = sz - 1;
                let len = 1 + 1usize.max(add);
                let q = operator_new(len * 8);
                core::ptr::write_bytes(q.add(8), 0, add * 8);
                *(q as *mut *const u8) = root_table;
                operator_delete(one, 8);
                vset(tv, q, q.add(sz * 8), q.add(len * 8));
            }
            let tables = vbegin(tv) as *mut *const u8;
            for j in 0..sz - 1 {
                let col = eck_colkey(vbegin(columns).add(j * ECK));
                if !crate::table_view::table_valid_column(*tables.add(j), col) {
                    throw_invalid_sort(b"Invalid property");
                }
                if !(colkey_type(col) == COL_TYPE_LINK && !colkey_is_list(col)) {
                    throw_invalid_sort(b"All but last property must be a link");
                }
                *tables.add(j + 1) = table_get_link_target(*tables.add(j), col).table;
            }
            sorter_emplace_column(this, *tables.add(sz - 1), back, a);

            let tk = vend(cols).sub(SC).add(L::SortColumn_translated_keys);
            if translated_size > (isize::MAX as usize) / 8 {
                throw_length_error(b"vector::_M_default_append\0");
            }
            if translated_size > 0 {
                let q = operator_new(translated_size * 8);
                for k in 0..translated_size {
                    *(q as *mut i64).add(k) = NULL_KEY;
                }
                vset(tk, q, q.add(translated_size * 8), q.add(translated_size * 8));
            }
            let mut index = vbegin(indexes);
            while index != vend(indexes) {
                let idx = *fld::<usize>(index, L::IndexPair_index_in_view);
                let mut key = *fld::<i64>(index, L::IndexPair_key_for_object);
                for j in 0..sz - 1 {
                    let mut obj = [0u64; OBJ_WORDS];
                    let o = obj.as_mut_ptr() as *mut u8;
                    table_get_object(o, *tables.add(j), key);
                    key = eck_get_link_target(vbegin(columns).add(j * ECK), o);
                    if key == NULL_KEY || key <= -2 {
                        key = NULL_KEY;
                        break;
                    }
                }
                *(vbegin(tk) as *mut i64).add(idx) = key;
                index = index.add(IP);
            }
        }
        // m_cache.resize(column_lists.size() - 1)
        let add = n - 1;
        if add > 0 {
            let cache = sorter_cache(this);
            if add > (isize::MAX as usize) / VEC {
                throw_length_error(b"vector::_M_default_append\0");
            }
            let q = operator_new(add * VEC);
            core::ptr::write_bytes(q, 0, add * VEC);
            vset(cache, q, q.add(add * VEC), q.add(add * VEC));
        }
        core::mem::forget(g);
    }
}

/// # Safety
///
/// As for `sorter_ctor`.
#[export_name = "_ZN5realm14BaseDescriptor6SorterC2ERKSt6vectorIS2_INS_17ExtendedColumnKeyESaIS3_EESaIS5_EERKS2_IbSaIbEERKNS_5TableERKNS0_10IndexPairsE"]
pub unsafe extern "C-unwind" fn sorter_c2(this: *mut u8, cl: *const u8, asc: *const u8, t: *const u8, ix: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        sorter_ctor(this, cl, asc, t, ix)
    }
}

/// # Safety
///
/// As for `sorter_ctor`.
#[export_name = "_ZN5realm14BaseDescriptor6SorterC1ERKSt6vectorIS2_INS_17ExtendedColumnKeyESaIS3_EESaIS5_EERKS2_IbSaIbEERKNS_5TableERKNS0_10IndexPairsE"]
pub unsafe extern "C-unwind" fn sorter_c1(this: *mut u8, cl: *const u8, asc: *const u8, t: *const u8, ix: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        sorter_ctor(this, cl, asc, t, ix)
    }
}

/// `Sorter::has_links()`
///
/// # Safety
///
/// `s` points to a live `Sorter`.
unsafe fn sorter_has_links(s: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let cols = sorter_columns(s);
        let mut p = vbegin(cols);
        while p != vend(cols) {
            let tk = p.add(L::SortColumn_translated_keys);
            if vbegin(tk) != vend(tk) {
                return true;
            }
            p = p.add(SC);
        }
        false
    }
}

/// `Sorter::any_is_null(IndexPair)`
///
/// # Safety
///
/// `s` points to a live `Sorter`; `ip` points to an `IndexPair` it was
/// built for.
unsafe fn sorter_any_is_null(s: *const u8, ip: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let idx = *fld::<usize>(ip, L::IndexPair_index_in_view);
        let cols = sorter_columns(s);
        let mut p = vbegin(cols);
        while p != vend(cols) {
            let tk = p.add(L::SortColumn_translated_keys);
            if vbegin(tk) != vend(tk) && *(vbegin(tk) as *const i64).add(idx) == NULL_KEY {
                return true;
            }
            p = p.add(SC);
        }
        false
    }
}

/// `bool Sorter::operator()(IndexPair i, IndexPair j, bool total_ordering) const`
///
/// # Safety
///
/// `s` points to a live `Sorter`; `i` and `j` point to `IndexPair`s it was
/// built for.
unsafe fn sorter_less(s: *const u8, i: *const u8, j: *const u8, total_ordering: bool) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let cols = sorter_columns(s);
        let ncols = vlen(cols, SC);
        let i_index = *fld::<usize>(i, L::IndexPair_index_in_view);
        let j_index = *fld::<usize>(j, L::IndexPair_index_in_view);
        for t in 0..ncols {
            let col = vbegin(cols).add(t * SC);
            let mut key_i = *fld::<i64>(i, L::IndexPair_key_for_object);
            let mut key_j = *fld::<i64>(j, L::IndexPair_key_for_object);
            let asc = *col.add(L::SortColumn_ascending) != 0;
            let tk = col.add(L::SortColumn_translated_keys);
            if vbegin(tk) != vend(tk) {
                key_i = *(vbegin(tk) as *const i64).add(i_index);
                key_j = *(vbegin(tk) as *const i64).add(j_index);
                let null_i = key_i == NULL_KEY;
                let null_j = key_j == NULL_KEY;
                if null_i && null_j {
                    continue;
                }
                if null_i || null_j {
                    return asc != null_i;
                }
            }
            let c;
            if t == 0 {
                c = mixed_compare(
                    i.add(L::IndexPair_cached_value) as *const MixedV,
                    j.add(L::IndexPair_cached_value) as *const MixedV,
                );
            } else {
                let tc = vbegin(sorter_cache(s)).add((t - 1) * VEC);
                if vbegin(tc) == vend(tc) {
                    obj_cache_resize_256(tc);
                }
                let cache_i = vbegin(tc).add((key_i as u64 & 0xFF) as usize * OC);
                let cache_j = vbegin(tc).add((key_j as u64 & 0xFF) as usize * OC);
                let table = *fld::<*const u8>(col, 24);
                let ck = col.add(L::SortColumn_col_key);
                if *fld::<i64>(cache_i, 0) != key_i {
                    let mut obj = [0u64; OBJ_WORDS];
                    let o = obj.as_mut_ptr() as *mut u8;
                    table_get_object(o, table, key_i);
                    let mut v = MixedV([0; 3]);
                    eck_get_value(&mut v, ck, o);
                    *fld::<MixedV>(cache_i, 8) = v;
                    *fld::<i64>(cache_i, 0) = key_i;
                }
                let val_i = *fld::<MixedV>(cache_i, 8);
                if *fld::<i64>(cache_j, 0) != key_j {
                    let mut obj = [0u64; OBJ_WORDS];
                    let o = obj.as_mut_ptr() as *mut u8;
                    table_get_object(o, table, key_j);
                    let mut v = MixedV([0; 3]);
                    eck_get_value(&mut v, ck, o);
                    *fld::<MixedV>(cache_j, 8) = v;
                    *fld::<i64>(cache_j, 0) = key_j;
                }
                c = mixed_compare(&val_i, cache_j.add(8) as *const MixedV);
            }
            if c != 0 {
                return if asc { c < 0 } else { c > 0 };
            }
        }
        if total_ordering {
            i_index < j_index
        } else {
            false
        }
    }
}

/// `m_cache[t - 1].resize(256)` on an empty cache: value-initialised
/// `ObjCache`s (32 zero bytes, then the key -1).
///
/// # Safety
///
/// `v` points to an empty, unallocated `std::vector<ObjCache>`.
unsafe fn obj_cache_resize_256(v: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let cap = vcap(v) as usize - vbegin(v) as usize;
        let b = vbegin(v);
        let fill = |p: *mut u8| {
            for k in 0..256 {
                let e = p.add(k * OC);
                core::ptr::write_bytes(e, 0, OC);
                *(e as *mut i64) = NULL_KEY;
            }
        };
        if cap >= 256 * OC {
            fill(b);
            *fld::<*mut u8>(v, 8) = b.add(256 * OC);
            return;
        }
        let q = operator_new(256 * OC);
        fill(q);
        if !b.is_null() {
            operator_delete(b, cap);
        }
        vset(v, q, q.add(256 * OC), q.add(256 * OC));
    }
}

/// # Safety
///
/// `this` points to a live `Sorter`; `i` and `j` are `IndexPair`s it was
/// built for.
#[export_name = "_ZNK5realm14BaseDescriptor6SorterclENS0_9IndexPairES2_b"]
pub unsafe extern "C-unwind" fn sorter_call(this: *const u8, i: IndexPairV, j: IndexPairV, total_ordering: i32) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        sorter_less(
            this,
            &i as *const IndexPairV as *const u8,
            &j as *const IndexPairV as *const u8,
            total_ordering as u8 != 0,
        )
    }
}

/// `void Sorter::cache_first_column(IndexPairs&)`
///
/// # Safety
///
/// `this` points to a live `Sorter`; `v` points to the live `IndexPairs` it
/// was built for.
#[export_name = "_ZN5realm14BaseDescriptor6Sorter18cache_first_columnERNS0_10IndexPairsE"]
pub unsafe extern "C-unwind" fn sorter_cache_first_column(this: *mut u8, v: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let cols = sorter_columns(this);
        if vbegin(cols) == vend(cols) {
            return;
        }
        let col = vbegin(cols);
        let ck = col.add(L::SortColumn_col_key);
        let tk = col.add(L::SortColumn_translated_keys);
        let mut i = 0;
        while i < vlen(v, IP) {
            let index = vbegin(v).add(i * IP);
            let mut key = *fld::<i64>(index, L::IndexPair_key_for_object);
            if vbegin(tk) != vend(tk) {
                key = *(vbegin(tk) as *const i64).add(*fld::<usize>(index, L::IndexPair_index_in_view));
                if key == NULL_KEY {
                    *fld::<u32>(index, L::IndexPair_cached_value) = 0;
                    i += 1;
                    continue;
                }
            }
            let mut obj = [0u64; OBJ_WORDS];
            let o = obj.as_mut_ptr() as *mut u8;
            table_get_object(o, *fld::<*const u8>(col, 24), key);
            let mut m = MixedV([0; 3]);
            eck_get_value(&mut m, ck, o);
            *fld::<MixedV>(index, L::IndexPair_cached_value) = m;
            i += 1;
        }
    }
}

// ---- libstdc++ 13 introsort on IndexPair arrays ----

#[inline]
fn at(first: *mut u8, i: usize) -> *mut u8 {
    first.wrapping_add(i * IP)
}
/// # Safety
///
/// `dst` and `src` each point to a 40-byte `IndexPair` slot, and the two
/// do not overlap.
#[inline]
unsafe fn mv(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        core::ptr::copy_nonoverlapping(src, dst, IP);
    }
}
/// # Safety
///
/// `a` and `b` each point to a 40-byte `IndexPair` slot.
#[inline]
unsafe fn iter_swap(a: *mut u8, b: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut tmp = [0u64; 5];
        let t = tmp.as_mut_ptr() as *mut u8;
        mv(t, a);
        mv(a, b);
        mv(b, t);
    }
}

type Cmp<'a> = &'a mut dyn FnMut(*const u8, *const u8) -> bool;

/// `std::sort(first, first + n, comp)`
///
/// # Safety
///
/// `[first, first + n)` is a range of `IndexPair`s, and `comp` is a valid
/// comparator for them (a strict weak ordering).
unsafe fn introsort(first: *mut u8, n: usize, comp: Cmp) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if n == 0 {
            return;
        }
        let lg = 63 - (n as u64).leading_zeros() as usize;
        introsort_loop(first, n, lg * 2, comp);
        final_insertion_sort(first, n, comp);
    }
}

const THRESHOLD: usize = 16;

/// # Safety
///
/// `[first, first + n)` is a range of `IndexPair`s, and `comp` is a valid
/// comparator for them (a strict weak ordering).
unsafe fn introsort_loop(first: *mut u8, mut n: usize, mut depth: usize, comp: Cmp) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        while n > THRESHOLD {
            if depth == 0 {
                // __partial_sort(first, last, last): heap_select + sort_heap
                make_heap(first, n, comp);
                sort_heap(first, n, comp);
                return;
            }
            depth -= 1;
            let cut = unguarded_partition_pivot(first, n, comp);
            introsort_loop(at(first, cut), n - cut, depth, comp);
            n = cut;
        }
    }
}

/// # Safety
///
/// `result`, `a`, `b` and `c` point into the range being sorted; `comp` is a
/// valid comparator.
unsafe fn move_median_to_first(result: *mut u8, a: *mut u8, b: *mut u8, c: *mut u8, comp: Cmp) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if comp(a, b) {
            if comp(b, c) {
                iter_swap(result, b);
            } else if comp(a, c) {
                iter_swap(result, c);
            } else {
                iter_swap(result, a);
            }
        } else if comp(a, c) {
            iter_swap(result, a);
        } else if comp(b, c) {
            iter_swap(result, c);
        } else {
            iter_swap(result, b);
        }
    }
}

/// Returns the cut as an index.
///
/// # Safety
///
/// `[first, first + n)` is a range of `IndexPair`s, and `comp` is a valid
/// comparator for them (a strict weak ordering).
unsafe fn unguarded_partition_pivot(first: *mut u8, n: usize, comp: Cmp) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mid = at(first, n / 2);
        move_median_to_first(first, at(first, 1), mid, at(first, n - 1), comp);
        // __unguarded_partition(first + 1, last, first)
        let pivot = first;
        let mut lo = 1usize;
        let mut hi = n;
        loop {
            while comp(at(first, lo), pivot) {
                lo += 1;
            }
            hi -= 1;
            while comp(pivot, at(first, hi)) {
                hi -= 1;
            }
            if !(lo < hi) {
                return lo;
            }
            iter_swap(at(first, lo), at(first, hi));
            lo += 1;
        }
    }
}

/// # Safety
///
/// `[first, first + last]` is a range of `IndexPair`s with an element no
/// greater than `first[last]` before it (the guard); `comp` is a valid comparator.
unsafe fn unguarded_linear_insert(first: *mut u8, last: usize, comp: Cmp) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut val = [0u64; 5];
        let v = val.as_mut_ptr() as *mut u8;
        mv(v, at(first, last));
        let mut l = last;
        let mut next = last - 1;
        while comp(v, at(first, next)) {
            mv(at(first, l), at(first, next));
            l = next;
            next = next.wrapping_sub(1);
        }
        mv(at(first, l), v);
    }
}

/// # Safety
///
/// `[first, first + n)` is a range of `IndexPair`s, and `comp` is a valid
/// comparator for them (a strict weak ordering).
unsafe fn insertion_sort(first: *mut u8, n: usize, comp: Cmp) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if n == 0 {
            return;
        }
        for i in 1..n {
            if comp(at(first, i), first) {
                let mut val = [0u64; 5];
                let v = val.as_mut_ptr() as *mut u8;
                mv(v, at(first, i));
                core::ptr::copy(first, at(first, 1), i * IP);
                mv(first, v);
            } else {
                unguarded_linear_insert(first, i, comp);
            }
        }
    }
}

/// # Safety
///
/// `[first, first + n)` is a range of `IndexPair`s, and `comp` is a valid
/// comparator for them (a strict weak ordering).
unsafe fn final_insertion_sort(first: *mut u8, n: usize, comp: Cmp) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if n > THRESHOLD {
            insertion_sort(first, THRESHOLD, comp);
            for i in THRESHOLD..n {
                unguarded_linear_insert(first, i, comp);
            }
        } else {
            insertion_sort(first, n, comp);
        }
    }
}

/// # Safety
///
/// `[first, first + hole]` is a heap range of `IndexPair`s, `top <= hole`,
/// `value` points to an `IndexPair` outside it, and `comp` is a valid comparator.
unsafe fn push_heap(first: *mut u8, mut hole: usize, top: usize, value: *const u8, comp: Cmp) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut parent = hole.wrapping_sub(1) / 2;
        while hole > top && comp(at(first, parent), value) {
            mv(at(first, hole), at(first, parent));
            hole = parent;
            parent = hole.wrapping_sub(1) / 2;
        }
        mv(at(first, hole), value);
    }
}

/// # Safety
///
/// `[first, first + len)` is a range of `IndexPair`s, `hole < len`, `value`
/// points to an `IndexPair` outside it, and `comp` is a valid comparator.
unsafe fn adjust_heap(first: *mut u8, mut hole: usize, len: usize, value: *const u8, comp: Cmp) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let top = hole;
        let mut second = hole;
        while (second as isize) < (len as isize - 1) / 2 {
            second = 2 * (second + 1);
            if comp(at(first, second), at(first, second - 1)) {
                second -= 1;
            }
            mv(at(first, hole), at(first, second));
            hole = second;
        }
        if len & 1 == 0 && second as isize == (len as isize - 2) / 2 {
            second = 2 * (second + 1);
            mv(at(first, hole), at(first, second - 1));
            hole = second - 1;
        }
        push_heap(first, hole, top, value, comp);
    }
}

/// # Safety
///
/// `[first, first + len)` is a range of `IndexPair`s; `comp` is a valid
/// comparator.
unsafe fn make_heap(first: *mut u8, len: usize, comp: Cmp) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if len < 2 {
            return;
        }
        let mut parent = (len - 2) / 2;
        loop {
            let mut val = [0u64; 5];
            let v = val.as_mut_ptr() as *mut u8;
            mv(v, at(first, parent));
            adjust_heap(first, parent, len, v, comp);
            if parent == 0 {
                return;
            }
            parent -= 1;
        }
    }
}

/// # Safety
///
/// `[first, first + len)` is a heap of `IndexPair`s under `comp`.
unsafe fn sort_heap(first: *mut u8, mut len: usize, comp: Cmp) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        while len > 1 {
            len -= 1;
            // __pop_heap(first, last, last)
            let mut val = [0u64; 5];
            let v = val.as_mut_ptr() as *mut u8;
            mv(v, at(first, len));
            mv(at(first, len), first);
            adjust_heap(first, 0, len, v, comp);
        }
    }
}

// ---- DescriptorOrdering ----

/// # Safety
///
/// `o` points to a live `DescriptorOrdering`.
#[inline]
unsafe fn descriptors(o: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (o as *mut u8).add(L::DescriptorOrdering_m_descriptors)
    }
}
/// # Safety
///
/// `o` points to a live `DescriptorOrdering`.
#[inline]
unsafe fn dependencies(o: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (o as *mut u8).add(L::DescriptorOrdering_m_descriptors + VEC)
    }
}

/// `std::unique_ptr<BaseDescriptor>` destructor.
///
/// # Safety
///
/// `d` is null or an owned, heap-allocated `BaseDescriptor`, freed here.
unsafe fn delete_descriptor(d: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if !d.is_null() {
            let d0: unsafe extern "C" fn(*mut u8) = vptr_fn(d, VS_D0);
            d0(d);
        }
    }
}

/// `m_descriptors.emplace_back(p)` / `push_back(std::move(ptr))`.
///
/// # Safety
///
/// `v` points to a live `std::vector<std::unique_ptr<BaseDescriptor>>`; `d`
/// is an owned descriptor, which the vector takes over (or frees on unwind).
unsafe fn descriptors_push(v: *mut u8, d: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let e = vend(v);
        if e != vcap(v) {
            *(e as *mut *mut u8) = d;
            *fld::<*mut u8>(v, 8) = e.add(8);
            return;
        }
        let b = vbegin(v);
        let n = vlen(v, 8);
        let len = grow_len(n, (isize::MAX as usize) / 8);
        let nb = operator_new(len * 8);
        *(nb.add(n * 8) as *mut *mut u8) = d;
        if n > 0 {
            core::ptr::copy_nonoverlapping(b, nb, n * 8);
        }
        if !b.is_null() {
            operator_delete(b, vcap(v) as usize - b as usize);
        }
        vset(v, nb, nb.add((n + 1) * 8), nb.add(len * 8));
    }
}

/// `m_descriptors.emplace_back(d->clone())` for every descriptor of `src`.
///
/// # Safety
///
/// `dst` and `src` point to live descriptor vectors (they may be the same).
unsafe fn append_clones(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let sv = descriptors(src);
        let mut p = vbegin(sv);
        while p != vend(sv) {
            let d = *(p as *const *mut u8);
            let clone: unsafe extern "C-unwind" fn(*mut *mut u8, *const u8) -> *mut *mut u8 = vptr_fn(d, VS_CLONE);
            let mut up: *mut u8 = core::ptr::null_mut();
            clone(&mut up, d);
            struct G(*mut u8);
            impl Drop for G {
                fn drop(&mut self) {
                    // SAFETY: the guard owns the clone (or null).
                    unsafe { delete_descriptor(self.0) }
                }
            }
            let g = G(up);
            descriptors_push(descriptors(dst), up);
            core::mem::forget(g);
            p = p.add(8);
        }
    }
}

/// `m_descriptors.clear()`
///
/// # Safety
///
/// `v` points to a live descriptor vector.
unsafe fn descriptors_clear(v: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let b = vbegin(v);
        let mut p = b;
        while p != vend(v) {
            delete_descriptor(*(p as *const *mut u8));
            p = p.add(8);
        }
        *fld::<*mut u8>(v, 8) = b;
    }
}

/// `DescriptorOrdering::DescriptorOrdering(const DescriptorOrdering&)`
///
/// # Safety
///
/// `this` is uninitialized storage for a `DescriptorOrdering`; `other` points
/// to a live one.
#[export_name = "_ZN5realm18DescriptorOrderingC2ERKS0_"]
pub unsafe extern "C-unwind" fn ordering_copy_c2(this: *mut u8, other: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *(this as *mut *const u8) = (&raw const DESCRIPTOR_ORDERING_VTABLE).cast::<*const u8>().add(2).cast();
        *fld::<u64>(this, 8) = 0;
        core::ptr::write_bytes(descriptors(this), 0, 2 * VEC);
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard is made once the members are zeroed, a valid empty state.
                unsafe {
                    vfree(dependencies(self.0));
                    descriptors_clear(descriptors(self.0));
                    vfree(descriptors(self.0));
                }
            }
        }
        let g = G(this);
        append_clones(this, other);
        core::mem::forget(g);
    }
}

/// # Safety
///
/// As for `ordering_copy_c2`.
#[export_name = "_ZN5realm18DescriptorOrderingC1ERKS0_"]
pub unsafe extern "C-unwind" fn ordering_copy_c1(this: *mut u8, other: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ordering_copy_c2(this, other)
    }
}

/// `DescriptorOrdering& DescriptorOrdering::operator=(const DescriptorOrdering&)`
///
/// # Safety
///
/// `this` and `rhs` point to live `DescriptorOrdering`s.
#[export_name = "_ZN5realm18DescriptorOrderingaSERKS0_"]
pub unsafe extern "C-unwind" fn ordering_assign(this: *mut u8, rhs: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if rhs != this as *const u8 {
            descriptors_clear(descriptors(this));
            append_clones(this, rhs);
        }
        this
    }
}

/// `void DescriptorOrdering::append_sort(SortDescriptor, SortDescriptor::MergeMode)`
///
/// # Safety
///
/// `this` points to a live `DescriptorOrdering`; `sort` to a live
/// `SortDescriptor`, which is moved from.
#[export_name = "_ZN5realm18DescriptorOrdering11append_sortENS_14SortDescriptorENS1_9MergeModeE"]
pub unsafe extern "C-unwind" fn ordering_append_sort(this: *mut u8, sort: *mut u8, mode: i32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let ck = column_keys(sort);
        if vbegin(ck) == vend(ck) {
            return;
        }
        let v = descriptors(this);
        if vbegin(v) != vend(v) {
            let back = *(vend(v).sub(8) as *const *mut u8);
            if !back.is_null() {
                let prev = dynamic_cast(back, TI_BASE_DESCRIPTOR.as_ptr().cast(), TI_SORT_DESCRIPTOR.as_ptr().cast(), 0);
                if !prev.is_null() {
                    sort_merge(prev, sort, mode);
                    return;
                }
            }
        }
        // `new SortDescriptor(std::move(sort))`: the user-declared
        // `~SortDescriptor() = default` suppresses the implicit move constructor,
        // so this is the COPY constructor. `sort` itself is destroyed by the caller.
        let p = operator_new(L::SortDescriptor_SIZE);
        {
            struct D(*mut u8);
            impl Drop for D {
                fn drop(&mut self) {
                    // SAFETY: the guard holds the fresh allocation of that size until it is disarmed.
                    unsafe { operator_delete(self.0, L::SortDescriptor_SIZE) }
                }
            }
            let d = D(p);
            sort_descriptor_copy(p, sort);
            core::mem::forget(d);
        }
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard owns the built descriptor.
                unsafe { delete_descriptor(self.0) }
            }
        }
        let g = G(p);
        descriptors_push(v, p);
        core::mem::forget(g);
    }
}

/// `void DescriptorOrdering::append_distinct(DistinctDescriptor)`
///
/// # Safety
///
/// `this` points to a live `DescriptorOrdering`; `distinct` to a live
/// `DistinctDescriptor`, which is moved from.
#[export_name = "_ZN5realm18DescriptorOrdering15append_distinctENS_18DistinctDescriptorE"]
pub unsafe extern "C-unwind" fn ordering_append_distinct(this: *mut u8, distinct: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let ck = column_keys(distinct);
        if vbegin(ck) == vend(ck) {
            return;
        }
        let p = operator_new(L::DistinctDescriptor_SIZE);
        *(p as *mut *const u8) = (&raw const DISTINCT_DESCRIPTOR_VTABLE).cast::<Slot>().add(2).cast();
        vmove(column_keys(p), ck);
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard owns the built descriptor.
                unsafe { delete_descriptor(self.0) }
            }
        }
        let g = G(p);
        descriptors_push(descriptors(this), p);
        core::mem::forget(g);
    }
}

/// `void DescriptorOrdering::append_limit(LimitDescriptor)`
///
/// # Safety
///
/// `this` points to a live `DescriptorOrdering`; `limit` to a live
/// `LimitDescriptor`.
#[export_name = "_ZN5realm18DescriptorOrdering12append_limitENS_15LimitDescriptorE"]
pub unsafe extern "C-unwind" fn ordering_append_limit(this: *mut u8, limit: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let l = *fld::<u64>(limit, L::LimitDescriptor_m_limit);
        if l == u64::MAX {
            return;
        }
        let p = operator_new(L::LimitDescriptor_SIZE);
        *(p as *mut *const u8) = (&raw const LIMIT_DESCRIPTOR_VTABLE).cast::<Slot>().add(2).cast();
        *fld::<u64>(p, L::LimitDescriptor_m_limit) = l;
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard owns the built descriptor.
                unsafe { delete_descriptor(self.0) }
            }
        }
        let g = G(p);
        descriptors_push(descriptors(this), p);
        core::mem::forget(g);
    }
}

/// `void DescriptorOrdering::append_filter(FilterDescriptor)`
///
/// # Safety
///
/// `this` points to a live `DescriptorOrdering`; `filter` to a live
/// `FilterDescriptor`, which is moved from.
#[export_name = "_ZN5realm18DescriptorOrdering13append_filterENS_16FilterDescriptorE"]
pub unsafe extern "C-unwind" fn ordering_append_filter(this: *mut u8, filter: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let src = predicate(filter);
        if (*fld::<u64>(src, 16)) == 0 {
            return;
        }
        let p = operator_new(L::FilterDescriptor_SIZE);
        *(p as *mut *const u8) = (&raw const FILTER_DESCRIPTOR_VTABLE).cast::<Slot>().add(2).cast();
        // std::function move constructor: the whole state, then the source is emptied
        core::ptr::copy_nonoverlapping(src, predicate(p), L::StdFunction_SIZE);
        core::ptr::write_bytes(src, 0, L::StdFunction_SIZE);
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard owns the built descriptor.
                unsafe { delete_descriptor(self.0) }
            }
        }
        let g = G(p);
        descriptors_push(descriptors(this), p);
        core::mem::forget(g);
    }
}

/// `void DescriptorOrdering::append(const DescriptorOrdering&)`
///
/// # Safety
///
/// `this` and `other` point to live `DescriptorOrdering`s.
#[export_name = "_ZN5realm18DescriptorOrdering6appendERKS0_"]
pub unsafe extern "C-unwind" fn ordering_append_copy(this: *mut u8, other: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        append_clones(this, other);
    }
}

/// `void DescriptorOrdering::append(DescriptorOrdering&&)`
///
/// # Safety
///
/// `this` and `other` point to distinct live `DescriptorOrdering`s; `other` is
/// moved from.
#[export_name = "_ZN5realm18DescriptorOrdering6appendEOS0_"]
pub unsafe extern "C-unwind" fn ordering_append_move(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let ov = descriptors(other);
        let mut p = vbegin(ov);
        while p != vend(ov) {
            // push_back(unique_ptr&&) only takes ownership once the slot exists, so
            // a throwing reallocation leaves the source still owning `d`.
            let d = *(p as *const *mut u8);
            descriptors_push(descriptors(this), d);
            *(p as *mut *mut u8) = core::ptr::null_mut();
            p = p.add(8);
        }
        descriptors_clear(ov);
    }
}

/// `DescriptorType DescriptorOrdering::get_type(size_t) const`
///
/// # Safety
///
/// `this` points to a live `DescriptorOrdering` (an index past the end
/// fails an assertion).
#[export_name = "_ZNK5realm18DescriptorOrdering8get_typeEm"]
pub unsafe extern "C-unwind" fn ordering_get_type(this: *const u8, index: usize) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let v = descriptors(this);
        if index >= vlen(v, 8) {
            assert_failed(SORT_DESCRIPTOR_CPP, 513, b"Assertion failed: index < m_descriptors.size()\0");
        }
        let d = *(vbegin(v) as *const *const u8).add(index);
        let get_type: unsafe extern "C-unwind" fn(*const u8) -> i32 = vptr_fn(d, VS_GET_TYPE);
        get_type(d)
    }
}

/// `const BaseDescriptor* DescriptorOrdering::operator[](size_t) const`
///
/// # Safety
///
/// `this` points to a live `DescriptorOrdering` (an index past the end
/// throws `OutOfBounds`).
#[export_name = "_ZNK5realm18DescriptorOrderingixEm"]
pub unsafe extern "C-unwind" fn ordering_at(this: *const u8, ndx: usize) -> *const u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let v = descriptors(this);
        let n = vlen(v, 8);
        if ndx >= n {
            let msg = b"DescriptorOrdering[]";
            let pe = PendingException::new(L::OutOfBounds_SIZE);
            out_of_bounds_ctor(pe.ptr(), msg.len(), msg.as_ptr(), ndx, n);
            pe.throw(&raw const TI_OUT_OF_BOUNDS, out_of_bounds_d1);
        }
        *(vbegin(v) as *const *const u8).add(ndx)
    }
}

/// `std::any_of(m_descriptors, desc->get_type() == t)` with the
/// `REALM_ASSERT(desc->is_valid())` of each lambda.
///
/// # Safety
///
/// `this` points to a live `DescriptorOrdering`.
unsafe fn any_of_type(this: *const u8, t: i32, line: i64) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let v = descriptors(this);
        let mut p = vbegin(v);
        while p != vend(v) {
            let d = *(p as *const *const u8);
            let is_valid: unsafe extern "C-unwind" fn(*const u8) -> bool = vptr_fn(d, 16);
            if !is_valid(d) {
                assert_failed(SORT_DESCRIPTOR_CPP, line, b"Assertion failed: desc->is_valid()\0");
            }
            let get_type: unsafe extern "C-unwind" fn(*const u8) -> i32 = vptr_fn(d, VS_GET_TYPE);
            if get_type(d) == t {
                return true;
            }
            p = p.add(8);
        }
        false
    }
}

/// # Safety
///
/// `this` points to a live `DescriptorOrdering`.
#[export_name = "_ZNK5realm18DescriptorOrdering15will_apply_sortEv"]
pub unsafe extern "C-unwind" fn ordering_will_apply_sort(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        any_of_type(this, DT_SORT, 529)
    }
}

/// # Safety
///
/// `this` points to a live `DescriptorOrdering`.
#[export_name = "_ZNK5realm18DescriptorOrdering19will_apply_distinctEv"]
pub unsafe extern "C-unwind" fn ordering_will_apply_distinct(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        any_of_type(this, DT_DISTINCT, 537)
    }
}

/// # Safety
///
/// `this` points to a live `DescriptorOrdering`.
#[export_name = "_ZNK5realm18DescriptorOrdering16will_apply_limitEv"]
pub unsafe extern "C-unwind" fn ordering_will_apply_limit(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        any_of_type(this, DT_LIMIT, 545)
    }
}

/// # Safety
///
/// `this` points to a live `DescriptorOrdering`.
#[export_name = "_ZNK5realm18DescriptorOrdering17will_apply_filterEv"]
pub unsafe extern "C-unwind" fn ordering_will_apply_filter(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        any_of_type(this, DT_FILTER, 553)
    }
}

/// `std::optional<size_t>` returned in rax (value) : rdx (engaged).
#[repr(C)]
pub struct OptSize {
    pub(crate) value: usize,
    pub(crate) engaged: u64,
}

/// `util::Optional<size_t> DescriptorOrdering::get_min_limit() const`
///
/// # Safety
///
/// `this` points to a live `DescriptorOrdering`.
#[export_name = "_ZNK5realm18DescriptorOrdering13get_min_limitEv"]
pub unsafe extern "C-unwind" fn ordering_get_min_limit(this: *const u8) -> OptSize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let v = descriptors(this);
        let mut min: Option<usize> = None;
        let mut p = vbegin(v);
        while p != vend(v) {
            let d = *(p as *const *const u8);
            let get_type: unsafe extern "C-unwind" fn(*const u8) -> i32 = vptr_fn(d, VS_GET_TYPE);
            if get_type(d) == DT_LIMIT {
                if d.is_null() {
                    assert_failed(SORT_DESCRIPTOR_CPP, 565, b"Assertion failed: limit\0");
                }
                let l = *fld::<usize>(d, L::LimitDescriptor_m_limit);
                min = Some(match min {
                    Some(m) => m.min(l),
                    None => l,
                });
            }
            p = p.add(8);
        }
        match min {
            Some(m) => OptSize { value: m, engaged: 1 },
            None => OptSize { value: 0, engaged: 0 },
        }
    }
}

/// `util::Optional<size_t> DescriptorOrdering::remove_all_limits()`
///
/// # Safety
///
/// `this` points to a live `DescriptorOrdering`.
#[export_name = "_ZN5realm18DescriptorOrdering17remove_all_limitsEv"]
pub unsafe extern "C-unwind" fn ordering_remove_all_limits(this: *mut u8) -> OptSize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let v = descriptors(this);
        let mut min_limit = usize::MAX;
        let mut it = vbegin(v);
        while it != vend(v) {
            let d = *(it as *const *mut u8);
            let get_type: unsafe extern "C-unwind" fn(*const u8) -> i32 = vptr_fn(d, VS_GET_TYPE);
            if get_type(d) == DT_LIMIT {
                let l = *fld::<usize>(d, L::LimitDescriptor_m_limit);
                if l < min_limit {
                    min_limit = l;
                }
                // m_descriptors.erase(it): move-assign the tail down, destroy the last
                let end = vend(v);
                let mut p = it;
                while p.add(8) != end {
                    let src = *(p.add(8) as *const *mut u8);
                    *(p.add(8) as *mut *mut u8) = core::ptr::null_mut();
                    let old = *(p as *const *mut u8);
                    *(p as *mut *mut u8) = src;
                    delete_descriptor(old);
                    p = p.add(8);
                }
                let last = end.sub(8);
                *fld::<*mut u8>(v, 8) = last;
                delete_descriptor(*(last as *const *mut u8));
            } else {
                it = it.add(8);
            }
        }
        if min_limit == usize::MAX {
            OptSize { value: 0, engaged: 0 }
        } else {
            OptSize { value: min_limit, engaged: 1 }
        }
    }
}

/// `bool DescriptorOrdering::will_limit_to_zero() const`
///
/// # Safety
///
/// `this` points to a live `DescriptorOrdering`.
#[export_name = "_ZNK5realm18DescriptorOrdering18will_limit_to_zeroEv"]
pub unsafe extern "C-unwind" fn ordering_will_limit_to_zero(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let v = descriptors(this);
        let mut p = vbegin(v);
        while p != vend(v) {
            let d = *(p as *const *const u8);
            let is_valid: unsafe extern "C-unwind" fn(*const u8) -> bool = vptr_fn(d, 16);
            if !is_valid(d) {
                assert_failed(SORT_DESCRIPTOR_CPP, 594, b"Assertion failed: desc.get()->is_valid()\0");
            }
            let get_type: unsafe extern "C-unwind" fn(*const u8) -> i32 = vptr_fn(d, VS_GET_TYPE);
            if get_type(d) == DT_LIMIT && *fld::<usize>(d, L::LimitDescriptor_m_limit) == 0 {
                return true;
            }
            p = p.add(8);
        }
        false
    }
}

/// `std::string DescriptorOrdering::get_description(ConstTableRef) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `this` points to a
/// live `DescriptorOrdering`; `t` is null or a live `Table`.
#[export_name = "_ZNK5realm18DescriptorOrdering15get_descriptionB5cxx11ENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn ordering_get_description(ret: *mut u8, this: *const u8, t: *mut u8, ver: u64) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        std_string_from_bytes(ret, b"");
        let g = StrGuard(ret);
        let v = descriptors(this);
        let mut it = vbegin(v);
        while it != vend(v) {
            let d = *(it as *const *const u8);
            let get_description: unsafe extern "C-unwind" fn(*mut u8, *const u8, *mut u8, u64) -> *mut u8 =
                vptr_fn(d, VS_GET_DESCRIPTION);
            let mut s = CxxObj::<STR_WORDS>::new();
            get_description(s.ptr(), d, t, ver);
            s.constructed(std_string_dispose);
            s_append(ret, s_bytes(s.ptr()));
            s.destroy();
            if it != vend(v).sub(8) {
                s_append(ret, b" ");
            }
            it = it.add(8);
        }
        core::mem::forget(g);
        ret
    }
}

/// `void DescriptorOrdering::collect_dependencies(const Table*)`
///
/// # Safety
///
/// `this` points to a live `DescriptorOrdering`; `table` to a live `Table`.
#[export_name = "_ZN5realm18DescriptorOrdering20collect_dependenciesEPKNS_5TableE"]
pub unsafe extern "C-unwind" fn ordering_collect_dependencies(this: *mut u8, table: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let deps = dependencies(this);
        if vend(deps) != vbegin(deps) {
            *fld::<*mut u8>(deps, 8) = vbegin(deps);
        }
        let v = descriptors(this);
        let mut p = vbegin(v);
        while p != vend(v) {
            let d = *(p as *const *const u8);
            let collect: unsafe extern "C-unwind" fn(*const u8, *const u8, *mut u8) = vptr_fn(d, VS_COLLECT_DEPENDENCIES);
            collect(d, table, deps);
            p = p.add(8);
        }
    }
}

/// `void DescriptorOrdering::get_versions(const Group*, TableVersions&) const`
///
/// # Safety
///
/// `this` points to a live `DescriptorOrdering`, `group` to a live `Group`
/// and `versions` to live `TableVersions`.
#[export_name = "_ZNK5realm18DescriptorOrdering12get_versionsEPKNS_5GroupERNS_13TableVersionsE"]
pub unsafe extern "C-unwind" fn ordering_get_versions(this: *const u8, group: *const u8, versions: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let deps = dependencies(this);
        let mut p = vbegin(deps);
        while p != vend(deps) {
            let key = *(p as *const u32);
            let t = group_get_table(group, key);
            let version = allocator_get_content_version(const_table_ref_arrow(&t));
            versions_emplace(versions, key, version);
            p = p.add(4);
        }
    }
}

// ---- inline virtuals and destructors (first emitted by sort_descriptor.o) ----

#[export_name = "_ZNK5realm14BaseDescriptor14need_indexpairEv"]
pub extern "C" fn base_need_indexpair(_this: *const u8) -> bool {
    false
}
#[export_name = "_ZNK5realm14BaseDescriptor20collect_dependenciesEPKNS_5TableERSt6vectorINS_8TableKeyESaIS5_EE"]
pub extern "C" fn base_collect_dependencies(_this: *const u8, _t: *const u8, _keys: *mut u8) {}
/// # Safety
///
/// `ret` is uninitialized storage for a `Sorter`.
#[export_name = "_ZNK5realm14BaseDescriptor6sorterERKNS_5TableERKNS0_10IndexPairsE"]
pub unsafe extern "C" fn base_sorter(ret: *mut u8, _this: *const u8, _t: *const u8, _ix: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        core::ptr::write_bytes(ret, 0, L::Sorter_SIZE);
        ret
    }
}
#[export_name = "_ZNK5realm14BaseDescriptor7executeERNS0_10IndexPairsERKNS0_6SorterEPKS0_"]
pub extern "C" fn base_execute_indexpairs(_this: *const u8, _v: *mut u8, _s: *const u8, _n: *const u8) {}
#[export_name = "_ZNK5realm14BaseDescriptor7executeERKNS_5TableERNS_9KeyValuesEPKS0_"]
pub extern "C" fn base_execute_keyvalues(_this: *const u8, _t: *const u8, _kv: *mut u8, _n: *const u8) {}
/// # Safety
///
/// `this` points to a live `ColumnsDescriptor`.
#[export_name = "_ZNK5realm17ColumnsDescriptor8is_validEv"]
pub unsafe extern "C" fn columns_is_valid(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let ck = column_keys(this);
        vbegin(ck) != vend(ck)
    }
}
#[export_name = "_ZNK5realm18DistinctDescriptor14need_indexpairEv"]
pub extern "C" fn distinct_need_indexpair(_this: *const u8) -> bool {
    true
}
#[export_name = "_ZNK5realm18DistinctDescriptor8get_typeEv"]
pub extern "C" fn distinct_get_type(_this: *const u8) -> i32 {
    DT_DISTINCT
}
#[export_name = "_ZNK5realm14SortDescriptor14need_indexpairEv"]
pub extern "C" fn sort_need_indexpair(_this: *const u8) -> bool {
    true
}
#[export_name = "_ZNK5realm14SortDescriptor8get_typeEv"]
pub extern "C" fn sort_get_type(_this: *const u8) -> i32 {
    DT_SORT
}
/// # Safety
///
/// `this` points to a live `LimitDescriptor`.
#[export_name = "_ZNK5realm15LimitDescriptor8is_validEv"]
pub unsafe extern "C" fn limit_is_valid(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *fld::<u64>(this, L::LimitDescriptor_m_limit) != u64::MAX
    }
}
#[export_name = "_ZNK5realm15LimitDescriptor8get_typeEv"]
pub extern "C" fn limit_get_type(_this: *const u8) -> i32 {
    DT_LIMIT
}
/// # Safety
///
/// `this` points to a live `FilterDescriptor`.
#[export_name = "_ZNK5realm16FilterDescriptor8is_validEv"]
pub unsafe extern "C" fn filter_is_valid(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *fld::<u64>(predicate(this), 16) != 0
    }
}
#[export_name = "_ZNK5realm16FilterDescriptor8get_typeEv"]
pub extern "C" fn filter_get_type(_this: *const u8) -> i32 {
    DT_FILTER
}

/// # Safety
///
/// `this` points to a live `DistinctDescriptor`, which is dead afterwards.
#[export_name = "_ZN5realm18DistinctDescriptorD2Ev"]
pub unsafe extern "C" fn distinct_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        vveck_destroy(column_keys(this));
    }
}
/// # Safety
///
/// `this` points to a live `DistinctDescriptor`, which is dead afterwards.
#[export_name = "_ZN5realm18DistinctDescriptorD1Ev"]
pub unsafe extern "C" fn distinct_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        vveck_destroy(column_keys(this));
    }
}
/// # Safety
///
/// `this` points to a heap-allocated `DistinctDescriptor`, which is destroyed and freed.
#[export_name = "_ZN5realm18DistinctDescriptorD0Ev"]
pub unsafe extern "C" fn distinct_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        vveck_destroy(column_keys(this));
        operator_delete(this, L::DistinctDescriptor_SIZE);
    }
}
/// # Safety
///
/// `this` points to a live `SortDescriptor`, which is dead afterwards.
#[export_name = "_ZN5realm14SortDescriptorD2Ev"]
pub unsafe extern "C" fn sort_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        bv_deallocate(ascending(this));
        vveck_destroy(column_keys(this));
    }
}
/// # Safety
///
/// `this` points to a live `SortDescriptor`, which is dead afterwards.
#[export_name = "_ZN5realm14SortDescriptorD1Ev"]
pub unsafe extern "C" fn sort_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        sort_d2(this)
    }
}
/// # Safety
///
/// `this` points to a heap-allocated `SortDescriptor`, which is destroyed and freed.
#[export_name = "_ZN5realm14SortDescriptorD0Ev"]
pub unsafe extern "C" fn sort_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        sort_d2(this);
        operator_delete(this, L::SortDescriptor_SIZE);
    }
}
#[export_name = "_ZN5realm15LimitDescriptorD2Ev"]
pub extern "C" fn limit_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm15LimitDescriptorD1Ev"]
pub extern "C" fn limit_d1(_this: *mut u8) {}
/// # Safety
///
/// `this` points to a heap-allocated `LimitDescriptor`, which is freed.
#[export_name = "_ZN5realm15LimitDescriptorD0Ev"]
pub unsafe extern "C" fn limit_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        operator_delete(this, L::LimitDescriptor_SIZE);
    }
}
/// `~std::function()`: the manager destroys the functor.
///
/// # Safety
///
/// `f` points to a live `std::function`, which is dead afterwards.
unsafe fn function_destroy(f: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if let Some(m) = *fld::<Option<FnManager>>(f, 16) {
            m(f, f, 3);
        }
    }
}
/// # Safety
///
/// `this` points to a live `FilterDescriptor`, which is dead afterwards.
#[export_name = "_ZN5realm16FilterDescriptorD2Ev"]
pub unsafe extern "C" fn filter_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        function_destroy(predicate(this));
    }
}
/// # Safety
///
/// `this` points to a live `FilterDescriptor`, which is dead afterwards.
#[export_name = "_ZN5realm16FilterDescriptorD1Ev"]
pub unsafe extern "C" fn filter_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        function_destroy(predicate(this));
    }
}
/// # Safety
///
/// `this` points to a heap-allocated `FilterDescriptor`, which is destroyed and freed.
#[export_name = "_ZN5realm16FilterDescriptorD0Ev"]
pub unsafe extern "C" fn filter_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        function_destroy(predicate(this));
        operator_delete(this, L::FilterDescriptor_SIZE);
    }
}

// ---- RTTI and vtables ----

const fn name_bytes<const N: usize>(s: &str) -> [u8; N] {
    let b = s.as_bytes();
    let mut out = [0u8; N];
    let mut i = 0;
    while i < b.len() {
        out[i] = b[i];
        i += 1;
    }
    out
}

#[export_name = "_ZTSN5realm14BaseDescriptorE"]
pub static TS_BASE_DESCRIPTOR: [u8; 25] = name_bytes("N5realm14BaseDescriptorE\0");
#[export_name = "_ZTSN5realm17ColumnsDescriptorE"]
pub static TS_COLUMNS_DESCRIPTOR: [u8; 28] = name_bytes("N5realm17ColumnsDescriptorE\0");
#[export_name = "_ZTSN5realm18DistinctDescriptorE"]
pub static TS_DISTINCT_DESCRIPTOR: [u8; 29] = name_bytes("N5realm18DistinctDescriptorE\0");
#[export_name = "_ZTSN5realm14SortDescriptorE"]
pub static TS_SORT_DESCRIPTOR: [u8; 25] = name_bytes("N5realm14SortDescriptorE\0");
#[export_name = "_ZTSN5realm15LimitDescriptorE"]
pub static TS_LIMIT_DESCRIPTOR: [u8; 26] = name_bytes("N5realm15LimitDescriptorE\0");
#[export_name = "_ZTSN5realm16FilterDescriptorE"]
pub static TS_FILTER_DESCRIPTOR: [u8; 27] = name_bytes("N5realm16FilterDescriptorE\0");

#[export_name = "_ZTIN5realm14BaseDescriptorE"]
pub static TI_BASE_DESCRIPTOR: [Slot; 2] = [
    Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_BASE_DESCRIPTOR.as_ptr()),
];
macro_rules! si_ti {
    ($name:ident, $sym:literal, $ts:ident, $base:ident) => {
        #[export_name = $sym]
        pub static $name: [Slot; 3] = [
            Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
            Slot($ts.as_ptr()),
            Slot($base.as_ptr().cast()),
        ];
    };
}
si_ti!(TI_COLUMNS_DESCRIPTOR, "_ZTIN5realm17ColumnsDescriptorE", TS_COLUMNS_DESCRIPTOR, TI_BASE_DESCRIPTOR);
si_ti!(TI_DISTINCT_DESCRIPTOR, "_ZTIN5realm18DistinctDescriptorE", TS_DISTINCT_DESCRIPTOR, TI_COLUMNS_DESCRIPTOR);
si_ti!(TI_SORT_DESCRIPTOR, "_ZTIN5realm14SortDescriptorE", TS_SORT_DESCRIPTOR, TI_COLUMNS_DESCRIPTOR);
si_ti!(TI_LIMIT_DESCRIPTOR, "_ZTIN5realm15LimitDescriptorE", TS_LIMIT_DESCRIPTOR, TI_BASE_DESCRIPTOR);
si_ti!(TI_FILTER_DESCRIPTOR, "_ZTIN5realm16FilterDescriptorE", TS_FILTER_DESCRIPTOR, TI_BASE_DESCRIPTOR);

extern "C" {
    fn __cxa_pure_virtual();
}

macro_rules! f {
    ($e:expr) => {
        Slot($e as *const u8)
    };
}

#[export_name = "_ZTVN5realm17ColumnsDescriptorE"]
pub static COLUMNS_DESCRIPTOR_VTABLE: [Slot; 13] = [
    Slot(core::ptr::null()),
    Slot(TI_COLUMNS_DESCRIPTOR.as_ptr().cast()),
    Slot(core::ptr::null()),
    Slot(core::ptr::null()),
    f!(columns_is_valid),
    f!(base_need_indexpair),
    f!(__cxa_pure_virtual),
    f!(__cxa_pure_virtual),
    f!(__cxa_pure_virtual),
    f!(columns_descriptor_collect_dependencies),
    f!(base_sorter),
    f!(base_execute_indexpairs),
    f!(base_execute_keyvalues),
];

#[export_name = "_ZTVN5realm18DistinctDescriptorE"]
pub static DISTINCT_DESCRIPTOR_VTABLE: [Slot; 13] = [
    Slot(core::ptr::null()),
    Slot(TI_DISTINCT_DESCRIPTOR.as_ptr().cast()),
    f!(distinct_d1),
    f!(distinct_d0),
    f!(columns_is_valid),
    f!(distinct_need_indexpair),
    f!(distinct_get_description),
    f!(distinct_clone),
    f!(distinct_get_type),
    f!(columns_descriptor_collect_dependencies),
    f!(distinct_sorter),
    f!(distinct_execute),
    f!(base_execute_keyvalues),
];

#[export_name = "_ZTVN5realm14SortDescriptorE"]
pub static SORT_DESCRIPTOR_VTABLE: [Slot; 13] = [
    Slot(core::ptr::null()),
    Slot(TI_SORT_DESCRIPTOR.as_ptr().cast()),
    f!(sort_d1),
    f!(sort_d0),
    f!(columns_is_valid),
    f!(sort_need_indexpair),
    f!(sort_get_description),
    f!(sort_clone),
    f!(sort_get_type),
    f!(columns_descriptor_collect_dependencies),
    f!(sort_sorter),
    f!(sort_execute),
    f!(base_execute_keyvalues),
];

#[export_name = "_ZTVN5realm15LimitDescriptorE"]
pub static LIMIT_DESCRIPTOR_VTABLE: [Slot; 13] = [
    Slot(core::ptr::null()),
    Slot(TI_LIMIT_DESCRIPTOR.as_ptr().cast()),
    f!(limit_d1),
    f!(limit_d0),
    f!(limit_is_valid),
    f!(base_need_indexpair),
    f!(limit_get_description),
    f!(limit_clone),
    f!(limit_get_type),
    f!(base_collect_dependencies),
    f!(base_sorter),
    f!(base_execute_indexpairs),
    f!(limit_execute),
];

#[export_name = "_ZTVN5realm16FilterDescriptorE"]
pub static FILTER_DESCRIPTOR_VTABLE: [Slot; 13] = [
    Slot(core::ptr::null()),
    Slot(TI_FILTER_DESCRIPTOR.as_ptr().cast()),
    f!(filter_d1),
    f!(filter_d0),
    f!(filter_is_valid),
    f!(base_need_indexpair),
    f!(filter_get_description),
    f!(filter_clone),
    f!(filter_get_type),
    f!(base_collect_dependencies),
    f!(base_sorter),
    f!(base_execute_indexpairs),
    f!(filter_execute),
];

/// `std::vector<ExtendedColumnKey>::_M_realloc_insert(pos, ExtendedColumnKey&&)`.
/// `ExtendedColumnKey` declares a copy constructor and no move constructor,
/// so the inserted value and both halves of the old range are copied.
///
/// # Safety
///
/// `v` points to a live `std::vector<ExtendedColumnKey>`, `pos` into it (or its end), and `val`
/// to a live `ExtendedColumnKey` outside it.
#[export_name = "_ZNSt6vectorIN5realm17ExtendedColumnKeyESaIS1_EE17_M_realloc_insertIJS1_EEEvN9__gnu_cxx17__normal_iteratorIPS1_S3_EEDpOT_"]
pub unsafe extern "C-unwind" fn veck_realloc_insert(v: *mut u8, pos: *mut u8, val: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let old_b = vbegin(v);
        let old_e = vend(v);
        let n = vlen(v, ECK);
        let len = grow_len(n, (isize::MAX as usize) / ECK);
        let before = (pos as usize - old_b as usize) / ECK;
        let nb = operator_new(len * ECK);
        // Covers everything constructed in the new buffer so far; the elements
        // are contiguous except for the gap before the inserted one, which the
        // guard closes by construction order (inserted first, then the halves).
        struct Guard {
            nb: *mut u8,
            bytes: usize,
            ins: *mut u8,
            ins_done: bool,
            lo_end: *mut u8,
            hi_end: *mut u8,
        }
        impl Drop for Guard {
            fn drop(&mut self) {
                // SAFETY: the guard covers the built elements `[nb, lo_end)` and the upper range, and the new buffer.
                unsafe {
                    let mut p = self.nb;
                    while p != self.lo_end {
                        eck_destroy(p);
                        p = p.add(ECK);
                    }
                    if self.ins_done {
                        eck_destroy(self.ins);
                    }
                    let mut p = self.ins.add(ECK);
                    while p != self.hi_end {
                        eck_destroy(p);
                        p = p.add(ECK);
                    }
                    operator_delete(self.nb, self.bytes);
                }
            }
        }
        let ins = nb.add(before * ECK);
        let mut g = Guard { nb, bytes: len * ECK, ins, ins_done: false, lo_end: nb, hi_end: ins.add(ECK) };
        eck_copy(ins, val);
        g.ins_done = true;
        let mut s = old_b;
        while s != pos {
            eck_copy(g.lo_end, s);
            g.lo_end = g.lo_end.add(ECK);
            s = s.add(ECK);
        }
        while s != old_e {
            eck_copy(g.hi_end, s);
            g.hi_end = g.hi_end.add(ECK);
            s = s.add(ECK);
        }
        let fin = g.hi_end;
        core::mem::forget(g);
        let mut p = old_b;
        while p != old_e {
            eck_destroy(p);
            p = p.add(ECK);
        }
        vfree(v);
        vset(v, nb, fin, nb.add(len * ECK));
    }
}
