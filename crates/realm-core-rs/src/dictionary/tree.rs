//! The inline `BPlusTree<StringData>` / `BPlusTree<Int>` / `BPlusTreeMixed`
//! members `Dictionary` uses, on raw tree pointers.
//!
//! The header templates are expanded in dictionary.o; here each one is the
//! same sequence of out-of-line calls (`bptree_insert`, `bptree_access`,
//! `bptree_traverse`, the leaf array's own members) with a Rust callback in
//! place of the lambda. The callbacks have the `util::FunctionRef`
//! trampoline signature `cb(obj, node, n)`.

use super::{rd, wr, vfn};
use crate::abi::array::{translate, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::array_string_short::StringData;
use crate::bplustree::FRef;
use crate::cxx::operator_new;

pub(crate) const LEAF: usize = L::BPlusTreeMixed_m_leaf_cache;
pub(crate) const LEAF_ARRAY: usize = L::BPlusTreeMixed_LeafNode_ARRAY_BASE;
const _: () = assert!(L::BPlusTreeInt_m_leaf_cache == LEAF && L::BPlusTreeInt_LeafNode_ARRAY_BASE == LEAF_ARRAY);
const _: () = assert!(L::BPlusTreeString_LeafNode_ARRAY_BASE == LEAF_ARRAY);
const _: () = assert!(L::BPlusTreeBase_m_root == 8 && L::BPlusTreeBase_m_alloc == 16);
const _: () = assert!(L::BPlusTreeBase_m_parent == 24 && L::BPlusTreeBase_m_ndx_in_parent == 32);
const _: () = assert!(L::BPlusTreeBase_m_size == 40 && L::BPlusTreeBase_m_cached_leaf_begin == 48);
const _: () = assert!(L::BPlusTreeBase_m_cached_leaf_end == 56 && L::BPlusTreeNode_m_tree == 8);
const _: () = assert!(L::Array_ARRAYPARENT_BASE == 0x38);

/// `IteratorControl`
pub(crate) const ADVANCE: u32 = 0;
pub(crate) const STOP: u32 = 1;

extern "C" {
    fn realm_rs_dict_vt_bpt_string() -> *const u8;
    fn realm_rs_dict_vt_bpt_string_leaf() -> *const u8;
    fn realm_rs_dict_vt_bpt_int() -> *const u8;
    fn realm_rs_dict_vt_bpt_int_leaf() -> *const u8;
    fn realm_rs_dict_vt_bpt_mixed() -> *const u8;
    fn realm_rs_dict_vt_bpt_mixed_leaf() -> *const u8;
    fn realm_rs_dict_vt_bptree_mixed() -> *const u8;
}

// ---------------------------------------------------------------------------
// Construction (the inline `BPlusTree<T>(Allocator&)` constructors)
// ---------------------------------------------------------------------------

/// `BPlusTreeBase(alloc)` and `BPlusTreeLeaf(tree)`: the fields every tree
/// constructor writes before its leaf array.
unsafe fn base_init(p: *mut u8, tree_vt: *const u8, alloc: *const u8) {
    wr::<*const u8>(p, 0, tree_vt.add(0x10));
    wr::<usize>(p, L::BPlusTreeBase_m_root, 0);
    wr::<*const u8>(p, L::BPlusTreeBase_m_alloc, alloc);
    wr::<usize>(p, L::BPlusTreeBase_m_parent, 0);
    wr::<usize>(p, L::BPlusTreeBase_m_ndx_in_parent, 0);
    wr::<usize>(p, L::BPlusTreeBase_m_size, 0);
    wr::<usize>(p, L::BPlusTreeBase_m_cached_leaf_begin, usize::MAX);
    wr::<usize>(p, L::BPlusTreeBase_m_cached_leaf_end, usize::MAX);
    let leaf_base = (&raw const crate::bplustree::rtti::LEAF_VTABLE).cast::<u8>();
    wr::<*const u8>(p, LEAF, leaf_base.add(0x10));
    wr::<*mut u8>(p, LEAF + L::BPlusTreeNode_m_tree, p);
}

/// `new BPlusTree<StringData>(alloc)`
pub(crate) unsafe fn new_string(alloc: *const u8) -> *mut u8 {
    let p = operator_new(L::BPlusTreeString_SIZE);
    base_init(p, realm_rs_dict_vt_bpt_string(), alloc);
    crate::array_string::ctor_c1(p.add(LEAF + LEAF_ARRAY), alloc);
    let lv = realm_rs_dict_vt_bpt_string_leaf();
    wr::<*const u8>(p, LEAF, lv.add(0x10));
    wr::<*const u8>(p, LEAF + LEAF_ARRAY, lv.add(0xa0));
    p
}

/// `new BPlusTree<Int>(alloc)`: the leaf is an `ArrayInteger`, whose
/// constructor is inline (`Array(alloc)` and `m_is_inner_bptree_node = false`).
pub(crate) unsafe fn new_int(alloc: *const u8) -> *mut u8 {
    let p = operator_new(L::BPlusTreeInt_SIZE);
    let lv = realm_rs_dict_vt_bpt_int_leaf();
    base_init(p, realm_rs_dict_vt_bpt_int(), alloc);
    let a = p.add(LEAF + LEAF_ARRAY);
    crate::abi::array::construct_array_at(
        a,
        lv.add(L::BPlusTreeInt_LeafNode_VT_ARRAY),
        lv.add(L::BPlusTreeInt_LeafNode_VT_PARENT),
        alloc,
    );
    wr::<*const u8>(p, LEAF, lv.add(L::BPlusTreeInt_LeafNode_VT_NODE));
    wr::<*const u8>(p, LEAF + L::BPlusTreeInt_LeafNode_PAYLOAD_BASE, lv.add(L::BPlusTreeInt_LeafNode_VT_PAYLOAD));
    p
}

/// `new BPlusTreeMixed(alloc)`: `BPlusTree<Mixed>(alloc)`, then the derived
/// class's vptr.
pub(crate) unsafe fn new_mixed(alloc: *const u8) -> *mut u8 {
    let p = operator_new(L::BPlusTreeMixed_SIZE);
    construct_mixed(p, alloc);
    p
}

/// `BPlusTreeMixed(alloc)` constructed in place at `p`.
pub(crate) unsafe fn construct_mixed(p: *mut u8, alloc: *const u8) {
    base_init(p, realm_rs_dict_vt_bpt_mixed(), alloc);
    crate::array_mixed::ctor_complete(p.add(LEAF + LEAF_ARRAY), alloc);
    let lv = realm_rs_dict_vt_bpt_mixed_leaf();
    wr::<*const u8>(p, LEAF, lv.add(0x10));
    wr::<*const u8>(p, LEAF + LEAF_ARRAY, lv.add(0xa0));
    wr::<*const u8>(p, LEAF + LEAF_ARRAY + L::ArrayMixed_ARRAY_BASE, lv.add(0xe8));
    wr::<*const u8>(
        p,
        LEAF + LEAF_ARRAY + L::ArrayMixed_ARRAY_BASE + L::Array_ARRAYPARENT_BASE,
        lv.add(0x128),
    );
    wr::<*const u8>(p, 0, realm_rs_dict_vt_bptree_mixed().add(0x10));
}

/// `delete tree` (the virtual deleting destructor).
pub(crate) unsafe fn delete(tree: *mut u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(tree, 8));
    f(tree)
}

// ---------------------------------------------------------------------------
// BPlusTreeBase (inline members)
// ---------------------------------------------------------------------------

#[inline]
pub(crate) unsafe fn size(t: *const u8) -> usize {
    rd(t, L::BPlusTreeBase_m_size)
}
#[inline]
pub(crate) unsafe fn root(t: *const u8) -> *mut u8 {
    rd(t, L::BPlusTreeBase_m_root)
}

/// `BPlusTreeBase::set_parent(parent, ndx)`
pub(crate) unsafe fn set_parent(t: *mut u8, parent: *mut u8, ndx: usize) {
    wr(t, L::BPlusTreeBase_m_parent, parent);
    wr(t, L::BPlusTreeBase_m_ndx_in_parent, ndx);
    let r = root(t);
    if !r.is_null() {
        node_bp_set_parent(r, parent, ndx);
    }
}

unsafe fn node_bp_set_parent(node: *mut u8, parent: *mut u8, ndx: usize) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) =
        core::mem::transmute(vfn(node, L::BPlusTreeNode_bp_set_parent_VSLOT));
    f(node, parent, ndx)
}

/// `BPlusTreeBase::init_from_ref(ref)`
pub(crate) unsafe fn init_from_ref(t: *mut u8, r: usize) {
    let mut new_root: *mut u8 = core::ptr::null_mut();
    crate::bplustree::base_create_root_from_ref(&mut new_root, t, r);
    node_bp_set_parent(new_root, rd(t, L::BPlusTreeBase_m_parent), rd(t, L::BPlusTreeBase_m_ndx_in_parent));
    // m_root = std::move(new_root): the old root (if any survived) is deleted.
    let old = root(t);
    wr(t, L::BPlusTreeBase_m_root, new_root);
    if !old.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(old, 8));
        f(old);
    }
    wr::<usize>(t, L::BPlusTreeBase_m_cached_leaf_begin, usize::MAX);
    wr::<usize>(t, L::BPlusTreeBase_m_cached_leaf_end, usize::MAX);
    let f: unsafe extern "C-unwind" fn(*const u8) -> usize =
        core::mem::transmute(vfn(new_root, L::BPlusTreeNode_get_tree_size_VSLOT));
    wr(t, L::BPlusTreeBase_m_size, f(new_root));
}

/// `BPlusTreeBase::init_from_parent()`
pub(crate) unsafe fn init_from_parent(t: *mut u8) -> bool {
    let parent: *mut u8 = rd(t, L::BPlusTreeBase_m_parent);
    let f: unsafe extern "C-unwind" fn(*const u8, usize) -> usize =
        core::mem::transmute(vfn(parent, L::ArrayParent_get_child_ref_VSLOT));
    let r = f(parent, rd(t, L::BPlusTreeBase_m_ndx_in_parent));
    if r != 0 {
        init_from_ref(t, r);
        return true;
    }
    false
}

/// `BPlusTreeBase::create()`
#[inline]
pub(crate) unsafe fn create(t: *mut u8) {
    crate::bplustree::base_create(t)
}

/// The virtual `BPlusTreeBase::erase(n)`.
pub(crate) unsafe fn erase(t: *mut u8, n: usize) {
    let f: unsafe extern "C-unwind" fn(*mut u8, usize) = core::mem::transmute(vfn(t, L::BPlusTreeBase_erase_VSLOT));
    f(t, n)
}

/// `m_root->verify()`
pub(crate) unsafe fn verify(t: *const u8) {
    let r = root(t);
    let f: unsafe extern "C-unwind" fn(*const u8) = core::mem::transmute(vfn(r, L::BPlusTreeNode_verify_VSLOT));
    f(r)
}

/// `m_root->bptree_traverse(func)`
pub(crate) unsafe fn traverse(t: *const u8, obj: *mut u8, cb: *const u8) -> bool {
    let r = root(t);
    let f: unsafe extern "C-unwind" fn(*mut u8, FRef) -> bool =
        core::mem::transmute(vfn(r, L::BPlusTreeNode_bptree_traverse_VSLOT));
    f(r, FRef::new(obj, cb))
}

/// `m_root->bptree_access(n, func)`
unsafe fn access(t: *const u8, n: usize, obj: *mut u8, cb: *const u8) {
    let r = root(t);
    let f: unsafe extern "C-unwind" fn(*mut u8, usize, FRef) =
        core::mem::transmute(vfn(r, L::BPlusTreeNode_bptree_access_VSLOT));
    f(r, n, FRef::new(obj, cb))
}

/// `bptree_insert(n, func); m_size++;`
unsafe fn insert_with(t: *mut u8, n: usize, obj: *mut u8, cb: *const u8) {
    crate::bplustree::base_bptree_insert(t, n, FRef::new(obj, cb));
    wr(t, L::BPlusTreeBase_m_size, size(t) + 1);
}

#[inline]
unsafe fn in_cache(t: *const u8, n: usize) -> bool {
    let b: usize = rd(t, L::BPlusTreeBase_m_cached_leaf_begin);
    b <= n && n < rd::<usize>(t, L::BPlusTreeBase_m_cached_leaf_end)
}
#[inline]
unsafe fn cache_begin(t: *const u8) -> usize {
    rd(t, L::BPlusTreeBase_m_cached_leaf_begin)
}

// ---------------------------------------------------------------------------
// BPlusTree<StringData>
// ---------------------------------------------------------------------------

#[inline]
unsafe fn string_leaf(node: *mut u8) -> *mut u8 {
    node.add(LEAF_ARRAY)
}

/// `BPlusTree<StringData>::get(n)` — dictionary.o is the only linked member
/// that emits this comdat, so Rust must define it (collection.rs calls it).
#[export_name = "_ZNK5realm9BPlusTreeINS_10StringDataEE3getEm"]
pub unsafe extern "C-unwind" fn string_get(t: *const u8, n: usize) -> StringData {
    if in_cache(t, n) {
        crate::array_string::get(t.add(LEAF + LEAF_ARRAY), n - cache_begin(t))
    } else {
        string_get_uncached(t, n)
    }
}

/// `BPlusTree<StringData>::get_uncached(n)`
unsafe fn string_get_uncached(t: *const u8, n: usize) -> StringData {
    let mut v = StringData { data: core::ptr::null(), size: 0 };
    access(t, n, (&raw mut v).cast(), string_get_cb as *const u8);
    v
}
unsafe extern "C-unwind" fn string_get_cb(obj: *mut u8, node: *mut u8, ndx: usize) {
    *(obj as *mut StringData) = crate::array_string::get(string_leaf(node), ndx);
}

/// `BPlusTree<StringData>::insert(n, value)`
pub(crate) unsafe fn string_insert(t: *mut u8, n: usize, value: StringData) {
    let mut v = value;
    insert_with(t, n, (&raw mut v).cast(), string_insert_cb as *const u8);
}
unsafe extern "C-unwind" fn string_insert_cb(obj: *mut u8, node: *mut u8, ndx: usize) -> usize {
    let leaf = string_leaf(node);
    crate::array_string::insert(leaf, ndx, *(obj as *const StringData));
    crate::array_string::size(leaf)
}

/// `std::lower_bound` over `IteratorAdapter(keys)` for a string key: a binary
/// search on `get(i)` with `StringData::operator<`.
pub(crate) unsafe fn string_lower_bound(t: *const u8, value: StringData) -> usize {
    let mut first = 0usize;
    let mut len = size(t) as isize;
    while len > 0 {
        let half = len >> 1;
        let mid = first + half as usize;
        if string_less(string_get(t, mid), value) {
            first = mid + 1;
            len = len - half - 1;
        } else {
            len = half;
        }
    }
    first
}

/// `StringData operator<` (string_data.hpp): null sorts before everything,
/// then `memcmp` on the common prefix, then the shorter one first.
pub(crate) unsafe fn string_less(a: StringData, b: StringData) -> bool {
    if a.data.is_null() || b.data.is_null() {
        return (!a.data.is_null() as u8) < (!b.data.is_null() as u8);
    }
    let n = a.size.min(b.size);
    let cmp = if n == 0 { 0 } else { memcmp(a.data.cast(), b.data.cast(), n) };
    if cmp == 0 && a.size < b.size {
        return true;
    }
    cmp < 0
}

extern "C" {
    fn memcmp(a: *const core::ffi::c_void, b: *const core::ffi::c_void, n: usize) -> core::ffi::c_int;
}

// ---------------------------------------------------------------------------
// BPlusTree<Int>
// ---------------------------------------------------------------------------

/// `BPlusTree<Int>::get(n)`
pub(crate) unsafe fn int_get(t: *const u8, n: usize) -> i64 {
    if in_cache(t, n) {
        ArrayPtr(t.add(LEAF + LEAF_ARRAY) as *mut u8).get(n - cache_begin(t))
    } else {
        let mut v = 0i64;
        access(t, n, (&raw mut v).cast(), int_get_cb as *const u8);
        v
    }
}
unsafe extern "C-unwind" fn int_get_cb(obj: *mut u8, node: *mut u8, ndx: usize) {
    *(obj as *mut i64) = ArrayPtr(node.add(LEAF_ARRAY)).get(ndx);
}

/// `BPlusTree<Int>::insert(n, value)`
pub(crate) unsafe fn int_insert(t: *mut u8, n: usize, value: i64) {
    let mut v = value;
    insert_with(t, n, (&raw mut v).cast(), int_insert_cb as *const u8);
}
unsafe extern "C-unwind" fn int_insert_cb(obj: *mut u8, node: *mut u8, ndx: usize) -> usize {
    let a = ArrayPtr(node.add(LEAF_ARRAY));
    a.insert(ndx, *(obj as *const i64));
    a.size()
}

/// `std::lower_bound` over `IteratorAdapter(keys)` for an integer key.
pub(crate) unsafe fn int_lower_bound(t: *const u8, value: i64) -> usize {
    let mut first = 0usize;
    let mut len = size(t) as isize;
    while len > 0 {
        let half = len >> 1;
        let mid = first + half as usize;
        if int_get(t, mid) < value {
            first = mid + 1;
            len = len - half - 1;
        } else {
            len = half;
        }
    }
    first
}

// ---------------------------------------------------------------------------
// BPlusTreeMixed
// ---------------------------------------------------------------------------

#[inline]
pub(crate) unsafe fn mixed_leaf(node: *mut u8) -> *mut u8 {
    node.add(LEAF_ARRAY)
}
/// `ArrayMixed::size()`
#[inline]
pub(crate) unsafe fn mixed_leaf_size(leaf: *const u8) -> usize {
    ArrayPtr(leaf.add(L::ArrayMixed_m_composite) as *mut u8).size()
}
#[inline]
pub(crate) unsafe fn mixed_leaf_get(leaf: *const u8, i: usize) -> Mixed {
    let mut m = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
    crate::array_mixed::get(&mut m, leaf, i);
    m
}

/// `BPlusTree<Mixed>::get(n)`
pub(crate) unsafe fn mixed_get(t: *const u8, n: usize) -> Mixed {
    if in_cache(t, n) {
        mixed_leaf_get(t.add(LEAF + LEAF_ARRAY), n - cache_begin(t))
    } else {
        let mut v = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
        access(t, n, (&raw mut v).cast(), mixed_get_cb as *const u8);
        v
    }
}
unsafe extern "C-unwind" fn mixed_get_cb(obj: *mut u8, node: *mut u8, ndx: usize) {
    *(obj as *mut Mixed) = mixed_leaf_get(mixed_leaf(node), ndx);
}

/// `BPlusTree<Mixed>::insert(n, value)`
pub(crate) unsafe fn mixed_insert(t: *mut u8, n: usize, value: Mixed) {
    let mut v = value;
    insert_with(t, n, (&raw mut v).cast(), mixed_insert_cb as *const u8);
}
unsafe extern "C-unwind" fn mixed_insert_cb(obj: *mut u8, node: *mut u8, ndx: usize) -> usize {
    let leaf = mixed_leaf(node);
    crate::array_mixed::insert(leaf, ndx, *(obj as *const Mixed));
    mixed_leaf_size(leaf)
}

/// `BPlusTree<Mixed>::set(n, value)`
pub(crate) unsafe fn mixed_set(t: *mut u8, n: usize, value: Mixed) {
    let mut v = value;
    access(t, n, (&raw mut v).cast(), mixed_set_cb as *const u8);
}
unsafe extern "C-unwind" fn mixed_set_cb(obj: *mut u8, node: *mut u8, ndx: usize) {
    crate::array_mixed::set(mixed_leaf(node), ndx, *(obj as *const Mixed));
}

/// `BPlusTree<Mixed>::find_first(value)`
pub(crate) unsafe fn mixed_find_first(t: *const u8, value: Mixed) -> usize {
    #[repr(C)]
    struct Cap {
        result: usize,
        value: Mixed,
    }
    unsafe extern "C-unwind" fn cb(obj: *mut u8, node: *mut u8, offset: usize) -> u32 {
        let c = &mut *(obj as *mut Cap);
        let leaf = mixed_leaf(node);
        let sz = mixed_leaf_size(leaf);
        let i = crate::array_mixed::find_first(leaf, c.value, 0, sz);
        if i < sz {
            c.result = i + offset;
            return STOP;
        }
        ADVANCE
    }
    let mut c = Cap { result: usize::MAX, value };
    traverse(t, (&raw mut c).cast(), cb as *const u8);
    c.result
}

/// `BPlusTreeMixed::find_key(key)`
pub(crate) unsafe fn mixed_find_key(t: *const u8, key: i64) -> usize {
    #[repr(C)]
    struct Cap {
        ret: usize,
        key: i64,
    }
    unsafe extern "C-unwind" fn cb(obj: *mut u8, node: *mut u8, offset: usize) -> u32 {
        let c = &mut *(obj as *mut Cap);
        let pos = crate::array_mixed::find_key(mixed_leaf(node), c.key);
        if pos != usize::MAX {
            c.ret = pos + offset;
            return STOP;
        }
        ADVANCE
    }
    let mut c = Cap { ret: usize::MAX, key };
    traverse(t, (&raw mut c).cast(), cb as *const u8);
    c.ret
}

/// `BPlusTreeMixed::get_key(ndx)`
pub(crate) unsafe fn mixed_get_key(t: *const u8, ndx: usize) -> i64 {
    unsafe extern "C-unwind" fn cb(obj: *mut u8, node: *mut u8, ndx: usize) {
        *(obj as *mut i64) = crate::array_mixed::get_key(mixed_leaf(node), ndx);
    }
    let mut ret = 0i64;
    access(t, ndx, (&raw mut ret).cast(), cb as *const u8);
    ret
}

/// `BPlusTreeMixed::ensure_keys()`
pub(crate) unsafe fn mixed_ensure_keys(t: *mut u8) {
    unsafe extern "C-unwind" fn cb(_obj: *mut u8, node: *mut u8, _offset: usize) -> u32 {
        if crate::array_mixed::ensure_keys(mixed_leaf(node)) {
            STOP
        } else {
            ADVANCE
        }
    }
    traverse(t, core::ptr::null_mut(), cb as *const u8);
}

/// A leaf callback over every value of a `BPlusTree<Mixed>`:
/// `f(state, value, index)`.
pub(crate) unsafe fn mixed_for_each<S>(t: *const u8, state: &mut S, f: unsafe fn(&mut S, Mixed, usize)) {
    #[repr(C)]
    struct Cap<S> {
        state: *mut S,
        f: unsafe fn(&mut S, Mixed, usize),
    }
    unsafe extern "C-unwind" fn cb<S>(obj: *mut u8, node: *mut u8, offset: usize) -> u32 {
        let c = &mut *(obj as *mut Cap<S>);
        let leaf = mixed_leaf(node);
        let e = mixed_leaf_size(leaf);
        for i in 0..e {
            let v = mixed_leaf_get(leaf, i);
            (c.f)(&mut *c.state, v, i + offset);
        }
        ADVANCE
    }
    let mut c = Cap { state: state as *mut S, f };
    traverse(t, (&raw mut c).cast(), cb::<S> as *const u8);
}

/// `translate(ref)` + `Array::init_from_mem` for a stack/heap `Array`.
pub(crate) unsafe fn array_init_from_ref(a: ArrayPtr, r: usize) {
    let addr = translate(a.alloc_ptr(), r);
    a.init_from_mem(MemRef { addr, r#ref: r });
}
