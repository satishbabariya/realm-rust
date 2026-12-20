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
//! not referenced from here, or file.o would be linked back in.

use crate::abi::layout as L;
use crate::cxx::{noexcept, operator_new, operator_new_array, try_catch_all, PendingException, StdStringObj};
use crate::exceptions::{file_access_error_c1, file_access_error_d2, runtime_error_c1};
use crate::file_mapper::{
    do_encryption_read_barrier, do_encryption_write_barrier, format, mmap_export, mmap_fixed, msync_export, munmap_export,
    printable_str, reserve_mapping, system_error_construct, throw_std_system_error, throw_system_error, ErrorCode,
};
use crate::serializer::{s_append, s_assign, s_bytes, s_copy_assign, s_len, s_ptr, string_push_back};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use crate::to_string::format as util_format;
use core::sync::atomic::{AtomicUsize, Ordering};

const _: () = assert!(
    L::File_m_fd == 0
        && L::File_m_have_lock == 4
        && L::File_m_encryption == 8
        && L::File_m_path == 16
        && L::MapBase_SIZE == 48
        && L::EncryptedFile_SIZE == 248
        && L::StructStat_SIZE == 144
        && L::StructStatvfs_SIZE == 112
        && L::UniqueID_SIZE == 16
        && L::OptionalUniqueID_SIZE == 24
);

const MAP_FAILED: *mut u8 = !0usize as *mut u8;
const SSIZE_MAX: usize = isize::MAX as usize;
const SEEK_SET: i32 = 0;
const SEEK_CUR: i32 = 1;
const SC_PAGESIZE: i32 = 30;
const PROT_NONE: i32 = 0;
const MODE_READ: i32 = 0;
const MODE_APPEND: i32 = 3;

extern "C" {
    fn open(path: *const core::ffi::c_char, flags: i32, ...) -> i32;
    fn close(fd: i32) -> i32;
    fn pread(fd: i32, buf: *mut u8, n: usize, off: i64) -> isize;
    fn pwrite(fd: i32, buf: *const u8, n: usize, off: i64) -> isize;
    fn lseek(fd: i32, off: i64, whence: i32) -> i64;
    fn fstat(fd: i32, buf: *mut u8) -> i32;
    fn stat(path: *const u8, buf: *mut u8) -> i32;
    fn statvfs(path: *const u8, buf: *mut u8) -> i32;
    fn ftruncate(fd: i32, len: i64) -> i32;
    fn posix_fallocate(fd: i32, off: i64, len: i64) -> i32;
    fn fsync(fd: i32) -> i32;
    fn flock(fd: i32, op: i32) -> i32;
    fn access(path: *const u8, mode: i32) -> i32;
    fn unlink(path: *const u8) -> i32;
    fn rename(old: *const u8, new: *const u8) -> i32;
    fn mkdir(path: *const u8, mode: u32) -> i32;
    fn rmdir(path: *const u8) -> i32;
    fn mkdtemp(template: *mut u8) -> *mut u8;
    fn mkstemp(template: *mut u8) -> i32;
    fn getenv(name: *const u8) -> *const u8;
    fn dup(fd: i32) -> i32;
    fn sysconf(name: i32) -> i64;
    fn opendir(path: *const u8) -> *mut u8;
    fn closedir(dirp: *mut u8) -> i32;
    fn readdir64(dirp: *mut u8) -> *const u8;
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn strlen(s: *const u8) -> usize;
    fn memset(p: *mut u8, c: i32, n: usize) -> *mut u8;
    fn __errno_location() -> *mut i32;

    #[link_name = "_ZN5realm4util5error15make_error_codeENS1_19basic_system_errorsE"]
    fn make_basic_error_code(err: i32) -> ErrorCode;
    #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
    fn util_terminate(msg: *const u8, file: *const u8, line: i64, values: *mut [usize; 2]) -> !;
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
    #[link_name = "_ZN5realm4util27encrypted_size_to_data_sizeEl"]
    fn encrypted_size_to_data_size(size: i64) -> i64;
    #[link_name = "_ZN5realm4util27data_size_to_encrypted_sizeEl"]
    fn data_size_to_encrypted_size(size: i64) -> i64;
    #[link_name = "_ZN5realm4util10AESCryptorD1Ev"]
    fn aes_cryptor_d1(this: *mut u8);
    #[link_name = "_ZN5realm4util20EncryptedFileMappingD1Ev"]
    fn encrypted_file_mapping_d1(this: *mut u8);

    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
}

extern "C-unwind" {
    #[link_name = "_ZN5realm4util13EncryptedFileC1EPKci"]
    fn encrypted_file_c1(this: *mut u8, key: *const u8, fd: i32);
    #[link_name = "_ZN5realm4util20EncryptedFileMapping9extend_toElm"]
    fn encrypted_file_mapping_extend_to(this: *mut u8, offset: i64, new_size: usize);
    #[link_name = "_ZN5realm4util20EncryptedFileMapping4syncEv"]
    fn encrypted_file_mapping_sync(this: *mut u8);
    #[link_name = "_ZN5realm4util20EncryptedFileMapping5flushEb"]
    fn encrypted_file_mapping_flush(this: *mut u8, skip_validate: bool);
}

// --- small helpers ---------------------------------------------------------

#[inline]
unsafe fn fld<T>(p: *const u8, off: usize) -> *mut T {
    p.add(off) as *mut T
}

#[inline]
unsafe fn errno() -> i32 {
    *__errno_location()
}

#[inline]
unsafe fn fd_of(this: *const u8) -> i32 {
    *fld::<i32>(this, L::File_m_fd)
}

#[inline]
unsafe fn encryption_of(this: *const u8) -> *mut u8 {
    *fld::<*mut u8>(this, L::File_m_encryption)
}

#[inline]
unsafe fn path_of<'a>(this: *const u8) -> &'a [u8] {
    s_bytes(this.add(L::File_m_path))
}

/// `std::string::c_str()` of the string at `s`.
#[inline]
unsafe fn c_str(s: *const u8) -> *const u8 {
    s_ptr(s)
}

const FILE_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/util/file.cpp\0");

/// `REALM_ASSERT_RELEASE` failure: `util::terminate("Assertion failed: ...",
/// __FILE__, __LINE__, {})`.
#[cold]
unsafe fn assert_failed(msg: &[u8], line: i64) -> ! {
    let mut empty = [0usize; 2];
    util_terminate(msg.as_ptr(), FILE_CPP.as_ptr(), line, &mut empty)
}

#[inline]
unsafe fn assert_attached(this: *const u8, line: i64) {
    if fd_of(this) == -1 {
        assert_failed(b"Assertion failed: is_attached()\0", line);
    }
}

/// `format_errno(fmt, err, args...)` into the guard `out`: `format(fmt,
/// {Printable(make_basic_system_error_code(err).message()), args...})`. The
/// `message()` string lives until `format` returns, as the C++ temporary does.
pub(crate) unsafe fn format_errno_into(out: &mut StdStringObj, fmt: &core::ffi::CStr, err: i32, args: &[[u64; 3]]) {
    let code = make_basic_error_code(err);
    let mut m = StdStringObj::new();
    let vtable = *code.cat as *const u8;
    let f: unsafe extern "C-unwind" fn(*mut u8, *const *const usize, i32) =
        core::mem::transmute(*(vtable.add(L::ErrorCategory_vt_message) as *const usize));
    f(m.ptr(), code.cat, code.value);
    m.constructed(std_string_dispose);
    let mut values = [[0u64; 3]; 4];
    values[0] = printable_str(s_bytes(m.ptr()));
    values[1..1 + args.len()].copy_from_slice(args);
    util_format(out.ptr(), fmt.as_ptr().cast(), values.as_ptr().cast(), 1 + args.len());
    out.constructed(std_string_dispose);
    m.destroy();
}

/// `std::string name = format_errno(...)`: `name` is a `&[u8]` view of a
/// `std::string` that lives (and is destroyed on unwind) to the end of the
/// enclosing scope.
macro_rules! errno_msg {
    ($name:ident, $fmt:expr, $err:expr, $args:expr $(,)?) => {
        let mut guard = StdStringObj::new();
        format_errno_into(&mut guard, $fmt, $err, $args);
        let $name: &[u8] = s_bytes(guard.ptr());
    };
}

/// `util::format(fmt, values)` into the guard `out`.
unsafe fn format_into(out: &mut StdStringObj, fmt: &core::ffi::CStr, values: &[[u64; 3]]) {
    util_format(out.ptr(), fmt.as_ptr().cast(), values.as_ptr().cast(), values.len());
    out.constructed(std_string_dispose);
}

unsafe extern "C" fn d_system_error(p: *mut u8) {
    crate::exceptions::SystemError::d1(p)
}

/// `throw SystemError(err, <string temporary>)`: the exception is allocated,
/// the message built, the object constructed, the message destroyed.
#[cold]
unsafe fn throw_system_error_built(err: i32, build: impl FnOnce(&mut StdStringObj)) -> ! {
    let pe = PendingException::new(L::SystemError_SIZE);
    let mut msg = StdStringObj::new();
    build(&mut msg);
    system_error_construct(pe.ptr(), err, s_bytes(msg.ptr()));
    msg.destroy();
    pe.throw(crate::exceptions::SystemError::TI.as_ptr().cast(), d_system_error)
}

unsafe extern "C" fn d_file_access_error(p: *mut u8) {
    crate::exceptions::FileAccessError::d1(p)
}

/// `throw FileAccessError(code, msg, path, err)`.
#[cold]
unsafe fn throw_file_access_error(code: i32, msg: &[u8], path: &[u8], err: i32) -> ! {
    let pe = PendingException::new(L::FileAccessError_SIZE);
    file_access_error_c1(pe.ptr(), code, msg.len(), msg.as_ptr(), path.len(), path.as_ptr(), err);
    pe.throw(crate::exceptions::FileAccessError::TI.as_ptr().cast(), d_file_access_error)
}

unsafe extern "C" fn d_out_of_disk_space(p: *mut u8) {
    crate::exceptions::OutOfDiskSpace::d1(p)
}

/// `throw OutOfDiskSpace(msg)`: `RuntimeError(ErrorCodes::OutOfDiskSpace, msg)`.
#[cold]
unsafe fn throw_out_of_disk_space(msg: &[u8]) -> ! {
    let pe = PendingException::new(L::Exception_SIZE);
    let e = pe.ptr();
    runtime_error_c1(e, L::ErrorCodes_OutOfDiskSpace, msg.len(), msg.as_ptr());
    *(e as *mut *const u8) = crate::exceptions::OutOfDiskSpace::VTABLE.as_ptr().cast::<u8>().wrapping_add(16);
    pe.throw(crate::exceptions::OutOfDiskSpace::TI.as_ptr().cast(), d_out_of_disk_space)
}

// --- the anonymous `Exists` class --------------------------------------------

#[repr(transparent)]
struct Slot(*const u8);
unsafe impl Sync for Slot {}

/// `typeid(Exists).name()` storage: a local type, so the name starts with `*`
/// (typeinfos compare by address).
static EXISTS_TS: [u8; 37] = *b"*N5realm4util12_GLOBAL__N_16ExistsE\0\0";

static EXISTS_TI: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(EXISTS_TS.as_ptr()),
    Slot(crate::exceptions::FileAccessError::TI.as_ptr().cast()),
];

static EXISTS_VTABLE: [Slot; 5] = [
    Slot(core::ptr::null()),
    Slot(EXISTS_TI.as_ptr().cast()),
    Slot(exists_d1 as *const u8),
    Slot(exists_d0 as *const u8),
    Slot(crate::exceptions::exception_what as *const u8),
];

unsafe extern "C" fn exists_d1(this: *mut u8) {
    file_access_error_d2(this)
}

unsafe extern "C" fn exists_d0(this: *mut u8) {
    file_access_error_d2(this);
    operator_delete(this, L::FileAccessError_SIZE);
}

/// `throw Exists(msg, path)`.
#[cold]
unsafe fn throw_exists(msg: &[u8], path: &[u8]) -> ! {
    let pe = PendingException::new(L::FileAccessError_SIZE);
    let e = pe.ptr();
    file_access_error_c1(e, L::ErrorCodes_FileAlreadyExists, msg.len(), msg.as_ptr(), path.len(), path.as_ptr(), 0);
    *(e as *mut *const u8) = (EXISTS_VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(EXISTS_TI.as_ptr().cast(), exists_d1)
}

// --- free functions ----------------------------------------------------------

/// `bool try_make_dir(const std::string& path)`.
#[export_name = "_ZN5realm4util12try_make_dirERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn try_make_dir(path: *const u8) -> bool {
    if mkdir(c_str(path), 0o755) == 0 {
        return true;
    }
    let err = errno();
    if err == L::EEXIST {
        return false;
    }
    let p = s_bytes(path);
    errno_msg!(msg, c"Failed to create directory at '%2': %1", err, &[printable_str(p)]);
    let code = if err == L::EACCES || err == L::EROFS {
        L::ErrorCodes_PermissionDenied
    } else {
        L::ErrorCodes_FileOperationFailed
    };
    throw_file_access_error(code, &msg, p, err)
}

/// `void make_dir(const std::string& path)`.
#[export_name = "_ZN5realm4util8make_dirERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn make_dir(path: *const u8) {
    if try_make_dir(path) {
        return;
    }
    let p = s_bytes(path);
    errno_msg!(msg, c"Failed to create directory at '%2': %1", L::EEXIST, &[printable_str(p)]);
    throw_exists(&msg, p)
}

/// `std::string::find_first_of("/\\", pos)`.
fn find_sep(s: &[u8], pos: usize) -> Option<usize> {
    if pos >= s.len() {
        return None;
    }
    s[pos..].iter().position(|&c| c == b'/' || c == b'\\').map(|i| i + pos)
}

/// `void make_dir_recursive(std::string path)`: the by-value string is the
/// caller's temporary, modified in place and destroyed by the caller.
#[export_name = "_ZN5realm4util18make_dir_recursiveENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn make_dir_recursive(path: *mut u8) {
    let mut pos = match find_sep(s_bytes(path), 0) {
        None => return,
        Some(p) => p + 1,
    };
    while pos < s_len(path) {
        let sep = find_sep(s_bytes(path), pos);
        let mut c = 0u8;
        if let Some(sep) = sep {
            c = *s_ptr(path).add(sep);
            *s_ptr(path).add(sep) = 0;
        }
        try_make_dir(path);
        if c != 0 {
            let sep = sep.unwrap();
            *s_ptr(path).add(sep) = c;
            pos = sep + 1;
        } else {
            break;
        }
    }
}

/// `void remove_dir(const std::string& path)`.
#[export_name = "_ZN5realm4util10remove_dirERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn remove_dir(path: *const u8) {
    if try_remove_dir(path) {
        return;
    }
    let p = s_bytes(path);
    errno_msg!(msg, c"Failed to remove directory '%2': %1", L::ENOENT, &[printable_str(p)]);
    throw_file_access_error(L::ErrorCodes_FileNotFound, &msg, p, L::ENOENT)
}

/// `bool try_remove_dir(const std::string& path)`.
#[export_name = "_ZN5realm4util14try_remove_dirERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn try_remove_dir(path: *const u8) -> bool {
    if rmdir(c_str(path)) == 0 {
        return true;
    }
    let err = errno();
    if err == L::ENOENT {
        return false;
    }
    let p = s_bytes(path);
    errno_msg!(msg, c"Failed to remove directory '%2': %1", err, &[printable_str(p)]);
    let code = if [L::EACCES, L::EROFS, L::EBUSY, L::EPERM, L::EEXIST, L::ENOTEMPTY].contains(&err) {
        L::ErrorCodes_PermissionDenied
    } else {
        L::ErrorCodes_FileOperationFailed
    };
    throw_file_access_error(code, &msg, p, err)
}

/// `bool try_remove_dir_recursive(const std::string& path)`.
#[export_name = "_ZN5realm4util24try_remove_dir_recursiveERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn try_remove_dir_recursive(path: *const u8) -> bool {
    {
        let mut ds = DirScannerObj::new();
        dir_scanner_c1(ds.ptr(), path, 1);
        ds.constructed(dir_scanner_destroy);
        let mut name = StdStringObj::new();
        std_string_from_bytes(name.ptr(), b"");
        name.constructed(std_string_dispose);
        while dir_scanner_next(ds.ptr(), name.ptr()) {
            let mut subpath = StdStringObj::new();
            resolve(subpath.ptr(), name.ptr(), path);
            subpath.constructed(std_string_dispose);
            if file_is_dir(subpath.ptr()) {
                try_remove_dir_recursive(subpath.ptr());
            } else {
                file_remove(subpath.ptr());
            }
            subpath.destroy();
        }
        name.destroy();
        ds.destroy();
    }
    try_remove_dir(path)
}

/// `$TMPDIR`, else `P_tmpdir`, into the uninitialized string at `s`
/// (`std::string s = env ? env : std::string(P_tmpdir)`).
unsafe fn tmp_dir_into(s: *mut u8) {
    let env = getenv(b"TMPDIR\0".as_ptr());
    if !env.is_null() {
        std_string_from_bytes(s, core::slice::from_raw_parts(env, strlen(env)));
    } else {
        std_string_from_bytes(s, L::P_TMPDIR.as_bytes());
    }
}

/// `std::string make_temp_dir()`.
#[export_name = "_ZN5realm4util13make_temp_dirB5cxx11Ev"]
pub unsafe extern "C-unwind" fn make_temp_dir(ret: *mut u8) -> *mut u8 {
    let mut buffer = StdStringObj::new();
    let b = buffer.ptr();
    tmp_dir_into(b);
    buffer.constructed(std_string_dispose);
    let n = s_len(b);
    if n != 0 && *s_ptr(b).add(n - 1) != b'/' {
        s_append(b, b"/");
    }
    s_append(b, b"realm_XXXXXX");
    if mkdtemp(s_ptr(b)).is_null() {
        let err = errno();
        throw_system_error_built(err, |m| {
            format_into(m, c"Failed to create temporary directory: %1", &[crate::file_mapper::printable_int(err as i64)])
        });
    }
    // NRVO: `buffer` is the returned object.
    core::ptr::copy_nonoverlapping(b, ret, L::StdString_SIZE);
    if s_ptr(b) == b.add(L::StdString_local_buf) {
        *fld::<*mut u8>(ret, L::StdString_ptr) = ret.add(L::StdString_local_buf);
    }
    core::mem::forget(buffer);
    ret
}

/// `std::string make_temp_file(const char* prefix)`.
#[export_name = "_ZN5realm4util14make_temp_fileB5cxx11EPKc"]
pub unsafe extern "C-unwind" fn make_temp_file(ret: *mut u8, prefix: *const u8) -> *mut u8 {
    let mut base_dir = StdStringObj::new();
    let b = base_dir.ptr();
    tmp_dir_into(b);
    base_dir.constructed(std_string_dispose);
    let n = s_len(b);
    if n != 0 && *s_ptr(b).add(n - 1) != b'/' {
        string_push_back(b, b'/');
    }
    let values = [printable_str(s_bytes(b)), printable_str(core::slice::from_raw_parts(prefix, strlen(prefix)))];
    util_format(ret, c"%1%2_XXXXXX".as_ptr().cast(), values.as_ptr().cast(), values.len());
    let mut filename = ReturnedString(ret);
    let fd = mkstemp(s_ptr(ret));
    if fd == -1 {
        throw_std_system_error(errno(), b"mkstemp() failed");
    }
    close(fd);
    filename.0 = core::ptr::null_mut();
    base_dir.destroy();
    ret
}

/// The returned string while the function can still throw: destroyed on
/// unwind, released on return.
struct ReturnedString(*mut u8);
impl Drop for ReturnedString {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { std_string_dispose(self.0) }
        }
    }
}

static PAGE_SIZE: AtomicUsize = AtomicUsize::new(0);

/// `size_t page_size()`: `sysconf(_SC_PAGESIZE)`, once.
#[export_name = "_ZN5realm4util9page_sizeEv"]
pub unsafe extern "C" fn page_size() -> usize {
    let v = PAGE_SIZE.load(Ordering::Acquire);
    if v != 0 {
        return v;
    }
    let v = sysconf(SC_PAGESIZE) as usize;
    PAGE_SIZE.store(v, Ordering::Release);
    v
}

// --- File --------------------------------------------------------------------

unsafe fn file_init(this: *mut u8) {
    *fld::<i32>(this, L::File_m_fd) = -1;
    *fld::<u8>(this, L::File_m_have_lock) = 0;
    *fld::<*mut u8>(this, L::File_m_encryption) = core::ptr::null_mut();
    std_string_from_bytes(this.add(L::File_m_path), b"");
}

/// `File()`.
#[export_name = "_ZN5realm4util4FileC1Ev"]
pub unsafe extern "C" fn file_c1(this: *mut u8) {
    file_init(this)
}

#[export_name = "_ZN5realm4util4FileC2Ev"]
pub unsafe extern "C" fn file_c2(this: *mut u8) {
    file_init(this)
}

/// The members of a `File` under construction: destroyed if the
/// constructor throws (`m_encryption` is still null then).
struct FileMembersGuard(*mut u8);
impl Drop for FileMembersGuard {
    fn drop(&mut self) {
        unsafe {
            std_string_dispose(self.0.add(L::File_m_path));
            free_encryption(*fld::<*mut u8>(self.0, L::File_m_encryption));
        }
    }
}

/// `File::open(path, Mode)` (inline): mode to access/create/flags.
unsafe fn open_mode(this: *mut u8, len: usize, data: *const u8, m: i32) {
    let mut a = L::File_access_ReadWrite;
    let mut c = L::File_create_Auto;
    let mut flags = 0;
    if m == MODE_READ {
        a = L::File_access_ReadOnly;
        c = L::File_create_Never;
    } else if m == L::File_mode_Update {
        c = L::File_create_Never;
    } else if m == L::File_mode_Write {
        flags = L::File_flag_Trunc;
    } else if m == MODE_APPEND {
        flags = L::File_flag_Append;
    }
    open_internal(this, len, data, a, c, flags, core::ptr::null_mut());
}

/// `File(std::string_view path, Mode m)`.
#[export_name = "_ZN5realm4util4FileC1ESt17basic_string_viewIcSt11char_traitsIcEENS1_4ModeE"]
pub unsafe extern "C-unwind" fn file_sv_c1(this: *mut u8, len: usize, data: *const u8, m: i32) {
    file_init(this);
    let g = FileMembersGuard(this);
    open_mode(this, len, data, m);
    core::mem::forget(g);
}

#[export_name = "_ZN5realm4util4FileC2ESt17basic_string_viewIcSt11char_traitsIcEENS1_4ModeE"]
pub unsafe extern "C-unwind" fn file_sv_c2(this: *mut u8, len: usize, data: *const u8, m: i32) {
    file_sv_c1(this, len, data, m)
}

unsafe fn file_destroy(this: *mut u8) {
    file_close(this);
    std_string_dispose(this.add(L::File_m_path));
    free_encryption(*fld::<*mut u8>(this, L::File_m_encryption));
}

/// `~File()`.
#[export_name = "_ZN5realm4util4FileD1Ev"]
pub unsafe extern "C" fn file_d1(this: *mut u8) {
    noexcept(|| file_destroy(this))
}

#[export_name = "_ZN5realm4util4FileD2Ev"]
pub unsafe extern "C" fn file_d2(this: *mut u8) {
    noexcept(|| file_destroy(this))
}

unsafe fn file_move_fields(this: *mut u8, f: *mut u8) {
    *fld::<i32>(this, L::File_m_fd) = core::mem::replace(&mut *fld::<i32>(f, L::File_m_fd), -1);
    *fld::<u8>(this, L::File_m_have_lock) = core::mem::replace(&mut *fld::<u8>(f, L::File_m_have_lock), 0);
    let enc = core::mem::replace(&mut *fld::<*mut u8>(f, L::File_m_encryption), core::ptr::null_mut());
    let old = core::mem::replace(&mut *fld::<*mut u8>(this, L::File_m_encryption), enc);
    free_encryption(old);
}

/// `File(File&&)`: `m_path` is not moved.
#[export_name = "_ZN5realm4util4FileC1EOS1_"]
pub unsafe extern "C" fn file_move_c1(this: *mut u8, f: *mut u8) {
    *fld::<*mut u8>(this, L::File_m_encryption) = core::ptr::null_mut();
    std_string_from_bytes(this.add(L::File_m_path), b"");
    file_move_fields(this, f);
}

#[export_name = "_ZN5realm4util4FileC2EOS1_"]
pub unsafe extern "C" fn file_move_c2(this: *mut u8, f: *mut u8) {
    file_move_c1(this, f)
}

/// `File& operator=(File&&)`: `close()` first; `m_path` is not moved.
#[export_name = "_ZN5realm4util4FileaSEOS1_"]
pub unsafe extern "C" fn file_move_assign(this: *mut u8, f: *mut u8) -> *mut u8 {
    noexcept(|| {
        file_close(this);
        file_move_fields(this, f);
    });
    this
}

/// `delete enc` (inline `~EncryptedFile`): the mappings vector, then the
/// cryptor, then the object.
unsafe fn free_encryption(enc: *mut u8) {
    if enc.is_null() {
        return;
    }
    let begin = *fld::<*mut u8>(enc, L::EncryptedFile_mappings + L::StdVector_start);
    if !begin.is_null() {
        let eos = *fld::<*mut u8>(enc, L::EncryptedFile_mappings + L::StdVector_end_of_storage);
        operator_delete(begin, eos as usize - begin as usize);
    }
    aes_cryptor_d1(enc.add(L::EncryptedFile_cryptor));
    operator_delete(enc, L::EncryptedFile_SIZE);
}

/// `void open_internal(std::string_view path, AccessMode, CreateMode, int
/// flags, bool* success)`.
#[export_name = "_ZN5realm4util4File13open_internalESt17basic_string_viewIcSt11char_traitsIcEENS1_10AccessModeENS1_10CreateModeEiPb"]
pub unsafe extern "C-unwind" fn open_internal(
    this: *mut u8,
    len: usize,
    data: *const u8,
    a: i32,
    c: i32,
    flags: i32,
    success: *mut u8,
) {
    if fd_of(this) != -1 {
        assert_failed(b"Assertion failed: !is_attached()\0", 473);
    }
    let path: &[u8] = if len == 0 { &[] } else { core::slice::from_raw_parts(data, len) };
    let m_path = this.add(L::File_m_path);
    s_assign(m_path, path);

    let mut flags2 = if a == L::File_access_ReadWrite { L::O_RDWR } else { L::O_RDONLY };
    if c == L::File_create_Auto {
        flags2 |= L::O_CREAT;
    } else if c == L::File_create_Must {
        flags2 |= L::O_CREAT | L::O_EXCL;
    }
    if flags & L::File_flag_Trunc != 0 {
        flags2 |= L::O_TRUNC;
    }
    if flags & L::File_flag_Append != 0 {
        flags2 |= L::O_APPEND;
    }
    let fd = open(c_str(m_path).cast(), flags2, 0o644 as core::ffi::c_uint);
    if fd >= 0 {
        *fld::<i32>(this, L::File_m_fd) = fd;
        *fld::<u8>(this, L::File_m_have_lock) = 0;
        if !success.is_null() {
            *success = 1;
        }
        return;
    }
    let err = errno();
    if !success.is_null() && err == L::EEXIST && c == L::File_create_Must {
        *success = 0;
        return;
    }
    if !success.is_null() && err == L::ENOENT && c == L::File_create_Never {
        *success = 0;
        return;
    }
    let mut msg_s = StdStringObj::new();
    format_errno_into(&mut msg_s, c"Failed to open file at path '%2': %1", err, &[printable_str(path)]);
    let msg = msg_s.ptr();
    if err == L::EACCES || err == L::EPERM || err == L::EROFS || err == L::ETXTBSY {
        throw_file_access_error(L::ErrorCodes_PermissionDenied, s_bytes(msg), path, err);
    }
    if err == L::ENOENT {
        if c != L::File_create_Never {
            let mut t = StdStringObj::new();
            format_into(&mut t, c"Failed to open file at path '%1': parent directory does not exist", &[printable_str(path)]);
            crate::serializer::s_move_assign(msg, t.ptr());
            t.destroy();
        }
        throw_file_access_error(L::ErrorCodes_FileNotFound, s_bytes(msg), path, err);
    }
    if err == L::EEXIST {
        throw_exists(s_bytes(msg), path_of(this));
    }
    if err == L::ENOTDIR {
        let mut t = StdStringObj::new();
        format_into(&mut t, c"Failed to open file at path '%1': parent path is not a directory", &[printable_str(path)]);
        crate::serializer::s_move_assign(msg, t.ptr());
        t.destroy();
    }
    throw_file_access_error(L::ErrorCodes_FileOperationFailed, s_bytes(msg), path, err)
}

/// `File::open(path, bool& was_created)` (inline).
unsafe fn open_was_created(this: *mut u8, path: &[u8]) -> bool {
    loop {
        let mut success = 0u8;
        open_internal(this, path.len(), path.as_ptr(), L::File_access_ReadWrite, L::File_create_Must, 0, &mut success);
        if success != 0 {
            return true;
        }
        open_internal(this, path.len(), path.as_ptr(), L::File_access_ReadWrite, L::File_create_Never, 0, &mut success);
        if success != 0 {
            return false;
        }
    }
}

/// `static void _unlock(int fd)`.
unsafe fn unlock_fd(fd: i32) {
    let mut r;
    loop {
        r = flock(fd, L::LOCK_UN);
        if !(r != 0 && errno() == L::EINTR) {
            break;
        }
    }
    if r != 0 {
        throw_system_error(errno(), b"File::unlock() has failed");
    }
}

unsafe fn file_close(this: *mut u8) {
    let enc = core::mem::replace(&mut *fld::<*mut u8>(this, L::File_m_encryption), core::ptr::null_mut());
    free_encryption(enc);
    let fd = fd_of(this);
    if fd == -1 {
        return;
    }
    if *fld::<u8>(this, L::File_m_have_lock) != 0 {
        unlock_fd(fd);
        *fld::<u8>(this, L::File_m_have_lock) = 0;
    }
    if close(fd_of(this)) != 0 {
        assert_failed(b"Assertion failed: r == 0\0", 618);
    }
    *fld::<i32>(this, L::File_m_fd) = -1;
}

/// `void close() noexcept`.
#[export_name = "_ZN5realm4util4File5closeEv"]
pub unsafe extern "C" fn file_close_export(this: *mut u8) {
    noexcept(|| file_close(this))
}

/// `static size_t read_static(FileDesc, SizeType pos, char*, size_t)`.
#[export_name = "_ZN5realm4util4File11read_staticEilPcm"]
pub unsafe extern "C-unwind" fn read_static(fd: i32, mut pos: i64, mut data: *mut u8, mut size: usize) -> usize {
    let data_0 = data;
    while size > 0 {
        let n = size.min(SSIZE_MAX);
        let r = pread(fd, data, n, pos);
        if r == 0 {
            break;
        }
        if r < 0 {
            throw_system_error(errno(), b"read() failed");
        }
        if r as usize > n {
            assert_failed(b"Assertion failed: size_t(r) <= n\0", 660);
        }
        size -= r as usize;
        data = data.add(r as usize);
        pos = pos.wrapping_add(r as i64);
    }
    data as usize - data_0 as usize
}

/// A `File::Map<char>` of `size` bytes at `pos`, unmapped when dropped.
struct MapGuard([u64; L::MapBase_SIZE / 8]);
impl MapGuard {
    unsafe fn new(f: *const u8, pos: i64, a: i32, size: usize) -> Self {
        let mut m = MapGuard([0; L::MapBase_SIZE / 8]);
        let p = m.ptr();
        mapbase_init(p);
        mapbase_map(p, f, a, size, pos, core::ptr::null_mut());
        m
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for MapGuard {
    fn drop(&mut self) {
        unsafe { mapbase_d1(self.ptr()) }
    }
}

/// `size_t read(SizeType pos, char* data, size_t size)`.
#[export_name = "_ZN5realm4util4File4readElPcm"]
pub unsafe extern "C-unwind" fn file_read(this: *mut u8, pos: i64, data: *mut u8, size: usize) -> usize {
    assert_attached(this, 677);
    if !encryption_of(this).is_null() {
        let mut m = MapGuard::new(this, pos, L::File_access_ReadOnly, size);
        let mp = m.ptr();
        let addr = *fld::<*mut u8>(mp, L::MapBase_m_addr);
        let mapping = *fld::<*mut u8>(mp, L::MapBase_m_encrypted_mapping);
        if !mapping.is_null() {
            let writeable = *fld::<i32>(mp, L::MapBase_m_access_mode) == L::File_access_ReadWrite;
            do_encryption_read_barrier(addr, size, mapping, writeable as i32);
        }
        core::ptr::copy_nonoverlapping(*fld::<*const u8>(mp, L::MapBase_m_addr), data, size);
        return size;
    }
    read_static(fd_of(this), pos, data, size)
}

/// `static void write_static(FileDesc, SizeType pos, const char*, size_t)`.
#[export_name = "_ZN5realm4util4File12write_staticEilPKcm"]
pub unsafe extern "C-unwind" fn write_static(fd: i32, mut pos: i64, mut data: *const u8, mut size: usize) {
    while size > 0 {
        let n = size.min(SSIZE_MAX);
        let r = pwrite(fd, data, n, pos);
        if r < 0 {
            let err = errno();
            errno_msg!(msg, c"write() failed: %1", err, &[]);
            if err == L::ENOSPC || err == L::EDQUOT {
                throw_out_of_disk_space(&msg);
            }
            throw_system_error(err, &msg);
        }
        if r == 0 {
            assert_failed(b"Assertion failed: r != 0\0", 723);
        }
        if r as usize > n {
            assert_failed(b"Assertion failed: size_t(r) <= n\0", 724);
        }
        size -= r as usize;
        data = data.add(r as usize);
        pos = pos.wrapping_add(r as i64);
    }
}

/// `void write(SizeType pos, const char* data, size_t size)`.
#[export_name = "_ZN5realm4util4File5writeElPKcm"]
pub unsafe extern "C-unwind" fn file_write(this: *mut u8, pos: i64, data: *const u8, size: usize) {
    assert_attached(this, 746);
    if !encryption_of(this).is_null() {
        let mut m = MapGuard::new(this, pos, L::File_access_ReadWrite, size);
        let mp = m.ptr();
        let mapping = *fld::<*mut u8>(mp, L::MapBase_m_encrypted_mapping);
        if !mapping.is_null() {
            let writeable = *fld::<i32>(mp, L::MapBase_m_access_mode) == L::File_access_ReadWrite;
            do_encryption_read_barrier(*fld::<*const u8>(mp, L::MapBase_m_addr), size, mapping, writeable as i32);
        }
        core::ptr::copy_nonoverlapping(data, *fld::<*mut u8>(mp, L::MapBase_m_addr), size);
        let mapping = *fld::<*mut u8>(mp, L::MapBase_m_encrypted_mapping);
        if !mapping.is_null() {
            do_encryption_write_barrier(*fld::<*const u8>(mp, L::MapBase_m_addr), size, mapping);
        }
        return;
    }
    write_static(fd_of(this), pos, data, size)
}

/// `SizeType get_file_pos()`.
#[export_name = "_ZN5realm4util4File12get_file_posEv"]
pub unsafe extern "C-unwind" fn get_file_pos(this: *mut u8) -> i64 {
    let pos = lseek(fd_of(this), 0, SEEK_CUR);
    if pos < 0 {
        throw_system_error(errno(), b"lseek() failed");
    }
    pos
}

/// `static SizeType get_size_static(const std::string& path)`: opens it
/// read-only (`File f(path)`).
#[export_name = "_ZN5realm4util4File15get_size_staticERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn get_size_static_path(path: *const u8) -> i64 {
    let mut f = FileObj::new();
    file_sv_c1(f.ptr(), s_len(path), s_ptr(path), MODE_READ);
    f.constructed(file_destroy_obj);
    let r = get_size(f.ptr());
    f.destroy();
    r
}

/// `static SizeType get_size_static(FileDesc)`.
#[export_name = "_ZN5realm4util4File15get_size_staticEi"]
pub unsafe extern "C-unwind" fn get_size_static_fd(fd: i32) -> i64 {
    let mut st = [0u64; L::StructStat_SIZE / 8];
    if fstat(fd, st.as_mut_ptr().cast()) == 0 {
        return *fld::<i64>(st.as_ptr().cast(), L::StructStat_st_size);
    }
    throw_system_error(errno(), b"fstat() failed")
}

/// `SizeType get_size() const`.
#[export_name = "_ZNK5realm4util4File8get_sizeEv"]
pub unsafe extern "C-unwind" fn get_size(this: *const u8) -> i64 {
    assert_attached(this, 816);
    let size = get_size_static_fd(fd_of(this));
    if !encryption_of(this).is_null() {
        return encrypted_size_to_data_size(size);
    }
    size
}

/// `void resize(SizeType size)`.
#[export_name = "_ZN5realm4util4File6resizeEl"]
pub unsafe extern "C-unwind" fn resize(this: *mut u8, mut size: i64) {
    assert_attached(this, 828);
    if !encryption_of(this).is_null() {
        size = data_size_to_encrypted_size(size);
    }
    if ftruncate(fd_of(this), size) != 0 {
        let err = errno();
        errno_msg!(msg, c"ftruncate() failed: %1", err, &[]);
        if err == L::ENOSPC || err == L::EDQUOT {
            throw_out_of_disk_space(&msg);
        }
        throw_system_error(err, &msg);
    }
}

/// `void prealloc(SizeType size)`.
#[export_name = "_ZN5realm4util4File8preallocEl"]
pub unsafe extern "C-unwind" fn prealloc(this: *mut u8, size: i64) {
    assert_attached(this, 866);
    if size <= get_size(this) {
        return;
    }
    let mut new_size = size;
    if !encryption_of(this).is_null() {
        new_size = data_size_to_encrypted_size(size);
    }
    if !prealloc_if_supported(this, 0, new_size) {
        // manually_consume_space()
        const CHUNK_SIZE: i64 = 4096;
        let fd = fd_of(this);
        let mut write_pos = get_size_static_fd(fd);
        let mut num_bytes = new_size.wrapping_sub(write_pos);
        let mut zeros = StdStringObj::new();
        let z = zeros.ptr();
        let p = operator_new(CHUNK_SIZE as usize + 1);
        memset(p, 0, CHUNK_SIZE as usize);
        *p.add(CHUNK_SIZE as usize) = 0;
        *fld::<*mut u8>(z, L::StdString_ptr) = p;
        *fld::<usize>(z, L::StdString_heap_capacity) = CHUNK_SIZE as usize;
        *fld::<usize>(z, L::StdString_len) = CHUNK_SIZE as usize;
        zeros.constructed(std_string_dispose);
        while num_bytes > 0 {
            let t = num_bytes.min(CHUNK_SIZE) as u16;
            write_static(fd, write_pos, p, t as usize);
            num_bytes -= t as i64;
            write_pos += t as i64;
        }
        zeros.destroy();
    }
}

/// `bool prealloc_if_supported(SizeType offset, SizeType size)`.
#[export_name = "_ZN5realm4util4File21prealloc_if_supportedEll"]
pub unsafe extern "C-unwind" fn prealloc_if_supported(this: *mut u8, offset: i64, size: i64) -> bool {
    assert_attached(this, 965);
    if size == 0 {
        return true;
    }
    let mut status;
    loop {
        status = posix_fallocate(fd_of(this), offset, size);
        if status != L::EINTR {
            break;
        }
    }
    if status == 0 {
        return true;
    }
    if status == L::EINVAL || status == L::EPERM || status == L::EOPNOTSUPP {
        return false;
    }
    errno_msg!(msg, c"posix_fallocate() failed: %1", status, &[]);
    if status == L::ENOSPC || status == L::EDQUOT {
        throw_out_of_disk_space(&msg);
    }
    throw_system_error(status, &msg)
}

/// `static bool is_prealloc_supported()`.
#[export_name = "_ZN5realm4util4File21is_prealloc_supportedEv"]
pub extern "C" fn is_prealloc_supported() -> bool {
    true
}

/// `void seek(SizeType position)`.
#[export_name = "_ZN5realm4util4File4seekEl"]
pub unsafe extern "C-unwind" fn seek(this: *mut u8, position: i64) {
    assert_attached(this, 1029);
    seek_static(fd_of(this), position)
}

/// `static void seek_static(FileDesc, SizeType position)`.
#[export_name = "_ZN5realm4util4File11seek_staticEil"]
pub unsafe extern "C-unwind" fn seek_static(fd: i32, position: i64) {
    if lseek(fd, position, SEEK_SET) >= 0 {
        return;
    }
    throw_system_error(errno(), b"lseek() failed")
}

/// `void sync()`.
#[export_name = "_ZN5realm4util4File4syncEv"]
pub unsafe extern "C-unwind" fn file_sync(this: *mut u8) {
    assert_attached(this, 1063);
    if fsync(fd_of(this)) == 0 {
        return;
    }
    throw_system_error(errno(), b"fsync() failed")
}

/// `void barrier()`: `sync()` off Apple platforms.
#[export_name = "_ZN5realm4util4File7barrierEv"]
pub unsafe extern "C-unwind" fn barrier(this: *mut u8) {
    file_sync(this)
}

/// `bool rw_lock(bool exclusive, bool non_blocking)`.
#[export_name = "_ZN5realm4util4File7rw_lockEbb"]
pub unsafe extern "C-unwind" fn rw_lock(this: *mut u8, exclusive: i32, non_blocking: i32) -> bool {
    lock(this, exclusive, non_blocking)
}

/// `bool lock(bool exclusive, bool non_blocking)`.
#[export_name = "_ZN5realm4util4File4lockEbb"]
pub unsafe extern "C-unwind" fn lock(this: *mut u8, exclusive: i32, non_blocking: i32) -> bool {
    assert_attached(this, 1216);
    if *fld::<u8>(this, L::File_m_have_lock) != 0 {
        assert_failed(b"Assertion failed: !m_have_lock\0", 1217);
    }
    let mut operation = if exclusive as u8 != 0 { L::LOCK_EX } else { L::LOCK_SH };
    if non_blocking as u8 != 0 {
        operation |= L::LOCK_NB;
    }
    loop {
        if flock(fd_of(this), operation) == 0 {
            *fld::<u8>(this, L::File_m_have_lock) = 1;
            return true;
        }
        if errno() != L::EINTR {
            break;
        }
    }
    let err = errno();
    if err == L::EWOULDBLOCK {
        return false;
    }
    throw_system_error(err, b"flock() failed")
}

unsafe fn file_unlock(this: *mut u8) {
    if *fld::<u8>(this, L::File_m_have_lock) == 0 {
        return;
    }
    unlock_fd(fd_of(this));
    *fld::<u8>(this, L::File_m_have_lock) = 0;
}

/// `void unlock() noexcept`.
#[export_name = "_ZN5realm4util4File6unlockEv"]
pub unsafe extern "C" fn unlock(this: *mut u8) {
    noexcept(|| file_unlock(this))
}

/// `void rw_unlock() noexcept`: `unlock()`.
#[export_name = "_ZN5realm4util4File9rw_unlockEv"]
pub unsafe extern "C" fn rw_unlock(this: *mut u8) {
    noexcept(|| file_unlock(this))
}

/// `static bool exists(const std::string& path)`.
#[export_name = "_ZN5realm4util4File6existsERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn file_exists(path: *const u8) -> bool {
    if access(c_str(path), L::F_OK) == 0 {
        return true;
    }
    let err = errno();
    if err == L::EACCES || err == L::ENOENT || err == L::ENOTDIR {
        return false;
    }
    throw_system_error(err, b"access() failed")
}

/// `static bool is_dir(const std::string& path)`.
#[export_name = "_ZN5realm4util4File6is_dirERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn file_is_dir(path: *const u8) -> bool {
    let mut st = [0u64; L::StructStat_SIZE / 8];
    if stat(c_str(path), st.as_mut_ptr().cast()) == 0 {
        let mode = *fld::<u32>(st.as_ptr().cast(), L::StructStat_st_mode);
        return mode & L::S_IFMT == L::S_IFDIR;
    }
    let err = errno();
    if err == L::EACCES || err == L::ENOENT || err == L::ENOTDIR {
        return false;
    }
    throw_system_error(err, b"stat() failed")
}

/// `static void remove(const std::string& path)`.
#[export_name = "_ZN5realm4util4File6removeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn file_remove(path: *const u8) {
    if file_try_remove(path) {
        return;
    }
    let p = s_bytes(path);
    errno_msg!(msg, c"Failed to delete file at '%2': %1", L::ENOENT, &[printable_str(p)]);
    throw_file_access_error(L::ErrorCodes_FileNotFound, &msg, p, L::ENOENT)
}

/// `static bool try_remove(const std::string& path)`.
#[export_name = "_ZN5realm4util4File10try_removeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn file_try_remove(path: *const u8) -> bool {
    if unlink(c_str(path)) == 0 {
        return true;
    }
    let err = errno();
    if err == L::ENOENT {
        return false;
    }
    let p = s_bytes(path);
    errno_msg!(msg, c"Failed to delete file at '%2': %1", err, &[printable_str(p)]);
    let code = if [L::EACCES, L::EROFS, L::ETXTBSY, L::EBUSY, L::EPERM].contains(&err) {
        L::ErrorCodes_PermissionDenied
    } else {
        L::ErrorCodes_FileOperationFailed
    };
    throw_file_access_error(code, &msg, p, err)
}

/// `static void move(const std::string& old_path, const std::string& new_path)`.
#[export_name = "_ZN5realm4util4File4moveERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES9_"]
pub unsafe extern "C-unwind" fn file_move(old_path: *const u8, new_path: *const u8) {
    if rename(c_str(old_path), c_str(new_path)) == 0 {
        return;
    }
    let err = errno();
    let op = s_bytes(old_path);
    errno_msg!(msg, 
        c"Failed to rename file from '%2' to '%3': %1",
        err,
        &[printable_str(op), printable_str(s_bytes(new_path))],
    );
    let code = if [L::EACCES, L::EROFS, L::ETXTBSY, L::EBUSY, L::EPERM, L::EEXIST, L::ENOTEMPTY].contains(&err) {
        L::ErrorCodes_PermissionDenied
    } else if err == L::ENOENT {
        L::ErrorCodes_FileNotFound
    } else {
        L::ErrorCodes_FileOperationFailed
    };
    throw_file_access_error(code, &msg, op, err)
}

/// A `File` held by Rust code.
type FileObj = crate::cxx::CxxObj<{ (L::File_m_path + L::StdString_SIZE) / 8 }>;

unsafe fn file_destroy_obj(p: *mut u8) {
    file_d1(p)
}

/// `std::unique_ptr<char[]>`: `delete[]` when dropped.
struct ArrayGuard(*mut u8);
impl Drop for ArrayGuard {
    fn drop(&mut self) {
        unsafe { operator_delete_array(self.0) }
    }
}

/// `static bool copy(const std::string& origin, const std::string& target,
/// bool overwrite_existing)`.
#[export_name = "_ZN5realm4util4File4copyERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES9_b"]
pub unsafe extern "C-unwind" fn file_copy(origin_path: *const u8, target_path: *const u8, overwrite_existing: i32) -> bool {
    let mut origin = FileObj::new();
    file_sv_c1(origin.ptr(), s_len(origin_path), s_ptr(origin_path), MODE_READ);
    origin.constructed(file_destroy_obj);
    let mut target = FileObj::new();
    file_init(target.ptr());
    target.constructed(file_destroy_obj);
    let did_create = open_was_created(target.ptr(), s_bytes(target_path));
    if !did_create && overwrite_existing as u8 == 0 {
        target.destroy();
        origin.destroy();
        return false;
    }
    const BUFFER_SIZE: usize = 4096;
    let mut pos: i64 = 0;
    let buffer = operator_new_array(BUFFER_SIZE);
    memset(buffer, 0, BUFFER_SIZE);
    let buffer_guard = ArrayGuard(buffer);
    loop {
        let n = file_read(origin.ptr(), pos, buffer, BUFFER_SIZE);
        file_write(target.ptr(), pos, buffer, n);
        pos = pos.wrapping_add(n as i64);
        if n < BUFFER_SIZE {
            break;
        }
    }
    drop(buffer_guard);
    target.destroy();
    origin.destroy();
    true
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UniqueID {
    device: u64,
    inode: u64,
}

/// `static bool is_same_file_static(FileDesc f1, FileDesc f2, const
/// std::string& path1, const std::string& path2)`: the second id first.
#[export_name = "_ZN5realm4util4File19is_same_file_staticEiiRKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES9_"]
pub unsafe extern "C-unwind" fn is_same_file_static(f1: i32, f2: i32, path1: *const u8, path2: *const u8) -> bool {
    let b = get_unique_id_fd(f2, path2);
    let a = get_unique_id_fd(f1, path1);
    a.device == b.device && a.inode == b.inode
}

/// `bool is_same_file(const File& f) const`.
#[export_name = "_ZNK5realm4util4File12is_same_fileERKS1_"]
pub unsafe extern "C-unwind" fn is_same_file(this: *const u8, f: *const u8) -> bool {
    assert_attached(this, 1489);
    if fd_of(f) == -1 {
        assert_failed(b"Assertion failed: f.is_attached()\0", 1490);
    }
    is_same_file_static(fd_of(this), fd_of(f), this.add(L::File_m_path), f.add(L::File_m_path))
}

/// `static FileDesc dup_file_desc(FileDesc fd)`.
#[export_name = "_ZN5realm4util4File13dup_file_descEi"]
pub unsafe extern "C-unwind" fn dup_file_desc(fd: i32) -> i32 {
    let d = dup(fd);
    if d == -1 {
        throw_std_system_error(errno(), b"dup() failed");
    }
    d
}

/// `FileDesc get_descriptor() const`.
#[export_name = "_ZNK5realm4util4File14get_descriptorEv"]
pub unsafe extern "C" fn get_descriptor(this: *const u8) -> i32 {
    fd_of(this)
}

/// `static std::optional<UniqueID> get_unique_id(const std::string& path)`.
#[export_name = "_ZN5realm4util4File13get_unique_idERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn get_unique_id_path(ret: *mut u8, path: *const u8) -> *mut u8 {
    let mut st = [0u64; L::StructStat_SIZE / 8];
    let sp: *const u8 = st.as_ptr().cast();
    if stat(c_str(path), st.as_mut_ptr().cast()) == 0 {
        if *fld::<i64>(sp, L::StructStat_st_size) == 0 {
            *ret.add(L::OptionalUniqueID_engaged) = 0;
            return ret;
        }
        *fld::<u64>(ret, 0) = *fld::<u64>(sp, L::StructStat_st_dev);
        *fld::<u64>(ret, 8) = *fld::<u64>(sp, L::StructStat_st_ino);
        *ret.add(L::OptionalUniqueID_engaged) = 1;
        return ret;
    }
    let err = errno();
    if err == L::ENOENT {
        *ret.add(L::OptionalUniqueID_engaged) = 0;
        return ret;
    }
    let p = s_bytes(path);
    throw_system_error_built(err, |m| format_errno_into(m, c"fstat() failed: %1 for '%2'", err, &[printable_str(p)]))
}

/// `static UniqueID get_unique_id(FileDesc, const std::string& debug_path)`.
#[export_name = "_ZN5realm4util4File13get_unique_idEiRKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn get_unique_id_fd(file: i32, debug_path: *const u8) -> UniqueID {
    let mut st = [0u64; L::StructStat_SIZE / 8];
    let sp: *const u8 = st.as_ptr().cast();
    if fstat(file, st.as_mut_ptr().cast()) == 0 {
        if *fld::<i64>(sp, L::StructStat_st_size) == 0 {
            let p = s_bytes(debug_path);
            let pe = PendingException::new(L::FileAccessError_SIZE);
            let msg = format(
                c"Attempt to get unique id on an empty file. This could be due to an external process modifying Realm files. '%1'",
                &[printable_str(p)],
            );
            file_access_error_c1(pe.ptr(), L::ErrorCodes_FileOperationFailed, msg.len(), msg.as_ptr(), p.len(), p.as_ptr(), 0);
            drop(msg);
            pe.throw(crate::exceptions::FileAccessError::TI.as_ptr().cast(), d_file_access_error);
        }
        return UniqueID {
            device: *fld::<u64>(sp, L::StructStat_st_dev),
            inode: *fld::<u64>(sp, L::StructStat_st_ino),
        };
    }
    let err = errno();
    let what = format(c"fstat() failed for '%1'", &[printable_str(s_bytes(debug_path))]);
    throw_std_system_error(err, &what)
}

/// `std::string get_path() const`: a copy.
#[export_name = "_ZNK5realm4util4File8get_pathB5cxx11Ev"]
pub unsafe extern "C-unwind" fn get_path(ret: *mut u8, this: *const u8) -> *mut u8 {
    std_string_from_bytes(ret, path_of(this));
    ret
}

/// `static std::string resolve(const std::string& path, const std::string&
/// base_dir)`.
#[export_name = "_ZN5realm4util4File7resolveERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES9_"]
pub unsafe extern "C-unwind" fn resolve(ret: *mut u8, path: *const u8, base_dir: *const u8) -> *mut u8 {
    let mut path_2 = StdStringObj::new();
    let p2 = path_2.ptr();
    std_string_from_bytes(p2, s_bytes(path));
    path_2.constructed(std_string_dispose);
    let mut base_dir_2 = StdStringObj::new();
    let b2 = base_dir_2.ptr();
    std_string_from_bytes(b2, s_bytes(base_dir));
    base_dir_2.constructed(std_string_dispose);
    let is_absolute = s_len(p2) != 0 && *s_ptr(p2) == b'/';
    if is_absolute {
        // `return path_2;`: moved into the result.
        crate::serializer::s_move_construct(ret, p2);
        base_dir_2.destroy();
        path_2.destroy();
        return ret;
    }
    if s_len(p2) == 0 {
        s_assign(p2, b".");
    }
    let bl = s_len(b2);
    if bl != 0 && *s_ptr(b2).add(bl - 1) != b'/' {
        string_push_back(b2, b'/');
    }
    // `base_dir_2 + path_2` (GCC 13 `__str_concat`): reserve the sum, then
    // append both.
    std_string_from_bytes(ret, b"");
    let mut result = ReturnedString(ret);
    crate::serializer::string_reserve(ret, s_len(b2) + s_len(p2));
    s_append(ret, s_bytes(b2));
    s_append(ret, s_bytes(p2));
    result.0 = core::ptr::null_mut();
    base_dir_2.destroy();
    path_2.destroy();
    ret
}

/// `static std::string parent_dir(const std::string& path)`.
#[export_name = "_ZN5realm4util4File10parent_dirERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn parent_dir(ret: *mut u8, path: *const u8) -> *mut u8 {
    let s = s_bytes(path);
    let is_sep = |c: u8| c == b'/' || c == b'\\';
    // Reverse iteration: `it` counts the characters consumed from the end.
    let mut it = 0usize;
    while it < s.len() && !is_sep(s[s.len() - 1 - it]) {
        it += 1;
    }
    while it < s.len() && is_sep(s[s.len() - 1 - it]) {
        it += 1;
    }
    std_string_from_bytes(ret, &s[..s.len() - it]);
    ret
}

/// `bool for_each_helper(const std::string& path, const std::string& dir,
/// ForEachHandler& handler)`.
unsafe fn for_each_helper(path: *const u8, dir: *const u8, handler: *mut u8) -> bool {
    let mut ds = DirScannerObj::new();
    dir_scanner_c1(ds.ptr(), path, 0);
    ds.constructed(dir_scanner_destroy);
    let mut name = StdStringObj::new();
    std_string_from_bytes(name.ptr(), b"");
    name.constructed(std_string_dispose);
    while dir_scanner_next(ds.ptr(), name.ptr()) {
        let mut subpath = StdStringObj::new();
        resolve(subpath.ptr(), name.ptr(), path);
        subpath.constructed(std_string_dispose);
        let go_on = if file_is_dir(subpath.ptr()) {
            let mut subdir = StdStringObj::new();
            resolve(subdir.ptr(), name.ptr(), dir);
            subdir.constructed(std_string_dispose);
            let r = for_each_helper(subpath.ptr(), subdir.ptr(), handler);
            subdir.destroy();
            r
        } else {
            let obj = *fld::<*mut u8>(handler, L::FunctionRef_m_obj);
            let cb: unsafe extern "C-unwind" fn(*mut u8, *const u8, *const u8) -> bool =
                core::mem::transmute(*fld::<*const u8>(handler, L::FunctionRef_m_callback));
            cb(obj, name.ptr(), dir)
        };
        if !go_on {
            subpath.destroy();
            name.destroy();
            ds.destroy();
            return false;
        }
        subpath.destroy();
    }
    name.destroy();
    ds.destroy();
    true
}

/// `static bool for_each(const std::string& dir_path, ForEachHandler)`: the
/// `FunctionRef` (object pointer, callback) arrives in two registers.
#[export_name = "_ZN5realm4util4File8for_eachERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEENS0_11FunctionRefIFbS9_S9_EEE"]
pub unsafe extern "C-unwind" fn for_each(dir_path: *const u8, obj: *mut u8, callback: *const u8) -> bool {
    let mut handler = [obj as usize, callback as usize];
    const _: () = assert!(L::FunctionRef_m_obj == 0 && L::FunctionRef_m_callback == 8);
    let mut dir = StdStringObj::new();
    std_string_from_bytes(dir.ptr(), b"");
    dir.constructed(std_string_dispose);
    let r = for_each_helper(dir_path, dir.ptr(), handler.as_mut_ptr().cast());
    dir.destroy();
    r
}

/// Frees the fresh `EncryptedFile` storage if its constructor throws.
struct NewGuard(*mut u8);
impl Drop for NewGuard {
    fn drop(&mut self) {
        unsafe { operator_delete(self.0, L::EncryptedFile_SIZE) }
    }
}

/// `void set_encryption_key(const char* key)`.
#[export_name = "_ZN5realm4util4File18set_encryption_keyEPKc"]
pub unsafe extern "C-unwind" fn set_encryption_key(this: *mut u8, key: *const u8) {
    if !key.is_null() {
        let p = operator_new(L::EncryptedFile_SIZE);
        let g = NewGuard(p);
        encrypted_file_c1(p, key, fd_of(this));
        core::mem::forget(g);
        let old = core::mem::replace(&mut *fld::<*mut u8>(this, L::File_m_encryption), p);
        free_encryption(old);
    } else {
        let old = core::mem::replace(&mut *fld::<*mut u8>(this, L::File_m_encryption), core::ptr::null_mut());
        free_encryption(old);
    }
}

/// `EncryptedFile* get_encryption() const noexcept`.
#[export_name = "_ZNK5realm4util4File14get_encryptionEv"]
pub unsafe extern "C" fn get_encryption(this: *const u8) -> *mut u8 {
    encryption_of(this)
}

/// `static std::time_t last_write_time(const std::string& path)`.
#[export_name = "_ZN5realm4util4File15last_write_timeERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn last_write_time(path: *const u8) -> i64 {
    let mut st = [0u64; L::StructStat_SIZE / 8];
    if stat(c_str(path), st.as_mut_ptr().cast()) != 0 {
        throw_system_error(errno(), b"stat() failed");
    }
    *fld::<i64>(st.as_ptr().cast(), L::StructStat_st_mtime)
}

/// `static SizeType get_free_space(const std::string& path)`.
#[export_name = "_ZN5realm4util4File14get_free_spaceERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn get_free_space(path: *const u8) -> i64 {
    let mut st = [0u64; L::StructStatvfs_SIZE / 8];
    if statvfs(c_str(path), st.as_mut_ptr().cast()) != 0 {
        throw_system_error(errno(), b"statvfs() failed");
    }
    let sp: *const u8 = st.as_ptr().cast();
    (*fld::<u64>(sp, L::StructStatvfs_f_bavail)).wrapping_mul(*fld::<u64>(sp, L::StructStatvfs_f_bsize)) as i64
}

// --- File::MapBase -------------------------------------------------------------

unsafe fn mapbase_init(this: *mut u8) {
    *fld::<*mut u8>(this, L::MapBase_m_addr) = core::ptr::null_mut();
    *fld::<usize>(this, L::MapBase_m_size) = 0;
    *fld::<usize>(this, L::MapBase_m_reservation_size) = 0;
    *fld::<u64>(this, L::MapBase_m_offset) = 0;
    *fld::<i32>(this, L::MapBase_m_fd) = -1;
    *fld::<i32>(this, L::MapBase_m_access_mode) = L::File_access_ReadOnly;
    *fld::<*mut u8>(this, L::MapBase_m_encrypted_mapping) = core::ptr::null_mut();
}

/// `std::unique_ptr<EncryptedFileMapping>::reset(p)`.
unsafe fn reset_mapping(slot: *mut *mut u8, p: *mut u8) {
    let old = *slot;
    *slot = p;
    if !old.is_null() {
        encrypted_file_mapping_d1(old);
        operator_delete(old, L::EncryptedFileMapping_SIZE);
    }
}

#[export_name = "_ZN5realm4util4File7MapBaseC1Ev"]
pub unsafe extern "C" fn mapbase_c1(this: *mut u8) {
    mapbase_init(this)
}

#[export_name = "_ZN5realm4util4File7MapBaseC2Ev"]
pub unsafe extern "C" fn mapbase_c2(this: *mut u8) {
    mapbase_init(this)
}

unsafe fn mapbase_unmap(this: *mut u8) {
    let addr = *fld::<*mut u8>(this, L::MapBase_m_addr);
    if addr.is_null() {
        return;
    }
    reset_mapping(fld(this, L::MapBase_m_encrypted_mapping), core::ptr::null_mut());
    munmap_export(addr, *fld::<usize>(this, L::MapBase_m_reservation_size));
    *fld::<*mut u8>(this, L::MapBase_m_addr) = core::ptr::null_mut();
    *fld::<usize>(this, L::MapBase_m_size) = 0;
    *fld::<usize>(this, L::MapBase_m_reservation_size) = 0;
}

unsafe fn mapbase_destroy(this: *mut u8) {
    mapbase_unmap(this);
    reset_mapping(fld(this, L::MapBase_m_encrypted_mapping), core::ptr::null_mut());
}

/// `~MapBase() noexcept`.
#[export_name = "_ZN5realm4util4File7MapBaseD1Ev"]
pub unsafe extern "C" fn mapbase_d1(this: *mut u8) {
    noexcept(|| mapbase_destroy(this))
}

#[export_name = "_ZN5realm4util4File7MapBaseD2Ev"]
pub unsafe extern "C" fn mapbase_d2(this: *mut u8) {
    noexcept(|| mapbase_destroy(this))
}

unsafe fn mapbase_move_assign(this: *mut u8, other: *mut u8) {
    if !(*fld::<*mut u8>(this, L::MapBase_m_addr)).is_null() {
        mapbase_unmap(this);
    }
    *fld::<*mut u8>(this, L::MapBase_m_addr) =
        core::mem::replace(&mut *fld::<*mut u8>(other, L::MapBase_m_addr), core::ptr::null_mut());
    *fld::<usize>(this, L::MapBase_m_size) = core::mem::replace(&mut *fld::<usize>(other, L::MapBase_m_size), 0);
    *fld::<i32>(this, L::MapBase_m_access_mode) = *fld::<i32>(other, L::MapBase_m_access_mode);
    *fld::<usize>(this, L::MapBase_m_reservation_size) =
        core::mem::replace(&mut *fld::<usize>(other, L::MapBase_m_reservation_size), 0);
    *fld::<u64>(this, L::MapBase_m_offset) = core::mem::replace(&mut *fld::<u64>(other, L::MapBase_m_offset), 0);
    *fld::<i32>(this, L::MapBase_m_fd) = core::mem::replace(&mut *fld::<i32>(other, L::MapBase_m_fd), -1);
    let m = core::mem::replace(&mut *fld::<*mut u8>(other, L::MapBase_m_encrypted_mapping), core::ptr::null_mut());
    reset_mapping(fld(this, L::MapBase_m_encrypted_mapping), m);
}

/// `MapBase(MapBase&&) noexcept`: default members, then `*this = std::move(other)`.
#[export_name = "_ZN5realm4util4File7MapBaseC1EOS2_"]
pub unsafe extern "C" fn mapbase_move_c1(this: *mut u8, other: *mut u8) {
    mapbase_init(this);
    noexcept(|| mapbase_move_assign(this, other))
}

#[export_name = "_ZN5realm4util4File7MapBaseC2EOS2_"]
pub unsafe extern "C" fn mapbase_move_c2(this: *mut u8, other: *mut u8) {
    mapbase_move_c1(this, other)
}

/// `MapBase& operator=(MapBase&&) noexcept`.
#[export_name = "_ZN5realm4util4File7MapBaseaSEOS2_"]
pub unsafe extern "C" fn mapbase_move_assign_export(this: *mut u8, other: *mut u8) -> *mut u8 {
    noexcept(|| mapbase_move_assign(this, other));
    this
}

/// `FileAttributes{fd, access, encryption}`.
#[repr(C)]
struct FileAttributes {
    fd: i32,
    access: i32,
    encryption: *mut u8,
}
const _: () = assert!(
    core::mem::size_of::<FileAttributes>() == L::FileAttributes_SIZE
        && L::FileAttributes_fd == 0
        && L::FileAttributes_access == 4
        && L::FileAttributes_encryption == 8
);

/// `void map(const File&, AccessMode, size_t size, SizeType offset, WriteObserver*)`.
#[export_name = "_ZN5realm4util4File7MapBase3mapERKS1_NS1_10AccessModeEmlPNS0_13WriteObserverE"]
pub unsafe extern "C-unwind" fn mapbase_map(this: *mut u8, f: *const u8, a: i32, size: usize, offset: i64, observer: *mut u8) {
    let attrs = FileAttributes { fd: fd_of(f), access: a, encryption: encryption_of(f) };
    let mapping_slot = fld::<*mut u8>(this, L::MapBase_m_encrypted_mapping);
    let addr = mmap_export((&raw const attrs).cast(), size, offset as u64, mapping_slot);
    *fld::<*mut u8>(this, L::MapBase_m_addr) = addr;
    if !observer.is_null() && !(*mapping_slot).is_null() {
        *fld::<*mut u8>(*mapping_slot, L::EncryptedFileMapping_m_observer) = observer;
    }
    *fld::<usize>(this, L::MapBase_m_size) = size;
    *fld::<usize>(this, L::MapBase_m_reservation_size) = size;
    *fld::<i32>(this, L::MapBase_m_fd) = fd_of(f);
    *fld::<i64>(this, L::MapBase_m_offset) = offset;
    *fld::<i32>(this, L::MapBase_m_access_mode) = a;
}

/// `void unmap() noexcept`.
#[export_name = "_ZN5realm4util4File7MapBase5unmapEv"]
pub unsafe extern "C" fn mapbase_unmap_export(this: *mut u8) {
    noexcept(|| mapbase_unmap(this))
}

/// `bool try_reserve(const File&, AccessMode, size_t size, SizeType offset, WriteObserver*)`.
#[export_name = "_ZN5realm4util4File7MapBase11try_reserveERKS1_NS1_10AccessModeEmlPNS0_13WriteObserverE"]
pub unsafe extern "C-unwind" fn mapbase_try_reserve(
    this: *mut u8,
    file: *const u8,
    a: i32,
    size: usize,
    offset: i64,
    observer: *mut u8,
) -> bool {
    let addr = mmap(core::ptr::null_mut(), size, PROT_NONE, L::MAP_PRIVATE | L::MAP_ANON, -1, 0);
    if addr == MAP_FAILED {
        return false;
    }
    *fld::<*mut u8>(this, L::MapBase_m_addr) = addr;
    *fld::<i32>(this, L::MapBase_m_access_mode) = a;
    *fld::<usize>(this, L::MapBase_m_reservation_size) = size;
    *fld::<i32>(this, L::MapBase_m_fd) = fd_of(file);
    *fld::<i64>(this, L::MapBase_m_offset) = offset;
    let enc = encryption_of(file);
    if !enc.is_null() {
        let attrs = FileAttributes { fd: *fld::<i32>(this, L::MapBase_m_fd), access: a, encryption: enc };
        let mut fresh: *mut u8 = core::ptr::null_mut();
        reserve_mapping(&mut fresh, addr, (&raw const attrs).cast(), offset as u64);
        let slot = fld::<*mut u8>(this, L::MapBase_m_encrypted_mapping);
        reset_mapping(slot, fresh);
        if !observer.is_null() {
            *fld::<*mut u8>(*slot, L::EncryptedFileMapping_m_observer) = observer;
        }
    }
    true
}

unsafe fn mapbase_try_extend_to(this: *mut u8, size: usize) -> bool {
    if size > *fld::<usize>(this, L::MapBase_m_reservation_size) {
        return false;
    }
    let m_size = *fld::<usize>(this, L::MapBase_m_size);
    let m_offset = *fld::<u64>(this, L::MapBase_m_offset);
    let start = (*fld::<*mut u8>(this, L::MapBase_m_addr)).wrapping_add(m_size);
    let extension_size = size.wrapping_sub(m_size);
    let start_offset = (m_offset as usize).wrapping_add(m_size);
    let mapping = *fld::<*mut u8>(this, L::MapBase_m_encrypted_mapping);
    if !mapping.is_null() {
        let got = mmap(
            start,
            extension_size,
            L::PROT_READ | L::PROT_WRITE,
            L::MAP_ANON | L::MAP_PRIVATE | L::MAP_FIXED,
            -1,
            0,
        );
        if got == MAP_FAILED {
            return false;
        }
        *fld::<usize>(this, L::MapBase_m_size) = size;
        encrypted_file_mapping_extend_to(mapping, m_offset as i64, size);
        return true;
    }
    let mut ok = false;
    let fd = *fld::<i32>(this, L::MapBase_m_fd);
    let access = *fld::<i32>(this, L::MapBase_m_access_mode);
    let caught = try_catch_all(|| {
        let got = mmap_fixed(fd, start, extension_size, access, start_offset as u64);
        if got == start {
            *fld::<usize>(this, L::MapBase_m_size) = size;
            ok = true;
        }
    });
    if caught {
        return false;
    }
    ok
}

/// `bool try_extend_to(size_t size) noexcept`.
#[export_name = "_ZN5realm4util4File7MapBase13try_extend_toEm"]
pub unsafe extern "C" fn mapbase_try_extend_to_export(this: *mut u8, size: usize) -> bool {
    noexcept(|| mapbase_try_extend_to(this, size))
}

/// `void sync()`.
#[export_name = "_ZN5realm4util4File7MapBase4syncEv"]
pub unsafe extern "C-unwind" fn mapbase_sync(this: *mut u8) {
    let mapping = *fld::<*mut u8>(this, L::MapBase_m_encrypted_mapping);
    if !mapping.is_null() {
        encrypted_file_mapping_sync(mapping);
        return;
    }
    msync_export(
        *fld::<i32>(this, L::MapBase_m_fd),
        *fld::<*mut u8>(this, L::MapBase_m_addr),
        *fld::<usize>(this, L::MapBase_m_size),
    )
}

/// `void flush(bool skip_validate)`.
#[export_name = "_ZN5realm4util4File7MapBase5flushEb"]
pub unsafe extern "C-unwind" fn mapbase_flush(this: *mut u8, skip_validate: i32) {
    let mapping = *fld::<*mut u8>(this, L::MapBase_m_encrypted_mapping);
    if !mapping.is_null() {
        encrypted_file_mapping_flush(mapping, skip_validate as u8 != 0);
    }
}

// --- DirScanner ----------------------------------------------------------------

type DirScannerObj = crate::cxx::CxxObj<{ L::DirScanner_SIZE / 8 }>;

unsafe fn dir_scanner_destroy(p: *mut u8) {
    dir_scanner_d1(p)
}

/// `DirScanner(const std::string& path, bool allow_missing)`.
#[export_name = "_ZN5realm4util10DirScannerC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEb"]
pub unsafe extern "C-unwind" fn dir_scanner_c1(this: *mut u8, path: *const u8, allow_missing: i32) {
    let dirp = opendir(c_str(path));
    *fld::<*mut u8>(this, L::DirScanner_m_dirp) = dirp;
    if dirp.is_null() {
        let err = errno();
        if allow_missing as u8 != 0 && err == L::ENOENT {
            return;
        }
        errno_msg!(msg, c"opendir() failed: %1", err, &[]);
        let code = if err == L::EACCES {
            L::ErrorCodes_PermissionDenied
        } else if err == L::ENOENT {
            L::ErrorCodes_FileNotFound
        } else {
            L::ErrorCodes_FileOperationFailed
        };
        throw_file_access_error(code, &msg, s_bytes(path), err);
    }
}

#[export_name = "_ZN5realm4util10DirScannerC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEb"]
pub unsafe extern "C-unwind" fn dir_scanner_c2(this: *mut u8, path: *const u8, allow_missing: i32) {
    dir_scanner_c1(this, path, allow_missing)
}

/// `~DirScanner() noexcept`.
#[export_name = "_ZN5realm4util10DirScannerD1Ev"]
pub unsafe extern "C" fn dir_scanner_d1(this: *mut u8) {
    let dirp = *fld::<*mut u8>(this, L::DirScanner_m_dirp);
    if !dirp.is_null() && closedir(dirp) != 0 {
        assert_failed(b"Assertion failed: r == 0\0", 1918);
    }
}

#[export_name = "_ZN5realm4util10DirScannerD2Ev"]
pub unsafe extern "C" fn dir_scanner_d2(this: *mut u8) {
    dir_scanner_d1(this)
}

/// `bool next(std::string& name)`: skips `.` and `..`; `name = name_2` is a
/// copy assignment from the entry's `std::string`.
#[export_name = "_ZN5realm4util10DirScanner4nextERNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn dir_scanner_next(this: *mut u8, name: *mut u8) -> bool {
    let dirp = *fld::<*mut u8>(this, L::DirScanner_m_dirp);
    if dirp.is_null() {
        return false;
    }
    loop {
        let mut dirent;
        loop {
            *__errno_location() = 0;
            dirent = readdir64(dirp);
            if !(dirent.is_null() && errno() == L::EAGAIN) {
                break;
            }
        }
        if dirent.is_null() {
            if errno() != 0 {
                throw_system_error(errno(), b"readdir() failed");
            }
            return false;
        }
        let name_1 = dirent.add(L::Dirent64_d_name);
        let mut name_2 = StdStringObj::new();
        let n2 = name_2.ptr();
        std_string_from_bytes(n2, core::slice::from_raw_parts(name_1, strlen(name_1)));
        name_2.constructed(std_string_dispose);
        let b = s_bytes(n2);
        if b != b"." && b != b".." {
            s_copy_assign(name, b);
            name_2.destroy();
            return true;
        }
        name_2.destroy();
    }
}
