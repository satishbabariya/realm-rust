//! Port of `upstream/src/realm/util/encrypted_file_mapping.cpp`: the page
//! cipher `AESCryptor` (OpenSSL EVP AES-256-CBC + HMAC-SHA224), the shared
//! per-file state `EncryptedFile`, the per-mapping page-state machine
//! `EncryptedFileMapping`, the data/file size conversions and
//! `DecryptionFailed::get_message_with_bt`. `DecryptionFailed`'s constructor
//! is emitted (as a weak symbol) only by this object, so it is defined here;
//! its vtable, typeinfo and destructors live with the other exception classes
//! in `exceptions.rs`.
//!
//! File format (unchanged by the port, and why it matters): data is split in
//! 4096-byte pages; every 64 data pages are preceded by one 4096-byte page of
//! 64-byte `IVTable`s `{ u32 iv1; u8 hmac1[28]; u32 iv2; u8 hmac2[28]; }`.
//! A page is encrypted with AES-256-CBC, key `m_key[0..32]`, IV
//! `iv1 (4 bytes) || data_pos (8 bytes, little endian) || 0 (4 bytes)`, and
//! authenticated with HMAC-SHA224 keyed by `m_key[32..64]` over the
//! ciphertext. Writing copies `(iv1, hmac1)` to `(iv2, hmac2)` and bumps
//! `iv1` (skipping 0, which means "never written"). The IVs are counters, so
//! two identical write sequences produce identical files.
//!
//! Heap fidelity: the object layouts are libstdc++'s (`std::vector<IVTable>`,
//! `std::vector<bool>`, `std::vector<PageState>`, `std::vector<Mapping*>`);
//! every growth path mirrors libstdc++'s (`reserve` allocates exactly,
//! `_M_default_append` / `_M_fill_insert` / `_M_realloc_insert` grow to
//! `size + max(size, n)`, then move and free the old block with a sized
//! delete). `std::vector<bool>::assign(size(), false)` clears the whole
//! storage, as `_M_initialize_value` does.
//!
//! Locks: `CheckedLockGuard` is a `std::unique_lock<std::mutex>`;
//! `pthread_mutex_lock` failing throws `std::system_error` through
//! `std::__throw_system_error`. In the C++ `noexcept` functions (and the
//! destructor) that, like any exception, calls `std::terminate`, mirrored
//! with `cxx::noexcept`.
//!
//! `REALM_ASSERT` is compiled out in this build and `validate_page` /
//! `validate` are empty without `REALM_DEBUG`.

use crate::abi::layout as L;
use crate::backtrace::{backtrace_capture, backtrace_d1, backtrace_print};
use crate::cxx::{noexcept, operator_new, operator_new_array, CxxObj, PendingException, StdStringObj};
use crate::exceptions::file_access_error_c1;
use crate::file::{get_size_static_fd, read_static, write_static};
use crate::file_mapper::printable_str;
use crate::serializer::s_bytes;
use crate::sha_crypto::hmac_sha224;
use crate::to_string::{
    destroy_stringstream, ostream_insert, ostream_insert_long, release_stringstream_buf, stringstream_ctor,
    stringstream_str, Ostream, STRINGSTREAM_WORDS,
};
use crate::to_string::format as util_format;
use crate::unicode::std_string_dispose;

const _: () = assert!(
    L::EncryptedFile_SIZE == 248
        && L::EncryptedFile_mutex == 0
        && L::EncryptedFile_fd == 40
        && L::EncryptedFile_cryptor == 48
        && L::EncryptedFile_mappings == 224
        && L::AESCryptor_SIZE == 176
        && L::AESCryptor_m_ctx == 0
        && L::AESCryptor_m_key == 8
        && L::AESCryptor_m_iv_buffer == 72
        && L::AESCryptor_m_iv_buffer_cache == 96
        && L::AESCryptor_m_iv_blocks_read == 120
        && L::AESCryptor_m_rw_buffer == 160
        && L::AESCryptor_m_dst_buffer == 168
        && L::StdVectorBool_SIZE == 40
        && L::StdVector_SIZE == 24
        && L::StdVector_start == 0
        && L::StdVector_finish == 8
        && L::StdVector_end_of_storage == 16
        && L::EncryptedFileMapping_SIZE == 72
        && L::EncryptedFileMapping_m_file == 0
        && L::EncryptedFileMapping_m_addr == 8
        && L::EncryptedFileMapping_m_first_page == 16
        && L::EncryptedFileMapping_m_page_state == 24
        && L::EncryptedFileMapping_m_access == 48
        && L::EncryptedFileMapping_m_observer == 56
        && L::EncryptedFileMapping_m_marker == 64
        && L::DecryptionFailed_SIZE == L::FileAccessError_SIZE
        && L::Backtrace_SIZE == 24
        && L::StdRuntimeError_SIZE == 16
);

const PAGE: usize = 4096; // encryption_page_size
const PAGES_PER_BLOCK: usize = 64; // encryption_page_size / sizeof(IVTable)
const IVT: usize = 64; // sizeof(IVTable)

// enum EncryptionMode (OpenSSL: EVP_CipherInit_ex's `enc`)
const MODE_ENCRYPT: i32 = 1;
const MODE_DECRYPT: i32 = 0;
// enum class IVLookupMode
const USE_CACHE: i32 = 0;
const REFETCH: i32 = 1;
// enum class ReadResult
const RR_EOF: i32 = 0;
const RR_UNINITIALIZED: i32 = 1;
const RR_INTERRUPTED_FIRST_WRITE: i32 = 2;
const RR_STALE_HMAC: i32 = 3;
const RR_FAILED: i32 = 4;
const RR_SUCCESS: i32 = 5;
// enum PageState
const UP_TO_DATE: u8 = 1;
const STALE_IV: u8 = 2;
const WRITABLE: u8 = 4;
const DIRTY: u8 = 8;

extern "C" {
    fn EVP_CIPHER_CTX_new() -> *mut u8;
    fn EVP_CIPHER_CTX_reset(ctx: *mut u8) -> i32;
    fn EVP_CIPHER_CTX_free(ctx: *mut u8);
    fn EVP_CIPHER_CTX_set_padding(ctx: *mut u8, pad: i32) -> i32;
    fn EVP_aes_256_cbc() -> *const u8;
    fn EVP_CipherInit_ex(ctx: *mut u8, cipher: *const u8, imp: *mut u8, key: *const u8, iv: *const u8, enc: i32)
        -> i32;
    fn EVP_CipherUpdate(ctx: *mut u8, out: *mut u8, outl: *mut i32, input: *const u8, inl: i32) -> i32;
    fn EVP_CipherFinal_ex(ctx: *mut u8, out: *mut u8, outl: *mut i32) -> i32;

    fn pthread_mutex_lock(m: *mut u8) -> i32;
    fn pthread_mutex_unlock(m: *mut u8) -> i32;
    fn sched_yield() -> i32;
    fn fsync(fd: i32) -> i32;
    fn memcpy(d: *mut u8, s: *const u8, n: usize) -> *mut u8;
    fn memmove(d: *mut u8, s: *const u8, n: usize) -> *mut u8;
    fn memset(d: *mut u8, c: i32, n: usize) -> *mut u8;

    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
    #[link_name = "_ZNSt6chrono3_V212steady_clock3nowEv"]
    fn steady_clock_now() -> i64;

    #[link_name = "_ZSt4cerr"]
    static mut STD_CERR: u8;
    #[link_name = "_ZTISt13runtime_error"]
    static STD_RUNTIME_ERROR_TI: u8;
}

extern "C-unwind" {
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
    #[link_name = "_ZSt20__throw_system_errori"]
    fn throw_system_error_int(err: i32) -> !;
    #[link_name = "_ZNSt13runtime_errorC1EPKc"]
    fn std_runtime_error_c1(this: *mut u8, what: *const u8);
    #[link_name = "_ZNSt13runtime_errorD1Ev"]
    fn std_runtime_error_d1(this: *mut u8);
    #[link_name = "_ZSt4endlIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_"]
    fn std_endl(out: *mut Ostream) -> *mut Ostream;
}

#[inline]
unsafe fn fld<T>(p: *const u8, off: usize) -> *mut T {
    p.add(off) as *mut T
}

// --- position arithmetic (all in `SizeType` / `size_t`, as the C++) ---------

#[inline]
fn page_index(data_pos: i64) -> usize {
    (data_pos / PAGE as i64) as usize
}
#[inline]
fn page_count(size: i64) -> usize {
    (size.wrapping_add(PAGE as i64 - 1) / PAGE as i64) as usize
}
#[inline]
fn block_index(data_pos: i64) -> usize {
    page_index(data_pos) / PAGES_PER_BLOCK
}
#[inline]
fn block_count(data_size: i64) -> usize {
    (page_count(data_size) + PAGES_PER_BLOCK - 1) / PAGES_PER_BLOCK
}
/// `data_pos + (block_index + 1) * 4096` (a `long + size_t`, so unsigned).
#[inline]
fn data_pos_to_file_pos(data_pos: i64) -> i64 {
    (data_pos as u64).wrapping_add(((block_index(data_pos) + 1) * PAGE) as u64) as i64
}
#[inline]
fn file_pos_to_data_pos(file_pos: i64) -> i64 {
    let metadata_page_count = (page_index(file_pos) + PAGES_PER_BLOCK) / (PAGES_PER_BLOCK + 1);
    (file_pos as u64).wrapping_sub((metadata_page_count * PAGE) as u64) as i64
}
#[inline]
fn iv_table_pos(data_pos: i64) -> i64 {
    let index = page_index(data_pos);
    let metadata_block = block_index(data_pos);
    let metadata_index = index & (PAGES_PER_BLOCK - 1);
    (metadata_block * (PAGES_PER_BLOCK + 1) * PAGE + metadata_index * IVT) as i64
}
#[inline]
fn iv_table_block_pos(data_pos: i64) -> i64 {
    (block_index(data_pos) * (PAGES_PER_BLOCK + 1) * PAGE) as i64
}
#[inline]
fn iv_table_size(data_size: i64) -> usize {
    block_count(data_size) * PAGES_PER_BLOCK
}

// --- libstdc++ std::vector<T> for trivially copyable T, by element size ---

#[repr(C)]
pub(crate) struct RawVec {
    pub(crate) start: *mut u8,
    pub(crate) finish: *mut u8,
    pub(crate) eos: *mut u8,
}

impl RawVec {
    pub(crate) unsafe fn at<'a>(p: *mut u8) -> &'a mut RawVec {
        &mut *(p as *mut RawVec)
    }
    pub(crate) fn len(&self, esz: usize) -> usize {
        (self.finish as usize - self.start as usize) / esz
    }
    pub(crate) fn cap(&self, esz: usize) -> usize {
        (self.eos as usize - self.start as usize) / esz
    }
    /// `_M_deallocate(start, eos - start)`: sized delete, skipped when null.
    pub(crate) unsafe fn free_storage(&mut self) {
        if !self.start.is_null() {
            operator_delete(self.start, self.eos as usize - self.start as usize);
        }
    }
    /// Replace the storage with `len` fresh elements holding the old ones.
    pub(crate) unsafe fn relocate(&mut self, new_start: *mut u8, new_cap_bytes: usize, used_bytes: usize) {
        let old = self.len_bytes();
        if old > 0 {
            memmove(new_start, self.start, old);
        }
        self.free_storage();
        self.start = new_start;
        self.finish = new_start.add(used_bytes);
        self.eos = new_start.add(new_cap_bytes);
    }
    pub(crate) fn len_bytes(&self) -> usize {
        self.finish as usize - self.start as usize
    }
}

fn max_size(esz: usize) -> usize {
    isize::MAX as usize / esz
}

/// `_M_check_len(n, what)`: `size + max(size, n)`, clamped to `max_size()`.
unsafe fn check_len(size: usize, n: usize, esz: usize, what: &core::ffi::CStr) -> usize {
    let max = max_size(esz);
    if max - size < n {
        throw_length_error(what.as_ptr().cast());
    }
    let len = size.wrapping_add(size.max(n));
    if len < size || len > max {
        max
    } else {
        len
    }
}

/// `reserve(n)`.
unsafe fn vec_reserve(v: *mut u8, n: usize, esz: usize) {
    let v = RawVec::at(v);
    if n > max_size(esz) {
        throw_length_error(c"vector::reserve".as_ptr().cast());
    }
    if v.cap(esz) < n {
        let used = v.len_bytes();
        let p = operator_new(n * esz);
        v.relocate(p, n * esz, used);
    }
}

/// `resize(n)` / `resize(n, Clean)` of a vector of zero-initialised
/// trivially copyable elements: `_M_default_append` / `_M_fill_insert` at the
/// end when growing (both grow by `_M_check_len`), `_M_erase_at_end` when
/// shrinking.
pub(crate) unsafe fn vec_resize_zero(v: *mut u8, n: usize, esz: usize, what: &core::ffi::CStr) {
    let v = RawVec::at(v);
    let size = v.len(esz);
    if n <= size {
        v.finish = v.start.add(n * esz);
        return;
    }
    let add = n - size;
    if v.cap(esz) - size >= add {
        memset(v.finish, 0, add * esz);
        v.finish = v.finish.add(add * esz);
        return;
    }
    let len = check_len(size, add, esz, what);
    let p = operator_new(len * esz);
    memset(p.add(size * esz), 0, add * esz);
    v.relocate(p, len * esz, n * esz);
}

/// `push_back(p)` on a `std::vector<T*>`, through `_M_realloc_insert`.
unsafe fn vec_push_ptr(v: *mut u8, item: *mut u8) {
    let v = RawVec::at(v);
    if v.finish != v.eos {
        *(v.finish as *mut *mut u8) = item;
        v.finish = v.finish.add(8);
        return;
    }
    let size = v.len(8);
    let len = check_len(size, 1, 8, c"vector::_M_realloc_insert");
    let p = if len != 0 { operator_new(len * 8) } else { core::ptr::null_mut() };
    *(p.add(size * 8) as *mut *mut u8) = item;
    v.relocate(p, len * 8, (size + 1) * 8);
}

// --- libstdc++ std::vector<bool> -------------------------------------------

#[repr(C)]
pub(crate) struct BitVec {
    pub(crate) start_p: *mut u64,
    pub(crate) start_off: u32,
    _pad0: u32,
    pub(crate) finish_p: *mut u64,
    pub(crate) finish_off: u32,
    _pad1: u32,
    pub(crate) eos: *mut u64,
}

impl BitVec {
    pub(crate) unsafe fn at<'a>(p: *mut u8) -> &'a mut BitVec {
        &mut *(p as *mut BitVec)
    }
    pub(crate) fn size(&self) -> usize {
        (self.finish_p as usize - self.start_p as usize) * 8 + self.finish_off as usize
    }
    pub(crate) fn capacity(&self) -> usize {
        (self.eos as usize - self.start_p as usize) * 8
    }
    pub(crate) unsafe fn get(&self, i: usize) -> bool {
        (*self.start_p.add(i / 64) >> (i % 64)) & 1 != 0
    }
    pub(crate) unsafe fn set(&mut self, i: usize, v: bool) {
        let w = self.start_p.add(i / 64);
        if v {
            *w |= 1u64 << (i % 64);
        } else {
            *w &= !(1u64 << (i % 64));
        }
    }
    pub(crate) fn set_finish(&mut self, n: usize) {
        self.finish_p = self.start_p.wrapping_add(n / 64);
        self.finish_off = (n % 64) as u32;
    }
    /// `resize(n)`: `_M_erase_at_end` or `_M_fill_insert(end(), n - size(),
    /// false)`.
    pub(crate) unsafe fn resize(&mut self, n: usize) {
        let size = self.size();
        if n < size {
            self.set_finish(n);
            return;
        }
        let add = n - size;
        if add == 0 {
            return;
        }
        if self.capacity() - size >= add {
            for i in size..n {
                self.set(i, false);
            }
            self.set_finish(n);
            return;
        }
        // `_M_check_len(add, "vector<bool>::_M_fill_insert")`.
        let max = (isize::MAX as usize) - 63;
        if max - size < add {
            throw_length_error(c"vector<bool>::_M_fill_insert".as_ptr().cast());
        }
        let mut len = size + size.max(add);
        if len < size || len > max {
            len = max;
        }
        let words = (len + 63) / 64;
        let q = operator_new(words * 8) as *mut u64;
        // Zeroed so `set` never reads uninitialised words (libstdc++ leaves
        // the bits past n unspecified; nothing reads them).
        core::ptr::write_bytes(q, 0, words);
        // `_M_copy_aligned(begin(), position)`: the whole words, then the bits.
        let full = size / 64;
        if full > 0 {
            memmove(q.cast(), self.start_p.cast(), full * 8);
        }
        let old_start = self.start_p;
        let old_eos = self.eos;
        self.start_p = q;
        for i in full * 64..size {
            let b = (*old_start.add(i / 64) >> (i % 64)) & 1 != 0;
            self.set(i, b);
        }
        for i in size..n {
            self.set(i, false);
        }
        if !old_start.is_null() {
            operator_delete(old_start.cast(), old_eos as usize - old_start as usize);
        }
        self.eos = q.add(words);
        self.set_finish(n);
    }
}

// --- the mutex -------------------------------------------------------------

/// `CheckedLockGuard lock(mutex)`; unlocks when dropped (also on unwind).
struct LockGuard(*mut u8);

impl LockGuard {
    unsafe fn new(m: *mut u8) -> Self {
        let r = pthread_mutex_lock(m);
        if r != 0 {
            throw_system_error_int(r);
        }
        LockGuard(m)
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        unsafe {
            pthread_mutex_unlock(self.0);
        }
    }
}

// --- AESCryptor ------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct IvTable {
    iv1: u32,
    hmac1: [u8; 28],
    iv2: u32,
    hmac2: [u8; 28],
}
const _: () = assert!(core::mem::size_of::<IvTable>() == IVT);

type Hmac = [u8; 28];

#[inline]
unsafe fn ctx_of(this: *const u8) -> *mut u8 {
    *fld::<*mut u8>(this, L::AESCryptor_m_ctx)
}
#[inline]
unsafe fn key_of(this: *const u8) -> *const u8 {
    this.add(L::AESCryptor_m_key)
}
#[inline]
unsafe fn rw_of(this: *const u8) -> *mut u8 {
    *fld::<*mut u8>(this, L::AESCryptor_m_rw_buffer)
}
#[inline]
unsafe fn dst_buf_of(this: *const u8) -> *mut u8 {
    *fld::<*mut u8>(this, L::AESCryptor_m_dst_buffer)
}
#[inline]
unsafe fn iv_buffer<'a>(this: *mut u8) -> &'a mut RawVec {
    RawVec::at(this.add(L::AESCryptor_m_iv_buffer))
}
#[inline]
unsafe fn iv_cache<'a>(this: *mut u8) -> &'a mut RawVec {
    RawVec::at(this.add(L::AESCryptor_m_iv_buffer_cache))
}
#[inline]
unsafe fn blocks_read<'a>(this: *mut u8) -> &'a mut BitVec {
    BitVec::at(this.add(L::AESCryptor_m_iv_blocks_read))
}
#[inline]
unsafe fn iv_at(v: &RawVec, i: usize) -> *mut IvTable {
    (v.start as *mut IvTable).add(i)
}

/// `delete[]` of a `unique_ptr<char[]>` member if set (on unwind).
struct ArrayGuard(*mut u8);
impl Drop for ArrayGuard {
    fn drop(&mut self) {
        unsafe { operator_delete_array(self.0) }
    }
}

/// `AESCryptor(const char* key)`: `m_key` (64 bytes), the empty vectors, then
/// `m_rw_buffer(new char[4096])`, `m_dst_buffer(new char[4096])`, then
/// `m_ctx = EVP_CIPHER_CTX_new()`, throwing through `handle_error()` if null.
#[export_name = "_ZN5realm4util10AESCryptorC1EPKc"]
pub unsafe extern "C-unwind" fn aes_cryptor_c1(this: *mut u8, key: *const u8) {
    memcpy(this.add(L::AESCryptor_m_key), key, 64);
    memset(this.add(L::AESCryptor_m_iv_buffer), 0, L::StdVector_SIZE);
    memset(this.add(L::AESCryptor_m_iv_buffer_cache), 0, L::StdVector_SIZE);
    memset(this.add(L::AESCryptor_m_iv_blocks_read), 0, L::StdVectorBool_SIZE);
    let rw = operator_new_array(PAGE);
    *fld::<*mut u8>(this, L::AESCryptor_m_rw_buffer) = rw;
    let rw_guard = ArrayGuard(rw);
    let dst = operator_new_array(PAGE);
    *fld::<*mut u8>(this, L::AESCryptor_m_dst_buffer) = dst;
    let dst_guard = ArrayGuard(dst);
    let ctx = EVP_CIPHER_CTX_new();
    *fld::<*mut u8>(this, L::AESCryptor_m_ctx) = ctx;
    if ctx.is_null() {
        aes_cryptor_handle_error(this);
    }
    core::mem::forget(dst_guard);
    core::mem::forget(rw_guard);
}

#[export_name = "_ZN5realm4util10AESCryptorC2EPKc"]
pub unsafe extern "C-unwind" fn aes_cryptor_c2(this: *mut u8, key: *const u8) {
    aes_cryptor_c1(this, key)
}

/// `~AESCryptor()`: `EVP_CIPHER_CTX_cleanup` (`_reset`), `_free`, then the
/// members in reverse order.
#[export_name = "_ZN5realm4util10AESCryptorD1Ev"]
pub unsafe extern "C" fn aes_cryptor_d1(this: *mut u8) {
    let ctx = ctx_of(this);
    EVP_CIPHER_CTX_reset(ctx);
    EVP_CIPHER_CTX_free(ctx);
    let dst = dst_buf_of(this);
    if !dst.is_null() {
        operator_delete_array(dst);
    }
    let rw = rw_of(this);
    if !rw.is_null() {
        operator_delete_array(rw);
    }
    let b = blocks_read(this);
    if !b.start_p.is_null() {
        operator_delete(b.start_p.cast(), b.eos as usize - b.start_p as usize);
    }
    iv_cache(this).free_storage();
    iv_buffer(this).free_storage();
}

#[export_name = "_ZN5realm4util10AESCryptorD2Ev"]
pub unsafe extern "C" fn aes_cryptor_d2(this: *mut u8) {
    aes_cryptor_d1(this)
}

unsafe extern "C" fn d_std_runtime_error(p: *mut u8) {
    std_runtime_error_d1(p)
}

/// `void handle_error()`: `throw std::runtime_error("Error occurred in
/// encryption layer")`.
#[export_name = "_ZN5realm4util10AESCryptor12handle_errorEv"]
#[cold]
pub unsafe extern "C-unwind" fn aes_cryptor_handle_error(_this: *mut u8) -> ! {
    let pe = PendingException::new(L::StdRuntimeError_SIZE);
    std_runtime_error_c1(pe.ptr(), c"Error occurred in encryption layer".as_ptr().cast());
    pe.throw(&raw const STD_RUNTIME_ERROR_TI, d_std_runtime_error)
}

/// `void set_data_size(SizeType)`: reserve the IV tables for the new size,
/// the cache to the same capacity, and one "block read" bit per 64 tables.
#[export_name = "_ZN5realm4util10AESCryptor13set_data_sizeEl"]
pub unsafe extern "C-unwind" fn aes_cryptor_set_data_size(this: *mut u8, new_data_size: i64) {
    vec_reserve(this.add(L::AESCryptor_m_iv_buffer), iv_table_size(new_data_size), IVT);
    let cap = iv_buffer(this).cap(IVT);
    vec_reserve(this.add(L::AESCryptor_m_iv_buffer_cache), cap, IVT);
    blocks_read(this).resize(cap / 64);
}

/// `IVTable& get_iv_table(FileDesc, SizeType data_pos, IVLookupMode) noexcept`.
#[export_name = "_ZN5realm4util10AESCryptor12get_iv_tableEilNS1_12IVLookupModeE"]
pub unsafe extern "C" fn aes_cryptor_get_iv_table(this: *mut u8, fd: i32, data_pos: i64, mode: i32) -> *mut u8 {
    noexcept(|| get_iv_table(this, fd, data_pos, mode)).cast()
}

unsafe fn get_iv_table(this: *mut u8, fd: i32, data_pos: i64, mode: i32) -> *mut IvTable {
    let idx = page_index(data_pos);
    if mode != USE_CACHE || idx >= iv_buffer(this).len(IVT) || !blocks_read(this).get(block_index(data_pos)) {
        aes_cryptor_read_iv_block(this, fd, data_pos);
    }
    *iv_at(iv_cache(this), idx) = *iv_at(iv_buffer(this), idx);
    iv_at(iv_buffer(this), idx)
}

/// `void read_iv_block(FileDesc, SizeType data_pos)`: the whole block of 64
/// IV tables, growing both vectors to cover it first.
#[export_name = "_ZN5realm4util10AESCryptor13read_iv_blockEil"]
pub unsafe extern "C-unwind" fn aes_cryptor_read_iv_block(this: *mut u8, fd: i32, data_pos: i64) {
    let idx = block_index(data_pos) * PAGES_PER_BLOCK;
    if idx + PAGES_PER_BLOCK > iv_buffer(this).len(IVT) {
        vec_resize_zero(this.add(L::AESCryptor_m_iv_buffer), idx + PAGES_PER_BLOCK, IVT, c"vector::_M_default_append");
        let n = iv_buffer(this).len(IVT);
        vec_resize_zero(this.add(L::AESCryptor_m_iv_buffer_cache), n, IVT, c"vector::_M_default_append");
    }
    let iv_pos = iv_table_block_pos(data_pos);
    read_static(fd, iv_pos, iv_at(iv_buffer(this), idx).cast(), PAGE);
    blocks_read(this).set(block_index(data_pos), true);
}

/// `void calculate_hmac(Hmac&) const`: HMAC-SHA224 of `m_rw_buffer`, keyed by
/// the second half of the key.
#[export_name = "_ZNK5realm4util10AESCryptor14calculate_hmacERSt5arrayIhLm28EE"]
pub unsafe extern "C" fn aes_cryptor_calculate_hmac(this: *const u8, hmac: *mut u8) {
    hmac_sha224(rw_of(this), PAGE, hmac, key_of(this).add(32));
}

/// `bool constant_time_equals(const Hmac&, const Hmac&) const`.
#[export_name = "_ZNK5realm4util10AESCryptor20constant_time_equalsERKSt5arrayIhLm28EES5_"]
pub unsafe extern "C" fn aes_cryptor_constant_time_equals(_this: *const u8, a: *const u8, b: *const u8) -> bool {
    constant_time_equals(&*(a as *const Hmac), &*(b as *const Hmac))
}

fn constant_time_equals(a: &Hmac, b: &Hmac) -> bool {
    let mut result = 0u8;
    for i in 0..28 {
        result |= a[i] ^ b[i];
    }
    result == 0
}

/// `bool refresh_iv(FileDesc, size_t page_ndx)`: re-read the IV block if
/// needed; true (and the cache updated) if the page's IV table changed.
#[export_name = "_ZN5realm4util10AESCryptor10refresh_ivEim"]
pub unsafe extern "C-unwind" fn aes_cryptor_refresh_iv(this: *mut u8, fd: i32, page_ndx: usize) -> bool {
    if page_ndx >= iv_buffer(this).len(IVT) || !blocks_read(this).get(page_ndx / PAGES_PER_BLOCK) {
        aes_cryptor_read_iv_block(this, fd, (page_ndx as i64).wrapping_mul(PAGE as i64));
    }
    let cur = iv_at(iv_buffer(this), page_ndx);
    let cached = iv_at(iv_cache(this), page_ndx);
    if *cur != *cached {
        *cached = *cur;
        return true;
    }
    false
}

/// `void invalidate_ivs() noexcept`: `m_iv_blocks_read.assign(size(),
/// false)`, which clears the whole storage (`_M_initialize_value`).
#[export_name = "_ZN5realm4util10AESCryptor14invalidate_ivsEv"]
pub unsafe extern "C" fn aes_cryptor_invalidate_ivs(this: *mut u8) {
    let b = blocks_read(this);
    if !b.start_p.is_null() {
        memset(b.start_p.cast(), 0, b.eos as usize - b.start_p as usize);
    }
}

#[inline]
unsafe fn observer_seen(observer: *mut u8) -> bool {
    let vt = *(observer as *const *const usize);
    let f: unsafe extern "C-unwind" fn(*mut u8) -> bool = core::mem::transmute(*vt);
    f(observer)
}

/// `ReadResult read(FileDesc, SizeType pos, char* dst, WriteObserver*)`: one
/// attempt when no other writer is seen, otherwise retries (re-fetching the
/// IVs) until the result is consistent, the data stops changing, or 5 s pass.
#[export_name = "_ZN5realm4util10AESCryptor4readEilPcPNS0_13WriteObserverE"]
pub unsafe extern "C-unwind" fn aes_cryptor_read(this: *mut u8, fd: i32, pos: i64, dst: *mut u8, observer: *mut u8) -> i32 {
    let mut iv: u32 = 0;
    let mut hmac: Hmac = [0; 28];
    if observer.is_null() || observer_seen(observer) {
        return attempt_read(this, fd, pos, dst, USE_CACHE, &mut iv, &mut hmac);
    }

    let mut retry_count: usize = 0;
    let mut last: (u32, Hmac) = (0, [0; 28]);
    let retry_start_time = steady_clock_now();
    let mut num_identical_reads: usize = 1;
    let mut result = RR_SUCCESS;
    while retry_count <= 5 || (retry_count.wrapping_sub(num_identical_reads) > 1 && retry_count < 20) {
        result = attempt_read(this, fd, pos, dst, if retry_count == 0 { USE_CACHE } else { REFETCH }, &mut iv, &mut hmac);
        match result {
            RR_SUCCESS | RR_EOF | RR_UNINITIALIZED => return result,
            _ => {}
        }

        let elapsed = steady_clock_now().wrapping_sub(retry_start_time);
        if retry_count > 0 && elapsed > 5_000_000_000 {
            let values = [
                [L::Printable_Type_Int as u32 as u64, (elapsed / 1_000_000_000) as u64, 0],
                [L::Printable_Type_Uint as u32 as u64, retry_count as u64, 0],
            ];
            let mut s = StdStringObj::new();
            util_format(
                s.ptr(),
                c"unable to decrypt after %1 seconds (retry_count=%2)".as_ptr().cast(),
                values.as_ptr().cast(),
                values.len(),
            );
            s.constructed(std_string_dispose);
            let pe = PendingException::new(L::DecryptionFailed_SIZE);
            decryption_failed_c1(pe.ptr(), s.ptr());
            pe.throw(crate::exceptions::DecryptionFailed::TI.as_ptr().cast(), d_decryption_failed)
        }

        let cur = (iv, hmac);
        if retry_count != 0 {
            if last == cur {
                num_identical_reads += 1;
            }
            sched_yield();
        }
        last = cur;
        retry_count += 1;

        if observer_seen(observer) {
            break;
        }
    }
    result
}

#[export_name = "_ZN5realm4util10AESCryptor12attempt_readEilPcNS1_12IVLookupModeERjRSt5arrayIhLm28EE"]
pub unsafe extern "C-unwind" fn aes_cryptor_attempt_read(
    this: *mut u8,
    fd: i32,
    pos: i64,
    dst: *mut u8,
    iv_mode: i32,
    iv_out: *mut u32,
    hmac: *mut u8,
) -> i32 {
    attempt_read(this, fd, pos, dst, iv_mode, &mut *iv_out, &mut *(hmac as *mut Hmac))
}

unsafe fn attempt_read(
    this: *mut u8,
    fd: i32,
    pos: i64,
    dst: *mut u8,
    iv_mode: i32,
    iv_out: &mut u32,
    hmac: &mut Hmac,
) -> i32 {
    let iv = aes_cryptor_get_iv_table(this, fd, pos, iv_mode) as *mut IvTable;
    *iv_out = (*iv).iv1;
    if (*iv).iv1 == 0 {
        *hmac = [0; 28];
        return RR_UNINITIALIZED;
    }

    let rw = rw_of(this);
    let actual = read_static(fd, data_pos_to_file_pos(pos), rw, PAGE);
    if actual < PAGE {
        return RR_EOF;
    }

    aes_cryptor_calculate_hmac(this, hmac.as_mut_ptr());
    if !constant_time_equals(hmac, &(*iv).hmac1) {
        if (*iv).iv2 == 0 {
            return RR_INTERRUPTED_FIRST_WRITE;
        }
        if constant_time_equals(hmac, &(*iv).hmac2) {
            // Un-bump the IV: the write with the bumped IV never happened.
            memcpy(iv.cast(), (iv as *const u8).add(32), 32);
        } else {
            let all_zero = core::slice::from_raw_parts(rw, actual).iter().all(|&c| c == 0);
            if all_zero {
                return RR_STALE_HMAC;
            }
            return RR_FAILED;
        }
    }

    // Decrypt to the scratch buffer first, then copy.
    let d = dst_buf_of(this);
    aes_cryptor_crypt(this, MODE_DECRYPT, pos, d, rw, iv as *const u8);
    memcpy(dst, d, PAGE);
    RR_SUCCESS
}

/// `std::cerr << what << std::hex << pos << std::endl`.
unsafe fn cerr_report(what: &[u8], pos: i64) {
    let cerr = &raw mut STD_CERR;
    let out = ostream_insert(cerr, what.as_ptr(), what.len() as isize);
    crate::global_key::set_flags_field(out, L::IosFmt_basefield, L::IosFmt_hex);
    let out = ostream_insert_long(out, pos);
    std_endl(out);
}

/// `void try_read_block(FileDesc, SizeType pos, char* dst) noexcept`: a
/// best-effort decrypt for diagnostics, reporting on `std::cerr`.
#[export_name = "_ZN5realm4util10AESCryptor14try_read_blockEilPc"]
pub unsafe extern "C" fn aes_cryptor_try_read_block(this: *mut u8, fd: i32, pos: i64, dst: *mut u8) {
    noexcept(|| try_read_block(this, fd, pos, dst))
}

unsafe fn try_read_block(this: *mut u8, fd: i32, pos: i64, dst: *mut u8) {
    let rw = rw_of(this);
    let bytes_read = read_static(fd, data_pos_to_file_pos(pos), rw, PAGE);

    if bytes_read == 0 {
        cerr_report(b"Read failed: 0x", pos);
        memset(dst, 0x55, PAGE);
        return;
    }

    let iv = get_iv_table(this, fd, pos, REFETCH);
    if (*iv).iv1 == 0 {
        cerr_report(b"Block never written: 0x", pos);
        memset(dst, 0xAA, PAGE);
        return;
    }

    let mut hmac: Hmac = [0; 28];
    aes_cryptor_calculate_hmac(this, hmac.as_mut_ptr());
    if !constant_time_equals(&hmac, &(*iv).hmac1) {
        if (*iv).iv2 == 0 {
            cerr_report(b"First write interrupted: 0x", pos);
        }
        if constant_time_equals(&hmac, &(*iv).hmac2) {
            cerr_report(b"Restore old IV: 0x", pos);
            memcpy(iv.cast(), (iv as *const u8).add(32), 32);
        } else {
            cerr_report(b"Checksum failed: 0x", pos);
        }
    }
    crypt(this, MODE_DECRYPT, pos, dst, rw, iv as *const u8);
}

#[inline]
unsafe fn marker_call(marker: *mut u8, slot: usize, pos: Option<i64>) {
    let vt = *(marker as *const *const usize);
    match pos {
        Some(p) => {
            let f: unsafe extern "C-unwind" fn(*mut u8, u64) = core::mem::transmute(*vt.add(slot));
            f(marker, p as u64)
        }
        None => {
            let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(*vt.add(slot));
            f(marker)
        }
    }
}

/// `void write(FileDesc, SizeType pos, const char* src, WriteMarker*)
/// noexcept`: bump the IV, encrypt, HMAC, then write the IV table and the page.
#[export_name = "_ZN5realm4util10AESCryptor5writeEilPKcPNS0_11WriteMarkerE"]
pub unsafe extern "C" fn aes_cryptor_write(this: *mut u8, fd: i32, pos: i64, src: *const u8, marker: *mut u8) {
    noexcept(|| write(this, fd, pos, src, marker))
}

unsafe fn write(this: *mut u8, fd: i32, pos: i64, src: *const u8, marker: *mut u8) {
    let iv = get_iv_table(this, fd, pos, USE_CACHE);
    let rw = rw_of(this);

    // this also copies the hmac
    memcpy((iv as *mut u8).add(32), iv as *const u8, 32);
    loop {
        (*iv).iv1 = (*iv).iv1.wrapping_add(1);
        // 0 is reserved for never-been-used
        if (*iv).iv1 == 0 {
            (*iv).iv1 = 1;
        }
        crypt(this, MODE_ENCRYPT, pos, rw, src, iv as *const u8);
        hmac_sha224(rw, PAGE, (*iv).hmac1.as_mut_ptr(), key_of(this).add(32));
        if (*iv).hmac1 != (*iv).hmac2 {
            break;
        }
    }

    if !marker.is_null() {
        marker_call(marker, 0, Some(pos));
    }
    write_static(fd, iv_table_pos(pos), iv as *const u8, IVT);
    write_static(fd, data_pos_to_file_pos(pos), rw, PAGE);
    if !marker.is_null() {
        marker_call(marker, 1, None);
    }
    *iv_at(iv_cache(this), page_index(pos)) = *iv;
}

/// `void crypt(EncryptionMode, SizeType pos, char* dst, const char* src,
/// const char* stored_iv) noexcept`.
#[export_name = "_ZN5realm4util10AESCryptor5cryptENS1_14EncryptionModeElPcPKcS5_"]
pub unsafe extern "C" fn aes_cryptor_crypt(
    this: *mut u8,
    mode: i32,
    pos: i64,
    dst: *mut u8,
    src: *const u8,
    stored_iv: *const u8,
) {
    noexcept(|| crypt(this, mode, pos, dst, src, stored_iv))
}

unsafe fn crypt(this: *mut u8, mode: i32, pos: i64, dst: *mut u8, src: *const u8, stored_iv: *const u8) {
    let mut iv = [0u8; 16];
    memcpy(iv.as_mut_ptr(), stored_iv, 4);
    iv[4..12].copy_from_slice(&pos.to_le_bytes());

    let ctx = ctx_of(this);
    if EVP_CipherInit_ex(ctx, EVP_aes_256_cbc(), core::ptr::null_mut(), key_of(this), iv.as_ptr(), mode) == 0 {
        aes_cryptor_handle_error(this);
    }
    let mut len: i32 = 0;
    // zero padding: always a whole page
    EVP_CIPHER_CTX_set_padding(ctx, 0);
    if EVP_CipherUpdate(ctx, dst, &mut len, src, PAGE as i32) == 0 {
        aes_cryptor_handle_error(this);
    }
    if EVP_CipherFinal_ex(ctx, dst.offset(len as isize), &mut len) == 0 {
        aes_cryptor_handle_error(this);
    }
}

// --- EncryptedFile -----------------------------------------------------------

#[inline]
unsafe fn ef_mutex(ef: *mut u8) -> *mut u8 {
    ef.add(L::EncryptedFile_mutex)
}
#[inline]
unsafe fn ef_fd(ef: *const u8) -> i32 {
    *fld::<i32>(ef, L::EncryptedFile_fd)
}
#[inline]
unsafe fn ef_cryptor(ef: *mut u8) -> *mut u8 {
    ef.add(L::EncryptedFile_cryptor)
}
#[inline]
unsafe fn ef_mappings<'a>(ef: *mut u8) -> &'a [*mut u8] {
    let v = RawVec::at(ef.add(L::EncryptedFile_mappings));
    let n = v.len(8);
    if n == 0 {
        &[]
    } else {
        core::slice::from_raw_parts(v.start as *const *mut u8, n)
    }
}

/// `EncryptedFile(const char* key, FileDesc fd)`.
#[export_name = "_ZN5realm4util13EncryptedFileC1EPKci"]
pub unsafe extern "C-unwind" fn encrypted_file_c1(this: *mut u8, key: *const u8, fd: i32) {
    memset(ef_mutex(this), 0, L::StdMutex_SIZE);
    *fld::<i32>(this, L::EncryptedFile_fd) = fd;
    aes_cryptor_c1(ef_cryptor(this), key);
    memset(this.add(L::EncryptedFile_mappings), 0, L::StdVector_SIZE);
}

#[export_name = "_ZN5realm4util13EncryptedFileC2EPKci"]
pub unsafe extern "C-unwind" fn encrypted_file_c2(this: *mut u8, key: *const u8, fd: i32) {
    encrypted_file_c1(this, key, fd)
}

/// Destroys and frees a fresh `EncryptedFileMapping` on unwind
/// (`~unique_ptr`).
struct MappingGuard(*mut u8);
impl Drop for MappingGuard {
    fn drop(&mut self) {
        unsafe {
            mapping_d1(self.0);
            operator_delete(self.0, L::EncryptedFileMapping_SIZE);
        }
    }
}

/// Frees the storage of a mapping whose constructor threw.
struct StorageGuard(*mut u8);
impl Drop for StorageGuard {
    fn drop(&mut self) {
        unsafe { operator_delete(self.0, L::EncryptedFileMapping_SIZE) }
    }
}

/// `std::unique_ptr<EncryptedFileMapping> add_mapping(SizeType file_offset,
/// void* addr, size_t size, File::AccessMode)` (sret): `make_unique`, then
/// registered in `mappings` under the lock.
#[export_name = "_ZN5realm4util13EncryptedFile11add_mappingElPvmNS0_4File10AccessModeE"]
pub unsafe extern "C-unwind" fn encrypted_file_add_mapping(
    ret: *mut *mut u8,
    this: *mut u8,
    file_offset: i64,
    addr: *mut u8,
    size: usize,
    access: i32,
) -> *mut *mut u8 {
    let m = operator_new(L::EncryptedFileMapping_SIZE);
    let storage = StorageGuard(m);
    mapping_c1(m, this, file_offset, addr, size, access, core::ptr::null_mut(), core::ptr::null_mut());
    core::mem::forget(storage);
    let owned = MappingGuard(m);
    {
        let _lock = LockGuard::new(ef_mutex(this));
        vec_push_ptr(this.add(L::EncryptedFile_mappings), m);
    }
    core::mem::forget(owned);
    *ret = m;
    ret
}

/// `void mark_data_as_possibly_stale()`.
#[export_name = "_ZN5realm4util13EncryptedFile27mark_data_as_possibly_staleEv"]
pub unsafe extern "C-unwind" fn encrypted_file_mark_data_as_possibly_stale(this: *mut u8) {
    let _lock = LockGuard::new(ef_mutex(this));
    aes_cryptor_invalidate_ivs(ef_cryptor(this));
    for &m in ef_mappings(this) {
        mapping_mark_pages_for_iv_check(m);
    }
}

// --- EncryptedFileMapping ------------------------------------------------------

#[inline]
unsafe fn m_file(m: *const u8) -> *mut u8 {
    *fld::<*mut u8>(m, L::EncryptedFileMapping_m_file)
}
#[inline]
unsafe fn m_addr(m: *const u8) -> *mut u8 {
    *fld::<*mut u8>(m, L::EncryptedFileMapping_m_addr)
}
#[inline]
unsafe fn m_first_page(m: *const u8) -> usize {
    *fld::<usize>(m, L::EncryptedFileMapping_m_first_page)
}
#[inline]
unsafe fn page_state_vec(m: *mut u8) -> *mut u8 {
    m.add(L::EncryptedFileMapping_m_page_state)
}
#[inline]
unsafe fn page_states<'a>(m: *mut u8) -> &'a mut [u8] {
    let v = RawVec::at(page_state_vec(m));
    let n = v.len(1);
    if n == 0 {
        &mut []
    } else {
        core::slice::from_raw_parts_mut(v.start, n)
    }
}
#[inline]
unsafe fn ps_len(m: *mut u8) -> usize {
    RawVec::at(page_state_vec(m)).len(1)
}
#[inline]
unsafe fn ps_at<'a>(m: *mut u8, i: usize) -> &'a mut u8 {
    &mut *RawVec::at(page_state_vec(m)).start.add(i)
}
#[inline]
fn is(s: u8, p: u8) -> bool {
    s & p != 0
}
#[inline]
fn is_not(s: u8, p: u8) -> bool {
    s & p == 0
}

/// `EncryptedFileMapping(EncryptedFile&, SizeType file_offset, void* addr,
/// size_t size, File::AccessMode, WriteObserver*, WriteMarker*)`.
#[export_name = "_ZN5realm4util20EncryptedFileMappingC1ERNS0_13EncryptedFileElPvmNS0_4File10AccessModeEPNS0_13WriteObserverEPNS0_11WriteMarkerE"]
pub unsafe extern "C-unwind" fn mapping_c1(
    this: *mut u8,
    file: *mut u8,
    file_offset: i64,
    addr: *mut u8,
    size: usize,
    access: i32,
    observer: *mut u8,
    marker: *mut u8,
) {
    *fld::<*mut u8>(this, L::EncryptedFileMapping_m_file) = file;
    *fld::<*mut u8>(this, L::EncryptedFileMapping_m_addr) = core::ptr::null_mut();
    memset(page_state_vec(this), 0, L::StdVector_SIZE);
    *fld::<i32>(this, L::EncryptedFileMapping_m_access) = access;
    *fld::<*mut u8>(this, L::EncryptedFileMapping_m_observer) = observer;
    *fld::<*mut u8>(this, L::EncryptedFileMapping_m_marker) = marker;
    struct PsGuard(*mut u8);
    impl Drop for PsGuard {
        fn drop(&mut self) {
            unsafe { RawVec::at(self.0).free_storage() }
        }
    }
    let g = PsGuard(page_state_vec(this));
    mapping_set(this, addr, size, file_offset);
    core::mem::forget(g);
}

#[export_name = "_ZN5realm4util20EncryptedFileMappingC2ERNS0_13EncryptedFileElPvmNS0_4File10AccessModeEPNS0_13WriteObserverEPNS0_11WriteMarkerE"]
pub unsafe extern "C-unwind" fn mapping_c2(
    this: *mut u8,
    file: *mut u8,
    file_offset: i64,
    addr: *mut u8,
    size: usize,
    access: i32,
    observer: *mut u8,
    marker: *mut u8,
) {
    mapping_c1(this, file, file_offset, addr, size, access, observer, marker)
}

/// `~EncryptedFileMapping()`: flush (read-write mappings), unregister, then
/// free the page states.
#[export_name = "_ZN5realm4util20EncryptedFileMappingD1Ev"]
pub unsafe extern "C" fn mapping_d1(this: *mut u8) {
    noexcept(|| {
        let file = m_file(this);
        let _lock = LockGuard::new(ef_mutex(file));
        if *fld::<i32>(this, L::EncryptedFileMapping_m_access) == L::File_access_ReadWrite {
            do_flush(this);
        }
        let v = RawVec::at(file.add(L::EncryptedFile_mappings));
        if let Some(i) = ef_mappings(file).iter().position(|&m| m == this) {
            // `erase(it)`: move the tail down, drop the last slot.
            let p = v.start.add(i * 8);
            let tail = v.finish as usize - p as usize - 8;
            if tail > 0 {
                memmove(p, p.add(8), tail);
            }
            v.finish = v.finish.sub(8);
        }
    });
    RawVec::at(page_state_vec(this)).free_storage();
}

#[export_name = "_ZN5realm4util20EncryptedFileMappingD2Ev"]
pub unsafe extern "C" fn mapping_d2(this: *mut u8) {
    mapping_d1(this)
}

/// `uint16_t get_offset_of_address(const void*) const noexcept`.
#[export_name = "_ZNK5realm4util20EncryptedFileMapping21get_offset_of_addressEPKv"]
pub unsafe extern "C" fn mapping_get_offset_of_address(_this: *const u8, addr: *const u8) -> u16 {
    (addr as usize & (PAGE - 1)) as u16
}

/// `size_t get_local_index_of_address(const void*, size_t offset) const noexcept`.
#[export_name = "_ZNK5realm4util20EncryptedFileMapping26get_local_index_of_addressEPKvm"]
pub unsafe extern "C" fn mapping_get_local_index_of_address(this: *const u8, addr: *const u8, offset: usize) -> usize {
    local_index(this, addr, offset)
}

#[inline]
unsafe fn local_index(this: *const u8, addr: *const u8, offset: usize) -> usize {
    (addr as usize).wrapping_sub(m_addr(this) as usize).wrapping_add(offset) / PAGE
}

/// `bool contains_page(size_t block_in_file) const noexcept`.
#[export_name = "_ZNK5realm4util20EncryptedFileMapping13contains_pageEm"]
pub unsafe extern "C" fn mapping_contains_page(this: *const u8, block_in_file: usize) -> bool {
    contains_page(this as *mut u8, block_in_file)
}

#[inline]
unsafe fn contains_page(this: *mut u8, block_in_file: usize) -> bool {
    block_in_file.wrapping_sub(m_first_page(this)) < ps_len(this)
}

/// `char* page_addr(size_t local_ndx) const noexcept`.
#[export_name = "_ZNK5realm4util20EncryptedFileMapping9page_addrEm"]
pub unsafe extern "C" fn mapping_page_addr(this: *const u8, local_ndx: usize) -> *mut u8 {
    page_addr(this, local_ndx)
}

#[inline]
unsafe fn page_addr(this: *const u8, local_ndx: usize) -> *mut u8 {
    m_addr(this).wrapping_add(local_ndx * PAGE)
}

/// `SizeType page_pos(size_t local_ndx) const noexcept`.
#[export_name = "_ZNK5realm4util20EncryptedFileMapping8page_posEm"]
pub unsafe extern "C" fn mapping_page_pos(this: *const u8, local_ndx: usize) -> i64 {
    page_pos(this, local_ndx)
}

#[inline]
unsafe fn page_pos(this: *const u8, local_ndx: usize) -> i64 {
    (local_ndx.wrapping_add(m_first_page(this)) as i64).wrapping_mul(PAGE as i64)
}

/// `bool copy_up_to_date_page(size_t local_ndx) noexcept`: copy the page from
/// another mapping that has it up to date (and not being written).
#[export_name = "_ZN5realm4util20EncryptedFileMapping20copy_up_to_date_pageEm"]
pub unsafe extern "C" fn mapping_copy_up_to_date_page(this: *mut u8, local_ndx: usize) -> bool {
    let ndx_in_file = local_ndx + m_first_page(this);
    for &m in ef_mappings(m_file(this)) {
        if m == this || !contains_page(m, ndx_in_file) {
            continue;
        }
        let other_ndx = ndx_in_file - m_first_page(m);
        let other_state = *ps_at(m, other_ndx);
        if is(other_state, WRITABLE) || is_not(other_state, UP_TO_DATE) {
            continue;
        }
        memcpy(page_addr(this, local_ndx), page_addr(m, other_ndx), PAGE);
        let s = ps_at(this, local_ndx);
        *s |= UP_TO_DATE;
        *s &= !STALE_IV;
        return true;
    }
    false
}

/// `bool check_possibly_stale_page(size_t local_ndx) noexcept`: for a
/// possibly-stale page, re-check its IV and update every mapping's state.
#[export_name = "_ZN5realm4util20EncryptedFileMapping25check_possibly_stale_pageEm"]
pub unsafe extern "C" fn mapping_check_possibly_stale_page(this: *mut u8, local_ndx: usize) -> bool {
    noexcept(|| check_possibly_stale_page(this, local_ndx))
}

unsafe fn check_possibly_stale_page(this: *mut u8, local_ndx: usize) -> bool {
    if is_not(*ps_at(this, local_ndx), STALE_IV) {
        return false;
    }
    let ndx_in_file = local_ndx + m_first_page(this);
    let file = m_file(this);
    let did_change = aes_cryptor_refresh_iv(ef_cryptor(file), ef_fd(file), ndx_in_file);
    for &m in ef_mappings(file) {
        if !contains_page(m, ndx_in_file) {
            continue;
        }
        let state = ps_at(m, ndx_in_file - m_first_page(m));
        if is(*state, STALE_IV) {
            *state &= !STALE_IV;
            if !did_change {
                *state |= UP_TO_DATE;
            }
        }
    }
    !did_change
}

unsafe extern "C" fn d_decryption_failed(p: *mut u8) {
    crate::exceptions::DecryptionFailed::d1(p)
}

/// `[[noreturn]] void throw_decryption_error(size_t local_ndx, std::string_view
/// msg)`: `throw DecryptionFailed(format("page %1 in file of size %2 %3",
/// ...))`.
#[export_name = "_ZN5realm4util20EncryptedFileMapping22throw_decryption_errorEmSt17basic_string_viewIcSt11char_traitsIcEE"]
#[cold]
pub unsafe extern "C-unwind" fn mapping_throw_decryption_error(
    this: *mut u8,
    local_ndx: usize,
    msg_len: usize,
    msg_ptr: *const u8,
) -> ! {
    let fs = get_size_static_fd(ef_fd(m_file(this))) as usize;
    let pe = PendingException::new(L::DecryptionFailed_SIZE);
    let values = [
        [L::Printable_Type_Uint as u32 as u64, (local_ndx + m_first_page(this)) as u64, 0],
        [L::Printable_Type_Uint as u32 as u64, fs as u64, 0],
        printable_str(if msg_len == 0 { &[] } else { core::slice::from_raw_parts(msg_ptr, msg_len) }),
    ];
    let mut s = StdStringObj::new();
    util_format(s.ptr(), c"page %1 in file of size %2 %3".as_ptr().cast(), values.as_ptr().cast(), values.len());
    s.constructed(std_string_dispose);
    decryption_failed_c1(pe.ptr(), s.ptr());
    s.destroy();
    pe.throw(crate::exceptions::DecryptionFailed::TI.as_ptr().cast(), d_decryption_failed)
}

unsafe fn throw_decryption_error(this: *mut u8, local_ndx: usize, msg: &[u8]) -> ! {
    mapping_throw_decryption_error(this, local_ndx, msg.len(), msg.as_ptr())
}

/// `void refresh_page(size_t local_ndx, bool to_modify)`.
#[export_name = "_ZN5realm4util20EncryptedFileMapping12refresh_pageEmb"]
pub unsafe extern "C-unwind" fn mapping_refresh_page(this: *mut u8, local_ndx: usize, to_modify: i32) {
    refresh_page(this, local_ndx, to_modify as u8 != 0)
}

unsafe fn refresh_page(this: *mut u8, local_ndx: usize, to_modify: bool) {
    if mapping_copy_up_to_date_page(this, local_ndx) || mapping_check_possibly_stale_page(this, local_ndx) {
        return;
    }

    let addr = page_addr(this, local_ndx);
    let file = m_file(this);
    let observer = *fld::<*mut u8>(this, L::EncryptedFileMapping_m_observer);
    match aes_cryptor_read(ef_cryptor(file), ef_fd(file), page_pos(this, local_ndx), addr, observer) {
        RR_EOF => {
            if !to_modify {
                throw_decryption_error(this, local_ndx, b"is out of bounds");
            }
        }
        RR_UNINITIALIZED => {
            if !to_modify {
                throw_decryption_error(this, local_ndx, b"has never been written to");
            }
        }
        RR_INTERRUPTED_FIRST_WRITE => {
            if !to_modify {
                throw_decryption_error(
                    this,
                    local_ndx,
                    b"has never been successfully written to, but a write was begun",
                );
            }
        }
        RR_STALE_HMAC => {}
        RR_FAILED => throw_decryption_error(
            this,
            local_ndx,
            b"failed the HMAC check. Either the encryption key is incorrect or data is corrupted",
        ),
        _ => {}
    }
    *ps_at(this, local_ndx) |= UP_TO_DATE;
}

/// `void mark_pages_for_iv_check()`: up-to-date clean pages become
/// possibly-stale.
#[export_name = "_ZN5realm4util20EncryptedFileMapping23mark_pages_for_iv_checkEv"]
pub unsafe extern "C-unwind" fn mapping_mark_pages_for_iv_check(this: *mut u8) {
    for state in page_states(this).iter_mut() {
        if is(*state, UP_TO_DATE) && is_not(*state, DIRTY | WRITABLE) {
            *state &= !UP_TO_DATE;
            *state |= STALE_IV;
        }
    }
}

/// `void write_and_update_all(size_t local_ndx, uint16_t offset, uint16_t
/// size) noexcept`: propagate the written bytes to the other mappings.
#[export_name = "_ZN5realm4util20EncryptedFileMapping20write_and_update_allEmtt"]
pub unsafe extern "C" fn mapping_write_and_update_all(this: *mut u8, local_ndx: usize, offset: i32, size: i32) {
    write_and_update_all(this, local_ndx, offset as u16 as usize, size as u16 as usize)
}

unsafe fn write_and_update_all(this: *mut u8, local_ndx: usize, offset: usize, size: usize) {
    let ndx_in_file = local_ndx + m_first_page(this);
    for &m in ef_mappings(m_file(this)) {
        if m == this || !contains_page(m, ndx_in_file) {
            continue;
        }
        let other_local_ndx = ndx_in_file - m_first_page(m);
        let state = ps_at(m, other_local_ndx);
        if is(*state, UP_TO_DATE) {
            memcpy(page_addr(m, other_local_ndx).add(offset), page_addr(this, local_ndx).add(offset), size);
        } else if is(*state, STALE_IV) {
            // a possibly stale page gets the whole page
            memcpy(page_addr(m, other_local_ndx), page_addr(this, local_ndx), PAGE);
            *state |= UP_TO_DATE;
            *state &= !STALE_IV;
        }
    }
    let s = ps_at(this, local_ndx);
    *s |= DIRTY;
    *s &= !WRITABLE;
}

/// `void validate_page(size_t) noexcept`: debug builds only.
#[export_name = "_ZN5realm4util20EncryptedFileMapping13validate_pageEm"]
pub unsafe extern "C" fn mapping_validate_page(_this: *mut u8, _local_ndx: usize) {}

/// `void validate() noexcept`: debug builds only.
#[export_name = "_ZN5realm4util20EncryptedFileMapping8validateEv"]
pub unsafe extern "C" fn mapping_validate(_this: *mut u8) {}

/// `void do_flush(bool skip_validate) noexcept`: encrypt and write every dirty
/// page.
#[export_name = "_ZN5realm4util20EncryptedFileMapping8do_flushEb"]
pub unsafe extern "C" fn mapping_do_flush(this: *mut u8, _skip_validate: i32) {
    do_flush(this)
}

unsafe fn do_flush(this: *mut u8) {
    let file = m_file(this);
    let marker = *fld::<*mut u8>(this, L::EncryptedFileMapping_m_marker);
    let mut i = 0;
    while i < ps_len(this) {
        if is(*ps_at(this, i), DIRTY) {
            aes_cryptor_write(ef_cryptor(file), ef_fd(file), page_pos(this, i), page_addr(this, i), marker);
            *ps_at(this, i) &= !DIRTY;
        }
        i += 1;
    }
}

/// `void flush(bool skip_validate) noexcept`.
#[export_name = "_ZN5realm4util20EncryptedFileMapping5flushEb"]
pub unsafe extern "C" fn mapping_flush(this: *mut u8, _skip_validate: i32) {
    noexcept(|| {
        let _lock = LockGuard::new(ef_mutex(m_file(this)));
        do_flush(this);
    })
}

/// `void sync() noexcept`.
#[export_name = "_ZN5realm4util20EncryptedFileMapping4syncEv"]
pub unsafe extern "C" fn mapping_sync(this: *mut u8) {
    noexcept(|| {
        let _lock = LockGuard::new(ef_mutex(m_file(this)));
        mapping_do_sync(this);
    })
}

/// `void do_sync() noexcept`: flush, then `fsync`.
#[export_name = "_ZN5realm4util20EncryptedFileMapping7do_syncEv"]
pub unsafe extern "C" fn mapping_do_sync(this: *mut u8) {
    do_flush(this);
    fsync(ef_fd(m_file(this)));
}

/// `void write_barrier(const void* addr, size_t size) noexcept`.
#[export_name = "_ZN5realm4util20EncryptedFileMapping13write_barrierEPKvm"]
pub unsafe extern "C" fn mapping_write_barrier(this: *mut u8, addr: *const u8, size: usize) {
    noexcept(|| {
        let _lock = LockGuard::new(ef_mutex(m_file(this)));
        let mut local_ndx = local_index(this, addr, 0);
        let mut offset_in_page = (addr as usize).wrapping_sub(page_addr(this, local_ndx) as usize) as u16 as usize;
        let mut size = size.wrapping_add(offset_in_page);
        while size > 0 {
            let bytes_in_page = (PAGE.min(size).wrapping_sub(offset_in_page)) as u16 as usize;
            write_and_update_all(this, local_ndx, offset_in_page, bytes_in_page);
            size = size.wrapping_sub(offset_in_page + bytes_in_page);
            offset_in_page = 0;
            local_ndx += 1;
        }
    })
}

/// `void read_barrier(const void* addr, size_t size, bool to_modify)`.
#[export_name = "_ZN5realm4util20EncryptedFileMapping12read_barrierEPKvmb"]
pub unsafe extern "C-unwind" fn mapping_read_barrier(this: *mut u8, addr: *const u8, size: usize, to_modify: i32) {
    let to_modify = to_modify as u8 != 0;
    let _lock = LockGuard::new(ef_mutex(m_file(this)));
    let begin = local_index(this, addr, 0);
    let end = local_index(this, addr, size.wrapping_sub(1));
    let mut local_ndx = begin;
    while local_ndx <= end {
        if is_not(*ps_at(this, local_ndx), UP_TO_DATE) {
            refresh_page(this, local_ndx, to_modify);
        }
        if to_modify {
            *ps_at(this, local_ndx) |= WRITABLE;
        }
        local_ndx += 1;
    }
}

/// `void extend_to(SizeType offset, size_t new_size)`.
#[export_name = "_ZN5realm4util20EncryptedFileMapping9extend_toElm"]
pub unsafe extern "C-unwind" fn mapping_extend_to(this: *mut u8, offset: i64, new_size: usize) {
    let file = m_file(this);
    let _lock = LockGuard::new(ef_mutex(file));
    vec_resize_zero(page_state_vec(this), page_count(new_size as i64), 1, c"vector::_M_fill_insert");
    aes_cryptor_set_data_size(ef_cryptor(file), offset.wrapping_add(new_size as i64));
}

/// `void set(void* new_addr, size_t new_size, SizeType new_file_offset)`.
#[export_name = "_ZN5realm4util20EncryptedFileMapping3setEPvml"]
pub unsafe extern "C-unwind" fn mapping_set(this: *mut u8, new_addr: *mut u8, new_size: usize, new_file_offset: i64) {
    let file = m_file(this);
    let _lock = LockGuard::new(ef_mutex(file));
    aes_cryptor_set_data_size(ef_cryptor(file), new_file_offset.wrapping_add(new_size as i64));

    do_flush(this);
    *fld::<*mut u8>(this, L::EncryptedFileMapping_m_addr) = new_addr;
    *fld::<usize>(this, L::EncryptedFileMapping_m_first_page) = (new_file_offset / PAGE as i64) as usize;
    let v = RawVec::at(page_state_vec(this));
    v.finish = v.start; // clear()
    vec_resize_zero(page_state_vec(this), new_size / PAGE, 1, c"vector::_M_fill_insert");
}

// --- size conversions ----------------------------------------------------------

/// `SizeType encrypted_size_to_data_size(SizeType) noexcept`.
#[export_name = "_ZN5realm4util27encrypted_size_to_data_sizeEl"]
pub extern "C" fn encrypted_size_to_data_size(size: i64) -> i64 {
    if size == 0 {
        0
    } else {
        file_pos_to_data_pos(size)
    }
}

/// `SizeType data_size_to_encrypted_size(SizeType) noexcept`: rounded up to a
/// whole page, then mapped to its file position.
#[export_name = "_ZN5realm4util27data_size_to_encrypted_sizeEl"]
pub extern "C" fn data_size_to_encrypted_size(mut size: i64) -> i64 {
    let r = size % PAGE as i64;
    size = size.wrapping_add(if r != 0 { PAGE as i64 - r } else { 0 });
    data_pos_to_file_pos(size)
}

// --- DecryptionFailed --------------------------------------------------------

/// `DecryptionFailed(const std::string& msg)`: `FileAccessError(
/// ErrorCodes::DecryptionFailed, get_message_with_bt(msg), std::string())`;
/// the empty path string is made first, the message second, both destroyed
/// after the base is built.
#[export_name = "_ZN5realm4util16DecryptionFailedC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn decryption_failed_c1(this: *mut u8, msg: *const u8) {
    let text = s_bytes(msg);
    let mut m = StdStringObj::new();
    decryption_failed_get_message_with_bt(m.ptr(), text.len(), text.as_ptr());
    m.constructed(std_string_dispose);
    let mb = s_bytes(m.ptr());
    file_access_error_c1(this, L::ErrorCodes_DecryptionFailed, mb.len(), mb.as_ptr(), 0, b"".as_ptr(), 0);
    m.destroy();
    *(this as *mut *const u8) =
        (crate::exceptions::DecryptionFailed::VTABLE.as_ptr() as *const u8).wrapping_add(16);
}

#[export_name = "_ZN5realm4util16DecryptionFailedC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn decryption_failed_c2(this: *mut u8, msg: *const u8) {
    decryption_failed_c1(this, msg)
}

unsafe fn destroy_backtrace(p: *mut u8) {
    backtrace_d1(p)
}

/// `static std::string get_message_with_bt(std::string_view msg)` (sret):
/// `format("Decryption failed: %1\n%2\n", msg, ss.str())` where `ss` holds
/// the printed `Backtrace::capture()`. The `str()` temporary dies first,
/// then the stream (its buffer through the inlined destructor's sized
/// delete), then the backtrace.
#[export_name = "_ZN5realm4util16DecryptionFailed19get_message_with_btB5cxx11ESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn decryption_failed_get_message_with_bt(
    ret: *mut u8,
    len: usize,
    data: *const u8,
) -> *mut u8 {
    let mut bt: CxxObj<{ L::Backtrace_SIZE / 8 }> = CxxObj::new();
    backtrace_capture(bt.ptr());
    bt.constructed(destroy_backtrace);
    let mut ss: CxxObj<STRINGSTREAM_WORDS> = CxxObj::new();
    stringstream_ctor(ss.ptr());
    ss.constructed(destroy_stringstream);
    backtrace_print(bt.ptr(), ss.ptr().add(L::StdStringstream_ostream));
    let mut s = StdStringObj::new();
    stringstream_str(s.ptr(), ss.ptr());
    s.constructed(std_string_dispose);
    let values = [
        printable_str(if len == 0 { &[] } else { core::slice::from_raw_parts(data, len) }),
        printable_str(s_bytes(s.ptr())),
    ];
    util_format(ret, c"Decryption failed: %1\n%2\n".as_ptr().cast(), values.as_ptr().cast(), values.len());
    s.destroy();
    release_stringstream_buf(ss.ptr());
    ss.destroy();
    bt.destroy();
    ret
}
