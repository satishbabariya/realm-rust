//! `object-store/c_api/scheduler.cpp`: schedulers that the user implements.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::any::Any;
use core::ffi::c_void;
use core::ptr::null;
use std::sync::Arc;

use super::handle::{AnyHandle, Content, Handle, OwnedHandle};
use super::{user_code, wrap_err};
use crate::error::noexcept;
use crate::object_store::scheduler::{make_default, Scheduler, Work, WorkQueue};

/// `realm_free_userdata_func_t`
type FreeFn = unsafe extern "C-unwind" fn(*mut c_void);
/// `realm_scheduler_notify_func_t`
type NotifyFn = unsafe extern "C-unwind" fn(*mut c_void, &WorkQueue);
/// `realm_scheduler_is_on_thread_func_t` or `realm_scheduler_can_deliver_notifications_func_t`
type TestFn = unsafe extern "C-unwind" fn(*mut c_void) -> bool;
/// `realm_scheduler_is_same_as_func_t`
type IsSameFn = unsafe extern "C-unwind" fn(*const c_void, *const c_void) -> bool;

/// `realm_scheduler_t`
pub(crate) type SchedulerHandle = Handle<Arc<dyn Scheduler>>;

impl Content for Arc<dyn Scheduler> {
    fn clone_handle(&self) -> OwnedHandle {
        Handle::new(self.clone()).into()
    }

    fn is_same_as(&self, other: AnyHandle) -> bool {
        other.get().is_some_and(|other: &Self| self == other)
    }
}

/// `CAPIScheduler`: the functions of the user with their data, which is freed when this is dropped.
struct UserScheduler {
    userdata: *mut c_void,
    free: Option<FreeFn>,
    notify: Option<NotifyFn>,
    is_on_thread: Option<TestFn>,
    is_same_as: Option<IsSameFn>,
    can_invoke: Option<TestFn>,
    queue: WorkQueue,
}

impl UserScheduler {
    fn test(&self, test: Option<TestFn>) -> bool {
        // SAFETY: the user gave the function together with the data.
        test.is_some_and(|test| noexcept(|| unsafe { test(self.userdata) }))
    }

    /// The addresses of the functions.
    fn functions(&self) -> [Option<usize>; 5] {
        [
            self.free.map(|function| function as usize),
            self.notify.map(|function| function as usize),
            self.is_on_thread.map(|function| function as usize),
            self.is_same_as.map(|function| function as usize),
            self.can_invoke.map(|function| function as usize),
        ]
    }
}

impl Scheduler for UserScheduler {
    fn invoke(&self, function: Work) {
        if let Some(notify) = self.notify {
            self.queue.push(function);
            // SAFETY: the user gave the function together with the data. The queue lives as long as the scheduler.
            user_code::call(|| unsafe { notify(self.userdata, &self.queue) }) // Throws
        }
    }

    fn is_on_thread(&self) -> bool {
        self.test(self.is_on_thread)
    }

    fn is_same_as(&self, other: &dyn Scheduler) -> bool {
        let other: &dyn Any = other;
        let Some(other) = other.downcast_ref::<Self>().filter(|other| other.functions() == self.functions()) else {
            return false;
        };
        // SAFETY: the user gave the function, which is the same for both, together with the data.
        let ask = |is_same_as: IsSameFn| noexcept(|| unsafe { is_same_as(self.userdata, other.userdata) });
        self.userdata == other.userdata || self.is_same_as.is_some_and(ask)
    }

    fn can_invoke(&self) -> bool {
        self.test(self.can_invoke)
    }
}

impl Drop for UserScheduler {
    fn drop(&mut self) {
        if let Some(free) = self.free {
            // SAFETY: the user gave the function to free this data. It is called once.
            noexcept(|| unsafe { free(self.userdata) });
        }
    }
}

/// `realm_scheduler_t* realm_scheduler_new(...)`
///
/// # Safety
/// The functions must be correct for `userdata` on every thread, until the last reference to the scheduler is gone.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_scheduler_new(
    userdata: *mut c_void,
    free: Option<FreeFn>,
    notify: Option<NotifyFn>,
    is_on_thread: Option<TestFn>,
    is_same_as: Option<IsSameFn>,
    can_invoke: Option<TestFn>,
) -> Option<Box<SchedulerHandle>> {
    let queue = WorkQueue::default();
    let scheduler = UserScheduler { userdata, free, notify, is_on_thread, is_same_as, can_invoke, queue };
    #[expect(clippy::arc_with_non_send_sync, reason = "the coordinator, which sends it to other threads, says why that works")]
    let scheduler = Arc::new(scheduler);
    Some(Handle::new(scheduler))
}

/// `void realm_scheduler_perform_work(realm_work_queue_t*)`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_scheduler_perform_work(queue: &WorkQueue) {
    queue.invoke_all() // Throws
}

/// `realm_scheduler_t* realm_scheduler_make_default()`
#[no_mangle]
pub(crate) extern "C-unwind" fn realm_scheduler_make_default() -> Option<Box<SchedulerHandle>> {
    wrap_err(|| Some(Handle::new(make_default())))
}

/// `const realm_scheduler_t* realm_scheduler_get_frozen()`: null, because C++ has not implemented it.
#[no_mangle]
pub(crate) extern "C" fn realm_scheduler_get_frozen() -> *const SchedulerHandle {
    null()
}
