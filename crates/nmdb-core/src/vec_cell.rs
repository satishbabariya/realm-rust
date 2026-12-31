//! A vector that changes through a shared reference.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;

/// A vector in an object that has several references to it. No method returns a reference into the vector, so
/// it can change between any two calls. Several threads can read it at the same time if none changes it.
#[derive(Default)]
pub struct VecCell<T: Copy>(UnsafeCell<Vec<T>>);

impl<T: Copy> VecCell<T> {
    pub(crate) const fn new() -> Self {
        VecCell(UnsafeCell::new(Vec::new()))
    }

    /// Runs `read`, which only copies from the vector.
    fn read<R>(&self, read: impl FnOnce(&Vec<T>) -> R) -> R {
        // SAFETY: nothing changes the vector until `read` returns, because it runs no other code that could
        // reach it.
        read(unsafe { &*self.0.get() })
    }

    /// Runs `change`. Changing a vector of values that are `Copy` runs no other code that could reach it.
    fn change<R>(&self, change: impl FnOnce(&mut Vec<T>) -> R) -> R {
        // SAFETY: the vector is used in no other way until `change` returns.
        change(unsafe { &mut *self.0.get() })
    }

    pub(crate) fn len(&self) -> usize {
        self.read(Vec::len)
    }

    /// The element at `ndx`, which must exist.
    pub(crate) fn at(&self, ndx: usize) -> T {
        self.read(|vec| vec[ndx])
    }

    pub(crate) fn get(&self, ndx: usize) -> Option<T> {
        self.read(|vec| vec.get(ndx).copied())
    }

    /// Copies of the elements. It ends at the length at the time of each step.
    pub(crate) fn iter(&self) -> impl Iterator<Item = T> + '_ {
        (0..).map_while(|ndx| self.get(ndx))
    }

    pub(crate) fn set(&self, ndx: usize, value: T) {
        self.replace(ndx, value);
    }

    pub(crate) fn push(&self, value: T) {
        self.change(|vec| vec.push(value));
    }

    /// Sets the element at `ndx` and returns the old one.
    pub(crate) fn replace(&self, ndx: usize, value: T) -> T {
        self.change(|vec| core::mem::replace(&mut vec[ndx], value))
    }

    /// Keeps the buffer.
    pub(crate) fn clear(&self) {
        self.change(Vec::clear)
    }

    /// Removes the element at `ndx`. Panics if there is no such element.
    pub(crate) fn erase(&self, ndx: usize) {
        self.change(|vec| vec.remove(ndx));
    }

    pub(crate) fn resize(&self, len: usize, value: T) {
        self.change(|vec| vec.resize(len, value))
    }

    /// Frees the buffer. The vector is then empty.
    pub(crate) fn free(&self) {
        self.take();
    }

    /// Moves the vector out. This is then empty.
    pub(crate) fn take(&self) -> Vec<T> {
        self.change(core::mem::take)
    }

    /// Takes the elements of `other` in place of its own.
    pub(crate) fn move_from(&self, other: Vec<T>) {
        self.change(|vec| *vec = other)
    }
}

impl<T: Copy> Clone for VecCell<T> {
    fn clone(&self) -> Self {
        VecCell(UnsafeCell::new(self.read(Vec::clone)))
    }
}
