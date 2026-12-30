//! `ClusterTree::Iterator`

use super::ClusterTree;
use crate::cluster::{Cluster, Owner};
use crate::error_codes::code;
use crate::obj::{Obj, NULL_KEY};
use crate::throw::{throw, throw_out_of_bounds, Class};

/// `ClusterTree::Iterator`: a position among the objects of a table, which stays valid when others are inserted or removed.
///
/// The methods get the tree each time, which must be the one that this was made for.
pub struct TreeIterator {
    /// The version of the table when `leaf` was attached.
    storage_version: u64,
    /// The cluster with the object. It is not attached until it is needed.
    leaf: Cluster,
    /// The index of the object there.
    index: usize,
    instance_version: u64,
    key: i64,
    leaf_invalid: bool,
    position: usize,
    leaf_start_pos: usize,
    obj: Obj,
}

/// `throw StaleAccessor(message)`
#[cold]
fn throw_stale(message: &[u8]) -> ! {
    throw(Class::StaleAccessor, code::StaleAccessor, message)
}

impl TreeIterator {
    fn at(owner: Owner, position: usize) -> Self {
        TreeIterator {
            storage_version: u64::MAX,
            leaf: Cluster::new(owner, 0),
            index: usize::MAX,
            instance_version: owner.table().expect("the tree is that of a table").instance_version(),
            key: NULL_KEY,
            leaf_invalid: false,
            position,
            leaf_start_pos: usize::MAX,
            obj: Obj::null(),
        }
    }

    /// `Iterator(tree, ndx)`. An index that is too large is the end.
    pub(crate) fn new(tree: &ClusterTree, ndx: usize) -> Self {
        let mut this = Self::at(tree.owner(), ndx);
        if ndx >= tree.len() {
            this.position = tree.len();
            this.leaf_invalid = true;
        } else if ndx == 0 {
            this.key = this.load_leaf(tree, 0); // Throws
            this.leaf_start_pos = 0;
        } else {
            this.seek(tree, ndx); // Throws
        }
        this
    }

    /// `Iterator(const Iterator&)`: a copy that attaches its own leaf when it needs it.
    pub(crate) fn copy(&self) -> Self {
        let mut this = Self::at(self.leaf.owner(), self.position);
        this.key = self.key;
        this.leaf_invalid = self.leaf_invalid;
        this.leaf_start_pos = self.position.wrapping_sub(this.index);
        this
    }

    /// The key of the object, or [`NULL_KEY`] at the end.
    pub(crate) fn key(&self) -> i64 {
        self.key
    }

    /// `m_tree.get_storage_version(m_instance_version)`. Throws if the table is not the same any more.
    fn current_storage_version(&self, tree: &ClusterTree) -> u64 {
        let table = tree.table();
        if table.instance_version() != self.instance_version {
            throw_stale(b"Stale accessor version");
        }
        table.storage_version()
    }

    /// Whether the leaf must be attached again before it is used.
    fn is_leaf_stale(&self, tree: &ClusterTree) -> bool {
        self.leaf_invalid || self.storage_version != self.current_storage_version(tree) // Throws
    }

    /// `load_leaf(key)`: attaches the leaf to the cluster with the first object that has this key or a
    /// greater one. Returns its key.
    fn load_leaf(&mut self, tree: &ClusterTree, key: i64) -> i64 {
        self.storage_version = self.current_storage_version(tree); // Throws
        let Some((leaf, index)) = tree.get_leaf(key) else { return NULL_KEY };
        self.leaf = leaf;
        self.index = index;
        self.leaf_start_pos = self.position.wrapping_sub(index);
        self.leaf.key(index)
    }

    /// Attaches the leaf to the cluster with the object at `ndx`, and sets the key.
    fn seek(&mut self, tree: &ClusterTree, ndx: usize) {
        let (key, state) = tree.state_at(ndx); // Throws
        self.key = key;
        self.index = state.index;
        // SAFETY: this is the place of the object.
        self.leaf = unsafe { Cluster::with_object(tree.owner(), state.mem(), state.index, key) };
        self.leaf_start_pos = ndx.wrapping_sub(state.index);
    }

    /// Goes to another object in the leaf.
    fn set_index(&mut self, index: usize) {
        self.index = index;
        self.key = self.leaf.key(index);
    }

    /// `go(ndx)`. Throws if there are not that many objects.
    pub(crate) fn go(&mut self, tree: &ClusterTree, ndx: usize) {
        if ndx >= tree.len() {
            throw_out_of_bounds(b"go() on Iterator", ndx, tree.len());
        }
        self.position = ndx;
        // Throws
        if !self.is_leaf_stale(tree) {
            let start = self.leaf_start_pos;
            if ndx >= start && ndx < start.wrapping_add(self.leaf.len()) {
                return self.set_index(ndx - start);
            }
        }
        self.seek(tree, ndx); // Throws
        self.leaf_invalid = false;
    }

    /// `update()`: attaches the leaf again if that is necessary, and returns whether it was. Throws if the
    /// object is removed.
    fn update(&mut self, tree: &ClusterTree) -> bool {
        // Throws
        if !self.is_leaf_stale(tree) {
            return false;
        }
        let key = self.load_leaf(tree, self.key); // Throws
        self.leaf_invalid = key == NULL_KEY || key != self.key;
        if self.leaf_invalid {
            throw_stale(b"Stale iterator");
        }
        true
    }

    /// If the object is removed, goes to the next one and returns `true`.
    fn skip_removed(&mut self, tree: &ClusterTree) -> bool {
        // Throws
        if !self.is_leaf_stale(tree) {
            return false;
        }
        let key = self.load_leaf(tree, self.key); // Throws
        key != core::mem::replace(&mut self.key, key)
    }

    /// `++it`
    pub(crate) fn advance(&mut self, tree: &ClusterTree) {
        // Throws
        if self.skip_removed(tree) {
            self.leaf_invalid = self.key == NULL_KEY;
            return;
        }
        self.index = self.index.wrapping_add(1);
        self.position = self.position.wrapping_add(1);
        if self.index == self.leaf.len() {
            self.key = self.load_leaf(tree, self.key.wrapping_add(1)); // Throws
            self.leaf_invalid = self.key == NULL_KEY;
        } else {
            self.set_index(self.index);
        }
    }

    /// `*it`. Throws if the object is removed.
    pub(crate) fn object(&mut self, tree: &ClusterTree) -> &Obj {
        // Throws
        if self.update(tree) || self.key != self.obj.key {
            // SAFETY: this is the place of the object.
            self.obj = unsafe { Obj::new(tree.table_ref(), self.leaf.array.mem(), self.key, self.index) }; // Throws
        }
        &self.obj
    }
}
