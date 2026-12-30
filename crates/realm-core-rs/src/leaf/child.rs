//! Accessors whose node belongs to the node of another accessor.

use core::ops::{Deref, DerefMut};

use crate::abi::array::Array;

/// What is attached to a node, and maybe to nodes below that.
///
/// # Safety
/// `init_from_ref` must only ask for what it says.
pub(crate) unsafe trait Accessor {
    /// The array of the node at the top.
    fn root(&self) -> &Array;
    fn root_mut(&mut self) -> &mut Array;

    /// Attaches the accessor to the nodes from `ref` down.
    ///
    /// # Safety
    /// `ref` must be that of a node with the format of this accessor, in its allocator. The same goes for the nodes below.
    unsafe fn init_from_ref(&mut self, r#ref: usize);
}

// SAFETY: this is what the function of the array asks for.
unsafe impl Accessor for Array {
    fn root(&self) -> &Array {
        self
    }
    fn root_mut(&mut self) -> &mut Array {
        self
    }
    unsafe fn init_from_ref(&mut self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { Array::init_from_ref(self, r#ref) }
    }
}

/// Attaches `child` to the node whose ref is element `ndx` of `parent`. The two must be parts of one accessor, so that the
/// node has the format of `child`.
pub(super) fn attach<T: Accessor>(child: &mut T, parent: &Array, ndx: usize) {
    let r#ref = parent.get_ref(ndx);
    assert!(r#ref != 0 && r#ref & 1 == 0);
    // SAFETY: the elements of an attached accessor are the refs of nodes with the format for it.
    unsafe { child.init_from_ref(r#ref) }
}

/// An accessor that has its parent, so that it can change.
pub(crate) struct Child<'a, T: Accessor>(&'a mut T);

impl<'a, T: Accessor> Child<'a, T> {
    /// `child` for changes: its ref is element `ndx` of `parent`, which gets the new one if the node moves.
    pub(crate) fn new(child: &'a mut T, parent: &'a mut Array, ndx: usize) -> Self {
        // SAFETY: the parent stays in place for as long as this, and `drop` removes it.
        unsafe { child.root_mut().set_parent((parent.as_parent(), ndx)) };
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
        // SAFETY: no parent is fine.
        unsafe { self.0.root_mut().set_parent((core::ptr::null_mut(), 0)) }
    }
}
