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

use core::ffi::CStr;
use core::mem::offset_of;
use core::ptr::null_mut;

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::basic_system_errors::make_error_code as make_basic_error_code;
use crate::cxx::{operator_delete, PendingException, StdStringObj};
use crate::encrypted_file_mapping::{
    encrypted_file_add_mapping, mapping_d1, mapping_read_barrier, mapping_write_barrier,
};
use crate::error_category::Message;
use crate::exceptions::{runtime_error_c1, runtime_error_from_status_c1};
use crate::file::page_size;
use crate::status::Status;
use crate::to_string::{format as util_format, printable_str as printable_to_string};
pub(crate) use crate::types::ErrorCode;
use crate::types::Printable;
use crate::unicode::std_string_from_bytes;

const MAP_FAILED: *mut u8 = !0usize as *mut u8;

extern "C" {
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
    fn msync(addr: *mut u8, len: usize, flags: i32) -> i32;
    #[link_name = "_ZNSt3_V215system_categoryEv"]
    fn system_category() -> *const *const usize;
    #[link_name = "_ZNSt3_V216generic_categoryEv"]
    fn generic_category() -> *const *const usize;

    #[link_name = "_ZTVN5realm11SystemErrorE"]
    static VTABLE_SYSTEM_ERROR: [*const u8; 0];
    #[link_name = "_ZTIN5realm11SystemErrorE"]
    static TYPEINFO_SYSTEM_ERROR: u8;
    #[link_name = "_ZN5realm11SystemErrorD1Ev"]
    fn system_error_d1(this: *mut u8);
    #[link_name = "_ZTVN5realm21AddressSpaceExhaustedE"]
    static VTABLE_ADDRESS_SPACE_EXHAUSTED: [*const u8; 0];
    #[link_name = "_ZTIN5realm21AddressSpaceExhaustedE"]
    static TYPEINFO_ADDRESS_SPACE_EXHAUSTED: u8;
    #[link_name = "_ZN5realm21AddressSpaceExhaustedD1Ev"]
    fn address_space_exhausted_d1(this: *mut u8);
    #[link_name = "_ZTVSt12system_error"]
    static VTABLE_STD_SYSTEM_ERROR: [*const u8; 0];
    #[link_name = "_ZTISt12system_error"]
    static TYPEINFO_STD_SYSTEM_ERROR: u8;
    #[link_name = "_ZNSt12system_errorD1Ev"]
    fn std_system_error_d1(this: *mut u8);
    #[link_name = "_ZTISt13runtime_error"]
    static TYPEINFO_STD_RUNTIME_ERROR: u8;
    #[link_name = "_ZNSt13runtime_errorD1Ev"]
    fn std_runtime_error_d1(this: *mut u8);
}
extern "C-unwind" {
    #[link_name = "_ZNSt13runtime_errorC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn std_runtime_error_ctor(this: *mut u8, what: *const u8);
}

/// A C++ `FileAttributes`.
#[repr(C)]
pub struct FileAttributes {
    pub(crate) fd: i32,
    /// `File::AccessMode`
    pub(crate) access: i32,
    /// The `EncryptedFile`, or null.
    pub(crate) encryption: *mut u8,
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

/// The address point of a class without virtual bases.
fn vptr(vtable: *const [*const u8; 0]) -> *const u8 {
    vtable.cast::<u8>().wrapping_add(16)
}

// --- messages --------------------------------------------------------------------

/// `code.message()`: the virtual `error_category::message(int)`.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
unsafe fn construct_message(ret: *mut u8, code: &ErrorCode) {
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

pub(crate) fn printable_int(v: i64) -> Printable {
    Printable::int(v)
}
pub(crate) fn printable_str(s: &[u8]) -> Printable {
    Printable::bytes(s)
}

/// `util::format(fmt, {values...})`, as bytes.
///
/// # Safety
/// What the values borrow must still exist.
pub(crate) unsafe fn format(fmt: &CStr, values: &[Printable]) -> Vec<u8> {
    // SAFETY: same contract. `format` constructs a string.
    unsafe {
        string_bytes(|s| {
            util_format(s, fmt.as_ptr().cast(), values.as_ptr(), values.len()); // Throws
        })
    }
}

/// `get_errno_msg(prefix, err)`: `prefix + make_basic_system_error_code(err).message()`.
fn errno_msg(prefix: &[u8], err: i32) -> Vec<u8> {
    [prefix, &error_message(&make_basic_error_code(err))].concat()
}

// --- exceptions ------------------------------------------------------------------

/// `throw AddressSpaceExhausted(msg)`:
/// `RuntimeError(ErrorCodes::AddressSpaceExhausted, msg)`.
#[cold]
fn throw_address_space_exhausted(msg: Vec<u8>) -> ! {
    let e = PendingException::new(L::AddressSpaceExhausted_SIZE);
    // SAFETY: the storage has the size of the exception that is built in it: its base
    // class, then its own vptr. The typeinfo and destructor are those of its class.
    unsafe {
        runtime_error_c1(e.ptr(), L::ErrorCodes_AddressSpaceExhausted, msg.len(), msg.as_ptr()); // Throws
        drop(msg);
        e.ptr().cast::<*const u8>().write(vptr(&raw const VTABLE_ADDRESS_SPACE_EXHAUSTED));
        e.throw(&raw const TYPEINFO_ADDRESS_SPACE_EXHAUSTED, address_space_exhausted_d1)
    }
}

/// `SystemError(int err_no, std::string_view msg)` built in place at `e`:
/// `RuntimeError(make_status(error_code(err_no, generic_category()), msg,
/// true))`. `make_status` returns `Status(ErrorCodes::SystemError,
/// format("%1: %2 (%3)", msg, err.message(), err.value()))`; the `Status`
/// template constructor copies the formatted string (`std::string{
/// string_view{reason}}`) into `ErrorInfo::create`. The temporaries die at
/// the end of the full expression, in reverse order: the formatted string,
/// then the `message()` string. Then the `SystemError` vptr.
///
/// # Safety
/// `e` must be writable for a `SystemError`.
pub(crate) unsafe fn system_error_construct(e: *mut u8, err_no: i32, msg: &[u8]) {
    let mut message = StdStringObj::new();
    let mut text = StdStringObj::new();
    // SAFETY: same contract. The strings stay in place in their guards, and the format
    // borrows the first.
    unsafe {
        let code = ErrorCode { value: err_no, category: generic_category() };
        message.construct(|s| construct_message(s, &code)); // Throws
        let values =
            [Printable::bytes(msg), Printable::bytes(message.string().as_bytes()), Printable::int(err_no.into())];
        text.construct(|s| {
            util_format(s, c"%1: %2 (%3)".as_ptr().cast(), values.as_ptr(), values.len()); // Throws
        });
        let mut status = Status::new(L::ErrorCodes_SystemError, text.string().as_bytes()); // Throws
        text.destroy();
        message.destroy();
        runtime_error_from_status_c1(e, status.as_mut_ptr());
        e.cast::<*const u8>().write(vptr(&raw const VTABLE_SYSTEM_ERROR));
    }
}

/// `throw SystemError(err_no, msg)` where `msg` is a temporary `std::string`
/// of the throw expression: it is destroyed after the exception object is
/// built, before the throw.
#[cold]
pub(crate) fn throw_system_error_temp(err_no: i32, msg: &mut StdStringObj) -> ! {
    let e = PendingException::new(L::SystemError_SIZE);
    // SAFETY: the storage has the size of the exception that is built in it, and the
    // typeinfo and destructor are those of its class.
    unsafe {
        system_error_construct(e.ptr(), err_no, msg.string().as_bytes()); // Throws
        msg.destroy();
        e.throw(&raw const TYPEINFO_SYSTEM_ERROR, system_error_d1)
    }
}

/// `throw SystemError(err_no, msg)`.
#[cold]
pub(crate) fn throw_system_error(err_no: i32, msg: &[u8]) -> ! {
    let e = PendingException::new(L::SystemError_SIZE);
    // SAFETY: as in `throw_system_error_temp`.
    unsafe {
        system_error_construct(e.ptr(), err_no, msg); // Throws
        e.throw(&raw const TYPEINFO_SYSTEM_ERROR, system_error_d1)
    }
}

/// `std::runtime_error(what)` at `e`.
///
/// # Safety
/// `e` must be writable for a `std::runtime_error`.
unsafe fn std_runtime_error_construct(e: *mut u8, what: &[u8]) {
    let mut s = StdStringObj::new();
    // SAFETY: same contract. The string stays in place in its guard.
    unsafe {
        s.construct(|s| std_string_from_bytes(s, what)); // Throws
        std_runtime_error_ctor(e, s.ptr()); // Throws
    }
}

/// `throw std::system_error(err, std::system_category(), what)`:
/// `runtime_error(what + (": " + ec.message()))`, then `_M_code`.
#[cold]
pub(crate) fn throw_std_system_error(err: i32, what: &[u8]) -> ! {
    // SAFETY: the function has no requirements.
    let code = ErrorCode { value: err, category: unsafe { system_category() } };
    let text = [what, b": ", &error_message(&code)].concat();
    let e = PendingException::new(L::StdSystemError_SIZE);
    // SAFETY: the storage has the size of the exception that is built in it: its base
    // class, its own vptr, then the code. The typeinfo and destructor are those of its
    // class.
    unsafe {
        std_runtime_error_construct(e.ptr(), &text); // Throws
        e.ptr().cast::<*const u8>().write(vptr(&raw const VTABLE_STD_SYSTEM_ERROR));
        e.ptr().add(L::StdSystemError_code).cast::<ErrorCode>().write(code);
        e.throw(&raw const TYPEINFO_STD_SYSTEM_ERROR, std_system_error_d1)
    }
}

/// `throw std::runtime_error(what)`.
#[cold]
fn throw_std_runtime_error(what: &[u8]) -> ! {
    let e = PendingException::new(L::StdRuntimeError_SIZE);
    // SAFETY: the storage has the size of the exception that is built in it, and the
    // typeinfo and destructor are those of its class.
    unsafe {
        std_runtime_error_construct(e.ptr(), what); // Throws
        e.throw(&raw const TYPEINFO_STD_RUNTIME_ERROR, std_runtime_error_d1)
    }
}

// --- mappings --------------------------------------------------------------------

/// `size_t round_up_to_page_size(size_t) noexcept`.
#[export_name = "_ZN5realm4util21round_up_to_page_sizeEm"]
pub extern "C" fn round_up_to_page_size(size: usize) -> usize {
    let page_size = page_size();
    size.wrapping_add(page_size).wrapping_sub(1) & !page_size.wrapping_sub(1)
}

/// `std::unique_ptr<EncryptedFileMapping>::reset(p)`: the old mapping (if
/// any) is destroyed and freed after the new pointer is stored.
///
/// # Safety
/// `slot` must own its mapping, or be null. It takes the ownership of `p`.
pub(crate) unsafe fn reset_mapping(slot: &mut *mut u8, p: *mut u8) {
    let old = core::mem::replace(slot, p);
    if !old.is_null() {
        // SAFETY: same contract. The old mapping is not used again.
        unsafe {
            mapping_d1(old);
            operator_delete(old, L::EncryptedFileMapping_SIZE);
        }
    }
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
///
/// # Safety
/// The encrypted file must be null or valid. `mapping` must own its mapping, or be null.
#[export_name = "_ZN5realm4util4mmapERKNS0_14FileAttributesEmmRSt10unique_ptrINS0_20EncryptedFileMappingESt14default_deleteIS5_EE"]
pub unsafe extern "C-unwind" fn mmap_export(
    file: &FileAttributes,
    mut size: usize,
    offset: u64,
    mapping: &mut *mut u8,
) -> *mut u8 {
    // _impl::SimulatedFailure::trigger_mmap(size) is empty in this build.
    if !file.encryption.is_null() {
        let page_start = offset & !(page_size() as u64).wrapping_sub(1);
        size = size.wrapping_add(offset.wrapping_sub(page_start) as usize);
        size = round_up_to_page_size(size);
        let addr = mmap_anon(size); // Throws
        let cleanup = UnmapOnUnwind { addr, size };
        let mut fresh = null_mut();
        // SAFETY: same contract. The new mapping has `size` bytes.
        unsafe {
            encrypted_file_add_mapping(
                &mut fresh,
                file.encryption,
                page_start as i64,
                addr,
                size,
                file.access,
            ); // Throws
            core::mem::forget(cleanup);
            reset_mapping(mapping, fresh);
        }
        return addr.wrapping_sub(page_start as usize).wrapping_add(offset as usize);
    }

    // SAFETY: same contract. A new shared mapping affects no other memory.
    let addr = unsafe {
        reset_mapping(mapping, null_mut());
        mmap(null_mut(), size, protection(file.access), L::MAP_SHARED, file.fd, offset as i64)
    };
    if addr != MAP_FAILED {
        return addr;
    }
    let err = errno();
    let (size, offset) = (Printable::uint(size as u64), Printable::uint(offset));
    // SAFETY: `m` exists until the message is made.
    let msg = unsafe {
        if is_mmap_memory_error(err) {
            let m = error_message(&make_basic_error_code(err)); // Throws
            let values = [Printable::bytes(&m), size, offset];
            throw_address_space_exhausted(format(c"mmap() failed: %1 (size: %2, offset: %3)", &values));
        }
        format(c"mmap() failed (size: %1, offset: %2", &[size, offset]) // Throws
    };
    throw_system_error(err, &msg)
}

/// `std::unique_ptr<EncryptedFileMapping> reserve_mapping(void*, const
/// FileAttributes&, uint64_t offset)`:
/// `file.encryption->add_mapping(offset, addr, 0, file.access)`.
///
/// # Safety
/// `ret` must be writable, and the encrypted file valid.
#[export_name = "_ZN5realm4util15reserve_mappingEPvRKNS0_14FileAttributesEm"]
pub unsafe extern "C-unwind" fn reserve_mapping(
    ret: *mut *mut u8,
    addr: *mut u8,
    file: &FileAttributes,
    offset: u64,
) -> *mut *mut u8 {
    // SAFETY: same contract.
    unsafe { encrypted_file_add_mapping(ret, file.encryption, offset as i64, addr, 0, file.access) } // Throws
}

/// `void* mmap_anon(size_t)`.
#[export_name = "_ZN5realm4util9mmap_anonEm"]
pub extern "C-unwind" fn mmap_anon(size: usize) -> *mut u8 {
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
#[export_name = "_ZN5realm4util10mmap_fixedEiPvmNS0_4File10AccessModeEm"]
pub unsafe extern "C-unwind" fn mmap_fixed(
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
        throw_std_runtime_error(&msg);
    }
    addr
}

/// `void munmap(void* addr, size_t size)`: page-aligns `addr` downwards first.
///
/// # Safety
/// The pages must be a mapping that is not used again.
#[export_name = "_ZN5realm4util6munmapEPvm"]
pub unsafe extern "C-unwind" fn munmap_export(addr: *mut u8, size: usize) {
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
#[export_name = "_ZN5realm4util5msyncEiPvm"]
pub unsafe extern "C-unwind" fn msync_export(_fd: i32, addr: *mut u8, size: usize) {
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
#[export_name = "_ZN5realm4util26do_encryption_read_barrierEPKvmPNS0_20EncryptedFileMappingEb"]
pub unsafe extern "C-unwind" fn do_encryption_read_barrier(
    addr: *const u8,
    size: usize,
    mapping: *mut u8,
    to_modify: i32,
) {
    // SAFETY: same contract.
    unsafe { mapping_read_barrier(mapping, addr, size, to_modify) } // Throws
}

/// `void do_encryption_write_barrier(const void*, size_t, EncryptedFileMapping*)`.
///
/// # Safety
/// `mapping` must be valid, and the `size` bytes at `addr` part of it.
#[export_name = "_ZN5realm4util27do_encryption_write_barrierEPKvmPNS0_20EncryptedFileMappingE"]
pub unsafe extern "C-unwind" fn do_encryption_write_barrier(addr: *const u8, size: usize, mapping: *mut u8) {
    // SAFETY: same contract.
    unsafe { mapping_write_barrier(mapping, addr, size) }
}
