//! Callbacks that the user can add and remove at any time.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

/// Callbacks in the order in which they were added. A callback can add and remove callbacks.
pub(crate) struct Registry<T> {
    callbacks: RefCell<BTreeMap<u64, T>>,
    next_token: Cell<u64>,
}

impl<T> Default for Registry<T> {
    fn default() -> Self {
        Registry { callbacks: RefCell::default(), next_token: Cell::new(0) }
    }
}

/// The last callback is dropped first, as in C++. The user sees this order.
impl<T> Drop for Registry<T> {
    fn drop(&mut self) {
        while let Some(callback) = self.callbacks.get_mut().pop_last() {
            drop(callback);
        }
    }
}

impl<T: Clone> Registry<T> {
    /// The result is the token of the callback.
    pub(crate) fn add(&self, callback: T) -> u64 {
        let token = self.next_token.get();
        self.next_token.set(token + 1);
        self.callbacks.borrow_mut().insert(token, callback);
        token
    }

    pub(crate) fn remove(&self, token: u64) {
        // The destructor of the callback calls the user, so the map must not be borrowed then.
        let callback = self.callbacks.borrow_mut().remove(&token);
        drop(callback);
    }

    /// The first callback whose token is not less than this.
    fn at_or_after(&self, token: u64) -> Option<(u64, T)> {
        let callbacks = self.callbacks.borrow();
        callbacks.range(token..).next().map(|(&token, callback)| (token, callback.clone()))
    }

    /// This includes the callbacks that are added meanwhile.
    pub(crate) fn for_each(&self, mut f: impl FnMut(u64, &T)) {
        let mut next = 0;
        while let Some((token, callback)) = self.at_or_after(next) {
            f(token, &callback); // Throws
            next = token + 1;
        }
    }
}

/// A callback without parameters.
pub(crate) type Notify = Rc<dyn Fn()>;

impl Registry<(u64, Notify)> {
    /// Calls and removes the callbacks for this version or an earlier one.
    pub(crate) fn run_until(&self, version: u64) {
        let mut done = Vec::new();
        self.for_each(|token, (expected, callback)| {
            if *expected <= version {
                callback(); // Throws
                done.push(token);
            }
        });
        done.into_iter().for_each(|token| self.remove(token));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Log = Rc<RefCell<Vec<u32>>>;

    fn callback(log: &Log, number: u32) -> Notify {
        let log = log.clone();
        Rc::new(move || log.borrow_mut().push(number))
    }

    #[test]
    fn callbacks_can_add_and_remove_callbacks() {
        let (registry, log) = (Rc::new(Registry::<Notify>::default()), Log::default());
        let removed = Rc::new(Cell::new(0));
        let first = {
            let (registry, log, removed) = (Rc::downgrade(&registry), log.clone(), removed.clone());
            move || {
                log.borrow_mut().push(1);
                let registry = registry.upgrade().unwrap();
                registry.remove(removed.get());
                registry.add(callback(&log, 4));
            }
        };
        registry.add(Rc::new(first));
        removed.set(registry.add(callback(&log, 2)));
        registry.add(callback(&log, 3));
        registry.for_each(|_, callback| callback());
        assert_eq!(*log.borrow(), [1, 3, 4]);
    }

    #[test]
    fn callbacks_for_a_version_run_once() {
        let (registry, log) = (Registry::default(), Log::default());
        for version in [5, 3, 4] {
            registry.add((version, callback(&log, version as u32)));
        }
        registry.run_until(2);
        assert!(log.borrow().is_empty());
        registry.run_until(4);
        assert_eq!(*log.borrow(), [3, 4]);
        registry.run_until(9);
        assert_eq!(*log.borrow(), [3, 4, 5]);
    }
}
