//! `ClusterTree::Iterator`

use core::cell::{Cell, UnsafeCell};
use core::mem::{offset_of, MaybeUninit};

use super::ClusterTree;
use crate::abi::layout as L;
use crate::cluster::{Cluster, IteratorState};
use crate::error_codes::code;
use crate::obj::{Obj, State, NULL_KEY};
use crate::throw::{throw, throw_out_of_bounds, Class};

/// A C++ `ClusterTree::Iterator`: a position among the objects of a table, which stays valid when others
/// are inserted or removed.
///
/// A reference to one is a promise that it is constructed, and that its tree is alive and attached. Most
/// of its members are `mutable` in C++, so all are cells. It must stay in place, because the state has a
/// pointer to the leaf.
#[repr(C)]
pub struct TreeIterator {
    tree: *const ClusterTree,
    /// The version of the table when `leaf` was attached.
    storage_version: Cell<u64>,
    leaf: Cluster,
    state: IteratorState,
    instance_version: Cell<u64>,
    key: Cell<i64>,
    leaf_invalid: Cell<bool>,
    position: Cell<usize>,
    leaf_start_pos: Cell<usize>,
    obj: UnsafeCell<Obj>,
}
const _: () = {
    assert!(size_of::<TreeIterator>() == L::ClusterTreeIterator_SIZE);
    assert!(offset_of!(TreeIterator, storage_version) == L::ClusterTreeIterator_m_storage_version);
    assert!(offset_of!(TreeIterator, leaf) == L::ClusterTreeIterator_m_leaf);
    assert!(offset_of!(TreeIterator, state) == L::ClusterTreeIterator_m_state);
    assert!(offset_of!(TreeIterator, instance_version) == L::ClusterTreeIterator_m_instance_version);
    assert!(offset_of!(TreeIterator, key) == L::ClusterTreeIterator_m_key);
    assert!(offset_of!(TreeIterator, leaf_invalid) == L::ClusterTreeIterator_m_leaf_invalid);
    assert!(offset_of!(TreeIterator, position) == L::ClusterTreeIterator_m_position);
    assert!(offset_of!(TreeIterator, leaf_start_pos) == L::ClusterTreeIterator_m_leaf_start_pos);
    assert!(offset_of!(TreeIterator, obj) == L::ClusterTreeIterator_m_obj);
};

/// `throw StaleAccessor(message)`
#[cold]
fn throw_stale(message: &[u8]) -> ! {
    throw(Class::StaleAccessor, code::StaleAccessor, message)
}

impl TreeIterator {
    /// # Safety
    /// `this` must be an iterator that keeps the promises of [`TreeIterator`] during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    /// Constructs the members. `ndx` is the position.
    ///
    /// # Safety
    /// `this` must be writable, and the iterator must stay in place. The tree must outlive it.
    unsafe fn construct_at<'a>(this: *mut Self, tree: &ClusterTree, position: usize) -> &'a Self {
        // SAFETY: same contract. This writes each member once.
        unsafe {
            (&raw mut (*this).tree).write(tree);
            (&raw mut (*this).storage_version).write(Cell::new(u64::MAX));
            Cluster::construct(&raw mut (*this).leaf, 0, tree);
            (&raw mut (*this).state).write(IteratorState::new(&raw const (*this).leaf));
            (&raw mut (*this).instance_version).write(Cell::new(tree.table().instance_version()));
            (&raw mut (*this).key).write(Cell::new(NULL_KEY));
            (&raw mut (*this).leaf_invalid).write(Cell::new(false));
            (&raw mut (*this).position).write(Cell::new(position));
            (&raw mut (*this).leaf_start_pos).write(Cell::new(usize::MAX));
            (&raw mut (*this).obj).write(UnsafeCell::new(Obj::null()));
            &*this
        }
    }

    /// `Iterator(tree, ndx)`. An index that is too large is the end.
    ///
    /// # Safety
    /// As for [`Self::construct_at`].
    pub(crate) unsafe fn construct(this: *mut Self, tree: &ClusterTree, ndx: usize) {
        // SAFETY: same contract.
        let this = unsafe { Self::construct_at(this, tree, ndx) };
        if ndx >= tree.len() {
            this.position.set(tree.len());
            this.leaf_invalid.set(true);
        } else if ndx == 0 {
            this.key.set(this.load_leaf(0)); // Throws
            this.leaf_start_pos.set(0);
        } else {
            this.seek(ndx); // Throws
        }
    }

    /// `Iterator(const Iterator&)`
    ///
    /// # Safety
    /// As for [`Self::construct_at`], with the tree of `other`.
    pub(crate) unsafe fn copy_construct(this: *mut Self, other: &Self) {
        // SAFETY: same contract.
        let this = unsafe { Self::construct_at(this, other.tree(), other.position.get()) };
        this.key.set(other.key.get());
        this.leaf_invalid.set(other.leaf_invalid.get());
        this.leaf_start_pos.set(this.position.get().wrapping_sub(this.state.index.get()));
    }

    /// Runs `f` with a local iterator. Its destructor does nothing.
    pub(crate) fn with<R>(tree: &ClusterTree, ndx: usize, f: impl FnOnce(&Self) -> R) -> R {
        let mut storage = MaybeUninit::uninit();
        // SAFETY: the storage stays in place. The constructor has written it if it returns.
        let this = unsafe {
            Self::construct(storage.as_mut_ptr(), tree, ndx); // Throws
            storage.assume_init_ref()
        };
        f(this) // Throws
    }

    fn tree(&self) -> &ClusterTree {
        // SAFETY: the tree is alive.
        unsafe { &*self.tree }
    }

    /// The key of the object, or [`NULL_KEY`] at the end.
    pub(crate) fn key(&self) -> i64 {
        self.key.get()
    }

    /// `m_tree.get_storage_version(m_instance_version)`. Throws if the table is not the same any more.
    fn current_storage_version(&self) -> u64 {
        let table = self.tree().table();
        if table.instance_version() != self.instance_version.get() {
            throw_stale(b"Stale accessor version");
        }
        table.storage_version()
    }

    /// Whether the leaf must be attached again before it is used.
    fn is_leaf_stale(&self) -> bool {
        self.leaf_invalid.get() || self.storage_version.get() != self.current_storage_version() // Throws
    }

    /// `load_leaf(key)`: attaches the leaf to the cluster with the first object that has this key or a
    /// greater one. Returns its key.
    fn load_leaf(&self, key: i64) -> i64 {
        self.storage_version.set(self.current_storage_version()); // Throws
        if !self.tree().get_leaf(key, &self.state) {
            return NULL_KEY;
        }
        self.leaf_start_pos.set(self.position.get().wrapping_sub(self.state.index.get()));
        self.leaf.key(self.state.index.get())
    }

    /// Attaches the leaf to the cluster with the object at `ndx`, and sets the key.
    fn seek(&self, ndx: usize) {
        let (key, state): (i64, State) = self.tree().state_at(ndx); // Throws
        self.key.set(key);
        // SAFETY: this is the place of the object.
        unsafe { self.state.init(&state, key) };
        self.leaf_start_pos.set(ndx.wrapping_sub(state.index));
    }

    /// Goes to another object in the leaf.
    fn set_index(&self, index: usize) {
        self.state.index.set(index);
        self.key.set(self.leaf.key(index));
    }

    /// `get_position()`: the index of the object. Throws if it is removed.
    fn position(&self) -> usize {
        self.tree().index_of(self.key()).unwrap_or_else(|| throw_stale(b"Stale iterator"))
    }

    /// `go(ndx)`. Throws if there are not that many objects.
    pub(crate) fn go(&self, ndx: usize) {
        let len = self.tree().len();
        if ndx >= len {
            throw_out_of_bounds(b"go() on Iterator", ndx, len);
        }
        self.position.set(ndx);
        // Throws
        if !self.is_leaf_stale() {
            let start = self.leaf_start_pos.get();
            if ndx >= start && ndx < start.wrapping_add(self.leaf.len()) {
                return self.set_index(ndx - start);
            }
        }
        self.seek(ndx); // Throws
        self.leaf_invalid.set(false);
    }

    /// `update()`: attaches the leaf again if that is necessary, and returns whether it was. Throws if the
    /// object is removed.
    fn update(&self) -> bool {
        // Throws
        if !self.is_leaf_stale() {
            return false;
        }
        let key = self.load_leaf(self.key()); // Throws
        self.leaf_invalid.set(key == NULL_KEY || key != self.key());
        if self.leaf_invalid.get() {
            throw_stale(b"Stale iterator");
        }
        true
    }

    /// If the object is removed, goes to the next one and returns `true`.
    fn skip_removed(&self) -> bool {
        // Throws
        if !self.is_leaf_stale() {
            return false;
        }
        let key = self.load_leaf(self.key()); // Throws
        key != self.key.replace(key)
    }

    /// `++it`
    pub(crate) fn advance(&self) {
        // Throws
        if self.skip_removed() {
            self.leaf_invalid.set(self.key() == NULL_KEY);
            return;
        }
        let index = self.state.index.get().wrapping_add(1);
        self.state.index.set(index);
        self.position.set(self.position.get().wrapping_add(1));
        if index == self.leaf.len() {
            self.key.set(self.load_leaf(self.key().wrapping_add(1))); // Throws
            self.leaf_invalid.set(self.key() == NULL_KEY);
        } else {
            self.set_index(index);
        }
    }

    /// `it += n`
    fn advance_by(&self, mut n: usize) {
        if n == 0 {
            return;
        }
        // Throws
        if self.skip_removed() {
            self.position.set(match self.key() {
                NULL_KEY => self.tree().len(),
                key => self.tree().index_of(key).unwrap_or(usize::MAX),
            });
            n -= 1;
        }
        if n > 0 {
            let position = self.position.get().wrapping_add(n);
            self.position.set(position);
            let index = self.state.index.get();
            if n < self.leaf.len().wrapping_sub(index) {
                self.set_index(index.wrapping_add(n));
            } else if position < self.tree().len() {
                self.seek(position); // Throws
            } else {
                self.key.set(NULL_KEY);
                self.position.set(self.tree().len());
            }
        }
        self.leaf_invalid.set(self.key() == NULL_KEY);
    }

    /// `*it`. Throws if the object is removed. The result is used only until the next call for this
    /// iterator.
    pub(crate) fn object(&self) -> &Obj {
        // SAFETY: nothing uses the old object. The new one is at this position.
        unsafe {
            // Throws
            if self.update() || self.key() != (*self.obj.get()).key {
                let mem = self.leaf.array.mem();
                let obj = Obj::new(self.tree().table_ref(), mem, self.key(), self.state.index.get()); // Throws
                self.obj.get().write(obj);
            }
            &*self.obj.get()
        }
    }
}

// ---------------------------------------------------------------------------
// The C++ names
// ---------------------------------------------------------------------------

/// `ClusterTree::Iterator::Iterator(const ClusterTree&, size_t ndx)`
///
/// # Safety
/// As for [`TreeIterator::construct`].
#[export_name = "_ZN5realm11ClusterTree8IteratorC1ERKS0_m"]
pub unsafe extern "C-unwind" fn iterator_c1(this: *mut TreeIterator, tree: &ClusterTree, ndx: usize) {
    // SAFETY: same contract.
    unsafe { TreeIterator::construct(this, tree, ndx) } // Throws
}
/// # Safety
/// As for [`iterator_c1`].
#[export_name = "_ZN5realm11ClusterTree8IteratorC2ERKS0_m"]
pub unsafe extern "C-unwind" fn iterator_c2(this: *mut TreeIterator, tree: &ClusterTree, ndx: usize) {
    // SAFETY: same contract.
    unsafe { TreeIterator::construct(this, tree, ndx) } // Throws
}
/// `ClusterTree::Iterator::Iterator(const Iterator&)`
///
/// # Safety
/// As for [`TreeIterator::copy_construct`].
#[export_name = "_ZN5realm11ClusterTree8IteratorC1ERKS1_"]
pub unsafe extern "C" fn iterator_copy_c1(this: *mut TreeIterator, other: &TreeIterator) {
    // SAFETY: same contract.
    unsafe { TreeIterator::copy_construct(this, other) }
}
/// # Safety
/// As for [`iterator_copy_c1`].
#[export_name = "_ZN5realm11ClusterTree8IteratorC2ERKS1_"]
pub unsafe extern "C" fn iterator_copy_c2(this: *mut TreeIterator, other: &TreeIterator) {
    // SAFETY: same contract.
    unsafe { TreeIterator::copy_construct(this, other) }
}
#[export_name = "_ZN5realm11ClusterTree8Iterator12get_positionEv"]
pub extern "C-unwind" fn iterator_get_position(this: &TreeIterator) -> usize {
    this.position() // Throws
}
#[export_name = "_ZNK5realm11ClusterTree8Iterator9load_leafENS_6ObjKeyE"]
pub extern "C-unwind" fn iterator_load_leaf(this: &TreeIterator, key: i64) -> i64 {
    this.load_leaf(key) // Throws
}
#[export_name = "_ZN5realm11ClusterTree8Iterator2goEm"]
pub extern "C-unwind" fn iterator_go(this: &TreeIterator, ndx: usize) {
    this.go(ndx) // Throws
}
#[export_name = "_ZNK5realm11ClusterTree8Iterator6updateEv"]
pub extern "C-unwind" fn iterator_update(this: &TreeIterator) -> bool {
    this.update() // Throws
}
#[export_name = "_ZN5realm11ClusterTree8IteratorppEv"]
pub extern "C-unwind" fn iterator_inc(this: &TreeIterator) -> &TreeIterator {
    this.advance(); // Throws
    this
}
#[export_name = "_ZN5realm11ClusterTree8IteratorpLEl"]
pub extern "C-unwind" fn iterator_add_assign(this: &TreeIterator, adj: isize) -> &TreeIterator {
    this.advance_by(adj as usize); // Throws
    this
}
#[export_name = "_ZNK5realm11ClusterTree8IteratorptEv"]
pub extern "C-unwind" fn iterator_arrow(this: &TreeIterator) -> &Obj {
    this.object() // Throws
}
