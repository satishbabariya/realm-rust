//! The nodes of a [`BTree`](super::BTree) that have other nodes below them.

use core::ops::Range;

use super::Control;
use crate::abi::array::{Array, NodeView, OwnedNode};
use crate::abi::layout as L;
use crate::array_unsigned::UnsignedCell;
use crate::leaf::{Accessor, Child, Kind, Leaf};

/// How many elements a leaf has at most, and how many children an inner node.
pub(super) const MAX_LEN: usize = 1000;

/// What an insertion that divided a node tells the parent.
#[derive(Default)]
pub(super) struct Split {
    /// Where the new node starts, from the start of the old one.
    pub(super) offset: usize,
    /// How many elements both have.
    pub(super) len: usize,
}

/// The accessor of the leaf that was used last.
pub(super) struct Cache {
    /// Attached, if the range is not empty.
    pub(super) leaf: Leaf,
    /// The indices in the tree of the elements of the leaf.
    pub(super) range: Range<usize>,
}

impl Cache {
    pub(super) fn invalidate(&mut self) {
        self.range = 0..0;
    }

    /// A leaf of the same tree, which is not attached.
    pub(super) fn new_leaf(&self) -> Leaf {
        sibling(&self.leaf)
    }
}

fn sibling(leaf: &Leaf) -> Leaf {
    // SAFETY: the other leaf has this allocator.
    unsafe { Leaf::new(leaf.kind(), leaf.root().allocator()) }
}

/// Inserts one element in a leaf of a tree at `ndx`, or at the end if there are fewer. If the leaf is full, some of the elements go
/// to a new leaf, whose ref this returns. `len_added` is what the leaf got.
pub(super) fn insert_in_leaf(
    leaf: &mut Leaf,
    range: &mut Range<usize>,
    ndx: usize,
    split: &mut Split,
    insert: &mut dyn FnMut(&mut Leaf, usize),
) -> Option<usize> {
    let len = leaf.len();
    let ndx = ndx.min(len);
    if len < MAX_LEN {
        insert(leaf, ndx); // Throws
        if range.start < range.end {
            range.end += 1;
        }
        return None;
    }

    let mut new_leaf = sibling(leaf);
    new_leaf.create(); // Throws
    if ndx == len {
        insert(&mut new_leaf, 0); // Throws
        split.offset = ndx;
    } else {
        leaf.move_to(&mut new_leaf, ndx); // Throws
        insert(leaf, ndx); // Throws
        split.offset = ndx + 1;
        *range = 0..0;
    }
    split.len = len + 1;
    Some(new_leaf.node_ref())
}

/// An inner node. The array has the offsets, the refs of the children, and the number of elements below, as a tagged integer.
///
/// The offsets are a tagged integer if all children but the last are full: it says how many elements each has. This is the compact
/// form. In the general form they are the ref of an array that says where each child but the first starts.
pub(super) struct Inner {
    array: Array,
    /// Attached in the general form.
    offsets: UnsignedCell,
    /// The index in the tree of the first element.
    start: usize,
}

// SAFETY: this asks for what the function says.
unsafe impl Accessor for Inner {
    fn root(&self) -> &Array {
        &self.array
    }
    fn root_mut(&mut self) -> &mut Array {
        &mut self.array
    }
    unsafe fn init_from_ref(&mut self, r#ref: usize) {
        // SAFETY: same contract. The first element is a tagged integer or the ref of the offsets.
        unsafe {
            self.array.init_from_ref(r#ref);
            if self.array.get(0) & 1 != 0 {
                self.offsets.detach();
            } else {
                self.offsets.init_from_ref(self.array.get_ref(0));
            }
        }
    }
}

/// Whether the node is an inner one of a tree, and not a leaf.
///
/// # Safety
/// `ref` must be that of a node in the allocator.
pub(super) unsafe fn is_inner(r#ref: usize, alloc: *const u8) -> bool {
    // SAFETY: same contract.
    unsafe { NodeView::new(r#ref, alloc) }.header.is_inner_bptree_node()
}

/// A child of an inner node. A leaf is the one in the [`Cache`].
pub(super) enum Below {
    Leaf,
    Inner(Inner),
}

impl Inner {
    /// Not attached.
    ///
    /// # Safety
    /// `alloc` must be a valid allocator that outlives the node.
    pub(super) unsafe fn new(alloc: *const u8) -> Self {
        // SAFETY: same contract.
        unsafe { Inner { array: Array::new(alloc), offsets: UnsignedCell::new(alloc), start: 0 } }
    }

    fn sibling(&self) -> Self {
        // SAFETY: the other node has this allocator.
        unsafe { Self::new(self.array.allocator()) }
    }

    /// Attaches this to a new node without children or a length.
    pub(super) fn create(&mut self, elements_per_child: usize) {
        self.array.create(L::NodeHeader_type_InnerBptreeNode, false, 1, tagged(elements_per_child)); // Throws
    }

    /// The number of children.
    pub(super) fn len(&self) -> usize {
        self.array.len() - 2
    }

    /// The number of elements in all leaves below.
    pub(super) fn tree_len(&self) -> usize {
        untagged(self.array.get(self.array.len() - 1))
    }

    fn elements_per_child(&self) -> usize {
        untagged(self.array.get(0))
    }

    pub(super) fn is_compact(&self) -> bool {
        !self.offsets.is_attached()
    }

    fn child_ref(&self, ndx: usize) -> usize {
        self.array.get_ref(ndx + 1)
    }

    /// Where the child starts in this node.
    fn offset(&self, ndx: usize) -> usize {
        match ndx {
            0 => 0,
            _ if self.is_compact() => ndx * self.elements_per_child(),
            _ => self.offsets.get(ndx - 1) as usize,
        }
    }

    /// Which child has the element.
    fn child_with(&self, ndx: usize) -> usize {
        if self.is_compact() { ndx / self.elements_per_child() } else { self.offsets.upper_bound(ndx as u64) }
    }

    fn change_offsets(&mut self, change: impl FnOnce(&UnsignedCell)) {
        // SAFETY: the array stays in place during the change, and then the offsets have no parent any more.
        unsafe {
            self.offsets.set_parent(self.array.as_parent(), 0);
            change(&self.offsets); // Throws
            self.offsets.set_parent(core::ptr::null_mut(), 0);
        }
    }

    pub(super) fn push_len(&mut self, len: usize) {
        self.array.push(tagged(len)); // Throws
    }

    fn change_len(&mut self, difference: i64) {
        let last = self.array.len() - 1;
        self.array.set(last, self.array.get(last) + difference * 2); // Throws
    }

    /// `offset` says where the child starts. It counts only in the general form, and not for the first child.
    pub(super) fn push_child(&mut self, r#ref: usize, offset: usize) {
        self.array.push(r#ref as i64); // Throws
        if offset != 0 && !self.is_compact() {
            self.change_offsets(|offsets| offsets.push(offset as u64)); // Throws
        }
    }

    /// The ref of the first child, which this node does not have then.
    pub(super) fn take_first_child(&mut self) -> usize {
        let first = self.child_ref(0);
        self.array.set(1, 0); // Throws
        first
    }

    /// Changes the node to the general form.
    pub(super) fn ensure_offsets(&mut self) {
        if !self.is_compact() {
            return;
        }
        let per_child = self.elements_per_child();
        let len = self.array.len().saturating_sub(3);
        self.offsets.create(len, (len * per_child) as u64); // Throws
        for ndx in 0..len {
            self.offsets.set(ndx, ((ndx + 1) * per_child) as u64);
        }
        self.array.set(0, self.offsets.node_ref() as i64); // Throws
    }

    /// Removes a child and frees its nodes. Only for the general form.
    fn remove_child(&mut self, ndx: usize) {
        let r#ref = self.child_ref(ndx);
        self.array.remove(ndx + 1); // Throws
        // SAFETY: the node was the owner of the child, and has no ref to it any more.
        drop(unsafe { OwnedNode::new(r#ref, self.array.allocator()) });
        let len = self.offsets.len();
        if len != 0 {
            self.change_offsets(|offsets| offsets.remove(ndx.min(len - 1))); // Throws
        }
    }

    /// Moves the children from `ndx` to the end of `to`. They start `shift` later there. Only for the general form.
    fn move_children(&mut self, to: &mut Inner, ndx: usize, shift: isize) {
        for ndx in ndx..self.len() {
            to.push_child(self.child_ref(ndx), self.offset(ndx).wrapping_add_signed(shift)); // Throws
        }
        self.array.truncate(ndx + 1); // Throws
        if ndx > 0 {
            self.change_offsets(|offsets| offsets.truncate(ndx - 1)); // Throws
        }
    }

    /// Attaches an accessor to the child. If it is a leaf, that is the cached one. The result has no parent, so it can not change.
    fn child(&self, cache: &mut Cache, ndx: usize) -> Below {
        let (r#ref, start) = (self.child_ref(ndx), self.start + self.offset(ndx));
        // SAFETY: all children are nodes of the tree.
        unsafe {
            if is_inner(r#ref, self.array.allocator()) {
                let mut child = self.sibling();
                child.init_from_ref(r#ref);
                child.start = start;
                Below::Inner(child)
            } else {
                cache.leaf.init_from_ref(r#ref);
                cache.range = start..start + cache.leaf.len();
                Below::Leaf
            }
        }
    }

    /// Calls `f` with the leaf that has the element, and the index there. The leaf can change.
    pub(super) fn access(&mut self, cache: &mut Cache, ndx: usize, f: &mut dyn FnMut(&mut Leaf, usize)) {
        let child_ndx = self.child_with(ndx);
        let ndx = ndx - self.offset(child_ndx);
        match self.child(cache, child_ndx) {
            Below::Leaf => f(&mut Child::new(&mut cache.leaf, &mut self.array, child_ndx + 1), ndx), // Throws
            Below::Inner(mut child) => {
                Child::new(&mut child, &mut self.array, child_ndx + 1).access(cache, ndx, f) // Throws
            }
        }
    }

    /// Calls `f` with each leaf and the index in the tree of its first element, until that says to stop. The leaves can change, but not
    /// their number of elements.
    pub(super) fn traverse(&mut self, cache: &mut Cache, f: &mut dyn FnMut(&mut Leaf, usize) -> Control) -> Control {
        for ndx in 0..self.len() {
            let start = self.start + self.offset(ndx);
            let control = match self.child(cache, ndx) {
                Below::Leaf => f(&mut Child::new(&mut cache.leaf, &mut self.array, ndx + 1), start), // Throws
                Below::Inner(mut child) => Child::new(&mut child, &mut self.array, ndx + 1).traverse(cache, f), // Throws
            };
            if control == Control::Stop {
                return control;
            }
        }
        Control::GoOn
    }

    /// Inserts one element at `ndx`, or at the end if that is `usize::MAX`. Returns the ref of a new sibling if this node was divided.
    pub(super) fn insert(
        &mut self,
        cache: &mut Cache,
        mut ndx: usize,
        split: &mut Split,
        insert: &mut dyn FnMut(&mut Leaf, usize),
    ) -> Option<usize> {
        let child_ndx = if ndx == usize::MAX {
            self.len() - 1
        } else {
            self.ensure_offsets(); // Throws
            let child_ndx = self.child_with(ndx);
            ndx -= self.offset(child_ndx);
            child_ndx
        };
        let new_ref = match self.child(cache, child_ndx) {
            Below::Leaf => {
                let mut leaf = Child::new(&mut cache.leaf, &mut self.array, child_ndx + 1);
                insert_in_leaf(&mut leaf, &mut cache.range, ndx, split, insert) // Throws
            }
            Below::Inner(mut child) => {
                Child::new(&mut child, &mut self.array, child_ndx + 1).insert(cache, ndx, split, insert) // Throws
            }
        };
        if let Some(new_ref) = new_ref {
            return self.insert_child(child_ndx, new_ref, split); // Throws
        }
        self.change_len(1); // Throws
        if !self.is_compact() {
            self.change_offsets(|offsets| offsets.adjust_from(child_ndx, 1)); // Throws
        }
        None
    }

    /// Inserts the part that was divided from a child, after an insertion. Returns the ref of a new sibling if this node was divided
    /// for that.
    fn insert_child(&mut self, child_ndx: usize, new_ref: usize, split: &mut Split) -> Option<usize> {
        let new_ndx = child_ndx + 1;
        let len = self.len();
        let offset = self.offset(child_ndx);
        if len < MAX_LEN {
            self.change_len(1); // Throws
            if !self.is_compact() {
                self.change_offsets(|offsets| {
                    offsets.insert(child_ndx, (offset + split.offset) as u64); // Throws
                    offsets.adjust_from(child_ndx + 1, 1); // Throws
                });
            }
            self.array.insert(new_ndx + 1, new_ref as i64); // Throws
            return None;
        }

        let mut sibling = self.sibling();
        if self.is_compact() {
            sibling.create(self.elements_per_child()); // Throws
        } else {
            sibling.create(0); // Throws
            sibling.ensure_offsets(); // Throws
        }
        let this_len;
        let both_len;
        if new_ndx == len {
            this_len = offset + split.offset;
            both_len = offset + split.len;
            sibling.push_child(new_ref, 0); // Throws
            self.array.set(self.array.len() - 1, tagged(this_len)); // Throws
        } else {
            this_len = offset + split.len;
            both_len = self.tree_len() + 1;
            self.move_children(&mut sibling, new_ndx, 1 - this_len as isize); // Throws
            self.push_child(new_ref, offset + split.offset); // Throws
            self.push_len(this_len); // Throws
        }
        sibling.push_len(both_len - this_len); // Throws
        *split = Split { offset: this_len, len: both_len };
        Some(sibling.array.node_ref())
    }

    /// Removes one element. Returns the number of children then, or 0 if there are no elements any more.
    pub(super) fn erase(&mut self, cache: &mut Cache, ndx: usize) -> usize {
        self.ensure_offsets(); // Throws
        let child_ndx = self.child_with(ndx);
        let ndx = ndx - self.offset(child_ndx);
        let mut child = self.child(cache, child_ndx);
        let child_len = match &mut child {
            Below::Leaf => {
                let mut leaf = Child::new(&mut cache.leaf, &mut self.array, child_ndx + 1);
                leaf.erase(ndx); // Throws
                let len = leaf.len();
                drop(leaf);
                if len == 0 {
                    cache.invalidate();
                } else if !cache.range.is_empty() {
                    cache.range.end -= 1;
                }
                len
            }
            Below::Inner(child) => Child::new(child, &mut self.array, child_ndx + 1).erase(cache, ndx), // Throws
        };

        self.change_len(-1); // Throws
        self.change_offsets(|offsets| offsets.adjust_from(child_ndx, -1)); // Throws

        let len = self.len();
        if child_len == 0 {
            if len == 1 {
                return 0; // The parent frees this node.
            }
            self.remove_child(child_ndx); // Throws
            return len - 1;
        }
        let is_merged = child_len < MAX_LEN / 2
            && child_ndx < len - 1
            && match &mut child {
                Below::Leaf => self.merge_leaves(cache, child_ndx), // Throws
                Below::Inner(child) => self.merge_inner(child, child_ndx), // Throws
            };
        if is_merged { len - 1 } else { len }
    }

    /// Whether two nodes with this many elements or children together become one.
    fn can_merge(len: usize) -> bool {
        len < MAX_LEN * 3 / 4
    }

    /// Moves the elements of the next leaf to the cached one, which is the child at `ndx`, if there are few enough.
    fn merge_leaves(&mut self, cache: &mut Cache, ndx: usize) -> bool {
        let next_ndx = ndx + 1;
        let mut next = cache.new_leaf();
        // SAFETY: the child after a leaf is a leaf of the same tree.
        unsafe { next.init_from_ref(self.child_ref(next_ndx)) };
        if !Self::can_merge(cache.leaf.len() + next.len()) {
            return false;
        }
        self.extend_child(ndx); // Throws
        // SAFETY: the array stays in place, and the leaves have no parent after this.
        unsafe {
            let parent = self.array.as_parent();
            next.set_parent(parent, next_ndx + 1);
            cache.leaf.set_parent(parent, ndx + 1);
            next.move_to(&mut cache.leaf, 0); // Throws
            cache.leaf.set_parent(core::ptr::null_mut(), 0);
        }
        cache.invalidate();
        self.remove_child(next_ndx); // Throws
        true
    }

    /// Moves the children of the next node to `child`, which is the child at `ndx`, if there are few enough.
    fn merge_inner(&mut self, child: &mut Inner, ndx: usize) -> bool {
        let next_ndx = ndx + 1;
        let mut next = self.sibling();
        // SAFETY: the child after an inner node is one too.
        unsafe { next.init_from_ref(self.child_ref(next_ndx)) };
        if !Self::can_merge(child.len() + next.len()) {
            return false;
        }
        Child::new(child, &mut self.array, ndx + 1).ensure_offsets(); // Throws
        Child::new(&mut next, &mut self.array, next_ndx + 1).ensure_offsets(); // Throws
        let shift = self.offset(next_ndx) - self.offset(ndx);
        self.extend_child(ndx); // Throws

        let len = child.tree_len() + next.tree_len();
        // SAFETY: as for two leaves.
        unsafe {
            let parent = self.array.as_parent();
            child.array.set_parent((parent, ndx + 1));
            next.array.set_parent((parent, next_ndx + 1));
            child.array.remove(child.array.len() - 1); // Throws
            next.move_children(child, 0, shift as isize); // Throws
            child.push_len(len); // Throws
            child.array.set_parent((core::ptr::null_mut(), 0));
        }
        self.remove_child(next_ndx); // Throws
        true
    }

    /// Makes the child end where the next one ends. The last offset goes away with the next child.
    fn extend_child(&mut self, ndx: usize) {
        if ndx + 1 < self.offsets.len() {
            self.change_offsets(|offsets| offsets.set(ndx, offsets.get(ndx + 1))); // Throws
        }
    }

    /// Divides this node, which has too many children, into nodes that become the children of a new root. This one is freed.
    pub(super) fn split_root(mut self) -> Inner {
        let mut root = self.sibling();
        let (len, per_child, tree_len) = (self.len(), self.elements_per_child(), self.tree_len());
        root.create(MAX_LEN * per_child); // Throws
        root.array.set_context_flag(self.array.context_flag());
        let mut rest = tree_len;
        for start in (0..len).step_by(MAX_LEN) {
            let children = start..len.min(start + MAX_LEN);
            let mut part = self.sibling();
            part.create(per_child); // Throws
            let part_len = (children.len() * per_child).min(rest);
            for ndx in children {
                part.push_child(self.child_ref(ndx), 0); // Throws
            }
            rest -= part_len;
            part.push_len(part_len); // Throws
            root.push_child(part.array.node_ref(), 0); // Throws
        }
        root.push_len(tree_len); // Throws
        self.array.destroy();
        root
    }
}

fn tagged(value: usize) -> i64 {
    (value << 1 | 1) as i64
}

fn untagged(value: i64) -> usize {
    value as usize >> 1
}

/// A leaf of this kind.
///
/// # Safety
/// As for [`Leaf::new`].
pub(super) unsafe fn new_cache(kind: Kind, alloc: *const u8) -> Cache {
    // SAFETY: same contract.
    Cache { leaf: unsafe { Leaf::new(kind, alloc) }, range: 0..0 }
}
