//! Accessors whose node belongs to the node of another accessor.

use core::ops::{Deref, DerefMut};

use crate::array::{Array, Place};
use crate::types::NodeRef;

/// What is attached to a node, and maybe to nodes below that.
pub(crate) trait Accessor {
    /// The array of the node at the top.
    fn root(&self) -> &Array;
    fn root_mut(&mut self) -> &mut Array;

    /// Attaches the accessor to the nodes from `ref` down, which must have the format of this accessor.
    fn init_from_ref(&mut self, r#ref: NodeRef);
}

impl Accessor for Array {
    fn root(&self) -> &Array {
        self
    }
    fn root_mut(&mut self) -> &mut Array {
        self
    }
    fn init_from_ref(&mut self, r#ref: NodeRef) {
        Array::init_from_ref(self, r#ref)
    }
}

/// Attaches `child` to the node whose ref is element `ndx` of `parent`. The two must be parts of one accessor, so that the
/// node has the format of `child`.
pub(super) fn attach<T: Accessor>(child: &mut T, parent: &Array, ndx: usize) {
    child.init_from_ref(parent.child_at(ndx))
}

/// An accessor that has its parent, so that it can change.
pub(crate) struct Child<'a, T: Accessor>(&'a mut T);

impl<'a, T: Accessor> Child<'a, T> {
    /// `child` for changes: its ref is element `ndx` of `parent`, which gets the new one if the node moves.
    pub(crate) fn new(child: &'a mut T, parent: &'a mut Array, ndx: usize) -> Self {
        // SAFETY: the parent stays in place for as long as this, and `drop` removes it.
        unsafe { child.root_mut().set_parent(parent.place(ndx)) };
        Child(child)
    }
}

impl<T: Accessor> Deref for Child<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0
    }
}

impl<T: Accessor> DerefMut for Child<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.0
    }
}

impl<T: Accessor> Drop for Child<'_, T> {
    fn drop(&mut self) {
        self.0.root_mut().set_parent(Place::NONE)
    }
}
