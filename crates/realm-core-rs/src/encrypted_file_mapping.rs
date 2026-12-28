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
//! Locks: `CheckedLockGuard` is a `std::unique_lock<std::mutex>`;
//! `pthread_mutex_lock` failing throws `std::system_error`. In the C++
//! `noexcept` functions (and the destructor) that, like any exception, calls
//! `std::terminate`, mirrored with `cxx::noexcept`.
//!
//! `REALM_ASSERT` is compiled out in this build and `validate_page` /
//! `validate` are empty without `REALM_DEBUG`.
//!
//! Deviations: the two page buffers of the cryptor are zeroed at first, and a
//! page that is not part of a mapping, or an IV block for which the bit vector
//! has no room, is a panic and not undefined behaviour.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, UnsafeCell};
use core::mem::{offset_of, size_of, ManuallyDrop};
use core::ptr::null_mut;

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::backtrace;
use crate::char_buffer::{span, CharArray};
use crate::cxx::{noexcept, OnUnwind, PendingException};
use crate::exceptions::{construct_file_error, throw_new, DecryptionFailed, FileError};
use crate::file::{get_size_static_fd, read_static, write_static};
use crate::libstdcxx::{BitVec, CxxBox, StdString, StdVec, VecCell};
use crate::memory_output_stream::Ios;
use crate::mutex::{Locked, Mutex};
use crate::sha_crypto::hmac_sha224;
use crate::to_string::{format_into, with_built_string, with_format, with_stringstream_str, OStream};
use crate::types::{Printable, StringView};

const PAGE: usize = 4096; // encryption_page_size
const PAGES_PER_BLOCK: usize = 64; // encryption_page_size / sizeof(IVTable)
const IVT: usize = 64; // sizeof(IVTable)

// enum EncryptionMode (OpenSSL: EVP_CipherInit_ex's `enc`)
const MODE_ENCRYPT: i32 = 1;
const MODE_DECRYPT: i32 = 0;
/// `IVLookupMode::UseCache`. The other mode is `Refetch`.
const USE_CACHE: i32 = 0;

/// `AESCryptor::ReadResult`
#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ReadResult {
    Eof = 0,
    Uninitialized = 1,
    InterruptedFirstWrite = 2,
    StaleHmac = 3,
    Failed = 4,
    Success = 5,
}

// enum PageState: bits
const UP_TO_DATE: u8 = 1;
/// The IV in the file can have changed.
const STALE_IV: u8 = 2;
/// Open for writing.
const WRITABLE: u8 = 4;
/// Changed, and not written to the file yet.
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

    fn fsync(fd: i32) -> i32;

    #[link_name = "_ZNSt6chrono3_V212steady_clock3nowEv"]
    fn steady_clock_now() -> i64;

    #[link_name = "_ZTISt13runtime_error"]
    static STD_RUNTIME_ERROR_TI: u8;
    #[link_name = "_ZNSt13runtime_errorD1Ev"]
    fn std_runtime_error_d1(this: *mut u8);
}

extern "C-unwind" {
    #[link_name = "_ZNSt13runtime_errorC1EPKc"]
    fn std_runtime_error_c1(this: *mut u8, what: *const u8);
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
    page_count(data_size).div_ceil(PAGES_PER_BLOCK)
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

// --- AESCryptor ------------------------------------------------------------

type Hmac = [u8; 28];
type Page = [u8; PAGE];
/// The bytes of a cipher key and a HMAC key.
type Key = [u8; 64];

/// The counter of a page and the HMAC of what was encrypted with it. No page was written with
/// counter 0.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Iv {
    counter: u32,
    hmac: Hmac,
}

/// `IVTable`: those of a page, and those of the write before.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct IvTable {
    current: Iv,
    previous: Iv,
}
const _: () = assert!(size_of::<IvTable>() == IVT);

const NO_IV: IvTable =
    IvTable { current: Iv { counter: 0, hmac: [0; 28] }, previous: Iv { counter: 0, hmac: [0; 28] } };

/// A `std::unique_ptr<char[]>` to the bytes of a page.
#[repr(transparent)]
struct PageBuffer(CharArray);

impl PageBuffer {
    fn new() -> Self {
        PageBuffer(CharArray::zeroed(PAGE)) // Throws
    }

    fn as_ptr(&self) -> *mut u8 {
        self.0.as_ptr()
    }

    fn bytes(&self) -> &Page {
        // SAFETY: the array has the size of a page and is initialized.
        unsafe { &*self.as_ptr().cast() }
    }
}

/// `AESCryptor`: encrypts and decrypts the pages of a file.
#[repr(C)]
pub struct AESCryptor {
    /// An `EVP_CIPHER_CTX` that this owns.
    ctx: *mut u8,
    key: Key,
    iv_buffer: StdVec<IvTable>,
    /// The IVs of the pages as they were last read or written.
    iv_buffer_cache: StdVec<IvTable>,
    /// For each block of IVs whether `iv_buffer` has it.
    iv_blocks_read: BitVec,
    /// The encrypted page.
    rw_buffer: PageBuffer,
    dst_buffer: PageBuffer,
}

const _: () = {
    assert!(size_of::<AESCryptor>() == L::AESCryptor_SIZE);
    assert!(offset_of!(AESCryptor, ctx) == L::AESCryptor_m_ctx && offset_of!(AESCryptor, key) == L::AESCryptor_m_key);
    assert!(offset_of!(AESCryptor, iv_buffer) == L::AESCryptor_m_iv_buffer);
    assert!(offset_of!(AESCryptor, iv_buffer_cache) == L::AESCryptor_m_iv_buffer_cache);
    assert!(offset_of!(AESCryptor, iv_blocks_read) == L::AESCryptor_m_iv_blocks_read);
    assert!(offset_of!(AESCryptor, rw_buffer) == L::AESCryptor_m_rw_buffer);
    assert!(offset_of!(AESCryptor, dst_buffer) == L::AESCryptor_m_dst_buffer);
};

/// The members are freed in the order of C++, which is the reverse of their declaration.
impl Drop for AESCryptor {
    fn drop(&mut self) {
        // SAFETY: this owns the context, which is not used again.
        unsafe {
            EVP_CIPHER_CTX_reset(self.ctx);
            EVP_CIPHER_CTX_free(self.ctx);
        }
        self.dst_buffer.0 = CharArray::NULL;
        self.rw_buffer.0 = CharArray::NULL;
        self.iv_blocks_read.free();
        self.iv_buffer_cache.free();
        self.iv_buffer.free();
    }
}

/// `throw std::runtime_error("Error occurred in encryption layer")`
#[cold]
fn throw_encryption_error() -> ! {
    let error = PendingException::new(L::StdRuntimeError_SIZE);
    // SAFETY: the storage has the size of the exception that is built in it, and the typeinfo and
    // destructor are those of its class.
    unsafe {
        std_runtime_error_c1(error.ptr(), c"Error occurred in encryption layer".as_ptr().cast()); // Throws
        error.throw(&raw const STD_RUNTIME_ERROR_TI, std_runtime_error_d1)
    }
}

/// Compares in a time that does not depend on the bytes.
fn constant_time_equals(a: &Hmac, b: &Hmac) -> bool {
    a.iter().zip(b).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
}

/// Writes `what` and the position to `std::cerr`, which then stays in hexadecimal mode.
fn report(what: &[u8], pos: i64) {
    OStream::with_cerr(|out| {
        out.write(what); // Throws
        out.ios().set_flags(Ios::BASEFIELD, Ios::HEX);
        out.long(pos).endl(); // Throws
    })
}

impl AESCryptor {
    fn new(key: &Key) -> Self {
        let rw_buffer = PageBuffer::new(); // Throws
        let dst_buffer = PageBuffer::new(); // Throws
        // SAFETY: this has no preconditions.
        let ctx = unsafe { EVP_CIPHER_CTX_new() };
        if ctx.is_null() {
            throw_encryption_error();
        }
        AESCryptor {
            ctx,
            key: *key,
            iv_buffer: StdVec::EMPTY,
            iv_buffer_cache: StdVec::EMPTY,
            iv_blocks_read: BitVec::EMPTY,
            rw_buffer,
            dst_buffer,
        }
    }

    /// Makes room for the IVs of `data_size` bytes of data.
    fn set_data_size(&mut self, data_size: i64) {
        self.iv_buffer.reserve(iv_table_size(data_size)); // Throws
        self.iv_buffer_cache.reserve(self.iv_buffer.capacity()); // Throws
        self.iv_blocks_read.resize(self.iv_buffer.capacity() / PAGES_PER_BLOCK); // Throws
    }

    fn has_iv(&mut self, page_ndx: usize) -> bool {
        page_ndx < self.iv_buffer.len() && self.iv_blocks_read.get(page_ndx / PAGES_PER_BLOCK)
    }

    /// The IVs of a page, which are also put in the cache. They are read from the file again if
    /// `refetch` is true.
    fn get_iv_table(&mut self, fd: i32, data_pos: i64, refetch: bool) -> &mut IvTable {
        let ndx = page_index(data_pos);
        if refetch || !self.has_iv(ndx) {
            noexcept(|| self.read_iv_block(fd, data_pos));
        }
        let table = &mut self.iv_buffer.as_mut_slice()[ndx];
        self.iv_buffer_cache.as_mut_slice()[ndx] = *table;
        table
    }

    /// Reads the block with the IVs of a page.
    fn read_iv_block(&mut self, fd: i32, data_pos: i64) {
        let block = block_index(data_pos);
        let (begin, end) = (block * PAGES_PER_BLOCK, (block + 1) * PAGES_PER_BLOCK);
        if end > self.iv_buffer.len() {
            self.iv_buffer.resize(end, NO_IV); // Throws
            self.iv_buffer_cache.resize(end, NO_IV); // Throws
        }
        let tables = &mut self.iv_buffer.as_mut_slice()[begin..end];
        // SAFETY: the tables have the size of a page, and any bytes are valid ones.
        unsafe { read_static(fd, iv_table_block_pos(data_pos), tables.as_mut_ptr().cast(), PAGE) }; // Throws
        self.iv_blocks_read.set(block, true);
    }

    /// The HMAC of the encrypted page.
    fn calculate_hmac(&self) -> Hmac {
        let mut hmac = [0; 28];
        let page = self.rw_buffer.bytes();
        // SAFETY: the second half of the key has the 32 bytes that this needs.
        unsafe { hmac_sha224(page.as_ptr(), PAGE, hmac.as_mut_ptr(), self.key[32..].as_ptr()) };
        hmac
    }

    /// Whether the IVs of a page in the file differ from those in the cache, which is then updated.
    fn refresh_iv(&mut self, fd: i32, page_ndx: usize) -> bool {
        if !self.has_iv(page_ndx) {
            self.read_iv_block(fd, (page_ndx as i64).wrapping_mul(PAGE as i64)); // Throws
        }
        let table = self.iv_buffer.as_slice()[page_ndx];
        core::mem::replace(&mut self.iv_buffer_cache.as_mut_slice()[page_ndx], table) != table
    }

    /// Reads and decrypts a page. If there is another writer, this tries again until the result is
    /// good or the data in the file stops changing, for at most 5 seconds.
    ///
    /// # Safety
    /// `dst` must be writable for a page, and `observer` null or a `WriteObserver`.
    unsafe fn read(&mut self, fd: i32, pos: i64, dst: *mut u8, observer: *mut u8) -> ReadResult {
        let no_concurrent_writer_seen = || {
            // SAFETY: same contract. This is the first virtual function.
            unsafe { vtable_fn::<unsafe extern "C-unwind" fn(*mut u8) -> bool>(observer, 0)(observer) } // Throws
        };
        if observer.is_null() || no_concurrent_writer_seen() {
            // SAFETY: same contract.
            return unsafe { self.attempt_read(fd, pos, dst, false).0 }; // Throws
        }

        // SAFETY: this has no preconditions.
        let now = || unsafe { steady_clock_now() };
        let start = now();
        let mut retry_count = 0usize;
        let mut last = NO_IV.current;
        let mut num_identical_reads = 1usize;
        let mut result = ReadResult::Success;
        while retry_count <= 5 || (retry_count.wrapping_sub(num_identical_reads) > 1 && retry_count < 20) {
            let current;
            // SAFETY: same contract.
            (result, current) = unsafe { self.attempt_read(fd, pos, dst, retry_count != 0) }; // Throws
            if let ReadResult::Success | ReadResult::Eof | ReadResult::Uninitialized = result {
                return result;
            }

            let elapsed = now().wrapping_sub(start);
            if retry_count > 0 && elapsed > 5_000_000_000 {
                let values = [Printable::int(elapsed / 1_000_000_000), Printable::uint(retry_count as u64)];
                let fmt = c"unable to decrypt after %1 seconds (retry_count=%2)";
                with_format(fmt, &values, |message| throw_decryption_failed(|then| then(message))) // Throws
            }

            if retry_count != 0 {
                if last == current {
                    num_identical_reads += 1;
                }
                std::thread::yield_now();
            }
            last = current;
            retry_count += 1;

            if no_concurrent_writer_seen() {
                break;
            }
        }
        result
    }

    /// Reads and decrypts a page. Also returns the counter and the HMAC of what was read.
    ///
    /// # Safety
    /// `dst` must be writable for a page.
    unsafe fn attempt_read(&mut self, fd: i32, pos: i64, dst: *mut u8, refetch: bool) -> (ReadResult, Iv) {
        let table = *self.get_iv_table(fd, pos, refetch);
        let mut read = Iv { counter: table.current.counter, hmac: [0; 28] };
        if read.counter == 0 {
            return (ReadResult::Uninitialized, read);
        }
        if self.read_page(fd, pos) < PAGE {
            return (ReadResult::Eof, read);
        }

        read.hmac = self.calculate_hmac();
        let mut counter = table.current.counter;
        if !constant_time_equals(&read.hmac, &table.current.hmac) {
            if table.previous.counter == 0 {
                return (ReadResult::InterruptedFirstWrite, read);
            }
            if !constant_time_equals(&read.hmac, &table.previous.hmac) {
                let is_zero = self.rw_buffer.bytes().iter().all(|&byte| byte == 0);
                return (if is_zero { ReadResult::StaleHmac } else { ReadResult::Failed }, read);
            }
            // The write with the current IV never happened.
            self.iv_buffer.as_mut_slice()[page_index(pos)].current = table.previous;
            counter = table.previous.counter;
        }

        // `dst` only changes if this succeeds.
        // SAFETY: the buffers and `dst` have the size of a page.
        unsafe {
            self.crypt(MODE_DECRYPT, pos, self.dst_buffer.as_ptr(), self.rw_buffer.as_ptr(), counter);
            dst.copy_from_nonoverlapping(self.dst_buffer.as_ptr(), PAGE);
        }
        (ReadResult::Success, read)
    }

    /// Reads an encrypted page into `rw_buffer`. Returns the number of bytes.
    fn read_page(&mut self, fd: i32, pos: i64) -> usize {
        // SAFETY: the buffer has the size of a page.
        unsafe { read_static(fd, data_pos_to_file_pos(pos), self.rw_buffer.as_ptr(), PAGE) } // Throws
    }

    /// Decrypts a page as far as possible, and reports what is wrong with it on `std::cerr`.
    ///
    /// # Safety
    /// `dst` must be writable for a page.
    unsafe fn try_read_block(&mut self, fd: i32, pos: i64, dst: *mut u8) {
        if self.read_page(fd, pos) == 0 {
            report(b"Read failed: 0x", pos); // Throws
            // SAFETY: same contract.
            unsafe { dst.write_bytes(0x55, PAGE) };
            return;
        }

        let table = *self.get_iv_table(fd, pos, true);
        if table.current.counter == 0 {
            report(b"Block never written: 0x", pos); // Throws
            // SAFETY: same contract.
            unsafe { dst.write_bytes(0xAA, PAGE) };
            return;
        }

        let mut counter = table.current.counter;
        let hmac = self.calculate_hmac();
        if !constant_time_equals(&hmac, &table.current.hmac) {
            if table.previous.counter == 0 {
                report(b"First write interrupted: 0x", pos); // Throws
            }
            if constant_time_equals(&hmac, &table.previous.hmac) {
                report(b"Restore old IV: 0x", pos); // Throws
                self.iv_buffer.as_mut_slice()[page_index(pos)].current = table.previous;
                counter = table.previous.counter;
            } else {
                report(b"Checksum failed: 0x", pos); // Throws
            }
        }
        // SAFETY: the buffer and `dst` have the size of a page.
        unsafe { self.crypt(MODE_DECRYPT, pos, dst, self.rw_buffer.as_ptr(), counter) }
    }

    /// Encrypts a page with the next IV, and writes the IVs and then the page.
    ///
    /// # Safety
    /// `src` must be readable for a page, and `marker` null or a `WriteMarker`.
    unsafe fn write(&mut self, fd: i32, pos: i64, src: *const u8, marker: *mut u8) {
        let mut table = *self.get_iv_table(fd, pos, false);
        table.previous = table.current;
        loop {
            // 0 is for pages that were never written.
            table.current.counter = table.current.counter.wrapping_add(1).max(1);
            // SAFETY: the buffer and `src` have the size of a page.
            unsafe { self.crypt(MODE_ENCRYPT, pos, self.rw_buffer.as_ptr(), src, table.current.counter) };
            table.current.hmac = self.calculate_hmac();
            if table.current.hmac != table.previous.hmac {
                break;
            }
        }
        let ndx = page_index(pos);
        self.iv_buffer.as_mut_slice()[ndx] = table;

        // SAFETY: same contract. The marker has the virtual functions `mark` and `unmark`. The table
        // and the buffer have these sizes.
        unsafe {
            if !marker.is_null() {
                vtable_fn::<unsafe extern "C-unwind" fn(*mut u8, u64)>(marker, 0)(marker, pos as u64); // Throws
            }
            write_static(fd, iv_table_pos(pos), (&raw const table).cast(), IVT); // Throws
            write_static(fd, data_pos_to_file_pos(pos), self.rw_buffer.as_ptr(), PAGE); // Throws
            if !marker.is_null() {
                vtable_fn::<unsafe extern "C-unwind" fn(*mut u8)>(marker, 8)(marker); // Throws
            }
        }
        self.iv_buffer_cache.as_mut_slice()[ndx] = table;
    }

    /// Encrypts or decrypts a page.
    ///
    /// # Safety
    /// `src` must be readable and `dst` writable for a page.
    unsafe fn crypt(&self, mode: i32, pos: i64, dst: *mut u8, src: *const u8, counter: u32) {
        let mut iv = [0u8; 16];
        iv[..4].copy_from_slice(&counter.to_ne_bytes());
        iv[4..12].copy_from_slice(&pos.to_le_bytes());

        let ctx = self.ctx;
        let mut len = 0;
        // SAFETY: same contract. The key and the IV have the sizes that the cipher needs. Without
        // padding, a page is encrypted to a page.
        noexcept(|| unsafe {
            if EVP_CipherInit_ex(ctx, EVP_aes_256_cbc(), null_mut(), self.key.as_ptr(), iv.as_ptr(), mode) == 0 {
                throw_encryption_error();
            }
            EVP_CIPHER_CTX_set_padding(ctx, 0);
            if EVP_CipherUpdate(ctx, dst, &mut len, src, PAGE as i32) == 0
                || EVP_CipherFinal_ex(ctx, dst.offset(len as isize), &mut len) == 0
            {
                throw_encryption_error();
            }
        })
    }
}

/// `AESCryptor(const char* key)`
///
/// # Safety
/// `this` must be writable for the class.
#[export_name = "_ZN5realm4util10AESCryptorC1EPKc"]
pub unsafe extern "C-unwind" fn aes_cryptor_c1(this: *mut AESCryptor, key: &Key) {
    // SAFETY: same contract.
    unsafe { this.write(AESCryptor::new(key)) } // Throws
}

/// The base object constructor, which is the same.
///
/// # Safety
/// `this` must be writable for the class.
#[export_name = "_ZN5realm4util10AESCryptorC2EPKc"]
pub unsafe extern "C-unwind" fn aes_cryptor_c2(this: *mut AESCryptor, key: &Key) {
    // SAFETY: same contract.
    unsafe { this.write(AESCryptor::new(key)) } // Throws
}

/// `~AESCryptor()`
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm4util10AESCryptorD1Ev"]
pub unsafe extern "C" fn aes_cryptor_d1(this: *mut AESCryptor) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

/// The base object destructor, which is the same.
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm4util10AESCryptorD2Ev"]
pub unsafe extern "C" fn aes_cryptor_d2(this: *mut AESCryptor) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

/// `void handle_error()`
#[export_name = "_ZN5realm4util10AESCryptor12handle_errorEv"]
pub extern "C-unwind" fn aes_cryptor_handle_error(_this: &AESCryptor) -> ! {
    throw_encryption_error()
}

/// `void set_data_size(SizeType)`
#[export_name = "_ZN5realm4util10AESCryptor13set_data_sizeEl"]
pub extern "C-unwind" fn aes_cryptor_set_data_size(this: &mut AESCryptor, new_data_size: i64) {
    this.set_data_size(new_data_size) // Throws
}

/// `IVTable& get_iv_table(FileDesc, SizeType data_pos, IVLookupMode) noexcept`
#[export_name = "_ZN5realm4util10AESCryptor12get_iv_tableEilNS1_12IVLookupModeE"]
pub extern "C" fn aes_cryptor_get_iv_table(this: &mut AESCryptor, fd: i32, data_pos: i64, mode: i32) -> &mut IvTable {
    this.get_iv_table(fd, data_pos, mode != USE_CACHE)
}

/// `void read_iv_block(FileDesc, SizeType data_pos)`
#[export_name = "_ZN5realm4util10AESCryptor13read_iv_blockEil"]
pub extern "C-unwind" fn aes_cryptor_read_iv_block(this: &mut AESCryptor, fd: i32, data_pos: i64) {
    this.read_iv_block(fd, data_pos) // Throws
}

/// `void calculate_hmac(Hmac&) const`
#[export_name = "_ZNK5realm4util10AESCryptor14calculate_hmacERSt5arrayIhLm28EE"]
pub extern "C" fn aes_cryptor_calculate_hmac(this: &AESCryptor, hmac: &mut Hmac) {
    *hmac = this.calculate_hmac();
}

/// `bool constant_time_equals(const Hmac&, const Hmac&) const`
#[export_name = "_ZNK5realm4util10AESCryptor20constant_time_equalsERKSt5arrayIhLm28EES5_"]
pub extern "C" fn aes_cryptor_constant_time_equals(_this: &AESCryptor, a: &Hmac, b: &Hmac) -> bool {
    constant_time_equals(a, b)
}

/// `bool refresh_iv(FileDesc, size_t page_ndx)`
#[export_name = "_ZN5realm4util10AESCryptor10refresh_ivEim"]
pub extern "C-unwind" fn aes_cryptor_refresh_iv(this: &mut AESCryptor, fd: i32, page_ndx: usize) -> bool {
    this.refresh_iv(fd, page_ndx) // Throws
}

/// `void invalidate_ivs() noexcept`
#[export_name = "_ZN5realm4util10AESCryptor14invalidate_ivsEv"]
pub extern "C" fn aes_cryptor_invalidate_ivs(this: &mut AESCryptor) {
    this.iv_blocks_read.fill_false();
}

/// `ReadResult read(FileDesc, SizeType pos, char* dst, WriteObserver*)`
///
/// # Safety
/// `dst` must be writable for a page, and `observer` null or a `WriteObserver`.
#[export_name = "_ZN5realm4util10AESCryptor4readEilPcPNS0_13WriteObserverE"]
pub unsafe extern "C-unwind" fn aes_cryptor_read(
    this: &mut AESCryptor,
    fd: i32,
    pos: i64,
    dst: *mut u8,
    observer: *mut u8,
) -> ReadResult {
    // SAFETY: same contract.
    unsafe { this.read(fd, pos, dst, observer) } // Throws
}

/// `ReadResult attempt_read(FileDesc, SizeType pos, char* dst, IVLookupMode, uint32_t& iv, Hmac&)`
///
/// # Safety
/// `dst` must be writable for a page.
#[export_name = "_ZN5realm4util10AESCryptor12attempt_readEilPcNS1_12IVLookupModeERjRSt5arrayIhLm28EE"]
pub unsafe extern "C-unwind" fn aes_cryptor_attempt_read(
    this: &mut AESCryptor,
    fd: i32,
    pos: i64,
    dst: *mut u8,
    iv_mode: i32,
    iv_out: &mut u32,
    hmac: &mut Hmac,
) -> ReadResult {
    // SAFETY: same contract.
    let (result, read) = unsafe { this.attempt_read(fd, pos, dst, iv_mode != USE_CACHE) }; // Throws
    *iv_out = read.counter;
    if result != ReadResult::Eof {
        *hmac = read.hmac;
    }
    result
}

/// `void try_read_block(FileDesc, SizeType pos, char* dst) noexcept`
///
/// # Safety
/// `dst` must be writable for a page.
#[export_name = "_ZN5realm4util10AESCryptor14try_read_blockEilPc"]
pub unsafe extern "C" fn aes_cryptor_try_read_block(this: &mut AESCryptor, fd: i32, pos: i64, dst: *mut u8) {
    // SAFETY: same contract.
    noexcept(|| unsafe { this.try_read_block(fd, pos, dst) })
}

/// `void write(FileDesc, SizeType pos, const char* src, WriteMarker*) noexcept`
///
/// # Safety
/// `src` must be readable for a page, and `marker` null or a `WriteMarker`.
#[export_name = "_ZN5realm4util10AESCryptor5writeEilPKcPNS0_11WriteMarkerE"]
pub unsafe extern "C" fn aes_cryptor_write(this: &mut AESCryptor, fd: i32, pos: i64, src: *const u8, marker: *mut u8) {
    // SAFETY: same contract.
    noexcept(|| unsafe { this.write(fd, pos, src, marker) })
}

/// `void crypt(EncryptionMode, SizeType pos, char* dst, const char* src, const char* stored_iv) noexcept`
///
/// # Safety
/// `src` must be readable and `dst` writable for a page.
#[export_name = "_ZN5realm4util10AESCryptor5cryptENS1_14EncryptionModeElPcPKcS5_"]
pub unsafe extern "C" fn aes_cryptor_crypt(
    this: &mut AESCryptor,
    mode: i32,
    pos: i64,
    dst: *mut u8,
    src: *const u8,
    stored_iv: &[u8; 4],
) {
    // SAFETY: same contract.
    unsafe { this.crypt(mode, pos, dst, src, u32::from_ne_bytes(*stored_iv)) }
}

// --- EncryptedFile -----------------------------------------------------------

/// `EncryptedFile`: what the mappings of an encrypted file share.
#[repr(C)]
pub struct EncryptedFile {
    mutex: Mutex,
    fd: i32,
    /// Only used with the mutex locked, through [`Access`].
    cryptor: UnsafeCell<AESCryptor>,
    /// The mappings of the file that exist. Only used with the mutex locked.
    mappings: VecCell<*const EncryptedFileMapping>,
}

const _: () = {
    assert!(size_of::<EncryptedFile>() == L::EncryptedFile_SIZE);
    assert!(offset_of!(EncryptedFile, mutex) == L::EncryptedFile_mutex);
    assert!(offset_of!(EncryptedFile, fd) == L::EncryptedFile_fd);
    assert!(offset_of!(EncryptedFile, cryptor) == L::EncryptedFile_cryptor);
    assert!(offset_of!(EncryptedFile, mappings) == L::EncryptedFile_mappings);
};

/// The vector of mappings is freed before the cryptor.
impl Drop for EncryptedFile {
    fn drop(&mut self) {
        self.mappings.free();
    }
}

/// An [`EncryptedFile`] while its mutex is locked, which is what the `REQUIRES(mutex)` functions need.
struct Access<'a> {
    file: &'a EncryptedFile,
    cryptor: &'a mut AESCryptor,
    /// `None` if the caller of an exported function has the lock.
    _lock: Option<Locked<'a>>,
}

impl EncryptedFile {
    pub(crate) fn new(key: &Key, fd: i32) -> Self {
        let cryptor = UnsafeCell::new(AESCryptor::new(key)); // Throws
        EncryptedFile { mutex: Mutex::new(), fd, cryptor, mappings: VecCell::new() }
    }

    /// `get_key()`
    pub(crate) fn key(&self) -> [u8; 64] {
        noexcept(|| self.lock().cryptor.key)
    }

    fn lock(&self) -> Access<'_> {
        let lock = self.mutex.lock(); // Throws
        // SAFETY: this has the lock until the access ends.
        Access { _lock: Some(lock), ..unsafe { self.assume_locked() } }
    }

    /// # Safety
    /// The caller must have the lock, and no other access.
    unsafe fn assume_locked(&self) -> Access<'_> {
        // SAFETY: same contract. The lock excludes other uses of the cryptor.
        Access { file: self, cryptor: unsafe { &mut *self.cryptor.get() }, _lock: None }
    }

    /// Adds a mapping of a part of the file.
    ///
    /// # Safety
    /// The memory at `addr` must be there for `size` bytes as long as the mapping has it. The mapping
    /// must be destroyed before the file.
    pub(crate) unsafe fn add_mapping(
        &self,
        file_offset: i64,
        addr: *mut u8,
        size: usize,
        access: i32,
    ) -> CxxBox<EncryptedFileMapping> {
        // SAFETY: same contract. This constructs the mapping.
        let mapping = unsafe {
            CxxBox::construct(|this: *mut EncryptedFileMapping| {
                let null = null_mut();
                this.write(EncryptedFileMapping::new(self, file_offset, addr, size, access, null, null)) // Throws
            })
        };
        let access = self.lock(); // Throws
        access.file.mappings.push(&raw const *mapping); // Throws
        drop(access);
        mapping
    }

    /// Every page has to be compared with the file before it is used again.
    pub(crate) fn mark_data_as_possibly_stale(&self) {
        let access = self.lock(); // Throws
        access.cryptor.iv_blocks_read.fill_false();
        for mapping in access.mappings() {
            mapping.mark_pages_for_iv_check();
        }
    }
}

impl<'a> Access<'a> {
    fn mappings(&self) -> impl Iterator<Item = &'a EncryptedFileMapping> {
        // SAFETY: a mapping removes itself when it is destroyed, for which it needs the lock.
        self.file.mappings.iter().map(|mapping| unsafe { &*mapping })
    }
}

/// `EncryptedFile(const char* key, FileDesc fd)`
///
/// # Safety
/// `this` must be writable for the class.
#[export_name = "_ZN5realm4util13EncryptedFileC1EPKci"]
pub unsafe extern "C-unwind" fn encrypted_file_c1(this: *mut EncryptedFile, key: &Key, fd: i32) {
    // SAFETY: same contract.
    unsafe { this.write(EncryptedFile::new(key, fd)) } // Throws
}

/// The base object constructor, which is the same.
///
/// # Safety
/// `this` must be writable for the class.
#[export_name = "_ZN5realm4util13EncryptedFileC2EPKci"]
pub unsafe extern "C-unwind" fn encrypted_file_c2(this: *mut EncryptedFile, key: &Key, fd: i32) {
    // SAFETY: same contract.
    unsafe { this.write(EncryptedFile::new(key, fd)) } // Throws
}

/// `std::unique_ptr<EncryptedFileMapping> add_mapping(SizeType file_offset, void* addr, size_t size,
/// File::AccessMode)`
///
/// # Safety
/// `ret` must be writable. The rest is as for [`EncryptedFile::add_mapping`].
#[export_name = "_ZN5realm4util13EncryptedFile11add_mappingElPvmNS0_4File10AccessModeE"]
pub unsafe extern "C-unwind" fn encrypted_file_add_mapping(
    ret: *mut CxxBox<EncryptedFileMapping>,
    this: &EncryptedFile,
    file_offset: i64,
    addr: *mut u8,
    size: usize,
    access: i32,
) -> *mut CxxBox<EncryptedFileMapping> {
    // SAFETY: same contract.
    unsafe { ret.write(this.add_mapping(file_offset, addr, size, access)) }; // Throws
    ret
}

/// `void mark_data_as_possibly_stale()`
#[export_name = "_ZN5realm4util13EncryptedFile27mark_data_as_possibly_staleEv"]
pub extern "C-unwind" fn encrypted_file_mark_data_as_possibly_stale(this: &EncryptedFile) {
    this.mark_data_as_possibly_stale() // Throws
}

// --- EncryptedFileMapping ------------------------------------------------------

/// `EncryptedFileMapping`: decrypted pages of a file in memory. The fields are cells because the
/// other mappings of the file change the states of common pages.
#[repr(C)]
pub struct EncryptedFileMapping {
    /// The file, which exists longer than this.
    file: *const EncryptedFile,
    addr: Cell<*mut u8>,
    first_page: Cell<usize>,
    /// For each page the bits of its state.
    page_state: VecCell<u8>,
    access: i32,
    /// A `WriteObserver` or null.
    observer: Cell<*mut u8>,
    /// A `WriteMarker` or null.
    marker: Cell<*mut u8>,
}

const _: () = {
    assert!(size_of::<EncryptedFileMapping>() == L::EncryptedFileMapping_SIZE);
    assert!(offset_of!(EncryptedFileMapping, file) == L::EncryptedFileMapping_m_file);
    assert!(offset_of!(EncryptedFileMapping, addr) == L::EncryptedFileMapping_m_addr);
    assert!(offset_of!(EncryptedFileMapping, first_page) == L::EncryptedFileMapping_m_first_page);
    assert!(offset_of!(EncryptedFileMapping, page_state) == L::EncryptedFileMapping_m_page_state);
    assert!(offset_of!(EncryptedFileMapping, access) == L::EncryptedFileMapping_m_access);
    assert!(offset_of!(EncryptedFileMapping, observer) == L::EncryptedFileMapping_m_observer);
    assert!(offset_of!(EncryptedFileMapping, marker) == L::EncryptedFileMapping_m_marker);
};

/// `~EncryptedFileMapping()`: writes the changed pages.
impl Drop for EncryptedFileMapping {
    fn drop(&mut self) {
        noexcept(|| {
            let mut access = self.file().lock(); // Throws
            if self.access == L::File_access_ReadWrite {
                self.do_flush(&mut access);
            }
            let mappings = &access.file.mappings;
            let this = &raw const *self;
            if let Some(ndx) = mappings.iter().position(|mapping| core::ptr::eq(mapping, this)) {
                mappings.erase(ndx);
            }
        });
        self.page_state.free();
    }
}

impl EncryptedFileMapping {
    /// # Safety
    /// `observer` and `marker` must be null or objects of their classes, which exist longer than
    /// this. The rest is as for [`EncryptedFile::add_mapping`].
    unsafe fn new(
        file: &EncryptedFile,
        file_offset: i64,
        addr: *mut u8,
        size: usize,
        access: i32,
        observer: *mut u8,
        marker: *mut u8,
    ) -> Self {
        // If this fails, the pages have no states to flush, and only the vector is freed.
        let this = ManuallyDrop::new(EncryptedFileMapping {
            file,
            addr: Cell::new(null_mut()),
            first_page: Cell::new(0),
            page_state: VecCell::new(),
            access,
            observer: Cell::new(observer),
            marker: Cell::new(marker),
        });
        // SAFETY: the vector stays in place until this is disarmed. The rest is the contract.
        unsafe {
            let states = (&raw const this.page_state).cast_mut();
            let on_unwind = OnUnwind::new(states, |states: *mut VecCell<u8>| (*states).free());
            this.set(addr, size, file_offset); // Throws
            on_unwind.disarm();
        }
        ManuallyDrop::into_inner(this)
    }

    /// The mapping at an address, for files that are not converted yet.
    ///
    /// # Safety
    /// `this` must be a constructed mapping that exists during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a EncryptedFileMapping {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    fn file(&self) -> &EncryptedFile {
        // SAFETY: the file exists longer than this.
        unsafe { &*self.file }
    }

    /// # Safety
    /// `observer` must be null, or a `WriteObserver` that exists longer than this.
    pub(crate) unsafe fn set_observer(&self, observer: *mut u8) {
        self.observer.set(observer);
    }

    /// `set_marker(marker)`
    ///
    /// # Safety
    /// `marker` must be null, or a `WriteMarker` that exists longer than this.
    pub(crate) unsafe fn set_marker(&self, marker: *mut u8) {
        self.marker.set(marker);
    }

    fn has_state(&self, page: usize, bits: u8) -> bool {
        self.page_state.at(page) & bits != 0
    }

    fn change_state(&self, page: usize, clear: u8, set: u8) {
        self.page_state.set(page, self.page_state.at(page) & !clear | set);
    }

    /// The index in this mapping of the page at `addr + offset`.
    fn local_index(&self, addr: *const u8, offset: usize) -> usize {
        addr.addr().wrapping_sub(self.addr.get().addr()).wrapping_add(offset) / PAGE
    }

    /// The index in this mapping of a page in the file, if it has that.
    fn index_of(&self, page_in_file: usize) -> Option<usize> {
        let page = page_in_file.wrapping_sub(self.first_page.get());
        (page < self.page_state.len()).then_some(page)
    }

    /// The other mappings that have a page of this one, with its index in them.
    fn others_with<'a>(
        &'a self,
        access: &Access<'a>,
        page: usize,
    ) -> impl Iterator<Item = (&'a EncryptedFileMapping, usize)> {
        let page_in_file = page + self.first_page.get();
        let others = access.mappings().filter(|other| !core::ptr::eq(*other, self));
        others.filter_map(move |other| Some((other, other.index_of(page_in_file)?)))
    }

    fn page_addr(&self, page: usize) -> *mut u8 {
        self.addr.get().wrapping_add(page * PAGE)
    }

    /// The position of a page in the data of the file.
    fn page_pos(&self, page: usize) -> i64 {
        (page.wrapping_add(self.first_page.get()) as i64).wrapping_mul(PAGE as i64)
    }

    /// Copies `size` bytes of a page to the same place in another mapping. Panics if a mapping
    /// doesn't have its page.
    fn copy_page_to(&self, page: usize, other: &EncryptedFileMapping, other_page: usize, offset: usize, size: usize) {
        assert!(page < self.page_state.len() && other_page < other.page_state.len());
        assert!(offset + size <= PAGE);
        // SAFETY: the mappings have the pages, and no two mappings have the same memory.
        unsafe {
            let to = other.page_addr(other_page).add(offset);
            to.copy_from_nonoverlapping(self.page_addr(page).add(offset), size);
        }
    }

    /// Copies a page from another mapping that has it, if there is one. Returns whether it did.
    fn copy_up_to_date_page(&self, access: &Access, page: usize) -> bool {
        for (other, other_page) in self.others_with(access, page) {
            if other.has_state(other_page, WRITABLE) || !other.has_state(other_page, UP_TO_DATE) {
                continue;
            }
            other.copy_page_to(other_page, self, page, 0, PAGE);
            self.change_state(page, STALE_IV, UP_TO_DATE);
            return true;
        }
        false
    }

    /// Compares the IVs of a page that can be stale with the file, for all mappings. Returns
    /// whether the page is up to date.
    fn check_possibly_stale_page(&self, access: &mut Access, page: usize) -> bool {
        if !self.has_state(page, STALE_IV) {
            return false;
        }
        let page_in_file = page + self.first_page.get();
        let did_change = access.cryptor.refresh_iv(access.file.fd, page_in_file); // Throws
        for mapping in access.mappings() {
            if let Some(page) = mapping.index_of(page_in_file) {
                if mapping.has_state(page, STALE_IV) {
                    mapping.change_state(page, STALE_IV, if did_change { 0 } else { UP_TO_DATE });
                }
            }
        }
        !did_change
    }

    /// `throw DecryptionFailed(..)`
    #[cold]
    fn throw_decryption_error(&self, page: usize, message: &[u8]) -> ! {
        let values = [
            Printable::uint((page + self.first_page.get()) as u64),
            Printable::uint(get_size_static_fd(self.file().fd) as u64), // Throws
            Printable::bytes(message),
        ];
        throw_decryption_failed(|then| with_format(c"page %1 in file of size %2 %3", &values, then))
    }

    /// Makes a page up to date. It needs no data in the file if it will be modified.
    fn refresh_page(&self, access: &mut Access, page: usize, to_modify: bool) {
        if self.copy_up_to_date_page(access, page)
            || noexcept(|| self.check_possibly_stale_page(access, page))
        {
            return;
        }

        let fd = access.file.fd;
        assert!(page < self.page_state.len());
        // SAFETY: this has the page.
        let result = unsafe {
            access.cryptor.read(fd, self.page_pos(page), self.page_addr(page), self.observer.get()) // Throws
        };
        let problem: &[u8] = match result {
            ReadResult::Failed => self.throw_decryption_error(
                page,
                b"failed the HMAC check. Either the encryption key is incorrect or data is corrupted",
            ),
            ReadResult::Eof => b"is out of bounds",
            ReadResult::Uninitialized => b"has never been written to",
            ReadResult::InterruptedFirstWrite => {
                b"has never been successfully written to, but a write was begun"
            }
            ReadResult::StaleHmac | ReadResult::Success => b"",
        };
        if !problem.is_empty() && !to_modify {
            self.throw_decryption_error(page, problem);
        }
        self.change_state(page, 0, UP_TO_DATE);
    }

    /// Up-to-date pages have to be compared with the file, unless they are being written.
    fn mark_pages_for_iv_check(&self) {
        for page in 0..self.page_state.len() {
            if self.has_state(page, UP_TO_DATE) && !self.has_state(page, DIRTY | WRITABLE) {
                self.change_state(page, UP_TO_DATE, STALE_IV);
            }
        }
    }

    /// Copies changed bytes of a page to the other mappings.
    fn write_and_update_all(&self, access: &Access, page: usize, offset: usize, size: usize) {
        for (other, other_page) in self.others_with(access, page) {
            if other.has_state(other_page, UP_TO_DATE) {
                self.copy_page_to(page, other, other_page, offset, size);
            } else if other.has_state(other_page, STALE_IV) {
                self.copy_page_to(page, other, other_page, 0, PAGE);
                other.change_state(other_page, STALE_IV, UP_TO_DATE);
            }
        }
        self.change_state(page, WRITABLE, DIRTY);
    }

    /// Writes the changed pages.
    fn do_flush(&self, access: &mut Access) {
        for page in 0..self.page_state.len() {
            if self.has_state(page, DIRTY) {
                let (src, marker) = (self.page_addr(page), self.marker.get());
                // SAFETY: this has the page.
                noexcept(|| unsafe { access.cryptor.write(access.file.fd, self.page_pos(page), src, marker) });
                self.change_state(page, DIRTY, 0);
            }
        }
    }

    fn do_sync(&self, access: &mut Access) {
        self.do_flush(access);
        // SAFETY: this only needs a descriptor.
        unsafe { fsync(access.file.fd) };
    }

    pub(crate) fn flush(&self) {
        noexcept(|| self.do_flush(&mut self.file().lock()))
    }

    pub(crate) fn sync(&self) {
        noexcept(|| self.do_sync(&mut self.file().lock()))
    }

    /// Marks bytes as changed.
    pub(crate) fn write_barrier(&self, addr: *const u8, size: usize) {
        noexcept(|| {
            let access = self.file().lock(); // Throws
            let mut page = self.local_index(addr, 0);
            let mut offset = addr.addr().wrapping_sub(self.page_addr(page).addr()) as u16 as usize;
            let mut size = size.wrapping_add(offset);
            while size > 0 {
                let bytes_in_page = PAGE.min(size).wrapping_sub(offset) as u16 as usize;
                self.write_and_update_all(&access, page, offset, bytes_in_page);
                size = size.wrapping_sub(offset + bytes_in_page);
                offset = 0;
                page += 1;
            }
        })
    }

    /// Makes bytes up to date, and also opens their pages for writing if `to_modify` is true.
    pub(crate) fn read_barrier(&self, addr: *const u8, size: usize, to_modify: bool) {
        let mut access = self.file().lock(); // Throws
        for page in self.local_index(addr, 0)..=self.local_index(addr, size.wrapping_sub(1)) {
            if !self.has_state(page, UP_TO_DATE) {
                self.refresh_page(&mut access, page, to_modify); // Throws
            }
            if to_modify {
                self.change_state(page, 0, WRITABLE);
            }
        }
    }

    /// Makes the mapping larger or smaller.
    ///
    /// # Safety
    /// The memory of this must have `new_size` bytes.
    pub(crate) unsafe fn extend_to(&self, offset: i64, new_size: usize) {
        let access = self.file().lock(); // Throws
        self.page_state.resize(page_count(new_size as i64), 0); // Throws
        access.cryptor.set_data_size(offset.wrapping_add(new_size as i64)); // Throws
    }

    /// Writes the changed pages, and then maps another part of the file at `new_addr`.
    ///
    /// # Safety
    /// As for [`EncryptedFile::add_mapping`].
    unsafe fn set(&self, new_addr: *mut u8, new_size: usize, new_file_offset: i64) {
        let mut access = self.file().lock(); // Throws
        access.cryptor.set_data_size(new_file_offset.wrapping_add(new_size as i64)); // Throws

        self.do_flush(&mut access);
        self.addr.set(new_addr);
        self.first_page.set(page_index(new_file_offset));
        self.page_state.clear();
        self.page_state.resize(new_size / PAGE, 0); // Throws
    }
}

/// `EncryptedFileMapping(EncryptedFile&, SizeType file_offset, void* addr, size_t size,
/// File::AccessMode, WriteObserver*, WriteMarker*)`
///
/// # Safety
/// `this` must be writable for the class. The rest is as for `EncryptedFileMapping::new`.
#[export_name = "_ZN5realm4util20EncryptedFileMappingC1ERNS0_13EncryptedFileElPvmNS0_4File10AccessModeEPNS0_13WriteObserverEPNS0_11WriteMarkerE"]
pub unsafe extern "C-unwind" fn mapping_c1(
    this: *mut EncryptedFileMapping,
    file: &EncryptedFile,
    file_offset: i64,
    addr: *mut u8,
    size: usize,
    access: i32,
    observer: *mut u8,
    marker: *mut u8,
) {
    // SAFETY: same contract.
    unsafe {
        this.write(EncryptedFileMapping::new(file, file_offset, addr, size, access, observer, marker)); // Throws
    }
}

/// The base object constructor, which is the same.
///
/// # Safety
/// As for [`mapping_c1`].
#[export_name = "_ZN5realm4util20EncryptedFileMappingC2ERNS0_13EncryptedFileElPvmNS0_4File10AccessModeEPNS0_13WriteObserverEPNS0_11WriteMarkerE"]
pub unsafe extern "C-unwind" fn mapping_c2(
    this: *mut EncryptedFileMapping,
    file: &EncryptedFile,
    file_offset: i64,
    addr: *mut u8,
    size: usize,
    access: i32,
    observer: *mut u8,
    marker: *mut u8,
) {
    // SAFETY: same contract.
    unsafe { mapping_c1(this, file, file_offset, addr, size, access, observer, marker) } // Throws
}

/// `~EncryptedFileMapping()`
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm4util20EncryptedFileMappingD1Ev"]
pub unsafe extern "C" fn mapping_d1(this: *mut EncryptedFileMapping) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

/// The base object destructor, which is the same.
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm4util20EncryptedFileMappingD2Ev"]
pub unsafe extern "C" fn mapping_d2(this: *mut EncryptedFileMapping) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

/// `uint16_t get_offset_of_address(const void*) const noexcept`
#[export_name = "_ZNK5realm4util20EncryptedFileMapping21get_offset_of_addressEPKv"]
pub extern "C" fn mapping_get_offset_of_address(_this: &EncryptedFileMapping, addr: *const u8) -> u16 {
    (addr.addr() & (PAGE - 1)) as u16
}

/// `size_t get_local_index_of_address(const void*, size_t offset) const noexcept`
#[export_name = "_ZNK5realm4util20EncryptedFileMapping26get_local_index_of_addressEPKvm"]
pub extern "C" fn mapping_get_local_index_of_address(
    this: &EncryptedFileMapping,
    addr: *const u8,
    offset: usize,
) -> usize {
    this.local_index(addr, offset)
}

/// `bool contains_page(size_t block_in_file) const noexcept`
#[export_name = "_ZNK5realm4util20EncryptedFileMapping13contains_pageEm"]
pub extern "C" fn mapping_contains_page(this: &EncryptedFileMapping, block_in_file: usize) -> bool {
    this.index_of(block_in_file).is_some()
}

/// `char* page_addr(size_t local_ndx) const noexcept`
#[export_name = "_ZNK5realm4util20EncryptedFileMapping9page_addrEm"]
pub extern "C" fn mapping_page_addr(this: &EncryptedFileMapping, local_ndx: usize) -> *mut u8 {
    this.page_addr(local_ndx)
}

/// `SizeType page_pos(size_t local_ndx) const noexcept`
#[export_name = "_ZNK5realm4util20EncryptedFileMapping8page_posEm"]
pub extern "C" fn mapping_page_pos(this: &EncryptedFileMapping, local_ndx: usize) -> i64 {
    this.page_pos(local_ndx)
}

/// `bool copy_up_to_date_page(size_t local_ndx) noexcept`
///
/// # Safety
/// The caller must have the lock of the file.
#[export_name = "_ZN5realm4util20EncryptedFileMapping20copy_up_to_date_pageEm"]
pub unsafe extern "C" fn mapping_copy_up_to_date_page(this: &EncryptedFileMapping, local_ndx: usize) -> bool {
    // SAFETY: same contract.
    let access = unsafe { this.file().assume_locked() };
    this.copy_up_to_date_page(&access, local_ndx)
}

/// `bool check_possibly_stale_page(size_t local_ndx) noexcept`
///
/// # Safety
/// The caller must have the lock of the file.
#[export_name = "_ZN5realm4util20EncryptedFileMapping25check_possibly_stale_pageEm"]
pub unsafe extern "C" fn mapping_check_possibly_stale_page(this: &EncryptedFileMapping, local_ndx: usize) -> bool {
    // SAFETY: same contract.
    let mut access = unsafe { this.file().assume_locked() };
    noexcept(|| this.check_possibly_stale_page(&mut access, local_ndx))
}

/// `[[noreturn]] void throw_decryption_error(size_t local_ndx, std::string_view msg)`
///
/// # Safety
/// `message` must be readable.
#[export_name = "_ZN5realm4util20EncryptedFileMapping22throw_decryption_errorEmSt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn mapping_throw_decryption_error(
    this: &EncryptedFileMapping,
    local_ndx: usize,
    message: StringView,
) -> ! {
    // SAFETY: same contract.
    this.throw_decryption_error(local_ndx, unsafe { span(message.data, message.len) })
}

/// `void refresh_page(size_t local_ndx, bool to_modify)`
///
/// # Safety
/// The caller must have the lock of the file.
#[export_name = "_ZN5realm4util20EncryptedFileMapping12refresh_pageEmb"]
pub unsafe extern "C-unwind" fn mapping_refresh_page(this: &EncryptedFileMapping, local_ndx: usize, to_modify: u32) {
    // SAFETY: same contract.
    let mut access = unsafe { this.file().assume_locked() };
    this.refresh_page(&mut access, local_ndx, to_modify as u8 != 0) // Throws
}

/// `void mark_pages_for_iv_check()`
///
/// # Safety
/// The caller must have the lock of the file.
#[export_name = "_ZN5realm4util20EncryptedFileMapping23mark_pages_for_iv_checkEv"]
pub unsafe extern "C-unwind" fn mapping_mark_pages_for_iv_check(this: &EncryptedFileMapping) {
    this.mark_pages_for_iv_check()
}

/// `void write_and_update_all(size_t local_ndx, uint16_t offset, uint16_t size) noexcept`
///
/// # Safety
/// The caller must have the lock of the file.
#[export_name = "_ZN5realm4util20EncryptedFileMapping20write_and_update_allEmtt"]
pub unsafe extern "C" fn mapping_write_and_update_all(
    this: &EncryptedFileMapping,
    local_ndx: usize,
    offset: u32,
    size: u32,
) {
    // SAFETY: same contract.
    let access = unsafe { this.file().assume_locked() };
    this.write_and_update_all(&access, local_ndx, offset as u16 as usize, size as u16 as usize)
}

/// `void validate_page(size_t) noexcept`: debug builds only.
#[export_name = "_ZN5realm4util20EncryptedFileMapping13validate_pageEm"]
pub extern "C" fn mapping_validate_page(_this: &EncryptedFileMapping, _local_ndx: usize) {}

/// `void validate() noexcept`: debug builds only.
#[export_name = "_ZN5realm4util20EncryptedFileMapping8validateEv"]
pub extern "C" fn mapping_validate(_this: &EncryptedFileMapping) {}

/// `void do_flush(bool skip_validate) noexcept`
///
/// # Safety
/// The caller must have the lock of the file.
#[export_name = "_ZN5realm4util20EncryptedFileMapping8do_flushEb"]
pub unsafe extern "C" fn mapping_do_flush(this: &EncryptedFileMapping, _skip_validate: u32) {
    // SAFETY: same contract.
    this.do_flush(&mut unsafe { this.file().assume_locked() })
}

/// `void flush(bool skip_validate) noexcept`
#[export_name = "_ZN5realm4util20EncryptedFileMapping5flushEb"]
pub extern "C" fn mapping_flush(this: &EncryptedFileMapping, _skip_validate: u32) {
    this.flush()
}

/// `void sync() noexcept`
#[export_name = "_ZN5realm4util20EncryptedFileMapping4syncEv"]
pub extern "C" fn mapping_sync(this: &EncryptedFileMapping) {
    this.sync()
}

/// `void do_sync() noexcept`
///
/// # Safety
/// The caller must have the lock of the file.
#[export_name = "_ZN5realm4util20EncryptedFileMapping7do_syncEv"]
pub unsafe extern "C" fn mapping_do_sync(this: &EncryptedFileMapping) {
    // SAFETY: same contract.
    this.do_sync(&mut unsafe { this.file().assume_locked() })
}

/// `void write_barrier(const void* addr, size_t size) noexcept`
#[export_name = "_ZN5realm4util20EncryptedFileMapping13write_barrierEPKvm"]
pub extern "C" fn mapping_write_barrier(this: &EncryptedFileMapping, addr: *const u8, size: usize) {
    this.write_barrier(addr, size)
}

/// `void read_barrier(const void* addr, size_t size, bool to_modify)`
#[export_name = "_ZN5realm4util20EncryptedFileMapping12read_barrierEPKvmb"]
pub extern "C-unwind" fn mapping_read_barrier(
    this: &EncryptedFileMapping,
    addr: *const u8,
    size: usize,
    to_modify: u32,
) {
    this.read_barrier(addr, size, to_modify as u8 != 0) // Throws
}

/// `void extend_to(SizeType offset, size_t new_size)`
///
/// # Safety
/// The memory of the mapping must have `new_size` bytes.
#[export_name = "_ZN5realm4util20EncryptedFileMapping9extend_toElm"]
pub unsafe extern "C-unwind" fn mapping_extend_to(this: &EncryptedFileMapping, offset: i64, new_size: usize) {
    // SAFETY: same contract.
    unsafe { this.extend_to(offset, new_size) } // Throws
}

/// `void set(void* new_addr, size_t new_size, SizeType new_file_offset)`
///
/// # Safety
/// The memory at `new_addr` must be there for `new_size` bytes as long as the mapping has it.
#[export_name = "_ZN5realm4util20EncryptedFileMapping3setEPvml"]
pub unsafe extern "C-unwind" fn mapping_set(
    this: &EncryptedFileMapping,
    new_addr: *mut u8,
    new_size: usize,
    new_file_offset: i64,
) {
    // SAFETY: same contract.
    unsafe { this.set(new_addr, new_size, new_file_offset) } // Throws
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

/// `throw DecryptionFailed(message)`. `with_message` calls its argument with the message, which it
/// makes after the memory for the exception is allocated.
#[cold]
fn throw_decryption_failed(with_message: impl FnOnce(&mut dyn FnMut(&[u8]))) -> ! {
    use DecryptionFailed::{d1, TI};
    // SAFETY: this constructs the class.
    unsafe {
        throw_new::<FileError>(&TI, d1, |this| {
            with_message(&mut |message| construct_decryption_failed(this, message)) // Throws
        })
    }
}

/// `DecryptionFailed(const std::string& message)`
///
/// # Safety
/// `this` must be writable for the class, and stay in place.
unsafe fn construct_decryption_failed(this: *mut u8, message: &[u8]) {
    // SAFETY: same contract. This constructs the string.
    unsafe {
        with_built_string(
            |string| format_with_backtrace(string, message), // Throws
            |text| {
                let vtable = &DecryptionFailed::VTABLE;
                construct_file_error(this, vtable, L::ErrorCodes_DecryptionFailed, text, b"", 0) // Throws
            },
        )
    }
}

/// Makes a message with the stack of the caller.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
unsafe fn format_with_backtrace(ret: *mut StdString, message: &[u8]) {
    let backtrace = backtrace::capture();
    let print = |out: &mut OStream| {
        // SAFETY: the stream is constructed.
        unsafe { backtrace.print(out.as_mut_ptr()) } // Throws
    };
    with_stringstream_str(print, |stack| {
        let values = [Printable::bytes(message), Printable::bytes(stack)];
        // SAFETY: same contract.
        unsafe { format_into(ret, c"Decryption failed: %1\n%2\n", &values) } // Throws
    })
}

/// `DecryptionFailed(const std::string& msg)`
///
/// # Safety
/// `this` must be writable for the class, and stay in place.
#[export_name = "_ZN5realm4util16DecryptionFailedC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn decryption_failed_c1(this: *mut u8, message: &StdString) {
    // SAFETY: same contract.
    unsafe { construct_decryption_failed(this, message.as_bytes()) } // Throws
}

/// The base object constructor, which is the same.
///
/// # Safety
/// As for [`decryption_failed_c1`].
#[export_name = "_ZN5realm4util16DecryptionFailedC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn decryption_failed_c2(this: *mut u8, message: &StdString) {
    // SAFETY: same contract.
    unsafe { construct_decryption_failed(this, message.as_bytes()) } // Throws
}

/// `static std::string get_message_with_bt(std::string_view msg)`
///
/// # Safety
/// `ret` must be writable, and `message` readable.
#[export_name = "_ZN5realm4util16DecryptionFailed19get_message_with_btB5cxx11ESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C-unwind" fn decryption_failed_get_message_with_bt(
    ret: *mut StdString,
    message: StringView,
) -> *mut StdString {
    // SAFETY: same contract.
    unsafe { format_with_backtrace(ret, span(message.data, message.len)) }; // Throws
    ret
}
