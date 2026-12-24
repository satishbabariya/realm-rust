//! Port of `upstream/src/realm/bplustree.cpp`.
//!
//! A B+-tree of `REALM_MAX_BPNODE_SIZE` (1000) element leaves. Leaves are the
//! typed `BPlusTree<T>::LeafNode`s defined inline in bplustree.hpp; this unit
//! owns the type-independent machinery:
//!
//! - `BPlusTreeInner`, the interior node (defined only in this .cpp). Its Array
//!   holds `[rot, child refs..., tree_size << 1 | 1]`. `rot` is either
//!   `elems_per_child << 1 | 1` (compact form: every child but the last is full)
//!   or the ref of an `ArrayUnsigned` of cumulative child offsets (general form,
//!   one entry per child except the last).
//! - `BPlusTreeBase` insert/erase at the root, root replacement and splitting.
//! - `BPlusTreeLeaf`'s split-on-insert, and `BPlusTree<int64_t>::split_root`.
//! - The vtables and typeinfo of `BPlusTreeNode`, `BPlusTreeLeaf`,
//!   `BPlusTreeBase`, `BPlusTreeInner` and `ArrayUnsigned`, which only this
//!   object emitted.
//!
//! Every format decision is mirrored from the C++, including the compact-form
//! arithmetic, when offsets are materialised (`ensure_offsets`), the split
//! points, and when siblings are merged on erase (combined size < 750).
//!
//! C++ objects on the stack or heap are built in Rust memory with the layout the
//! oracle's own constructor writes (`BPlusTreeInner(BPlusTreeBase*)`, read off
//! its disassembly; layout asserted against the probe below). `std::unique_ptr`
//! locals become `UPtr`, which deletes through the virtual D0 on drop, so a C++
//! exception unwinding through these frames frees what the C++ would.

use crate::cxx::operator_new;
use core::mem::MaybeUninit;

use crate::abi::array::{construct_array_at, destroy_deep_ref, destroy_ref, translate, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array_unsigned as au;

const NPOS: usize = usize::MAX;
const REALM_MAX_BPNODE_SIZE: usize = 1000;
const TYPE_INNER_BPTREE_NODE: i32 = 1;

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

// BPlusTreeNode: { vptr, BPlusTreeBase* m_tree }
const NODE_M_TREE: usize = L::BPlusTreeNode_m_tree;
const NODE_SIZE: usize = 16;

// BPlusTreeInner : BPlusTreeNode, private Array { ArrayUnsigned m_offsets; size_t m_my_offset; }
// (class is local to bplustree.cpp, so these are read off its constructor and
// its D0's `operator delete(p, 0xc8)`).
const IN_ARRAY: usize = NODE_SIZE;
const IN_PARENT: usize = IN_ARRAY + L::Array_ARRAYPARENT_BASE;
const IN_OFFSETS: usize = IN_ARRAY + L::Array_SIZE;
const IN_MY_OFFSET: usize = IN_OFFSETS + L::ArrayUnsigned_SIZE;
const IN_SIZE: usize = IN_MY_OFFSET + 8;
const _: () = assert!(IN_ARRAY == 0x10 && IN_PARENT == 0x48 && IN_OFFSETS == 0x80 && IN_MY_OFFSET == 0xc0 && IN_SIZE == 0xc8);

// BPlusTreeBase fields
const B_ROOT: usize = L::BPlusTreeBase_m_root;
const B_ALLOC: usize = L::BPlusTreeBase_m_alloc;
const B_PARENT: usize = L::BPlusTreeBase_m_parent;
const B_NDX: usize = L::BPlusTreeBase_m_ndx_in_parent;
const B_BEGIN: usize = L::BPlusTreeBase_m_cached_leaf_begin;
const B_END: usize = L::BPlusTreeBase_m_cached_leaf_end;
const BASE_SIZE: usize = 0x40;
const _: () = assert!(B_END + 8 == BASE_SIZE);

// BPlusTreeNode virtual slots (byte offsets from the vptr).
const V_D0: usize = 0x08;
const V_IS_LEAF: usize = 0x10;
const V_IS_COMPACT: usize = 0x18;
const V_GET_REF: usize = 0x20;
const V_INIT_FROM_REF: usize = 0x28;
const V_BP_SET_PARENT: usize = 0x30;
const V_UPDATE_PARENT: usize = 0x38;
const V_GET_NODE_SIZE: usize = 0x40;
const V_GET_TREE_SIZE: usize = 0x48;
const V_BPTREE_INSERT: usize = 0x50;
const V_BPTREE_ACCESS: usize = 0x58;
const V_BPTREE_ERASE: usize = 0x60;
const V_BPTREE_TRAVERSE: usize = 0x68;
const V_MOVE: usize = 0x70;
const _: () = assert!(
    V_GET_REF == L::BPlusTreeNode_get_ref_VSLOT
        && V_BP_SET_PARENT == L::BPlusTreeNode_bp_set_parent_VSLOT
        && V_GET_NODE_SIZE == L::BPlusTreeNode_get_node_size_VSLOT
        && V_BPTREE_ACCESS == L::BPlusTreeNode_bptree_access_VSLOT
        && V_BPTREE_TRAVERSE == L::BPlusTreeNode_bptree_traverse_VSLOT
);

// BPlusTreeBase virtual slots.
const VB_CREATE_LEAF_NODE: usize = 0x28;
const VB_INIT_LEAF_NODE: usize = 0x30;
const VB_CACHE_LEAF: usize = 0x38;
const VB_REPLACE_ROOT: usize = 0x40;

/// `BPlusTreeNode::State`
#[repr(C)]
pub struct State {
    split_offset: i64,
    split_size: usize,
}

/// `util::FunctionRef<...>`: `{void* obj; callback}`, passed in two registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FRef {
    obj: *mut u8,
    cb: *const u8,
}

impl FRef {
    /// A `FunctionRef` over `obj` whose trampoline is `cb(obj, node, n)`.
    pub(crate) fn new(obj: *mut u8, cb: *const u8) -> FRef {
        FRef { obj, cb }
    }
    #[inline]
    unsafe fn call_size(self, node: *mut u8, n: usize) -> usize {
        let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) -> usize = core::mem::transmute(self.cb);
        f(self.obj, node, n)
    }
    #[inline]
    unsafe fn call_void(self, node: *mut u8, n: usize) {
        let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) = core::mem::transmute(self.cb);
        f(self.obj, node, n)
    }
    /// TraverseFunc returns `IteratorControl` (`AdvanceToNext` 0, `Stop` 1).
    #[inline]
    unsafe fn call_ctl(self, node: *mut u8, offset: usize) -> u32 {
        let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) -> u32 = core::mem::transmute(self.cb);
        f(self.obj, node, offset)
    }
}

// ---------------------------------------------------------------------------
// Virtual-call helpers
// ---------------------------------------------------------------------------

#[inline]
unsafe fn vslot(obj: *const u8, slot: usize) -> *const u8 {
    let vt = *(obj as *const *const u8);
    *(vt.add(slot) as *const *const u8)
}

macro_rules! vcall {
    ($obj:expr, $slot:expr, fn($($t:ty),*) $(-> $r:ty)?, $($a:expr),*) => {{
        let o = $obj;
        let f: unsafe extern "C-unwind" fn(*mut u8 $(, $t)*) $(-> $r)? = core::mem::transmute(vslot(o, $slot));
        f(o $(, $a)*)
    }};
}

#[inline]
unsafe fn n_is_leaf(n: *mut u8) -> bool {
    vcall!(n, V_IS_LEAF, fn() -> bool,)
}
#[inline]
unsafe fn n_is_compact(n: *mut u8) -> bool {
    vcall!(n, V_IS_COMPACT, fn() -> bool,)
}
#[inline]
unsafe fn n_get_ref(n: *mut u8) -> usize {
    vcall!(n, V_GET_REF, fn() -> usize,)
}
#[inline]
unsafe fn n_init_from_ref(n: *mut u8, r: usize) {
    vcall!(n, V_INIT_FROM_REF, fn(usize), r)
}
#[inline]
unsafe fn n_bp_set_parent(n: *mut u8, p: *mut u8, ndx: usize) {
    vcall!(n, V_BP_SET_PARENT, fn(*mut u8, usize), p, ndx)
}
#[inline]
unsafe fn n_update_parent(n: *mut u8) {
    vcall!(n, V_UPDATE_PARENT, fn(),)
}
#[inline]
unsafe fn n_get_node_size(n: *mut u8) -> usize {
    vcall!(n, V_GET_NODE_SIZE, fn() -> usize,)
}
#[inline]
unsafe fn n_get_tree_size(n: *mut u8) -> usize {
    vcall!(n, V_GET_TREE_SIZE, fn() -> usize,)
}
#[inline]
unsafe fn n_bptree_insert(n: *mut u8, ndx: usize, state: *mut State, f: FRef) -> usize {
    vcall!(n, V_BPTREE_INSERT, fn(usize, *mut State, FRef) -> usize, ndx, state, f)
}
#[inline]
unsafe fn n_bptree_erase(n: *mut u8, ndx: usize, f: FRef) -> usize {
    vcall!(n, V_BPTREE_ERASE, fn(usize, FRef) -> usize, ndx, f)
}
#[inline]
unsafe fn n_move(n: *mut u8, dst: *mut u8, ndx: usize, adj: i64) {
    vcall!(n, V_MOVE, fn(*mut u8, usize, i64), dst, ndx, adj)
}
/// `delete node` (virtual D0).
#[inline]
unsafe fn n_delete(n: *mut u8) {
    vcall!(n, V_D0, fn(),)
}

/// `std::unique_ptr<BPlusTreeNode>` (or `<BPlusTreeLeaf>`/`<BPlusTreeInner>`:
/// the BPlusTreeNode base is at offset 0 in all of them).
#[repr(transparent)]
struct UPtr(*mut u8);

impl UPtr {
    fn get(&self) -> *mut u8 {
        self.0
    }
}

impl Drop for UPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { n_delete(self.0) }
        }
    }
}

// BPlusTreeBase helpers -------------------------------------------------------

#[inline]
unsafe fn t_alloc(tree: *mut u8) -> *const u8 {
    *(tree.add(B_ALLOC) as *const *const u8)
}
#[inline]
unsafe fn t_root(tree: *mut u8) -> *mut u8 {
    *(tree.add(B_ROOT) as *const *mut u8)
}
#[inline]
unsafe fn t_set_root(tree: *mut u8, r: *mut u8) {
    *(tree.add(B_ROOT) as *mut *mut u8) = r;
}
#[inline]
unsafe fn t_parent(tree: *mut u8) -> *mut u8 {
    *(tree.add(B_PARENT) as *const *mut u8)
}
#[inline]
unsafe fn t_ndx(tree: *mut u8) -> usize {
    *(tree.add(B_NDX) as *const usize)
}
#[inline]
unsafe fn t_set_leaf_bounds(tree: *mut u8, b: usize, e: usize) {
    *(tree.add(B_BEGIN) as *mut usize) = b;
    *(tree.add(B_END) as *mut usize) = e;
}
#[inline]
unsafe fn t_invalidate_leaf_cache(tree: *mut u8) {
    t_set_leaf_bounds(tree, usize::MAX, usize::MAX);
}
/// `adjust_leaf_bounds(int incr)`: `m_cached_leaf_end += incr` (size_t wraps).
#[inline]
unsafe fn t_adjust_leaf_bounds(tree: *mut u8, incr: i32) {
    let e = tree.add(B_END) as *mut usize;
    *e = (*e).wrapping_add(incr as i64 as usize);
}
/// virtual `create_leaf_node()` → `unique_ptr<BPlusTreeLeaf>` (sret).
#[inline]
unsafe fn t_create_leaf_node(tree: *mut u8) -> UPtr {
    let mut out = MaybeUninit::<*mut u8>::uninit();
    let f: unsafe extern "C-unwind" fn(*mut *mut u8, *mut u8) = core::mem::transmute(vslot(tree, VB_CREATE_LEAF_NODE));
    f(out.as_mut_ptr(), tree);
    UPtr(out.assume_init())
}
/// virtual `init_leaf_node(ref)` → `unique_ptr<BPlusTreeLeaf>` (sret).
#[inline]
unsafe fn t_init_leaf_node(tree: *mut u8, r: usize) -> UPtr {
    let mut out = MaybeUninit::<*mut u8>::uninit();
    let f: unsafe extern "C-unwind" fn(*mut *mut u8, *mut u8, usize) = core::mem::transmute(vslot(tree, VB_INIT_LEAF_NODE));
    f(out.as_mut_ptr(), tree, r);
    UPtr(out.assume_init())
}
/// virtual `cache_leaf(MemRef)` → `BPlusTreeLeaf*`.
#[inline]
unsafe fn t_cache_leaf(tree: *mut u8, mem: MemRef) -> *mut u8 {
    vcall!(tree, VB_CACHE_LEAF, fn(MemRef) -> *mut u8, mem)
}
/// virtual `replace_root(std::unique_ptr<BPlusTreeNode>)`. The by-value
/// unique_ptr is passed by address; the caller destroys it afterwards.
#[inline]
unsafe fn t_replace_root(tree: *mut u8, new_root: UPtr) {
    let mut tmp = new_root;
    vcall!(tree, VB_REPLACE_ROOT, fn(*mut UPtr), &mut tmp as *mut UPtr);
    drop(tmp);
}

// NodeHeader helpers ------------------------------------------------------------

#[inline]
unsafe fn is_inner_bptree_node_from_header(h: *const u8) -> bool {
    (*h.add(4) & 0x80) != 0
}
#[inline]
unsafe fn context_flag_from_header(h: *const u8) -> bool {
    (*h.add(4) & 0x20) != 0
}
#[inline]
unsafe fn width_from_header(h: *const u8) -> usize {
    ((1usize << (*h.add(4) & 0x07)) >> 1) as usize
}
#[inline]
unsafe fn size_from_header_raw(h: *const u8) -> usize {
    ((*h.add(5) as usize) << 16) + ((*h.add(6) as usize) << 8) + *h.add(7) as usize
}
/// `get_direct(const char*, size_t width, size_t ndx)` (signed).
#[inline]
unsafe fn get_direct(d: *const u8, width: usize, ndx: usize) -> i64 {
    match width {
        0 => 0,
        1 => ((*d.add(ndx >> 3) >> (ndx & 7)) & 0x01) as i64,
        2 => ((*d.add(ndx >> 2) >> ((ndx & 3) << 1)) & 0x03) as i64,
        4 => ((*d.add(ndx >> 1) >> ((ndx & 1) << 2)) & 0x0F) as i64,
        8 => *(d as *const i8).add(ndx) as i64,
        16 => (d as *const i16).add(ndx).read_unaligned() as i64,
        32 => (d as *const i32).add(ndx).read_unaligned() as i64,
        64 => (d as *const i64).add(ndx).read_unaligned(),
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// BPlusTreeNode
// ---------------------------------------------------------------------------

#[inline]
unsafe fn node_tree(n: *const u8) -> *mut u8 {
    *(n.add(NODE_M_TREE) as *const *mut u8)
}

/// `bool BPlusTreeNode::get_context_flag() const noexcept`
#[export_name = "_ZNK5realm13BPlusTreeNode16get_context_flagEv"]
pub unsafe extern "C-unwind" fn node_get_context_flag(this: *mut u8) -> bool {
    let r = n_get_ref(this);
    let addr = translate(t_alloc(node_tree(this)), r);
    context_flag_from_header(addr)
}

/// `void BPlusTreeNode::set_context_flag(bool) noexcept`
#[export_name = "_ZN5realm13BPlusTreeNode16set_context_flagEb"]
pub unsafe extern "C-unwind" fn node_set_context_flag(this: *mut u8, cf: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let cf: bool = cf as u8 != 0;
    let r = n_get_ref(this);
    let alloc = t_alloc(node_tree(this));
    let addr = translate(alloc, r);
    if context_flag_from_header(addr) != cf {
        let mut arr = crate::abi::array::stack_array(alloc);
        let a = arr.ptr();
        a.init_from_mem(MemRef { addr, r#ref: r });
        a.set_context_flag(cf);
        let new_ref = a.r#ref();
        if new_ref != r {
            n_init_from_ref(this, new_ref);
            n_update_parent(this);
        }
    }
}

// ---------------------------------------------------------------------------
// BPlusTreeLeaf
// ---------------------------------------------------------------------------

/// `ref_type BPlusTreeLeaf::bptree_insert(size_t ndx, State&, InsertFunc)`
#[export_name = "_ZN5realm13BPlusTreeLeaf13bptree_insertEmRNS_13BPlusTreeNode5StateENS_4util11FunctionRefIFmPS1_mEEE"]
pub unsafe extern "C-unwind" fn leaf_bptree_insert(this: *mut u8, mut ndx: usize, state: *mut State, func: FRef) -> usize {
    let leaf_size = n_get_node_size(this);
    if ndx > leaf_size {
        ndx = leaf_size;
    }
    let tree = node_tree(this);
    if leaf_size < REALM_MAX_BPNODE_SIZE {
        func.call_size(this, ndx);
        t_adjust_leaf_bounds(tree, 1);
        return 0; // Leaf was not split
    }

    // Split leaf node
    let new_leaf = t_create_leaf_node(tree);
    if ndx == leaf_size {
        func.call_size(new_leaf.get(), 0);
        (*state).split_offset = ndx as i64;
    } else {
        n_move(this, new_leaf.get(), ndx, 0);
        func.call_size(this, ndx);
        (*state).split_offset = (ndx + 1) as i64;
        t_invalidate_leaf_cache(tree);
    }
    (*state).split_size = leaf_size + 1;

    n_get_ref(new_leaf.get())
}

/// `void BPlusTreeLeaf::bptree_access(size_t ndx, AccessFunc)`
#[export_name = "_ZN5realm13BPlusTreeLeaf13bptree_accessEmNS_4util11FunctionRefIFvPNS_13BPlusTreeNodeEmEEE"]
pub unsafe extern "C-unwind" fn leaf_bptree_access(this: *mut u8, ndx: usize, func: FRef) {
    func.call_void(this, ndx);
}

/// `size_t BPlusTreeLeaf::bptree_erase(size_t ndx, EraseFunc)`
#[export_name = "_ZN5realm13BPlusTreeLeaf12bptree_eraseEmNS_4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEE"]
pub unsafe extern "C-unwind" fn leaf_bptree_erase(this: *mut u8, ndx: usize, func: FRef) -> usize {
    func.call_size(this, ndx)
}

/// `bool BPlusTreeLeaf::bptree_traverse(TraverseFunc)`
#[export_name = "_ZN5realm13BPlusTreeLeaf15bptree_traverseENS_4util11FunctionRefIFNS_15IteratorControlEPNS_13BPlusTreeNodeEmEEE"]
pub unsafe extern "C-unwind" fn leaf_bptree_traverse(this: *mut u8, func: FRef) -> bool {
    func.call_ctl(this, 0) == 1
}

/// `bool BPlusTreeLeaf::is_leaf() const` (inline; emitted for the vtable).
unsafe extern "C" fn leaf_is_leaf(_this: *mut u8) -> bool {
    true
}
/// `bool BPlusTreeLeaf::is_compact() const`
unsafe extern "C" fn leaf_is_compact(_this: *mut u8) -> bool {
    true
}

// ---------------------------------------------------------------------------
// BPlusTreeInner
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Inner(*mut u8);

impl Inner {
    #[inline]
    fn arr(self) -> ArrayPtr {
        ArrayPtr(unsafe { self.0.add(IN_ARRAY) })
    }
    #[inline]
    fn as_parent(self) -> *mut u8 {
        unsafe { self.0.add(IN_PARENT) }
    }
    #[inline]
    fn offs(self) -> *mut u8 {
        unsafe { self.0.add(IN_OFFSETS) }
    }
    #[inline]
    unsafe fn tree(self) -> *mut u8 {
        node_tree(self.0)
    }
    #[inline]
    unsafe fn alloc(self) -> *const u8 {
        self.arr().alloc_ptr()
    }
    #[inline]
    unsafe fn my_offset(self) -> usize {
        *(self.0.add(IN_MY_OFFSET) as *const usize)
    }
    #[inline]
    unsafe fn set_offset(self, offs: usize) {
        *(self.0.add(IN_MY_OFFSET) as *mut usize) = offs;
    }
    #[inline]
    unsafe fn offsets_attached(self) -> bool {
        ArrayPtr(self.offs()).is_attached()
    }
    #[inline]
    unsafe fn offsets_size(self) -> usize {
        ArrayPtr(self.offs()).size()
    }

    /// `BPlusTreeInner(BPlusTreeBase* tree)`, as the oracle's constructor
    /// writes it: BPlusTreeNode(tree), Array(alloc), m_offsets(alloc),
    /// m_my_offset 0, then `m_offsets.set_parent(this, 0)`.
    unsafe fn construct(p: *mut u8, tree: *mut u8) -> Inner {
        core::ptr::write_bytes(p, 0, IN_SIZE);
        let alloc = t_alloc(tree);
        let vt = (&raw const rtti::INNER_VTABLE).cast::<u8>();
        *(p as *mut *const u8) = vt.add(16);
        *(p.add(NODE_M_TREE) as *mut *mut u8) = tree;
        construct_array_at(p.add(IN_ARRAY), vt.add(0xa0), vt.add(0xe0), alloc);
        let o = p.add(IN_OFFSETS);
        *(o as *mut *const u8) = (&raw const rtti::ARRAY_UNSIGNED_VTABLE).cast::<u8>().add(16);
        *(o.add(L::Array_m_alloc) as *mut *const u8) = alloc;
        let me = Inner(p);
        ArrayPtr(o).set_parent(me.as_parent(), 0);
        me
    }

    /// `std::make_unique<BPlusTreeInner>(tree)`
    unsafe fn make_unique(tree: *mut u8) -> UPtr {
        let p = operator_new(IN_SIZE);
        Inner::construct(p, tree);
        UPtr(p)
    }

    /// `void create(size_t elems_per_child)`: born with only the tagged
    /// `elems_per_child << 1 | 1`.
    unsafe fn create(self, elems_per_child: usize) {
        let tagged = (elems_per_child << 1).wrapping_add(1);
        self.arr().create_sized(TYPE_INNER_BPTREE_NODE, false, 1, tagged as i64);
    }

    /// `void init_from_mem(MemRef)`
    unsafe fn init_from_mem(self, mem: MemRef) {
        self.arr().init_from_mem(mem);
        let rot = self.arr().get(0);
        if rot & 1 == 0 {
            au::init_from_ref(self.offs(), rot as usize);
        } else {
            ArrayPtr(self.offs()).detach();
        }
    }

    unsafe fn init_from_ref(self, r: usize) {
        let header = translate(self.alloc(), r);
        self.init_from_mem(MemRef { addr: header, r#ref: r });
    }

    #[inline]
    unsafe fn get_node_size(self) -> usize {
        self.arr().size() - 2
    }
    #[inline]
    unsafe fn get_tree_size(self) -> usize {
        (self.arr().get(self.arr().size() - 1) as usize) >> 1
    }
    #[inline]
    unsafe fn get_elems_per_child(self) -> usize {
        (self.arr().get(0) as usize) >> 1
    }
    #[inline]
    unsafe fn get_bp_node_ref(self, ndx: usize) -> usize {
        self.arr().get_as_ref(ndx + 1)
    }
    #[inline]
    unsafe fn get_bp_node_offset(self, child_ndx: usize) -> usize {
        if child_ndx > 0 {
            au::get(self.offs(), child_ndx - 1) as usize
        } else {
            0
        }
    }
    #[inline]
    unsafe fn append_tree_size(self, sz: usize) {
        self.arr().add(((sz << 1) + 1) as i64);
    }
    #[inline]
    unsafe fn set_tree_size(self, sz: usize) {
        let a = self.arr();
        a.set(a.size() - 1, ((sz << 1) + 1) as i64);
    }
    #[inline]
    unsafe fn add_bp_node_ref(self, r: usize, offset: i64) {
        self.arr().add(r as i64);
        if offset != 0 && self.offsets_attached() {
            au::add(self.offs(), offset as u64);
        }
    }
    #[inline]
    unsafe fn insert_bp_node_ref(self, ndx: usize, r: usize) {
        self.arr().insert(ndx + 1, r as i64);
    }
    /// `ref_type clear_first_bp_node_ref()`
    #[inline]
    unsafe fn clear_first_bp_node_ref(self) -> usize {
        let old = self.arr().get_as_ref(1);
        self.arr().set(1, 0);
        old
    }
    /// `Array::adjust(ndx, diff)` (inline)
    #[inline]
    unsafe fn adjust(self, ndx: usize, diff: i64) {
        if diff != 0 {
            let v = self.arr().get(ndx);
            self.arr().set(ndx, v.wrapping_add(diff));
        }
    }

    /// `BPlusTreeLeaf* cache_leaf(MemRef, size_t ndx, size_t offset)`
    unsafe fn cache_leaf(self, mem: MemRef, ndx: usize, offset: usize) -> *mut u8 {
        let tree = self.tree();
        let leaf = t_cache_leaf(tree, mem);
        n_bp_set_parent(leaf, self.as_parent(), ndx + 1);
        let sz = n_get_node_size(leaf);
        t_set_leaf_bounds(tree, offset, offset + sz);
        leaf
    }

    /// `void ensure_offsets()`
    unsafe fn ensure_offsets(self) {
        if !self.offsets_attached() {
            let elems_per_child = self.get_elems_per_child();
            let sz = self.arr().size();
            let num_offsets = if sz > 2 { sz - 3 } else { 0 };
            let mut offs = 0usize;
            au::create(self.offs(), num_offsets, (num_offsets * elems_per_child) as u64);
            for i in 0..num_offsets {
                offs += elems_per_child;
                au::set(self.offs(), i, offs as u64);
            }
            self.arr().set_as_ref(0, ArrayPtr(self.offs()).r#ref());
        }
    }

    /// `void erase_and_destroy_bp_node(size_t ndx)`
    unsafe fn erase_and_destroy_bp_node(self, ndx: usize) {
        let r = self.get_bp_node_ref(ndx);
        self.arr().erase(ndx + 1);
        destroy_deep_ref(r, t_alloc(self.tree()));
        let sz = self.offsets_size();
        if sz != 0 {
            if ndx < sz {
                au::erase(self.offs(), ndx);
            } else {
                au::erase(self.offs(), sz - 1);
            }
        }
    }

    /// `void move(BPlusTreeNode* new_node, size_t ndx, int64_t adj)`
    unsafe fn move_to(self, dst: Inner, ndx: usize, adj: i64) {
        let sz = self.get_node_size();
        for i in ndx..sz {
            let offs = self.get_bp_node_offset(i);
            dst.add_bp_node_ref(self.get_bp_node_ref(i), offs.wrapping_sub(adj as usize) as i64);
        }
        self.arr().truncate(ndx + 1);
        if ndx > 0 {
            au::truncate(self.offs(), ndx - 1);
        }
    }

    /// `std::unique_ptr<BPlusTreeInner> split_root()`
    unsafe fn split_root(self) -> UPtr {
        let tree = self.tree();
        let new_root_p = Inner::make_unique(tree);
        let new_root = Inner(new_root_p.get());
        let sz = self.get_node_size();
        let elems_per_child = self.get_elems_per_child();
        new_root.create(REALM_MAX_BPNODE_SIZE * elems_per_child);
        new_root.arr().set_context_flag(self.arr().get_context_flag());
        let mut ndx = 0usize;
        let tree_size = self.get_tree_size();
        let mut accumulated_size = 0usize;
        while ndx < sz {
            let mut buf = MaybeUninit::<InnerBuf>::uninit();
            let new_inner = Inner::construct(buf.as_mut_ptr().cast(), tree);
            let to_move = REALM_MAX_BPNODE_SIZE.min(sz - ndx);
            new_inner.create(elems_per_child);
            for _ in 0..to_move {
                new_inner.add_bp_node_ref(self.get_bp_node_ref(ndx), 0);
                ndx += 1;
            }
            let mut this_size = to_move * elems_per_child;
            if accumulated_size + this_size > tree_size {
                this_size = tree_size - accumulated_size;
            }
            accumulated_size += this_size;
            new_inner.append_tree_size(this_size);
            new_root.add_bp_node_ref(new_inner.arr().r#ref(), 0);
        }
        new_root.append_tree_size(tree_size);
        self.arr().destroy();
        new_root_p
    }

    /// `ref_type insert_bp_node(size_t child_ndx, ref_type new_sibling_ref, State&)`
    unsafe fn insert_bp_node(self, child_ndx: usize, new_sibling_ref: usize, state: *mut State) -> usize {
        let new_ref_ndx = child_ndx + 1;

        let sz = self.get_node_size();
        if sz < REALM_MAX_BPNODE_SIZE {
            // Room in current node for the new child
            self.adjust(self.arr().size() - 1, 2);
            if self.offsets_attached() {
                let elem_ndx_offset = self.get_bp_node_offset(child_ndx);
                au::insert(self.offs(), child_ndx, (elem_ndx_offset as u64).wrapping_add((*state).split_offset as u64));
                let n = self.offsets_size();
                au::adjust_range(self.offs(), child_ndx + 1, n, 1);
            }
            self.insert_bp_node_ref(new_ref_ndx, new_sibling_ref);
            return 0;
        }

        // This node has to be split
        let mut buf = MaybeUninit::<InnerBuf>::uninit();
        let new_sibling = Inner::construct(buf.as_mut_ptr().cast(), self.tree());

        let elem_ndx_offset;
        if self.offsets_attached() {
            new_sibling.create(0);
            new_sibling.ensure_offsets();
            elem_ndx_offset = self.get_bp_node_offset(child_ndx);
        } else {
            let elems_per_child = self.get_elems_per_child();
            elem_ndx_offset = child_ndx * elems_per_child;
            new_sibling.create(elems_per_child);
        }

        let new_split_offset;
        let new_split_size;
        if new_ref_ndx == sz {
            // Case 1/2: the split child was the last child.
            new_split_offset = (elem_ndx_offset as i64).wrapping_add((*state).split_offset) as usize;
            new_split_size = elem_ndx_offset + (*state).split_size;
            new_sibling.add_bp_node_ref(new_sibling_ref, 0);
            self.set_tree_size(new_split_offset);
        } else {
            // Case 2/2: the split child was not the last child.
            new_split_offset = elem_ndx_offset + (*state).split_size;
            new_split_size = self.get_tree_size() + 1;

            self.move_to(new_sibling, new_ref_ndx, (new_split_offset - 1) as i64);
            self.add_bp_node_ref(new_sibling_ref, (elem_ndx_offset as i64).wrapping_add((*state).split_offset));
            self.append_tree_size(new_split_offset);
        }

        new_sibling.append_tree_size(new_split_size - new_split_offset);

        (*state).split_offset = new_split_offset as i64;
        (*state).split_size = new_split_size;

        new_sibling.arr().r#ref()
    }

    /// Child `child_ndx` as a stack BPlusTreeInner, set up the way the C++
    /// recursion does: `set_parent(this, child_ndx + 1)`, `init_from_mem`,
    /// `set_offset(child_offset + m_my_offset)`.
    unsafe fn child_inner(self, buf: &mut MaybeUninit<InnerBuf>, child_ndx: usize, mem: MemRef, child_offset: usize) -> Inner {
        let node = Inner::construct(buf.as_mut_ptr().cast(), self.tree());
        node.arr().set_parent(self.as_parent(), child_ndx + 1);
        node.init_from_mem(mem);
        node.set_offset(child_offset + self.my_offset());
        node
    }

    #[inline]
    unsafe fn child_mem(self, child_ndx: usize) -> (MemRef, bool) {
        let child_ref = self.get_bp_node_ref(child_ndx);
        let child_header = translate(self.alloc(), child_ref);
        let mem = MemRef { addr: child_header, r#ref: child_ref };
        (mem, !is_inner_bptree_node_from_header(child_header))
    }

    unsafe fn bptree_access(self, n: usize, func: FRef) {
        let child_ndx;
        let child_offset;
        if self.offsets_attached() {
            child_ndx = au::upper_bound(self.offs(), n as u64);
            child_offset = self.get_bp_node_offset(child_ndx);
        } else {
            let elems_per_child = self.get_elems_per_child();
            child_ndx = n / elems_per_child;
            child_offset = child_ndx * elems_per_child;
        }

        let (mem, child_is_leaf) = self.child_mem(child_ndx);
        if child_is_leaf {
            let leaf = self.cache_leaf(mem, child_ndx, child_offset + self.my_offset());
            func.call_void(leaf, n - child_offset);
        } else {
            let mut buf = MaybeUninit::uninit();
            let node = self.child_inner(&mut buf, child_ndx, mem, child_offset);
            node.bptree_access(n - child_offset, func);
        }
    }

    unsafe fn bptree_insert(self, mut ndx: usize, state: *mut State, func: FRef) -> usize {
        let child_ndx;
        let child_offset;
        if ndx != NPOS {
            self.ensure_offsets();
            child_ndx = au::upper_bound(self.offs(), ndx as u64);
            child_offset = self.get_bp_node_offset(child_ndx);
            ndx -= child_offset;
        } else {
            child_ndx = self.get_node_size() - 1;
            if self.offsets_attached() {
                child_offset = self.get_bp_node_offset(child_ndx);
            } else {
                let elems_per_child = self.get_elems_per_child();
                child_offset = child_ndx * elems_per_child;
            }
        }

        let (mem, child_is_leaf) = self.child_mem(child_ndx);
        let new_sibling_ref;
        if child_is_leaf {
            let leaf = self.cache_leaf(mem, child_ndx, child_offset + self.my_offset());
            new_sibling_ref = n_bptree_insert(leaf, ndx, state, func);
        } else {
            let mut buf = MaybeUninit::uninit();
            let node = self.child_inner(&mut buf, child_ndx, mem, child_offset);
            new_sibling_ref = node.bptree_insert(ndx, state, func);
        }

        if new_sibling_ref == 0 {
            self.adjust(self.arr().size() - 1, 2);
            if self.offsets_attached() {
                let n = self.offsets_size();
                au::adjust_range(self.offs(), child_ndx, n, 1);
            }
            return 0;
        }

        self.insert_bp_node(child_ndx, new_sibling_ref, state)
    }

    unsafe fn bptree_erase(self, n: usize, func: FRef) -> usize {
        self.ensure_offsets();

        let child_ndx = au::upper_bound(self.offs(), n as u64);
        let child_offset = self.get_bp_node_offset(child_ndx);

        // Call bptree_erase recursively and ultimately call 'func' on leaf
        let erase_node_size;
        let (mem, child_is_leaf) = self.child_mem(child_ndx);
        let mut leaf: *mut u8 = core::ptr::null_mut();
        let mut node_buf = MaybeUninit::<InnerBuf>::uninit();
        let node = Inner::construct(node_buf.as_mut_ptr().cast(), self.tree());
        if child_is_leaf {
            leaf = self.cache_leaf(mem, child_ndx, child_offset + self.my_offset());
            erase_node_size = func.call_size(leaf, n - child_offset);
            if erase_node_size == 0 {
                t_invalidate_leaf_cache(self.tree());
            } else {
                t_adjust_leaf_bounds(self.tree(), -1);
            }
        } else {
            node.arr().set_parent(self.as_parent(), child_ndx + 1);
            node.init_from_mem(mem);
            node.set_offset(child_offset + self.my_offset());
            erase_node_size = node.bptree_erase(n - child_offset, func);
        }

        self.adjust(self.arr().size() - 1, -2);
        let osz = self.offsets_size();
        au::adjust_range(self.offs(), child_ndx, osz, -1);

        // Check if some nodes could be merged
        let mut num_children = self.get_node_size();
        if erase_node_size == 0 {
            if num_children == 1 {
                // Only child empty - delete this one too
                return 0;
            }
            // Child leaf is empty - destroy it!
            self.erase_and_destroy_bp_node(child_ndx);
            return num_children - 1;
        } else if erase_node_size < REALM_MAX_BPNODE_SIZE / 2 && child_ndx < num_children - 1 {
            // Candidate for merge.
            let sibling_ndx = child_ndx + 1;
            let sibling_ref = self.get_bp_node_ref(sibling_ndx);
            let mut sibling_leaf = UPtr(core::ptr::null_mut());
            let mut node2_buf = MaybeUninit::<InnerBuf>::uninit();
            let node2 = Inner::construct(node2_buf.as_mut_ptr().cast(), self.tree());
            let sibling_node: *mut u8;
            if child_is_leaf {
                sibling_leaf = t_init_leaf_node(self.tree(), sibling_ref);
                sibling_node = sibling_leaf.get();
            } else {
                node2.init_from_ref(sibling_ref);
                sibling_node = node2.0;
            }
            n_bp_set_parent(sibling_node, self.as_parent(), sibling_ndx + 1);

            let combined_size = n_get_node_size(sibling_node) + erase_node_size;

            if combined_size < REALM_MAX_BPNODE_SIZE * 3 / 4 {
                // Move all content from the next sibling into current node
                if child_is_leaf {
                    if sibling_ndx < self.offsets_size() {
                        au::set(self.offs(), sibling_ndx - 1, au::get(self.offs(), sibling_ndx));
                    }
                    n_move(sibling_node, leaf, 0, 0);
                    t_invalidate_leaf_cache(self.tree());
                } else {
                    node.ensure_offsets();
                    node2.ensure_offsets();
                    // Offset adjustment is negative as the sibling has bigger offsets
                    let sibling_offs = au::get(self.offs(), sibling_ndx - 1);
                    let erase_node_offs = self.get_bp_node_offset(child_ndx);
                    let offs_adj = (erase_node_offs as u64).wrapping_sub(sibling_offs) as i64;
                    if sibling_ndx < self.offsets_size() {
                        au::set(self.offs(), sibling_ndx - 1, au::get(self.offs(), sibling_ndx));
                    }

                    let orig_size = node.get_tree_size();
                    let size_of_moved = node2.get_tree_size();
                    // Remove size field from node as the move operation will just add
                    node.arr().erase(node.arr().size() - 1);
                    node2.move_to(node, 0, offs_adj);
                    node.append_tree_size(orig_size + size_of_moved);
                }

                // Destroy sibling
                self.erase_and_destroy_bp_node(sibling_ndx);
                num_children -= 1;
            }
            drop(sibling_leaf);
        }

        num_children
    }

    unsafe fn bptree_traverse(self, func: FRef) -> bool {
        let sz = self.get_node_size();
        for i in 0..sz {
            let child_offset;
            if self.offsets_attached() {
                child_offset = self.get_bp_node_offset(i);
            } else {
                let elems_per_child = self.get_elems_per_child();
                child_offset = i * elems_per_child;
            }

            let done;
            let (mem, child_is_leaf) = self.child_mem(i);
            if child_is_leaf {
                let leaf = self.cache_leaf(mem, i, child_offset + self.my_offset());
                done = func.call_ctl(leaf, child_offset + self.my_offset()) == 1;
            } else {
                let mut buf = MaybeUninit::uninit();
                let node = self.child_inner(&mut buf, i, mem, child_offset);
                done = node.bptree_traverse(func);
            }
            if done {
                return true;
            }
        }
        false
    }
}

/// Storage for a `BPlusTreeInner` on the Rust stack. Its destructor is
/// trivial (the oracle's D1 is `ret`), so nothing runs when it goes away.
#[repr(C, align(16))]
struct InnerBuf([u8; IN_SIZE]);

extern "C" {
}
extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
}

// Virtual members of BPlusTreeInner, as the vtable calls them ---------------------

unsafe extern "C" fn inner_d1(_this: *mut u8) {}
unsafe extern "C" fn inner_d0(this: *mut u8) {
    operator_delete(this, IN_SIZE);
}
unsafe extern "C" fn inner_thunk16_d1(_this: *mut u8) {}
unsafe extern "C" fn inner_thunk16_d0(this: *mut u8) {
    operator_delete(this.sub(IN_ARRAY), IN_SIZE);
}
unsafe extern "C" fn inner_thunk72_d1(_this: *mut u8) {}
unsafe extern "C" fn inner_thunk72_d0(this: *mut u8) {
    operator_delete(this.sub(IN_PARENT), IN_SIZE);
}
unsafe extern "C" fn inner_is_leaf(_this: *mut u8) -> bool {
    false
}
unsafe extern "C" fn inner_is_compact(this: *mut u8) -> bool {
    (Inner(this).arr().get(0) & 1) != 0
}
unsafe extern "C" fn inner_get_ref(this: *mut u8) -> usize {
    Inner(this).arr().r#ref()
}
unsafe extern "C" fn inner_init_from_ref(this: *mut u8, r: usize) {
    Inner(this).init_from_ref(r)
}
unsafe extern "C" fn inner_bp_set_parent(this: *mut u8, p: *mut u8, n: usize) {
    Inner(this).arr().set_parent(p, n)
}
unsafe extern "C-unwind" fn inner_update_parent(this: *mut u8) {
    Inner(this).arr().update_parent()
}
unsafe extern "C" fn inner_get_node_size(this: *mut u8) -> usize {
    Inner(this).get_node_size()
}
unsafe extern "C" fn inner_get_tree_size(this: *mut u8) -> usize {
    Inner(this).get_tree_size()
}
unsafe extern "C-unwind" fn inner_bptree_insert(this: *mut u8, n: usize, state: *mut State, f: FRef) -> usize {
    Inner(this).bptree_insert(n, state, f)
}
unsafe extern "C-unwind" fn inner_bptree_access(this: *mut u8, n: usize, f: FRef) {
    Inner(this).bptree_access(n, f)
}
unsafe extern "C-unwind" fn inner_bptree_erase(this: *mut u8, n: usize, f: FRef) -> usize {
    Inner(this).bptree_erase(n, f)
}
unsafe extern "C-unwind" fn inner_bptree_traverse(this: *mut u8, f: FRef) -> bool {
    Inner(this).bptree_traverse(f)
}
unsafe extern "C-unwind" fn inner_move(this: *mut u8, new_node: *mut u8, ndx: usize, adj: i64) {
    Inner(this).move_to(Inner(new_node), ndx, adj)
}
unsafe extern "C" fn inner_verify(_this: *const u8) {}

// ---------------------------------------------------------------------------
// BPlusTree<int64_t>::split_root
// ---------------------------------------------------------------------------

extern "C" {
    #[link_name = "_ZTVN5realm9BPlusTreeIlE8LeafNodeE"]
    static BPTREE_INT_LEAF_VTABLE: [*const u8; 0];
}
extern "C-unwind" {
    #[link_name = "_ZN5realm9BPlusTreeIlE8LeafNodeD1Ev"]
    fn bptree_int_leaf_d1(this: *mut u8);
}

#[repr(C, align(16))]
struct LeafBuf([u8; L::BPlusTreeInt_SIZE - L::BPlusTreeInt_m_leaf_cache]);

/// `BPlusTree<int64_t>::LeafNode new_leaf(tree)` on the Rust stack; destroyed
/// with the out-of-line `~LeafNode()` (D1) when dropped.
struct StackLeaf {
    p: *mut u8,
}

impl StackLeaf {
    unsafe fn construct(buf: &mut MaybeUninit<LeafBuf>, tree: *mut u8) -> StackLeaf {
        let p = buf.as_mut_ptr() as *mut u8;
        let size = core::mem::size_of::<LeafBuf>();
        core::ptr::write_bytes(p, 0, size);
        let lvt = (&raw const BPTREE_INT_LEAF_VTABLE).cast::<u8>();
        let alloc = t_alloc(tree);
        *(p.add(L::BPlusTreeInt_LeafNode_NODE_BASE) as *mut *const u8) = lvt.add(L::BPlusTreeInt_LeafNode_VT_NODE);
        *(p.add(L::BPlusTreeInt_LeafNode_NODE_BASE + NODE_M_TREE) as *mut *mut u8) = tree;
        construct_array_at(
            p.add(L::BPlusTreeInt_LeafNode_ARRAY_BASE),
            lvt.add(L::BPlusTreeInt_LeafNode_VT_ARRAY),
            lvt.add(L::BPlusTreeInt_LeafNode_VT_PARENT),
            alloc,
        );
        *(p.add(L::BPlusTreeInt_LeafNode_PAYLOAD_BASE) as *mut *const u8) = lvt.add(L::BPlusTreeInt_LeafNode_VT_PAYLOAD);
        StackLeaf { p }
    }
    fn arr(&self) -> ArrayPtr {
        ArrayPtr(unsafe { self.p.add(L::BPlusTreeInt_LeafNode_ARRAY_BASE) })
    }
}

impl Drop for StackLeaf {
    fn drop(&mut self) {
        unsafe { bptree_int_leaf_d1(self.p) }
    }
}

/// `template <> void BPlusTree<int64_t>::split_root()`
#[export_name = "_ZN5realm9BPlusTreeIlE10split_rootEv"]
pub unsafe extern "C-unwind" fn bptree_int_split_root(this: *mut u8) {
    let root = t_root(this);
    if n_is_leaf(root) {
        let sz = n_get_node_size(root);

        // The root is a LeafNode; its leaf array sits at ARRAY_BASE.
        let leaf = ArrayPtr(root.sub(L::BPlusTreeInt_LeafNode_NODE_BASE).add(L::BPlusTreeInt_LeafNode_ARRAY_BASE));
        let orig_root_ref = n_get_ref(root);
        let new_root_p = Inner::make_unique(this);
        let new_root = Inner(new_root_p.get());

        new_root.create(REALM_MAX_BPNODE_SIZE);

        let mut ndx = 0usize;
        while ndx < sz {
            let mut buf = MaybeUninit::uninit();
            let new_leaf = StackLeaf::construct(&mut buf, this);
            // LeafNode::create() → ArrayInteger::create(): Array::create(type_Normal, false, 0, 0)
            new_leaf.arr().create_sized(L::NodeHeader_type_Normal, false, 0, 0);
            let to_move = REALM_MAX_BPNODE_SIZE.min(sz - ndx);
            for i in 0..to_move {
                new_leaf.arr().insert(i, leaf.get(ndx));
                ndx += 1;
            }
            new_root.add_bp_node_ref(new_leaf.arr().r#ref(), 0);
        }
        new_root.append_tree_size(sz);
        t_replace_root(this, new_root_p);
        // destroy after replace_root in case we need a valid context flag lookup
        destroy_ref(orig_root_ref, t_alloc(this));
    } else {
        let inner = Inner(root);
        let new_root = inner.split_root();
        t_replace_root(this, new_root);
    }
}

// ---------------------------------------------------------------------------
// BPlusTreeBase
// ---------------------------------------------------------------------------

/// `BPlusTreeBase::~BPlusTreeBase()` (D1/D2): store the class's own vptr, then
/// destroy `m_root` (virtual D0).
#[export_name = "_ZN5realm13BPlusTreeBaseD2Ev"]
pub unsafe extern "C-unwind" fn base_d2(this: *mut u8) {
    *(this as *mut *const u8) = (&raw const rtti::BASE_VTABLE).cast::<u8>().add(16);
    let root = t_root(this);
    if !root.is_null() {
        n_delete(root);
    }
}
#[export_name = "_ZN5realm13BPlusTreeBaseD1Ev"]
pub unsafe extern "C-unwind" fn base_d1(this: *mut u8) {
    base_d2(this)
}
#[export_name = "_ZN5realm13BPlusTreeBaseD0Ev"]
pub unsafe extern "C-unwind" fn base_d0(this: *mut u8) {
    base_d2(this);
    operator_delete(this, BASE_SIZE);
}

/// Releases a freshly created root's ref if `update_child_ref` throws
/// (`_impl::DeepArrayRefDestroyGuard`).
struct DeepRefGuard {
    r#ref: usize,
    alloc: *const u8,
}
impl Drop for DeepRefGuard {
    fn drop(&mut self) {
        if self.r#ref != 0 {
            unsafe { destroy_deep_ref(self.r#ref, self.alloc) }
        }
    }
}

/// `void BPlusTreeBase::create()`
#[export_name = "_ZN5realm13BPlusTreeBase6createEv"]
pub unsafe extern "C-unwind" fn base_create(this: *mut u8) {
    if t_root(this).is_null() {
        // m_root = create_leaf_node(); (m_root was empty, nothing to delete)
        let leaf = t_create_leaf_node(this);
        t_set_root(this, leaf.0);
        core::mem::forget(leaf);
        let parent = t_parent(this);
        if !parent.is_null() {
            let r = n_get_ref(t_root(this));
            let mut guard = DeepRefGuard { r#ref: r, alloc: t_alloc(this) };
            let f: unsafe extern "C-unwind" fn(*mut u8, usize, usize) =
                core::mem::transmute(vslot(parent, L::ArrayParent_update_child_ref_VSLOT));
            f(parent, t_ndx(this), r);
            guard.r#ref = 0;
        }
        n_bp_set_parent(t_root(this), t_parent(this), t_ndx(this));
    }
}

/// `void BPlusTreeBase::destroy()`
#[export_name = "_ZN5realm13BPlusTreeBase7destroyEv"]
pub unsafe extern "C-unwind" fn base_destroy(this: *mut u8) {
    let root = t_root(this);
    if !root.is_null() {
        let r = n_get_ref(root);
        destroy_deep_ref(r, t_alloc(this));
        // m_root = nullptr
        t_set_root(this, core::ptr::null_mut());
        n_delete(root);
    }
    t_invalidate_leaf_cache(this);
}

/// `void BPlusTreeBase::replace_root(std::unique_ptr<BPlusTreeNode> new_root)`
#[export_name = "_ZN5realm13BPlusTreeBase12replace_rootESt10unique_ptrINS_13BPlusTreeNodeESt14default_deleteIS2_EE"]
pub unsafe extern "C-unwind" fn base_replace_root(this: *mut u8, new_root: *mut *mut u8) {
    // Maintain parent.
    n_bp_set_parent(*new_root, t_parent(this), t_ndx(this));
    n_update_parent(*new_root);

    let r = *new_root;
    *new_root = core::ptr::null_mut();
    let old = t_root(this);
    t_set_root(this, r);
    if !old.is_null() {
        n_delete(old);
    }
}

/// `void BPlusTreeBase::bptree_insert(size_t n, InsertFunc)`
#[export_name = "_ZN5realm13BPlusTreeBase13bptree_insertEmNS_4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEE"]
pub unsafe extern "C-unwind" fn base_bptree_insert(this: *mut u8, mut n: usize, func: FRef) {
    let bptree_size = n_get_tree_size(t_root(this));
    if n == bptree_size {
        n = NPOS;
    }
    let mut state = State { split_offset: 0, split_size: 0 };
    let new_sibling_ref = n_bptree_insert(t_root(this), n, &mut state, func);
    if new_sibling_ref != 0 {
        let compact_form = n == NPOS && n_is_compact(t_root(this));
        let new_root_p = Inner::make_unique(this);
        let new_root = Inner(new_root_p.get());
        if !compact_form {
            new_root.create(0);
            new_root.ensure_offsets();
        } else {
            new_root.create(state.split_offset as usize);
        }

        new_root.add_bp_node_ref(n_get_ref(t_root(this)), 0);
        new_root.add_bp_node_ref(new_sibling_ref, state.split_offset);
        new_root.append_tree_size(state.split_size);
        t_replace_root(this, new_root_p);
    }
}

/// `void BPlusTreeBase::bptree_erase(size_t n, EraseFunc)`
#[export_name = "_ZN5realm13BPlusTreeBase12bptree_eraseEmNS_4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEE"]
pub unsafe extern "C-unwind" fn base_bptree_erase(this: *mut u8, n: usize, func: FRef) {
    let mut root_size = n_bptree_erase(t_root(this), n, func);
    while !n_is_leaf(t_root(this)) && root_size == 1 {
        let node = Inner(t_root(this));
        let orig_root_ref = n_get_ref(node.0);
        let new_root_ref = node.clear_first_bp_node_ref();
        let new_root = create_root_from_ref_impl(this, new_root_ref);

        t_replace_root(this, new_root);
        root_size = n_get_node_size(t_root(this));
        // destroy after replace_root for valid context flag lookup
        destroy_deep_ref(orig_root_ref, t_alloc(this));
    }
}

unsafe fn create_root_from_ref_impl(this: *mut u8, r: usize) -> UPtr {
    let header = translate(t_alloc(this), r);
    let is_leaf = !is_inner_bptree_node_from_header(header);
    let root = t_root(this);
    let reuse_root = !root.is_null() && n_is_leaf(root) == is_leaf;

    if reuse_root {
        n_init_from_ref(root, r);
        t_set_root(this, core::ptr::null_mut());
        return UPtr(root);
    }

    if is_leaf {
        t_init_leaf_node(this, r)
    } else {
        let new_root = Inner::make_unique(this);
        n_init_from_ref(new_root.get(), r);
        new_root
    }
}

/// `std::unique_ptr<BPlusTreeNode> BPlusTreeBase::create_root_from_ref(ref_type)` (sret)
#[export_name = "_ZN5realm13BPlusTreeBase20create_root_from_refEm"]
pub unsafe extern "C-unwind" fn base_create_root_from_ref(ret: *mut *mut u8, this: *mut u8, r: usize) -> *mut *mut u8 {
    let p = create_root_from_ref_impl(this, r);
    *ret = p.0;
    core::mem::forget(p);
    ret
}

/// `static size_t BPlusTreeBase::size_from_header(const char*)`
#[export_name = "_ZN5realm13BPlusTreeBase16size_from_headerEPKc"]
pub unsafe extern "C" fn base_size_from_header(header: *const u8) -> usize {
    let mut node_size = size_from_header_raw(header);
    if is_inner_bptree_node_from_header(header) {
        let data = header.add(8);
        let width = width_from_header(header);
        node_size = (get_direct(data, width, node_size - 1) as usize) >> 1;
    }
    node_size
}

// ---------------------------------------------------------------------------
// BPlusTreeNode destructors, ArrayUnsigned destructors
// ---------------------------------------------------------------------------

#[export_name = "_ZN5realm13BPlusTreeNodeD2Ev"]
pub extern "C" fn node_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm13BPlusTreeNodeD1Ev"]
pub extern "C" fn node_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm13BPlusTreeNodeD0Ev"]
pub unsafe extern "C" fn node_d0(this: *mut u8) {
    operator_delete(this, NODE_SIZE);
}

#[export_name = "_ZN5realm13ArrayUnsignedD2Ev"]
pub extern "C" fn array_unsigned_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm13ArrayUnsignedD1Ev"]
pub extern "C" fn array_unsigned_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm13ArrayUnsignedD0Ev"]
pub unsafe extern "C" fn array_unsigned_d0(this: *mut u8) {
    operator_delete(this, L::ArrayUnsigned_SIZE);
}

// ---------------------------------------------------------------------------
// vtables and typeinfo
// ---------------------------------------------------------------------------

pub mod rtti {
    use super::*;

    #[repr(transparent)]
    pub struct Slot(*const u8);
    unsafe impl Sync for Slot {}

    extern "C" {
        #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
        static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
        static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "_ZTVN10__cxxabiv121__vmi_class_type_infoE"]
        static VMI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "_ZTIN5realm5ArrayE"]
        static TYPEINFO_ARRAY: u8;
        #[link_name = "_ZTIN5realm4NodeE"]
        static TYPEINFO_NODE: u8;
        #[link_name = "__cxa_pure_virtual"]
        fn cxa_pure_virtual();
        #[link_name = "_ZNK5realm4Node13calc_byte_lenEmm"]
        fn node_calc_byte_len_();
        #[link_name = "_ZNK5realm4Node15calc_item_countEmm"]
        fn node_calc_item_count_();
        #[link_name = "_ZN5realm5Array16update_child_refEmm"]
        fn array_update_child_ref_();
        #[link_name = "_ZNK5realm5Array13get_child_refEm"]
        fn array_get_child_ref_();
        #[link_name = "_ZThn56_NK5realm5Array13get_child_refEm"]
        fn thunk56_get_child_ref_();
        #[link_name = "_ZThn56_N5realm5Array16update_child_refEmm"]
        fn thunk56_update_child_ref_();
    }

    const fn fp(f: unsafe extern "C" fn()) -> Slot {
        Slot(f as *const u8)
    }
    const fn word(v: i64) -> Slot {
        Slot(v as usize as *const u8)
    }
    macro_rules! f {
        ($e:expr) => {
            Slot($e as *const u8)
        };
    }
    const PURE: Slot = Slot(cxa_pure_virtual as *const u8);

    // typeinfo names
    #[export_name = "_ZTSN5realm13BPlusTreeNodeE"]
    pub static TS_NODE: [u8; 24] = *b"N5realm13BPlusTreeNodeE\0";
    #[export_name = "_ZTSN5realm13BPlusTreeLeafE"]
    pub static TS_LEAF: [u8; 24] = *b"N5realm13BPlusTreeLeafE\0";
    #[export_name = "_ZTSN5realm13BPlusTreeBaseE"]
    pub static TS_BASE: [u8; 24] = *b"N5realm13BPlusTreeBaseE\0";
    #[export_name = "_ZTSN5realm14BPlusTreeInnerE"]
    pub static TS_INNER: [u8; 25] = *b"N5realm14BPlusTreeInnerE\0";

    /// ArrayUnsigned's RTTI is COMDAT in only four objects (this one, cluster,
    /// cluster_tree, query_engine); define it so bplustree.o is not dragged in.
    #[export_name = "_ZTSN5realm13ArrayUnsignedE"]
    pub static TS_ARRAY_UNSIGNED: [u8; 24] = *b"N5realm13ArrayUnsignedE\0";
    #[export_name = "_ZTIN5realm13ArrayUnsignedE"]
    pub static TYPEINFO_ARRAY_UNSIGNED: [Slot; 3] = [
        Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_ARRAY_UNSIGNED.as_ptr()),
        Slot(&raw const TYPEINFO_NODE),
    ];

    #[export_name = "_ZTIN5realm13BPlusTreeNodeE"]
    pub static TI_NODE: [Slot; 2] = [
        Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_NODE.as_ptr()),
    ];
    #[export_name = "_ZTIN5realm13BPlusTreeLeafE"]
    pub static TI_LEAF: [Slot; 3] = [
        Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_LEAF.as_ptr()),
        Slot(TI_NODE.as_ptr().cast()),
    ];
    #[export_name = "_ZTIN5realm13BPlusTreeBaseE"]
    pub static TI_BASE: [Slot; 2] = [
        Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_BASE.as_ptr()),
    ];
    /// `__vmi_class_type_info`: flags 0, two bases — BPlusTreeNode (public, at
    /// 0) and Array (private, at 16): `offset << 8 | public(2)`.
    #[export_name = "_ZTIN5realm14BPlusTreeInnerE"]
    pub static TI_INNER: [Slot; 7] = [
        Slot((&raw const VMI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_INNER.as_ptr()),
        word(2 << 32),
        Slot(TI_NODE.as_ptr().cast()),
        word(2),
        Slot(&raw const TYPEINFO_ARRAY),
        word((IN_ARRAY as i64) << 8),
    ];

    /// Abstract classes: GCC leaves the destructor slots 0.
    #[export_name = "_ZTVN5realm13BPlusTreeNodeE"]
    pub static NODE_VTABLE: [Slot; 18] = [
        word(0),
        Slot(TI_NODE.as_ptr().cast()),
        word(0),
        word(0),
        PURE, PURE, PURE, PURE, PURE, PURE, PURE, PURE, PURE, PURE, PURE, PURE, PURE, PURE,
    ];

    #[export_name = "_ZTVN5realm13BPlusTreeLeafE"]
    pub static LEAF_VTABLE: [Slot; 18] = [
        word(0),
        Slot(TI_LEAF.as_ptr().cast()),
        word(0),
        word(0),
        f!(leaf_is_leaf),
        f!(leaf_is_compact),
        PURE,
        PURE,
        PURE,
        PURE,
        PURE,
        PURE,
        f!(leaf_bptree_insert),
        f!(leaf_bptree_access),
        f!(leaf_bptree_erase),
        f!(leaf_bptree_traverse),
        PURE,
        PURE,
    ];

    #[export_name = "_ZTVN5realm13BPlusTreeBaseE"]
    pub static BASE_VTABLE: [Slot; 11] = [
        word(0),
        Slot(TI_BASE.as_ptr().cast()),
        word(0),
        word(0),
        PURE,
        PURE,
        PURE,
        PURE,
        PURE,
        PURE,
        f!(base_replace_root),
    ];

    /// Primary (BPlusTreeNode, 16 slots) + Array-in-Inner at +0x90 (offset -16)
    /// + ArrayParent-in-Inner at +0xd0 (offset -72), as `objdump -r` shows.
    pub static INNER_VTABLE: [Slot; 32] = [
        word(0),
        Slot(TI_INNER.as_ptr().cast()),
        f!(inner_d1),
        f!(inner_d0),
        f!(inner_is_leaf),
        f!(inner_is_compact),
        f!(inner_get_ref),
        f!(inner_init_from_ref),
        f!(inner_bp_set_parent),
        f!(inner_update_parent),
        f!(inner_get_node_size),
        f!(inner_get_tree_size),
        f!(inner_bptree_insert),
        f!(inner_bptree_access),
        f!(inner_bptree_erase),
        f!(inner_bptree_traverse),
        f!(inner_move),
        f!(inner_verify),
        // 0x90: Array subobject
        word(-(IN_ARRAY as i64)),
        Slot(TI_INNER.as_ptr().cast()),
        f!(inner_thunk16_d1),
        f!(inner_thunk16_d0),
        fp(node_calc_byte_len_),
        fp(node_calc_item_count_),
        fp(array_update_child_ref_),
        fp(array_get_child_ref_),
        // 0xd0: ArrayParent subobject
        word(-(IN_PARENT as i64)),
        Slot(TI_INNER.as_ptr().cast()),
        f!(inner_thunk72_d1),
        f!(inner_thunk72_d0),
        fp(thunk56_get_child_ref_),
        fp(thunk56_update_child_ref_),
    ];

    #[export_name = "_ZTVN5realm13ArrayUnsignedE"]
    pub static ARRAY_UNSIGNED_VTABLE: [Slot; 6] = [
        word(0),
        Slot(TYPEINFO_ARRAY_UNSIGNED.as_ptr().cast()),
        f!(array_unsigned_d1),
        f!(array_unsigned_d0),
        fp(node_calc_byte_len_),
        fp(node_calc_item_count_),
    ];
}

/// `void BPlusTreeBase::init_from_ref(ref_type)` (inline in bplustree.hpp).
#[export_name = "_ZN5realm13BPlusTreeBase13init_from_refEm"]
pub unsafe extern "C-unwind" fn base_init_from_ref(this: *mut u8, r: usize) {
    let new_root = create_root_from_ref_impl(this, r);
    // new_root->bp_set_parent(m_parent, m_ndx_in_parent)
    let n = new_root.get();
    let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) = core::mem::transmute(*(*(n as *const *const *const u8)).add(0x30 / 8));
    f(n, t_parent(this), t_ndx(this));
    // m_root = std::move(new_root): the old root is deleted here.
    let old = t_root(this);
    t_set_root(this, n);
    core::mem::forget(new_root);
    if !old.is_null() {
        n_delete(old);
    }
    t_invalidate_leaf_cache(this);
    *(this.add(L::BPlusTreeBase_m_size) as *mut usize) = n_get_tree_size(t_root(this));
}
