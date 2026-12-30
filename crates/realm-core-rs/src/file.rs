//! Port of `upstream/src/realm/util/file.cpp` (POSIX build: no
//! `std::filesystem`, no file-lock emulation, `posix_fallocate` available,
//! encryption compiled in).
//!
//! - **`File`** is a Rust struct: the descriptor (-1 when detached), whether it holds the
//!   lock, the `EncryptedFile` it owns and the path. Paths are byte slices; a system call gets
//!   them up to the first zero byte, as `c_str()` did.
//! - **`libc::close()`** frees the `EncryptedFile` inline (its mappings vector, then
//!   `~AESCryptor`, then the 248-byte object), unlocks (`libc::flock(LOCK_UN)`,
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

use crate::throw::{throw_file_access_error, throw_out_of_disk_space};
use core::cell::Cell;
use core::ffi::CStr;
use core::mem::offset_of;
use std::ffi::CString;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::error::{attempt, noexcept};
use crate::abi::layout as L;
use crate::db::WriteMonitor;
use crate::encrypted_file_mapping::{
    data_size_to_encrypted_size, encrypted_size_to_data_size, EncryptedFile, EncryptedFileMapping,
};
use crate::file_mapper::{
    error_message, mmap_export, mmap_fixed, msync_export, munmap_export, throw_system_error, FileAttributes,
};
use crate::libstdcxx::{CxxBox, Movable};
use crate::terminate::terminate;
use crate::to_string::format;
use crate::types::Printable;

const MAP_FAILED: *mut u8 = libc::MAP_FAILED.cast();
const SSIZE_MAX: usize = isize::MAX as usize;


// --- the C library's structs ---------------------------------------------------

type Stat = libc::stat;
type Statvfs = libc::statvfs;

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

/// What `path.c_str()` reads: the bytes up to the first zero.
pub(crate) fn c_str_bytes(path: &[u8]) -> &[u8] {
    &path[..path.iter().position(|&b| b == 0).unwrap_or(path.len())]
}

/// `path.c_str()`
fn c_path(path: &[u8]) -> CString {
    CString::new(c_str_bytes(path)).unwrap_or_default()
}

fn stat_path(path: &[u8]) -> Result<Stat, i32> {
    let path = c_path(path);
    // SAFETY: `stat` writes the struct when it succeeds.
    unsafe { stored(|st| libc::stat(path.as_ptr(), st)) }
}

fn stat_fd(fd: i32) -> Result<Stat, i32> {
    // SAFETY: `fstat` writes the struct when it succeeds.
    unsafe { stored(|st| libc::fstat(fd, st)) }
}

// --- errors --------------------------------------------------------------------

const FILE_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/util/file.cpp");

/// `REALM_ASSERT_RELEASE` failure: `util::terminate("Assertion failed: ...",
/// __FILE__, __LINE__, {})`.
#[cold]
fn assert_failed(msg: &CStr, line: i64) -> ! {
    terminate(msg, FILE_CPP, line)
}

/// `format_errno(fmt, err, args...)`: `%1` is the message of `err`, and `%2` the first of `args`.
pub(crate) fn format_errno(fmt: &CStr, err: i32, args: &[Printable]) -> Vec<u8> {
    let message = error_message(err);
    format(fmt, &[&[Printable::bytes(&message)], args].concat())
}

/// `throw FileAccessError(code, format_errno(fmt, err, path), path, err)`
#[cold]
fn throw_path_error(code: i32, fmt: &CStr, err: i32, path: &[u8]) -> ! {
    throw_file_error(code, fmt, err, path)
}

/// Throws a `FileAccessError`. In the format, `%1` is the text for the error, and `%2` the path.
#[cold]
pub(crate) fn throw_file_error(code: i32, fmt: &CStr, err: i32, path: &[u8]) -> ! {
    throw_file_access_error(code, &format_errno(fmt, err, &[Printable::bytes(path)]), path, err)
}

/// Throws `OutOfDiskSpace` if that is the error, and else a `SystemError`.
#[cold]
fn throw_write_error(fmt: &CStr, err: i32) -> ! {
    let msg = &format_errno(fmt, err, &[]);
    if err == libc::ENOSPC || err == libc::EDQUOT {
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

// --- free functions --------------------------------------------------------------

/// `bool try_make_dir(const std::string& path)`.
pub fn try_make_dir(path: &[u8]) -> bool {
    // SAFETY: the path is a C string.
    if unsafe { libc::mkdir(c_path(path).as_ptr(), 0o755) } == 0 {
        return true;
    }
    let err = errno();
    if err == libc::EEXIST {
        return false;
    }
    let code = failure_code(err, &[libc::EACCES, libc::EROFS]);
    throw_path_error(code, c"Failed to create directory at '%2': %1", err, path)
}

/// `bool try_remove_dir(const std::string& path)`.
pub fn try_remove_dir(path: &[u8]) -> bool {
    // SAFETY: the path is a C string.
    if unsafe { libc::rmdir(c_path(path).as_ptr()) } == 0 {
        return true;
    }
    let err = errno();
    if err == libc::ENOENT {
        return false;
    }
    let code = failure_code(err, &[libc::EACCES, libc::EROFS, libc::EBUSY, libc::EPERM, libc::EEXIST, libc::ENOTEMPTY]);
    throw_path_error(code, c"Failed to remove directory '%2': %1", err, path)
}

/// `bool try_remove_dir_recursive(const std::string& path)`.
pub fn try_remove_dir_recursive(path: &[u8]) -> bool {
    {
        let entries = DirScanner::open(path, true); // Throws
        let mut name = Vec::new();
        while entries.next(&mut name) {
            let subpath = resolve(&name, path); // Throws
            if file_is_dir(&subpath) {
                try_remove_dir_recursive(&subpath); // Throws
            } else {
                file_remove(&subpath); // Throws
            }
        }
    }
    try_remove_dir(path)
}

static PAGE_SIZE: AtomicUsize = AtomicUsize::new(0);

/// `size_t page_size()`: `libc::sysconf(_SC_PAGESIZE)`, once.
pub extern "C" fn page_size() -> usize {
    let v = PAGE_SIZE.load(Ordering::Acquire);
    if v != 0 {
        return v;
    }
    // SAFETY: `sysconf` takes any name.
    let v = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    PAGE_SIZE.store(v, Ordering::Release);
    v
}

// --- File --------------------------------------------------------------------------

/// `realm::util::File`.
pub struct File {
    /// -1 when the file is not open.
    fd: Cell<i32>,
    have_lock: Cell<bool>,
    /// The `EncryptedFile` that this owns, or null.
    encryption: Cell<*mut EncryptedFile>,
    path: Vec<u8>,
}

/// `static void _unlock(int fd)`.
fn unlock_fd(fd: i32) {
    loop {
        // SAFETY: this only needs a descriptor, which may be bad.
        if unsafe { libc::flock(fd, libc::LOCK_UN) } == 0 {
            return;
        }
        let err = errno();
        if err != libc::EINTR {
            throw_system_error(err, b"File::unlock() has failed");
        }
    }
}

/// `~File()`
impl Drop for File {
    fn drop(&mut self) {
        noexcept(|| self.close()) // `close` frees the encryption.
    }
}

impl File {
    /// `File()`: not open.
    pub(crate) const fn new() -> Self {
        File { fd: Cell::new(-1), have_lock: Cell::new(false), encryption: Cell::new(null_mut()), path: Vec::new() }
    }

    /// `File(path, mode)`
    pub(crate) fn open_new(path: &[u8], mode: i32) -> Self {
        let mut file = Self::new();
        file.open_mode(path, mode); // Throws
        file
    }

    /// `get_path()`: the path it was last opened with.
    pub(crate) fn path(&self) -> &[u8] {
        &self.path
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

    /// `libc::open(path, mode)`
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

    /// `libc::open(path, access, create, flags)`
    pub(crate) fn open(&mut self, path: &[u8], access: i32, create: i32, flags: i32) {
        self.try_open(path, access, create, flags, false); // Throws
    }

    /// `open_internal`. Returns false only if `may_fail` is true, and the file exists but must
    /// not, or does not exist but must.
    fn try_open(&mut self, path: &[u8], access: i32, create: i32, flags: i32, may_fail: bool) -> bool {
        if self.is_attached() {
            assert_failed(c"Assertion failed: !is_attached()", 473);
        }
        self.path.clear();
        self.path.extend_from_slice(path);

        let mut open_flags = if access == L::File_access_ReadWrite { libc::O_RDWR } else { libc::O_RDONLY };
        if create == L::File_create_Auto {
            open_flags |= libc::O_CREAT;
        } else if create == L::File_create_Must {
            open_flags |= libc::O_CREAT | libc::O_EXCL;
        }
        if flags & L::File_flag_Trunc != 0 {
            open_flags |= libc::O_TRUNC;
        }
        if flags & L::File_flag_Append != 0 {
            open_flags |= libc::O_APPEND;
        }
        let c_path = c_path(&self.path);
        // SAFETY: the path is a C string.
        let fd = unsafe { libc::open(c_path.as_ptr(), open_flags, 0o644 as core::ffi::c_uint) };
        if fd >= 0 {
            self.fd.set(fd);
            self.have_lock.set(false);
            return true;
        }
        let err = errno();
        if may_fail
            && ((err == libc::EEXIST && create == L::File_create_Must)
                || (err == libc::ENOENT && create == L::File_create_Never))
        {
            return false;
        }
        throw_open_error(path, err, create)
    }

    /// `libc::open(path, bool& was_created)`: returns `was_created`.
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

    /// `libc::close()`
    pub(crate) fn close(&self) {
        self.set_encryption(None);
        let fd = self.fd.get();
        if fd == -1 {
            return;
        }
        self.release_lock(); // Throws
        // SAFETY: this owns the descriptor, which is not used again.
        if unsafe { libc::close(fd) } != 0 {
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
    let args = [Printable::bytes(path)];
    let mut msg = format_errno(c"Failed to open file at path '%2': %1", err, &args);
    let code = match err {
        libc::EACCES | libc::EPERM | libc::EROFS | libc::ETXTBSY => L::ErrorCodes_PermissionDenied,
        libc::ENOENT => {
            if create != L::File_create_Never {
                let fmt = c"Failed to open file at path '%1': parent directory does not exist";
                msg = format(fmt, &args);
            }
            L::ErrorCodes_FileNotFound
        }
        libc::EEXIST => throw_file_access_error(L::ErrorCodes_FileAlreadyExists, &msg, path, 0),
        libc::ENOTDIR => {
            msg = format(c"Failed to open file at path '%1': parent path is not a directory", &args);
            L::ErrorCodes_FileOperationFailed
        }
        _ => L::ErrorCodes_FileOperationFailed,
    };
    throw_file_access_error(code, &msg, path, err)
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
        let r = unsafe { libc::pread(fd, data.add(done).cast(), n, pos.wrapping_add(done as i64)) };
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
        let r = unsafe { libc::pwrite(fd, data.add(done).cast(), n, pos.wrapping_add(done as i64)) };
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
    let pos = unsafe { libc::lseek(this.fd.get(), 0, libc::SEEK_CUR) };
    if pos < 0 {
        throw_system_error(errno(), b"lseek() failed");
    }
    pos
}

/// `static SizeType get_size_static(const std::string& path)`: opens it
/// read-only (`File f(path)`).
pub fn get_size_static_path(path: &[u8]) -> i64 {
    get_size(&File::open_new(path, L::File_mode_Read)) // Throws
}

/// `static SizeType get_size_static(FileDesc)`.
pub fn get_size_static_fd(fd: i32) -> i64 {
    match stat_fd(fd) {
        Ok(st) => st.st_size,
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
    if unsafe { libc::ftruncate(this.fd.get(), size) } != 0 {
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
    let zeros = [0; CHUNK_SIZE];
    while write_pos < new_size {
        let n = (new_size - write_pos).min(CHUNK_SIZE as i64);
        // SAFETY: there are `CHUNK_SIZE` zeros.
        unsafe { write_static(fd, write_pos, zeros.as_ptr(), n as usize) }; // Throws
        write_pos += n;
    }
}

/// `bool prealloc_if_supported(SizeType offset, SizeType size)`.
pub fn prealloc_if_supported(this: &File, offset: i64, size: i64) -> bool {
    this.assert_attached(965);
    if size == 0 {
        return true;
    }
    loop {
        // SAFETY: this only needs a descriptor.
        match unsafe { libc::posix_fallocate(this.fd.get(), offset, size) } {
            0 => return true,
            libc::EINTR => {}
            libc::EINVAL | libc::EPERM | libc::EOPNOTSUPP => return false,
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
    if unsafe { libc::lseek(fd, position, libc::SEEK_SET) } < 0 {
        throw_system_error(errno(), b"lseek() failed");
    }
}

/// `void sync()`.
pub fn file_sync(this: &File) {
    this.assert_attached(1063);
    // SAFETY: this only needs a descriptor.
    if unsafe { libc::fsync(this.fd.get()) } != 0 {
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
    let mut operation = if exclusive as u8 != 0 { libc::LOCK_EX } else { libc::LOCK_SH };
    if non_blocking as u8 != 0 {
        operation |= libc::LOCK_NB;
    }
    loop {
        // SAFETY: this only needs a descriptor.
        if unsafe { libc::flock(this.fd.get(), operation) } == 0 {
            this.have_lock.set(true);
            return true;
        }
        match errno() {
            libc::EINTR => {}
            libc::EWOULDBLOCK => return false,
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
pub fn file_exists(path: &[u8]) -> bool {
    // SAFETY: the path is a C string.
    if unsafe { libc::access(c_path(path).as_ptr(), libc::F_OK) } == 0 {
        return true;
    }
    match errno() {
        libc::EACCES | libc::ENOENT | libc::ENOTDIR => false,
        err => throw_system_error(err, b"access() failed"),
    }
}

/// `static bool is_dir(const std::string& path)`.
pub fn file_is_dir(path: &[u8]) -> bool {
    match stat_path(path) {
        Ok(st) => st.st_mode & libc::S_IFMT == libc::S_IFDIR,
        Err(libc::EACCES | libc::ENOENT | libc::ENOTDIR) => false,
        Err(err) => throw_system_error(err, b"stat() failed"),
    }
}

/// `static void remove(const std::string& path)`.
pub fn file_remove(path: &[u8]) {
    if !file_try_remove(path) {
        throw_path_error(L::ErrorCodes_FileNotFound, c"Failed to delete file at '%2': %1", libc::ENOENT, path);
    }
}

/// `static bool try_remove(const std::string& path)`.
pub fn file_try_remove(path: &[u8]) -> bool {
    // SAFETY: the path is a C string.
    if unsafe { libc::unlink(c_path(path).as_ptr()) } == 0 {
        return true;
    }
    let err = errno();
    if err == libc::ENOENT {
        return false;
    }
    let code = failure_code(err, &[libc::EACCES, libc::EROFS, libc::ETXTBSY, libc::EBUSY, libc::EPERM]);
    throw_path_error(code, c"Failed to delete file at '%2': %1", err, path)
}

/// `static void move(const std::string& old_path, const std::string& new_path)`.
pub fn file_move(old_path: &[u8], new_path: &[u8]) {
    let (old, new) = (c_path(old_path), c_path(new_path));
    // SAFETY: the paths are C strings.
    if unsafe { libc::rename(old.as_ptr(), new.as_ptr()) } == 0 {
        return;
    }
    let err = errno();
    let args = [old_path, new_path].map(Printable::bytes);
    let msg = format_errno(c"Failed to rename file from '%2' to '%3': %1", err, &args);
    let code = if err == libc::ENOENT {
        L::ErrorCodes_FileNotFound
    } else {
        failure_code(err, &[libc::EACCES, libc::EROFS, libc::ETXTBSY, libc::EBUSY, libc::EPERM, libc::EEXIST, libc::ENOTEMPTY])
    };
    throw_file_access_error(code, &msg, old_path, err)
}

/// `static bool copy(const std::string& origin, const std::string& target,
/// bool overwrite_existing)`.
pub fn file_copy(origin: &[u8], target: &[u8], overwrite_existing: bool) -> bool {
    const BUFFER_SIZE: usize = 4096;
    let origin = File::open_new(origin, L::File_mode_Read); // Throws
    let mut copy = File::new();
    let did_create = copy.open_was_created(target); // Throws
    if !did_create && !overwrite_existing {
        return false;
    }
    let mut buffer = vec![0; BUFFER_SIZE];
    let mut pos: i64 = 0;
    loop {
        let n = origin.read(pos, &mut buffer); // Throws
        copy.write(pos, &buffer[..n]); // Throws
        pos += n as i64;
        if n < BUFFER_SIZE {
            return true;
        }
    }
}

/// `static std::string resolve(const std::string& path, const std::string& base_dir)`.
pub fn resolve(path: &[u8], base_dir: &[u8]) -> Vec<u8> {
    if path.starts_with(b"/") {
        return path.to_vec();
    }
    let path: &[u8] = if path.is_empty() { b"." } else { path };
    let mut resolved = base_dir.to_vec();
    if !resolved.is_empty() && !resolved.ends_with(b"/") {
        resolved.push(b'/');
    }
    resolved.extend_from_slice(path);
    resolved
}

/// `void set_encryption_key(const char* key)`. `key` is null or has 64 bytes.
pub fn set_encryption_key(this: &File, key: Option<&[u8; 64]>) {
    let file = key.map(|key| {
        // SAFETY: this constructs the file.
        unsafe { CxxBox::construct(|file: *mut EncryptedFile| file.write(EncryptedFile::new(key, this.fd.get()))) }
    }); // Throws
    this.set_encryption(file);
}

/// `static std::time_t last_write_time(const std::string& path)`.
pub fn last_write_time(path: &[u8]) -> i64 {
    match stat_path(path) {
        Ok(st) => st.st_mtime,
        Err(err) => throw_system_error(err, b"stat() failed"),
    }
}

/// `static SizeType get_free_space(const std::string& path)`.
pub fn get_free_space(path: &[u8]) -> i64 {
    let path = c_path(path);
    // SAFETY: `statvfs` writes the struct when it succeeds.
    match unsafe { stored(|st: *mut Statvfs| libc::statvfs(path.as_ptr(), st)) } {
        Ok(st) => st.f_bavail.wrapping_mul(st.f_bsize) as i64,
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
        let addr = unsafe { libc::mmap(null_mut(), size, libc::PROT_NONE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) }.cast::<u8>();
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

    /// Lets an encrypted mapping find out about writes of others.
    fn set_observer(&self, monitor: Option<&Arc<WriteMonitor>>) {
        if let Some(mapping) = &self.encrypted_mapping {
            mapping.set_observer(monitor);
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
            let flags = libc::MAP_ANON | libc::MAP_PRIVATE | libc::MAP_FIXED;
            // SAFETY: the pages are reserved for this, and nothing uses them yet.
            unsafe {
                let addr = libc::mmap(start.cast(), extension, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0).cast::<u8>();
                if addr == MAP_FAILED {
                    return false;
                }
                self.size = size;
                mapping.extend_to(self.offset as i64, size); // Throws
            }
            return true;
        }
        let offset = self.offset.wrapping_add(self.size as u64);
        // SAFETY: the pages are reserved for this, and nothing uses them yet.
        let mapped = attempt(|| unsafe { mmap_fixed(self.fd, start, extension, self.access_mode, offset) });
        if !mapped.is_ok_and(|addr| addr == start) {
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
pub fn mapbase_map(
    this: &mut MapBase,
    file: &File,
    access: i32,
    size: usize,
    offset: i64,
    observer: Option<&Arc<WriteMonitor>>,
) {
    this.map(file, access, size, offset); // Throws
    this.set_observer(observer)
}

/// `bool try_reserve(const File&, AccessMode, size_t size, SizeType offset, WriteObserver*)`.
pub fn mapbase_try_reserve(
    this: &mut MapBase,
    file: &File,
    access: i32,
    size: usize,
    offset: i64,
    observer: Option<&Arc<WriteMonitor>>,
) -> bool {
    let reserved = this.try_reserve(file, access, size, offset); // Throws
    if reserved {
        this.set_observer(observer)
    }
    reserved
}

// --- DirScanner --------------------------------------------------------------------

/// `util::DirScanner`: the names in a directory. It has no `DIR` if there is no directory.
pub struct DirScanner {
    dirp: *mut libc::DIR,
}

impl DirScanner {
    fn open(path: &[u8], allow_missing: bool) -> Self {
        let c_path = c_path(path);
        // SAFETY: the path is a C string.
        let dirp = unsafe { libc::opendir(c_path.as_ptr()) };
        if dirp.is_null() {
            let err = errno();
            if !(allow_missing && err == libc::ENOENT) {
                let code = match err {
                    libc::ENOENT => L::ErrorCodes_FileNotFound,
                    _ => failure_code(err, &[libc::EACCES]),
                };
                throw_path_error(code, c"opendir() failed: %1", err, path);
            }
        }
        DirScanner { dirp }
    }

    /// Puts the next name in `name`, without `.` and `..`. Returns false after the last one.
    fn next(&self, name: &mut Vec<u8>) -> bool {
        if self.dirp.is_null() {
            return false;
        }
        loop {
            let entry = loop {
                // SAFETY: `errno` is a variable of this thread, and the directory is open.
                let entry = unsafe {
                    *libc::__errno_location() = 0;
                    libc::readdir64(self.dirp)
                };
                if !entry.is_null() || errno() != libc::EAGAIN {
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
            let entry = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            let entry = entry.to_bytes();
            if !matches!(entry, b"." | b"..") {
                name.clear();
                name.extend_from_slice(entry);
                return true;
            }
        }
    }
}

/// `~DirScanner() noexcept`
impl Drop for DirScanner {
    fn drop(&mut self) {
        // SAFETY: this owns the directory, which is not used again.
        if !self.dirp.is_null() && unsafe { libc::closedir(self.dirp) } != 0 {
            assert_failed(c"Assertion failed: r == 0", 1918);
        }
    }
}
