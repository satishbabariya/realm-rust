//! `BPlusTree<int64_t>`, also known as `IntegerColumn`, as a handle for Rust code.
//!
//! The class has an inline constructor, so [`BTree::construct`] builds one in Rust
//! memory. The operations on it are those of `bpt.rs` and `bplustree.rs`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, MaybeUninit};

use crate::abi::array::{construct_array_at, ArrayRepr};
use crate::abi::layout as L;
use crate::bplustree::{
    base_create, base_destroy, base_init_from_ref, bptree_int_split_root, n_bp_set_parent, n_get_node_size, n_get_ref,
};
use crate::bpt;
use crate::collection_parent::elem::I64;

const REALM_MAX_BPNODE_SIZE: usize = 1000;

extern "C" {
    #[link_name = "_ZTVN5realm9BPlusTreeIlEE"]
    static TREE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeIlE8LeafNodeE"]
    static LEAF_VTABLE: [*const u8; 0];
}

/// The memory of a `BPlusTree<int64_t>`. It must not move after construction: the
/// leaf cache holds the tree's address.
#[repr(C)]
pub(crate) struct TreeRepr {
    vptr: *const u8,
    m_root: *mut u8,
    m_alloc: *const u8,
    m_parent: *mut u8,
    m_ndx_in_parent: usize,
    m_size: usize,
    m_cached_leaf_begin: usize,
    m_cached_leaf_end: usize,
    m_leaf_cache: LeafRepr,
}
const _: () = assert!(size_of::<TreeRepr>() == L::BPlusTreeInt_SIZE);
const _: () = assert!(offset_of!(TreeRepr, m_root) == L::BPlusTreeBase_m_root);
const _: () = assert!(offset_of!(TreeRepr, m_alloc) == L::BPlusTreeBase_m_alloc);
const _: () = assert!(offset_of!(TreeRepr, m_parent) == L::BPlusTreeBase_m_parent);
const _: () = assert!(offset_of!(TreeRepr, m_ndx_in_parent) == L::BPlusTreeBase_m_ndx_in_parent);
const _: () = assert!(offset_of!(TreeRepr, m_size) == L::BPlusTreeBase_m_size);
const _: () = assert!(offset_of!(TreeRepr, m_cached_leaf_begin) == L::BPlusTreeBase_m_cached_leaf_begin);
const _: () = assert!(offset_of!(TreeRepr, m_cached_leaf_end) == L::BPlusTreeBase_m_cached_leaf_end);
const _: () = assert!(offset_of!(TreeRepr, m_leaf_cache) == L::BPlusTreeInt_m_leaf_cache);

/// `BPlusTree<int64_t>::LeafNode`: a `BPlusTreeLeaf` and an `ArrayInteger`.
#[repr(C)]
struct LeafRepr {
    node_vptr: *const u8,
    m_tree: *mut TreeRepr,
    array: ArrayRepr,
    payload_vptr: *const u8,
}
const _: () = assert!(offset_of!(LeafRepr, node_vptr) == L::BPlusTreeInt_LeafNode_NODE_BASE);
const _: () = assert!(offset_of!(LeafRepr, m_tree) == L::BPlusTreeNode_m_tree);
const _: () = assert!(offset_of!(LeafRepr, array) == L::BPlusTreeInt_LeafNode_ARRAY_BASE);
const _: () = assert!(offset_of!(LeafRepr, payload_vptr) == L::BPlusTreeInt_LeafNode_PAYLOAD_BASE);

/// An owned `BPlusTree<int64_t>`: dropping it runs the destructor.
///
/// It is **constructed** once its constructor has run and until its memory moves or
/// goes away. It is **attached** when it also has a root, which is after [`create`]
/// or [`init_from_ref`] and until [`destroy`]. A change needs a valid or null parent.
///
/// [`create`]: BTree::create
/// [`init_from_ref`]: BTree::init_from_ref
/// [`destroy`]: BTree::destroy
pub(crate) struct BTree {
    p: *mut TreeRepr,
}

impl BTree {
    /// A handle on a tree that lives elsewhere. Wrap it in `ManuallyDrop` unless the
    /// handle is to destroy the tree.
    ///
    /// # Safety
    /// `p` must point to a constructed tree that outlives the handle.
    #[inline]
    pub(crate) unsafe fn from_raw(p: *mut u8) -> BTree {
        BTree { p: p.cast() }
    }

    #[inline]
    pub(crate) fn raw(&self) -> *mut u8 {
        self.p.cast()
    }

    /// Inline `BPlusTree<int64_t>(Allocator&)`. The fields that C++ leaves
    /// indeterminate are zero.
    ///
    /// # Safety
    /// `alloc` must be a valid allocator. It and `buf` must outlive the handle, and
    /// nothing else may use `buf` until then.
    pub(crate) unsafe fn construct(buf: &mut MaybeUninit<TreeRepr>, alloc: *const u8) -> BTree {
        let p = buf.as_mut_ptr();
        // SAFETY: `buf` has room for the object, zero is a valid value for each of its
        // fields, and the address points are inside the vtables.
        unsafe {
            p.write_bytes(0, 1);
            let vtable = (&raw const TREE_VTABLE).cast::<u8>();
            let leaf_vtable = (&raw const LEAF_VTABLE).cast::<u8>();
            (*p).vptr = vtable.add(L::BPlusTreeInt_VT);
            (*p).m_alloc = alloc;
            (*p).m_cached_leaf_begin = usize::MAX;
            (*p).m_cached_leaf_end = usize::MAX;
            let leaf = &raw mut (*p).m_leaf_cache;
            (*leaf).node_vptr = leaf_vtable.add(L::BPlusTreeInt_LeafNode_VT_NODE);
            (*leaf).m_tree = p;
            construct_array_at(
                (&raw mut (*leaf).array).cast(),
                leaf_vtable.add(L::BPlusTreeInt_LeafNode_VT_ARRAY),
                leaf_vtable.add(L::BPlusTreeInt_LeafNode_VT_PARENT),
                alloc,
            );
            (*leaf).payload_vptr = leaf_vtable.add(L::BPlusTreeInt_LeafNode_VT_PAYLOAD);
        }
        BTree { p }
    }

    /// # Safety
    /// Needs a constructed tree.
    pub(crate) unsafe fn create(&self) {
        // SAFETY: same contract.
        unsafe { base_create(self.raw()) } // Throws
    }

    /// # Safety
    /// Needs a constructed tree, and `ref` must be the root of an integer tree in
    /// its allocator.
    pub(crate) unsafe fn init_from_ref(&self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { base_init_from_ref(self.raw(), r#ref) }
    }

    /// Free all nodes of the tree.
    ///
    /// # Safety
    /// Needs a constructed tree whose nodes nothing else uses.
    pub(crate) unsafe fn destroy(&self) {
        // SAFETY: same contract.
        unsafe { base_destroy(self.raw()) }
    }

    /// Inline `BPlusTreeBase::set_parent`.
    ///
    /// # Safety
    /// Needs a constructed tree. `parent` must be null, or an `ArrayParent` that
    /// outlives it.
    pub(crate) unsafe fn set_parent(&self, parent: *mut u8, ndx_in_parent: usize) {
        // SAFETY: a root that is not null is a live node.
        unsafe {
            (*self.p).m_parent = parent;
            (*self.p).m_ndx_in_parent = ndx_in_parent;
            let root = (*self.p).m_root;
            if !root.is_null() {
                n_bp_set_parent(root, parent, ndx_in_parent);
            }
        }
    }

    /// # Safety
    /// Needs a constructed tree.
    #[inline]
    pub(crate) unsafe fn size(&self) -> usize {
        // SAFETY: same contract.
        unsafe { (*self.p).m_size }
    }

    /// `m_root->get_ref()`
    ///
    /// # Safety
    /// Needs an attached tree.
    pub(crate) unsafe fn get_ref(&self) -> usize {
        // SAFETY: an attached tree has a live root.
        unsafe { n_get_ref((*self.p).m_root) }
    }

    /// # Safety
    /// Needs an attached tree with more than `n` elements.
    pub(crate) unsafe fn get(&self, n: usize) -> i64 {
        // SAFETY: same contract.
        unsafe { bpt::get::<I64>(self.raw(), n) }
    }

    /// # Safety
    /// Needs an attached tree with more than `n` elements.
    pub(crate) unsafe fn set(&self, n: usize, value: i64) {
        // SAFETY: same contract.
        unsafe { bpt::set::<I64>(self.raw(), n, value) } // Throws
    }

    /// Insert `value` at `n`, where `usize::MAX` means the end.
    ///
    /// # Safety
    /// Needs an attached tree. Unless `n` is `usize::MAX`, it must be at most the size.
    pub(crate) unsafe fn insert(&self, n: usize, value: i64) {
        // SAFETY: same contract.
        unsafe { bpt::insert::<I64>(self.raw(), n, value) } // Throws
    }

    /// # Safety
    /// Needs an attached tree with more than `n` elements.
    pub(crate) unsafe fn erase(&self, n: usize) {
        // SAFETY: same contract.
        unsafe { bpt::erase::<I64>(self.raw(), n) } // Throws
    }

    /// The index of the first `value`.
    ///
    /// # Safety
    /// Needs an attached tree.
    pub(crate) unsafe fn find_first(&self, value: i64) -> Option<usize> {
        // SAFETY: same contract.
        let ndx = unsafe { bpt::find_first::<I64>(self.raw(), value) };
        (ndx != usize::MAX).then_some(ndx)
    }

    /// Call `f` with each value, in order.
    ///
    /// # Safety
    /// Needs an attached tree, which `f` must not change.
    pub(crate) unsafe fn for_all(&self, mut f: impl FnMut(i64)) {
        let mut visit = |value| {
            f(value);
            true
        };
        // SAFETY: same contract.
        unsafe { bpt::for_all::<I64>(self.raw(), &mut visit) }
    }

    /// Inline `BPlusTree::split_if_needed`.
    ///
    /// # Safety
    /// Needs an attached tree.
    pub(crate) unsafe fn split_if_needed(&self) {
        // SAFETY: an attached tree has a live root, also after each split.
        unsafe {
            while n_get_node_size((*self.p).m_root) > REALM_MAX_BPNODE_SIZE {
                bptree_int_split_root(self.raw()); // Throws
            }
        }
    }
}

impl Drop for BTree {
    fn drop(&mut self) {
        // SAFETY: the handle was made from a constructed tree that is still there.
        unsafe { bpt::tree_d1(self.raw()) }
    }
}
