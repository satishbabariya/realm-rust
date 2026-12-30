//! `object-store/util/scheduler.cpp`: brings work to the thread of a realm.

#![forbid(unsafe_code)]

use std::any::Any;
use std::sync::{Arc, Mutex, PoisonError};

#[cfg(not(test))]
use crate::terminate::terminate_at;

/// `util::Scheduler`
///
/// The thread of a realm and the thread of the notifiers can use it at the same time.
pub(crate) trait Scheduler: Any {
    /// Has the function called on the thread of the scheduler later. It is dropped if that is not possible. Can throw.
    fn invoke(&self, function: Work);

    /// True if the caller is on the thread of the scheduler.
    fn is_on_thread(&self) -> bool;

    /// True if both are for the same thread.
    fn is_same_as(&self, other: &dyn Scheduler) -> bool;

    /// True if `invoke` works.
    fn can_invoke(&self) -> bool;
}

/// What a [`Scheduler`] has to do. It is called once.
pub(crate) type Work = Box<dyn Fn()>;

impl PartialEq for dyn Scheduler {
    fn eq(&self, other: &Self) -> bool {
        self.is_same_as(other)
    }
}

/// `FrozenScheduler`: that of a realm that never changes, which all threads can use.
struct FrozenScheduler {
    version: u64,
}

impl Scheduler for FrozenScheduler {
    fn invoke(&self, _: Work) {}

    fn is_on_thread(&self) -> bool {
        true
    }

    fn is_same_as(&self, other: &dyn Scheduler) -> bool {
        let other: &dyn Any = other;
        other.downcast_ref::<Self>().is_some_and(|other| other.version == self.version)
    }

    fn can_invoke(&self) -> bool {
        false
    }
}

/// `Scheduler::make_frozen(version)`
pub(crate) fn make_frozen(version: u64) -> Arc<dyn Scheduler> {
    Arc::new(FrozenScheduler { version })
}

/// `Scheduler::make_default()`: stops the process, because this platform has none, and the C API cannot set one.
#[cfg(not(test))]
pub(crate) fn make_default() -> Arc<dyn Scheduler> {
    terminate_at(
        c"No built-in scheduler implementation for this platform. Register your own with Scheduler::set_default_factory()",
        concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/util/scheduler.cpp\0"),
        142,
    )
}

/// `InvocationQueue`: the work for a thread, which other threads can add.
#[derive(Default)]
pub(crate) struct WorkQueue(Mutex<Vec<Work>>);

impl WorkQueue {
    pub(crate) fn push(&self, work: Work) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(work);
    }

    /// Does all of the work. If something throws, the rest is dropped.
    pub(crate) fn invoke_all(&self) {
        let all = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        // What the functions own lives until all of them have been called.
        all.iter().for_each(|work| work()); // Throws
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    #[test]
    fn the_work_is_done_in_order_and_dropped_at_the_end() {
        struct Logs(Rc<RefCell<Vec<String>>>, usize);
        impl Drop for Logs {
            fn drop(&mut self) {
                self.0.borrow_mut().push(format!("drop {}", self.1));
            }
        }
        let log = Rc::default();
        let queue = WorkQueue::default();
        for i in 0..2 {
            let logs = Logs(Rc::clone(&log), i);
            queue.push(Box::new(move || logs.0.borrow_mut().push(format!("call {}", logs.1))));
        }
        queue.invoke_all();
        assert_eq!(*log.borrow(), ["call 0", "call 1", "drop 0", "drop 1"]);
        queue.invoke_all();
        assert_eq!(log.borrow().len(), 4);
    }

    #[test]
    fn frozen_schedulers_are_the_same_for_the_same_version() {
        assert!(*make_frozen(3) == *make_frozen(3));
        assert!(*make_frozen(3) != *make_frozen(4));
        assert!(make_frozen(3).is_on_thread() && !make_frozen(3).can_invoke());
    }
}
