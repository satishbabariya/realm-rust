//! `object-store/impl/epoll/external_commit_helper.cpp`:
//! `_impl::ExternalCommitHelper` (Linux), its anonymous-namespace
//! `DaemonThread`, and the header-inline `util::normalize_dir` and
//! `std::system_error(int, const error_category&)` the oracle object emits.
//!
//! `ExternalCommitHelper` is `{ RealmCoordinator& m_parent; FdHolder
//! m_notify_fd; }`. Every helper registers its named pipe with the one
//! process-wide `DaemonThread`: an epoll fd, a self-pipe that stops the
//! listener, a mutex-guarded `std::vector<RealmCoordinator*>` of live
//! coordinators, and a second mutex held while a coordinator's `on_change()`
//! runs so `~ExternalCommitHelper` waits for it. The daemon is a function-local
//! static (`__cxa_guard_*`, destroyed through `__cxa_atexit`), as in the
//! oracle.
//!
//! The listener is a `std::thread` whose `_State_impl` (vtable, typeinfo and
//! `_M_run` with the lambda's two catch clauses) is local data in
//! `external_commit_helper.s`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::cxx::{noexcept, operator_delete, operator_new, PendingException, StdStringObj};
use crate::db::{db_get_core_file, format_into, p_string, p_uint};
use crate::serializer::{s_append, s_bytes, s_init_empty, s_len, s_move_assign, s_ptr, string_push_back, string_reserve};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::sync::atomic::{AtomicU8, Ordering};
use crate::terminate::terminate as util_terminate;
use crate::object_store::shared_realm::coordinator::notify::on_change as coordinator_on_change;

core::arch::global_asm!(include_str!("external_commit_helper.s"), options(att_syntax));

// `DaemonThread` (0x80 bytes)
const DT_THREAD: usize = 0;
const DT_EPOLL_FD: usize = 0x8;
const DT_SHUTDOWN_READ_FD: usize = 0xc;
const DT_SHUTDOWN_WRITE_FD: usize = 0x10;
const DT_MUTEX: usize = 0x18;
/// `std::vector<RealmCoordinator*>`: begin, end, end of storage.
const DT_LIVE: usize = 0x40;
const DT_RUNNING_MUTEX: usize = 0x58;
const DT_SIZE: usize = 0x80;

// `ExternalCommitHelper`
const ECH_PARENT: usize = 0;
const ECH_NOTIFY_FD: usize = 8;

// `RealmConfig`
const CONFIG_PATH: usize = 0;
const CONFIG_FIFO_FILES_FALLBACK_PATH: usize = 0x48;

/// `DB::CoreFileType::Note`
const CORE_NOTE: i32 = 3;
/// `sizeof(_State_impl<...>)`: vptr + the lambda's captured `this`.
const STATE_IMPL_SIZE: usize = 0x10;
/// `std::_Hash_bytes` seed of `std::hash<std::string>`.
const HASH_SEED: usize = 0xc70f6907;
/// `vector<T*>::max_size()`
const VECTOR_MAX: usize = usize::MAX / 16;

const EPOLL_CTL_ADD: i32 = 1;
const EPOLL_CTL_DEL: i32 = 2;
const EPOLLIN: u32 = 0x1;
const EPOLLET: u32 = 0x8000_0000;
const F_SETFL: i32 = 4;
const O_NONBLOCK: i32 = 0x800;
const O_RDWR: i32 = 2;
const EINTR: i32 = 4;
const EAGAIN: i32 = 11;

/// `struct epoll_event` (packed on x86-64).
#[repr(C, packed)]
struct EpollEvent {
    events: u32,
    data: u64,
}
const _: () = assert!(core::mem::size_of::<EpollEvent>() == 12);

static FILE_NAME: &[u8] =
    concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/impl/epoll/external_commit_helper.cpp\0").as_bytes();

#[allow(clashing_extern_declarations)]
extern "C" {
    fn __errno_location() -> *mut i32;
    fn epoll_create(size: i32) -> i32;
    fn epoll_ctl(epfd: i32, op: i32, fd: i32, event: *mut EpollEvent) -> i32;
    fn epoll_wait(epfd: i32, events: *mut EpollEvent, max: i32, timeout: i32) -> i32;
    fn pipe(fds: *mut i32) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    fn open(path: *const core::ffi::c_char, flags: i32, ...) -> i32;
    fn close(fd: i32) -> i32;
    fn read(fd: i32, buf: *mut core::ffi::c_void, n: usize) -> isize;
    fn write(fd: i32, buf: *const core::ffi::c_void, n: usize) -> isize;
    fn pthread_self() -> u64;
    fn pthread_setname_np(thread: u64, name: *const core::ffi::c_char) -> i32;
    fn pthread_mutex_lock(m: *mut u8) -> i32;
    fn pthread_mutex_unlock(m: *mut u8) -> i32;
    fn memmove(d: *mut core::ffi::c_void, s: *const core::ffi::c_void, n: usize) -> *mut core::ffi::c_void;
    fn __cxa_guard_acquire(g: *mut u64) -> i32;
    fn __cxa_guard_release(g: *mut u64);
    fn __cxa_guard_abort(g: *mut u64);
    fn __cxa_atexit(f: unsafe extern "C" fn(*mut u8), arg: *mut u8, dso: *mut u8) -> i32;
    static __dso_handle: u8;
    #[link_name = "_ZSt9terminatev"]
    fn std_terminate() -> !;
    #[link_name = "_ZSt11_Hash_bytesPKvmm"]
    fn hash_bytes(p: *const u8, len: usize, seed: usize) -> usize;
    #[link_name = "_ZNSt3_V215system_categoryEv"]
    fn system_category() -> *const u8;
    #[link_name = "_ZTVSt12system_error"]
    static VTABLE_STD_SYSTEM_ERROR: [*const u8; 0];
    #[link_name = "_ZTISt12system_error"]
    static TYPEINFO_STD_SYSTEM_ERROR: u8;
    static realm_rs_ech_state_vtable: [*const u8; 5];
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZSt20__throw_system_errori"]
    fn throw_system_error_code(err: i32) -> !;
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
    #[link_name = "_ZNSt13runtime_errorC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn std_runtime_error_c2(this: *mut u8, what: *const u8);
    #[link_name = "_ZNSt12system_errorD1Ev"]
    fn std_system_error_d1(this: *mut u8);
    #[link_name = "_ZNSt6thread4joinEv"]
    fn thread_join(t: *mut u8);
    #[link_name = "_ZNSt6thread15_M_start_threadESt10unique_ptrINS_6_StateESt14default_deleteIS1_EEPFvvE"]
    fn thread_start(t: *mut u8, state: *mut *mut u8, depend: unsafe extern "C" fn());
    #[link_name = "_ZNSt6thread6_StateD2Ev"]
    fn thread_state_d2(p: *mut u8);
}

/// The field at `off` in `p` (address only).
#[inline]
fn fld<T>(p: *mut u8, off: usize) -> *mut T {
    p.wrapping_add(off).cast()
}

/// This thread's `errno`.
#[inline]
fn errno() -> i32 {
    // SAFETY: `__errno_location` returns this thread's live `errno`.
    unsafe { *__errno_location() }
}

// ---------------------------------------------------------------------------
// std::system_error(int, const error_category&)
// ---------------------------------------------------------------------------

/// `std::system_error::system_error(int ev, const error_category& cat)`:
/// `runtime_error(cat.message(ev))`, then the vtable and `error_code`.
///
/// # Safety
///
/// `this` is `std::system_error` storage; `cat` points to a live `std::error_category`.
#[export_name = "_ZNSt12system_errorC1EiRKNSt3_V214error_categoryE"]
pub unsafe extern "C-unwind" fn std_system_error_c1(this: *mut u8, ev: i32, cat: *const u8) {
    // SAFETY: the caller guarantees both; the category's `message` slot has this signature.
    unsafe {
        let mut msg = StdStringObj::new();
        let mp = msg.ptr();
        let vt = *(cat as *const *const u8);
        let message: unsafe extern "C-unwind" fn(*mut u8, *const u8, i32) -> *mut u8 =
            core::mem::transmute(*(vt.add(crate::abi::layout::ErrorCategory_vt_message) as *const usize));
        message(mp, cat, ev);
        msg.constructed(std_string_dispose);
        std_runtime_error_c2(this, mp);
        msg.destroy();
        *(this as *mut *const u8) = (&raw const VTABLE_STD_SYSTEM_ERROR).cast::<u8>().wrapping_add(16);
        *fld::<i32>(this, crate::abi::layout::StdSystemError_code) = ev;
        *fld::<*const u8>(this, crate::abi::layout::StdSystemError_code + 8) = cat;
    }
}

/// Base-object constructor: identical (no virtual bases).
///
/// # Safety
///
/// As `std_system_error_c1`.
#[export_name = "_ZNSt12system_errorC2EiRKNSt3_V214error_categoryE"]
pub unsafe extern "C-unwind" fn std_system_error_c2(this: *mut u8, ev: i32, cat: *const u8) {
    // SAFETY: the caller guarantees both.
    unsafe {
        std_system_error_c1(this, ev, cat)
    }
}

/// # Safety
///
/// `p` points to a live `std::system_error`, not used again.
unsafe extern "C" fn d_std_system_error(p: *mut u8) {
    // SAFETY: the caller guarantees `p`.
    unsafe {
        std_system_error_d1(p)
    }
}

/// `throw std::system_error(err, std::system_category());`
#[cold]
fn throw_system_error(err: i32) -> ! {
    let pe = PendingException::new(crate::abi::layout::StdSystemError_SIZE);
    // SAFETY: `pe` holds room for a `std::system_error`; the category is
    // the live `system_category()`.
    unsafe { std_system_error_c1(pe.ptr(), err, system_category()) };
    // SAFETY: `pe` now holds a constructed `std::system_error` with that
    // typeinfo and destructor.
    unsafe { pe.throw(&raw const TYPEINFO_STD_SYSTEM_ERROR, d_std_system_error) }
}

// ---------------------------------------------------------------------------
// util::normalize_dir, FdHolder
// ---------------------------------------------------------------------------

/// `std::string util::normalize_dir(const std::string& path)`:
/// `(!path.empty() && path.back() != '/') ? path + '/' : path`. The
/// concatenation is libstdc++'s `__str_concat`: `reserve(size + 1)`, append,
/// push the slash.
///
/// # Safety
///
/// `ret` is writable `std::string` storage; `path` points to a live `std::string`.
#[export_name = "_ZN5realm4util13normalize_dirERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn normalize_dir(ret: *mut u8, path: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees both.
    unsafe {
        let p = s_bytes(path);
        if !p.is_empty() && p[p.len() - 1] != b'/' {
            s_init_empty(ret);
            struct Partial(*mut u8);
            impl Drop for Partial {
                fn drop(&mut self) {
                    // SAFETY: armed only while `ret` holds a constructed string.
                    unsafe { std_string_dispose(self.0) }
                }
            }
            let partial = Partial(ret);
            string_reserve(ret, p.len() + 1);
            s_append(ret, p);
            string_push_back(ret, b'/');
            core::mem::forget(partial);
        } else {
            std_string_from_bytes(ret, p);
        }
        ret
    }
}

/// `void FdHolder::close()`
///
/// # Safety
///
/// `this` points to a live `FdHolder` that owns its descriptor.
#[export_name = "_ZN5realm5_impl8FdHolder5closeEv"]
pub unsafe extern "C-unwind" fn fd_holder_close(this: *mut i32) {
    // SAFETY: the caller guarantees `this`.
    unsafe {
        if *this != -1 {
            close(*this);
        }
        *this = -1;
    }
}

/// `FdHolder::operator=(int)`: closes the old descriptor first.
///
/// # Safety
///
/// `holder` points to a live `FdHolder`; it takes ownership of `fd`.
#[inline]
unsafe fn fd_assign(holder: *mut i32, fd: i32) {
    // SAFETY: the caller guarantees `holder`.
    unsafe {
        fd_holder_close(holder);
        *holder = fd;
    }
}

/// The anonymous `make_non_blocking(fd)`.
fn make_non_blocking(fd: i32) {
    // SAFETY: `fcntl(F_SETFL)` takes any descriptor and reports a bad one.
    if unsafe { fcntl(fd, F_SETFL, O_NONBLOCK) } == -1 {
        throw_system_error(errno());
    }
}

/// The anonymous `notify_fd(fd, read_first)`.
///
/// # Safety
///
/// `fd` is an open descriptor this helper owns.
unsafe fn notify_fd(fd: i32, read_first: bool) {
    // SAFETY: the caller guarantees `fd`; the buffers are local.
    unsafe {
        loop {
            if read_first {
                loop {
                    let mut buff = [0u8; 1024];
                    let actual = read(fd, buff.as_mut_ptr().cast(), buff.len());
                    if actual == 0 {
                        break;
                    }
                    if actual < 0 {
                        let err = errno();
                        if err == EAGAIN {
                            break;
                        }
                        throw_system_error(err);
                    }
                }
            }

            let c = 0u8;
            let ret = write(fd, (&raw const c).cast(), 1);
            if ret == 1 {
                break;
            }
            if ret >= 0 {
                let mut list = [0usize; 2];
                util_terminate(c"Assertion failed: ret < 0".as_ptr().cast(), FILE_NAME.as_ptr(), 93, &mut list);
            }
            let err = errno();
            if err == EAGAIN {
                if !read_first {
                    let mut list = [0usize; 2];
                    util_terminate(c"Assertion failed: read_first".as_ptr().cast(), FILE_NAME.as_ptr(), 96, &mut list);
                }
                continue;
            }
            throw_system_error(err);
        }
    }
}

// ---------------------------------------------------------------------------
// DaemonThread
// ---------------------------------------------------------------------------

/// `DaemonThread::shared()::daemon_thread` and its guard variable.
static mut DAEMON: [u64; DT_SIZE / 8] = [0; DT_SIZE / 8];
static mut DAEMON_GUARD: u64 = 0;

/// A locked `util::CheckedMutex` (a `std::mutex`); a failed lock throws
/// `std::system_error` through `std::__throw_system_error`.
struct Locked(*mut u8);
impl Locked {
    /// # Safety
    ///
    /// `m` points to a live `std::mutex`.
    unsafe fn new(m: *mut u8) -> Self {
        // SAFETY: the caller guarantees `m`.
        unsafe {
            let r = pthread_mutex_lock(m);
            if r != 0 {
                throw_system_error_code(r);
            }
            Locked(m)
        }
    }
}
impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: `new` locked this mutex on this thread.
        unsafe { pthread_mutex_unlock(self.0) };
    }
}

/// # Safety
///
/// `d` points to a live `DaemonThread`.
#[inline]
unsafe fn live(d: *mut u8) -> (*mut *mut u8, *mut *mut u8, *mut *mut u8) {
    // SAFETY: the caller guarantees `d`.
    unsafe {
        (*fld(d, DT_LIVE), *fld(d, DT_LIVE + 8), *fld(d, DT_LIVE + 16))
    }
}

/// `std::find(m_live_coordinators.begin(), end(), c)`
///
/// # Safety
///
/// `d` points to a live `DaemonThread`.
unsafe fn live_find(d: *mut u8, c: *mut u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees `d`.
    unsafe {
        let (mut it, end, _) = live(d);
        while it != end && *it != c {
            it = it.add(1);
        }
        it
    }
}

/// # Safety
///
/// `d` points to a live `DaemonThread`; its vector is not used again.
unsafe fn live_free(d: *mut u8) {
    // SAFETY: the caller guarantees `d`.
    unsafe {
        let (b, _, cap) = live(d);
        if !b.is_null() {
            operator_delete(b.cast(), cap as usize - b as usize);
        }
    }
}

/// `std::thread::_M_thread_deps_never_run()`: empty; only its address is used.
extern "C" fn thread_deps_never_run() {}

/// `_State_impl` complete-object destructor.
///
/// # Safety
///
/// `p` points to the live thread `_State_impl`, not used again.
#[no_mangle]
unsafe extern "C" fn realm_rs_ech_state_d1(p: *mut u8) {
    // SAFETY: the caller guarantees `p`.
    unsafe {
        thread_state_d2(p)
    }
}

/// `_State_impl` deleting destructor.
///
/// # Safety
///
/// `p` points to the live heap thread `_State_impl`, not used again.
#[no_mangle]
unsafe extern "C" fn realm_rs_ech_state_d0(p: *mut u8) {
    // SAFETY: the caller guarantees `p`.
    unsafe {
        thread_state_d2(p);
        operator_delete(p, STATE_IMPL_SIZE);
    }
}

/// `DaemonThread::listen()`, run by the listener's `_M_run` inside the
/// lambda's try/catch.
///
/// # Safety
///
/// `d` points to the live `DaemonThread`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ech_listen(d: *mut u8) {
    // SAFETY: the caller guarantees `d`; live coordinators are only notified under the running mutex.
    unsafe {
        pthread_setname_np(pthread_self(), c"Realm notification listener".as_ptr());
        loop {
            let mut ev = EpollEvent { events: 0, data: 0 };
            let ret = epoll_wait(*fld::<i32>(d, DT_EPOLL_FD), &mut ev, 1, -1);
            if ret == -1 {
                let err = errno();
                if err == EINTR {
                    continue;
                }
                throw_system_error(err);
            }
            if ret == 0 {
                continue;
            }
            let ptr = ev.data as *mut u8;
            if ptr == d {
                return;
            }
            let _running = Locked::new(fld(d, DT_RUNNING_MUTEX));
            {
                let _lock = Locked::new(fld(d, DT_MUTEX));
                if live_find(d, ptr) == live(d).1 {
                    continue;
                }
            }
            coordinator_on_change(ptr);
        }
    }
}

/// `DaemonThread::DaemonThread()` into the zeroed static.
///
/// # Safety
///
/// `d` is the `DaemonThread` static, not yet constructed.
unsafe fn daemon_construct(d: *mut u8) {
    // SAFETY: the caller guarantees `d`.
    unsafe {
        // Members as initialized before the body: no thread, three closed fds,
        // zeroed mutexes and an empty vector.
        core::ptr::write_bytes(d, 0, DT_SIZE);
        *fld::<i32>(d, DT_EPOLL_FD) = -1;
        *fld::<i32>(d, DT_SHUTDOWN_READ_FD) = -1;
        *fld::<i32>(d, DT_SHUTDOWN_WRITE_FD) = -1;

        // If the body throws, the members are destroyed in reverse order.
        struct Members(*mut u8);
        impl Drop for Members {
            fn drop(&mut self) {
                // SAFETY: armed while the members are constructed.
                unsafe {
                    live_free(self.0);
                    fd_holder_close(fld(self.0, DT_SHUTDOWN_WRITE_FD));
                    fd_holder_close(fld(self.0, DT_SHUTDOWN_READ_FD));
                    fd_holder_close(fld(self.0, DT_EPOLL_FD));
                    if *fld::<u64>(self.0, DT_THREAD) != 0 {
                        std_terminate();
                    }
                }
            }
        }
        let members = Members(d);

        fd_assign(fld(d, DT_EPOLL_FD), epoll_create(1));
        if *fld::<i32>(d, DT_EPOLL_FD) == -1 {
            throw_system_error(errno());
        }

        let mut pipe_fd = [0i32; 2];
        if pipe(pipe_fd.as_mut_ptr()) == -1 {
            throw_system_error(errno());
        }
        fd_assign(fld(d, DT_SHUTDOWN_READ_FD), pipe_fd[0]);
        fd_assign(fld(d, DT_SHUTDOWN_WRITE_FD), pipe_fd[1]);
        make_non_blocking(*fld(d, DT_SHUTDOWN_READ_FD));
        make_non_blocking(*fld(d, DT_SHUTDOWN_WRITE_FD));

        let mut event = EpollEvent { events: EPOLLIN, data: d as u64 };
        if epoll_ctl(*fld(d, DT_EPOLL_FD), EPOLL_CTL_ADD, *fld(d, DT_SHUTDOWN_READ_FD), &mut event) != 0 {
            throw_system_error(errno());
        }

        // `m_thread = std::thread([this] {...})`: the temporary thread starts with
        // a `unique_ptr<_State>`, released by `_M_start_thread` on success.
        let state = operator_new(STATE_IMPL_SIZE);
        *(state as *mut *const u8) = (&raw const realm_rs_ech_state_vtable).cast::<*const u8>().add(2).cast();
        *fld::<*mut u8>(state, 8) = d;
        struct StatePtr(*mut u8);
        impl Drop for StatePtr {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: a non-null pointer is the live `_State_impl`; slot
                    // 1 is its deleting destructor.
                    unsafe {
                        let vt = *(self.0 as *const *const unsafe extern "C" fn(*mut u8));
                        (*vt.add(1))(self.0);
                    }
                }
            }
        }
        let mut sp = StatePtr(state);
        let mut id = 0u64;
        thread_start((&raw mut id).cast(), &mut sp.0, thread_deps_never_run);
        drop(sp);
        if *fld::<u64>(d, DT_THREAD) != 0 {
            std_terminate();
        }
        *fld::<u64>(d, DT_THREAD) = id;
        core::mem::forget(members);
    }
}

/// `DaemonThread::~DaemonThread()`, registered with `__cxa_atexit`.
///
/// # Safety
///
/// `d` is the constructed `DaemonThread` static, not used again.
unsafe extern "C" fn daemon_destroy(d: *mut u8) {
    // SAFETY: the caller guarantees `d`.
    unsafe {
        noexcept(|| {
            // The write end of an anonymous pipe: never read first.
            notify_fd(*fld(d, DT_SHUTDOWN_WRITE_FD), false);
            thread_join(fld(d, DT_THREAD));
            live_free(d);
            fd_holder_close(fld(d, DT_SHUTDOWN_WRITE_FD));
            fd_holder_close(fld(d, DT_SHUTDOWN_READ_FD));
            fd_holder_close(fld(d, DT_EPOLL_FD));
            if *fld::<u64>(d, DT_THREAD) != 0 {
                std_terminate();
            }
        })
    }
}

/// `DaemonThread::shared()`: the static, constructed once under its guard.
fn daemon_shared() -> *mut u8 {
    // SAFETY: the static is constructed once under its guard.
    unsafe {
        let d: *mut u8 = (&raw mut DAEMON).cast();
        let g = &raw mut DAEMON_GUARD;
        if (*(g as *const AtomicU8)).load(Ordering::Acquire) == 0 && __cxa_guard_acquire(g) != 0 {
            struct Abort(*mut u64);
            impl Drop for Abort {
                fn drop(&mut self) {
                    // SAFETY: the guard was acquired and not released.
                    unsafe { __cxa_guard_abort(self.0) }
                }
            }
            let abort = Abort(g);
            daemon_construct(d);
            core::mem::forget(abort);
            __cxa_atexit(daemon_destroy, d, (&raw const __dso_handle).cast_mut());
            __cxa_guard_release(g);
        }
        d
    }
}

/// `DaemonThread::add(fd, coordinator)`
///
/// # Safety
///
/// `d` points to the live `DaemonThread`; `fd` is open; `coordinator` is a live `RealmCoordinator`.
unsafe fn daemon_add(d: *mut u8, fd: i32, coordinator: *mut u8) {
    // SAFETY: the caller guarantees the arguments; the vector is changed under the mutex.
    unsafe {
        {
            let _lock = Locked::new(fld(d, DT_MUTEX));
            let (b, e, cap) = live(d);
            if e != cap {
                *e = coordinator;
                *fld::<*mut *mut u8>(d, DT_LIVE + 8) = e.add(1);
            } else {
                // `_M_realloc_insert`: grow to size + max(size, 1).
                let n = e.offset_from(b) as usize;
                if n == VECTOR_MAX {
                    throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
                }
                let mut len = n + n.max(1);
                if len < n || len > VECTOR_MAX {
                    len = VECTOR_MAX;
                }
                let nb = operator_new(len * 8) as *mut *mut u8;
                *nb.add(n) = coordinator;
                if n > 0 {
                    memmove(nb.cast(), b.cast(), n * 8);
                }
                if !b.is_null() {
                    operator_delete(b.cast(), cap as usize - b as usize);
                }
                *fld::<*mut *mut u8>(d, DT_LIVE) = nb;
                *fld::<*mut *mut u8>(d, DT_LIVE + 8) = nb.add(n + 1);
                *fld::<*mut *mut u8>(d, DT_LIVE + 16) = nb.add(len);
            }
        }
        let mut event = EpollEvent { events: EPOLLIN | EPOLLET, data: coordinator as u64 };
        if epoll_ctl(*fld(d, DT_EPOLL_FD), EPOLL_CTL_ADD, fd, &mut event) != 0 {
            throw_system_error(errno());
        }
    }
}

/// `DaemonThread::remove(fd, coordinator)`
///
/// # Safety
///
/// `d` points to the live `DaemonThread`; `coordinator` was added with `fd`.
unsafe fn daemon_remove(d: *mut u8, fd: i32, coordinator: *mut u8) {
    // SAFETY: the caller guarantees the arguments; the vector is changed under both mutexes.
    unsafe {
        {
            let _running = Locked::new(fld(d, DT_RUNNING_MUTEX));
            let _lock = Locked::new(fld(d, DT_MUTEX));
            let it = live_find(d, coordinator);
            let end = live(d).1;
            if it != end {
                let tail = end as usize - it.add(1) as usize;
                if tail != 0 {
                    memmove(it.cast(), it.add(1).cast(), tail);
                }
                *fld::<*mut *mut u8>(d, DT_LIVE + 8) = end.sub(1);
            }
        }
        epoll_ctl(*fld(d, DT_EPOLL_FD), EPOLL_CTL_DEL, fd, core::ptr::null_mut());
    }
}

// ---------------------------------------------------------------------------
// ExternalCommitHelper
// ---------------------------------------------------------------------------

/// A local `std::string` built by `f` (which constructs it in place).
///
/// # Safety
///
/// `f` constructs a `std::string` at the pointer it is given.
#[inline]
unsafe fn local_string(s: &mut StdStringObj, f: impl FnOnce(*mut u8)) {
    f(s.ptr());
    // The caller guarantees `f` constructed the string.
    s.constructed(std_string_dispose);
}

/// `path = DB::get_core_file(base, CoreFileType::Note)`
///
/// # Safety
///
/// `path` and `base` point to live `std::string`s.
unsafe fn assign_note_file(path: *mut u8, base: *const u8) {
    // SAFETY: the caller guarantees both.
    unsafe {
        let mut t = StdStringObj::new();
        local_string(&mut t, |p| {
            db_get_core_file(p.cast(), &*base.cast(), CORE_NOTE as u32);
        });
        s_move_assign(path, t.ptr());
        t.destroy();
    }
}

/// `path = DB::get_core_file(util::format("%1realm_%2", dir,
/// std::hash<std::string>()(config.path)), CoreFileType::Note)`
///
/// # Safety
///
/// `path`, `dir` and `config_path` point to live `std::string`s.
unsafe fn assign_fallback_note_file(path: *mut u8, dir: *const u8, config_path: *const u8) {
    // SAFETY: the caller guarantees them.
    unsafe {
        let hash = hash_bytes(s_ptr(config_path), s_len(config_path), HASH_SEED);
        let mut name = StdStringObj::new();
        local_string(&mut name, |p| format_into(p, c"%1realm_%2", &[p_string(dir), p_uint(hash as u64)]));
        assign_note_file(path, name.ptr());
        name.destroy();
    }
}

/// `ExternalCommitHelper::ExternalCommitHelper(RealmCoordinator&, const RealmConfig&)`
///
/// # Safety
///
/// `this` is `ExternalCommitHelper` storage; `parent` a live `RealmCoordinator`; `config` a live `RealmConfig`.
#[export_name = "_ZN5realm5_impl20ExternalCommitHelperC1ERNS0_16RealmCoordinatorERKNS_11RealmConfigE"]
pub unsafe extern "C-unwind" fn ech_ctor(this: *mut u8, parent: *mut u8, config: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *fld::<*mut u8>(this, ECH_PARENT) = parent;
        let fd: *mut i32 = fld(this, ECH_NOTIFY_FD);
        *fd = -1;
        // `m_notify_fd` is destroyed (closed) if the body throws.
        struct FdMember(*mut i32);
        impl Drop for FdMember {
            fn drop(&mut self) {
                // SAFETY: `self.0` is the live `m_notify_fd`.
                unsafe { fd_holder_close(self.0) }
            }
        }
        let fd_member = FdMember(fd);

        let config_path = config.add(CONFIG_PATH);
        let mut path = StdStringObj::new();
        local_string(&mut path, |p| s_init_empty(p));
        let mut temp_dir = StdStringObj::new();
        local_string(&mut temp_dir, |p| {
            normalize_dir(p, config.add(CONFIG_FIFO_FILES_FALLBACK_PATH));
        });
        let mut sys_temp_dir = StdStringObj::new();
        {
            // `DBOptions::get_sys_tmp_dir()` returns a copy.
            let mut tmp = StdStringObj::new();
            local_string(&mut tmp, |p| {
                std_string_from_bytes(p, s_bytes((&raw const crate::db::DBOPTIONS_SYS_TMP_DIR).cast()))
            });
            local_string(&mut sys_temp_dir, |p| {
                normalize_dir(p, tmp.ptr());
            });
            tmp.destroy();
        }
        let has_temp = s_len(temp_dir.ptr()) != 0;
        let has_sys = s_len(sys_temp_dir.ptr()) != 0;

        assign_note_file(path.ptr(), config_path);
        let mut created =
            crate::fifo_helper::try_create_fifo(s_len(path.ptr()), s_ptr(path.ptr()), (has_temp || has_sys) as i32);
        if !created && has_temp {
            assign_fallback_note_file(path.ptr(), temp_dir.ptr(), config_path);
            created = crate::fifo_helper::try_create_fifo(s_len(path.ptr()), s_ptr(path.ptr()), has_sys as i32);
        }
        if !created && has_sys {
            assign_fallback_note_file(path.ptr(), sys_temp_dir.ptr(), config_path);
            crate::fifo_helper::create_fifo(s_len(path.ptr()), s_ptr(path.ptr()));
        }

        fd_assign(fd, open(s_ptr(path.ptr()).cast(), O_RDWR));
        if *fd == -1 {
            throw_system_error(errno());
        }
        make_non_blocking(*fd);
        daemon_add(daemon_shared(), *fd, parent);

        sys_temp_dir.destroy();
        temp_dir.destroy();
        path.destroy();
        core::mem::forget(fd_member);
    }
}

/// Base-object constructor: identical.
///
/// # Safety
///
/// As `ech_ctor`.
#[export_name = "_ZN5realm5_impl20ExternalCommitHelperC2ERNS0_16RealmCoordinatorERKNS_11RealmConfigE"]
pub unsafe extern "C-unwind" fn ech_ctor_base(this: *mut u8, parent: *mut u8, config: *const u8) {
    // SAFETY: the caller guarantees the pointers.
    unsafe {
        ech_ctor(this, parent, config)
    }
}

/// `ExternalCommitHelper::~ExternalCommitHelper()` (noexcept)
///
/// # Safety
///
/// `this` points to a live `ExternalCommitHelper`, not used again.
#[export_name = "_ZN5realm5_impl20ExternalCommitHelperD1Ev"]
pub unsafe extern "C-unwind" fn ech_dtor(this: *mut u8) {
    // SAFETY: the caller guarantees `this`.
    unsafe {
        noexcept(|| {
            let fd: *mut i32 = fld(this, ECH_NOTIFY_FD);
            daemon_remove(daemon_shared(), *fd, *fld(this, ECH_PARENT));
            fd_holder_close(fd);
        })
    }
}

/// Base-object destructor: identical.
///
/// # Safety
///
/// As `ech_dtor`.
#[export_name = "_ZN5realm5_impl20ExternalCommitHelperD2Ev"]
pub unsafe extern "C-unwind" fn ech_dtor_base(this: *mut u8) {
    // SAFETY: the caller guarantees `this`.
    unsafe {
        ech_dtor(this)
    }
}

/// `void ExternalCommitHelper::notify_others()`
///
/// # Safety
///
/// `this` points to a live `ExternalCommitHelper`.
#[export_name = "_ZN5realm5_impl20ExternalCommitHelper13notify_othersEv"]
pub unsafe extern "C-unwind" fn ech_notify_others(this: *mut u8) {
    // SAFETY: the caller guarantees `this`.
    unsafe {
        notify_fd(*fld(this, ECH_NOTIFY_FD), true);
    }
}
