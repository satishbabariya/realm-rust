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

use crate::abi::layout as L;
use crate::to_string::{format as util_format, printable_str as printable_to_string};
use crate::cxx::StdStringObj;
use crate::unicode::{std_string_dispose, std_string_from_bytes};

const _: () = assert!(L::FileAttributes_SIZE == 16);
const MAP_FAILED: *mut u8 = !0usize as *mut u8;

#[repr(C)]
pub(crate) struct ErrorCode {
    pub(crate) value: i32,
    pub(crate) cat: *const *const usize,
}

extern "C" {
    #[link_name = "_ZN5realm4util9page_sizeEv"]
    fn page_size() -> usize;
    fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut u8;
    fn munmap(addr: *mut u8, len: usize) -> i32;
    fn msync(addr: *mut u8, len: usize, flags: i32) -> i32;
    fn __errno_location() -> *mut i32;
    #[link_name = "_ZN5realm4util5error15make_error_codeENS1_19basic_system_errorsE"]
    fn make_basic_error_code(err: i32) -> ErrorCode;
    #[link_name = "_ZNSt3_V215system_categoryEv"]
    fn system_category() -> *const *const usize;
    #[link_name = "_ZNSt3_V216generic_categoryEv"]
    fn generic_category() -> *const *const usize;
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZN5realm4util20EncryptedFileMappingD1Ev"]
    fn encrypted_file_mapping_d1(this: *mut u8);

    #[link_name = "_ZTVN5realm11SystemErrorE"]
    static VTABLE_SYSTEM_ERROR: [*const u8; 0];
    #[link_name = "_ZTIN5realm11SystemErrorE"]
    static TYPEINFO_SYSTEM_ERROR: u8;
    #[link_name = "_ZTVN5realm21AddressSpaceExhaustedE"]
    static VTABLE_ADDRESS_SPACE_EXHAUSTED: [*const u8; 0];
    #[link_name = "_ZTIN5realm21AddressSpaceExhaustedE"]
    static TYPEINFO_ADDRESS_SPACE_EXHAUSTED: u8;
    #[link_name = "_ZTVSt12system_error"]
    static VTABLE_STD_SYSTEM_ERROR: [*const u8; 0];
    #[link_name = "_ZTISt12system_error"]
    static TYPEINFO_STD_SYSTEM_ERROR: u8;
    #[link_name = "_ZTISt13runtime_error"]
    static TYPEINFO_STD_RUNTIME_ERROR: u8;
}
extern "C-unwind" {
    #[link_name = "_ZN5realm4util13EncryptedFile11add_mappingElPvmNS0_4File10AccessModeE"]
    fn add_mapping(ret: *mut *mut u8, this: *mut u8, offset: i64, addr: *mut u8, size: usize, access: i32);
    #[link_name = "_ZN5realm4util20EncryptedFileMapping12read_barrierEPKvmb"]
    fn read_barrier(this: *mut u8, addr: *const u8, size: usize, to_modify: bool);
    #[link_name = "_ZN5realm4util20EncryptedFileMapping13write_barrierEPKvm"]
    fn write_barrier(this: *mut u8, addr: *const u8, size: usize);
    #[link_name = "_ZN5realm12RuntimeErrorC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
    fn runtime_error_ctor(this: *mut u8, code: i32, len: usize, ptr: *const u8);
    #[link_name = "_ZN5realm12RuntimeErrorC1EONS_6StatusE"]
    fn runtime_error_from_status(this: *mut u8, status: *mut *mut u8);
    #[link_name = "_ZN5realm6Status9ErrorInfo6createENS_10ErrorCodes5ErrorEONSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn error_info_create(ret: *mut *mut u8, code: i32, reason: *mut u8) -> *mut *mut u8;
    #[link_name = "_ZNSt13runtime_errorC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn std_runtime_error_ctor(this: *mut u8, what: *const u8);
    #[link_name = "_ZN5realm11SystemErrorD1Ev"]
    fn system_error_d1(this: *mut u8);
    #[link_name = "_ZN5realm21AddressSpaceExhaustedD1Ev"]
    fn address_space_exhausted_d1(this: *mut u8);
    #[link_name = "_ZNSt12system_errorD1Ev"]
    fn std_system_error_d1(this: *mut u8);
    #[link_name = "_ZNSt13runtime_errorD1Ev"]
    fn std_runtime_error_d1(this: *mut u8);
}

// `system_error`'s destructor is declared without `C-unwind` in the type
// `__cxa_throw` wants; these never unwind.
unsafe extern "C" fn d_system_error(p: *mut u8) {
    system_error_d1(p)
}
unsafe extern "C" fn d_address_space_exhausted(p: *mut u8) {
    address_space_exhausted_d1(p)
}
unsafe extern "C" fn d_std_system_error(p: *mut u8) {
    std_system_error_d1(p)
}
unsafe extern "C" fn d_std_runtime_error(p: *mut u8) {
    std_runtime_error_d1(p)
}

unsafe fn errno() -> i32 {
    *__errno_location()
}

fn is_mmap_memory_error(err: i32) -> bool {
    err == L::EAGAIN || err == L::EMFILE || err == L::ENOMEM
}

/// `std::error_code(value, cat).message()`: the virtual
/// `error_category::message(int)` (cxx11 ABI), read as bytes.
pub(crate) unsafe fn error_message(code: &ErrorCode) -> Vec<u8> {
    let vtable = *code.cat as *const u8;
    let f: unsafe extern "C-unwind" fn(*mut u8, *const *const usize, i32) =
        core::mem::transmute(*(vtable.add(L::ErrorCategory_vt_message) as *const usize));
    let mut s = [0u64; L::StdString_SIZE / 8];
    let sp = s.as_mut_ptr().cast::<u8>();
    f(sp, code.cat, code.value);
    let v = std_string_bytes(sp).to_vec();
    std_string_dispose(sp);
    v
}

unsafe fn std_string_bytes<'a>(s: *const u8) -> &'a [u8] {
    let p = *(s.add(L::StdString_ptr) as *const *const u8);
    let n = *(s.add(L::StdString_len) as *const usize);
    if n == 0 { &[] } else { core::slice::from_raw_parts(p, n) }
}

/// `util::to_string(size_t)`: `Printable(v).str()`.
unsafe fn to_string_uint(v: u64) -> Vec<u8> {
    let p = printable_uint(v);
    let mut s = [0u64; L::StdString_SIZE / 8];
    let sp = s.as_mut_ptr().cast::<u8>();
    printable_to_string(sp, p.as_ptr().cast());
    let r = std_string_bytes(sp).to_vec();
    std_string_dispose(sp);
    r
}

fn printable_uint(v: u64) -> [u64; 3] {
    [L::Printable_Type_Uint as u32 as u64, v, 0]
}
pub(crate) fn printable_int(v: i64) -> [u64; 3] {
    [L::Printable_Type_Int as u32 as u64, v as u64, 0]
}
pub(crate) fn printable_str(s: &[u8]) -> [u64; 3] {
    [L::Printable_Type_String as u32 as u64, s.len() as u64, s.as_ptr() as u64]
}

/// `util::format(fmt, {values...})`, as bytes.
pub(crate) unsafe fn format(fmt: &core::ffi::CStr, values: &[[u64; 3]]) -> Vec<u8> {
    let mut s = [0u64; L::StdString_SIZE / 8];
    let sp = s.as_mut_ptr().cast::<u8>();
    util_format(sp, fmt.as_ptr().cast(), values.as_ptr().cast(), values.len());
    let r = std_string_bytes(sp).to_vec();
    std_string_dispose(sp);
    r
}

/// `throw AddressSpaceExhausted(msg)`:
/// `RuntimeError(ErrorCodes::AddressSpaceExhausted, msg)`.
#[cold]
unsafe fn throw_address_space_exhausted(msg: Vec<u8>) -> ! {
    let pe = crate::cxx::PendingException::new(L::AddressSpaceExhausted_SIZE);
    let e = pe.ptr();
    runtime_error_ctor(e, L::ErrorCodes_AddressSpaceExhausted, msg.len(), msg.as_ptr());
    drop(msg);
    *(e as *mut *const u8) = (&raw const VTABLE_ADDRESS_SPACE_EXHAUSTED).cast::<u8>().wrapping_add(16);
    pe.throw(&raw const TYPEINFO_ADDRESS_SPACE_EXHAUSTED, d_address_space_exhausted)
}

/// `SystemError(int err_no, std::string_view msg)` built in place at `e`:
/// `RuntimeError(make_status(error_code(err_no, generic_category()), msg,
/// true))`. `make_status` returns `Status(ErrorCodes::SystemError,
/// format("%1: %2 (%3)", msg, err.message(), err.value()))`; the `Status`
/// template constructor copies the formatted string (`std::string{
/// string_view{reason}}`) into `ErrorInfo::create`. The temporaries die at
/// the end of the full expression, in reverse order: the formatted string,
/// then the `message()` string. Then the `SystemError` vptr.
pub(crate) unsafe fn system_error_construct(e: *mut u8, err_no: i32, msg: &[u8]) {
    let code = ErrorCode { value: err_no, cat: generic_category() };
    let mut message = StdStringObj::new();
    let mp = message.ptr();
    let vtable = *code.cat as *const u8;
    let f: unsafe extern "C-unwind" fn(*mut u8, *const *const usize, i32) =
        core::mem::transmute(*(vtable.add(L::ErrorCategory_vt_message) as *const usize));
    f(mp, code.cat, code.value);
    message.constructed(std_string_dispose);
    let values = [printable_str(msg), printable_str(std_string_bytes(mp)), printable_int(err_no as i64)];
    let mut text = StdStringObj::new();
    let tp = text.ptr();
    util_format(tp, c"%1: %2 (%3)".as_ptr().cast(), values.as_ptr().cast(), values.len());
    text.constructed(std_string_dispose);
    let mut reason = StdStringObj::new();
    let rp = reason.ptr();
    std_string_from_bytes(rp, std_string_bytes(tp));
    reason.constructed(std_string_dispose);
    let mut status = StatusGuard(core::ptr::null_mut());
    error_info_create(&mut status.0, L::ErrorCodes_SystemError, rp);
    reason.destroy(); // moved-from: empty, local buffer
    text.destroy();
    message.destroy();
    runtime_error_from_status(e, &mut status.0);
    drop(status); // ~Status() of the moved-from status
    *(e as *mut *const u8) = (&raw const VTABLE_SYSTEM_ERROR).cast::<u8>().wrapping_add(16);
}

/// `throw SystemError(err_no, msg)` where `msg` is a temporary `std::string`
/// of the throw expression: it is destroyed after the exception object is
/// built, before the throw.
#[cold]
pub(crate) unsafe fn throw_system_error_temp(err_no: i32, msg: &mut crate::cxx::StdStringObj) -> ! {
    let pe = crate::cxx::PendingException::new(L::SystemError_SIZE);
    system_error_construct(pe.ptr(), err_no, crate::serializer::s_bytes(msg.ptr()));
    msg.destroy();
    pe.throw(&raw const TYPEINFO_SYSTEM_ERROR, d_system_error)
}

/// `throw SystemError(err_no, msg)`.
#[cold]
pub(crate) unsafe fn throw_system_error(err_no: i32, msg: &[u8]) -> ! {
    let pe = crate::cxx::PendingException::new(L::SystemError_SIZE);
    system_error_construct(pe.ptr(), err_no, msg);
    pe.throw(&raw const TYPEINFO_SYSTEM_ERROR, d_system_error)
}

/// `~Status()`: `bind_ptr<ErrorInfo>::unbind`, deleting the ErrorInfo
/// (and its reason string) when the last reference goes.
unsafe fn status_unbind(info: *mut u8) {
    if info.is_null() {
        return;
    }
    let refs = &*(info.add(L::StatusErrorInfo_m_refs) as *const core::sync::atomic::AtomicU32);
    if refs.fetch_sub(1, core::sync::atomic::Ordering::AcqRel) == 1 {
        std_string_dispose(info.add(L::StatusErrorInfo_m_reason));
        operator_delete(info, L::StatusErrorInfo_SIZE);
    }
}

/// A `Status` (its `bind_ptr<ErrorInfo>`) that is unbound when dropped.
struct StatusGuard(*mut u8);
impl Drop for StatusGuard {
    fn drop(&mut self) {
        unsafe { status_unbind(self.0) }
    }
}

/// `throw std::system_error(err, std::system_category(), what)`:
/// `runtime_error(what + (": " + ec.message()))`, then `_M_code`.
#[cold]
pub(crate) unsafe fn throw_std_system_error(err: i32, what: &[u8]) -> ! {
    let code = ErrorCode { value: err, cat: system_category() };
    let mut text = what.to_vec();
    text.extend_from_slice(b": ");
    text.extend_from_slice(&error_message(&code));
    let pe = crate::cxx::PendingException::new(L::StdSystemError_SIZE);
    let e = pe.ptr();
    let mut s = StdStringObj::new();
    let sp = s.ptr();
    std_string_from_bytes(sp, &text);
    s.constructed(std_string_dispose);
    std_runtime_error_ctor(e, sp);
    s.destroy();
    *(e as *mut *const u8) = (&raw const VTABLE_STD_SYSTEM_ERROR).cast::<u8>().wrapping_add(16);
    (e.add(L::StdSystemError_code) as *mut i32).write(code.value);
    (e.add(L::StdSystemError_code + 8) as *mut *const *const usize).write(code.cat);
    pe.throw(&raw const TYPEINFO_STD_SYSTEM_ERROR, d_std_system_error)
}

/// `throw std::runtime_error(what)`.
#[cold]
unsafe fn throw_std_runtime_error(what: &[u8]) -> ! {
    let pe = crate::cxx::PendingException::new(L::StdRuntimeError_SIZE);
    let e = pe.ptr();
    let mut s = StdStringObj::new();
    let sp = s.ptr();
    std_string_from_bytes(sp, what);
    s.constructed(std_string_dispose);
    std_runtime_error_ctor(e, sp);
    s.destroy();
    pe.throw(&raw const TYPEINFO_STD_RUNTIME_ERROR, d_std_runtime_error)
}

/// `get_errno_msg(prefix, err)`: `prefix + make_basic_system_error_code(err).message()`.
unsafe fn errno_msg(prefix: &[u8], err: i32) -> Vec<u8> {
    let code = make_basic_error_code(err);
    let mut v = prefix.to_vec();
    v.extend_from_slice(&error_message(&code));
    v
}

/// `size_t round_up_to_page_size(size_t) noexcept`.
#[export_name = "_ZN5realm4util21round_up_to_page_sizeEm"]
pub unsafe extern "C" fn round_up_to_page_size(size: usize) -> usize {
    let ps = page_size();
    size.wrapping_add(ps).wrapping_sub(1) & !ps.wrapping_sub(1)
}

/// `std::unique_ptr<EncryptedFileMapping>::reset(p)`: the old mapping (if
/// any) is destroyed and freed after the new pointer is stored.
unsafe fn reset_mapping(slot: *mut *mut u8, p: *mut u8) {
    let old = *slot;
    *slot = p;
    if !old.is_null() {
        encrypted_file_mapping_d1(old);
        operator_delete(old, L::EncryptedFileMapping_SIZE);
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
        unsafe { munmap_export(self.addr, self.size) }
    }
}

/// `void* mmap(const FileAttributes&, size_t size, uint64_t offset,
/// std::unique_ptr<EncryptedFileMapping>& mapping)`.
#[export_name = "_ZN5realm4util4mmapERKNS0_14FileAttributesEmmRSt10unique_ptrINS0_20EncryptedFileMappingESt14default_deleteIS5_EE"]
pub unsafe extern "C-unwind" fn mmap_export(file: *const u8, mut size: usize, offset: u64, mapping: *mut *mut u8) -> *mut u8 {
    // _impl::SimulatedFailure::trigger_mmap(size) is empty in this build.
    let fd = *(file.add(L::FileAttributes_fd) as *const i32);
    let access = *(file.add(L::FileAttributes_access) as *const i32);
    let encryption = *(file.add(L::FileAttributes_encryption) as *const *mut u8);
    if !encryption.is_null() {
        let page_start = offset & !(page_size() as u64).wrapping_sub(1);
        size = size.wrapping_add(offset.wrapping_sub(page_start) as usize);
        size = round_up_to_page_size(size);
        let addr = mmap_anon(size);
        let cleanup = UnmapOnUnwind { addr, size };
        let mut fresh: *mut u8 = core::ptr::null_mut();
        add_mapping(&mut fresh, encryption, page_start as i64, addr, size, access);
        core::mem::forget(cleanup);
        reset_mapping(mapping, fresh);
        return addr.wrapping_sub(page_start as usize).wrapping_add(offset as usize);
    }
    reset_mapping(mapping, core::ptr::null_mut());

    let mut prot = L::PROT_READ;
    if access == L::File_access_ReadWrite {
        prot |= L::PROT_WRITE;
    }
    let addr = mmap(core::ptr::null_mut(), size, prot, L::MAP_SHARED, fd, offset as i64);
    if addr != MAP_FAILED {
        return addr;
    }
    let err = errno();
    if is_mmap_memory_error(err) {
        let m = error_message(&make_basic_error_code(err));
        throw_address_space_exhausted(format(
            c"mmap() failed: %1 (size: %2, offset: %3)",
            &[printable_str(&m), printable_uint(size as u64), printable_uint(offset)],
        ));
    }
    let msg = format(c"mmap() failed (size: %1, offset: %2", &[printable_uint(size as u64), printable_uint(offset)]);
    throw_system_error(err, &msg)
}

/// `std::unique_ptr<EncryptedFileMapping> reserve_mapping(void*, const
/// FileAttributes&, uint64_t offset)`:
/// `file.encryption->add_mapping(offset, addr, 0, file.access)`.
#[export_name = "_ZN5realm4util15reserve_mappingEPvRKNS0_14FileAttributesEm"]
pub unsafe extern "C-unwind" fn reserve_mapping(ret: *mut *mut u8, addr: *mut u8, file: *const u8, offset: u64) -> *mut *mut u8 {
    let access = *(file.add(L::FileAttributes_access) as *const i32);
    let encryption = *(file.add(L::FileAttributes_encryption) as *const *mut u8);
    add_mapping(ret, encryption, offset as i64, addr, 0, access);
    ret
}

/// `void* mmap_anon(size_t)`.
#[export_name = "_ZN5realm4util9mmap_anonEm"]
pub unsafe extern "C-unwind" fn mmap_anon(size: usize) -> *mut u8 {
    let addr = mmap(core::ptr::null_mut(), size, L::PROT_READ | L::PROT_WRITE, L::MAP_ANON | L::MAP_PRIVATE, -1, 0);
    if addr == MAP_FAILED {
        let err = errno();
        if is_mmap_memory_error(err) {
            let mut m = errno_msg(b"mmap() failed: ", err);
            m.extend_from_slice(b" size: ");
            m.extend_from_slice(&to_string_uint(size as u64));
            throw_address_space_exhausted(m);
        }
        let mut w = b"mmap() failed (size: ".to_vec();
        w.extend_from_slice(&to_string_uint(size as u64));
        w.extend_from_slice(b", offset is 0)");
        throw_std_system_error(err, &w);
    }
    addr
}

/// `void* mmap_fixed(FileDesc, void* address_request, size_t, File::AccessMode,
/// uint64_t offset)`. Returns `MAP_FAILED` as is when mmap fails.
#[export_name = "_ZN5realm4util10mmap_fixedEiPvmNS0_4File10AccessModeEm"]
pub unsafe extern "C-unwind" fn mmap_fixed(fd: i32, address_request: *mut u8, size: usize, access: i32, offset: u64) -> *mut u8 {
    let mut prot = L::PROT_READ;
    if access == L::File_access_ReadWrite {
        prot |= L::PROT_WRITE;
    }
    let addr = mmap(address_request, size, prot, L::MAP_SHARED | L::MAP_FIXED, fd, offset as i64);
    if addr != MAP_FAILED && addr != address_request {
        let mut m = errno_msg(b"mmap() failed: ", errno());
        m.extend_from_slice(b", when mapping an already reserved memory area");
        throw_std_runtime_error(&m);
    }
    addr
}

/// `void munmap(void* addr, size_t size)`: page-aligns `addr` downwards first.
#[export_name = "_ZN5realm4util6munmapEPvm"]
pub unsafe extern "C-unwind" fn munmap_export(addr: *mut u8, size: usize) {
    let shift = (addr as usize) & page_size().wrapping_sub(1);
    let addr = addr.wrapping_sub(shift);
    let size = size.wrapping_add(shift);
    if munmap(addr, size) != 0 {
        let err = errno();
        throw_std_system_error(err, b"munmap() failed");
    }
}

/// `void msync(FileDesc, void* addr, size_t size)`: retries on EINTR, at most
/// 1000 times.
#[export_name = "_ZN5realm4util5msyncEiPvm"]
pub unsafe extern "C-unwind" fn msync_export(_fd: i32, addr: *mut u8, size: usize) {
    let mut retries_left: i32 = 1000;
    while msync(addr, size, L::MS_SYNC) != 0 {
        let err = errno();
        retries_left -= 1;
        if retries_left < 0 {
            throw_std_system_error(err, b"msync() retries exhausted");
        }
        if err != L::EINTR {
            throw_std_system_error(err, b"msync() failed");
        }
    }
}

/// `void do_encryption_read_barrier(const void*, size_t, EncryptedFileMapping*, bool)`.
#[export_name = "_ZN5realm4util26do_encryption_read_barrierEPKvmPNS0_20EncryptedFileMappingEb"]
pub unsafe extern "C-unwind" fn do_encryption_read_barrier(addr: *const u8, size: usize, mapping: *mut u8, to_modify: i32) {
    read_barrier(mapping, addr, size, to_modify as u8 != 0)
}

/// `void do_encryption_write_barrier(const void*, size_t, EncryptedFileMapping*)`.
#[export_name = "_ZN5realm4util27do_encryption_write_barrierEPKvmPNS0_20EncryptedFileMappingE"]
pub unsafe extern "C-unwind" fn do_encryption_write_barrier(addr: *const u8, size: usize, mapping: *mut u8) {
    write_barrier(mapping, addr, size)
}
