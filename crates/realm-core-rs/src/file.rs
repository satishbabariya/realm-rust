//! Port of `upstream/src/realm/util/file.cpp` (POSIX build: no
//! `std::filesystem`, no file-lock emulation, `posix_fallocate` available,
//! encryption compiled in).
//!
//! - **`File` layout**: `m_fd` (int, -1 when detached) at 0, `m_have_lock` at
//!   4, `std::unique_ptr<EncryptedFile> m_encryption` at 8, `std::string
//!   m_path` at 16. The move constructor and move assignment move the first
//!   three only: the target's `m_path` is left as it was (empty for a new
//!   object). Move assignment `close()`s first.
//! - **`m_path = path`** in `open_internal` is `_M_replace(0, size(), p, n)`:
//!   in place when it fits, else `_M_mutate`, so a path of 16..29 bytes into an
//!   empty string gets capacity 30 (`_M_create`'s doubling). `get_path()`
//!   copies with exact capacity.
//! - **`close()`** frees the `EncryptedFile` inline (its mappings vector, then
//!   `~AESCryptor`, then the 248-byte object), unlocks (`flock(LOCK_UN)`,
//!   retried on EINTR) and closes. It is `noexcept`: an unlock failure
//!   terminates, as do `unlock()`, `rw_unlock()`, `MapBase::unmap()` and the
//!   other `noexcept` members here (see `cxx::noexcept`).
//! - **Errors** use `format_errno(fmt, err, args...)`: the
//!   `realm.basic_system` message of `err` is `%1`. `open_internal` replaces
//!   the text for `ENOENT` (unless `create_Never`) and `ENOTDIR`. `EEXIST`
//!   throws the anonymous `Exists` class (a `FileAccessError` with code
//!   `FileAlreadyExists` and errno 0), whose vtable and typeinfo are local to
//!   this module, as they are local to file.o.
//! - **Encrypted read/write** go through a `Map<char>` of the range: map,
//!   read barrier (`to_modify` = the map is read-write), copy, write barrier
//!   (write only), unmap.
//! - **`prealloc`** tries `posix_fallocate`; on `EINVAL`/`EPERM`/
//!   `EOPNOTSUPP` it writes zeros from a `std::string(4096, '\0')`.
//! - **`is_same_file_static`** evaluates the second file's id first (GCC
//!   evaluates the operands of the `==` call right to left).
//! - **`make_temp_file`** formats `"%1%2_XXXXXX"` straight into the returned
//!   string.
//!
//! Comdats that file.o is the first archive member to emit
//! (`format_errno<...>`, `~unique_ptr<EncryptedFile>`,
//! `std::system_error(int, const error_category&, const std::string&)`) are

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use core::ffi::{c_char, CStr};
use core::mem::offset_of;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::abi::layout as L;
use crate::abi::vtable::{si_class_type_info, Slot};
use crate::basic_system_errors::make_error_code as make_basic_error_code;
use crate::char_buffer::{span, Buffer};
use crate::cxx::{noexcept, operator_delete, try_catch_all, with_object_mut, with_string, OnUnwind, StdStringObj};
use crate::encrypted_file_mapping::{
    aes_cryptor_d1, data_size_to_encrypted_size, encrypted_file_c1, encrypted_size_to_data_size, mapping_extend_to,
    mapping_flush, mapping_sync,
};
use crate::exceptions::{
    construct_file_error, exception_what, file_access_error_d2, throw_file_access_error, throw_new,
    throw_out_of_disk_space, Base, FileAccessError, FileError, SystemError,
};
use crate::file_mapper::{
    construct_message, do_encryption_read_barrier, do_encryption_write_barrier, mmap_export, mmap_fixed, msync_export,
    munmap_export, reserve_mapping, reset_mapping, system_error_construct, throw_std_system_error, throw_system_error,
    FileAttributes,
};
use crate::libstdcxx::{CxxBox, StdString, StdVec};
use crate::terminate::terminate;
use crate::to_string::{format_into, with_built, with_format};
use crate::types::Printable;

const MAP_FAILED: *mut u8 = !0usize as *mut u8;
const SSIZE_MAX: usize = isize::MAX as usize;
const SEEK_SET: i32 = 0;
const SEEK_CUR: i32 = 1;
const SC_PAGESIZE: i32 = 30;
const PROT_NONE: i32 = 0;

extern "C" {
    fn open(path: *const c_char, flags: i32, ...) -> i32;
    fn close(fd: i32) -> i32;
    fn pread(fd: i32, buf: *mut u8, n: usize, off: i64) -> isize;
    fn pwrite(fd: i32, buf: *const u8, n: usize, off: i64) -> isize;
    fn lseek(fd: i32, off: i64, whence: i32) -> i64;
    fn fstat(fd: i32, buf: *mut Stat) -> i32;
    fn stat(path: *const c_char, buf: *mut Stat) -> i32;
    fn statvfs(path: *const c_char, buf: *mut Statvfs) -> i32;
    fn ftruncate(fd: i32, len: i64) -> i32;
    fn posix_fallocate(fd: i32, off: i64, len: i64) -> i32;
    fn fsync(fd: i32) -> i32;
    fn flock(fd: i32, op: i32) -> i32;
    fn access(path: *const c_char, mode: i32) -> i32;
    fn unlink(path: *const c_char) -> i32;
    fn rename(old: *const c_char, new: *const c_char) -> i32;
    fn mkdir(path: *const c_char, mode: u32) -> i32;
    fn rmdir(path: *const c_char) -> i32;
    fn mkdtemp(template: *mut u8) -> *mut u8;
    fn mkstemp(template: *mut u8) -> i32;
    fn getenv(name: *const c_char) -> *const c_char;
    fn dup(fd: i32) -> i32;
    fn sysconf(name: i32) -> i64;
    fn opendir(path: *const c_char) -> *mut u8;
    fn closedir(dirp: *mut u8) -> i32;
    fn readdir64(dirp: *mut u8) -> *const u8;
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn __errno_location() -> *mut i32;
}

// --- the C library's structs ---------------------------------------------------

/// `struct stat`
#[repr(C)]
struct Stat {
    dev: u64,
    ino: u64,
    _nlink: u64,
    mode: u32,
    _owner: [u32; 3],
    _rdev: u64,
    size: i64,
    _blocks: [i64; 2],
    _atime: [i64; 2],
    mtime: i64,
    _rest: [i64; 6],
}

/// `struct statvfs`
#[repr(C)]
struct Statvfs {
    bsize: u64,
    _counts: [u64; 3],
    bavail: u64,
    _rest: [u64; 9],
}

const _: () = {
    assert!(size_of::<Stat>() == L::StructStat_SIZE);
    assert!(offset_of!(Stat, dev) == L::StructStat_st_dev && offset_of!(Stat, ino) == L::StructStat_st_ino);
    assert!(offset_of!(Stat, mode) == L::StructStat_st_mode && offset_of!(Stat, size) == L::StructStat_st_size);
    assert!(offset_of!(Stat, mtime) == L::StructStat_st_mtime);
    assert!(size_of::<Statvfs>() == L::StructStatvfs_SIZE);
    assert!(offset_of!(Statvfs, bsize) == L::StructStatvfs_f_bsize);
    assert!(offset_of!(Statvfs, bavail) == L::StructStatvfs_f_bavail);
};

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// What `call` stores, or `errno` if it does not return 0.
///
/// # Safety
/// `call` must write a `T` at its argument when it returns 0.
unsafe fn stored<T>(call: impl FnOnce(*mut T) -> i32) -> Result<T, i32> {
    let mut value = core::mem::MaybeUninit::uninit();
    if call(value.as_mut_ptr()) != 0 {
        return Err(errno());
    }
    // SAFETY: same contract.
    Ok(unsafe { value.assume_init() })
}

fn stat_path(path: &StdString) -> Result<Stat, i32> {
    // SAFETY: `stat` writes the struct when it succeeds.
    unsafe { stored(|st| stat(path.c_str().as_ptr(), st)) }
}

fn stat_fd(fd: i32) -> Result<Stat, i32> {
    // SAFETY: `fstat` writes the struct when it succeeds.
    unsafe { stored(|st| fstat(fd, st)) }
}

// --- errors --------------------------------------------------------------------

const FILE_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/util/file.cpp\0");

/// `REALM_ASSERT_RELEASE` failure: `util::terminate("Assertion failed: ...",
/// __FILE__, __LINE__, {})`.
#[cold]
fn assert_failed(msg: &CStr, line: i64) -> ! {
    // SAFETY: both are C strings, and the list is empty.
    unsafe { terminate(msg.as_ptr().cast(), FILE_CPP.as_ptr(), line, &mut [0; 2]) }
}

/// `format_errno(fmt, err, args...)` into the guard `out`: `%1` is the message of `err`,
/// and `%2` the first of `args`.
pub(crate) fn format_errno_into(out: &mut StdStringObj, fmt: &CStr, err: i32, args: &[Printable]) {
    let code = make_basic_error_code(err);
    let mut message = StdStringObj::new();
    // SAFETY: each call constructs the string of a guard that stays in place.
    unsafe {
        message.construct(|s| construct_message(s, &code)); // Throws
        let mut values = [Printable::EMPTY; 4];
        values[0] = Printable::bytes(message.string().as_bytes());
        values[1..=args.len()].copy_from_slice(args);
        out.construct(|s| format_into(s.cast(), fmt, &values[..=args.len()])); // Throws
    }
}

/// `throw FileAccessError(code, format_errno(fmt, err, path), path, err)`
#[cold]
fn throw_path_error(code: i32, fmt: &CStr, err: i32, path: &StdString) -> ! {
    let mut msg = StdStringObj::new();
    let path = path.as_bytes();
    format_errno_into(&mut msg, fmt, err, &[Printable::bytes(path)]); // Throws
    throw_file_access_error(code, msg.string().as_bytes(), path, err)
}

/// Throws `OutOfDiskSpace` if that is the error, and else a `SystemError`.
#[cold]
fn throw_write_error(fmt: &CStr, err: i32) -> ! {
    let mut msg = StdStringObj::new();
    format_errno_into(&mut msg, fmt, err, &[]); // Throws
    let msg = msg.string().as_bytes();
    if err == L::ENOSPC || err == L::EDQUOT {
        throw_out_of_disk_space(msg);
    }
    throw_system_error(err, msg)
}

/// `throw SystemError(err, <string temporary>)`: the exception is allocated, `build` makes the
/// message and passes it on, and then the message is destroyed.
#[cold]
fn throw_system_error_built(err: i32, build: impl FnOnce(&mut dyn FnMut(&[u8]))) -> ! {
    // SAFETY: the closure constructs the class, for which the storage has room.
    unsafe {
        throw_new::<Base>(&SystemError::TI, SystemError::d1, |this| {
            build(&mut |msg| system_error_construct(this, err, msg)); // Throws
        })
    }
}

/// The error code for a failure to change or remove something. `denied` are the errors that
/// mean that permission is denied.
fn failure_code(err: i32, denied: &[i32]) -> i32 {
    if denied.contains(&err) {
        L::ErrorCodes_PermissionDenied
    } else {
        L::ErrorCodes_FileOperationFailed
    }
}

// --- the anonymous `Exists` class ------------------------------------------------

/// `typeid(Exists).name()`: a local type, so the name starts with `*` (typeinfos compare by
/// address).
static EXISTS_TI: [Slot; 3] = si_class_type_info(
    c"*N5realm4util12_GLOBAL__N_16ExistsE".to_bytes_with_nul(),
    FileAccessError::TI.as_ptr().cast(),
);

static EXISTS_VTABLE: [Slot; 5] = [
    Slot(core::ptr::null()),
    Slot(EXISTS_TI.as_ptr().cast()),
    Slot(file_access_error_d2 as *const u8),
    Slot(exists_d0 as *const u8),
    Slot(exception_what as *const u8),
];

/// # Safety
/// `this` must be an `Exists` from `new` that is not used again.
unsafe extern "C" fn exists_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        file_access_error_d2(this);
        operator_delete(this, L::FileAccessError_SIZE);
    }
}

/// `throw Exists(msg, path)`
#[cold]
fn throw_exists(msg: &[u8], path: &[u8]) -> ! {
    let code = L::ErrorCodes_FileAlreadyExists;
    // SAFETY: this constructs the class, which adds nothing to its base class.
    unsafe {
        throw_new::<FileError>(&EXISTS_TI, file_access_error_d2, |this| {
            construct_file_error(this, &EXISTS_VTABLE, code, msg, path, 0); // Throws
        })
    }
}

// --- free functions --------------------------------------------------------------

/// `bool try_make_dir(const std::string& path)`.
#[export_name = "_ZN5realm4util12try_make_dirERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn try_make_dir(path: &StdString) -> bool {
    // SAFETY: the path is a C string.
    if unsafe { mkdir(path.c_str().as_ptr(), 0o755) } == 0 {
        return true;
    }
    let err = errno();
    if err == L::EEXIST {
        return false;
    }
    let code = failure_code(err, &[L::EACCES, L::EROFS]);
    throw_path_error(code, c"Failed to create directory at '%2': %1", err, path)
}

/// `void make_dir(const std::string& path)`.
#[export_name = "_ZN5realm4util8make_dirERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn make_dir(path: &StdString) {
    if try_make_dir(path) {
        return;
    }
    let mut msg = StdStringObj::new();
    let path = path.as_bytes();
    format_errno_into(&mut msg, c"Failed to create directory at '%2': %1", L::EEXIST, &[Printable::bytes(path)]);
    throw_exists(msg.string().as_bytes(), path)
}

fn is_separator(c: &u8) -> bool {
    matches!(c, b'/' | b'\\')
}

/// `void make_dir_recursive(std::string path)`: the by-value string is the
/// caller's temporary, modified in place and destroyed by the caller.
#[export_name = "_ZN5realm4util18make_dir_recursiveENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn make_dir_recursive(path: &mut StdString) {
    let Some(first) = path.as_bytes().iter().position(is_separator) else { return };
    let mut pos = first + 1;
    while pos < path.as_bytes().len() {
        let sep = path.as_bytes()[pos..].iter().position(is_separator).map(|i| i + pos);
        // The path ends at the separator for a moment.
        let c = sep.map(|sep| core::mem::replace(&mut path.as_bytes_mut()[sep], 0));
        try_make_dir(path); // Throws
        let (Some(sep), Some(c)) = (sep, c) else { break };
        path.as_bytes_mut()[sep] = c;
        pos = sep + 1;
    }
}

/// `void remove_dir(const std::string& path)`.
#[export_name = "_ZN5realm4util10remove_dirERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn remove_dir(path: &StdString) {
    if !try_remove_dir(path) {
        throw_path_error(L::ErrorCodes_FileNotFound, c"Failed to remove directory '%2': %1", L::ENOENT, path);
    }
}

/// `bool try_remove_dir(const std::string& path)`.
#[export_name = "_ZN5realm4util14try_remove_dirERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn try_remove_dir(path: &StdString) -> bool {
    // SAFETY: the path is a C string.
    if unsafe { rmdir(path.c_str().as_ptr()) } == 0 {
        return true;
    }
    let err = errno();
    if err == L::ENOENT {
        return false;
    }
    let code = failure_code(err, &[L::EACCES, L::EROFS, L::EBUSY, L::EPERM, L::EEXIST, L::ENOTEMPTY]);
    throw_path_error(code, c"Failed to remove directory '%2': %1", err, path)
}

/// `bool try_remove_dir_recursive(const std::string& path)`.
#[export_name = "_ZN5realm4util24try_remove_dir_recursiveERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn try_remove_dir_recursive(path: &StdString) -> bool {
    {
        let entries = DirScanner::open(path, true); // Throws
        with_string(b"", |name| {
            while entries.next(name) {
                with_resolved(name, path, |subpath| {
                    if file_is_dir(subpath) {
                        try_remove_dir_recursive(subpath); // Throws
                    } else {
                        file_remove(subpath); // Throws
                    }
                });
            }
        });
    }
    try_remove_dir(path)
}

/// Calls `f` with `$TMPDIR`, or else `P_tmpdir`.
fn with_tmp_dir<R>(f: impl FnOnce(&mut StdString) -> R) -> R {
    // SAFETY: the name is a C string, and the value is one that nothing changes meanwhile.
    let env = unsafe {
        let env = getenv(c"TMPDIR".as_ptr());
        if env.is_null() { None } else { Some(CStr::from_ptr(env)) }
    };
    with_string(env.map_or(L::P_TMPDIR.as_bytes(), CStr::to_bytes), f) // Throws
}

/// `std::string make_temp_dir()`.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
#[export_name = "_ZN5realm4util13make_temp_dirB5cxx11Ev"]
pub unsafe extern "C-unwind" fn make_temp_dir(ret: *mut StdString) -> *mut StdString {
    with_tmp_dir(|dir| {
        if !dir.as_bytes().is_empty() && !dir.as_bytes().ends_with(b"/") {
            dir.append(b"/"); // Throws
        }
        dir.append(b"realm_XXXXXX"); // Throws
        // SAFETY: the template is a C string that can be changed.
        if unsafe { mkdtemp(dir.as_mut_ptr()) }.is_null() {
            let err = errno();
            throw_system_error_built(err, |construct| {
                with_format(c"Failed to create temporary directory: %1", &[Printable::int(err.into())], construct)
            });
        }
        // SAFETY: same contract.
        unsafe { StdString::move_construct(ret, dir) };
    });
    ret
}

/// `std::string make_temp_file(const char* prefix)`.
///
/// # Safety
/// `prefix` must be a C string. `ret` must be writable for a `std::string`, which must stay
/// in place.
#[export_name = "_ZN5realm4util14make_temp_fileB5cxx11EPKc"]
pub unsafe extern "C-unwind" fn make_temp_file(ret: *mut StdString, prefix: *const c_char) -> *mut StdString {
    // SAFETY: same contract.
    let prefix = unsafe { CStr::from_ptr(prefix) }.to_bytes();
    with_tmp_dir(|dir| {
        if !dir.as_bytes().is_empty() && !dir.as_bytes().ends_with(b"/") {
            dir.push(b'/'); // Throws
        }
        let args = [dir.as_bytes(), prefix].map(Printable::bytes);
        let mut name = StdStringObj::new();
        // SAFETY: the guard stays in place, and gets a string. The template is a C string that
        // can be changed. The rest is the contract.
        unsafe {
            name.construct(|name| format_into(name.cast(), c"%1%2_XXXXXX", &args)); // Throws
            let fd = mkstemp(name.string().as_mut_ptr());
            if fd == -1 {
                throw_std_system_error(errno(), b"mkstemp() failed");
            }
            close(fd);
            StdString::move_construct(ret, name.string());
        }
    });
    ret
}

static PAGE_SIZE: AtomicUsize = AtomicUsize::new(0);

/// `size_t page_size()`: `sysconf(_SC_PAGESIZE)`, once.
#[export_name = "_ZN5realm4util9page_sizeEv"]
pub extern "C" fn page_size() -> usize {
    let v = PAGE_SIZE.load(Ordering::Acquire);
    if v != 0 {
        return v;
    }
    // SAFETY: `sysconf` takes any name.
    let v = unsafe { sysconf(SC_PAGESIZE) } as usize;
    PAGE_SIZE.store(v, Ordering::Release);
    v
}

// --- File --------------------------------------------------------------------------

/// `realm::util::File`. The path is a `std::string`, so a `File` must stay in place.
#[repr(C)]
pub struct File {
    /// -1 when the file is not open.
    fd: Cell<i32>,
    have_lock: Cell<bool>,
    /// The `EncryptedFile` that this owns, or null.
    encryption: Cell<*mut u8>,
    path: StdString,
}

const _: () = {
    assert!(size_of::<File>() == L::UtilFile_SIZE);
    assert!(offset_of!(File, fd) == L::File_m_fd && offset_of!(File, have_lock) == L::File_m_have_lock);
    assert!(offset_of!(File, encryption) == L::File_m_encryption && offset_of!(File, path) == L::File_m_path);
};

/// `delete encrypted_file`: the vector of mappings, then the cryptor, then the object.
///
/// # Safety
/// `file` must be null, or an `EncryptedFile` from `new` that is not used again.
unsafe fn free_encryption(file: *mut u8) {
    if file.is_null() {
        return;
    }
    // SAFETY: same contract.
    unsafe {
        (*file.add(L::EncryptedFile_mappings).cast::<StdVec<*mut u8>>()).free();
        aes_cryptor_d1(file.add(L::EncryptedFile_cryptor));
        operator_delete(file, L::EncryptedFile_SIZE);
    }
}

/// `static void _unlock(int fd)`.
fn unlock_fd(fd: i32) {
    loop {
        // SAFETY: this only needs a descriptor, which may be bad.
        if unsafe { flock(fd, L::LOCK_UN) } == 0 {
            return;
        }
        let err = errno();
        if err != L::EINTR {
            throw_system_error(err, b"File::unlock() has failed");
        }
    }
}

impl File {
    /// The `File` at an address, for files that are not converted yet.
    ///
    /// # Safety
    /// `this` must be a constructed `File` that stays valid during `'a`, and that nothing else
    /// moves or opens meanwhile.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a mut File {
        // SAFETY: same contract.
        unsafe { &mut *this.cast_mut().cast() }
    }

    /// `File()`
    ///
    /// # Safety
    /// `this` must be writable, and the file must stay in place.
    pub(crate) unsafe fn construct(this: *mut File) {
        // SAFETY: same contract. An empty string needs no memory.
        unsafe {
            (&raw mut (*this).fd).write(Cell::new(-1));
            (&raw mut (*this).have_lock).write(Cell::new(false));
            (&raw mut (*this).encryption).write(Cell::new(null_mut()));
            StdString::construct_from(&raw mut (*this).path, b"");
        }
    }

    /// `~File()`
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut File) {
        noexcept(|| {
            // SAFETY: same contract. `close` frees the encryption.
            unsafe {
                (*this).close();
                StdString::destroy(&raw mut (*this).path);
            }
        })
    }

    /// `File(path, mode)`
    ///
    /// # Safety
    /// As for [`Self::construct`].
    pub(crate) unsafe fn construct_open(this: *mut File, path: &[u8], mode: i32) {
        // SAFETY: same contract.
        unsafe {
            Self::construct(this);
            let on_unwind = OnUnwind::new(this, Self::destroy);
            (*this).open_mode(path, mode); // Throws
            on_unwind.disarm();
        }
    }

    /// Calls `f` with a file that is not open yet.
    pub(crate) fn with_new<R>(f: impl FnOnce(&mut File) -> R) -> R {
        // SAFETY: this constructs the file.
        unsafe { with_object_mut(|this| Self::construct(this), Self::destroy, f) } // Throws
    }

    /// Calls `f` with the file `File(path, mode)`.
    pub(crate) fn with_open<R>(path: &[u8], mode: i32, f: impl FnOnce(&mut File) -> R) -> R {
        // SAFETY: this constructs the file.
        unsafe { with_object_mut(|this| Self::construct_open(this, path, mode), Self::destroy, f) } // Throws
    }

    pub(crate) fn is_attached(&self) -> bool {
        self.fd.get() != -1
    }

    fn assert_attached(&self, line: i64) {
        if !self.is_attached() {
            assert_failed(c"Assertion failed: is_attached()", line);
        }
    }

    fn is_encrypted(&self) -> bool {
        !self.encryption.get().is_null()
    }

    /// Takes everything but the path.
    fn take(&self, other: &File) {
        self.fd.set(other.fd.replace(-1));
        self.have_lock.set(other.have_lock.replace(false));
        self.set_encryption(other.encryption.replace(null_mut()));
    }

    /// Owns `file` from now on, and frees the old one.
    fn set_encryption(&self, file: *mut u8) {
        // SAFETY: this owns the old one, which nothing uses after this.
        unsafe { free_encryption(self.encryption.replace(file)) }
    }

    /// `open(path, mode)`
    fn open_mode(&mut self, path: &[u8], mode: i32) {
        let (read_write, auto) = (L::File_access_ReadWrite, L::File_create_Auto);
        let (access, create, flags) = match mode {
            L::File_mode_Read => (L::File_access_ReadOnly, L::File_create_Never, 0),
            L::File_mode_Update => (read_write, L::File_create_Never, 0),
            L::File_mode_Write => (read_write, auto, L::File_flag_Trunc),
            L::File_mode_Append => (read_write, auto, L::File_flag_Append),
            _ => (read_write, auto, 0),
        };
        self.open(path, access, create, flags); // Throws
    }

    /// `open(path, access, create, flags)`
    pub(crate) fn open(&mut self, path: &[u8], access: i32, create: i32, flags: i32) {
        self.try_open(path, access, create, flags, false); // Throws
    }

    /// `open_internal`. Returns false only if `may_fail` is true, and the file exists but must
    /// not, or does not exist but must.
    fn try_open(&mut self, path: &[u8], access: i32, create: i32, flags: i32, may_fail: bool) -> bool {
        if self.is_attached() {
            assert_failed(c"Assertion failed: !is_attached()", 473);
        }
        self.path.assign(path); // Throws

        let mut open_flags = if access == L::File_access_ReadWrite { L::O_RDWR } else { L::O_RDONLY };
        if create == L::File_create_Auto {
            open_flags |= L::O_CREAT;
        } else if create == L::File_create_Must {
            open_flags |= L::O_CREAT | L::O_EXCL;
        }
        if flags & L::File_flag_Trunc != 0 {
            open_flags |= L::O_TRUNC;
        }
        if flags & L::File_flag_Append != 0 {
            open_flags |= L::O_APPEND;
        }
        // SAFETY: the path is a C string.
        let fd = unsafe { open(self.path.c_str().as_ptr(), open_flags, 0o644 as core::ffi::c_uint) };
        if fd >= 0 {
            self.fd.set(fd);
            self.have_lock.set(false);
            return true;
        }
        let err = errno();
        if may_fail
            && ((err == L::EEXIST && create == L::File_create_Must)
                || (err == L::ENOENT && create == L::File_create_Never))
        {
            return false;
        }
        throw_open_error(path, err, create)
    }

    /// `open(path, bool& was_created)`: returns `was_created`.
    fn open_was_created(&mut self, path: &[u8]) -> bool {
        loop {
            if self.try_open(path, L::File_access_ReadWrite, L::File_create_Must, 0, true) {
                return true;
            }
            if self.try_open(path, L::File_access_ReadWrite, L::File_create_Never, 0, true) {
                return false;
            }
        }
    }

    fn close(&self) {
        self.set_encryption(null_mut());
        let fd = self.fd.get();
        if fd == -1 {
            return;
        }
        self.release_lock(); // Throws
        // SAFETY: this owns the descriptor, which is not used again.
        if unsafe { close(fd) } != 0 {
            assert_failed(c"Assertion failed: r == 0", 618);
        }
        self.fd.set(-1);
    }

    fn release_lock(&self) {
        if self.have_lock.get() {
            unlock_fd(self.fd.get()); // Throws
            self.have_lock.set(false);
        }
    }

    /// `read(pos, data)`: returns the number of bytes that are read, which is less than the
    /// size of `data` only at the end of the file.
    pub(crate) fn read(&self, pos: i64, data: &mut [u8]) -> usize {
        // SAFETY: the slice is writable.
        unsafe { file_read(self, pos, data.as_mut_ptr(), data.len()) } // Throws
    }

    /// `write(pos, data)`
    pub(crate) fn write(&self, pos: i64, data: &[u8]) {
        // SAFETY: the slice is readable.
        unsafe { file_write(self, pos, data.as_ptr(), data.len()) } // Throws
    }

    /// `for_each_helper(path, dir, handler)`: false if the handler stopped this.
    fn for_each(path: &StdString, dir: &StdString, handler: &ForEachHandler) -> bool {
        let entries = DirScanner::open(path, false); // Throws
        with_string(b"", |name| {
            while entries.next(name) {
                let go_on = with_resolved(name, path, |subpath| {
                    if file_is_dir(subpath) {
                        with_resolved(name, dir, |subdir| Self::for_each(subpath, subdir, handler)) // Throws
                    } else {
                        // SAFETY: the handler has its function, which gets its own object.
                        unsafe { (handler.call)(handler.obj, name, dir) } // Throws
                    }
                });
                if !go_on {
                    return false;
                }
            }
            true
        })
    }
}

/// The exceptions of `open_internal`.
#[cold]
fn throw_open_error(path: &[u8], err: i32, create: i32) -> ! {
    fn replace(msg: &mut StdStringObj, fmt: &CStr, path: &[u8]) {
        let mut new = StdStringObj::new();
        // SAFETY: the guard stays in place, and gets a string.
        unsafe { new.construct(|new| format_into(new.cast(), fmt, &[Printable::bytes(path)])) }; // Throws
        msg.string().move_assign(new.string());
    }
    let mut msg = StdStringObj::new();
    format_errno_into(&mut msg, c"Failed to open file at path '%2': %1", err, &[Printable::bytes(path)]); // Throws
    let code = match err {
        L::EACCES | L::EPERM | L::EROFS | L::ETXTBSY => L::ErrorCodes_PermissionDenied,
        L::ENOENT => {
            if create != L::File_create_Never {
                let fmt = c"Failed to open file at path '%1': parent directory does not exist";
                replace(&mut msg, fmt, path); // Throws
            }
            L::ErrorCodes_FileNotFound
        }
        L::EEXIST => throw_exists(msg.string().as_bytes(), path),
        L::ENOTDIR => {
            replace(&mut msg, c"Failed to open file at path '%1': parent path is not a directory", path); // Throws
            L::ErrorCodes_FileOperationFailed
        }
        _ => L::ErrorCodes_FileOperationFailed,
    };
    throw_file_access_error(code, msg.string().as_bytes(), path, err)
}

/// `File()`.
///
/// # Safety
/// `this` must be writable, and the file must stay in place.
#[export_name = "_ZN5realm4util4FileC1Ev"]
pub unsafe extern "C" fn file_c1(this: *mut File) {
    // SAFETY: same contract.
    unsafe { File::construct(this) }
}

/// # Safety
/// As for [`file_c1`].
#[export_name = "_ZN5realm4util4FileC2Ev"]
pub unsafe extern "C" fn file_c2(this: *mut File) {
    // SAFETY: same contract.
    unsafe { File::construct(this) }
}

/// `File(std::string_view path, Mode m)`.
///
/// # Safety
/// `this` must be writable, and the file must stay in place. The view must be valid.
#[export_name = "_ZN5realm4util4FileC1ESt17basic_string_viewIcSt11char_traitsIcEENS1_4ModeE"]
pub unsafe extern "C-unwind" fn file_sv_c1(this: *mut File, len: usize, data: *const u8, mode: i32) {
    // SAFETY: same contract.
    unsafe { File::construct_open(this, span(data, len), mode) } // Throws
}

/// # Safety
/// As for [`file_sv_c1`].
#[export_name = "_ZN5realm4util4FileC2ESt17basic_string_viewIcSt11char_traitsIcEENS1_4ModeE"]
pub unsafe extern "C-unwind" fn file_sv_c2(this: *mut File, len: usize, data: *const u8, mode: i32) {
    // SAFETY: same contract.
    unsafe { File::construct_open(this, span(data, len), mode) } // Throws
}

/// `~File()`.
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm4util4FileD1Ev"]
pub unsafe extern "C" fn file_d1(this: *mut File) {
    // SAFETY: same contract.
    unsafe { File::destroy(this) }
}

/// # Safety
/// As for [`file_d1`].
#[export_name = "_ZN5realm4util4FileD2Ev"]
pub unsafe extern "C" fn file_d2(this: *mut File) {
    // SAFETY: same contract.
    unsafe { File::destroy(this) }
}

/// `File(File&&)`: `m_path` is not moved.
///
/// # Safety
/// `this` must be writable, and the file must stay in place.
#[export_name = "_ZN5realm4util4FileC1EOS1_"]
pub unsafe extern "C" fn file_move_c1(this: *mut File, other: &File) {
    // SAFETY: same contract.
    unsafe {
        File::construct(this);
        (*this).take(other);
    }
}

/// # Safety
/// As for [`file_move_c1`].
#[export_name = "_ZN5realm4util4FileC2EOS1_"]
pub unsafe extern "C" fn file_move_c2(this: *mut File, other: &File) {
    // SAFETY: same contract.
    unsafe { file_move_c1(this, other) }
}

/// `File& operator=(File&&)`: `close()` first; `m_path` is not moved.
#[export_name = "_ZN5realm4util4FileaSEOS1_"]
pub extern "C" fn file_move_assign<'a>(this: &'a File, other: &File) -> &'a File {
    noexcept(|| {
        this.close();
        this.take(other);
    });
    this
}

/// `void open_internal(std::string_view path, AccessMode, CreateMode, int
/// flags, bool* success)`.
///
/// # Safety
/// The view must be valid. `success` must be null or writable.
#[export_name = "_ZN5realm4util4File13open_internalESt17basic_string_viewIcSt11char_traitsIcEENS1_10AccessModeENS1_10CreateModeEiPb"]
pub unsafe extern "C-unwind" fn open_internal(
    this: &mut File,
    len: usize,
    data: *const u8,
    access: i32,
    create: i32,
    flags: i32,
    success: *mut bool,
) {
    // SAFETY: same contract.
    unsafe {
        let opened = this.try_open(span(data, len), access, create, flags, !success.is_null()); // Throws
        if !success.is_null() {
            success.write(opened);
        }
    }
}

/// `void close() noexcept`.
#[export_name = "_ZN5realm4util4File5closeEv"]
pub extern "C" fn file_close_export(this: &File) {
    noexcept(|| this.close())
}

/// `static size_t read_static(FileDesc, SizeType pos, char*, size_t)`.
///
/// # Safety
/// `data` must be writable for `size` bytes.
#[export_name = "_ZN5realm4util4File11read_staticEilPcm"]
pub unsafe extern "C-unwind" fn read_static(fd: i32, pos: i64, data: *mut u8, size: usize) -> usize {
    let mut done = 0;
    while done < size {
        let n = (size - done).min(SSIZE_MAX);
        // SAFETY: same contract.
        let r = unsafe { pread(fd, data.add(done), n, pos.wrapping_add(done as i64)) };
        if r == 0 {
            break;
        }
        if r < 0 {
            throw_system_error(errno(), b"read() failed");
        }
        if r as usize > n {
            assert_failed(c"Assertion failed: size_t(r) <= n", 660);
        }
        done += r as usize;
    }
    done
}

/// `size_t read(SizeType pos, char* data, size_t size)`.
///
/// # Safety
/// `data` must be writable for `size` bytes.
#[export_name = "_ZN5realm4util4File4readElPcm"]
pub unsafe extern "C-unwind" fn file_read(this: &File, pos: i64, data: *mut u8, size: usize) -> usize {
    this.assert_attached(677);
    if !this.is_encrypted() {
        // SAFETY: same contract.
        return unsafe { read_static(this.fd.get(), pos, data, size) }; // Throws
    }
    let mut map = MapBase::new();
    map.map(this, L::File_access_ReadOnly, size, pos); // Throws
    map.read_barrier(); // Throws
    // SAFETY: same contract. The map has `size` bytes.
    unsafe { data.copy_from_nonoverlapping(map.addr, size) };
    size
}

/// `static void write_static(FileDesc, SizeType pos, const char*, size_t)`.
///
/// # Safety
/// `data` must be readable for `size` bytes.
#[export_name = "_ZN5realm4util4File12write_staticEilPKcm"]
pub unsafe extern "C-unwind" fn write_static(fd: i32, pos: i64, data: *const u8, size: usize) {
    let mut done = 0;
    while done < size {
        let n = (size - done).min(SSIZE_MAX);
        // SAFETY: same contract.
        let r = unsafe { pwrite(fd, data.add(done), n, pos.wrapping_add(done as i64)) };
        if r < 0 {
            throw_write_error(c"write() failed: %1", errno());
        }
        if r == 0 {
            assert_failed(c"Assertion failed: r != 0", 723);
        }
        if r as usize > n {
            assert_failed(c"Assertion failed: size_t(r) <= n", 724);
        }
        done += r as usize;
    }
}

/// `void write(SizeType pos, const char* data, size_t size)`.
///
/// # Safety
/// `data` must be readable for `size` bytes.
#[export_name = "_ZN5realm4util4File5writeElPKcm"]
pub unsafe extern "C-unwind" fn file_write(this: &File, pos: i64, data: *const u8, size: usize) {
    this.assert_attached(746);
    if !this.is_encrypted() {
        // SAFETY: same contract.
        return unsafe { write_static(this.fd.get(), pos, data, size) }; // Throws
    }
    let mut map = MapBase::new();
    map.map(this, L::File_access_ReadWrite, size, pos); // Throws
    map.read_barrier(); // Throws
    // SAFETY: same contract. The map has `size` bytes.
    unsafe { map.addr.copy_from_nonoverlapping(data, size) };
    map.write_barrier(); // Throws
}

/// `SizeType get_file_pos()`.
#[export_name = "_ZN5realm4util4File12get_file_posEv"]
pub extern "C-unwind" fn get_file_pos(this: &File) -> i64 {
    // SAFETY: this only needs a descriptor.
    let pos = unsafe { lseek(this.fd.get(), 0, SEEK_CUR) };
    if pos < 0 {
        throw_system_error(errno(), b"lseek() failed");
    }
    pos
}

/// `static SizeType get_size_static(const std::string& path)`: opens it
/// read-only (`File f(path)`).
#[export_name = "_ZN5realm4util4File15get_size_staticERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn get_size_static_path(path: &StdString) -> i64 {
    File::with_open(path.as_bytes(), L::File_mode_Read, |file| get_size(file)) // Throws
}

/// `static SizeType get_size_static(FileDesc)`.
#[export_name = "_ZN5realm4util4File15get_size_staticEi"]
pub extern "C-unwind" fn get_size_static_fd(fd: i32) -> i64 {
    match stat_fd(fd) {
        Ok(st) => st.size,
        Err(err) => throw_system_error(err, b"fstat() failed"),
    }
}

/// `SizeType get_size() const`.
#[export_name = "_ZNK5realm4util4File8get_sizeEv"]
pub extern "C-unwind" fn get_size(this: &File) -> i64 {
    this.assert_attached(816);
    let size = get_size_static_fd(this.fd.get()); // Throws
    if this.is_encrypted() { encrypted_size_to_data_size(size) } else { size }
}

/// `void resize(SizeType size)`.
#[export_name = "_ZN5realm4util4File6resizeEl"]
pub extern "C-unwind" fn resize(this: &File, size: i64) {
    this.assert_attached(828);
    let size = if this.is_encrypted() { data_size_to_encrypted_size(size) } else { size };
    // SAFETY: this only needs a descriptor.
    if unsafe { ftruncate(this.fd.get(), size) } != 0 {
        throw_write_error(c"ftruncate() failed: %1", errno());
    }
}

/// `void prealloc(SizeType size)`.
#[export_name = "_ZN5realm4util4File8preallocEl"]
pub extern "C-unwind" fn prealloc(this: &File, size: i64) {
    this.assert_attached(866);
    if size <= get_size(this) {
        return;
    }
    let new_size = if this.is_encrypted() { data_size_to_encrypted_size(size) } else { size };
    if prealloc_if_supported(this, 0, new_size) {
        return;
    }
    // manually_consume_space()
    const CHUNK_SIZE: usize = 4096;
    let fd = this.fd.get();
    let mut write_pos = get_size_static_fd(fd); // Throws
    with_string(&[0; CHUNK_SIZE], |zeros| {
        while write_pos < new_size {
            let n = (new_size - write_pos).min(CHUNK_SIZE as i64);
            // SAFETY: there are `CHUNK_SIZE` zeros.
            unsafe { write_static(fd, write_pos, zeros.as_bytes().as_ptr(), n as usize) }; // Throws
            write_pos += n;
        }
    })
}

/// `bool prealloc_if_supported(SizeType offset, SizeType size)`.
#[export_name = "_ZN5realm4util4File21prealloc_if_supportedEll"]
pub extern "C-unwind" fn prealloc_if_supported(this: &File, offset: i64, size: i64) -> bool {
    this.assert_attached(965);
    if size == 0 {
        return true;
    }
    loop {
        // SAFETY: this only needs a descriptor.
        match unsafe { posix_fallocate(this.fd.get(), offset, size) } {
            0 => return true,
            L::EINTR => {}
            L::EINVAL | L::EPERM | L::EOPNOTSUPP => return false,
            err => throw_write_error(c"posix_fallocate() failed: %1", err),
        }
    }
}

/// `static bool is_prealloc_supported()`.
#[export_name = "_ZN5realm4util4File21is_prealloc_supportedEv"]
pub extern "C" fn is_prealloc_supported() -> bool {
    true
}

/// `void seek(SizeType position)`.
#[export_name = "_ZN5realm4util4File4seekEl"]
pub extern "C-unwind" fn seek(this: &File, position: i64) {
    this.assert_attached(1029);
    seek_static(this.fd.get(), position) // Throws
}

/// `static void seek_static(FileDesc, SizeType position)`.
#[export_name = "_ZN5realm4util4File11seek_staticEil"]
pub extern "C-unwind" fn seek_static(fd: i32, position: i64) {
    // SAFETY: this only needs a descriptor.
    if unsafe { lseek(fd, position, SEEK_SET) } < 0 {
        throw_system_error(errno(), b"lseek() failed");
    }
}

/// `void sync()`.
#[export_name = "_ZN5realm4util4File4syncEv"]
pub extern "C-unwind" fn file_sync(this: &File) {
    this.assert_attached(1063);
    // SAFETY: this only needs a descriptor.
    if unsafe { fsync(this.fd.get()) } != 0 {
        throw_system_error(errno(), b"fsync() failed");
    }
}

/// `void barrier()`: `sync()` off Apple platforms.
#[export_name = "_ZN5realm4util4File7barrierEv"]
pub extern "C-unwind" fn barrier(this: &File) {
    file_sync(this) // Throws
}

/// `bool rw_lock(bool exclusive, bool non_blocking)`.
#[export_name = "_ZN5realm4util4File7rw_lockEbb"]
pub extern "C-unwind" fn rw_lock(this: &File, exclusive: u32, non_blocking: u32) -> bool {
    lock(this, exclusive, non_blocking) // Throws
}

/// `bool lock(bool exclusive, bool non_blocking)`.
#[export_name = "_ZN5realm4util4File4lockEbb"]
pub extern "C-unwind" fn lock(this: &File, exclusive: u32, non_blocking: u32) -> bool {
    this.assert_attached(1216);
    if this.have_lock.get() {
        assert_failed(c"Assertion failed: !m_have_lock", 1217);
    }
    let mut operation = if exclusive as u8 != 0 { L::LOCK_EX } else { L::LOCK_SH };
    if non_blocking as u8 != 0 {
        operation |= L::LOCK_NB;
    }
    loop {
        // SAFETY: this only needs a descriptor.
        if unsafe { flock(this.fd.get(), operation) } == 0 {
            this.have_lock.set(true);
            return true;
        }
        match errno() {
            L::EINTR => {}
            L::EWOULDBLOCK => return false,
            err => throw_system_error(err, b"flock() failed"),
        }
    }
}

/// `void unlock() noexcept`.
#[export_name = "_ZN5realm4util4File6unlockEv"]
pub extern "C" fn unlock(this: &File) {
    noexcept(|| this.release_lock())
}

/// `void rw_unlock() noexcept`: `unlock()`.
#[export_name = "_ZN5realm4util4File9rw_unlockEv"]
pub extern "C" fn rw_unlock(this: &File) {
    unlock(this)
}

/// `static bool exists(const std::string& path)`.
#[export_name = "_ZN5realm4util4File6existsERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn file_exists(path: &StdString) -> bool {
    // SAFETY: the path is a C string.
    if unsafe { access(path.c_str().as_ptr(), L::F_OK) } == 0 {
        return true;
    }
    match errno() {
        L::EACCES | L::ENOENT | L::ENOTDIR => false,
        err => throw_system_error(err, b"access() failed"),
    }
}

/// `static bool is_dir(const std::string& path)`.
#[export_name = "_ZN5realm4util4File6is_dirERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn file_is_dir(path: &StdString) -> bool {
    match stat_path(path) {
        Ok(st) => st.mode & L::S_IFMT == L::S_IFDIR,
        Err(L::EACCES | L::ENOENT | L::ENOTDIR) => false,
        Err(err) => throw_system_error(err, b"stat() failed"),
    }
}

/// `static void remove(const std::string& path)`.
#[export_name = "_ZN5realm4util4File6removeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn file_remove(path: &StdString) {
    if !file_try_remove(path) {
        throw_path_error(L::ErrorCodes_FileNotFound, c"Failed to delete file at '%2': %1", L::ENOENT, path);
    }
}

/// `static bool try_remove(const std::string& path)`.
#[export_name = "_ZN5realm4util4File10try_removeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn file_try_remove(path: &StdString) -> bool {
    // SAFETY: the path is a C string.
    if unsafe { unlink(path.c_str().as_ptr()) } == 0 {
        return true;
    }
    let err = errno();
    if err == L::ENOENT {
        return false;
    }
    let code = failure_code(err, &[L::EACCES, L::EROFS, L::ETXTBSY, L::EBUSY, L::EPERM]);
    throw_path_error(code, c"Failed to delete file at '%2': %1", err, path)
}

/// `static void move(const std::string& old_path, const std::string& new_path)`.
#[export_name = "_ZN5realm4util4File4moveERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES9_"]
pub extern "C-unwind" fn file_move(old_path: &StdString, new_path: &StdString) {
    // SAFETY: the paths are C strings.
    if unsafe { rename(old_path.c_str().as_ptr(), new_path.c_str().as_ptr()) } == 0 {
        return;
    }
    let err = errno();
    let old_path = old_path.as_bytes();
    let mut msg = StdStringObj::new();
    let args = [old_path, new_path.as_bytes()].map(Printable::bytes);
    format_errno_into(&mut msg, c"Failed to rename file from '%2' to '%3': %1", err, &args); // Throws
    let code = if err == L::ENOENT {
        L::ErrorCodes_FileNotFound
    } else {
        failure_code(err, &[L::EACCES, L::EROFS, L::ETXTBSY, L::EBUSY, L::EPERM, L::EEXIST, L::ENOTEMPTY])
    };
    throw_file_access_error(code, msg.string().as_bytes(), old_path, err)
}

/// `static bool copy(const std::string& origin, const std::string& target,
/// bool overwrite_existing)`.
#[export_name = "_ZN5realm4util4File4copyERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES9_b"]
pub extern "C-unwind" fn file_copy(origin: &StdString, target: &StdString, overwrite_existing: u32) -> bool {
    const BUFFER_SIZE: usize = 4096;
    File::with_open(origin.as_bytes(), L::File_mode_Read, |origin| {
        File::with_new(|copy| {
            let did_create = copy.open_was_created(target.as_bytes()); // Throws
            if !did_create && overwrite_existing as u8 == 0 {
                return false;
            }
            let mut buffer = Buffer::new();
            buffer.reserve(0, BUFFER_SIZE); // Throws
            let mut pos: i64 = 0;
            loop {
                let n = origin.read(pos, buffer.as_mut_slice()); // Throws
                copy.write(pos, &buffer.as_slice()[..n]); // Throws
                pos += n as i64;
                if n < BUFFER_SIZE {
                    return true;
                }
            }
        })
    })
}

/// `File::UniqueID`
#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
pub struct UniqueID {
    device: u64,
    inode: u64,
}

/// `std::optional<File::UniqueID>`
#[repr(C)]
pub struct OptionalUniqueID {
    id: UniqueID,
    engaged: bool,
}

const _: () = {
    assert!(size_of::<UniqueID>() == L::UniqueID_SIZE);
    assert!(size_of::<OptionalUniqueID>() == L::OptionalUniqueID_SIZE);
    assert!(offset_of!(OptionalUniqueID, engaged) == L::OptionalUniqueID_engaged);
};

/// `static bool is_same_file_static(FileDesc f1, FileDesc f2, const
/// std::string& path1, const std::string& path2)`: the second id first.
#[export_name = "_ZN5realm4util4File19is_same_file_staticEiiRKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES9_"]
pub extern "C-unwind" fn is_same_file_static(f1: i32, f2: i32, path1: &StdString, path2: &StdString) -> bool {
    let second = get_unique_id_fd(f2, path2); // Throws
    get_unique_id_fd(f1, path1) == second // Throws
}

/// `bool is_same_file(const File& f) const`.
#[export_name = "_ZNK5realm4util4File12is_same_fileERKS1_"]
pub extern "C-unwind" fn is_same_file(this: &File, other: &File) -> bool {
    this.assert_attached(1489);
    if !other.is_attached() {
        assert_failed(c"Assertion failed: f.is_attached()", 1490);
    }
    is_same_file_static(this.fd.get(), other.fd.get(), &this.path, &other.path) // Throws
}

/// `static FileDesc dup_file_desc(FileDesc fd)`.
#[export_name = "_ZN5realm4util4File13dup_file_descEi"]
pub extern "C-unwind" fn dup_file_desc(fd: i32) -> i32 {
    // SAFETY: this only needs a descriptor.
    let copy = unsafe { dup(fd) };
    if copy == -1 {
        throw_std_system_error(errno(), b"dup() failed");
    }
    copy
}

/// `FileDesc get_descriptor() const`.
#[export_name = "_ZNK5realm4util4File14get_descriptorEv"]
pub extern "C" fn get_descriptor(this: &File) -> i32 {
    this.fd.get()
}

/// `static std::optional<UniqueID> get_unique_id(const std::string& path)`: nothing if there is
/// no file, or if it is empty.
#[export_name = "_ZN5realm4util4File13get_unique_idERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn get_unique_id_path(path: &StdString) -> OptionalUniqueID {
    match stat_path(path) {
        Ok(st) if st.size != 0 => OptionalUniqueID { id: UniqueID { device: st.dev, inode: st.ino }, engaged: true },
        Ok(_) | Err(L::ENOENT) => OptionalUniqueID { id: UniqueID { device: 0, inode: 0 }, engaged: false },
        Err(err) => throw_system_error_built(err, |construct| {
            let mut msg = StdStringObj::new();
            let args = [Printable::bytes(path.as_bytes())];
            format_errno_into(&mut msg, c"fstat() failed: %1 for '%2'", err, &args); // Throws
            construct(msg.string().as_bytes()); // Throws
        }),
    }
}

/// `static UniqueID get_unique_id(FileDesc, const std::string& debug_path)`.
#[export_name = "_ZN5realm4util4File13get_unique_idEiRKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn get_unique_id_fd(file: i32, debug_path: &StdString) -> UniqueID {
    let path = debug_path.as_bytes();
    let args = [Printable::bytes(path)];
    let st = match stat_fd(file) {
        Ok(st) => st,
        Err(err) => {
            let mut what = StdStringObj::new();
            // SAFETY: the guard stays in place, and gets a string.
            unsafe { what.construct(|what| format_into(what.cast(), c"fstat() failed for '%1'", &args)) }; // Throws
            throw_std_system_error(err, what.string().as_bytes())
        }
    };
    if st.size == 0 {
        use FileAccessError::{d1, TI, VTABLE};
        let fmt = c"Attempt to get unique id on an empty file. \
                    This could be due to an external process modifying Realm files. '%1'";
        // SAFETY: this constructs the class.
        unsafe {
            throw_new::<FileError>(&TI, d1, |this| {
                with_format(fmt, &args, |msg| {
                    construct_file_error(this, &VTABLE, L::ErrorCodes_FileOperationFailed, msg, path, 0); // Throws
                })
            })
        }
    }
    UniqueID { device: st.dev, inode: st.ino }
}

/// `std::string get_path() const`: a copy.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
#[export_name = "_ZNK5realm4util4File8get_pathB5cxx11Ev"]
pub unsafe extern "C-unwind" fn get_path(ret: *mut StdString, this: &File) -> *mut StdString {
    // SAFETY: same contract.
    unsafe { StdString::construct_from(ret, this.path.as_bytes()) }; // Throws
    ret
}

/// Calls `f` with `resolve(path, base_dir)`.
fn with_resolved<R>(path: &StdString, base_dir: &StdString, f: impl FnOnce(&mut StdString) -> R) -> R {
    // SAFETY: this constructs the string.
    unsafe {
        with_built(
            |ret| {
                resolve(ret, path, base_dir); // Throws
            },
            f,
        )
    }
}

/// `static std::string resolve(const std::string& path, const std::string&
/// base_dir)`.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
#[export_name = "_ZN5realm4util4File7resolveERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES9_"]
pub unsafe extern "C-unwind" fn resolve(
    ret: *mut StdString,
    path: &StdString,
    base_dir: &StdString,
) -> *mut StdString {
    with_string(path.as_bytes(), |path| {
        with_string(base_dir.as_bytes(), |base_dir| {
            if path.as_bytes().starts_with(b"/") {
                // SAFETY: same contract.
                return unsafe { StdString::move_construct(ret, path) };
            }
            if path.as_bytes().is_empty() {
                path.assign(b"."); // Throws
            }
            if !base_dir.as_bytes().is_empty() && !base_dir.as_bytes().ends_with(b"/") {
                base_dir.push(b'/'); // Throws
            }
            // SAFETY: same contract.
            unsafe { StdString::construct_concat(ret, base_dir.as_bytes(), path.as_bytes()) } // Throws
        })
    });
    ret
}

/// `static std::string parent_dir(const std::string& path)`.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
#[export_name = "_ZN5realm4util4File10parent_dirERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn parent_dir(ret: *mut StdString, path: &StdString) -> *mut StdString {
    let path = path.as_bytes();
    // Without the last name, and without the separators before that.
    let name = path.iter().rposition(is_separator).map_or(0, |sep| sep + 1);
    let end = path[..name].iter().rposition(|c| !is_separator(c)).map_or(0, |last| last + 1);
    // SAFETY: same contract.
    unsafe { StdString::construct_from(ret, &path[..end]) }; // Throws
    ret
}

/// `File::ForEachHandler`: a `FunctionRef<bool(const std::string& file, const std::string& dir)>`.
#[repr(C)]
pub struct ForEachHandler {
    obj: *mut u8,
    call: unsafe extern "C-unwind" fn(*mut u8, *const StdString, *const StdString) -> bool,
}

const _: () = {
    assert!(offset_of!(ForEachHandler, obj) == L::FunctionRef_m_obj);
    assert!(offset_of!(ForEachHandler, call) == L::FunctionRef_m_callback);
};

/// `static bool for_each(const std::string& dir_path, ForEachHandler)`.
#[export_name = "_ZN5realm4util4File8for_eachERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEENS0_11FunctionRefIFbS9_S9_EEE"]
pub extern "C-unwind" fn for_each(dir_path: &StdString, handler: ForEachHandler) -> bool {
    with_string(b"", |dir| File::for_each(dir_path, dir, &handler)) // Throws
}

/// `void set_encryption_key(const char* key)`.
///
/// # Safety
/// `key` must be null or readable for the 64 bytes of a key.
#[export_name = "_ZN5realm4util4File18set_encryption_keyEPKc"]
pub unsafe extern "C-unwind" fn set_encryption_key(this: &File, key: *const u8) {
    if key.is_null() {
        this.set_encryption(null_mut());
        return;
    }
    // SAFETY: same contract. This constructs an `EncryptedFile` in a block of its size.
    let file = unsafe {
        CxxBox::<[u64; L::EncryptedFile_SIZE / 8]>::construct(|file| {
            encrypted_file_c1(file.cast(), key, this.fd.get()); // Throws
        })
    };
    this.set_encryption(file.into_raw().cast());
}

/// `EncryptedFile* get_encryption() const noexcept`.
#[export_name = "_ZNK5realm4util4File14get_encryptionEv"]
pub extern "C" fn get_encryption(this: &File) -> *mut u8 {
    this.encryption.get()
}

/// `static std::time_t last_write_time(const std::string& path)`.
#[export_name = "_ZN5realm4util4File15last_write_timeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn last_write_time(path: &StdString) -> i64 {
    match stat_path(path) {
        Ok(st) => st.mtime,
        Err(err) => throw_system_error(err, b"stat() failed"),
    }
}

/// `static SizeType get_free_space(const std::string& path)`.
#[export_name = "_ZN5realm4util4File14get_free_spaceERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn get_free_space(path: &StdString) -> i64 {
    // SAFETY: `statvfs` writes the struct when it succeeds.
    match unsafe { stored(|st: *mut Statvfs| statvfs(path.c_str().as_ptr(), st)) } {
        Ok(st) => st.bavail.wrapping_mul(st.bsize) as i64,
        Err(err) => throw_system_error(err, b"statvfs() failed"),
    }
}

// --- File::MapBase -----------------------------------------------------------------

/// `File::MapBase`: a part of a file in memory.
#[repr(C)]
pub struct MapBase {
    /// Null if nothing is mapped.
    addr: *mut u8,
    size: usize,
    /// The size of the memory at `addr`, which `size` can grow to.
    reservation_size: usize,
    offset: u64,
    fd: i32,
    access_mode: i32,
    /// The `EncryptedFileMapping` that this owns, or null.
    encrypted_mapping: *mut u8,
}

const _: () = {
    assert!(size_of::<MapBase>() == L::MapBase_SIZE);
    assert!(offset_of!(MapBase, addr) == L::MapBase_m_addr && offset_of!(MapBase, size) == L::MapBase_m_size);
    assert!(offset_of!(MapBase, reservation_size) == L::MapBase_m_reservation_size);
    assert!(offset_of!(MapBase, offset) == L::MapBase_m_offset && offset_of!(MapBase, fd) == L::MapBase_m_fd);
    assert!(offset_of!(MapBase, access_mode) == L::MapBase_m_access_mode);
    assert!(offset_of!(MapBase, encrypted_mapping) == L::MapBase_m_encrypted_mapping);
};

impl MapBase {
    pub(crate) const fn new() -> Self {
        MapBase {
            addr: null_mut(),
            size: 0,
            reservation_size: 0,
            offset: 0,
            fd: -1,
            access_mode: L::File_access_ReadOnly,
            encrypted_mapping: null_mut(),
        }
    }

    /// The `MapBase` at an address, for files that are not converted yet.
    ///
    /// # Safety
    /// `this` must be a constructed `MapBase` that nothing else uses during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *mut u8) -> &'a mut MapBase {
        // SAFETY: same contract.
        unsafe { &mut *this.cast() }
    }

    /// Owns `mapping` from now on, and frees the old one.
    fn set_encrypted_mapping(&mut self, mapping: *mut u8) {
        // SAFETY: this owns the old one, which nothing uses after this.
        unsafe { reset_mapping(&mut self.encrypted_mapping, mapping) }
    }

    fn unmap(&mut self) {
        if self.addr.is_null() {
            return;
        }
        self.set_encrypted_mapping(null_mut());
        // SAFETY: this owns the memory, which is not used again.
        unsafe { munmap_export(self.addr, self.reservation_size) }; // Throws
        self.addr = null_mut();
        self.size = 0;
        self.reservation_size = 0;
    }

    /// `= std::move(other)`: `other` keeps only its access mode.
    fn move_assign(&mut self, other: &mut MapBase) {
        self.unmap();
        let empty = MapBase { access_mode: other.access_mode, ..MapBase::new() };
        // The old encrypted mapping, if there is still one, is freed with this.
        drop(core::mem::replace(self, core::mem::replace(other, empty)));
    }

    /// `map(file, access, size, offset)`
    pub(crate) fn map(&mut self, file: &File, access: i32, size: usize, offset: i64) {
        let attrs = FileAttributes { fd: file.fd.get(), access, encryption: file.encryption.get() };
        // SAFETY: the file owns its encryption, and this its mapping.
        self.addr = unsafe { mmap_export(&attrs, size, offset as u64, &mut self.encrypted_mapping) }; // Throws
        self.size = size;
        self.reservation_size = size;
        self.fd = attrs.fd;
        self.offset = offset as u64;
        self.access_mode = access;
    }

    /// `try_reserve(file, access, size, offset)`: gets memory, but maps nothing yet.
    pub(crate) fn try_reserve(&mut self, file: &File, access: i32, size: usize, offset: i64) -> bool {
        // SAFETY: a new private mapping affects no other memory.
        let addr = unsafe { mmap(null_mut(), size, PROT_NONE, L::MAP_PRIVATE | L::MAP_ANON, -1, 0) };
        if addr == MAP_FAILED {
            return false;
        }
        self.addr = addr;
        self.access_mode = access;
        self.reservation_size = size;
        self.fd = file.fd.get();
        self.offset = offset as u64;
        if file.is_encrypted() {
            let attrs = FileAttributes { fd: self.fd, access, encryption: file.encryption.get() };
            let mut mapping = null_mut();
            // SAFETY: the file owns its encryption.
            unsafe { reserve_mapping(&mut mapping, addr, &attrs, self.offset) }; // Throws
            self.set_encrypted_mapping(mapping);
        }
        true
    }

    /// Lets an encrypted mapping tell `observer` about writes.
    ///
    /// # Safety
    /// `observer` must be null, or a `WriteObserver` that outlives the mapping.
    unsafe fn set_observer(&mut self, observer: *mut u8) {
        if !observer.is_null() && !self.encrypted_mapping.is_null() {
            // SAFETY: this owns the mapping. The rest is the contract.
            unsafe { self.encrypted_mapping.add(L::EncryptedFileMapping_m_observer).cast::<*mut u8>().write(observer) }
        }
    }

    /// `try_extend_to(size)`: maps more of the memory that is reserved.
    pub(crate) fn try_extend_to(&mut self, size: usize) -> bool {
        if size > self.reservation_size {
            return false;
        }
        let start = self.addr.wrapping_add(self.size);
        let extension = size.wrapping_sub(self.size);
        if !self.encrypted_mapping.is_null() {
            let flags = L::MAP_ANON | L::MAP_PRIVATE | L::MAP_FIXED;
            // SAFETY: the pages are reserved for this, and nothing uses them yet. This owns the
            // encrypted mapping.
            unsafe {
                let addr = mmap(start, extension, L::PROT_READ | L::PROT_WRITE, flags, -1, 0);
                if addr == MAP_FAILED {
                    return false;
                }
                self.size = size;
                mapping_extend_to(self.encrypted_mapping, self.offset as i64, size); // Throws
            }
            return true;
        }
        let offset = self.offset.wrapping_add(self.size as u64);
        let mut mapped = false;
        let caught = try_catch_all(|| {
            // SAFETY: the pages are reserved for this, and nothing uses them yet.
            let addr = unsafe { mmap_fixed(self.fd, start, extension, self.access_mode, offset) }; // Throws
            mapped = addr == start;
        });
        if caught || !mapped {
            return false;
        }
        self.size = size;
        true
    }

    /// `sync()`
    pub(crate) fn sync(&self) {
        // SAFETY: this owns the encrypted mapping, or else the shared mapping at `addr`.
        unsafe {
            if self.encrypted_mapping.is_null() {
                msync_export(self.fd, self.addr, self.size); // Throws
            } else {
                mapping_sync(self.encrypted_mapping); // Throws
            }
        }
    }

    /// Decrypts the pages, so that they can be read, and also written if the map allows that.
    fn read_barrier(&self) {
        if !self.encrypted_mapping.is_null() {
            let writable = self.access_mode == L::File_access_ReadWrite;
            let mapping = self.encrypted_mapping;
            // SAFETY: this owns the encrypted mapping, which has these bytes.
            unsafe { do_encryption_read_barrier(self.addr, self.size, mapping, writable.into()) } // Throws
        }
    }

    /// Marks the pages as changed.
    fn write_barrier(&self) {
        if !self.encrypted_mapping.is_null() {
            // SAFETY: this owns the encrypted mapping, which has these bytes.
            unsafe { do_encryption_write_barrier(self.addr, self.size, self.encrypted_mapping) } // Throws
        }
    }
}

/// `~MapBase() noexcept`
impl Drop for MapBase {
    fn drop(&mut self) {
        noexcept(|| {
            self.unmap();
            self.set_encrypted_mapping(null_mut());
        })
    }
}

/// `MapBase()`.
///
/// # Safety
/// `this` must be writable.
#[export_name = "_ZN5realm4util4File7MapBaseC1Ev"]
pub unsafe extern "C" fn mapbase_c1(this: *mut MapBase) {
    // SAFETY: same contract.
    unsafe { this.write(MapBase::new()) }
}

/// # Safety
/// As for [`mapbase_c1`].
#[export_name = "_ZN5realm4util4File7MapBaseC2Ev"]
pub unsafe extern "C" fn mapbase_c2(this: *mut MapBase) {
    // SAFETY: same contract.
    unsafe { this.write(MapBase::new()) }
}

/// `~MapBase() noexcept`.
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm4util4File7MapBaseD1Ev"]
pub unsafe extern "C" fn mapbase_d1(this: *mut MapBase) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

/// # Safety
/// As for [`mapbase_d1`].
#[export_name = "_ZN5realm4util4File7MapBaseD2Ev"]
pub unsafe extern "C" fn mapbase_d2(this: *mut MapBase) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

/// `MapBase(MapBase&&) noexcept`: default members, then `*this = std::move(other)`.
///
/// # Safety
/// `this` must be writable.
#[export_name = "_ZN5realm4util4File7MapBaseC1EOS2_"]
pub unsafe extern "C" fn mapbase_move_c1(this: *mut MapBase, other: &mut MapBase) {
    let mut new = MapBase::new();
    new.move_assign(other);
    // SAFETY: same contract.
    unsafe { this.write(new) }
}

/// # Safety
/// As for [`mapbase_move_c1`].
#[export_name = "_ZN5realm4util4File7MapBaseC2EOS2_"]
pub unsafe extern "C" fn mapbase_move_c2(this: *mut MapBase, other: &mut MapBase) {
    // SAFETY: same contract.
    unsafe { mapbase_move_c1(this, other) }
}

/// `MapBase& operator=(MapBase&&) noexcept`.
#[export_name = "_ZN5realm4util4File7MapBaseaSEOS2_"]
pub extern "C" fn mapbase_move_assign_export<'a>(this: &'a mut MapBase, other: &mut MapBase) -> &'a mut MapBase {
    noexcept(|| this.move_assign(other));
    this
}

/// `void map(const File&, AccessMode, size_t size, SizeType offset, WriteObserver*)`.
///
/// # Safety
/// `observer` must be null, or a `WriteObserver` that outlives the mapping.
#[export_name = "_ZN5realm4util4File7MapBase3mapERKS1_NS1_10AccessModeEmlPNS0_13WriteObserverE"]
pub unsafe extern "C-unwind" fn mapbase_map(
    this: &mut MapBase,
    file: &File,
    access: i32,
    size: usize,
    offset: i64,
    observer: *mut u8,
) {
    this.map(file, access, size, offset); // Throws
    // SAFETY: same contract.
    unsafe { this.set_observer(observer) }
}

/// `void unmap() noexcept`.
#[export_name = "_ZN5realm4util4File7MapBase5unmapEv"]
pub extern "C" fn mapbase_unmap_export(this: &mut MapBase) {
    noexcept(|| this.unmap())
}

/// `bool try_reserve(const File&, AccessMode, size_t size, SizeType offset, WriteObserver*)`.
///
/// # Safety
/// `observer` must be null, or a `WriteObserver` that outlives the mapping.
#[export_name = "_ZN5realm4util4File7MapBase11try_reserveERKS1_NS1_10AccessModeEmlPNS0_13WriteObserverE"]
pub unsafe extern "C-unwind" fn mapbase_try_reserve(
    this: &mut MapBase,
    file: &File,
    access: i32,
    size: usize,
    offset: i64,
    observer: *mut u8,
) -> bool {
    let reserved = this.try_reserve(file, access, size, offset); // Throws
    if reserved {
        // SAFETY: same contract.
        unsafe { this.set_observer(observer) }
    }
    reserved
}

/// `bool try_extend_to(size_t size) noexcept`.
#[export_name = "_ZN5realm4util4File7MapBase13try_extend_toEm"]
pub extern "C" fn mapbase_try_extend_to_export(this: &mut MapBase, size: usize) -> bool {
    noexcept(|| this.try_extend_to(size))
}

/// `void sync()`.
#[export_name = "_ZN5realm4util4File7MapBase4syncEv"]
pub extern "C-unwind" fn mapbase_sync(this: &MapBase) {
    this.sync() // Throws
}

/// `void flush(bool skip_validate)`.
#[export_name = "_ZN5realm4util4File7MapBase5flushEb"]
pub extern "C-unwind" fn mapbase_flush(this: &MapBase, skip_validate: u32) {
    if !this.encrypted_mapping.is_null() {
        // SAFETY: this owns the encrypted mapping.
        unsafe { mapping_flush(this.encrypted_mapping, i32::from(skip_validate as u8 != 0)) } // Throws
    }
}

// --- DirScanner --------------------------------------------------------------------

/// `util::DirScanner`: the names in a directory. It has no `DIR` if there is no directory.
#[repr(C)]
pub struct DirScanner {
    dirp: *mut u8,
}

const _: () = {
    assert!(size_of::<DirScanner>() == L::DirScanner_SIZE);
    assert!(offset_of!(DirScanner, dirp) == L::DirScanner_m_dirp);
};

impl DirScanner {
    fn open(path: &StdString, allow_missing: bool) -> Self {
        // SAFETY: the path is a C string.
        let dirp = unsafe { opendir(path.c_str().as_ptr()) };
        if dirp.is_null() {
            let err = errno();
            if !(allow_missing && err == L::ENOENT) {
                let code = match err {
                    L::ENOENT => L::ErrorCodes_FileNotFound,
                    _ => failure_code(err, &[L::EACCES]),
                };
                throw_path_error(code, c"opendir() failed: %1", err, path);
            }
        }
        DirScanner { dirp }
    }

    /// Puts the next name in `name`, without `.` and `..`. Returns false after the last one.
    fn next(&self, name: &mut StdString) -> bool {
        if self.dirp.is_null() {
            return false;
        }
        loop {
            let entry = loop {
                // SAFETY: `errno` is a variable of this thread, and the directory is open.
                let entry = unsafe {
                    *__errno_location() = 0;
                    readdir64(self.dirp)
                };
                if !entry.is_null() || errno() != L::EAGAIN {
                    break entry;
                }
            };
            if entry.is_null() {
                let err = errno();
                if err != 0 {
                    throw_system_error(err, b"readdir() failed");
                }
                return false;
            }
            // SAFETY: the entry has a C string, which stays there until the next call.
            let entry = unsafe { CStr::from_ptr(entry.add(L::Dirent64_d_name).cast()) };
            let found = with_string(entry.to_bytes(), |entry| {
                let found = !matches!(entry.as_bytes(), b"." | b"..");
                if found {
                    name.copy_assign(entry); // Throws
                }
                found
            });
            if found {
                return true;
            }
        }
    }
}

/// `~DirScanner() noexcept`
impl Drop for DirScanner {
    fn drop(&mut self) {
        // SAFETY: this owns the directory, which is not used again.
        if !self.dirp.is_null() && unsafe { closedir(self.dirp) } != 0 {
            assert_failed(c"Assertion failed: r == 0", 1918);
        }
    }
}

/// `DirScanner(const std::string& path, bool allow_missing)`.
///
/// # Safety
/// `this` must be writable.
#[export_name = "_ZN5realm4util10DirScannerC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEb"]
pub unsafe extern "C-unwind" fn dir_scanner_c1(this: *mut DirScanner, path: &StdString, allow_missing: u32) {
    // SAFETY: same contract.
    unsafe { this.write(DirScanner::open(path, allow_missing as u8 != 0)) } // Throws
}

/// # Safety
/// As for [`dir_scanner_c1`].
#[export_name = "_ZN5realm4util10DirScannerC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEb"]
pub unsafe extern "C-unwind" fn dir_scanner_c2(this: *mut DirScanner, path: &StdString, allow_missing: u32) {
    // SAFETY: same contract.
    unsafe { dir_scanner_c1(this, path, allow_missing) } // Throws
}

/// `~DirScanner() noexcept`.
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm4util10DirScannerD1Ev"]
pub unsafe extern "C" fn dir_scanner_d1(this: *mut DirScanner) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

/// # Safety
/// As for [`dir_scanner_d1`].
#[export_name = "_ZN5realm4util10DirScannerD2Ev"]
pub unsafe extern "C" fn dir_scanner_d2(this: *mut DirScanner) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

/// `bool next(std::string& name)`: skips `.` and `..`; `name = name_2` is a
/// copy assignment from the entry's `std::string`.
#[export_name = "_ZN5realm4util10DirScanner4nextERNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub extern "C-unwind" fn dir_scanner_next(this: &DirScanner, name: &mut StdString) -> bool {
    this.next(name) // Throws
}
