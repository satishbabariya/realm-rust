//! Waits for files that have something to read: `epoll` on Linux and Android, and `kqueue` on Apple systems.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

use crate::file::retry;

/// When [`Poller::wait`] returns a file.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum When {
    /// As long as it has something to read.
    HasData,
    /// Once for each time that something new was written.
    NewData,
}

pub(super) struct Poller(OwnedFd);

/// The result of a system call that returns -1 for an error.
fn check(result: i32) -> io::Result<i32> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
impl Poller {
    pub(super) fn new() -> io::Result<Self> {
        // SAFETY: the function has no pointers, and the file is new.
        unsafe { Ok(Poller(OwnedFd::from_raw_fd(check(libc::epoll_create1(libc::EPOLL_CLOEXEC))?))) }
    }

    fn control(&self, operation: i32, fd: BorrowedFd<'_>, mut event: libc::epoll_event) -> io::Result<()> {
        // SAFETY: both files are open, and the event is only used in the call.
        check(unsafe { libc::epoll_ctl(self.0.as_raw_fd(), operation, fd.as_raw_fd(), &raw mut event) }).map(drop)
    }

    /// From now on, [`wait`](Self::wait) returns `id` for this file.
    pub(super) fn add(&self, fd: BorrowedFd<'_>, id: u64, when: When) -> io::Result<()> {
        let flags = if when == When::NewData { libc::EPOLLIN | libc::EPOLLET } else { libc::EPOLLIN };
        self.control(libc::EPOLL_CTL_ADD, fd, libc::epoll_event { events: flags as u32, u64: id })
    }

    pub(super) fn remove(&self, fd: BorrowedFd<'_>) -> io::Result<()> {
        self.control(libc::EPOLL_CTL_DEL, fd, libc::epoll_event { events: 0, u64: 0 })
    }

    /// Waits for one of the files.
    pub(super) fn wait(&self) -> io::Result<u64> {
        let mut event = libc::epoll_event { events: 0, u64: 0 };
        // SAFETY: there is room for one event.
        retry(|| check(unsafe { libc::epoll_wait(self.0.as_raw_fd(), &raw mut event, 1, -1) }))?;
        Ok(event.u64)
    }
}

#[cfg(target_vendor = "apple")]
impl Poller {
    pub(super) fn new() -> io::Result<Self> {
        // SAFETY: the function has no arguments, and the file is new.
        let queue = unsafe { OwnedFd::from_raw_fd(check(libc::kqueue())?) };
        // SAFETY: this only passes numbers.
        check(unsafe { libc::fcntl(queue.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) })?;
        Ok(Poller(queue))
    }

    fn event(fd: BorrowedFd<'_>, id: u64, flags: u16) -> libc::kevent {
        let (ident, udata) = (fd.as_raw_fd() as usize, core::ptr::without_provenance_mut(id as usize));
        libc::kevent { ident, filter: libc::EVFILT_READ, flags, fflags: 0, data: 0, udata }
    }

    fn control(&self, event: libc::kevent) -> io::Result<()> {
        let nothing = core::ptr::null_mut();
        // SAFETY: the queue is open, the call reads one event, and there is no room for results.
        check(unsafe { libc::kevent(self.0.as_raw_fd(), &raw const event, 1, nothing, 0, core::ptr::null()) }).map(drop)
    }

    /// From now on, [`wait`](Self::wait) returns `id` for this file.
    pub(super) fn add(&self, fd: BorrowedFd<'_>, id: u64, when: When) -> io::Result<()> {
        let clear = if when == When::NewData { libc::EV_CLEAR } else { 0 };
        self.control(Self::event(fd, id, libc::EV_ADD | clear))
    }

    pub(super) fn remove(&self, fd: BorrowedFd<'_>) -> io::Result<()> {
        self.control(Self::event(fd, 0, libc::EV_DELETE))
    }

    /// Waits for one of the files.
    pub(super) fn wait(&self) -> io::Result<u64> {
        let mut event =
            libc::kevent { ident: 0, filter: 0, flags: 0, fflags: 0, data: 0, udata: core::ptr::null_mut() };
        let nothing = core::ptr::null();
        retry(|| {
            // SAFETY: there is room for one event, and no time limit.
            check(unsafe { libc::kevent(self.0.as_raw_fd(), nothing, 0, &raw mut event, 1, core::ptr::null()) })
        })?;
        Ok(event.udata.addr() as u64)
    }
}
