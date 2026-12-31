//! Port of `upstream/src/realm/util/encrypted_file_mapping.cpp`: the page
//! cipher `AESCryptor` (OpenSSL EVP AES-256-CBC + HMAC-SHA224), the shared
//! per-file state `EncryptedFile`, the per-mapping page-state machine
//! `EncryptedFileMapping`, the data/file size conversions and
//! `DecryptionFailed::get_message_with_bt`.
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
//! Deviations: a flush syncs between the IVs and the pages (see `do_flush`), the two page buffers of the cryptor are zeroed at first, and a
//! page that is not part of a mapping, or an IV block for which the bit vector
//! has no room, is a panic and not undefined behaviour.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::backtrace::backtrace_text;
use crate::error::{noexcept, Error};
use crate::file::Access as FileAccess;
use crate::throw::{format, Class};
use core::cell::{Cell, OnceCell, UnsafeCell};
use core::mem::{size_of, ManuallyDrop};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::HashMap;
use std::sync::Arc;

use crate::abi::layout as L;
use crate::cxx::OnUnwind;
use crate::db::WriteMonitor;
use crate::file_mapper::{errno, system_error};
use crate::file::{get_size_static_fd, read_static, write_static};
use crate::mutex::{Locked, Mutex};
use crate::sha_crypto::hmac_sha224;
use crate::types::Printable;
use crate::vec_cell::VecCell;

const PAGE: usize = 4096; // encryption_page_size
const PAGES_PER_BLOCK: usize = 64; // encryption_page_size / sizeof(IVTable)
const IVT: usize = 64; // sizeof(IVTable)

// enum EncryptionMode (OpenSSL: EVP_CipherInit_ex's `enc`)
const MODE_ENCRYPT: i32 = 1;
const MODE_DECRYPT: i32 = 0;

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
/// Read from the file while another mapping had changes that were not in the file yet. So some of them are missing here. That is
/// good enough for a transaction that reads an older version, but not for those after the commit.
///
/// C++ does not know this, and keeps the page as up to date after the commit.
const INCOMPLETE: u8 = 16;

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
type PageWords = [AtomicU64; PAGE / 8];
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

/// The bytes of a page. They are written through raw pointers, so they live in a cell.
struct PageBuffer(Box<AlignedPage>);

#[repr(align(8))]
struct AlignedPage(UnsafeCell<Page>);

impl PageBuffer {
    fn new() -> Self {
        PageBuffer(Box::new(AlignedPage(UnsafeCell::new([0; PAGE]))))
    }

    fn as_ptr(&self) -> *mut u8 {
        self.0 .0.get().cast()
    }

    fn bytes(&self) -> &Page {
        // SAFETY: nothing writes the page while this borrows it: the writes go through `&mut AESCryptor`.
        unsafe { &*self.0 .0.get() }
    }
}

/// `AESCryptor`: encrypts and decrypts the pages of a file.
pub struct AESCryptor {
    /// An `EVP_CIPHER_CTX` that this owns.
    ctx: *mut u8,
    key: Key,
    iv_buffer: Vec<IvTable>,
    /// The IVs of the pages as they were last read or written.
    iv_buffer_cache: Vec<IvTable>,
    /// For each block of IVs whether `iv_buffer` has it.
    iv_blocks_read: Vec<bool>,
    /// The pages for which the file had the IV of a write that did not happen until then. There are few.
    interrupted: Vec<usize>,
    /// The pages that were written since the last sync.
    unsynced: HashMap<usize, Unsynced>,
    /// The encrypted page.
    rw_buffer: PageBuffer,
    dst_buffer: PageBuffer,
}

impl Drop for AESCryptor {
    fn drop(&mut self) {
        // SAFETY: this owns the context, which is not used again.
        unsafe {
            EVP_CIPHER_CTX_reset(self.ctx);
            EVP_CIPHER_CTX_free(self.ctx);
        }
    }
}

/// `std::runtime_error("Error occurred in encryption layer")`
fn encryption_error() -> Error {
    Error::foreign(Class::StdRuntimeError, b"Error occurred in encryption layer")
}

/// Compares in a time that does not depend on the bytes.
fn constant_time_equals(a: &Hmac, b: &Hmac) -> bool {
    a.iter().zip(b).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
}

/// `memcpy_if_changed(dst, src, size)`: copies the words that differ. Other threads can read nodes in the same page at this time.
/// Those do not change, and nodes start at a multiple of 8, so this does not write to them. C++ copies all bytes.
fn copy_changes(dst: &[AtomicU64], src: &[AtomicU64]) {
    for (dst, src) in dst.iter().zip(src) {
        let word = src.load(Ordering::Relaxed);
        if dst.load(Ordering::Relaxed) != word {
            dst.store(word, Ordering::Relaxed);
        }
    }
}

/// Runs `write` while others can see that this process writes the page.
fn marked(marker: Option<&WriteMonitor>, pos: i64, write: impl FnOnce() -> Result<(), Error>) -> Result<(), Error> {
    if let Some(marker) = marker {
        marker.mark(pos as u64); // Throws
    }
    let result = write();
    if let Some(marker) = marker {
        marker.unmark(); // Throws
    }
    result
}

/// How a page was written since the last sync.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unsynced {
    /// Once, and there was no page before, so there is nothing to lose.
    New,
    /// The disk can have this version or the one before. The IVs of a third one would have no place.
    Replaced,
}

impl AESCryptor {
    fn new(key: &Key) -> Result<Self, Error> {
        let rw_buffer = PageBuffer::new(); // Throws
        let dst_buffer = PageBuffer::new(); // Throws
        // SAFETY: this has no preconditions.
        let ctx = unsafe { EVP_CIPHER_CTX_new() };
        if ctx.is_null() {
            return Err(encryption_error());
        }
        Ok(AESCryptor {
            ctx,
            key: *key,
            iv_buffer: Vec::new(),
            iv_buffer_cache: Vec::new(),
            iv_blocks_read: Vec::new(),
            interrupted: Vec::new(),
            unsynced: HashMap::new(),
            rw_buffer,
            dst_buffer,
        })
    }

    /// Makes room for the IVs of `data_size` bytes of data.
    fn set_data_size(&mut self, data_size: i64) {
        // `reserve` of `std::vector`: room for this many in all.
        let size = iv_table_size(data_size).max(self.iv_buffer.capacity());
        self.iv_buffer.reserve_exact(size - self.iv_buffer.len());
        self.iv_buffer_cache.reserve_exact(size - self.iv_buffer_cache.len());
        self.iv_blocks_read.resize(size / PAGES_PER_BLOCK, false);
    }

    fn has_iv(&mut self, page_ndx: usize) -> bool {
        page_ndx < self.iv_buffer.len() && self.iv_blocks_read[page_ndx / PAGES_PER_BLOCK]
    }

    /// The IVs of a page, which are also put in the cache. They are read from the file again if
    /// `refetch` is true.
    fn get_iv_table(&mut self, fd: i32, data_pos: i64, refetch: bool) -> Result<&mut IvTable, Error> {
        let ndx = page_index(data_pos);
        if refetch || !self.has_iv(ndx) {
            self.read_iv_block(fd, data_pos)?;
        }
        let table = &mut self.iv_buffer.as_mut_slice()[ndx];
        self.iv_buffer_cache.as_mut_slice()[ndx] = *table;
        Ok(table)
    }

    /// Reads the block with the IVs of a page.
    fn read_iv_block(&mut self, fd: i32, data_pos: i64) -> Result<(), Error> {
        let block = block_index(data_pos);
        let (begin, end) = (block * PAGES_PER_BLOCK, (block + 1) * PAGES_PER_BLOCK);
        if end > self.iv_buffer.len() {
            self.iv_buffer.resize(end, NO_IV); // Throws
            self.iv_buffer_cache.resize(end, NO_IV); // Throws
        }
        let tables = &mut self.iv_buffer.as_mut_slice()[begin..end];
        // SAFETY: the tables have the size of a page, and any bytes are valid ones.
        unsafe { read_static(fd, iv_table_block_pos(data_pos), tables.as_mut_ptr().cast(), PAGE) }?;
        self.iv_blocks_read[block] = true;
        Ok(())
    }

    /// The HMAC of the encrypted page.
    fn calculate_hmac(&self) -> Hmac {
        let key = self.key[32..].try_into().expect("the second half of the key has 32 bytes");
        hmac_sha224(self.rw_buffer.bytes(), key)
    }

    /// Whether the IVs of a page in the file differ from those in the cache, which is then updated.
    fn refresh_iv(&mut self, fd: i32, page_ndx: usize) -> Result<bool, Error> {
        if !self.has_iv(page_ndx) {
            self.read_iv_block(fd, (page_ndx as i64).wrapping_mul(PAGE as i64))?;
        }
        let table = self.iv_buffer.as_slice()[page_ndx];
        Ok(core::mem::replace(&mut self.iv_buffer_cache.as_mut_slice()[page_ndx], table) != table)
    }

    /// Reads and decrypts a page. If that fails, another process may have written the page after this one read its IV, or be
    /// about to write it. So this tries again until the result is good, or until the IVs and the page are the same several times
    /// and nothing was written, for at most 5 seconds.
    ///
    /// C++ does not read the IV again if no page was written for some time, and it gives up after 20 changes. Both happen when
    /// several processes write a lot.
    ///
    /// # Safety
    /// `dst` must be writable for a page.
    unsafe fn read(
        &mut self,
        fd: i32,
        pos: i64,
        dst: *mut u8,
        observer: Option<&WriteMonitor>,
    ) -> Result<ReadResult, Error> {
        const IDENTICAL_READS: usize = 6;
        // SAFETY: same contract.
        if let (ReadResult::Success, _) = unsafe { self.attempt_read(fd, pos, dst, false) }? {
            return Ok(ReadResult::Success);
        }

        let now = crate::db::monotonic_nanos;
        let start = now();
        let mut retry_count = 0usize;
        let mut last = None;
        let mut num_identical_reads = 0usize;
        loop {
            // SAFETY: same contract.
            let (result, page_hmac) = unsafe { self.attempt_read(fd, pos, dst, true) }?;
            if let ReadResult::Success = result {
                return Ok(result);
            }
            let current = Some((self.iv_buffer.as_slice()[page_index(pos)], page_hmac));
            num_identical_reads = if last == current { num_identical_reads + 1 } else { 1 };
            last = current;
            retry_count += 1;

            let nothing_was_written = observer.is_none_or(WriteMonitor::no_concurrent_writer_seen); // Throws
            let is_final = matches!(result, ReadResult::Eof | ReadResult::Uninitialized)
                || (nothing_was_written && num_identical_reads >= IDENTICAL_READS);
            if is_final {
                // What is in memory is not what the file has, whatever happens to the file.
                self.iv_buffer_cache.as_mut_slice()[page_index(pos)] = NO_IV;
                return Ok(result);
            }
            let elapsed = now().wrapping_sub(start);
            if elapsed > 5_000_000_000 {
                let values = [Printable::int(elapsed / 1_000_000_000), Printable::uint(retry_count as u64)];
                let fmt = c"unable to decrypt after %1 seconds (retry_count=%2)";
                return Err(decryption_failed(&format(fmt, &values)));
            }
            std::thread::yield_now();
        }
    }

    /// Reads and decrypts a page. Also returns the HMAC of what was read.
    ///
    /// # Safety
    /// `dst` must be writable for a page.
    unsafe fn attempt_read(
        &mut self,
        fd: i32,
        pos: i64,
        dst: *mut u8,
        refetch: bool,
    ) -> Result<(ReadResult, Hmac), Error> {
        let table = *self.get_iv_table(fd, pos, refetch)?;
        if table.current.counter == 0 {
            return Ok((ReadResult::Uninitialized, [0; 28]));
        }
        if self.read_page(fd, pos)? < PAGE {
            return Ok((ReadResult::Eof, [0; 28]));
        }

        let page_hmac = self.calculate_hmac();
        let mut counter = table.current.counter;
        if !constant_time_equals(&page_hmac, &table.current.hmac) {
            let ndx = page_index(pos);
            if table.previous.counter == 0 {
                self.note_interrupted(ndx);
                return Ok((ReadResult::InterruptedFirstWrite, page_hmac));
            }
            if !constant_time_equals(&page_hmac, &table.previous.hmac) {
                let is_zero = self.rw_buffer.bytes().iter().all(|&byte| byte == 0);
                return Ok((if is_zero { ReadResult::StaleHmac } else { ReadResult::Failed }, page_hmac));
            }
            // The write with the current IV never happened, or it has not happened yet. In that case the page changes without
            // another change of the IVs. So the cache must differ from what is in the file, or `refresh_iv` would say that
            // the page is still up to date, as it does in C++.
            self.iv_buffer.as_mut_slice()[ndx].current = table.previous;
            self.iv_buffer_cache.as_mut_slice()[ndx] = self.iv_buffer.as_slice()[ndx];
            counter = table.previous.counter;
            self.note_interrupted(ndx);
        }

        // `dst` only changes if this succeeds.
        // SAFETY: the buffers and `dst` have the size of a page.
        unsafe {
            self.crypt(MODE_DECRYPT, pos, self.dst_buffer.as_ptr(), self.rw_buffer.as_ptr(), counter);
            let [dst, src] = [dst, self.dst_buffer.as_ptr()].map(|page| &*page.cast::<PageWords>());
            copy_changes(dst, src);
        }
        Ok((ReadResult::Success, page_hmac))
    }

    fn note_interrupted(&mut self, page_ndx: usize) {
        if !self.interrupted.contains(&page_ndx) {
            self.interrupted.push(page_ndx);
        }
    }

    /// Reads an encrypted page into `rw_buffer`. Returns the number of bytes.
    fn read_page(&mut self, fd: i32, pos: i64) -> Result<usize, Error> {
        // SAFETY: the buffer has the size of a page.
        unsafe { read_static(fd, data_pos_to_file_pos(pos), self.rw_buffer.as_ptr(), PAGE) }
    }

    /// Encrypts a page with the next IV, and writes the IVs. [`write_page`](Self::write_page) must come next, or
    /// [`note_unwritten`](Self::note_unwritten). Returns whether the file has an older version of the page.
    fn write_iv(&mut self, fd: i32, pos: i64, src: &PageWords, marker: Option<&WriteMonitor>) -> Result<bool, Error> {
        let ndx = page_index(pos);
        let mut table = *self.get_iv_table(fd, pos, false)?;
        // A page can always be read, as it has the current or the previous IV. If a process was killed after it wrote the IV, the
        // page has the previous one, which must stay then. C++ replaces it, so that a second crash destroys the page.
        if let Some(n) = self.interrupted.iter().position(|&page| page == ndx) {
            if self.read_page(fd, pos)? < PAGE || !constant_time_equals(&self.calculate_hmac(), &table.current.hmac) {
                table.current = table.previous;
            }
            // Not before the page was read. After an error, the next write must look at it again.
            self.interrupted.swap_remove(n);
        }
        let has_older = table.current.counter != 0;
        table.previous = table.current;
        loop {
            // 0 is for pages that were never written.
            table.current.counter = table.current.counter.wrapping_add(1).max(1);
            // SAFETY: the buffer and `src` have the size of a page.
            unsafe {
                self.crypt(MODE_ENCRYPT, pos, self.rw_buffer.as_ptr(), src.as_ptr().cast(), table.current.counter)
            };
            table.current.hmac = self.calculate_hmac();
            if table.current.hmac != table.previous.hmac {
                break;
            }
        }
        self.iv_buffer.as_mut_slice()[ndx] = table;
        // SAFETY: the table has this size.
        marked(marker, pos, || unsafe { write_static(fd, iv_table_pos(pos), (&raw const table).cast(), IVT) })?;
        Ok(has_older)
    }

    /// Writes a page after [`write_iv`](Self::write_iv). `src` must have the same bytes as then.
    fn write_page(&mut self, fd: i32, pos: i64, src: &PageWords, marker: Option<&WriteMonitor>) -> Result<(), Error> {
        let ndx = page_index(pos);
        let table = self.iv_buffer.as_slice()[ndx];
        // SAFETY: the buffer and `src` have the size of a page.
        unsafe {
            self.crypt(MODE_ENCRYPT, pos, self.rw_buffer.as_ptr(), src.as_ptr().cast(), table.current.counter);
            marked(marker, pos, || write_static(fd, data_pos_to_file_pos(pos), self.rw_buffer.as_ptr(), PAGE))?;
        }
        self.iv_buffer_cache.as_mut_slice()[ndx] = table;
        Ok(())
    }

    /// The file can have the previous IV for a page, as if the process had ended before it wrote the page.
    fn note_unwritten(&mut self, pos: i64) {
        let ndx = page_index(pos);
        self.note_interrupted(ndx);
        self.unsynced.insert(ndx, Unsynced::Replaced);
    }

    /// Waits until all is on the disk that was written.
    fn sync_data(&mut self, fd: i32) -> Result<(), Error> {
        // SAFETY: this only needs a descriptor.
        if unsafe { libc::fdatasync(fd) } != 0 {
            return Err(system_error(errno(), b"fdatasync() failed"));
        }
        self.unsynced.clear();
        Ok(())
    }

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
                encryption_error().throw();
            }
            EVP_CIPHER_CTX_set_padding(ctx, 0);
            if EVP_CipherUpdate(ctx, dst, &mut len, src, PAGE as i32) == 0
                || EVP_CipherFinal_ex(ctx, dst.offset(len as isize), &mut len) == 0
            {
                encryption_error().throw();
            }
        })
    }
}

// --- EncryptedFile -----------------------------------------------------------

/// `EncryptedFile`: what the mappings of an encrypted file share.
pub struct EncryptedFile {
    mutex: Mutex,
    fd: i32,
    /// Only used with the mutex locked, through [`Access`].
    cryptor: UnsafeCell<AESCryptor>,
    /// The mappings of the file that exist. Only used with the mutex locked.
    mappings: VecCell<*const EncryptedFileMapping>,
}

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
    pub(crate) fn new(key: &Key, fd: i32) -> Result<Self, Error> {
        let cryptor = UnsafeCell::new(AESCryptor::new(key)?);
        Ok(EncryptedFile { mutex: Mutex::new(), fd, cryptor, mappings: VecCell::new() })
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
        access: FileAccess,
    ) -> Box<EncryptedFileMapping> {
        // SAFETY: same contract.
        let mapping = Box::new(unsafe { EncryptedFileMapping::new(self, file_offset, addr, size, access) }); // Throws
        let access = self.lock(); // Throws
        access.file.mappings.push(&raw const *mapping); // Throws
        drop(access);
        mapping
    }

    /// Every page has to be compared with the file before it is used again.
    pub(crate) fn mark_data_as_possibly_stale(&self) {
        let access = self.lock(); // Throws
        access.cryptor.iv_blocks_read.fill(false);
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

// --- EncryptedFileMapping ------------------------------------------------------

/// `EncryptedFileMapping`: decrypted pages of a file in memory. The fields are cells because the
/// other mappings of the file change the states of common pages.
pub struct EncryptedFileMapping {
    /// The file, which exists longer than this.
    file: *const EncryptedFile,
    addr: Cell<*mut u8>,
    first_page: Cell<usize>,
    /// For each page the bits of its state.
    page_state: VecCell<u8>,
    access: FileAccess,
    /// Finds out about writes of others.
    observer: OnceCell<Arc<WriteMonitor>>,
    /// Tells others about writes.
    marker: OnceCell<Arc<WriteMonitor>>,
}

/// `~EncryptedFileMapping()`: writes the changed pages. An error is lost, so who has to know of it calls `flush` before. C++ ends the
/// process then.
impl Drop for EncryptedFileMapping {
    fn drop(&mut self) {
        noexcept(|| {
            let mut access = self.file().lock(); // Throws
            if self.access == FileAccess::ReadWrite {
                let _ = self.do_flush(&mut access);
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
    /// As for [`EncryptedFile::add_mapping`].
    unsafe fn new(
        file: &EncryptedFile,
        file_offset: i64,
        addr: *mut u8,
        size: usize,
        access: FileAccess,
    ) -> Self {
        // If this fails, the pages have no states to flush, and only the vector is freed.
        let this = ManuallyDrop::new(EncryptedFileMapping {
            file,
            addr: Cell::new(null_mut()),
            first_page: Cell::new(0),
            page_state: VecCell::new(),
            access,
            observer: OnceCell::new(),
            marker: OnceCell::new(),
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

    /// `set_observer(observer)`. A mapping gets at most one.
    pub(crate) fn set_observer(&self, monitor: Option<&Arc<WriteMonitor>>) {
        if let Some(monitor) = monitor {
            let _ = self.observer.set(monitor.clone());
        }
    }

    /// `set_marker(marker)`. A mapping gets at most one.
    pub(crate) fn set_marker(&self, monitor: Option<&Arc<WriteMonitor>>) {
        if let Some(monitor) = monitor {
            let _ = self.marker.set(monitor.clone());
        }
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

    /// The words of a page. Panics if this doesn't have it.
    fn page_words(&self, page: usize) -> &PageWords {
        assert!(page < self.page_state.len());
        // SAFETY: the mapping has the page, which starts at a multiple of 8.
        unsafe { &*self.page_addr(page).cast::<PageWords>() }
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
        // Whole words, as a node starts at a multiple of 8.
        let words = offset / 8..(offset + size).div_ceil(8);
        // SAFETY: the mappings have the pages, which start at a multiple of 8. Others only read what does not change.
        unsafe {
            let [from, to] = [self.page_addr(page), other.page_addr(other_page)].map(|page| &*page.cast::<PageWords>());
            copy_changes(&to[words.clone()], &from[words]);
        }
    }

    /// Copies a page from another mapping that has it, if there is one. Returns whether it did.
    fn copy_up_to_date_page(&self, access: &Access, page: usize) -> bool {
        for (other, other_page) in self.others_with(access, page) {
            if other.has_state(other_page, WRITABLE | INCOMPLETE) || !other.has_state(other_page, UP_TO_DATE) {
                continue;
            }
            other.copy_page_to(other_page, self, page, 0, PAGE);
            self.change_state(page, STALE_IV | INCOMPLETE, UP_TO_DATE);
            return true;
        }
        false
    }

    /// Compares the IVs of a page that can be stale with the file, for all mappings. Returns
    /// whether the page is up to date.
    fn check_possibly_stale_page(&self, access: &mut Access, page: usize) -> Result<bool, Error> {
        if !self.has_state(page, STALE_IV) {
            return Ok(false);
        }
        let page_in_file = page + self.first_page.get();
        let did_change = access.cryptor.refresh_iv(access.file.fd, page_in_file)?;
        for mapping in access.mappings() {
            if let Some(page) = mapping.index_of(page_in_file) {
                if mapping.has_state(page, STALE_IV) {
                    mapping.change_state(page, STALE_IV, if did_change { 0 } else { UP_TO_DATE });
                }
            }
        }
        Ok(!did_change)
    }

    /// `DecryptionFailed(..)`
    fn decryption_error(&self, page: usize, message: &[u8]) -> Error {
        let size = match get_size_static_fd(self.file().fd) {
            Ok(size) => size,
            Err(error) => return error,
        };
        let values = [
            Printable::uint((page + self.first_page.get()) as u64),
            Printable::uint(size as u64),
            Printable::bytes(message),
        ];
        decryption_failed(&format(c"page %1 in file of size %2 %3", &values))
    }

    /// Makes a page up to date. It needs no data in the file if it will be modified.
    fn refresh_page(&self, access: &mut Access, page: usize, to_modify: bool) -> Result<(), Error> {
        if self.copy_up_to_date_page(access, page)
            || self.check_possibly_stale_page(access, page)?
        {
            return Ok(());
        }

        // The cache of the IVs gets those of this page now. The other mappings can have an older page, for which a comparison
        // with the cache says nothing then. C++ forgets this, and later takes the older page for the current one.
        for (other, other_page) in self.others_with(access, page) {
            other.change_state(other_page, STALE_IV, 0);
        }
        let fd = access.file.fd;
        assert!(page < self.page_state.len());
        // SAFETY: this has the page.
        let result = unsafe {
            access.cryptor.read(
                fd,
                self.page_pos(page),
                self.page_addr(page),
                self.observer.get().map(|observer| &**observer),
            )?
        };
        let problem: &[u8] = match result {
            ReadResult::Failed => {
                let problem = b"failed the HMAC check. Either the encryption key is incorrect or data is corrupted";
                return Err(self.decryption_error(page, problem));
            }
            ReadResult::Eof => b"is out of bounds",
            ReadResult::Uninitialized => b"has never been written to",
            ReadResult::InterruptedFirstWrite => {
                b"has never been successfully written to, but a write was begun"
            }
            ReadResult::StaleHmac | ReadResult::Success => b"",
        };
        if !problem.is_empty() && !to_modify {
            return Err(self.decryption_error(page, problem));
        }
        let has_other_changes = self.others_with(access, page).any(|(other, other_page)| other.has_state(other_page, DIRTY));
        self.change_state(page, INCOMPLETE, UP_TO_DATE | if has_other_changes { INCOMPLETE } else { 0 });
        Ok(())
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
                other.change_state(other_page, STALE_IV | INCOMPLETE, UP_TO_DATE);
            }
        }
        self.change_state(page, WRITABLE, DIRTY);
    }

    /// Writes the changed pages. After an error, those that are not written are still marked as changed.
    ///
    /// If the power fails, each of the blocks written since the last sync is on the disk or not. A page can be read with its current
    /// IV or the previous one, so the disk must have the new IV before the page changes, and the new page before the IV changes once
    /// more. C++ does not wait for that, and a power failure can destroy the file.
    fn do_flush(&self, access: &mut Access) -> Result<(), Error> {
        let dirty: Vec<usize> = (0..self.page_state.len()).filter(|&page| self.has_state(page, DIRTY)).collect();
        let fd = access.file.fd;
        let marker = self.marker.get().map(|marker| &**marker);
        let was_replaced =
            |page: &usize| access.cryptor.unsynced.get(&(page + self.first_page.get())) == Some(&Unsynced::Replaced);
        if dirty.iter().any(was_replaced) {
            access.cryptor.sync_data(fd)?;
        }

        let mut num_written = 0;
        let mut write = || {
            let mut replaces = false;
            let mut states = Vec::with_capacity(dirty.len());
            for &page in &dirty {
                let has_older = access.cryptor.write_iv(fd, self.page_pos(page), self.page_words(page), marker)?;
                let page = page + self.first_page.get();
                // What was new since the last sync has nothing to lose either, but only two versions of it can be read.
                replaces |= has_older && !access.cryptor.unsynced.contains_key(&page);
                states.push((page, if has_older { Unsynced::Replaced } else { Unsynced::New }));
            }
            if replaces {
                access.cryptor.sync_data(fd)?;
            }
            access.cryptor.unsynced.extend(states);
            for &page in &dirty {
                access.cryptor.write_page(fd, self.page_pos(page), self.page_words(page), marker)?;
                num_written += 1;
                self.change_state(page, DIRTY, 0);
                for (other, other_page) in self.others_with(access, page) {
                    if other.has_state(other_page, INCOMPLETE) {
                        other.change_state(other_page, UP_TO_DATE | STALE_IV | INCOMPLETE, 0);
                    }
                }
            }
            Ok(())
        };
        let result = write();
        if result.is_err() {
            dirty[num_written..].iter().for_each(|&page| access.cryptor.note_unwritten(self.page_pos(page)));
        }
        result
    }

    pub(crate) fn flush(&self) -> Result<(), Error> {
        self.do_flush(&mut self.file().lock())
    }

    pub(crate) fn sync(&self) -> Result<(), Error> {
        let mut access = self.file().lock(); // Throws
        self.do_flush(&mut access)?;
        // SAFETY: this only needs a descriptor.
        if unsafe { libc::fsync(access.file.fd) } != 0 {
            return Err(system_error(errno(), b"fsync() failed"));
        }
        access.cryptor.unsynced.clear();
        Ok(())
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
    pub(crate) fn read_barrier(&self, addr: *const u8, size: usize, to_modify: bool) -> Result<(), Error> {
        let mut access = self.file().lock(); // Throws
        for page in self.local_index(addr, 0)..=self.local_index(addr, size.wrapping_sub(1)) {
            if !self.has_state(page, UP_TO_DATE) {
                self.refresh_page(&mut access, page, to_modify)?;
            }
            if to_modify {
                self.change_state(page, 0, WRITABLE);
            }
        }
        Ok(())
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

    /// Maps a part of the file at `new_addr`. This must have no pages yet.
    ///
    /// # Safety
    /// As for [`EncryptedFile::add_mapping`].
    unsafe fn set(&self, new_addr: *mut u8, new_size: usize, new_file_offset: i64) {
        let access = self.file().lock(); // Throws
        access.cryptor.set_data_size(new_file_offset.wrapping_add(new_size as i64)); // Throws

        self.addr.set(new_addr);
        self.first_page.set(page_index(new_file_offset));
        self.page_state.resize(new_size / PAGE, 0); // Throws
    }
}

// --- size conversions ----------------------------------------------------------

/// `SizeType encrypted_size_to_data_size(SizeType) noexcept`.
pub fn encrypted_size_to_data_size(size: i64) -> i64 {
    if size == 0 {
        0
    } else {
        file_pos_to_data_pos(size)
    }
}

/// `SizeType data_size_to_encrypted_size(SizeType) noexcept`: rounded up to a
/// whole page, then mapped to its file position.
pub fn data_size_to_encrypted_size(mut size: i64) -> i64 {
    let r = size % PAGE as i64;
    size = size.wrapping_add(if r != 0 { PAGE as i64 - r } else { 0 });
    data_pos_to_file_pos(size)
}

// --- DecryptionFailed --------------------------------------------------------

/// `DecryptionFailed(message)`. The message gets the stack of the caller.
fn decryption_failed(message: &[u8]) -> Error {
    let stack = backtrace_text();
    let message = format(c"Decryption failed: %1\n%2\n", &[message, &stack].map(Printable::bytes));
    Error::file(Class::DecryptionFailed, L::ErrorCodes_DecryptionFailed, message, b"", 0)
}
