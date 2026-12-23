//! Port of `upstream/src/realm/index_string.cpp`: the search index over string,
//! integer, bool, timestamp, ObjectId, UUID and Mixed columns.
//!
//! A `StringIndex` is a tree of `IndexArray` nodes. Every node's slot 0 holds
//! the ref of an array of 4-byte keys (created 32 bits wide); slot `i + 1`
//! belongs to key `i`. In a leaf a slot is a tagged object key (`key << 1 | 1`),
//! the ref of an `IntegerColumn` of object keys (a list: the node's context
//! flag is clear), or the ref of a sub-index for the next 4 bytes of the value
//! (context flag set). Inner B+-tree nodes hold the last key of each child.
//!
//! The file bytes come from the order and kind of the `Array` / `BPlusTree`
//! mutations, so the port follows the C++ statement by statement and calls the
//! same out-of-line functions (`Array::insert`, `Array::set`,
//! `Array::lower_bound_int`, `BPlusTreeBase::bptree_insert` ...). Inline C++
//! (`Array::create`, `Array::erase`, `ensure_minimum_width`, `get_direct`,
//! `lower_bound<32>`, the `IntegerColumn` methods) is written out, as the
//! oracle inlines it.
//!
//! Heap use follows the oracle too: each `StringIndex` accessor allocates its
//! `IndexArray` with `new` (112 bytes), result vectors grow by libstdc++'s
//! `_M_realloc_insert` / `reserve` rules, `std::set<int64_t>` nodes are 40
//! bytes, and strings come from `case_map` and the tokenizer exactly as the C++
//! gets them, because recycled heap bytes can reach a compacted file.
//!
//! This object was the first in `librealm.a` to emit several weak symbols that
//! the port needs (`vtable for IndexArray`, `typeinfo for SearchIndex`, the
//! `IndexArray` destructors), so they are defined here; the other emitters'
//! copies are identical.
//!
//! Deviations (unobservable):
//! - `IntegerColumn` locals are built as `BPlusTree<int64_t>` (the vtable this
//!   object would emit for `IntegerColumn` differs only in its typeinfo and
//!   destructor names, and nothing inspects the dynamic type of a local).
//! - `std::sort` of `StringData` / `ObjKey` vectors is Rust's in-place unstable
//!   sort: elements that compare equal are byte-identical strings or equal keys,
//!   and neither sort allocates.
//! - `verify()` is empty, as in the release build.

mod column;
mod find;
mod fulltext;
mod modify;
mod rtti;
pub(crate) mod vec;

use crate::abi::array::{translate, ArrayPtr};
use crate::abi::layout as L;
use crate::array_backlink::BTree;
use crate::array_mixed::Mixed;
use crate::cxx::operator_new;
use crate::unicode::StringDataV as StringData;
use core::ptr::null_mut;

pub(crate) use column::ClusterColumn;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

const REALM_MAX_BPNODE_SIZE: usize = 1000;
/// `StringIndex::s_max_offset`
const S_MAX_OFFSET: usize = 200;
/// `StringIndex::s_index_key_length`
const S_INDEX_KEY_LENGTH: usize = 4;

const TYPE_NORMAL: i32 = L::NodeHeader_type_Normal;
const TYPE_INNER_BPTREE_NODE: i32 = L::NodeHeader_type_InnerBptreeNode;
const TYPE_HAS_REFS: i32 = L::NodeHeader_type_HasRefs;

/// `DataType` values (`Mixed::m_type` is the type + 1).
const TYPE_STRING: u32 = 2;

/// `FindRes`
const FIND_RES_NOT_FOUND: i64 = 0;
const FIND_RES_SINGLE: i64 = 1;
const FIND_RES_COLUMN: i64 = 2;

/// `null_key.value`
const NULL_KEY: i64 = -1;

const _: () = assert!(L::StringIndex_SIZE == core::mem::size_of::<StringIndex>());
const _: () = assert!(L::StringIndex_m_target_column == 8);
const _: () = assert!(L::StringIndex_m_root_array == 32 && L::StringIndex_m_array == 40);
const _: () = assert!(L::IndexArray_SIZE == L::Array_SIZE);
const _: () = assert!(L::InternalFindResult_SIZE == core::mem::size_of::<InternalFindResult>());

// ---------------------------------------------------------------------------
// Small ABI types
// ---------------------------------------------------------------------------

/// `realm::StringIndex`: `SearchIndex { vptr; ClusterColumn m_target_column;
/// Array* m_root_array; }` then `std::unique_ptr<IndexArray> m_array`.
#[repr(C)]
pub struct StringIndex {
    vptr: *const u8,
    col: ClusterColumn,
    root: *mut u8,
    arr: *mut u8,
}

/// `realm::InternalFindResult`
#[repr(C)]
pub(crate) struct InternalFindResult {
    payload: i64,
    start_ndx: usize,
    end_ndx: usize,
}

/// `IntegerColumnIterator`: `{const IntegerColumn* m_tree; size_t m_pos;}`,
/// passed and returned in two registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ColIter {
    tree: *const u8,
    pos: usize,
}

/// `StringIndex::NodeChange` (24 bytes, returned through a hidden pointer).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NodeChange {
    ref1: usize,
    ref2: usize,
    ty: i32,
}
const CHANGE_NONE: i32 = 0;
const CHANGE_INSERT_BEFORE: i32 = 1;
const CHANGE_INSERT_AFTER: i32 = 2;
const CHANGE_SPLIT: i32 = 3;

impl NodeChange {
    fn new(ty: i32, ref1: usize, ref2: usize) -> Self {
        NodeChange { ref1, ref2, ty }
    }
    fn none() -> Self {
        NodeChange { ref1: 0, ref2: 0, ty: CHANGE_NONE }
    }
}

#[inline]
unsafe fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.add(off) as *mut T
}

/// Function pointer in the vtable of `obj` at byte offset `off`.
#[inline]
unsafe fn vfn(obj: *const u8, off: usize) -> *const u8 {
    let vt = *(obj as *const *const u8);
    *(vt.add(off) as *const *const u8)
}

/// `delete p` through the virtual deleting destructor.
#[inline]
unsafe fn delete_virtual(p: *mut u8) {
    let f: unsafe extern "C" fn(*mut u8) = core::mem::transmute(vfn(p, 8));
    f(p)
}

// ---------------------------------------------------------------------------
// StringData / Mixed helpers (inline C++)
// ---------------------------------------------------------------------------

const NULL_SD: StringData = StringData { data: core::ptr::null(), size: 0 };

#[inline]
fn sd_is_null(s: StringData) -> bool {
    s.data.is_null()
}

#[inline]
unsafe fn sd_bytes<'a>(s: StringData) -> &'a [u8] {
    if s.size == 0 {
        &[]
    } else {
        core::slice::from_raw_parts(s.data, s.size)
    }
}

/// `operator==(const StringData&, const StringData&)`
#[inline]
unsafe fn sd_eq(a: StringData, b: StringData) -> bool {
    a.size == b.size && sd_is_null(a) == sd_is_null(b) && sd_bytes(a) == sd_bytes(b)
}

/// `operator<(const StringData&, const StringData&)`
#[inline]
unsafe fn sd_lt(a: StringData, b: StringData) -> bool {
    if sd_is_null(a) || sd_is_null(b) {
        return !sd_is_null(a) < !sd_is_null(b);
    }
    let n = a.size.min(b.size);
    let cmp = sd_bytes(a)[..n].cmp(&sd_bytes(b)[..n]);
    if cmp == core::cmp::Ordering::Equal && a.size < b.size {
        return true;
    }
    cmp == core::cmp::Ordering::Less
}

/// `StringData(const util::Optional<std::string>&)`
#[inline]
unsafe fn sd_from_opt(opt: *const u8) -> StringData {
    if *opt.add(L::OptionalStdString_engaged) != 0 {
        sd_from_string(opt)
    } else {
        NULL_SD
    }
}

/// `StringData(const std::string&)`
#[inline]
unsafe fn sd_from_string(s: *const u8) -> StringData {
    StringData { data: *fld::<*const u8>(s, L::StdString_ptr), size: *fld::<usize>(s, L::StdString_len) }
}

#[inline]
fn mixed_null() -> Mixed {
    Mixed { m_type: 0, _pad: 0, w: [0; 2] }
}

/// `Mixed(StringData)`
#[inline]
fn mixed_from_sd(v: StringData) -> Mixed {
    if v.data.is_null() {
        mixed_null()
    } else {
        Mixed { m_type: TYPE_STRING + 1, _pad: 0, w: [v.data as u64, v.size as u64] }
    }
}

#[inline]
fn mixed_is_null(m: &Mixed) -> bool {
    m.m_type == 0
}

#[inline]
fn mixed_is_string(m: &Mixed) -> bool {
    m.m_type == TYPE_STRING + 1
}

/// `Mixed::get_string()` / `get<StringData>()`: a null Mixed gives a null
/// `StringData`.
#[inline]
fn mixed_get_string(m: &Mixed) -> StringData {
    if mixed_is_null(m) {
        NULL_SD
    } else {
        StringData { data: m.w[0] as *const u8, size: m.w[1] as usize }
    }
}

/// `Mixed::compare`
#[inline]
unsafe fn mixed_compare(a: &Mixed, b: &Mixed) -> i32 {
    crate::mixed::compare(a, b)
}

/// `operator==(const Mixed&, const Mixed&)` → `compare(b) == 0`
#[inline]
unsafe fn mixed_eq(a: &Mixed, b: &Mixed) -> bool {
    mixed_compare(a, b) == 0
}

/// `Mixed::get_index_data(buffer)`
#[inline]
unsafe fn index_data(m: &Mixed, buffer: &mut [u8; 16]) -> StringData {
    crate::mixed::get_index_data(m, buffer)
}

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

/// `StringIndex::create_key(StringData)`: the first up-to-4 bytes, the first
/// byte most significant.
#[inline]
unsafe fn create_key(s: StringData) -> i32 {
    let b = |i: usize| *s.data.add(i) as u32;
    let k: u32 = match s.size {
        0 => 0,
        1 => b(0) << 24,
        2 => (b(0) << 24) | (b(1) << 16),
        3 => (b(0) << 24) | (b(1) << 16) | (b(2) << 8),
        _ => (b(0) << 24) | (b(1) << 16) | (b(2) << 8) | b(3),
    };
    k as i32
}

/// `StringIndex::create_key(StringData, size_t offset)`: non-null values are
/// keyed as if an 'X' followed them; null gives 0.
#[inline]
unsafe fn create_key_at(s: StringData, offset: usize) -> i32 {
    if sd_is_null(s) {
        return 0;
    }
    if offset > s.size {
        return 0;
    }
    let tail = s.size - offset;
    if tail <= 3 {
        let mut buf = [0u8; 4];
        buf[tail] = b'X';
        core::ptr::copy_nonoverlapping(s.data.add(offset), buf.as_mut_ptr(), tail);
        return create_key(StringData { data: buf.as_ptr(), size: tail + 1 });
    }
    create_key(StringData { data: s.data.add(offset), size: tail })
}

/// `reconstruct_string(offset, key, new_string)`: the prefix of `new_string`
/// the index has matched so far, through the last key.
#[inline]
fn reconstruct_string(offset: usize, key: i32, new_string: StringData) -> StringData {
    if key == 0 {
        return NULL_SD;
    }
    // The key's bytes in memory order (little-endian: least significant first).
    let k = key.to_ne_bytes();
    let rest_len = if k[0] == b'X' {
        3
    } else if k[1] == b'X' {
        2
    } else if k[2] == b'X' {
        1
    } else if k[3] == b'X' {
        0
    } else {
        4
    };
    StringData { data: new_string.data, size: offset + rest_len }
}

// ---------------------------------------------------------------------------
// Node headers and direct access (array_direct.hpp, node_header.hpp)
// ---------------------------------------------------------------------------

const HEADER_SIZE: usize = 8;

#[inline]
unsafe fn data_from_header(h: *const u8) -> *const u8 {
    h.add(HEADER_SIZE)
}
#[inline]
unsafe fn header_from_data(d: *const u8) -> *const u8 {
    d.sub(HEADER_SIZE)
}
#[inline]
unsafe fn width_from_header(h: *const u8) -> usize {
    (1usize << (*h.add(4) & 0x07)) >> 1
}
#[inline]
unsafe fn size_from_header(h: *const u8) -> usize {
    crate::abi::array::get_size_from_header(h)
}
#[inline]
unsafe fn is_inner_from_header(h: *const u8) -> bool {
    *h.add(4) & 0x80 != 0
}
#[inline]
unsafe fn context_flag_from_header(h: *const u8) -> bool {
    *h.add(4) & 0x20 != 0
}

/// `get_direct(data, width, ndx)`
#[inline]
unsafe fn get_direct(data: *const u8, width: usize, ndx: usize) -> i64 {
    crate::array::get_direct_w(data, width, ndx)
}

/// `get_direct<32>(data, ndx)`
#[inline]
unsafe fn get_direct32(data: *const u8, ndx: usize) -> i64 {
    (data.add(ndx * 4) as *const i32).read_unaligned() as i64
}

/// `lower_bound<32>(data, size, value)` / `upper_bound<32>`: the C++ unrolls
/// the same probe step three times.
#[inline]
unsafe fn bound32(data: *const u8, mut size: usize, value: i64, upper: bool) -> usize {
    let mut low = 0usize;
    while size > 0 {
        let half = size / 2;
        let other_half = size - half;
        let probe = low + half;
        let other_low = low + other_half;
        let v = get_direct32(data, probe);
        size = half;
        let up = if upper { value >= v } else { v < value };
        low = if up { other_low } else { low };
    }
    low
}

// ---------------------------------------------------------------------------
// Array accessors
// ---------------------------------------------------------------------------

/// `Array a(alloc);` on the Rust stack.
macro_rules! local_array {
    ($name:ident, $alloc:expr) => {
        let mut $name = crate::abi::array::stack_array($alloc);
        let $name = $name.ptr();
    };
}
pub(crate) use local_array;

#[inline]
unsafe fn alloc_of(a: ArrayPtr) -> *const u8 {
    a.alloc_ptr()
}

/// `get_child(parent, child_ref_ndx, child)`
#[inline]
unsafe fn get_child(parent: ArrayPtr, child_ref_ndx: usize, child: ArrayPtr) {
    let child_ref = parent.get_as_ref(child_ref_ndx);
    child.init_from_ref(child_ref);
    child.set_parent(parent.as_array_parent(), child_ref_ndx);
}

/// `Array::back()`
#[inline]
unsafe fn array_back(a: ArrayPtr) -> i64 {
    a.get(a.size() - 1)
}

/// `Array::clear()` → `truncate(0)`
#[inline]
unsafe fn array_clear(a: ArrayPtr) {
    a.truncate(0);
}

/// `Array::ensure_minimum_width(value)`
#[inline]
unsafe fn ensure_minimum_width(a: ArrayPtr, value: i64) {
    crate::array::ensure_minimum_width(a.0, value);
}

extern "C-unwind" {
    #[link_name = "_ZN5realm5Array8set_typeENS_10NodeHeader4TypeE"]
    fn array_set_type(this: *mut u8, ty: i32);
}

#[inline]
unsafe fn array_is_inner(a: ArrayPtr) -> bool {
    *fld::<bool>(a.0, L::Array_m_is_inner_bptree_node)
}

// ---------------------------------------------------------------------------
// IntegerColumn (BPlusTree<int64_t>) locals
// ---------------------------------------------------------------------------

/// `IntegerColumn name(alloc, ref);` — built in place; `$name` is the
/// `BTree` handle, destroyed (`~BPlusTree<int64_t>`) at scope end.
macro_rules! int_col {
    ($name:ident, $alloc:expr, $ref:expr) => {
        let mut buf = core::mem::MaybeUninit::uninit();
        let $name = crate::array_backlink::BTree::construct(&mut buf, $alloc);
        let r: usize = $ref;
        if r != 0 {
            $name.init_from_ref(r);
        }
    };
}
pub(crate) use int_col;

/// `IntegerColumnIterator::operator*` → `m_tree->get(m_pos)`
#[inline]
unsafe fn col_at(c: &BTree, pos: usize) -> i64 {
    c.get_inline(pos)
}

// ---------------------------------------------------------------------------
// StringIndex accessors
// ---------------------------------------------------------------------------

#[inline]
unsafe fn si_array(si: *const StringIndex) -> ArrayPtr {
    ArrayPtr((*si).arr)
}

#[inline]
unsafe fn si_alloc(si: *const StringIndex) -> *const u8 {
    alloc_of(si_array(si))
}

/// `SearchIndex::get_ref()` → `m_root_array->get_ref()`
#[inline]
unsafe fn si_get_ref(si: *const StringIndex) -> usize {
    ArrayPtr((*si).root).r#ref()
}

/// `SearchIndex::destroy()` → `m_root_array->destroy_deep()`
#[inline]
unsafe fn si_destroy(si: *const StringIndex) {
    ArrayPtr((*si).root).destroy_deep();
}

/// `IndexArray(Allocator&)` placed at `p`.
#[inline]
unsafe fn construct_index_array(p: *mut u8, alloc: *const u8) {
    let vt = rtti::INDEX_ARRAY_VTABLE.as_ptr().cast::<u8>();
    crate::abi::array::construct_array_at(p, vt.add(L::Array_VT_NODE), vt.add(L::Array_VT_PARENT), alloc);
}

/// A `StringIndex` local (or temporary); `~StringIndex` deletes its
/// `IndexArray` on scope exit and on unwind. It holds no pointers into
/// itself, so it may move.
pub(crate) struct LocalIndex(StringIndex);

impl LocalIndex {
    /// `StringIndex(const ClusterColumn&, std::unique_ptr<IndexArray> root)`
    unsafe fn from_root(col: ClusterColumn, root: *mut u8) -> Self {
        LocalIndex(StringIndex { vptr: rtti::string_index_vptr(), col, root, arr: root })
    }

    /// `StringIndex(const ClusterColumn&, Allocator&)` → `create_node(alloc, true)`
    pub(crate) unsafe fn new_leaf(col: &ClusterColumn, alloc: *const u8) -> Self {
        let root = create_node_raw(alloc, true);
        Self::from_root(*col, root)
    }

    /// `StringIndex(inner_node_tag, Allocator&)`
    unsafe fn new_inner(alloc: *const u8) -> Self {
        let col = ClusterColumn::new(core::ptr::null(), L::ColKey_null_value, false);
        let root = create_node_raw(alloc, false);
        Self::from_root(col, root)
    }

    /// `StringIndex(ref_type, ArrayParent*, size_t ndx_in_parent, const
    /// ClusterColumn&, Allocator&)`
    pub(crate) unsafe fn attach(r: usize, parent: *mut u8, ndx_in_parent: usize, col: &ClusterColumn, alloc: *const u8) -> Self {
        // std::make_unique<IndexArray>(alloc)
        let root = operator_new(L::IndexArray_SIZE);
        construct_index_array(root, alloc);
        let si = Self::from_root(*col, root);
        let a = ArrayPtr(root);
        a.init_from_ref(r);
        a.set_parent(parent, ndx_in_parent);
        si
    }

    #[inline]
    fn ptr(&mut self) -> *mut StringIndex {
        &mut self.0
    }
}

impl Drop for LocalIndex {
    fn drop(&mut self) {
        if !self.0.arr.is_null() {
            unsafe { delete_virtual(self.0.arr) }
        }
    }
}

/// `IndexArray*` as the `ArrayParent*` the C++ passes (`m_array.get()`).
#[inline]
unsafe fn as_parent(a: ArrayPtr) -> *mut u8 {
    a.as_array_parent()
}

// ---------------------------------------------------------------------------
// create_node
// ---------------------------------------------------------------------------

/// The body of `StringIndex::create_node(alloc, is_leaf)`, returning the
/// `IndexArray*` the `unique_ptr` owns.
unsafe fn create_node_raw(alloc: *const u8, is_leaf: bool) -> *mut u8 {
    let ty = if is_leaf { TYPE_HAS_REFS } else { TYPE_INNER_BPTREE_NODE };
    // std::unique_ptr<IndexArray> top(new IndexArray(alloc));
    let p = operator_new(L::IndexArray_SIZE);
    construct_index_array(p, alloc);
    struct Owned(*mut u8);
    impl Drop for Owned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { delete_virtual(self.0) }
            }
        }
    }
    let mut top = Owned(p);
    let a = ArrayPtr(p);
    a.create(ty, false);
    // Mark that this is part of index (as opposed to columns under leaves)
    a.set_context_flag(true);

    // Add subcolumns for leaves
    local_array!(values, alloc);
    values.create(TYPE_NORMAL, false);
    ensure_minimum_width(values, 0x7FFF_FFFF); // 31 bits plus a sign bit
    a.add(values.r#ref() as i64); // first entry in refs points to offsets

    let p = top.0;
    top.0 = null_mut();
    p
}

/// `static std::unique_ptr<IndexArray> StringIndex::create_node(Allocator&, bool is_leaf)`
#[export_name = "_ZN5realm11StringIndex11create_nodeERNS_9AllocatorEb"]
pub unsafe extern "C-unwind" fn create_node(ret: *mut *mut u8, alloc: *const u8, is_leaf: i32) -> *mut *mut u8 {
    *ret = create_node_raw(alloc, is_leaf as u8 != 0);
    ret
}

// ---------------------------------------------------------------------------
// Small members
// ---------------------------------------------------------------------------

/// `StringIndex::key_type StringIndex::get_last_key() const`
#[export_name = "_ZNK5realm11StringIndex12get_last_keyEv"]
pub unsafe extern "C-unwind" fn get_last_key(this: *const StringIndex) -> i32 {
    let a = si_array(this);
    local_array!(offsets, alloc_of(a));
    get_child(a, 0, offsets);
    array_back(offsets) as i32
}

/// `bool StringIndex::is_empty() const`
#[export_name = "_ZNK5realm11StringIndex8is_emptyEv"]
pub unsafe extern "C" fn is_empty(this: *const StringIndex) -> bool {
    si_array(this).size() == 1 // first entry in refs points to offsets
}

/// `Mixed StringIndex::get(ObjKey) const` → `m_target_column.get_value(key)`
#[export_name = "_ZNK5realm11StringIndex3getENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn get(ret: *mut Mixed, this: *const StringIndex, key: i64) -> *mut Mixed {
    column::get_value(ret, &(*this).col, key)
}

#[inline]
unsafe fn get_value_of(this: *const StringIndex, key: i64) -> Mixed {
    let mut m = mixed_null();
    get(&mut m, this, key);
    m
}

/// `void StringIndex::verify() const` — empty without REALM_DEBUG.
#[export_name = "_ZNK5realm11StringIndex6verifyEv"]
pub extern "C" fn verify(_this: *const StringIndex) {}

/// `void StringIndex::clear()`
#[export_name = "_ZN5realm11StringIndex5clearEv"]
pub unsafe extern "C-unwind" fn clear(this: *mut StringIndex) {
    let a = si_array(this);
    local_array!(values, alloc_of(a));
    get_child(a, 0, values);

    array_clear(values);
    ensure_minimum_width(values, 0x7FFF_FFFF); // 31 bits plus a sign bit

    let size = 1;
    a.truncate_and_destroy_children(size); // Don't touch `values` array

    array_set_type(a.0, TYPE_HAS_REFS);
}

/// `bool StringIndex::has_duplicate_values() const noexcept`
#[export_name = "_ZNK5realm11StringIndex20has_duplicate_valuesEv"]
pub unsafe extern "C" fn has_duplicate_values(this: *const StringIndex) -> bool {
    find::has_duplicate_values(si_array(this), &(*this).col)
}

#[inline]
unsafe fn translate_ref(alloc: *const u8, r: usize) -> *const u8 {
    translate(alloc, r)
}
