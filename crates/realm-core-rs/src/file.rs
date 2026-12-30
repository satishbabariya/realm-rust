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
use crate::char_buffer::Buffer;
use crate::cxx::{noexcept, operator_delete, try_catch_all, with_object_mut, with_string, OnUnwind, StdStringObj};
use crate::encrypted_file_mapping::{
    data_size_to_encrypted_size, encrypted_size_to_data_size, EncryptedFile, EncryptedFileMapping,
};
use crate::exceptions::{
    construct_file_error, exception_what, file_access_error_d2, throw_file_access_error, throw_new,
    throw_out_of_disk_space, FileAccessError, FileError,
};
use crate::file_mapper::{
    construct_message, mmap_export, mmap_fixed, msync_export, munmap_export, throw_system_error, FileAttributes,
};
use crate::libstdcxx::{CxxBox, Movable, StdString};
use crate::terminate::terminate;
use crate::to_string::{format_into, with_built};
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
    throw_file_error(code, fmt, err, path.as_bytes())
}

/// Throws a `FileAccessError`. In the format, `%1` is the text for the error, and `%2` the path.
#[cold]
pub(crate) fn throw_file_error(code: i32, fmt: &CStr, err: i32, path: &[u8]) -> ! {
    let mut msg = StdStringObj::new();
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
pub fn try_make_dir(path: &StdString) -> bool {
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

/// `bool try_remove_dir(const std::string& path)`.
pub fn try_remove_dir(path: &StdString) -> bool {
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
pub fn try_remove_dir_recursive(path: &StdString) -> bool {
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

static PAGE_SIZE: AtomicUsize = AtomicUsize::new(0);

/// `size_t page_size()`: `sysconf(_SC_PAGESIZE)`, once.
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
    encryption: Cell<*mut EncryptedFile>,
    path: StdString,
}

const _: () = {
    assert!(size_of::<File>() == L::UtilFile_SIZE);
    assert!(offset_of!(File, fd) == L::File_m_fd && offset_of!(File, have_lock) == L::File_m_have_lock);
    assert!(offset_of!(File, encryption) == L::File_m_encryption && offset_of!(File, path) == L::File_m_path);
};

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

    /// The `EncryptedFile` that this owns, if there is one.
    pub(crate) fn encryption(&self) -> Option<&EncryptedFile> {
        // SAFETY: it exists until this is closed or gets another key, after which nothing uses it.
        unsafe { self.encryption.get().as_ref() }
    }

    /// Owns `file` from now on, and frees the old one.
    fn set_encryption(&self, file: Option<CxxBox<EncryptedFile>>) {
        let old = self.encryption.replace(file.map_or(null_mut(), CxxBox::into_raw));
        // SAFETY: this owned the old one, which nothing uses after this.
        drop(unsafe { CxxBox::from_raw(old) });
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

    /// `close()`
    pub(crate) fn close(&self) {
        self.set_encryption(None);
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

/// `static size_t read_static(FileDesc, SizeType pos, char*, size_t)`.
///
/// # Safety
/// `data` must be writable for `size` bytes.
pub unsafe fn read_static(fd: i32, pos: i64, data: *mut u8, size: usize) -> usize {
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
pub unsafe fn file_read(this: &File, pos: i64, data: *mut u8, size: usize) -> usize {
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
pub unsafe fn write_static(fd: i32, pos: i64, data: *const u8, size: usize) {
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
pub fn get_size_static_path(path: &StdString) -> i64 {
    File::with_open(path.as_bytes(), L::File_mode_Read, |file| get_size(file)) // Throws
}

/// `static SizeType get_size_static(FileDesc)`.
pub fn get_size_static_fd(fd: i32) -> i64 {
    match stat_fd(fd) {
        Ok(st) => st.size,
        Err(err) => throw_system_error(err, b"fstat() failed"),
    }
}

/// `SizeType get_size() const`.
pub fn get_size(this: &File) -> i64 {
    this.assert_attached(816);
    let size = get_size_static_fd(this.fd.get()); // Throws
    if this.is_encrypted() { encrypted_size_to_data_size(size) } else { size }
}

/// `void resize(SizeType size)`.
pub extern "C-unwind" fn resize(this: &File, size: i64) {
    this.assert_attached(828);
    let size = if this.is_encrypted() { data_size_to_encrypted_size(size) } else { size };
    // SAFETY: this only needs a descriptor.
    if unsafe { ftruncate(this.fd.get(), size) } != 0 {
        throw_write_error(c"ftruncate() failed: %1", errno());
    }
}

/// `void prealloc(SizeType size)`.
pub fn prealloc(this: &File, size: i64) {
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
pub fn prealloc_if_supported(this: &File, offset: i64, size: i64) -> bool {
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

/// `void seek(SizeType position)`.
#[export_name = "_ZN5realm4util4File4seekEl"]
pub extern "C-unwind" fn seek(this: &File, position: i64) {
    this.assert_attached(1029);
    seek_static(this.fd.get(), position) // Throws
}

/// `static void seek_static(FileDesc, SizeType position)`.
pub fn seek_static(fd: i32, position: i64) {
    // SAFETY: this only needs a descriptor.
    if unsafe { lseek(fd, position, SEEK_SET) } < 0 {
        throw_system_error(errno(), b"lseek() failed");
    }
}

/// `void sync()`.
pub fn file_sync(this: &File) {
    this.assert_attached(1063);
    // SAFETY: this only needs a descriptor.
    if unsafe { fsync(this.fd.get()) } != 0 {
        throw_system_error(errno(), b"fsync() failed");
    }
}

/// `void barrier()`: `sync()` off Apple platforms.
pub fn barrier(this: &File) {
    file_sync(this) // Throws
}

/// `bool rw_lock(bool exclusive, bool non_blocking)`.
pub fn rw_lock(this: &File, exclusive: u32, non_blocking: u32) -> bool {
    lock(this, exclusive, non_blocking) // Throws
}

/// `bool lock(bool exclusive, bool non_blocking)`.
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
pub extern "C" fn unlock(this: &File) {
    noexcept(|| this.release_lock())
}

/// `void rw_unlock() noexcept`: `unlock()`.
pub extern "C" fn rw_unlock(this: &File) {
    unlock(this)
}

/// `static bool exists(const std::string& path)`.
pub fn file_exists(path: &StdString) -> bool {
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
pub fn file_is_dir(path: &StdString) -> bool {
    match stat_path(path) {
        Ok(st) => st.mode & L::S_IFMT == L::S_IFDIR,
        Err(L::EACCES | L::ENOENT | L::ENOTDIR) => false,
        Err(err) => throw_system_error(err, b"stat() failed"),
    }
}

/// `static void remove(const std::string& path)`.
pub fn file_remove(path: &StdString) {
    if !file_try_remove(path) {
        throw_path_error(L::ErrorCodes_FileNotFound, c"Failed to delete file at '%2': %1", L::ENOENT, path);
    }
}

/// `static bool try_remove(const std::string& path)`.
pub fn file_try_remove(path: &StdString) -> bool {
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
pub fn file_move(old_path: &StdString, new_path: &StdString) {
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
pub fn file_copy(origin: &StdString, target: &StdString, overwrite_existing: u32) -> bool {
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

/// `std::string get_path() const`: a copy.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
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

/// `void set_encryption_key(const char* key)`. `key` is null or has 64 bytes.
pub fn set_encryption_key(this: &File, key: Option<&[u8; 64]>) {
    let file = key.map(|key| {
        // SAFETY: this constructs the file.
        unsafe { CxxBox::construct(|file: *mut EncryptedFile| file.write(EncryptedFile::new(key, this.fd.get()))) }
    }); // Throws
    this.set_encryption(file);
}

/// `static std::time_t last_write_time(const std::string& path)`.
pub fn last_write_time(path: &StdString) -> i64 {
    match stat_path(path) {
        Ok(st) => st.mtime,
        Err(err) => throw_system_error(err, b"stat() failed"),
    }
}

/// `static SizeType get_free_space(const std::string& path)`.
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
    encrypted_mapping: Option<CxxBox<EncryptedFileMapping>>,
}

const _: () = {
    assert!(size_of::<MapBase>() == L::MapBase_SIZE);
    assert!(offset_of!(MapBase, addr) == L::MapBase_m_addr && offset_of!(MapBase, size) == L::MapBase_m_size);
    assert!(offset_of!(MapBase, reservation_size) == L::MapBase_m_reservation_size);
    assert!(offset_of!(MapBase, offset) == L::MapBase_m_offset && offset_of!(MapBase, fd) == L::MapBase_m_fd);
    assert!(offset_of!(MapBase, access_mode) == L::MapBase_m_access_mode);
    assert!(offset_of!(MapBase, encrypted_mapping) == L::MapBase_m_encrypted_mapping);
};

// SAFETY: a map is an address and an object in its own block, and neither points to the map.
unsafe impl Movable for MapBase {}

impl MapBase {
    pub(crate) const fn new() -> Self {
        MapBase {
            addr: null_mut(),
            size: 0,
            reservation_size: 0,
            offset: 0,
            fd: -1,
            access_mode: L::File_access_ReadOnly,
            encrypted_mapping: None,
        }
    }

    /// `unmap()`
    pub(crate) fn unmap(&mut self) {
        if self.addr.is_null() {
            return;
        }
        self.encrypted_mapping = None;
        // SAFETY: this owns the memory, which is not used again.
        unsafe { munmap_export(self.addr, self.reservation_size) }; // Throws
        self.addr = null_mut();
        self.size = 0;
        self.reservation_size = 0;
    }

    /// `map(file, access, size, offset)`
    pub(crate) fn map(&mut self, file: &File, access: i32, size: usize, offset: i64) {
        let attrs = FileAttributes { fd: file.fd.get(), access, encryption: file.encryption() };
        self.addr = mmap_export(&attrs, size, offset as u64, &mut self.encrypted_mapping); // Throws
        self.size = size;
        self.reservation_size = size;
        self.fd = attrs.fd;
        self.offset = offset as u64;
        self.access_mode = access;
    }

    /// `remap(file, access, size)`: maps another part of the file. Returns its address.
    pub(crate) fn remap(&mut self, file: &File, access: i32, size: usize) -> *mut u8 {
        self.unmap(); // Throws
        self.map(file, access, size, 0); // Throws
        self.addr
    }

    /// The address of the memory, or null if nothing is mapped.
    pub(crate) fn addr(&self) -> *mut u8 {
        self.addr
    }

    /// `get_size()`: 0 if nothing is mapped.
    pub(crate) fn len(&self) -> usize {
        if self.addr.is_null() {
            0
        } else {
            self.size
        }
    }

    /// `get_encrypted_mapping()`: none if the file is not encrypted.
    pub(crate) fn encryption(&self) -> Option<&EncryptedFileMapping> {
        self.encrypted_mapping.as_deref()
    }

    /// `flush()`
    pub(crate) fn flush(&self) {
        if let Some(mapping) = self.encryption() {
            mapping.flush();
        }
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
        if let Some(encryption) = file.encryption() {
            // SAFETY: the mapping has no pages yet. This frees it before the memory.
            self.encrypted_mapping = Some(unsafe { encryption.add_mapping(offset, addr, 0, access) }); // Throws
        }
        true
    }

    /// Lets an encrypted mapping tell `observer` about writes.
    ///
    /// # Safety
    /// `observer` must be null, or a `WriteObserver` that outlives the mapping.
    unsafe fn set_observer(&mut self, observer: *mut u8) {
        if let (false, Some(mapping)) = (observer.is_null(), &self.encrypted_mapping) {
            // SAFETY: same contract.
            unsafe { mapping.set_observer(observer) }
        }
    }

    /// `try_extend_to(size)`: maps more of the memory that is reserved.
    pub(crate) fn try_extend_to(&mut self, size: usize) -> bool {
        if size > self.reservation_size {
            return false;
        }
        let start = self.addr.wrapping_add(self.size);
        let extension = size.wrapping_sub(self.size);
        if let Some(mapping) = &self.encrypted_mapping {
            let flags = L::MAP_ANON | L::MAP_PRIVATE | L::MAP_FIXED;
            // SAFETY: the pages are reserved for this, and nothing uses them yet.
            unsafe {
                let addr = mmap(start, extension, L::PROT_READ | L::PROT_WRITE, flags, -1, 0);
                if addr == MAP_FAILED {
                    return false;
                }
                self.size = size;
                mapping.extend_to(self.offset as i64, size); // Throws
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
        match &self.encrypted_mapping {
            Some(mapping) => mapping.sync(),
            // SAFETY: this owns the shared mapping at `addr`.
            None => unsafe { msync_export(self.fd, self.addr, self.size) }, // Throws
        }
    }

    /// Decrypts the pages, so that they can be read, and also written if the map allows that.
    pub(crate) fn read_barrier(&self) {
        if let Some(mapping) = &self.encrypted_mapping {
            mapping.read_barrier(self.addr, self.size, self.access_mode == L::File_access_ReadWrite); // Throws
        }
    }

    /// As [`Self::read_barrier`], for `size` bytes at `offset`.
    pub(crate) fn read_barrier_at(&self, offset: usize, size: usize) {
        if let Some(mapping) = &self.encrypted_mapping {
            let to_modify = self.access_mode == L::File_access_ReadWrite;
            mapping.read_barrier(self.addr.wrapping_add(offset), size, to_modify); // Throws
        }
    }

    /// Marks the pages as changed.
    pub(crate) fn write_barrier(&self) {
        if let Some(mapping) = &self.encrypted_mapping {
            mapping.write_barrier(self.addr, self.size);
        }
    }
}

/// `~MapBase() noexcept`
impl Drop for MapBase {
    fn drop(&mut self) {
        noexcept(|| {
            self.unmap();
            self.encrypted_mapping = None;
        })
    }
}

/// `void map(const File&, AccessMode, size_t size, SizeType offset, WriteObserver*)`.
///
/// # Safety
/// `observer` must be null, or a `WriteObserver` that outlives the mapping.
pub unsafe fn mapbase_map(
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

/// `bool try_reserve(const File&, AccessMode, size_t size, SizeType offset, WriteObserver*)`.
///
/// # Safety
/// `observer` must be null, or a `WriteObserver` that outlives the mapping.
pub unsafe fn mapbase_try_reserve(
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
