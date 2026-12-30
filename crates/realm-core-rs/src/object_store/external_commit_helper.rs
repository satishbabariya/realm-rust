//! `object-store/impl/epoll/external_commit_helper.cpp`: tells all processes that a file has a new version.
//!
//! Each file has a named pipe. Who commits writes to it. One thread of the process waits for the pipes of all files.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{Builder, JoinHandle};

use crate::catch::{catch, StdException};
use crate::cxx::noexcept;
use crate::db::{note_file_path, CommitListener, DBOPTIONS_SYS_TMP_DIR};
use crate::error_codes::code;
use crate::fifo_helper::try_create;
use crate::file::throw_file_error;
use crate::libstdcxx::std_hash;

const O_NONBLOCK: i32 = 0x800;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------
// epoll
// ---------------------------------------------------------------------------

const EPOLL_CLOEXEC: i32 = 0x80000;
const EPOLL_CTL_ADD: i32 = 1;
const EPOLL_CTL_DEL: i32 = 2;
const EPOLLIN: u32 = 1;
/// Only when something new was written.
const EPOLLET: u32 = 1 << 31;

/// `struct epoll_event`
#[cfg_attr(target_arch = "x86_64", repr(C, packed))]
#[cfg_attr(not(target_arch = "x86_64"), repr(C))]
struct EpollEvent {
    events: u32,
    data: u64,
}

extern "C" {
    fn epoll_create1(flags: i32) -> i32;
    fn epoll_ctl(epoll: i32, operation: i32, fd: i32, event: Option<&mut EpollEvent>) -> i32;
    fn epoll_wait(epoll: i32, events: &mut EpollEvent, max: i32, timeout: i32) -> i32;
    fn atexit(function: extern "C" fn()) -> i32;
}

/// Waits for files that have something to read.
struct Epoll(OwnedFd);

impl Epoll {
    fn new() -> io::Result<Self> {
        // SAFETY: the function has no pointers.
        let fd = unsafe { epoll_create1(EPOLL_CLOEXEC) };
        if fd == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the file is new.
        Ok(Epoll(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    fn control(&self, operation: i32, fd: BorrowedFd<'_>, event: Option<&mut EpollEvent>) -> io::Result<()> {
        // SAFETY: both files are open, and the event is only used in the call.
        let result = unsafe { epoll_ctl(self.0.as_raw_fd(), operation, fd.as_raw_fd(), event) };
        if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    /// From now on, [`wait`](Self::wait) returns `id` for this file.
    fn add(&self, fd: BorrowedFd<'_>, id: u64, flags: u32) -> io::Result<()> {
        self.control(EPOLL_CTL_ADD, fd, Some(&mut EpollEvent { events: EPOLLIN | flags, data: id }))
    }

    fn remove(&self, fd: BorrowedFd<'_>) -> io::Result<()> {
        self.control(EPOLL_CTL_DEL, fd, None)
    }

    /// Waits for one of the files.
    fn wait(&self) -> io::Result<u64> {
        loop {
            let mut event = EpollEvent { events: 0, data: 0 };
            // SAFETY: there is room for one event.
            match unsafe { epoll_wait(self.0.as_raw_fd(), &mut event, 1, -1) } {
                0 => {}
                -1 => match io::Error::last_os_error() {
                    error if error.kind() == ErrorKind::Interrupted => {}
                    error => return Err(error),
                },
                _ => return Ok(event.data),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The thread
// ---------------------------------------------------------------------------

/// Called on the thread when there is a new version.
type OnChange = Arc<dyn Fn() + Send + Sync>;

/// The id for the pipe that ends the thread. The others are for the files.
const STOP: u64 = 0;

/// `DaemonThread`: the thread that waits for the named pipes of all files.
struct Daemon {
    epoll: Epoll,
    /// Dropped to end the thread.
    stop: Mutex<Option<PipeWriter>>,
    /// The other end, which must stay open.
    _stopped: PipeReader,
    thread: Mutex<Option<JoinHandle<()>>>,
    live: Mutex<Live>,
    /// Locked during calls, so that the removal of a function waits for a call of it.
    running: Mutex<()>,
}

#[derive(Default)]
struct Live {
    last_id: u64,
    functions: BTreeMap<u64, OnChange>,
}

static DAEMON: Mutex<Option<&'static Daemon>> = Mutex::new(None);

impl Daemon {
    /// `shared()`: starts the thread if this is the first call.
    fn shared() -> io::Result<&'static Daemon> {
        let mut shared = lock(&DAEMON);
        if let Some(daemon) = *shared {
            return Ok(daemon);
        }
        let epoll = Epoll::new()?;
        let (reader, writer) = io::pipe()?;
        epoll.add(reader.as_fd(), STOP, 0)?;
        let daemon: &'static Daemon = Box::leak(Box::new(Daemon {
            epoll,
            stop: Mutex::new(Some(writer)),
            _stopped: reader,
            thread: Mutex::default(),
            live: Mutex::default(),
            running: Mutex::default(),
        }));
        // The stack is as large as that of a C++ thread, because functions of the user can be called there.
        let thread = Builder::new().name("realm-notifier".into()).stack_size(8 << 20).spawn(|| daemon.run())?;
        *lock(&daemon.thread) = Some(thread);
        // SAFETY: the function can be called at any time.
        unsafe { atexit(stop_daemon) };
        *shared = Some(daemon);
        Ok(daemon)
    }

    /// The thread. An exception ends the process.
    fn run(&self) {
        noexcept(|| {
            catch::<StdException>(
                || self.listen(), // Throws
                |exception| {
                    eprintln!("uncaught exception in notifier thread: {}", exception.what().to_string_lossy());
                    exception.rethrow() // Throws
                },
            )
        });
    }

    fn listen(&self) {
        loop {
            let id = self.epoll.wait().expect("a thread can wait for files");
            // When the pipe is closed, there is an event for it too.
            if id == STOP {
                return;
            }
            let _running = lock(&self.running);
            let on_change = lock(&self.live).functions.get(&id).cloned();
            if let Some(on_change) = on_change {
                on_change(); // Throws
            }
        }
    }

    fn add(&self, fd: BorrowedFd<'_>, on_change: OnChange) -> io::Result<u64> {
        let id = {
            let mut live = lock(&self.live);
            live.last_id += 1;
            let id = live.last_id;
            live.functions.insert(id, on_change);
            id
        };
        match self.epoll.add(fd, id, EPOLLET) {
            Ok(()) => Ok(id),
            Err(error) => {
                let on_change = lock(&self.live).functions.remove(&id);
                drop(on_change);
                Err(error)
            }
        }
    }

    /// Removes a function. It is not called any more after this.
    fn remove(&self, fd: BorrowedFd<'_>, id: u64) {
        let on_change = {
            let _running = lock(&self.running);
            lock(&self.live).functions.remove(&id)
        };
        drop(on_change);
        // The file is closed next, which removes it too.
        let _ = self.epoll.remove(fd);
    }
}

/// Ends the thread when the process exits, because it must not use what the process destroys then.
extern "C" fn stop_daemon() {
    let Some(daemon) = *lock(&DAEMON) else { return };
    drop(lock(&daemon.stop).take());
    let thread = lock(&daemon.thread).take();
    if let Some(thread) = thread {
        let _ = thread.join();
    }
}

// ---------------------------------------------------------------------------
// ExternalCommitHelper
// ---------------------------------------------------------------------------

/// `util::normalize_dir(path)`: a path to which the name of a file can be appended.
pub(crate) fn normalize_dir(path: &[u8]) -> Vec<u8> {
    let slash: &[u8] = if path.is_empty() || path.ends_with(b"/") { b"" } else { b"/" };
    [path, slash].concat()
}

/// `ExternalCommitHelper`: the named pipe of a file.
pub(crate) struct ExternalCommitHelper {
    pipe: File,
    path: Box<[u8]>,
    daemon: &'static Daemon,
    id: u64,
}

impl ExternalCommitHelper {
    /// `on_change` is called on another thread when there is a new version of the realm at `path`. The fallback path is for
    /// the pipe if the file system of the realm has none, and can be empty.
    pub(crate) fn new(path: &[u8], fallback_path: &[u8], on_change: OnChange) -> Self {
        let pipe_path = Self::create_pipe(path, fallback_path); // Throws
        let open = || -> io::Result<Self> {
            let pipe_path = OsStr::from_bytes(&pipe_path);
            // If it could only read, it would find the end of the pipe while nobody else writes.
            let pipe = OpenOptions::new().read(true).write(true).custom_flags(O_NONBLOCK).open(pipe_path)?;
            let daemon = Daemon::shared()?;
            let id = daemon.add(pipe.as_fd(), on_change)?;
            Ok(ExternalCommitHelper { pipe, path: path.into(), daemon, id })
        };
        open().unwrap_or_else(|error| throw_io_error(&error, path)) // Throws
    }

    /// Makes the named pipe if there is none, and returns its path.
    fn create_pipe(path: &[u8], fallback_path: &[u8]) -> Vec<u8> {
        let fallbacks = [normalize_dir(fallback_path), normalize_dir(DBOPTIONS_SYS_TMP_DIR.get().as_bytes())];
        let fallbacks = fallbacks.iter().filter(|dir| !dir.is_empty()).map(|dir| {
            // The hash is for paths that are too long, or have characters that this file system does not support.
            let name = format!("realm_{}", std_hash(path));
            note_file_path(&[dir, name.as_bytes()].concat())
        });
        let mut paths = core::iter::once(note_file_path(path)).chain(fallbacks).peekable();
        loop {
            let pipe_path = paths.next().expect("the last one was made, or there was an exception");
            if try_create(&pipe_path, paths.peek().is_some()) {
                return pipe_path; // Throws
            }
        }
    }

    /// `notify_others()`: tells all processes that there is a new version.
    pub(crate) fn notify_others(&self) {
        let notify = || -> io::Result<()> {
            loop {
                // What was written before is read first, so that the pipe does not become full.
                loop {
                    match (&self.pipe).read(&mut [0; 1024]) {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                        Err(error) => return Err(error),
                    }
                }
                match (&self.pipe).write(&[0]) {
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                    result => return result.map(drop),
                }
            }
        };
        notify().unwrap_or_else(|error| throw_io_error(&error, &self.path)) // Throws
    }
}

fn throw_io_error(error: &io::Error, path: &[u8]) -> ! {
    let errno = error.raw_os_error().unwrap_or(0);
    throw_file_error(code::FileOperationFailed, c"Failed to create ExternalCommitHelper: %1", errno, path) // Throws
}

impl CommitListener for ExternalCommitHelper {
    fn on_commit(&self) {
        self.notify_others() // Throws
    }
}

impl Drop for ExternalCommitHelper {
    fn drop(&mut self) {
        self.daemon.remove(self.pipe.as_fd(), self.id);
    }
}
