//! Port of `realm/util/file_mapper.cpp`: the mmap/munmap/msync wrappers the
//! allocator maps the database file through, plus the encryption hand-offs.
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
use std::os::fd::AsRawFd;

use libc::{MAP_ANON, MAP_FAILED, MAP_FIXED, MAP_PRIVATE, MAP_SHARED, PROT_READ, PROT_WRITE};

use crate::abi::layout as L;
use crate::encrypted_file_mapping::EncryptedFileMapping;
use crate::file::page_size;
use crate::types::Printable;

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

/// The protection for a `File::AccessMode`.
fn protection(access: Access) -> i32 {
    if access == Access::ReadWrite {
        PROT_READ | PROT_WRITE
    } else {
        PROT_READ
    }
}

/// Pages of memory that this owns. It only gives away their address: who uses that must know that the pages are there, and what
/// others do with them.
pub(crate) struct Region {
    /// The start of a page.
    addr: *mut u8,
    size: usize,
}

/// `munmap()`. It can only fail for a wrong address.
impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: this owns the pages, which are not used again.
        let result = unsafe { libc::munmap(self.addr.cast(), self.size) };
        debug_assert_eq!(result, 0);
    }
}

/// `mmap` with a new address. Gives the `errno` if that fails.
fn new_region(size: usize, protection: i32, flags: i32, fd: i32, offset: i64) -> Result<Region, i32> {
    // SAFETY: a new mapping affects no other memory.
    let addr = unsafe { libc::mmap(null_mut(), size, protection, flags, fd, offset) };
    if addr == MAP_FAILED {
        return Err(errno());
    }
    Ok(Region { addr: addr.cast(), size })
}

impl Region {
    /// `mmap(file, size, offset, mapping)` for a file that is not encrypted: a part of a file, which is shared with others that map
    /// it. `offset` must be the start of a page.
    pub(crate) fn of_file(file: &std::fs::File, access: Access, size: usize, offset: u64) -> Result<Self, Error> {
        new_region(size, protection(access), MAP_SHARED, file.as_raw_fd(), offset as i64).map_err(|err| {
            let (size, offset) = (Printable::uint(size as u64), Printable::uint(offset));
            if is_mmap_memory_error(err) {
                let message = error_message(err);
                let values = [Printable::bytes(&message), size, offset];
                return address_space_exhausted(format(c"mmap() failed: %1 (size: %2, offset: %3)", &values));
            }
            system_error(err, &format(c"mmap() failed (size: %1, offset: %2", &[size, offset]))
        })
    }

    /// `mmap_anon(size)`: memory with zeros, which belongs to no file.
    pub(crate) fn anonymous(size: usize) -> Result<Self, Error> {
        new_region(size, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0).map_err(|err| {
            if is_mmap_memory_error(err) {
                let message = error_message(err);
                let values = [Printable::bytes(&message), Printable::uint(size as u64)];
                return address_space_exhausted(format(c"mmap() failed: %1 size: %2", &values));
            }
            let what = format(c"mmap() failed (size: %1, offset is 0)", &[Printable::uint(size as u64)]);
            std_system_error(err, &what)
        })
    }

    /// Addresses without memory. [`map_file`](Self::map_file) or [`map_anonymous`](Self::map_anonymous) makes it usable.
    pub(crate) fn reserved(size: usize) -> Option<Self> {
        new_region(size, libc::PROT_NONE, MAP_PRIVATE | MAP_ANON, -1, 0).ok()
    }

    pub(crate) fn addr(&self) -> *mut u8 {
        self.addr
    }

    /// Maps something in place of the pages from `start` on. Returns whether that worked.
    ///
    /// # Safety
    /// Nothing may use these pages yet.
    unsafe fn replace(&self, start: usize, size: usize, protection: i32, flags: i32, fd: i32, offset: i64) -> bool {
        // The end of a file, and so the start of what comes next, can be in a page.
        if !start.is_multiple_of(page_size()) || start > self.size || size > self.size - start {
            return false;
        }
        let addr = self.addr.wrapping_add(start).cast();
        // SAFETY: this owns the pages, and nothing uses them.
        unsafe { libc::mmap(addr, size, protection, flags | MAP_FIXED, fd, offset) == addr }
    }

    /// `mmap_fixed(fd, addr + start, size, access, offset)`: a part of a file. Returns whether that worked.
    ///
    /// # Safety
    /// Nothing may use these pages yet.
    pub(crate) unsafe fn map_file(
        &self,
        start: usize,
        size: usize,
        file: &std::fs::File,
        access: Access,
        offset: u64,
    ) -> bool {
        // SAFETY: same contract.
        unsafe { self.replace(start, size, protection(access), MAP_SHARED, file.as_raw_fd(), offset as i64) }
    }

    /// As [`map_file`](Self::map_file), but with zeros that belong to no file.
    ///
    /// # Safety
    /// Nothing may use these pages yet.
    pub(crate) unsafe fn map_anonymous(&self, start: usize, size: usize) -> bool {
        // SAFETY: same contract.
        unsafe { self.replace(start, size, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0) }
    }

    /// `msync(fd, addr, size)`: waits until the first `size` bytes are in the file. Tries again after a signal, at most 1000 times.
    pub(crate) fn sync(&self, size: usize) -> Result<(), Error> {
        assert!(size <= self.size);
        let mut retries_left = 1000;
        // SAFETY: this owns the pages.
        while unsafe { libc::msync(self.addr.cast(), size, libc::MS_SYNC) } != 0 {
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
}

/// `void do_encryption_read_barrier(const void*, size_t, EncryptedFileMapping*, bool)`.
///
/// # Safety
/// `mapping` must be valid, and the `size` bytes at `addr` part of it.
pub(crate) unsafe fn do_encryption_read_barrier(addr: *const u8, size: usize, mapping: *mut u8, to_modify: bool) {
    // SAFETY: same contract.
    let mapping = unsafe { EncryptedFileMapping::from_ptr(mapping) };
    mapping.read_barrier(addr, size, to_modify).or_throw()
}
