//! Port of `upstream/src/realm/array_backlink.cpp`.
//!
//! `ArrayBacklink : ArrayPayload, private Array` holds one slot per object in a
//! cluster. Each slot encodes that object's incoming links:
//!
//! - `0`: no backlinks.
//! - `key << 1 | 1`: exactly one backlink, stored inline as a tagged value.
//! - an even value: the ref of a `BPlusTree<int64_t>` holding two or more keys.
//!
//! Going from one backlink to two converts the tagged value into a new tree whose
//! first element is the old key. Going from two to one destroys the tree and
//! stores the survivor as a tagged value again. Removal from a tree moves the last
//! key into the removed key's position and then erases the last position.
//!
//! The unit's own vtable, typeinfo and destructors are emitted by its callers
//! (cluster.cpp and others), so only the out-of-line methods live here.
//!
//! `BPlusTree<int64_t>` has an inline constructor, so `BTree` builds one on the
//! Rust stack with the address points and field offsets measured by the layout
//! probe. Its destructor is called as the out-of-line `~BPlusTree<long>()`.
//!
//! `CascadeState::enqueue_for_nullification` is inline in group.hpp. This object
//! was its only emitter, and only this object called it, so the port inlines it
//! into `nullify_fwd_links` and does not export it.

use crate::cxx::operator_new;
use core::mem::MaybeUninit;

use crate::abi::array::{construct_array_at, destroy_deep_ref, translate, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array_blobs_big::integer_column_add;

const NPOS: usize = usize::MAX;
const REALM_MAX_BPNODE_SIZE: usize = 1000;

#[inline]
unsafe fn arr(this: *const u8) -> ArrayPtr {
    ArrayPtr(this.add(L::ArrayBacklink_ARRAY_BASE) as *mut u8)
}

/// `this` as the `ArrayParent*` that `backlink_list.set_parent(this, ndx)` passes.
#[inline]
unsafe fn as_parent(this: *mut u8) -> *mut u8 {
    arr(this).as_array_parent()
}

// ---------------------------------------------------------------------------
// BPlusTree<int64_t> on the stack
// ---------------------------------------------------------------------------

extern "C" {
    #[link_name = "_ZTVN5realm9BPlusTreeIlEE"]
    static BPTREE_INT_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeIlE8LeafNodeE"]
    static BPTREE_INT_LEAF_VTABLE: [*const u8; 0];
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm9BPlusTreeIlED1Ev"]
    fn bptree_int_dtor(this: *mut u8);
    #[link_name = "_ZN5realm13BPlusTreeBase6createEv"]
    fn bptree_base_create(this: *mut u8);
    #[link_name = "_ZN5realm13BPlusTreeBase13init_from_refEm"]
    fn bptree_base_init_from_ref(this: *mut u8, r#ref: usize);
    #[link_name = "_ZN5realm13BPlusTreeBase7destroyEv"]
    fn bptree_base_destroy(this: *mut u8);
    #[link_name = "_ZN5realm9BPlusTreeIlE10split_rootEv"]
    fn bptree_int_split_root(this: *mut u8);
    #[link_name = "_ZNK5realm9BPlusTreeIlE3getEm"]
    fn bptree_int_get(this: *const u8, n: usize) -> i64;
    #[link_name = "_ZNK5realm9BPlusTreeIlE12get_uncachedEm"]
    fn bptree_int_get_uncached(this: *const u8, n: usize) -> i64;
    #[link_name = "_ZN5realm13BPlusTreeBase12bptree_eraseEmNS_4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEE"]
    fn bptree_erase(this: *mut u8, n: usize, obj: *mut u8, cb: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) -> usize);
}

extern "C" {
    #[link_name = "_ZN5realm13BPlusTreeBase16size_from_headerEPKc"]
    fn bptree_size_from_header(header: *const u8) -> usize;
}

/// Leaf array of a `BPlusTree<int64_t>::LeafNode`, given the node as a
/// `BPlusTreeNode*`.
#[inline]
unsafe fn leaf_array(node: *mut u8) -> ArrayPtr {
    ArrayPtr(node.sub(L::BPlusTreeInt_LeafNode_NODE_BASE).add(L::BPlusTreeInt_LeafNode_ARRAY_BASE))
}

/// Virtual call on a `BPlusTreeNode*`: function pointer at byte offset `slot`.
#[inline]
unsafe fn vfn(node: *mut u8, slot: usize) -> *const u8 {
    let vt = *(node as *const *const u8);
    *(vt.add(slot) as *const *const u8)
}

/// `BPlusTree<int64_t>` living in Rust stack memory. Never moved after
/// construction: the leaf cache stores the tree's address in `m_tree`.
#[repr(C, align(16))]
pub(crate) struct BTreeBuf([u8; L::BPlusTreeInt_SIZE]);

pub(crate) struct BTree {
    p: *mut u8,
}

impl BTree {
    /// A handle on a tree that lives elsewhere (wrap it in `ManuallyDrop`
    /// unless this handle owns it).
    #[inline]
    pub(crate) unsafe fn from_raw(p: *mut u8) -> BTree {
        BTree { p }
    }

    #[inline]
    pub(crate) fn raw(&self) -> *mut u8 {
        self.p
    }

    /// Inline `BPlusTree::insert(n, value)`.
    pub(crate) unsafe fn insert(&self, n: usize, value: i64) {
        crate::array_blobs_big::integer_column_insert(self.p, n, value);
    }

    /// Inline `BPlusTree::for_all(callback)` with a `void` callback:
    /// `m_root->bptree_traverse(...)` visiting every leaf in order.
    pub(crate) unsafe fn for_all<F: FnMut(i64)>(&self, mut f: F) {
        unsafe extern "C-unwind" fn cb<F: FnMut(i64)>(obj: *mut u8, node: *mut u8, _offset: usize) -> u32 {
            let f = &mut *(obj as *mut F);
            let leaf = leaf_array(node);
            let sz = leaf.size();
            for i in 0..sz {
                f(leaf.get(i));
            }
            0 // IteratorControl::AdvanceToNext
        }
        let root = self.root();
        let t: unsafe extern "C-unwind" fn(*mut u8, *mut u8, unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) -> u32) -> bool =
            core::mem::transmute(vfn(root, L::BPlusTreeNode_bptree_traverse_VSLOT));
        t(root, (&mut f as *mut F).cast(), cb::<F>);
    }

    /// Inline `BPlusTree<int64_t>(Allocator&)`: BPlusTreeBase(alloc) (cached
    /// leaf range invalidated to -1/-1), then `m_leaf_cache(this)`, a LeafNode =
    /// BPlusTreeLeaf(tree) + ArrayInteger(alloc).
    pub(crate) unsafe fn construct(buf: &mut MaybeUninit<BTreeBuf>, alloc: *const u8) -> BTree {
        let p = buf.as_mut_ptr() as *mut u8;
        core::ptr::write_bytes(p, 0, L::BPlusTreeInt_SIZE);
        let vt = (&raw const BPTREE_INT_VTABLE).cast::<u8>();
        let lvt = (&raw const BPTREE_INT_LEAF_VTABLE).cast::<u8>();
        *(p as *mut *const u8) = vt.add(L::BPlusTreeInt_VT);
        *(p.add(L::BPlusTreeBase_m_alloc) as *mut *const u8) = alloc;
        *(p.add(L::BPlusTreeBase_m_cached_leaf_begin) as *mut usize) = usize::MAX;
        *(p.add(L::BPlusTreeBase_m_cached_leaf_end) as *mut usize) = usize::MAX;
        let leaf = p.add(L::BPlusTreeInt_m_leaf_cache);
        *(leaf.add(L::BPlusTreeInt_LeafNode_NODE_BASE) as *mut *const u8) = lvt.add(L::BPlusTreeInt_LeafNode_VT_NODE);
        *(leaf.add(L::BPlusTreeInt_LeafNode_NODE_BASE + L::BPlusTreeNode_m_tree) as *mut *mut u8) = p;
        construct_array_at(
            leaf.add(L::BPlusTreeInt_LeafNode_ARRAY_BASE),
            lvt.add(L::BPlusTreeInt_LeafNode_VT_ARRAY),
            lvt.add(L::BPlusTreeInt_LeafNode_VT_PARENT),
            alloc,
        );
        *(leaf.add(L::BPlusTreeInt_LeafNode_PAYLOAD_BASE) as *mut *const u8) = lvt.add(L::BPlusTreeInt_LeafNode_VT_PAYLOAD);
        BTree { p }
    }

    #[inline]
    pub(crate) unsafe fn root(&self) -> *mut u8 {
        *(self.p.add(L::BPlusTreeBase_m_root) as *const *mut u8)
    }

    #[inline]
    pub(crate) unsafe fn size(&self) -> usize {
        *(self.p.add(L::BPlusTreeBase_m_size) as *const usize)
    }

    pub(crate) unsafe fn create(&self) {
        bptree_base_create(self.p);
    }

    pub(crate) unsafe fn init_from_ref(&self, r#ref: usize) {
        bptree_base_init_from_ref(self.p, r#ref);
    }

    /// `m_root->get_ref()` (virtual).
    pub(crate) unsafe fn get_ref(&self) -> usize {
        let root = self.root();
        let f: unsafe extern "C-unwind" fn(*mut u8) -> usize =
            core::mem::transmute(vfn(root, L::BPlusTreeNode_get_ref_VSLOT));
        f(root)
    }

    /// Inline `BPlusTreeBase::set_parent`.
    pub(crate) unsafe fn set_parent(&self, parent: *mut u8, ndx_in_parent: usize) {
        *(self.p.add(L::BPlusTreeBase_m_parent) as *mut *mut u8) = parent;
        *(self.p.add(L::BPlusTreeBase_m_ndx_in_parent) as *mut usize) = ndx_in_parent;
        let root = self.root();
        if !root.is_null() {
            let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) =
                core::mem::transmute(vfn(root, L::BPlusTreeNode_bp_set_parent_VSLOT));
            f(root, parent, ndx_in_parent);
        }
    }

    /// Inline `BPlusTree::split_if_needed`.
    pub(crate) unsafe fn split_if_needed(&self) {
        loop {
            let root = self.root();
            let f: unsafe extern "C-unwind" fn(*mut u8) -> usize =
                core::mem::transmute(vfn(root, L::BPlusTreeNode_get_node_size_VSLOT));
            if f(root) <= REALM_MAX_BPNODE_SIZE {
                break;
            }
            bptree_int_split_root(self.p);
        }
    }

    /// Inline `BPlusTree::add(value)` → `insert(npos, value)`.
    pub(crate) unsafe fn add(&self, value: i64) {
        integer_column_add(self.p, value);
    }

    /// Inline `BPlusTree::get(n)`, as the out-of-line copy other objects emit.
    pub(crate) unsafe fn get(&self, n: usize) -> i64 {
        bptree_int_get(self.p, n)
    }

    /// Inline `BPlusTree::get(n)` written out the way `nullify_fwd_links`
    /// inlines it: the cached leaf when `n` is in its range, else
    /// `get_uncached`.
    pub(crate) unsafe fn get_inline(&self, n: usize) -> i64 {
        let b = *(self.p.add(L::BPlusTreeBase_m_cached_leaf_begin) as *const usize);
        let e = *(self.p.add(L::BPlusTreeBase_m_cached_leaf_end) as *const usize);
        if b <= n && n < e {
            ArrayPtr(self.p.add(L::BPlusTreeInt_m_leaf_cache + L::BPlusTreeInt_LeafNode_ARRAY_BASE)).get(n - b)
        } else {
            bptree_int_get_uncached(self.p, n)
        }
    }

    /// Inline `BPlusTree::set(n, value)`: `m_root->bptree_access(n, func)`.
    pub(crate) unsafe fn set(&self, n: usize, value: i64) {
        let mut v = value;
        let root = self.root();
        let f: unsafe extern "C-unwind" fn(*mut u8, usize, *mut u8, unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize)) =
            core::mem::transmute(vfn(root, L::BPlusTreeNode_bptree_access_VSLOT));
        f(root, n, (&mut v as *mut i64).cast(), set_cb);
    }

    /// Inline `BPlusTree::erase(n)`: `bptree_erase(n, func); m_size--`.
    pub(crate) unsafe fn erase(&self, n: usize) {
        bptree_erase(self.p, n, core::ptr::null_mut(), erase_cb);
        *(self.p.add(L::BPlusTreeBase_m_size) as *mut usize) -= 1;
    }

    /// Inline `BPlusTree::find_first(value)`: `m_root->bptree_traverse(func)`.
    pub(crate) unsafe fn find_first(&self, value: i64) -> usize {
        let mut cap = FindFirst { result: NPOS, value };
        let root = self.root();
        let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) -> u32) -> bool =
            core::mem::transmute(vfn(root, L::BPlusTreeNode_bptree_traverse_VSLOT));
        f(root, (&mut cap as *mut FindFirst).cast(), find_first_cb);
        cap.result
    }

    pub(crate) unsafe fn destroy(&self) {
        bptree_base_destroy(self.p);
    }
}

impl Drop for BTree {
    fn drop(&mut self) {
        unsafe { bptree_int_dtor(self.p) }
    }
}

/// Lambda in `BPlusTree<int64_t>::set`: `leaf->set(ndx, value)`.
unsafe extern "C-unwind" fn set_cb(obj: *mut u8, node: *mut u8, ndx: usize) {
    leaf_array(node).set(ndx, *(obj as *const i64));
}

/// Lambda in `BPlusTree<int64_t>::erase`:
/// `leaf->LeafArray::erase(ndx); return leaf->size();`
unsafe extern "C-unwind" fn erase_cb(_obj: *mut u8, node: *mut u8, ndx: usize) -> usize {
    let leaf = leaf_array(node);
    leaf.erase(ndx);
    leaf.size()
}

#[repr(C)]
struct FindFirst {
    result: usize,
    value: i64,
}

/// Lambda in `BPlusTree<int64_t>::find_first`. Returns `IteratorControl`
/// (`AdvanceToNext` = 0, `Stop` = 1).
unsafe extern "C-unwind" fn find_first_cb(obj: *mut u8, node: *mut u8, offset: usize) -> u32 {
    let cap = &mut *(obj as *mut FindFirst);
    let leaf = leaf_array(node);
    let sz = leaf.size();
    let i = leaf.find_first(cap.value, 0, sz);
    if i < sz {
        cap.result = i + offset;
        return 1;
    }
    0
}

// ---------------------------------------------------------------------------
// ArrayBacklink
// ---------------------------------------------------------------------------

/// `void ArrayBacklink::add(size_t ndx, ObjKey key)`
#[export_name = "_ZN5realm13ArrayBacklink3addEmNS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn add(this: *mut u8, ndx: usize, key: i64) {
    let a = arr(this);
    let value = a.get(ndx) as u64;

    // A backlink list of size 1 is stored as a single non-ref column value.
    if value == 0 {
        a.set(ndx, key << 1 | 1);
        return;
    }

    let mut buf = MaybeUninit::uninit();
    let list = BTree::construct(&mut buf, a.alloc_ptr());
    if value & 1 != 0 {
        // 1 → 2: create the tree, store its ref, then the old key.
        list.create();
        a.set_as_ref(ndx, list.get_ref());
        list.add((value >> 1) as i64);
    } else {
        list.init_from_ref(value as usize);
        list.set_parent(as_parent(this), ndx);
        list.split_if_needed();
    }
    list.add(key);
}

/// `bool ArrayBacklink::remove(size_t ndx, ObjKey key)` — true if the last
/// backlink was removed.
#[export_name = "_ZN5realm13ArrayBacklink6removeEmNS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn remove(this: *mut u8, ndx: usize, key: i64) -> bool {
    let a = arr(this);
    let value = a.get(ndx) as u64;
    if value == 0 {
        return true;
    }

    if value & 1 != 0 {
        if (value >> 1) as i64 == key {
            a.set(ndx, 0);
            return true;
        }
        return false;
    }

    let mut buf = MaybeUninit::uninit();
    let list = BTree::construct(&mut buf, a.alloc_ptr());
    list.init_from_ref(value as usize);
    list.set_parent(as_parent(this), ndx);
    list.split_if_needed();

    let last_ndx = list.size().wrapping_sub(1);
    let backlink_ndx = list.find_first(key);
    if backlink_ndx != NPOS {
        if backlink_ndx != last_ndx {
            list.set(backlink_ndx, list.get(last_ndx));
        }
        list.erase(last_ndx);
    }

    // One backlink left: inline it as a tagged value.
    if last_ndx == 1 {
        let key_value = list.get(0) as u64;
        list.destroy();
        a.set(ndx, (key_value << 1 | 1) as i64);
    }
    false
}

/// `void ArrayBacklink::erase(size_t ndx)`
#[export_name = "_ZN5realm13ArrayBacklink5eraseEm"]
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    let a = arr(this);
    let value = a.get(ndx) as u64;
    if value != 0 && value & 1 == 0 {
        destroy_deep_ref(value as usize, a.alloc_ptr());
    }
    a.erase(ndx);
}

/// `size_t ArrayBacklink::get_backlink_count(size_t ndx) const`
#[export_name = "_ZNK5realm13ArrayBacklink18get_backlink_countEm"]
pub unsafe extern "C" fn get_backlink_count(this: *const u8, ndx: usize) -> usize {
    let a = arr(this);
    let value = a.get(ndx) as u64;
    if value == 0 {
        return 0;
    }
    if value & 1 != 0 {
        return 1;
    }
    let mem = MemRef { addr: translate(a.alloc_ptr(), value as usize), r#ref: value as usize };
    bptree_size_from_header(mem.addr)
}

/// `ObjKey ArrayBacklink::get_backlink(size_t ndx, size_t index) const`
#[export_name = "_ZNK5realm13ArrayBacklink12get_backlinkEmm"]
pub unsafe extern "C-unwind" fn get_backlink(this: *const u8, ndx: usize, index: usize) -> i64 {
    let a = arr(this);
    let value = a.get(ndx) as u64;
    if value & 1 != 0 {
        return (value >> 1) as i64;
    }
    let mut buf = MaybeUninit::uninit();
    let list = BTree::construct(&mut buf, a.alloc_ptr());
    list.init_from_ref(value as usize);
    list.get(index)
}

/// `void ArrayBacklink::verify() const` — empty without `REALM_DEBUG`.
#[export_name = "_ZNK5realm13ArrayBacklink6verifyEv"]
pub extern "C" fn verify(_this: *const u8) {}

/// `bool ArrayBacklink::verify_backlink(size_t, int64_t)` — `return true`
/// without `REALM_DEBUG`.
#[export_name = "_ZN5realm13ArrayBacklink15verify_backlinkEml"]
pub extern "C" fn verify_backlink(_this: *mut u8, _ndx: usize, _link: i64) -> bool {
    true
}

// ---------------------------------------------------------------------------
// nullify_fwd_links
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct TableRef {
    table: *mut u8,
    instance_version: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ObjLink {
    obj_key: i64,
    table_key: u32,
}
const _: () = assert!(core::mem::size_of::<ObjLink>() == 16 && L::ObjLink_m_obj_key == 0 && L::ObjLink_m_table_key == 8);

#[repr(C)]
struct ClusterState {
    split_key: i64,
    mem: MemRef,
    index: usize,
}
const _: () = assert!(
    core::mem::size_of::<ClusterState>() == L::ClusterNodeState_SIZE
        && core::mem::offset_of!(ClusterState, mem) == L::ClusterNodeState_mem
        && core::mem::offset_of!(ClusterState, index) == L::ClusterNodeState_index
);

#[repr(C)]
#[derive(Clone, Copy)]
struct Link {
    origin_table: u32,
    origin_col_key: i64,
    origin_key: i64,
    old_target_link: ObjLink,
}
const _: () = assert!(
    core::mem::size_of::<Link>() == L::CascadeLink_SIZE
        && core::mem::offset_of!(Link, origin_table) == L::CascadeLink_origin_table
        && core::mem::offset_of!(Link, origin_col_key) == L::CascadeLink_origin_col_key
        && core::mem::offset_of!(Link, origin_key) == L::CascadeLink_origin_key
        && core::mem::offset_of!(Link, old_target_link) == L::CascadeLink_old_target_link
);

extern "C-unwind" {
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZNK5realm11ClusterNode16get_owning_tableEv"]
    fn cluster_get_owning_table(cluster: *const u8) -> *const u8;
    #[link_name = "_ZNK5realm7Cluster11get_col_keyEm"]
    fn cluster_get_col_key(cluster: *const u8, ndx_in_parent: usize) -> i64;
    #[link_name = "_ZNK5realm5Table18get_opposite_tableENS_6ColKeyE"]
    fn table_get_opposite_table(table: *const u8, col: i64) -> TableRef;
    #[link_name = "_ZNK5realm5Table19get_opposite_columnENS_6ColKeyE"]
    fn table_get_opposite_column(table: *const u8, col: i64) -> i64;
    #[link_name = "_ZNK5realm8TableRefdeEv"]
    fn tableref_deref(r: *const TableRef) -> *mut u8;
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZNK5realm11ClusterTree7try_getENS_6ObjKeyE"]
    fn cluster_tree_try_get(tree: *const u8, key: i64) -> ClusterState;
    #[link_name = "_ZNK5realm11ClusterTree13get_table_refEv"]
    fn cluster_tree_get_table_ref(tree: *const u8) -> TableRef;
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZN5realm3ObjC1ENS_8TableRefENS_6MemRefENS_6ObjKeyEm"]
    fn obj_ctor(this: *mut u8, table: TableRef, mem: MemRef, key: i64, row_ndx: usize);
    #[link_name = "_ZNO5realm3Obj12nullify_linkENS_6ColKeyENS_7ObjLinkE"]
    fn obj_nullify_link(this: *mut u8, col: i64, target: ObjLink);
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(msg: *const u8) -> !;
}

// Declared "C" like every other module's declaration of these symbols.
extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
}

#[inline]
unsafe fn table_key(table: *const u8) -> u32 {
    *(table.add(L::Table_m_key) as *const u32)
}

/// Inline `ClusterNode::get_real_key(ndx)`:
/// `(m_keys.is_attached() ? m_keys.get(ndx) : ndx) + m_offset`.
unsafe fn cluster_get_real_key(cluster: *mut u8, ndx: usize) -> i64 {
    let keys = ArrayPtr(cluster.add(L::ClusterNode_m_keys));
    let k = if keys.is_attached() { crate::array_unsigned::get(keys.0, ndx) } else { ndx as u64 };
    k.wrapping_add(*(cluster.add(L::ClusterNode_m_offset) as *const u64)) as i64
}

/// `std::vector<CascadeState::Link>::push_back` (libstdc++: double the
/// capacity, at least 1, capped at max_size()).
unsafe fn push_link(vec: *mut u8, link: Link) {
    let begin = vec as *mut *mut Link;
    let end = vec.add(8) as *mut *mut Link;
    let cap = vec.add(16) as *mut *mut Link;
    if *end != *cap {
        (*end).write(link);
        *end = (*end).add(1);
        return;
    }
    const MAX: usize = isize::MAX as usize / core::mem::size_of::<Link>();
    let old_begin = *begin;
    let len = (*end).offset_from(old_begin) as usize;
    if len == MAX {
        throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
    }
    let mut new_len = len + if len == 0 { 1 } else { len };
    if new_len < len || new_len > MAX {
        new_len = MAX;
    }
    let new_begin = operator_new(new_len * core::mem::size_of::<Link>()) as *mut Link;
    new_begin.add(len).write(link);
    core::ptr::copy_nonoverlapping(old_begin, new_begin, len);
    if !old_begin.is_null() {
        operator_delete(old_begin.cast(), ((*cap) as usize) - (old_begin as usize));
    }
    *begin = new_begin;
    *end = new_begin.add(len + 1);
    *cap = new_begin.add(new_len);
}

/// Inline `CascadeState::enqueue_for_nullification(Table& src_table, ColKey,
/// ObjKey origin_key, ObjLink target_link)`.
unsafe fn enqueue_for_nullification(state: *mut u8, src_table: *mut u8, src_col_key: i64, origin_key: i64, target: ObjLink) {
    let group = *(state.add(L::CascadeState_m_group) as *const *const u8);
    let has_handler = !group.is_null() && !(*(group.add(L::Group_m_notify_handler_impl) as *const *const u8)).is_null();
    if !has_handler {
        // `if (Obj obj = src_table.try_get_object(origin_key)) std::move(obj).nullify_link(...)`
        let tree = src_table.add(L::Table_m_clusters);
        let st = cluster_tree_try_get(tree, origin_key);
        if st.index == NPOS {
            return;
        }
        let tref = cluster_tree_get_table_ref(tree);
        let mut obj = MaybeUninit::<[u64; L::Obj_SIZE / 8]>::uninit();
        let o = obj.as_mut_ptr() as *mut u8;
        obj_ctor(o, tref, st.mem, origin_key, st.index);
        if !(*(o.add(L::Obj_m_table) as *const *const u8)).is_null() {
            obj_nullify_link(o, src_col_key, target);
        }
        return;
    }
    push_link(
        state.add(L::CascadeState_m_to_be_nullified),
        Link { origin_table: table_key(src_table), origin_col_key: src_col_key, origin_key, old_target_link: target },
    );
}

/// `void ArrayBacklink::nullify_fwd_links(size_t ndx, CascadeState& state)`
#[export_name = "_ZN5realm13ArrayBacklink17nullify_fwd_linksEmRNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn nullify_fwd_links(this: *mut u8, ndx: usize, state: *mut u8) {
    let a = arr(this);
    let value = a.get(ndx) as u64;
    if value == 0 {
        return;
    }

    // The parent is the Cluster (as an ArrayParent*).
    let cluster = a.parent().sub(L::Cluster_ARRAYPARENT_BASE);
    let target_table = cluster_get_owning_table(cluster);
    let target_col_key = cluster_get_col_key(cluster, a.ndx_in_parent());
    let target_key = cluster_get_real_key(cluster, ndx);

    let source_table = table_get_opposite_table(target_table, target_col_key);
    let src_col_key = table_get_opposite_column(target_table, target_col_key);
    let target = ObjLink { obj_key: target_key, table_key: table_key(target_table) };

    if value & 1 != 0 {
        let src = tableref_deref(&source_table);
        enqueue_for_nullification(state, src, src_col_key, (value >> 1) as i64, target);
        return;
    }

    let mut buf = MaybeUninit::uninit();
    let list = BTree::construct(&mut buf, a.alloc_ptr());
    list.init_from_ref(value as usize);
    let sz = list.size();
    for i in 0..sz {
        let origin = list.get_inline(i);
        let src = tableref_deref(&source_table);
        enqueue_for_nullification(state, src, src_col_key, origin, target);
    }
}
