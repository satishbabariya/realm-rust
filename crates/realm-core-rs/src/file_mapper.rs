//! Port of `realm/util/file_mapper.cpp`: the mmap/munmap/msync wrappers the
//! allocator maps the realm file through, plus the encryption hand-offs.
//!
//! Every trace maps, remaps and syncs its file through these, so the success
//! paths are on the gate. The error paths throw the same exception types with
//! the same `what()` text as the C++; `make unwind-check` compares those
//! strings between the oracle and the hybrid.
//!
//! Deviations (error paths only, never reached by a trace):
//! * Exception messages are assembled in Rust and copied into one fresh
//!   `std::string`, instead of the C++'s chain of `std::string` temporaries
//!   (`prefix + msg + " size: " + ...`). The text is identical; the
//!   intermediate heap allocations are not.
//! * `SystemError(int, string_view)` formats its message once into the
//!   `Status`; the C++ formats it into a temporary and then copies it.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::throw::{Class, format, throw, throw_format, throw_runtime_error};
use core::mem::offset_of;
use core::ptr::null_mut;

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::basic_system_errors::make_error_code as make_basic_error_code;
use crate::cxx::StdStringObj;
use crate::encrypted_file_mapping::{EncryptedFile, EncryptedFileMapping};
use crate::error_category::Message;
use crate::file::page_size;
use crate::libstdcxx::CxxBox;
use crate::to_string::{printable_str as printable_to_string};
pub(crate) use crate::types::ErrorCode;
use crate::types::Printable;

const MAP_FAILED: *mut u8 = !0usize as *mut u8;

extern "C" {
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
    fn msync(addr: *mut u8, len: usize, flags: i32) -> i32;
    #[link_name = "_ZNSt3_V215system_categoryEv"]
    fn system_category() -> *const *const usize;
    #[link_name = "_ZNSt3_V216generic_categoryEv"]
    fn generic_category() -> *const *const usize;
}

/// A C++ `FileAttributes`.
#[repr(C)]
pub struct FileAttributes<'a> {
    pub(crate) fd: i32,
    /// `File::AccessMode`
    pub(crate) access: i32,
    /// Null if the file is not encrypted.
    pub(crate) encryption: Option<&'a EncryptedFile>,
}
const _: () = {
    assert!(size_of::<FileAttributes>() == L::FileAttributes_SIZE);
    assert!(offset_of!(FileAttributes, fd) == L::FileAttributes_fd);
    assert!(offset_of!(FileAttributes, access) == L::FileAttributes_access);
    assert!(offset_of!(FileAttributes, encryption) == L::FileAttributes_encryption);
};

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn is_mmap_memory_error(err: i32) -> bool {
    err == L::EAGAIN || err == L::EMFILE || err == L::ENOMEM
}

// --- messages --------------------------------------------------------------------

/// `code.message()`: the virtual `error_category::message(int)`.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
pub(crate) unsafe fn construct_message(ret: *mut u8, code: &ErrorCode) {
    let category = code.category.cast::<u8>();
    // SAFETY: same contract. The slot of a category's vtable is `message`.
    unsafe { vtable_fn::<Message>(category, L::ErrorCategory_vt_message)(ret, category, code.value) }; // Throws
}

/// The bytes of the `std::string` that `build` makes.
///
/// # Safety
/// `build` must construct a `std::string` at its argument.
unsafe fn string_bytes(build: impl FnOnce(*mut u8)) -> Vec<u8> {
    let mut s = StdStringObj::new();
    // SAFETY: same contract. The string stays in place.
    unsafe { s.construct(build) }; // Throws
    s.string().as_bytes().to_vec()
}

/// `code.message()`, as bytes.
fn error_message(code: &ErrorCode) -> Vec<u8> {
    // SAFETY: `message` constructs a string.
    unsafe { string_bytes(|s| construct_message(s, code)) } // Throws
}

/// `util::to_string(size_t)`: `Printable(v).str()`.
fn to_string_uint(v: usize) -> Vec<u8> {
    // SAFETY: `str` constructs a string.
    unsafe {
        string_bytes(|s| {
            printable_to_string(s, &Printable::uint(v as u64)); // Throws
        })
    }
}

/// `get_errno_msg(prefix, err)`: `prefix + make_basic_system_error_code(err).message()`.
pub(crate) fn errno_msg(prefix: &[u8], err: i32) -> Vec<u8> {
    [prefix, &error_message(&make_basic_error_code(err))].concat()
}

// --- exceptions ------------------------------------------------------------------

/// `throw AddressSpaceExhausted(msg)`:
/// `RuntimeError(ErrorCodes::AddressSpaceExhausted, msg)`.
#[cold]
fn throw_address_space_exhausted(msg: Vec<u8>) -> ! {
    throw(Class::AddressSpaceExhausted, L::ErrorCodes_AddressSpaceExhausted, &msg)
}

/// `throw SystemError(err_no, msg)`.
#[cold]
pub(crate) fn throw_system_error(err_no: i32, msg: &[u8]) -> ! {
    // SAFETY: the function has no requirements.
    let message = error_message(&ErrorCode { value: err_no, category: unsafe { generic_category() } });
    let args = [Printable::bytes(msg), Printable::bytes(&message), Printable::int(err_no.into())];
    throw_format(Class::SystemError, L::ErrorCodes_SystemError, c"%1: %2 (%3)", &args)
}

/// `throw std::system_error(err, std::system_category(), what)`:
/// `runtime_error(what + (": " + ec.message()))`, then `_M_code`.
#[cold]
pub(crate) fn throw_std_system_error(err: i32, what: &[u8]) -> ! {
    // SAFETY: the function has no requirements.
    let code = ErrorCode { value: err, category: unsafe { system_category() } };
    throw_runtime_error(&[what, b": ", &error_message(&code)].concat())
}

// --- mappings --------------------------------------------------------------------

/// `size_t round_up_to_page_size(size_t) noexcept`.
pub extern "C" fn round_up_to_page_size(size: usize) -> usize {
    let page_size = page_size();
    size.wrapping_add(page_size).wrapping_sub(1) & !page_size.wrapping_sub(1)
}

/// `ScopeExitFail` around the anonymous mapping: unmapped only if
/// `add_mapping` throws.
struct UnmapOnUnwind {
    addr: *mut u8,
    size: usize,
}
impl Drop for UnmapOnUnwind {
    fn drop(&mut self) {
        // SAFETY: the mapping has this size, and nothing uses it.
        unsafe { munmap_export(self.addr, self.size) } // Throws
    }
}

/// The protection for a `File::AccessMode`.
fn protection(access: i32) -> i32 {
    if access == L::File_access_ReadWrite {
        L::PROT_READ | L::PROT_WRITE
    } else {
        L::PROT_READ
    }
}

/// `void* mmap(const FileAttributes&, size_t size, uint64_t offset,
/// std::unique_ptr<EncryptedFileMapping>& mapping)`.
pub fn mmap_export(
    file: &FileAttributes,
    mut size: usize,
    offset: u64,
    mapping: &mut Option<CxxBox<EncryptedFileMapping>>,
) -> *mut u8 {
    // _impl::SimulatedFailure::trigger_mmap(size) is empty in this build.
    if let Some(encryption) = file.encryption {
        let page_start = offset & !(page_size() as u64).wrapping_sub(1);
        size = size.wrapping_add(offset.wrapping_sub(page_start) as usize);
        size = round_up_to_page_size(size);
        let addr = mmap_anon(size); // Throws
        let cleanup = UnmapOnUnwind { addr, size };
        // SAFETY: the new memory has `size` bytes. The caller unmaps it after the mapping is destroyed.
        let fresh = unsafe { encryption.add_mapping(page_start as i64, addr, size, file.access) }; // Throws
        core::mem::forget(cleanup);
        *mapping = Some(fresh);
        return addr.wrapping_sub(page_start as usize).wrapping_add(offset as usize);
    }

    *mapping = None;
    // SAFETY: a new shared mapping affects no other memory.
    let addr = unsafe { mmap(null_mut(), size, protection(file.access), L::MAP_SHARED, file.fd, offset as i64) };
    if addr != MAP_FAILED {
        return addr;
    }
    let err = errno();
    let (size, offset) = (Printable::uint(size as u64), Printable::uint(offset));
    if is_mmap_memory_error(err) {
        let message = error_message(&make_basic_error_code(err)); // Throws
        let values = [Printable::bytes(&message), size, offset];
        throw_address_space_exhausted(format(c"mmap() failed: %1 (size: %2, offset: %3)", &values));
    }
    throw_system_error(err, &format(c"mmap() failed (size: %1, offset: %2", &[size, offset]))
}

/// `void* mmap_anon(size_t)`.
pub fn mmap_anon(size: usize) -> *mut u8 {
    // SAFETY: a new private mapping affects no other memory.
    let addr = unsafe {
        mmap(null_mut(), size, L::PROT_READ | L::PROT_WRITE, L::MAP_ANON | L::MAP_PRIVATE, -1, 0)
    };
    if addr == MAP_FAILED {
        let err = errno();
        if is_mmap_memory_error(err) {
            let msg = errno_msg(b"mmap() failed: ", err); // Throws
            throw_address_space_exhausted([&msg, b" size: ".as_slice(), &to_string_uint(size)].concat());
        }
        let what = [b"mmap() failed (size: ".as_slice(), &to_string_uint(size), b", offset is 0)"].concat();
        throw_std_system_error(err, &what);
    }
    addr
}

/// `void* mmap_fixed(FileDesc, void* address_request, size_t, File::AccessMode,
/// uint64_t offset)`. Returns `MAP_FAILED` as is when mmap fails.
///
/// # Safety
/// The `size` bytes at `address_request` must be a mapping that nothing uses.
pub unsafe fn mmap_fixed(
    fd: i32,
    address_request: *mut u8,
    size: usize,
    access: i32,
    offset: u64,
) -> *mut u8 {
    let flags = L::MAP_SHARED | L::MAP_FIXED;
    // SAFETY: same contract.
    let addr = unsafe { mmap(address_request, size, protection(access), flags, fd, offset as i64) };
    if addr != MAP_FAILED && addr != address_request {
        let mut msg = errno_msg(b"mmap() failed: ", errno()); // Throws
        msg.extend_from_slice(b", when mapping an already reserved memory area");
        throw_runtime_error(&msg);
    }
    addr
}

/// `void munmap(void* addr, size_t size)`: page-aligns `addr` downwards first.
///
/// # Safety
/// The pages must be a mapping that is not used again.
pub unsafe fn munmap_export(addr: *mut u8, size: usize) {
    let shift = addr.addr() & page_size().wrapping_sub(1);
    // SAFETY: same contract.
    if unsafe { munmap(addr.wrapping_sub(shift), size.wrapping_add(shift)) } != 0 {
        throw_std_system_error(errno(), b"munmap() failed");
    }
}

/// `void msync(FileDesc, void* addr, size_t size)`: retries on EINTR, at most
/// 1000 times.
///
/// # Safety
/// The pages must be a shared mapping.
pub unsafe fn msync_export(_fd: i32, addr: *mut u8, size: usize) {
    let mut retries_left = 1000;
    // SAFETY: same contract.
    while unsafe { msync(addr, size, L::MS_SYNC) } != 0 {
        let err = errno();
        if retries_left == 0 {
            throw_std_system_error(err, b"msync() retries exhausted");
        }
        retries_left -= 1;
        if err != L::EINTR {
            throw_std_system_error(err, b"msync() failed");
        }
    }
}

/// `void do_encryption_read_barrier(const void*, size_t, EncryptedFileMapping*, bool)`.
///
/// # Safety
/// `mapping` must be valid, and the `size` bytes at `addr` part of it.
pub unsafe fn do_encryption_read_barrier(
    addr: *const u8,
    size: usize,
    mapping: *mut u8,
    to_modify: i32,
) {
    // SAFETY: same contract.
    let mapping = unsafe { EncryptedFileMapping::from_ptr(mapping) };
    mapping.read_barrier(addr, size, to_modify as u8 != 0) // Throws
}
