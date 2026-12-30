//! `ArrayBacklink`: the objects that link to each object.

use super::child::Accessor;
use crate::abi::array::Array;
use crate::btree::BTree;
use crate::collection_parent::elem::I64;

/// What an element says.
#[derive(Clone, Copy)]
enum Links {
    None,
    /// The key of the one object that links here.
    One(i64),
    /// The ref of a tree with the keys of two or more.
    Many(usize),
}

impl Links {
    fn decode(value: i64) -> Self {
        match value as u64 {
            0 => Links::None,
            value if value & 1 != 0 => Links::One((value >> 1) as i64),
            value => Links::Many(value as usize),
        }
    }

    fn encode_one(key: i64) -> i64 {
        key << 1 | 1
    }
}

pub(crate) struct Backlinks(Array);

impl Backlinks {
    /// # Safety
    /// As for [`Array::new`].
    pub(crate) unsafe fn new(alloc: *const u8) -> Self {
        // SAFETY: same contract.
        Backlinks(unsafe { Array::new(alloc) })
    }

    pub(crate) fn copy_on_write(&mut self) {
        self.0.copy_on_write() // Throws
    }

    /// The array with an encoded integer for each element.
    pub(crate) fn encoded(&self) -> &Array {
        &self.0
    }

    fn links(&self, ndx: usize) -> Links {
        Links::decode(self.0.get(ndx))
    }

    /// An accessor for the tree at the ref in the element, which is attached if that has one.
    fn tree(&self, ndx: usize) -> BTree<I64> {
        // SAFETY: the array has a valid allocator. An element that is not 0 or a key is the ref of a tree of keys.
        unsafe {
            let tree = BTree::new(self.0.allocator());
            if let Links::Many(r#ref) = self.links(ndx) {
                tree.init_from_ref(r#ref);
            }
            tree
        }
    }

    /// Runs `f` with the tree of the element to change it: a new ref of the root goes to the array.
    fn change_tree<R>(&mut self, ndx: usize, f: impl FnOnce(&BTree<I64>) -> R) -> R {
        let tree = self.tree(ndx);
        // SAFETY: the array outlives the tree, and nothing else uses it until `f` returns.
        unsafe { tree.set_parent(self.0.as_parent(), ndx) };
        tree.split_if_needed(); // Throws
        f(&tree)
    }

    pub(crate) fn add(&mut self, ndx: usize, key: i64) {
        let old = self.links(ndx);
        if let Links::None = old {
            return self.0.set(ndx, Links::encode_one(key)); // Throws
        }
        // SAFETY: a key has no data elsewhere.
        unsafe {
            if let Links::One(old_key) = old {
                // The order decides where the nodes are: the tree, its ref, then the keys.
                let tree = self.tree(ndx);
                tree.create(); // Throws
                self.0.set(ndx, tree.node_ref() as i64); // Throws
                self.change_tree(ndx, |tree| tree.push(old_key)); // Throws
            }
            self.change_tree(ndx, |tree| tree.push(key)) // Throws
        }
    }

    /// Returns whether this was the last one.
    pub(crate) fn remove_link(&mut self, ndx: usize, key: i64) -> bool {
        match self.links(ndx) {
            Links::None => return true,
            Links::One(old_key) => {
                if old_key == key {
                    self.0.set(ndx, 0); // Throws
                }
                return old_key == key;
            }
            Links::Many(_) => {}
        }
        // If one key is left, it goes to the array.
        let last_key = self.change_tree(ndx, |tree| {
            let last_ndx = tree.len() - 1;
            // SAFETY: a key has no data elsewhere.
            unsafe {
                if let Some(ndx) = tree.find(key) {
                    // The last key takes the place of the removed one.
                    if ndx != last_ndx {
                        tree.set(ndx, tree.get(last_ndx)); // Throws
                    }
                    tree.erase(last_ndx); // Throws
                }
            }
            (last_ndx == 1).then(|| {
                let last_key = tree.get(0);
                tree.destroy();
                last_key
            })
        });
        if let Some(last_key) = last_key {
            self.0.set(ndx, Links::encode_one(last_key)); // Throws
        }
        false
    }

    pub(crate) fn remove(&mut self, ndx: usize) {
        drop(self.0.disown(ndx));
        self.0.remove(ndx) // Throws
    }

    pub(crate) fn count(&self, ndx: usize) -> usize {
        match self.links(ndx) {
            Links::None => 0,
            Links::One(_) => 1,
            Links::Many(_) => {
                let tree = self.0.child(ndx).expect("the element has a ref");
                let len = tree.header.size();
                // The last element of an inner node has the number of keys below it.
                if tree.header.is_inner_bptree_node() { tree.elements().get(len - 1) as usize >> 1 } else { len }
            }
        }
    }

    /// The keys of the objects that link to this one.
    pub(crate) fn keys(&self, ndx: usize) -> Vec<i64> {
        match self.links(ndx) {
            Links::None => Vec::new(),
            Links::One(key) => vec![key],
            Links::Many(_) => self.tree(ndx).to_vec(),
        }
    }

    pub(crate) fn key(&self, ndx: usize, index: usize) -> i64 {
        match self.links(ndx) {
            Links::None => unreachable!("no index is less than a count of 0"),
            Links::One(key) => key,
            Links::Many(_) => self.tree(ndx).get(index),
        }
    }
}

// SAFETY: this is what the array asks for. The trees are attached when they are used.
unsafe impl Accessor for Backlinks {
    fn root(&self) -> &Array {
        &self.0
    }
    fn root_mut(&mut self) -> &mut Array {
        &mut self.0
    }
    unsafe fn init_from_ref(&mut self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { self.0.init_from_ref(r#ref) }
    }
}
