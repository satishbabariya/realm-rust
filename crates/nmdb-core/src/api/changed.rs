//! Waiting for a new version of a database, from another thread or process.

use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll, Waker};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use super::error::{attempt, Result};
use crate::object_store::scheduler::{Scheduler, Work};
use crate::object_store::shared_database::DatabaseRef;

/// Tells those that wait for a database when there may be a new version. A thread of the core sets it.
#[derive(Default)]
pub(super) struct Signal {
    state: Mutex<State>,
    is_set: Condvar,
}

#[derive(Default)]
struct State {
    /// How often the signal was set.
    count: u64,
    wakers: Vec<Waker>,
}

impl Signal {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self) {
        let wakers = {
            let mut state = self.lock();
            state.count += 1;
            core::mem::take(&mut state.wakers)
        };
        self.is_set.notify_all();
        wakers.into_iter().for_each(Waker::wake);
    }
}

/// The scheduler of a database that is for one thread. The database changes only when the program says so, not when there is a new version.
pub(super) struct OneThread {
    thread: ThreadId,
    signal: Arc<Signal>,
}

impl OneThread {
    pub(super) fn new(signal: Arc<Signal>) -> Self {
        OneThread { thread: std::thread::current().id(), signal }
    }
}

impl Scheduler for OneThread {
    /// The function would bring the database to the newest version.
    fn invoke(&self, _: Work) {
        self.signal.set();
    }

    fn is_on_thread(&self) -> bool {
        self.thread == std::thread::current().id()
    }

    fn is_same_as(&self, other: &dyn Scheduler) -> bool {
        let other: &dyn core::any::Any = other;
        other.downcast_ref::<Self>().is_some_and(|other| other.thread == self.thread)
    }

    fn can_invoke(&self) -> bool {
        false
    }
}

/// Waits until the database is not at the newest version, because another thread or process wrote to the file. The database does not change
/// by that: call [`refresh`](super::Database::refresh) then.
///
/// It is a future for programs with an executor. Others call [`wait`](Self::wait).
#[must_use = "it only waits when it is polled, or with `wait`"]
pub struct Changed<'a> {
    database: &'a DatabaseRef,
    signal: &'a Signal,
}

impl<'a> Changed<'a> {
    /// The signal must be the one of the database.
    pub(super) fn new(database: &'a DatabaseRef, signal: &'a Signal) -> Self {
        Changed { database, signal }
    }

    fn is_ready(&self) -> Result<bool> {
        attempt(|| self.database.coordinator().can_advance(self.database))
    }

    /// Blocks the thread until there is a newer version, but not longer than `limit`. True if there is one.
    pub fn wait(self, limit: Duration) -> Result<bool> {
        // A limit that is too large for the clock is none.
        let end = Instant::now().checked_add(limit);
        loop {
            // A signal after this line ends the wait below.
            let count = self.signal.lock().count;
            if self.is_ready()? {
                return Ok(true);
            }
            let state = self.signal.lock();
            let is_waiting = |state: &mut State| state.count == count;
            let ignored = PoisonError::into_inner;
            match end {
                None => drop(self.signal.is_set.wait_while(state, is_waiting).unwrap_or_else(ignored)),
                Some(end) => {
                    let left = end.saturating_duration_since(Instant::now());
                    let (state, result) = self.signal.is_set.wait_timeout_while(state, left, is_waiting).unwrap_or_else(|error| error.into_inner());
                    drop(state);
                    if result.timed_out() {
                        return self.is_ready();
                    }
                }
            }
        }
    }
}

impl Future for Changed<'_> {
    type Output = Result<()>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Result<()>> {
        let waker = context.waker();
        {
            // Before the check, so that no version is missed.
            let mut state = self.signal.lock();
            if !state.wakers.iter().any(|known| known.will_wake(waker)) {
                state.wakers.push(waker.clone());
            }
        }
        match self.is_ready() {
            Ok(false) => Poll::Pending,
            result => Poll::Ready(result.map(|_| ())),
        }
    }
}
