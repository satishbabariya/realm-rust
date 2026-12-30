//! `BPlusTree<T>`: the B+-tree that has the elements of a list, a set or a dictionary, and other long sequences.
//!
//! The root is a leaf, or an inner node with the refs of more nodes. A leaf has up to 1000 elements, in the format that a cluster has
//! for the type (see [`crate::leaf`]). The format of an inner node is in `inner.rs`.
//!
//! What decides the bytes in the file: when the offsets of an inner node are written, where a full node is divided, and when two nodes
//! become one. All of it is as in C++.

mod elements;
mod inner;

use core::cell::RefCell;
use core::marker::PhantomData;
use core::ptr;

use inner::{insert_in_leaf, is_inner, new_cache, Cache, Inner, Split, MAX_LEN};

use crate::abi::array::{child_ref_in, update_child_ref_in, Array, OwnedNode};
use crate::collection_parent::elem::{BinE, Elem, MixE, I64};
use crate::collection_parent::generate_key;
use crate::leaf::{Accessor, Kind, Leaf};

/// What a visitor of the leaves wants next.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    GoOn,
    Stop,
}

/// How a tree stores the elements of a type.
pub(crate) trait Element: Elem + Sized {
    const KIND: Kind;

    /// The data of a string or binary, also in a `Mixed`, is in the leaf.
    fn get(leaf: &Leaf, ndx: usize) -> Self::V;

    /// # Safety
    /// The data of a string or binary, also in a `Mixed`, must be readable. It must not be in the leaf.
    unsafe fn set(leaf: &mut Leaf, ndx: usize, value: Self::V);

    /// # Safety
    /// As for [`set`](Self::set).
    unsafe fn insert(leaf: &mut Leaf, ndx: usize, value: Self::V);

    /// The first element that is equal to `value`.
    ///
    /// # Safety
    /// The data of a string or binary, also in a `Mixed`, must be readable.
    unsafe fn find(leaf: &Leaf, value: Self::V) -> Option<usize>;

    /// Exchanges two elements of a tree.
    fn swap(tree: &BTree<Self>, first: usize, second: usize) {
        let (a, b) = (tree.get(first), tree.get(second));
        // SAFETY: only types whose values have no data elsewhere use this.
        unsafe {
            tree.set(first, b); // Throws
            tree.set(second, a); // Throws
        }
    }
}

enum Root {
    Leaf(Leaf),
    Inner(Inner),
}

impl Root {
    /// The number of elements of a leaf, or of children of an inner node.
    fn len(&self) -> usize {
        match self {
            Root::Leaf(leaf) => leaf.len(),
            Root::Inner(inner) => inner.len(),
        }
    }

    fn tree_len(&self) -> usize {
        match self {
            Root::Leaf(leaf) => leaf.len(),
            Root::Inner(inner) => inner.tree_len(),
        }
    }

    fn array(&self) -> &Array {
        match self {
            Root::Leaf(leaf) => leaf.root(),
            Root::Inner(inner) => inner.root(),
        }
    }

    fn array_mut(&mut self) -> &mut Array {
        match self {
            Root::Leaf(leaf) => leaf.root_mut(),
            Root::Inner(inner) => inner.root_mut(),
        }
    }
}

/// A tree without the type of its elements.
struct Nodes {
    alloc: *const u8,
    /// An `ArrayParent` or null, and the index of the ref of this tree there.
    parent: (*mut u8, usize),
    root: Option<Root>,
    cache: Cache,
    len: usize,
}

impl Nodes {
    fn root(&self) -> &Root {
        self.root.as_ref().expect("the tree is attached")
    }

    /// The nodes that are attached to a root, and the leaf that was used last.
    fn parts(&mut self) -> (&mut Root, &mut Cache) {
        (self.root.as_mut().expect("the tree is attached"), &mut self.cache)
    }

    fn put_root(&mut self, mut root: Root) {
        // SAFETY: the parent is null, or valid and in its place for as long as the tree has it.
        unsafe { root.array_mut().set_parent(self.parent) };
        self.root = Some(root);
    }

    /// Puts a new root in place of the old one, also in the parent.
    fn replace_root(&mut self, root: Root) {
        self.put_root(root);
        self.parts().0.array_mut().update_parent(); // Throws
    }

    /// # Safety
    /// `ref` must be that of a tree with this kind of leaves in the allocator.
    unsafe fn root_at(&self, r#ref: usize) -> Root {
        // SAFETY: same contract.
        unsafe {
            if is_inner(r#ref, self.alloc) {
                let mut inner = Inner::new(self.alloc);
                inner.init_from_ref(r#ref);
                Root::Inner(inner)
            } else {
                let mut leaf = self.cache.new_leaf();
                leaf.init_from_ref(r#ref);
                Root::Leaf(leaf)
            }
        }
    }

    /// Gives the parent the ref of the root.
    fn update_parent(&self) {
        let (parent, ndx) = self.parent;
        if !parent.is_null() {
            // SAFETY: the parent is valid, and has this index.
            unsafe { update_child_ref_in(parent, ndx, self.root().array().node_ref()) } // Throws
        }
    }

    fn create(&mut self) {
        if self.root.is_some() {
            return;
        }
        let mut leaf = self.cache.new_leaf();
        leaf.create(); // Throws
        // SAFETY: the node is new. Its parent owns it once it has the ref.
        let node = unsafe { OwnedNode::new(leaf.node_ref(), self.alloc) };
        self.root = Some(Root::Leaf(leaf));
        self.update_parent(); // Throws
        node.release();
        let root = self.root.take().expect("this is the new root");
        self.put_root(root);
    }

    fn destroy(&mut self) {
        if let Some(mut root) = self.root.take() {
            root.array_mut().destroy_deep();
        }
        self.cache.invalidate();
        self.len = 0;
    }

    fn clear(&mut self) {
        match self.parts().0 {
            Root::Leaf(leaf) => leaf.clear(), // Throws
            Root::Inner(_) => {
                self.destroy();
                self.create(); // Throws
                self.update_parent(); // Throws
            }
        }
        self.len = 0;
    }

    fn access(&mut self, ndx: usize, f: &mut dyn FnMut(&mut Leaf, usize)) {
        // Throws
        match self.parts() {
            (Root::Leaf(leaf), _) => f(leaf, ndx),
            (Root::Inner(inner), cache) => inner.access(cache, ndx, f),
        }
    }

    fn traverse(&mut self, f: &mut dyn FnMut(&mut Leaf, usize) -> Control) {
        // Throws
        match self.parts() {
            (Root::Leaf(leaf), _) => f(leaf, 0),
            (Root::Inner(inner), cache) => inner.traverse(cache, f),
        };
    }

    fn insert(&mut self, ndx: usize, insert: &mut dyn FnMut(&mut Leaf, usize)) {
        let ndx = if ndx == self.root().tree_len() { usize::MAX } else { ndx };
        let mut split = Split::default();
        let (root, cache) = self.parts();
        // Throws
        let new_ref = match root {
            Root::Leaf(leaf) => insert_in_leaf(leaf, &mut (0..0), ndx, &mut split, insert),
            Root::Inner(inner) => inner.insert(cache, ndx, &mut split, insert),
        };
        if let Some(new_ref) = new_ref {
            let is_compact = match root {
                Root::Leaf(_) => true,
                Root::Inner(inner) => inner.is_compact(),
            };
            let old_ref = root.array().node_ref();
            // SAFETY: the allocator is that of the tree.
            let mut new_root = unsafe { Inner::new(self.alloc) };
            if ndx == usize::MAX && is_compact {
                new_root.create(split.offset); // Throws
            } else {
                new_root.create(0); // Throws
                new_root.ensure_offsets(); // Throws
            }
            new_root.push_child(old_ref, 0); // Throws
            new_root.push_child(new_ref, split.offset); // Throws
            new_root.push_len(split.len); // Throws
            self.replace_root(Root::Inner(new_root)); // Throws
        }
        self.len += 1;
    }

    fn erase(&mut self, ndx: usize) {
        let (root, cache) = self.parts();
        let mut root_len = match root {
            Root::Leaf(leaf) => {
                leaf.erase(ndx); // Throws
                leaf.len()
            }
            Root::Inner(inner) => inner.erase(cache, ndx), // Throws
        };
        // An inner node with one child is not needed.
        while root_len == 1 {
            let (Root::Inner(inner), _) = self.parts() else { break };
            let old_ref = inner.root().node_ref();
            let child_ref = inner.take_first_child(); // Throws
            // SAFETY: the child is a node of the tree. The old root is not used any more, and has no child.
            unsafe {
                let root = self.root_at(child_ref);
                self.replace_root(root); // Throws
                drop(OwnedNode::new(old_ref, self.alloc));
            }
            root_len = self.root().len();
        }
        self.len -= 1;
    }

    /// Divides a root that has too many elements or children, as one from an old file can have.
    fn split_root(&mut self) {
        let root = self.root.take().expect("the tree is attached");
        match root {
            Root::Inner(inner) => {
                let root = inner.split_root(); // Throws
                self.replace_root(Root::Inner(root)); // Throws
            }
            Root::Leaf(mut old) => {
                let array = old.array();
                // SAFETY: the allocator is that of the tree.
                let mut root = unsafe { Inner::new(self.alloc) };
                root.create(MAX_LEN); // Throws
                for start in (0..array.len()).step_by(MAX_LEN) {
                    let mut part = self.cache.new_leaf();
                    part.create(); // Throws
                    for ndx in start..array.len().min(start + MAX_LEN) {
                        part.array_mut().push(array.get(ndx)); // Throws
                    }
                    root.push_child(part.node_ref(), 0); // Throws
                }
                root.push_len(array.len()); // Throws
                self.replace_root(Root::Inner(root)); // Throws
                // The parent can ask for the flags of the old root until it has the ref of the new one.
                old.root_mut().destroy();
            }
        }
    }
}

/// A tree with elements of the type `E`. It is **attached** if it has a root. All methods but those that attach it, and
/// [`len`](Self::len), panic if it is not.
///
/// Dropping it frees no nodes: they belong to the parent.
///
/// A string or binary from the tree points into the file, so its data is readable until the tree changes.
pub(crate) struct BTree<E> {
    nodes: RefCell<Nodes>,
    element: PhantomData<E>,
}

impl<E: Element> BTree<E> {
    /// Not attached.
    ///
    /// # Safety
    /// `alloc` must be a valid allocator that outlives the tree.
    pub(crate) unsafe fn new(alloc: *const u8) -> Self {
        // SAFETY: same contract.
        let cache = unsafe { new_cache(E::KIND, alloc) };
        let nodes = Nodes { alloc, parent: (ptr::null_mut(), 0), root: None, cache, len: 0 };
        BTree { nodes: RefCell::new(nodes), element: PhantomData }
    }

    /// The tree at `ref`.
    ///
    /// # Safety
    /// As for [`new`](Self::new) and [`init_from_ref`](Self::init_from_ref).
    pub(crate) unsafe fn at(alloc: *const u8, r#ref: usize) -> Self {
        // SAFETY: same contract.
        unsafe {
            let tree = Self::new(alloc);
            tree.init_from_ref(r#ref);
            tree
        }
    }

    /// Attaches the tree to a new root without elements, if it is not attached.
    pub(crate) fn create(&self) {
        self.nodes.borrow_mut().create() // Throws
    }

    /// Attaches the tree to the nodes at `ref`.
    ///
    /// # Safety
    /// `ref` must be that of a tree of this type in the allocator.
    pub(crate) unsafe fn init_from_ref(&self, r#ref: usize) {
        let mut nodes = self.nodes.borrow_mut();
        // SAFETY: same contract.
        let root = unsafe { nodes.root_at(r#ref) };
        nodes.len = root.tree_len();
        nodes.put_root(root);
        nodes.cache.invalidate();
    }

    /// Attaches the tree to the ref in its parent. Returns `false` if there is none.
    ///
    /// # Safety
    /// The tree must have a parent, and a ref there must be that of a tree of this type.
    pub(crate) unsafe fn init_from_parent(&self) -> bool {
        // SAFETY: same contract.
        unsafe {
            let (parent, ndx) = self.nodes.borrow().parent;
            let r#ref = child_ref_in(parent, ndx);
            if r#ref != 0 {
                self.init_from_ref(r#ref);
            }
            r#ref != 0
        }
    }

    /// # Safety
    /// `parent` must be null or an `ArrayParent` that stays valid and in place for as long as this has it.
    pub(crate) unsafe fn set_parent(&self, parent: *mut u8, ndx_in_parent: usize) {
        let mut nodes = self.nodes.borrow_mut();
        nodes.parent = (parent, ndx_in_parent);
        if let Some(root) = &mut nodes.root {
            // SAFETY: same contract.
            unsafe { root.array_mut().set_parent((parent, ndx_in_parent)) }
        }
    }

    /// Detaches the tree. The nodes stay.
    pub(crate) fn detach(&self) {
        let nodes = &mut *self.nodes.borrow_mut();
        nodes.root = None;
        nodes.len = 0;
    }

    /// Frees all nodes. The tree is not attached then.
    pub(crate) fn destroy(&self) {
        self.nodes.borrow_mut().destroy()
    }

    pub(crate) fn is_attached(&self) -> bool {
        self.nodes.borrow().root.is_some()
    }

    pub(crate) fn node_ref(&self) -> usize {
        self.nodes.borrow().root().array().node_ref()
    }

    pub(crate) fn len(&self) -> usize {
        self.nodes.borrow().len
    }

    /// A flag in the root. For links, it says that some of them are unresolved.
    pub(crate) fn context_flag(&self) -> bool {
        self.nodes.borrow().root().array().context_flag()
    }

    pub(crate) fn set_context_flag(&self, value: bool) {
        self.nodes.borrow_mut().parts().0.array_mut().set_context_flag(value) // Throws
    }

    /// Calls `f` with the leaf that has the element, and the index there.
    fn read<R>(&self, ndx: usize, f: impl FnOnce(&Leaf, usize) -> R) -> R {
        let nodes = &mut *self.nodes.borrow_mut();
        assert!(ndx < nodes.len);
        if nodes.cache.range.contains(&ndx) {
            return f(&nodes.cache.leaf, ndx - nodes.cache.range.start); // Throws
        }
        let (mut f, mut result) = (Some(f), None);
        nodes.access(ndx, &mut |leaf, ndx| result = f.take().map(|f| f(leaf, ndx))); // Throws
        result.expect("the tree has this element")
    }

    pub(crate) fn get(&self, ndx: usize) -> E::V {
        self.read(ndx, E::get) // Throws
    }

    /// # Safety
    /// The data of a string or binary, also in a `Mixed`, must be readable. It must not be in the tree.
    pub(crate) unsafe fn set(&self, ndx: usize, value: E::V) {
        let nodes = &mut *self.nodes.borrow_mut();
        assert!(ndx < nodes.len);
        // SAFETY: same contract.
        nodes.access(ndx, &mut |leaf, ndx| unsafe { E::set(leaf, ndx, value) }) // Throws
    }

    /// # Safety
    /// As for [`set`](Self::set).
    pub(crate) unsafe fn insert(&self, ndx: usize, value: E::V) {
        let nodes = &mut *self.nodes.borrow_mut();
        assert!(ndx <= nodes.len);
        // SAFETY: same contract.
        nodes.insert(ndx, &mut |leaf, ndx| unsafe { E::insert(leaf, ndx, value) }) // Throws
    }

    /// # Safety
    /// As for [`set`](Self::set).
    pub(crate) unsafe fn push(&self, value: E::V) {
        // SAFETY: same contract.
        unsafe { self.insert(self.len(), value) } // Throws
    }

    pub(crate) fn erase(&self, ndx: usize) {
        let nodes = &mut *self.nodes.borrow_mut();
        assert!(ndx < nodes.len);
        nodes.erase(ndx) // Throws
    }

    pub(crate) fn clear(&self) {
        self.nodes.borrow_mut().clear() // Throws
    }

    pub(crate) fn swap(&self, first: usize, second: usize) {
        E::swap(self, first, second) // Throws
    }

    /// The first element that is equal to `value`.
    ///
    /// # Safety
    /// The data of a string or binary, also in a `Mixed`, must be readable.
    pub(crate) unsafe fn find(&self, value: E::V) -> Option<usize> {
        // SAFETY: same contract.
        self.find_in_leaves(|leaf| unsafe { E::find(leaf, value) }) // Throws
    }

    fn find_in_leaves(&self, find: impl Fn(&Leaf) -> Option<usize>) -> Option<usize> {
        let mut result = None;
        self.traverse(|leaf, start| {
            result = find(leaf).map(|ndx| start + ndx);
            if result.is_some() { Control::Stop } else { Control::GoOn }
        }); // Throws
        result
    }

    fn traverse(&self, mut f: impl FnMut(&mut Leaf, usize) -> Control) {
        self.nodes.borrow_mut().traverse(&mut f) // Throws
    }

    /// Calls `f` with each element and its index, in order. `f` must not use the tree.
    pub(crate) fn for_each(&self, mut f: impl FnMut(E::V, usize)) {
        self.traverse(|leaf, start| {
            (0..leaf.len()).for_each(|ndx| f(E::get(leaf, ndx), start + ndx)); // Throws
            Control::GoOn
        }) // Throws
    }

    /// Whether `f` is true for all elements. It gets them in order, until it returns `false`, and must not use the tree.
    pub(crate) fn all(&self, mut f: impl FnMut(E::V) -> bool) -> bool {
        let mut result = true;
        self.traverse(|leaf, _| {
            result = (0..leaf.len()).all(|ndx| f(E::get(leaf, ndx))); // Throws
            if result { Control::GoOn } else { Control::Stop }
        }); // Throws
        result
    }

    /// Copies of the elements.
    pub(crate) fn to_vec(&self) -> Vec<E::V> {
        let mut all = Vec::with_capacity(self.len());
        self.for_each(|value, _| all.push(value)); // Throws
        all
    }
}

impl BTree<I64> {
    /// Divides the root as long as it has too many elements or children.
    pub(crate) fn split_if_needed(&self) {
        let nodes = &mut *self.nodes.borrow_mut();
        while nodes.root().len() > MAX_LEN {
            nodes.split_root(); // Throws
        }
    }
}

impl BTree<BinE> {
    /// The part of a binary from `start` that is in one node, and where the next one starts, which is 0 after the last. `None` is null.
    pub(crate) fn chunk(&self, ndx: usize, start: usize) -> Option<(&[u8], usize)> {
        let (chunk, next) = self.read(ndx, |leaf, ndx| {
            leaf.binaries().chunk(ndx, start).map(|(chunk, next)| (ptr::from_ref(chunk), next))
        })?;
        // SAFETY: the bytes are in the file, where they stay until the tree changes. `set` and the others are the only ones that change
        // it, and their contract does not allow a use of the old data after that.
        Some((unsafe { &*chunk }, next))
    }
}

impl BTree<MixE> {
    /// The element with this key, which is that of a collection.
    pub(crate) fn find_key(&self, key: i64) -> Option<usize> {
        self.find_in_leaves(|leaf| leaf.mixed().find_key(key)) // Throws
    }

    /// The key of an element, or 0 if it has none or there is no such element.
    pub(crate) fn key_at(&self, ndx: usize) -> i64 {
        if ndx < self.len() { self.read(ndx, |leaf, ndx| leaf.mixed().key(ndx)) } else { 0 } // Throws
    }

    /// Gives the element a key that no other element has.
    pub(crate) fn give_key(&self, ndx: usize) {
        // If one leaf has room for keys, all have.
        self.traverse(|leaf, _| if leaf.mixed_mut().ensure_keys() { Control::Stop } else { Control::GoOn }); // Throws
        let mut key = generate_key(self.len());
        while self.find_key(key).is_some() {
            key += 1;
        }
        self.nodes.borrow_mut().access(ndx, &mut |leaf, ndx| leaf.mixed_mut().set_key(ndx, key)) // Throws
    }
}
