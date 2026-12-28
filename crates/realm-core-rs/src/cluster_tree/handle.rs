//! `ClusterTree` as a type, for the code that uses one through its public members.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use core::marker::PhantomData;
use core::mem::{offset_of, MaybeUninit};
use core::ptr::null_mut;

use super::{
    iterator_arrow, iterator_c1, iterator_inc, tree_c1, tree_clear, tree_enumerate_string_column, tree_erase, tree_get_table_ref, tree_init_from_parent, tree_insert, tree_is_valid,
    tree_nullify_incoming_links, tree_traverse, tree_try_get, tree_update, tree_update_from_parent,
};
use crate::abi::array::{vtable_fn, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::cluster::{cluster_init_leaf, cluster_node_size, cluster_tree_get, get_real_key};
use crate::cxx::{operator_delete, operator_new};
use crate::libstdcxx::StdVec;
use crate::obj::{CascadeState, Obj, State};
use crate::table::Table;

/// A C++ `ClusterTree`: the objects of a table, or its tombstones.
///
/// A reference to one is a promise that it is constructed, that its table is alive, and that it
/// is attached if the table is. Objects in it can change while a shared reference exists, so all
/// of its fields are cells. It must stay in place.
#[repr(C)]
pub struct ClusterTree {
    vptr: Cell<*const u8>,
    alloc: Cell<*mut u8>,
    owner: Cell<*mut Table>,
    top_position: Cell<usize>,
    /// It owns the root. Null if the tree is not attached.
    root: Cell<*mut u8>,
    size: Cell<usize>,
}
const _: () = {
    assert!(size_of::<ClusterTree>() == super::CT_SIZE);
    assert!(offset_of!(ClusterTree, alloc) == super::CT_M_ALLOC);
    assert!(offset_of!(ClusterTree, owner) == super::CT_M_OWNER);
    assert!(offset_of!(ClusterTree, top_position) == super::CT_M_TOP_POSITION);
    assert!(offset_of!(ClusterTree, root) == L::ClusterTree_m_root);
    assert!(offset_of!(ClusterTree, size) == L::ClusterTree_m_size);
};

/// `FieldValue`: a column, its value, and whether that is the default.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FieldValue {
    pub(crate) col_key: i64,
    pub(crate) value: Mixed,
    pub(crate) is_default: bool,
}
const _: () = {
    assert!(size_of::<FieldValue>() == super::FV_SIZE);
    assert!(offset_of!(FieldValue, col_key) == super::FV_COL_KEY);
    assert!(offset_of!(FieldValue, value) == super::FV_VALUE);
    assert!(offset_of!(FieldValue, is_default) == super::FV_IS_DEFAULT);
};

/// Whether a traversal goes on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Next = 0,
    Stop = 1,
}

impl ClusterTree {
    /// `ClusterTree(owner, alloc, top_position)`. The table is its own allocator.
    ///
    /// # Safety
    /// `this` must be writable, and `owner` a table that outlives the tree.
    pub(crate) unsafe fn construct(this: *mut Self, owner: *mut Table, top_position: usize) {
        // SAFETY: same contract.
        unsafe { tree_c1(this.cast(), owner.cast(), owner.cast(), top_position) }
    }

    /// `std::make_unique<ClusterTree>(owner, alloc, top_position)`
    ///
    /// # Safety
    /// `owner` must be a table that outlives the tree. The caller then owns the tree.
    pub(crate) unsafe fn new(owner: *mut Table, top_position: usize) -> *mut Self {
        // SAFETY: same contract. The storage has the size of a tree.
        unsafe {
            let this = operator_new(size_of::<Self>()).cast::<Self>(); // Throws
            Self::construct(this, owner, top_position);
            this
        }
    }

    /// `delete this`
    ///
    /// # Safety
    /// `this` must be from [`Self::new`], and is not used again.
    pub(crate) unsafe fn delete(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            super::tree_d1(this.cast());
            operator_delete(this.cast(), size_of::<Self>());
        }
    }

    /// The slot of the ref in the parent.
    pub(crate) fn top_position(&self) -> usize {
        self.top_position.get()
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        (&raw const *self).cast_mut().cast()
    }

    /// The number of objects.
    pub(crate) fn len(&self) -> usize {
        self.size.get()
    }

    /// `is_valid`: whether there is an object with this key.
    pub(crate) fn contains(&self, key: i64) -> bool {
        // SAFETY: the tree is valid.
        unsafe { tree_is_valid(self.as_ptr(), key) }
    }

    /// `get(ObjKey)`. Throws if there is no such object.
    pub(crate) fn get(&self, key: i64) -> Obj {
        let mut obj = Obj::null();
        // SAFETY: the tree is valid.
        unsafe { cluster_tree_get((&raw mut obj).cast(), self.as_ptr(), key) }; // Throws
        obj
    }

    /// `try_get(ObjKey)`: where the object is.
    pub(crate) fn state(&self, key: i64) -> Option<State> {
        let mut state = State::new();
        // SAFETY: the tree is valid. The function writes the state.
        unsafe { tree_try_get((&raw mut state).cast(), self.as_ptr(), key) };
        (state.index != usize::MAX).then_some(state)
    }

    /// `try_get_obj(ObjKey)`
    pub(crate) fn find(&self, key: i64) -> Option<Obj> {
        let state = self.state(key)?;
        // SAFETY: the tree is valid, and this is the place of the object.
        Some(unsafe { Obj::new(tree_get_table_ref(self.as_ptr()), state.mem(), key, state.index) })
    }

    /// The root, which is a live `ClusterNode`.
    fn root(&self) -> *mut u8 {
        let root = self.root.get();
        assert!(!root.is_null());
        root
    }

    /// `get_fields_accessor(fallback, mem)`: the array of the cluster at `mem`. That is the root if it
    /// is the only cluster, and else `fallback`, attached to `mem`.
    ///
    /// # Safety
    /// `fallback` must be an array with the allocator of the table. `mem` must be a cluster of this tree.
    pub(crate) unsafe fn fields_accessor(&self, fallback: ArrayPtr, mem: MemRef) -> *mut u8 {
        const NODE_IS_LEAF: usize = 0x38;
        let root = self.root();
        // SAFETY: same contract. The slot has this signature.
        unsafe {
            if vtable_fn::<unsafe extern "C-unwind" fn(*const u8) -> bool>(root, NODE_IS_LEAF)(root) {
                return root;
            }
            fallback.init_from_mem(mem);
        }
        fallback.0
    }

    /// `ensure_writeable(ObjKey)`: copies the cluster of the object if it is in the file. Returns
    /// where it is now.
    pub(crate) fn ensure_writeable(&self, key: i64) -> MemRef {
        const NODE_ENSURE_WRITEABLE: usize = 0x70;
        let root = self.root();
        // SAFETY: the slot has this signature.
        unsafe {
            vtable_fn::<unsafe extern "C-unwind" fn(*mut u8, i64) -> MemRef>(root, NODE_ENSURE_WRITEABLE)(root, key)
        } // Throws
    }

    /// `update_ref_in_parent(ObjKey, ref)`: after the cluster of the object got another ref.
    ///
    /// # Safety
    /// `ref` must be that of the cluster.
    pub(crate) unsafe fn update_ref_in_parent(&self, key: i64, r#ref: usize) {
        const NODE_UPDATE_REF_IN_PARENT: usize = 0x78;
        let root = self.root();
        // SAFETY: same contract. The slot has this signature.
        unsafe {
            vtable_fn::<unsafe extern "C-unwind" fn(*mut u8, i64, usize)>(root, NODE_UPDATE_REF_IN_PARENT)(
                root, key, r#ref,
            )
        } // Throws
    }

    /// `insert(ObjKey, const FieldValues&)`. The values are sorted by the index of their column.
    pub(crate) fn insert(&self, key: i64, values: &StdVec<FieldValue>) -> Obj {
        let mut obj = Obj::null();
        // SAFETY: the tree is valid.
        unsafe { tree_insert((&raw mut obj).cast(), self.as_ptr(), key, (&raw const *values).cast()) }; // Throws
        obj
    }

    /// `erase(ObjKey, CascadeState&)`
    pub(crate) fn erase(&self, key: i64, state: &mut CascadeState) {
        // SAFETY: the tree is valid.
        unsafe { tree_erase(self.as_ptr(), key, state.ptr()) } // Throws
    }

    /// `clear(CascadeState&)`
    pub(crate) fn clear(&self, state: &mut CascadeState) {
        // SAFETY: the tree is valid.
        unsafe { tree_clear(self.as_ptr(), state.ptr()) } // Throws
    }

    /// `nullify_incoming_links(ObjKey, CascadeState&)`
    pub(crate) fn nullify_incoming_links(&self, key: i64, state: &mut CascadeState) {
        // SAFETY: the tree is valid.
        unsafe { tree_nullify_incoming_links(self.as_ptr(), key, state.ptr()) } // Throws
    }

    /// Calls the virtual function in `slot` of the root with a column.
    ///
    /// # Safety
    /// The slot must be that of a function `void (ColKey)`.
    unsafe fn call_root(&self, slot: usize, col_key: i64) {
        let root = self.root.get();
        assert!(!root.is_null());
        // SAFETY: same contract. The root is a live node.
        unsafe { vtable_fn::<unsafe extern "C-unwind" fn(*mut u8, i64)>(root, slot)(root, col_key) } // Throws
    }

    /// `insert_column(ColKey)`: gives every cluster an array for the column.
    pub(crate) fn insert_column(&self, col_key: i64) {
        const NODE_INSERT_COLUMN: usize = 0x80;
        // SAFETY: the slot is that of `insert_column`.
        unsafe { self.call_root(NODE_INSERT_COLUMN, col_key) } // Throws
    }

    /// `remove_column(ColKey)`
    pub(crate) fn remove_column(&self, col_key: i64) {
        const NODE_REMOVE_COLUMN: usize = 0x88;
        // SAFETY: the slot is that of `remove_column`.
        unsafe { self.call_root(NODE_REMOVE_COLUMN, col_key) } // Throws
    }

    /// `enumerate_string_column(ColKey)`: replaces the strings by indexes of the unique ones.
    pub(crate) fn enumerate_string_column(&self, col_key: i64) {
        // SAFETY: the tree is valid.
        unsafe { tree_enumerate_string_column(self.as_ptr(), col_key) } // Throws
    }

    /// `init_from_parent()`: attaches the tree to the ref in its table. Returns whether there is one.
    pub(crate) fn init_from_parent(&self) -> bool {
        // SAFETY: the tree is valid.
        unsafe { tree_init_from_parent(self.as_ptr()) } // Throws
    }

    /// `update_from_parent()`: the same for a tree that is attached.
    pub(crate) fn update_from_parent(&self) {
        assert!(!self.root.get().is_null());
        // SAFETY: the tree is attached.
        unsafe { tree_update_from_parent(self.as_ptr()) }
    }

    /// `dump_objects()`: prints them.
    pub(crate) fn dump_objects(&self) {
        const NODE_DUMP_OBJECTS: usize = 0xd0;
        let root = self.root.get();
        assert!(!root.is_null());
        crate::cxx::with_string(b"", |lead| {
            // SAFETY: the root is a live `ClusterNode`, and the function takes the string by its
            // address.
            unsafe {
                vtable_fn::<unsafe extern "C-unwind" fn(*mut u8, i64, *mut u8)>(root, NODE_DUMP_OBJECTS)(
                    root,
                    0,
                    (&raw mut *lead).cast(),
                ) // Throws
            }
        })
    }

    /// `traverse(func)`: calls `visit` for each cluster, until it says to stop.
    pub(crate) fn traverse<F: FnMut(Cluster) -> Step>(&self, mut visit: F) {
        /// # Safety
        /// `visit` must be the argument below, and `cluster` a live cluster.
        unsafe extern "C-unwind" fn call<F: FnMut(Cluster) -> Step>(visit: *mut u8, cluster: *const u8) -> i32 {
            // SAFETY: same contract. The traversal makes one call at a time.
            unsafe { (*visit.cast::<F>())(Cluster(cluster.cast_mut(), PhantomData)) as i32 } // Throws
        }
        // SAFETY: the tree is valid, and `call` takes this type.
        unsafe { tree_traverse(self.as_ptr(), (&raw mut visit).cast(), call::<F> as *const ()) }; // Throws
    }

    /// `update(func)`: calls `visit` for each cluster, which it can change.
    pub(crate) fn update<F: FnMut(Cluster)>(&self, mut visit: F) {
        /// # Safety
        /// `visit` must be the argument below, and `cluster` a live cluster.
        unsafe extern "C-unwind" fn call<F: FnMut(Cluster)>(visit: *mut u8, cluster: *mut u8) {
            // SAFETY: same contract. The traversal makes one call at a time.
            unsafe { (*visit.cast::<F>())(Cluster(cluster, PhantomData)) } // Throws
        }
        // SAFETY: the tree is valid, and `call` takes this type.
        unsafe { tree_update(self.as_ptr(), (&raw mut visit).cast(), call::<F> as *const ()) }; // Throws
    }
}

/// Storage for an iterator, which points into itself. Its destructor is that of its leaf.
struct IteratorStorage(MaybeUninit<[u64; L::ClusterTreeIterator_SIZE / 8]>);

impl IteratorStorage {
    /// `ClusterTree::Iterator it(tree, ndx);`
    ///
    /// # Safety
    /// The iterator must stay in place, and is dropped only after this.
    unsafe fn init(&mut self, tree: &ClusterTree, ndx: usize) -> *mut u8 {
        let this = self.0.as_mut_ptr().cast::<u8>();
        // SAFETY: same contract. The storage has the size of an iterator.
        unsafe { iterator_c1(this, tree.as_ptr(), ndx) }; // Throws
        this
    }
}

/// `~Iterator()`, for the iterator at this address.
struct DestroyIterator(*mut u8);
impl Drop for DestroyIterator {
    fn drop(&mut self) {
        // SAFETY: the iterator is constructed, and is not used again.
        crate::cluster::cluster_d1(unsafe { self.0.add(L::ClusterTreeIterator_m_leaf) })
    }
}

impl ClusterTree {
    /// `for (auto& obj : tree)`: `visit` can change the objects, and end the loop. Throws if it
    /// removes the current one.
    pub(crate) fn for_each_object(&self, mut visit: impl FnMut(&Obj) -> Step) {
        let mut begin = IteratorStorage(MaybeUninit::uninit());
        let mut end = IteratorStorage(MaybeUninit::uninit());
        // SAFETY: the tree is valid. The iterators stay in place, and are destroyed in the reverse
        // order.
        unsafe {
            let it = begin.init(self, 0); // Throws
            let _destroy_it = DestroyIterator(it);
            let end = end.init(self, self.len()); // Throws
            let _destroy_end = DestroyIterator(end);
            let key = |it: *mut u8| *it.add(L::ClusterTreeIterator_m_key).cast::<i64>();
            while key(it) != key(end) {
                let obj = iterator_arrow(it).cast::<Obj>(); // Throws
                if visit(&*obj) == Step::Stop {
                    break;
                }
                iterator_inc(it); // Throws
            }
        }
    }
}

/// A `Cluster` that a traversal is at.
#[derive(Clone, Copy)]
pub(crate) struct Cluster<'a>(*mut u8, PhantomData<&'a ClusterTree>);

impl Cluster<'_> {
    /// `node_size()`: the number of objects.
    pub(crate) fn len(self) -> usize {
        // SAFETY: the cluster is live.
        unsafe { cluster_node_size(self.0) }
    }

    /// `get_real_key(ndx)`
    pub(crate) fn key(self, ndx: usize) -> i64 {
        assert!(ndx < self.len());
        // SAFETY: the cluster is live and has this object.
        unsafe { get_real_key(self.0, ndx) }
    }

    /// `m_keys.is_attached() ? &m_keys : nullptr`, an `ArrayUnsigned`.
    pub(crate) fn keys(self) -> *const u8 {
        // SAFETY: the cluster is live, and has the array at this offset.
        unsafe {
            let keys = self.0.add(L::ClusterNode_m_keys);
            if (*keys.cast::<crate::abi::array::Array>()).is_attached() {
                keys
            } else {
                null_mut()
            }
        }
    }

    /// `get_offset()`: what is added to the elements of [`Self::keys`].
    pub(crate) fn offset(self) -> u64 {
        // SAFETY: the cluster is live.
        unsafe { crate::cluster::cluster_offset(self.0) }
    }

    /// `init_leaf(ColKey, ArrayPayload*)`: attaches `leaf` to the array of a column.
    ///
    /// # Safety
    /// `leaf` must be a constructed `ArrayPayload` of the type of the column. It is not used after
    /// the cluster changes in another way.
    pub(crate) unsafe fn init_leaf(self, col_key: i64, leaf: *mut u8) {
        // SAFETY: same contract. The cluster is live.
        unsafe { cluster_init_leaf(self.0, col_key, leaf) } // Throws
    }
}
