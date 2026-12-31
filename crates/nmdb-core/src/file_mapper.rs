//! Port of `realm/util/file_mapper.cpp`: the mmap/munmap/msync wrappers the
//! allocator maps the realm file through, plus the encryption hand-offs.
//!
//! Every trace maps, remaps and syncs its file through these, so the success
//! paths are on the gate. The error paths throw the same exception types with
//! the same `what()` text as the C++; `make unwind-check` compares those
//! strings between the oracle and the hybrid.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::error::{Error, OrThrow};
use crate::file::Access;
use crate::throw::{format, Class};
use core::ptr::null_mut;

use libc::{MAP_ANON, MAP_FAILED, MAP_FIXED, MAP_PRIVATE, MAP_SHARED, PROT_READ, PROT_WRITE};

use crate::abi::layout as L;
use crate::encrypted_file_mapping::{EncryptedFile, EncryptedFileMapping};
use crate::file::page_size;
use crate::types::Printable;

/// `FileAttributes`
pub struct FileAttributes<'a> {
    pub(crate) fd: i32,
    /// `File::AccessMode`
    pub(crate) access: Access,
    /// Null if the file is not encrypted.
    pub(crate) encryption: Option<&'a EncryptedFile>,
}

pub(crate) fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn is_mmap_memory_error(err: i32) -> bool {
    err == libc::EAGAIN || err == libc::EMFILE || err == libc::ENOMEM
}

// --- messages --------------------------------------------------------------------

/// `code.message()` for an `errno`. All the categories that C++ uses have the text of `strerror`.
pub(crate) fn error_message(err: i32) -> Vec<u8> {
    let mut text = std::io::Error::from_raw_os_error(err).to_string();
    // Rust adds the number.
    if let Some(end) = text.rfind(" (os error ") {
        text.truncate(end);
    }
    text.into_bytes()
}

// --- exceptions ------------------------------------------------------------------

/// `AddressSpaceExhausted(msg)`:
/// `RuntimeError(ErrorCodes::AddressSpaceExhausted, msg)`.
fn address_space_exhausted(msg: Vec<u8>) -> Error {
    Error::new(Class::AddressSpaceExhausted, L::ErrorCodes_AddressSpaceExhausted, msg)
}

/// `SystemError(err_no, msg)`.
pub(crate) fn system_error(err_no: i32, msg: &[u8]) -> Error {
    let message = error_message(err_no);
    let args = [Printable::bytes(msg), Printable::bytes(&message), Printable::int(err_no.into())];
    Error::new(Class::SystemError, L::ErrorCodes_SystemError, format(c"%1: %2 (%3)", &args)).with_errno(err_no)
}

/// `std::system_error(err, std::system_category(), what)`:
/// `runtime_error(what + (": " + ec.message()))`, then `_M_code`.
pub(crate) fn std_system_error(err: i32, what: &[u8]) -> Error {
    Error::foreign(Class::StdRuntimeError, [what, b": ", &error_message(err)].concat())
}

// --- mappings --------------------------------------------------------------------

/// `size_t round_up_to_page_size(size_t) noexcept`.
pub fn round_up_to_page_size(size: usize) -> usize {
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
        _ = unsafe { munmap_export(self.addr, self.size) };
    }
}

/// The protection for a `File::AccessMode`.
fn protection(access: Access) -> i32 {
    if access == Access::ReadWrite {
        PROT_READ | PROT_WRITE
    } else {
        PROT_READ
    }
}

/// `void* mmap(const FileAttributes&, size_t size, uint64_t offset,
/// std::unique_ptr<EncryptedFileMapping>& mapping)`.
pub fn mmap_export(
    file: &FileAttributes,
    mut size: usize,
    offset: u64,
    mapping: &mut Option<Box<EncryptedFileMapping>>,
) -> Result<*mut u8, Error> {
    // _impl::SimulatedFailure::trigger_mmap(size) is empty in this build.
    if let Some(encryption) = file.encryption {
        let page_start = offset & !(page_size() as u64).wrapping_sub(1);
        size = size.wrapping_add(offset.wrapping_sub(page_start) as usize);
        size = round_up_to_page_size(size);
        let addr = mmap_anon(size)?;
        let cleanup = UnmapOnUnwind { addr, size };
        // SAFETY: the new memory has `size` bytes. The caller unmaps it after the mapping is destroyed.
        let fresh = unsafe { encryption.add_mapping(page_start as i64, addr, size, file.access) };
        core::mem::forget(cleanup);
        *mapping = Some(fresh);
        return Ok(addr.wrapping_sub(page_start as usize).wrapping_add(offset as usize));
    }

    *mapping = None;
    // SAFETY: a new shared mapping affects no other memory.
    let addr = unsafe { libc::mmap(null_mut(), size, protection(file.access), MAP_SHARED, file.fd, offset as i64) };
    if addr != MAP_FAILED {
        return Ok(addr.cast());
    }
    let err = errno();
    let (size, offset) = (Printable::uint(size as u64), Printable::uint(offset));
    if is_mmap_memory_error(err) {
        let message = error_message(err);
        let values = [Printable::bytes(&message), size, offset];
        return Err(address_space_exhausted(format(c"mmap() failed: %1 (size: %2, offset: %3)", &values)));
    }
    Err(system_error(err, &format(c"mmap() failed (size: %1, offset: %2", &[size, offset])))
}

/// `void* mmap_anon(size_t)`.
pub fn mmap_anon(size: usize) -> Result<*mut u8, Error> {
    // SAFETY: a new private mapping affects no other memory.
    let addr = unsafe { libc::mmap(null_mut(), size, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0) };
    if addr == MAP_FAILED {
        let err = errno();
        if is_mmap_memory_error(err) {
            let message = error_message(err);
            let values = [Printable::bytes(&message), Printable::uint(size as u64)];
            return Err(address_space_exhausted(format(c"mmap() failed: %1 size: %2", &values)));
        }
        let what = format(c"mmap() failed (size: %1, offset is 0)", &[Printable::uint(size as u64)]);
        return Err(std_system_error(err, &what));
    }
    Ok(addr.cast())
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
    access: Access,
    offset: u64,
) -> Result<*mut u8, Error> {
    let flags = MAP_SHARED | MAP_FIXED;
    // SAFETY: same contract.
    let addr = unsafe { libc::mmap(address_request.cast(), size, protection(access), flags, fd, offset as i64) };
    if addr != MAP_FAILED && addr.cast() != address_request {
        let mut msg = [b"mmap() failed: ", error_message(errno()).as_slice()].concat();
        msg.extend_from_slice(b", when mapping an already reserved memory area");
        return Err(Error::foreign(Class::StdRuntimeError, msg));
    }
    Ok(addr.cast())
}

/// `void munmap(void* addr, size_t size)`: page-aligns `addr` downwards first.
///
/// # Safety
/// The pages must be a mapping that is not used again.
pub unsafe fn munmap_export(addr: *mut u8, size: usize) -> Result<(), Error> {
    let shift = addr.addr() & page_size().wrapping_sub(1);
    // SAFETY: same contract.
    if unsafe { libc::munmap(addr.wrapping_sub(shift).cast(), size.wrapping_add(shift)) } != 0 {
        return Err(std_system_error(errno(), b"munmap() failed"));
    }
    Ok(())
}

/// `void msync(FileDesc, void* addr, size_t size)`: retries on EINTR, at most
/// 1000 times.
///
/// # Safety
/// The pages must be a shared mapping.
pub unsafe fn msync_export(_fd: i32, addr: *mut u8, size: usize) -> Result<(), Error> {
    let mut retries_left = 1000;
    // SAFETY: same contract.
    while unsafe { libc::msync(addr.cast(), size, libc::MS_SYNC) } != 0 {
        let err = errno();
        if retries_left == 0 {
            return Err(std_system_error(err, b"msync() retries exhausted"));
        }
        retries_left -= 1;
        if err != libc::EINTR {
            return Err(std_system_error(err, b"msync() failed"));
        }
    }
    Ok(())
}

/// `void do_encryption_read_barrier(const void*, size_t, EncryptedFileMapping*, bool)`.
///
/// # Safety
/// `mapping` must be valid, and the `size` bytes at `addr` part of it.
pub unsafe fn do_encryption_read_barrier(
    addr: *const u8,
    size: usize,
    mapping: *mut u8,
    to_modify: bool,
) {
    // SAFETY: same contract.
    let mapping = unsafe { EncryptedFileMapping::from_ptr(mapping) };
    mapping.read_barrier(addr, size, to_modify).or_throw()
}
