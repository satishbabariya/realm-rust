//! `BPlusTree<int64_t>`, also known as `IntegerColumn`, as a handle for Rust code.
//!
//! The class has an inline constructor, so [`BTree::construct`] builds one in Rust
//! memory. The operations on it are those of `bpt.rs` and `bplustree.rs`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, MaybeUninit};

use crate::abi::array::{construct_array_at, ArrayCell, LocalArray};
use crate::abi::layout as L;
use crate::bplustree::{base_create, base_destroy, base_init_from_ref, Node, TreeBase, TreeRef};
use crate::bpt::{self, Tree};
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
    base: TreeBase,
    m_leaf_cache: LeafRepr,
}
const _: () = assert!(size_of::<TreeRepr>() == L::BPlusTreeInt_SIZE);
const _: () = assert!(offset_of!(TreeRepr, m_leaf_cache) == L::BPlusTreeInt_m_leaf_cache);

/// `BPlusTree<int64_t>::LeafNode`: a `BPlusTreeLeaf` and an `ArrayInteger`.
#[repr(C)]
struct LeafRepr {
    node: Node,
    array: ArrayCell,
    payload_vptr: *const u8,
}
const _: () = assert!(offset_of!(LeafRepr, node) == L::BPlusTreeInt_LeafNode_NODE_BASE);
const _: () = assert!(offset_of!(LeafRepr, array) == L::BPlusTreeInt_LeafNode_ARRAY_BASE);
const _: () = assert!(offset_of!(LeafRepr, payload_vptr) == L::BPlusTreeInt_LeafNode_PAYLOAD_BASE);

impl LeafRepr {
    /// `LeafNode(tree)`. Its destructor does nothing.
    ///
    /// # Safety
    /// `this` must point to memory for the leaf. The allocator, which is that of the tree, must
    /// outlive the leaf.
    unsafe fn construct(this: *mut Self, tree: TreeRef<'_>, alloc: *const u8) {
        // SAFETY: same contract. This fills all fields, and the address points are inside the
        // vtable.
        unsafe {
            let vtable = (&raw const LEAF_VTABLE).cast::<u8>();
            (&raw mut (*this).node).write(Node::new(vtable.add(L::BPlusTreeInt_LeafNode_VT_NODE), tree));
            construct_array_at(
                (&raw mut (*this).array).cast(),
                vtable.add(L::BPlusTreeInt_LeafNode_VT_ARRAY),
                vtable.add(L::BPlusTreeInt_LeafNode_VT_PARENT),
                alloc,
            );
            (&raw mut (*this).payload_vptr).write(vtable.add(L::BPlusTreeInt_LeafNode_VT_PAYLOAD));
        }
    }
}

/// `template <> void BPlusTree<int64_t>::split_root()`
#[export_name = "_ZN5realm9BPlusTreeIlE10split_rootEv"]
pub extern "C-unwind" fn bptree_int_split_root(this: TreeRef<'_>) {
    this.split_root(|leaf, push_leaf| {
        // SAFETY: the leaves of this tree have this class.
        let array = unsafe { &(*leaf.as_ptr().cast::<LeafRepr>()).array };
        let len = array.len();
        for begin in (0..len).step_by(REALM_MAX_BPNODE_SIZE) {
            // SAFETY: the allocator outlives the array.
            let new_leaf = unsafe { LocalArray::new(array.allocator()) };
            new_leaf.create(L::NodeHeader_type_Normal, false, 0, 0); // Throws
            for ndx in begin..len.min(begin + REALM_MAX_BPNODE_SIZE) {
                new_leaf.push(array.get(ndx)); // Throws
            }
            push_leaf(new_leaf.node_ref()); // Throws
        }
    })
}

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

    /// # Safety
    /// Needs a constructed tree.
    unsafe fn tree(&self) -> TreeRef<'_> {
        // SAFETY: same contract. The tree outlives the handle.
        unsafe { TreeRef::from_ptr(self.raw()) }
    }

    /// Inline `BPlusTree<int64_t>(Allocator&)`. The fields that C++ leaves
    /// indeterminate are zero.
    ///
    /// # Safety
    /// `alloc` must be a valid allocator. It and `buf` must outlive the handle, and
    /// nothing else may use `buf` until then.
    pub(crate) unsafe fn construct(buf: &mut MaybeUninit<TreeRepr>, alloc: *const u8) -> BTree {
        let p = buf.as_mut_ptr();
        // SAFETY: `buf` has room for the object, this fills all fields, and the address point is
        // inside the vtable.
        unsafe {
            let vptr = (&raw const TREE_VTABLE).cast::<u8>().add(L::BPlusTreeInt_VT);
            (&raw mut (*p).base).write(TreeBase::new(vptr, alloc));
            LeafRepr::construct(&raw mut (*p).m_leaf_cache, TreeRef::from_ptr(p.cast()), alloc);
        }
        BTree { p }
    }

    /// # Safety
    /// Needs a constructed tree.
    pub(crate) unsafe fn create(&self) {
        // SAFETY: same contract.
        unsafe { base_create(self.tree()) } // Throws
    }

    /// # Safety
    /// Needs a constructed tree, and `ref` must be the root of an integer tree in
    /// its allocator.
    pub(crate) unsafe fn init_from_ref(&self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { base_init_from_ref(self.tree(), r#ref) }
    }

    /// Free all nodes of the tree.
    ///
    /// # Safety
    /// Needs a constructed tree whose nodes nothing else uses.
    pub(crate) unsafe fn destroy(&self) {
        // SAFETY: same contract.
        unsafe { base_destroy(self.tree()) }
    }

    /// Inline `BPlusTreeBase::set_parent`.
    ///
    /// # Safety
    /// Needs a constructed tree. `parent` must be null, or an `ArrayParent` that
    /// outlives it.
    pub(crate) unsafe fn set_parent(&self, parent: *mut u8, ndx_in_parent: usize) {
        // SAFETY: same contract.
        unsafe { self.tree().set_parent(parent, ndx_in_parent) }
    }

    /// # Safety
    /// Needs a constructed tree.
    #[inline]
    pub(crate) unsafe fn size(&self) -> usize {
        // SAFETY: same contract.
        unsafe { self.tree().len() }
    }

    /// `m_root->get_ref()`
    ///
    /// # Safety
    /// Needs an attached tree.
    pub(crate) unsafe fn get_ref(&self) -> usize {
        // SAFETY: same contract.
        unsafe { self.tree().node_ref() }
    }

    /// # Safety
    /// Needs an attached tree with more than `n` elements.
    pub(crate) unsafe fn get(&self, n: usize) -> i64 {
        // SAFETY: same contract.
        unsafe { Tree::<I64>::from_ptr(self.raw()).get(n) }
    }

    /// # Safety
    /// Needs an attached tree with more than `n` elements.
    pub(crate) unsafe fn set(&self, n: usize, value: i64) {
        // SAFETY: same contract.
        unsafe { Tree::<I64>::from_ptr(self.raw()).set(n, value) } // Throws
    }

    /// Insert `value` at `n`, where `usize::MAX` means the end.
    ///
    /// # Safety
    /// Needs an attached tree. Unless `n` is `usize::MAX`, it must be at most the size.
    pub(crate) unsafe fn insert(&self, n: usize, value: i64) {
        // SAFETY: same contract.
        unsafe { Tree::<I64>::from_ptr(self.raw()).insert(n, value) } // Throws
    }

    /// # Safety
    /// Needs an attached tree with more than `n` elements.
    pub(crate) unsafe fn erase(&self, n: usize) {
        // SAFETY: same contract.
        unsafe { Tree::<I64>::from_ptr(self.raw()).erase(n) } // Throws
    }

    /// The index of the first `value`.
    ///
    /// # Safety
    /// Needs an attached tree.
    pub(crate) unsafe fn find_first(&self, value: i64) -> Option<usize> {
        // SAFETY: same contract.
        unsafe { Tree::<I64>::from_ptr(self.raw()).find_first(value) }
    }

    /// Call `f` with each value, in order.
    ///
    /// # Safety
    /// Needs an attached tree, which `f` must not change.
    pub(crate) unsafe fn for_all(&self, mut f: impl FnMut(i64)) {
        let visit = |value| {
            f(value);
            true
        };
        // SAFETY: same contract.
        unsafe { Tree::<I64>::from_ptr(self.raw()).for_all(visit) }
    }

    /// Inline `BPlusTree::split_if_needed`.
    ///
    /// # Safety
    /// Needs an attached tree.
    pub(crate) unsafe fn split_if_needed(&self) {
        // SAFETY: same contract.
        let tree = unsafe { self.tree() };
        while tree.root_len() > REALM_MAX_BPNODE_SIZE {
            bptree_int_split_root(tree); // Throws
        }
    }
}

impl Drop for BTree {
    fn drop(&mut self) {
        // SAFETY: the handle was made from a constructed tree that is still there.
        unsafe { bpt::tree_d1(self.raw()) }
    }
}
