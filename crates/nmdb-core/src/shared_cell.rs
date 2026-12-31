//! A value that can be replaced through a shared reference.

#![forbid(unsafe_code)]

use std::sync::{PoisonError, RwLock};

/// Like a `Cell`, for values that are cheap to clone. Several threads can read it at the same time, which databases that
/// never change need: other threads use them too.
#[derive(Default)]
pub(crate) struct SharedCell<T>(RwLock<T>);

impl<T> SharedCell<T> {
    pub(crate) const fn new(value: T) -> Self {
        SharedCell(RwLock::new(value))
    }

    pub(crate) fn get(&self) -> T
    where
        T: Clone,
    {
        self.with(T::clone)
    }

    /// Calls `read`, which must not use the cell.
    pub(crate) fn with<R>(&self, read: impl FnOnce(&T) -> R) -> R {
        read(&self.0.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Replaces the value. The old one is dropped when the cell has the new one: its destructor can use the cell.
    pub(crate) fn set(&self, value: T) {
        drop(self.replace(value));
    }

    pub(crate) fn replace(&self, value: T) -> T {
        self.update(|old| std::mem::replace(old, value))
    }

    pub(crate) fn take(&self) -> T
    where
        T: Default,
    {
        self.replace(T::default())
    }

    /// Calls `change`, which must not use the cell.
    pub(crate) fn update<R>(&self, change: impl FnOnce(&mut T) -> R) -> R {
        change(&mut self.0.write().unwrap_or_else(PoisonError::into_inner))
    }
}

#[cfg(test)]
mod tests {
    use std::rc::{Rc, Weak};

    use super::*;

    #[test]
    fn the_destructor_of_the_old_value_can_use_the_cell() {
        struct Reads(Weak<SharedCell<Option<Rc<Reads>>>>);
        impl Drop for Reads {
            fn drop(&mut self) {
                if let Some(cell) = self.0.upgrade() {
                    assert!(cell.with(Option::is_none));
                }
            }
        }
        let cell = Rc::new(SharedCell::default());
        cell.set(Some(Rc::new(Reads(Rc::downgrade(&cell)))));
        cell.set(None);
        assert!(cell.take().is_none());
    }
}
